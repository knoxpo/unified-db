//! `.udb` schema files on their datasources: migrations onto PostgreSQL 17 and later, and
//! statistics and the Studio's database side for PostgreSQL and Redis.
//!
//! A schema file lowers to a [`State`]; the live database introspects into the same shape;
//! [`diff::plan`] turns the difference into SQL that runs in one transaction. Constructs
//! PostgreSQL cannot honor exactly are rejected, never approximated.
pub mod access;
pub mod adopt;
pub mod advise;
pub mod backend;
pub mod cluster;
pub mod diff;
pub mod explain;
pub mod go;
pub mod go_redis;
pub mod introspect;
pub mod logic;
pub mod migrate;
pub mod outbox;
pub mod pull;
pub mod push;
pub mod redis;
pub mod redis_fn;
pub mod redis_push;
pub mod rust;
pub mod stats;
pub mod studio;

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use udb_schema::{
    DefaultValue, Model, Partition, PartitionBy, Period, Schema, Search, Shard, Type,
};
use udb_schema::{ReferentialAction, SearchSettings, StoragePolicy, Value};

pub type Result<T> = std::result::Result<T, String>;
/// Schema (namespace) and object name.
pub type Name = (String, String);

/// The table that records every applied push. A schema file cannot declare or drop it.
pub const LEDGER: &str = "_udb_migrations";
/// The table that records every applied migration file, with its checksum. Reserved likewise.
pub const HISTORY: &str = "_udb_migration_history";
/// The table an action's redis writes wait in until they are made. Pushed with a schema
/// whose actions write redis; reserved likewise.
pub const OUTBOX: &str = "_udb_outbox";
/// The counter the versions of queued writes are taken from, for a redis datasource with
/// `outbox "counter"`: one row. Pushed with a schema whose actions write one; reserved likewise.
pub const OUTBOX_COUNTER: &str = "_udb_outbox_counter";
/// The outbox as a model, so a push, a diff and a migration create it as they do any table.
/// `v` orders the writes of one redis row: only a newer one is applied.
fn outbox() -> Result<Model> {
    let text = format!(
        "model {OUTBOX} {{\n  id Uuid @id\n  v Int\n  op Json\n  attempts Int\n  error Text?\n  at Timestamp\n\n  @@index([v])\n}}\n"
    );
    let schema = udb_schema::parse(&text).map_err(|e| e.to_string())?;
    Ok(schema.models[0].clone())
}
fn outbox_counter() -> Result<Model> {
    let text = format!("model {OUTBOX_COUNTER} {{\n  id Int @id\n  n Int\n}}\n");
    let schema = udb_schema::parse(&text).map_err(|e| e.to_string())?;
    Ok(schema.models[0].clone())
}
/// PostgreSQL silently truncates longer identifiers, which would never match again.
const MAX_IDENT: usize = 63;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub schemas: BTreeSet<String>,
    /// Installed extensions. A schema file only ever asks for `vector`.
    pub extensions: BTreeSet<String>,
    /// Enum types in `public`, by name, with their labels in order.
    pub enums: BTreeMap<String, Vec<String>>,
    pub tables: BTreeMap<Name, Table>,
    /// Functions and procedures in `public` that this tool manages, by name. A live one is
    /// managed when its comment starts with `udb:`; every other function is left alone.
    pub functions: BTreeMap<String, Function>,
    /// Live only: the server's date in UTC, `YYYY-MM-DD`, which places range partitions.
    pub today: Option<String>,
    /// Desired only: the table names of `@@tenant` models. Clients name them without a schema,
    /// so a table of that name in `public` would answer a connection without a tenant.
    pub tenant_tables: BTreeSet<String>,
    /// Roles, privileges and row-level security.
    pub access: access::Access,
}
/// A function, procedure or trigger function compiled from a routine.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Function {
    /// `f` function, `p` procedure, `t` trigger function.
    pub kind: char,
    /// Parameter types, as `DROP` and `COMMENT ON` name the function.
    pub args: String,
    /// A hash of kind, parameter types and result. A change needs a drop first.
    pub signature: String,
    /// A hash of the whole definition. A change alone is a replace in place.
    pub definition: String,
    /// Desired only: the `CREATE OR REPLACE` statement.
    pub create: String,
    /// Desired only: a column default calls it, so it must exist before the tables.
    pub early: bool,
    /// Desired only: tables whose row type it declares, which must exist when it is made.
    pub rows: Vec<Name>,
    /// Desired only: from a `sql` block, whose parameter types are not read here, so its
    /// comment is set through the one function of that name the server has.
    pub raw: bool,
}
impl Function {
    /// The comment that marks a function as managed and records what it was made from.
    pub fn comment(&self) -> String {
        format!("udb:{}:{}", self.signature, self.definition)
    }
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    /// Managed triggers by name: a hash of the `CREATE TRIGGER` statement, and, desired only,
    /// the statement. A live trigger is managed when its comment starts with `udb:`.
    pub triggers: BTreeMap<String, (String, String)>,
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
    /// Live only: the primary key constraint's name.
    pub pk_name: Option<String>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<Check>,
    /// Every index but the primary key's, by name.
    pub indexes: BTreeMap<String, Index>,
    /// Desired only: an earlier table name in the same schema.
    pub was: Option<String>,
    /// `UNLOGGED`: what `@@storage(MemoryOnly)` becomes. Contents skip the write-ahead log
    /// and are emptied after a crash; they still reach disk files.
    pub unlogged: bool,
    /// `PARTITION BY`, and the partitions this tool made or wants.
    pub partition: Option<Partitioning>,
    /// `@@shard`, naming the column: Citus spreads the table over its nodes.
    pub shard: Option<Shard>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    /// As `format_type` spells it, except enums, which are always `"Name"`.
    pub ty: String,
    pub nullable: bool,
    pub default: Option<String>,
    /// Desired only: an earlier column name.
    pub was: Option<String>,
    /// The default is SQL text PostgreSQL would rewrite, so it travels as the column's comment
    /// `udb:default <text>` and is read back from there.
    pub noted: bool,
    /// Desired only: the sequence a `@default(autoincrement())` or `sequence:` default draws
    /// from, with its start and step; created before the column and owned by it.
    pub sequence: Option<(Name, i64, i64)>,
    /// `GENERATED ALWAYS AS (default) STORED`: the default is the column's expression.
    pub generated: bool,
}
/// The comment that carries a column default PostgreSQL would rewrite.
pub const NOTED_DEFAULT: &str = "udb:default ";
#[derive(Debug, Clone)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub parent: Name,
    pub parent_columns: Vec<String>,
    /// `pg_constraint.confdeltype`: `r` restrict, `c` cascade, `n` set null.
    pub on_delete: char,
}
/// Names are generated and change with a table rename, so equality ignores them.
impl PartialEq for ForeignKey {
    fn eq(&self, other: &Self) -> bool {
        (
            &self.columns,
            &self.parent,
            &self.parent_columns,
            self.on_delete,
        ) == (
            &other.columns,
            &other.parent,
            &other.parent_columns,
            other.on_delete,
        )
    }
}
/// The name ends in a hash of the expression, so a changed expression is a new name.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    /// Desired only.
    pub expr: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Index {
    pub unique: bool,
    /// What follows `ON table`: `("a", "b")`, or `USING method ((expression))`. PostgreSQL
    /// rewrites expressions, so an expression index carries this text as its comment.
    pub def: String,
    /// Live only: backed by a unique constraint, so it is dropped as one.
    pub constraint: bool,
}
impl Index {
    pub fn is_expression(&self) -> bool {
        self.def.starts_with("USING")
    }
}

/// `text` with each control character as its `\u{..}` escape, for text a server supplied
/// that is about to reach a terminal.
pub fn printable(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c.is_control() {
            true => c.escape_unicode().collect::<Vec<_>>(),
            false => vec![c],
        })
        .collect()
}

pub fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
pub fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}
pub fn qualified(name: &Name) -> String {
    format!("{}.{}", ident(&name.0), ident(&name.1))
}
pub fn idents(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| ident(n)).collect();
    format!("({})", names.join(", "))
}

pub(crate) fn pg_type(ty: &Type) -> Result<String> {
    Ok(match ty {
        Type::Bool => "boolean".into(),
        Type::Int => "bigint".into(),
        Type::Decimal { precision, scale } => format!("numeric({precision},{scale})"),
        Type::Float => "double precision".into(),
        Type::Text => "text".into(),
        Type::Varchar(n) => format!("character varying({n})"),
        Type::Bytes => "bytea".into(),
        Type::Uuid => "uuid".into(),
        // The `vector` type of the pgvector extension, which a push creates when needed.
        Type::Vector(n) => format!("vector({n})"),
        Type::Timestamp => "timestamp with time zone".into(),
        Type::TimestampP(p) => format!("timestamp({p}) with time zone"),
        Type::Date => "date".into(),
        Type::Time => "time without time zone".into(),
        Type::TimeP(p) => format!("time({p}) without time zone"),
        Type::Interval => "interval".into(),
        Type::Json | Type::Composite(_) => "jsonb".into(),
        Type::Enum(name) => ident(name),
        // PostgreSQL arrays have no fixed depth: `T[][]` is the same type as `T[]`.
        Type::Array(inner) => match &**inner {
            Type::Array(_) => pg_type(inner)?,
            Type::Composite(_) => "jsonb".into(),
            inner => format!("{}[]", pg_type(inner)?),
        },
        Type::File => return Err("File columns are not supported on PostgreSQL".into()),
    })
}

/// A column's type: the schema type, or the storage `@db(…)` narrows it to.
pub(crate) fn column_type(scalar: &udb_schema::Scalar) -> Result<String> {
    use udb_schema::DbType;
    let Some(db) = scalar.db else {
        return pg_type(&scalar.ty);
    };
    // PostgreSQL arrays have no fixed depth: the items' type decides.
    let mut item = &scalar.ty;
    while let Type::Array(inner) = item {
        item = inner;
    }
    let base = match (db, item) {
        (DbType::Int32, _) => "integer".to_string(),
        (DbType::Int16, _) => "smallint".to_string(),
        (DbType::Float32, _) => "real".to_string(),
        (DbType::NoTimeZone, Type::TimestampP(p)) => format!("timestamp({p}) without time zone"),
        (DbType::NoTimeZone, _) => "timestamp without time zone".to_string(),
    };
    Ok(match scalar.ty {
        Type::Array(_) => format!("{base}[]"),
        _ => base,
    })
}

fn default_sql(default: &DefaultValue) -> Result<String> {
    Ok(match default {
        DefaultValue::Uuid => "gen_random_uuid()".into(),
        DefaultValue::Now => "now()".into(),
        DefaultValue::Call(name) => format!("{}()", qualified(&("public".into(), name.clone()))),
        DefaultValue::Sql(sql) => sql.clone(),
        DefaultValue::Sequence { .. } => return Err("a sequence default needs its table".into()),
        DefaultValue::Literal(value) => match value {
            Value::Bool(v) => v.to_string(),
            Value::Int(v) => v.to_string(),
            Value::Float(v) if v.is_finite() => v.to_string(),
            Value::Decimal { coefficient, scale } => {
                let digits = format!(
                    "{:0>width$}",
                    coefficient.unsigned_abs(),
                    width = *scale as usize + 1
                );
                let (whole, fraction) = digits.split_at(digits.len() - *scale as usize);
                let sign = if *coefficient < 0 { "-" } else { "" };
                if fraction.is_empty() {
                    format!("{sign}{whole}")
                } else {
                    format!("{sign}{whole}.{fraction}")
                }
            }
            Value::Text(v) => literal(v),
            Value::Json(v) => literal(&v.to_string()),
            other => return Err(format!("default {other:?} is not supported on PostgreSQL")),
        },
    })
}

/// A default as PostgreSQL reports it and as this crate writes it, made comparable: the
/// trailing cast PostgreSQL adds to a string literal and the quotes around it are dropped.
pub fn normal_default(default: &str) -> String {
    // A function default: PostgreSQL drops the `public.` it finds on the search path and the
    // quotes a lowercase name does not need, so compare without either.
    if !default.starts_with('\'') && default.ends_with("()") {
        let bare = default
            .strip_prefix("\"public\".")
            .or_else(|| default.strip_prefix("public."))
            .unwrap_or(default);
        return bare.replace('"', "");
    }
    let uncast = match default.rfind("'::") {
        Some(at) if default.starts_with('\'') => &default[..=at],
        _ => default,
    };
    uncast
        .strip_prefix('\'')
        .and_then(|d| d.strip_suffix('\''))
        .unwrap_or(uncast)
        .to_string()
}

pub(crate) fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn json_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A jsonpath predicate that holds when the value at `x` has the shape of `ty`: the rules of
/// `udb_schema::lower::json_schema`. A nullable member may be absent or `null`; an object
/// has no members beyond the declared ones.
///
/// Every clause starts with a type test. jsonpath comparisons between different types are
/// unknown rather than false, and an unknown inside `!(...)` would let a wrong value pass;
/// a false type test makes the whole clause false instead.
fn shape(schema: &Schema, ty: &Type, nullable: bool, x: &str) -> Result<String> {
    let is = |name: &str| format!("{x}.type() == \"{name}\"");
    let rule = match ty {
        Type::Bool => is("boolean"),
        Type::Int => format!("({} && {x} == {x}.floor())", is("number")),
        Type::Float => is("number"),
        Type::Text => is("string"),
        Type::Json => return Ok("(1 == 1)".into()),
        Type::Enum(name) => {
            let def = schema
                .enum_def(name)
                .ok_or_else(|| format!("unknown type {name}"))?;
            let values: Vec<String> = def
                .values
                .iter()
                .map(|v| format!("{x} == {}", json_string(v)))
                .collect();
            format!("({} && ({}))", is("string"), values.join(" || "))
        }
        Type::Array(inner) => format!(
            "({} && !(exists({x}[*] ? (!({})))))",
            is("array"),
            shape(schema, inner, false, "@")?
        ),
        Type::Composite(name) => {
            let def = schema
                .type_def(name)
                .ok_or_else(|| format!("unknown type {name}"))?;
            // The value at `member` has a member's type and bounds (nulls aside).
            let valid = |f: &udb_schema::TypeField, member: &str| -> Result<String> {
                let mut valid = vec![shape(schema, &f.ty, false, member)?];
                let number = |v: f64| match f.ty {
                    Type::Int => (v as i64).to_string(),
                    _ => v.to_string(),
                };
                for (op, bound) in [(">=", f.min), ("<=", f.max)] {
                    valid.extend(bound.map(|v| format!("{member} {op} {}", number(v))));
                }
                for (op, bound) in [(">=", f.min_items), ("<=", f.max_items)] {
                    valid.extend(bound.map(|v| format!("{member}.size() {op} {v}")));
                }
                Ok(valid.join(" && "))
            };
            let mut clauses = vec![is("object")];
            let mut other: Vec<String> = def
                .fields
                .iter()
                .map(|f| format!("@.key != {}", json_string(&f.name)))
                .collect();
            // A key the type does not declare is refused, or with `[key] T` holds a T.
            if let Some(extra) = &def.extra {
                let value = valid(extra, "@.value")?;
                other.push(match extra.nullable {
                    true => format!("!(@.value == null || ({value}))"),
                    false => format!("!({value})"),
                });
            }
            clauses.push(match other.is_empty() {
                true => format!("!(exists({x}.keyvalue()))"),
                false => format!("!(exists({x}.keyvalue() ? ({})))", other.join(" && ")),
            });
            for f in &def.fields {
                let member = format!("{x}.{}", json_string(&f.name));
                let valid = valid(f, &member)?;
                clauses.push(match f.nullable {
                    true => format!("(!(exists({member})) || {member} == null || ({valid}))"),
                    false => format!("(exists({member}) && {valid})"),
                });
            }
            format!("({})", clauses.join(" && "))
        }
        other => return Err(format!("{other:?} cannot be checked inside JSON")),
    };
    Ok(match nullable {
        true => format!("({x} == null || {rule})"),
        false => rule,
    })
}

fn on_delete(action: ReferentialAction) -> char {
    match action {
        ReferentialAction::Restrict => 'r',
        ReferentialAction::Cascade => 'c',
        ReferentialAction::SetNull => 'n',
        ReferentialAction::NoAction => 'a',
    }
}

/// What follows `ON table` for an `@@index`: the column list of a plain index, else
/// `USING method (elements) WHERE (condition)`, which travels as the index's comment.
fn index_def(model: &Model, i: &udb_schema::Index) -> Result<String> {
    let columns = model
        .columns(&i.fields)
        .ok_or_else(|| format!("index {} names an unknown field", i.name))?;
    if i.is_plain() {
        return Ok(idents(&columns));
    }
    let elements: Vec<String> = match i.expressions.is_empty() {
        true => i
            .fields
            .iter()
            .zip(&columns)
            .map(
                |(field, column)| match i.ops.iter().find(|(f, _)| f == field) {
                    Some((_, class)) => format!("{} {}", ident(column), ident(class)),
                    None => ident(column),
                },
            )
            .collect(),
        false => i.expressions.iter().map(|e| format!("({e})")).collect(),
    };
    let mut def = format!(
        "USING {} ({})",
        i.method.name().to_ascii_lowercase(),
        elements.join(", ")
    );
    if let Some(p) = &i.predicate {
        def += &format!(" WHERE ({p})");
    }
    Ok(def)
}

/// `@@search` as a GIN index: over the weighted expression, or over the stored column that
/// holds it. Field weights become the classes A to D in descending order; a query passes the
/// real weights to `ts_rank`.
fn search_def(model: &Model, search: &Search) -> Result<String> {
    Ok(match &search.stored {
        Some(column) => format!("USING gin ({})", ident(column)),
        None => format!("USING gin (({}))", search_parts(model, search)?.1),
    })
}

/// The text search configuration as a literal, the document a query matches (the stored
/// column, or the weighted `tsvector` expression), and the distinct field weights in
/// descending order (classes A to D).
pub(crate) fn search_parts(model: &Model, search: &Search) -> Result<(String, String, Vec<f64>)> {
    let (config, expression, weights) = search_expression(model, search)?;
    let document = search.stored.as_ref().map_or(expression, |c| ident(c));
    Ok((config, document, weights))
}

/// `search_parts`, with the weighted `tsvector` expression always.
fn search_expression(model: &Model, search: &Search) -> Result<(String, String, Vec<f64>)> {
    let what = format!("@@search {} on {}", search.name, model.name);
    if (search.k1, search.b) != (1.2, 0.75) {
        return Err(format!(
            "{what}: PostgreSQL has no BM25 ranking; remove k1 and b"
        ));
    }
    if !search.stop_words.is_empty() {
        return Err(format!(
            "{what}: stop words belong to the PostgreSQL text search configuration; remove them"
        ));
    }
    // A facet is a GROUP BY at query time, so declaring one needs nothing from the index.
    let mut settings = search.settings.clone();
    settings.facets.clear();
    if settings != SearchSettings::default() {
        return Err(format!(
            "{what}: typo tolerance, prefix, ranking, distinct, snippets and sort settings \
             are not supported on PostgreSQL"
        ));
    }
    // `english_v1` names the PostgreSQL configuration `english`. The default `unicode_v1`
    // (lowercased words, no stemming, no stop words) is PostgreSQL's `simple`.
    let config = search
        .analyzer
        .rsplit_once("_v")
        .filter(|(_, version)| !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .map_or(search.analyzer.as_str(), |(name, _)| name);
    let config = if config == "unicode" {
        "simple"
    } else {
        config
    };
    let mut weights: Vec<f64> = search.fields.iter().map(|(_, w)| *w).collect();
    weights.sort_by(|a, b| b.total_cmp(a));
    weights.dedup();
    if weights.len() > 4 {
        return Err(format!(
            "{what}: PostgreSQL has four weight classes; use at most four distinct weights"
        ));
    }
    let parts = search
        .fields
        .iter()
        .map(|(field, weight)| {
            let column = &model
                .scalar(field)
                .ok_or_else(|| format!("{what}: unknown field {field}"))?
                .column;
            let class = ["A", "B", "C", "D"][weights.iter().position(|w| w == weight).unwrap_or(0)];
            Ok(format!(
                "setweight(to_tsvector({}, coalesce({}, '')), '{class}')",
                literal(config),
                ident(column)
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((literal(config), parts.join(" || "), weights))
}

/// A partitioned table: how it is split and its pieces.
#[derive(Debug, Clone, PartialEq)]
pub struct Partitioning {
    /// What follows `PARTITION BY`: `RANGE ("placed_at")`.
    pub by: String,
    /// Pieces by table name, with what follows `PARTITION OF parent`: `DEFAULT`,
    /// `FOR VALUES IN ('de', 'fr')`, `FOR VALUES WITH (modulus 4, remainder 0)`. Desired
    /// range pieces depend on the date, so they are worked out by [`range_pieces`] instead.
    pub children: BTreeMap<String, String>,
    /// Desired only: the rule for range pieces.
    pub range: Option<RangeRule>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeRule {
    pub every: Period,
    pub ahead: u32,
    pub keep: Option<u32>,
    /// A `Date` column rather than a timestamp.
    pub date: bool,
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}
/// The period holding `today` (`YYYY-MM-DD`), as a count of periods.
fn period_of(every: Period, today: &str) -> Result<i64> {
    let bad = || format!("unexpected server date {today}");
    let mut parts = today
        .splitn(3, '-')
        .map(|p| p.parse::<i64>().map_err(|_| bad()));
    let (y, m, d) = (
        parts.next().ok_or_else(bad)??,
        parts.next().ok_or_else(bad)??,
        parts.next().ok_or_else(bad)??,
    );
    Ok(match every {
        Period::Day => days_from_civil(y, m, d),
        Period::Month => y * 12 + m - 1,
        Period::Year => y,
    })
}
/// The first day of period `n`.
fn period_start(every: Period, n: i64) -> (i64, i64, i64) {
    match every {
        Period::Day => civil_from_days(n),
        Period::Month => (n.div_euclid(12), n.rem_euclid(12) + 1, 1),
        Period::Year => (n, 1, 1),
    }
}
fn piece_name(table: &str, every: Period, n: i64) -> String {
    let (y, m, d) = period_start(every, n);
    match every {
        Period::Day => format!("{table}_p{y:04}_{m:02}_{d:02}"),
        Period::Month => format!("{table}_p{y:04}_{m:02}"),
        Period::Year => format!("{table}_p{y:04}"),
    }
}
/// The period a range piece of `table` covers, read back from its name; `None` for a table
/// this tool did not name.
pub fn piece_period(table: &str, every: Period, name: &str) -> Option<i64> {
    let rest = name.strip_prefix(table)?.strip_prefix("_p")?;
    let numbers: Vec<i64> = rest
        .split('_')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let n = match (every, numbers.as_slice()) {
        (Period::Day, [y, m, d]) => days_from_civil(*y, *m, *d),
        (Period::Month, [y, m]) => y * 12 + m - 1,
        (Period::Year, [y]) => *y,
        _ => return None,
    };
    (piece_name(table, every, n) == name).then_some(n)
}
/// The range pieces a table should have on `today`: the current period and `ahead` more.
pub fn range_pieces(table: &str, rule: &RangeRule, today: &str) -> Result<Vec<(String, String)>> {
    let now = period_of(rule.every, today)?;
    let bound = |n: i64| {
        let (y, m, d) = period_start(rule.every, n);
        match rule.date {
            true => format!("'{y:04}-{m:02}-{d:02}'"),
            false => format!("'{y:04}-{m:02}-{d:02} 00:00:00+00'"),
        }
    };
    (now..=now + i64::from(rule.ahead))
        .map(|n| {
            let name = piece_name(table, rule.every, n);
            if name.len() > MAX_IDENT {
                return Err(format!("{name} is longer than PostgreSQL's 63 bytes"));
            }
            Ok((
                name,
                format!("FOR VALUES FROM ({}) TO ({})", bound(n), bound(n + 1)),
            ))
        })
        .collect()
}

fn partitioning(model: &Model, partition: &Partition) -> Result<Partitioning> {
    let scalar = model
        .scalar(&partition.field)
        .ok_or_else(|| format!("{}: unknown field {}", model.name, partition.field))?;
    let column = ident(&scalar.column);
    let table = &model.table;
    let mut children = BTreeMap::new();
    let (by, range) = match &partition.by {
        PartitionBy::Range { every, ahead, keep } => {
            children.insert(format!("{table}_default"), "DEFAULT".to_string());
            let date = scalar.ty == Type::Date;
            let rule = RangeRule {
                every: *every,
                ahead: *ahead,
                keep: *keep,
                date,
            };
            (format!("RANGE ({column})"), Some(rule))
        }
        PartitionBy::List { values } => {
            children.insert(format!("{table}_default"), "DEFAULT".to_string());
            for (group, values) in values {
                let values: Vec<String> = values.iter().map(|v| literal(v)).collect();
                children.insert(
                    format!("{table}_{group}"),
                    format!("FOR VALUES IN ({})", values.join(", ")),
                );
            }
            (format!("LIST ({column})"), None)
        }
        PartitionBy::Hash { count } => {
            for i in 0..*count {
                children.insert(
                    format!("{table}_h{i}"),
                    format!("FOR VALUES WITH (modulus {count}, remainder {i})"),
                );
            }
            (format!("HASH ({column})"), None)
        }
    };
    if let Some(long) = children.keys().find(|n| n.len() > MAX_IDENT) {
        return Err(format!("{long} is longer than PostgreSQL's 63 bytes"));
    }
    Ok(Partitioning {
        by,
        children,
        range,
    })
}

#[cfg(test)]
mod date_tests {
    use super::*;

    /// Periods and names agree with the calendar across month, year and leap boundaries.
    #[test]
    fn range_pieces_follow_the_calendar() {
        for z in [-800_000, -1, 0, 59, 11_016, 20_430, 2_932_896] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(
            civil_from_days(days_from_civil(2028, 2, 29) + 1),
            (2028, 3, 1)
        );
        let rule = |every, date| RangeRule {
            every,
            ahead: 1,
            keep: None,
            date,
        };
        assert_eq!(
            range_pieces("e", &rule(Period::Month, false), "2026-12-09").unwrap(),
            [
                (
                    "e_p2026_12".to_string(),
                    "FOR VALUES FROM ('2026-12-01 00:00:00+00') TO ('2027-01-01 00:00:00+00')"
                        .to_string()
                ),
                (
                    "e_p2027_01".to_string(),
                    "FOR VALUES FROM ('2027-01-01 00:00:00+00') TO ('2027-02-01 00:00:00+00')"
                        .to_string()
                ),
            ]
        );
        assert_eq!(
            range_pieces("e", &rule(Period::Day, true), "2028-02-29").unwrap()[1],
            (
                "e_p2028_03_01".to_string(),
                "FOR VALUES FROM ('2028-03-01') TO ('2028-03-02')".to_string()
            )
        );
        assert_eq!(
            range_pieces("e", &rule(Period::Year, true), "2026-12-31").unwrap()[0].0,
            "e_p2026"
        );
        for every in [Period::Day, Period::Month, Period::Year] {
            let name = &range_pieces("e", &rule(every, false), "2026-02-28").unwrap()[1].0;
            let n = piece_period("e", every, name).unwrap();
            assert_eq!(piece_name("e", every, n), *name);
        }
        assert_eq!(piece_period("e", Period::Month, "e_default"), None);
        assert_eq!(piece_period("e", Period::Month, "e_p2026_13"), None);
        assert!(range_pieces("e", &rule(Period::Month, false), "2026-1x-01").is_err());
    }
}

fn table(schema: &Schema, model: &Model) -> Result<Table> {
    let what = &model.name;
    let missing = || format!("{what}: refers to an undeclared field");
    let columns = |m: &Model, fields: &[String]| m.columns(fields).ok_or_else(missing);
    let target = |name: &str| schema.model(name).ok_or_else(missing);
    let name = &model.table;
    let mut table = Table {
        primary_key: columns(model, &model.primary_key)?,
        unlogged: model.storage == StoragePolicy::MemoryOnly,
        was: model.was.clone(),
        partition: model
            .partition
            .as_ref()
            .map(|p| partitioning(model, p))
            .transpose()?,
        shard: match &model.shard {
            Some(Shard::Key(key)) => Some(Shard::Key(
                columns(model, std::slice::from_ref(key))?.remove(0),
            )),
            other => other.clone(),
        },
        ..Table::default()
    };
    for (field, scalar) in model.scalars() {
        let context = |e: String| format!("{what}.{field}: {e}");
        let sequence = match &scalar.default {
            Some(DefaultValue::Sequence {
                name: seq,
                start,
                step,
            }) => {
                let seq = seq
                    .clone()
                    .unwrap_or_else(|| format!("{}_{}_seq", model.table, scalar.column));
                Some(((model.namespace.clone(), seq), *start, *step))
            }
            _ => None,
        };
        let default = match &sequence {
            Some((seq, _, _)) => Some(format!("nextval({}::regclass)", literal(&qualified(seq)))),
            None => scalar
                .default
                .as_ref()
                .map(default_sql)
                .transpose()
                .map_err(context)?,
        };
        table.columns.push(Column {
            name: scalar.column.clone(),
            ty: column_type(scalar).map_err(context)?,
            nullable: scalar.nullable,
            noted: sequence.is_some() || matches!(scalar.default, Some(DefaultValue::Sql(_))),
            default,
            was: scalar.was.clone(),
            sequence,
            generated: false,
        });
    }
    // `@@generated`: columns the database computes and the model does not expose.
    for g in &model.generated {
        table.columns.push(Column {
            name: g.column.clone(),
            ty: g.ty.clone(),
            nullable: true,
            default: Some(g.sql.clone()),
            was: None,
            noted: true,
            sequence: None,
            generated: true,
        });
    }
    // `@@search(stored: …)`: the weighted document as a stored generated column. PostgreSQL
    // rewrites the expression, so its text travels as the column's comment.
    for search in &model.search {
        if let Some(column) = &search.stored {
            table.columns.push(Column {
                name: column.clone(),
                ty: "tsvector".into(),
                nullable: true,
                default: Some(search_expression(model, search)?.1),
                was: None,
                noted: true,
                sequence: None,
                generated: true,
            });
        }
    }
    let mut foreign_key = |own: Vec<String>, parent: &Model, parent_columns, action| {
        let key = ForeignKey {
            name: format!("{name}_{}_fkey", own.join("_")),
            columns: own,
            parent: (parent.namespace.clone(), parent.table.clone()),
            parent_columns,
            on_delete: on_delete(action),
        };
        if !table.foreign_keys.contains(&key) {
            table.foreign_keys.push(key);
        }
    };
    for (_, r) in model.relations().filter(|(_, r)| r.owns_key()) {
        let parent = target(&r.model)?;
        foreign_key(
            columns(model, &r.fields)?,
            parent,
            columns(parent, &r.references)?,
            r.on_delete,
        );
    }
    if let Some(edge) = &model.edge {
        for (model_name, fields) in [
            (&edge.from_model, &edge.from_fields),
            (&edge.to_model, &edge.to_fields),
        ] {
            let parent = target(model_name)?;
            foreign_key(
                columns(model, fields)?,
                parent,
                columns(parent, &parent.primary_key)?,
                edge.on_delete,
            );
        }
    }
    // A declared `type` is checked by the database: a row whose
    // JSON does not have the declared shape is refused whoever writes it.
    let shapes = model
        .scalars()
        .filter(|(_, s)| s.ty.is_composite())
        .map(|(_, s)| {
            let (column, path) = (ident(&s.column), shape(schema, &s.ty, s.nullable, "$")?);
            Ok(format!(
                "{column} IS NULL OR coalesce({column} @@ {}::jsonpath, false)",
                literal(&path)
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    for check in model.checks.iter().chain(&shapes) {
        table.checks.push(Check {
            name: format!("{name}_chk_{}", hash(check)),
            expr: check.clone(),
        });
    }
    let mut index = |index_name: String, unique, def| {
        let index = Index {
            unique,
            def,
            constraint: false,
        };
        match table.indexes.insert(index_name.clone(), index) {
            Some(_) => Err(format!("{what}: index name {index_name} is used twice")),
            None => Ok(()),
        }
    };
    for unique in &model.unique {
        let unique = columns(model, unique)?;
        index(
            format!("{name}_{}_key", unique.join("_")),
            true,
            idents(&unique),
        )?;
    }
    for i in &model.indexes {
        index(i.name.clone(), i.unique, index_def(model, i)?)?;
    }
    for i in &model.json_indexes {
        let column = &model.scalar(&i.field).ok_or_else(missing)?.column;
        let def = format!(
            "USING btree ((JSON_VALUE({}, {} RETURNING {})))",
            ident(column),
            literal(&i.path),
            pg_type(&i.ty)?
        );
        index(i.name.clone(), false, def)?;
    }
    for i in &model.vector_indexes {
        let column = &model.scalar(&i.field).ok_or_else(missing)?.column;
        let ops = match i.metric.as_str() {
            "l2" => "vector_l2_ops",
            "ip" => "vector_ip_ops",
            _ => "vector_cosine_ops",
        };
        let mut def = format!("USING hnsw ({} {ops})", ident(column));
        if let Some(p) = &i.predicate {
            def += &format!(" WHERE ({p})");
        }
        index(i.name.clone(), false, def)?;
    }
    for search in &model.search {
        index(search.name.clone(), false, search_def(model, search)?)?;
    }
    Ok(table)
}

/// The PostgreSQL objects a schema file describes.
/// The parts of a schema that are pushed to PostgreSQL, one per `postgresql` datasource, each
/// with the models placed in it (`Schema::narrow`). `only` names one datasource. A schema with
/// no datasource is one part, itself; a redis datasource has no tables and is no part.
pub fn parts(schema: &Schema, only: Option<&str>) -> Result<Vec<Schema>> {
    schema.validate().map_err(|e| e.to_string())?;
    if let Some(name) = only {
        return match schema.datasources.iter().find(|d| d.name == name) {
            Some(d) if d.provider == udb_schema::Provider::Postgresql => {
                Ok(vec![schema.narrow(name)])
            }
            Some(d) => Err(format!(
                "datasource `{name}` is {}: its models are keys, so this command has nothing to do for it; `udb push` and `udb diff` cover it",
                d.provider
            )),
            None => Err(format!("the schema declares no datasource `{name}`")),
        };
    }
    if schema.datasources.is_empty() {
        return Ok(vec![schema.clone()]);
    }
    Ok(schema
        .datasources
        .iter()
        .filter(|d| d.provider == udb_schema::Provider::Postgresql)
        .map(|d| schema.narrow(&d.name))
        .collect())
}

pub fn desired(schema: &Schema) -> Result<State> {
    desired_for(schema, None)
}

/// The schema a tenant's tables live in: `t_<tenant>`.
pub fn tenant_schema(tenant: &str) -> Result<String> {
    let valid = (1..=40).contains(&tenant.len())
        && tenant.starts_with(|c: char| c.is_ascii_lowercase())
        && tenant
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    match valid {
        true => Ok(format!("t_{tenant}")),
        false => Err(format!(
            "tenant `{tenant}`: use 1 to 40 lowercase letters, digits and underscores, starting with a letter"
        )),
    }
}

/// The PostgreSQL objects a schema file describes for one tenant: the shared tables, and the
/// `@@tenant` tables in that tenant's schema. Without a tenant, only the shared tables.
pub fn desired_for(schema: &Schema, tenant: Option<&str>) -> Result<State> {
    schema.validate().map_err(|e| e.to_string())?;
    if let Some(d) = schema
        .datasources
        .iter()
        .find(|d| d.provider != udb_schema::Provider::Postgresql)
    {
        return Err(format!(
            "datasource `{}` is {}, not PostgreSQL: take the PostgreSQL part of the schema with `parts`",
            d.name, d.provider
        ));
    }
    if schema.datasources.len() > 1 {
        return Err("the schema has several datasources: take one with `parts`".into());
    }
    let tenant = tenant.map(tenant_schema).transpose()?;
    // Tenant models placed in the tenant's schema, or left out, so keys between them follow.
    let mut placed = schema.clone();
    placed.models.retain(|m| !m.tenant || tenant.is_some());
    for m in placed.models.iter_mut().filter(|m| m.tenant) {
        m.namespace = tenant.clone().unwrap_or_default();
    }
    let mut state = State {
        tenant_tables: schema
            .models
            .iter()
            .filter(|m| m.tenant)
            .map(|m| m.table.clone())
            .collect(),
        ..State::default()
    };
    for e in &schema.enums {
        state.enums.insert(e.name.clone(), e.values.clone());
    }
    for model in &placed.models {
        state.schemas.insert(model.namespace.clone());
        let name = (model.namespace.clone(), model.table.clone());
        if [LEDGER, HISTORY, OUTBOX, OUTBOX_COUNTER].contains(&name.1.as_str()) {
            return Err(format!("{} is reserved for what udb records", name.1));
        }
        state.tables.insert(name, table(&placed, model)?);
    }
    // The redis writes of this database's actions wait in a table of its own.
    if !schema.action_models.is_empty() {
        let name = ("public".to_string(), OUTBOX.to_string());
        state.schemas.insert(name.0.clone());
        state.tables.insert(name, table(&placed, &outbox()?)?);
        if !schema.outbox_counters.is_empty() {
            let name = ("public".to_string(), OUTBOX_COUNTER.to_string());
            state
                .tables
                .insert(name, table(&placed, &outbox_counter()?)?);
        }
    }
    let vector = |c: &Column| c.ty.starts_with("vector(");
    if state.tables.values().flat_map(|t| &t.columns).any(vector) {
        state.extensions.insert("vector".into());
    }
    if state.tables.values().any(|t| t.shard.is_some()) {
        state.extensions.insert("citus".into());
    }
    for routine in &schema.routines {
        if routine.name.len() > MAX_IDENT {
            return Err(format!(
                "name {} is longer than PostgreSQL's {MAX_IDENT} bytes",
                routine.name
            ));
        }
        let compiled = logic::compile(schema, routine)?;
        state
            .extensions
            .extend(compiled.extensions.iter().map(|e| e.to_string()));
        if let Some((on, create)) = compiled.trigger {
            let table = state
                .tables
                .get_mut(&on)
                .ok_or_else(|| format!("{}: unknown table", routine.name))?;
            table
                .triggers
                .insert(routine.name.clone(), (hash(&create), create));
        }
        let default_of = |m: &Model| {
            m.scalars()
                .any(|(_, s)| s.default == Some(DefaultValue::Call(routine.name.clone())))
        };
        let function = Function {
            kind: compiled.kind,
            args: compiled.args,
            signature: compiled.signature,
            definition: hash(&compiled.create),
            create: compiled.create,
            early: schema.models.iter().any(default_of),
            rows: compiled.rows,
            raw: false,
        };
        state.functions.insert(routine.name.clone(), function);
    }
    // `sql` blocks, as written. A function or procedure joins the managed ones by name; a
    // trigger, its table's.
    for raw in &schema.sql {
        match raw.kind {
            udb_schema::RawKind::Trigger => {
                let (namespace, table) = raw.table.clone().unwrap_or_default();
                let on = (namespace.unwrap_or_else(|| "public".into()), table);
                let table = state.tables.get_mut(&on).ok_or_else(|| {
                    format!(
                        "sql trigger {}: no table {} in the schema",
                        raw.name,
                        qualified(&on)
                    )
                })?;
                table
                    .triggers
                    .insert(raw.name.clone(), (hash(&raw.text), raw.text.clone()));
            }
            kind => {
                if state.functions.contains_key(&raw.name) {
                    return Err(format!("{}: made twice", raw.name));
                }
                let function = Function {
                    kind: if kind == udb_schema::RawKind::Procedure {
                        'p'
                    } else {
                        'f'
                    },
                    args: String::new(),
                    signature: hash(&raw.header),
                    definition: hash(&raw.text),
                    create: raw.text.clone(),
                    early: false,
                    rows: Vec::new(),
                    raw: true,
                };
                state.functions.insert(raw.name.clone(), function);
            }
        }
    }
    // `@updatedAt`: one trigger per table sets every such column to now() before an update.
    for model in &placed.models {
        let touched: Vec<&str> = (model.scalars())
            .filter(|(_, s)| s.updated_at)
            .map(|(_, s)| s.column.as_str())
            .collect();
        if touched.is_empty() {
            continue;
        }
        let on = (model.namespace.clone(), model.table.clone());
        let name = match model.namespace.as_str() {
            "public" => format!("{}_touch", model.table),
            ns => format!("{ns}_{}_touch", model.table),
        };
        let sets: String = touched
            .iter()
            .map(|c| format!("  NEW.{} := now();\n", ident(c)))
            .collect();
        let source = format!("\nBEGIN\n{sets}  RETURN NEW;\nEND\n");
        let tag = logic::tag(&source);
        let function = qualified(&("public".into(), name.clone()));
        let create = format!(
            "CREATE OR REPLACE FUNCTION {function}() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS {tag}{source}{tag}"
        );
        let trigger = format!(
            "CREATE TRIGGER {} BEFORE UPDATE ON {} FOR EACH ROW EXECUTE FUNCTION {function}()",
            ident(&name),
            qualified(&on)
        );
        if state.functions.contains_key(&name) {
            return Err(format!(
                "{name}: a routine has the name `@updatedAt` gives {}'s trigger",
                model.name
            ));
        }
        if let Some(table) = state.tables.get_mut(&on) {
            table
                .triggers
                .insert(name.clone(), (hash(&trigger), trigger));
        }
        let function = Function {
            kind: 't',
            args: String::new(),
            signature: hash("t()trigger"),
            definition: hash(&create),
            create,
            early: false,
            rows: Vec::new(),
            raw: false,
        };
        state.functions.insert(name, function);
    }
    // Index names share one namespace per schema.
    let mut seen = BTreeSet::new();
    for ((namespace, table_name), table) in &state.tables {
        let names = [table_name]
            .into_iter()
            .chain(table.columns.iter().map(|c| &c.name))
            .chain(table.foreign_keys.iter().map(|f| &f.name))
            .chain(table.checks.iter().map(|c| &c.name))
            .chain(table.indexes.keys());
        for name in names {
            if name.len() > MAX_IDENT {
                return Err(format!(
                    "name {name} is longer than PostgreSQL's {MAX_IDENT} bytes"
                ));
            }
        }
        for index in table.indexes.keys() {
            if !seen.insert((namespace, index)) {
                return Err(format!(
                    "index name {index} is used twice in schema {namespace}"
                ));
            }
        }
    }
    // With `rules "client"` the database enforces nothing: no roles, privileges or policies,
    // and push removes the ones it made before.
    let rules = placed.datasource().map(|d| d.rules).unwrap_or_default();
    if rules.database() {
        state.access = access::desired(&placed)?;
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(source: &str) -> Result<State> {
        desired(&udb_schema::parse(source).map_err(|e| e.to_string())?)
    }

    /// PostgreSQL is pushed only the models of a postgresql datasource: a redis one has no
    /// tables, and a schema of several is never pushed whole to one database.
    #[test]
    fn only_the_models_of_a_postgresql_datasource_become_tables() {
        let source = include_str!("../../../clients/typescript/test/kv/cache.udb");
        let schema = udb_schema::parse(source).unwrap();
        let parts = parts(&schema, None).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].datasource().unwrap().name, "main");
        let state = desired(&parts[0]).unwrap();
        let tables: Vec<&str> = state
            .tables
            .keys()
            .map(|(_, table)| table.as_str())
            .collect();
        assert_eq!(tables, ["Customer"]);
        assert_eq!(super::parts(&schema, Some("main")).unwrap(), parts);

        let whole = desired(&schema).unwrap_err();
        assert!(whole.contains("datasource `cache` is redis"), "{whole}");
        let redis = desired(&schema.narrow("cache")).unwrap_err();
        assert!(redis.contains("datasource `cache` is redis"), "{redis}");

        // An action over both is one jsonb function of the postgresql part, which queues the
        // redis write instead of making it.
        let action = "action hit(id: Int) {\n  let c = one(Customer where Customer.id == id)\n  set Counter { id: c.id, hits: 1 }\n}\n";
        let schema = udb_schema::parse(&format!("{source}\n{action}")).unwrap();
        let state = desired(&schema.narrow("main")).unwrap();
        let function = &state.functions["hit"];
        assert_eq!(function.kind, 'f');
        assert!(
            function.create.contains("RETURNS jsonb"),
            "{}",
            function.create
        );
        assert!(
            function
                .create
                .contains("INSERT INTO \"public\".\"_udb_outbox\" (\"id\", \"v\", \"op\", \"attempts\", \"at\") VALUES (gen_random_uuid(), (extract(epoch FROM clock_timestamp()) * 1000000)::bigint * 1000 + _udb_n, jsonb_build_object('source', 'cache', 'model', 'Counter', 'k', "),
            "{}",
            function.create
        );
        // The write waits in a table pushed with the action; redis's own model is no table.
        let tables: Vec<&str> = state.tables.keys().map(|(_, t)| t.as_str()).collect();
        assert_eq!(tables, ["Customer", "_udb_outbox"]);
        let plain = udb_schema::parse(&format!(
            "{source}\naction see(id: Int): Int {{\n  return count(Customer where Customer.id == id)\n}}\n"
        ))
        .unwrap();
        let plain = desired(&plain.narrow("main")).unwrap();
        assert!(!plain.tables.keys().any(|(_, t)| t == OUTBOX));
        let named = super::parts(&schema, Some("cache")).unwrap_err();
        assert!(named.contains("its models are keys"), "{named}");
        let missing = super::parts(&schema, Some("archive")).unwrap_err();
        assert!(missing.contains("no datasource `archive`"), "{missing}");

        // A schema without a datasource is one part, itself, as before.
        let plain = udb_schema::parse("model A {\n  id Int @id\n}\n").unwrap();
        assert_eq!(super::parts(&plain, None).unwrap(), [plain]);
    }

    #[test]
    fn shop_demo_lowers_to_postgres_types_keys_and_expression_indexes() {
        let shop = include_str!("../tests/fixtures/shop.udb");
        let state = state(shop).unwrap();
        assert!(state.tables[&("public".to_string(), "carts".to_string())].unlogged);
        let products = &state.tables[&("public".to_string(), "products".to_string())];
        let column = |name: &str| products.columns.iter().find(|c| c.name == name).unwrap();
        assert_eq!(column("price").ty, "numeric(10,2)");
        assert_eq!(column("attributes").ty, "jsonb");
        assert_eq!(products.primary_key, ["id"]);
        let key = &products.foreign_keys[0];
        assert_eq!(
            (key.columns.as_slice(), key.on_delete),
            (&["category_id".to_string()][..], 'r')
        );
        assert_eq!(
            products.indexes["products_category"].def,
            "(\"category_id\")"
        );
        assert_eq!(
            products.indexes["products_weight"].def,
            "USING btree ((JSON_VALUE(\"attributes\", '$.weight_g' RETURNING bigint)))"
        );
        assert!(products.checks.iter().any(|c| c.expr == "price >= 0"));
        assert!(state.enums.contains_key("OrderStatus"));
    }

    #[test]
    fn shaped_indexes_lower_to_method_opclass_and_condition() {
        let file = "model T {\n  id Int @id\n  state Text\n  tags Text[]\n  email Text\n  @@map(\"t\")\n  @@index([state], name: \"t_active\", unique: true, where: \"state = 'active'\")\n  @@index([tags], name: \"t_tags\", type: Gin, ops: [tags: \"array_ops\"])\n  @@index(expressions: [\"lower(email)\"], name: \"t_email\")\n}";
        let state = state(file).unwrap();
        let t = &state.tables[&("public".to_string(), "t".to_string())];
        assert_eq!(
            t.indexes["t_active"].def,
            "USING btree (\"state\") WHERE (state = 'active')"
        );
        assert!(t.indexes["t_active"].unique);
        assert_eq!(
            t.indexes["t_tags"].def,
            "USING gin (\"tags\" \"array_ops\")"
        );
        assert_eq!(t.indexes["t_email"].def, "USING btree ((lower(email)))");
        // Each is read back by its comment: none of them is a plain column list.
        assert!(t.indexes.values().all(|i| i.is_expression()));
    }

    #[test]
    fn storage_types_lower_to_narrow_columns() {
        let file = "model T {\n  id Int @id @db(Int32)\n  small Int @db(Int16)\n  ratio Float @db(Float32)\n  at Timestamp(3) @db(NoTimeZone)\n  plain Timestamp @db(NoTimeZone)\n  counts Int[] @db(Int32)\n  @@map(\"t\")\n}";
        let state = state(file).unwrap();
        let t = &state.tables[&("public".to_string(), "t".to_string())];
        let ty = |n: &str| t.columns.iter().find(|c| c.name == n).unwrap().ty.clone();
        assert_eq!(ty("id"), "integer");
        assert_eq!(ty("small"), "smallint");
        assert_eq!(ty("ratio"), "real");
        assert_eq!(ty("at"), "timestamp(3) without time zone");
        assert_eq!(ty("plain"), "timestamp without time zone");
        assert_eq!(ty("counts"), "integer[]");
    }

    #[test]
    fn constructs_postgres_cannot_honor_are_rejected() {
        let file = "model Doc {\n  id Int @id\n  body File\n}";
        assert!(state(file).unwrap_err().contains("File"));
        let bm25 = "model Doc {\n  id Int @id\n  body Text\n  @@search(name: \"doc_text\", fields: [body], analyzer: \"english_v1\", k1: 2.0)\n}";
        assert!(state(bm25).unwrap_err().contains("BM25"));
    }

    #[test]
    fn search_weights_become_classes_and_defaults_compare_after_normalizing() {
        let source = "model Doc {\n  id Int @id\n  title Text\n  body Text\n  @@search(name: \"doc_text\", fields: [title: 2.0, body], analyzer: \"english_v1\")\n}";
        let state = state(source).unwrap();
        let def = &state.tables.values().next().unwrap().indexes["doc_text"].def;
        assert_eq!(
            def,
            "USING gin ((setweight(to_tsvector('english', coalesce(\"body\", '')), 'B') || \
             setweight(to_tsvector('english', coalesce(\"title\", '')), 'A')))"
        );
        assert_eq!(normal_default("'pending'::\"OrderStatus\""), "pending");
        assert_eq!(normal_default("'pending'"), "pending");
        assert_eq!(normal_default("now()"), "now()");
        assert_eq!(normal_default("0"), "0");
    }
}
