//! Client generators. Each reads the schema model and writes source for one language.
use crate::ir::*;
use std::{collections::BTreeSet, fmt::Write};

fn pascal(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let rest = &part[1..];
            let shouting = part.chars().all(|c| !c.is_ascii_lowercase());
            part[..1].to_ascii_uppercase()
                + &if shouting {
                    rest.to_ascii_lowercase()
                } else {
                    rest.to_string()
                }
        })
        .collect()
}
fn type_ident(name: &str) -> String {
    let name = pascal(name);
    if name.is_empty() || name == "Self" || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        format!("T{name}")
    } else {
        name
    }
}

/// Reports names that collide once mapped to the client language, instead of emitting code that cannot compile.
struct Names {
    seen: BTreeSet<String>,
    scope: String,
}
impl Names {
    fn new(scope: impl Into<String>, reserved: &[&str]) -> Self {
        Self {
            seen: reserved.iter().map(|s| s.to_string()).collect(),
            scope: scope.into(),
        }
    }
    fn claim(&mut self, name: String) -> Result<String> {
        if self.seen.insert(name.clone()) {
            Ok(name)
        } else {
            Err(SchemaError::new(format!(
                "{}: `{name}` is taken in the generated client; rename the schema item",
                self.scope
            )))
        }
    }
}

/// Names a schema field may not have in a TypeScript client: the condition combinators, and
/// property names every JavaScript object inherits.
const TS_RESERVED_FIELDS: [&str; 15] = [
    "AND",
    "OR",
    "NOT",
    "__proto__",
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// JavaScript reserved words, which cannot name a parameter.
const JS_RESERVED: [&str; 38] = [
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "return",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "void",
];

/// Names the generated module holds itself, which a routine's export cannot take.
const TS_MODULE_NAMES: [&str; 6] = [
    "SCHEMA",
    "UnifiedDb",
    "createClient",
    "connect",
    "rt",
    "REDIS_MODELS",
];

/// What a routine's two spellings share: the export's `args` type, the values it sends, and
/// the older positional member's parameters with the record that passes them on.
struct TsParams {
    /// `, args: { orderId: rt.IntInput }`, or nothing for a routine without parameters.
    args: String,
    values: String,
    marks: String,
    positional: String,
    /// `, { orderId: orderId }`, or nothing.
    record: String,
}

fn ts_params(routine: &crate::logic::Routine) -> Result<TsParams> {
    let name = &routine.name;
    if JS_RESERVED.contains(&name.as_str()) || TS_MODULE_NAMES.contains(&name.as_str()) {
        return Err(SchemaError::new(format!(
            "`{name}` cannot name a routine in the TypeScript client, which exports each one by name; rename it"
        )));
    }
    let (mut fields, mut values, mut marks) = (Vec::new(), Vec::new(), Vec::new());
    let (mut positional, mut record) = (Vec::new(), Vec::new());
    for (i, param) in routine.params.iter().enumerate() {
        if JS_RESERVED.contains(&param.name.as_str()) {
            return Err(SchemaError::new(format!(
                "{name}: `{}` cannot name a parameter in TypeScript; rename it",
                param.name
            )));
        }
        let ty = ts_type(&param.ty, true);
        fields.push(format!("{}: {ty}", param.name));
        values.push(format!(
            "rt.encode({}, args.{1}, \"{1}\")",
            js(&param.ty)?,
            param.name
        ));
        marks.push(format!("${}", i + 1));
        // A parameter named as its routine would hide the export the member calls.
        let local = match param.name == *name {
            true => format!("{}_", param.name),
            false => param.name.clone(),
        };
        positional.push(format!("{local}: {ty}"));
        record.push(format!("{}: {local}", param.name));
    }
    let some = !fields.is_empty();
    Ok(TsParams {
        args: match some {
            true => format!(", args: {{ {} }}", fields.join("; ")),
            false => String::new(),
        },
        values: values.join(", "),
        marks: marks.join(", "),
        positional: positional.join(", "),
        record: match some {
            true => format!(", {{ {} }}", record.join(", ")),
            false => String::new(),
        },
    })
}

/// One export per function and procedure, `name(db, { param: value })`, and the members of
/// the client's older `fn` object, which call them. Arguments are encoded as the schema
/// types them and travel as parameters, never inside the statement.
fn ts_calls(schema: &Schema) -> Result<(String, String)> {
    use crate::logic::RoutineKind;
    let (mut exports, mut members) = (String::new(), String::new());
    for routine in &schema.routines {
        let returns = match &routine.kind {
            RoutineKind::Trigger { .. } | RoutineKind::Action { .. } => continue,
            RoutineKind::Function { returns } => Some(returns),
            RoutineKind::Procedure => None,
        };
        let p = ts_params(routine)?;
        let name = &routine.name;
        let call = format!("\"public\".\"{name}\"({})", p.marks);
        let (ty, body, what) = match returns {
            Some(returns) => {
                let ty = format!("{} | null", ts_type(returns, false));
                let sql = js(&format!("SELECT {call}"))?;
                // A function proven to write nothing may run on a standby, when the schema
                // lets clients read from one; any other stays on the primary.
                let reads = (schema.datasource()).is_some_and(crate::cluster::routed)
                    && crate::cluster::reads_only(schema, routine);
                let (run, what) = match reads {
                    true => (
                        "readRaw",
                        "function; null when it returns null. It only reads, so it may run on a standby",
                    ),
                    false => ("queryRaw", "function; null when it returns null"),
                };
                let body = format!(
                    "return (await db.orm.{run}({sql}, [{}])).rows[0][0] as {ty};",
                    p.values
                );
                (ty, body, what)
            }
            None => {
                let sql = js(&format!("CALL {call}"))?;
                let body = format!("await db.orm.executeRaw({sql}, [{}]);", p.values);
                ("void".to_string(), body, "procedure")
            }
        };
        let _ = writeln!(
            exports,
            "\n/** The schema's `{name}` {what}. PostgreSQL only. */\nexport async function {name}(db: UnifiedDb{}): Promise<{ty}> {{\n  {body}\n}}",
            p.args
        );
        let _ = writeln!(
            members,
            "    {name}: ({}): Promise<{ty}> => {name}(this{}),",
            p.positional, p.record
        );
    }
    Ok((exports, members))
}

/// One export per action, and the members of the client's older `action` object, which call
/// them. `model` gives a model's row type.
fn ts_actions(schema: &Schema, model: &dyn Fn(&str) -> Result<String>) -> Result<(String, String)> {
    use crate::logic::{Returns, RoutineKind};
    let (mut exports, mut members) = (String::new(), String::new());
    for routine in &schema.routines {
        let RoutineKind::Action { returns, .. } = &routine.kind else {
            continue;
        };
        let p = ts_params(routine)?;
        let name = &routine.name;
        let sql = format!("SELECT \"public\".\"{name}\"({})::text", p.marks);
        let (ty, shape) = match returns {
            None => ("void".to_string(), "null".to_string()),
            Some(Returns::Value(ty)) => (
                format!("{} | null", ts_type(ty, false)),
                format!("{{ value: {} }}", js(ty)?),
            ),
            Some(Returns::Row(name)) => (
                format!("{} | null", model(name)?),
                format!("{{ row: {} }}", js(name)?),
            ),
            Some(Returns::Rows(name)) => (
                format!("{}[]", model(name)?),
                format!("{{ rows: {} }}", js(name)?),
            ),
        };
        // Only an action that writes redis drains the outbox, and so is refused in a transaction.
        let writes = crate::logic::models(routine)
            .iter()
            .any(|name| schema.action_models.iter().any(|m| m.name == *name));
        let (stores, after) = match writes {
            true => (
                ", true",
                " The redis writes it makes are queued in that transaction and made once it commits: they are not part of it, and one that fails leaves PostgreSQL committed and the write queued for the next `db.orm.drain()`. It cannot run inside `transaction` or `as`.",
            ),
            false => ("", ""),
        };
        let _ = writeln!(
            exports,
            "\n/** The schema's `{name}` action. It runs in one PostgreSQL transaction.{after} */\nexport async function {name}(db: UnifiedDb{}): Promise<{ty}> {{\n  return (await db.orm.action({}, {}, [{}], {shape}{stores})) as {ty};\n}}",
            p.args,
            js(name)?,
            js(&sql)?,
            p.values
        );
        let _ = writeln!(
            members,
            "    {name}: ({}): Promise<{ty}> => {name}(this{}),",
            p.positional, p.record
        );
    }
    Ok((exports, members))
}

/// A value as a JavaScript literal: its JSON.
fn js<T: serde::Serialize + ?Sized>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| SchemaError::new(e.to_string()))
}

fn ts_type(ty: &Type, input: bool) -> String {
    let pick = |input_type: &str, output: &str| if input { input_type } else { output }.to_string();
    match ty {
        Type::Bool => "boolean".into(),
        Type::Int | Type::Time | Type::TimeP(_) => pick("rt.IntInput", "bigint"),
        Type::Timestamp | Type::TimestampP(_) => pick("rt.TimestampInput", "bigint"),
        Type::Float | Type::Date => "number".into(),
        Type::Text | Type::Varchar(_) | Type::Uuid => "string".into(),
        Type::Decimal { .. } => "rt.Decimal".into(),
        Type::Bytes => "Uint8Array".into(),
        Type::Interval => "rt.Interval".into(),
        Type::Json => "rt.Json".into(),
        Type::Composite(name) => type_ident(name),
        Type::Enum(name) => type_ident(name),
        Type::Array(inner) => format!("{}[]", ts_type(inner, input)),
        Type::Vector(_) => "number[]".into(),
        Type::File => "rt.Value".into(),
    }
}
fn ts_field(scalar: &Scalar, input: bool) -> String {
    let ty = ts_type(&scalar.ty, input);
    if scalar.nullable {
        format!("{ty} | null")
    } else {
        ty
    }
}
/// The condition type of a scalar. Object-shaped values have no equality shorthand, because
/// the runtime reads a plain object as a set of operators.
fn ts_filter(scalar: &Scalar) -> String {
    // A list stored as a PostgreSQL array of scalars also takes the array operators.
    if let Type::Array(element) = &scalar.ty {
        if !matches!(**element, Type::Array(_)) && !element.is_composite() {
            return format!("rt.ListFilter<{}>", ts_type(element, true));
        }
    }
    let wrapper = match &scalar.ty {
        Type::Text | Type::Varchar(_) => "TextFilter",
        Type::Decimal { .. } | Type::Interval | Type::Json | Type::File => "Ops",
        ty if ty.is_composite() => "Ops",
        _ => "Filter",
    };
    let filter = format!("rt.{wrapper}<{}>", ts_field(scalar, true));
    match &scalar.ty {
        Type::Composite(name) => format!("{filter} & {{ member?: {}Where }}", type_ident(name)),
        _ => filter,
    }
}

/// A TypeScript module with typed models, inputs and one delegate per schema model, over the
/// runtime files `udb generate` copies next to it (`./runtime`, see [`typescript_at`]). It
/// embeds the schema model it was generated from. Field names are kept exactly as the schema
/// spells them.
pub fn typescript(schema: &Schema) -> Result<String> {
    typescript_at(schema, "./runtime")
}

/// The TypeScript client files for the parts of a schema a generator holds, each part one
/// datasource (`Schema::narrow`) or a whole schema without any. One part is `unified_db.ts`;
/// several are `unified_db_<datasource>.ts` each, and a `unified_db.ts` that opens them together.
pub fn typescript_files(parts: &[Schema], runtime: &str) -> Result<Vec<(String, String)>> {
    if let [part] = parts {
        return Ok(vec![(
            "unified_db.ts".into(),
            typescript_at(part, runtime)?,
        )]);
    }
    let mut files = Vec::new();
    let mut names = Vec::new();
    for part in parts {
        let Some(source) = part.datasource() else {
            return Err(SchemaError::new("each part of a client is one datasource"));
        };
        // Its actions write the redis datasource their models are in, over that part's adapter.
        let redis = part
            .action_models
            .first()
            .and_then(|m| m.datasource.as_deref());
        names.push((source.name.as_str(), redis));
        files.push((
            format!("unified_db_{}.ts", source.name),
            typescript_at(part, runtime)?,
        ));
    }
    files.push(("unified_db.ts".into(), typescript_index(&names)));
    Ok(files)
}

/// `unified_db.ts` for a client of several datasources, each generated by [`typescript`] into
/// `unified_db_<name>.ts`: it opens them together, one adapter each.
pub fn typescript_index(datasources: &[(&str, Option<&str>)]) -> String {
    let mut out = String::from(
        "// @generated by `udb generate`. Do not edit; regenerate from the schema file.\n",
    );
    let held = |name: &str| datasources.iter().any(|(held, _)| *held == name);
    for (name, _) in datasources {
        let _ = writeln!(
            out,
            "import {{ createClient as open_{name} }} from \"./unified_db_{name}.ts\";"
        );
    }
    let adapters: Vec<String> = datasources
        .iter()
        .map(|(name, _)| format!("{name:?}: Parameters<typeof open_{name}>[0]"))
        .collect();
    let opened: Vec<String> = datasources
        .iter()
        .map(|(name, redis)| match redis.filter(|redis| held(redis)) {
            Some(redis) => {
                format!("open_{name}(adapters[{name:?}], {{ redis: adapters[{redis:?}] }})")
            }
            None => format!("open_{name}(adapters[{name:?}])"),
        })
        .collect();
    let fields: Vec<String> = datasources
        .iter()
        .enumerate()
        .map(|(i, (name, _))| format!("    {name:?}: clients[{i}],\n"))
        .collect();
    let _ = write!(
        out,
        "\n/**\n * One client per datasource of the schema, each over its own adapter. They are separate\n * databases: no transaction spans two of them.\n */\n\
         export async function createClient(adapters: {{ {} }}) {{\n  const clients = await Promise.all([{}] as const);\n  return {{\n{}    close(): void {{\n      for (const client of clients) client.close();\n    }},\n  }};\n}}\n",
        adapters.join("; "),
        opened.join(", "),
        fields.concat()
    );
    out
}

/// [`typescript`] importing the runtime from `runtime`, a relative module path such as
/// `"../runtime"`.
pub fn typescript_at(schema: &Schema, runtime: &str) -> Result<String> {
    if !runtime.starts_with('.') || runtime.contains(['"', '\\', '\n']) {
        return Err(SchemaError::new(format!(
            "runtime path `{runtime}` is not a relative module path"
        )));
    }
    schema.validate()?;
    if schema.datasources.len() > 1 {
        return Err(SchemaError::new(
            "a client holds one datasource: generate from `Schema::narrow`",
        ));
    }
    // A redis datasource: one key-value store per model, not the SQL client.
    let kv = schema
        .datasource()
        .is_some_and(|d| d.provider == Provider::Redis);
    let mut out = String::new();
    let w = &mut out;
    let json = serde_json::to_string(schema).map_err(|e| SchemaError::new(e.to_string()))?;
    // A JSON string is a JavaScript string literal.
    let literal = serde_json::to_string(&json).map_err(|e| SchemaError::new(e.to_string()))?;
    let imports = match kv {
        true => format!(
            "import type * as rt from \"{runtime}/values.ts\";\n\
             import * as kv from \"{runtime}/kv.ts\";\n"
        ),
        false => format!(
            "import * as rt from \"{runtime}/orm.ts\";\n\
             import {{ connect }} from \"{runtime}/postgres.ts\";\n\
             import type {{ Adapter }} from \"{runtime}/postgres.ts\";\n"
        ),
    };
    let _ = write!(
        w,
        "// @generated by `udb generate`. Do not edit; regenerate from the schema file.\n\
         {imports}\n\
         /** The schema model this client was generated from. */\n\
         export const SCHEMA = {literal};\n\n"
    );

    let mut types = Names::new("schema", &["UnifiedDb", "Promise", "Uint8Array"]);
    for e in &schema.enums {
        let name = types.claim(type_ident(&e.name))?;
        let values: Vec<String> = e.values.iter().map(|v| format!("\"{v}\"")).collect();
        let _ = writeln!(w, "export type {name} = {};\n", values.join(" | "));
    }
    // Declared JSON types. Inside JSON an integer is a number, or a bigint beyond 2^53.
    for t in &schema.types {
        let name = types.claim(type_ident(&t.name))?;
        let mut members = Names::new(format!("type {}", t.name), &TS_RESERVED_FIELDS);
        let _ = writeln!(w, "export interface {name} {{");
        for f in &t.fields {
            let member = members.claim(f.name.clone())?;
            let ty = match ts_type(&f.ty, true) {
                ty if f.nullable => format!("?: {ty} | null"),
                ty => format!(": {ty}"),
            };
            let _ = writeln!(w, "  {member}{ty};");
        }
        // `[key] T`: TypeScript requires every declared member to fit the index signature,
        // so it is the union of T and the declared members' types.
        if let Some(extra) = &t.extra {
            let with_null = |f: &TypeField| match f.nullable {
                true => format!("{} | null", ts_type(&f.ty, true)),
                false => ts_type(&f.ty, true),
            };
            let mut union = vec![with_null(extra)];
            for f in &t.fields {
                union.push(with_null(f));
                if f.nullable {
                    union.push("undefined".into());
                }
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut union: Vec<String> = union
                .iter()
                .flat_map(|ty| ty.split(" | "))
                .map(str::to_string)
                .collect();
            union.retain(|ty| seen.insert(ty.clone()));
            let _ = writeln!(w, "  [{}: string]: {};", extra.name, union.join(" | "));
        }
        if kv {
            let _ = writeln!(w, "}}\n");
            continue;
        }
        // Conditions on members, for `where: {{ field: {{ member: … }} }}`.
        let _ = writeln!(w, "}}\nexport interface {name}Where {{");
        for f in &t.fields {
            let condition = match &f.ty {
                Type::Composite(inner) => format!("{}Where", type_ident(inner)),
                Type::Array(_) | Type::Json => continue,
                other => format!("rt.MemberFilter<{}>", ts_type(other, true)),
            };
            let _ = writeln!(w, "  {}?: {condition};", f.name);
        }
        let _ = writeln!(w, "}}\n");
    }
    let mut taken = vec![
        "orm",
        "redis",
        "transaction",
        "read",
        "close",
        "connect",
        "constructor",
        "fn",
        "action",
    ];
    // `db.cluster.status()` exists only for a datasource that declares a cluster.
    if schema.cluster_status_sql.is_some() {
        taken.push("cluster");
    }
    let mut delegates = Names::new("schema", &taken);
    let mut models = Vec::new();
    for m in &schema.models {
        let ty = types.claim(type_ident(&m.name))?;
        for suffix in ["Where", "Unique", "Create", "Update", "Include", "Types"] {
            types.claim(format!("{ty}{suffix}"))?;
        }
        let mut delegate = pascal(&m.name);
        delegate[..1].make_ascii_lowercase();
        models.push((m, ty, delegates.claim(delegate)?));
    }
    let lookup = |name: &str| {
        models
            .iter()
            .find(|(m, _, _)| m.name == name)
            .map(|(_, ty, _)| ty.clone())
            .ok_or_else(|| SchemaError::new(format!("unknown model `{name}`")))
    };

    for (m, ty, _) in &models {
        if let Some(f) = m
            .fields
            .iter()
            .find(|f| TS_RESERVED_FIELDS.contains(&f.name.as_str()))
        {
            return Err(SchemaError::new(format!(
                "model {}: a field cannot be named `{}` in the generated TypeScript client; rename it",
                m.name, f.name
            )));
        }
        let scalars: Vec<(&str, &Scalar)> = m.scalars().collect();
        // A row as read, and as written: every field, a nullable one optional.
        if kv {
            let _ = writeln!(w, "export interface {ty} {{");
            for (name, s) in &scalars {
                let _ = writeln!(w, "  {name}: {};", ts_field(s, false));
            }
            let _ = writeln!(
                w,
                "}}\n/** A whole row: writing one replaces the row with its key. */\nexport interface {ty}Create {{"
            );
            for (name, s) in &scalars {
                let optional = match s.nullable || s.default.is_some() {
                    true => "?",
                    false => "",
                };
                let _ = writeln!(w, "  {name}{optional}: {};", ts_field(s, true));
            }
            // What a query may name: the fields a key, a unique value or an index orders.
            let _ = writeln!(
                w,
                "}}\n/** Conditions on fields a key or an index orders; the server refuses a query none of them answers. */\nexport interface {ty}Where {{"
            );
            for (name, s) in scalars.iter().filter(|(_, s)| crate::redis::keyable(&s.ty)) {
                let value = ts_field(s, true);
                let _ = writeln!(w, "  {name}?: {value} | kv.Ops<{value}>;");
            }
            let _ = writeln!(
                w,
                "}}\n/** The fields to change; the key stays. */\nexport interface {ty}Update {{"
            );
            for (name, s) in
                (scalars.iter()).filter(|(name, _)| !m.primary_key.iter().any(|k| k == name))
            {
                let _ = writeln!(w, "  {name}?: {};", ts_field(s, true));
            }
            let mut sets = vec![m.primary_key.clone()];
            sets.extend(crate::redis::uniques(m));
            let unique: Vec<String> = (sets.iter())
                .map(|set| {
                    let fields: Vec<String> = (set.iter())
                        .filter_map(|f| {
                            m.scalar(f)
                                .map(|s| format!("{f}: {}", ts_type(&s.ty, true)))
                        })
                        .collect();
                    format!("{{ {} }}", fields.join("; "))
                })
                .collect();
            let _ = writeln!(
                w,
                "}}\n/** What names one row: its key, or a unique value. */\nexport type {ty}Unique = {};\n",
                unique.join(" | ")
            );
            continue;
        }
        let relations: Vec<(&str, &Relation, String)> = m
            .relations()
            .map(|(name, r)| Ok((name, r, lookup(&r.model)?)))
            .collect::<Result<_>>()?;

        let _ = writeln!(w, "export interface {ty} {{");
        for (name, s) in &scalars {
            let _ = writeln!(w, "  {name}: {};", ts_field(s, false));
        }
        for (name, r, target) in &relations {
            let shape = match r.arity {
                Arity::Many => format!("{target}[]"),
                Arity::Optional => format!("{target} | null"),
                Arity::One => target.clone(),
            };
            let _ = writeln!(
                w,
                "  /** Loaded only when included. */\n  {name}?: {shape};"
            );
        }

        let _ = writeln!(
            w,
            "}}\nexport interface {ty}Where {{\n  AND?: {ty}Where[];\n  OR?: {ty}Where[];\n  NOT?: {ty}Where;"
        );
        for (name, s) in &scalars {
            let _ = writeln!(w, "  {name}?: {};", ts_filter(s));
        }
        for (name, r, target) in &relations {
            let kind = if r.arity == Arity::Many {
                "Many"
            } else {
                "One"
            };
            let _ = writeln!(w, "  {name}?: rt.{kind}Filter<{target}Where>;");
        }

        // Unique keys: the primary key, then each distinct unique set.
        let mut sets: Vec<&Vec<String>> = vec![&m.primary_key];
        for set in m.unique.iter().chain(
            m.indexes
                .iter()
                .filter(|i| i.unique && i.is_plain())
                .map(|i| &i.fields),
        ) {
            if !sets.contains(&set) {
                sets.push(set);
            }
        }
        let keys: Vec<String> = sets
            .iter()
            .map(|set| {
                let parts: Vec<String> = set
                    .iter()
                    .filter_map(|f| Some(format!("{f}: {}", ts_field(m.scalar(f)?, true))))
                    .collect();
                format!("{{ {} }}", parts.join("; "))
            })
            .collect();
        let _ = writeln!(
            w,
            "}}\n/** A key that identifies one record. */\nexport type {ty}Unique = {};",
            keys.join(" | ")
        );

        let owned: BTreeSet<&String> = m
            .relations()
            .filter(|(_, r)| r.owns_key())
            .flat_map(|(_, r)| &r.fields)
            .collect();
        for update in [false, true] {
            let (name, doc) = if update {
                (
                    "Update",
                    "Fields to change; untouched fields keep their value.",
                )
            } else {
                (
                    "Create",
                    "A new record. Optional fields have a default, are nullable, or are set by a relation.",
                )
            };
            let _ = writeln!(w, "/** {doc} */\nexport interface {ty}{name} {{");
            for (field, s) in &scalars {
                if update && m.primary_key.iter().any(|k| k == field) {
                    continue;
                }
                let required = !update
                    && !s.nullable
                    && s.default.is_none()
                    && !owned.iter().any(|o| o == field);
                let _ = writeln!(
                    w,
                    "  {field}{}: {};",
                    if required { "" } else { "?" },
                    ts_field(s, true)
                );
            }
            for (field, r, target) in &relations {
                let nullable = if r.owns_key() {
                    r.arity == Arity::Optional
                } else {
                    schema
                        .owner(m, r)
                        .is_some_and(|(_, owner)| owner.arity == Arity::Optional)
                };
                let mut verbs = if r.owns_key() {
                    format!("create?: {target}Create; connect?: {target}Unique")
                } else {
                    format!(
                        "create?: {target}Create | {target}Create[]; connect?: {target}Unique | {target}Unique[]"
                    )
                };
                if update && !r.owns_key() {
                    let _ = write!(verbs, "; delete?: {target}Unique | {target}Unique[]");
                }
                if update && nullable {
                    if r.owns_key() {
                        verbs += "; disconnect?: true";
                    } else {
                        let _ = write!(verbs, "; disconnect?: {target}Unique | {target}Unique[]");
                    }
                }
                let _ = writeln!(w, "  {field}?: {{ {verbs} }};");
            }
            let _ = writeln!(w, "}}");
        }

        let _ = writeln!(w, "export interface {ty}Include {{");
        for (name, _, target) in &relations {
            let _ = writeln!(w, "  {name}?: boolean | rt.IncludeArgs<{target}Types>;");
        }
        let fields: Vec<String> = scalars.iter().map(|(f, _)| format!("\"{f}\"")).collect();
        // Traversal fields, by name, to the model each one reaches.
        let reach = m
            .traversals
            .iter()
            .map(|t| Ok(format!("{}: {}", t.name, lookup(&t.model)?)))
            .collect::<Result<Vec<_>>>()?;
        let reach = match reach.is_empty() {
            true => "{}".to_string(),
            false => format!("{{ {} }}", reach.join("; ")),
        };
        let _ = writeln!(
            w,
            "}}\nexport interface {ty}Types {{\n  model: {ty};\n  where: {ty}Where;\n  unique: {ty}Unique;\n  create: {ty}Create;\n  update: {ty}Update;\n  include: {ty}Include;\n  field: {};\n  reach: {reach};\n}}\n",
            fields.join(" | ")
        );
    }

    if kv {
        let _ = writeln!(
            w,
            "/** The generated client: one store per model over a shared Redis connection. Every call is one function of the library `udb push` loaded. */\nexport class UnifiedDb {{\n  readonly redis: kv.RedisAdapter;\n  /** The function library of this datasource. */\n  readonly lib = {};",
            js(&format!(
                "udb_{}",
                schema.datasource().map_or("", |d| d.name.as_str())
            ))?
        );
        for (m, ty, delegate) in &models {
            // A key of one field is its value; of several, an object of them.
            let parts: Vec<String> = (m.primary_key.iter())
                .filter_map(|k| m.scalar(k).map(|s| (k, ts_type(&s.ty, true))))
                .map(|(k, ty)| match m.primary_key.len() {
                    1 => ty,
                    _ => format!("{k}: {ty}"),
                })
                .collect();
            let key = match parts.len() {
                0 => "never".to_string(),
                1 => parts[0].clone(),
                _ => format!("{{ {} }}", parts.join("; ")),
            };
            let _ = writeln!(
                w,
                "  readonly {delegate}: kv.Store<{ty}, {ty}Create, {key}, {ty}Where, {ty}Unique, {ty}Update>;"
            );
        }
        let _ = writeln!(
            w,
            "  constructor(redis: kv.RedisAdapter) {{\n    this.redis = redis;\n    const schema = kv.schema(SCHEMA);"
        );
        for (m, _, delegate) in &models {
            let _ = writeln!(
                w,
                "    this.{delegate} = new kv.Store(redis, schema, \"{}\");",
                m.name
            );
        }
        let _ = writeln!(
            w,
            "  }}\n  close(): void {{\n    this.redis.close();\n  }}\n}}\n\n\
             /**\n * A client over Redis through an adapter from ./adapters, such as\n * `await createClient(nodeRedis(client))`.\n */\n\
             export async function createClient(adapter: kv.RedisAdapter | Promise<kv.RedisAdapter>): Promise<UnifiedDb> {{\n  return new UnifiedDb(await adapter);\n}}"
        );
        // A function or procedure over redis models is one function of the library.
        for routine in &schema.routines {
            let returns = match &routine.kind {
                crate::logic::RoutineKind::Function { returns } => Some(returns),
                crate::logic::RoutineKind::Procedure => None,
                _ => continue,
            };
            let p = ts_params(routine)?;
            let name = &routine.name;
            let types: Vec<&Type> = routine.params.iter().map(|p| &p.ty).collect();
            let values: Vec<String> = (routine.params.iter())
                .map(|p| format!("args.{}", p.name))
                .collect();
            let chunk = crate::logic::chunked(routine);
            let call = format!(
                "kv.{}(db, {}, {}, [{}])",
                match chunk {
                    Some(_) => "chunked",
                    None => "routine",
                },
                js(name)?,
                js(&types)?,
                values.join(", ")
            );
            let (ty, body) = match returns {
                Some(returns) => {
                    let ty = format!("{} | null", ts_type(returns, false));
                    (ty.clone(), format!("return (await {call}) as {ty};"))
                }
                None => ("void".to_string(), format!("await {call};")),
            };
            let how = match chunk {
                Some(rows) => format!(
                    "one function call on the server for every {rows} rows, repeated until they are done. Each call is alone and whole; the calls together are not"
                ),
                None => "one function call on the server, alone and whole".to_string(),
            };
            let _ = writeln!(
                w,
                "\n/** The schema's `{name}` routine: {how}. */\nexport async function {name}(db: UnifiedDb{}): Promise<{ty}> {{\n  {body}\n}}",
                p.args
            );
        }
        return Ok(out);
    }
    let _ = writeln!(
        w,
        "/** The generated client: one delegate per model over a shared connection. */\nexport class UnifiedDb {{\n  readonly orm: rt.Orm;"
    );
    for (m, ty, delegate) in &models {
        // A mirror is read here and written where it is published.
        let _ = match schema.mirrors.contains(&m.name) {
            true => writeln!(
                w,
                "  /** A mirror: another datasource publishes it and replication fills it here. Read only. */\n  readonly {delegate}: rt.Mirror<{ty}Types>;"
            ),
            false => writeln!(w, "  readonly {delegate}: rt.Delegate<{ty}Types>;"),
        };
    }
    if let Some(sql) = &schema.cluster_status_sql {
        let _ = writeln!(
            w,
            "  /**\n   * The cluster as the server reports it, compared with the schema's `cluster` block: one\n   * read-only statement, the one `udb stats` and `udb cluster check` send. It runs on this\n   * connection as its role; without `pg_monitor` that role sees its own sessions only, and\n   * the result says `visible: false` rather than report standbys as missing.\n   */\n  readonly cluster = {{ status: (): Promise<rt.ClusterStatus> => this.orm.clusterStatus({}) }};",
            js(sql)?
        );
    }
    let (call_exports, calls) = ts_calls(schema)?;
    if !calls.is_empty() {
        let _ = writeln!(
            w,
            "  /** @deprecated Each function and procedure is an export of this module: `name(db, {{ param: value }})`. These take the same values in order. */\n  readonly fn = {{\n{calls}  }};"
        );
    }
    let (action_exports, actions) = ts_actions(schema, &lookup)?;
    if !actions.is_empty() {
        let _ = writeln!(
            w,
            "  /** @deprecated Each action is an export of this module: `name(db, {{ param: value }})`. These take the same values in order. */\n  readonly action = {{\n{actions}  }};"
        );
    }
    let _ = writeln!(w, "  constructor(orm: rt.Orm) {{\n    this.orm = orm;");
    for (m, _, delegate) in &models {
        let _ = writeln!(
            w,
            "    this.{delegate} = new rt.Delegate(orm, \"{}\");",
            m.name
        );
    }
    // `as`, and the `Auth` it takes, when the schema declares roles.
    let (as_method, auth_type) = if schema.roles.is_empty() {
        (String::new(), String::new())
    } else {
        let roles: Vec<String> = schema
            .roles
            .iter()
            .map(|r| format!("{:?}", r.name))
            .collect();
        // With `auth from Model`, only the key (and the role, unless read too) is passed.
        let identity = schema.identity.as_ref();
        let mut fields = Vec::new();
        if identity.is_none_or(|id| id.role.is_none()) {
            fields.push(format!("role: {}", roles.join(" | ")));
        }
        let passed = schema
            .auth
            .iter()
            .filter(|a| identity.is_none_or(|id| id.key == a.name));
        for a in passed {
            let ty = ts_type(&a.ty, true);
            fields.push(match a.nullable {
                true => format!("{}?: {ty} | null", a.name),
                false => format!("{}: {ty}", a.name),
            });
        }
        let who = match identity {
            Some(id) => format!(
                "the key of the `{}` it runs as; its role and `auth` values are read from that row",
                id.model
            ),
            None => "a role of the schema and its `auth` values".to_string(),
        };
        (
            "  /** Runs `work` in one transaction as the role `auth` names, with the `auth` values set for that transaction only: the database's rules for the role decide what `tx` sees and changes. With `{ read: true }` the transaction only reads, as `read` runs one. */\n  as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>, options: { read?: boolean } = {}): Promise<T> {\n    return this.orm.as(auth, (orm) => work(new UnifiedDb(orm)), options);\n  }\n".to_string(),
            format!("\n\n/** Who a request runs as: {who}. */\nexport type Auth = {{ {} }};", fields.join("; ")),
        )
    };
    // `shard`, and the `strictShards` option, when a model is spread over Citus nodes by a key.
    let keys: BTreeSet<String> = schema
        .models
        .iter()
        .filter_map(|m| match &m.shard {
            Some(Shard::Key(key)) => m.scalar(key).map(|s| ts_type(&s.ty, true)),
            _ => None,
        })
        .collect();
    let (shard_method, shard_option) = match keys.is_empty() {
        true => (String::new(), ""),
        false => (
            format!(
                "  /** The same client limited to one shard key value: reads and writes of `@@shard(key:)` models get `key = value`, so Citus sends them to the one node that holds it. */\n  shard(value: {}): UnifiedDb {{\n    return new UnifiedDb(this.orm.shard(value));\n  }}\n",
                keys.into_iter().collect::<Vec<_>>().join(" | ")
            ),
            "; /** Refuse, not warn about, a query on a sharded model that does not pin its key. */ strictShards?: boolean",
        ),
    };
    // With a standby clients may read from, or a `reader`: a connection to each, by name.
    let cluster = (schema.datasource())
        .filter(|d| crate::cluster::routed(d))
        .and_then(|d| d.cluster.as_ref());
    let mut standby_option = String::new();
    if let Some(cluster) = cluster {
        let names: Vec<String> = (cluster.standbys.iter().filter(|s| s.routed))
            .map(|s| format!("{}?: Adapter | Promise<Adapter>", s.name))
            .collect();
        if !names.is_empty() {
            let _ = write!(
                standby_option,
                "; /** A connection to each standby the schema lets clients read from. Reads outside a transaction, and functions that only read, go to one of them; one left out is not read from. */ standbys?: {{ {} }}",
                names.join("; ")
            );
        }
        if cluster.reader {
            standby_option += "; /** A connection to the schema's `reader` endpoint, read from like a standby. */ reader?: Adapter | Promise<Adapter>";
        }
    }
    // The redis models the actions write, and the connection they are written over.
    let (redis_option, open, stores) = match schema.action_models.is_empty() {
        true => (
            "",
            "  return new UnifiedDb(await connect(await adapter, SCHEMA, options));\n",
            String::new(),
        ),
        false => (
            "; /** The Redis connection the actions' queued writes are made over, from ./adapters. Not closed by this client. */ redis?: rt.RedisAdapter | Promise<rt.RedisAdapter>",
            "  const orm = await connect(await adapter, SCHEMA, options);\n  orm.redis = await options.redis;\n  return new UnifiedDb(orm);\n",
            String::new(),
        ),
    };
    let _ = writeln!(
        w,
        "  }}\n\
         \x20 /** Runs `work` in one transaction: committed if it resolves, rolled back if it throws. Use `tx`, not the outer client, inside. */\n\
         \x20 transaction<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T> {{\n    return this.orm.transaction((orm) => work(new UnifiedDb(orm)));\n  }}\n\
         \x20 /** Runs `work` in one transaction that only reads, against one snapshot: on a standby when the client has one to use, else on the primary. `tx` refuses every write, procedure and action before anything is sent. */\n\
         \x20 read<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T> {{\n    return this.orm.read((orm) => work(new UnifiedDb(orm)));\n  }}\n\
         {as_method}{shard_method}\
         \x20 close(): void {{\n    (this.orm.client as {{ close?(): void }}).close?.();\n  }}\n}}\n\n\
         /**\n * A client over PostgreSQL through an adapter from ./adapters, such as\n * `await createClient(nodePostgres(url))`. With `tenant`, `@@tenant` models use that tenant's tables.\n */\n\
         export async function createClient(adapter: Adapter | Promise<Adapter>, options: {{ tenant?: string{shard_option}{redis_option}{standby_option} }} = {{}}): Promise<UnifiedDb> {{\n{open}}}{auth_type}{stores}{}",
        format!("{call_exports}{action_exports}").trim_end()
    );
    Ok(out)
}

#[cfg(test)]
mod list_filter_tests {
    /// A list stored as a PostgreSQL array of scalars takes the array operators by its
    /// element type; a list of lists or of a declared type (one JSON value) does not.
    #[test]
    fn only_lists_of_scalars_take_the_array_operators() {
        let schema = crate::parse(
            "type Geo {\n  lat Float\n}\nmodel Note {\n  id Int @id\n  tags Text[]\n  scores Int[]?\n  grid Int[][]\n  spots Geo[]\n}",
        )
        .unwrap();
        let ts = super::typescript(&schema).unwrap();
        for expected in [
            "tags?: rt.ListFilter<string>;",
            "scores?: rt.ListFilter<rt.IntInput>;",
        ] {
            assert!(ts.contains(expected), "{expected}\n{ts}");
        }
        assert!(
            !ts.contains("grid?: rt.ListFilter") && !ts.contains("spots?: rt.ListFilter"),
            "{ts}"
        );
    }
}
