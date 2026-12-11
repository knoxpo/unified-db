//! Navigation: definition, declaration, type definition, implementation, references,
//! highlights and the call hierarchy.
//!
//! One pass over a document's tokens decides what each name refers to; every request is
//! then a lookup. Like the rest of the server it reads tokens, not the parse, so it keeps
//! working while the file has an error.
use super::{Block, Document, Kind, Token, logic};
use serde_json::{Value as Json, json};
use std::collections::BTreeSet;

/// What a name refers to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Sym {
    /// A model, type, enum, routine or generator: one namespace across the files.
    Named(String),
    /// A field of a model or type.
    Field(String, String),
    /// A value of an enum.
    Value(String, String),
    /// A parameter or variable of the routine starting on this line.
    Var(usize, String),
}

/// Every name in the document with what it refers to, and where each thing is declared.
pub(super) struct Index<'a> {
    pub uses: Vec<(Token<'a>, Sym)>,
    pub decls: Vec<(Token<'a>, Sym)>,
}

fn block<'d, 'a>(document: &'d Document<'a>, name: &str) -> Option<&'d Block<'a>> {
    document.blocks.iter().find(|b| b.name.text == name)
}
fn has_field(document: &Document, owner: &str, field: &str) -> bool {
    block(document, owner).is_some_and(|b| b.fields.iter().any(|(n, _)| n.text == field))
}
/// The type named on a field's line, as written (`Address`, `Category`).
fn field_type<'a>(document: &Document<'a>, owner: &str, field: &str) -> Option<&'a str> {
    let block = block(document, owner)?;
    let (_, ty) = block.fields.iter().find(|(n, _)| n.text == field)?;
    ty.map(|t| t.text)
}
fn is_role(document: &Document, name: &str) -> bool {
    document.roles.iter().any(|r| r.text == name)
}
fn is_model(document: &Document, name: &str) -> bool {
    block(document, name).is_some_and(|b| b.model) || imported(document, name)
}
fn imported(document: &Document, name: &str) -> bool {
    logic::imports(&document.code)
        .iter()
        .any(|i| i.names.iter().any(|n| n.text == name))
}
/// A name declared at the top level, here or imported.
fn top_level(document: &Document, name: &str) -> bool {
    block(document, name).is_some()
        || document.routines.iter().any(|r| r.name.text == name)
        || document.generators.iter().any(|g| g.name.text == name)
        || is_role(document, name)
        || imported(document, name)
}

pub(super) fn index<'a>(document: &Document<'a>) -> Index<'a> {
    let code = &document.code;
    let mut index = Index {
        uses: Vec::new(),
        decls: Vec::new(),
    };
    for b in &document.blocks {
        index.decls.push((b.name, Sym::Named(b.name.text.into())));
        for (name, _) in &b.fields {
            let sym = match b.model || b.typed {
                true => Sym::Field(b.name.text.into(), name.text.into()),
                false => Sym::Value(b.name.text.into(), name.text.into()),
            };
            index.decls.push((*name, sym));
        }
    }
    for r in &document.routines {
        index.decls.push((r.name, Sym::Named(r.name.text.into())));
    }
    for g in &document.generators {
        index.decls.push((g.name, Sym::Named(g.name.text.into())));
    }
    for r in &document.roles {
        index.decls.push((*r, Sym::Named(r.text.into())));
    }
    for import in logic::imports(code) {
        for name in import.names {
            index.uses.push((name, Sym::Named(name.text.into())));
        }
    }

    let mut i = 0;
    while i < code.len() {
        let token = code[i];
        match token.text {
            "model" | "type" if code.get(i + 1).is_some_and(|t| t.kind == Kind::Ident) => {
                i = block_body(document, &mut index, i + 1);
            }
            "fn" | "function" | "procedure" | "trigger" | "action"
                if document.routines.iter().any(|r| {
                    let name = code.get(i + 1);
                    name.is_some_and(|n| (r.name.line, r.name.col) == (n.line, n.col))
                }) =>
            {
                i = routine_body(document, &mut index, i + 1);
            }
            "role" | "policy" if i == 0 || code[i - 1].line < token.line => {
                i = access_body(document, &mut index, i);
            }
            _ => i += 1,
        }
    }
    index
}

/// A `role … inherits …` line or a `policy name on Model { … }` block from its keyword:
/// roles, the model, its fields and `auth.` values.
fn access_body<'a>(document: &Document<'a>, index: &mut Index<'a>, at: usize) -> usize {
    let code = &document.code;
    let end = match code[at].text {
        "role" => (at..code.len())
            .find(|&j| code[j].line != code[at].line)
            .unwrap_or(code.len()),
        _ => closing(code, at),
    };
    let model = (code[at].text == "policy")
        .then(|| code.get(at + 3).map(|t| t.text))
        .flatten()
        .unwrap_or("");
    for j in at + 2..end {
        let t = code[j];
        if t.kind != Kind::Ident {
            continue;
        }
        let previous = code[j - 1].text;
        let sym = if previous == "." && code[j - 2].text == "auth" {
            Some(Sym::Field("auth".into(), t.text.into()))
        } else if (is_role(document, t.text) && previous != ".")
            || (t.text == model && previous == "on")
        {
            Some(Sym::Named(t.text.into()))
        } else if has_field(document, model, t.text) && previous != "." {
            Some(Sym::Field(model.into(), t.text.into()))
        } else {
            None
        };
        let known = match &sym {
            Some(Sym::Field(o, f)) => has_field(document, o, f),
            Some(Sym::Named(n)) => top_level(document, n),
            _ => false,
        };
        if known {
            index.uses.push((t, sym.expect("known")));
        }
    }
    end
}

/// The index of the token after the `}` closing the block whose `{` follows `from`.
fn closing(code: &[Token], from: usize) -> usize {
    let Some(open) = (from..code.len()).find(|&j| code[j].text == "{") else {
        return code.len();
    };
    let mut depth = 0usize;
    for (j, t) in code.iter().enumerate().skip(open) {
        match t.text {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
    }
    code.len()
}

/// Names in a model or type body: field types and the names inside attributes.
fn block_body<'a>(document: &Document<'a>, index: &mut Index<'a>, name: usize) -> usize {
    let code = &document.code;
    let owner = code[name].text;
    let end = closing(code, name);
    // `model Name in source {`: the body starts two tokens later.
    let placed = code.get(name + 1).is_some_and(|t| t.text == "in");
    let mut i = name + 2 + 2 * usize::from(placed);
    // The field whose line we are on, for `@relation(references: …)` and `@default(…)`.
    let mut field: Option<&str> = None;
    let mut line_start = true;
    while i < end.saturating_sub(1) {
        let token = code[i];
        let at_line_start = i == 0 || code[i - 1].line < token.line;
        if at_line_start {
            line_start = true;
        }
        match token.text {
            "@" | "@@" => {
                let attr = code.get(i + 1).map_or("", |t| t.text);
                i = attribute(
                    document,
                    index,
                    owner,
                    field,
                    attr,
                    i + 2,
                    token.text == "@@",
                );
                line_start = false;
                continue;
            }
            // `[key] Type`: the type after the label.
            "[" if line_start && code.get(i + 2).is_some_and(|t| t.text == "]") => {
                if let Some(ty) = code.get(i + 3).filter(|t| t.kind == Kind::Ident)
                    && top_level(document, ty.text)
                {
                    index.uses.push((*ty, Sym::Named(ty.text.into())));
                }
                field = None;
                i += 4;
                line_start = false;
                continue;
            }
            _ if token.kind == Kind::Ident && line_start => {
                field = Some(token.text);
                if let Some(ty) = code
                    .get(i + 1)
                    .filter(|t| t.kind == Kind::Ident && t.line == token.line)
                {
                    if top_level(document, ty.text) {
                        index.uses.push((*ty, Sym::Named(ty.text.into())));
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        line_start = false;
        i += 1;
    }
    end
}

/// Names inside `@attr( … )` or `@@attr( … )` starting at `at`; returns where it ends.
fn attribute<'a>(
    document: &Document<'a>,
    index: &mut Index<'a>,
    owner: &str,
    field: Option<&str>,
    attr: &str,
    at: usize,
    on_model: bool,
) -> usize {
    let code = &document.code;
    if code.get(at).is_none_or(|t| t.text != "(") {
        return at;
    }
    let (mut depth, mut key, mut i) = (0usize, "", at);
    let target = field.and_then(|f| field_type(document, owner, f));
    while i < code.len() {
        let token = code[i];
        match token.text {
            "(" | "[" => depth += 1,
            ")" | "]" => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
                if token.text == "]" {
                    key = "";
                }
            }
            "," if depth == 1 => key = "",
            _ if token.kind == Kind::Ident => {
                let after = code.get(i + 1).map_or("", |t| t.text);
                // An argument's name, such as `fields:` or `onDelete:`.
                if after == ":" && depth == 1 {
                    key = token.text;
                    i += 1;
                    continue;
                }
                let sym = match (on_model, attr, key) {
                    (false, "relation", "references") => {
                        target.map(|t| Sym::Field(t.into(), token.text.into()))
                    }
                    (false, "relation", "fields") => {
                        Some(Sym::Field(owner.into(), token.text.into()))
                    }
                    (false, "default", _) if after == "(" => Some(Sym::Named(token.text.into())),
                    (false, "default", _) => {
                        target.map(|t| Sym::Value(t.into(), token.text.into()))
                    }
                    (true, "edge", "from" | "to") => Some(Sym::Named(token.text.into())),
                    (_, "allow" | "deny", "") if is_role(document, token.text) => {
                        Some(Sym::Named(token.text.into()))
                    }
                    (true, "allow", _)
                        if i >= 2 && code[i - 1].text == "." && code[i - 2].text == "auth" =>
                    {
                        Some(Sym::Field("auth".into(), token.text.into()))
                    }
                    _ if has_field(document, owner, token.text) => {
                        Some(Sym::Field(owner.into(), token.text.into()))
                    }
                    _ => None,
                };
                let known = match &sym {
                    Some(Sym::Named(name)) => top_level(document, name),
                    Some(Sym::Field(o, f)) => has_field(document, o, f) || imported(document, o),
                    Some(Sym::Value(e, v)) => has_field(document, e, v) || imported(document, e),
                    _ => false,
                };
                if known {
                    index.uses.push((token, sym.expect("known")));
                }
            }
            _ => {}
        }
        i += 1;
    }
    code.len()
}

/// Names in a routine: parameters, variables, models, fields, calls.
fn routine_body<'a>(document: &Document<'a>, index: &mut Index<'a>, name: usize) -> usize {
    let code = &document.code;
    let Some(routine) = document
        .routines
        .iter()
        .find(|r| r.name.line == code[name].line && r.name.col == code[name].col)
    else {
        return name + 1;
    };
    let (start, end) = (routine.start, closing(code, name));
    let trigger_model = routine.model;
    // Variables with the model a row variable holds.
    let mut vars: Vec<(&str, Option<String>)> = Vec::new();
    // Models being queried, innermost last, with the paren depth they close at.
    let mut queries: Vec<(String, Option<usize>)> = Vec::new();
    let mut depth = 0usize;
    let mut i = name + 1;
    let var = |n: &str| Sym::Var(start, n.into());
    while i < end {
        let token = code[i];
        let prev = i.checked_sub(1).map_or("", |j| code[j].text);
        let next = |k: usize| code.get(i + k).map_or("", |t| t.text);
        match token.text {
            "(" => depth += 1,
            ")" => {
                queries.retain(|(_, close)| *close != Some(depth));
                depth = depth.saturating_sub(1);
            }
            // A block (after `if (…)`, `for (…)`, `else`) ends the statement before it; a
            // record's braces (`insert M { … }`, `set { … } where …`) do not.
            "{" if matches!(prev, ")" | "else") => queries.retain(|(_, close)| close.is_some()),
            "}" if code[i - 1].line < token.line && next(1) != "where" => {
                queries.retain(|(_, close)| close.is_some());
            }
            _ if token.kind != Kind::Ident => {}
            // Statements that start a new query or end the last one.
            "let" | "if" | "return" | "raise" if code[i - 1].line < token.line || prev == "{" => {
                queries.retain(|(_, close)| close.is_some());
            }
            _ if prev == "." => {} // handled with its object
            _ => {
                let (sym, opened) =
                    resolve(document, &vars, &queries, trigger_model, start, i, depth);
                queries.extend(opened);
                // Declarations: parameters, `let x`, `for (x in …)`.
                let declared = match prev {
                    "let" => Some(
                        code.get(i + 3)
                            .filter(|_| next(1) == "=" && matches!(next(2), "one" | "findOne"))
                            .map(|_| next(4).to_string()),
                    ),
                    "(" if next(1) == "in" => {
                        Some(Some(next(2).to_string()).filter(|m| is_model(document, m)))
                    }
                    "(" | "," if next(1) == ":" && token.line == routine.name.line => Some(None),
                    // `(row) =>`: a row of the model its call is about.
                    "(" if next(1) == ")" && next(2) == "=>" => Some(
                        (routine.names.iter())
                            .find(|(n, m)| *n == token.text && m.is_some())
                            .and_then(|(_, m)| m.map(str::to_string)),
                    ),
                    _ => None,
                };
                if let Some(row) = declared {
                    vars.push((token.text, row));
                    index.decls.push((token, var(token.text)));
                    index.uses.push((token, var(token.text)));
                } else if let Some(sym) = sym {
                    index.uses.push((token, sym));
                }
                // `object.field`
                if next(1) == "."
                    && let Some(field) = code.get(i + 2).filter(|t| t.kind == Kind::Ident)
                {
                    let model = match token.text {
                        "new" | "old" => trigger_model.map(str::to_string),
                        object => vars
                            .iter()
                            .rev()
                            .find(|(n, _)| *n == object)
                            .map(|(_, row)| row.clone())
                            .unwrap_or_else(|| {
                                Some(object.to_string()).filter(|m| is_model(document, m))
                            }),
                    };
                    if let Some(model) = model {
                        index
                            .uses
                            .push((*field, Sym::Field(model, field.text.into())));
                    }
                }
            }
        }
        i += 1;
    }
    end
}

/// What a bare name in a routine is, and the query it opens: a model after `insert`,
/// `update`, `delete`, `in`, or inside `count(`, `exists(`, `one(` and aggregates.
type Query = (String, Option<usize>);
fn resolve(
    document: &Document,
    vars: &[(&str, Option<String>)],
    queries: &[(String, Option<usize>)],
    trigger_model: Option<&str>,
    start: usize,
    i: usize,
    depth: usize,
) -> (Option<Sym>, Option<Query>) {
    let code = &document.code;
    let token = code[i];
    let prev = i.checked_sub(1).map_or("", |j| code[j].text);
    let next = code.get(i + 1).map_or("", |t| t.text);
    // A model after a keyword of the older forms, or first in a function form: a record
    // inside the form's parentheses then names the model's fields.
    let form = |word: &str| {
        matches!(
            word,
            "count"
                | "exists"
                | "one"
                | "findOne"
                | "findMany"
                | "insert"
                | "update"
                | "delete"
                | "set"
        ) || (next == "," && matches!(word, "sum" | "min" | "max" | "avg"))
    };
    let after_query_keyword = matches!(prev, "insert" | "update" | "delete" | "in" | "on")
        || (prev == "(" && i >= 2 && form(code[i - 2].text));
    if after_query_keyword && is_model(document, token.text) {
        // `( … )` queries close with their paren; statements end at the next statement.
        let close = (prev == "(").then_some(depth);
        let opened = (prev != "on").then(|| (token.text.to_string(), close));
        return (Some(Sym::Named(token.text.into())), opened);
    }
    // `sum(M.f where …)`: the aggregate queries M until its paren closes.
    let aggregate = next == "."
        && prev == "("
        && i >= 2
        && matches!(code[i - 2].text, "sum" | "min" | "max" | "avg");
    if aggregate && is_model(document, token.text) {
        return (
            Some(Sym::Named(token.text.into())),
            Some((token.text.to_string(), Some(depth))),
        );
    }
    if next == "(" {
        return (
            top_level(document, token.text).then(|| Sym::Named(token.text.into())),
            None,
        );
    }
    if matches!(token.text, "new" | "old") && trigger_model.is_some() {
        return (None, None);
    }
    if vars.iter().any(|(n, _)| *n == token.text) {
        return (Some(Sym::Var(start, token.text.into())), None);
    }
    // A record's key, `{ productId: … }`, or a bare field of the queried model.
    if let Some((model, _)) = queries.last()
        && (has_field(document, model, token.text) || (next == ":" && imported(document, model)))
    {
        return (Some(Sym::Field(model.clone(), token.text.into())), None);
    }
    (
        top_level(document, token.text).then(|| Sym::Named(token.text.into())),
        None,
    )
}

/// What the name at the cursor refers to.
pub(super) fn at<'a>(index: &Index<'a>, line: usize, col: usize) -> Option<(Token<'a>, Sym)> {
    let hit = |t: &Token| t.line == line && t.col <= col && col <= t.end();
    index
        .uses
        .iter()
        .chain(&index.decls)
        .find(|(t, _)| hit(t))
        .cloned()
}

fn location(document: &Document, uri: &Json, token: &Token) -> Json {
    json!({"uri": uri, "range": document.range(token)})
}

/// Where `sym` is declared: in this document, or in the imported file that declares it.
fn declaration(document: &Document, index: &Index, uri: &Json, sym: &Sym) -> Option<Json> {
    if let Some((token, _)) = index.decls.iter().find(|(_, s)| s == sym) {
        return Some(location(document, uri, token));
    }
    match sym {
        Sym::Named(name) => logic::imported_definition(document, name),
        Sym::Field(owner, field) | Sym::Value(owner, field) => {
            logic::imported_member(document, owner, field)
        }
        Sym::Var(..) => None,
    }
}

pub(super) fn definition(document: &Document, uri: &Json, line: usize, col: usize) -> Json {
    let index = index(document);
    at(&index, line, col)
        .and_then(|(_, sym)| declaration(document, &index, uri, &sym))
        .unwrap_or(Json::Null)
}

/// The type a name holds: a field's model, type or enum; a row variable's model; a function's
/// enum result. A type name is its own type.
pub(super) fn type_definition(document: &Document, uri: &Json, line: usize, col: usize) -> Json {
    let index = index(document);
    let Some((_, sym)) = at(&index, line, col) else {
        return Json::Null;
    };
    let ty = match &sym {
        Sym::Field(owner, field) => field_type(document, owner, field)
            .map(str::to_string)
            .or_else(|| logic::imported_field_type(document, owner, field)),
        Sym::Value(owner, _) => Some(owner.clone()),
        // A function's result, a trigger's model; a model, type or enum is its own type.
        Sym::Named(name) => match document.routines.iter().find(|r| r.name.text == *name) {
            Some(r) => match r.header.rsplit_once("): ") {
                Some((_, result)) => Some(result.trim().to_string()),
                None => r.model.map(str::to_string),
            },
            None => Some(name.clone()),
        },
        Sym::Var(start, name) => document
            .routines
            .iter()
            .find(|r| r.start == *start)
            .and_then(|r| r.names.iter().find(|(n, _)| *n == name.as_str()))
            .and_then(|(_, row)| row.map(str::to_string)),
    };
    ty.and_then(|ty| declaration(document, &index, uri, &Sym::Named(ty)))
        .unwrap_or(Json::Null)
}

/// A model's triggers; anything else, its declaration.
pub(super) fn implementation(document: &Document, uri: &Json, line: usize, col: usize) -> Json {
    let index = index(document);
    let Some((_, sym)) = at(&index, line, col) else {
        return Json::Null;
    };
    if let Sym::Named(name) = &sym {
        let triggers: Vec<Json> = document
            .routines
            .iter()
            .filter(|r| r.model == Some(name.as_str()))
            .map(|r| location(document, uri, &r.name))
            .collect();
        if !triggers.is_empty() {
            return Json::Array(triggers);
        }
    }
    declaration(document, &index, uri, &sym).unwrap_or(Json::Null)
}

/// Every place in this document that names the same thing.
pub(super) fn references(
    document: &Document,
    uri: &Json,
    line: usize,
    col: usize,
    with_declaration: bool,
) -> Json {
    let index = index(document);
    let Some((_, sym)) = at(&index, line, col) else {
        return Json::Null;
    };
    let mut seen = BTreeSet::new();
    let uses = index.uses.iter().filter(|(_, s)| *s == sym);
    let decls = index
        .decls
        .iter()
        .filter(|(_, s)| with_declaration && *s == sym);
    let found: Vec<Json> = uses
        .chain(decls)
        .filter(|(t, _)| seen.insert((t.line, t.col)))
        .map(|(t, _)| location(document, uri, t))
        .collect();
    Json::Array(found)
}

/// The same places, for the editor to highlight: 3 marks a declaration, 2 a use.
pub(super) fn highlights(document: &Document, line: usize, col: usize) -> Json {
    let index = index(document);
    let Some((_, sym)) = at(&index, line, col) else {
        return Json::Null;
    };
    let mut seen = BTreeSet::new();
    let decls = index
        .decls
        .iter()
        .filter(|(_, s)| *s == sym)
        .map(|(t, _)| (t, 3));
    let uses = index
        .uses
        .iter()
        .filter(|(_, s)| *s == sym)
        .map(|(t, _)| (t, 2));
    let found: Vec<Json> = decls
        .chain(uses)
        .filter(|(t, _)| seen.insert((t.line, t.col)))
        .map(|(t, kind)| json!({"range": document.range(t), "kind": kind}))
        .collect();
    Json::Array(found)
}

// ---- call hierarchy ----

fn routine_item(document: &Document, uri: &Json, name: &str) -> Option<Json> {
    let r = document.routines.iter().find(|r| r.name.text == name)?;
    let width = document.lines.get(r.end).map_or(0, |l| l.chars().count());
    Some(json!({
        "name": name,
        "kind": 12,
        "detail": r.header,
        "uri": uri,
        "range": {"start": document.position(r.start, 0), "end": document.position(r.end, width)},
        "selectionRange": document.range(&r.name),
        "data": name,
    }))
}

/// Calls of a routine: a name followed by `(`, or a field's `@default(name())`.
fn calls<'a>(index: &Index<'a>, document: &Document<'a>) -> Vec<(Token<'a>, String)> {
    let next = |t: &Token| {
        let i = document
            .code
            .iter()
            .position(|c| c.line == t.line && c.col == t.col)?;
        document.code.get(i + 1).map(|c| c.text)
    };
    index
        .uses
        .iter()
        .filter_map(|(t, s)| match s {
            Sym::Named(name) if next(t) == Some("(") => {
                let routine = document.routines.iter().any(|r| r.name.text == *name);
                (routine || imported(document, name)).then(|| (*t, name.clone()))
            }
            _ => None,
        })
        .collect()
}

pub(super) fn prepare_call_hierarchy(
    document: &Document,
    uri: &Json,
    line: usize,
    col: usize,
) -> Json {
    let index = index(document);
    match at(&index, line, col) {
        Some((_, Sym::Named(name))) => {
            routine_item(document, uri, &name).map_or(Json::Null, |item| json!([item]))
        }
        _ => Json::Null,
    }
}

/// Who calls `name`: routines, and models whose fields default to it.
pub(super) fn incoming_calls(document: &Document, uri: &Json, name: &str) -> Json {
    let index = index(document);
    let mut out: Vec<(Json, Vec<Json>)> = Vec::new();
    for (token, callee) in calls(&index, document) {
        if callee != name {
            continue;
        }
        let caller = document
            .routines
            .iter()
            .find(|r| (r.start..=r.end).contains(&token.line));
        let item = match caller {
            Some(r) => routine_item(document, uri, r.name.text),
            None => document
                .blocks
                .iter()
                .find(|b| (b.name.line..=b.end).contains(&token.line))
                .map(|b| {
                    json!({
                        "name": b.name.text,
                        "kind": 5,
                        "uri": uri,
                        "range": document.range(&b.name),
                        "selectionRange": document.range(&b.name),
                    })
                }),
        };
        let Some(item) = item else { continue };
        let range = document.range(&token);
        match out
            .iter_mut()
            .find(|(from, _)| from["name"] == item["name"])
        {
            Some((_, ranges)) => ranges.push(range),
            None => out.push((item, vec![range])),
        }
    }
    Json::Array(
        out.into_iter()
            .map(|(from, ranges)| json!({"from": from, "fromRanges": ranges}))
            .collect(),
    )
}

/// What `name` calls.
pub(super) fn outgoing_calls(document: &Document, uri: &Json, name: &str) -> Json {
    let index = index(document);
    let Some(caller) = document.routines.iter().find(|r| r.name.text == name) else {
        return Json::Array(Vec::new());
    };
    let mut out: Vec<(Json, Vec<Json>)> = Vec::new();
    for (token, callee) in calls(&index, document) {
        if !(caller.start..=caller.end).contains(&token.line)
            || token.line == caller.name.line && token.col == caller.name.col
        {
            continue;
        }
        let item = routine_item(document, uri, &callee).or_else(|| {
            let found = logic::imported_definition(document, &callee)?;
            Some(json!({
                "name": callee,
                "kind": 12,
                "uri": found["uri"],
                "range": found["range"],
                "selectionRange": found["range"],
            }))
        });
        let Some(item) = item else { continue };
        let range = document.range(&token);
        match out.iter_mut().find(|(to, _)| to["name"] == item["name"]) {
            Some((_, ranges)) => ranges.push(range),
            None => out.push((item, vec![range])),
        }
    }
    Json::Array(
        out.into_iter()
            .map(|(to, ranges)| json!({"to": to, "fromRanges": ranges}))
            .collect(),
    )
}
