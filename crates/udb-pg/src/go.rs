//! Generates a typed Go client for PostgreSQL: one file of models and one of runtime, in the
//! caller's package, depending only on pgx.
use crate::{Result, ident, qualified, search_parts};
use db_schema::{Model, Schema, Type};
use std::fmt::Write as _;

pub const MARKER: &str = "// @generated";
const RUNTIME: &str = include_str!("runtime.go");
/// Names the runtime declares; a model, enum or type with one of them would not compile.
const RESERVED: [&str; 17] = [
    "DB",
    "New",
    "Querier",
    "Cond",
    "All",
    "Raw",
    "Not",
    "Col",
    "Order",
    "Assign",
    "TextCol",
    "Vector",
    "VectorCol",
    "Metric",
    "Query",
    "Hit",
    "Near",
];

/// An exported Go name: the schema name with its first letter in upper case.
fn exported(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

/// A Go string literal.
fn quoted(text: &str) -> Result<String> {
    if text.chars().any(char::is_control) {
        return Err("a name or expression holds a control character".into());
    }
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// The Go type of a column, and whether its zero value `nil` already means absent.
fn column_type(ty: &Type) -> Result<(String, bool)> {
    Ok(match ty {
        Type::Bool => ("bool".into(), false),
        Type::Int => ("int64".into(), false),
        Type::Float => ("float64".into(), false),
        Type::Text | Type::Varchar(_) | Type::Uuid => ("string".into(), false),
        Type::Decimal { .. } => ("pgtype.Numeric".into(), false),
        Type::Bytes => ("[]byte".into(), true),
        Type::Timestamp | Type::TimestampP(_) | Type::Date => ("time.Time".into(), false),
        Type::Time | Type::TimeP(_) => ("pgtype.Time".into(), false),
        Type::Interval => ("pgtype.Interval".into(), false),
        Type::Json => ("json.RawMessage".into(), true),
        Type::Enum(name) | Type::Composite(name) => (exported(name), false),
        Type::Vector(_) => ("Vector".into(), true),
        Type::Array(inner) => (format!("[]{}", column_type(inner)?.0), true),
        Type::File | Type::Unsupported(_) => {
            return Err("File and Unsupported(...) fields have no Go type".into());
        }
    })
}

/// A column that may be absent: a pointer, unless `nil` already says so.
fn optional(ty: &Type) -> Result<String> {
    let (name, nilable) = column_type(ty)?;
    Ok(if nilable { name } else { format!("*{name}") })
}

/// The recursive query behind an `@@edge` model: records of `reached` within `$n` steps of the
/// start key over the edge table, nearest first, never the start itself.
fn traverse_sql(edge: &Model, near: &[String], far: &[String], reached: &Model) -> Result<String> {
    let missing = || format!("{}: edge refers to an undeclared field", edge.name);
    let columns = |m: &Model, fields: &[String], alias: &str| -> Result<Vec<String>> {
        let columns = m.columns(fields).ok_or_else(missing)?;
        Ok(columns
            .iter()
            .map(|c| format!("{alias}.{}", ident(c)))
            .collect())
    };
    let (from, to) = (columns(edge, near, "e")?, columns(edge, far, "e")?);
    let key = columns(reached, &reached.primary_key, "t")?;
    let all: Vec<String> = reached
        .scalars()
        .map(|(_, s)| format!("t.{}", ident(&s.column)))
        .collect();
    let keys: Vec<String> = (0..to.len()).map(|i| format!("k{i}")).collect();
    let reach: Vec<String> = keys.iter().map(|k| format!("r.{k}")).collect();
    let start: Vec<String> = (1..=to.len()).map(|i| format!("${i}")).collect();
    let (hops, edge_table) = (
        to.len() + 1,
        qualified(&(edge.namespace.clone(), edge.table.clone())),
    );
    let list = |items: &[String]| items.join(", ");
    Ok(format!(
        "WITH RECURSIVE reach({keys}, depth) AS (\
         SELECT {to}, 1 FROM {edge_table} e WHERE ({from}) = ({start}) AND ${hops} >= 1 \
         UNION SELECT {to}, r.depth + 1 FROM {edge_table} e JOIN reach r ON ({from}) = ({reach}) \
         WHERE r.depth < ${hops}) \
         SELECT {all} FROM {reached} t \
         JOIN (SELECT {keys}, min(depth) AS depth FROM reach GROUP BY {keys}) r ON ({key}) = ({reach}) \
         WHERE ({reach}) <> ({start}) ORDER BY r.depth, {key}",
        keys = list(&keys),
        to = list(&to),
        from = list(&from),
        start = list(&start),
        reach = list(&reach),
        all = list(&all),
        key = list(&key),
        reached = qualified(&(reached.namespace.clone(), reached.table.clone())),
    ))
}

fn models(schema: &Schema, package: &str) -> Result<String> {
    let mut w = String::new();
    let names = schema
        .enums
        .iter()
        .map(|e| &e.name)
        .chain(schema.types.iter().map(|t| &t.name))
        .chain(schema.models.iter().map(|m| &m.name));
    for name in names {
        if RESERVED.contains(&exported(name).as_str()) {
            return Err(format!(
                "{name} is a name the Go client uses itself; rename it"
            ));
        }
    }
    for e in &schema.enums {
        let name = exported(&e.name);
        let _ = writeln!(w, "type {name} string\n\nconst (");
        for value in &e.values {
            let _ = writeln!(w, "\t{name}{value} {name} = {}", quoted(value)?);
        }
        w += ")\n\n";
    }
    // Declared types are JSON objects; a nullable member may be absent.
    for t in &schema.types {
        let _ = writeln!(w, "type {} struct {{", exported(&t.name));
        for f in &t.fields {
            let (ty, tag) = match f.nullable {
                true => (optional(&f.ty)?, format!("{},omitempty", f.name)),
                false => (column_type(&f.ty)?.0, f.name.clone()),
            };
            let _ = writeln!(w, "\t{} {ty} `json:\"{tag}\"`", exported(&f.name));
        }
        w += "}\n\n";
    }
    let mut tables = String::new();
    let mut fields = String::new();
    let mut methods = String::new();
    for m in &schema.models {
        let name = exported(&m.name);
        let (mut record, mut create, mut cols) = (String::new(), String::new(), String::new());
        let (mut col_values, mut dests, mut required) =
            (String::new(), String::new(), String::new());
        let (mut optional_sets, mut columns) = (String::new(), Vec::new());
        let mut required_values = String::new();
        for (field, s) in m.scalars() {
            let context = |e: String| format!("{}.{field}: {e}", m.name);
            let (go, base) = (exported(field), column_type(&s.ty).map_err(context)?.0);
            let maybe = optional(&s.ty).map_err(context)?;
            let column = quoted(&ident(&s.column))?;
            let stored = if s.nullable { &maybe } else { &base };
            let _ = writeln!(record, "\t{go} {stored} `json:\"{field}\"`");
            let _ = write!(dests, "&m.{go}, ");
            columns.push(column.clone());
            let (col, value) = match &s.ty {
                Type::Text | Type::Varchar(_) => (
                    "TextCol".to_string(),
                    format!("TextCol{{Col[string]{{{column}}}}}"),
                ),
                Type::Vector(_) => (
                    "VectorCol".to_string(),
                    format!("VectorCol{{Col[Vector]{{{column}}}}}"),
                ),
                _ => (format!("Col[{base}]"), format!("Col[{base}]{{{column}}}")),
            };
            let _ = writeln!(cols, "\t{go} {col}");
            let _ = writeln!(col_values, "\t{go}: {value},");
            if s.nullable || s.default.is_some() {
                // nil leaves the column to its default, or NULL without one.
                let _ = writeln!(create, "\t{go} {maybe}");
                let value = if maybe.starts_with('*') {
                    format!("*in.{go}")
                } else {
                    format!("in.{go}")
                };
                let _ = writeln!(
                    optional_sets,
                    "\tif in.{go} != nil {{\n\t\tcolumns, values = append(columns, {column}), append(values, {value})\n\t}}"
                );
            } else {
                let _ = writeln!(create, "\t{go} {base}");
                let _ = write!(required, "{column}, ");
                let _ = write!(required_values, "in.{go}, ");
            }
        }
        let _ = writeln!(w, "type {name} struct {{\n{record}}}\n");
        let _ = writeln!(
            w,
            "// {name}Create is the input of {name}.Create. A nil field takes the column's default, or NULL.\ntype {name}Create struct {{\n{create}}}\n"
        );
        let _ = writeln!(
            w,
            "// {name}Cols are {name}'s columns, for conditions, ordering and updates.\nvar {name}Cols = struct {{\n{cols}}}{{\n{col_values}}}\n"
        );
        let _ = writeln!(
            w,
            "func dests{name}(m *{name}) []any {{\n\treturn []any{{{}}}\n}}\n",
            dests.trim_end_matches(", ")
        );
        let _ = writeln!(
            w,
            "func insert{name}(in {name}Create) ([]string, []any) {{\n\tcolumns, values := []string{{{}}}, []any{{{}}}\n{optional_sets}\treturn columns, values\n}}\n",
            required.trim_end_matches(", "),
            required_values.trim_end_matches(", ")
        );
        let key = m.columns(&m.primary_key).unwrap_or_default();
        let key: Vec<String> = key
            .iter()
            .map(|c| quoted(&ident(c)))
            .collect::<Result<_>>()?;
        let mut search = String::new();
        for s in &m.search {
            let (config, document, weights) = search_parts(m, s)?;
            // ts_rank takes weights in D, C, B, A order, each at most 1.
            let scale: Vec<String> = (0..4)
                .rev()
                .map(|i| (weights.get(i).unwrap_or(&0.0) / weights[0]).to_string())
                .collect();
            let _ = write!(
                search,
                "{}: {{document: {}, config: {}, weights: {}}}, ",
                quoted(&s.name)?,
                quoted(&document)?,
                quoted(&config)?,
                quoted(&format!("{{{}}}", scale.join(",")))?
            );
        }
        let _ = writeln!(fields, "\t{name} Table[{name}, {name}Create]");
        let _ = writeln!(
            tables,
            "\t\t{name}: Table[{name}, {name}Create]{{q: q, name: {}, columns: []string{{{}}}, key: []string{{{}}}, dests: dests{name}, insert: insert{name}, search: map[string]searchIndex{{{}}}}},",
            quoted(&qualified(&(m.namespace.clone(), m.table.clone())))?,
            columns.join(", "),
            key.join(", "),
            search.trim_end_matches(", ")
        );
        if let Some(edge) = &m.edge {
            let model = |name: &str| {
                schema
                    .model(name)
                    .ok_or_else(|| format!("unknown model {name}"))
            };
            let (from, to) = (model(&edge.from_model)?, model(&edge.to_model)?);
            for (suffix, start, reached, near, far, doc) in [
                ("", from, to, &edge.from_fields, &edge.to_fields, "from"),
                (
                    "Inbound",
                    to,
                    from,
                    &edge.to_fields,
                    &edge.from_fields,
                    "to",
                ),
            ] {
                let (mut params, mut args) = (String::new(), String::new());
                for (i, field) in start.primary_key.iter().enumerate() {
                    let ty = &start
                        .scalar(field)
                        .ok_or_else(|| format!("unknown field {field}"))?
                        .ty;
                    let _ = write!(params, "key{i} {}, ", column_type(ty)?.0);
                    let _ = write!(args, "key{i}, ");
                }
                let reached_name = exported(&reached.name);
                let _ = writeln!(
                    methods,
                    "// Reach{name}{suffix} returns the {reached_name} records within `hops` steps (at most 8) of the\n// {} record with this primary key, following {name} edges {doc} it, nearest first.\nfunc (d *DB) Reach{name}{suffix}(ctx context.Context, {params}hops int) ([]{reached_name}, error) {{\n\tif hops < 0 || hops > 8 {{\n\t\treturn nil, errors.New(\"hops must be 0 to 8\")\n\t}}\n\treturn queryAll(ctx, d.q, dests{reached_name}, nil, {}, {args}hops)\n}}\n",
                    exported(&start.name),
                    quoted(&traverse_sql(m, near, far, reached)?)?
                );
            }
        }
    }
    let _ = writeln!(
        w,
        "// DB is the client: one Table per model.\ntype DB struct {{\n\tq Querier\n{fields}}}\n"
    );
    let _ = writeln!(
        w,
        "// New returns a client on a *pgxpool.Pool, a *pgx.Conn or a pgx.Tx.\nfunc New(q Querier) *DB {{\n\treturn &DB{{\n\t\tq: q,\n{tables}\t}}\n}}\n"
    );
    w += "// Tx runs work in one transaction: committed if it returns nil, rolled back otherwise.\n// Use tx, not the outer client, inside.\nfunc (d *DB) Tx(ctx context.Context, work func(tx *DB) error) error {\n\treturn pgx.BeginFunc(ctx, d.q, func(tx pgx.Tx) error { return work(New(tx)) })\n}\n";
    if !methods.is_empty() {
        w += "\n";
        w += methods.trim_end();
        w += "\n";
    }
    // Go refuses an unused import, so only what the body names is imported.
    let mut imports = vec!["\"context\""];
    for (package, import) in [
        ("json.", "\"encoding/json\""),
        ("errors.", "\"errors\""),
        ("time.", "\"time\""),
    ] {
        if w.contains(package) {
            imports.push(import);
        }
    }
    imports.push("\n\t\"github.com/jackc/pgx/v5\"");
    if w.contains("pgtype.") {
        imports.push("\"github.com/jackc/pgx/v5/pgtype\"");
    }
    Ok(format!(
        "{MARKER} by udb from a schema file. Do not edit.\npackage {package}\n\nimport (\n\t{}\n)\n\n{w}",
        imports.join("\n\t")
    ))
}

/// The files of a Go client, by name. `package` is the Go package they declare.
pub fn generate(schema: &Schema, package: &str) -> Result<Vec<(&'static str, String)>> {
    schema.validate().map_err(|e| e.to_string())?;
    if !db_schema::valid_name(package) {
        return Err(format!("{package} is not a Go package name"));
    }
    let runtime = RUNTIME.replacen("package runtime", &format!("package {package}"), 1);
    Ok(vec![
        ("unified_db.go", models(schema, package)?),
        (
            "unified_db_runtime.go",
            format!("{MARKER} by udb. Do not edit.\n{runtime}"),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOG: &str = include_str!("../../../clients/typescript/examples/postgres/blog.udb");

    fn files(source: &str) -> Result<Vec<(&'static str, String)>> {
        generate(
            &db_schema::parse(source).map_err(|e| e.to_string())?,
            "blog",
        )
    }

    #[test]
    fn the_checked_in_go_client_carries_the_current_runtime_and_models() {
        let files = files(BLOG).unwrap();
        // gofmt leaves the runtime as written, so the checked-in copy is exactly this.
        assert_eq!(
            files[1].1,
            include_str!("../../../clients/go/unified_db_runtime.go")
        );
        // gofmt realigns the models, so compare them without spacing.
        let dense = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            dense(&files[0].1),
            dense(include_str!("../../../clients/go/unified_db.go")),
            "regenerate: udb generate clients/typescript/examples/postgres/blog.udb --out clients/go --package blog"
        );
    }

    #[test]
    fn defaults_are_optional_inputs_and_unsupported_schemas_are_refused() {
        let models = &files(BLOG).unwrap()[0].1;
        // A defaulted or nullable column is a nil-able create input; a required one is not.
        assert!(models.contains("\tViews *int64\n") && models.contains("\tTitle string\n"));
        assert!(
            models.contains("\tEmbedding Vector\n")
                && models.contains("RoleADMIN Role = \"ADMIN\"")
        );
        assert!(models.contains("func (d *DB) ReachFollowsInbound("));

        let file = "model Doc {\n  id Int @id\n  body File\n}";
        assert!(files(file).unwrap_err().contains("no Go type"));
        let reserved = "model Query {\n  id Int @id\n}";
        assert!(files(reserved).unwrap_err().contains("rename"));
        let schema = db_schema::parse("model T {\n  id Int @id\n}").unwrap();
        assert!(generate(&schema, "not a package").is_err());
    }
}
