//! `udb import prisma`: one or more Prisma schema files (a multi-file Prisma schema is
//! several) to one udb schema. The conversion is exact or refused: every construct that
//! udb cannot hold as Prisma's migrations made it is reported at its place in the Prisma
//! file, as `file:line:col: message`, and nothing is produced.
//!
//! The Prisma text is read by a small tokenizer and parser of its own (datasource,
//! generator, enum and model blocks). The udb text it produces is then parsed by
//! [`crate::parse`] and laid out by [`crate::format`]; a failure there is a bug here.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// A converted schema: the udb text, and notes for things that convert but behave
/// differently (printed, not errors).
#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    pub schema: String,
    pub notes: Vec<String>,
}

/// PostgreSQL's limit on identifier length, in bytes.
const MAX_IDENT: usize = 63;

/// Converts the Prisma files, each `(name, text)`, into one udb schema. On refusal, every
/// message, each `name:line:col: message`, in file order.
pub fn import(files: &[(String, String)]) -> Result<Import, Vec<String>> {
    let mut blocks = Vec::new();
    let mut errors = Vec::new();
    for (index, (name, text)) in files.iter().enumerate() {
        match parse_file(text) {
            Ok(found) => blocks.extend(found.into_iter().map(|mut b| {
                b.file = index;
                b
            })),
            Err((pos, message)) => errors.push(format!("{name}:{}:{}: {message}", pos.0, pos.1)),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut ctx = Ctx {
        files,
        blocks: &blocks,
        errors: Vec::new(),
        notes: Vec::new(),
    };
    let text = ctx.convert();
    if !ctx.errors.is_empty() {
        return Err(ctx.errors);
    }
    // The text is udb's by construction; a schema it refuses is a converter bug, said so.
    if let Err(e) = crate::parse(&text).and_then(|s| s.validate()) {
        return Err(vec![format!(
            "udb import prisma produced a schema udb refuses (a bug in the importer), at line {}:{}: {}\n{text}",
            e.line, e.column, e.message
        )]);
    }
    let schema = crate::format(&text).map_err(|e| vec![e.to_string()])?;
    Ok(Import {
        schema,
        notes: ctx.notes,
    })
}

// ---------------------------------------------------------------------------------------
// Tokens

type Pos = (usize, usize);

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(String),
    Punct(char),
    /// `@` (1) or `@@` (2).
    At(u8),
    Newline,
    /// A `///` comment's text.
    Doc(String),
}

type PResult<T> = Result<T, (Pos, String)>;

fn tokens(text: &str) -> PResult<Vec<(Tok, Pos)>> {
    let chars: Vec<char> = text.chars().collect();
    let (mut i, mut line, mut col) = (0, 1, 1);
    let mut out = Vec::new();
    // Advances over `n` characters on one line.
    macro_rules! step {
        ($n:expr) => {{
            i += $n;
            col += $n;
        }};
    }
    while i < chars.len() {
        let c = chars[i];
        let pos = (line, col);
        if c == '\n' {
            out.push((Tok::Newline, pos));
            i += 1;
            line += 1;
            col = 1;
        } else if c.is_whitespace() {
            step!(1);
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            let start = i;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            let comment: String = chars[start..i].iter().collect();
            col += i - start;
            if let Some(doc) = comment.strip_prefix("///") {
                out.push((Tok::Doc(doc.trim().to_string()), pos));
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            col += i - start;
            out.push((Tok::Ident(chars[start..i].iter().collect()), pos));
        } else if c.is_ascii_digit()
            || (c == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            i += 1;
            // Digits, a fraction, an exponent: a sign only right after `e`.
            let part = |prev: char, c: char| match c {
                '+' | '-' => matches!(prev, 'e' | 'E'),
                c => c.is_ascii_alphanumeric() || c == '.',
            };
            while i < chars.len() && part(chars[i - 1], chars[i]) {
                i += 1;
            }
            col += i - start;
            out.push((Tok::Num(chars[start..i].iter().collect()), pos));
        } else if c == '"' {
            let mut s = String::new();
            step!(1);
            loop {
                match chars.get(i) {
                    None | Some('\n') => return Err((pos, "unterminated string".into())),
                    Some('"') => {
                        step!(1);
                        break;
                    }
                    Some('\\') => {
                        let escaped = match chars.get(i + 1) {
                            Some('"') => '"',
                            Some('\\') => '\\',
                            Some('/') => '/',
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some('r') => '\r',
                            Some('b') => '\u{8}',
                            Some('f') => '\u{c}',
                            Some('u') => {
                                let hex: String =
                                    chars.get(i + 2..i + 6).unwrap_or(&[]).iter().collect();
                                let code = u32::from_str_radix(&hex, 16)
                                    .ok()
                                    .and_then(char::from_u32)
                                    .ok_or((
                                        (line, col),
                                        "a \\u escape needs four hex digits".to_string(),
                                    ))?;
                                s.push(code);
                                step!(6);
                                continue;
                            }
                            _ => return Err(((line, col), "unknown string escape".into())),
                        };
                        s.push(escaped);
                        step!(2);
                    }
                    Some(c) => {
                        s.push(*c);
                        step!(1);
                    }
                }
            }
            out.push((Tok::Str(s), pos));
        } else if c == '@' {
            let n = if chars.get(i + 1) == Some(&'@') { 2 } else { 1 };
            out.push((Tok::At(n as u8), pos));
            step!(n);
        } else if "{}()[],:=?.".contains(c) {
            out.push((Tok::Punct(c), pos));
            step!(1);
        } else {
            return Err((pos, format!("unexpected `{c}`")));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Syntax

#[derive(Debug, Clone)]
enum Expr {
    Str(String, Pos),
    Num(String, Pos),
    Ident(String, Pos),
    Call(String, Vec<Arg>, Pos),
    List(Vec<Expr>, Pos),
}

impl Expr {
    fn pos(&self) -> Pos {
        match self {
            Expr::Str(_, p)
            | Expr::Num(_, p)
            | Expr::Ident(_, p)
            | Expr::Call(_, _, p)
            | Expr::List(_, p) => *p,
        }
    }
}

#[derive(Debug, Clone)]
struct Arg {
    key: Option<String>,
    value: Expr,
    pos: Pos,
}

#[derive(Debug, Clone)]
struct Attr {
    /// `id`, `db.VarChar`, `index`: without the `@` or `@@`.
    name: String,
    args: Vec<Arg>,
    pos: Pos,
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    pos: Pos,
    /// Empty for an enum value.
    ty: String,
    ty_pos: Pos,
    /// `Unsupported("tsvector")`: the type's text.
    unsupported: Option<String>,
    list: bool,
    optional: bool,
    attrs: Vec<Attr>,
    doc: Vec<String>,
}

#[derive(Debug, Clone)]
struct Block {
    kind: String,
    name: String,
    pos: Pos,
    fields: Vec<Field>,
    attrs: Vec<Attr>,
    /// `key = value` lines of a datasource or generator.
    props: Vec<(String, Expr, Pos)>,
    doc: Vec<String>,
    file: usize,
}

struct Parser {
    toks: Vec<(Tok, Pos)>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i).map(|t| &t.0)
    }
    fn pos(&self) -> Pos {
        self.toks
            .get(self.i)
            .or(self.toks.last())
            .map_or((1, 1), |t| t.1)
    }
    fn next(&mut self) -> Option<(Tok, Pos)> {
        let t = self.toks.get(self.i).cloned();
        self.i += 1;
        t
    }
    fn fail<T>(&self, message: impl Into<String>) -> PResult<T> {
        Err((self.pos(), message.into()))
    }
    fn punct(&mut self, c: char) -> PResult<()> {
        match self.peek() {
            Some(Tok::Punct(p)) if *p == c => {
                self.i += 1;
                Ok(())
            }
            _ => self.fail(format!("expected `{c}`")),
        }
    }
    fn is_punct(&self, c: char) -> bool {
        matches!(self.peek(), Some(Tok::Punct(p)) if *p == c)
    }
    fn ident(&mut self) -> PResult<(String, Pos)> {
        match self.next() {
            Some((Tok::Ident(name), pos)) => Ok((name, pos)),
            _ => {
                self.i -= 1;
                self.fail("expected a name")
            }
        }
    }
    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Some(Tok::Newline)) {
            self.i += 1;
        }
    }
    /// Newlines and doc comments between tokens inside brackets.
    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(Tok::Newline | Tok::Doc(_))) {
            self.i += 1;
        }
    }
    fn expr(&mut self) -> PResult<Expr> {
        self.skip_space();
        let Some((tok, pos)) = self.next() else {
            return self.fail("expected a value");
        };
        Ok(match tok {
            Tok::Str(s) => Expr::Str(s, pos),
            Tok::Num(n) => Expr::Num(n, pos),
            Tok::Ident(name) => {
                if self.is_punct('(') {
                    Expr::Call(name, self.args()?, pos)
                } else {
                    Expr::Ident(name, pos)
                }
            }
            Tok::Punct('[') => {
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    if self.is_punct(']') {
                        self.i += 1;
                        break;
                    }
                    items.push(self.expr()?);
                    self.skip_space();
                    if self.is_punct(',') {
                        self.i += 1;
                    } else if !self.is_punct(']') {
                        return self.fail("expected `,` or `]`");
                    }
                }
                Expr::List(items, pos)
            }
            _ => {
                self.i -= 1;
                return self.fail("expected a value");
            }
        })
    }
    /// `(a, key: b)`.
    fn args(&mut self) -> PResult<Vec<Arg>> {
        self.punct('(')?;
        let mut args = Vec::new();
        loop {
            self.skip_space();
            if self.is_punct(')') {
                self.i += 1;
                return Ok(args);
            }
            let pos = self.pos();
            let key = match (self.toks.get(self.i), self.toks.get(self.i + 1)) {
                (Some((Tok::Ident(k), _)), Some((Tok::Punct(':'), _))) => {
                    let k = k.clone();
                    self.i += 2;
                    Some(k)
                }
                _ => None,
            };
            let value = self.expr()?;
            args.push(Arg { key, value, pos });
            self.skip_space();
            if self.is_punct(',') {
                self.i += 1;
            } else if !self.is_punct(')') {
                return self.fail("expected `,` or `)`");
            }
        }
    }
    /// After `@` or `@@`: `name`, `db.VarChar`, then arguments when `(` follows.
    fn attr(&mut self, pos: Pos) -> PResult<Attr> {
        let (mut name, _) = self.ident()?;
        while self.is_punct('.') {
            self.i += 1;
            name.push('.');
            name.push_str(&self.ident()?.0);
        }
        let args = if self.is_punct('(') {
            self.args()?
        } else {
            Vec::new()
        };
        Ok(Attr { name, args, pos })
    }
    /// The end of a line inside a block: a newline, a trailing doc comment, or the `}`.
    fn end_line(&mut self, doc: &mut Vec<String>) -> PResult<()> {
        match self.peek() {
            Some(Tok::Newline) => {
                self.i += 1;
                Ok(())
            }
            Some(Tok::Doc(d)) => {
                doc.push(d.clone());
                self.i += 1;
                Ok(())
            }
            Some(Tok::Punct('}')) => Ok(()),
            _ => self.fail("expected the end of the line"),
        }
    }
}

fn parse_file(text: &str) -> PResult<Vec<Block>> {
    let mut p = Parser {
        toks: tokens(text)?,
        i: 0,
    };
    let mut blocks = Vec::new();
    let mut doc = Vec::new();
    loop {
        p.skip_newlines();
        let Some(tok) = p.peek().cloned() else {
            return Ok(blocks);
        };
        if let Tok::Doc(d) = tok {
            doc.push(d);
            p.i += 1;
            continue;
        }
        let (kind, pos) = p.ident()?;
        if !matches!(
            kind.as_str(),
            "datasource" | "generator" | "model" | "enum" | "view" | "type"
        ) {
            return Err((
                pos,
                format!("expected datasource, generator, model, enum, view or type, not `{kind}`"),
            ));
        }
        let (name, _) = p.ident()?;
        p.punct('{')?;
        let mut block = Block {
            kind,
            name,
            pos,
            fields: Vec::new(),
            attrs: Vec::new(),
            props: Vec::new(),
            doc: std::mem::take(&mut doc),
            file: 0,
        };
        let mut line_doc = Vec::new();
        loop {
            p.skip_newlines();
            match p.peek().cloned() {
                None => return p.fail("`}` is missing"),
                Some(Tok::Punct('}')) => {
                    p.i += 1;
                    break;
                }
                Some(Tok::Doc(d)) => {
                    line_doc.push(d);
                    p.i += 1;
                }
                Some(Tok::At(2)) => {
                    let at = p.pos();
                    p.i += 1;
                    block.attrs.push(p.attr(at)?);
                    let mut ignored = Vec::new();
                    p.end_line(&mut ignored)?;
                    line_doc.clear();
                }
                Some(Tok::Ident(_))
                    if matches!(block.kind.as_str(), "datasource" | "generator") =>
                {
                    let (key, at) = p.ident()?;
                    p.punct('=')?;
                    let value = p.expr()?;
                    block.props.push((key, value, at));
                    let mut ignored = Vec::new();
                    p.end_line(&mut ignored)?;
                }
                Some(Tok::Ident(_)) => {
                    let (name, at) = p.ident()?;
                    let mut field = Field {
                        name,
                        pos: at,
                        ty: String::new(),
                        ty_pos: at,
                        unsupported: None,
                        list: false,
                        optional: false,
                        attrs: Vec::new(),
                        doc: std::mem::take(&mut line_doc),
                    };
                    if block.kind != "enum" {
                        let (ty, ty_pos) = p.ident()?;
                        field.ty_pos = ty_pos;
                        if p.is_punct('(') {
                            let args = p.args()?;
                            match (ty.as_str(), args.as_slice()) {
                                (
                                    "Unsupported",
                                    [
                                        Arg {
                                            key: None,
                                            value: Expr::Str(s, _),
                                            ..
                                        },
                                    ],
                                ) => field.unsupported = Some(s.clone()),
                                _ => return Err((ty_pos, format!("`{ty}(…)` is not a type"))),
                            }
                        }
                        field.ty = ty;
                        if p.is_punct('[') {
                            p.i += 1;
                            p.punct(']')?;
                            field.list = true;
                        }
                        if p.is_punct('?') {
                            p.i += 1;
                            field.optional = true;
                        }
                    }
                    while let Some(Tok::At(n)) = p.peek().cloned() {
                        let at = p.pos();
                        if n == 2 {
                            return p.fail("a block attribute `@@` goes on a line of its own");
                        }
                        p.i += 1;
                        field.attrs.push(p.attr(at)?);
                    }
                    p.end_line(&mut field.doc)?;
                    block.fields.push(field);
                }
                Some(_) => return p.fail("expected a field, an attribute or `}`"),
            }
        }
        blocks.push(block);
    }
}

// ---------------------------------------------------------------------------------------
// Conversion

struct Ctx<'a> {
    files: &'a [(String, String)],
    blocks: &'a [Block],
    errors: Vec<String>,
    notes: Vec<String>,
}

/// Arguments of one attribute, taken by name (or the first positional one), so that what is
/// left over can be refused.
struct Args {
    args: Vec<Arg>,
}

impl Args {
    fn new(attr: &Attr) -> Self {
        Args {
            args: attr.args.clone(),
        }
    }
    /// The argument named `key`, or the positional one when `positional` (the first).
    fn take(&mut self, key: &str, positional: bool) -> Option<Expr> {
        let at = self
            .args
            .iter()
            .position(|a| a.key.as_deref() == Some(key) || (positional && a.key.is_none()))?;
        Some(self.args.remove(at).value)
    }
}

/// A field of a model as udb sees it.
#[derive(Clone)]
struct Scalar {
    /// `Text`, `Int`, `Timestamp(3)`, an enum's name.
    ty: String,
    /// `Int32`, `NoTimeZone`, … for `@db(…)`.
    db: Option<&'static str>,
}

fn snake(camel: &str) -> String {
    let camel = camel
        .replace("TimestampTz", "Timestamptz")
        .replace("TimeTz", "Timetz")
        .replace("MinMax", "Minmax");
    let mut out = String::new();
    let chars: Vec<char> = camel.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase()
            && i > 0
            && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit())
        {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// udb string literal. A line break cannot be written in one.
fn quoted(text: &str) -> Option<String> {
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// A column as an SQL expression names it.
fn sql_ident(column: &str) -> String {
    let plain = column
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && column
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    match plain {
        true => column.to_string(),
        false => format!("\"{}\"", column.replace('"', "\"\"")),
    }
}

fn sql_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

impl<'a> Ctx<'a> {
    fn refuse(&mut self, file: usize, pos: Pos, message: impl Into<String>) {
        let name = &self.files[file].0;
        self.errors
            .push(format!("{name}:{}:{}: {}", pos.0, pos.1, message.into()));
    }
    fn note(&mut self, file: usize, pos: Pos, message: impl Into<String>) {
        let name = &self.files[file].0;
        self.notes.push(format!(
            "{name}:{}:{}: note: {}",
            pos.0,
            pos.1,
            message.into()
        ));
    }
    /// A string for the udb text, or a refusal at `pos`.
    fn q(&mut self, file: usize, pos: Pos, text: &str) -> String {
        quoted(text).unwrap_or_else(|| {
            self.refuse(
                file,
                pos,
                "this string holds a line break or another control character, which a udb string cannot",
            );
            "\"\"".into()
        })
    }
    /// Arguments left over after an attribute was read: each is refused.
    fn leftover(&mut self, file: usize, attr: &str, args: Args) {
        for arg in args.args {
            let what = arg
                .key
                .map_or("an argument".to_string(), |k| format!("`{k}:`"));
            self.refuse(
                file,
                arg.pos,
                format!("{attr}: {what} has no udb equivalent"),
            );
        }
    }

    fn model(&self, name: &str) -> Option<&'a Block> {
        self.blocks
            .iter()
            .find(|b| b.kind == "model" && b.name == name)
    }
    fn is_enum(&self, name: &str) -> bool {
        self.blocks
            .iter()
            .any(|b| b.kind == "enum" && b.name == name)
    }

    fn convert(&mut self) -> String {
        // File names without their directories, so the text does not depend on where it ran.
        let names: Vec<&str> = self
            .files
            .iter()
            .map(|f| f.0.rsplit(['/', '\\']).next().unwrap_or(&f.0))
            .collect();
        let mut out = format!(
            "// Converted from Prisma by `udb import prisma {}`.\n",
            names.join(" ")
        );
        let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
        let mut providers = 0;
        for block in self.blocks {
            if matches!(block.kind.as_str(), "model" | "enum" | "view" | "type")
                && seen.insert(&block.name, ()).is_some()
            {
                self.refuse(
                    block.file,
                    block.pos,
                    format!("`{}` is declared twice", block.name),
                );
            }
            match block.kind.as_str() {
                "datasource" => {
                    providers += 1;
                    self.datasource(block);
                }
                "generator" => {}
                "view" => self.refuse(
                    block.file,
                    block.pos,
                    "a view is not converted: udb has no views; declare it in SQL outside the schema",
                ),
                "type" => self.refuse(
                    block.file,
                    block.pos,
                    "a composite `type` is MongoDB's; PostgreSQL has none",
                ),
                _ => {}
            }
        }
        if providers > 1 {
            let block = self.blocks.iter().filter(|b| b.kind == "datasource").nth(1);
            if let Some(b) = block {
                self.refuse(b.file, b.pos, "a Prisma schema has one datasource");
            }
        }
        for block in self.blocks.iter().filter(|b| b.kind == "enum") {
            out.push('\n');
            out.push_str(&self.enumeration(block));
        }
        for block in self.blocks.iter().filter(|b| b.kind == "model") {
            out.push('\n');
            out.push_str(&self.model_text(block));
        }
        out
    }

    fn datasource(&mut self, block: &Block) {
        for (key, value, pos) in &block.props {
            match (key.as_str(), value) {
                ("provider", Expr::Str(p, _)) if p == "postgresql" => {}
                ("provider", other) => self.refuse(
                    block.file,
                    other.pos(),
                    "the datasource's provider must be \"postgresql\": udb imports PostgreSQL schemas",
                ),
                ("relationMode", Expr::Str(m, _)) if m == "foreignKeys" => {}
                ("relationMode", _) => self.refuse(
                    block.file,
                    *pos,
                    "relationMode \"prisma\" keeps no foreign keys in the database; udb's relations are foreign keys",
                ),
                // Connection settings and the schema list say nothing about the tables.
                _ => {}
            }
        }
    }

    fn enumeration(&mut self, block: &Block) -> String {
        let mut out = String::new();
        for d in &block.doc {
            let _ = writeln!(out, "/// {d}");
        }
        let _ = writeln!(out, "enum {} {{", block.name);
        for value in &block.fields {
            for d in &value.doc {
                let _ = writeln!(out, "  /// {d}");
            }
            for attr in &value.attrs {
                let message = match attr.name.as_str() {
                    "map" => "@map on an enum value: udb stores a value as it is named",
                    _ => "this enum value attribute has no udb equivalent",
                };
                self.refuse(block.file, attr.pos, message);
            }
            let _ = writeln!(out, "  {}", value.name);
        }
        for attr in &block.attrs {
            let message = match attr.name.as_str() {
                "map" => "@@map on an enum: udb names the type as the enum is named",
                "schema" => "@@schema on an enum: udb keeps enum types in `public`",
                _ => "this enum attribute has no udb equivalent",
            };
            self.refuse(block.file, attr.pos, message);
        }
        out.push_str("}\n");
        out
    }

    /// The table a model is stored in.
    fn table(&self, model: &Block) -> String {
        model
            .attrs
            .iter()
            .find(|a| a.name == "map")
            .and_then(|a| a.args.first())
            .and_then(|a| match &a.value {
                Expr::Str(s, _) => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_else(|| model.name.clone())
    }

    /// The column a field is stored in.
    fn column(&self, field: &Field) -> String {
        field
            .attrs
            .iter()
            .find(|a| a.name == "map")
            .and_then(|a| a.args.first())
            .and_then(|a| match &a.value {
                Expr::Str(s, _) => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_else(|| field.name.clone())
    }

    /// Names in a list such as `fields: [a, b]`, with any per-field arguments
    /// (`a(ops: JsonbPathOps)`).
    fn name_list(
        &mut self,
        file: usize,
        what: &str,
        expr: Option<Expr>,
        at: Pos,
    ) -> Vec<(String, Vec<Arg>, Pos)> {
        match expr {
            Some(Expr::List(items, _)) => items
                .into_iter()
                .filter_map(|item| match item {
                    Expr::Ident(n, p) => Some((n, Vec::new(), p)),
                    Expr::Call(n, args, p) => Some((n, args, p)),
                    other => {
                        self.refuse(file, other.pos(), format!("{what}: expected a field name"));
                        None
                    }
                })
                .collect(),
            Some(other) => {
                self.refuse(
                    file,
                    other.pos(),
                    format!("{what}: expected a list of fields"),
                );
                Vec::new()
            }
            None => {
                self.refuse(file, at, format!("{what} needs a list of fields"));
                Vec::new()
            }
        }
    }

    /// A string argument, or a refusal.
    fn string_arg(&mut self, file: usize, what: &str, expr: Option<Expr>) -> Option<(String, Pos)> {
        match expr {
            None => None,
            Some(Expr::Str(s, p)) => Some((s, p)),
            Some(other) => {
                self.refuse(file, other.pos(), format!("{what}: expected a string"));
                None
            }
        }
    }

    /// udb's type for a Prisma scalar type and its native type attribute, or a refusal.
    fn scalar(&mut self, model: &Block, field: &Field) -> Option<Scalar> {
        let file = model.file;
        let native = field.attrs.iter().find(|a| a.name.starts_with("db."));
        let native_name = native.map(|a| &a.name[3..]);
        let nums: Vec<Option<i64>> = native
            .map(|a| {
                a.args
                    .iter()
                    .map(|arg| match &arg.value {
                        Expr::Num(n, _) => n.parse().ok(),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let at = native.map_or(field.ty_pos, |a| a.pos);
        let plain = |ty: &str| {
            Some(Scalar {
                ty: ty.into(),
                db: None,
            })
        };
        let stored = |ty: &str, db: &'static str| {
            Some(Scalar {
                ty: ty.into(),
                db: Some(db),
            })
        };
        // Precision of a time type: udb takes 0 to 5; 6, PostgreSQL's default, is plain.
        let precision = |nums: &[Option<i64>]| -> Result<Option<i64>, ()> {
            match nums {
                [] => Ok(None),
                [Some(6)] => Ok(None),
                [Some(p)] if (0..=5).contains(p) => Ok(Some(*p)),
                _ => Err(()),
            }
        };
        let refuse_native = |ctx: &mut Self, why: &str| {
            ctx.refuse(
                file,
                at,
                format!(
                    "`{} @db.{}`: {why}",
                    field.ty,
                    native_name.unwrap_or_default()
                ),
            );
            None
        };
        if self.is_enum(&field.ty) {
            if native.is_some() {
                return refuse_native(self, "an enum takes no native type");
            }
            return plain(&field.ty);
        }
        match (field.ty.as_str(), native_name) {
            ("String", None | Some("Text")) => plain("Text"),
            ("String", Some("VarChar")) => match nums.as_slice() {
                [Some(n)] => plain(&format!("Varchar({n})")),
                _ => refuse_native(
                    self,
                    "udb's Varchar has a length; an unlimited varchar has no equivalent",
                ),
            },
            ("String", Some("Uuid")) => plain("Uuid"),
            ("String", Some(_)) => refuse_native(self, "udb has no such text type"),
            ("Boolean", None | Some("Boolean")) => plain("Bool"),
            ("Int", None | Some("Integer")) => stored("Int", "Int32"),
            ("Int", Some("SmallInt")) => stored("Int", "Int16"),
            ("BigInt", None | Some("BigInt")) => plain("Int"),
            ("Float", None | Some("DoublePrecision")) => plain("Float"),
            ("Float", Some("Real")) => stored("Float", "Float32"),
            ("Decimal", Some("Decimal")) => match nums.as_slice() {
                [Some(p), Some(s)] if (1..=38).contains(p) && (0..=*p).contains(s) => {
                    plain(&format!("Decimal({p}, {s})"))
                }
                [Some(_), Some(_)] => {
                    refuse_native(self, "udb's Decimal takes a precision of 1 to 38")
                }
                _ => refuse_native(
                    self,
                    "udb's Decimal has a precision and scale; an unconstrained numeric has no equivalent",
                ),
            },
            ("Decimal", None) => {
                self.refuse(
                    file,
                    field.ty_pos,
                    "`Decimal` is Prisma's decimal(65,30), and udb's Decimal takes a precision of at most 38; give it @db.Decimal(p, s)",
                );
                None
            }
            ("DateTime", None) => stored("Timestamp(3)", "NoTimeZone"),
            ("DateTime", Some("Timestamptz")) => match precision(&nums) {
                Ok(None) => plain("Timestamp"),
                Ok(Some(p)) => plain(&format!("Timestamp({p})")),
                Err(()) => refuse_native(self, "a precision is 0 to 6"),
            },
            ("DateTime", Some("Timestamp")) => match precision(&nums) {
                Ok(None) => stored("Timestamp", "NoTimeZone"),
                Ok(Some(p)) => stored(&format!("Timestamp({p})"), "NoTimeZone"),
                Err(()) => refuse_native(self, "a precision is 0 to 6"),
            },
            ("DateTime", Some("Date")) => plain("Date"),
            ("DateTime", Some("Time")) => match precision(&nums) {
                Ok(None) => plain("Time"),
                Ok(Some(p)) => plain(&format!("Time({p})")),
                Err(()) => refuse_native(self, "a precision is 0 to 6"),
            },
            ("Json", None | Some("JsonB")) => plain("Json"),
            ("Json", Some("Json")) => refuse_native(
                self,
                "udb stores Json as jsonb; a json column has no equivalent",
            ),
            ("Bytes", None | Some("ByteA")) => plain("Bytes"),
            (_, Some(_)) if self.model(&field.ty).is_none() => {
                refuse_native(self, "udb has no such storage")
            }
            _ => {
                self.refuse(file, field.ty_pos, format!("unknown type `{}`", field.ty));
                None
            }
        }
    }

    /// `@default(…)` as udb writes it, or `None` (no default, or refused).
    fn default(
        &mut self,
        model: &Block,
        field: &Field,
        sc: &Scalar,
        attr: &Attr,
    ) -> Option<String> {
        let file = model.file;
        let mut args = Args::new(attr);
        let value = args.take("value", true);
        if let Some(map) = args.take("map", false) {
            self.refuse(
                file,
                map.pos(),
                "@default(map: …): PostgreSQL defaults have no name",
            );
        }
        self.leftover(file, "@default", args);
        let value = value.or_else(|| {
            self.refuse(file, attr.pos, "@default needs a value");
            None
        })?;
        let int = sc.ty == "Int";
        let sql = |ctx: &mut Self, pos: Pos, s: &str| Some(format!("sql: {}", ctx.q(file, pos, s)));
        match value {
            Expr::Call(f, call_args, pos) => match (f.as_str(), call_args.as_slice()) {
                ("autoincrement", []) if int => Some("autoincrement()".into()),
                ("now", []) if sc.ty.starts_with("Timestamp") => Some("now()".into()),
                ("now", []) => sql(self, pos, "CURRENT_TIMESTAMP"),
                ("uuid", version)
                    if version.is_empty()
                        || matches!(version, [Arg { key: None, value: Expr::Num(n, _), .. }] if n == "4") =>
                {
                    match sc.ty.as_str() {
                        "Uuid" => Some("uuid()".into()),
                        "Text" | "Varchar(36)" => sql(self, pos, "gen_random_uuid()::text"),
                        _ => {
                            self.refuse(file, pos, "uuid() on a field that holds no uuid text");
                            None
                        }
                    }
                }
                ("uuid", _) => {
                    self.refuse(file, pos, "uuid(7): the database has no version 7 generator; udb's uuid() is version 4");
                    None
                }
                ("cuid" | "nanoid" | "ulid", _) => {
                    self.note(
                        file,
                        pos,
                        format!(
                            "`{}.{}`: {f}() is generated by Prisma's client, not the database; it has no default in udb, so a create must give the value",
                            model.name, field.name
                        ),
                    );
                    None
                }
                (
                    "dbgenerated",
                    [
                        Arg {
                            key: None,
                            value: Expr::Str(expr, at),
                            ..
                        },
                    ],
                ) => {
                    let sequence = expr
                        .strip_prefix("nextval('")
                        .and_then(|s| s.strip_suffix("'::regclass)"))
                        .filter(|n| crate::valid_name(n));
                    match sequence {
                        Some(name) if int => Some(format!("sequence: \"{name}\"")),
                        // On another type the sequence is the database's own: the default
                        // is its SQL, exactly.
                        Some(_) => sql(self, *at, expr),
                        None if expr.starts_with("nextval(") => {
                            self.refuse(
                                file,
                                *at,
                                "a sequence udb can name is written nextval('name'::regclass), the name of letters, digits and underscores",
                            );
                            None
                        }
                        None => sql(self, *at, expr),
                    }
                }
                ("dbgenerated", _) => {
                    self.refuse(
                        file,
                        pos,
                        "dbgenerated() without its SQL: udb needs the expression the database runs",
                    );
                    None
                }
                _ => {
                    self.refuse(
                        file,
                        pos,
                        format!("@default({f}(…)) has no udb equivalent on this field"),
                    );
                    None
                }
            },
            // An array literal the column's type takes, as Prisma Migrate writes it.
            Expr::List(items, pos) => {
                let mut parts = Vec::new();
                for item in &items {
                    match item {
                        Expr::Num(n, _) => parts.push(n.clone()),
                        Expr::Ident(v, _) => parts.push(v.clone()),
                        Expr::Str(s, _) => parts.push(format!(
                            "\"{}\"",
                            s.replace('\\', "\\\\").replace('"', "\\\"")
                        )),
                        _ => {
                            self.refuse(
                                file,
                                pos,
                                "a list default holds numbers, strings, booleans or enum values",
                            );
                            return None;
                        }
                    }
                }
                let literal = format!("'{{{}}}'", parts.join(",").replace('\'', "''"));
                sql(self, pos, &literal)
            }
            Expr::Num(n, pos) => match sc.ty.as_str() {
                "Int" if n.parse::<i64>().is_ok() => Some(n),
                "Float" if n.parse::<f64>().is_ok_and(f64::is_finite) => {
                    Some(match n.contains(['.', 'e', 'E']) {
                        true => n,
                        false => format!("{n}.0"),
                    })
                }
                t if t.starts_with("Decimal") && n.parse::<f64>().is_ok() => sql(self, pos, &n),
                _ => {
                    self.refuse(
                        file,
                        pos,
                        format!("the default {n} does not fit a {} field", field.ty),
                    );
                    None
                }
            },
            Expr::Ident(b, _) if sc.ty == "Bool" && (b == "true" || b == "false") => Some(b),
            Expr::Ident(v, pos) if self.is_enum(&sc.ty) => {
                let known = self
                    .blocks
                    .iter()
                    .find(|b| b.kind == "enum" && b.name == sc.ty)
                    .is_some_and(|e| e.fields.iter().any(|f| f.name == v));
                if !known {
                    self.refuse(file, pos, format!("`{v}` is not a value of enum {}", sc.ty));
                }
                Some(v)
            }
            Expr::Str(s, pos) => match sc.ty.as_str() {
                "Text" => Some(self.q(file, pos, &s)),
                t if t.starts_with("Varchar") => Some(self.q(file, pos, &s)),
                "Json" => sql(self, pos, &format!("{}::jsonb", sql_literal(&s))),
                "Uuid" => sql(self, pos, &format!("{}::uuid", sql_literal(&s))),
                t if t.starts_with("Decimal") && !s.is_empty() && s.parse::<f64>().is_ok() => {
                    sql(self, pos, &s)
                }
                _ => {
                    self.refuse(
                        file,
                        pos,
                        format!(
                            "a string default on a {} field has no udb equivalent",
                            field.ty
                        ),
                    );
                    None
                }
            },
            other => {
                self.refuse(
                    file,
                    other.pos(),
                    format!("this default does not fit a {} field", field.ty),
                );
                None
            }
        }
    }

    fn model_text(&mut self, model: &Block) -> String {
        let file = model.file;
        let table = self.table(model);
        let columns: BTreeMap<&str, String> = model
            .fields
            .iter()
            .map(|f| (f.name.as_str(), self.column(f)))
            .collect();
        let column = |name: &str| {
            columns
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.to_string())
        };
        let mut lines: Vec<String> = Vec::new();
        let mut tail: Vec<String> = Vec::new();
        // Fields that are not fields in udb: `Unsupported(…)` columns the database computes.
        let mut generated: BTreeSet<String> = BTreeSet::new();
        let mut has_key = false;
        for field in &model.fields {
            for d in &field.doc {
                lines.push(format!("  /// {d}"));
            }
            if let Some(ty) = &field.unsupported {
                if let Some(line) = self.generated_field(model, field, ty) {
                    tail.push(line);
                    generated.insert(field.name.clone());
                }
                continue;
            }
            if let Some(target) = self.model(&field.ty) {
                if let Some(line) = self.relation(model, field, target) {
                    lines.push(line);
                }
                continue;
            }
            let Some(sc) = self.scalar(model, field) else {
                continue;
            };
            let mut line = format!(
                "  {} {}{}{}",
                field.name,
                sc.ty,
                if field.list { "[]" } else { "" },
                if field.optional { "?" } else { "" }
            );
            if let Some(db) = sc.db {
                let _ = write!(line, " @db({db})");
            }
            let mut has_default = false;
            for attr in &field.attrs {
                let mut args = Args::new(attr);
                match attr.name.as_str() {
                    n if n.starts_with("db.") => {}
                    "id" => {
                        has_key = true;
                        line.push_str(" @id");
                        args.take("map", false);
                        self.leftover(file, "@id", args);
                    }
                    "unique" => {
                        let map = args.take("map", false);
                        let map = self.string_arg(file, "@unique(map:)", map);
                        self.leftover(file, "@unique", args);
                        let ours = format!("{table}_{}_key", column(&field.name));
                        match map {
                            Some((name, _)) if name != ours => {
                                let name = self.q(file, attr.pos, &name);
                                tail.push(format!(
                                    "  @@index([{}], name: {name}, unique: true)",
                                    field.name
                                ));
                            }
                            _ if ours.len() > MAX_IDENT => self.refuse(
                                file,
                                attr.pos,
                                format!("the name `{ours}` is longer than PostgreSQL's {MAX_IDENT} bytes, so the database holds a shortened one; give it map: with the name the database has"),
                            ),
                            _ => line.push_str(" @unique"),
                        }
                    }
                    "map" => {
                        let name = args.take("name", true);
                        if let Some((name, pos)) = self.string_arg(file, "@map", name) {
                            let name = self.q(file, pos, &name);
                            let _ = write!(line, " @map({name})");
                        }
                        self.leftover(file, "@map", args);
                    }
                    "updatedAt" => {
                        if !sc.ty.starts_with("Timestamp") {
                            self.refuse(file, attr.pos, "@updatedAt on a field that is not a timestamp");
                        }
                        line.push_str(" @updatedAt");
                        self.leftover(file, "@updatedAt", args);
                    }
                    "default" => {
                        has_default = true;
                        if let Some(d) = self.default(model, field, &sc, attr) {
                            let _ = write!(line, " @default({d})");
                        }
                    }
                    "ignore" => self.refuse(
                        file,
                        attr.pos,
                        "@ignore: udb has no field a client does not see; remove the field or keep it",
                    ),
                    other => self.refuse(
                        file,
                        attr.pos,
                        format!("@{other} has no udb equivalent"),
                    ),
                }
            }
            if field.list {
                self.note(
                    file,
                    field.pos,
                    format!(
                        "`{}.{}`: Prisma Migrate makes a list column without NOT NULL, and udb's `{}[]` is NOT NULL; against such a column a push sets NOT NULL, which fails while a row holds NULL",
                        model.name, field.name, sc.ty
                    ),
                );
            }
            if field.attrs.iter().any(|a| a.name == "updatedAt") && !has_default && !field.optional
            {
                self.note(
                    file,
                    field.pos,
                    format!(
                        "`{}.{}`: Prisma's client also sets @updatedAt on create; udb's trigger sets it on update only, so a create must give it (or add @default(now()))",
                        model.name, field.name
                    ),
                );
            }
            lines.push(line);
        }
        let mut seen_generated = false;
        for attr in &model.attrs {
            let mut args = Args::new(attr);
            match attr.name.as_str() {
                "map" => {
                    let name = args.take("name", true);
                    if let Some((name, pos)) = self.string_arg(file, "@@map", name) {
                        let name = self.q(file, pos, &name);
                        tail.push(format!("  @@map({name})"));
                    }
                    self.leftover(file, "@@map", args);
                }
                "schema" => {
                    let name = args.take("name", true);
                    if let Some((name, pos)) = self.string_arg(file, "@@schema", name) {
                        let name = self.q(file, pos, &name);
                        tail.push(format!("  @@namespace({name})"));
                    }
                    self.leftover(file, "@@schema", args);
                }
                "id" => {
                    has_key = true;
                    let fields = args.take("fields", true);
                    let fields = self.name_list(file, "@@id", fields, attr.pos);
                    // The constraint's name is PostgreSQL's `<table>_pkey` in both.
                    args.take("name", false);
                    args.take("map", false);
                    self.leftover(file, "@@id", args);
                    let names = self.plain_fields(file, "@@id", &fields, &generated);
                    tail.push(format!("  @@id([{}])", names.join(", ")));
                }
                "unique" => {
                    let fields = args.take("fields", true);
                    let fields = self.name_list(file, "@@unique", fields, attr.pos);
                    args.take("name", false);
                    let map = args.take("map", false);
                    let map = self.string_arg(file, "@@unique(map:)", map);
                    let predicate = self.predicate(file, args.take("where", false));
                    self.leftover(file, "@@unique", args);
                    let names = self.plain_fields(file, "@@unique", &fields, &generated);
                    let cols: Vec<String> = names.iter().map(|n| column(n)).collect();
                    let ours = format!("{table}_{}_key", cols.join("_"));
                    let list = names.join(", ");
                    match (map, predicate) {
                        (None, None) if ours.len() > MAX_IDENT => self.refuse(
                            file,
                            attr.pos,
                            format!("the name `{ours}` is longer than PostgreSQL's {MAX_IDENT} bytes, so the database holds a shortened one; give it map: with the name the database has"),
                        ),
                        (None, None) => tail.push(format!("  @@unique([{list}])")),
                        (Some((name, _)), None) if name == ours => {
                            tail.push(format!("  @@unique([{list}])"))
                        }
                        (map, predicate) => {
                            let name = map.map_or(ours, |m| m.0);
                            let name = self.q(file, attr.pos, &name);
                            let mut line = format!("  @@index([{list}], name: {name}, unique: true");
                            if let Some(p) = predicate {
                                let _ = write!(line, ", where: {p}");
                            }
                            line.push(')');
                            tail.push(line);
                        }
                    }
                }
                "index" => {
                    if let Some(line) = self.index(model, attr, &generated, &column, &table) {
                        tail.push(line);
                    }
                }
                "ignore" => self.refuse(
                    file,
                    attr.pos,
                    "@@ignore: udb has no model a client does not see; remove the model or keep it",
                ),
                "fulltext" => self.refuse(
                    file,
                    attr.pos,
                    "@@fulltext is MySQL's and MongoDB's; on PostgreSQL use a GIN index over a tsvector",
                ),
                other => self.refuse(file, attr.pos, format!("@@{other} has no udb equivalent")),
            }
        }
        for line in &tail {
            if line.starts_with("  @@generated(") {
                if seen_generated {
                    self.refuse(
                        file,
                        model.pos,
                        format!(
                            "model `{}` has more than one Unsupported(…) generated column; udb takes one @@generated per model",
                            model.name
                        ),
                    );
                }
                seen_generated = true;
            }
        }
        if !has_key {
            self.refuse(
                file,
                model.pos,
                format!(
                    "model `{}` has no @id or @@id; udb needs a primary key",
                    model.name
                ),
            );
        }
        let mut out = String::new();
        for d in &model.doc {
            let _ = writeln!(out, "/// {d}");
        }
        let _ = writeln!(out, "model {} {{", model.name);
        for line in &lines {
            let _ = writeln!(out, "{line}");
        }
        if !tail.is_empty() {
            out.push('\n');
            for line in &tail {
                let _ = writeln!(out, "{line}");
            }
        }
        out.push_str("}\n");
        out
    }

    /// The field names of a key or unique set; a generated column cannot be one.
    fn plain_fields(
        &mut self,
        file: usize,
        what: &str,
        fields: &[(String, Vec<Arg>, Pos)],
        generated: &BTreeSet<String>,
    ) -> Vec<String> {
        for (name, args, pos) in fields {
            if generated.contains(name) {
                self.refuse(
                    file,
                    *pos,
                    format!("{what}: `{name}` is a generated column, which udb keys cannot hold"),
                );
            }
            for arg in args {
                let what = arg.key.clone().unwrap_or_default();
                self.refuse(
                    file,
                    arg.pos,
                    format!("{what}: per-field `{what}:` has no udb equivalent in a key"),
                );
            }
        }
        fields.iter().map(|f| f.0.clone()).collect()
    }

    /// `where: raw("SQL")` as a udb string.
    fn predicate(&mut self, file: usize, expr: Option<Expr>) -> Option<String> {
        match expr? {
            Expr::Call(f, args, pos) if f == "raw" => match args.as_slice() {
                [
                    Arg {
                        key: None,
                        value: Expr::Str(sql, at),
                        ..
                    },
                ] => Some(self.q(file, *at, sql)),
                _ => {
                    self.refuse(file, pos, "where: raw(…) takes one string");
                    None
                }
            },
            other => {
                self.refuse(
                    file,
                    other.pos(),
                    "where: only raw(\"SQL\") converts; write the condition as SQL",
                );
                None
            }
        }
    }

    fn index(
        &mut self,
        model: &Block,
        attr: &Attr,
        generated: &BTreeSet<String>,
        column: &dyn Fn(&str) -> String,
        table: &str,
    ) -> Option<String> {
        let file = model.file;
        let mut args = Args::new(attr);
        let fields = args.take("fields", true);
        let fields = self.name_list(file, "@@index", fields, attr.pos);
        let map = args.take("map", false);
        let map = self.string_arg(file, "@@index(map:)", map);
        let named = args.take("name", false);
        let named = self.string_arg(file, "@@index(name:)", named);
        let method = match args.take("type", false) {
            None => None,
            Some(Expr::Ident(t, pos)) => match t.as_str() {
                "BTree" => None,
                "Hash" | "Gin" | "Gist" | "Brin" => Some(t),
                "SpGist" => {
                    self.refuse(file, pos, "an SP-GiST index has no udb equivalent; udb takes Btree, Hash, Gin, Gist and Brin");
                    None
                }
                _ => {
                    self.refuse(file, pos, format!("unknown index type `{t}`"));
                    None
                }
            },
            Some(other) => {
                self.refuse(file, other.pos(), "type: expected an index type");
                None
            }
        };
        let predicate = self.predicate(file, args.take("where", false));
        if let Some(c) = args.take("clustered", false) {
            self.refuse(file, c.pos(), "clustered is SQL Server's");
        }
        self.leftover(file, "@@index", args);
        let mut ops = Vec::new();
        for (name, field_args, _) in &fields {
            for arg in field_args {
                match (arg.key.as_deref(), &arg.value) {
                    (Some("ops"), Expr::Ident(class, _)) => ops.push((name.clone(), snake(class))),
                    (Some("ops"), Expr::Call(f, raw, pos)) if f == "raw" => match raw.as_slice() {
                        [
                            Arg {
                                value: Expr::Str(class, _),
                                key: None,
                                ..
                            },
                        ] => ops.push((name.clone(), class.clone())),
                        _ => self.refuse(file, *pos, "ops: raw(…) takes one string"),
                    },
                    (Some("sort"), _) => self.refuse(
                        file,
                        arg.pos,
                        "sort: udb indexes are ascending; a descending column has no equivalent",
                    ),
                    (Some("length"), _) => self.refuse(file, arg.pos, "length: is MySQL's"),
                    _ => self.refuse(
                        file,
                        arg.pos,
                        "this per-field index argument has no udb equivalent",
                    ),
                }
            }
        }
        let names: Vec<String> = fields.iter().map(|f| f.0.clone()).collect();
        let cols: Vec<String> = names.iter().map(|n| column(n)).collect();
        let default = format!("{table}_{}_idx", cols.join("_"));
        let name = map.or(named).map(|n| n.0);
        let over_generated = names.iter().any(|n| generated.contains(n));
        let mut parts = Vec::new();
        if over_generated {
            if !ops.is_empty() {
                self.refuse(
                    file,
                    attr.pos,
                    "ops: on an index over a generated column has no udb equivalent",
                );
            }
            let expressions: Vec<String> = cols
                .iter()
                .map(|c| self.q(file, attr.pos, &sql_ident(c)))
                .collect();
            parts.push(format!("expressions: [{}]", expressions.join(", ")));
        } else {
            parts.push(format!("[{}]", names.join(", ")));
        }
        match name {
            Some(n) if n != default || over_generated => {
                let n = self.q(file, attr.pos, &n);
                parts.push(format!("name: {n}"));
            }
            Some(_) => {}
            None if default.len() > MAX_IDENT => self.refuse(
                file,
                attr.pos,
                format!("the name `{default}` is longer than PostgreSQL's {MAX_IDENT} bytes, so the database holds a shortened one; give it map: with the name the database has"),
            ),
            None if over_generated => {
                let n = self.q(file, attr.pos, &default);
                parts.push(format!("name: {n}"));
            }
            None => {}
        }
        if let Some(m) = method {
            parts.push(format!("type: {m}"));
        }
        if !ops.is_empty() && !over_generated {
            let list: Vec<String> = ops
                .iter()
                .map(|(f, c)| format!("{f}: {}", quoted(c).unwrap_or_default()))
                .collect();
            parts.push(format!("ops: [{}]", list.join(", ")));
        }
        if let Some(p) = predicate {
            parts.push(format!("where: {p}"));
        }
        Some(format!("  @@index({})", parts.join(", ")))
    }

    /// An `Unsupported("type")? @default(dbgenerated("SQL"))` field: a stored generated
    /// column, `@@generated` in udb.
    fn generated_field(&mut self, model: &Block, field: &Field, ty: &str) -> Option<String> {
        let file = model.file;
        let mut sql = None;
        for attr in &field.attrs {
            match attr.name.as_str() {
                "map" => {}
                "default" => match attr.args.as_slice() {
                    [Arg {
                        key: None,
                        value: Expr::Call(f, inner, _),
                        ..
                    }] if f == "dbgenerated" => match inner.as_slice() {
                        [Arg {
                            key: None,
                            value: Expr::Str(s, at),
                            ..
                        }] => sql = Some((s.clone(), *at)),
                        _ => self.refuse(file, attr.pos, "dbgenerated() without its SQL"),
                    },
                    _ => self.refuse(
                        file,
                        attr.pos,
                        "an Unsupported(…) column converts only with @default(dbgenerated(\"SQL\")), as a generated column",
                    ),
                },
                other => self.refuse(
                    file,
                    attr.pos,
                    format!("@{other} on an Unsupported(…) column has no udb equivalent"),
                ),
            }
        }
        let Some((sql, sql_pos)) = sql else {
            self.refuse(
                file,
                field.ty_pos,
                format!(
                    "Unsupported(\"{ty}\") without @default(dbgenerated(\"SQL\")): udb holds such a column only as one the database computes"
                ),
            );
            return None;
        };
        if field.list {
            self.refuse(
                file,
                field.ty_pos,
                "a list of Unsupported(…) has no udb equivalent",
            );
        }
        if !field.optional {
            self.refuse(
                file,
                field.ty_pos,
                "a required Unsupported(…) column: udb's generated columns may be null; mark it `?` if the database allows null",
            );
        }
        let column = self.column(field);
        let column = self.q(file, field.pos, &column);
        let ty = self.q(file, field.ty_pos, ty);
        let sql = self.q(file, sql_pos, &sql);
        Some(format!(
            "  @@generated(column: {column}, type: {ty}, sql: {sql})"
        ))
    }

    /// A relation field: the side that holds the key, or a back-reference.
    fn relation(&mut self, model: &Block, field: &Field, target: &Block) -> Option<String> {
        let file = model.file;
        let mut name = None;
        let mut fields = Vec::new();
        let mut references = Vec::new();
        let mut on_delete = None;
        let mut map = None;
        let mut rel_pos = field.ty_pos;
        for attr in &field.attrs {
            if attr.name != "relation" {
                self.refuse(
                    file,
                    attr.pos,
                    format!("@{} on a relation field has no udb equivalent", attr.name),
                );
                continue;
            }
            rel_pos = attr.pos;
            let mut args = Args::new(attr);
            name = self.string_arg(file, "@relation name", args.take("name", true));
            fields = match args.take("fields", false) {
                None => Vec::new(),
                some => self.name_list(file, "fields", some, attr.pos),
            };
            references = match args.take("references", false) {
                None => Vec::new(),
                some => self.name_list(file, "references", some, attr.pos),
            };
            on_delete = args.take("onDelete", false);
            if let Some(update) = args.take("onUpdate", false) {
                match &update {
                    Expr::Ident(a, _) if a == "Cascade" => {}
                    Expr::Ident(a, pos) => self.note(
                        file,
                        *pos,
                        format!(
                            "`{}.{}`: onUpdate: {a} is dropped; udb always restricts updates of a referenced key",
                            model.name, field.name
                        ),
                    ),
                    other => self.refuse(file, other.pos(), "onUpdate: expected a referential action"),
                }
            }
            map = self.string_arg(file, "@relation(map:)", args.take("map", false));
            self.leftover(file, "@relation", args);
        }
        let name_arg = name.as_ref().map(|(n, pos)| self.q(file, *pos, n));
        let mut ty = field.ty.clone();
        if field.list {
            ty.push_str("[]");
        }
        if field.optional {
            ty.push('?');
        }
        if fields.is_empty() {
            if !references.is_empty() || on_delete.is_some() || map.is_some() {
                self.refuse(
                    file,
                    rel_pos,
                    "references, onDelete and map belong on the side of the relation that lists `fields`",
                );
            }
            if field.list {
                // The other side of a list: a key on that side, or another list (implicit
                // many-to-many, which Prisma stores in a join table of its own).
                let wanted = name.as_ref().map(|n| n.0.clone());
                let opposite_is_list = target.fields.iter().any(|f| {
                    f.ty == model.name
                        && f.list
                        && !(target.name == model.name && f.name == field.name)
                        && relation_name(f) == wanted
                });
                if opposite_is_list {
                    self.refuse(
                        file,
                        field.pos,
                        format!(
                            "`{}.{}`: an implicit many-to-many relation keeps its rows in a table Prisma made; declare the join model",
                            model.name, field.name
                        ),
                    );
                    return None;
                }
            }
            return Some(match name_arg {
                Some(n) => format!("  {} {ty} @relation({n})", field.name),
                None => format!("  {} {ty}", field.name),
            });
        }
        let action = match on_delete {
            None if field.optional => "SetNull".to_string(),
            None => "Restrict".to_string(),
            Some(Expr::Ident(a, pos)) => match a.as_str() {
                "Cascade" | "Restrict" | "SetNull" | "NoAction" => a,
                "SetDefault" => {
                    self.refuse(
                        file,
                        pos,
                        format!("onDelete: {a} has no udb equivalent; udb takes Cascade, Restrict, SetNull and NoAction"),
                    );
                    return None;
                }
                _ => {
                    self.refuse(file, pos, format!("unknown referential action `{a}`"));
                    return None;
                }
            },
            Some(other) => {
                self.refuse(file, other.pos(), "onDelete: expected a referential action");
                return None;
            }
        };
        let own: Vec<String> = fields
            .iter()
            .map(|f| {
                model
                    .fields
                    .iter()
                    .find(|m| m.name == f.0)
                    .map_or_else(|| f.0.clone(), |m| self.column(m))
            })
            .collect();
        let ours = format!("{}_{}_fkey", self.table(model), own.join("_"));
        match &map {
            Some((m, pos)) if *m != ours => {
                self.refuse(
                    file,
                    *pos,
                    format!("map: \"{m}\": udb names this foreign key `{ours}`; rename it in the database or drop map:"),
                );
            }
            _ if ours.len() > MAX_IDENT => self.refuse(
                file,
                rel_pos,
                format!("udb names this foreign key `{ours}`, longer than PostgreSQL's {MAX_IDENT} bytes"),
            ),
            _ => {}
        }
        let list = |l: &[(String, Vec<Arg>, Pos)]| {
            l.iter().map(|f| f.0.clone()).collect::<Vec<_>>().join(", ")
        };
        let mut parts = Vec::new();
        if let Some(n) = name_arg {
            parts.push(n);
        }
        parts.push(format!("fields: [{}]", list(&fields)));
        parts.push(format!("references: [{}]", list(&references)));
        parts.push(format!("onDelete: {action}"));
        Some(format!(
            "  {} {ty} @relation({})",
            field.name,
            parts.join(", ")
        ))
    }
}

/// The name a relation field's `@relation` gives, if any.
fn relation_name(field: &Field) -> Option<String> {
    let attr = field.attrs.iter().find(|a| a.name == "relation")?;
    attr.args.iter().find_map(|a| match (&a.key, &a.value) {
        (None, Expr::Str(s, _)) => Some(s.clone()),
        (Some(k), Expr::Str(s, _)) if k == "name" => Some(s.clone()),
        _ => None,
    })
}

#[cfg(test)]
mod tests;
