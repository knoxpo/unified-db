//! Editor help for routines (functions, procedures, triggers) and generator blocks: what
//! they declare, hover text and completion. Like the rest of the server it reads tokens, not
//! the parse, so it keeps working while the file has an error.
use super::{Block, CLASS, Document, Entry, FIELD, KEYWORD, Kind, PROPERTY, Token, entries};

const FUNCTION: u8 = 3;
const VARIABLE: u8 = 6;

/// A routine as written: enough to describe it and to resolve the names inside it.
pub(super) struct Routine<'a> {
    pub kind: &'a str,
    pub name: Token<'a>,
    /// The declaration up to its body, on one line.
    pub header: String,
    /// The model a trigger watches.
    pub model: Option<&'a str>,
    /// First and last line of the whole routine.
    pub start: usize,
    pub end: usize,
    /// Parameters, variables and loop rows, with the model a row variable holds.
    pub names: Vec<(&'a str, Option<&'a str>)>,
}
pub(super) struct Generator<'a> {
    pub name: Token<'a>,
    pub start: usize,
    pub end: usize,
}

/// The token index of the `}` that closes the `{` at `open`, or the last token.
fn closing(code: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (i, token) in code.iter().enumerate().skip(open) {
        match token.text {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    code.len().saturating_sub(1)
}

/// Routines and generator blocks, found by their keyword at the top level.
pub(super) fn declarations<'a>(
    source: &'a str,
    code: &[Token<'a>],
) -> (Vec<Routine<'a>>, Vec<Generator<'a>>) {
    let offset = |token: &Token| token.text.as_ptr() as usize - source.as_ptr() as usize;
    let (mut routines, mut generators) = (Vec::new(), Vec::new());
    let (mut i, mut depth) = (0, 0usize);
    while i < code.len() {
        let token = code[i];
        let named = code.get(i + 1).is_some_and(|t| t.kind == Kind::Ident);
        let keyword = matches!(
            token.text,
            "function" | "procedure" | "trigger" | "generator"
        );
        if depth > 0 || !keyword || !named {
            depth = match token.text {
                "{" => depth + 1,
                "}" => depth.saturating_sub(1),
                _ => depth,
            };
            i += 1;
            continue;
        }
        let Some(open) = (i..code.len()).find(|&j| code[j].text == "{") else {
            break;
        };
        let close = closing(code, open);
        let (start, end) = (token.line, code[close].line);
        if token.text == "generator" {
            generators.push(Generator {
                name: code[i + 1],
                start,
                end,
            });
            i = close + 1;
            continue;
        }
        let header = source[offset(&token)..offset(&code[open])]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let head = &code[i..open];
        let model = head
            .iter()
            .position(|t| t.text == "on")
            .and_then(|at| head.get(at + 1))
            .map(|t| t.text);
        let mut names = Vec::new();
        // Parameters: a name followed by `:` inside the header's parentheses.
        let mut inside = false;
        for (j, t) in head.iter().enumerate() {
            match t.text {
                "(" => inside = true,
                ")" => inside = false,
                _ if inside
                    && t.kind == Kind::Ident
                    && head.get(j + 1).is_some_and(|n| n.text == ":") =>
                {
                    names.push((t.text, None));
                }
                _ => {}
            }
        }
        let body = &code[open..=close];
        for (j, t) in body.iter().enumerate() {
            let next = |k: usize| body.get(j + k).map_or("", |t| t.text);
            match t.text {
                // `let x = one(Model …)` holds a row; any other `let` a value.
                "let" if body.get(j + 1).is_some_and(|n| n.kind == Kind::Ident) => {
                    let row =
                        (next(2) == "=" && next(3) == "one" && next(4) == "(").then(|| next(5));
                    names.push((next(1), row.filter(|m| !m.is_empty())));
                }
                "for" if next(1) == "(" && next(3) == "in" => names.push((next(2), Some(next(4)))),
                _ => {}
            }
        }
        routines.push(Routine {
            kind: token.text,
            name: code[i + 1],
            header,
            model,
            start,
            end,
            names,
        });
        i = close + 1;
    }
    (routines, generators)
}

/// Keywords, built-ins and generator settings, with what they mean.
const WORDS: [(&str, &str); 43] = [
    ("model", "A collection: a table on PostgreSQL."),
    ("enum", "A fixed set of named values."),
    (
        "type",
        "The shape of a JSON value. A field of this type is a `Json` column the database checks.",
    ),
    (
        "generator",
        "A client `udb generate` writes: `provider` (`typescript`, `go` or `rust`; the block's name by default), `output` (a directory relative to this file) and options such as `package`.",
    ),
    (
        "function",
        "`function name(param: Type, …): Type { … }` returns a value. Callable from other routines and from the clients: `db.fn.name(…)` in TypeScript, `db.Name(ctx, …)` in Go. Runs on PostgreSQL.",
    ),
    (
        "procedure",
        "`procedure name(param: Type, …) { … }` changes data and returns nothing. Called with `name(…)` from another routine, `db.fn.name(…)` in TypeScript, `db.Name(ctx, …)` in Go.",
    ),
    (
        "trigger",
        "`trigger name before|after insert, update, delete on Model [when (condition)] { … }` runs once per changed row. `new` is the row being written, `old` the row before.",
    ),
    (
        "let",
        "Declares a variable: `let x = value`, `let x: Type = value`, or `let row = one(Model where …)`.",
    ),
    (
        "if",
        "`if (condition) { … } else if (…) { … } else { … }`. The condition is Bool.",
    ),
    (
        "else",
        "The branch taken when the `if` condition is not true.",
    ),
    (
        "for",
        "Loops over rows in primary key order: `for (row in Model where condition) { … }`.",
    ),
    ("in", "Names the model a `for` loop reads."),
    (
        "return",
        "Ends the routine. A function returns a value on every path; a procedure or trigger returns none.",
    ),
    (
        "raise",
        "`raise \"message\"` stops with an error. The caller receives the message as written and the change rolls back.",
    ),
    (
        "insert",
        "`insert Model { field: value, … }`. Every required field without a default must be given.",
    ),
    (
        "update",
        "`update Model set { field: value, … } where condition`. In `set` and `where` a bare name is a variable when one exists, else a field of `Model`.",
    ),
    ("delete", "`delete Model where condition`."),
    (
        "set",
        "The new values of an `update`: `set { field: value, … }`.",
    ),
    (
        "where",
        "A condition over the queried model. It must use one of the model's fields; write `Model.field` for a field that shares a variable's name.",
    ),
    (
        "before",
        "Runs before the row is written. The trigger may change `new`.",
    ),
    (
        "after",
        "Runs after the row is written. The trigger cannot change `new`.",
    ),
    ("on", "The model a trigger watches."),
    (
        "when",
        "A condition on `old` and `new` tested before the trigger runs. It cannot query a model.",
    ),
    (
        "new",
        "The row as it will be written, on insert and update. A trigger that runs only on delete has none.",
    ),
    (
        "old",
        "The row as it was, on update and delete. A trigger that runs only on insert has none.",
    ),
    (
        "null",
        "No value. `x == null` asks whether `x` is null; other comparisons with null are unknown, as in SQL.",
    ),
    ("true", "Bool."),
    ("false", "Bool."),
    (
        "one",
        "`one(Model where …)`: the first matching row in primary key order, or null. Only in `let`.",
    ),
    ("count", "`count(Model where …)`: how many rows match. Int."),
    (
        "exists",
        "`exists(Model where …)`: whether any row matches. Bool.",
    ),
    (
        "sum",
        "`sum(Model.field where …)`: the sum over matching rows, or null when none match.",
    ),
    (
        "min",
        "`min(Model.field where …)`: the smallest value, or null when no row matches.",
    ),
    (
        "max",
        "`max(Model.field where …)`: the largest value, or null when no row matches.",
    ),
    (
        "avg",
        "`avg(Model.field where …)`: the average, or null when no row matches. Float for Int fields.",
    ),
    (
        "now",
        "`now()`: the current timestamp (the transaction's start on PostgreSQL).",
    ),
    (
        "coalesce",
        "`coalesce(a, b, …)`: the first value that is not null.",
    ),
    ("length", "`length(text)`: the number of characters. Int."),
    ("lower", "`lower(text)`: the text in lower case."),
    ("upper", "`upper(text)`: the text in upper case."),
    ("abs", "`abs(number)`: the absolute value."),
    (
        "round",
        "`round(number)`: rounded to the nearest whole value.",
    ),
    ("concat", "`concat(a, b, …)`: the texts joined."),
];
const SETTINGS: [(&str, &str); 3] = [
    (
        "provider",
        "Generator setting: `typescript`, `go` or `rust`. The generator's name when absent.",
    ),
    (
        "output",
        "Generator setting: the directory the client is written into, relative to this schema file.",
    ),
    (
        "package",
        "Generator setting for Go: the package name of the generated client. `db` when absent.",
    ),
];
const STATEMENTS: [&str; 8] = [
    "let", "if", "for", "return", "raise", "insert", "update", "delete",
];
const BUILTINS: [&str; 14] = [
    "now", "coalesce", "length", "lower", "upper", "abs", "round", "concat", "count", "exists",
    "sum", "min", "max", "avg",
];

fn word(text: &str) -> Option<&'static str> {
    WORDS
        .iter()
        .find(|(name, _)| *name == text)
        .map(|(_, doc)| *doc)
}

/// The model block named `name`.
fn model<'d, 'a>(document: &'d Document<'a>, name: &str) -> Option<&'d Block<'a>> {
    document
        .blocks
        .iter()
        .find(|b| (b.model || b.typed) && b.name.text == name)
}

/// A field as its declaration line reads, with the model it belongs to.
fn field_text(document: &Document, block: &Block, field: &str) -> Option<String> {
    let (name, _) = block.fields.iter().find(|(name, _)| name.text == field)?;
    let line = document.lines.get(name.line)?.trim();
    let kind = if block.model { "model" } else { "type" };
    Some(format!(
        "```udb\n{line}\n```\nfield of {kind} `{}`",
        block.name.text
    ))
}

/// The model `object` stands for inside `routine`: the trigger's for `new` and `old`, a
/// model by name, or the model a row variable holds.
fn object_model<'a>(
    document: &Document<'a>,
    routine: Option<&Routine<'a>>,
    object: &str,
) -> Option<String> {
    match (object, routine) {
        ("new" | "old", Some(routine)) => routine.model.map(str::to_string),
        _ if model(document, object).is_some() => Some(object.to_string()),
        (_, Some(routine)) => routine
            .names
            .iter()
            .find(|(name, _)| *name == object)
            .and_then(|(_, row)| row.map(str::to_string)),
        _ => None,
    }
}

/// Hover text for the name at token index `i`, when it is about a routine, a generator, a
/// field or a keyword.
pub(super) fn hover(document: &Document, i: usize) -> Option<String> {
    let code = &document.code;
    let token = code[i];
    let previous = i.checked_sub(1).map(|j| code[j].text);
    let routine = document
        .routines
        .iter()
        .find(|r| (r.start..=r.end).contains(&token.line));
    let generator = document
        .generators
        .iter()
        .find(|g| (g.start..=g.end).contains(&token.line));
    // `object.field`: a field of the model the object stands for.
    if previous == Some(".")
        && let Some(object) = i.checked_sub(2).map(|j| code[j].text)
        && let Some(found) = object_model(document, routine, object)
    {
        return model(document, &found).and_then(|block| field_text(document, block, token.text));
    }
    if let Some(found) = document.routines.iter().find(|r| r.name.text == token.text) {
        return Some(format!(
            "```udb\n{}\n```\n{}",
            found.header,
            word(found.kind).unwrap_or("")
        ));
    }
    if let Some(found) = document
        .generators
        .iter()
        .find(|g| g.name.text == token.text)
    {
        let lines = document
            .lines
            .get(found.start..=found.end)
            .unwrap_or_default()
            .join("\n");
        return Some(format!("```udb\n{lines}\n```"));
    }
    if generator.is_some() {
        return SETTINGS
            .iter()
            .find(|(name, _)| *name == token.text)
            .map(|(_, doc)| doc.to_string());
    }
    if let Some(routine) = routine {
        // A variable or parameter: what it holds.
        if let Some((name, row)) = routine.names.iter().find(|(name, _)| *name == token.text) {
            let holds = row.map_or("a value".to_string(), |m| format!("a row of `{m}`"));
            return Some(format!("`{name}` — {holds}, in `{}`", routine.name.text));
        }
        return word(token.text).map(str::to_string);
    }
    // In a model or type: one of its fields, wherever it is named.
    if let Some(block) = document.blocks.iter().find(|b| {
        (b.model || b.typed)
            && (b.name.line..=b.end).contains(&token.line)
            && b.name.text != token.text
    }) && let Some(text) = field_text(document, block, token.text)
    {
        return Some(text);
    }
    let top = matches!(
        token.text,
        "model" | "enum" | "type" | "generator" | "function" | "procedure" | "trigger"
    );
    top.then(|| word(token.text)).flatten().map(str::to_string)
}

/// Where a routine named `name` is declared.
pub(super) fn definition<'a>(document: &Document<'a>, name: &str) -> Option<Token<'a>> {
    let routine = document
        .routines
        .iter()
        .find(|r| r.name.text == name)
        .map(|r| r.name);
    routine.or_else(|| {
        document
            .generators
            .iter()
            .find(|g| g.name.text == name)
            .map(|g| g.name)
    })
}

pub(super) fn top_level() -> Vec<Entry> {
    vec![
        Entry {
            label: "function".into(),
            kind: KEYWORD,
            insert: Some("function ${1:name}(${2:id}: ${3:Int}): ${4:Int} {\n  $0\n}".into()),
            doc: "A routine that returns a value. Runs on PostgreSQL.",
        },
        Entry {
            label: "procedure".into(),
            kind: KEYWORD,
            insert: Some("procedure ${1:name}(${2:id}: ${3:Int}) {\n  $0\n}".into()),
            doc: "A routine that changes data and returns nothing. Runs on PostgreSQL.",
        },
        Entry {
            label: "trigger".into(),
            kind: KEYWORD,
            insert: Some(
                "trigger ${1:name} ${2:before} ${3:update} on ${4:Model} {\n  $0\n}".into(),
            ),
            doc: "Runs once per changed row of a model. Runs on PostgreSQL.",
        },
        Entry {
            label: "generator".into(),
            kind: KEYWORD,
            insert: Some("generator ${1:typescript} {\n  output \"${2:./client}\"\n}".into()),
            doc: "A client `udb generate` writes, and where.",
        },
    ]
}

/// Completion inside a generator block, or `None` when `line` is not in one.
pub(super) fn in_generator(document: &Document, line: usize) -> Option<Vec<Entry>> {
    document
        .generators
        .iter()
        .find(|g| g.start < line && line <= g.end)?;
    let settings = SETTINGS.iter().map(|(name, doc)| Entry {
        label: name.to_string(),
        kind: PROPERTY,
        insert: Some(format!("{name} \"$1\"")),
        doc,
    });
    Some(settings.collect())
}

/// Completion inside a routine's body, or `None` when the cursor is not in one. `before`
/// holds the tokens before the cursor, the word being typed removed.
pub(super) fn in_routine(document: &Document, before: &[Token], line: usize) -> Option<Vec<Entry>> {
    let routine = document
        .routines
        .iter()
        .find(|r| r.start < line && line <= r.end)?;
    let fields = |name: &str| {
        model(document, name)
            // Relation fields hold no value a routine can read.
            .map(|block| {
                let scalar = |ty: &Option<Token>| {
                    ty.is_none_or(|ty| model(document, ty.text).is_none_or(|b| !b.model))
                };
                entries(
                    block
                        .fields
                        .iter()
                        .filter(|(_, ty)| scalar(ty))
                        .map(|(name, _)| name.text),
                    FIELD,
                )
            })
            .unwrap_or_default()
    };
    // After `object.`: the fields of the model it stands for.
    if before.last().is_some_and(|t| t.text == ".") {
        let object = before.len().checked_sub(2).map_or("", |j| before[j].text);
        return Some(
            object_model(document, Some(routine), object)
                .map(|m| fields(&m))
                .unwrap_or_default(),
        );
    }
    let last = before.last().map_or("", |t| t.text);
    // After a keyword that names a model: the models.
    if matches!(last, "insert" | "update" | "delete" | "in" | "on")
        || (last == "("
            && before.len() > 1
            && matches!(before[before.len() - 2].text, "count" | "exists" | "one"))
    {
        return Some(entries(
            document
                .blocks
                .iter()
                .filter(|b| b.model)
                .map(|b| b.name.text),
            CLASS,
        ));
    }
    let mut out: Vec<Entry> = STATEMENTS
        .iter()
        .chain(["else", "where", "set", "null", "true", "false", "one"].iter())
        .map(|w| Entry {
            label: w.to_string(),
            kind: KEYWORD,
            insert: None,
            doc: word(w).unwrap_or(""),
        })
        .collect();
    out.extend(BUILTINS.iter().map(|name| Entry {
        label: name.to_string(),
        kind: FUNCTION,
        insert: Some(format!("{name}($1)")),
        doc: word(name).unwrap_or(""),
    }));
    out.extend(
        document
            .routines
            .iter()
            .filter(|r| r.kind != "trigger")
            .map(|r| Entry {
                label: r.name.text.to_string(),
                kind: FUNCTION,
                insert: Some(format!("{}($1)", r.name.text)),
                doc: "",
            }),
    );
    if routine.kind == "trigger" {
        out.extend(entries(["new", "old"], VARIABLE));
    }
    out.extend(entries(
        routine.names.iter().map(|(name, _)| *name),
        VARIABLE,
    ));
    out.extend(entries(
        document
            .blocks
            .iter()
            .filter(|b| b.model)
            .map(|b| b.name.text),
        CLASS,
    ));
    Some(out)
}
