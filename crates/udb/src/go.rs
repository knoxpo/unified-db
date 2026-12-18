//! Generates a typed Go client for PostgreSQL: one file of models and one of runtime, in the
//! caller's package, over database/sql: it imports only the standard library.
use crate::{Result, ident, pg_type, qualified, search_parts};
use std::fmt::Write as _;
use udb_schema::{Arity, Model, Schema, Shard, Type};

pub const MARKER: &str = "// @generated";
const RUNTIME: &str = include_str!("runtime.go");
/// Names the runtime declares; a model, enum or type with one of them would not compile.
const RESERVED: [&str; 38] = [
    "Operand",
    "Column",
    "NumCol",
    "DecimalCol",
    "TimeCol",
    "ListCol",
    "JSONCol",
    "Agg",
    "Aggregate",
    "CountRows",
    "Totals",
    "GroupQuery",
    "Grouped",
    "ToOne",
    "DB",
    "New",
    "Querier",
    "Cond",
    "All",
    "Raw",
    "Not",
    "Col",
    "OrderBy",
    "Assign",
    "TextCol",
    "Vector",
    "VectorCol",
    "Metric",
    "Query",
    "Hit",
    "Near",
    "Decimal",
    "TimeOfDay",
    "Interval",
    "InTenant",
    "SQLState",
    "Redis",
    "ActionError",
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
        Type::Decimal { .. } => ("Decimal".into(), false),
        Type::Bytes => ("[]byte".into(), true),
        Type::Timestamp | Type::TimestampP(_) | Type::Date => ("time.Time".into(), false),
        Type::Time | Type::TimeP(_) => ("TimeOfDay".into(), false),
        Type::Interval => ("Interval".into(), false),
        Type::Json => ("json.RawMessage".into(), true),
        Type::Enum(name) | Type::Composite(name) => (exported(name), false),
        Type::Vector(_) => ("Vector".into(), true),
        Type::Array(inner) => (format!("[]{}", column_type(inner)?.0), true),
        Type::File => {
            return Err("File fields have no Go type".into());
        }
    })
}

/// How a column is read when database/sql cannot scan its Go type itself: a declared type
/// (JSON, also in a list) or a PostgreSQL array.
fn scanner(ty: &Type) -> Option<&'static str> {
    let mut inner = ty;
    while let Type::Array(element) = inner {
        inner = element;
    }
    match (ty, inner) {
        (_, Type::Composite(_)) => Some("scanJSON"),
        (Type::Array(_), _) => Some("scanArray"),
        _ => None,
    }
}

/// A column that may be absent: a pointer, unless `nil` already says so.
fn optional(ty: &Type) -> Result<String> {
    let (name, nilable) = column_type(ty)?;
    Ok(if nilable { name } else { format!("*{name}") })
}

/// The type of a column in `…Cols` and the Go expression that makes it, from the column's
/// quoted SQL name: each type gets the conditions and aggregates PostgreSQL serves for it.
fn column_kind(ty: &Type, column: &str) -> Result<(String, String)> {
    let base = column_type(ty)?.0;
    Ok(match ty {
        Type::Text | Type::Varchar(_) => ("TextCol".into(), format!("textCol({column})")),
        Type::Vector(_) => ("VectorCol".into(), format!("vectorCol({column})")),
        Type::Int | Type::Float => (
            format!("NumCol[{base}]"),
            format!("numCol[{base}]({column})"),
        ),
        Type::Decimal { .. } => ("DecimalCol".into(), format!("decimalCol({column})")),
        Type::Timestamp | Type::TimestampP(_) | Type::Date => {
            ("TimeCol".into(), format!("timeCol({column})"))
        }
        Type::Json => (
            format!("JSONCol[{base}]"),
            format!("jsonCol[{base}]({column})"),
        ),
        // A declared type: containment, and its members through Member.
        Type::Composite(name) => {
            let name = exported(name);
            (
                format!("{name}Col"),
                format!(
                    "{name}Col{{jsonCol[{name}]({column}), {name}Members{{jsonPath({column})}}}}"
                ),
            )
        }
        // A list of a declared type is one JSON value; any other list a PostgreSQL array.
        Type::Array(_) if scanner(ty) == Some("scanJSON") => (
            format!("JSONCol[{base}]"),
            format!("jsonCol[{base}]({column})"),
        ),
        Type::Array(inner) if !matches!(**inner, Type::Array(_)) => {
            let element = column_type(inner)?.0;
            (
                format!("ListCol[{element}]"),
                format!("listCol[{element}]({column})"),
            )
        }
        _ => (format!("Col[{base}]"), format!("col[{base}]({column})")),
    })
}

/// Per declared type: `…Members`, its members inside a JSON column as operands of
/// conditions, read as the member's type the way PostgreSQL's `->>` and a cast read them,
/// and `…Col`, a column holding it. Lists and free `Json` members have no member condition.
fn members(t: &udb_schema::TypeDef, w: &mut String) -> Result<()> {
    let name = exported(&t.name);
    for made in [format!("{name}Col"), format!("{name}Members")] {
        if RESERVED.contains(&made.as_str()) {
            return Err(format!(
                "type {}: the Go client names a type {made} itself; rename the type",
                t.name
            ));
        }
    }
    let (mut methods, mut example) = (String::new(), None);
    for f in &t.fields {
        let (go, key) = (exported(&f.name), quoted(&f.name)?);
        if matches!(
            f.ty,
            Type::Bool | Type::Int | Type::Float | Type::Text | Type::Enum(_) | Type::Composite(_)
        ) {
            example.get_or_insert_with(|| go.clone());
        }
        let cast = match &f.ty {
            Type::Bool => "boolean",
            Type::Int => "bigint",
            Type::Float => "float8",
            Type::Text | Type::Enum(_) => "",
            Type::Composite(inner) => {
                let inner = exported(inner);
                let _ = writeln!(
                    methods,
                    "// {go} is the {inner} at `{}`; absent, its members are NULL.\nfunc (m {name}Members) {go}() {inner}Members {{\n\treturn {inner}Members{{m.p.object({key})}}\n}}\n",
                    f.name
                );
                continue;
            }
            _ => continue,
        };
        let ty = column_type(&f.ty)?.0;
        let _ = writeln!(
            methods,
            "// {go} is the member `{}`; absent or null, it is NULL.\nfunc (m {name}Members) {go}() Operand[{ty}] {{\n\treturn member[{ty}](m.p, {key}, {})\n}}\n",
            f.name,
            quoted(cast)?
        );
    }
    let _ = writeln!(
        w,
        "// {name}Members are the members of a {name} inside a JSON column, for conditions.\ntype {name}Members struct{{ p jsonPath }}\n\n{methods}// {name}Col is a column holding a {name}: Contains, and conditions on its members through\n// Member{}.\ntype {name}Col struct {{\n\tJSONCol[{name}]\n\tMember {name}Members\n}}\n",
        example.map_or(String::new(), |go| format!(", such as Member.{go}()"))
    );
    Ok(())
}

/// For each relation a create may write: a field on `…Create`, and `nested…` and `create…`,
/// which write a to-one parent first (connected or created), then the row, then the records
/// that point at it, filling the key fields of each from the other. False when the model has
/// no relation.
fn nested_writes(
    schema: &Schema,
    m: &Model,
    create: &mut String,
    methods: &mut String,
) -> Result<bool> {
    let name = exported(&m.name);
    // Whether a field is a pointer on the create input, and on the record.
    let pointer = |model: &Model, field: &str, input: bool| -> Result<bool> {
        let s = model
            .scalar(field)
            .ok_or_else(|| format!("{}.{field}: refers to an undeclared field", model.name))?;
        let optional = optional(&s.ty)?.starts_with('*');
        Ok(optional && (s.nullable || (input && s.default.is_some())))
    };
    // `dst = src` between a create input's field and a record's.
    let assign = |dst: String, dst_ptr: bool, src: String, src_ptr: bool, what: &str| match (
        dst_ptr, src_ptr,
    ) {
        (true, false) => format!("\t{dst} = refTo({src})\n"),
        (false, true) => format!(
            "\tif {src} == nil {{\n\t\treturn zero, errors.New({})\n\t}}\n\t{dst} = *{src}\n",
            quoted(&format!("{what}: the key it points at is NULL")).unwrap_or_default()
        ),
        _ => format!("\t{dst} = {src}\n"),
    };
    let (mut any, mut parents, mut take, mut children) =
        (Vec::new(), String::new(), String::new(), String::new());
    for (i, (field, r)) in m.relations().enumerate() {
        let missing = || format!("{}.{field}: refers to an undeclared field", m.name);
        let target = schema.model(&r.model).ok_or_else(missing)?;
        let (go, other) = (exported(field), exported(&target.name));
        let what = format!("{}.{field}", m.name);
        if r.owns_key() {
            let _ = writeln!(
                create,
                "\t// {go}, when set, connects or creates the {other} this record points at, and fills\n\t// its key fields.\n\t{go} *ToOne[{other}Create]"
            );
            let _ = write!(
                parents,
                "\tif in.{go} != nil {{\n\t\tparent, err := toOne(ctx, d.{other}, in.{go})\n\t\tif err != nil {{\n\t\t\treturn zero, err\n\t\t}}\n"
            );
            for (local, remote) in r.fields.iter().zip(&r.references) {
                let line = assign(
                    format!("in.{}", exported(local)),
                    pointer(m, local, true)?,
                    format!("parent.{}", exported(remote)),
                    pointer(target, remote, false)?,
                    &what,
                );
                parents += &line;
            }
            let _ = writeln!(parents, "\t\tin.{go} = nil\n\t}}");
            any.push(format!("in.{go} != nil"));
            continue;
        }
        let (_, owner) = schema.owner(m, r).ok_or_else(missing)?;
        let many = r.arity == Arity::Many;
        let var = format!("rel{i}");
        let _ = writeln!(
            create,
            "\t// {go}, when set, are created after this record, pointing at it.\n\t{go} {}{other}Create",
            if many { "[]" } else { "*" }
        );
        let _ = writeln!(take, "\t{var} := in.{go}\n\tin.{go} = nil");
        let mut fill = String::new();
        for (local, remote) in owner.references.iter().zip(&owner.fields) {
            fill += &assign(
                format!("child.{}", exported(remote)),
                pointer(target, remote, true)?,
                format!("row.{}", exported(local)),
                pointer(m, local, false)?,
                &what,
            );
        }
        let (head, check) = match many {
            true => (
                format!("\tfor _, child := range {var} {{\n"),
                format!("len(in.{go}) > 0"),
            ),
            false => (
                format!("\tif {var} != nil {{\n\t\tchild := *{var}\n"),
                format!("in.{go} != nil"),
            ),
        };
        let _ = write!(
            children,
            "{head}{}\t\tif _, err := d.{other}.Create(ctx, child); err != nil {{\n\t\t\treturn zero, err\n\t\t}}\n\t}}\n",
            fill
        );
        any.push(check);
    }
    if any.is_empty() {
        return Ok(false);
    }
    let _ = writeln!(
        methods,
        "// nested{name} says a {name}Create also writes related records.\nfunc nested{name}(in {name}Create) bool {{\n\treturn {}\n}}\n\n\
         // create{name} writes a {name}Create with its related records, inside the transaction\n// Create opened: a to-one parent first, then the row, then the records that point at it.\nfunc create{name}(ctx context.Context, d *DB, in {name}Create) ({name}, error) {{\n\tvar zero {name}\n{parents}{take}\trow, err := d.{name}.Create(ctx, in)\n\tif err != nil {{\n\t\treturn zero, err\n\t}}\n{children}\treturn row, nil\n}}\n",
        any.join(" || ")
    );
    Ok(true)
}

/// How SQL names a model's table. A tenant table has no schema: the connection's search path,
/// set by `InTenant` for one transaction, picks the tenant.
pub(crate) fn table_ref(m: &Model) -> String {
    match m.tenant {
        true => ident(&m.table),
        false => qualified(&(m.namespace.clone(), m.table.clone())),
    }
}

/// The recursive query behind an edge model: records of `reached` within `$n` steps of the
/// start key over the edge table, nearest first, never the start itself when both ends are one model.
pub(crate) fn traverse_sql(
    edge: &Model,
    near: &[String],
    far: &[String],
    reached: &Model,
) -> Result<String> {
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
    let (hops, edge_table) = (to.len() + 1, table_ref(edge));
    let list = |items: &[String]| items.join(", ");
    // Between two models a reached key may equal the start key without being the start.
    let same = edge
        .edge
        .as_ref()
        .is_some_and(|e| e.from_model == e.to_model);
    let skip_start = match same {
        true => format!("WHERE ({}) <> ({}) ", list(&reach), list(&start)),
        false => String::new(),
    };
    Ok(format!(
        "WITH RECURSIVE reach({keys}, depth) AS (\
         SELECT {to}, 1 FROM {edge_table} e WHERE ({from}) = ({start}) AND ${hops} >= 1 \
         UNION SELECT {to}, r.depth + 1 FROM {edge_table} e JOIN reach r ON ({from}) = ({reach}) \
         WHERE r.depth < ${hops}) \
         SELECT {all} FROM {reached} t \
         JOIN (SELECT {keys}, min(depth) AS depth FROM reach GROUP BY {keys}) r ON ({key}) = ({reach}) \
         {skip_start}ORDER BY r.depth, {key}",
        keys = list(&keys),
        to = list(&to),
        from = list(&from),
        start = list(&start),
        reach = list(&reach),
        all = list(&all),
        key = list(&key),
        reached = table_ref(reached),
    ))
}

/// For each relation of a model: a field on its struct, a `Load…` method that fills the field
/// on many records with one query, and a `Where…` condition over the related records.
fn relations(schema: &Schema, m: &Model, record: &mut String, methods: &mut String) -> Result<()> {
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
        let columns = |model: &Model, fields: &[String]| -> Result<String> {
            let columns = model.columns(fields).ok_or_else(missing)?;
            let quoted: Vec<String> = columns
                .iter()
                .map(|c| quoted(&ident(c)))
                .collect::<Result<_>>()?;
            Ok(quoted.join(", "))
        };
        // The key of a record as Go values; nil when a nullable part is NULL.
        let key = |model: &Model, fields: &[String], var: &str| -> Result<String> {
            let (mut guard, mut values) = (String::new(), Vec::new());
            for f in fields {
                let scalar = model.scalar(f).ok_or_else(missing)?;
                let go = exported(f);
                if scalar.nullable && optional(&scalar.ty)?.starts_with('*') {
                    let _ = writeln!(guard, "if {var}.{go} == nil {{\nreturn nil\n}}");
                    values.push(format!("*{var}.{go}"));
                } else {
                    values.push(format!("{var}.{go}"));
                }
            }
            Ok(format!("{guard}return []any{{{}}}", values.join(", ")))
        };
        let (go, other) = (exported(field), exported(&target.name));
        let (remote_columns, table) = (columns(target, &remote)?, quoted(&table_ref(target))?);
        let target_name = quoted(&target.name)?;
        let (ty, set, what) = match many {
            true => (
                format!("[]{other}"),
                "found",
                format!("the {other} records of"),
            ),
            false => (
                format!("*{other}"),
                "first(found)",
                format!("the {other} of"),
            ),
        };
        let _ = writeln!(
            record,
            "\t// Filled by Load{name}{go}, never by a query.\n\t{go} {ty} `json:\"{field},omitempty\"`"
        );
        let _ = writeln!(
            methods,
            "// Load{name}{go} fills {go} with {what} every record, in one query.\nfunc (d *DB) Load{name}{go}(ctx context.Context, records []{name}) error {{\nreturn load(ctx, d.{other}, records, []string{{{remote_columns}}},\nfunc(r *{name}) []any {{\n{}\n}},\nfunc(t *{other}) []any {{\n{}\n}},\nfunc(r *{name}, found []{other}) {{ r.{go} = {set} }})\n}}\n",
            key(m, &local, "r")?,
            key(target, &remote, "t")?,
        );
        let _ = writeln!(
            methods,
            "// Where{name}{go} matches {name} records with a related {other} that satisfies cond; the zero\n// Cond asks only that one exists. Not(Where{name}{go}(cond)) matches those with none.\nfunc Where{name}{go}(cond Cond) Cond {{\nreturn related([]string{{{}}}, {target_name}, {table}, []string{{{remote_columns}}}, cond)\n}}\n",
            columns(m, &local)?,
        );
    }
    Ok(())
}

/// Go keywords, and the names the generated methods use for their own parameters.
const GO_TAKEN: [&str; 27] = [
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
    "ctx",
    "d",
];

/// A method on the client per function and procedure. A function's result is a pointer, nil
/// when the function returns null. Triggers are run by the database and get none.
fn calls(schema: &Schema, methods: &mut String) -> Result<()> {
    use udb_schema::logic::RoutineKind;
    for routine in &schema.routines {
        let method = exported(&routine.name);
        let clash = method == "Tx"
            || (method == "As" && !schema.roles.is_empty())
            || ["Load", "Reach"].iter().any(|p| method.starts_with(p))
            || schema.models.iter().any(|m| exported(&m.name) == method);
        let returns = match &routine.kind {
            RoutineKind::Trigger { .. } => continue,
            RoutineKind::Action { .. } if clash => None,
            RoutineKind::Action { .. } => {
                action(schema, routine, &method, methods)?;
                continue;
            }
            RoutineKind::Function { returns } => Some(returns),
            RoutineKind::Procedure => None,
        };
        if clash {
            return Err(format!(
                "{}: the Go client already has a {method}; rename the routine",
                routine.name
            ));
        }
        let (mut params, mut args, mut marks) = (Vec::new(), Vec::new(), Vec::new());
        for (i, param) in routine.params.iter().enumerate() {
            if GO_TAKEN.contains(&param.name.as_str()) {
                return Err(format!(
                    "{}: `{}` cannot name a parameter in Go; rename it",
                    routine.name, param.name
                ));
            }
            params.push(format!("{} {}", param.name, column_type(&param.ty)?.0));
            args.push(param.name.clone());
            marks.push(format!("${}", i + 1));
        }
        let name = qualified(&("public".to_string(), routine.name.clone()));
        let params = params.iter().map(|p| format!(", {p}")).collect::<String>();
        let args = args.iter().map(|a| format!(", {a}")).collect::<String>();
        let _ = match returns {
            Some(returns) => {
                let ty = column_type(returns)?.0;
                let sql = quoted(&format!("SELECT {name}({})", marks.join(", ")))?;
                // A function proven to write nothing may run on a standby, when the schema
                // lets clients read from one; any other stays on the primary.
                let reads = (schema.datasource()).is_some_and(udb_schema::cluster::routed)
                    && udb_schema::cluster::reads_only(schema, routine);
                match reads {
                    true => writeln!(
                        methods,
                        "// {method} runs the function {}. The result is nil when it returns null. It only reads,\n// so after Route it may run on a standby.\nfunc (d *DB) {method}(ctx context.Context{params}) (*{ty}, error) {{\nif d.role != \"\" {{\nreturn nil, errUnchecked\n}}\nvar out *{ty}\nerr := d.reads(ctx, func(q Querier) (err error) {{\nout, err = queryOne[{ty}](ctx, q, {sql}{args})\nreturn err\n}})\nreturn out, err\n}}\n",
                        routine.name
                    ),
                    false => writeln!(
                        methods,
                        "// {method} runs the function {}. The result is nil when it returns null.\nfunc (d *DB) {method}(ctx context.Context{params}) (*{ty}, error) {{\nif d.role != \"\" {{\nreturn nil, errUnchecked\n}}\nreturn queryOne[{ty}](ctx, d.q, {sql}{args})\n}}\n",
                        routine.name
                    ),
                }
            }
            None => {
                let sql = quoted(&format!("CALL {name}({})", marks.join(", ")))?;
                writeln!(
                    methods,
                    "// {method} runs the procedure {}.\nfunc (d *DB) {method}(ctx context.Context{params}) error {{\nif d.role != \"\" {{\nreturn errUnchecked\n}}\nreturn exec(ctx, d.q, {sql}{args})\n}}\n",
                    routine.name
                )
            }
        };
    }
    Ok(())
}

/// A method on the client for an action. One that writes redis takes the connection to write
/// over; a result is read back through the database, which casts each text to its type.
fn action(
    schema: &Schema,
    routine: &udb_schema::logic::Routine,
    method: &str,
    methods: &mut String,
) -> Result<()> {
    use udb_schema::logic::{Returns, RoutineKind};
    let RoutineKind::Action { returns, .. } = &routine.kind else {
        return Ok(());
    };
    // An enum is named with its schema; the function runs without `public` on its path.
    let cast = |ty: &Type| match ty {
        Type::Enum(name) => Ok(qualified(&("public".to_string(), name.clone()))),
        other => pg_type(other),
    };
    let writes = udb_schema::logic::models(routine)
        .iter()
        .any(|name| schema.action_models.iter().any(|m| m.name == *name));
    let (mut params, mut args, mut marks) = (String::new(), Vec::new(), Vec::new());
    if writes {
        params += ", redis Redis";
    }
    for (i, param) in routine.params.iter().enumerate() {
        let taken = ["redis", "out", "err", "q", "result", "rows"];
        if GO_TAKEN.contains(&param.name.as_str()) || taken.contains(&param.name.as_str()) {
            return Err(format!(
                "{}: `{}` cannot name a parameter in Go; rename it",
                routine.name, param.name
            ));
        }
        let _ = write!(params, ", {} {}", param.name, column_type(&param.ty)?.0);
        args.push(param.name.clone());
        marks.push(format!("${}", i + 1));
    }
    let function = qualified(&("public".to_string(), routine.name.clone()));
    let sql = quoted(&format!("SELECT {function}({})::text", marks.join(", ")))?;
    let (redis, stores) = match writes {
        true => ("redis", "true"),
        false => ("nil", "false"),
    };
    let run = format!(
        "runAction(ctx, d, {}, {sql}, []any{{{}}}, {redis}, {stores}, ",
        quoted(&routine.name)?,
        args.join(", ")
    );
    let after = match writes {
        true => {
            "\n// Its redis writes are queued in its transaction and made after it commits: one that fails\n// is an *ActionError, with PostgreSQL committed and the write waiting for the next Drain.\n// Call it on a client over a *sql.DB, not inside Tx or As."
        }
        false => "",
    };
    let doc = |note: &str| format!("// {method} runs the action {}.{note}{after}", routine.name);
    let rows = |name: &String| -> Result<(String, String)> {
        let model = schema
            .model(name)
            .ok_or_else(|| format!("unknown model {name}"))?;
        let columns = model
            .scalars()
            .enumerate()
            .map(|(i, (_, s))| Ok(format!("(e->>{i})::{}", cast(&s.ty)?)))
            .collect::<Result<Vec<_>>>()?;
        let select = format!(
            "SELECT {} FROM jsonb_array_elements($1::jsonb) WITH ORDINALITY AS t(e, n) ORDER BY n",
            columns.join(", ")
        );
        Ok((exported(name), quoted(&select)?))
    };
    let _ = match returns {
        None => writeln!(
            methods,
            "{}\nfunc (d *DB) {method}(ctx context.Context{params}) error {{\nreturn {run}nil)\n}}\n",
            doc("")
        ),
        Some(Returns::Value(ty)) => {
            let go = column_type(ty)?.0;
            let select = quoted(&format!("SELECT ($1::text)::{}", cast(ty)?))?;
            writeln!(
                methods,
                "{}\nfunc (d *DB) {method}(ctx context.Context{params}) (*{go}, error) {{\nvar out *{go}\nerr := {run}func(q Querier, result []byte) (err error) {{\nout, err = actionValue[{go}](ctx, q, {select}, result)\nreturn err\n}})\nreturn out, err\n}}\n",
                doc(" The result is nil when it returns null.")
            )
        }
        Some(Returns::Row(name)) => {
            let (go, select) = rows(name)?;
            writeln!(
                methods,
                "{}\nfunc (d *DB) {method}(ctx context.Context{params}) (*{go}, error) {{\nvar out *{go}\nerr := {run}func(q Querier, result []byte) error {{\nrows, err := actionRows(ctx, q, dests{go}, {select}, result, true)\nif len(rows) == 1 {{\nout = &rows[0]\n}}\nreturn err\n}})\nreturn out, err\n}}\n",
                doc(" The result is nil when it found no row.")
            )
        }
        Some(Returns::Rows(name)) => {
            let (go, select) = rows(name)?;
            writeln!(
                methods,
                "{}\nfunc (d *DB) {method}(ctx context.Context{params}) ([]{go}, error) {{\nvar out []{go}\nerr := {run}func(q Querier, result []byte) (err error) {{\nout, err = actionRows(ctx, q, dests{go}, {select}, result, false)\nreturn err\n}})\nreturn out, err\n}}\n",
                doc("")
            )
        }
    };
    Ok(())
}

/// With roles: a constant per role, an `Auth` holding a role and the schema's auth values,
/// and `As`, which runs a transaction as that role with those values set.
/// `clientRules`: with `rules "client"` or `"both"`, each model's table and its rules per role,
/// which As makes every statement apply; empty otherwise.
fn client_rules(schema: &Schema) -> Result<String> {
    let mut out = String::from(
        "// clientRules are the schema's access rules for the client to apply inside As.\nvar clientRules = map[string]tableRules{",
    );
    if schema.client_rules.is_empty() {
        return Ok(out + "}\n");
    }
    out.push('\n');
    let text = |s: &Option<String>| quoted(s.as_deref().unwrap_or(""));
    let list = |items: &[String]| -> Result<String> {
        let quoted: Vec<String> = items
            .iter()
            .map(|c| quoted(&ident(c)))
            .collect::<Result<_>>()?;
        Ok(quoted.join(", "))
    };
    for (model, roles) in &schema.client_rules {
        let m = schema.model(model).ok_or("client rules for no model")?;
        let columns: Vec<String> = m.scalars().map(|(_, s)| s.column.clone()).collect();
        let _ = writeln!(
            out,
            "\t{}: {{name: {}, base: {}, columns: []string{{{}}}, roles: map[string]ruleSet{{",
            quoted(model)?,
            quoted(&table_ref(m))?,
            quoted(&ident(&m.table))?,
            list(&columns)?
        );
        for (role, r) in roles {
            let _ = writeln!(
                out,
                "\t\t{}: {{read: {}, create: {}, update: {}, updateCheck: {}, delete: {}, denyRead: []string{{{}}}, denyUpdate: []string{{{}}}}},",
                quoted(role)?,
                text(&r.read)?,
                text(&r.create)?,
                text(&r.update)?,
                text(&r.update_check)?,
                text(&r.delete)?,
                list(&r.deny_read)?,
                list(&r.deny_update)?
            );
        }
        out.push_str("\t}},\n");
    }
    out.push_str("}\n");
    Ok(out)
}

fn access(schema: &Schema, w: &mut String, methods: &mut String) -> Result<()> {
    if schema.roles.is_empty() {
        return Ok(());
    }
    let taken = |name: &str| {
        let declared = schema
            .enums
            .iter()
            .map(|e| &e.name)
            .chain(schema.types.iter().map(|t| &t.name))
            .chain(schema.models.iter().map(|m| &m.name))
            .any(|n| exported(n) == name);
        let value = schema.enums.iter().any(|e| {
            e.values
                .iter()
                .any(|v| format!("{}{v}", exported(&e.name)) == name)
        });
        declared || value || RESERVED.contains(&name)
    };
    if taken("Auth") {
        return Err(
            "Auth is a name the Go client uses for roles; rename the model, type or enum".into(),
        );
    }
    w.push_str("// The roles of the schema, for Auth.Role.\nconst (\n");
    for role in &schema.roles {
        let constant = format!("Role{}", exported(&role.name));
        if taken(&constant) {
            return Err(format!(
                "{constant} is a name the Go client already uses; rename the role {}",
                role.name
            ));
        }
        let _ = writeln!(w, "\t{constant} = {}", quoted(&role.name)?);
    }
    let identity = schema.identity.as_ref();
    let doc = match identity {
        Some(id) => format!(
            "the key of the {} it runs as; its role and auth\n// values are read from that row",
            exported(&id.model)
        ),
        None => "a role of the schema and its auth values. A nil\n// value is unset, and rules comparing it match nothing".to_string(),
    };
    let _ = write!(
        w,
        ")\n\n// Auth is who a transaction runs as: {doc}.\ntype Auth struct {{\n"
    );
    if identity.is_none_or(|id| id.role.is_none()) {
        w.push_str("\tRole string\n");
    }
    // Each value appended to `settings` from `from.Field`: the Auth passed, or the row read.
    let mut settings = String::new();
    for a in &schema.auth {
        let (from, field) = match identity {
            Some(id) => {
                let column = &id
                    .values
                    .iter()
                    .find(|(n, _)| *n == a.name)
                    .ok_or("auth value")?
                    .1;
                ("row", exported(column))
            }
            None => ("auth", exported(&a.name)),
        };
        let setting = quoted(&crate::logic::setting(&a.name))?;
        let (ty, nilable) = column_type(&a.ty)?;
        let _ = match (a.nullable, nilable) {
            (false, _) => writeln!(
                settings,
                "\t\tsettings = append(settings, [2]string{{{setting}, authText({from}.{field})}})"
            ),
            (true, false) => writeln!(
                settings,
                "\t\tif {from}.{field} != nil {{\n\t\t\tsettings = append(settings, [2]string{{{setting}, authText(*{from}.{field})}})\n\t\t}}"
            ),
            (true, true) => writeln!(
                settings,
                "\t\tif {from}.{field} != nil {{\n\t\t\tsettings = append(settings, [2]string{{{setting}, authText({from}.{field})}})\n\t\t}}"
            ),
        };
        if identity.is_none_or(|id| id.key == a.name) {
            let ty = match a.nullable {
                true => optional(&a.ty)?,
                false => ty,
            };
            let _ = writeln!(w, "\t{} {ty}", exported(&a.name));
        }
    }
    w.push_str("}\n\n");
    let roles: Vec<String> = schema
        .roles
        .iter()
        .map(|r| quoted(&r.name))
        .collect::<Result<_>>()?;
    // Who enforces the rules: the database (a role switch), the client (checks), or both.
    let at = quoted(schema.datasource().map_or("database", |d| d.rules.name()))?;
    // Whether a model is spread over Citus nodes: auth values are then set so they reach workers.
    let spread = schema.models.iter().any(|m| m.shard.is_some());
    // With `auth from Model`: find the row by its key, as the program's own login, and take
    // the role from it unless the caller passes one.
    let resolve = match identity {
        None => {
            format!("\t\tvar settings [][2]string\n{settings}\t\treturn auth.Role, settings, nil\n")
        }
        Some(id) => {
            let model = schema.model(&id.model).ok_or("auth from: no such model")?;
            let pk = &id
                .values
                .iter()
                .find(|(n, _)| *n == id.key)
                .ok_or("auth key")?
                .1;
            let (table, key) = (exported(&model.name), exported(&id.key));
            let found = quoted(&format!("As: no {} has that {}", model.name, id.key))?;
            let role = match &id.role {
                None => "\t\trole := auth.Role\n".to_string(),
                Some(field) => {
                    let nullable = model.scalars().any(|(n, s)| n == field && s.nullable);
                    let field = exported(field);
                    match nullable {
                        false => format!("\t\trole := string(row.{field})\n"),
                        true => format!(
                            "\t\trole := \"\"\n\t\tif row.{field} != nil {{\n\t\t\trole = string(*row.{field})\n\t\t}}\n"
                        ),
                    }
                }
            };
            format!(
                "\t\trow, err := tx.{table}.FindFirst(ctx, Query{{Where: {table}Cols.{}.Eq(auth.{key})}})\n\t\tif err != nil {{\n\t\t\treturn \"\", nil, err\n\t\t}}\n\t\tif row == nil {{\n\t\t\treturn \"\", nil, errors.New({found})\n\t\t}}\n{role}\t\tvar settings [][2]string\n{settings}\t\treturn role, settings, nil\n",
                exported(pk)
            )
        }
    };
    let _ = writeln!(
        methods,
        "// As runs fn in one transaction as the role auth names, with auth's values set for that\n// transaction only: the database's rules for the role decide what fn's client sees and\n// changes. Call it on a client over a *sql.DB or *sql.Conn.\nfunc (d *DB) As(ctx context.Context, auth Auth, fn func(*DB) error) error {{\n\treturn asRole(ctx, d.q, nil, false, {at}, {spread}, []string{{{roles}}}, d.who(ctx, auth), fn)\n}}\n\n\
         // AsRead is As in a transaction that only reads, as Read runs one: on a standby when the\n// client has one to use, and the server refuses any write in it.{first}\nfunc (d *DB) AsRead(ctx context.Context, auth Auth, fn func(*DB) error) error {{\n\tprimary, read := d.readers(ctx)\n\treturn asRole(ctx, primary, read, {lookup}, {at}, {spread}, []string{{{roles}}}, d.who(ctx, auth), fn)\n}}\n\n\
         // who says which role and settings a request runs as.\nfunc (d *DB) who(ctx context.Context, auth Auth) func(tx *DB) (string, [][2]string, error) {{\n\treturn func(tx *DB) (string, [][2]string, error) {{\n{resolve}\t}}\n}}\n",
        roles = roles.join(", "),
        lookup = identity.is_some(),
        first = match identity {
            Some(_) =>
                " The row the request runs\n// as is read on the primary first: on a standby a role just taken away would still apply.",
            None => "",
        },
    );
    Ok(())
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
        let Some(extra) = &t.extra else {
            w += "}\n\n";
            continue;
        };
        // `[key] T`: the other keys go in a map, which the JSON methods below merge with
        // the declared members.
        let (name, label) = (exported(&t.name), exported(&extra.name));
        if t.fields.iter().any(|f| exported(&f.name) == label) {
            return Err(format!(
                "type {}: `[{}]` has the name of a field; rename one",
                t.name, extra.name
            ));
        }
        let value = match extra.nullable {
            true => optional(&extra.ty)?,
            false => column_type(&extra.ty)?.0,
        };
        let _ = writeln!(
            w,
            "\t// Keys beyond the declared ones.\n\t{label} map[string]{value} `json:\"-\"`\n}}\n"
        );
        let mut put = String::new();
        let mut cases = String::new();
        for f in &t.fields {
            let (member, key) = (exported(&f.name), quoted(&f.name)?);
            // Exact keys only: encoding/json would also match `ENV` to a field named `env`.
            let _ = writeln!(cases, "case {key}:\nerr = json.Unmarshal(raw, &v.{member})");
            let _ = match f.nullable {
                true => writeln!(put, "if v.{member} != nil {{\nout[{key}] = v.{member}\n}}"),
                false => writeln!(put, "out[{key}] = v.{member}"),
            };
        }
        let _ = writeln!(
            w,
            "// MarshalJSON writes the declared members and every key in {label}.\nfunc (v {name}) MarshalJSON() ([]byte, error) {{\nout := make(map[string]any, len(v.{label})+{})\nfor key, value := range v.{label} {{\nout[key] = value\n}}\n{put}return json.Marshal(out)\n}}\n\n// UnmarshalJSON reads each declared member from its exact key, and every other key into {label}.\nfunc (v *{name}) UnmarshalJSON(data []byte) error {{\nvar all map[string]json.RawMessage\nif err := json.Unmarshal(data, &all); err != nil {{\nreturn err\n}}\n*v = {name}{{{label}: map[string]{value}{{}}}}\nfor key, raw := range all {{\nvar err error\nswitch key {{\n{cases}default:\nvar value {value}\nerr = json.Unmarshal(raw, &value)\nv.{label}[key] = value\n}}\nif err != nil {{\nreturn err\n}}\n}}\nreturn nil\n}}\n",
            t.fields.len()
        );
    }
    for t in &schema.types {
        members(t, &mut w)?;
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
            let _ = match scanner(&s.ty) {
                Some(wrap) => write!(dests, "{wrap}(&m.{go}), "),
                None => write!(dests, "&m.{go}, "),
            };
            columns.push(column.clone());
            let (col, value) = column_kind(&s.ty, &column).map_err(context)?;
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
        relations(schema, m, &mut record, &mut methods)?;
        let nested = nested_writes(schema, m, &mut create, &mut methods)?;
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
            "\t\t{name}: Table[{name}, {name}Create]{{q: q, name: {}, columns: []string{{{}}}, key: []string{{{}}}, dests: dests{name}, insert: insert{name}, search: map[string]searchIndex{{{}}}, model: {}{}{}}},",
            quoted(&table_ref(m))?,
            columns.join(", "),
            key.join(", "),
            search.trim_end_matches(", "),
            quoted(&m.name)?,
            match nested {
                true => format!(", nested: nested{name}, deep: create{name}"),
                false => String::new(),
            },
            // A mirror is read here and written where it is published.
            match schema.mirrors.contains(&m.name) {
                true => ", mirror: true",
                false => "",
            }
        );
        // One method per traversal field: `following Customer[] @edge(Follows.followee)` on
        // Customer is ReachCustomerFollowing.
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
            let (mut params, mut args) = (String::new(), String::new());
            for (i, field) in m.primary_key.iter().enumerate() {
                let ty = &m
                    .scalar(field)
                    .ok_or_else(|| format!("unknown field {field}"))?
                    .ty;
                let _ = write!(params, "key{i} {}, ", column_type(ty)?.0);
                let _ = write!(args, "key{i}, ");
            }
            let method = format!("Reach{name}{}", exported(&t.name));
            let reached_name = exported(&reached.name);
            // An edge between two models is one step: a second would read one model's keys as
            // the other's.
            let most = if edge.from_model == edge.to_model {
                8
            } else {
                1
            };
            let _ = writeln!(
                methods,
                "// {method} returns the {reached_name} records within `hops` steps (at most {most}) of the\n// {name} with this primary key, walking {} edges towards `{}`, nearest first.\nfunc (d *DB) {method}(ctx context.Context, {params}hops int) ([]{reached_name}, error) {{\n\tif d.role != \"\" {{\n\t\treturn nil, errUnchecked\n\t}}\n\tif hops < 0 || hops > {most} {{\n\t\treturn nil, errors.New(\"hops must be 0 to {most}\")\n\t}}\n\treturn queryAll(ctx, d.q, dests{reached_name}, nil, {}, {args}hops)\n}}\n",
                t.edge,
                t.end,
                quoted(&traverse_sql(edge_model, near, far, reached)?)?
            );
        }
    }
    // With a standby clients may read from, or a `reader`: the connections to them, and
    // `Route`, which hands them to the client.
    let cluster = (schema.datasource())
        .filter(|d| udb_schema::cluster::routed(d))
        .and_then(|d| d.cluster.as_ref());
    let routing = match cluster {
        Some(_) => {
            "\t// route, after Route, sends reads outside a transaction to a standby.\n\troute *router\n"
        }
        None => "",
    };
    if let Some(cluster) = cluster {
        // The smallest bound of the block, or five seconds: what a reader endpoint is held to.
        let bounds = cluster.standbys.iter().filter_map(|s| s.lag_ms);
        let loosest = bounds.min().unwrap_or(5000);
        let mut held: Vec<(String, String, u64)> = (cluster.standbys.iter())
            .filter(|s| s.routed)
            .map(|s| (exported(&s.name), s.name.clone(), s.lag_ms.unwrap_or(5000)))
            .collect();
        if cluster.reader {
            held.push(("Reader".into(), "reader".into(), loosest));
        }
        let members: Vec<String> = held
            .iter()
            .map(|(go, _, _)| format!("\t{go} Querier\n"))
            .collect();
        let conns: Vec<String> = (held.iter())
            .map(|(go, name, lag)| {
                Ok(format!(
                    "\t\t{{name: {}, q: s.{go}, lag: {lag} * time.Millisecond}},\n",
                    quoted(name)?
                ))
            })
            .collect::<Result<_>>()?;
        // A MemoryOnly table is unlogged: a standby does not have it, so it is read on the primary.
        let tables: Vec<String> = (schema.models.iter())
            .map(|m| {
                let name = exported(&m.name);
                match m.storage {
                    udb_schema::StoragePolicy::MemoryOnly => format!("\td.{name}.q = d.q\n"),
                    udb_schema::StoragePolicy::Durable => {
                        format!("\td.{name}.q, d.{name}.route = d.q, r\n")
                    }
                }
            })
            .collect();
        let _ = write!(
            methods,
            "// Standbys are connections to the servers the schema's cluster block lets clients read\n// from, each a *sql.DB or *sql.Conn. One left nil is not read from.\ntype Standbys struct {{\n{}}}\n\n\
             // Route gives the client standbys to read from. Table reads outside a transaction (FindMany,\n// FindFirst, Count, Aggregate, GroupBy), and functions that only read, then go to one of them\n// in turn; everything else stays on the primary. A client never reads from a standby anything older than its own\n// last write, nor one further behind than the schema's lag for it. It checks first that the\n// client's own connection is the primary and each standby is one, and refuses otherwise.\nfunc (d *DB) Route(ctx context.Context, s Standbys) error {{\n\tr, err := newRouter(ctx, d.q, []standbyConn{{\n{}\t}})\n\tif err != nil {{\n\t\treturn err\n\t}}\n\td.q, d.route = tracked{{r}}, r\n{}\treturn nil\n}}\n\n\
             // Routed says where the last read that could go to a standby went, and why.\nfunc (d *DB) Routed() Route {{\n\tif d.route == nil {{\n\t\treturn Route{{Target: \"primary\"}}\n\t}}\n\td.route.mu.Lock()\n\tdefer d.route.mu.Unlock()\n\treturn d.route.last\n}}\n\n\
             // reads runs a read where it may be served: on a standby after Route, else on the primary.\nfunc (d *DB) reads(ctx context.Context, read func(q Querier) error) error {{\n\tif d.route == nil || d.role != \"\" {{\n\t\treturn read(d.q)\n\t}}\n\treturn d.route.read(ctx, read)\n}}\n\n",
            members.concat(),
            conns.concat(),
            tables.concat()
        );
    }
    calls(schema, &mut methods)?;
    // With a `cluster` block: the status reading, by the statement `udb stats` sends.
    if let Some(sql) = &schema.cluster_status_sql {
        if schema.models.iter().any(|m| exported(&m.name) == "Cluster") {
            return Err(
                "a model named Cluster and the client's Cluster method cannot both exist; rename the model"
                    .into(),
            );
        }
        // A JSON string is a Go string literal.
        let literal = serde_json::to_string(sql).map_err(|e| e.to_string())?;
        let _ = writeln!(
            methods,
            "// Cluster reads the cluster as the server reports it, compared with the schema's cluster\n// block: one read-only statement, the one udb stats and udb cluster check send. It runs as\n// this connection's role; without pg_monitor that role sees its own sessions only, and the\n// result says Visible false rather than report standbys as missing.\nfunc (d *DB) Cluster(ctx context.Context) (*ClusterStatus, error) {{\n\treturn clusterStatus(ctx, d, {literal})\n}}\n"
        );
    }
    access(schema, &mut w, &mut methods)?;

    let _ = writeln!(
        w,
        "// DB is the client: one Table per model.\ntype DB struct {{\n\tq Querier\n\t// role, inside As with client-checked rules, is the role whose rules apply.\n\trole string\n{routing}{fields}}}\n"
    );
    // checkedAs gives every table the role whose rules it applies.
    let mut roles_set = String::new();
    for m in &schema.models {
        let _ = writeln!(roles_set, "\td.{}.role = role", exported(&m.name));
    }
    let _ = writeln!(
        w,
        "// checkedAs is the client applying role's access rules to every statement.\nfunc (d *DB) checkedAs(role string) *DB {{\n\td.role = role\n{roles_set}\treturn d\n}}\n"
    );
    let _ = writeln!(w, "{}", client_rules(schema)?);
    let _ = writeln!(
        w,
        "// New returns a client on a *sql.DB, a *sql.Conn or a *sql.Tx from any PostgreSQL driver.\nfunc New(q Querier) *DB {{\n\treturn &DB{{\n\t\tq: q,\n{tables}\t}}\n}}\n"
    );
    w += "// Tx runs work in one transaction: committed if it returns nil, rolled back otherwise.\n// Use tx, not the outer client, inside. Inside As with client-checked rules, tx applies\n// the same role's rules.\nfunc (d *DB) Tx(ctx context.Context, work func(tx *DB) error) error {\n\treturn inTx(ctx, d.q, func(tx Querier) error {\n\t\tinner := New(tx)\n\t\tif d.role != \"\" {\n\t\t\tinner.checkedAs(d.role)\n\t\t}\n\t\treturn work(inner)\n\t})\n}\n";
    // A transaction that only reads: on a standby when the schema routes reads to one.
    let routed = (schema.datasource()).is_some_and(udb_schema::cluster::routed);
    w += "\n// Read runs work in one transaction that only reads, against one snapshot: on a standby\n// when the client has one to use (after Route), else on the primary. The server refuses any\n// write in it (SQLSTATE 25006), so a write fails and is made nowhere. Call it on a client\n// over a *sql.DB or *sql.Conn.\nfunc (d *DB) Read(ctx context.Context, work func(tx *DB) error) error {\n\t_, read := d.readers(ctx)\n\treturn inReadTx(ctx, read, func(tx Querier) error {\n\t\tinner := New(tx)\n\t\tif d.role != \"\" {\n\t\t\tinner.checkedAs(d.role)\n\t\t}\n\t\treturn work(inner)\n\t})\n}\n\n// readers gives the primary, and the connection a transaction that only reads runs on.\nfunc (d *DB) readers(ctx context.Context) (primary, read Querier) {\n";
    w += match routed {
        true => {
            "\tif d.route == nil {\n\t\treturn d.q, d.q\n\t}\n\treturn d.route.primary, d.route.reader(ctx)\n}\n"
        }
        false => "\treturn d.q, d.q\n}\n",
    };
    // Shard, when a model is spread over Citus nodes by a key: every such table gets key = value.
    let mut sharded = String::new();
    for m in &schema.models {
        if let Some(Shard::Key(key)) = &m.shard {
            let column = m
                .scalar(key)
                .ok_or_else(|| format!("unknown field {key}"))?
                .column
                .clone();
            let name = exported(&m.name);
            let _ = writeln!(
                sharded,
                "\ts.{name} = s.{name}.shard({}, value)",
                quoted(&ident(&column))?
            );
        }
    }
    if !sharded.is_empty() {
        let _ = write!(
            w,
            "\n// Shard returns the client limited to one shard key value: reads, updates and deletes of\n// @@shard(key:) models get key = value, so Citus sends them to the one node that holds it,\n// and Create fills the key or refuses another value. Inside Tx, call Shard on tx.\nfunc (d *DB) Shard(value any) *DB {{\n\ts := *d\n{sharded}\treturn &s\n}}\n"
        );
    }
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
    Ok(format!(
        "{MARKER} by udb from a schema file. Do not edit.\npackage {package}\n\nimport (\n\t{}\n)\n\n{w}",
        imports.join("\n\t")
    ))
}

/// The generated files of a Go client, by name, rewritten on every run. `package` is the Go
/// package they declare. The runtime they need is [`runtime`], which the user owns.
pub fn generate(schema: &Schema, package: &str) -> Result<Vec<(&'static str, String)>> {
    schema.validate().map_err(|e| e.to_string())?;
    // Checks the package name.
    runtime(package)?;
    Ok(vec![("unified_db.go", models(schema, package)?)])
}

/// The runtime a Go client runs on, as package `package`: written once as
/// `unified_db_runtime.go` and then the user's (see `udb_schema::owned`).
pub fn runtime(package: &str) -> Result<String> {
    if !udb_schema::valid_name(package) {
        return Err(format!("{package} is not a Go package name"));
    }
    Ok(RUNTIME.replacen("package runtime", &format!("package {package}"), 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOG: &str = include_str!("../../../clients/go/blog.udb");

    /// The body `udb generate` writes for a TypeScript runtime or adapter file.
    fn owned_body(path: &str) -> String {
        let mut all = udb_schema::owned::typescript_runtime();
        all.extend(
            udb_schema::owned::typescript_adapters("node-postgres, bun, postgres-js, node-redis")
                .unwrap(),
        );
        all.push(udb_schema::owned::typescript_kv());
        all.into_iter().find(|f| f.path == path).unwrap().body
    }

    fn files(source: &str) -> Result<Vec<(&'static str, String)>> {
        generate(
            &udb_schema::parse(source).map_err(|e| e.to_string())?,
            "blog",
        )
    }

    #[test]
    fn the_checked_in_go_client_carries_the_current_runtime_and_models() {
        let files = files(BLOG).unwrap();
        // The runtime is owned: written once with its header, and here never edited.
        assert_eq!(
            udb_schema::owned::with_header(&runtime("blog").unwrap()),
            include_str!("../../../clients/go/unified_db_runtime.go"),
            "regenerate: udb generate clients/go/blog.udb --out clients/go --package blog --upgrade-runtime --yes"
        );
        // gofmt realigns the models, so compare them without spacing.
        let dense = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            dense(&files[0].1),
            dense(include_str!("../../../clients/go/unified_db.go")),
            "regenerate: udb generate clients/go/blog.udb --out clients/go --package blog"
        );
    }

    /// A tenant table is named without a schema everywhere the client writes SQL, so the
    /// connection's search path picks the tenant; a shared table keeps its schema.
    #[test]
    fn tenant_tables_are_named_without_a_schema() {
        let source = "model Plan { id Int @id orders Order[] }\n\
            model Order { id Int @id planId Int plan Plan @relation(fields: [planId], references: [id]) @@tenant }";
        let go = &generate(&udb_schema::parse(source).unwrap(), "app").unwrap()[0].1;
        assert!(go.contains(r#"name: "\"Order\"""#), "{go}");
        assert!(go.contains(r#"name: "\"public\".\"Plan\"""#), "{go}");
        assert!(!go.contains(r#"\"public\".\"Order\""#), "{go}");
        // The tenant is set for one transaction only, and a missing schema is refused.
        let runtime = include_str!("runtime.go");
        assert!(runtime.contains("func InTenant("));
        assert!(runtime.contains("set_config('search_path', $1, true)"));
        assert!(runtime.contains("to_regnamespace($1) IS NOT NULL"));
        assert!(!runtime.contains("set_config('search_path', $1, false)"));
    }

    /// Shard limits every key-sharded table to the key, by its column, and leaves reference
    /// tables alone; a schema without shards has no Shard. Every statement path adds the key.
    #[test]
    fn shard_limits_key_sharded_tables_to_one_key() {
        let source = "model Country { id Int @id @@shard(reference) }\n\
            model Order { customerId Int @map(\"customer_id\") id Int @@id([customerId, id]) @@shard(key: customerId) }";
        let go = &generate(&udb_schema::parse(source).unwrap(), "app").unwrap()[0].1;
        let at = go.find("func (d *DB) Shard(value any) *DB {").expect(go);
        let method = &go[at..at + go[at..].find("\n}\n").unwrap()];
        assert!(
            method.contains(r#"s.Order = s.Order.shard("\"customer_id\"", value)"#),
            "{method}"
        );
        assert!(!method.contains("Country"), "{method}");
        let plain = &generate(&udb_schema::parse(BLOG).unwrap(), "blog").unwrap()[0].1;
        assert!(!plain.contains("Shard("));
        let runtime = include_str!("runtime.go");
        assert_eq!(runtime.matches("= t.scoped(").count(), 4);
        assert!(runtime.contains("this client is limited to"));
    }

    /// Each column gets the conditions and aggregates PostgreSQL serves for its type: numbers
    /// and times aggregate, a PostgreSQL array has the array operators, a list of a declared
    /// type is JSON, and a declared type's scalar members are read with the cast of their
    /// type. Every relation a create may write is a field of the create input.
    #[test]
    fn columns_are_typed_for_their_conditions_and_creates_write_relations() {
        let source = "enum Kind {\n  a\n  b\n}\ntype Geo {\n  lat Float\n  tags Text[]\n  free Json?\n}\n\
            type Card {\n  rank Int\n  kind Kind?\n  ok Bool\n  name Text\n  home Geo?\n  spots Geo[]\n}\n\
            model Org {\n  id Int @id\n  people Person[]\n  boss Person? @relation(\"boss\")\n}\n\
            model Person {\n  id Int @id\n  orgId Int\n  bossOf Int? @unique\n  price Decimal(10, 2)\n  born Date\n  at Timestamp\n  \
            tags Text[]\n  grid Int[][]\n  card Card\n  spots Geo[]\n  doc Json\n  org Org @relation(fields: [orgId], references: [id])\n  \
            led Org? @relation(\"boss\", fields: [bossOf], references: [id])\n}";
        let go = &generate(&udb_schema::parse(source).unwrap(), "app").unwrap()[0].1;
        for expected in [
            "\tId NumCol[int64]\n",
            "\tPrice DecimalCol\n",
            "\tBorn TimeCol\n",
            "\tAt TimeCol\n",
            "\tTags ListCol[string]\n",
            "\tGrid Col[[][]int64]\n",
            "\tCard CardCol\n",
            "\tSpots JSONCol[[]Geo]\n",
            "\tDoc JSONCol[json.RawMessage]\n",
            "Card: CardCol{jsonCol[Card](\"\\\"card\\\"\"), CardMembers{jsonPath(\"\\\"card\\\"\")}},",
            "return member[int64](m.p, \"rank\", \"bigint\")",
            "return member[Kind](m.p, \"kind\", \"\")",
            "return member[bool](m.p, \"ok\", \"boolean\")",
            "return member[string](m.p, \"name\", \"\")",
            "return member[float64](m.p, \"lat\", \"float8\")",
            "func (m CardMembers) Home() GeoMembers {\n\treturn GeoMembers{m.p.object(\"home\")}",
            // A to-one parent, children, and a back-reference to one child.
            "\tOrg *ToOne[OrgCreate]\n",
            "\tPeople []PersonCreate\n",
            "\tBoss *PersonCreate\n",
            "in.OrgId = parent.Id",
            "in.BossOf = refTo(parent.Id)",
            "child.OrgId = row.Id",
            "child.BossOf = refTo(row.Id)",
            "return len(in.People) > 0 || in.Boss != nil",
            "nested: nestedPerson, deep: createPerson}",
        ] {
            assert!(go.contains(expected), "{expected}\n{go}");
        }
        // Lists and free Json members have no member condition.
        for absent in [
            "func (m GeoMembers) Tags(",
            "func (m GeoMembers) Free(",
            "func (m CardMembers) Spots(",
        ] {
            assert!(!go.contains(absent), "{absent}");
        }
        // A model without relations writes plainly.
        let plain = &generate(
            &udb_schema::parse("model T {\n  id Int @id\n}").unwrap(),
            "app",
        )
        .unwrap()[0]
            .1;
        assert!(!plain.contains("nested:") && !plain.contains("func createT("));
        // A declared type whose column type would be one of the runtime's is refused.
        let clash = "type List {\n  a Int\n}\nmodel T {\n  id Int @id\n  l List\n}";
        let error = generate(&udb_schema::parse(clash).unwrap(), "app").unwrap_err();
        assert!(error.contains("ListCol"), "{error}");
        // The runtime aggregates and filters through arguments only, and refuses what it
        // cannot check or scope.
        let runtime = include_str!("runtime.go");
        for expected in [
            "return agg[T](\"sum(\" + c.name + \")::bigint\")",
            "c.name + \" @> \" + mark + \"::jsonb\", args: []any{doc}",
            "HAVING \" + number(having.sql, len(where.args))",
            "having, err := t.checked(request.Having)",
            "nested writes are not built for a client limited by Shard",
            "inner.checkedAs(t.role)",
        ] {
            assert!(runtime.contains(expected), "{expected}");
        }
    }

    /// Between two models a traversal is one step, and a reached record whose key equals the
    /// start key is still returned: supplier 1 supplies product 1. Within one model the start
    /// is left out and up to eight steps are allowed.
    #[test]
    fn traversals_between_two_models_take_one_step_and_keep_equal_keys() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/store/schema.udb");
        let go = &generate(&udb_schema::parse_file(&path).unwrap(), "store").unwrap()[0].1;
        let method = |name: &str| {
            let at = go.find(&format!("func (d *DB) {name}(")).unwrap();
            go[at..at + go[at..].find("\n}\n").unwrap()].to_string()
        };
        let supplies = method("ReachSupplierSupplies");
        assert!(
            supplies.contains("hops > 1") && !supplies.contains("<>"),
            "{supplies}"
        );
        let following = method("ReachCustomerFollowing");
        assert!(
            following.contains("hops > 8") && following.contains("<>"),
            "{following}"
        );
    }

    #[test]
    fn the_store_example_clients_are_what_its_generator_blocks_produce() {
        // A file, so its import of ./types.udb resolves.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/store/schema.udb");
        let schema = udb_schema::parse_file(&path).unwrap();
        let providers: Vec<(&str, &str)> = schema
            .generators
            .iter()
            .map(|g| (g.provider.as_str(), g.output.as_str()))
            .collect();
        assert_eq!(
            providers,
            [
                ("typescript", "./typescript"),
                ("go", "./go/store"),
                ("rust", "./rust/db"),
                ("mermaid", "./diagrams"),
                ("drawio", "./diagrams")
            ]
        );
        let regenerate = "regenerate: udb generate examples/store/schema.udb";
        // Three datasources: the TypeScript client is one file each and one that opens them
        // together; the Go client holds the one its `datasources` names.
        let sources: Vec<(&str, &str)> = schema
            .datasources
            .iter()
            .map(|d| (d.name.as_str(), d.provider.as_str()))
            .collect();
        assert_eq!(
            sources,
            [
                ("store", "postgresql"),
                ("identity", "postgresql"),
                ("tasks", "redis")
            ]
        );
        assert_eq!(
            schema.generators[1].options.get("datasources").unwrap(),
            "store"
        );
        let parts: Vec<Schema> = sources
            .iter()
            .map(|(name, _)| schema.narrow(name))
            .collect();
        let dir = path.parent().unwrap();
        for (name, body) in udb_schema::generate::typescript_files(&parts, "./runtime").unwrap() {
            assert_eq!(
                body,
                std::fs::read_to_string(dir.join("typescript").join(&name)).unwrap_or_default(),
                "{name}: {regenerate}"
            );
        }
        // Each database gets its own models and, of the shared enums and roles, those they use.
        let tables = |part: &Schema| {
            part.models
                .iter()
                .map(|m| m.table.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(tables(&parts[1]), ["accounts", "logins"]);
        assert_eq!(tables(&parts[2]), ["task", "session", "product", "rate"]);
        assert!(parts[1].roles.is_empty() && parts[1].routines.is_empty());
        assert_eq!(parts[1].enums.len(), 1);
        let enums = |part: &Schema| {
            part.enums
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(enums(&parts[0]), ["OrderStatus", "Tier", "CustomerRole"]);
        assert_eq!(enums(&parts[2]), ["TaskKind", "TaskStatus"]);
        assert_eq!(crate::parts(&schema, None).unwrap(), parts[..2]);
        let store = &parts[0];
        // The diagrams, in both formats.
        use udb_schema::diagram::{self, Format, Kind};
        for format in [Format::Mermaid, Format::Drawio] {
            for file in diagram::generate(&schema, format, &Kind::ALL).unwrap() {
                let checked_in = path.parent().unwrap().join("diagrams").join(&file.path);
                assert_eq!(
                    file.body,
                    std::fs::read_to_string(&checked_in).unwrap_or_default(),
                    "{}: {regenerate}",
                    file.path
                );
            }
        }
        let go = generate(store, "store").unwrap();
        let dense = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            dense(&go[0].1),
            dense(include_str!(
                "../../../examples/store/go/store/unified_db.go"
            )),
            "{regenerate}"
        );
        // The example keeps the runtime and adapters exactly as written, so it runs on the
        // current ones.
        let owned = [
            ("go/store/unified_db_runtime.go", runtime("store").unwrap()),
            (
                "typescript/runtime/values.ts",
                owned_body("runtime/values.ts"),
            ),
            ("typescript/runtime/orm.ts", owned_body("runtime/orm.ts")),
            (
                "typescript/runtime/postgres.ts",
                owned_body("runtime/postgres.ts"),
            ),
            (
                "typescript/adapters/node-postgres.ts",
                owned_body("adapters/node-postgres.ts"),
            ),
            ("typescript/adapters/bun.ts", owned_body("adapters/bun.ts")),
            ("typescript/runtime/kv.ts", owned_body("runtime/kv.ts")),
            (
                "typescript/adapters/node-redis.ts",
                owned_body("adapters/node-redis.ts"),
            ),
        ];
        for (file, body) in owned {
            assert_eq!(
                std::fs::read_to_string(dir.join(file)).unwrap(),
                udb_schema::owned::with_header(&body),
                "{file}: {regenerate} --upgrade-runtime --yes"
            );
        }
        // Each function and procedure is a typed call; a trigger is not.
        for call in [
            "func (d *DB) OrderTotal(ctx context.Context, orderId int64) (*int64, error)",
            "func (d *DB) PayOrder(",
        ] {
            assert!(go[0].1.contains(call), "{call}");
        }
        assert!(!go[0].1.contains("AuditStock"));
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
        assert!(
            models.contains("func (d *DB) ReachUserFollowing(ctx context.Context, key0 string, hops int) ([]User, error)")
                && models.contains("func (d *DB) ReachUserFollowers(")
                && !models.contains("ReachFollows")
        );
        // A role becomes a constant beside the enum Role's, and As takes the auth values.
        assert!(
            models.contains("\tRoleReader = \"reader\"\n")
                && models.contains("type Auth struct {\n\tRole string\n\tUserId string\n}")
                && models.contains(
                    "func (d *DB) As(ctx context.Context, auth Auth, fn func(*DB) error) error {"
                )
        );
        // With `auth from Model`, Auth holds only the key; As reads the role and the values
        // from that row before the role takes effect, and refuses when there is none.
        let identity = "role member\nrole owner\nenum Kind {\n  member\n  owner\n}\nauth from User {\n  userId = id\n  orgId  = orgId\n  role   = kind\n}\nmodel User {\n  id    Int  @id\n  orgId Int?\n  kind  Kind\n  @@allow(read, member, where: orgId == auth.orgId)\n}\n";
        let models = &files(identity).unwrap()[0].1;
        for expected in [
            "type Auth struct {\n\tUserId int64\n}",
            "row, err := tx.User.FindFirst(ctx, Query{Where: UserCols.Id.Eq(auth.UserId)})",
            "return \"\", nil, errors.New(\"As: no User has that userId\")",
            "role := string(row.Kind)",
            "settings = append(settings, [2]string{\"udb.userid\", authText(row.Id)})",
            "if row.OrgId != nil {\n\t\t\tsettings = append(settings, [2]string{\"udb.orgid\", authText(*row.OrgId)})",
            "return asRole(ctx, d.q, nil, false, \"database\", false, []string{\"member\", \"owner\"}, d.who(ctx, auth), fn)",
            // The same in a transaction that only reads: the row is looked up on the primary.
            "primary, read := d.readers(ctx)\n\treturn asRole(ctx, primary, read, true, \"database\", false, []string{\"member\", \"owner\"}, d.who(ctx, auth), fn)",
            "func (d *DB) Read(ctx context.Context, work func(tx *DB) error) error {\n\t_, read := d.readers(ctx)\n\treturn inReadTx(ctx, read, func(tx Querier) error {",
            "var clientRules = map[string]tableRules{}",
        ] {
            assert!(models.contains(expected), "{expected}\n{models}");
        }
        // With rules "client", As skips the role switch and every table carries the rules the
        // client applies; graph walks and routine calls refuse to run unchecked.
        let client = format!(
            "datasource db {{\n  provider \"postgresql\"\n  rules    \"client\"\n}}\n{identity}"
        );
        let mut schema = udb_schema::parse(&client).unwrap();
        schema.client_rules = crate::access::client_rules(&schema).unwrap();
        let models = &generate(&schema, "blog").unwrap()[0].1;
        for expected in [
            "return asRole(ctx, d.q, nil, false, \"client\", false, []string{\"member\", \"owner\"},",
            "\t\"User\": {name: \"\\\"public\\\".\\\"User\\\"\", base: \"\\\"User\\\"\", columns: []string{\"\\\"id\\\"\", \"\\\"orgId\\\"\", \"\\\"kind\\\"\"}, roles: map[string]ruleSet{",
            "\t\t\"owner\": {read: \"\", create: \"\", update: \"\", updateCheck: \"\", delete: \"\", denyRead: []string{}, denyUpdate: []string{}},",
            "model: \"User\"}",
            "func (d *DB) checkedAs(role string) *DB {\n\td.role = role\n\td.User.role = role\n",
            // A transaction opened inside As keeps the role: it never hands back an unchecked client.
            "inner := New(tx)\n\t\tif d.role != \"\" {\n\t\t\tinner.checkedAs(d.role)\n\t\t}\n\t\treturn work(inner)",
        ] {
            assert!(models.contains(expected), "{expected}\n{models}");
        }
        assert!(
            models.contains(
                "\t\t\"member\": {read: \"((\\\"User\\\".\\\"orgId\\\" = (SELECT NULLIF("
            ),
            "{models}"
        );

        // Each relation is a field, a loader and a condition. A nullable key relates to nothing.
        let relations = include_str!("../../../clients/go/relations/relations.udb");
        let generated = files(relations)
            .unwrap()
            .remove(0)
            .1
            .replace("blog", "relations");
        let dense = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            dense(&generated),
            dense(include_str!("../../../clients/go/relations/unified_db.go")),
            "regenerate: udb generate clients/go/relations/relations.udb --out clients/go/relations --package relations"
        );
        for expected in [
            "Manager *Person `json:\"manager,omitempty\"`",
            "Reports []Person `json:\"reports,omitempty\"`",
            "func (d *DB) LoadSeatRoom(",
            "if r.ManagerId == nil {",
            "func WherePersonSeats(cond Cond) Cond {",
        ] {
            assert!(generated.contains(expected), "{expected}");
        }

        // An action is a method; one that writes redis takes the connection and the stores.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../clients/typescript/test/action/shop.udb");
        let shop = udb_schema::parse_file(&path).unwrap().narrow("main");
        let generated = generate(&shop, "action").unwrap().remove(0).1;
        assert_eq!(
            dense(&generated),
            dense(include_str!("../../../clients/go/action/unified_db.go")),
            "regenerate: udb generate clients/typescript/test/action/shop.udb"
        );
        assert_eq!(
            udb_schema::owned::with_header(&runtime("action").unwrap()),
            include_str!("../../../clients/go/action/unified_db_runtime.go"),
            "regenerate: udb generate clients/typescript/test/action/shop.udb --upgrade-runtime --yes"
        );
        for expected in [
            "func (d *DB) SignIn(ctx context.Context, redis Redis, customerId int64, token string, ref string) (*Customer, error) {",
            "func (d *DB) Orders(ctx context.Context, customerId int64) ([]Order, error) {",
            "func (d *DB) Spent(ctx context.Context, customerId int64) (*float64, error) {",
            "func (d *DB) SignOut(ctx context.Context, redis Redis, token string) error {",
            // Only an action that writes redis drains the outbox after its commit.
            "[]any{customerId}, nil, false, func(",
            "[]any{token}, redis, true, nil)",
        ] {
            assert!(generated.contains(expected), "{expected}");
        }
        let clash =
            "model A {\n  id Int @id\n}\naction visit(redis: Int): Int {\n  return redis\n}";
        let error = files(clash).unwrap_err();
        assert!(
            error.contains("`redis` cannot name a parameter in Go"),
            "{error}"
        );

        let file = "model Doc {\n  id Int @id\n  body File\n}";
        assert!(files(file).unwrap_err().contains("no Go type"));
        let reserved = "model Query {\n  id Int @id\n}";
        assert!(files(reserved).unwrap_err().contains("rename"));
        let schema = udb_schema::parse("model T {\n  id Int @id\n}").unwrap();
        assert!(generate(&schema, "not a package").is_err());
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    /// A datasource whose cluster block lets clients read from a standby gets `Standbys`,
    /// `Route` and `Routed`, and a function proven to only read is routed with the table
    /// reads; the checked-in client the Go routing test runs on is current.
    #[test]
    fn a_routed_datasource_gets_route_and_read_only_functions_follow_it() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut schema =
            udb_schema::parse_file(&root.join("clients/go/routed/routed.udb")).unwrap();
        // As `udb generate` hands it over: with the status statement of its cluster block.
        let declared = crate::cluster::declared_of(&schema).unwrap();
        schema.cluster_status_sql = Some(crate::cluster::status_sql(declared.as_ref()));
        let generated = generate(&schema, "routed").unwrap().remove(0).1;
        let dense = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let regenerate =
            "regenerate: udb generate clients/go/routed/routed.udb --upgrade-runtime --yes";
        assert_eq!(
            dense(&generated),
            dense(include_str!("../../../clients/go/routed/unified_db.go")),
            "{regenerate}"
        );
        assert_eq!(
            udb_schema::owned::with_header(&runtime("routed").unwrap()),
            include_str!("../../../clients/go/routed/unified_db_runtime.go"),
            "{regenerate}"
        );
        for expected in [
            "type Standbys struct {\n\tReplica Querier\n}",
            "{name: \"replica\", q: s.Replica, lag: 5000 * time.Millisecond},",
            "\td.Note.q, d.Note.route = d.q, r\n",
            // `notes` only reads; `clear` is a procedure and stays on the primary.
            "err := d.reads(ctx, func(q Querier) (err error) {\nout, err = queryOne[int64](ctx, q, \"SELECT \\\"public\\\".\\\"notes\\\"()\")",
        ] {
            assert!(generated.contains(expected), "{expected}\n{generated}");
        }
        assert!(!generated.contains(
            "d.reads(ctx, func(q Querier) (err error) {\nout, err = queryOne[int64](ctx, q, \"CALL"
        ));
        // No address and no variable name is in what is generated.
        assert!(!generated.contains("UDB_PG") && !generated.contains("://"));
    }
}
