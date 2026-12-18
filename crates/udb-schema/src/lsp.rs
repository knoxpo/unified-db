//! Editor support: a comment-preserving formatter and a language server.
//!
//! Diagnostics and formatting go through [`parse`], so an editor cannot disagree with
//! `schema validate`. Completion, hover, definition and the outline have to work on text
//! that does not parse (the normal state while typing), so they use a lexer that never
//! fails and a scan that only looks for declarations.
use crate::{MAX_SOURCE_BYTES, Result, SCALARS, parse};
use serde_json::{Value as Json, json};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ident,
    Str,
    Num,
    Sym,
    AtAt,
    Comment,
    /// An operator of the routine language: `.`, `=`, `==`, `&&`, ….
    Op,
}
/// `line` and `col` are zero-based; `col` counts characters, as the parser's positions do.
#[derive(Debug, Clone, Copy)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    line: usize,
    col: usize,
}
impl Token<'_> {
    fn end(&self) -> usize {
        self.col + self.text.chars().count()
    }
}

fn number_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let digits = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let mut i = digits(1);
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i = digits(i + 1);
    }
    let sign = usize::from(matches!(bytes.get(i + 1), Some(b'-' | b'+')));
    if bytes.get(i) == Some(&b'e') && bytes.get(i + 1 + sign).is_some_and(u8::is_ascii_digit) {
        i = digits(i + 1 + sign);
    }
    i
}
/// Through the closing quote, or up to the end of the line when there is none.
fn string_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return i + 1,
            b'\n' => return i,
            b'\\' if matches!(bytes.get(i + 1), Some(b'"' | b'\\')) => i += 2,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// The parser's token rules without its errors: characters it would reject are skipped.
fn lex(source: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0, 0, 0);
    while let Some(c) = source[i..].chars().next() {
        let rest = &source[i..];
        let (kind, len) = if c == '\n' {
            (i, line, col) = (i + 1, line + 1, 0);
            continue;
        } else if rest.starts_with("//") {
            (Kind::Comment, rest.find('\n').unwrap_or(rest.len()))
        } else if c.is_ascii_alphabetic() || c == '_' {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
            (Kind::Ident, end.unwrap_or(rest.len()))
        } else if c.is_ascii_digit()
            || (c == '-' && rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
        {
            (Kind::Num, number_len(rest))
        } else if c == '"' {
            (Kind::Str, string_len(rest))
        } else if rest.starts_with("@@") {
            (Kind::AtAt, 2)
        } else if "{}()[],:?@".contains(c) {
            (Kind::Sym, 1)
        } else if let Some(op) = crate::logic::operator(&rest.chars().take(2).collect::<Vec<_>>()) {
            (Kind::Op, op.len())
        } else {
            (i, col) = (i + c.len_utf8(), col + 1);
            continue;
        };
        let text = &rest[..len];
        out.push(Token {
            kind,
            text,
            line,
            col,
        });
        (i, col) = (i + len, col + text.chars().count());
    }
    out
}

fn join(tokens: &[Token]) -> String {
    let mut out = String::new();
    for (i, token) in tokens.iter().enumerate() {
        if i > 0 {
            let previous = &tokens[i - 1];
            let tight = matches!(token.text, "," | ")" | "]" | "?" | ":" | "(" | ".")
                || matches!(previous.text, "(" | "[" | "@" | "@@" | ".")
                || (token.text == "["
                    && (previous.kind == Kind::Ident || matches!(previous.text, "]" | ")")));
            if !tight {
                out.push(' ');
            }
        }
        out += token.text;
    }
    out
}

/// Lays a schema file out one declaration per line with two-space indentation, keeping
/// comments, declaration order and at most one blank line between neighbours. Only spacing
/// changes, so the result parses to the same schema. A file that does not parse is an error.
pub fn format(source: &str) -> Result<String> {
    checked(source, &parse)
}

/// [`format`] for the text of the file at `path`, whose imports are read relative to it.
pub fn format_at(source: &str, path: &std::path::Path) -> Result<String> {
    checked(source, &|text| crate::parse_at(text, path))
}

/// The layout of a file that parses with `parse`. Routines are re-indented and re-spaced;
/// should that ever give a file that parses to anything else, they are kept as written.
fn checked(source: &str, parse: &dyn Fn(&str) -> Result<crate::Schema>) -> Result<String> {
    let schema = parse(source)?;
    let formatted = laid_out(source, true);
    if parse(&formatted).ok().as_ref() == Some(&schema) {
        return Ok(formatted);
    }
    // Only spacing may change: a layout that would change the schema is not written.
    let plain = laid_out(source, false);
    match parse(&plain).ok().as_ref() == Some(&schema) {
        true => Ok(plain),
        false => Ok(source.to_string()),
    }
}

/// A routine with each line indented two spaces per open brace and its tokens spaced the
/// usual way. Line breaks and comments stay where they are.
fn format_routine(text: &str) -> String {
    let tokens = lex(text);
    let keyword = |t: &str| matches!(t, "if" | "for" | "when" | "while" | "return");
    let mut out = Vec::new();
    let (mut depth, mut blank) = (0usize, false);
    let last_line = tokens.last().map_or(0, |t| t.line);
    for line in 0..=last_line {
        let on_line: Vec<&Token> = tokens.iter().filter(|t| t.line == line).collect();
        let Some(first) = on_line.first() else {
            // At most one empty line in a row, and none right after an opening brace.
            blank = !out.is_empty() && !out.last().is_some_and(|l: &String| l.ends_with('{'));
            continue;
        };
        let code: Vec<&Token> = on_line
            .iter()
            .copied()
            .filter(|t| t.kind != Kind::Comment)
            .collect();
        let indent = depth.saturating_sub(usize::from(first.text == "}"));
        let mut text = String::new();
        for (i, token) in code.iter().enumerate() {
            let previous = i.checked_sub(1).map(|j| code[j]);
            let before = i.checked_sub(2).map(|j| code[j]);
            let space = match (previous, token.text) {
                (None, _) => false,
                (_, "," | ")" | "]" | ";" | "." | ":" | ".." | "?") => false,
                (Some(p), _) if matches!(p.text, "(" | "[" | "." | ".." | "!" | "@") => false,
                // A unary minus: after an operator, an opening bracket, a comma or `return`.
                (Some(p), _)
                    if p.text == "-"
                        && before.is_none_or(|b| {
                            matches!(b.kind, Kind::Op)
                                || matches!(b.text, "(" | "[" | "," | ":" | "return" | "{")
                        }) =>
                {
                    false
                }
                // A call: no space between the name and its arguments.
                (Some(p), "(" | "[") => p.kind != Kind::Ident || keyword(p.text),
                _ => true,
            };
            if space {
                text.push(' ');
            }
            // `a-1` lexes as `a` and the number `-1`; after a value it is a subtraction.
            let value = previous.is_some_and(|p| {
                matches!(p.kind, Kind::Ident | Kind::Num) || matches!(p.text, ")" | "]")
            });
            match token.text.strip_prefix('-') {
                Some(rest)
                    if token.kind == Kind::Num
                        && value
                        && !keyword(previous.map_or("", |p| p.text)) =>
                {
                    text += "- ";
                    text += rest;
                }
                _ => text += token.text,
            }
        }
        for token in on_line.iter().filter(|t| t.kind == Kind::Comment) {
            if !text.is_empty() {
                text.push(' ');
            }
            text += token.text.trim_end();
        }
        if blank && first.text != "}" {
            out.push(String::new());
        }
        blank = false;
        out.push(format!("{}{text}", "  ".repeat(indent)));
        for token in &code {
            match token.text {
                "{" => depth += 1,
                "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    out.join("\n")
}

/// The layout of a file known to parse. With `routines`, routine bodies are formatted too.
fn laid_out(source: &str, routines: bool) -> String {
    // A routine (function, procedure, trigger) is laid out on its own: its body has
    // nested blocks the declaration layout does not know. Each is swapped for an empty
    // stand-in declaration, the rest is laid out, and the routine's text is put back.
    let tokens: Vec<Token> = lex(source)
        .into_iter()
        .filter(|t| t.kind != Kind::Comment)
        .collect();
    let offset = |token: &Token| token.text.as_ptr() as usize - source.as_ptr() as usize;
    let (mut spans, mut depth, mut i) = (Vec::new(), 0usize, 0);
    while i < tokens.len() {
        let token = &tokens[i];
        // `import { … } from "path"` is kept as written too, up to its path.
        if depth == 0 && token.kind == Kind::Ident && token.text == "import" {
            let start = offset(token);
            while i < tokens.len() && tokens[i].kind != Kind::Str {
                i += 1;
            }
            if let Some(path) = tokens.get(i) {
                spans.push((start, offset(path) + path.text.len()));
            }
            i += 1;
            continue;
        }
        // `role name inherits a, b`: one line, spaced as a routine line is.
        if depth == 0 && token.kind == Kind::Ident && token.text == "role" {
            let start = offset(token);
            i += 1;
            let mut end = tokens.get(i).map_or(start, |t| offset(t) + t.text.len());
            if tokens.get(i + 1).is_some_and(|t| t.text == "inherits") {
                i += 2;
                while let Some(t) = tokens.get(i) {
                    end = offset(t) + t.text.len();
                    if tokens.get(i + 1).is_none_or(|n| n.text != ",") {
                        break;
                    }
                    i += 2;
                }
            }
            spans.push((start, end));
            i += 1;
            continue;
        }
        // A datasource with a `cluster` block has blocks inside blocks, as a routine has,
        // and is laid out the same way.
        let clustered = depth == 0 && token.text == "datasource" && {
            let mut inner = 0usize;
            let mut found = false;
            for t in &tokens[i..] {
                match t.text {
                    "{" => inner += 1,
                    "}" if inner <= 1 => break,
                    "}" => inner -= 1,
                    "cluster" if inner == 1 => found = true,
                    _ => {}
                }
            }
            found
        };
        // A routine starts at its attribute when it has one: `@action` before `fn`.
        let routine = clustered
            || depth == 0
                && (token.text == "@"
                    || (token.kind == Kind::Ident
                        && matches!(
                            token.text,
                            "fn" | "function" | "procedure" | "trigger" | "action" | "policy"
                        )));
        if routine {
            let start = offset(token);
            while i < tokens.len() && tokens[i].text != "{" {
                i += 1;
            }
            let mut inner = 0usize;
            while let Some(t) = tokens.get(i) {
                inner = match t.text {
                    "{" => inner + 1,
                    "}" => inner - 1,
                    _ => inner,
                };
                i += 1;
                if inner == 0 {
                    spans.push((start, offset(t) + 1));
                    break;
                }
            }
            continue;
        }
        depth = match token.text {
            "{" => depth + 1,
            "}" => depth.saturating_sub(1),
            _ => depth,
        };
        i += 1;
    }
    if spans.is_empty() {
        return layout(source);
    }
    let stand_in = |n: usize| format!("enum __udb_routine_{n} {{\n}}\n");
    let (mut without, mut at) = (String::new(), 0);
    for (n, (start, end)) in spans.iter().enumerate() {
        without += &source[at..*start];
        without += &stand_in(n);
        at = *end;
    }
    without += &source[at..];
    let mut out = layout(&without);
    for (n, (start, end)) in spans.iter().enumerate() {
        let text = &source[*start..*end];
        let routine = routines && !text.starts_with("import");
        let text = if routine {
            format_routine(text)
        } else {
            text.to_string()
        };
        out = out.replace(&stand_in(n), &format!("{text}\n"));
    }
    // The stand-ins are blocks, which get a blank line between them; imports stay together.
    let lines: Vec<&str> = out.split('\n').collect();
    let mut kept = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let import = |l: Option<&&str>| {
            l.is_some_and(|l| l.starts_with("import ") || l.starts_with("role "))
        };
        if line.is_empty() && i > 0 && import(lines.get(i - 1)) && import(lines.get(i + 1)) {
            continue;
        }
        kept.push(*line);
    }
    kept.join("\n")
}

/// The layout of a file that holds no routines and is known to parse.
fn layout(source: &str) -> String {
    let (mut code, mut comments) = (Vec::new(), Vec::new());
    for token in lex(source) {
        if token.kind == Kind::Comment {
            comments.push((code.len(), token));
        } else {
            code.push(token);
        }
    }
    // After a name: an optional parenthesised argument list.
    let group = |mut p: usize| {
        if code.get(p).is_none_or(|t| t.text != "(") {
            return p;
        }
        let mut depth = 0usize;
        while let Some(token) = code.get(p) {
            match token.text {
                "(" | "[" => depth += 1,
                ")" | "]" => depth = depth.saturating_sub(1),
                _ => {}
            }
            p += 1;
            if depth == 0 {
                break;
            }
        }
        p
    };
    // Output lines as token ranges with their indentation, and for a field line where its
    // name and its type end, so the three can be laid out in columns. The parse above
    // accepted the file, so the shapes below are the only ones present.
    // (start, end, depth, field columns: name end and type end)
    type Line = (usize, usize, usize, Option<(usize, usize)>);
    let mut lines: Vec<Line> = Vec::new();
    let mut p = 0;
    while p < code.len() {
        let model = code[p].text != "enum";
        // `model Name {`, `auth {` without a name, or `auth from Model {` whose lines are
        // `name = field`.
        let identity = code[p].text == "auth" && code.get(p + 1).is_some_and(|t| t.text == "from");
        // `model Name in source {` has two more tokens than `model Name {`.
        let placed = code[p].text == "model" && code.get(p + 2).is_some_and(|t| t.text == "in");
        let header = match (code[p].text, identity) {
            ("auth", true) => 4,
            ("auth", false) => 2,
            _ if placed => 5,
            _ => 3,
        };
        lines.push((p, (p + header).min(code.len()), 0, None));
        p += header;
        while code.get(p).is_some_and(|t| t.text != "}") {
            let start = p;
            let mut columns = None;
            if !model {
                p += 1;
            } else if identity {
                columns = Some((p + 1, (p + 3).min(code.len())));
                p += 3;
            } else if code[p].kind == Kind::AtAt {
                p = group(p + 2);
            } else {
                // A field's name is one token; a type's `[key]` line starts with three.
                let name = if code[p].text == "[" { 3 } else { 1 };
                p = group(p + name + 1);
                // `[]` and `?` after the type; a `[` with a name after it is the next line.
                loop {
                    match code.get(p).map(|t| t.text) {
                        Some("?") => p += 1,
                        Some("[") if code.get(p + 1).is_some_and(|t| t.text == "]") => p += 2,
                        _ => break,
                    }
                }
                columns = Some((start + name, p.min(code.len())));
                while code.get(p).is_some_and(|t| t.text == "@") {
                    p = group(p + 2);
                }
            }
            lines.push((start, p.min(code.len()), 1, columns));
        }
        if p < code.len() {
            lines.push((p, p + 1, 0, None));
        }
        p += 1;
    }

    struct Item {
        first: usize,
        last: usize,
        text: String,
        indent: usize,
        open: bool,
        close: bool,
        /// A field's name, type and attributes, aligned with its neighbours when written.
        columns: Option<[String; 3]>,
        /// A comment at the end of the line.
        trailing: String,
        comment: bool,
    }
    let comment = |token: &Token, indent: usize| Item {
        first: token.line,
        last: token.line,
        text: token.text.trim_end().to_string(),
        indent,
        open: false,
        close: false,
        columns: None,
        trailing: String::new(),
        comment: true,
    };
    let mut items = Vec::new();
    let (mut c, mut inside) = (0, false);
    for &(a, b, indent, split) in &lines {
        // Comments before the line, and any inside it, go on their own lines above it.
        while c < comments.len() && comments[c].0 < b {
            let mut item = comment(&comments[c].1, usize::from(inside));
            if comments[c].0 > a {
                (item.first, item.last) = (code[a].line, code[a].line);
            }
            items.push(item);
            c += 1;
        }
        let mut trailing = String::new();
        while c < comments.len() && comments[c].0 == b && comments[c].1.line == code[b - 1].line {
            trailing = format!("{trailing} {}", comments[c].1.text.trim_end());
            c += 1;
        }
        let close = indent == 0 && code[a].text == "}";
        items.push(Item {
            first: code[a].line,
            last: code[b - 1].line,
            text: join(&code[a..b]),
            indent,
            open: indent == 0 && !close,
            close,
            columns: split.map(|(name, ty)| {
                [
                    join(&code[a..name]),
                    join(&code[name..ty]),
                    join(&code[ty..b]),
                ]
            }),
            trailing: trailing.trim_start().to_string(),
            comment: false,
        });
        if indent == 0 {
            inside = !close;
        }
    }
    items.extend(comments[c..].iter().map(|(_, token)| comment(token, 0)));

    // Where a blank line goes: between top-level declarations, and where the source had one.
    let blank: Vec<bool> = (0..items.len())
        .map(|i| {
            let (item, previous) = (&items[i], i.checked_sub(1).map(|j| &items[j]));
            previous.is_some_and(|p| {
                !item.close
                    && !p.open
                    && ((item.indent == 0 && p.close) || item.first.saturating_sub(p.last) > 1)
            })
        })
        .collect();
    // Columns, as Prisma lays them out: within a run of field lines that no blank line or
    // `@@` line interrupts (comments do not), names and types are padded to one width.
    let mut widths: Vec<Option<(usize, usize)>> = vec![None; items.len()];
    let mut i = 0;
    while i < items.len() {
        if items[i].columns.is_none() {
            i += 1;
            continue;
        }
        let mut run = vec![i];
        let mut j = i + 1;
        while j < items.len() && !blank[j] && (items[j].columns.is_some() || items[j].comment) {
            if items[j].columns.is_some() {
                run.push(j);
            }
            j += 1;
        }
        let width = |k: usize| {
            run.iter()
                .filter_map(|&r| items[r].columns.as_ref())
                .map(|c| c[k].chars().count())
                .max()
                .unwrap_or(0)
        };
        let (name, ty) = (width(0), width(1));
        for &r in &run {
            widths[r] = Some((name, ty));
        }
        i = j;
    }

    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        if blank[i] {
            out.push('\n');
        }
        out += &"  ".repeat(item.indent);
        let mut line = match (&item.columns, widths[i]) {
            (Some([name, ty, attributes]), Some((name_width, ty_width))) => {
                let mut line = format!("{name:<name_width$} {ty:<ty_width$} {attributes}");
                line.truncate(line.trim_end().len());
                line
            }
            _ => item.text.clone(),
        };
        if !item.trailing.is_empty() {
            line = format!("{line} {}", item.trailing);
        }
        out += &line;
        out.push('\n');
    }
    out
}

struct Attribute {
    name: &'static str,
    /// `@@name` on a model rather than `@name` on a field.
    model: bool,
    /// What completion inserts after the `@`, in LSP snippet syntax.
    snippet: &'static str,
    /// Named arguments.
    args: &'static [&'static str],
    doc: &'static str,
}
const fn attribute(
    name: &'static str,
    model: bool,
    snippet: &'static str,
    args: &'static [&'static str],
    doc: &'static str,
) -> Attribute {
    Attribute {
        name,
        model,
        snippet,
        args,
        doc,
    }
}
const ATTRIBUTES: [Attribute; 28] = [
    attribute(
        "generated",
        true,
        "generated(column: \"$1\", type: \"$2\", sql: \"$3\")",
        &["column", "type", "sql"],
        "A stored generated column the database computes from this model's columns and the model does not expose, such as a `tsvector` for full-text search.",
    ),
    attribute(
        "updatedAt",
        false,
        "updatedAt",
        &[],
        "The database sets this Timestamp to now() on every update of the row.",
    ),
    attribute(
        "paging",
        true,
        "paging(${1|cursor,offset|})",
        &["max"],
        "How a client pages this model's queries; a model in a `redis` datasource only. \
         `cursor`: `findPage` gives a page and the cursor of the next, and reads only that \
         page. `offset`: `skip` on `findMany`, where `skip + take` is at most `max` (1000). \
         Both may be given; without the attribute a query takes `take` alone.",
    ),
    attribute(
        "ttl",
        true,
        "ttl($1)",
        &[],
        "A row is removed this many seconds after it was last written; a model in a `redis` \
         datasource only. A client can change one row's time with `expire`.",
    ),
    attribute(
        "allow",
        true,
        "allow(${1:read}, ${2:role}${3:, where: $4})",
        &["where", "check"],
        "Lets roles read, create, update or delete rows (`all` for every operation). `where` limits \
         the existing rows they see, update or delete; `check` limits the rows they create or leave \
         after an update. Conditions name this model's fields and `auth.` values. Rules add up; \
         a role with no rule on a model cannot touch it. PostgreSQL only: row-level security.",
    ),
    attribute(
        "deny",
        false,
        "deny(${1:read}, ${2:role})",
        &[],
        "Hides this column from roles (`read`) or keeps them from changing it (`update`), even where \
         a rule lets them at the row. PostgreSQL only: column privileges.",
    ),
    attribute("id", false, "id", &[], "Single-field primary key."),
    attribute(
        "unique",
        false,
        "unique",
        &[],
        "Unique constraint on this field.",
    ),
    attribute(
        "default",
        false,
        "default($1)",
        &["sql", "sequence", "start", "step"],
        "The column's value when a create leaves it out: `uuid()`, `now()`, a literal, a \
         function of the schema, `autoincrement()`, `sequence: \"name\", start: n, step: n`, \
         or `sql: \"expression\"`. On PostgreSQL it is the column's DEFAULT.",
    ),
    attribute(
        "map",
        false,
        "map(\"$1\")",
        &[],
        "Column name when it differs from the field name.",
    ),
    attribute(
        "was",
        false,
        "was(\"$1\")",
        &[],
        "The column's earlier name; a push renames it instead of dropping and adding.",
    ),
    attribute(
        "db",
        false,
        "db(${1:Int32})",
        &[],
        "A narrower PostgreSQL storage: `Int32` or `Int16` for an Int, `Float32` for a Float, `NoTimeZone` for a Timestamp.",
    ),
    attribute(
        "relation",
        false,
        "relation(fields: [$1], references: [$2])",
        &["fields", "references", "onDelete"],
        "Foreign key on this model: `fields` here point at `references` on the target, which \
         must be its primary key or a unique set. An optional first string names the relation. \
         `onDelete` is `Restrict` (default), `Cascade` or `SetNull`.",
    ),
    attribute(
        "edge",
        false,
        "edge($1)",
        &["fields", "references", "onDelete"],
        "A graph edge, queried by traversal rather than by join. On an edge model, two fields name \
         its ends: `follower Customer @edge(from, fields: [followerId], references: [id])` and \
         one `@edge(to, …)`; `references` is the end's primary key, `onDelete` is `Restrict` \
         (default) or `Cascade` and the same on both ends. On another model, \
         `following Customer[] @edge(Follows.followee)` lists the records one edge away, \
         walking towards that end; clients reach further with a hop count.",
    ),
    attribute("id", true, "id([$1])", &[], "Composite primary key."),
    attribute(
        "tenant",
        true,
        "tenant",
        &[],
        "One copy of this table per tenant, in schema `t_<tenant>`; PostgreSQL only. \
         `udb push FILE --tenant acme` makes or updates tenant acme, `--all-tenants` every tenant. \
         Clients name tenant tables without a schema, so a connection set to a tenant \
         (`search_path` `t_acme, public`) reads and writes that tenant only. A tenant model may \
         refer to shared models; a shared model cannot hold a key into a tenant model.",
    ),
    attribute(
        "shard",
        true,
        "shard(key: $1)",
        &["key"],
        "Spreads the table over the nodes of a Citus cluster; PostgreSQL with the citus \
         extension only. `key: customerId` makes a distributed table, split by a hash of that \
         field; `reference` copies a small table whole to every node. The primary key and every \
         unique constraint must include the key, and a relation between distributed tables \
         joins key to key, so related rows share a node. Queries that filter on the key reach \
         one node.",
    ),
    attribute(
        "partition",
        true,
        "partition(range: $1, every: ${2:month})",
        &[
            "range", "list", "hash", "every", "ahead", "keep", "values", "count",
        ],
        "Stores the table in pieces by one field; PostgreSQL only. \
         `range: placedAt, every: month, ahead: 3, keep: 24` makes one piece per day, month or \
         year of a Timestamp or Date field, `ahead` periods in advance, and `udb partitions` \
         drops pieces older than `keep`. `list: region, values: [eu: [\"de\", \"fr\"]]` makes one \
         piece per group of values, and a default piece for the rest. `hash: id, count: 16` \
         spreads rows evenly. The primary key and every unique constraint must include the \
         field. Queries that filter on the field read only the pieces they need.",
    ),
    attribute(
        "unique",
        true,
        "unique([$1])",
        &[],
        "Unique constraint over several fields.",
    ),
    attribute(
        "index",
        true,
        "index([$1])",
        &["name", "unique", "type", "ops", "where", "expressions"],
        "Index; ordered (Btree) unless `type` says otherwise. `where: \"SQL\"` makes it partial, `ops` sets operator classes, `expressions` indexes SQL expressions instead of fields. The default name is `<collection>_<columns>_idx`.",
    ),
    attribute(
        "jsonIndex",
        true,
        "jsonIndex($1, \"\\$.$2\", type: ${3:Text})",
        &["type", "name"],
        "Index on one path inside a `Json` field; `type` is `Int`, `Text` or `Bool`.",
    ),
    attribute(
        "search",
        true,
        "search(name: \"$1\", fields: [$2])",
        &[
            "name",
            "fields",
            "k1",
            "b",
            "analyzer",
            "stopWords",
            "stored",
            "facets",
            "sort",
            "rank",
            "ranking",
            "typo",
            "prefix",
            "distinct",
            "limit",
            "highlight",
            "attributeOrder",
            "snippets",
        ],
        "Full-text index over `Text` fields. A field may carry a weight: `fields: [title: 2.0, body]`. \
         Query-time settings: `facets: [status, price: 100]` (a number makes a histogram), \
         `sort: [createdAt: Desc]`, `rank: [likes: Desc]`, `ranking: [Typo, Score]`, `typo: true`, \
         `prefix: Last`, `distinct: field`, `limit: 20`, `highlight: [title]`, \
         `attributeOrder: [title, body]`, `snippets: [body: 30]`.",
    ),
    attribute(
        "map",
        true,
        "map(\"$1\")",
        &[],
        "Collection name when it differs from the model name.",
    ),
    attribute(
        "namespace",
        true,
        "namespace(\"$1\")",
        &[],
        "Namespace of the collection; `public` when absent.",
    ),
    attribute(
        "check",
        true,
        "check(\"$1\")",
        &[],
        "A condition every row satisfies, written as SQL over the column names: `@@check(\"age >= 0\")`.",
    ),
    attribute(
        "storage",
        true,
        "storage(MemoryOnly)",
        &[],
        "`MemoryOnly` keeps the collection out of persistence; `Durable` is the default.",
    ),
    attribute(
        "was",
        true,
        "was(\"$1\")",
        &[],
        "The collection's earlier name in the same namespace; a push renames it.",
    ),
    attribute(
        "vectorIndex",
        true,
        "vectorIndex($1, metric: ${2:cosine}, name: \"$3\")",
        &["metric", "name"],
        "Nearest-neighbour index over a `Vector` field; `metric` is `cosine` (default), `l2` or `ip`. PostgreSQL only.",
    ),
];
/// One entry per name in [`SCALARS`], in the same order.
const TYPES: [(&str, &str); 15] = [
    ("Bool", "Boolean."),
    ("Int", "64-bit signed integer."),
    (
        "Decimal",
        "Exact decimal, written `Decimal(precision, scale)` with precision 1 to 38.",
    ),
    ("Float", "Finite 64-bit floating point number."),
    ("Text", "Unicode text."),
    (
        "Varchar",
        "Text of at most `n` characters, written `Varchar(n)`.",
    ),
    ("Bytes", "Byte string."),
    ("File", "Object-storage file field."),
    ("Uuid", "128-bit identifier."),
    (
        "Timestamp",
        "Instant in microseconds since 1970-01-01 UTC; `Timestamp(p)` keeps p fractional-second digits (0 to 5), rounded by the database.",
    ),
    ("Date", "Calendar date."),
    (
        "Time",
        "Time of day in microseconds; `Time(p)` keeps p fractional-second digits (0 to 5).",
    ),
    ("Interval", "Months plus microseconds."),
    ("Json", "JSON value without a bound schema."),
    (
        "Vector",
        "A list of `n` numbers for nearest-neighbor queries, written `Vector(n)`. PostgreSQL only.",
    ),
];

struct Block<'a> {
    model: bool,
    /// A `type` block: fields like a model's, no attributes.
    typed: bool,
    name: Token<'a>,
    /// Last line seen inside the block.
    end: usize,
    /// Field name and type, or an enum value and nothing.
    fields: Vec<(Token<'a>, Option<Token<'a>>)>,
}

/// Declarations found without parsing. `code` holds no comments.
// ponytail: declarations are recognised by line shape, so a model written on one line
// lists only its first field. Parser error recovery would replace this and also give more
// than one diagnostic per file; add it when single-error linting proves too little.
fn outline<'a>(code: &[Token<'a>]) -> Vec<Block<'a>> {
    // `auth { userId Int }`: fields like a type's, the block named by its keyword.
    let auth = |i: usize| {
        code[i].text == "auth"
            && code
                .get(i + 1)
                .is_some_and(|t| t.text == "{" || t.text == "from")
    };
    // `model Name in source {`: two more tokens before the brace.
    let placed = |i: usize| {
        code[i].text == "model"
            && code.get(i + 2).is_some_and(|t| t.text == "in")
            && code.get(i + 3).is_some_and(|t| t.kind == Kind::Ident)
    };
    let starts = |i: usize| {
        (matches!(code[i].text, "model" | "enum" | "type")
            && code.get(i + 1).is_some_and(|t| t.kind == Kind::Ident)
            && code
                .get(i + 2 + 2 * usize::from(placed(i)))
                .is_some_and(|t| t.text == "{"))
            || auth(i)
    };
    let mut blocks: Vec<Block> = Vec::new();
    let (mut open, mut nest, mut i) = (false, 0usize, 0);
    while i < code.len() {
        let token = code[i];
        let first = i == 0 || code[i - 1].line < token.line;
        // A declaration at the start of a line also ends a block left without its `}`.
        if starts(i) && (!open || first) {
            let named = usize::from(!auth(i));
            blocks.push(Block {
                model: token.text == "model",
                typed: token.text == "type" || named == 0,
                name: code[i + named],
                end: token.line,
                fields: Vec::new(),
            });
            // `auth from Model {` has two more tokens before its brace.
            let from =
                2 * usize::from(code.get(i + 1).is_some_and(|t| t.text == "from") || placed(i));
            (open, nest, i) = (true, 0, i + 2 + named + from);
            continue;
        }
        i += 1;
        let Some(block) = blocks.last_mut().filter(|_| open) else {
            continue;
        };
        block.end = token.line;
        match token.text {
            "(" | "[" => nest += 1,
            ")" | "]" => nest = nest.saturating_sub(1),
            "}" => open = false,
            _ if token.kind != Kind::Ident || nest > 0 => {}
            _ if !block.model && !block.typed => block.fields.push((token, None)),
            _ if first || code[i - 2].text == "{" => {
                let ty = code
                    .get(i)
                    .filter(|t| t.kind == Kind::Ident && t.line == token.line);
                block.fields.push((token, ty.copied()));
                i += usize::from(ty.is_some());
            }
            _ => {}
        }
    }
    blocks
}

const KEYWORD: u8 = 14;
const CLASS: u8 = 7;
const ENUM: u8 = 13;
const STRUCT: u8 = 22;
const ENUM_MEMBER: u8 = 20;
const FIELD: u8 = 5;
const PROPERTY: u8 = 10;
const VALUE: u8 = 12;

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    label: String,
    kind: u8,
    /// LSP snippet to insert when it differs from the label.
    insert: Option<String>,
    doc: &'static str,
}
fn entries<'a>(labels: impl IntoIterator<Item = &'a str>, kind: u8) -> Vec<Entry> {
    labels
        .into_iter()
        .map(|label| Entry {
            label: label.to_string(),
            kind,
            insert: None,
            doc: "",
        })
        .collect()
}
fn attributes(model: bool, prefix: &str) -> Vec<Entry> {
    ATTRIBUTES
        .iter()
        .filter(|a| a.model == model)
        .map(|a| Entry {
            label: format!("{prefix}{}", a.name),
            kind: PROPERTY,
            insert: Some(format!("{prefix}{}", a.snippet)),
            doc: a.doc,
        })
        .collect()
}

/// What `@default(…)` may hold on a field of type `ty`: an enum's values, `now()` on a
/// timestamp, `uuid()` on a Uuid, a literal of the type, and functions without parameters
/// that return the type. A type it cannot place gets every built-in.
fn default_values(
    ty: &str,
    blocks: &[Block],
    document: &Document,
    imported: &[logic::Imported],
) -> Vec<Entry> {
    let value = |label: &str, insert: Option<&str>, doc: &'static str| Entry {
        label: label.to_string(),
        kind: VALUE,
        insert: insert.map(str::to_string),
        doc,
    };
    if let Some(found) = blocks
        .iter()
        .find(|b| !b.model && !b.typed && b.name.text == ty)
    {
        return entries(found.fields.iter().map(|(v, _)| v.text), ENUM_MEMBER);
    }
    if let Some(found) = imported.iter().find(|i| i.kind == "enum" && i.name == ty) {
        return entries(found.values.iter().map(String::as_str), ENUM_MEMBER);
    }
    // Text-like types take a Text function; the language has no other subtypes.
    let fits = |returns: &str| returns == ty || (ty == "Varchar" && returns == "Text");
    let mut out = match ty {
        "Uuid" => vec![value(
            "uuid()",
            None,
            "A random UUID, made by the client on create.",
        )],
        "Timestamp" | "Date" | "Time" => vec![value(
            "now()",
            None,
            "The time of the create, set by the client.",
        )],
        "Bool" => entries(["true", "false"], VALUE),
        "Int" | "Float" | "Decimal" => vec![value("0", None, "A number literal.")],
        "Text" | "Varchar" => vec![value("\"\"", Some("\"$1\""), "A text literal.")],
        _ => entries(["uuid()", "now()", "true", "false"], VALUE),
    };
    let local = document
        .routines
        .iter()
        .filter_map(|r| Some((r.name.text, logic::no_argument_result(&r.header)?)));
    let far = imported
        .iter()
        .filter_map(|i| Some((i.name.as_str(), i.returns.clone()?)));
    for (name, returns) in local.chain(far) {
        if fits(&returns) {
            out.push(Entry {
                label: format!("{name}()"),
                kind: 3,
                insert: None,
                doc: "A function of the schema, run by the database for each new row.",
            });
        }
    }
    out
}

/// What may be written at a zero-based line and character column.
#[cfg(test)]
fn complete(source: &str, line: usize, col: usize) -> Vec<Entry> {
    complete_in(source, None, line, col)
}

/// [`complete`] for the file at `path`, whose imports it can read.
fn complete_in(
    source: &str,
    path: Option<std::path::PathBuf>,
    line: usize,
    col: usize,
) -> Vec<Entry> {
    let all = lex(source);
    let in_text = |t: &Token| match t.kind {
        Kind::Comment => t.col < col,
        Kind::Str => {
            let closed = t.text.len() > 1 && t.text.ends_with('"');
            t.col < col && (col < t.end() || !closed)
        }
        _ => false,
    };
    if all.iter().any(|t| t.line == line && in_text(t)) {
        return Vec::new();
    }
    let code: Vec<Token> = all
        .into_iter()
        .filter(|t| t.kind != Kind::Comment)
        .collect();
    let blocks = outline(&code);
    let mut before: Vec<Token> = code
        .iter()
        .copied()
        .filter(|t| (t.line, t.end()) <= (line, col))
        .collect();
    // A word that ends at the cursor is being typed; the editor filters by it.
    if before.last().is_some_and(|t| {
        matches!(t.kind, Kind::Ident | Kind::Num) && (t.line, t.end()) == (line, col)
    }) {
        before.pop();
    }
    let last = before.last().map_or("", |t| t.text);
    let document = Document::new(source).at(path);
    if let Some(found) = logic::in_import(&document, &before, line) {
        return found;
    }
    if let Some(found) = logic::in_routine(&document, &before, line) {
        return found;
    }
    if let Some(found) = logic::in_generator(&document, line) {
        return found;
    }
    let open = before
        .iter()
        .rposition(|t| t.text == "{")
        .filter(|&open| open > 0 && !before[open..].iter().any(|t| t.text == "}"));
    let Some(open) = open else {
        let on_line: Vec<&str> = before
            .iter()
            .filter(|t| t.line == line)
            .map(|t| t.text)
            .collect();
        // `role a inherits b, c` and `policy name on Model`.
        match on_line.as_slice() {
            ["role", _, "inherits", ..] if matches!(last, "inherits" | ",") => {
                return entries(document.roles.iter().map(|r| r.text), VALUE);
            }
            // `model Name in source`
            ["model", _, "in"] => {
                let sources = document.generators.iter().filter(|g| g.datasource);
                return entries(sources.map(|g| g.name.text), VALUE);
            }
            ["policy", _, "on"] => {
                let models = blocks.iter().filter(|b| b.model).map(|b| b.name.text);
                return entries(models, CLASS);
            }
            _ => {}
        }
        return if on_line.is_empty()
            && (before.is_empty() || last == "}" || before.last().is_some_and(|t| t.line < line))
        {
            vec![
                Entry {
                    label: "model".into(),
                    kind: KEYWORD,
                    insert: Some("model ${1:Name} {\n  ${2:id} ${3:Int} @id\n  $0\n}".into()),
                    doc: "A collection.",
                },
                Entry {
                    label: "type".into(),
                    kind: KEYWORD,
                    insert: Some("type ${1:Name} {\n  ${2:field} ${3:Text}\n  $0\n}".into()),
                    doc: "The shape of a JSON value. A field of this type is a checked `Json` column.",
                },
                Entry {
                    label: "enum".into(),
                    kind: KEYWORD,
                    insert: Some("enum ${1:Name} {\n  $0\n}".into()),
                    doc: "A fixed set of named values.",
                },
            ]
            .into_iter()
            .chain(logic::top_level())
            .chain(access_keywords())
            .collect()
        } else {
            Vec::new()
        };
    };
    if open >= 4 && before[open - 4].text == "policy" {
        let model = before[open - 1].text;
        let fields = blocks
            .iter()
            .find(|b| b.model && b.name.text == model)
            .map(|b| entries(b.fields.iter().map(|(n, _)| n.text), FIELD))
            .unwrap_or_default();
        return policy_line(&document, &before[open + 1..], line, fields);
    }
    // `auth from Model {`: a line is `name = field`; after `=`, the model's columns.
    if open >= 3 && before[open - 3].text == "auth" && before[open - 2].text == "from" {
        let line_tokens: Vec<&str> = before[open + 1..]
            .iter()
            .filter(|t| t.line == line)
            .map(|t| t.text)
            .collect();
        let model = before[open - 1].text;
        return match line_tokens.as_slice() {
            [] => vec![Entry {
                label: "role".into(),
                kind: KEYWORD,
                insert: Some("role = ".into()),
                doc: "The column whose value is the role a request runs as.",
            }],
            [_, "="] => blocks
                .iter()
                .find(|b| b.model && b.name.text == model)
                .map(|b| entries(b.fields.iter().map(|(n, _)| n.text), FIELD))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
    }
    // `model Name in source {`: the name is two tokens further back.
    let placed = open >= 4 && before[open - 2].text == "in" && before[open - 4].text == "model";
    let name = before[open - 1 - 2 * usize::from(placed)];
    if name.text == "auth" && (open == 1 || before[open - 2].line < name.line) {
        let on_line = before[open + 1..].iter().filter(|t| t.line == line).count();
        if on_line != 1 {
            return Vec::new();
        }
        let enums = blocks
            .iter()
            .filter(|b| !b.model && !b.typed)
            .map(|b| b.name.text);
        let mut types = entries(
            SCALARS
                .iter()
                .copied()
                .filter(|s| !matches!(*s, "Json" | "File" | "Vector")),
            KEYWORD,
        );
        types.extend(entries(enums, ENUM));
        return types;
    }
    let Some(block) = blocks
        .iter()
        .find(|b| (b.model || b.typed) && (b.name.line, b.name.col) == (name.line, name.col))
    else {
        return Vec::new();
    };
    let is_model = |name: &str| blocks.iter().any(|b| b.model && b.name.text == name);
    let fields = |block: &Block| {
        let scalars = block
            .fields
            .iter()
            .filter(|(_, ty)| ty.is_none_or(|ty| !is_model(ty.text)));
        entries(scalars.map(|(name, _)| name.text), FIELD)
    };
    let imported = logic::imported(&document);
    let models = || {
        let far = imported
            .iter()
            .filter(|i| i.kind == "model")
            .map(|i| i.name.as_str());
        entries(
            blocks
                .iter()
                .filter(|b| b.model)
                .map(|b| b.name.text)
                .chain(far),
            CLASS,
        )
    };

    let mut stack = Vec::new();
    for (i, token) in before.iter().enumerate().skip(open + 1) {
        match token.text {
            "(" | "[" => stack.push(i),
            ")" | "]" => drop(stack.pop()),
            _ => {}
        }
    }
    let (Some(&outer), Some(&inner)) = (stack.first(), stack.last()) else {
        let on_line: Vec<&Token> = before[open + 1..]
            .iter()
            .filter(|t| t.line == line)
            .collect();
        // Declared here or brought in by an import.
        let declared = |typed: bool, kind: u8| {
            let names = blocks
                .iter()
                .filter(move |b| !b.model && b.typed == typed)
                .map(|b| b.name.text);
            let want = if typed { "type" } else { "enum" };
            let far = imported
                .iter()
                .filter(move |i| i.kind == want)
                .map(|i| i.name.as_str());
            entries(names.chain(far), kind)
        };
        if block.typed {
            // Only what a JSON schema can check.
            return match on_line.as_slice() {
                [first] if first.kind == Kind::Ident => {
                    let mut types = entries(["Bool", "Int", "Float", "Text", "Json"], KEYWORD);
                    types.extend(declared(true, STRUCT));
                    types.extend(declared(false, ENUM));
                    types
                }
                // After the type: the bounds a member may carry.
                [first, _, ..] if first.kind == Kind::Ident => {
                    let prefix = if last == "@" { "" } else { "@" };
                    ["min", "max", "minItems", "maxItems"]
                        .iter()
                        .map(|name| Entry {
                            label: format!("{prefix}{name}"),
                            kind: PROPERTY,
                            insert: Some(format!("{prefix}{name}($1)")),
                            doc: "Bound checked by the database: `@min`/`@max` on Int and Float, `@minItems`/`@maxItems` on lists.",
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
        }
        return match (last, on_line.as_slice()) {
            ("@", _) => attributes(false, ""),
            ("@@", _) => attributes(true, ""),
            (_, []) => attributes(true, "@@"),
            (_, [first, ..]) if first.kind != Kind::Ident => Vec::new(),
            (_, [_]) => {
                let mut types = entries(SCALARS, KEYWORD);
                types.extend(models());
                types.extend(declared(true, STRUCT));
                types.extend(declared(false, ENUM));
                for entry in &mut types {
                    entry.doc = TYPES
                        .iter()
                        .find(|(name, _)| *name == entry.label)
                        .map_or("", |(_, doc)| doc);
                }
                types
            }
            _ => attributes(false, "@"),
        };
    };
    if outer < 2 || before[outer].text != "(" {
        return Vec::new();
    }
    let attr = before[outer - 1].text;
    if matches!(attr, "allow" | "deny") {
        return access_argument(&document, &before[outer..], fields(block), attr == "deny");
    }
    let on_model = match before[outer - 2].text {
        "@" => false,
        "@@" => true,
        _ => return Vec::new(),
    };
    let field_type = block
        .fields
        .iter()
        .rfind(|(name, _)| name.line <= line)
        .and_then(|(_, ty)| *ty)
        .map_or("", |ty| ty.text);
    if before[inner].text == "[" {
        let key = if before[inner - 1].text == ":" {
            before[inner - 2].text
        } else {
            ""
        };
        return match (attr, key) {
            ("index", "ops") => fields(block),
            ("relation" | "edge", "references") => blocks
                .iter()
                .find(|b| b.model && b.name.text == field_type)
                .map(fields)
                .unwrap_or_default(),
            ("relation" | "edge", "fields")
            | (
                "search",
                "fields" | "facets" | "sort" | "rank" | "highlight" | "attributeOrder" | "snippets",
            )
            | ("id" | "unique" | "index", "") => fields(block),
            ("search", "ranking") => entries(
                ["Typo", "Attribute", "Proximity", "Exactness", "Score"],
                VALUE,
            ),
            _ => Vec::new(),
        };
    }
    if last == ":" {
        return match (attr, before[before.len() - 2].text) {
            ("relation", "onDelete") => {
                entries(["Restrict", "Cascade", "SetNull", "NoAction"], VALUE)
            }
            ("edge", "onDelete") => entries(["Restrict", "Cascade"], VALUE),
            ("partition", "range" | "list" | "hash") => fields(block),
            ("partition", "every") => entries(["day", "month", "year"], VALUE),
            ("shard", "key") => fields(block),
            ("jsonIndex", "type") => entries(["Int", "Text", "Bool"], KEYWORD),
            ("index", "type") => entries(["Btree", "Hash", "Gin", "Gist", "Brin"], VALUE),
            ("index", "unique") | ("search", "typo") => entries(["true", "false"], VALUE),
            ("search", "prefix") => entries(["None", "Last", "All"], VALUE),
            ("search", "distinct") => fields(block),
            _ => Vec::new(),
        };
    }
    if !matches!(last, "(" | ",") {
        return Vec::new();
    }
    match (attr, on_model) {
        ("default", false) => default_values(field_type, &blocks, &document, &imported),
        // An edge end, or a traversal: an end of another model typed like this field.
        ("edge", false) if last == "(" => {
            let mut values = entries(["from", "to"], KEYWORD);
            for b in blocks
                .iter()
                .filter(|b| b.model && b.name.text != block.name.text)
            {
                for (name, ty) in &b.fields {
                    if ty.is_some_and(|ty| ty.text == field_type) {
                        values.push(Entry {
                            label: format!("{}.{}", b.name.text, name.text),
                            kind: FIELD,
                            insert: None,
                            doc: "",
                        });
                    }
                }
            }
            values
        }
        ("storage", true) => entries(["Durable", "MemoryOnly"], VALUE),
        ("jsonIndex", true) if last == "(" => fields(block),
        _ => {
            let used: Vec<&str> = before[outer..]
                .windows(2)
                .filter(|pair| pair[1].text == ":")
                .map(|pair| pair[0].text)
                .collect();
            ATTRIBUTES
                .iter()
                .filter(|a| a.name == attr && a.model == on_model)
                .flat_map(|a| a.args)
                .filter(|arg| !used.contains(arg))
                .map(|arg| Entry {
                    label: arg.to_string(),
                    kind: PROPERTY,
                    insert: Some(format!("{arg}: ")),
                    doc: "",
                })
                .collect()
        }
    }
}

/// Columns in UTF-16 units, which is what the protocol counts in.
fn utf16(line: &str, chars: usize) -> usize {
    line.chars().take(chars).map(char::len_utf16).sum()
}
fn from_utf16(line: &str, units: usize) -> usize {
    let mut seen = 0;
    line.chars()
        .take_while(|c| {
            seen += c.len_utf16();
            seen <= units
        })
        .count()
}

struct Document<'a> {
    lines: Vec<&'a str>,
    code: Vec<Token<'a>>,
    blocks: Vec<Block<'a>>,
    routines: Vec<logic::Routine<'a>>,
    generators: Vec<logic::Generator<'a>>,
    /// `role name …` declarations, by their name token.
    roles: Vec<Token<'a>>,
    /// The file the text belongs to, when the editor names one: imports resolve from it.
    path: Option<std::path::PathBuf>,
}
impl<'a> Document<'a> {
    fn at(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.path = path;
        self
    }
    fn new(source: &'a str) -> Self {
        let code: Vec<Token> = lex(source)
            .into_iter()
            .filter(|t| t.kind != Kind::Comment)
            .collect();
        let (routines, generators) = logic::declarations(source, &code);
        let roles = code
            .iter()
            .enumerate()
            .filter(|(i, t)| t.text == "role" && (*i == 0 || code[i - 1].line < t.line))
            .filter_map(|(i, _)| code.get(i + 1).filter(|n| n.kind == Kind::Ident).copied())
            .collect();
        Self {
            lines: source.split('\n').collect(),
            blocks: outline(&code),
            roles,
            code,
            routines,
            generators,
            path: None,
        }
    }
    /// The index of the name at the cursor.
    fn index(&self, line: usize, col: usize) -> Option<usize> {
        self.code
            .iter()
            .position(|t| t.kind == Kind::Ident && t.line == line && t.col <= col && col <= t.end())
    }
    fn position(&self, line: usize, col: usize) -> Json {
        let text = self.lines.get(line).copied().unwrap_or("");
        json!({"line": line, "character": utf16(text, col)})
    }
    fn range(&self, token: &Token) -> Json {
        json!({
            "start": self.position(token.line, token.col),
            "end": self.position(token.line, token.end()),
        })
    }
    /// The zero-based line and character column a protocol position names.
    fn cursor(&self, position: &Json) -> (usize, usize) {
        let line = position["line"].as_u64().unwrap_or(0) as usize;
        let units = position["character"].as_u64().unwrap_or(0) as usize;
        let text = self.lines.get(line).copied().unwrap_or("");
        (line, from_utf16(text, units))
    }
    /// The name at the cursor and the token before it.
    fn word(&self, line: usize, col: usize) -> Option<(Token<'a>, &'a str)> {
        let i = self.code.iter().position(|t| {
            t.kind == Kind::Ident && t.line == line && t.col <= col && col <= t.end()
        })?;
        let previous = i.checked_sub(1).map_or("", |i| self.code[i].text);
        Some((self.code[i], previous))
    }
    fn block(&self, name: &str) -> Option<&Block<'a>> {
        self.blocks.iter().find(|b| b.name.text == name)
    }
    /// The `///` documentation of what is declared on `line`: the `///` lines right above it,
    /// then a `///` comment at the end of the line itself.
    fn docs(&self, line: usize) -> Option<String> {
        let mut found: Vec<&str> = self.lines[..line.min(self.lines.len())]
            .iter()
            .rev()
            .map_while(|l| l.trim().strip_prefix("///"))
            .map(str::trim)
            .collect();
        found.reverse();
        found.extend(self.lines.get(line).and_then(|l| trailing_doc(l)));
        (!found.is_empty()).then(|| found.join("\n"))
    }
    /// The declaration on `line` without its comment.
    fn code_on(&self, line: usize) -> &'a str {
        let text = self.lines.get(line).copied().unwrap_or("");
        let code = code_end(text);
        text[..code].trim()
    }
}

/// Where the code on a line ends: at a `//` outside a string, or at its end.
fn code_end(line: &str) -> usize {
    let mut quoted = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'"' if i == 0 || bytes[i - 1] != b'\\' => quoted = !quoted,
            b'/' if !quoted && bytes.get(i + 1) == Some(&b'/') => return i,
            _ => {}
        }
    }
    line.len()
}

/// A `///` comment after code on the same line.
fn trailing_doc(line: &str) -> Option<&str> {
    let end = code_end(line);
    if line[..end].trim().is_empty() {
        return None;
    }
    line[end..].strip_prefix("///").map(str::trim)
}

/// `text`, then the documentation as its own paragraph.
fn with_docs(text: String, docs: Option<String>) -> String {
    match docs {
        Some(docs) => format!("{text}\n\n---\n\n{docs}"),
        None => text,
    }
}

/// The local path a `file://` URI names, with `%XX` escapes decoded.
pub(crate) fn file_path(uri: &str) -> Option<std::path::PathBuf> {
    let encoded = uri.strip_prefix("file://")?;
    let (mut bytes, mut rest) = (Vec::new(), encoded.as_bytes());
    while let Some((&first, tail)) = rest.split_first() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (first, tail) {
            (b'%', [a, b, more @ ..]) if hex(*a).is_some() && hex(*b).is_some() => {
                bytes.push((hex(*a)? * 16 + hex(*b)?) as u8);
                rest = more;
            }
            _ => {
                bytes.push(first);
                rest = tail;
            }
        }
    }
    String::from_utf8(bytes).ok().map(std::path::PathBuf::from)
}

/// Warnings and hints for a file that parses: a plugin function imported and never called, foreign
/// key fields no index starts with, and an edge model no model walks.
fn advice(document: &Document, schema: &crate::Schema) -> Vec<Json> {
    const WARNING: u8 = 2;
    const INFORMATION: u8 = 3;
    const HINT: u8 = 4;
    let mut out = Vec::new();
    // The keyword forms still parse; tag 2 has an editor strike them through as deprecated.
    for (token, message) in logic::deprecated(document) {
        out.push(json!({
            "range": document.range(&token),
            "severity": WARNING,
            "source": "unified-db",
            "tags": [2],
            "message": message,
        }));
    }
    let mut note = |token: &Token, severity: u8, message: String| {
        out.push(json!({
            "range": document.range(token),
            "severity": severity,
            "source": "unified-db",
            "message": message,
        }));
    };
    // A name imported from another file joins the schema whether or not this file mentions
    // it (a root file imports to include), so only a plugin's helpers are flagged.
    for import in logic::imports(&document.code) {
        if !import.path.starts_with("udb:") {
            continue;
        }
        for name in &import.names {
            let used = document
                .code
                .iter()
                .any(|t| t.text == name.text && t.line != import.line);
            if !used {
                note(
                    name,
                    WARNING,
                    format!("`{}` is imported but not used", name.text),
                );
            }
        }
    }
    // Only this file's models: imported ones get their advice in their own file.
    let field = |model: &str, field: &str| {
        let block = document
            .blocks
            .iter()
            .find(|b| b.model && b.name.text == model)?;
        block
            .fields
            .iter()
            .find(|(n, _)| n.text == field)
            .map(|(n, _)| *n)
    };
    for m in &schema.models {
        let indexed = |fields: &[String]| {
            let starts =
                |with: &[String]| with.len() >= fields.len() && with[..fields.len()] == *fields;
            starts(&m.primary_key)
                || m.unique.iter().any(|u| starts(u))
                || m.indexes.iter().any(|i| starts(&i.fields))
        };
        for (name, relation) in m.relations() {
            if relation.owns_key()
                && !indexed(&relation.fields)
                && let Some(token) = field(&m.name, name)
            {
                let fields = relation.fields.join(", ");
                note(
                    &token,
                    INFORMATION,
                    format!(
                        "no index starts with [{fields}]: loading the `{}` side of `{name}` and deleting a `{}` scan this table; add @@index([{fields}])",
                        relation.model, relation.model,
                    ),
                );
            }
        }
        if let Some(edge) = &m.edge
            && !schema
                .models
                .iter()
                .any(|o| o.traversals.iter().any(|t| t.edge == m.name))
            && let Some(token) = field(&m.name, &edge.from_name)
        {
            note(
                &token,
                HINT,
                format!(
                    "no model walks `{}`: declare a traversal such as `… {}[] @edge({}.{})` on `{}` to get a reach method in the clients",
                    m.name, edge.to_model, m.name, edge.to_name, edge.from_model
                ),
            );
        }
    }
    out
}

/// The file's first error. A file the editor names by path resolves its imports from disk.
fn diagnostics(source: &str, uri: Option<&str>) -> Json {
    let parsed = match uri.and_then(file_path) {
        Some(path) => crate::parse_at(source, &path),
        None => parse(source),
    };
    let error = match parsed {
        Ok(schema) => return json!(advice(&Document::new(source), &schema)),
        Err(error) => error,
    };
    let document = Document::new(source);
    let (line, col) = (error.line.saturating_sub(1), error.column.saturating_sub(1));
    let found = lex(source)
        .into_iter()
        .find(|t| (t.line, t.col) == (line, col));
    let end = found.map_or(col + 1, |t| t.end());
    json!([{
        "range": {"start": document.position(line, col), "end": document.position(line, end)},
        "severity": 1,
        "source": "unified-db",
        "message": error.message,
    }])
}

/// Lines of a declaration shown in a hover; a longer one ends in `…`.
const SHOWN_LINES: usize = 24;

/// A model, type, enum or `auth` block as declared, comments left out, then what it is.
fn block_text(document: &Document, block: &Block) -> String {
    let lines: Vec<&str> = (block.name.line..=block.end.max(block.name.line))
        .filter_map(|l| document.lines.get(l))
        .map(|line| line[..code_end(line)].trim_end())
        .filter(|line| !line.is_empty())
        .collect();
    let mut shown = lines.clone();
    if lines.len() > SHOWN_LINES {
        shown.truncate(SHOWN_LINES - 2);
        shown.extend(["  …", lines[lines.len() - 1]]);
    }
    let count = block.fields.len();
    let plural = if count == 1 { "" } else { "s" };
    let what = match (block.model, block.typed) {
        (true, _) => format!("model with {count} field{plural}: a table on PostgreSQL"),
        (_, true) if block.name.text == "auth" => {
            "values the client sets for each transaction; rules read them as `auth.name`".into()
        }
        (_, true) => format!("type with {count} field{plural}: a JSON value the database checks"),
        _ => format!("enum with {count} value{plural}"),
    };
    format!("```udb\n{}\n```\n{what}", shown.join("\n"))
}

/// A model, type, enum or routine declared in `document`: its text and the line its
/// documentation sits above.
fn declared(document: &Document, name: &str) -> Option<(String, usize)> {
    if let Some(block) = document.block(name) {
        return Some((block_text(document, block), block.name.line));
    }
    let routine = document.routines.iter().find(|r| r.name.text == name)?;
    Some((
        format!("```udb\n{}\n```", routine.header),
        routine.name.line,
    ))
}

/// What completion shows for each declaration in reach: this file's and its imports'.
fn declarations(document: &Document) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for (source, path, names) in logic::imported_sources(document) {
        let other = Document::new(&source);
        for name in names {
            if let Some((text, line)) = declared(&other, &name) {
                let text = with_docs(format!("{text}\n\nfrom \"{path}\""), other.docs(line));
                out.insert(name, text);
            }
        }
    }
    let names = document.blocks.iter().map(|b| b.name.text);
    for name in names.chain(document.routines.iter().map(|r| r.name.text)) {
        if let Some((text, line)) = declared(document, name) {
            out.insert(name.to_string(), with_docs(text, document.docs(line)));
        }
    }
    out
}

/// The first line of a declaration's code block, for completion's one-line detail.
fn first_code_line(text: &str) -> Option<String> {
    let code = text.strip_prefix("```udb\n")?;
    let line = code.lines().next()?.trim_end();
    Some(line.trim_end_matches('{').trim_end().to_string())
}

/// A value of an enum, declared here or imported: at its declaration or where it is used,
/// such as `@default(gold)`.
fn enum_value_hover(document: &Document, token: Token) -> Option<String> {
    let text = |doc: &Document, block: &Block, from: Option<&str>| {
        let (value, _) = block.fields.iter().find(|(v, _)| v.text == token.text)?;
        let place = from.map_or(String::new(), |path| format!(" from \"{path}\""));
        Some(with_docs(
            format!(
                "`{}` — value of enum `{}`{place}",
                token.text, block.name.text
            ),
            doc.docs(value.line),
        ))
    };
    let enums = |doc: &Document| -> Vec<usize> {
        (0..doc.blocks.len())
            .filter(|&i| !doc.blocks[i].model && !doc.blocks[i].typed)
            .collect()
    };
    for i in enums(document) {
        if let Some(found) = text(document, &document.blocks[i], None) {
            return Some(found);
        }
    }
    for (source, path, names) in logic::imported_sources(document) {
        let other = Document::new(&source);
        for i in enums(&other) {
            if !names.iter().any(|n| n == other.blocks[i].name.text) {
                continue;
            }
            if let Some(found) = text(&other, &other.blocks[i], Some(&path)) {
                return Some(found);
            }
        }
    }
    None
}

fn hover(source: &str, uri: Option<&str>, position: &Json) -> Json {
    let document = Document::new(source).at(uri.and_then(file_path));
    let (line, col) = document.cursor(position);
    let Some((token, previous)) = document.word(line, col) else {
        return Json::Null;
    };
    let text = match previous {
        "@" | "@@" => ATTRIBUTES
            .iter()
            .find(|a| a.name == token.text && a.model == (previous == "@@"))
            .map(|a| format!("`{previous}{}` — {}", a.name, a.doc)),
        _ => None,
    }
    .or_else(|| {
        document
            .index(line, col)
            .and_then(|i| logic::hover(&document, i))
    })
    .or_else(|| logic::imported_hover(&document, token.text))
    .or_else(|| {
        document
            .block(token.text)
            .map(|block| with_docs(block_text(&document, block), document.docs(block.name.line)))
    })
    .or_else(|| {
        document
            .roles
            .iter()
            .find(|r| r.text == token.text)
            .map(|r| {
                let text = format!(
                    "`{}` — a role; rules grant it access",
                    document.code_on(r.line)
                );
                with_docs(text, document.docs(r.line))
            })
    })
    .or_else(|| enum_value_hover(&document, token))
    .or_else(|| {
        TYPES
            .iter()
            .find(|(name, _)| *name == token.text)
            .map(|(name, doc)| format!("`{name}` — {doc}"))
    });
    match text {
        Some(text) => json!({
            "contents": {"kind": "markdown", "value": text},
            "range": document.range(&token),
        }),
        None => Json::Null,
    }
}

#[cfg(test)]
fn definition(source: &str, uri: &Json, position: &Json) -> Json {
    let document = Document::new(source).at(uri.as_str().and_then(file_path));
    let (line, col) = document.cursor(position);
    navigate::definition(&document, uri, line, col)
}

fn symbols(source: &str) -> Json {
    let document = Document::new(source);
    let symbol = |name: &Token, kind: u8, end: usize, children: Vec<Json>| {
        let width = document.lines.get(end).map_or(0, |l| l.chars().count());
        json!({
            "name": name.text,
            "kind": kind,
            "range": {
                "start": document.position(name.line, 0),
                "end": document.position(end, width),
            },
            "selectionRange": document.range(name),
            "children": children,
        })
    };
    // Symbol kinds: class 5, enum 10, struct 23, field 8, enum member 22.
    let all: Vec<Json> = document
        .blocks
        .iter()
        .map(|block| {
            let child = if block.model || block.typed { 8 } else { 22 };
            let children = block
                .fields
                .iter()
                .map(|(name, _)| symbol(name, child, name.line, Vec::new()))
                .collect();
            symbol(
                &block.name,
                match (block.model, block.typed) {
                    (true, _) => 5,
                    (_, true) => 23,
                    _ => 10,
                },
                block.end.max(block.name.line),
                children,
            )
        })
        .collect();
    // Function 12 for routines, module 2 for generator blocks.
    let mut all = all;
    all.extend(
        document
            .routines
            .iter()
            .map(|r| symbol(&r.name, 12, r.end, Vec::new())),
    );
    all.extend(
        document
            .generators
            .iter()
            .map(|g| symbol(&g.name, 2, g.end, Vec::new())),
    );
    // Constant 14 for roles, event 24 for policies.
    all.extend(
        document
            .roles
            .iter()
            .map(|r| symbol(r, 14, r.line, Vec::new())),
    );
    let code = &document.code;
    for (i, t) in code.iter().enumerate() {
        let first = i == 0 || code[i - 1].line < t.line;
        if let (true, "policy", Some(name)) = (first, t.text, code.get(i + 1)) {
            let end = code[i..]
                .iter()
                .find(|t| t.text == "}")
                .map_or(t.line, |t| t.line);
            all.push(symbol(name, 24, end, Vec::new()));
        }
    }
    Json::Array(all)
}

fn formatting(source: &str, uri: Option<&str>) -> Json {
    let formatted = match uri.and_then(file_path) {
        Some(path) => format_at(source, &path),
        None => format(source),
    };
    let Ok(formatted) = formatted else {
        return Json::Null;
    };
    if formatted == source {
        return json!([]);
    }
    let document = Document::new(source);
    let last = document.lines.len() - 1;
    let width = document.lines[last].chars().count();
    json!([{
        "range": {"start": document.position(0, 0), "end": document.position(last, width)},
        "newText": formatted,
    }])
}

fn completion(source: &str, uri: Option<&str>, position: &Json, snippets: bool) -> Json {
    let document = Document::new(source).at(uri.and_then(file_path));
    let (line, col) = document.cursor(position);
    let found = complete_in(source, uri.and_then(file_path), line, col);
    // Models, enums, types and routines show their declaration; built once, only when needed.
    let named = |kind: u8| matches!(kind, CLASS | ENUM | STRUCT | logic::FUNCTION);
    let declared = if found.iter().any(|e| e.doc.is_empty() && named(e.kind)) {
        declarations(&document)
    } else {
        Default::default()
    };
    let items: Vec<Json> = found
        .into_iter()
        .map(|entry| {
            let mut item = json!({"label": entry.label, "kind": entry.kind});
            let (detail, doc) = match entry.doc {
                "" if named(entry.kind) => match declared.get(&entry.label) {
                    Some(text) => (first_code_line(text), text.clone()),
                    None => (None, String::new()),
                },
                doc => logic::rich(&entry.label, doc),
            };
            if let Some(detail) = detail {
                item["detail"] = detail.into();
            }
            if !doc.is_empty() {
                item["documentation"] = json!({"kind": "markdown", "value": doc});
            }
            match entry.insert {
                Some(insert) if snippets => {
                    item["insertText"] = insert.into();
                    item["insertTextFormat"] = 2.into();
                }
                // Without snippet support only the name is inserted.
                Some(insert) if insert.ends_with(": ") => item["insertText"] = insert.into(),
                _ => {}
            }
            item
        })
        .collect();
    Json::Array(items)
}

/// Requests larger than this are a framing failure. Sources are at most 1 MiB; JSON
/// escaping can enlarge them.
const MAX_MESSAGE_BYTES: usize = 8 * MAX_SOURCE_BYTES;

fn read_message(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    let mut length = None;
    loop {
        let mut header = String::new();
        if Read::take(&mut *input, 4096).read_line(&mut header)? == 0 {
            return Ok(None);
        }
        if !header.ends_with('\n') {
            return Err(invalid("header line too long"));
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length
        .filter(|n| *n <= MAX_MESSAGE_BYTES)
        .ok_or_else(|| invalid("missing or oversized Content-Length"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}
fn send(output: &mut impl Write, message: &Json) -> io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}

/// Serves the Language Server Protocol until `exit` or end of input. Documents are held
/// in memory as the editor sends them; nothing is read from or written to disk.
pub fn serve(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut documents: BTreeMap<String, String> = BTreeMap::new();
    let mut snippets = false;
    while let Some(body) = read_message(&mut input)? {
        let Ok(message) = serde_json::from_slice::<Json>(&body) else {
            let error = json!({"code": -32700, "message": "invalid JSON"});
            send(
                &mut output,
                &json!({"jsonrpc": "2.0", "id": null, "error": error}),
            )?;
            continue;
        };
        let (id, params) = (&message["id"], &message["params"]);
        let uri = &params["textDocument"]["uri"];
        let source = uri.as_str().and_then(|uri| documents.get(uri));
        let position = &params["position"];
        let method = message["method"].as_str().unwrap_or("");
        let result = match method {
            "initialize" => {
                snippets = params["capabilities"]["textDocument"]["completion"]["completionItem"]["snippetSupport"]
                    == true;
                json!({
                    "capabilities": {
                        "textDocumentSync": 1,
                        "completionProvider": {"triggerCharacters": ["@", "(", "[", ":", ",", " "]},
                        "hoverProvider": true,
                        "definitionProvider": true,
                        "declarationProvider": true,
                        "typeDefinitionProvider": true,
                        "implementationProvider": true,
                        "referencesProvider": true,
                        "documentHighlightProvider": true,
                        "callHierarchyProvider": true,
                        "documentSymbolProvider": true,
                        "documentFormattingProvider": true,
                    },
                    "serverInfo": {"name": "udb lsp", "version": env!("CARGO_PKG_VERSION")},
                })
            }
            "shutdown" => Json::Null,
            "exit" => return Ok(()),
            "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didClose" => {
                let text = match method {
                    "textDocument/didOpen" => params["textDocument"]["text"].as_str(),
                    "textDocument/didChange" => params["contentChanges"]
                        .as_array()
                        .and_then(|changes| changes.last())
                        .and_then(|change| change["text"].as_str()),
                    _ => None,
                };
                if let Some(uri) = uri.as_str() {
                    let found = match text {
                        Some(text) => {
                            documents.insert(uri.to_string(), text.to_string());
                            diagnostics(text, Some(uri))
                        }
                        None => {
                            documents.remove(uri);
                            json!([])
                        }
                    };
                    let params = json!({"uri": uri, "diagnostics": found});
                    send(
                        &mut output,
                        &json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params}),
                    )?;
                }
                continue;
            }
            "textDocument/completion" => source.map_or(Json::Null, |s| {
                completion(s, uri.as_str(), position, snippets)
            }),
            "textDocument/hover" => source.map_or(Json::Null, |s| hover(s, uri.as_str(), position)),
            "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/typeDefinition"
            | "textDocument/implementation"
            | "textDocument/references"
            | "textDocument/documentHighlight"
            | "textDocument/prepareCallHierarchy" => source.map_or(Json::Null, |s| {
                let document = Document::new(s).at(uri.as_str().and_then(file_path));
                let (line, col) = document.cursor(position);
                match method {
                    "textDocument/definition" | "textDocument/declaration" => {
                        navigate::definition(&document, uri, line, col)
                    }
                    "textDocument/typeDefinition" => {
                        navigate::type_definition(&document, uri, line, col)
                    }
                    "textDocument/implementation" => {
                        navigate::implementation(&document, uri, line, col)
                    }
                    "textDocument/references" => {
                        let with = params["context"]["includeDeclaration"] != false;
                        navigate::references(&document, uri, line, col, with)
                    }
                    "textDocument/documentHighlight" => navigate::highlights(&document, line, col),
                    _ => navigate::prepare_call_hierarchy(&document, uri, line, col),
                }
            }),
            // These name their document in the item, not in `textDocument`.
            "callHierarchy/incomingCalls" | "callHierarchy/outgoingCalls" => {
                let item_uri = &params["item"]["uri"];
                let name = params["item"]["name"].as_str().unwrap_or("");
                match item_uri.as_str().and_then(|u| documents.get(u)) {
                    Some(s) => {
                        let document = Document::new(s).at(item_uri.as_str().and_then(file_path));
                        match method {
                            "callHierarchy/incomingCalls" => {
                                navigate::incoming_calls(&document, item_uri, name)
                            }
                            _ => navigate::outgoing_calls(&document, item_uri, name),
                        }
                    }
                    None => json!([]),
                }
            }
            "textDocument/documentSymbol" => source.map_or(Json::Null, |s| symbols(s)),
            "textDocument/formatting" => source.map_or(Json::Null, |s| formatting(s, uri.as_str())),
            // Notifications are never answered; unknown requests are refused.
            _ if id.is_null() => continue,
            _ => {
                let error =
                    json!({"code": -32601, "message": format!("unsupported method `{method}`")});
                send(
                    &mut output,
                    &json!({"jsonrpc": "2.0", "id": id, "error": error}),
                )?;
                continue;
            }
        };
        if !id.is_null() {
            send(
                &mut output,
                &json!({"jsonrpc": "2.0", "id": id, "result": result}),
            )?;
        }
    }
    Ok(())
}

mod logic;
mod navigate;
#[cfg(test)]
mod tests;

/// `role`, `auth` and `policy` at the top level.
fn access_keywords() -> Vec<Entry> {
    vec![
        Entry {
            label: "role".into(),
            kind: KEYWORD,
            insert: Some("role ${1:name}".into()),
            doc: "Who rules grant access to; `inherits` gives it another role's access too. \
                  PostgreSQL: a role without login, switched to for each request.",
        },
        Entry {
            label: "auth".into(),
            kind: KEYWORD,
            insert: Some("auth {\n  ${1:userId} ${2:Int}\n}".into()),
            doc: "Values a client sets for one transaction, such as the user's id, read in rules \
                  as `auth.name`. An unset value is null, so rules comparing it match nothing.",
        },
        Entry {
            label: "policy".into(),
            kind: KEYWORD,
            insert: Some(
                "policy ${1:name} on ${2:Model} {\n  roles ${3:role}\n  allow ${4:read}\n  where $0\n}"
                    .into(),
            ),
            doc: "A named rule: the same as `@@allow` on the model, kept apart from it.",
        },
    ]
}

fn operations(field: bool) -> Vec<Entry> {
    match field {
        true => entries(["read", "update"], VALUE),
        false => entries(["read", "create", "update", "delete", "all"], VALUE),
    }
}

/// A condition of a rule: the protected model's fields and `auth`, or after `auth.` its
/// values.
fn condition_names(document: &Document, before: &[Token], fields: Vec<Entry>) -> Vec<Entry> {
    let n = before.len();
    if n >= 2 && before[n - 1].text == "." {
        return match before[n - 2].text {
            "auth" => document
                .block("auth")
                .map(|b| entries(b.fields.iter().map(|(f, _)| f.text), FIELD))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
    }
    let mut out = fields;
    out.push(Entry {
        label: "auth".into(),
        kind: KEYWORD,
        insert: None,
        doc: "The values of the `auth` block, set by the client for this transaction.",
    });
    out
}

/// Inside `@@allow(…)` or `@deny(…)`, from its `(`: operations first, then roles, then
/// `where:` and `check:` with their conditions.
fn access_argument(
    document: &Document,
    args: &[Token],
    fields: Vec<Entry>,
    deny: bool,
) -> Vec<Entry> {
    let (mut depth, mut index, mut key) = (0usize, 0usize, "");
    for (i, t) in args.iter().enumerate() {
        match t.text {
            "(" | "[" => depth += 1,
            ")" | "]" => depth = depth.saturating_sub(1),
            "," if depth == 1 => (index, key) = (index + 1, ""),
            ":" if depth == 1 && i > 0 => key = args[i - 1].text,
            _ => {}
        }
    }
    if matches!(key, "where" | "check") {
        return condition_names(document, args, fields);
    }
    let last = args.last().map_or("", |t| t.text);
    if !matches!(last, "(" | "," | "[") {
        return Vec::new();
    }
    match index {
        0 => operations(deny),
        1 => entries(document.roles.iter().map(|r| r.text), VALUE),
        _ if depth == 1 && !deny => ["where", "check"]
            .iter()
            .map(|k| Entry {
                label: k.to_string(),
                kind: PROPERTY,
                insert: Some(format!("{k}: ")),
                doc: "",
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A line of a `policy` block: its keys, then roles, operations or a condition.
fn policy_line(document: &Document, body: &[Token], line: usize, fields: Vec<Entry>) -> Vec<Entry> {
    let on_line: Vec<&Token> = body.iter().filter(|t| t.line == line).collect();
    match on_line.first().map(|t| t.text) {
        None => {
            let used: Vec<&str> = body
                .iter()
                .enumerate()
                .filter(|(i, t)| *i == 0 || body[i - 1].line < t.line)
                .map(|(_, t)| t.text)
                .collect();
            ["roles", "allow", "where", "check"]
                .into_iter()
                .filter(|k| !used.contains(k))
                .map(|k| Entry {
                    label: k.into(),
                    kind: PROPERTY,
                    insert: None,
                    doc: "",
                })
                .collect()
        }
        Some("roles") => entries(document.roles.iter().map(|r| r.text), VALUE),
        Some("allow") => operations(false),
        Some("where" | "check") => condition_names(document, body, fields),
        _ => Vec::new(),
    }
}
