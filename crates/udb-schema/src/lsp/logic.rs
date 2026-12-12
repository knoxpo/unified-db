//! Editor help for routines (functions, procedures, triggers, actions) and generator blocks: what
//! they declare, hover text and completion. Like the rest of the server it reads tokens, not
//! the parse, so it keeps working while the file has an error.
use super::{Block, CLASS, Document, Entry, FIELD, KEYWORD, Kind, PROPERTY, Token, entries};

pub(super) const FUNCTION: u8 = 3;
const VARIABLE: u8 = 6;
const MODULE: u8 = 9;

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

/// Routines and generator blocks, found by their keyword at the top level. A routine is
/// `fn`, with or without an attribute before it, or one of the older keywords.
pub(super) fn declarations<'a>(
    source: &'a str,
    code: &[Token<'a>],
) -> (Vec<Routine<'a>>, Vec<Generator<'a>>) {
    let offset = |token: &Token| token.text.as_ptr() as usize - source.as_ptr() as usize;
    let (mut routines, mut generators) = (Vec::new(), Vec::new());
    let (mut i, mut depth) = (0, 0usize);
    while i < code.len() {
        let token = code[i];
        // `@name` or `@name(…)` before `fn`: the keyword is where the attribute ends.
        let mut at = i;
        if depth == 0 && token.text == "@" {
            at += 2;
            let mut inner = 0usize;
            while at < code.len() && (inner > 0 || code[at].text == "(") {
                inner = match code[at].text {
                    "(" => inner + 1,
                    ")" => inner - 1,
                    _ => inner,
                };
                at += 1;
            }
        }
        let word = code.get(at).map_or("", |t| t.text);
        let named = code.get(at + 1).is_some_and(|t| t.kind == Kind::Ident);
        let keyword = match at > i {
            true => word == "fn",
            false => matches!(
                word,
                "fn" | "function" | "procedure" | "trigger" | "action" | "generator" | "datasource"
            ),
        };
        if depth > 0 || !keyword || !named {
            depth = match token.text {
                "{" => depth + 1,
                "}" => depth.saturating_sub(1),
                _ => depth,
            };
            i += 1;
            continue;
        }
        let Some(open) = (at..code.len()).find(|&j| code[j].text == "{") else {
            break;
        };
        let close = closing(code, open);
        let (start, end) = (token.line, code[close].line);
        if matches!(word, "generator" | "datasource") {
            generators.push(Generator {
                datasource: word == "datasource",
                name: code[at + 1],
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
        // The attribute, then the declaration from its keyword to the body.
        let (attribute, head) = (&code[i..at], &code[at..open]);
        // `on Model`, or `on: Model` in `@trigger(…)`.
        let model = (attribute.iter().chain(head))
            .skip_while(|t| t.text != "on")
            .skip(1)
            .find(|t| t.text != ":")
            .map(|t| t.text);
        let returns = (head.iter().rposition(|t| t.text == ")"))
            .is_some_and(|close| head.get(close + 1).is_some_and(|t| t.text == ":"));
        let kind = match (word, attribute.get(1).map(|t| t.text)) {
            ("fn", Some("trigger")) => "trigger",
            ("fn", Some("action")) => "action",
            ("fn", None) if returns => "function",
            ("fn", _) => "procedure",
            _ => word,
        };
        let mut names = Vec::new();
        // Parameters: a name followed by `:` inside the header's parentheses. A trigger's
        // are `new` and `old`, rows of its model.
        let mut inside = false;
        for (j, t) in head.iter().enumerate() {
            match t.text {
                "(" => inside = true,
                ")" => inside = false,
                _ if inside
                    && t.kind == Kind::Ident
                    && head.get(j + 1).is_some_and(|n| n.text == ":") =>
                {
                    names.push((t.text, model.filter(|_| kind == "trigger")));
                }
                _ => {}
            }
        }
        let body = &code[open..=close];
        // What `let rows = findMany(Model, …)` variables hold, for the loops over them.
        let mut rows: Vec<(&str, &str)> = Vec::new();
        for (j, t) in body.iter().enumerate() {
            let next = |k: usize| body.get(j + k).map_or("", |t| t.text);
            match t.text {
                // `let x = findOne(Model, …)` holds a row; any other `let` a value.
                "let" if body.get(j + 1).is_some_and(|n| n.kind == Kind::Ident) => {
                    let found = next(2) == "=" && next(4) == "(";
                    let row = (found && matches!(next(3), "one" | "findOne")).then(|| next(5));
                    if found && next(3) == "findMany" {
                        rows.push((next(1), next(5)));
                    }
                    names.push((next(1), row.filter(|m| !m.is_empty())));
                }
                "for" if next(1) == "(" && next(3) == "in" => names.push((next(2), Some(next(4)))),
                // `(row) =>`: a row of the model its call is about.
                "(" if next(2) == ")" && next(3) == "=>" && j > 0 => {
                    names.push((next(1), lambda_model(&body[..j], &rows)));
                }
                _ => {}
            }
        }
        routines.push(Routine {
            kind,
            name: code[at + 1],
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

/// The model a lambda's row belongs to, from the tokens before the lambda: the call it is an
/// argument of names the model first, or, for `each` and `batch`, the rows it loops over.
fn lambda_model<'a>(before: &[Token<'a>], rows: &[(&'a str, &'a str)]) -> Option<&'a str> {
    // The `(` of the enclosing call.
    let mut depth = 0usize;
    let open = before.iter().rposition(|t| {
        match t.text {
            ")" | "]" | "}" => depth += 1,
            "(" | "[" | "{" if depth > 0 => depth -= 1,
            "(" => return true,
            _ => {}
        }
        false
    })?;
    let callee = before.get(open.checked_sub(1)?)?.text;
    let args = &before[open + 1..];
    let first = match callee {
        // After the datasource.
        "batch" | "chunk" => args.iter().position(|t| t.text == ",").map(|at| at + 1)?,
        _ => 0,
    };
    let subject = args.get(first)?;
    if !matches!(callee, "each" | "batch" | "chunk") {
        return Some(subject.text);
    }
    match subject.text {
        "findMany" => args.get(first + 2).map(|t| t.text),
        name => rows.iter().find(|(n, _)| *n == name).map(|(_, m)| *m),
    }
}

/// Keywords, built-ins and generator settings, with what they mean.
const WORDS: [(&str, &str); 60] = [
    (
        "chunk",
        "`chunk(500, rows, (row) => { … })`, or `for (row in Model where condition chunk 500) { … }`: a loop over the rows of a redis model taken that many rows a call, in the order of the index that answers it. It is the whole body of a procedure: each call runs alone on the server and answers where it stopped, and the generated client calls again from there until the rows are done. Not atomic across calls. Refused in PostgreSQL, where `batch` makes a loop set-based.",
    ),
    (
        "fn",
        "`fn name(param: Type, …)[: Type] { … }` declares a routine. One that returns a value is a function and one that does not is a procedure; both are callable from other routines and from the clients. An attribute before it says what else runs it: `@procedure`, `@trigger(before|after, [insert, update, delete], on: Model[, when: condition])` with the parameters `new: Model?` and `old: Model?`, or `@action` / `@action(in: datasource)` for one a client runs. Runs on PostgreSQL.",
    ),
    (
        "findOne",
        "`findOne(Model, { field: value })` or `findOne(Model, (row) => condition)`: the first matching row in primary key order, or null. Only in `let`.",
    ),
    (
        "findMany",
        "`findMany(Model)`, `findMany(Model, { field: value })` or `findMany(Model, (row) => condition)`: the matching rows in primary key order, for `each`, `batch` or an action's `return`. A variable that holds them reads them where it is used, so nothing may write between the two.",
    ),
    (
        "each",
        "`each(rows, (row) => { … })` runs the body once per row, in primary key order, inside the database. Each run sees what the one before it wrote.",
    ),
    (
        "batch",
        "`batch(datasource, rows, (row) => { … })`: a loop that must run as set-based statements. It names its datasource, and every model in it must belong to that datasource. The body is reads (`findOne` by key), then checks (`if (…) { raise(…) }`), then one write per model; it is accepted only when the schema's keys show that no row's run reads or rewrites what another's wrote, and refused with the reason otherwise.",
    ),
    (
        "afterCommit",
        "`afterCommit(() => set(RedisModel, { … }))` in an action: the values are taken in the transaction and the redis write is made after the database commits. It holds only `set` and `delete` of redis models, and those are refused outside it.",
    ),
    (
        "procedure",
        "`@procedure` before `fn` says the routine changes data and returns nothing; a `fn` without a return type is one already. The older form is `procedure name(param: Type, …) { … }`.",
    ),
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
        "Older form of `fn name(…): Type { … }`: a routine that returns a value. Callable from other routines and from the clients: `name(db, { … })` in TypeScript, `db.Name(ctx, …)` in Go. Runs on PostgreSQL.",
    ),
    (
        "trigger",
        "`@trigger(before|after, [insert, update, delete], on: Model[, when: condition])` before `fn name(new: Model?, old: Model?) { … }` runs it once per changed row. `new` is the row being written, `old` the row before. The older form is `trigger name before|after insert, update, delete on Model [when (condition)] { … }`.",
    ),
    (
        "action",
        "`@action` or `@action(in: datasource)` before `fn name(param: Type, …)[: Type | Model | Model[]] { … }`: a routine a client runs, `name(db, { … })` in TypeScript, `db.Name(ctx, …)` in Go. It runs in one PostgreSQL database; a write to a redis model goes in `afterCommit`. The older form is `action name(…)[: Type] [in datasource] { … }`.",
    ),
    (
        "let",
        "Declares a variable: `let x = value`, `let x: Type = value`, `let row = findOne(Model, { … })` or `let rows = findMany(Model, { … })`.",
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
        "`for (i in from..to) { … }` counts Ints from `from` up to, not including, `to`. Over rows, `each(rows, (row) => { … })` replaces the older `for (row in Model where condition) { … }`.",
    ),
    (
        "in",
        "`@action(in: datasource)` names the PostgreSQL datasource an action runs in. In a `for`, what the loop runs over.",
    ),
    (
        "return",
        "Ends the routine. A function returns a value on every path; a procedure or trigger returns none. An action with a result returns a value, a row variable (`: Model`) or `findMany(Model, …)` (`: Model[]`).",
    ),
    (
        "raise",
        "`raise(\"message\")` stops with an error. The caller receives the message as written and the change rolls back. The older form is `raise \"message\"`.",
    ),
    (
        "insert",
        "`insert(Model, { field: value, … })`. Every required field without a default must be given. The older form is `insert Model { … }`.",
    ),
    (
        "update",
        "`update(Model, { field: value }, { field: value, … })`: which rows, then the new values. A value computed from the row is a function of it: `(row) => { stock: row.stock - 1 }`. The older form is `update Model set { … } where condition`.",
    ),
    (
        "delete",
        "`delete(Model, { field: value })` or `delete(Model, (row) => condition)`. In an action, `afterCommit(() => delete(RedisModel, { key: value }))` removes one redis row after the database commits. The older form is `delete Model where condition`.",
    ),
    (
        "set",
        "`afterCommit(() => set(RedisModel, { field: value, … }))` in an action writes the whole row of a redis model after the database commits; a column left out is null. The older forms are `set RedisModel { … }` and the `set { … }` of an `update`.",
    ),
    (
        "where",
        "Older form: a condition over the queried model, as in `delete Model where condition`. The function forms take `{ field: value }` or `(row) => condition` instead.",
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
        "Older form of `findOne(Model, { … })`: `one(Model where …)`, the first matching row in primary key order, or null. Only in `let`.",
    ),
    (
        "count",
        "`count(Model)` or `count(Model, { field: value })`: how many rows match. Int.",
    ),
    (
        "exists",
        "`exists(Model, { field: value })`: whether any row matches. Bool.",
    ),
    (
        "sum",
        "`sum(Model, { field: value }, (row) => row.field)`: the sum over matching rows, or null when none match. Which rows may be left out.",
    ),
    (
        "min",
        "`min(Model, { field: value }, (row) => row.field)`: the smallest value, or null when no row matches.",
    ),
    (
        "max",
        "`max(Model, { field: value }, (row) => row.field)`: the largest value, or null when no row matches.",
    ),
    (
        "avg",
        "`avg(Model, { field: value }, (row) => row.field)`: the average, or null when no row matches. Float for Int fields.",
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
/// The function forms, each with the snippet that writes it.
const FORMS: [(&str, &str); 11] = [
    (
        "chunk",
        "chunk(${1:500}, ${2:rows}, (${3:row}) => {\n  $0\n})",
    ),
    ("findOne", "findOne(${1:Model}, { ${2:id}: $3 })"),
    ("findMany", "findMany(${1:Model}, { ${2:field}: $3 })"),
    ("insert", "insert(${1:Model}, { ${2:field}: $3 })"),
    (
        "update",
        "update(${1:Model}, { ${2:id}: $3 }, { ${4:field}: $5 })",
    ),
    ("delete", "delete(${1:Model}, { ${2:id}: $3 })"),
    ("set", "set(${1:Model}, { ${2:field}: $3 })"),
    ("each", "each(${1:rows}, (${2:row}) => {\n  $0\n})"),
    (
        "batch",
        "batch(${1:datasource}, ${2:rows}, (${3:row}) => {\n  $0\n})",
    ),
    ("afterCommit", "afterCommit(() => $0)"),
    ("raise", "raise(\"$1\")"),
];
/// Forms whose first argument is a model.
const MODEL_FIRST: [&str; 13] = [
    "findOne", "findMany", "insert", "update", "delete", "set", "count", "exists", "sum", "min",
    "max", "avg", "one",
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
const EXAMPLES: [(&str, &str); 42] = [
    (
        "chunk",
        "chunk(500, findMany(Session, { tier: \"trial\" }), (s) => {\n  delete(Session, { token: s.token })\n})",
    ),
    (
        "fn",
        "fn orderTotal(orderId: Int): Int {\n  return coalesce(sum(OrderItem, { orderId: orderId }, (item) => item.qty * item.unitPrice), 0)\n}",
    ),
    (
        "procedure",
        "@procedure\nfn restock(productId: Int, amount: Int) {\n  update(Product, { id: productId }, (product) => { stock: product.stock + amount })\n}",
    ),
    (
        "trigger",
        "@trigger(after, [insert, update, delete], on: OrderItem)\nfn keepOrderTotal(new: OrderItem?, old: OrderItem?) {\n  let orderId = coalesce(new.orderId, old.orderId)\n  update(Order, { id: orderId }, { total: orderTotal(orderId) })\n}",
    ),
    (
        "action",
        "@action(in: store)\nfn signOut(token: Text) {\n  afterCommit(() => delete(SessionCache, { token: token }))\n}",
    ),
    ("findOne", "let order = findOne(Order, { id: orderId })"),
    (
        "findMany",
        "let items = findMany(OrderItem, { orderId: orderId })",
    ),
    (
        "each",
        "each(items, (item) => {\n  update(Product, { id: item.productId }, (product) => { stock: product.stock - item.qty })\n})",
    ),
    (
        "batch",
        "batch(store, items, (item) => {\n  update(Product, { id: item.productId }, (product) => { stock: product.stock - item.qty })\n})",
    ),
    (
        "afterCommit",
        "afterCommit(() => set(SessionCache, { token: token, customerId: customer.id }))",
    ),
    ("let", "let total = orderTotal(orderId)"),
    (
        "if",
        "if (amount <= 0) {\n  raise(\"amount must be positive\")\n}",
    ),
    ("for", "for (i in 0..count) {\n  total = total + i\n}"),
    ("return", "return coalesce(total, 0)"),
    ("raise", "raise(\"not enough stock\")"),
    (
        "insert",
        "insert(StockEvent, { productId: new.id, delta: new.stock - old.stock })",
    ),
    (
        "update",
        "update(Product, { id: productId }, (product) => { stock: product.stock + amount })",
    ),
    ("delete", "delete(Review, { productId: id })"),
    (
        "when",
        "@trigger(after, [update], on: Product, when: old.stock != new.stock)\nfn audit(new: Product?, old: Product?) { … }",
    ),
    (
        "count",
        "if (count(OrderItem, { orderId: id }) == 0) {\n  raise(\"empty order\")\n}",
    ),
    (
        "exists",
        "if (exists(Review, (review) => review.productId == id && review.rating < 2)) { … }",
    ),
    (
        "sum",
        "let total = sum(OrderItem, { orderId: orderId }, (item) => item.qty * item.unitPrice)",
    ),
    (
        "min",
        "let cheapest = min(Product, { categoryId: id }, (product) => product.price)",
    ),
    (
        "max",
        "let latest = max(Order, { customerId: id }, (order) => order.createdAt)",
    ),
    (
        "avg",
        "let rating = avg(Review, { productId: id }, (review) => review.rating)",
    ),
    ("now", "update(Order, { id: orderId }, { paidAt: now() })"),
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
        "@trigger(before, [update], on: Product)\nfn touch(new: Product?) {\n  new.updatedAt = now()\n}",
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
            | "fn"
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
            label: "fn".into(),
            kind: KEYWORD,
            insert: Some("fn ${1:name}(${2:id}: ${3:Int}): ${4:Int} {\n  $0\n}".into()),
            doc: "A routine. With a return type it is a function; without one, a procedure. Runs on PostgreSQL.",
        },
        Entry {
            label: "@procedure".into(),
            kind: KEYWORD,
            insert: Some("@procedure\nfn ${1:name}(${2:id}: ${3:Int}) {\n  $0\n}".into()),
            doc: "A routine that changes data and returns nothing. Runs on PostgreSQL.",
        },
        Entry {
            label: "@trigger".into(),
            kind: KEYWORD,
            insert: Some(
                "@trigger(${1:before}, [${2:update}], on: ${3:Model})\nfn ${4:name}(new: ${3:Model}?, old: ${3:Model}?) {\n  $0\n}".into(),
            ),
            doc: "Runs once per changed row of a model. Runs on PostgreSQL.",
        },
        Entry {
            label: "@action".into(),
            kind: KEYWORD,
            insert: Some("@action\nfn ${1:name}(${2:id}: ${3:Int}) {\n  $0\n}".into()),
            doc: "An operation a client runs: one PostgreSQL database, then writes to redis after it commits.",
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
const DATASOURCE: [(&str, &str); 5] = [
    (
        "outbox",
        "Datasource setting, redis only: what versions the writes actions queue for this datasource carry. `clock` (the default): the PostgreSQL server's clock; actions do not wait for each other, and after a failover to a server whose clock is behind, writes are refused as older until it catches up. `counter`: a counter kept in the database under the server's timeline; the order is the order of the writes and survives a failover, and actions that write redis take turns.",
    ),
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
    let callee = match (last, before.len()) {
        ("(", 2..) => before[before.len() - 2].text,
        _ => "",
    };
    // The first argument of `batch` is the datasource it runs in.
    if callee == "batch" {
        return Some(entries(
            document
                .generators
                .iter()
                .filter(|g| g.datasource)
                .map(|g| g.name.text),
            MODULE,
        ));
    }
    // After a word that names a model, or as the first argument of a form that takes one:
    // the models.
    if matches!(last, "insert" | "update" | "delete" | "in" | "on") || MODEL_FIRST.contains(&callee)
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
        .chain(["else", "null", "true", "false"].iter())
        // A word that is a function form is offered as one, below.
        .filter(|w| !FORMS.iter().any(|(form, _)| form == *w))
        .map(|w| Entry {
            label: w.to_string(),
            kind: KEYWORD,
            insert: None,
            doc: word(w).unwrap_or(""),
        })
        .collect();
    out.extend(FORMS.iter().map(|(name, insert)| Entry {
        label: name.to_string(),
        kind: FUNCTION,
        insert: Some(insert.to_string()),
        doc: word(name).unwrap_or(""),
    }));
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
    let rest = (header.strip_prefix("fn ")).or_else(|| header.strip_prefix("function "))?;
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

/// The older keyword forms in the file's routines, each with what replaces it. They parse
/// as before; an editor shows them as deprecated.
pub(super) fn deprecated<'a>(document: &Document<'a>) -> Vec<(Token<'a>, String)> {
    let code = &document.code;
    let mut out = Vec::new();
    for routine in &document.routines {
        let same = |t: &Token| (t.line, t.col) == (routine.name.line, routine.name.col);
        let Some(name) = code.iter().position(same) else {
            continue;
        };
        let keyword = code[name.saturating_sub(1)];
        let replaced = match keyword.text {
            "function" => "`fn name(…): Type { … }`",
            "procedure" => "`fn name(…) { … }`, with `@procedure` before it to say so",
            "trigger" => {
                "`@trigger(before|after, [events], on: Model)` before `fn name(new: Model?, old: Model?) { … }`"
            }
            "action" => "`@action` before `fn name(…) { … }`",
            _ => "",
        };
        if !replaced.is_empty() {
            out.push((
                keyword,
                format!("`{}` is the older form: write {replaced}", keyword.text),
            ));
        }
        // From the body's brace on: a header has `insert`, `update` and `in` of its own.
        let body = (name..code.len())
            .skip_while(|&i| code[i].text != "{")
            .take_while(|&i| code[i].line <= routine.end);
        for i in body {
            let token = code[i];
            let next = |k: usize| code.get(i + k).map_or("", |t| t.text);
            let kind = |k: usize| code.get(i + k).map(|t| t.kind);
            if token.kind != Kind::Ident || code[i - 1].text == "." {
                continue;
            }
            let ranged = || {
                (code[i..].iter())
                    .take_while(|t| t.text != ")")
                    .any(|t| t.text == "..")
            };
            let form = match token.text {
                "where" if next(1) != ":" => "`{ field: value }` or `(row) => condition`",
                "raise" if kind(1) == Some(Kind::Str) => "`raise(\"message\")`",
                "insert" if kind(1) == Some(Kind::Ident) => "`insert(Model, { field: value })`",
                "update" if kind(1) == Some(Kind::Ident) => {
                    "`update(Model, { field: value }, { field: value })`"
                }
                "delete" if kind(1) == Some(Kind::Ident) => "`delete(Model, { field: value })`",
                "set" if kind(1) == Some(Kind::Ident) => {
                    "`afterCommit(() => set(Model, { field: value }))`"
                }
                "one" if next(1) == "(" => "`findOne(Model, { field: value })`",
                "all" if next(1) == "(" => "`findMany(Model, { field: value })`",
                "for" if next(1) == "(" && next(3) == "in" && !ranged() => {
                    "`each(findMany(Model, { field: value }), (row) => { … })`"
                }
                _ => continue,
            };
            out.push((
                token,
                format!("`{}` is the older form: write {form}", token.text),
            ));
        }
    }
    out
}
