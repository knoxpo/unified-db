//! Editor help for routines (functions, procedures, triggers, actions) and generator blocks: what
//! they declare, hover text and completion. Like the rest of the server it reads tokens, not
//! the parse, so it keeps working while the file has an error.
use super::{Block, CLASS, Document, Entry, FIELD, KEYWORD, Kind, PROPERTY, Token, entries};

pub(super) const FUNCTION: u8 = 3;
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
    /// A `datasource` block, laid out like a generator's.
    pub datasource: bool,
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
            "function" | "procedure" | "trigger" | "action" | "generator" | "datasource"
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
        if matches!(token.text, "generator" | "datasource") {
            generators.push(Generator {
                datasource: token.text == "datasource",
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
const WORDS: [(&str, &str); 53] = [
    (
        "env",
        "`env(\"NAME\")`: the environment variable holding a value, read when a command runs. In a datasource, `url env(\"DATABASE_URL\")` names the variable holding the connection URL; `--url` overrides it.",
    ),
    ("model", "A collection: a table on PostgreSQL."),
    (
        "datasource",
        "A database the schema is for: `provider` (`postgresql` or `redis`), `version` (the major versions it may be applied to), `url env(\"NAME\")` and `rules` (where access rules are enforced: `database`, `client` or `both`). A schema may declare several; `model Name in source` says which one holds a model.",
    ),
    ("enum", "A fixed set of named values."),
    (
        "type",
        "The shape of a JSON value. A field of this type is a `Json` column the database checks.",
    ),
    (
        "generator",
        "A client `udb generate` writes: `provider` (`typescript` or `go`; the block's name by default), `output` (a directory relative to this file) and options such as `package`.",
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
        "action",
        "`action name(param: Type, …)[: Type | Model | Model[]] [in datasource] { … }` is run by a client: `db.action.name(…)` in TypeScript, `db.Name(ctx, …)` in Go. It runs in one PostgreSQL database and may `set` and `delete` rows of a redis model; the client makes those writes after the database commits, and they are not part of that transaction.",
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
        "Ends the routine. A function returns a value on every path; a procedure or trigger returns none. An action with a result returns a value, a row variable (`: Model`) or `all(Model where …)` (`: Model[]`).",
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
    (
        "delete",
        "`delete Model where condition`. In an action, `delete RedisModel where key == value` removes one redis row after the database commits.",
    ),
    (
        "set",
        "The new values of an `update`: `set { field: value, … }`. In an action, `set RedisModel { field: value, … }` writes the whole row of a redis model after the database commits; a column left out is null.",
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
    (
        "substring",
        "`substring(text, start, length)`: `length` characters from position `start`, counted from 0.",
    ),
    (
        "padStart",
        "`padStart(text, width, fill)`: the text with `fill` repeated in front up to `width` characters.",
    ),
    (
        "toHex",
        "`toHex(int)`: the number in lowercase hexadecimal, without leading zeros.",
    ),
    (
        "hex",
        "`hex(bytes)`: the bytes as lowercase hexadecimal, two digits each.",
    ),
    (
        "byteAt",
        "`byteAt(bytes, i)`: the byte at position `i`, counted from 0, as an Int from 0 to 255.",
    ),
    (
        "randomBytes",
        "`randomBytes(n)`: `n` cryptographically random bytes, 1 to 1024. PostgreSQL: pgcrypto, which a push installs.",
    ),
    (
        "epochSeconds",
        "`epochSeconds()`: whole seconds since 1970-01-01 UTC, at the start of the transaction.",
    ),
];
const SETTINGS: [(&str, &str); 6] = [
    (
        "datasources",
        "Generator setting for a client: the datasources whose models it holds, comma-separated. All of them when absent. A TypeScript client of several is one file each and a `unified_db.ts` that opens them together; a Go or Rust client reads one postgresql datasource.",
    ),
    (
        "kind",
        "Generator setting: `client` (provider typescript or go) or `diagram` (provider mermaid or drawio). Inferred from the provider when absent.",
    ),
    (
        "provider",
        "Generator setting: `typescript` or `go`. The generator's name when absent.",
    ),
    (
        "output",
        "Generator setting: the directory the client is written into, relative to this schema file.",
    ),
    (
        "package",
        "Generator setting for Go: the package name of the generated client. `db` when absent.",
    ),
    (
        "adapters",
        "Generator setting for TypeScript: the database adapters to write, comma-separated: `node-postgres`, `bun`, `postgres-js`. Default `node-postgres, bun, postgres-js`. Adapters and the runtime are written once and are then yours to edit.",
    ),
];
const STATEMENTS: [&str; 8] = [
    "let", "if", "for", "return", "raise", "insert", "update", "delete",
];
const BUILTINS: [&str; 21] = [
    "now",
    "coalesce",
    "length",
    "lower",
    "upper",
    "abs",
    "round",
    "concat",
    "substring",
    "padStart",
    "toHex",
    "hex",
    "byteAt",
    "randomBytes",
    "epochSeconds",
    "count",
    "exists",
    "sum",
    "min",
    "max",
    "avg",
];

fn word(text: &str) -> Option<&'static str> {
    WORDS
        .iter()
        .find(|(name, _)| *name == text)
        .map(|(_, doc)| *doc)
}

/// A line of code using each word, shown under its documentation.
const EXAMPLES: [(&str, &str); 33] = [
    ("let", "let total = orderTotal(orderId)"),
    (
        "if",
        "if (amount <= 0) {\n  raise \"amount must be positive\"\n}",
    ),
    (
        "for",
        "for (item in OrderItem where OrderItem.orderId == orderId) {\n  total = total + item.qty\n}",
    ),
    ("return", "return coalesce(total, 0)"),
    ("raise", "raise \"not enough stock\""),
    (
        "insert",
        "insert StockEvent { productId: new.id, delta: new.stock - old.stock }",
    ),
    (
        "update",
        "update Product set { stock: stock + amount } where id == productId",
    ),
    ("delete", "delete Review where productId == id"),
    (
        "when",
        "trigger audit after update on Product when (old.stock != new.stock) { … }",
    ),
    ("one", "let order = one(Order where id == orderId)"),
    (
        "count",
        "if (count(OrderItem where orderId == id) == 0) {\n  raise \"empty order\"\n}",
    ),
    (
        "exists",
        "if (exists(Review where productId == id && rating < 2)) { … }",
    ),
    (
        "sum",
        "let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)",
    ),
    (
        "min",
        "let cheapest = min(Product.price where Product.categoryId == id)",
    ),
    (
        "max",
        "let latest = max(Order.createdAt where Order.customerId == id)",
    ),
    (
        "avg",
        "let rating = avg(Review.rating where Review.productId == id)",
    ),
    (
        "now",
        "update Order set { paidAt: now() } where id == orderId",
    ),
    ("coalesce", "return coalesce(total, 0)"),
    (
        "length",
        "if (length(name) > 80) {\n  raise \"name too long\"\n}",
    ),
    ("lower", "let key = lower(email)"),
    ("upper", "let code = upper(country)"),
    ("abs", "let change = abs(new.stock - old.stock)"),
    ("round", "let gross = round(price * 1.2)"),
    ("concat", "let label = concat(first, \" \", last)"),
    ("substring", "let prefix = substring(code, 0, 3)"),
    ("padStart", "let id = padStart(toHex(n), 8, \"0\")"),
    ("toHex", "let id = padStart(toHex(n), 8, \"0\")"),
    ("hex", "let token = hex(randomBytes(16))"),
    ("byteAt", "let first = byteAt(randomBytes(4), 0)"),
    ("randomBytes", "let token = hex(randomBytes(16))"),
    ("epochSeconds", "let stamp = epochSeconds()"),
    ("env", "datasource db {\n  url env(\"DATABASE_URL\")\n}"),
    (
        "new",
        "trigger touch before update on Product {\n  new.updatedAt = now()\n}",
    ),
];

/// A word's documentation as markdown, and its signature when it has one. A documentation
/// that starts with "`signature`: " shows the signature as code; an example follows when
/// there is one.
pub(super) fn rich(name: &str, doc: &str) -> (Option<String>, String) {
    let signed = doc
        .strip_prefix('`')
        .and_then(|rest| rest.split_once("`: "))
        .filter(|(sig, _)| sig.starts_with(name) && !sig.contains('`'));
    let (detail, mut text) = match signed {
        Some((sig, rest)) => (Some(sig.to_string()), format!("```udb\n{sig}\n```\n{rest}")),
        None => (None, doc.to_string()),
    };
    if let Some((_, example)) = EXAMPLES.iter().find(|(n, _)| *n == name) {
        text.push_str(&format!("\n\n**Example**\n```udb\n{example}\n```"));
    }
    (detail, text)
}

/// A word's documentation as markdown.
fn word_doc(name: &str) -> Option<String> {
    word(name).map(|doc| rich(name, doc).1)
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
    let line = document.code_on(name.line);
    let kind = if block.model { "model" } else { "type" };
    Some(super::with_docs(
        format!("```udb\n{line}\n```\nfield of {kind} `{}`", block.name.text),
        document.docs(name.line),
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
        return Some(super::with_docs(
            format!(
                "```udb\n{}\n```\n{}",
                found.header,
                word(found.kind).unwrap_or("")
            ),
            document.docs(found.name.line),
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
    if let Some(generator) = generator {
        return settings(generator)
            .iter()
            .find(|(name, _)| *name == token.text)
            .map(|(_, doc)| doc.to_string())
            .or_else(|| (token.text == "env").then(|| word_doc("env")).flatten());
    }
    if let Some(routine) = routine {
        // A variable or parameter: what it holds.
        if let Some((name, row)) = routine.names.iter().find(|(name, _)| *name == token.text) {
            let holds = row.map_or("a value".to_string(), |m| format!("a row of `{m}`"));
            return Some(format!("`{name}` — {holds}, in `{}`", routine.name.text));
        }
        return word_doc(token.text);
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
        "model"
            | "enum"
            | "type"
            | "generator"
            | "datasource"
            | "function"
            | "procedure"
            | "trigger"
            | "action"
    );
    top.then(|| word_doc(token.text)).flatten()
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
            label: "action".into(),
            kind: KEYWORD,
            insert: Some("action ${1:name}(${2:id}: ${3:Int}) {\n  $0\n}".into()),
            doc: "An operation a client runs: one PostgreSQL database, then writes to redis.",
        },
        Entry {
            label: "generator".into(),
            kind: KEYWORD,
            insert: Some("generator ${1:typescript} {\n  output \"${2:./client}\"\n}".into()),
            doc: "A client `udb generate` writes, and where.",
        },
        Entry {
            label: "datasource".into(),
            kind: KEYWORD,
            insert: Some(
                "datasource ${1:db} {\n  provider \"postgresql\"\n  version  \"${2:17}\"\n}".into(),
            ),
            doc: "The database a schema is for: provider, versions, URL variable and where rules are enforced.",
        },
    ]
}

/// A datasource's settings.
const DATASOURCE: [(&str, &str); 4] = [
    (
        "provider",
        "Datasource setting: the database, `postgresql` or `redis`. A redis model is one hash per row, found by its primary key: no relations, indexes, rules or routines.",
    ),
    (
        "version",
        "Datasource setting: the major versions the schema may be applied to, such as `\"17, 19\"` for PostgreSQL (17 or later) or `\"7, 8\"` for Redis. `udb push`, `diff` and `partitions` refuse any other PostgreSQL server.",
    ),
    (
        "url",
        "Datasource setting: `env(\"NAME\")`, the environment variable holding the connection URL. `--url` overrides it.",
    ),
    (
        "rules",
        "Datasource setting: where access rules are enforced: `database` (row security; the default), `client` (the generated clients only, which any other connection bypasses) or `both`.",
    ),
];

/// The settings of a generator or datasource block.
fn settings(block: &Generator) -> &'static [(&'static str, &'static str)] {
    match block.datasource {
        true => &DATASOURCE,
        false => &SETTINGS,
    }
}

/// Completion inside a generator block, or `None` when `line` is not in one.
pub(super) fn in_generator(document: &Document, line: usize) -> Option<Vec<Entry>> {
    let found = document
        .generators
        .iter()
        .find(|g| g.start < line && line <= g.end)?;
    let settings = settings(found).iter().map(|(name, doc)| Entry {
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
            .filter(|r| !matches!(r.kind, "trigger" | "action"))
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

/// `import { names } from "path"` as written: the names and the path.
pub(super) struct Import<'a> {
    pub names: Vec<Token<'a>>,
    pub path: String,
    pub line: usize,
}

pub(super) fn imports<'a>(code: &[Token<'a>]) -> Vec<Import<'a>> {
    let mut out = Vec::new();
    for (i, token) in code.iter().enumerate() {
        if token.text != "import" || code.get(i + 1).is_none_or(|t| t.text != "{") {
            continue;
        }
        let rest = &code[i + 2..];
        let close = rest
            .iter()
            .position(|t| t.text == "}")
            .unwrap_or(rest.len());
        let names = rest[..close]
            .iter()
            .filter(|t| t.kind == Kind::Ident)
            .copied()
            .collect();
        let path = rest
            .get(close + 1..close + 3)
            .filter(|tail| tail[0].text == "from" && tail[1].kind == Kind::Str)
            .map(|tail| tail[1].text.trim_matches('"').to_string())
            .unwrap_or_default();
        out.push(Import {
            names,
            path,
            line: token.line,
        });
    }
    out
}

/// The text of an imported file, and where it is on disk when it is a file.
fn imported_source(
    document: &Document,
    path: &str,
) -> Option<(String, Option<std::path::PathBuf>)> {
    if let Some(source) = crate::builtin(path) {
        return Some((source.to_string(), None));
    }
    let base = document.path.as_ref()?.parent()?.to_path_buf();
    let file = base.join(path).canonicalize().ok()?;
    let source = crate::parse::read_schema(&file).ok()?;
    Some((source, Some(file)))
}

/// The import that names `name`, and that file's text.
fn importing<'a>(
    document: &Document<'a>,
    name: &str,
) -> Option<(String, Option<std::path::PathBuf>, String)> {
    let import = imports(&document.code)
        .into_iter()
        .find(|i| i.names.iter().any(|n| n.text == name))?;
    let (source, file) = imported_source(document, &import.path)?;
    Some((source, file, import.path))
}

/// Each import that resolves: the imported file's text, the path as written and the names
/// taken from it.
pub(super) fn imported_sources(document: &Document) -> Vec<(String, String, Vec<String>)> {
    imports(&document.code)
        .into_iter()
        .filter_map(|import| {
            let (source, _) = imported_source(document, &import.path)?;
            let names = import.names.iter().map(|n| n.text.to_string()).collect();
            Some((source, import.path, names))
        })
        .collect()
}

/// A declaration another file supplies through an import.
pub(super) struct Imported {
    pub name: String,
    /// `model`, `type`, `enum` or `function`.
    pub kind: &'static str,
    /// An enum's values.
    pub values: Vec<String>,
    /// A function's result type when it takes no parameters, as `@default(name())` needs.
    pub returns: Option<String>,
}

/// What the file's imports bring in, in import order.
pub(super) fn imported(document: &Document) -> Vec<Imported> {
    let mut out = Vec::new();
    for (source, _, names) in imported_sources(document) {
        let other = Document::new(&source);
        for name in &names {
            if let Some(block) = other.blocks.iter().find(|b| b.name.text == name) {
                out.push(Imported {
                    name: name.clone(),
                    kind: match (block.model, block.typed) {
                        (true, _) => "model",
                        (_, true) => "type",
                        _ => "enum",
                    },
                    values: match block.model || block.typed {
                        true => Vec::new(),
                        false => block
                            .fields
                            .iter()
                            .map(|(v, _)| v.text.to_string())
                            .collect(),
                    },
                    returns: None,
                });
            } else if let Some(routine) = other.routines.iter().find(|r| r.name.text == name) {
                out.push(Imported {
                    name: name.clone(),
                    kind: "function",
                    values: Vec::new(),
                    returns: no_argument_result(&routine.header),
                });
            }
        }
    }
    out
}

/// The result type of `function name(): T`, for a function without parameters.
pub(super) fn no_argument_result(header: &str) -> Option<String> {
    let rest = header.strip_prefix("function ")?;
    let (_, after) = rest.split_once("()")?;
    let ty = after.trim().strip_prefix(':')?.trim();
    let ty = ty.split(|c: char| c.is_whitespace() || c == '{').next()?;
    (!ty.is_empty()).then(|| ty.to_string())
}

/// Hover for a name declared in an imported file.
pub(super) fn imported_hover(document: &Document, name: &str) -> Option<String> {
    let (source, _, path) = importing(document, name)?;
    let other = Document::new(&source);
    let (text, line) = super::declared(&other, name)?;
    Some(super::with_docs(
        format!("{text}\n\nfrom \"{path}\""),
        other.docs(line),
    ))
}

/// Where an imported name is declared, when its file is on disk.
pub(super) fn imported_definition(document: &Document, name: &str) -> Option<serde_json::Value> {
    let (source, file, _) = importing(document, name)?;
    let other = Document::new(&source);
    let token = other
        .blocks
        .iter()
        .find(|b| b.name.text == name)
        .map(|b| b.name)
        .or_else(|| definition(&other, name))?;
    let uri = format!("file://{}", file?.display());
    Some(serde_json::json!({"uri": uri, "range": other.range(&token)}))
}

/// Inside `import { … }` on `line`: what the named file declares.
pub(super) fn in_import(document: &Document, before: &[Token], line: usize) -> Option<Vec<Entry>> {
    let import = imports(&document.code)
        .into_iter()
        .find(|i| i.line == line)?;
    // Only before `from`.
    if before.iter().any(|t| t.line == line && t.text == "from") {
        return None;
    }
    let (source, _) = imported_source(document, &import.path)?;
    let other = Document::new(&source);
    let mut out: Vec<Entry> = other
        .blocks
        .iter()
        .map(|b| Entry {
            label: b.name.text.to_string(),
            kind: CLASS,
            insert: None,
            doc: "",
        })
        .collect();
    out.extend(other.routines.iter().map(|r| Entry {
        label: r.name.text.to_string(),
        kind: FUNCTION,
        insert: None,
        doc: "",
    }));
    let taken: Vec<&str> = import.names.iter().map(|n| n.text).collect();
    out.retain(|e| !taken.contains(&e.label.as_str()));
    Some(out)
}

/// Where a field or enum value of an imported model, type or enum is declared.
pub(super) fn imported_member(
    document: &Document,
    owner: &str,
    member: &str,
) -> Option<serde_json::Value> {
    let (source, file, _) = importing(document, owner)?;
    let other = Document::new(&source);
    let block = other.blocks.iter().find(|b| b.name.text == owner)?;
    let (token, _) = block.fields.iter().find(|(n, _)| n.text == member)?;
    let uri = format!("file://{}", file?.display());
    Some(serde_json::json!({"uri": uri, "range": other.range(token)}))
}

/// The type written on a field of an imported model or type.
pub(super) fn imported_field_type(document: &Document, owner: &str, field: &str) -> Option<String> {
    let (source, _, _) = importing(document, owner)?;
    let other = Document::new(&source);
    let block = other.blocks.iter().find(|b| b.name.text == owner)?;
    let (_, ty) = block.fields.iter().find(|(n, _)| n.text == field)?;
    ty.map(|t| t.text.to_string())
}
