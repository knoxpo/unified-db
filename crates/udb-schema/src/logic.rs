//! Routines: functions, procedures and triggers written in the schema's own language.
//!
//! A routine is parsed and checked in one pass against the models, the routines' signatures
//! and its own variables, so every mistake is an error with a position. What comes out is a
//! tree without positions that a backend compiles; nothing in it is database text.
//!
//! Names are schema names: models and fields as the file spells them. Inside a query
//! (`Model where …`, the values of an `update`) a bare name is a variable when one is
//! declared and otherwise a field of the queried model; `Model.field` is always the field.
use crate::{
    ir::*,
    parse::{Parser, Pos, Tok, at},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt::Write as _};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Routine {
    pub name: String,
    pub kind: RoutineKind,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RoutineKind {
    Function {
        returns: Type,
    },
    Procedure,
    /// Run by a client, never called by a routine. It runs in one postgresql database and
    /// queues writes to redis models, which the client makes after that database commits.
    Action {
        returns: Option<Returns>,
        /// `in NAME`: the postgresql datasource it runs in, for one whose models do not say.
        source: Option<String>,
    },
    /// Runs once per row. A `before` trigger may change `new`; an `after` trigger may not.
    Trigger {
        before: bool,
        events: Vec<Event>,
        model: String,
        when: Option<Expr>,
    },
}
/// What an action hands back to the client that ran it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Returns {
    Value(Type),
    /// One row of a model, or nothing when the row variable returned found none.
    Row(String),
    /// `Model[]`: the rows `return all(Model where …)` matches, by primary key.
    Rows(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Insert,
    Update,
    Delete,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Stmt {
    Let {
        name: String,
        ty: Type,
        value: Expr,
    },
    /// `let name = one(Model where …)`: the first matching row, or a row of nulls.
    LetRow {
        name: String,
        model: String,
        filter: Option<Expr>,
    },
    Assign {
        name: String,
        value: Expr,
    },
    /// `new.field = value` in a `before` trigger.
    SetNew {
        field: String,
        value: Expr,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Vec<Stmt>,
    },
    For {
        row: String,
        model: String,
        filter: Option<Expr>,
        body: Vec<Stmt>,
        /// `chunk n`: each call handles at most `n` rows and the client repeats it. Redis
        /// only, and then the loop is its procedure's whole body.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chunk: Option<u64>,
    },
    /// `for (i in from..to)`: `i` takes each Int from `from` up to, not including, `to`.
    Range {
        var: String,
        from: Expr,
        to: Expr,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    /// `return all(Model where …)` in an action that returns `Model[]`.
    ReturnRows {
        model: String,
        filter: Option<Expr>,
    },
    /// `set Model { … }` in an action: the whole row of a redis model, written after the
    /// action's database commits. A column left out is null.
    Set {
        model: String,
        values: Vec<(String, Expr)>,
    },
    Raise(String),
    Insert {
        model: String,
        values: Vec<(String, Expr)>,
    },
    Update {
        model: String,
        values: Vec<(String, Expr)>,
        filter: Expr,
    },
    Delete {
        model: String,
        filter: Expr,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// `afterCommit(() => …)` in an action: `set` and `delete` of redis models. Their values
    /// are evaluated in the transaction; the writes are made after it commits.
    AfterCommit(Vec<Stmt>),
    /// `batch(datasource, rows, (row) => { … })`: a loop over rows that must run as set-based
    /// statements. Every model in it belongs to `source`.
    Batch {
        source: String,
        row: String,
        model: String,
        filter: Option<Expr>,
        body: Vec<Stmt>,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Var(String),
    /// A field of `new`, `old`, a loop row or a `one(…)` row.
    Field {
        row: String,
        field: String,
    },
    /// A field of the model being queried.
    Column {
        model: String,
        field: String,
    },
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// A declared function, or a built-in when `builtin`.
    Call {
        name: String,
        args: Vec<Expr>,
        builtin: bool,
    },
    Query {
        kind: QueryKind,
        model: String,
        /// What an aggregate is taken over; none for `count` and `exists`.
        value: Option<Box<Expr>>,
        filter: Option<Box<Expr>>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueryKind {
    Count,
    Exists,
    Sum,
    Min,
    Max,
    Avg,
}

const OPERATORS: [(&str, BinaryOp, u8); 13] = [
    ("||", BinaryOp::Or, 1),
    ("&&", BinaryOp::And, 2),
    ("==", BinaryOp::Eq, 3),
    ("!=", BinaryOp::Ne, 3),
    ("<", BinaryOp::Lt, 3),
    ("<=", BinaryOp::Le, 3),
    (">", BinaryOp::Gt, 3),
    (">=", BinaryOp::Ge, 3),
    ("+", BinaryOp::Add, 4),
    ("-", BinaryOp::Sub, 4),
    ("*", BinaryOp::Mul, 5),
    ("/", BinaryOp::Div, 5),
    ("%", BinaryOp::Rem, 5),
];
const QUERIES: [(&str, QueryKind); 6] = [
    ("count", QueryKind::Count),
    ("exists", QueryKind::Exists),
    ("sum", QueryKind::Sum),
    ("min", QueryKind::Min),
    ("max", QueryKind::Max),
    ("avg", QueryKind::Avg),
];
/// Built-in functions. Every backend must give them these meanings.
pub const BUILTINS: [&str; 15] = [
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
];

const KEYWORDS: [&str; 19] = [
    "let", "if", "else", "for", "in", "return", "raise", "insert", "update", "delete", "set",
    "where", "new", "old", "null", "true", "false", "one", "auth",
];

/// What the checker knows a value to be.
#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Null,
    Bool,
    /// `Int`, `Float` or `Decimal`; they mix freely.
    Num(Type),
    Text,
    Enum(String),
    /// A type that only matches itself: `Uuid`, `Timestamp`, `Json`, ….
    Other(Type),
    Row(String),
    /// What `findMany` gives: rows to pass to `each` or `batch`, or to return.
    Rows(String),
}
impl Ty {
    fn of(ty: &Type) -> Ty {
        match ty {
            Type::Bool => Ty::Bool,
            Type::Int | Type::Float | Type::Decimal { .. } => Ty::Num(ty.clone()),
            Type::Text | Type::Varchar(_) => Ty::Text,
            Type::Enum(name) => Ty::Enum(name.clone()),
            Type::TimestampP(_) => Ty::Other(Type::Timestamp),
            Type::TimeP(_) => Ty::Other(Type::Time),
            other => Ty::Other(other.clone()),
        }
    }
    fn fits(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Null, _) | (_, Ty::Null) | (Ty::Num(_), Ty::Num(_)) => true,
            // A text literal's value is checked against the enum where the two meet.
            (Ty::Text, Ty::Enum(_)) | (Ty::Enum(_), Ty::Text) => true,
            _ => self == other,
        }
    }
    fn name(&self) -> String {
        match self {
            Ty::Null => "null".into(),
            Ty::Bool => "Bool".into(),
            Ty::Text => "Text".into(),
            Ty::Num(ty) | Ty::Other(ty) => crate::print::type_name(ty),
            Ty::Enum(name) => name.clone(),
            Ty::Row(model) => format!("a {model} row"),
            Ty::Rows(model) => format!("{model} rows"),
        }
    }
    /// The declared type a variable of this kind gets; none for null and rows.
    fn declared(&self) -> Option<Type> {
        match self {
            Ty::Bool => Some(Type::Bool),
            Ty::Text => Some(Type::Text),
            Ty::Num(ty) | Ty::Other(ty) => Some(ty.clone()),
            Ty::Enum(name) => Some(Type::Enum(name.clone())),
            Ty::Null | Ty::Row(_) | Ty::Rows(_) => None,
        }
    }
}

struct Signature {
    params: Vec<Type>,
    /// None for a procedure.
    returns: Option<Type>,
}
struct Var {
    name: String,
    ty: Ty,
    pos: Pos,
    used: bool,
    /// Parameters and loop rows cannot be assigned and need not be used.
    variable: bool,
}

struct Checker<'a> {
    p: Parser,
    schema: &'a Schema,
    signatures: &'a BTreeMap<String, Signature>,
    vars: Vec<Var>,
    /// The model, whether it is `before`, and the events, inside a trigger.
    trigger: Option<(&'a Model, bool, Vec<Event>)>,
    /// The model whose fields bare names may mean, and how many were used.
    query: Option<&'a Model>,
    /// The model a rule protects: its fields are reachable by bare name, or as `Model.field`
    /// inside a query over another model.
    policy: Option<&'a Model>,
    columns: usize,
    /// What a function returns; none in a procedure or trigger.
    result: Option<Ty>,
    /// Inside an action: what it returns.
    action: Option<Option<Returns>>,
    /// The postgresql and the redis datasource an action's models have named so far.
    host: Option<&'a str>,
    redis: Option<&'a str>,
    /// Every action's name: a routine cannot call one.
    actions: &'a [String],
    /// Declared with `fn`: a redis write is refused outside `afterCommit`.
    modern: bool,
    /// Of `new` and `old`, those a trigger declared with `fn` did not take as parameters.
    absent: Vec<&'static str>,
    /// A lambda's parameter standing for a row of the model it queries: `row.field` is the
    /// model's field.
    alias: Option<(String, &'a Model)>,
    /// Inside `afterCommit`.
    after: bool,
    /// Inside `batch`: the datasource it names.
    batch: Option<&'a Datasource>,
    /// What `findMany` variables hold. Their rows are read where they are used, so a use
    /// must see what the declaration saw: no write in between (`writes`), same loop (`loops`).
    rows: Vec<Rows>,
    writes: usize,
    loops: usize,
}
struct Rows {
    name: String,
    model: String,
    filter: Option<Expr>,
    writes: usize,
    loops: usize,
}
/// Function forms that are statements, and those that give a value to `let` or `return`.
const FORMS: [&str; 11] = [
    "raise",
    "insert",
    "update",
    "set",
    "delete",
    "each",
    "batch",
    "chunk",
    "afterCommit",
    "findOne",
    "findMany",
];

type Result<T> = std::result::Result<T, SchemaError>;

impl<'a> Checker<'a> {
    fn new(schema: &'a Schema, signatures: &'a BTreeMap<String, Signature>) -> Self {
        Checker {
            p: Parser {
                toks: Vec::new(),
                i: 0,
            },
            schema,
            signatures,
            vars: Vec::new(),
            trigger: None,
            query: None,
            policy: None,
            columns: 0,
            result: None,
            action: None,
            host: None,
            redis: None,
            actions: &[],
            modern: false,
            absent: Vec::new(),
            alias: None,
            after: false,
            batch: None,
            rows: Vec::new(),
            writes: 0,
            loops: 0,
        }
    }
    fn word(&self, word: &str) -> bool {
        matches!(self.p.peek(), Some(Tok::Ident(name)) if name == word)
    }
    fn eat_word(&mut self, word: &str) -> bool {
        let hit = self.word(word);
        self.p.i += usize::from(hit);
        hit
    }
    fn expect_word(&mut self, word: &str) -> Result<()> {
        if self.eat_word(word) {
            Ok(())
        } else {
            at(self.p.pos(), format!("expected `{word}`"))
        }
    }
    fn eat_op(&mut self, op: &str) -> bool {
        let hit = self.p.peek() == Some(&Tok::Op(op_name(op)));
        self.p.i += usize::from(hit);
        hit
    }
    fn next_is(&self, offset: usize, tok: &Tok) -> bool {
        self.p.toks.get(self.p.i + offset).map(|t| &t.0) == Some(tok)
    }
    /// A name that is not a keyword of the language.
    fn name(&mut self) -> Result<String> {
        let pos = self.p.pos();
        let name = self.p.ident()?;
        if KEYWORDS.contains(&name.as_str()) {
            return at(pos, format!("`{name}` is a keyword"));
        }
        Ok(name)
    }
    fn model(&mut self) -> Result<&'a Model> {
        let pos = self.p.pos();
        let name = self.p.ident()?;
        let model = self
            .schema
            .model(&name)
            .ok_or(())
            .or_else(|()| at(pos, format!("unknown model `{name}`")))?;
        self.in_batch(model, pos)?;
        self.place(model, pos, false)?;
        Ok(model)
    }
    /// In an action, a model read or written joins the action's one postgresql database, and
    /// a redis model is reached only by `set` and `delete` (`write`).
    fn place(&mut self, model: &'a Model, pos: Pos, write: bool) -> Result<()> {
        let Some(source) = self.schema.datasource_of(model) else {
            return Ok(());
        };
        if self.action.is_none() {
            return Ok(());
        }
        let redis = source.provider == Provider::Redis;
        if redis && !write {
            return at(
                pos,
                format!(
                    "`{}` is in redis datasource `{}`; an action can only `set` it or `delete` it by its key",
                    model.name, source.name
                ),
            );
        }
        let (slot, rule) = match redis {
            true => (&mut self.redis, "an action writes one redis datasource"),
            false => (&mut self.host, "an action runs in one postgresql database"),
        };
        match *slot {
            Some(held) if held != source.name => at(
                pos,
                format!(
                    "`{}` is in datasource `{}` and this action already uses `{held}`; {rule}",
                    model.name, source.name
                ),
            ),
            _ => {
                *slot = Some(&source.name);
                Ok(())
            }
        }
    }
    /// The redis model named next, when the next word names one.
    fn redis_model(&self) -> Option<&'a Model> {
        let Some(Tok::Ident(name)) = self.p.peek() else {
            return None;
        };
        let model = self.schema.model(name)?;
        let source = self.schema.datasource_of(model)?;
        (source.provider == Provider::Redis).then_some(model)
    }
    /// A redis model an action writes holds only what the database can hand over as the
    /// text a client stores: one key, and columns of plain types.
    fn writable(&self, model: &Model, pos: Pos) -> Result<()> {
        if model.primary_key.len() != 1 {
            return at(
                pos,
                format!(
                    "`{}` has a key of several fields; an action cannot write it to redis yet",
                    model.name
                ),
            );
        }
        for (name, scalar) in model.scalars() {
            let plain = matches!(
                scalar.ty,
                Type::Bool
                    | Type::Int
                    | Type::Float
                    | Type::Text
                    | Type::Varchar(_)
                    | Type::Enum(_)
                    | Type::Timestamp
                    | Type::Uuid
            );
            let key = model.primary_key.iter().any(|k| k == name);
            if !plain || (key && matches!(scalar.ty, Type::Bool | Type::Float | Type::Timestamp)) {
                return at(
                    pos,
                    format!(
                        "`{}.{name}` is {}; an action cannot write it to redis yet",
                        model.name,
                        crate::print::type_name(&scalar.ty)
                    ),
                );
            }
        }
        Ok(())
    }
    fn field(&self, model: &Model, field: &str, pos: Pos) -> Result<Ty> {
        match model.scalar(field) {
            Some(scalar) => Ok(Ty::of(&scalar.ty)),
            None => at(pos, format!("`{}` has no field `{field}`", model.name)),
        }
    }
    fn declare(&mut self, name: &str, ty: Ty, pos: Pos, variable: bool) -> Result<()> {
        if self.vars.iter().any(|v| v.name == name) {
            return at(pos, format!("`{name}` is declared twice"));
        }
        self.vars.push(Var {
            name: name.into(),
            ty,
            pos,
            used: false,
            variable,
        });
        Ok(())
    }
    /// A text literal standing where an enum is expected must be one of its values.
    fn enum_value(&self, expected: &Ty, value: &Expr, pos: Pos) -> Result<()> {
        if let (Ty::Enum(name), Expr::Text(text)) = (expected, value) {
            let known = self
                .schema
                .enum_def(name)
                .is_some_and(|e| e.values.contains(text));
            if !known {
                return at(pos, format!("`{text}` is not a value of `{name}`"));
            }
        }
        Ok(())
    }
    fn fit(&self, expected: &Ty, found: &Ty, value: &Expr, pos: Pos, what: &str) -> Result<()> {
        if !expected.fits(found) {
            return at(
                pos,
                format!(
                    "{what} is {}, but the value is {}",
                    expected.name(),
                    found.name()
                ),
            );
        }
        self.enum_value(expected, value, pos)
    }

    // ---- types ----

    fn ty(&mut self) -> Result<Type> {
        let pos = self.p.pos();
        let name = self.p.ident()?;
        let mut numbers = Vec::new();
        if self.p.eat('(') {
            while !self.p.eat(')') {
                if !numbers.is_empty() {
                    self.p.expect(',')?;
                }
                match self.p.peek().cloned() {
                    Some(Tok::Num(n)) => {
                        self.p.i += 1;
                        numbers.push(
                            n.parse::<i64>()
                                .or_else(|_| at(pos, "expected a whole number"))?,
                        );
                    }
                    _ => return at(self.p.pos(), "expected a number"),
                }
            }
        }
        let ty = match (name.as_str(), numbers.as_slice()) {
            ("Bool", []) => Type::Bool,
            ("Int", []) => Type::Int,
            ("Float", []) => Type::Float,
            ("Text", []) => Type::Text,
            ("Uuid", []) => Type::Uuid,
            ("Timestamp", []) => Type::Timestamp,
            ("Date", []) => Type::Date,
            ("Time", []) => Type::Time,
            ("Interval", []) => Type::Interval,
            ("Json", []) => Type::Json,
            ("Bytes", []) => Type::Bytes,
            ("Decimal", [p, s]) if (1..=38).contains(p) && (0..=*p).contains(s) => Type::Decimal {
                precision: *p as u8,
                scale: *s as u8,
            },
            ("Varchar", [n]) if *n >= 1 => Type::Varchar(*n),
            (name, []) if self.schema.enum_def(name).is_some() => Type::Enum(name.into()),
            _ => return at(pos, format!("`{name}` is not a type a routine can use")),
        };
        Ok(ty)
    }

    // ---- expressions ----

    fn expr(&mut self) -> Result<(Expr, Ty)> {
        self.binary(1)
    }
    fn binary(&mut self, min: u8) -> Result<(Expr, Ty)> {
        let (mut left, mut left_ty) = self.unary()?;
        loop {
            let pos = self.p.pos();
            // `a -1` lexes as a name and the number -1: read it as a subtraction.
            if let Some(Tok::Num(n)) = self.p.peek().cloned()
                && let Some(rest) = n.strip_prefix('-')
                && min <= 4
            {
                self.p.toks[self.p.i].0 = Tok::Num(rest.into());
                let (right, right_ty) = self.binary(5)?;
                (left, left_ty) =
                    self.combine(BinaryOp::Sub, (left, left_ty), (right, right_ty), pos)?;
                continue;
            }
            let Some(Tok::Op(symbol)) = self.p.peek().cloned() else {
                break;
            };
            let Some(&(_, op, level)) = OPERATORS.iter().find(|(s, ..)| *s == symbol) else {
                break;
            };
            if level < min {
                break;
            }
            self.p.i += 1;
            // Comparisons do not chain: `a < b < c` is refused rather than misread.
            let right = self.binary(level + 1)?;
            (left, left_ty) = self.combine(op, (left, left_ty), right, pos)?;
            if level == 3
                && matches!(self.p.peek(), Some(Tok::Op(s)) if OPERATORS.iter().any(|(o, _, l)| o == s && *l == 3))
            {
                return at(self.p.pos(), "comparisons cannot be chained; use &&");
            }
        }
        Ok((left, left_ty))
    }
    fn combine(
        &self,
        op: BinaryOp,
        left: (Expr, Ty),
        right: (Expr, Ty),
        pos: Pos,
    ) -> Result<(Expr, Ty)> {
        use BinaryOp::*;
        let ((left, left_ty), (right, right_ty)) = (left, right);
        let mismatch = |expected: &str| {
            at(
                pos,
                format!(
                    "this operator needs {expected}, found {} and {}",
                    left_ty.name(),
                    right_ty.name()
                ),
            )
        };
        let ty = match op {
            Or | And => {
                if left_ty != Ty::Bool || right_ty != Ty::Bool {
                    return mismatch("Bool on both sides");
                }
                Ty::Bool
            }
            Eq | Ne | Lt | Le | Gt | Ge => {
                let ordered = matches!(op, Lt | Le | Gt | Ge);
                let orderable = |ty: &Ty| {
                    !matches!(ty, Ty::Bool | Ty::Row(_) | Ty::Null | Ty::Other(Type::Json))
                };
                if !left_ty.fits(&right_ty)
                    || (ordered && !(orderable(&left_ty) && orderable(&right_ty)))
                {
                    return mismatch("two values of one comparable type");
                }
                if matches!((&left_ty, &right_ty), (Ty::Row(_), other) | (other, Ty::Row(_)) if *other != Ty::Null)
                {
                    return mismatch("a row compared only with null");
                }
                self.enum_value(&left_ty, &right, pos)?;
                self.enum_value(&right_ty, &left, pos)?;
                Ty::Bool
            }
            Add | Sub | Mul | Div | Rem => match (&left_ty, &right_ty) {
                (Ty::Num(a), Ty::Num(b)) => Ty::Num(match (a, b) {
                    (Type::Float, _) | (_, Type::Float) => Type::Float,
                    (Type::Int, other) | (other, Type::Int) => other.clone(),
                    (a, _) => a.clone(),
                }),
                _ => return mismatch("numbers on both sides"),
            },
        };
        let expr = Expr::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        };
        Ok((expr, ty))
    }
    fn unary(&mut self) -> Result<(Expr, Ty)> {
        let pos = self.p.pos();
        if self.eat_op("!") {
            let (value, ty) = self.unary()?;
            if ty != Ty::Bool {
                return at(pos, format!("`!` needs Bool, found {}", ty.name()));
            }
            return Ok((Expr::Not(Box::new(value)), Ty::Bool));
        }
        if self.eat_op("-") {
            let (value, ty) = self.unary()?;
            if !matches!(ty, Ty::Num(_)) {
                return at(pos, format!("`-` needs a number, found {}", ty.name()));
            }
            // A negated literal is the negative literal, as the lexer reads `-1`.
            let value = match value {
                Expr::Int(n) => Expr::Int(-n),
                Expr::Float(n) => Expr::Float(-n),
                other => Expr::Neg(Box::new(other)),
            };
            return Ok((value, ty));
        }
        self.primary()
    }
    fn args(&mut self) -> Result<Vec<(Expr, Ty, Pos)>> {
        let mut args = Vec::new();
        while !self.p.eat(')') {
            if !args.is_empty() {
                self.p.expect(',')?;
            }
            let pos = self.p.pos();
            let (value, ty) = self.expr()?;
            args.push((value, ty, pos));
        }
        Ok(args)
    }
    fn primary(&mut self) -> Result<(Expr, Ty)> {
        let pos = self.p.pos();
        match self.p.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.p.i += 1;
                if n.contains(['.', 'e']) {
                    let value = n.parse().or_else(|_| at(pos, "number is out of range"))?;
                    Ok((Expr::Float(value), Ty::Num(Type::Float)))
                } else {
                    let value = n.parse().or_else(|_| at(pos, "number is out of range"))?;
                    Ok((Expr::Int(value), Ty::Num(Type::Int)))
                }
            }
            Some(Tok::Str(text)) => {
                self.p.i += 1;
                Ok((Expr::Text(text), Ty::Text))
            }
            Some(Tok::Sym('(')) => {
                self.p.i += 1;
                let inner = self.expr()?;
                self.p.expect(')')?;
                Ok(inner)
            }
            Some(Tok::Ident(name)) => {
                self.p.i += 1;
                self.named(name, pos)
            }
            _ => at(pos, "expected a value"),
        }
    }
    fn named(&mut self, name: String, pos: Pos) -> Result<(Expr, Ty)> {
        match name.as_str() {
            "null" => return Ok((Expr::Null, Ty::Null)),
            "true" | "false" => return Ok((Expr::Bool(name == "true"), Ty::Bool)),
            "new" | "old" => {
                let Some((model, _, events)) = self.trigger.clone() else {
                    return at(pos, format!("`{name}` exists only in a trigger"));
                };
                self.declared_row(&name, pos)?;
                let (absent, event) = match name.as_str() {
                    "new" => (events == [Event::Delete], "delete"),
                    _ => (events == [Event::Insert], "insert"),
                };
                if absent {
                    return at(
                        pos,
                        format!("there is no `{name}` row in a trigger that runs only on {event}"),
                    );
                }
                if !self.eat_op(".") {
                    return at(self.p.pos(), format!("write `{name}.field`"));
                }
                let (field_pos, field) = (self.p.pos(), self.p.ident()?);
                let ty = self.field(model, &field, field_pos)?;
                return Ok((Expr::Field { row: name, field }, ty));
            }
            "auth" if self.next_is(0, &Tok::Op(".")) => {
                self.p.i += 1;
                let (value_pos, value) = (self.p.pos(), self.p.ident()?);
                if self.schema.auth.is_empty() {
                    return at(pos, "declare `auth { name Type }` to read `auth.` values");
                }
                let Some(found) = self.schema.auth.iter().find(|a| a.name == value) else {
                    return at(value_pos, format!("`auth` has no value `{value}`"));
                };
                let ty = Ty::of(&found.ty);
                return Ok((
                    Expr::Field {
                        row: name,
                        field: value,
                    },
                    ty,
                ));
            }
            _ => {}
        }
        if self.p.eat('(') {
            return self.call(name, pos);
        }
        if self.eat_op(".") {
            let (field_pos, field) = (self.p.pos(), self.p.ident()?);
            // A lambda's row, which hides a variable of the same name.
            if let Some(model) = (self.alias.as_ref()).and_then(|(a, m)| (*a == name).then_some(*m))
            {
                self.columns += 1;
                let ty = self.field(model, &field, field_pos)?;
                let model = model.name.clone();
                return Ok((Expr::Column { model, field }, ty));
            }
            // `Model.field` inside a query over that model, else a row variable's field.
            if let Some(model) = self.query.filter(|m| m.name == name) {
                self.columns += 1;
                let ty = self.field(model, &field, field_pos)?;
                return Ok((Expr::Column { model: name, field }, ty));
            }
            // The protected row, from inside a query over another model.
            if let Some(model) = self.policy.filter(|m| m.name == name) {
                let ty = self.field(model, &field, field_pos)?;
                return Ok((Expr::Column { model: name, field }, ty));
            }
            let Some(var) = self.vars.iter_mut().find(|v| v.name == name) else {
                return at(pos, format!("unknown row or model `{name}`"));
            };
            var.used = true;
            let Ty::Row(model) = var.ty.clone() else {
                return at(pos, format!("`{name}` is not a row"));
            };
            let model = self
                .schema
                .model(&model)
                .expect("a row variable names a model");
            let ty = self.field(model, &field, field_pos)?;
            return Ok((Expr::Field { row: name, field }, ty));
        }
        // A variable wins over a field of the same name; `Model.field` reaches the field.
        if let Some(var) = self.vars.iter_mut().find(|v| v.name == name) {
            var.used = true;
            if matches!(var.ty, Ty::Rows(_)) {
                return at(
                    pos,
                    format!(
                        "`{name}` holds rows: pass it to `each` or `batch`, or return it from an action"
                    ),
                );
            }
            return Ok((Expr::Var(name), var.ty.clone()));
        }
        if let Some(model) = self.query
            && model.scalar(&name).is_some()
        {
            self.columns += 1;
            let ty = self.field(model, &name, pos)?;
            return Ok((
                Expr::Column {
                    model: model.name.clone(),
                    field: name,
                },
                ty,
            ));
        }
        if let Some(model) = self.policy
            && model.scalar(&name).is_some()
        {
            let ty = self.field(model, &name, pos)?;
            let model = model.name.clone();
            return Ok((Expr::Column { model, field: name }, ty));
        }
        at(pos, format!("unknown name `{name}`"))
    }
    /// After `name(`: a query, a built-in or a declared function.
    fn call(&mut self, name: String, pos: Pos) -> Result<(Expr, Ty)> {
        if let Some(&(_, kind)) = QUERIES.iter().find(|(n, _)| *n == name) {
            // `sum(Model, …)` is the function form; `sum(Model.field where …)` the older one.
            let form = matches!(self.p.peek(), Some(Tok::Ident(n)) if self.schema.model(n).is_some())
                && self.next_is(1, &Tok::Sym(','));
            if form {
                return self.query_form(kind);
            }
            return self.query(kind, pos);
        }
        let args = self.args()?;
        let count = |n: usize| match args.len() == n {
            true => Ok(()),
            false => at(
                pos,
                format!("`{name}` takes {n} argument(s), found {}", args.len()),
            ),
        };
        let need =
            |index: usize, expected: fn(&Ty) -> bool, what: &str| match expected(&args[index].1) {
                true => Ok(()),
                false => at(
                    args[index].2,
                    format!("`{name}` needs {what}, found {}", args[index].1.name()),
                ),
            };
        let number = |ty: &Ty| matches!(ty, Ty::Num(_) | Ty::Null);
        let text = |ty: &Ty| matches!(ty, Ty::Text | Ty::Null);
        let int = |ty: &Ty| matches!(ty, Ty::Num(Type::Int) | Ty::Null);
        let bytes = |ty: &Ty| matches!(ty, Ty::Other(Type::Bytes) | Ty::Null);
        let (ty, builtin) = match name.as_str() {
            "now" => {
                count(0)?;
                (Ty::Other(Type::Timestamp), true)
            }
            "coalesce" => {
                if args.len() < 2 {
                    return at(pos, "`coalesce` takes two or more arguments");
                }
                let first = args
                    .iter()
                    .map(|a| &a.1)
                    .find(|ty| **ty != Ty::Null)
                    .cloned();
                let ty = first.unwrap_or(Ty::Null);
                for (value, found, arg_pos) in &args {
                    self.fit(&ty, found, value, *arg_pos, "the first value")?;
                }
                (ty, true)
            }
            "length" => {
                count(1)?;
                need(0, text, "Text")?;
                (Ty::Num(Type::Int), true)
            }
            "lower" | "upper" => {
                count(1)?;
                need(0, text, "Text")?;
                (Ty::Text, true)
            }
            "abs" | "round" => {
                count(1)?;
                need(0, number, "a number")?;
                (args[0].1.clone(), true)
            }
            "concat" => {
                if args.is_empty() {
                    return at(pos, "`concat` takes one or more arguments");
                }
                for index in 0..args.len() {
                    need(index, text, "Text")?;
                }
                (Ty::Text, true)
            }
            // Text and bytes, for building identifiers and codes.
            "substring" | "padStart" => {
                count(3)?;
                need(0, text, "Text")?;
                need(1, int, "Int")?;
                match name.as_str() {
                    "substring" => need(2, int, "Int")?,
                    _ => need(2, text, "Text")?,
                }
                (Ty::Text, true)
            }
            "toHex" => {
                count(1)?;
                need(0, int, "Int")?;
                (Ty::Text, true)
            }
            "hex" => {
                count(1)?;
                need(0, bytes, "Bytes")?;
                (Ty::Text, true)
            }
            "byteAt" => {
                count(2)?;
                need(0, bytes, "Bytes")?;
                need(1, int, "Int")?;
                (Ty::Num(Type::Int), true)
            }
            "randomBytes" => {
                count(1)?;
                need(0, int, "Int")?;
                (Ty::Other(Type::Bytes), true)
            }
            "epochSeconds" => {
                count(0)?;
                (Ty::Num(Type::Int), true)
            }
            _ => {
                let Some(signature) = self.signatures.get(&name) else {
                    if self.actions.contains(&name) {
                        return at(pos, format!("`{name}` is an action; a client calls it"));
                    }
                    return at(pos, format!("unknown function `{name}`"));
                };
                let Some(returns) = &signature.returns else {
                    return at(pos, format!("`{name}` is a procedure and has no value"));
                };
                self.arguments(&name, signature, &args, pos)?;
                // A function may write, so rows read before it are not the rows after it.
                self.writes += 1;
                (Ty::of(returns), false)
            }
        };
        let args = args.into_iter().map(|a| a.0).collect();
        Ok((
            Expr::Call {
                name,
                args,
                builtin,
            },
            ty,
        ))
    }
    fn arguments(
        &self,
        name: &str,
        signature: &Signature,
        args: &[(Expr, Ty, Pos)],
        pos: Pos,
    ) -> Result<()> {
        if args.len() != signature.params.len() {
            return at(
                pos,
                format!(
                    "`{name}` takes {} argument(s), found {}",
                    signature.params.len(),
                    args.len()
                ),
            );
        }
        for ((value, found, arg_pos), param) in args.iter().zip(&signature.params) {
            self.fit(&Ty::of(param), found, value, *arg_pos, "the parameter")?;
        }
        Ok(())
    }
    /// `where cond` over `model`: a Bool that uses at least one of the model's fields, so a
    /// condition that only compares variables cannot silently match every row.
    fn filter(&mut self, model: &'a Model) -> Result<Expr> {
        let pos = self.p.pos();
        let (outer, before) = (self.query.replace(model), self.columns);
        let (cond, ty) = self.expr()?;
        let used = self.columns > before;
        (self.query, self.columns) = (outer, before);
        if ty != Ty::Bool {
            return at(pos, format!("a condition is Bool, found {}", ty.name()));
        }
        if !used {
            return at(
                pos,
                format!(
                    "the condition uses no field of `{0}`; write `{0}.field` for a field that shares a variable's name",
                    model.name
                ),
            );
        }
        Ok(cond)
    }
    fn query(&mut self, kind: QueryKind, pos: Pos) -> Result<(Expr, Ty)> {
        let counted = matches!(kind, QueryKind::Count | QueryKind::Exists);
        let (model, value, ty) = if counted {
            let ty = match kind {
                QueryKind::Count => Ty::Num(Type::Int),
                _ => Ty::Bool,
            };
            (self.model()?, None, ty)
        } else {
            // The model an aggregate runs over is the first `Model.` in its value.
            let mut found = None;
            let (mut at_token, mut depth) = (self.p.i, 0usize);
            while let Some((tok, _)) = self.p.toks.get(at_token) {
                match tok {
                    Tok::Sym('(') => depth += 1,
                    Tok::Sym(')') if depth == 0 => break,
                    Tok::Sym(')') => depth -= 1,
                    Tok::Ident(name)
                        if self.p.toks.get(at_token + 1).map(|t| &t.0) == Some(&Tok::Op(".")) =>
                    {
                        if let Some(model) = self.schema.model(name) {
                            found = Some(model);
                            break;
                        }
                    }
                    _ => {}
                }
                at_token += 1;
            }
            let Some(model) = found else {
                return at(
                    pos,
                    "name the model in the value, as in `sum(Item.qty where …)`",
                );
            };
            let (outer, before) = (self.query.replace(model), self.columns);
            let value_pos = self.p.pos();
            let (value, ty) = self.expr()?;
            let used = self.columns > before;
            (self.query, self.columns) = (outer, before);
            if !used {
                return at(
                    value_pos,
                    format!("the value uses no field of `{}`", model.name),
                );
            }
            let ty = Self::aggregate(kind, ty, value_pos)?;
            (model, Some(Box::new(value)), ty)
        };
        let filter = match self.eat_word("where") {
            true => Some(Box::new(self.filter(model)?)),
            false => None,
        };
        self.p.expect(')')?;
        let query = Expr::Query {
            kind,
            model: model.name.clone(),
            value,
            filter,
        };
        Ok((query, ty))
    }

    /// What an aggregate over values of type `ty` gives.
    fn aggregate(kind: QueryKind, ty: Ty, value_pos: Pos) -> Result<Ty> {
        Ok(match (kind, ty) {
            (QueryKind::Avg, Ty::Num(Type::Int)) => Ty::Num(Type::Float),
            (QueryKind::Sum | QueryKind::Avg, Ty::Num(ty)) => Ty::Num(ty),
            (QueryKind::Min | QueryKind::Max, ty)
                if !matches!(ty, Ty::Bool | Ty::Row(_) | Ty::Null) =>
            {
                ty
            }
            (_, ty) => {
                return at(
                    value_pos,
                    format!("this aggregate cannot be taken over {}", ty.name()),
                );
            }
        })
    }

    // ---- function forms ----

    /// Whether a lambda with one parameter starts here: `(name) =>`.
    fn starts_lambda(&self) -> bool {
        self.p.peek() == Some(&Tok::Sym('('))
            && matches!(self.p.toks.get(self.p.i + 1), Some((Tok::Ident(_), _)))
            && self.next_is(2, &Tok::Sym(')'))
            && self.next_is(3, &Tok::Op("=>"))
    }
    /// `(name) =>`: the parameter and where it is.
    fn lambda(&mut self) -> Result<(String, Pos)> {
        if !self.starts_lambda() {
            return at(self.p.pos(), "expected a function, as in `(row) => …`");
        }
        self.p.i += 1;
        let (pos, name) = (self.p.pos(), self.name()?);
        self.p.i += 2;
        Ok((name, pos))
    }
    /// Which rows of `model` a function form means: `{ field: value }`, equal on every field
    /// named, or `(row) => condition`.
    fn predicate(&mut self, model: &'a Model) -> Result<Expr> {
        let pos = self.p.pos();
        if self.starts_lambda() {
            let (name, _) = self.lambda()?;
            let outer = (
                self.alias.replace((name, model)),
                self.query.take(),
                self.columns,
            );
            let found = self.expr();
            let used = self.columns > outer.2;
            (self.alias, self.query, self.columns) = outer;
            let (cond, ty) = found?;
            if ty != Ty::Bool {
                return at(pos, format!("a condition is Bool, found {}", ty.name()));
            }
            if !used {
                return at(
                    pos,
                    format!("the condition uses no field of the `{}` row", model.name),
                );
            }
            return Ok(cond);
        }
        if self.p.peek() != Some(&Tok::Sym('{')) {
            return at(
                pos,
                "expected the rows meant: `{ field: value }` or `(row) => condition`",
            );
        }
        let outer = self.alias.take();
        let values = self.values(model, false);
        self.alias = outer;
        let column = |field: String| Expr::Column {
            model: model.name.clone(),
            field,
        };
        let equal = |(field, value): (String, Expr)| Expr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(column(field)),
            right: Box::new(value),
        };
        let all = values?
            .into_iter()
            .map(equal)
            .reduce(|left, right| Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(left),
                right: Box::new(right),
            });
        all.ok_or(()).or_else(|()| {
            at(
                pos,
                "`{}` names no field and would mean every row; leave the argument out for that",
            )
        })
    }
    /// The values an `update` sets: `{ field: value }`, or `(row) => { field: value }` when
    /// a value is computed from the row.
    fn changes(&mut self, model: &'a Model) -> Result<Vec<(String, Expr)>> {
        let alias = match self.starts_lambda() {
            true => Some((self.lambda()?.0, model)),
            false => None,
        };
        let outer = std::mem::replace(&mut self.alias, alias);
        let values = self.values(model, false);
        self.alias = outer;
        values
    }
    /// After `findMany(`: the model and which of its rows.
    fn find_many(&mut self) -> Result<(&'a Model, Option<Expr>)> {
        let model = self.model()?;
        let filter = match self.p.eat(',') {
            true => Some(self.predicate(model)?),
            false => None,
        };
        self.p.expect(')')?;
        Ok((model, filter))
    }
    /// Rows to loop over or return: `findMany(…)`, or a variable that holds one.
    fn many(&mut self) -> Result<(&'a Model, Option<Expr>)> {
        let (pos, name) = (self.p.pos(), self.p.ident()?);
        if name == "findMany" && self.p.eat('(') {
            return self.find_many();
        }
        let Some(rows) = self.rows.iter().find(|r| r.name == name) else {
            return at(
                pos,
                "expected rows: `findMany(Model, …)` or a variable that holds one",
            );
        };
        if (rows.writes, rows.loops) != (self.writes, self.loops) {
            return at(
                pos,
                format!(
                    "the rows of `{name}` are read here, not where it is declared, and a write or a loop lies between the two; write `findMany(…)` here"
                ),
            );
        }
        let model = (self.schema.model(&rows.model)).expect("rows name a model");
        let filter = rows.filter.clone();
        if let Some(var) = self.vars.iter_mut().find(|v| v.name == name) {
            var.used = true;
        }
        self.in_batch(model, pos)?;
        Ok((model, filter))
    }
    /// Inside `batch`, every model belongs to the datasource the batch names.
    fn in_batch(&self, model: &Model, pos: Pos) -> Result<()> {
        let (Some(batch), Some(source)) = (self.batch, self.schema.datasource_of(model)) else {
            return Ok(());
        };
        if source.name == batch.name {
            return Ok(());
        }
        at(
            pos,
            format!(
                "`{}` is on datasource `{}` ({}); this is `batch {}` ({}). Every model in a `batch` must belong to the datasource it names",
                model.name, source.name, source.provider, batch.name, batch.provider
            ),
        )
    }
    /// A trigger declared with `fn` reaches `new` and `old` as its parameters.
    fn declared_row(&self, name: &str, pos: Pos) -> Result<()> {
        match (self.absent.iter().find(|a| **a == name), &self.trigger) {
            (Some(_), Some((model, ..))) => at(
                pos,
                format!(
                    "this trigger does not take `{name}`; declare it: `{name}: {}?`",
                    model.name
                ),
            ),
            _ => Ok(()),
        }
    }
    /// `sum(Model, where, (row) => value)` and the like, after the `(`; `count` and `exists`
    /// take no value, and `where` may be left out of any of them.
    fn query_form(&mut self, kind: QueryKind) -> Result<(Expr, Ty)> {
        let model = self.model()?;
        let counted = matches!(kind, QueryKind::Count | QueryKind::Exists);
        // Of two arguments after the model, the first says which rows.
        let mut depth = 0usize;
        let mut more = false;
        for (tok, _) in self.p.toks.iter().skip(self.p.i + 1) {
            match tok {
                Tok::Sym('(' | '[' | '{') => depth += 1,
                Tok::Sym(',') if depth == 0 => more = true,
                Tok::Sym(')' | ']' | '}') if depth == 0 => break,
                Tok::Sym(')' | ']' | '}') => depth -= 1,
                _ => {}
            }
        }
        self.p.expect(',')?;
        let filter = match counted || more {
            true => Some(Box::new(self.predicate(model)?)),
            false => None,
        };
        let (value, ty) = if counted {
            let ty = match kind {
                QueryKind::Count => Ty::Num(Type::Int),
                _ => Ty::Bool,
            };
            (None, ty)
        } else {
            if filter.is_some() {
                self.p.expect(',')?;
            }
            let value_pos = self.p.pos();
            let (name, _) = self.lambda()?;
            let outer = (
                self.alias.replace((name, model)),
                self.query.take(),
                self.columns,
            );
            let found = self.expr();
            let used = self.columns > outer.2;
            (self.alias, self.query, self.columns) = outer;
            let (value, ty) = found?;
            if !used {
                return at(
                    value_pos,
                    format!("the value uses no field of the `{}` row", model.name),
                );
            }
            (Some(Box::new(value)), Self::aggregate(kind, ty, value_pos)?)
        };
        self.p.expect(')')?;
        let query = Expr::Query {
            kind,
            model: model.name.clone(),
            value,
            filter,
        };
        Ok((query, ty))
    }

    // ---- statements ----

    fn block(&mut self) -> Result<Vec<Stmt>> {
        self.p.expect('{')?;
        let mut body = Vec::new();
        while !self.p.eat('}') {
            // `let rows = findMany(…)` is no statement of its own: the rows are read where
            // `each`, `batch` or `return` uses them.
            if self.word("let")
                && self.next_is(2, &Tok::Op("="))
                && self.next_is(3, &Tok::Ident("findMany".into()))
                && self.next_is(4, &Tok::Sym('('))
            {
                self.p.i += 1;
                let (pos, name) = (self.p.pos(), self.name()?);
                self.p.i += 3;
                let (model, filter) = self.find_many()?;
                self.declare(&name, Ty::Rows(model.name.clone()), pos, true)?;
                self.rows.push(Rows {
                    name,
                    model: model.name.clone(),
                    filter,
                    writes: self.writes,
                    loops: self.loops,
                });
            } else {
                body.push(self.statement()?);
            }
            self.eat_op(";");
        }
        Ok(body)
    }
    /// The body of a loop: rows read outside it are not passed in.
    fn loop_body(&mut self) -> Result<Vec<Stmt>> {
        self.loops += 1;
        let body = self.block();
        self.loops -= 1;
        body
    }
    fn condition(&mut self) -> Result<Expr> {
        self.p.expect('(')?;
        let pos = self.p.pos();
        let (cond, ty) = self.expr()?;
        self.p.expect(')')?;
        if ty != Ty::Bool {
            return at(pos, format!("a condition is Bool, found {}", ty.name()));
        }
        Ok(cond)
    }
    /// `{ field: value, … }` for a model. `own` lets values use the model's fields.
    fn values(&mut self, model: &'a Model, own: bool) -> Result<Vec<(String, Expr)>> {
        self.p.expect('{')?;
        let mut values: Vec<(String, Expr)> = Vec::new();
        while !self.p.eat('}') {
            if !values.is_empty() {
                self.p.expect(',')?;
                if self.p.eat('}') {
                    break;
                }
            }
            let (pos, field) = (self.p.pos(), self.p.ident()?);
            let expected = self.field(model, &field, pos)?;
            if values.iter().any(|(name, _)| *name == field) {
                return at(pos, format!("`{field}` is set twice"));
            }
            self.p.expect(':')?;
            let value_pos = self.p.pos();
            let outer = if own {
                self.query.replace(model)
            } else {
                self.query.take()
            };
            let (value, found) = self.expr()?;
            self.query = outer;
            self.fit(&expected, &found, &value, value_pos, &format!("`{field}`"))?;
            values.push((field, value));
        }
        Ok(values)
    }
    fn statement(&mut self) -> Result<Stmt> {
        let stmt = self.one_statement()?;
        let writes = matches!(
            stmt,
            Stmt::Assign { .. }
                | Stmt::SetNew { .. }
                | Stmt::Insert { .. }
                | Stmt::Update { .. }
                | Stmt::Delete { .. }
                | Stmt::Call { .. }
        );
        self.writes += usize::from(writes);
        Ok(stmt)
    }
    /// A function form that is a statement, after its name: `update(…)`, `each(…)`, ….
    fn form(&mut self, word: &str, pos: Pos) -> Result<Stmt> {
        self.p.expect('(')?;
        let stmt = match word {
            "raise" => match self.p.peek().cloned() {
                Some(Tok::Str(text)) => {
                    self.p.i += 1;
                    Stmt::Raise(text)
                }
                _ => return at(self.p.pos(), "expected the message as a quoted string"),
            },
            "insert" => {
                let model = self.model()?;
                self.p.expect(',')?;
                let values = self.changes(model)?;
                self.insert(model, values, pos)?
            }
            "update" => {
                let model = self.model()?;
                self.p.expect(',')?;
                let filter = self.predicate(model)?;
                self.p.expect(',')?;
                let values = self.changes(model)?;
                if values.is_empty() {
                    return at(pos, "nothing to set");
                }
                Stmt::Update {
                    model: model.name.clone(),
                    values,
                    filter,
                }
            }
            "set" => {
                self.committed(pos, "set")?;
                let (model, model_pos) = self.redis_target(pos)?;
                self.p.expect(',')?;
                let values = self.changes(model)?;
                self.set(model, values, model_pos)?
            }
            "delete" if self.action.is_some() && self.redis_model().is_some() => {
                self.committed(pos, "delete")?;
                let (model, model_pos) = self.redis_target(pos)?;
                self.p.expect(',')?;
                let key = model.primary_key[0].clone();
                let value_pos = self.p.pos();
                let mut values = match self.p.peek() {
                    Some(Tok::Sym('{')) => self.changes(model)?,
                    _ => Vec::new(),
                };
                let value = match values.pop() {
                    Some((field, value)) if field == key && values.is_empty() => value,
                    _ => {
                        return at(
                            value_pos,
                            format!(
                                "a redis row is deleted by its key: `delete({}, {{ {key}: value }})`",
                                model.name
                            ),
                        );
                    }
                };
                self.redis_delete(model, key, value, model_pos)
            }
            "delete" => {
                let model = self.model()?;
                self.p.expect(',')?;
                let filter = self.predicate(model)?;
                Stmt::Delete {
                    model: model.name.clone(),
                    filter,
                }
            }
            "each" => {
                let (model, filter) = self.many()?;
                self.p.expect(',')?;
                let (row, row_pos) = self.lambda()?;
                self.declare(&row, Ty::Row(model.name.clone()), row_pos, false)?;
                let body = self.loop_body()?;
                Stmt::For {
                    row,
                    model: model.name.clone(),
                    filter,
                    body,
                    chunk: None,
                }
            }
            // `chunk(500, rows, (row) => { … })`: `each`, at most that many rows a call.
            "chunk" => {
                let rows_pos = self.p.pos();
                let rows = match self.p.peek() {
                    Some(Tok::Num(n)) => n.parse::<u64>().ok().filter(|n| *n > 0),
                    _ => None,
                };
                let Some(rows) = rows else {
                    return at(
                        rows_pos,
                        "`chunk` takes how many rows a call handles first: `chunk(500, rows, (row) => { … })`, a whole number, 1 or more",
                    );
                };
                self.p.i += 1;
                self.p.expect(',')?;
                let (model, filter) = self.many()?;
                self.p.expect(',')?;
                let (row, row_pos) = self.lambda()?;
                self.declare(&row, Ty::Row(model.name.clone()), row_pos, false)?;
                let body = self.loop_body()?;
                Stmt::For {
                    row,
                    model: model.name.clone(),
                    filter,
                    body,
                    chunk: Some(rows),
                }
            }
            "batch" => {
                if self.batch.is_some() {
                    return at(pos, "a `batch` inside a `batch` is refused");
                }
                let sources: Vec<String> = (self.schema.datasources.iter())
                    .map(|d| format!("`{}` ({})", d.name, d.provider))
                    .collect();
                let sources = match sources.is_empty() {
                    true => "this schema declares no datasource".to_string(),
                    false => format!("this schema has {}", sources.join(" and ")),
                };
                let source_pos = self.p.pos();
                let first = match self.p.peek() {
                    Some(Tok::Ident(name)) => name.clone(),
                    _ => String::new(),
                };
                let found = self.schema.datasources.iter().find(|d| d.name == first);
                let Some(source) = found else {
                    // Rows, a function or nothing where the datasource goes: none was named.
                    let rows = first.is_empty()
                        || first == "findMany"
                        || self.rows.iter().any(|r| r.name == first);
                    return match rows {
                        true => at(
                            pos,
                            format!(
                                "`batch` needs a datasource: write `batch(NAME, rows, (row) => {{ … }})`; {sources}"
                            ),
                        ),
                        false => at(
                            source_pos,
                            format!("`{first}` is not a datasource; {sources}"),
                        ),
                    };
                };
                if source.provider == Provider::Redis {
                    return at(
                        source_pos,
                        format!(
                            "`batch` over redis datasource `{first}` is not supported yet: a redis loop is one function call already"
                        ),
                    );
                }
                self.p.i += 1;
                self.p.expect(',')?;
                self.batch = Some(source);
                let (model, filter) = self.many()?;
                self.p.expect(',')?;
                let (row, row_pos) = self.lambda()?;
                self.declare(&row, Ty::Row(model.name.clone()), row_pos, false)?;
                let body = self.loop_body()?;
                self.batch = None;
                // Set-based statements give what the row loop gives only when no run reads
                // or rewrites what another wrote; the schema's keys have to show it.
                crate::batch::plan(self.schema, &row, &model.name, filter.as_ref(), &body)
                    .or_else(|reason| {
                        at(
                            pos,
                            format!(
                                "this `batch` cannot run as set-based statements: {reason}; use `each` to run it row by row"
                            ),
                        )
                    })?;
                Stmt::Batch {
                    source: first,
                    row,
                    model: model.name.clone(),
                    filter,
                    body,
                }
            }
            "afterCommit" => {
                if self.action.is_none() {
                    return at(pos, "`afterCommit` exists only in an action");
                }
                if self.after {
                    return at(pos, "`afterCommit` inside `afterCommit`: one is enough");
                }
                if let Some(batch) = self.batch {
                    return at(
                        pos,
                        format!(
                            "`afterCommit` writes redis and this is `batch {}` ({}). Every model in a `batch` must belong to the datasource it names; move the redis write out of it",
                            batch.name, batch.provider
                        ),
                    );
                }
                if !(self.p.eat('(') && self.p.eat(')') && self.eat_op("=>")) {
                    return at(
                        self.p.pos(),
                        "expected a function that takes nothing: `afterCommit(() => …)`",
                    );
                }
                self.after = true;
                let body = match self.p.peek() {
                    Some(Tok::Sym('{')) => self.block(),
                    _ => self.statement().map(|stmt| vec![stmt]),
                };
                self.after = false;
                let body = body?;
                let queued = |stmt: &Stmt| match stmt {
                    Stmt::Set { .. } => true,
                    Stmt::Delete { model, .. } => (self.schema.model(model))
                        .and_then(|m| self.schema.datasource_of(m))
                        .is_some_and(|d| d.provider == Provider::Redis),
                    _ => false,
                };
                if body.is_empty() || !body.iter().all(queued) {
                    return at(
                        pos,
                        "`afterCommit` holds only `set` and `delete` of redis models: nothing else can be made after the commit",
                    );
                }
                Stmt::AfterCommit(body)
            }
            _ => unreachable!("`form` is called for a statement form"),
        };
        self.p.expect(')')?;
        Ok(stmt)
    }
    /// A redis write is made after the commit, and a routine declared with `fn` says so.
    fn committed(&self, pos: Pos, word: &str) -> Result<()> {
        if self.after || self.action.is_none() {
            return Ok(());
        }
        at(
            pos,
            format!(
                "a redis write is made after the action's database commits, not in its transaction: write `afterCommit(() => {word}(…))`"
            ),
        )
    }
    /// The redis model a `set` or `delete` names next, taken.
    fn redis_target(&mut self, pos: Pos) -> Result<(&'a Model, Pos)> {
        if self.action.is_none() {
            return at(pos, "`set` exists only in an action");
        }
        let model_pos = self.p.pos();
        let Some(model) = self.redis_model() else {
            let model = self.model()?;
            return at(
                model_pos,
                format!(
                    "`set` writes a redis model; use `insert` or `update` for `{}`",
                    model.name
                ),
            );
        };
        self.p.i += 1;
        self.in_batch(model, model_pos)?;
        self.place(model, model_pos, true)?;
        self.writable(model, model_pos)?;
        Ok((model, model_pos))
    }
    fn insert(&self, model: &Model, values: Vec<(String, Expr)>, pos: Pos) -> Result<Stmt> {
        for (field, scalar) in model.scalars() {
            let given = values.iter().any(|(name, _)| name == field);
            if !given && !scalar.nullable && scalar.default.is_none() {
                return at(
                    pos,
                    format!("`{}.{field}` is required and has no default", model.name),
                );
            }
        }
        Ok(Stmt::Insert {
            model: model.name.clone(),
            values,
        })
    }
    fn set(&self, model: &Model, values: Vec<(String, Expr)>, pos: Pos) -> Result<Stmt> {
        for (field, scalar) in model.scalars() {
            let given = values.iter().any(|(name, _)| name == field);
            if !given && !scalar.nullable {
                return at(
                    pos,
                    format!(
                        "`{}.{field}` is required: `set` writes every column",
                        model.name
                    ),
                );
            }
        }
        Ok(Stmt::Set {
            model: model.name.clone(),
            values,
        })
    }
    fn redis_delete(&self, model: &Model, key: String, value: Expr, _pos: Pos) -> Stmt {
        Stmt::Delete {
            model: model.name.clone(),
            filter: Expr::Binary {
                op: BinaryOp::Eq,
                left: Box::new(Expr::Column {
                    model: model.name.clone(),
                    field: key,
                }),
                right: Box::new(value),
            },
        }
    }
    fn one_statement(&mut self) -> Result<Stmt> {
        let pos = self.p.pos();
        let word = self.p.ident()?;
        let form = FORMS[..9].contains(&word.as_str()) && self.p.peek() == Some(&Tok::Sym('('));
        if form {
            return self.form(&word, pos);
        }
        match word.as_str() {
            "let" => {
                let (name_pos, name) = (self.p.pos(), self.name()?);
                let declared = match self.p.eat(':') {
                    true => Some(self.ty()?),
                    false => None,
                };
                if !self.eat_op("=") {
                    return at(self.p.pos(), "expected `=`");
                }
                let find = self.word("findOne");
                if (find || self.word("one")) && self.next_is(1, &Tok::Sym('(')) {
                    if declared.is_some() {
                        return at(name_pos, "a row variable takes no type");
                    }
                    self.p.i += 2;
                    let model = self.model()?;
                    let filter = match find {
                        true if self.p.eat(',') => Some(self.predicate(model)?),
                        false if self.eat_word("where") => Some(self.filter(model)?),
                        _ => None,
                    };
                    self.p.expect(')')?;
                    self.declare(&name, Ty::Row(model.name.clone()), name_pos, true)?;
                    return Ok(Stmt::LetRow {
                        name,
                        model: model.name.clone(),
                        filter,
                    });
                }
                let value_pos = self.p.pos();
                let (value, found) = self.expr()?;
                let ty = match declared {
                    Some(ty) => {
                        self.fit(
                            &Ty::of(&ty),
                            &found,
                            &value,
                            value_pos,
                            &format!("`{name}`"),
                        )?;
                        ty
                    }
                    None => found.declared().ok_or(()).or_else(|()| {
                        at(
                            value_pos,
                            format!("`{name}` needs a type: write `let {name}: Type = …`"),
                        )
                    })?,
                };
                self.declare(&name, Ty::of(&ty), name_pos, true)?;
                Ok(Stmt::Let { name, ty, value })
            }
            "if" => {
                let cond = self.condition()?;
                let then = self.block()?;
                let otherwise = if self.eat_word("else") {
                    if self.word("if") {
                        vec![self.statement()?]
                    } else {
                        self.block()?
                    }
                } else {
                    Vec::new()
                };
                Ok(Stmt::If {
                    cond,
                    then,
                    otherwise,
                })
            }
            "for" => {
                self.p.expect('(')?;
                let (row_pos, row) = (self.p.pos(), self.name()?);
                self.expect_word("in")?;
                // `in Model …` loops over rows; anything else is a range of Ints.
                let names_model = matches!(self.p.peek(), Some(Tok::Ident(name)) if self.schema.model(name).is_some());
                if !names_model {
                    let bound = |c: &mut Self| -> Result<Expr> {
                        let pos = c.p.pos();
                        let (value, ty) = c.expr()?;
                        match ty {
                            Ty::Num(Type::Int) => Ok(value),
                            other => {
                                at(pos, format!("a range bound is Int, found {}", other.name()))
                            }
                        }
                    };
                    let from = bound(self)?;
                    if !self.eat_op("..") {
                        return at(self.p.pos(), "expected a model or a range such as `0..10`");
                    }
                    let to = bound(self)?;
                    self.p.expect(')')?;
                    self.declare(&row, Ty::Num(Type::Int), row_pos, false)?;
                    let body = self.loop_body()?;
                    return Ok(Stmt::Range {
                        var: row,
                        from,
                        to,
                        body,
                    });
                }
                let model = self.model()?;
                let filter = match self.eat_word("where") {
                    true => Some(self.filter(model)?),
                    false => None,
                };
                // `chunk n`: at most n rows a call. Which datasource takes it is checked with
                // the routine, once its models are placed.
                let chunk = match self.eat_word("chunk") {
                    true => {
                        let pos = self.p.pos();
                        let rows = match self.p.peek() {
                            Some(Tok::Num(n)) => n.parse::<u64>().ok().filter(|n| *n > 0),
                            _ => None,
                        };
                        let Some(rows) = rows else {
                            return at(
                                pos,
                                "`chunk` takes how many rows a call handles: a whole number, 1 or more",
                            );
                        };
                        self.p.i += 1;
                        Some(rows)
                    }
                    false => None,
                };
                self.p.expect(')')?;
                self.declare(&row, Ty::Row(model.name.clone()), row_pos, false)?;
                let body = self.loop_body()?;
                Ok(Stmt::For {
                    row,
                    model: model.name.clone(),
                    filter,
                    body,
                    chunk,
                })
            }
            "return" => {
                let bare = matches!(self.p.peek(), Some(Tok::Sym('}')) | Some(Tok::Op(";")));
                match self.action.clone().flatten() {
                    Some(Returns::Row(model)) => {
                        let (name_pos, name) = (self.p.pos(), self.p.ident()?);
                        let var = self.vars.iter_mut().find(|v| v.name == name);
                        return match var {
                            Some(var) if var.ty == Ty::Row(model.clone()) => {
                                var.used = true;
                                Ok(Stmt::Return(Some(Expr::Var(name))))
                            }
                            _ => at(
                                name_pos,
                                format!(
                                    "this action returns a {model} row: return a variable from `let row = one({model} where …)`"
                                ),
                            ),
                        };
                    }
                    Some(Returns::Rows(wanted)) => {
                        if !(self.word("all") && self.next_is(1, &Tok::Sym('('))) {
                            let rows_pos = self.p.pos();
                            let rows = matches!(self.p.peek(), Some(Tok::Ident(n)) if n == "findMany" || self.rows.iter().any(|r| r.name == *n));
                            if !rows {
                                return at(
                                    rows_pos,
                                    format!(
                                        "this action returns {wanted}[]: write `return findMany({wanted}, …)`"
                                    ),
                                );
                            }
                            let (model, filter) = self.many()?;
                            if model.name != wanted {
                                return at(rows_pos, format!("this action returns {wanted}[]"));
                            }
                            return Ok(Stmt::ReturnRows {
                                model: wanted,
                                filter,
                            });
                        }
                        self.p.i += 2;
                        let (model_pos, model) = (self.p.pos(), self.model()?);
                        if model.name != wanted {
                            return at(model_pos, format!("this action returns {wanted}[]"));
                        }
                        let filter = match self.eat_word("where") {
                            true => Some(self.filter(model)?),
                            false => None,
                        };
                        self.p.expect(')')?;
                        return Ok(Stmt::ReturnRows {
                            model: wanted,
                            filter,
                        });
                    }
                    _ => {}
                }
                let owner = match self.action {
                    Some(_) => "action",
                    None => "function",
                };
                match (self.result.clone(), bare) {
                    (Some(_), true) => at(pos, format!("`return` needs a value in a {owner}")),
                    (None, false) if self.action.is_some() => at(
                        pos,
                        "this action returns no value; declare one after its parameters",
                    ),
                    (None, false) => at(pos, "only a function returns a value"),
                    (None, true) => Ok(Stmt::Return(None)),
                    (Some(expected), false) => {
                        let value_pos = self.p.pos();
                        let (value, found) = self.expr()?;
                        self.fit(
                            &expected,
                            &found,
                            &value,
                            value_pos,
                            &format!("the {owner}'s result"),
                        )?;
                        Ok(Stmt::Return(Some(value)))
                    }
                }
            }
            "raise" => match self.p.peek().cloned() {
                Some(Tok::Str(text)) => {
                    self.p.i += 1;
                    Ok(Stmt::Raise(text))
                }
                _ => at(self.p.pos(), "expected the message as a quoted string"),
            },
            "insert" => {
                let model = self.model()?;
                let values = self.values(model, false)?;
                self.insert(model, values, pos)
            }
            "update" => {
                let model = self.model()?;
                self.expect_word("set")?;
                let values = self.values(model, true)?;
                if values.is_empty() {
                    return at(pos, "nothing to set");
                }
                self.expect_word("where")?;
                let filter = self.filter(model)?;
                Ok(Stmt::Update {
                    model: model.name.clone(),
                    values,
                    filter,
                })
            }
            "set" => {
                if self.modern {
                    self.committed(pos, "set")?;
                }
                let (model, _) = self.redis_target(pos)?;
                let values = self.values(model, false)?;
                self.set(model, values, pos)
            }
            "delete" if self.action.is_some() && self.redis_model().is_some() => {
                if self.modern {
                    self.committed(pos, "delete")?;
                }
                let (model, model_pos) = self.redis_target(pos)?;
                let key = model.primary_key[0].clone();
                let shape = format!(
                    "a redis row is deleted by its key: `delete {} where {key} == value`",
                    model.name
                );
                let named = self.eat_word("where")
                    && (self.eat_word(&key)
                        || (self.eat_word(&model.name) && self.eat_op(".") && self.eat_word(&key)));
                if !named || !self.eat_op("==") {
                    return at(pos, shape);
                }
                let expected = self.field(model, &key, model_pos)?;
                let value_pos = self.p.pos();
                let (value, found) = self.expr()?;
                self.fit(&expected, &found, &value, value_pos, &format!("`{key}`"))?;
                Ok(self.redis_delete(model, key, value, model_pos))
            }
            "delete" => {
                let model = self.model()?;
                self.expect_word("where")?;
                let filter = self.filter(model)?;
                Ok(Stmt::Delete {
                    model: model.name.clone(),
                    filter,
                })
            }
            "new" | "old" => {
                let Some((model, before, events)) = self.trigger.clone() else {
                    return at(pos, format!("`{word}` exists only in a trigger"));
                };
                if word == "old" {
                    return at(pos, "`old` cannot be changed");
                }
                self.declared_row(&word, pos)?;
                if !before || events == [Event::Delete] {
                    return at(
                        pos,
                        "`new` can be changed only in a `before` trigger on insert or update",
                    );
                }
                if !self.eat_op(".") {
                    return at(self.p.pos(), "write `new.field = value`");
                }
                let (field_pos, field) = (self.p.pos(), self.p.ident()?);
                let expected = self.field(model, &field, field_pos)?;
                if !self.eat_op("=") {
                    return at(self.p.pos(), "expected `=`");
                }
                let value_pos = self.p.pos();
                let (value, found) = self.expr()?;
                self.fit(&expected, &found, &value, value_pos, &format!("`{field}`"))?;
                Ok(Stmt::SetNew { field, value })
            }
            _ if self.p.eat('(') => {
                let args = self.args()?;
                let Some(signature) = self.signatures.get(&word) else {
                    if self.actions.contains(&word) {
                        return at(pos, format!("`{word}` is an action; a client calls it"));
                    }
                    return at(pos, format!("unknown procedure `{word}`"));
                };
                if signature.returns.is_some() {
                    return at(pos, format!("`{word}` is a function; use its value"));
                }
                self.arguments(&word, signature, &args, pos)?;
                Ok(Stmt::Call {
                    name: word,
                    args: args.into_iter().map(|a| a.0).collect(),
                })
            }
            _ if self.eat_op("=") => {
                let Some(var) = self.vars.iter().find(|v| v.name == word) else {
                    return at(pos, format!("unknown variable `{word}`"));
                };
                if !var.variable || matches!(var.ty, Ty::Row(_)) {
                    return at(pos, format!("`{word}` cannot be assigned"));
                }
                let expected = var.ty.clone();
                let value_pos = self.p.pos();
                let (value, found) = self.expr()?;
                self.fit(&expected, &found, &value, value_pos, &format!("`{word}`"))?;
                Ok(Stmt::Assign { name: word, value })
            }
            _ => at(pos, format!("expected a statement, found `{word}`")),
        }
    }
}

/// Every operator, two-character ones first so the lexer takes the longest.
const ALL_OPERATORS: [&str; 19] = [
    "||", "&&", "==", "!=", "<=", ">=", "..", "=>", "<", ">", "+", "-", "*", "/", "%", "!", ".",
    ";", "=",
];

/// The operator spelled `text`, as the lexer names it.
fn op_name(text: &str) -> &'static str {
    ALL_OPERATORS
        .iter()
        .find(|op| **op == text)
        .copied()
        .unwrap_or("")
}

/// The operator the source starts with, for the lexer.
pub(crate) fn operator(rest: &[char]) -> Option<&'static str> {
    let starts = |op: &&&str| op.len() <= rest.len() && op.chars().zip(rest).all(|(a, b)| a == *b);
    ALL_OPERATORS.iter().find(starts).copied()
}

/// Whether every path through `body` ends in a `return` or a `raise`.
fn returns(body: &[Stmt]) -> bool {
    match body.last() {
        Some(Stmt::Return(_) | Stmt::ReturnRows { .. } | Stmt::Raise(_)) => true,
        Some(Stmt::If {
            then, otherwise, ..
        }) => returns(then) && returns(otherwise),
        _ => false,
    }
}

/// Parses the routines that start at each token index in `starts`. `schema` holds the
/// enums and models they refer to.
/// `known` are routines checked already, from imported files: callable, not checked again.
pub(crate) fn routines(
    toks: &[(Tok, Pos)],
    starts: &[usize],
    schema: &Schema,
    known: &[Routine],
) -> Result<Vec<Routine>> {
    struct Header {
        name: String,
        pos: Pos,
        kind: RoutineKind,
        params: Vec<Param>,
        /// Where the trigger's `when (` or the body's `{` begins.
        rest: usize,
        /// Declared with `fn`.
        modern: bool,
        /// Of `new` and `old`, those a trigger declared with `fn` does not take.
        absent: Vec<&'static str>,
        /// Where the condition of `@trigger(…, when: condition)` begins.
        when_at: Option<usize>,
    }
    let empty = BTreeMap::new();
    let mut headers = Vec::new();
    for &start in starts {
        let mut c = Checker {
            p: Parser {
                toks: toks.to_vec(),
                i: start,
            },
            schema,
            ..Checker::new(schema, &empty)
        };
        // An attribute before `fn` says what runs the routine: `@trigger(…)`, `@action`.
        let mut attribute = None;
        let (mut trigger, mut host, mut when_at) = (None, None, None);
        let event = |c: &mut Checker| -> Result<Event> {
            let event_pos = c.p.pos();
            match c.p.ident()?.as_str() {
                "insert" => Ok(Event::Insert),
                "update" => Ok(Event::Update),
                "delete" => Ok(Event::Delete),
                _ => at(event_pos, "expected `insert`, `update` or `delete`"),
            }
        };
        let timing = |c: &mut Checker| -> Result<bool> {
            let timing_pos = c.p.pos();
            match c.p.ident()?.as_str() {
                "before" => Ok(true),
                "after" => Ok(false),
                _ => at(timing_pos, "expected `before` or `after`"),
            }
        };
        // The postgresql datasource an action names to run in.
        let named_host = |c: &mut Checker| -> Result<String> {
            let (source_pos, source) = (c.p.pos(), c.p.ident()?);
            match schema.datasources.iter().find(|d| d.name == source) {
                Some(found) if found.provider != Provider::Redis => Ok(source),
                Some(_) => at(
                    source_pos,
                    format!("datasource `{source}` is redis; an action runs in a postgresql one"),
                ),
                None => at(source_pos, format!("datasource `{source}` is not declared")),
            }
        };
        if c.p.eat('@') {
            let (attribute_pos, name) = (c.p.pos(), c.p.ident()?);
            match name.as_str() {
                "procedure" => {}
                "action" => {
                    if c.p.eat('(') {
                        c.expect_word("in")?;
                        c.p.expect(':')?;
                        host = Some(named_host(&mut c)?);
                        c.p.expect(')')?;
                    }
                }
                "trigger" => {
                    c.p.expect('(')?;
                    let before = timing(&mut c)?;
                    c.p.expect(',')?;
                    c.p.expect('[')?;
                    let mut events = Vec::new();
                    while !c.p.eat(']') {
                        if !events.is_empty() {
                            c.p.expect(',')?;
                        }
                        let event_pos = c.p.pos();
                        let event = event(&mut c)?;
                        if events.contains(&event) {
                            return at(event_pos, "an event is listed twice");
                        }
                        events.push(event);
                    }
                    if events.is_empty() {
                        return at(c.p.pos(), "expected `insert`, `update` or `delete`");
                    }
                    c.p.expect(',')?;
                    c.expect_word("on")?;
                    c.p.expect(':')?;
                    let model = c.model()?.name.clone();
                    // `when: condition` is read with the body, once the functions are known.
                    if c.p.eat(',') {
                        c.expect_word("when")?;
                        c.p.expect(':')?;
                        when_at = Some(c.p.i);
                        let mut depth = 0usize;
                        loop {
                            match c.p.peek() {
                                Some(Tok::Sym('(')) => depth += 1,
                                Some(Tok::Sym(')')) if depth == 0 => break,
                                Some(Tok::Sym(')')) => depth -= 1,
                                Some(_) => {}
                                None => return at(attribute_pos, "`@trigger(` is not closed"),
                            }
                            c.p.i += 1;
                        }
                    }
                    c.p.expect(')')?;
                    trigger = Some((before, events, model));
                }
                _ => {
                    return at(
                        attribute_pos,
                        format!(
                            "`@{name}` is not a routine attribute; there are `@procedure`, `@trigger(…)` and `@action`"
                        ),
                    );
                }
            }
            if c.p.peek() == Some(&Tok::Sym('@')) {
                return at(c.p.pos(), "a routine takes one attribute");
            }
            attribute = Some((attribute_pos, name));
        }
        let keyword_pos = c.p.pos();
        let keyword = c.p.ident()?;
        let modern = keyword == "fn";
        if attribute.is_some() && !modern {
            return at(keyword_pos, "an attribute is followed by `fn`");
        }
        let (pos, name) = (c.p.pos(), c.name()?);
        if !valid_name(&name)
            || BUILTINS.contains(&name.as_str())
            || FORMS.contains(&name.as_str())
            || QUERIES.iter().any(|(q, _)| *q == name)
        {
            return at(pos, format!("`{name}` cannot name a routine"));
        }
        let mut params = Vec::new();
        let mut absent = Vec::new();
        // What an action hands back, after the `:`.
        let handed = |c: &mut Checker| -> Result<Option<Returns>> {
            Ok(match c.p.eat(':') {
                false => None,
                true => match c.p.peek().cloned() {
                    Some(Tok::Ident(model)) if schema.model(&model).is_some() => {
                        c.p.i += 1;
                        match c.p.eat('[') {
                            true => {
                                c.p.expect(']')?;
                                Some(Returns::Rows(model))
                            }
                            false => Some(Returns::Row(model)),
                        }
                    }
                    _ => Some(Returns::Value(c.ty()?)),
                },
            })
        };
        let kind = if keyword == "trigger" {
            let before = timing(&mut c)?;
            let mut events = Vec::new();
            loop {
                let event_pos = c.p.pos();
                let event = event(&mut c)?;
                if events.contains(&event) {
                    return at(event_pos, "an event is listed twice");
                }
                events.push(event);
                if !c.p.eat(',') {
                    break;
                }
            }
            c.expect_word("on")?;
            let model = c.model()?.name.clone();
            RoutineKind::Trigger {
                before,
                events,
                model,
                when: None,
            }
        } else if let Some((before, events, model)) = trigger {
            // The rows it sees are its parameters: `new: Model?`, `old: Model?`.
            absent = vec!["new", "old"];
            c.p.expect('(')?;
            while !c.p.eat(')') {
                if absent.len() < 2 {
                    c.p.expect(',')?;
                }
                let (param_pos, param) = (c.p.pos(), c.p.ident()?);
                let shape = format!(
                    "a trigger on `{model}` takes `new: {model}?` and `old: {model}?`, or either"
                );
                let Some(index) = absent.iter().position(|a| *a == param) else {
                    return at(param_pos, shape);
                };
                absent.remove(index);
                c.p.expect(':')?;
                if !(c.eat_word(&model) && c.p.eat('?')) {
                    return at(c.p.pos(), shape);
                }
            }
            if c.p.peek() == Some(&Tok::Sym(':')) {
                return at(c.p.pos(), "a trigger returns no value");
            }
            RoutineKind::Trigger {
                before,
                events,
                model,
                when: None,
            }
        } else {
            c.p.expect('(')?;
            while !c.p.eat(')') {
                if !params.is_empty() {
                    c.p.expect(',')?;
                }
                let (param_pos, param) = (c.p.pos(), c.name()?);
                if params.iter().any(|p: &Param| p.name == param) {
                    return at(param_pos, format!("`{param}` is declared twice"));
                }
                c.p.expect(':')?;
                params.push(Param {
                    name: param,
                    ty: c.ty()?,
                });
            }
            let attribute = attribute.as_ref().map(|(_, name)| name.as_str());
            if keyword == "function" {
                c.p.expect(':')?;
                RoutineKind::Function { returns: c.ty()? }
            } else if keyword == "action" {
                let returns = handed(&mut c)?;
                // `in NAME` says which postgresql datasource runs it.
                let source = match c.eat_word("in") {
                    false => None,
                    true => Some(named_host(&mut c)?),
                };
                RoutineKind::Action { returns, source }
            } else if attribute == Some("action") {
                RoutineKind::Action {
                    returns: handed(&mut c)?,
                    source: host,
                }
            } else if attribute == Some("procedure") {
                if c.p.peek() == Some(&Tok::Sym(':')) {
                    return at(
                        c.p.pos(),
                        "a procedure returns no value; without `@procedure`, a `fn` that returns one is a function",
                    );
                }
                RoutineKind::Procedure
            } else if modern && c.p.eat(':') {
                // A plain `fn` that returns a value is a function, and one that does not is
                // a procedure.
                RoutineKind::Function { returns: c.ty()? }
            } else {
                RoutineKind::Procedure
            }
        };
        headers.push(Header {
            name,
            pos,
            kind,
            params,
            rest: c.p.i,
            modern,
            absent,
            when_at,
        });
    }
    let mut signatures = BTreeMap::new();
    for routine in known {
        let returns = match &routine.kind {
            RoutineKind::Function { returns } => Some(returns.clone()),
            RoutineKind::Procedure => None,
            RoutineKind::Trigger { .. } | RoutineKind::Action { .. } => continue,
        };
        let params = routine.params.iter().map(|p| p.ty.clone()).collect();
        signatures.insert(routine.name.clone(), Signature { params, returns });
    }
    let is_action = |kind: &RoutineKind| matches!(kind, RoutineKind::Action { .. });
    let actions: Vec<String> = (known.iter().filter(|r| is_action(&r.kind)).map(|r| &r.name))
        .chain(
            headers
                .iter()
                .filter(|h| is_action(&h.kind))
                .map(|h| &h.name),
        )
        .cloned()
        .collect();
    for header in &headers {
        let returns = match &header.kind {
            RoutineKind::Function { returns } => Some(returns.clone()),
            RoutineKind::Procedure => None,
            // A trigger is run by the database and an action by a client, never called.
            RoutineKind::Trigger { .. } | RoutineKind::Action { .. } => {
                let taken = is_action(&header.kind)
                    && (signatures.contains_key(&header.name)
                        || known.iter().any(|r| r.name == header.name));
                if taken || headers.iter().filter(|h| h.name == header.name).count() > 1 {
                    return at(header.pos, format!("`{}` is declared twice", header.name));
                }
                continue;
            }
        };
        let signature = Signature {
            params: header.params.iter().map(|p| p.ty.clone()).collect(),
            returns,
        };
        if signatures.insert(header.name.clone(), signature).is_some()
            || headers.iter().filter(|h| h.name == header.name).count() > 1
            || actions.contains(&header.name)
        {
            return at(header.pos, format!("`{}` is declared twice", header.name));
        }
    }
    let mut out = Vec::new();
    for mut header in headers {
        let mut c = Checker {
            p: Parser {
                toks: toks.to_vec(),
                i: header.rest,
            },
            schema,
            ..Checker::new(schema, &signatures)
        };
        for param in &header.params {
            c.declare(&param.name, Ty::of(&param.ty), header.pos, false)?;
        }
        if let RoutineKind::Trigger {
            before,
            events,
            model,
            when,
        } = &mut header.kind
        {
            let model = schema.model(model).expect("the header resolved the model");
            if model.shard.is_some() {
                return at(
                    header.pos,
                    format!(
                        "`{}` is sharded; Citus does not run triggers on it",
                        model.name
                    ),
                );
            }
            c.trigger = Some((model, *before, events.clone()));
            c.absent = header.absent.clone();
            if c.eat_word("when") || header.when_at.is_some() {
                // The database evaluates this before the row exists or after it is gone.
                let when_pos = c.p.pos();
                let cond = match header.when_at {
                    None => c.condition()?,
                    Some(start) => {
                        c.p.i = start;
                        let (cond, ty) = c.expr()?;
                        let end = c.p.pos();
                        if ty != Ty::Bool {
                            return at(end, format!("a condition is Bool, found {}", ty.name()));
                        }
                        if c.p.peek() != Some(&Tok::Sym(')')) {
                            return at(end, "unexpected text after the condition");
                        }
                        c.p.i = header.rest;
                        cond
                    }
                };
                let uses = |row: &str| mentions(&cond, row);
                if (uses("old") && events.contains(&Event::Insert))
                    || (uses("new") && events.contains(&Event::Delete))
                {
                    return at(
                        when_pos,
                        "`when` may use `old` only without insert, and `new` only without delete",
                    );
                }
                if has_query(&cond) {
                    return at(when_pos, "`when` cannot query a model; test it in the body");
                }
                *when = Some(cond);
            }
        }
        if let RoutineKind::Function { returns } = &header.kind {
            c.result = Some(Ty::of(returns));
        }
        c.actions = &actions;
        c.modern = header.modern;
        if let RoutineKind::Action { returns, source } = &header.kind {
            c.action = Some(returns.clone());
            c.host = (schema.datasources.iter())
                .find(|d| Some(&d.name) == source.as_ref())
                .map(|d| d.name.as_str());
            match returns {
                Some(Returns::Value(ty)) => c.result = Some(Ty::of(ty)),
                Some(Returns::Row(name) | Returns::Rows(name)) => {
                    let model = schema.model(name).expect("the header resolved the model");
                    c.place(model, header.pos, false)?;
                    let held = |ty: &Type| matches!(ty, Type::File | Type::Vector(_));
                    if let Some((field, scalar)) = model.scalars().find(|(_, s)| held(&s.ty)) {
                        return at(
                            header.pos,
                            format!(
                                "`{name}.{field}` ({}) cannot be returned by an action",
                                crate::print::type_name(&scalar.ty)
                            ),
                        );
                    }
                }
                None => {}
            }
        }
        let body = c.block()?;
        let valued = matches!(
            &header.kind,
            RoutineKind::Action {
                returns: Some(_),
                ..
            }
        );
        if (c.result.is_some() || valued) && !returns(&body) {
            return at(
                header.pos,
                format!(
                    "{} `{}` can end without returning a value",
                    if valued { "action" } else { "function" },
                    header.name
                ),
            );
        }
        if c.action.is_some() && c.host.is_none() {
            let mut hosts = (schema.datasources.iter()).filter(|d| d.provider != Provider::Redis);
            let trouble = match (hosts.next(), hosts.next()) {
                (None, _) if !schema.datasources.is_empty() => {
                    Some("needs a postgresql datasource to run in")
                }
                (Some(_), Some(_)) => Some(
                    "uses no postgresql model, so which postgresql datasource runs it is unknown; name one after the parameters: `in NAME`",
                ),
                _ => None,
            };
            if let Some(trouble) = trouble {
                return at(header.pos, format!("action `{}` {trouble}", header.name));
            }
        }
        if let Some(unused) = c.vars.iter().find(|v| v.variable && !v.used) {
            return at(unused.pos, format!("`{}` is never used", unused.name));
        }
        out.push(Routine {
            name: header.name,
            kind: header.kind,
            params: header.params,
            body,
        });
    }
    Ok(out)
}

/// A rule's condition over `model`, from token `start`: to `end` when the extent is known
/// (an attribute argument), otherwise as far as the expression goes. Bare names are the
/// model's fields; `auth.x` and the schema's functions are in reach. Returns the condition
/// and the token after it.
pub(crate) fn condition(
    toks: &[(Tok, Pos)],
    start: usize,
    end: Option<usize>,
    schema: &Schema,
    model: &Model,
) -> Result<(Expr, usize)> {
    let mut signatures = BTreeMap::new();
    for routine in &schema.routines {
        let returns = match &routine.kind {
            RoutineKind::Function { returns } => Some(returns.clone()),
            RoutineKind::Procedure => None,
            RoutineKind::Trigger { .. } | RoutineKind::Action { .. } => continue,
        };
        let params = routine.params.iter().map(|p| p.ty.clone()).collect();
        signatures.insert(routine.name.clone(), Signature { params, returns });
    }
    let toks = match end {
        Some(end) => toks[..end].to_vec(),
        None => toks.to_vec(),
    };
    let mut c = Checker {
        p: Parser { toks, i: start },
        schema,
        signatures: &signatures,
        policy: Some(model),
        ..Checker::new(schema, &signatures)
    };
    let pos = c.p.pos();
    let (cond, ty) = c.expr()?;
    if ty != Ty::Bool {
        return at(pos, format!("a condition is Bool, found {}", ty.name()));
    }
    if end.is_some() && c.p.peek().is_some() {
        return at(c.p.pos(), "unexpected text after the condition");
    }
    Ok((cond, c.p.i))
}

/// A rule's condition in source form: the protected model's fields by bare name, except
/// inside a query, where a bare name means the queried model's field.
pub fn condition_text(expr: &Expr, model: &str) -> String {
    text(expr, Some(model))
}

/// Whether an expression queries a model anywhere inside it.
fn has_query(expr: &Expr) -> bool {
    match expr {
        Expr::Query { .. } => true,
        Expr::Not(inner) | Expr::Neg(inner) => has_query(inner),
        Expr::Binary { left, right, .. } => has_query(left) || has_query(right),
        Expr::Call { args, .. } => args.iter().any(has_query),
        _ => false,
    }
}

/// Whether an expression reads a field of the row named `row`.
fn mentions(expr: &Expr, row: &str) -> bool {
    match expr {
        Expr::Field { row: found, .. } => found == row,
        Expr::Not(inner) | Expr::Neg(inner) => mentions(inner, row),
        Expr::Binary { left, right, .. } => mentions(left, row) || mentions(right, row),
        Expr::Call { args, .. } => args.iter().any(|arg| mentions(arg, row)),
        Expr::Query { value, filter, .. } => [value, filter]
            .into_iter()
            .flatten()
            .any(|e| mentions(e, row)),
        _ => false,
    }
}

// ---- printing ----

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn level(expr: &Expr) -> u8 {
    match expr {
        Expr::Binary { op, .. } => OPERATORS
            .iter()
            .find(|(_, o, _)| o == op)
            .map_or(0, |o| o.2),
        Expr::Not(_) | Expr::Neg(_) => 6,
        _ => 7,
    }
}

/// An expression in source form. A child is parenthesised only where reading it back
/// without would group differently.
pub fn expr_text(expr: &Expr) -> String {
    text(expr, None)
}

/// `bare`: the model whose fields print without `Model.` outside queries.
fn text(expr: &Expr, bare: Option<&str>) -> String {
    let child = |inner: &Expr, min: u8| match level(inner) < min {
        true => format!("({})", text(inner, bare)),
        false => text(inner, bare),
    };
    let query = |inner: &Option<Box<Expr>>| inner.as_ref().map(|e| expr_text(e));
    match expr {
        Expr::Null => "null".into(),
        Expr::Bool(value) => value.to_string(),
        Expr::Int(value) => value.to_string(),
        Expr::Float(value) => format!("{value:?}"),
        Expr::Text(value) => quote(value),
        Expr::Var(name) => name.clone(),
        Expr::Field { row, field } => format!("{row}.{field}"),
        Expr::Column { model, field } if Some(model.as_str()) == bare => field.clone(),
        Expr::Column { model, field } => format!("{model}.{field}"),
        Expr::Not(inner) => format!("!{}", child(inner, 6)),
        Expr::Neg(inner) => format!("-{}", child(inner, 7)),
        Expr::Binary { op, left, right } => {
            let &(symbol, _, own) = OPERATORS
                .iter()
                .find(|(_, o, _)| o == op)
                .expect("every operator is listed");
            // Left-associative: the right side needs parentheses at the same level too.
            format!("{} {symbol} {}", child(left, own), child(right, own + 1))
        }
        Expr::Call { name, args, .. } => {
            let args: Vec<String> = args.iter().map(|a| text(a, bare)).collect();
            format!("{name}({})", args.join(", "))
        }
        Expr::Query {
            kind,
            model,
            value,
            filter,
        } => {
            let name = QUERIES
                .iter()
                .find(|(_, k)| k == kind)
                .expect("every query is listed")
                .0;
            let subject = query(value).unwrap_or_else(|| model.clone());
            match query(filter) {
                Some(filter) => format!("{name}({subject} where {filter})"),
                None => format!("{name}({subject})"),
            }
        }
    }
}

fn values_text(values: &[(String, Expr)]) -> String {
    let pairs: Vec<String> = values
        .iter()
        .map(|(field, value)| format!("{field}: {}", expr_text(value)))
        .collect();
    format!("{{ {} }}", pairs.join(", "))
}

fn body_text(out: &mut String, body: &[Stmt], depth: usize) {
    let pad = "  ".repeat(depth);
    let over = |model: &str, filter: &Option<Expr>| match filter {
        Some(filter) => format!("{model} where {}", expr_text(filter)),
        None => model.to_string(),
    };
    for stmt in body {
        match stmt {
            Stmt::Let { name, ty, value } => {
                let _ = writeln!(
                    out,
                    "{pad}let {name}: {} = {}",
                    crate::print::type_name(ty),
                    expr_text(value)
                );
            }
            Stmt::LetRow {
                name,
                model,
                filter,
            } => {
                let _ = writeln!(out, "{pad}let {name} = one({})", over(model, filter));
            }
            Stmt::Assign { name, value } => {
                let _ = writeln!(out, "{pad}{name} = {}", expr_text(value));
            }
            Stmt::SetNew { field, value } => {
                let _ = writeln!(out, "{pad}new.{field} = {}", expr_text(value));
            }
            Stmt::If {
                cond,
                then,
                otherwise,
            } => {
                let _ = writeln!(out, "{pad}if ({}) {{", expr_text(cond));
                body_text(out, then, depth + 1);
                if otherwise.is_empty() {
                    let _ = writeln!(out, "{pad}}}");
                } else {
                    let _ = writeln!(out, "{pad}}} else {{");
                    body_text(out, otherwise, depth + 1);
                    let _ = writeln!(out, "{pad}}}");
                }
            }
            Stmt::For {
                row,
                model,
                filter,
                body,
                chunk,
            } => {
                let chunk = chunk.map_or(String::new(), |n| format!(" chunk {n}"));
                let _ = writeln!(out, "{pad}for ({row} in {}{chunk}) {{", over(model, filter));
                body_text(out, body, depth + 1);
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Range {
                var,
                from,
                to,
                body,
            } => {
                let range = format!("{}..{}", expr_text(from), expr_text(to));
                let _ = writeln!(out, "{pad}for ({var} in {range}) {{");
                body_text(out, body, depth + 1);
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Return(None) => {
                let _ = writeln!(out, "{pad}return;");
            }
            Stmt::Return(Some(value)) => {
                let _ = writeln!(out, "{pad}return {}", expr_text(value));
            }
            Stmt::ReturnRows { model, filter } => {
                let _ = writeln!(out, "{pad}return all({})", over(model, filter));
            }
            Stmt::Set { model, values } => {
                let _ = writeln!(out, "{pad}set {model} {}", values_text(values));
            }
            Stmt::Raise(message) => {
                let _ = writeln!(out, "{pad}raise {}", quote(message));
            }
            Stmt::Insert { model, values } => {
                let _ = writeln!(out, "{pad}insert {model} {}", values_text(values));
            }
            Stmt::Update {
                model,
                values,
                filter,
            } => {
                let _ = writeln!(
                    out,
                    "{pad}update {model} set {} where {}",
                    values_text(values),
                    expr_text(filter)
                );
            }
            Stmt::Delete { model, filter } => {
                let _ = writeln!(out, "{pad}delete {model} where {}", expr_text(filter));
            }
            Stmt::Call { name, args } => {
                let args: Vec<String> = args.iter().map(expr_text).collect();
                let _ = writeln!(out, "{pad}{name}({})", args.join(", "));
            }
            Stmt::AfterCommit(body) => {
                let _ = writeln!(out, "{pad}afterCommit(() => {{");
                body_text(out, body, depth + 1);
                let _ = writeln!(out, "{pad}}})");
            }
            Stmt::Batch {
                source,
                row,
                model,
                filter,
                body,
            } => {
                // The loop's row names the rows in the condition too: it is free there.
                let rows = match filter {
                    Some(filter) => {
                        let cond = expr_text(&as_row(filter, model, row));
                        format!("findMany({model}, ({row}) => {cond})")
                    }
                    None => format!("findMany({model})"),
                };
                let _ = writeln!(out, "{pad}batch({source}, {rows}, ({row}) => {{");
                body_text(out, body, depth + 1);
                let _ = writeln!(out, "{pad}}})");
            }
        }
    }
}

/// `expr` with the fields of `model` written as fields of the row `row`, as a lambda over
/// the model's rows spells them. A query inside it has its own rows and is left as it is.
fn as_row(expr: &Expr, model: &str, row: &str) -> Expr {
    let again = |inner: &Expr| Box::new(as_row(inner, model, row));
    match expr {
        Expr::Column { model: of, field } if of == model => Expr::Field {
            row: row.into(),
            field: field.clone(),
        },
        Expr::Not(inner) => Expr::Not(again(inner)),
        Expr::Neg(inner) => Expr::Neg(again(inner)),
        Expr::Binary { op, left, right } => Expr::Binary {
            op: *op,
            left: again(left),
            right: again(right),
        },
        Expr::Call {
            name,
            args,
            builtin,
        } => Expr::Call {
            name: name.clone(),
            args: args.iter().map(|a| as_row(a, model, row)).collect(),
            builtin: *builtin,
        },
        other => other.clone(),
    }
}

/// A routine in source form.
pub fn routine_text(routine: &Routine) -> String {
    let params: Vec<String> = routine
        .params
        .iter()
        .map(|p| format!("{}: {}", p.name, crate::print::type_name(&p.ty)))
        .collect();
    let params = params.join(", ");
    let mut out = match &routine.kind {
        RoutineKind::Function { returns } => {
            format!(
                "function {}({params}): {} {{\n",
                routine.name,
                crate::print::type_name(returns)
            )
        }
        RoutineKind::Procedure => format!("procedure {}({params}) {{\n", routine.name),
        RoutineKind::Action { returns, source } => {
            let source = match source {
                Some(source) => format!(" in {source}"),
                None => String::new(),
            };
            let returns = match returns {
                None => String::new(),
                Some(Returns::Value(ty)) => format!(": {}", crate::print::type_name(ty)),
                Some(Returns::Row(model)) => format!(": {model}"),
                Some(Returns::Rows(model)) => format!(": {model}[]"),
            };
            format!("action {}({params}){returns}{source} {{\n", routine.name)
        }
        RoutineKind::Trigger {
            before,
            events,
            model,
            when,
        } => {
            let events: Vec<&str> = events
                .iter()
                .map(|event| match event {
                    Event::Insert => "insert",
                    Event::Update => "update",
                    Event::Delete => "delete",
                })
                .collect();
            let timing = if *before { "before" } else { "after" };
            let when = when
                .as_ref()
                .map(|w| format!(" when ({})", expr_text(w)))
                .unwrap_or_default();
            format!(
                "trigger {} {timing} {} on {model}{when} {{\n",
                routine.name,
                events.join(", ")
            )
        }
    };
    body_text(&mut out, &routine.body, 1);
    out + "}\n"
}

/// The postgresql datasource an action runs in: the one it names with `in`, else that of its
/// postgresql models, else the schema's only one. None when the schema declares no
/// datasource, or for another routine.
pub fn action_host<'a>(schema: &'a Schema, routine: &Routine) -> Option<&'a str> {
    let RoutineKind::Action { source, .. } = &routine.kind else {
        return None;
    };
    let hosts = |d: &&Datasource| d.provider != Provider::Redis;
    if let Some(named) = schema
        .datasources
        .iter()
        .find(|d| Some(&d.name) == source.as_ref())
    {
        return Some(&named.name);
    }
    let named = models(routine)
        .iter()
        .filter_map(|name| schema.model(name))
        .filter_map(|m| schema.datasource_of(m))
        .find(hosts);
    let mut all = schema.datasources.iter().filter(hosts);
    let only = match (all.next(), all.next()) {
        (Some(one), None) => Some(one),
        _ => None,
    };
    named.or(only).map(|d| d.name.as_str())
}

/// How many rows a call of `routine` handles, when its body is one loop with `chunk`: the
/// procedure a client repeats until the rows are done.
pub fn chunked(routine: &Routine) -> Option<u64> {
    match routine.body.as_slice() {
        [Stmt::For { chunk, .. }] => *chunk,
        _ => None,
    }
}
/// Whether a loop with `chunk` is anywhere in `body`.
pub fn has_chunk(body: &[Stmt]) -> bool {
    body.iter().any(|s| {
        matches!(s, Stmt::For { chunk: Some(_), .. })
            || crate::redis::blocks(s).into_iter().any(|b| has_chunk(b))
    })
}

/// The routines `routine` calls by name, built-ins aside.
pub(crate) fn calls(routine: &Routine) -> std::collections::BTreeSet<String> {
    refs(routine).calls
}

/// The models `routine` reads or writes, a trigger's own included.
pub fn models(routine: &Routine) -> std::collections::BTreeSet<String> {
    refs(routine).models
}

/// The enums and declared types `routine` names in a parameter, its result or a `let`.
pub(crate) fn types(routine: &Routine) -> std::collections::BTreeSet<String> {
    refs(routine).types
}

#[derive(Default)]
struct Refs {
    calls: std::collections::BTreeSet<String>,
    models: std::collections::BTreeSet<String>,
    types: std::collections::BTreeSet<String>,
}
impl Refs {
    fn ty(&mut self, ty: &Type) {
        match ty {
            Type::Enum(name) | Type::Composite(name) => {
                self.types.insert(name.clone());
            }
            Type::Array(inner) => self.ty(inner),
            _ => {}
        }
    }
}

fn refs(routine: &Routine) -> Refs {
    fn expr(e: &Expr, out: &mut Refs) {
        match e {
            Expr::Call {
                name,
                args,
                builtin,
            } => {
                if !builtin {
                    out.calls.insert(name.clone());
                }
                args.iter().for_each(|a| expr(a, out));
            }
            Expr::Column { model, .. } => {
                out.models.insert(model.clone());
            }
            Expr::Not(inner) | Expr::Neg(inner) => expr(inner, out),
            Expr::Binary { left, right, .. } => {
                expr(left, out);
                expr(right, out);
            }
            Expr::Query {
                model,
                value,
                filter,
                ..
            } => {
                out.models.insert(model.clone());
                [value, filter]
                    .into_iter()
                    .flatten()
                    .for_each(|e| expr(e, out));
            }
            _ => {}
        }
    }
    fn body(stmts: &[Stmt], out: &mut Refs) {
        for s in stmts {
            match s {
                Stmt::Let { ty, value, .. } => {
                    out.ty(ty);
                    expr(value, out);
                }
                Stmt::Assign { value, .. } | Stmt::SetNew { value, .. } => expr(value, out),
                Stmt::LetRow { model, filter, .. } => {
                    out.models.insert(model.clone());
                    filter.iter().for_each(|f| expr(f, out));
                }
                Stmt::If {
                    cond,
                    then,
                    otherwise,
                } => {
                    expr(cond, out);
                    body(then, out);
                    body(otherwise, out);
                }
                Stmt::For {
                    model,
                    filter,
                    body: inner,
                    ..
                } => {
                    out.models.insert(model.clone());
                    filter.iter().for_each(|f| expr(f, out));
                    body(inner, out);
                }
                Stmt::Range {
                    from,
                    to,
                    body: inner,
                    ..
                } => {
                    expr(from, out);
                    expr(to, out);
                    body(inner, out);
                }
                Stmt::Return(value) => value.iter().for_each(|v| expr(v, out)),
                Stmt::ReturnRows { model, filter } => {
                    out.models.insert(model.clone());
                    filter.iter().for_each(|f| expr(f, out));
                }
                Stmt::Raise(_) => {}
                Stmt::Insert { model, values } | Stmt::Set { model, values } => {
                    out.models.insert(model.clone());
                    values.iter().for_each(|(_, v)| expr(v, out));
                }
                Stmt::Update {
                    model,
                    values,
                    filter,
                } => {
                    out.models.insert(model.clone());
                    values.iter().for_each(|(_, v)| expr(v, out));
                    expr(filter, out);
                }
                Stmt::Delete { model, filter } => {
                    out.models.insert(model.clone());
                    expr(filter, out);
                }
                Stmt::Call { name, args } => {
                    out.calls.insert(name.clone());
                    args.iter().for_each(|a| expr(a, out));
                }
                Stmt::AfterCommit(inner) => body(inner, out),
                Stmt::Batch {
                    model,
                    filter,
                    body: inner,
                    ..
                } => {
                    out.models.insert(model.clone());
                    filter.iter().for_each(|f| expr(f, out));
                    body(inner, out);
                }
            }
        }
    }
    let mut out = Refs::default();
    routine.params.iter().for_each(|p| out.ty(&p.ty));
    match &routine.kind {
        RoutineKind::Function { returns }
        | RoutineKind::Action {
            returns: Some(Returns::Value(returns)),
            ..
        } => out.ty(returns),
        RoutineKind::Action {
            returns: Some(Returns::Row(model) | Returns::Rows(model)),
            ..
        } => {
            out.models.insert(model.clone());
        }
        _ => {}
    }
    if let RoutineKind::Trigger { model, when, .. } = &routine.kind {
        out.models.insert(model.clone());
        when.iter().for_each(|w| expr(w, &mut out));
    }
    body(&routine.body, &mut out);
    out
}
