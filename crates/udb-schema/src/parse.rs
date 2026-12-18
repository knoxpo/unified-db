//! Schema language front end: text to validated [`Schema`].
use crate::ir::*;
use crate::model::{
    CustomRank, FacetKind, FacetSetting, PrefixMode, RankingRule, ReferentialAction,
    SearchSettings, StoragePolicy, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// Schema files are small; a bound keeps the parser's work and memory predictable.
pub const MAX_SOURCE_BYTES: usize = 1 << 20;
const MAX_TYPE_SUFFIXES: usize = 8;
const MAX_LIST_DEPTH: usize = 4;

pub(crate) type Pos = (usize, usize);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    Str(String),
    Num(String),
    Sym(char),
    AtAt,
    /// An operator of the routine language, such as `==` or `.`.
    Op(&'static str),
}

pub(crate) fn at<T>(pos: Pos, message: impl Into<String>) -> Result<T> {
    Err(SchemaError {
        line: pos.0,
        column: pos.1,
        message: message.into(),
    })
}

fn tokenize(source: &str) -> Result<Vec<(Tok, Pos)>> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(SchemaError::new("schema source is larger than 1 MiB"));
    }
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0, 1, 1);
    while i < chars.len() {
        let c = chars[i];
        let pos = (line, col);
        let start = i;
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push((Tok::Ident(chars[start..i].iter().collect()), pos));
        } else if c.is_ascii_digit()
            || (c == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(char::is_ascii_digit) {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            // Exponents appear when a float is printed, e.g. `1e21`.
            let sign = usize::from(matches!(chars.get(i + 1), Some('-' | '+')));
            if chars.get(i) == Some(&'e')
                && chars.get(i + 1 + sign).is_some_and(char::is_ascii_digit)
            {
                i += 1 + sign;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push((Tok::Num(chars[start..i].iter().collect()), pos));
        } else if c == '"' {
            let mut text = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    Some('"') => break,
                    Some('\\') if matches!(chars.get(i + 1), Some('"' | '\\')) => {
                        text.push(chars[i + 1]);
                        i += 2;
                    }
                    Some('\\') => return at(pos, "string escapes are \\\" and \\\\"),
                    Some('\n') | None => return at(pos, "unterminated string"),
                    Some(c) => {
                        text.push(*c);
                        i += 1;
                    }
                }
            }
            i += 1;
            out.push((Tok::Str(text), pos));
        } else if c == '$' {
            // `$tag$ … $tag$`: text kept exactly as written, over any number of lines, as
            // PostgreSQL quotes a body.
            let mut j = i + 1;
            while chars
                .get(j)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                j += 1;
            }
            if chars.get(j) != Some(&'$') {
                return at(pos, "`$` starts a `$tag$ … $tag$` text");
            }
            let tag = &chars[i..=j];
            let body = j + 1;
            let Some(end) = (body..chars.len()).find(|&k| chars[k..].starts_with(tag)) else {
                return at(
                    pos,
                    format!("{} is not closed", tag.iter().collect::<String>()),
                );
            };
            let text: String = chars[body..end].iter().collect();
            for ch in &chars[i..end + tag.len()] {
                match ch {
                    '\n' => (line, col) = (line + 1, 1),
                    _ => col += 1,
                }
            }
            i = end + tag.len();
            out.push((Tok::Str(text), pos));
            continue;
        } else if c == '@' && chars.get(i + 1) == Some(&'@') {
            i += 2;
            out.push((Tok::AtAt, pos));
        } else if "{}()[],:?@".contains(c) {
            i += 1;
            out.push((Tok::Sym(c), pos));
        } else if let Some(op) = crate::logic::operator(&chars[i..]) {
            i += op.len();
            out.push((Tok::Op(op), pos));
        } else {
            return at(pos, format!("unexpected character `{c}`"));
        }
        col += i - start;
    }
    Ok(out)
}

#[derive(Debug, Clone)]
enum Val {
    Str(String),
    Num(String),
    Ident(String),
    Call(String),
    List(Vec<Arg>),
    /// `where:` and `check:` take a condition of the routine language: its tokens, from the
    /// first to just past the last, checked once every model is known.
    Cond(usize, usize),
}
#[derive(Debug, Clone)]
struct Arg {
    key: Option<String>,
    val: Val,
    pos: Pos,
}
struct Attr {
    name: String,
    args: Vec<Arg>,
    pos: Pos,
}
struct RawType {
    name: String,
    args: Vec<Arg>,
    arrays: usize,
    optional: bool,
}
struct RawField {
    name: String,
    ty: RawType,
    attrs: Vec<Attr>,
    pos: Pos,
    /// Written `[name] Type`: the type of every key a `type` does not declare.
    extra: bool,
}
struct RawModel {
    name: String,
    /// `model Name in source`.
    source: Option<String>,
    fields: Vec<RawField>,
    attrs: Vec<Attr>,
    pos: Pos,
}

pub(crate) struct Parser {
    pub(crate) toks: Vec<(Tok, Pos)>,
    pub(crate) i: usize,
}
impl Parser {
    pub(crate) fn pos(&self) -> Pos {
        self.toks
            .get(self.i)
            .or(self.toks.last())
            .map_or((1, 1), |t| t.1)
    }
    pub(crate) fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i).map(|t| &t.0)
    }
    /// Takes the next token, whatever it is.
    pub(crate) fn skip(&mut self) {
        self.i += 1;
    }
    pub(crate) fn eat(&mut self, c: char) -> bool {
        let hit = self.peek() == Some(&Tok::Sym(c));
        self.i += usize::from(hit);
        hit
    }
    pub(crate) fn expect(&mut self, c: char) -> Result<()> {
        if self.eat(c) {
            Ok(())
        } else {
            at(self.pos(), format!("expected `{c}`"))
        }
    }
    pub(crate) fn ident(&mut self) -> Result<String> {
        match self.peek() {
            Some(Tok::Ident(name)) => {
                let name = name.clone();
                self.i += 1;
                Ok(name)
            }
            _ => at(self.pos(), "expected a name"),
        }
    }
    fn args(&mut self, close: char, depth: usize) -> Result<Vec<Arg>> {
        let mut args = Vec::new();
        while !self.eat(close) {
            if !args.is_empty() {
                self.expect(',')?;
            }
            let pos = self.pos();
            let key = match (self.peek(), self.toks.get(self.i + 1).map(|t| &t.0)) {
                (Some(Tok::Ident(key)), Some(Tok::Sym(':'))) => {
                    let key = key.clone();
                    self.i += 2;
                    Some(key)
                }
                _ => None,
            };
            // A lone quoted string is SQL text (`@@index(…, where: "…")`), never a condition:
            // a condition must be Bool.
            let lone_string = matches!(self.peek(), Some(Tok::Str(_)))
                && matches!(self.toks.get(self.i + 1), Some((Tok::Sym(c), _)) if *c == ',' || *c == close);
            if matches!(key.as_deref(), Some("where" | "check")) && !lone_string {
                // To the `,` or closing bracket that ends this argument.
                let (start, mut depth) = (self.i, 0usize);
                while let Some(tok) = self.peek() {
                    match tok {
                        Tok::Sym('(' | '[' | '{') => depth += 1,
                        Tok::Sym(c) if depth == 0 && (*c == ',' || *c == close) => break,
                        Tok::Sym(')' | ']' | '}') => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    self.i += 1;
                }
                if self.i == start {
                    return at(pos, "expected a condition");
                }
                args.push(Arg {
                    key,
                    val: Val::Cond(start, self.i),
                    pos,
                });
                continue;
            }
            let val = match self.peek().cloned() {
                Some(Tok::Str(s)) => {
                    self.i += 1;
                    Val::Str(s)
                }
                Some(Tok::Num(n)) => {
                    self.i += 1;
                    Val::Num(n)
                }
                Some(Tok::Ident(name)) => {
                    self.i += 1;
                    if self.eat('(') {
                        self.expect(')')?;
                        Val::Call(name)
                    } else if self.peek() == Some(&Tok::Op(".")) {
                        // `Model.field`, as in `@edge(Follows.followee)`.
                        self.i += 1;
                        Val::Ident(format!("{name}.{}", self.ident()?))
                    } else {
                        Val::Ident(name)
                    }
                }
                Some(Tok::Sym('[')) if depth < MAX_LIST_DEPTH => {
                    self.i += 1;
                    Val::List(self.args(']', depth + 1)?)
                }
                _ => return at(pos, "expected a value"),
            };
            args.push(Arg { key, val, pos });
        }
        Ok(args)
    }
    fn attr(&mut self) -> Result<Attr> {
        let pos = self.pos();
        let name = self.ident()?;
        let args = if self.eat('(') {
            self.args(')', 0)?
        } else {
            vec![]
        };
        Ok(Attr { name, args, pos })
    }
    fn block(&mut self) -> Result<RawModel> {
        let pos = self.pos();
        let name = self.ident()?;
        // `model Name in source {`
        let source = match self.peek() {
            Some(Tok::Ident(word)) if word == "in" => {
                self.i += 1;
                Some(self.ident()?)
            }
            _ => None,
        };
        self.expect('{')?;
        let (mut fields, mut attrs) = (Vec::new(), Vec::new());
        while !self.eat('}') {
            if self.peek() == Some(&Tok::AtAt) {
                self.i += 1;
                attrs.push(self.attr()?);
                continue;
            }
            let pos = self.pos();
            let extra = self.eat('[');
            let name = self.ident()?;
            if extra {
                self.expect(']')?;
            }
            let ty_name = self.ident()?;
            let ty_args = if self.eat('(') {
                self.args(')', 0)?
            } else {
                vec![]
            };
            let mut arrays = 0;
            // `[]` only: a `[` followed by a name starts a type's `[key] Type` line.
            while self.peek() == Some(&Tok::Sym('['))
                && self.toks.get(self.i + 1).map(|t| &t.0) == Some(&Tok::Sym(']'))
            {
                self.i += 1;
                self.expect(']')?;
                arrays += 1;
                if arrays > MAX_TYPE_SUFFIXES {
                    return at(pos, "array nesting is too deep");
                }
            }
            let optional = self.eat('?');
            let mut field_attrs = Vec::new();
            while self.eat('@') {
                field_attrs.push(self.attr()?);
            }
            fields.push(RawField {
                name,
                ty: RawType {
                    name: ty_name,
                    args: ty_args,
                    arrays,
                    optional,
                },
                attrs: field_attrs,
                pos,
                extra,
            });
        }
        Ok(RawModel {
            name,
            source,
            fields,
            attrs,
            pos,
        })
    }
}

/// Consumes an attribute's arguments so leftovers are reported instead of ignored.
struct Args {
    args: Vec<Arg>,
    pos: Pos,
    what: String,
}
impl Args {
    fn new(attr: Attr) -> Self {
        Self {
            args: attr.args,
            pos: attr.pos,
            what: attr.name,
        }
    }
    fn named(&mut self, key: &str) -> Option<Arg> {
        let i = self
            .args
            .iter()
            .position(|a| a.key.as_deref() == Some(key))?;
        Some(self.args.remove(i))
    }
    /// A named argument, or the next unnamed one.
    fn take(&mut self, key: &str) -> Option<Arg> {
        self.named(key).or_else(|| {
            let i = self.args.iter().position(|a| a.key.is_none())?;
            Some(self.args.remove(i))
        })
    }
    fn need(&mut self, key: &str) -> Result<Arg> {
        let (pos, what) = (self.pos, self.what.clone());
        self.take(key)
            .map_or_else(|| at(pos, format!("`{what}` needs `{key}`")), Ok)
    }
    fn finish(self) -> Result<()> {
        match self.args.first() {
            Some(extra) => at(extra.pos, format!("unexpected argument to `{}`", self.what)),
            None => Ok(()),
        }
    }
}
fn string(arg: Arg) -> Result<String> {
    match arg.val {
        Val::Str(s) => Ok(s),
        _ => at(arg.pos, "expected a quoted string"),
    }
}
fn name(arg: Arg) -> Result<String> {
    match arg.val {
        Val::Ident(s) => Ok(s),
        _ => at(arg.pos, "expected a name"),
    }
}
fn number<T: std::str::FromStr>(arg: &Arg) -> Result<T> {
    match &arg.val {
        Val::Num(n) => n.parse().or_else(|_| at(arg.pos, "number is out of range")),
        _ => at(arg.pos, "expected a number"),
    }
}
fn strings(arg: Arg) -> Result<Vec<String>> {
    match arg.val {
        Val::List(items) => items.into_iter().map(string).collect(),
        _ => at(arg.pos, "expected a list of quoted strings"),
    }
}
fn names(arg: Arg) -> Result<Vec<String>> {
    match arg.val {
        Val::List(items) => items
            .into_iter()
            .map(|item| {
                if item.key.is_some() {
                    return at(item.pos, "expected a plain field name");
                }
                name(item)
            })
            .collect(),
        _ => at(arg.pos, "expected a list like [a, b]"),
    }
}
fn action(arg: Arg) -> Result<ReferentialAction> {
    let pos = arg.pos;
    match name(arg)?.as_str() {
        "Restrict" => Ok(ReferentialAction::Restrict),
        "Cascade" => Ok(ReferentialAction::Cascade),
        "SetNull" => Ok(ReferentialAction::SetNull),
        "NoAction" => Ok(ReferentialAction::NoAction),
        _ => at(pos, "onDelete is Restrict, Cascade, SetNull or NoAction"),
    }
}

/// `policy name on Model { roles a, b  allow read, update  where …  check … }`. Its
/// conditions are measured here and read again by [`rules`], like an `@@allow`'s.
fn policy(toks: &[(Tok, Pos)], start: usize, schema: &Schema) -> Result<RawRule> {
    let mut p = Parser {
        toks: toks.to_vec(),
        i: start + 1,
    };
    let pos = p.pos();
    let name = p.ident()?;
    if p.peek() != Some(&Tok::Ident("on".into())) {
        return at(p.pos(), "expected `on Model`");
    }
    p.i += 1;
    let (model_pos, model_name) = (p.pos(), p.ident()?);
    let Some(model) = schema.model(&model_name) else {
        return at(model_pos, format!("unknown model `{model_name}`"));
    };
    p.expect('{')?;
    let list = |p: &mut Parser| -> Result<Vec<(String, Pos)>> {
        let mut out = Vec::new();
        loop {
            let pos = p.pos();
            out.push((p.ident()?, pos));
            if !p.eat(',') {
                return Ok(out);
            }
        }
    };
    let (mut roles, mut ops, mut using, mut check) = (None, None, None, None);
    while !p.eat('}') {
        let (key_pos, key) = (p.pos(), p.ident()?);
        let seen = match key.as_str() {
            "roles" => roles.replace(list(&mut p)?).is_some(),
            "allow" => ops.replace(op_names(&list(&mut p)?)?).is_some(),
            "where" | "check" => {
                let (_, end) = crate::logic::condition(&p.toks, p.i, None, schema, model)?;
                let found = (p.i, Some(end));
                p.i = end;
                match key.as_str() {
                    "where" => using.replace(found),
                    _ => check.replace(found),
                }
                .is_some()
            }
            _ => {
                return at(
                    key_pos,
                    "a policy takes `roles`, `allow`, `where` and `check`",
                );
            }
        };
        if seen {
            return at(key_pos, format!("`{key}` is set twice"));
        }
    }
    let (Some(roles), Some(ops)) = (roles, ops) else {
        return at(pos, "a policy needs `roles` and `allow`");
    };
    rule_shape(&ops, using.is_some(), check.is_some(), pos)?;
    Ok(RawRule {
        model: model_name,
        name: Some(name),
        ops,
        roles,
        using,
        check,
    })
}

/// Reads each rule's conditions against the finished schema and adds it to its model.
fn rules(toks: &[(Tok, Pos)], raw: Vec<RawRule>, schema: &mut Schema) -> Result<()> {
    for r in raw {
        let unknown = r
            .roles
            .iter()
            .find(|(n, _)| !schema.roles.iter().any(|role| &role.name == n));
        if let Some((role, pos)) = unknown {
            return at(
                *pos,
                format!("unknown role `{role}`; declare it with `role {role}`"),
            );
        }
        let model = schema
            .model(&r.model)
            .expect("the rule's model is declared");
        let read = |found: Option<CondAt>| {
            found
                .map(|(start, end)| crate::logic::condition(toks, start, end, schema, model))
                .transpose()
                .map(|c| c.map(|(cond, _)| cond))
        };
        let (using, check) = (read(r.using)?, read(r.check)?);
        let rule = Rule {
            name: r.name,
            ops: r.ops,
            roles: r.roles.into_iter().map(|(n, _)| n).collect(),
            using,
            check,
        };
        schema
            .models
            .iter_mut()
            .find(|m| m.name == r.model)
            .expect("the rule's model is declared")
            .rules
            .push(rule);
    }
    Ok(())
}

/// `[a, b: Desc]` as sort keys; a bare name sorts ascending.
fn ranks(arg: Arg) -> Result<Vec<CustomRank>> {
    let Val::List(items) = arg.val else {
        return at(arg.pos, "expected a list like [field: Desc]");
    };
    items
        .into_iter()
        .map(|item| match (item.key, item.val) {
            (None, Val::Ident(field)) => Ok(CustomRank {
                field,
                descending: false,
            }),
            (Some(field), Val::Ident(order)) if order == "Asc" || order == "Desc" => {
                Ok(CustomRank {
                    field,
                    descending: order == "Desc",
                })
            }
            _ => at(item.pos, "expected `field`, `field: Asc` or `field: Desc`"),
        })
        .collect()
}

/// The query-time arguments of `@@search`.
fn search_settings(args: &mut Args) -> Result<SearchSettings> {
    let mut set = SearchSettings::default();
    if let Some(arg) = args.named("facets") {
        let Val::List(items) = arg.val else {
            return at(arg.pos, "facets is a list like [status, price: 100]");
        };
        for item in items {
            let (field, kind) = match (&item.key, &item.val) {
                (None, Val::Ident(field)) => (field.clone(), FacetKind::Terms),
                (Some(field), Val::Num(_)) => (
                    field.clone(),
                    FacetKind::Histogram {
                        interval: number(&item)?,
                    },
                ),
                _ => return at(item.pos, "expected `field` or `field: interval`"),
            };
            set.facets.push(FacetSetting {
                field,
                kind,
                size: 10,
                order: Default::default(),
            });
        }
    }
    if let Some(arg) = args.named("sort") {
        let pos = arg.pos;
        let mut keys = ranks(arg)?;
        if keys.len() != 1 {
            return at(pos, "sort names one field, like [createdAt: Desc]");
        }
        set.default_sort = keys.pop();
    }
    if let Some(arg) = args.named("rank") {
        set.custom_ranking = ranks(arg)?;
    }
    if let Some(arg) = args.named("ranking") {
        let pos = arg.pos;
        for rule in names(arg)? {
            set.ranking.push(match rule.as_str() {
                "Typo" => RankingRule::Typo,
                "Attribute" => RankingRule::Attribute,
                "Proximity" => RankingRule::Proximity,
                "Exactness" => RankingRule::Exactness,
                "Score" => RankingRule::Score,
                _ => {
                    return at(
                        pos,
                        "ranking rules are Typo, Attribute, Proximity, Exactness and Score",
                    );
                }
            });
        }
    }
    if let Some(arg) = args.named("typo") {
        let pos = arg.pos;
        set.typo.enabled = match name(arg)?.as_str() {
            "true" => true,
            "false" => false,
            _ => return at(pos, "typo is true or false"),
        };
    }
    if let Some(arg) = args.named("prefix") {
        let pos = arg.pos;
        set.prefix = match name(arg)?.as_str() {
            "None" => PrefixMode::None,
            "Last" => PrefixMode::Last,
            "All" => PrefixMode::All,
            _ => return at(pos, "prefix is None, Last or All"),
        };
    }
    set.distinct = args.named("distinct").map(name).transpose()?;
    set.default_limit = args.named("limit").map(|a| number(&a)).transpose()?;
    if let Some(arg) = args.named("highlight") {
        set.default_highlight = names(arg)?;
    }
    if let Some(arg) = args.named("attributeOrder") {
        set.attribute_order = names(arg)?;
    }
    if let Some(arg) = args.named("snippets") {
        let Val::List(items) = arg.val else {
            return at(arg.pos, "snippets is a list like [body: 30]");
        };
        for item in items {
            let (Some(field), Val::Num(_)) = (&item.key, &item.val) else {
                return at(item.pos, "expected `field: words`");
            };
            set.snippets.insert(field.clone(), number(&item)?);
        }
    }
    Ok(set)
}

fn scalar_type(
    raw: &RawType,
    enums: &BTreeSet<String>,
    types: &BTreeSet<String>,
    pos: Pos,
) -> Result<Type> {
    let no_args = |ty: Type| {
        if raw.args.is_empty() {
            Ok(ty)
        } else {
            at(pos, format!("`{}` takes no arguments", raw.name))
        }
    };
    let base = match raw.name.as_str() {
        "Bool" => no_args(Type::Bool),
        "Int" => no_args(Type::Int),
        "Float" => no_args(Type::Float),
        "Text" => no_args(Type::Text),
        "Bytes" => no_args(Type::Bytes),
        "File" => no_args(Type::File),
        "Uuid" => no_args(Type::Uuid),
        "Timestamp" | "Time" if !raw.args.is_empty() => match raw.args.as_slice() {
            [p] if p.key.is_none() => Ok(if raw.name == "Time" {
                Type::TimeP(number(p)?)
            } else {
                Type::TimestampP(number(p)?)
            }),
            _ => at(pos, "write Timestamp(digits) or Time(digits)"),
        },
        "Timestamp" => no_args(Type::Timestamp),
        "Date" => no_args(Type::Date),
        "Time" => no_args(Type::Time),
        "Interval" => no_args(Type::Interval),
        "Json" => no_args(Type::Json),
        "Decimal" => match raw.args.as_slice() {
            [p, s] if p.key.is_none() && s.key.is_none() => Ok(Type::Decimal {
                precision: number(p)?,
                scale: number(s)?,
            }),
            _ => at(pos, "write Decimal(precision, scale)"),
        },
        "Varchar" => match raw.args.as_slice() {
            [n] if n.key.is_none() => Ok(Type::Varchar(number(n)?)),
            _ => at(pos, "write Varchar(length)"),
        },
        "Vector" => match raw.args.as_slice() {
            [n] if n.key.is_none() => Ok(Type::Vector(number(n)?)),
            _ => at(pos, "write Vector(dimensions)"),
        },
        other if enums.contains(other) => no_args(Type::Enum(other.into())),
        other if types.contains(other) => no_args(Type::Composite(other.into())),
        other => at(pos, format!("unknown type `{other}`")),
    }?;
    Ok((0..raw.arrays).fold(base, |ty, _| Type::Array(Box::new(ty))))
}

fn default_value(arg: Arg) -> Result<DefaultValue> {
    let pos = arg.pos;
    Ok(match arg.val {
        Val::Call(f) if f == "uuid" => DefaultValue::Uuid,
        Val::Call(f) if f == "now" => DefaultValue::Now,
        Val::Call(f) if f == "autoincrement" => DefaultValue::Sequence {
            name: None,
            start: 1,
            step: 1,
        },
        Val::Call(f) => DefaultValue::Call(f),
        Val::Str(s) => DefaultValue::Literal(Value::Text(s)),
        Val::Ident(b) if b == "true" || b == "false" => {
            DefaultValue::Literal(Value::Bool(b == "true"))
        }
        Val::Ident(variant) => DefaultValue::Literal(Value::Text(variant)),
        Val::Num(n) => DefaultValue::Literal(match n.parse::<i64>() {
            Ok(i) if !n.contains('.') => Value::Int(i),
            _ => Value::Float(n.parse().or_else(|_| at(pos, "number is out of range"))?),
        }),
        _ => return at(pos, "@default takes uuid(), now() or a literal"),
    })
}

/// `@@shard(key: f)` or `@@shard(reference)`.
fn shard(args: &mut Args, pos: Pos) -> Result<Shard> {
    if let Some(key) = args.named("key") {
        return Ok(Shard::Key(name(key)?));
    }
    match args.take("kind") {
        Some(arg) if matches!(&arg.val, Val::Ident(n) if n == "reference") => Ok(Shard::Reference),
        _ => at(pos, "@@shard takes key: field or reference"),
    }
}

/// `@@partition(range: f, every: month, ahead: 3, keep: 24)`, `(list: f, values: [g: ["a"]])`
/// or `(hash: f, count: 16)`.
fn partition(args: &mut Args, pos: Pos) -> Result<Partition> {
    let whole = |arg: Arg| number::<u32>(&arg);
    let kinds = [
        args.named("range").map(|a| ("range", a)),
        args.named("list").map(|a| ("list", a)),
        args.named("hash").map(|a| ("hash", a)),
    ];
    let mut kinds = kinds.into_iter().flatten();
    let (Some((kind, field)), None) = (kinds.next(), kinds.next()) else {
        return at(
            pos,
            "@@partition takes one of range: field, list: field or hash: field",
        );
    };
    let field = name(field)?;
    let by = match kind {
        "range" => {
            let every = args.named("every").map_or_else(
                || at(pos, "@@partition(range: …) needs every: day, month or year"),
                |a| {
                    let pos = a.pos;
                    match name(a)?.as_str() {
                        "day" => Ok(Period::Day),
                        "month" => Ok(Period::Month),
                        "year" => Ok(Period::Year),
                        _ => at(pos, "every is day, month or year"),
                    }
                },
            )?;
            PartitionBy::Range {
                every,
                ahead: args.named("ahead").map(whole).transpose()?.unwrap_or(3),
                keep: args.named("keep").map(whole).transpose()?,
            }
        }
        "list" => {
            let Some(Arg {
                val: Val::List(groups),
                ..
            }) = args.named("values")
            else {
                return at(
                    pos,
                    "@@partition(list: …) needs values: [group: [\"value\", …]]",
                );
            };
            let values = groups
                .into_iter()
                .map(|group| match (group.key, group.val) {
                    (Some(name), Val::List(items)) => {
                        Ok((name, items.into_iter().map(string).collect::<Result<_>>()?))
                    }
                    _ => at(group.pos, "expected group: [\"value\", …]"),
                })
                .collect::<Result<_>>()?;
            PartitionBy::List { values }
        }
        _ => PartitionBy::Hash {
            count: args.named("count").map_or_else(
                || at(pos, "@@partition(hash: …) needs count: pieces"),
                whole,
            )?,
        },
    };
    Ok(Partition { field, by })
}

/// An edge end's `references`, checked against the end's key once every model is known.
type EndCheck = (String, Vec<String>, Pos);

/// A condition's tokens: where it starts, and where it ends when that is known already.
type CondAt = (usize, Option<usize>);
/// A rule as written, its conditions read once every model and routine is known.
struct RawRule {
    model: String,
    name: Option<String>,
    ops: Vec<Op>,
    roles: Vec<(String, Pos)>,
    using: Option<CondAt>,
    check: Option<CondAt>,
}

/// `read`, `create`, `update`, `delete` or `all`, sorted and without repeats.
fn op_names(items: &[(String, Pos)]) -> Result<Vec<Op>> {
    let mut ops = BTreeSet::new();
    for (item, pos) in items {
        match item.as_str() {
            "read" => ops.insert(Op::Read),
            "create" => ops.insert(Op::Create),
            "update" => ops.insert(Op::Update),
            "delete" => ops.insert(Op::Delete),
            "all" => {
                ops.extend(Op::ALL);
                true
            }
            _ => return at(*pos, "an operation is read, create, update, delete or all"),
        };
    }
    Ok(ops.into_iter().collect())
}
/// One name, or a list like `[a, b]`.
fn name_list(arg: Arg) -> Result<Vec<(String, Pos)>> {
    match arg.val {
        Val::Ident(n) => Ok(vec![(n, arg.pos)]),
        Val::List(items) if !items.is_empty() => items
            .into_iter()
            .map(|item| {
                let pos = item.pos;
                Ok((name(item)?, pos))
            })
            .collect(),
        _ => at(arg.pos, "expected a name or a list like [a, b]"),
    }
}
/// `where` limits existing rows (read, update, delete), `check` the rows written (create,
/// update). Each applies to the operations it fits; one that fits none is refused.
fn rule_shape(ops: &[Op], using: bool, check: bool, pos: Pos) -> Result<()> {
    if using && ops == [Op::Create] {
        return at(
            pos,
            "`create` has no existing row for `where`: limit new rows with `check`",
        );
    }
    if check && !ops.iter().any(|o| matches!(o, Op::Create | Op::Update)) {
        return at(
            pos,
            "`check` limits rows written by create and update; read and delete take `where`",
        );
    }
    Ok(())
}
struct EdgeEnd {
    from: bool,
    name: String,
    model: String,
    fields: Vec<String>,
    references: (Vec<String>, Pos),
    on_delete: Option<ReferentialAction>,
    pos: Pos,
}

fn build_model(
    raw: RawModel,
    models: &BTreeSet<String>,
    enums: &BTreeSet<String>,
    types: &BTreeSet<String>,
) -> Result<(Model, Vec<EndCheck>, Vec<RawRule>)> {
    let mut model = Model {
        table: raw.name.clone(),
        name: raw.name,
        datasource: raw.source,
        ttl: None,
        paging: None,
        namespace: "public".into(),
        storage: StoragePolicy::Durable,
        was: None,
        fields: Vec::new(),
        primary_key: Vec::new(),
        unique: Vec::new(),
        indexes: Vec::new(),
        json_indexes: Vec::new(),
        vector_indexes: Vec::new(),
        generated: Vec::new(),
        search: Vec::new(),
        checks: Vec::new(),
        edge: None,
        traversals: Vec::new(),
        partition: None,
        tenant: false,
        shard: None,
        rules: Vec::new(),
    };
    // Default index names need the mapped collection name.
    let mut pending_indexes = Vec::new();
    let (mut rules, mut denied) = (Vec::new(), Vec::new());
    let mut ends: Vec<EdgeEnd> = Vec::new();
    for field in raw.fields {
        let pos = field.pos;
        if models.contains(&field.ty.name) && field.attrs.iter().any(|a| a.name == "edge") {
            let mut attrs = field.attrs.into_iter();
            let attr = attrs.next().filter(|a| a.name == "edge");
            let (Some(attr), None) = (attr, attrs.next()) else {
                return at(pos, "`@edge` is the only attribute of its field");
            };
            let attr_pos = attr.pos;
            let mut args = Args::new(attr);
            let first = args.need("end")?;
            let first_pos = first.pos;
            let first = name(first)?;
            let ty = &field.ty;
            if let Some((edge, end)) = first.split_once('.') {
                if ty.arrays != 1 || ty.optional || !ty.args.is_empty() {
                    return at(
                        pos,
                        "a traversal is `Model[]`, as in `following Customer[] @edge(Follows.followee)`",
                    );
                }
                args.finish()?;
                model.traversals.push(Traversal {
                    name: field.name,
                    model: field.ty.name,
                    edge: edge.into(),
                    end: end.into(),
                });
                continue;
            }
            if ty.arrays != 0 || ty.optional || !ty.args.is_empty() {
                return at(
                    pos,
                    "an edge end is `Model`, as in `follower Customer @edge(from, fields: [followerId], references: [id])`",
                );
            }
            let from = match first.as_str() {
                "from" => true,
                "to" => false,
                _ => return at(first_pos, "an edge end is `from` or `to`"),
            };
            let fields = names(args.need("fields")?)?;
            let references = args.need("references")?;
            let references_pos = references.pos;
            let references = names(references)?;
            let on_delete = args.named("onDelete").map(action).transpose()?;
            args.finish()?;
            ends.push(EdgeEnd {
                from,
                name: field.name,
                model: field.ty.name,
                fields,
                references: (references, references_pos),
                on_delete,
                pos: attr_pos,
            });
            continue;
        }
        if models.contains(&field.ty.name) {
            if !field.ty.args.is_empty()
                || field.ty.arrays > 1
                || (field.ty.arrays == 1 && field.ty.optional)
            {
                return at(pos, "a relation is `Model`, `Model?` or `Model[]`");
            }
            let mut relation = Relation {
                model: field.ty.name,
                arity: match (field.ty.arrays, field.ty.optional) {
                    (1, _) => Arity::Many,
                    (_, true) => Arity::Optional,
                    _ => Arity::One,
                },
                name: None,
                fields: Vec::new(),
                references: Vec::new(),
                on_delete: ReferentialAction::Restrict,
            };
            for attr in field.attrs {
                if attr.name != "relation" {
                    return at(
                        attr.pos,
                        format!("`@{}` does not apply to a relation field", attr.name),
                    );
                }
                let mut args = Args::new(attr);
                relation.fields = args
                    .named("fields")
                    .map(names)
                    .transpose()?
                    .unwrap_or_default();
                relation.references = args
                    .named("references")
                    .map(names)
                    .transpose()?
                    .unwrap_or_default();
                if let Some(a) = args.named("onDelete") {
                    relation.on_delete = action(a)?;
                }
                relation.name = args.take("name").map(string).transpose()?;
                args.finish()?;
            }
            model.fields.push(Field {
                name: field.name,
                kind: FieldKind::Relation(relation),
            });
            continue;
        }
        let mut scalar = Scalar {
            column: field.name.clone(),
            ty: scalar_type(&field.ty, enums, types, pos)?,
            nullable: field.ty.optional,
            default: None,
            was: None,
            deny: Vec::new(),
            db: None,
            updated_at: false,
        };
        for attr in field.attrs {
            let attr_pos = attr.pos;
            let kind = attr.name.clone();
            let mut args = Args::new(attr);
            match kind.as_str() {
                "id" => {
                    if !model.primary_key.is_empty() {
                        return at(
                            attr_pos,
                            "a model has one @id; use @@id([a, b]) for a composite key",
                        );
                    }
                    model.primary_key = vec![field.name.clone()];
                }
                "unique" => model.unique.push(vec![field.name.clone()]),
                "map" => scalar.column = string(args.need("name")?)?,
                "was" => scalar.was = Some(string(args.need("name")?)?),
                "updatedAt" => scalar.updated_at = true,
                "db" => {
                    let arg = args.need("type")?;
                    let p = arg.pos;
                    let ty = name(arg)?;
                    let Some(&(_, db)) = DbType::ALL.iter().find(|(n, _)| *n == ty) else {
                        return at(p, "a storage type is Int32, Int16, Float32 or NoTimeZone");
                    };
                    if !db.fits(&scalar.ty) {
                        return at(
                            p,
                            format!(
                                "@db({ty}) stores Int (Int32, Int16), Float (Float32) or Timestamp (NoTimeZone) values"
                            ),
                        );
                    }
                    scalar.db = Some(db);
                }
                "default" => {
                    let default = if let Some(sql) = args.named("sql") {
                        DefaultValue::Sql(string(sql)?)
                    } else if let Some(sequence) = args.named("sequence") {
                        DefaultValue::Sequence {
                            name: Some(string(sequence)?),
                            start: 1,
                            step: 1,
                        }
                    } else {
                        default_value(args.need("value")?)?
                    };
                    scalar.default = Some(match default {
                        DefaultValue::Sequence { name, .. } => {
                            let whole = |a: Arg| number::<i64>(&a);
                            DefaultValue::Sequence {
                                name,
                                start: args.named("start").map(whole).transpose()?.unwrap_or(1),
                                step: args.named("step").map(whole).transpose()?.unwrap_or(1),
                            }
                        }
                        other => other,
                    });
                }
                "deny" => {
                    let ops = op_names(&name_list(args.need("ops")?)?)?;
                    if ops.iter().any(|o| !matches!(o, Op::Read | Op::Update)) {
                        return at(
                            attr_pos,
                            "`@deny` takes read and update; rows are created and deleted whole, so limit those with `@@allow`",
                        );
                    }
                    let roles = name_list(args.need("roles")?)?;
                    let roles = roles.into_iter().map(|r| r.0).collect();
                    scalar.deny.push(Deny { ops, roles });
                    denied.push((field.name.clone(), attr_pos));
                }
                other => return at(attr_pos, format!("unknown field attribute `@{other}`")),
            }
            args.finish()?;
        }
        model.fields.push(Field {
            name: field.name,
            kind: FieldKind::Scalar(scalar),
        });
    }
    let mut checks = Vec::new();
    match ends.as_mut_slice() {
        [] => {}
        [a, b] if a.from != b.from => {
            if !a.from {
                std::mem::swap(a, b);
            }
            if a.on_delete != b.on_delete {
                return at(b.pos, "both ends of an edge take the same onDelete");
            }
            model.edge = Some(Edge {
                from_name: a.name.clone(),
                to_name: b.name.clone(),
                from_model: a.model.clone(),
                from_fields: std::mem::take(&mut a.fields),
                to_model: b.model.clone(),
                to_fields: std::mem::take(&mut b.fields),
                on_delete: a.on_delete.unwrap_or_default(),
            });
            for end in [a, b] {
                let (references, pos) = std::mem::take(&mut end.references);
                checks.push((end.model.clone(), references, pos));
            }
        }
        _ => {
            return at(
                ends[0].pos,
                "an edge model has one `@edge(from, …)` field and one `@edge(to, …)` field",
            );
        }
    }
    let mut seen = BTreeSet::new();
    for attr in raw.attrs {
        let pos = attr.pos;
        let kind = attr.name.clone();
        if !matches!(
            kind.as_str(),
            "unique" | "index" | "jsonIndex" | "vectorIndex" | "search" | "check" | "allow"
        ) && !seen.insert(kind.clone())
        {
            return at(pos, format!("`@@{kind}` appears twice"));
        }
        let mut args = Args::new(attr);
        match kind.as_str() {
            "id" => {
                if !model.primary_key.is_empty() {
                    return at(pos, "use either @id or @@id");
                }
                model.primary_key = names(args.need("fields")?)?;
            }
            "unique" => model.unique.push(names(args.need("fields")?)?),
            "index" => {
                let expressions = args
                    .named("expressions")
                    .map(strings)
                    .transpose()?
                    .unwrap_or_default();
                let fields = match (args.take("fields"), expressions.is_empty()) {
                    (Some(arg), true) => names(arg)?,
                    (None, false) => Vec::new(),
                    (Some(arg), false) => {
                        return at(arg.pos, "an index lists fields or expressions, not both");
                    }
                    (None, true) => return at(pos, "`index` needs `fields` or `expressions`"),
                };
                let unique = match args.named("unique").map(name).transpose()?.as_deref() {
                    None | Some("false") => false,
                    Some("true") => true,
                    Some(_) => return at(pos, "unique is true or false"),
                };
                let method = match args.named("type") {
                    None => IndexMethod::Btree,
                    Some(arg) => {
                        let p = arg.pos;
                        let ty = name(arg)?;
                        match IndexMethod::ALL.iter().find(|(n, _)| *n == ty) {
                            Some((_, m)) => *m,
                            None => {
                                return at(p, "an index type is Btree, Hash, Gin, Gist or Brin");
                            }
                        }
                    }
                };
                let ops = match args.named("ops") {
                    None => Vec::new(),
                    Some(Arg {
                        val: Val::List(items),
                        ..
                    }) => items
                        .into_iter()
                        .map(|item| match (item.key, item.val) {
                            (Some(field), Val::Str(class)) => Ok((field, class)),
                            _ => at(item.pos, "expected `field: \"operator_class\"`"),
                        })
                        .collect::<Result<_>>()?,
                    Some(arg) => return at(arg.pos, "ops is a list like [tags: \"array_ops\"]"),
                };
                let predicate = args.named("where").map(string).transpose()?;
                let name = args.named("name").map(string).transpose()?;
                if name.is_none() && !expressions.is_empty() {
                    return at(pos, "an index over expressions needs `name`");
                }
                pending_indexes.push((name, fields, unique, method, ops, expressions, predicate));
            }
            "jsonIndex" => {
                let field = name(args.need("field")?)?;
                let path = string(args.need("path")?)?;
                let ty_arg = args.need("type")?;
                let ty = match name(ty_arg)?.as_str() {
                    "Int" => Type::Int,
                    "Text" => Type::Text,
                    "Bool" => Type::Bool,
                    _ => return at(pos, "a JSON index type is Int, Text or Bool"),
                };
                model.json_indexes.push(JsonIndex {
                    name: string(args.need("name")?)?,
                    field,
                    path,
                    ty,
                });
            }
            "vectorIndex" => {
                let field = name(args.need("field")?)?;
                let metric = args.named("metric").map(name).transpose()?;
                let predicate = args.named("where").map(string).transpose()?;
                model.vector_indexes.push(VectorIndex {
                    name: string(args.need("name")?)?,
                    field,
                    metric: metric.unwrap_or_else(|| "cosine".into()),
                    predicate,
                });
            }
            "search" => {
                let index_name = string(args.need("name")?)?;
                let fields_arg = args.need("fields")?;
                let Val::List(items) = fields_arg.val else {
                    return at(
                        fields_arg.pos,
                        "fields is a list like [title: 2.0, body: 1.0]",
                    );
                };
                let mut fields: Vec<(String, f64)> = items
                    .into_iter()
                    .map(|item| match (&item.key, &item.val) {
                        (Some(field), Val::Num(_)) => Ok((field.clone(), number(&item)?)),
                        (None, Val::Ident(field)) => Ok((field.clone(), 1.0)),
                        _ => at(item.pos, "expected `field` or `field: weight`"),
                    })
                    .collect::<Result<_>>()?;
                // The catalog keeps weights in field order by name.
                fields.sort_by(|a, b| a.0.cmp(&b.0));
                let float =
                    |arg: Option<Arg>, default: f64| arg.map_or(Ok(default), |a| number(&a));
                model.search.push(Search {
                    name: index_name,
                    fields,
                    k1: float(args.named("k1"), 1.2)?,
                    b: float(args.named("b"), 0.75)?,
                    analyzer: args
                        .named("analyzer")
                        .map(string)
                        .transpose()?
                        .unwrap_or_else(|| "unicode_v1".into()),
                    stop_words: match args.named("stopWords") {
                        Some(Arg {
                            val: Val::List(items),
                            ..
                        }) => items.into_iter().map(string).collect::<Result<_>>()?,
                        Some(other) => return at(other.pos, "stopWords is a list of strings"),
                        None => BTreeSet::new(),
                    },
                    stored: args.named("stored").map(string).transpose()?,
                    settings: search_settings(&mut args)?,
                });
            }
            "check" => model.checks.push(string(args.need("expression")?)?),
            "generated" => model.generated.push(Generated {
                column: string(args.need("column")?)?,
                ty: string(args.need("type")?)?,
                sql: string(args.need("sql")?)?,
            }),
            "map" => model.table = string(args.need("name")?)?,
            "namespace" => model.namespace = string(args.need("name")?)?,
            "was" => model.was = Some(string(args.need("name")?)?),
            "storage" => {
                model.storage = match name(args.need("policy")?)?.as_str() {
                    "Durable" => StoragePolicy::Durable,
                    "MemoryOnly" => StoragePolicy::MemoryOnly,
                    _ => return at(pos, "storage is Durable or MemoryOnly"),
                }
            }
            "partition" => model.partition = Some(partition(&mut args, pos)?),
            "tenant" => model.tenant = true,
            "ttl" => {
                let seconds = args.need("seconds")?;
                model.ttl = match number::<u64>(&seconds) {
                    Ok(seconds) if seconds > 0 => Some(seconds),
                    _ => return at(pos, "@@ttl takes whole seconds, 1 or more"),
                }
            }
            "paging" => {
                let mut paging = Paging {
                    cursor: false,
                    offset: false,
                    max: Paging::MAX,
                };
                let max = args.named("max");
                while let Some(kind) = args.take("kind") {
                    match name(kind)?.as_str() {
                        "cursor" => paging.cursor = true,
                        "offset" => paging.offset = true,
                        _ => return at(pos, "@@paging takes cursor, offset or both"),
                    }
                }
                if !(paging.cursor || paging.offset) {
                    return at(pos, "@@paging takes cursor, offset or both");
                }
                if let Some(max) = max {
                    paging.max = match number::<u64>(&max) {
                        Ok(max) if max > 0 && paging.offset => max,
                        _ => {
                            return at(
                                max.pos,
                                "max is the largest skip + take of @@paging(offset): a whole number, 1 or more",
                            );
                        }
                    };
                }
                model.paging = Some(paging);
            }
            "shard" => model.shard = Some(shard(&mut args, pos)?),
            "allow" => {
                let ops = op_names(&name_list(args.need("ops")?)?)?;
                let roles = name_list(args.need("roles")?)?;
                let mut cond = |key: &str| match args.named(key) {
                    None => Ok(None),
                    Some(Arg {
                        val: Val::Cond(start, end),
                        ..
                    }) => Ok(Some((start, Some(end)))),
                    Some(other) => at(other.pos, "expected a condition"),
                };
                let (using, check) = (cond("where")?, cond("check")?);
                rule_shape(&ops, using.is_some(), check.is_some(), pos)?;
                rules.push(RawRule {
                    model: model.name.clone(),
                    name: None,
                    ops,
                    roles,
                    using,
                    check,
                });
            }
            "edge" => {
                return at(
                    pos,
                    "an edge's ends are fields: `follower Customer @edge(from, fields: [followerId], references: [id])` and one `@edge(to, …)`",
                );
            }
            other => return at(pos, format!("unknown model attribute `@@{other}`")),
        }
        args.finish()?;
    }
    for (index_name, fields, unique, method, ops, expressions, predicate) in pending_indexes {
        let name = index_name.unwrap_or_else(|| default_index_name(&model, &fields));
        model.indexes.push(Index {
            name,
            fields,
            unique,
            method,
            ops,
            expressions,
            predicate,
        });
    }
    if let Some((field, pos)) = denied.iter().find(|(f, _)| model.primary_key.contains(f)) {
        return at(
            *pos,
            format!("`{field}` is part of the primary key, which every role that sees a row reads"),
        );
    }
    Ok((model, checks, rules))
}

/// `<collection>_<columns>_idx`, the name an unnamed `@@index` gets.
pub fn default_index_name(model: &Model, fields: &[String]) -> String {
    let columns = model.columns(fields).unwrap_or_else(|| fields.to_vec());
    format!("{}_{}_idx", model.table, columns.join("_"))
}

/// Finds the source an `import` names: the importing file's key and the path as written, to
/// the imported file's key (unique per file, for cycles) and its text.
type Load<'a> = dyn FnMut(&str, &str) -> std::result::Result<(String, String), String> + 'a;

/// Plugins that come with the schema language, imported as `"udb:name"`.
pub fn builtin(path: &str) -> Option<&'static str> {
    match path {
        "udb:crypto" => Some(include_str!("plugins/crypto.udb")),
        _ => None,
    }
}

/// Every file a root parse reads: at most this many, and this many bytes in all.
const MAX_IMPORTED_FILES: usize = 256;
const MAX_IMPORTED_BYTES: usize = 16 << 20;

/// A schema file's text: a regular file, read no further than the size limit, so an import
/// of a device or a huge file fails instead of hanging or filling memory.
pub(crate) fn read_schema(path: &std::path::Path) -> std::result::Result<String, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    let mut text = String::new();
    file.take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() > MAX_SOURCE_BYTES {
        return Err("larger than 1 MiB".into());
    }
    Ok(text)
}

/// State shared by every file one root parse reads.
struct Imports<'l, 'a> {
    load: &'l mut Load<'a>,
    /// Files being parsed, outermost first, to refuse cycles.
    stack: Vec<String>,
    /// Each file is parsed once, however many files import it.
    cache: std::collections::BTreeMap<String, std::rc::Rc<Unit>>,
    bytes: usize,
}

/// Parses schema text. Built-in plugins can be imported; another file cannot, since the
/// text has no location to find it from: use [`parse_file`] or [`parse_at`].
pub fn parse(source: &str) -> Result<Schema> {
    let mut load = |_: &str, path: &str| match builtin(path) {
        Some(source) => Ok((path.to_string(), source.to_string())),
        None => Err(format!(
            "cannot import \"{path}\" from text without a file location; built-in plugins are \"udb:…\""
        )),
    };
    let mut imports = Imports {
        load: &mut load,
        stack: Vec::new(),
        cache: Default::default(),
        bytes: 0,
    };
    whole(parse_unit(source, "", &mut imports)?)
}

/// What only the root file's schema can confirm, with every model in it: a `cluster`
/// block's publications name models of its datasource. A file of datasources alone is
/// valid on its own and is checked where it is imported.
fn whole(unit: Unit) -> Result<Schema> {
    for source in &unit.schema.datasources {
        crate::cluster::check(&unit.schema, source).or_else(|message| {
            let declared = unit.sources.iter().find(|(name, _)| *name == source.name);
            match declared {
                Some((_, pos)) => at(*pos, message),
                None => Err(SchemaError::new(format!(
                    "datasource `{}`: {message}",
                    source.name
                ))),
            }
        })?;
    }
    Ok(unit.schema)
}

/// Parses the schema file at `path`, with its imports.
pub fn parse_file(path: &std::path::Path) -> Result<Schema> {
    let source =
        read_schema(path).map_err(|e| SchemaError::new(format!("{}: {e}", path.display())))?;
    parse_at(&source, path)
}

/// Parses `source` as the text of the file at `path`, which may not be saved yet; imports
/// are read from disk relative to it.
pub fn parse_at(source: &str, path: &std::path::Path) -> Result<Schema> {
    let mut load = |from: &str, import: &str| {
        if let Some(source) = builtin(import) {
            return Ok((import.to_string(), source.to_string()));
        }
        if import.starts_with("udb:") {
            return Err(format!("there is no built-in plugin \"{import}\""));
        }
        let base = std::path::Path::new(from)
            .parent()
            .unwrap_or(std::path::Path::new("."));
        let key = base
            .join(import)
            .canonicalize()
            .map_err(|e| format!("\"{import}\": {e}"))?;
        let source = read_schema(&key).map_err(|e| format!("\"{import}\": {e}"))?;
        Ok((key.display().to_string(), source))
    };
    let root = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let root = root.display().to_string();
    let mut imports = Imports {
        load: &mut load,
        stack: vec![root.clone()],
        cache: Default::default(),
        bytes: 0,
    };
    whole(parse_unit(source, &root, &mut imports)?)
}

/// An error inside an imported file, reported at the `import` that brought it in.
fn nested(error: SchemaError, pos: Pos, path: &str) -> SchemaError {
    let place = match error.line {
        0 => String::new(),
        line => format!("{line}:{}: ", error.column),
    };
    SchemaError {
        line: pos.0,
        column: pos.1,
        message: format!("in \"{path}\": {place}{}", error.message),
    }
}

/// Adds an imported declaration: `Some(true)` when new, `Some(false)` when the same one came
/// already (through another import), `None` when another of that name did.
fn join<T: Clone + PartialEq>(
    list: &mut Vec<T>,
    item: &T,
    name: fn(&T) -> &String,
) -> Option<bool> {
    match list.iter().find(|x| name(x) == name(item)) {
        Some(x) => (x == item).then_some(false),
        None => {
            list.push(item.clone());
            Some(true)
        }
    }
}

/// Refuses an imported declaration whose name is taken: `name_pos` is set for a name the
/// import lists, and unset for one it brings along.
fn admit(
    declared: &mut BTreeSet<String>,
    name: &str,
    joined: Option<bool>,
    name_pos: Option<Pos>,
    pos: Pos,
) -> Result<()> {
    let clash = match joined {
        Some(false) => return Ok(()),
        Some(true) if declared.insert(name.to_string()) => return Ok(()),
        Some(true) => "is declared here too",
        None => "differs from one imported already",
    };
    match name_pos {
        Some(p) if joined.is_some() => at(p, format!("`{name}` is declared twice")),
        Some(p) => at(p, format!("`{name}` {clash}")),
        None => at(pos, format!("`{name}` comes with this import and {clash}")),
    }
}

/// `auth from Model { name = field … }`: the model, and each name with its field and place.
type RawIdentity = (String, Vec<(String, String, Pos)>);
/// `import { names } from "path"`: where it is, each name with its place, and the path.
type Import = (Pos, Vec<(Pos, String)>, String);
/// An imported file's tokens, the starts of the routines taken from it, and its import.
type Pending = (Vec<(Tok, Pos)>, Vec<usize>, Pos, String);

/// One parsed file: its schema with imports merged, and what re-checking its routines in
/// an importing file needs.
struct Unit {
    schema: Schema,
    /// Where the file declares each of its own datasources.
    sources: Vec<(String, Pos)>,
    toks: Vec<(Tok, Pos)>,
    /// Token index of each of the file's own routines, by name.
    starts: std::collections::BTreeMap<String, usize>,
    /// The file that declares each routine of `schema`: this one or one it imports.
    origin: std::collections::BTreeMap<String, String>,
}

fn parse_unit(source: &str, file: &str, imports: &mut Imports) -> Result<Unit> {
    let mut parser = Parser {
        toks: tokenize(source)?,
        i: 0,
    };
    let (mut enums, mut raw_models, mut raw_types) = (Vec::new(), Vec::new(), Vec::new());
    let (mut routine_starts, mut generators) = (Vec::new(), Vec::new());
    let mut raw_sql = Vec::new();
    let (mut policy_starts, mut roles, mut raw_auth) = (Vec::new(), Vec::new(), None);
    let mut raw_identity: Option<RawIdentity> = None;
    let mut datasources: Vec<Datasource> = Vec::new();
    let mut positions = Vec::new();
    let mut statements: Vec<Import> = Vec::new();
    // Where this file declares each datasource.
    let mut sources: Vec<(String, Pos)> = Vec::new();
    let mut declared = BTreeSet::new();
    while parser.peek().is_some() {
        let pos = parser.pos();
        // A routine's attribute, `@action` or `@trigger(…)`, comes before its `fn`. Here it
        // is only stepped over; the routine is read after the models.
        let start = parser.i;
        while parser.eat('@') {
            parser.ident()?;
            let mut depth = 0usize;
            while depth > 0 || parser.peek() == Some(&Tok::Sym('(')) {
                match parser.peek() {
                    Some(Tok::Sym('(')) => depth += 1,
                    Some(Tok::Sym(')')) => depth -= 1,
                    Some(_) => {}
                    None => return at(pos, "this attribute is not closed"),
                }
                parser.i += 1;
            }
        }
        let attributed = parser.i > start;
        let keyword_pos = parser.pos();
        let keyword = parser.ident()?;
        if attributed && keyword != "fn" {
            return at(keyword_pos, "an attribute is followed by `fn`");
        }
        // `import { a, b } from "path"`
        if keyword == "import" {
            parser.expect('{')?;
            let mut names = Vec::new();
            while !parser.eat('}') {
                if !names.is_empty() {
                    parser.expect(',')?;
                }
                names.push((parser.pos(), parser.ident()?));
            }
            if names.is_empty() {
                return at(pos, "name what to import: import { Name } from \"path\"");
            }
            if parser.ident().ok().as_deref() != Some("from") {
                return at(parser.pos(), "expected `from \"path\"`");
            }
            let Some(Tok::Str(path)) = parser.peek().cloned() else {
                return at(parser.pos(), "expected the path as a quoted string");
            };
            parser.i += 1;
            statements.push((pos, names, path));
            continue;
        }
        if let Some(Tok::Ident(name)) = parser.peek() {
            if SCALARS.contains(&name.as_str()) {
                return at(parser.pos(), format!("`{name}` is not a usable type name"));
            }
            if !declared.insert(name.clone()) {
                return at(parser.pos(), format!("`{name}` is declared twice"));
            }
        }
        match keyword.as_str() {
            "enum" => {
                let name = parser.ident()?;
                parser.expect('{')?;
                let mut values = Vec::new();
                while !parser.eat('}') {
                    values.push(parser.ident()?);
                }
                enums.push(EnumDef { name, values });
            }
            "model" => raw_models.push(parser.block()?),
            "type" => raw_types.push(parser.block()?),
            // A routine is read after the models it refers to; here only its extent is found:
            // from the keyword to the brace that closes its body.
            "fn" | "function" | "procedure" | "trigger" | "action" | "policy" => {
                match keyword.as_str() {
                    "policy" => policy_starts.push(parser.i - 1),
                    _ => routine_starts.push(start),
                }
                while parser.peek().is_some_and(|t| *t != Tok::Sym('{')) {
                    parser.i += 1;
                }
                let mut depth = 0usize;
                loop {
                    match parser.peek() {
                        Some(Tok::Sym('{')) => depth += 1,
                        Some(Tok::Sym('}')) => depth -= 1,
                        Some(_) => {}
                        None => return at(pos, format!("this {keyword}'s body is not closed")),
                    }
                    parser.i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            "sql" => {
                let text_pos = parser.pos();
                let Some(Tok::Str(text)) = parser.peek().cloned() else {
                    return at(text_pos, "expected `$$ CREATE … $$` after `sql`");
                };
                parser.i += 1;
                let read = crate::raw_sql::read(&text)
                    .or_else(|e| at(text_pos, format!("sql block: {e}")))?;
                raw_sql.push((text_pos, read));
            }
            "generator" => {
                let name = parser.ident()?;
                parser.expect('{')?;
                let mut generator = Generator {
                    provider: name.clone(),
                    name,
                    output: String::new(),
                    options: Default::default(),
                };
                while !parser.eat('}') {
                    let (key_pos, key) = (parser.pos(), parser.ident()?);
                    let Some(Tok::Str(value)) = parser.peek().cloned() else {
                        return at(parser.pos(), "expected a quoted string");
                    };
                    parser.i += 1;
                    let seen = match key.as_str() {
                        "provider" => generator.provider != generator.name,
                        "output" => !generator.output.is_empty(),
                        _ => generator.options.contains_key(&key),
                    };
                    if seen {
                        return at(key_pos, format!("`{key}` is set twice"));
                    }
                    match key.as_str() {
                        "provider" => generator.provider = value,
                        "output" => generator.output = value,
                        _ => {
                            generator.options.insert(key, value);
                        }
                    }
                }
                if generator.output.is_empty() {
                    return at(pos, "a generator needs `output \"directory\"`");
                }
                // `kind "client"` or `kind "diagram"`: what it makes, which its provider must
                // match. Without it the provider says.
                if let Some(kind) = generator.options.get("kind") {
                    let providers: &[&str] = match kind.as_str() {
                        "client" => &CLIENT_PROVIDERS,
                        "diagram" => &DIAGRAM_PROVIDERS,
                        other => {
                            return at(
                                pos,
                                format!("generator kind `{other}`: use \"client\" or \"diagram\""),
                            );
                        }
                    };
                    if !providers.contains(&generator.provider.as_str()) {
                        return at(
                            pos,
                            format!(
                                "a {kind} generator's provider is {}; `{}` is not one",
                                providers.join(", "),
                                generator.provider
                            ),
                        );
                    }
                }
                generators.push(generator);
            }
            // `datasource db { provider "postgresql"  version "17"  url env("VAR")  rules "both" }`
            "datasource" => {
                let name = parser.ident()?;
                parser.expect('{')?;
                // Replaced below: a datasource without a provider is refused, never assumed.
                let mut provider = None;
                let mut source = Datasource {
                    name,
                    provider: Provider::Postgresql,
                    versions: Vec::new(),
                    url_env: None,
                    rules: RulesAt::Database,
                    outbox: OutboxVersions::Clock,
                    cluster: None,
                };
                let mut seen = BTreeSet::new();
                let (mut versions, mut version_pos, mut rules_pos) = (Vec::new(), pos, None);
                let mut cluster_pos = None;
                let mut outbox_pos = None;
                while !parser.eat('}') {
                    let (key_pos, key) = (parser.pos(), parser.ident()?);
                    if !seen.insert(key.clone()) {
                        return at(key_pos, format!("`{key}` is set twice"));
                    }
                    // `url` takes `env("NAME")`, so the URL and its password stay out of the file.
                    if key == "url" {
                        let call = (parser.ident().ok(), parser.eat('('));
                        let Some(Tok::Str(var)) = parser.peek().cloned() else {
                            return at(
                                key_pos,
                                "write `url env(\"NAME\")`: the URL is read from that environment variable",
                            );
                        };
                        parser.i += 1;
                        if call != (Some("env".into()), true) || !parser.eat(')') {
                            return at(
                                key_pos,
                                "write `url env(\"NAME\")`: the URL is read from that environment variable",
                            );
                        }
                        source.url_env = Some(var);
                        continue;
                    }
                    // `cluster { … }`: the server's replication, as it should be.
                    if key == "cluster" {
                        cluster_pos = Some(key_pos);
                        source.cluster = Some(crate::cluster::parse(&mut parser)?);
                        continue;
                    }
                    let Some(Tok::Str(value)) = parser.peek().cloned() else {
                        return at(parser.pos(), "expected a quoted string");
                    };
                    parser.i += 1;
                    match key.as_str() {
                        "provider" => match Provider::named(&value) {
                            Some(found) => provider = Some(found),
                            None => {
                                let known: Vec<String> =
                                    (Provider::ALL.iter()).map(|p| format!("\"{p}\"")).collect();
                                return at(
                                    key_pos,
                                    format!("provider `{value}`: use {}", known.join(" or ")),
                                );
                            }
                        },
                        // Checked below, once the provider is known whatever the order.
                        "version" => {
                            for part in value.split(',').map(str::trim) {
                                versions.push((part.parse::<u32>().ok(), part.to_string()));
                            }
                            version_pos = key_pos;
                        }
                        "rules" => {
                            rules_pos = Some(key_pos);
                            source.rules = match value.as_str() {
                                "database" => RulesAt::Database,
                                "client" => RulesAt::Client,
                                "both" => RulesAt::Both,
                                other => {
                                    return at(
                                        key_pos,
                                        format!(
                                            "rules `{other}`: use \"database\", \"client\" or \"both\""
                                        ),
                                    );
                                }
                            };
                        }
                        "outbox" => {
                            outbox_pos = Some(key_pos);
                            source.outbox = match value.as_str() {
                                "clock" => OutboxVersions::Clock,
                                "counter" => OutboxVersions::Counter,
                                other => {
                                    return at(
                                        key_pos,
                                        format!("outbox `{other}`: use \"clock\" or \"counter\""),
                                    );
                                }
                            };
                        }
                        other => {
                            return at(
                                key_pos,
                                format!(
                                    "a datasource takes provider, version, url, rules, outbox and cluster, not `{other}`"
                                ),
                            );
                        }
                    }
                }
                let Some(provider) = provider else {
                    return at(pos, "a datasource needs `provider \"postgresql\"`");
                };
                source.provider = provider;
                let dialect = crate::dialect::of(provider);
                let (floor, example, server) = dialect.versions();
                for (major, part) in versions {
                    match major {
                        Some(major) if major >= floor => source.versions.push(major),
                        _ => {
                            return at(
                                version_pos,
                                format!(
                                    "version `{part}`: list {server} major versions, {floor} or later, such as \"{example}\""
                                ),
                            );
                        }
                    }
                }
                if let Some(cluster_pos) = cluster_pos
                    && !dialect.caps().cluster
                {
                    return at(
                        cluster_pos,
                        format!(
                            "a {provider} datasource takes no `cluster`: it declares PostgreSQL's replication"
                        ),
                    );
                }
                if let Some(outbox_pos) = outbox_pos
                    && !dialect.caps().outbox
                {
                    return at(
                        outbox_pos,
                        format!(
                            "a {provider} datasource takes no `outbox`: it says what versions the writes actions queue for a redis datasource carry"
                        ),
                    );
                }
                sources.push((source.name.clone(), pos));
                if let Some(rules_pos) = rules_pos
                    && !crate::caps::of(&source).rules
                {
                    return at(
                        rules_pos,
                        format!(
                            "a {} datasource has no access rules, so it takes no `rules`",
                            source.provider
                        ),
                    );
                }
                datasources.push(source);
            }
            // `role name inherits a, b`
            "role" => {
                let name = parser.ident()?;
                positions.push((format!("role `{name}`"), pos));
                let mut parents = Vec::new();
                if parser.peek() == Some(&Tok::Ident("inherits".into())) {
                    parser.i += 1;
                    loop {
                        parents.push(parser.ident()?);
                        if !parser.eat(',') {
                            break;
                        }
                    }
                }
                roles.push(Role { name, parents });
            }
            // `auth { name Type? … }`: types are resolved once enums are known.
            "auth" => {
                if raw_auth.is_some() || raw_identity.is_some() {
                    return at(pos, "a schema has one `auth` block");
                }
                // `auth from Model { name = field … }`: values read from one row.
                if parser.peek() == Some(&Tok::Ident("from".into())) {
                    parser.i += 1;
                    let (model_pos, model) = (parser.pos(), parser.ident()?);
                    parser.expect('{')?;
                    let mut values = Vec::new();
                    while !parser.eat('}') {
                        let (value_pos, name) = (parser.pos(), parser.ident()?);
                        if parser.peek() != Some(&Tok::Op("=")) {
                            return at(
                                parser.pos(),
                                format!("expected `{name} = field` of `{model}`"),
                            );
                        }
                        parser.i += 1;
                        let field = parser.ident()?;
                        if values.iter().any(|(n, _, _)| *n == name) {
                            return at(value_pos, format!("`{name}` is set twice"));
                        }
                        if name != "role" {
                            positions.push((format!("auth value `{name}`"), value_pos));
                        }
                        values.push((name, field, value_pos));
                    }
                    positions.push((format!("auth from `{model}`"), model_pos));
                    raw_identity = Some((model, values));
                    continue;
                }
                parser.expect('{')?;
                let mut values = Vec::new();
                while !parser.eat('}') {
                    let (value_pos, name) = (parser.pos(), parser.ident()?);
                    positions.push((format!("auth value `{name}`"), value_pos));
                    let ty_name = parser.ident()?;
                    let args = match parser.eat('(') {
                        true => parser.args(')', 0)?,
                        false => Vec::new(),
                    };
                    let optional = parser.eat('?');
                    let ty = RawType {
                        name: ty_name,
                        args,
                        arrays: 0,
                        optional,
                    };
                    values.push((name, ty, value_pos));
                }
                raw_auth = Some(values);
            }
            other => {
                return at(
                    pos,
                    format!(
                        "expected `model`, `type`, `enum`, `function`, `procedure`, `trigger`, `action`, `generator`, `datasource`, `role`, `auth`, `policy` or `import`, found `{other}`"
                    ),
                );
            }
        }
    }
    // Imports: each file is parsed on its own; the declarations it is asked for join this
    // schema. An imported routine brings the routines it calls from its file, and is checked
    // again against the joined schema below.
    let mut imported = Schema::default();
    let mut imported_routines: Vec<Pending> = Vec::new();
    // Routines taken already, by file and name: one reached again through another import
    // of the same file is the same routine, not a second declaration.
    let mut taken: BTreeSet<(String, String)> = BTreeSet::new();
    let mut imported_auth: Option<(Vec<AuthValue>, Option<Identity>, Pos)> = None;
    let mut routine_origin: BTreeMap<String, String> = BTreeMap::new();
    for (pos, names, path) in statements {
        let (key, source) = (imports.load)(file, &path).or_else(|e| at(pos, e))?;
        if imports.stack.contains(&key) {
            return at(
                pos,
                format!("\"{path}\" imports this file back: an import cycle"),
            );
        }
        let unit = match imports.cache.get(&key) {
            Some(unit) => unit.clone(),
            None => {
                imports.bytes += source.len();
                if imports.cache.len() >= MAX_IMPORTED_FILES || imports.bytes > MAX_IMPORTED_BYTES {
                    return at(pos, "imports read more than 256 files or 16 MiB");
                }
                imports.stack.push(key.clone());
                let parsed =
                    parse_unit(&source, &key, imports).map_err(|e| nested(e, pos, &path))?;
                imports.stack.pop();
                let parsed = std::rc::Rc::new(parsed);
                imports.cache.insert(key.clone(), parsed.clone());
                parsed
            }
        };
        // The named declarations and, transitively, what they need: a model its types, the
        // models it reaches, its roles, `auth` and the functions it calls; a type its types;
        // a role its parents. A routine brings the routines it calls.
        let s = &unit.schema;
        let mut named = BTreeSet::new();
        for (name_pos, name) in &names {
            if !named.insert(name.clone()) {
                return at(*name_pos, format!("`{name}` is declared twice"));
            }
        }
        // Enums, types, models and roles to take, each with its place in the import when
        // named there.
        let mut take: BTreeMap<String, Option<Pos>> = BTreeMap::new();
        let (mut queue, mut wanted) = (Vec::new(), Vec::new());
        queue.extend(names.into_iter().rev().map(|(p, n)| (n, Some(p))));
        while let Some((name, name_pos)) = queue.pop() {
            if take.contains_key(&name) || wanted.contains(&name) {
                continue;
            }
            let needs = if name == "auth" && !s.auth.is_empty() {
                if let Some((other, other_id, _)) = &imported_auth
                    && (*other != s.auth || *other_id != s.identity)
                {
                    return at(
                        name_pos.unwrap_or(pos),
                        "a different `auth` is imported already",
                    );
                }
                imported_auth = Some((s.auth.clone(), s.identity.clone(), name_pos.unwrap_or(pos)));
                // The model a user is read from comes along, and the roles its role column holds.
                if let Some(id) = &s.identity {
                    queue.push((id.model.clone(), None));
                    let column = s.model(&id.model).and_then(|m| {
                        m.scalars()
                            .find(|(n, _)| Some(*n) == id.role.as_deref())
                            .map(|(_, c)| c)
                    });
                    if let Some(Type::Enum(e)) = column.map(|c| &c.ty)
                        && let Some(e) = s.enum_def(e)
                    {
                        let roles = e
                            .values
                            .iter()
                            .filter(|v| s.roles.iter().any(|r| &r.name == *v));
                        queue.extend(roles.map(|v| (v.clone(), None)));
                    }
                }
                continue;
            } else if s.routines.iter().any(|r| r.name == name) {
                wanted.push(name);
                continue;
            } else if s.enum_def(&name).is_some() {
                crate::deps::Needs::default()
            } else if let Some(found) = s.type_def(&name) {
                crate::deps::type_def(found)
            } else if let Some(found) = s.model(&name) {
                crate::deps::model(found)
            } else if let Some(found) = s.roles.iter().find(|r| r.name == name) {
                crate::deps::role(found)
            } else if s.datasources.iter().any(|d| d.name == name) {
                crate::deps::Needs::default()
            } else {
                let name_pos = name_pos.unwrap_or(pos);
                return at(name_pos, format!("`{name}` is not declared in \"{path}\""));
            };
            take.insert(name, name_pos);
            if needs.auth {
                queue.push(("auth".into(), None));
            }
            queue.extend(needs.names.into_iter().map(|n| (n, None)));
            wanted.extend(needs.routines);
        }
        // In the order the file declares them, as if written here.
        let mut admit_all = |name: &String, joined| match take.get(name) {
            Some(&name_pos) => admit(&mut declared, name, joined, name_pos, pos),
            None => Ok(()),
        };
        for found in s.enums.iter().filter(|e| take.contains_key(&e.name)) {
            admit_all(&found.name, join(&mut imported.enums, found, |e| &e.name))?;
        }
        for found in s.types.iter().filter(|t| take.contains_key(&t.name)) {
            admit_all(&found.name, join(&mut imported.types, found, |t| &t.name))?;
        }
        for found in s.models.iter().filter(|m| take.contains_key(&m.name)) {
            admit_all(&found.name, join(&mut imported.models, found, |m| &m.name))?;
        }
        for found in s.roles.iter().filter(|r| take.contains_key(&r.name)) {
            admit_all(&found.name, join(&mut imported.roles, found, |r| &r.name))?;
        }
        for found in s.datasources.iter().filter(|d| take.contains_key(&d.name)) {
            let joined = join(&mut imported.datasources, found, |d| &d.name);
            admit_all(&found.name, joined)?;
        }
        // The routines wanted and, transitively, what they call; each is read from the file
        // that declares it, which may be one this file imports.
        let mut needed: Vec<String> = Vec::new();
        while let Some(name) = wanted.pop() {
            if needed.contains(&name) {
                continue;
            }
            if let Some(routine) = s.routines.iter().find(|r| r.name == name) {
                wanted.extend(crate::logic::calls(routine));
            }
            needed.push(name);
        }
        let mut by_origin: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for name in &needed {
            let Some(origin) = unit.origin.get(name) else {
                continue;
            };
            // The same routine reached again, through this or another import, is taken once.
            if !taken.insert((origin.clone(), name.clone())) {
                continue;
            }
            if !declared.insert(name.clone()) {
                let message = match named.contains(name) {
                    true => format!("`{name}` is declared twice"),
                    false => format!("`{name}` comes with this import and is declared here too"),
                };
                return at(pos, message);
            }
            let owner = if *origin == key {
                &unit
            } else {
                &imports.cache[origin]
            };
            by_origin
                .entry(origin.clone())
                .or_default()
                .push(owner.starts[name]);
            routine_origin.insert(name.clone(), origin.clone());
        }
        // Routines of the file's own imports first: its own may call them. Each file's in the
        // order it declares them.
        by_origin
            .values_mut()
            .for_each(|starts| starts.sort_unstable());
        let own = by_origin.remove(&key);
        for (origin, starts) in by_origin {
            let toks = imports.cache[&origin].toks.clone();
            imported_routines.push((toks, starts, pos, path.clone()));
        }
        if let Some(starts) = own {
            imported_routines.push((unit.toks.clone(), starts, pos, path));
        }
    }
    let model_names: BTreeSet<String> = raw_models
        .iter()
        .map(|m| m.name.clone())
        .chain(imported.models.iter().map(|m| m.name.clone()))
        .collect();
    let enum_names: BTreeSet<String> = enums
        .iter()
        .map(|e| e.name.clone())
        .chain(imported.enums.iter().map(|e| e.name.clone()))
        .collect();
    let type_names: BTreeSet<String> = raw_types
        .iter()
        .map(|t| t.name.clone())
        .chain(imported.types.iter().map(|t| t.name.clone()))
        .collect();
    let mut types = Vec::new();
    for raw in raw_types {
        positions.push((format!("type `{}`", raw.name), raw.pos));
        if let Some(attr) = raw.attrs.first() {
            return at(attr.pos, "a type holds fields only");
        }
        if raw.source.is_some() {
            return at(
                raw.pos,
                "a type is in no datasource: every datasource shares it",
            );
        }
        let (mut fields, mut extra) = (Vec::new(), None);
        for field in raw.fields {
            let (is_extra, field_pos) = (field.extra, field.pos);
            if is_extra && extra.is_some() {
                return at(field_pos, "a type takes one `[key] Type` line");
            }
            let mut member = TypeField {
                ty: scalar_type(&field.ty, &enum_names, &type_names, field.pos)?,
                nullable: field.ty.optional,
                name: field.name,
                min: None,
                max: None,
                min_items: None,
                max_items: None,
            };
            for attr in field.attrs {
                let (pos, kind) = (attr.pos, attr.name.clone());
                if !matches!(kind.as_str(), "min" | "max" | "minItems" | "maxItems") {
                    return at(
                        pos,
                        "a field of a type takes only @min, @max, @minItems and @maxItems",
                    );
                }
                let mut args = Args::new(attr);
                let value = args.need("value")?;
                match kind.as_str() {
                    "min" => member.min = Some(number(&value)?),
                    "max" => member.max = Some(number(&value)?),
                    "minItems" => member.min_items = Some(number(&value)?),
                    _ => member.max_items = Some(number(&value)?),
                }
                args.finish()?;
            }
            if is_extra {
                extra = Some(member);
            } else {
                fields.push(member);
            }
        }
        types.push(TypeDef {
            name: raw.name,
            fields,
            extra,
        });
    }
    let (mut models, mut raw_rules) = (Vec::new(), Vec::new());
    let mut end_checks = Vec::new();
    for raw in raw_models {
        positions.push((format!("model `{}`", raw.name), raw.pos));
        if let Some(field) = raw.fields.iter().find(|f| f.extra) {
            return at(
                field.pos,
                "only a `type` takes other keys; a model's columns are all named",
            );
        }
        let (model, checks, rules) = build_model(raw, &model_names, &enum_names, &type_names)?;
        models.push(model);
        end_checks.extend(checks);
        raw_rules.extend(rules);
    }
    imported.enums.extend(enums);
    imported.types.extend(types);
    imported.models.extend(models);
    for (target, references, pos) in end_checks {
        if let Some(m) = imported.models.iter().find(|m| m.name == target)
            && references != m.primary_key
        {
            return at(
                pos,
                format!(
                    "an edge end references `{target}`'s primary key: write references: [{}]",
                    m.primary_key.join(", ")
                ),
            );
        }
    }
    imported.roles.extend(roles);
    for (name, ty, pos) in raw_auth.unwrap_or_default() {
        let nullable = ty.optional;
        let ty = scalar_type(&ty, &enum_names, &type_names, pos)?;
        imported.auth.push(AuthValue { name, ty, nullable });
    }
    // `auth from Model`: each value has its field's type; the key is the primary key's value.
    if let Some((model_name, entries)) = raw_identity {
        let pos = entries.first().map_or((0, 0), |e| e.2);
        let Some(model) = imported.models.iter().find(|m| m.name == model_name) else {
            return at(pos, format!("auth from `{model_name}`: no such model"));
        };
        let mut identity = Identity {
            model: model_name.clone(),
            key: String::new(),
            role: None,
            values: Vec::new(),
        };
        for (name, field, value_pos) in entries {
            let Some((_, s)) = model.scalars().find(|(n, _)| *n == field) else {
                return at(
                    value_pos,
                    format!("`{field}` is not a column of `{model_name}`"),
                );
            };
            if name == "role" {
                identity.role = Some(field);
                continue;
            }
            if model.primary_key == [field.clone()] {
                identity.key = name.clone();
            }
            imported.auth.push(AuthValue {
                name: name.clone(),
                ty: s.ty.clone(),
                nullable: s.nullable,
            });
            identity.values.push((name, field));
        }
        imported.identity = Some(identity);
    }
    // An imported `auth`, named or brought by a model's rules, is this file's unless it
    // declares the same one.
    if let Some((auth, identity, pos)) = imported_auth {
        if !imported.auth.is_empty() && (imported.auth != auth || imported.identity != identity) {
            return at(
                pos,
                "the imported `auth` differs from the one declared here",
            );
        }
        imported.auth = auth;
        imported.identity = identity;
    }
    imported.datasources.extend(datasources);
    let mut schema = Schema {
        generators,
        ..imported
    };
    let mut known = Vec::new();
    for (toks, starts, pos, path) in &imported_routines {
        let checked = crate::logic::routines(toks, starts, &schema, &known)
            .map_err(|e| nested(e, *pos, path))?;
        known.extend(checked);
    }
    let own = crate::logic::routines(&parser.toks, &routine_starts, &schema, &known)?;
    let starts: BTreeMap<String, usize> = routine_starts
        .iter()
        .filter_map(|&i| {
            // The name follows the keyword, which follows the attribute when there is one.
            let attributed = parser.toks[i].0 == Tok::Sym('@');
            let is_fn = |t: &(Tok, Pos)| t.0 == Tok::Ident("fn".into());
            let keyword = match attributed {
                true => i + parser.toks[i..].iter().position(is_fn)?,
                false => i,
            };
            match parser.toks.get(keyword + 1) {
                Some((Tok::Ident(name), _)) => Some((name.clone(), i)),
                _ => None,
            }
        })
        .collect();
    let mut origin = routine_origin;
    origin.extend(starts.keys().map(|name| (name.clone(), file.to_string())));
    known.extend(own);
    schema.routines = known;
    // `sql` blocks: PostgreSQL only, one per object, and not the name of a routine.
    let postgres = schema
        .datasources
        .iter()
        .filter(|d| d.provider == Provider::Postgresql)
        .count();
    let mut made = BTreeSet::new();
    for (pos, raw) in &raw_sql {
        if !schema.datasources.is_empty() && postgres != 1 {
            return at(
                *pos,
                "a `sql` block needs exactly one postgresql datasource to go to",
            );
        }
        let key = match raw.kind {
            crate::RawKind::Trigger => format!("trigger {} on {:?}", raw.name, raw.table),
            _ => raw.name.clone(),
        };
        let routine = raw.kind != crate::RawKind::Trigger
            && schema.routines.iter().any(|r| r.name == raw.name);
        if routine || !made.insert(key) {
            return at(*pos, format!("`{}` is made twice", raw.name));
        }
    }
    schema.sql = raw_sql.into_iter().map(|(_, raw)| raw).collect();
    // A `batch` is independent of the triggers its writes fire only if none of them writes
    // what it reads; that needs every routine, so it is checked here, at the routine.
    crate::batch::triggers(&schema).or_else(|(routine, message)| {
        let pos = (starts.get(&routine))
            .and_then(|&i| parser.toks.get(i))
            .map_or((1, 1), |t| t.1);
        at(pos, message)
    })?;
    for start in policy_starts {
        raw_rules.push(policy(&parser.toks, start, &schema)?);
    }
    rules(&parser.toks, raw_rules, &mut schema)?;
    // After the routines, which a `@default(name())` refers to.
    schema.validate().map_err(|mut e| {
        // Point at the model the message names; validation itself is position-free.
        if let Some((_, pos)) = positions
            .iter()
            .find(|(prefix, _)| e.message.starts_with(prefix.as_str()))
        {
            (e.line, e.column) = *pos;
        }
        e
    })?;
    Ok(Unit {
        schema,
        sources,
        toks: parser.toks,
        starts,
        origin,
    })
}
