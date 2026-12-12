//! The Go client of a redis datasource: a row type, an input type and a store per model,
//! typed fields for conditions and updates, and one method per routine. Like the TypeScript
//! one it holds no storage logic: each call is one `FCALL` of the library `udb push` loads
//! (`redis_fn`), over a `Redis` the program implements with its own driver.
use crate::Result;
use std::fmt::Write as _;
use udb_schema::logic::RoutineKind;
use udb_schema::{Model, Schema, Type};

const RUNTIME: &str = include_str!("runtime_kv.go");

/// Names the runtime and the generated file hold themselves.
const RESERVED: [&str; 9] = [
    "DB", "New", "Redis", "Error", "Cond", "Change", "Field", "Query", "Store",
];

fn exported(name: &str) -> String {
    let mut chars = name.chars();
    (chars.next())
        .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}
fn quoted(text: &str) -> Result<String> {
    if text.chars().any(char::is_control) {
        return Err("a name holds a control character".into());
    }
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// A column's Go type, and the runtime functions that write and read it.
fn codec(ty: &Type, what: &str) -> Result<(String, String, String)> {
    let plain = |go: &str, name: &str| (go.to_string(), format!("enc{name}"), format!("dec{name}"));
    Ok(match ty {
        Type::Bool => plain("bool", "Bool"),
        Type::Int => plain("int64", "Int"),
        Type::Float => plain("float64", "Float"),
        Type::Text | Type::Varchar(_) => plain("string", "Text[string]"),
        Type::Enum(name) => plain(&exported(name), &format!("Text[{}]", exported(name))),
        Type::Uuid => plain("string", "Uuid"),
        Type::Timestamp | Type::TimestampP(_) => plain("time.Time", "Time"),
        Type::Bytes => plain("[]byte", "Bytes"),
        Type::Json => plain("json.RawMessage", "JSON"),
        Type::Array(inner) => {
            let (go, enc, dec) = codec(inner, what)?;
            (
                format!("[]{go}"),
                format!("encList({enc})"),
                format!("decList({dec})"),
            )
        }
        other => {
            return Err(format!(
                "{what} is {}; the Go client of a redis datasource does not hold that type yet",
                udb_schema::type_name(other)
            ));
        }
    })
}
/// Whether the Go type has `nil` already, so an absent value needs no pointer.
fn nilable(ty: &Type) -> bool {
    matches!(ty, Type::Bytes | Type::Json | Type::Array(_))
}

/// Writes a model's types and codecs; gives its Go name, its key's type and the values a
/// key `k` is sent as.
fn model(m: &Model, w: &mut String) -> Result<(String, String, String)> {
    let name = exported(&m.name);
    let (mut row, mut input, mut fields) = (String::new(), String::new(), String::new());
    let (mut read, mut write) = (String::new(), String::new());
    for (field, s) in m.scalars() {
        let what = format!("{}.{field}", m.name);
        let (go, enc, dec) = codec(&s.ty, &what)?;
        let (member, key) = (exported(field), quoted(field)?);
        let pointer = |optional: bool| match optional && !nilable(&s.ty) {
            true => format!("*{go}"),
            false => go.clone(),
        };
        let _ = writeln!(row, "\t{member} {}", pointer(s.nullable));
        // A write may leave out what is nullable or has a default.
        let optional = s.nullable || s.default.is_some();
        let _ = writeln!(input, "\t{member} {}", pointer(optional));
        let _ = writeln!(fields, "\t{member}: Field[{go}]{{{key}, {enc}}},");
        let decode = match (s.nullable, nilable(&s.ty)) {
            (false, _) => format!("{dec}(m[{key}])"),
            (true, true) => format!("decNil(m[{key}], {dec})"),
            (true, false) => format!("decOpt(m[{key}], {dec})"),
        };
        let _ = writeln!(
            read,
            "\tif r.{member}, err = {decode}; err != nil {{\n\t\treturn nil, fmt.Errorf(\"{field}: %w\", err)\n\t}}"
        );
        let add = |value: &str| format!("f, v = append(f, {key}), append(v, {enc}({value}))");
        let _ = match (optional, nilable(&s.ty)) {
            (false, _) => writeln!(write, "\t{}", add(&format!("r.{member}"))),
            (true, true) => writeln!(
                write,
                "\tif r.{member} != nil {{\n\t\t{}\n\t}}",
                add(&format!("r.{member}"))
            ),
            (true, false) => writeln!(
                write,
                "\tif r.{member} != nil {{\n\t\t{}\n\t}}",
                add(&format!("*r.{member}"))
            ),
        };
    }
    // A key of one field is its value; of several, a struct of them.
    let parts: Vec<(String, String, String)> = (m.primary_key.iter())
        .filter_map(|k| m.scalar(k).map(|s| (k, s)))
        .map(|(k, s)| codec(&s.ty, k).map(|(go, enc, _)| (exported(k), go, enc)))
        .collect::<Result<_>>()?;
    let (key_type, key_values) = match parts.as_slice() {
        [(_, go, enc)] => (go.clone(), format!("{enc}(k)")),
        parts => {
            let members: Vec<String> = parts.iter().map(|(n, go, _)| format!("{n} {go}")).collect();
            let values: Vec<String> = (parts.iter())
                .map(|(n, _, enc)| format!("{enc}(k.{n})"))
                .collect();
            let _ = writeln!(
                w,
                "// {name}Key is the key of a {name}.\ntype {name}Key struct {{\n\t{}\n}}\n",
                members.join("\n\t")
            );
            (format!("{name}Key"), values.join(", "))
        }
    };
    let _ = write!(
        w,
        "// {name} is a row of {name}.\ntype {name} struct {{\n{row}}}\n\n\
         // {name}Input is a {name} to write. A nil field takes its default, or null.\ntype {name}Input struct {{\n{input}}}\n\n\
         // {name}Fields are {name}'s fields, for conditions and updates.\nvar {name}Fields = struct {{\n"
    );
    for (field, s) in m.scalars() {
        let _ = writeln!(w, "\t{} Field[{}]", exported(field), codec(&s.ty, field)?.0);
    }
    let _ = write!(
        w,
        "}}{{\n{fields}}}\n\n\
         func read{name}(m map[string]string) (*{name}, error) {{\n\tvar r {name}\n\tvar err error\n{read}\treturn &r, nil\n}}\n\n\
         func write{name}(r {name}Input) (f, v []string) {{\n{write}\treturn f, v\n}}\n\n"
    );
    Ok((name, key_type, key_values))
}

/// One method per function and procedure: its arguments in their stored form, its result
/// read back.
fn routines(schema: &Schema, w: &mut String) -> Result<()> {
    for r in &schema.routines {
        let returns = match &r.kind {
            RoutineKind::Function { returns } => Some(returns),
            RoutineKind::Procedure => None,
            _ => continue,
        };
        let method = exported(&r.name);
        let (mut params, mut args) = (String::new(), Vec::new());
        for p in &r.params {
            if ["ctx", "d", "text", "err", "out"].contains(&p.name.as_str()) {
                return Err(format!(
                    "{}: `{}` cannot name a parameter in Go; rename it",
                    r.name, p.name
                ));
            }
            let (go, enc, _) = codec(&p.ty, &format!("{}: `{}`", r.name, p.name))?;
            let _ = write!(params, ", {} {go}", p.name);
            args.push(format!(", {enc}({})", p.name));
        }
        let chunk = udb_schema::logic::chunked(r);
        let call = format!(
            "{}(ctx, d.redis, lib, {}{})",
            match chunk {
                Some(_) => "chunked",
                None => "routine",
            },
            quoted(&r.name)?,
            args.concat()
        );
        let _ = match returns {
            Some(ty) => {
                let (go, _, dec) = codec(ty, &format!("the result of {}", r.name))?;
                writeln!(
                    w,
                    "// {method} is the schema's `{}` function: one call on the server; nil when it returns null.\nfunc (d *DB) {method}(ctx context.Context{params}) (*{go}, error) {{\n\ttext, err := {call}\n\tif err != nil {{\n\t\treturn nil, err\n\t}}\n\treturn decOpt(text, {dec})\n}}\n",
                    r.name
                )
            }
            None if chunk.is_some() => writeln!(
                w,
                "// {method} is the schema's `{}` procedure: one call on the server for every {} rows,\n// repeated until they are done. Each call is alone and whole; the calls together are not.\nfunc (d *DB) {method}(ctx context.Context{params}) error {{\n\treturn {call}\n}}\n",
                r.name,
                chunk.unwrap_or_default()
            ),
            None => writeln!(
                w,
                "// {method} is the schema's `{}` procedure: one call on the server, alone and whole.\nfunc (d *DB) {method}(ctx context.Context{params}) error {{\n\t_, err := {call}\n\treturn err\n}}\n",
                r.name
            ),
        };
    }
    Ok(())
}

/// `unified_db.go` for one redis datasource's part of a schema (`Schema::narrow`).
pub fn generate(schema: &Schema, package: &str) -> Result<Vec<(&'static str, String)>> {
    schema.validate().map_err(|e| e.to_string())?;
    runtime(package)?;
    let source = schema
        .datasource()
        .ok_or("the schema part has no datasource")?;
    let names = (schema.enums.iter().map(|e| &e.name)).chain(schema.models.iter().map(|m| &m.name));
    for name in names {
        if RESERVED.contains(&exported(name).as_str()) {
            return Err(format!(
                "{name} is a name the Go client uses itself; rename it"
            ));
        }
    }
    let mut w = String::new();
    for e in &schema.enums {
        let name = exported(&e.name);
        let _ = writeln!(w, "type {name} string\n\nconst (");
        for value in &e.values {
            let _ = writeln!(w, "\t{name}{value} {name} = {}", quoted(value)?);
        }
        w += ")\n\n";
    }
    let (mut members, mut made) = (String::new(), String::new());
    for m in &schema.models {
        let (name, key, values) = model(m, &mut w)?;
        let store = format!("Store[{name}, {name}Input, {key}]");
        let _ = writeln!(members, "\t{name} *{store}");
        let _ = writeln!(
            made,
            "\t\t{name}: &{store}{{redis, lib, {}, func(k {key}) []string {{ return []string{{{values}}} }}, write{name}, read{name}}},",
            quoted(&m.name)?
        );
    }
    let _ = write!(
        w,
        "// lib is the function library of this datasource, loaded by udb push.\nconst lib = {}\n\n\
         // DB is the generated client: one store per model over one Redis connection. Every call\n// is one function of the library.\ntype DB struct {{\n\tredis Redis\n{members}}}\n\n\
         // New makes a client over a Redis the program implements with its own driver.\nfunc New(redis Redis) *DB {{\n\treturn &DB{{\n\t\tredis: redis,\n{made}\t}}\n}}\n\n",
        quoted(&crate::redis_fn::name(&source.name))?
    );
    routines(schema, &mut w)?;
    let mut imports = vec!["\"context\"", "\"fmt\""];
    if w.contains("json.RawMessage") {
        imports.push("\"encoding/json\"");
    }
    if w.contains("time.Time") {
        imports.push("\"time\"");
    }
    imports.sort();
    let head = format!(
        "// @generated by udb from a schema file. Do not edit.\npackage {package}\n\nimport (\n\t{}\n)\n\n",
        imports.join("\n\t")
    );
    Ok(vec![("unified_db.go", head + &w)])
}

/// The runtime a Go client of a redis datasource runs on, as package `package`: written
/// once as `unified_db_runtime.go` and then the user's (see `udb_schema::owned`).
pub fn runtime(package: &str) -> Result<String> {
    if !udb_schema::valid_name(package) {
        return Err(format!("{package} is not a Go package name"));
    }
    Ok(RUNTIME.replacen("package runtime", &format!("package {package}"), 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checked-in Go client of the redis test schema is what the generator writes today,
    /// and its runtime the current one: the Go tests run against both.
    #[test]
    fn the_checked_in_go_redis_client_is_current() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let schema =
            udb_schema::parse_file(&root.join("clients/typescript/test/kv/cache.udb")).unwrap();
        let files = generate(&schema.narrow("cache"), "cache").unwrap();
        let dense = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let regenerate =
            "regenerate: udb generate clients/typescript/test/kv/cache.udb --upgrade-runtime --yes";
        assert_eq!(
            dense(&files[0].1),
            dense(include_str!("../../../clients/go/cache/unified_db.go")),
            "{regenerate}"
        );
        assert_eq!(
            udb_schema::owned::with_header(&runtime("cache").unwrap()),
            include_str!("../../../clients/go/cache/unified_db_runtime.go"),
            "{regenerate}"
        );
        let generated = &files[0].1;
        for expected in [
            "const lib = \"udb_cache\"",
            "type MemberKey struct {\n\tTeamId int64\n\tUserId string\n}",
            // A nullable or defaulted field may be left out of a write; a required one may not.
            "\tTier *Tier\n",
            "\tToken string\n",
            "Visit: &Store[Visit, VisitInput, string]{redis, lib, \"Visit\", func(k string) []string { return []string{encUuid(k)} }, writeVisit, readVisit},",
            "func (d *DB) Visits(ctx context.Context, customerId int64) (*int64, error) {",
            "func (d *DB) Forget(ctx context.Context, customerId int64) error {",
        ] {
            assert!(generated.contains(expected), "{expected}\n{generated}");
        }
        // A type the Go runtime does not hold is refused by name, not written wrongly.
        let dated = udb_schema::parse(
            "datasource cache {\n  provider \"redis\"\n}\nmodel Day {\n  id Int @id\n  on Date\n}\n",
        )
        .unwrap();
        assert_eq!(
            generate(&dated, "cache").unwrap_err(),
            "Day.on is Date; the Go client of a redis datasource does not hold that type yet"
        );
    }
}
