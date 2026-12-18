//! Generates a typed, async Rust client as a crate: one module per datasource, over
//! tokio-postgres and deadpool-postgres for PostgreSQL and redis-rs for Redis, on Tokio.
//! `src/lib.rs` and the datasource modules are rewritten on every run; `Cargo.toml` and the
//! runtime modules are written once and then the user's (see `udb_schema::owned`).
use crate::go::{table_ref, traverse_sql};
use crate::{Result, ident, pg_type, qualified, search_parts};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use udb_schema::logic::{Returns, Routine, RoutineKind};
use udb_schema::owned::File;
use udb_schema::{Arity, Model, Provider, RulesAt, Schema, Shard, Type};

pub const MARKER: &str = "// @generated";
const RUNTIME: &str = include_str!("runtime.rs");
const RUNTIME_KV: &str = include_str!("runtime_kv.rs");

/// Words Rust keeps for itself. All but the last four may still name a field as `r#word`.
const KEYWORDS: [&str; 52] = [
    "as", "break", "const", "continue", "else", "enum", "extern", "false", "fn", "for", "if",
    "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static",
    "struct", "trait", "true", "type", "unsafe", "use", "where", "while", "async", "await", "dyn",
    "gen", "abstract", "become", "box", "do", "final", "macro", "override", "priv", "typeof",
    "unsized", "virtual", "yield", "try", "crate", "self", "super", "Self",
];

/// A Rust string literal.
fn lit(text: &str) -> String {
    format!("{text:?}")
}

/// `customerId` as `customer_id`, `URLPath` as `url_path`.
fn snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        let after_lower = i > 0 && (chars[i - 1].is_lowercase() || chars[i - 1].is_ascii_digit());
        let before_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
        let after_upper = i > 0 && chars[i - 1].is_uppercase();
        if c.is_uppercase() && (after_lower || (after_upper && before_lower)) {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// A field, parameter or method name: snake case, and usable where Rust has the word.
fn field_ident(name: &str) -> String {
    let name = snake(name);
    match KEYWORDS.iter().position(|k| *k == name) {
        Some(at) if at >= KEYWORDS.len() - 4 => format!("{name}_"),
        Some(_) => format!("r#{name}"),
        None => name,
    }
}

/// A type name: the schema name with its first letter in upper case.
fn exported(name: &str) -> String {
    let mut chars = name.chars();
    (chars.next())
        .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

/// An enum value as a variant: `in_progress` and `IN_PROGRESS` are `InProgress`.
fn variant(value: &str) -> String {
    let shouting = !value.chars().any(|c| c.is_lowercase());
    value
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| match shouting {
            true => exported(&word.to_lowercase()),
            false => exported(word),
        })
        .collect()
}

/// Refuses two schema names that would be one Rust name.
fn distinct<'a>(what: &str, names: impl IntoIterator<Item = (&'a str, String)>) -> Result<()> {
    let mut seen = std::collections::BTreeMap::new();
    for (schema, rust) in names {
        if let Some(other) = seen.insert(rust.clone(), schema) {
            return Err(format!(
                "{what}: `{other}` and `{schema}` are both `{rust}` in Rust; rename one"
            ));
        }
    }
    Ok(())
}

/// The module a datasource's client is written as.
fn module_name(part: &Schema) -> Result<String> {
    let name = part.datasource().map_or("db".into(), |d| snake(&d.name));
    if KEYWORDS.contains(&name.as_str())
        || ["runtime", "runtime_kv", "lib"].contains(&name.as_str())
    {
        return Err(format!(
            "datasource {name}: the Rust client cannot have a module of that name; rename it"
        ));
    }
    Ok(name)
}

fn is_redis(part: &Schema) -> bool {
    part.datasource()
        .is_some_and(|d| d.provider == Provider::Redis)
}

/// The innermost element type of a list, or the type itself.
fn element(ty: &Type) -> &Type {
    match ty {
        Type::Array(inner) => element(inner),
        other => other,
    }
}

/// Whether a column holds JSON of a declared type: PostgreSQL stores it as `jsonb`.
fn declared(ty: &Type) -> bool {
    matches!(element(ty), Type::Composite(_))
}

/// The Rust type of a value.
fn rust_type(ty: &Type) -> Result<String> {
    Ok(match ty {
        Type::Bool => "bool".into(),
        Type::Int => "i64".into(),
        Type::Float => "f64".into(),
        Type::Text | Type::Varchar(_) => "String".into(),
        Type::Uuid => "::uuid::Uuid".into(),
        // rust_decimal holds 28 digits; a wider column is held as the digits PostgreSQL writes.
        Type::Decimal { precision, .. } if *precision > 28 => "rt::Numeric".into(),
        Type::Decimal { .. } => "rt::Decimal".into(),
        Type::Bytes => "Vec<u8>".into(),
        Type::Timestamp | Type::TimestampP(_) => "::chrono::DateTime<::chrono::Utc>".into(),
        Type::Date => "::chrono::NaiveDate".into(),
        Type::Time | Type::TimeP(_) => "::chrono::NaiveTime".into(),
        Type::Interval => "rt::Interval".into(),
        Type::Json => "::serde_json::Value".into(),
        Type::Enum(name) | Type::Composite(name) => exported(name),
        Type::Vector(_) => "rt::Vector".into(),
        // PostgreSQL arrays are rectangular: a list of lists is one of two dimensions.
        Type::Array(inner) if !declared(inner) => match &**inner {
            Type::Array(deeper) if matches!(**deeper, Type::Array(_)) => {
                return Err(
                    "a list of lists of lists is not held by the Rust client, except of a declared type"
                        .into(),
                );
            }
            Type::Array(element) => format!("rt::Lists<{}>", rust_type(element)?),
            element => format!("Vec<{}>", rust_type(element)?),
        },
        Type::Array(inner) => format!("Vec<{}>", rust_type(inner)?),
        Type::File => return Err("File fields have no Rust type".into()),
    })
}

/// The type a column travels as: a declared type inside `Json`.
fn wire_type(ty: &Type) -> Result<String> {
    let rust = rust_type(ty)?;
    Ok(match declared(ty) {
        true => format!("rt::Json<{rust}>"),
        false => rust,
    })
}

/// Whether a value of the type is passed to a call by value: it is `Copy`.
fn by_value(ty: &Type) -> bool {
    !matches!(
        ty,
        Type::Text
            | Type::Decimal {
                precision: 29..,
                ..
            }
            | Type::Varchar(_)
            | Type::Bytes
            | Type::Json
            | Type::Composite(_)
            | Type::Vector(_)
            | Type::Array(_)
            | Type::File
    )
}

/// Whether the type can be part of a key in this client: it has equality and a hash.
fn keyable(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool
            | Type::Int
            | Type::Text
            | Type::Varchar(_)
            | Type::Uuid
            | Type::Decimal { .. }
            | Type::Bytes
            | Type::Timestamp
            | Type::TimestampP(_)
            | Type::Date
            | Type::Time
            | Type::TimeP(_)
            | Type::Interval
            | Type::Enum(_)
    )
}

/// A PostgreSQL type as a cast names it; an enum with its schema, since a tenant's search
/// path need not hold `public` first.
fn cast(ty: &Type) -> Result<String> {
    match ty {
        Type::Enum(name) => Ok(qualified(&("public".to_string(), name.clone()))),
        other => pg_type(other),
    }
}

/// `cast`, for a column: with `@db(…)`, the storage type, so a time without zone is not moved
/// by the session's zone on its way in.
fn cast_column(scalar: &udb_schema::Scalar) -> Result<String> {
    match scalar.db {
        Some(_) => crate::column_type(scalar),
        None => cast(&scalar.ty),
    }
}

/// A parameter of a generated call: its declaration, and the argument it is sent as.
fn parameter(routine: &str, name: &str, ty: &Type, taken: &[&str]) -> Result<(String, String)> {
    let rust = field_ident(name);
    if taken.contains(&rust.as_str()) {
        return Err(format!(
            "{routine}: `{name}` cannot name a parameter in Rust; rename it"
        ));
    }
    let base = rust_type(ty).map_err(|e| format!("{routine}: `{name}`: {e}"))?;
    Ok(match ty {
        Type::Text | Type::Varchar(_) => (format!("{rust}: &str"), format!("&{rust}")),
        Type::Bytes => (format!("{rust}: &[u8]"), format!("&{rust}")),
        ty if declared(ty) => (format!("{rust}: &{base}"), format!("&rt::Json({rust})")),
        ty if by_value(ty) => (format!("{rust}: {base}"), format!("&{rust}")),
        _ => (format!("{rust}: &{base}"), format!("&{rust}")),
    })
}

/// The arguments of a statement as an array of `rt::Param`.
fn param_array(args: &[String]) -> String {
    match args.split_first() {
        None => "[]".into(),
        Some((first, rest)) => {
            let rest: String = rest.iter().map(|a| format!(", {a}")).collect();
            format!("[{first} as rt::Param{rest}]")
        }
    }
}

/// A model's key in Rust: its type, how a record gives it, and its parts of a `key` borrowed.
fn key_of(m: &Model) -> Result<(String, String, Vec<String>)> {
    let mut parts = Vec::new();
    for field in &m.primary_key {
        let scalar = m
            .scalar(field)
            .ok_or_else(|| format!("{}: unknown key field {field}", m.name))?;
        // A Float is a key by its value; it has no hash, so no relation runs over one.
        if !keyable(&scalar.ty) && scalar.ty != Type::Float {
            return Err(format!(
                "{}.{field}: a {} cannot be a key in the Rust client",
                m.name,
                udb_schema::type_name(&scalar.ty)
            ));
        }
        let get = match by_value(&scalar.ty) {
            true => format!("self.{}", field_ident(field)),
            false => format!("self.{}.clone()", field_ident(field)),
        };
        parts.push((rust_type(&scalar.ty)?, get));
    }
    Ok(match parts.as_slice() {
        [] => return Err(format!("{}: the Rust client needs a primary key", m.name)),
        [(ty, get)] => (ty.clone(), get.clone(), vec!["key".into()]),
        parts if parts.len() > 8 => {
            return Err(format!(
                "{}: a key of more than eight fields is not held by the Rust client",
                m.name
            ));
        }
        parts => {
            let types: Vec<&str> = parts.iter().map(|p| p.0.as_str()).collect();
            let gets: Vec<&str> = parts.iter().map(|p| p.1.as_str()).collect();
            (
                format!("({})", types.join(", ")),
                format!("({})", gets.join(", ")),
                (0..parts.len()).map(|i| format!("&key.{i}")).collect(),
            )
        }
    })
}

/// `#[serde(rename = …)]` when the Rust name differs from the schema's.
fn rename(schema: &str, rust: &str) -> String {
    match schema == rust {
        true => String::new(),
        false => format!("    #[serde(rename = {})]\n", lit(schema)),
    }
}

/// The enums and declared types of a PostgreSQL part.
fn types(schema: &Schema, w: &mut String) -> Result<()> {
    for e in &schema.enums {
        distinct(
            &format!("enum {}", e.name),
            e.values.iter().map(|v| (v.as_str(), variant(v))),
        )?;
        let _ = writeln!(w, "rt::pg_enum! {{\n    {} {{", exported(&e.name));
        for value in &e.values {
            let name = variant(value);
            if name.is_empty() || name == "Self" || name.starts_with(|c: char| c.is_ascii_digit()) {
                return Err(format!(
                    "enum {}: `{value}` cannot name a variant in Rust; rename it",
                    e.name
                ));
            }
            let _ = writeln!(w, "        {name} = {},", lit(value));
        }
        w.push_str("    }\n}\n\n");
    }
    // Declared types are JSON objects; a nullable member may be absent.
    for t in &schema.types {
        let labels = t.fields.iter().chain(&t.extra);
        distinct(
            &format!("type {}", t.name),
            labels.map(|f| (f.name.as_str(), field_ident(&f.name))),
        )?;
        let _ = writeln!(
            w,
            "#[derive(Debug, Clone, PartialEq, ::serde::Serialize, ::serde::Deserialize)]\npub struct {} {{",
            exported(&t.name)
        );
        for f in &t.fields {
            let context = |e: String| format!("type {}.{}: {e}", t.name, f.name);
            let (rust, ty) = (field_ident(&f.name), rust_type(&f.ty).map_err(context)?);
            w.push_str(&rename(&f.name, &rust));
            let _ = match f.nullable {
                true => writeln!(
                    w,
                    "    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub {rust}: Option<{ty}>,"
                ),
                false => writeln!(w, "    pub {rust}: {ty},"),
            };
        }
        // `[key] T`: the other keys go in a map beside the declared members.
        if let Some(extra) = &t.extra {
            let value = match extra.nullable {
                true => format!("Option<{}>", rust_type(&extra.ty)?),
                false => rust_type(&extra.ty)?,
            };
            let _ = writeln!(
                w,
                "    /// Keys beyond the declared ones.\n    #[serde(flatten)]\n    pub {}: ::std::collections::BTreeMap<String, {value}>,",
                field_ident(&extra.name)
            );
        }
        w.push_str("}\n\n");
    }
    Ok(())
}

/// One model: its record, its create input, its columns and what the runtime needs of it.
fn model(schema: &Schema, m: &Model, w: &mut String) -> Result<()> {
    let name = exported(&m.name);
    let scalars = m.scalars().map(|(field, _)| field);
    let all = scalars.chain(m.relations().map(|(field, _)| field));
    distinct(
        &format!("model {}", m.name),
        all.map(|f| (f, field_ident(f))),
    )?;
    let (mut record, mut create, mut cols) = (String::new(), String::new(), String::new());
    let (mut read, mut insert, mut empty) = (String::new(), String::new(), String::new());
    let (mut new_params, mut new_fields) = (Vec::new(), String::new());
    let mut columns = Vec::new();
    for (i, (field, s)) in m.scalars().enumerate() {
        let context = |e: String| format!("{}.{field}: {e}", m.name);
        let (rust, base) = (field_ident(field), rust_type(&s.ty).map_err(context)?);
        let wire = wire_type(&s.ty).map_err(context)?;
        let column = ident(&s.column);
        let stored = match s.nullable {
            true => format!("Option<{base}>"),
            false => base.clone(),
        };
        record.push_str(&rename(field, &rust));
        let _ = writeln!(record, "    pub {rust}: {stored},");
        let at = match i {
            0 => "at".to_string(),
            i => format!("at + {i}"),
        };
        let _ = match (declared(&s.ty), s.nullable) {
            (false, _) => writeln!(read, "            {rust}: row.try_get({at})?,"),
            (true, false) => writeln!(
                read,
                "            {rust}: row.try_get::<_, {wire}>({at})?.0,"
            ),
            (true, true) => writeln!(
                read,
                "            {rust}: row.try_get::<_, Option<{wire}>>({at})?.map(|found| found.0),"
            ),
        };
        let _ = writeln!(
            cols,
            "    pub const {}: rt::Col<{wire}> = rt::Col::new({});",
            snake(field).to_uppercase(),
            lit(&column)
        );
        let boxed = match declared(&s.ty) {
            true => "Box::new(rt::Json(value))",
            false => "Box::new(value)",
        };
        if s.nullable || s.default.is_some() {
            // None leaves the column to its default, or NULL without one.
            let _ = writeln!(create, "    pub {rust}: Option<{base}>,");
            let _ = writeln!(
                insert,
                "        if let Some(value) = input.{rust} {{\n            columns.push({});\n            args.push({boxed});\n        }}",
                lit(&column)
            );
            let _ = writeln!(new_fields, "            {rust}: None,");
        } else {
            let _ = writeln!(create, "    pub {rust}: {base},");
            let _ = writeln!(
                insert,
                "        columns.push({});\n        args.push({});",
                lit(&column),
                boxed.replace("value", &format!("input.{rust}"))
            );
            new_params.push(format!("{rust}: impl Into<{base}>"));
            let _ = writeln!(new_fields, "            {rust}: {rust}.into(),");
        }
        columns.push(column);
    }
    // Each relation is a field that a `load_…` method fills.
    for (field, r) in m.relations() {
        let target = exported(&r.model);
        let rust = field_ident(field);
        let many = !r.owns_key() && r.arity == Arity::Many;
        let loader = format!("load_{}_{}", snake(&m.name), snake(field));
        let _ = match many {
            true => writeln!(
                record,
                "    /// Filled by `Db::{loader}`, never by a query.\n    #[serde(default, skip_serializing_if = \"Vec::is_empty\")]\n{}    pub {rust}: Vec<{target}>,",
                rename(field, &rust)
            ),
            false => writeln!(
                record,
                "    /// Filled by `Db::{loader}`, never by a query.\n    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n{}    pub {rust}: Option<Box<{target}>>,",
                rename(field, &rust)
            ),
        };
        let _ = match many {
            true => writeln!(empty, "            {rust}: Vec::new(),"),
            false => writeln!(empty, "            {rust}: None,"),
        };
    }
    let (key_type, key_get, _) = key_of(m)?;
    let key_columns = m.columns(&m.primary_key).unwrap_or_default();
    let key_columns: Vec<String> = key_columns.iter().map(|c| ident(c)).collect();
    let (table, list) = (table_ref(m), columns.join(", "));
    let select = format!("SELECT {list} FROM {table}");
    let by_key: Vec<String> = (key_columns.iter().enumerate())
        .map(|(i, c)| format!("{c} = ${}", i + 1))
        .collect();
    let mut search = String::new();
    for s in &m.search {
        let (config, document, weights) = search_parts(m, s)?;
        // ts_rank takes weights in D, C, B, A order, each at most 1.
        let scale: Vec<String> = (0..4)
            .rev()
            .map(|i| (weights.get(i).unwrap_or(&0.0) / weights[0]).to_string())
            .collect();
        let _ = writeln!(
            search,
            "        rt::SearchIndex {{\n            name: {},\n            document: {},\n            config: {},\n            weights: {},\n        }},",
            lit(&s.name),
            lit(&document),
            lit(&config),
            lit(&format!("{{{}}}", scale.join(",")))
        );
    }
    let _ = writeln!(
        w,
        "#[derive(Debug, Clone, PartialEq, ::serde::Serialize, ::serde::Deserialize)]\npub struct {name} {{\n{record}}}\n"
    );
    let _ = writeln!(
        w,
        "/// The input of `create` for {name}. A `None` field takes the column's default, or NULL.\n#[derive(Debug, Clone)]\npub struct {name}Create {{\n{create}}}\n\nimpl {name}Create {{\n    /// An input with the required fields; set the others on the result.\n    #[allow(clippy::new_without_default, clippy::too_many_arguments)]\n    pub fn new({}) -> Self {{\n        {name}Create {{\n{new_fields}        }}\n    }}\n}}\n",
        new_params.join(", ")
    );
    let _ = writeln!(
        w,
        "/// {name}'s columns, for conditions, ordering and updates.\npub mod {} {{\n    #[allow(unused_imports)]\n    use super::*;\n{cols}}}\n",
        snake(&m.name)
    );
    let _ = writeln!(
        w,
        "impl rt::Model for {name} {{\n    type Create = {name}Create;\n    type Key = {key_type};\n    const NAME: &'static str = {};\n    const TABLE: &'static str = {};\n    const COLUMNS: &'static str = {};\n    const KEY: &'static [&'static str] = &[{}];\n    const SELECT: &'static str = {};\n    const FIND_ONE: &'static str = {};",
        lit(&m.name),
        lit(&table),
        lit(&list),
        key_columns
            .iter()
            .map(|c| lit(c))
            .collect::<Vec<_>>()
            .join(", "),
        lit(&select),
        lit(&format!("{select} WHERE {}", by_key.join(" AND "))),
    );
    if !search.is_empty() {
        let _ = writeln!(
            w,
            "    const SEARCH: &'static [rt::SearchIndex] = &[\n{search}    ];"
        );
    }
    // A mirror is read here and written where it is published.
    if schema.mirrors.contains(&m.name) {
        w.push_str("    const MIRROR: bool = true;\n");
    }
    // A MemoryOnly table is unlogged: a standby does not have it, so it is read on the primary.
    if m.storage == udb_schema::StoragePolicy::MemoryOnly {
        w.push_str("    const ROUTED: bool = false;\n");
    }
    // Spread over Citus nodes by a key: a client limited by `shard` adds key = value.
    if let Some(Shard::Key(key)) = &m.shard {
        let column = m.scalar(key).ok_or("@@shard: no such field")?;
        let _ = writeln!(
            w,
            "    const SHARD: Option<&'static str> = Some({});",
            lit(&ident(&column.column))
        );
    }
    let _ = writeln!(
        w,
        "\n    fn from_row(row: &rt::Row, at: usize) -> rt::Result<Self> {{\n        Ok({name} {{\n{read}{empty}        }})\n    }}\n\n    fn insert(input: {name}Create, columns: &mut Vec<&'static str>, args: &mut Vec<rt::Arg>) {{\n{insert}    }}\n\n    fn key(&self) -> {key_type} {{\n        {key_get}\n    }}\n}}\n"
    );
    Ok(())
}

/// For each relation of a model: a `load_…` method that fills its field on many records
/// with one query, and a `where_…` condition over the related records.
fn relations(schema: &Schema, m: &Model, methods: &mut String, free: &mut String) -> Result<()> {
    let name = exported(&m.name);
    for (field, r) in m.relations() {
        let missing = || format!("{}.{field}: refers to an undeclared field", m.name);
        let target = schema.model(&r.model).ok_or_else(missing)?;
        // The side that lists fields owns the key; the other side reads its owner's.
        let (local, remote, many) = if r.owns_key() {
            (r.fields.clone(), r.references.clone(), false)
        } else {
            let (_, owner) = schema.owner(m, r).ok_or_else(missing)?;
            (
                owner.references.clone(),
                owner.fields.clone(),
                r.arity == Arity::Many,
            )
        };
        if local.len() > 8 {
            return Err(format!(
                "{}.{field}: a relation over more than eight fields is not held by the Rust client",
                m.name
            ));
        }
        let columns = |model: &Model, fields: &[String]| -> Result<Vec<String>> {
            let columns = model.columns(fields).ok_or_else(missing)?;
            Ok(columns.iter().map(|c| ident(c)).collect())
        };
        // The key of a record as a tuple; None when a nullable part is NULL.
        let key = |model: &Model, fields: &[String], var: &str| -> Result<String> {
            let mut parts = String::new();
            for f in fields {
                let scalar = model.scalar(f).ok_or_else(missing)?;
                if !keyable(&scalar.ty) {
                    return Err(format!(
                        "{}.{field}: a relation over a {} is not held by the Rust client",
                        m.name,
                        udb_schema::type_name(&scalar.ty)
                    ));
                }
                let _ = write!(parts, "{var}.{}.clone()", field_ident(f));
                parts.push_str(if scalar.nullable { "?, " } else { ", " });
            }
            Ok(format!("Some(({parts}))"))
        };
        let (rust, other) = (field_ident(field), exported(&target.name));
        let (local_columns, remote_columns) = (columns(m, &local)?, columns(target, &remote)?);
        let arrays: Vec<String> = (remote.iter().enumerate())
            .map(|(i, f)| {
                let scalar = target.scalar(f).ok_or_else(missing)?;
                Ok(format!("${}::{}[]", i + 1, cast_column(scalar)?))
            })
            .collect::<Result<_>>()?;
        let target_key = target.columns(&target.primary_key).unwrap_or_default();
        let target_key: Vec<String> = target_key.iter().map(|c| ident(c)).collect();
        let target_columns: Vec<String> = target.scalars().map(|(_, s)| ident(&s.column)).collect();
        let sql = format!(
            "SELECT {} FROM {} WHERE ({}) IN (SELECT * FROM unnest({})) ORDER BY {}",
            target_columns.join(", "),
            table_ref(target),
            remote_columns.join(", "),
            arrays.join(", "),
            target_key.join(", ")
        );
        let (method, what, set) = match many {
            true => (
                format!("load_{}_{}", snake(&m.name), snake(field)),
                format!("the {other} records of"),
                format!("r.{rust} = found"),
            ),
            false => (
                format!("load_{}_{}", snake(&m.name), snake(field)),
                format!("the {other} of"),
                format!("r.{rust} = found.into_iter().next().map(Box::new)"),
            ),
        };
        let _ = writeln!(
            methods,
            "    /// Fills `{rust}` with {what} every record, in one query.\n    pub async fn {method}(&self, records: &mut [{name}]) -> rt::Result<()> {{\n        rt::load(\n            &self.core,\n            records,\n            {},\n            |r: &{name}| {},\n            |t: &{other}| {},\n            |r: &mut {name}, found: Vec<{other}>| {set},\n        )\n        .await\n    }}\n",
            lit(&sql),
            key(m, &local, "r")?,
            key(target, &remote, "t")?,
        );
        let remote_list: Vec<String> = remote_columns.iter().map(|c| lit(c)).collect();
        let _ = writeln!(
            free,
            "/// Matches {name} records with a related {other} that satisfies `cond`; the default `Cond`\n/// asks only that one exists. `where_{0}_{1}(cond).not()` matches those with none.\npub fn where_{0}_{1}(cond: rt::Cond) -> rt::Cond {{\n    rt::related(\n        {2},\n        {5},\n        {3},\n        &[{4}],\n        cond,\n    )\n}}\n",
            snake(&m.name),
            snake(field),
            lit(&local_columns.join(", ")),
            lit(&table_ref(target)),
            remote_list.join(", "),
            lit(&target.name),
        );
    }
    Ok(())
}

/// One method per traversal field: `following Customer[] @edge(Follows.followee)` on
/// Customer is `reach_customer_following`.
fn traversals(schema: &Schema, m: &Model, methods: &mut String) -> Result<()> {
    for t in &m.traversals {
        let model = |name: &str| {
            schema
                .model(name)
                .ok_or_else(|| format!("unknown model {name}"))
        };
        let edge_model = model(&t.edge)?;
        let edge = edge_model
            .edge
            .as_ref()
            .ok_or_else(|| format!("{} is not an edge model", t.edge))?;
        let reached = model(&t.model)?;
        let (near, far) = if t.inbound(edge) {
            (&edge.to_fields, &edge.from_fields)
        } else {
            (&edge.from_fields, &edge.to_fields)
        };
        let (key_type, _, mut args) = key_of(m)?;
        args.push("&hops".into());
        // An edge between two models is one step: a second would read one model's keys as
        // the other's.
        let most = if edge.from_model == edge.to_model {
            8
        } else {
            1
        };
        let (name, reached_name) = (exported(&m.name), exported(&reached.name));
        let _ = writeln!(
            methods,
            "    /// The {reached_name} records within `hops` steps (at most {most}) of the {name} with this\n    /// primary key, walking {} edges towards `{}`, nearest first.\n    pub async fn reach_{}_{}(&self, key: &{key_type}, hops: u32) -> rt::Result<Vec<{reached_name}>> {{\n        if hops > {most} {{\n            return Err(rt::Error::Invalid(\"hops must be 0 to {most}\".into()));\n        }}\n        let hops = hops as i32;\n        self.core\n            .query(\n                {},\n                {},\n            )\n            .await\n    }}\n",
            t.edge,
            t.end,
            snake(&m.name),
            snake(&t.name),
            lit(&traverse_sql(edge_model, near, far, reached)?),
            param_array(&args),
        );
    }
    Ok(())
}

/// How a routine's result of type `ty` is read: the type asked of the driver, and what
/// turns that into the Rust value.
fn result_of(ty: &Type) -> Result<(String, String, &'static str)> {
    let rust = rust_type(ty)?;
    Ok(match declared(ty) {
        true => (
            rust.clone(),
            format!("rt::Json<{rust}>"),
            ".map(|found| found.map(|json| json.0))",
        ),
        false => (rust.clone(), rust, ""),
    })
}

/// A method on the client per function, procedure and action. A function's result is
/// `None` when the function returns null. Triggers are run by the database and get none.
fn calls(schema: &Schema, taken: &BTreeSet<String>, methods: &mut String) -> Result<()> {
    for routine in &schema.routines {
        if matches!(routine.kind, RoutineKind::Trigger { .. }) {
            continue;
        }
        let method = field_ident(&routine.name);
        let clash =
            taken.contains(&method) || ["load_", "reach_"].iter().any(|p| method.starts_with(p));
        if clash {
            return Err(format!(
                "{}: the Rust client already has a `{method}`; rename the routine",
                routine.name
            ));
        }
        if let RoutineKind::Action { returns, .. } = &routine.kind {
            action(schema, routine, returns.as_ref(), &method, methods)?;
            continue;
        }
        let (mut params, mut args, mut marks) = (String::new(), Vec::new(), Vec::new());
        for (i, param) in routine.params.iter().enumerate() {
            let (declaration, arg) =
                parameter(&routine.name, &param.name, &param.ty, &["self_", "core"])?;
            let _ = write!(params, ", {declaration}");
            args.push(arg);
            marks.push(format!("${}", i + 1));
        }
        let name = qualified(&("public".to_string(), routine.name.clone()));
        let args = param_array(&args);
        let _ = match &routine.kind {
            RoutineKind::Function { returns } => {
                let (rust, wire, unwrap) = result_of(returns)
                    .map_err(|e| format!("the result of {}: {e}", routine.name))?;
                let sql = lit(&format!("SELECT {name}({})", marks.join(", ")));
                // A function proven to write nothing may run on a standby, when the schema
                // lets clients read from one; any other stays on the primary.
                let reads = (schema.datasource()).is_some_and(udb_schema::cluster::routed)
                    && udb_schema::cluster::reads_only(schema, routine);
                let (call, note) = match reads {
                    true => (
                        "reading_function",
                        " It only reads,\n    /// so after `route` it may run on a standby.",
                    ),
                    false => ("function", ""),
                };
                writeln!(
                    methods,
                    "    /// Runs the function {}. The result is `None` when it returns null.{note}\n    pub async fn {method}(&self{params}) -> rt::Result<Option<{rust}>> {{\n        self.core\n            .{call}::<{wire}, _>({sql}, {args})\n            .await{unwrap}\n    }}\n",
                    routine.name
                )
            }
            _ => {
                let sql = lit(&format!("CALL {name}({})", marks.join(", ")));
                writeln!(
                    methods,
                    "    /// Runs the procedure {}.\n    pub async fn {method}(&self{params}) -> rt::Result<()> {{\n        self.core.procedure({sql}, {args}).await\n    }}\n",
                    routine.name
                )
            }
        };
    }
    Ok(())
}

/// Whether an action writes a redis model: its writes are queued and made after it commits.
fn writes_redis(schema: &Schema, routine: &Routine) -> bool {
    matches!(routine.kind, RoutineKind::Action { .. })
        && udb_schema::logic::models(routine)
            .iter()
            .any(|name| schema.action_models.iter().any(|m| m.name == *name))
}

/// A method on the client for an action. One that writes redis takes the connection to write
/// over; a result is read back through the database, which casts each text to its type.
fn action(
    schema: &Schema,
    routine: &Routine,
    returns: Option<&Returns>,
    method: &str,
    methods: &mut String,
) -> Result<()> {
    let writes = writes_redis(schema, routine);
    let (mut params, mut args, mut marks) = (String::new(), Vec::new(), Vec::new());
    if writes {
        params += ", redis: &impl rt::Redis";
    }
    for (i, param) in routine.params.iter().enumerate() {
        let taken = ["self_", "core", "redis", "tx", "result"];
        let (declaration, arg) = parameter(&routine.name, &param.name, &param.ty, &taken)?;
        let _ = write!(params, ", {declaration}");
        args.push(arg);
        marks.push(format!("${}", i + 1));
    }
    let function = qualified(&("public".to_string(), routine.name.clone()));
    let sql = lit(&format!("SELECT {function}({})::text", marks.join(", ")));
    let redis = match writes {
        true => "Some(redis)",
        false => "None::<&rt::NoRedis>",
    };
    let after = match writes {
        true => {
            "\n    /// Its redis writes are queued in its transaction and made after it commits: one that fails\n    /// is an `Error::Action`, with PostgreSQL committed and the write waiting for the next\n    /// `drain`. Call it on the client itself, not inside `tx` or `run_as`."
        }
        false => "",
    };
    let rows = |name: &String| -> Result<(String, String)> {
        let model = schema
            .model(name)
            .ok_or_else(|| format!("unknown model {name}"))?;
        let columns = model
            .scalars()
            .enumerate()
            .map(|(i, (_, s))| Ok(format!("(e->>{i})::{}", cast_column(s)?)))
            .collect::<Result<Vec<_>>>()?;
        let select = format!(
            "SELECT {} FROM jsonb_array_elements($1::text::jsonb) WITH ORDINALITY AS t(e, n) ORDER BY n",
            columns.join(", ")
        );
        Ok((exported(name), lit(&select)))
    };
    let (note, result, read) = match returns {
        None => ("", "()".to_string(), "|_, _| async { Ok(()) }".to_string()),
        Some(Returns::Value(ty)) => {
            let (rust, wire, unwrap) =
                result_of(ty).map_err(|e| format!("the result of {}: {e}", routine.name))?;
            let select = lit(&format!("SELECT ($1::text)::{}", cast(ty)?));
            (
                " The result is `None` when it returns null.",
                format!("Option<{rust}>"),
                format!(
                    "|tx, result| async move {{\n                    tx.action_value::<{wire}>({select}, result).await{unwrap}\n                }}"
                ),
            )
        }
        Some(Returns::Row(name)) => {
            let (rust, select) = rows(name)?;
            (
                " The result is `None` when it found no row.",
                format!("Option<{rust}>"),
                format!(
                    "|tx, result| async move {{\n                    let mut rows = tx.action_rows::<{rust}>({select}, result, true).await?;\n                    Ok(rows.pop())\n                }}"
                ),
            )
        }
        Some(Returns::Rows(name)) => {
            let (rust, select) = rows(name)?;
            (
                "",
                format!("Vec<{rust}>"),
                format!(
                    "|tx, result| async move {{\n                    tx.action_rows::<{rust}>({select}, result, false).await\n                }}"
                ),
            )
        }
    };
    let _ = writeln!(
        methods,
        "    /// Runs the action {}.{note}{after}\n    pub async fn {method}(&self{params}) -> rt::Result<{result}> {{\n        self.core\n            .action(\n                {},\n                {sql},\n                {},\n                {redis},\n                {read},\n            )\n            .await\n    }}\n",
        routine.name,
        lit(&routine.name),
        param_array(&args),
    );
    Ok(())
}

/// With roles: a constant per role, an `Auth` holding a role and the schema's auth values,
/// and `run_as`, which runs a transaction as that role with those values set.
fn access(schema: &Schema, w: &mut String, methods: &mut String) -> Result<()> {
    if schema.roles.is_empty() {
        return Ok(());
    }
    w.push_str("/// The roles of the schema, for `Auth::role`.\n");
    distinct(
        "roles",
        (schema.roles.iter()).map(|r| (r.name.as_str(), snake(&r.name).to_uppercase())),
    )?;
    for role in &schema.roles {
        let _ = writeln!(
            w,
            "pub const ROLE_{}: &str = {};",
            snake(&role.name).to_uppercase(),
            lit(&role.name)
        );
    }
    let identity = schema.identity.as_ref();
    let doc = match identity {
        Some(id) => format!(
            "the key of the {} it runs as; its role and auth\n/// values are read from that row",
            exported(&id.model)
        ),
        None => "a role of the schema and its auth values. A `None`\n/// value is unset, and rules comparing it match nothing".to_string(),
    };
    let _ = writeln!(
        w,
        "\n/// Who a transaction runs as: {doc}.\n#[derive(Debug, Clone)]\npub struct Auth {{"
    );
    if identity.is_none_or(|id| id.role.is_none()) {
        w.push_str("    pub role: String,\n");
    }
    // Each value pushed to `settings` from `from.field`: the Auth passed, or the row read.
    let mut settings = String::new();
    for a in &schema.auth {
        let (from, field, nullable) = match identity {
            Some(id) => {
                let column = &id
                    .values
                    .iter()
                    .find(|(n, _)| *n == a.name)
                    .ok_or("auth value")?
                    .1;
                let model = schema.model(&id.model).ok_or("auth from: no such model")?;
                let nullable = model.scalar(column).is_some_and(|s| s.nullable);
                ("row", field_ident(column), nullable)
            }
            None => ("auth", field_ident(&a.name), a.nullable),
        };
        let held = matches!(
            a.ty,
            Type::Bool
                | Type::Int
                | Type::Float
                | Type::Text
                | Type::Varchar(_)
                | Type::Uuid
                | Type::Decimal { .. }
                | Type::Timestamp
                | Type::TimestampP(_)
                | Type::Date
                | Type::Enum(_)
        );
        if !held {
            return Err(format!(
                "auth value {}: a {} is not held as an auth value by the Rust client",
                a.name,
                udb_schema::type_name(&a.ty)
            ));
        }
        let setting = lit(&crate::logic::setting(&a.name));
        let _ = match nullable {
            false => writeln!(
                settings,
                "        settings.push(({setting}, rt::AuthText::auth_text(&{from}.{field})));"
            ),
            true => writeln!(
                settings,
                "        if let Some(value) = &{from}.{field} {{\n            settings.push(({setting}, rt::AuthText::auth_text(value)));\n        }}"
            ),
        };
        if identity.is_none_or(|id| id.key == a.name) {
            let ty = rust_type(&a.ty)?;
            let _ = match a.nullable {
                true => writeln!(w, "    pub {}: Option<{ty}>,", field_ident(&a.name)),
                false => writeln!(w, "    pub {}: {ty},", field_ident(&a.name)),
            };
        }
    }
    w.push_str("}\n\n");
    let roles: Vec<String> = schema.roles.iter().map(|r| lit(&r.name)).collect();
    // Who applies the rules: the database (a role switch), the client (checks), or both.
    let at = schema.datasource().map_or(RulesAt::Database, |d| d.rules);
    // With `auth from Model`: find the row by its key, as the program's own login, and take
    // the role from it unless the caller passes one.
    let resolve = match identity {
        None => format!(
            "        let _ = tx;\n        let mut settings = Vec::new();\n{settings}        Ok((auth.role, settings))\n"
        ),
        Some(id) => {
            let model = schema.model(&id.model).ok_or("auth from: no such model")?;
            let pk = &id
                .values
                .iter()
                .find(|(n, _)| *n == id.key)
                .ok_or("auth key")?
                .1;
            let table = exported(&model.name);
            let found = lit(&format!("run_as: no {} has that {}", model.name, id.key));
            let role = match &id.role {
                None => "        let role = auth.role;\n".to_string(),
                Some(field) => {
                    let nullable = model.scalar(field).is_some_and(|s| s.nullable);
                    let field = field_ident(field);
                    match nullable {
                        false => format!("        let role = row.{field}.to_string();\n"),
                        true => format!(
                            "        let role = row.{field}.as_ref().map(ToString::to_string).unwrap_or_default();\n"
                        ),
                    }
                }
            };
            format!(
                "        let row = rt::Table::<{table}>::new(&tx)\n            .find_first({}::{}.eq(auth.{}))\n            .await?\n            .ok_or_else(|| rt::Error::Invalid({found}.into()))?;\n{role}        let mut settings = Vec::new();\n{settings}        Ok((role, settings))\n",
                snake(&model.name),
                snake(pk).to_uppercase(),
                field_ident(&id.key),
            )
        }
    };
    let first = match identity {
        Some(_) => {
            " The row the\n    /// request runs as is read on the primary first: on a standby a role just taken away\n    /// would still apply."
        }
        None => "",
    };
    let _ = writeln!(
        methods,
        "    /// Runs `work` in one transaction as the role `auth` names, with its values set for that\n    /// transaction only: {who}\n    /// Call it on the client itself, not inside `tx`.\n    pub async fn run_as<T, Fut>(&self, auth: Auth, work: impl FnOnce(Db) -> Fut) -> rt::Result<T>\n    where\n        Fut: ::std::future::Future<Output = rt::Result<T>>,\n    {{\n        self.core\n            .run_as(false, {lookup}, RULES, ROLES, |tx| Self::who(tx, auth), |core| work(Db {{ core }}))\n            .await\n    }}\n\n    /// `run_as` in a transaction that only reads, as `read` runs one: on a standby when the\n    /// client has one to use, and the server refuses any write in it.{first}\n    pub async fn run_as_read<T, Fut>(&self, auth: Auth, work: impl FnOnce(Db) -> Fut) -> rt::Result<T>\n    where\n        Fut: ::std::future::Future<Output = rt::Result<T>>,\n    {{\n        self.core\n            .run_as(true, {lookup}, RULES, ROLES, |tx| Self::who(tx, auth), |core| work(Db {{ core }}))\n            .await\n    }}\n\n    /// Which role and settings a request runs as.\n    async fn who(tx: rt::Core, auth: Auth) -> rt::Result<(String, Vec<(&'static str, String)>)> {{\n{resolve}    }}\n",
        lookup = identity.is_some(),
        who = match at {
            RulesAt::Database =>
                "the database's rules for the role decide what the client `work`\n    /// is given sees and changes.",
            RulesAt::Client =>
                "the client `work` is given applies the role's rules to every\n    /// statement, and refuses what it cannot check (a routine, a graph walk, a raw condition)\n    /// with `Error::Denied`. The database has no such role and checks nothing.",
            RulesAt::Both =>
                "the database's rules for the role decide what the client `work`\n    /// is given sees and changes, and that client applies them to every statement too. It\n    /// refuses what it cannot check (a routine, a graph walk, a raw condition) with\n    /// `Error::Denied`.",
        },
    );
    let _ = writeln!(w, "const ROLES: &[&str] = &[{}];\n", roles.join(", "));
    w.push_str(&client_rules(schema, at)?);
    Ok(())
}

/// `RULES`: who applies the schema's access rules and, with `rules "client"` or `"both"`,
/// each model's table and its rules per role, which `run_as` makes every statement apply.
fn client_rules(schema: &Schema, at: RulesAt) -> Result<String> {
    let name = match at {
        RulesAt::Database => "Database",
        RulesAt::Client => "Client",
        RulesAt::Both => "Both",
    };
    let mut out = format!(
        "/// The schema's access rules as `run_as` applies them.\nconst RULES: rt::Rules = rt::Rules {{\n    at: rt::RulesAt::{name},\n    spread: {},\n    tables: &[",
        schema.models.iter().any(|m| m.shard.is_some())
    );
    let text = |s: &Option<String>| lit(s.as_deref().unwrap_or(""));
    let list = |items: &[String]| -> String {
        let quoted: Vec<String> = items.iter().map(|c| lit(&ident(c))).collect();
        quoted.join(", ")
    };
    for (model, roles) in &schema.client_rules {
        let m = schema.model(model).ok_or("client rules for no model")?;
        let columns: Vec<String> = m.scalars().map(|(_, s)| s.column.clone()).collect();
        let _ = write!(
            out,
            "\n        rt::TableRules {{\n            model: {},\n            table: {},\n            base: {},\n            columns: &[{}],\n            roles: &[",
            lit(model),
            lit(&table_ref(m)),
            lit(&ident(&m.table)),
            list(&columns)
        );
        for (role, r) in roles {
            let _ = write!(
                out,
                "\n                (\n                    {},\n                    rt::RuleSet {{\n                        read: {},\n                        create: {},\n                        update: {},\n                        update_check: {},\n                        delete: {},\n                        deny_read: &[{}],\n                        deny_update: &[{}],\n                    }},\n                ),",
                lit(role),
                text(&r.read),
                text(&r.create),
                text(&r.update),
                text(&r.update_check),
                text(&r.delete),
                list(&r.deny_read),
                list(&r.deny_update)
            );
        }
        out.push_str("\n            ],\n        },");
    }
    if !schema.client_rules.is_empty() {
        out.push_str("\n    ");
    }
    out.push_str("],\n};\n\n");
    Ok(out)
}

/// The module of one PostgreSQL datasource.
fn postgres_module(schema: &Schema) -> Result<String> {
    let mut w = String::new();
    let names = (schema.enums.iter().map(|e| &e.name))
        .chain(schema.types.iter().map(|t| &t.name))
        .chain(schema.models.iter().map(|m| &m.name));
    let mut type_names = Vec::new();
    for name in names {
        if ["Db", "Auth", "Standbys", "Self"].contains(&exported(name).as_str()) {
            return Err(format!(
                "{name} is a name the Rust client uses itself; rename it"
            ));
        }
        type_names.push((name.as_str(), exported(name)));
    }
    for m in &schema.models {
        type_names.push((m.name.as_str(), format!("{}Create", exported(&m.name))));
    }
    distinct("the schema", type_names)?;
    // A model is a method on the client and a module of columns.
    let mut taken: BTreeSet<String> = [
        "new",
        "tx",
        "read",
        "run_as",
        "run_as_read",
        "who",
        "route",
        "routed",
        "cluster",
        "drain",
        "in_tenant",
        "shard",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    distinct(
        "models",
        (schema.models.iter()).map(|m| (m.name.as_str(), snake(&m.name))),
    )?;
    for m in &schema.models {
        let accessor = snake(&m.name);
        if accessor == "rt" || KEYWORDS.contains(&accessor.as_str()) || !taken.insert(accessor) {
            return Err(format!(
                "model {}: the Rust client cannot have a module and a method of that name; rename it",
                m.name
            ));
        }
    }
    types(schema, &mut w)?;
    let (mut accessors, mut methods, mut free) = (String::new(), String::new(), String::new());
    for m in &schema.models {
        model(schema, m, &mut w)?;
        let _ = writeln!(
            accessors,
            "    /// The rows of {0}.\n    pub fn {1}(&self) -> rt::Table<'_, {0}> {{\n        rt::Table::new(&self.core)\n    }}\n",
            exported(&m.name),
            snake(&m.name)
        );
        relations(schema, m, &mut methods, &mut free)?;
        traversals(schema, m, &mut methods)?;
    }
    // With a standby clients may read from, or a `reader`: the pools of them, and `route`,
    // which hands them to the client.
    let cluster = (schema.datasource())
        .filter(|d| udb_schema::cluster::routed(d))
        .and_then(|d| d.cluster.as_ref());
    if let Some(cluster) = cluster {
        // The smallest bound of the block, or five seconds: what a reader endpoint is held to.
        let bounds = cluster.standbys.iter().filter_map(|s| s.lag_ms);
        let loosest = bounds.min().unwrap_or(5000);
        let mut held: Vec<(String, String, u64)> = (cluster.standbys.iter())
            .filter(|s| s.routed)
            .map(|s| {
                (
                    field_ident(&s.name),
                    s.name.clone(),
                    s.lag_ms.unwrap_or(5000),
                )
            })
            .collect();
        if cluster.reader {
            held.push(("reader".into(), "reader".into(), loosest));
        }
        let members: String = (held.iter())
            .map(|(rust, _, _)| format!("    pub {rust}: Option<rt::Pool>,\n"))
            .collect();
        let conns: String = (held.iter())
            .map(|(rust, name, lag)| {
                format!(
                    "                rt::Standby {{\n                    name: {},\n                    pool: standbys.{rust},\n                    lag: ::std::time::Duration::from_millis({lag}),\n                }},\n",
                    lit(name)
                )
            })
            .collect();
        let _ = writeln!(
            w,
            "/// Pools of the servers the schema's cluster block lets clients read from. One left\n/// `None` is not read from.\n#[derive(Default)]\npub struct Standbys {{\n{members}}}\n"
        );
        let _ = writeln!(
            methods,
            "    /// Gives a client with standbys to read from. Table reads outside a transaction\n    /// (`find_one`, `find_many`, `find_first`, `find_page`, `count`, `load_…`), and functions\n    /// that only read, then go to one of them in turn; everything else stays on the primary. A\n    /// client never reads from a standby anything older than its own last write, nor one\n    /// further behind than the schema's lag for it. It checks first that the client's own\n    /// connection is the primary and each standby is one, and refuses otherwise.\n    pub async fn route(&self, standbys: Standbys) -> rt::Result<Db> {{\n        let core = self\n            .core\n            .route(vec![\n{conns}            ])\n            .await?;\n        Ok(Db {{ core }})\n    }}\n\n    /// Where the last read that could go to a standby went, and why.\n    pub fn routed(&self) -> rt::Route {{\n        self.core.routed()\n    }}\n"
        );
    }
    calls(schema, &taken, &mut methods)?;
    if schema.routines.iter().any(|r| writes_redis(schema, r)) {
        methods.push_str(
            "    /// Makes the redis writes that committed actions queued and removes each from the\n    /// outbox once it is made; gives how many it made. A write that fails stays queued.\n    pub async fn drain(&self, redis: &impl rt::Redis) -> rt::Result<usize> {\n        self.core.drain(redis).await\n    }\n\n",
        );
    }
    if schema.models.iter().any(|m| m.tenant) {
        methods.push_str(
            "    /// Runs `work` in a transaction in which the tables of `@@tenant` models are that\n    /// tenant's; shared tables are unchanged. It fails when the tenant has no schema.\n    pub async fn in_tenant<T, Fut>(&self, tenant: &str, work: impl FnOnce(Db) -> Fut) -> rt::Result<T>\n    where\n        Fut: ::std::future::Future<Output = rt::Result<T>>,\n    {\n        self.core.in_tenant(tenant, |core| work(Db { core })).await\n    }\n\n",
        );
    }
    // With a model spread over Citus nodes by a key: `shard`, typed as the key when every
    // such model's key is the same type.
    let mut keys = BTreeSet::new();
    for m in &schema.models {
        if let Some(Shard::Key(key)) = &m.shard {
            let scalar = m.scalar(key).ok_or("@@shard: no such field")?;
            keys.insert(rust_type(&scalar.ty)?);
        }
    }
    if let Some(first) = keys.first() {
        let (value, pass) = match keys.len() {
            1 => (format!("impl Into<{first}>"), "rt::arg(value.into())"),
            _ => ("rt::Arg".to_string(), "value"),
        };
        let _ = writeln!(
            methods,
            "    /// The client limited to one shard key value: reads, updates and deletes of\n    /// `@@shard(key:)` models get key = value, so Citus sends them to the one node that holds\n    /// it, and `create` fills the key or fails on another value. Reference tables are not\n    /// limited. The limit holds inside `tx`, `read` and `run_as` of the client it gives.\n    pub fn shard(&self, value: {value}) -> Db {{\n        Db {{\n            core: self.core.shard({pass}),\n        }}\n    }}\n"
        );
    }
    // With a `cluster` block: the status reading, by the statement `udb stats` sends.
    if let Some(sql) = &schema.cluster_status_sql {
        let _ = writeln!(
            methods,
            "    /// Reads the cluster as the server reports it, compared with the schema's cluster block:\n    /// one read-only statement, the one udb stats and udb cluster check send. It runs as this\n    /// connection's role; without pg_monitor that role sees its own sessions only, and the\n    /// result says `visible: false` rather than report standbys as missing.\n    pub async fn cluster(&self) -> rt::Result<rt::ClusterStatus> {{\n        self.core.cluster({}).await\n    }}\n",
            lit(sql)
        );
    }
    access(schema, &mut w, &mut methods)?;
    let _ = writeln!(
        w,
        "/// The client: one table per model, over a pool of connections. Cloning it is cheap and\n/// shares the pool.\n#[derive(Clone)]\npub struct Db {{\n    core: rt::Core,\n}}\n\nimpl Db {{\n    /// A client on a pool of connections to the datasource's primary.\n    pub fn new(pool: rt::Pool) -> Db {{\n        Db {{\n            core: rt::Core::new(pool),\n        }}\n    }}\n\n{accessors}    /// Runs `work` in one transaction: committed if it returns `Ok`, rolled back otherwise.\n    /// Use the client `work` is given, not the outer one, inside. Inside a transaction it is a\n    /// savepoint of it.\n    pub async fn tx<T, Fut>(&self, work: impl FnOnce(Db) -> Fut) -> rt::Result<T>\n    where\n        Fut: ::std::future::Future<Output = rt::Result<T>>,\n    {{\n        self.core.tx(|core| work(Db {{ core }})).await\n    }}\n\n    /// Runs `work` in one transaction that only reads, against one snapshot: on a standby\n    /// when the client has one to use, else on the primary. The server refuses any write in\n    /// it (SQLSTATE 25006), so a write fails and is made nowhere.\n    pub async fn read<T, Fut>(&self, work: impl FnOnce(Db) -> Fut) -> rt::Result<T>\n    where\n        Fut: ::std::future::Future<Output = rt::Result<T>>,\n    {{\n        self.core.read(|core| work(Db {{ core }})).await\n    }}\n\n{}}}\n",
        methods.trim_end_matches('\n').to_string() + "\n"
    );
    w.push_str(free.trim_end());
    Ok(format!(
        "{MARKER} by udb from a schema file. Do not edit.\n#![allow(clippy::all)]\n\nuse super::runtime as rt;\n\n{}\n",
        w.trim_end()
    ))
}

/// A redis column's Rust type.
fn kv_type(ty: &Type, what: &str) -> Result<String> {
    Ok(match ty {
        Type::Bool => "bool".into(),
        Type::Int => "i64".into(),
        Type::Float => "f64".into(),
        Type::Text | Type::Varchar(_) => "String".into(),
        Type::Enum(name) => exported(name),
        Type::Uuid => "::uuid::Uuid".into(),
        Type::Timestamp | Type::TimestampP(_) => "::chrono::DateTime<::chrono::Utc>".into(),
        Type::Bytes => "Vec<u8>".into(),
        Type::Json => "::serde_json::Value".into(),
        Type::Array(inner) => format!("Vec<{}>", kv_type(inner, what)?),
        other => {
            return Err(format!(
                "{what} is {}; the Rust client of a redis datasource does not hold that type yet",
                udb_schema::type_name(other)
            ));
        }
    })
}

/// The module of one redis datasource: a row type, an input type and a store per model,
/// typed fields for conditions and updates, and one method per routine. It holds no storage
/// logic: each call is one `FCALL` of the library `udb push` loads (`redis_fn`).
fn redis_module(schema: &Schema) -> Result<String> {
    let source = schema
        .datasource()
        .ok_or("the schema part has no datasource")?;
    let mut type_names = Vec::new();
    for name in (schema.enums.iter().map(|e| &e.name)).chain(schema.models.iter().map(|m| &m.name))
    {
        if ["Db", "Self"].contains(&exported(name).as_str()) {
            return Err(format!(
                "{name} is a name the Rust client uses itself; rename it"
            ));
        }
        type_names.push((name.as_str(), exported(name)));
    }
    for m in &schema.models {
        type_names.push((m.name.as_str(), format!("{}Input", exported(&m.name))));
    }
    distinct("the schema", type_names)?;
    distinct(
        "models",
        (schema.models.iter()).map(|m| (m.name.as_str(), snake(&m.name))),
    )?;
    let mut w = String::new();
    for e in &schema.enums {
        distinct(
            &format!("enum {}", e.name),
            e.values.iter().map(|v| (v.as_str(), variant(v))),
        )?;
        let _ = writeln!(w, "rt::kv_enum! {{\n    {} {{", exported(&e.name));
        for value in &e.values {
            let _ = writeln!(w, "        {} = {},", variant(value), lit(value));
        }
        w.push_str("    }\n}\n\n");
    }
    let mut taken: BTreeSet<String> = ["new".to_string()].into();
    let mut accessors = String::new();
    for m in &schema.models {
        let name = exported(&m.name);
        let accessor = snake(&m.name);
        if accessor == "rt"
            || KEYWORDS.contains(&accessor.as_str())
            || !taken.insert(accessor.clone())
        {
            return Err(format!(
                "model {}: the Rust client cannot have a module and a method of that name; rename it",
                m.name
            ));
        }
        distinct(
            &format!("model {}", m.name),
            m.scalars().map(|(f, _)| (f, field_ident(f))),
        )?;
        let (mut row, mut input, mut fields) = (String::new(), String::new(), String::new());
        let (mut read, mut write) = (String::new(), String::new());
        let (mut new_params, mut new_fields) = (Vec::new(), String::new());
        for (field, s) in m.scalars() {
            let ty = kv_type(&s.ty, &format!("{}.{field}", m.name))?;
            let rust = field_ident(field);
            let _ = match s.nullable {
                true => writeln!(row, "    pub {rust}: Option<{ty}>,"),
                false => writeln!(row, "    pub {rust}: {ty},"),
            };
            let _ = writeln!(
                fields,
                "    pub const {}: rt::Field<{ty}> = rt::Field::new({});",
                snake(field).to_uppercase(),
                lit(field)
            );
            let _ = writeln!(read, "            {rust}: fields.get({})?,", lit(field));
            // A write may leave out what is nullable or has a default.
            if s.nullable || s.default.is_some() {
                let _ = writeln!(input, "    pub {rust}: Option<{ty}>,");
                let _ = writeln!(
                    write,
                    "        if let Some(value) = &input.{rust} {{\n            fields.push({});\n            values.push(rt::Value::enc(value));\n        }}",
                    lit(field)
                );
                let _ = writeln!(new_fields, "            {rust}: None,");
            } else {
                let _ = writeln!(input, "    pub {rust}: {ty},");
                let _ = writeln!(
                    write,
                    "        fields.push({});\n        values.push(rt::Value::enc(&input.{rust}));",
                    lit(field)
                );
                new_params.push(format!("{rust}: impl Into<{ty}>"));
                let _ = writeln!(new_fields, "            {rust}: {rust}.into(),");
            }
        }
        // A key of one field is its value; of several, a tuple of them.
        let parts: Vec<String> = (m.primary_key.iter())
            .filter_map(|k| m.scalar(k).map(|s| kv_type(&s.ty, k)))
            .collect::<Result<_>>()?;
        let (key_type, key_values) = match parts.as_slice() {
            [one] => (
                one.clone(),
                "        values.push(rt::Value::enc(key));\n".to_string(),
            ),
            parts => (
                format!("({})", parts.join(", ")),
                (0..parts.len())
                    .map(|i| format!("        values.push(rt::Value::enc(&key.{i}));\n"))
                    .collect(),
            ),
        };
        let _ = write!(
            w,
            "/// A row of {name}.\n#[derive(Debug, Clone, PartialEq)]\npub struct {name} {{\n{row}}}\n\n\
             /// A {name} to write. A `None` field takes its default, or null.\n#[derive(Debug, Clone, PartialEq)]\npub struct {name}Input {{\n{input}}}\n\n\
             impl {name}Input {{\n    /// An input with the required fields; set the others on the result.\n    #[allow(clippy::new_without_default, clippy::too_many_arguments)]\n    pub fn new({}) -> Self {{\n        {name}Input {{\n{new_fields}        }}\n    }}\n}}\n\n\
             /// {name}'s fields, for conditions and updates.\npub mod {accessor} {{\n    #[allow(unused_imports)]\n    use super::*;\n{fields}}}\n\n\
             impl rt::Row for {name} {{\n    type Input = {name}Input;\n    type Key = {key_type};\n    const MODEL: &'static str = {};\n\n    fn read(fields: &rt::Fields) -> rt::Result<Self> {{\n        Ok({name} {{\n{read}        }})\n    }}\n\n    fn write(input: &{name}Input, fields: &mut Vec<&'static str>, values: &mut Vec<String>) {{\n{write}    }}\n\n    fn key(key: &{key_type}, values: &mut Vec<String>) {{\n{key_values}    }}\n}}\n\n",
            new_params.join(", "),
            lit(&m.name),
        );
        let _ = writeln!(
            accessors,
            "    /// The rows of {name}.\n    pub fn {accessor}(&self) -> rt::Store<'_, {name}> {{\n        rt::Store::new(&self.conn, LIB)\n    }}\n"
        );
    }
    // One method per function and procedure: its arguments in their stored form, its result
    // read back.
    let mut methods = String::new();
    for r in &schema.routines {
        let returns = match &r.kind {
            RoutineKind::Function { returns } => Some(returns),
            RoutineKind::Procedure => None,
            _ => continue,
        };
        let method = field_ident(&r.name);
        if !taken.insert(method.clone()) {
            return Err(format!(
                "{}: the Rust client already has a `{method}`; rename the routine",
                r.name
            ));
        }
        let (mut params, mut args) = (String::new(), Vec::new());
        for p in &r.params {
            let ty = kv_type(&p.ty, &format!("{}: `{}`", r.name, p.name))?;
            let rust = field_ident(&p.name);
            if rust == "self_" {
                return Err(format!(
                    "{}: `{}` cannot name a parameter in Rust; rename it",
                    r.name, p.name
                ));
            }
            match p.ty {
                Type::Text | Type::Varchar(_) => {
                    let _ = write!(params, ", {rust}: &str");
                    args.push(format!("rt::Value::enc(&{rust}.to_string())"));
                }
                _ if by_value(&p.ty) => {
                    let _ = write!(params, ", {rust}: {ty}");
                    args.push(format!("rt::Value::enc(&{rust})"));
                }
                _ => {
                    let _ = write!(params, ", {rust}: &{ty}");
                    args.push(format!("rt::Value::enc({rust})"));
                }
            }
        }
        let chunk = udb_schema::logic::chunked(r);
        let call = |function: &str| {
            format!(
                "rt::{function}(&self.conn, LIB, {}, &[{}])",
                lit(&r.name),
                args.join(", ")
            )
        };
        let _ = match returns {
            Some(ty) => {
                let rust = kv_type(ty, &format!("the result of {}", r.name))?;
                writeln!(
                    methods,
                    "    /// The schema's `{}` function: one call on the server; `None` when it returns null.\n    pub async fn {method}(&self{params}) -> rt::Result<Option<{rust}>> {{\n        {}.await\n    }}\n",
                    r.name,
                    call("function")
                )
            }
            None if chunk.is_some() => writeln!(
                methods,
                "    /// The schema's `{}` procedure: one call on the server for every {} rows, repeated\n    /// until they are done. Each call is alone and whole; the calls together are not.\n    pub async fn {method}(&self{params}) -> rt::Result<()> {{\n        {}.await\n    }}\n",
                r.name,
                chunk.unwrap_or_default(),
                call("chunked")
            ),
            None => writeln!(
                methods,
                "    /// The schema's `{}` procedure: one call on the server, alone and whole.\n    pub async fn {method}(&self{params}) -> rt::Result<()> {{\n        {}.await.map(|_| ())\n    }}\n",
                r.name,
                call("routine")
            ),
        };
    }
    let _ = write!(
        w,
        "/// The function library of this datasource, loaded by udb push.\npub const LIB: &str = {};\n\n\
         /// The client: one store per model over one multiplexed connection, which every clone\n/// shares. Every call is one function of the library.\n#[derive(Clone)]\npub struct Db {{\n    conn: rt::Conn,\n}}\n\nimpl Db {{\n    /// A client over a connection to the redis datasource.\n    pub fn new(conn: rt::Conn) -> Db {{\n        Db {{ conn }}\n    }}\n\n{}}}\n",
        lit(&crate::redis_fn::name(&source.name)),
        (accessors + &methods).trim_end_matches('\n').to_string() + "\n"
    );
    Ok(format!(
        "{MARKER} by udb from a schema file. Do not edit.\n#![allow(clippy::all)]\n\nuse super::runtime_kv as rt;\n\n{}\n",
        w.trim_end()
    ))
}

fn crate_name(package: &str) -> Result<()> {
    let valid = udb_schema::valid_name(package)
        && !KEYWORDS.contains(&package)
        && package
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    match valid {
        true => Ok(()),
        false => Err(format!(
            "{package} is not a Rust crate name: use lowercase letters, digits and underscores"
        )),
    }
}

/// The generated files of a Rust client, by path inside the crate, rewritten on every run:
/// `src/lib.rs` and one module per datasource in `parts` (each a `Schema::narrow`).
/// `package` is the crate's name. What they need besides is [`owned`], which the user owns.
pub fn generate(parts: &[Schema], package: &str) -> Result<Vec<(String, String)>> {
    crate_name(package)?;
    let mut files = Vec::new();
    let mut lib = format!(
        "{MARKER} by udb from a schema file. Do not edit.\n//! The clients of the schema's datasources, one module each, and the runtime they run on.\n\n"
    );
    let (postgres, redis) = (
        parts.iter().any(|p| !is_redis(p)),
        parts.iter().any(is_redis),
    );
    // A datasource named `main` is a module, whatever the name means to cargo elsewhere.
    if parts
        .iter()
        .any(|p| module_name(p).is_ok_and(|name| name == "main"))
    {
        lib.push_str("#![allow(special_module_name)]\n\n");
    }
    let mut modules = Vec::new();
    for part in parts {
        part.validate().map_err(|e| e.to_string())?;
        let name = module_name(part)?;
        let body = match is_redis(part) {
            true => redis_module(part)?,
            false => postgres_module(part)?,
        };
        files.push((format!("src/{name}.rs"), body));
        modules.push(name);
    }
    distinct(
        "datasources",
        parts.iter().zip(&modules).map(|(part, module)| {
            (
                part.datasource().map_or("db", |d| d.name.as_str()),
                module.clone(),
            )
        }),
    )?;
    // In the order rustfmt keeps them, so formatting the crate changes nothing here.
    let mut declared: Vec<&str> = modules.iter().map(String::as_str).collect();
    declared.extend(postgres.then_some("runtime"));
    declared.extend(redis.then_some("runtime_kv"));
    declared.sort_unstable();
    for module in declared {
        let _ = writeln!(lib, "pub mod {module};");
    }
    // A crate of one datasource is used without naming its module.
    if let [module] = modules.as_slice() {
        let _ = writeln!(lib, "\npub use {module}::*;");
    }
    // With both kinds of datasource, an action's redis writes go over the redis client's own
    // connection.
    if postgres && redis {
        lib.push_str(
            "\nimpl runtime::Redis for runtime_kv::Conn {\n    async fn command(&self, args: Vec<String>) -> Result<(), String> {\n        let mut conn = self.clone();\n        let mut command = redis::Cmd::new();\n        command.arg(&args);\n        command\n            .query_async::<redis::Value>(&mut conn)\n            .await\n            .map(|_| ())\n            .map_err(|e| e.to_string())\n    }\n}\n",
        );
    }
    files.insert(0, ("src/lib.rs".into(), lib));
    Ok(files)
}

/// What a Rust client needs besides its generated files, written once and then the user's:
/// the crate's manifest and the runtime of each kind of datasource it holds.
pub fn owned(parts: &[Schema], package: &str) -> Result<Vec<File>> {
    crate_name(package)?;
    let (postgres, redis) = (
        parts.iter().any(|p| !is_redis(p)),
        parts.iter().any(is_redis),
    );
    let mut manifest = format!(
        "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n# A datasource named `main` is the module src/main.rs, not a program.\nautobins = false\n\n[dependencies]\nchrono = {{ version = \"0.4\", features = [\"serde\"] }}\n"
    );
    if postgres {
        manifest.push_str(
            "deadpool-postgres = \"0.15\"\nfutures-util = { version = \"0.3\", default-features = false, features = [\"std\"] }\n",
        );
    }
    if redis {
        manifest.push_str("redis = { version = \"1\", features = [\"tokio-comp\"] }\n");
    }
    if postgres {
        manifest
            .push_str("rust_decimal = { version = \"1\", features = [\"db-tokio-postgres\"] }\n");
    }
    manifest.push_str(
        "serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\nthiserror = \"2\"\n",
    );
    if postgres {
        manifest.push_str(
            "tokio = { version = \"1\", features = [\"rt\", \"sync\"] }\ntokio-postgres = { version = \"0.7\", features = [\"with-chrono-0_4\", \"with-serde_json-1\", \"with-uuid-1\"] }\n",
        );
    }
    manifest.push_str("uuid = { version = \"1\", features = [\"serde\", \"v4\"] }\n");
    let mut files = vec![File {
        path: "Cargo.toml".into(),
        body: manifest,
    }];
    if postgres {
        files.push(File {
            path: "src/runtime.rs".into(),
            body: RUNTIME.into(),
        });
    }
    if redis {
        files.push(File {
            path: "src/runtime_kv.rs".into(),
            body: RUNTIME_KV.into(),
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// rustfmt realigns and rewraps what is generated, adding or dropping the comma before a
    /// closing bracket as it does: compare without either.
    fn dense(text: &str) -> String {
        let text: String = text.split_whitespace().collect();
        text.replace(",)", ")")
            .replace(",]", "]")
            .replace(",}", "}")
    }

    /// The parts `udb generate` hands the generator for a schema file: the datasources
    /// named, else all of them, each with the status statement of its cluster block.
    fn parts(schema: &str, datasources: &[&str]) -> Vec<Schema> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let schema = udb_schema::parse_file(&root.join(schema)).unwrap();
        let mut parts: Vec<Schema> = match (datasources, schema.datasources.is_empty()) {
            ([], true) => vec![schema.clone()],
            ([], false) => (schema.datasources.iter())
                .map(|d| schema.narrow(&d.name))
                .collect(),
            (names, _) => names.iter().map(|name| schema.narrow(name)).collect(),
        };
        for part in &mut parts {
            if let Some(declared) = crate::cluster::declared_of(part).unwrap() {
                part.cluster_status_sql = Some(crate::cluster::status_sql(Some(&declared)));
            }
            if part.datasource().is_some_and(|d| d.rules.client()) {
                part.client_rules = crate::access::client_rules(part).unwrap();
            }
        }
        parts
    }

    fn one(source: &str) -> Result<String> {
        let schema = udb_schema::parse(source).map_err(|e| e.to_string())?;
        Ok(generate(&[schema], "app")?.remove(1).1)
    }

    /// Every Rust client checked in is what the generator writes today, on the current
    /// runtime: their tests, and the store example, run against both.
    #[test]
    fn the_checked_in_rust_clients_are_current() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let clients: [(&str, &[&str], &str, &str); 8] = [
            (
                "clients/rust/guarded/guarded.udb",
                &[],
                "guarded",
                "clients/rust/guarded",
            ),
            (
                "clients/rust/sharded/sharded.udb",
                &[],
                "sharded",
                "clients/rust/sharded",
            ),
            ("clients/go/blog.udb", &[], "blog", "clients/rust/blog"),
            (
                "clients/go/relations/relations.udb",
                &[],
                "relations",
                "clients/rust/relations",
            ),
            (
                "clients/typescript/test/action/shop.udb",
                &[],
                "shop",
                "clients/rust/shop",
            ),
            (
                "clients/typescript/test/kv/cache.udb",
                &["cache"],
                "cache",
                "clients/rust/cache",
            ),
            (
                "clients/go/routed/routed.udb",
                &[],
                "routed",
                "clients/rust/routed",
            ),
            (
                "examples/store/schema.udb",
                &["store", "tasks"],
                "store_db",
                "examples/store/rust/db",
            ),
        ];
        for (schema, datasources, package, dir) in clients {
            let parts = parts(schema, datasources);
            let regenerate = format!("regenerate: udb generate {schema}");
            for (path, body) in generate(&parts, package).unwrap() {
                let checked_in = std::fs::read_to_string(root.join(dir).join(&path));
                assert_eq!(
                    dense(&body),
                    dense(&checked_in.unwrap_or_default()),
                    "{dir}/{path}: {regenerate}"
                );
            }
            // The runtime is owned: written once with its header, and here never edited. The
            // manifest is edited: the tests add what they need to it.
            for file in owned(&parts, package).unwrap() {
                if file.path == "Cargo.toml" {
                    continue;
                }
                assert_eq!(
                    std::fs::read_to_string(root.join(dir).join(&file.path)).unwrap_or_default(),
                    udb_schema::owned::with_header(&file.body),
                    "{dir}/{}: {regenerate} --upgrade-runtime --yes",
                    file.path
                );
            }
        }
    }

    /// A crate holds one module per datasource and the runtime of each kind it has; the
    /// manifest names the drivers of those kinds only, and never an address.
    #[test]
    fn a_crate_holds_a_module_per_datasource_and_the_runtime_of_each_kind() {
        let shop = parts("clients/typescript/test/action/shop.udb", &[]);
        let files = generate(&shop, "shop").unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(paths, ["src/lib.rs", "src/main.rs", "src/cache.rs"]);
        for expected in [
            "pub mod cache;\npub mod main;\npub mod runtime;\npub mod runtime_kv;\n",
            // A module named main is not a program.
            "#![allow(special_module_name)]",
            // An action's redis writes go over the redis client's connection.
            "impl runtime::Redis for runtime_kv::Conn {",
        ] {
            assert!(files[0].1.contains(expected), "{expected}\n{}", files[0].1);
        }
        assert!(
            !files[0].1.contains("pub use"),
            "two modules: neither is the root"
        );
        let owned_paths = |parts: &[Schema]| -> Vec<String> {
            let files = owned(parts, "shop").unwrap();
            files.into_iter().map(|f| f.path).collect()
        };
        assert_eq!(
            owned_paths(&shop),
            ["Cargo.toml", "src/runtime.rs", "src/runtime_kv.rs"]
        );
        let cache = parts("clients/typescript/test/kv/cache.udb", &["cache"]);
        assert_eq!(owned_paths(&cache), ["Cargo.toml", "src/runtime_kv.rs"]);
        let lib = &generate(&cache, "cache").unwrap()[0].1;
        assert!(lib.contains("pub use cache::*;") && !lib.contains("pub mod runtime;"));
        let manifest = |parts: &[Schema]| owned(parts, "shop").unwrap().remove(0).body;
        assert!(manifest(&shop).contains("tokio-postgres") && manifest(&shop).contains("redis ="));
        assert!(!manifest(&cache).contains("postgres") && manifest(&cache).contains("redis ="));
        assert!(manifest(&shop).contains("autobins = false"));
        // No address and no variable name is in what is generated.
        for (path, body) in files {
            assert!(!body.contains("UDB_") && !body.contains("://"), "{path}");
        }
        for name in ["Not A Crate", "Store", "fn", ""] {
            assert!(generate(&shop, name).is_err(), "{name}");
        }
    }

    /// Names become Rust's: snake case fields and methods, raw identifiers where Rust has
    /// the word, variants in camel case. Two schema names that would be one are refused.
    #[test]
    fn names_follow_rust_and_clashes_are_refused() {
        for (schema, rust) in [
            ("customerId", "customer_id"),
            ("weightG", "weight_g"),
            ("URLPath", "url_path"),
            ("id", "id"),
            ("addOnFor", "add_on_for"),
            ("line2", "line2"),
        ] {
            assert_eq!(snake(schema), rust);
        }
        assert_eq!(field_ident("type"), "r#type");
        assert_eq!(field_ident("self"), "self_");
        assert_eq!(
            ["in_progress", "ADMIN", "IN_PROGRESS", "gold"].map(variant),
            ["InProgress", "Admin", "InProgress", "Gold"]
        );
        let keyword = one("model Doc {\n  id Int @id\n  type Text\n  ref Text?\n}").unwrap();
        for expected in [
            "pub r#type: String,",
            "pub r#ref: Option<String>,",
            "pub const TYPE: rt::Col<String> = rt::Col::new(\"\\\"type\\\"\");",
        ] {
            assert!(keyword.contains(expected), "{expected}\n{keyword}");
        }
        for (source, problem) in [
            (
                "model A {\n  id Int @id\n  userId Int\n  user_id Int\n}",
                "`userId` and `user_id` are both `user_id` in Rust",
            ),
            (
                "enum E {\n  in_progress\n  inProgress\n}\nmodel A {\n  id Int @id\n  e E\n}",
                "are both `InProgress` in Rust",
            ),
            ("model Db {\n  id Int @id\n}", "rename it"),
            (
                "model Tx {\n  id Int @id\n}",
                "cannot have a module and a method of that name",
            ),
            (
                "model A {\n  id Int @id\n}\nfunction a(): Int {\n  return 1\n}",
                "the Rust client already has a `a`",
            ),
        ] {
            let error = one(source).unwrap_err();
            assert!(error.contains(problem), "{source}: {error}");
        }
    }

    /// Values rust_decimal and Vec cannot hold exactly get a type of the runtime's own: a
    /// Decimal of more than 28 digits is the digits PostgreSQL writes, never a Decimal that
    /// would round it, and a list of lists is an array of two dimensions. A Float is a key.
    #[test]
    fn wide_decimals_and_lists_of_lists_have_exact_types() {
        let db = one(
            "model D {\n  at Float @id\n  small Decimal(28, 2)\n  wide Decimal(29, 2)\n  grid Int[][]\n  rows Decimal(38, 0)[]\n}",
        )
        .unwrap();
        for expected in [
            "pub small: rt::Decimal,",
            "pub wide: rt::Numeric,",
            "pub grid: rt::Lists<i64>,",
            "pub rows: Vec<rt::Numeric>,",
            "type Key = f64;",
        ] {
            assert!(db.contains(expected), "{expected}\n{db}");
        }
        // The runtime's own codecs: no digit goes through a float or a narrower decimal.
        for promised in [
            "impl ToSql for Numeric {",
            "impl<'a> FromSql<'a> for Numeric {",
            "a list of lists needs inner lists of one length, none empty",
        ] {
            assert!(RUNTIME.contains(promised), "{promised}");
        }
    }

    /// With rules "client" or "both" the client holds each model's compiled rules per role
    /// and `run_as` hands them to the runtime, which applies them to every statement; with
    /// rules "database" it holds none and only switches role.
    #[test]
    fn client_rules_are_compiled_into_the_client_that_applies_them() {
        let source = "datasource db {\n  provider \"postgresql\"\n  rules    \"client\"\n}\nrole member\nrole staff\nauth {\n  userId Int\n}\nmodel A {\n  id Int @id\n  note Text @deny(read, staff) @deny(update, member)\n  @@allow([read, update], member, where: id == auth.userId)\n  @@allow(read, staff)\n}";
        let generated = |source: &str| {
            let mut schema = udb_schema::parse(source).unwrap();
            if schema.datasource().is_some_and(|d| d.rules.client()) {
                schema.client_rules = crate::access::client_rules(&schema).unwrap();
            }
            dense(&generate(&[schema], "app").unwrap().remove(1).1)
        };
        let me = "(SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)";
        let own = lit(&format!("((\"A\".\"id\" = {me}))"));
        let client = generated(source);
        for expected in [
            "const RULES: rt::Rules = rt::Rules { at: rt::RulesAt::Client, spread: false,".to_string(),
            "rt::TableRules { model: \"A\", table: \"\\\"public\\\".\\\"A\\\"\", base: \"\\\"A\\\"\", columns: &[\"\\\"id\\\"\", \"\\\"note\\\"\"],".to_string(),
            format!("(\"member\", rt::RuleSet {{ read: {own}, create: \"\", update: {own}, update_check: {own}, delete: \"\", deny_read: &[], deny_update: &[\"\\\"note\\\"\"] }})"),
            "(\"staff\", rt::RuleSet { read: \"TRUE\", create: \"\", update: \"\", update_check: \"\", delete: \"\", deny_read: &[\"\\\"note\\\"\"], deny_update: &[] })".to_string(),
            ".run_as(false, false, RULES, ROLES, |tx| Self::who(tx, auth), |core| work(Db { core }))".to_string(),
        ] {
            assert!(client.contains(&dense(&expected)), "{expected}\n{client}");
        }
        let both = generated(&source.replace("\"client\"", "\"both\""));
        assert!(both.contains("at:rt::RulesAt::Both,"), "{both}");
        // With a sharded model the auth values are set so that Citus carries them to workers.
        let spread = generated(&source.replace(
            "  @@allow(read, staff)",
            "  @@allow(read, staff)\n  @@shard(key: id)",
        ));
        assert!(
            spread.contains("at:rt::RulesAt::Client,spread:true,"),
            "{spread}"
        );
        assert!(RUNTIME.contains("SET LOCAL citus.propagate_set_commands TO 'local'"));
        // And a rule of a sharded model reads them without a subquery, which Citus refuses
        // in a policy on a distributed table; other models read them once per statement.
        assert!(
            spread.contains("=(NULLIF(pg_catalog.current_setting("),
            "{spread}"
        );
        assert!(
            client.contains("=(SELECTNULLIF(pg_catalog.current_setting("),
            "{client}"
        );
        assert!(both.contains(&dense(&own)), "{both}");
        let database = generated(&source.replace("\"client\"", "\"database\""));
        assert!(
            database.contains(
                "constRULES:rt::Rules=rt::Rules{at:rt::RulesAt::Database,spread:false,tables:&[]};"
            ),
            "{database}"
        );
        // What the runtime promises of them: no database role without one, the same rules
        // inside a nested transaction, and a refusal of what it cannot check.
        for promised in [
            "if rules.at != RulesAt::Client {",
            "if rules.at != RulesAt::Database {",
            "checking: self.checking,",
            "this is not checked by the client; run it outside run_as",
            "a raw condition is not checked by the client; run it outside run_as",
            "SELECT 1; COMMIT",
        ] {
            assert!(RUNTIME.contains(promised), "{promised}");
        }
    }

    /// `shard` limits every key-sharded table to the key, by its column, and leaves
    /// reference tables alone; a schema without shards has no `shard`. It is typed as the
    /// key when every sharded model has the same key type.
    #[test]
    fn shard_limits_key_sharded_tables_to_one_key() {
        let source = "model Country {\n  id Int @id\n  @@shard(reference)\n}\nmodel Order {\n  customerId Int @map(\"customer_id\")\n  id Int\n  @@id([customerId, id])\n  @@shard(key: customerId)\n}";
        let db = one(source).unwrap();
        assert_eq!(db.matches("const SHARD:").count(), 1, "{db}");
        for expected in [
            "const SHARD: Option<&'static str> = Some(\"\\\"customer_id\\\"\");",
            "pub fn shard(&self, value: impl Into<i64>) -> Db {",
            "core: self.core.shard(rt::arg(value.into())),",
        ] {
            assert!(db.contains(expected), "{expected}\n{db}");
        }
        let mixed = format!("{source}\nmodel Tag {{\n  name Text @id\n  @@shard(key: name)\n}}");
        let db = one(&mixed).unwrap();
        assert!(
            db.contains("pub fn shard(&self, value: rt::Arg) -> Db {"),
            "{db}"
        );
        let plain = one("model Country {\n  id Int @id\n}").unwrap();
        assert!(!plain.contains("shard"), "{plain}");
        // Every statement path of the runtime adds the key, and the limit holds in tx.
        assert!(
            RUNTIME.matches("M::SHARD").count() >= 4,
            "create, find_one, search, scoped"
        );
        assert!(RUNTIME.contains("scope: self.scope.clone(),"));
    }

    /// The Go and TypeScript clients of the sharded fixture, which their own Citus tests
    /// run, are what the generators write today, client rules included.
    #[test]
    fn the_sharded_fixtures_go_and_typescript_clients_are_current() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let parts = parts("clients/rust/sharded/sharded.udb", &[]);
        let regenerate = "regenerate: udb generate clients/rust/sharded/sharded.udb";
        for (name, body) in crate::go::generate(&parts[0], "sharded").unwrap() {
            // gofmt realigns what is generated: compare without white space.
            let held = std::fs::read_to_string(root.join("clients/go/sharded").join(name));
            let bare = |text: &str| text.split_whitespace().collect::<String>();
            assert!(
                bare(&held.unwrap_or_default()) == bare(&body),
                "clients/go/sharded/{name}: {regenerate}"
            );
        }
        let typescript = udb_schema::generate::typescript_at(&parts[0], "../../runtime").unwrap();
        let held = root.join("clients/typescript/test/sharded/unified_db.ts");
        assert!(
            std::fs::read_to_string(held).unwrap_or_default() == typescript,
            "clients/typescript/test/sharded/unified_db.ts is stale: generate it with a typescript generator block and point its imports at ../../runtime"
        );
        assert!(
            typescript.contains("client_rules"),
            "the rules travel in the model"
        );
    }

    /// What the client cannot hold exactly is refused by name, not approximated.
    #[test]
    fn what_the_client_cannot_hold_exactly_is_refused() {
        for (source, problem) in [
            ("model D {\n  id Int @id\n  body File\n}", "no Rust type"),
            (
                "model D {\n  id Int @id\n  cube Int[][][]\n}",
                "a list of lists of lists is not held",
            ),
            (
                "model D {\n  doc Json @id\n}",
                "a Json cannot be a key in the Rust client",
            ),
            (
                "model D {\n  at Float @id\n  es E[]\n}\nmodel E {\n  id Int @id\n  at Float\n  d D @relation(fields: [at], references: [at])\n}",
                "a relation over a Float is not held by the Rust client",
            ),
        ] {
            let error = one(source).unwrap_err();
            assert!(error.contains(problem), "{source}: {error}");
        }
        // A redis type the runtime does not hold.
        let dated = udb_schema::parse(
            "datasource cache {\n  provider \"redis\"\n}\nmodel Day {\n  id Int @id\n  on Date\n}\n",
        )
        .unwrap();
        assert_eq!(
            generate(&[dated], "app").unwrap_err(),
            "Day.on is Date; the Rust client of a redis datasource does not hold that type yet"
        );
    }

    /// What the generated code leans on in the runtime: every statement prepared once and
    /// kept, values as arguments, and a transaction that cannot outlive its future.
    #[test]
    fn the_runtime_keeps_its_promises_in_the_text() {
        for expected in [
            "conn.prepare_cached(sql)",
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "impl Drop for Tx {",
            "set_config('search_path', $1, true)",
            "to_regnamespace($1::text) IS NOT NULL",
            "SET LOCAL ROLE",
        ] {
            assert!(RUNTIME.contains(expected), "{expected}");
        }
        // Nothing in either runtime gives up on an error from a server.
        for runtime in [RUNTIME, RUNTIME_KV] {
            for banned in [".unwrap()", ".expect(", "panic!(", "unreachable!("] {
                assert!(!runtime.contains(banned), "{banned}");
            }
        }
        // Each model reads rows by position, keeps one statement per key lookup, and its
        // optional inputs leave their columns out.
        let blog = &generate(&parts("clients/go/blog.udb", &[]), "blog").unwrap()[1].1;
        for expected in [
            "const FIND_ONE: &'static str = \"SELECT \\\"id\\\", \\\"email\\\", \\\"name\\\", \\\"role\\\", \\\"created_at\\\" FROM \\\"public\\\".\\\"users\\\" WHERE \\\"id\\\" = $1\";",
            "if let Some(value) = input.role {",
            "pub fn new(email: impl Into<String>, name: impl Into<String>) -> Self {",
            "pub async fn reach_user_following(&self, key: &::uuid::Uuid, hops: u32) -> rt::Result<Vec<User>> {",
            "pub const ROLE_READER: &str = \"reader\";",
            "pub struct Auth {\n    pub role: String,\n    pub user_id: ::uuid::Uuid,\n}",
            "const ROUTED: bool = false;",
        ] {
            assert!(blog.contains(expected), "{expected}\n{blog}");
        }
    }
}
