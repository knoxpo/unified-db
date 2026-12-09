//! Client generators. Each reads the schema model and writes source for one language.
use crate::ir::*;
use std::{collections::BTreeSet, fmt::Write};

const KEYWORDS: [&str; 51] = [
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "static",
    "struct",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "abstract",
    "become",
    "box",
    "do",
    "final",
    "macro",
    "override",
    "priv",
    "typeof",
    "unsized",
    "virtual",
    "yield",
    "try",
    "gen",
    "union",
    "macro_rules",
    "raw",
];

/// `createdAt` and `HTTPServer` to `created_at` and `http_server`.
fn snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() && i > 0 && chars[i - 1] != '_' {
            let after_lower = !chars[i - 1].is_ascii_uppercase();
            let before_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if after_lower || before_lower {
                out.push('_');
            }
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}
/// `IN_PROGRESS`, `users` and `userId` to `InProgress`, `Users` and `UserId`.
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
fn ident(name: &str) -> String {
    let name = snake(name);
    if matches!(name.as_str(), "self" | "super" | "crate" | "_") || name.is_empty() {
        format!("{name}_")
    } else if KEYWORDS.contains(&name.as_str()) {
        format!("r#{name}")
    } else {
        name
    }
}
fn type_ident(name: &str) -> String {
    let name = pascal(name);
    if name.is_empty() || name == "Self" || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        format!("T{name}")
    } else {
        name
    }
}

/// Reports names that collide once mapped to Rust, instead of emitting code that cannot compile.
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

fn rust_type(ty: &Type) -> String {
    let t = "::db_orm::typed";
    match ty {
        Type::Bool => "bool".into(),
        Type::Int => "i64".into(),
        Type::Float => "f64".into(),
        Type::Text | Type::Varchar(_) => "String".into(),
        Type::Decimal { .. } => format!("{t}::Decimal"),
        Type::Bytes => format!("{t}::Bytes"),
        Type::File => format!("{t}::FileValue"),
        Type::Uuid => format!("{t}::Uuid"),
        Type::Timestamp | Type::TimestampP(_) => format!("{t}::Timestamp"),
        Type::Date => format!("{t}::Date"),
        Type::Time | Type::TimeP(_) => format!("{t}::Time"),
        Type::Interval => format!("{t}::Interval"),
        Type::Json => format!("{t}::Json"),
        // One JSON column, whatever the nesting of lists around the declared type.
        Type::Composite(_) => format!("{t}::JsonOf<{}>", rust_json_type(ty)),
        Type::Array(_) if ty.is_composite() => format!("{t}::JsonOf<{}>", rust_json_type(ty)),
        Type::Enum(name) => type_ident(name),
        Type::Array(inner) => format!("Vec<{}>", rust_type(inner)),
        Type::Vector(_) => "Vec<f64>".into(),
        Type::Unsupported(_) => "::db_orm::Value".into(),
    }
}
/// The Rust type of a value inside JSON: a member of a declared type.
fn rust_json_type(ty: &Type) -> String {
    match ty {
        Type::Array(inner) => format!("Vec<{}>", rust_json_type(inner)),
        Type::Composite(name) => type_ident(name),
        other => rust_type(other),
    }
}
fn field_type(scalar: &Scalar) -> String {
    let ty = rust_type(&scalar.ty);
    if scalar.nullable {
        format!("Option<{ty}>")
    } else {
        ty
    }
}

/// A Rust module with one typed model, input builders and delegate per schema model.
/// It depends only on the `db-orm` crate and embeds the schema model it was generated from.
pub fn rust(schema: &Schema) -> Result<String> {
    schema.validate()?;
    let mut out = String::new();
    let w = &mut out;
    let json = serde_json::to_string(schema).map_err(|e| SchemaError::new(e.to_string()))?;
    let mut hashes = "#".to_string();
    while json.contains(&format!("\"{hashes}")) {
        hashes.push('#');
    }
    let _ = write!(
        w,
        "// @generated by `unified-db generate`. Do not edit; regenerate from the schema file.\n\
         #![allow(dead_code, clippy::all)]\n\n\
         /// The schema model this client was generated from.\n\
         pub const SCHEMA: &str = r{hashes}\"{json}\"{hashes};\n\n"
    );

    let mut types = Names::new(
        "schema",
        &[
            "UnifiedDb",
            "Option",
            "Vec",
            "String",
            "Self",
            "Box",
            "Ok",
            "Err",
        ],
    );
    for e in &schema.enums {
        let name = types.claim(type_ident(&e.name))?;
        let mut variants = Names::new(format!("enum {}", e.name), &[]);
        let variants: Vec<(String, &String)> = e
            .values
            .iter()
            .map(|v| Ok((variants.claim(type_ident(v))?, v)))
            .collect::<Result<_>>()?;
        let _ = writeln!(
            w,
            "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]\npub enum {name} {{"
        );
        for (variant, _) in &variants {
            let _ = writeln!(w, "    {variant},");
        }
        let _ = writeln!(
            w,
            "}}\nimpl ::db_orm::typed::IntoValue for {name} {{\n    fn into_value(self) -> ::db_orm::Value {{\n        ::db_orm::Value::Text(\n            match self {{"
        );
        for (variant, value) in &variants {
            let _ = writeln!(w, "                Self::{variant} => \"{value}\",");
        }
        let _ = writeln!(
            w,
            "            }}\n            .to_string(),\n        )\n    }}\n}}\nimpl ::db_orm::typed::FromValue for {name} {{\n    fn from_value(value: ::db_orm::Value) -> ::db_orm::Result<Self> {{\n        match &value {{"
        );
        for (variant, value) in &variants {
            let _ = writeln!(
                w,
                "            ::db_orm::Value::Text(text) if text == \"{value}\" => Ok(Self::{variant}),"
            );
        }
        let _ = writeln!(
            w,
            "            other => Err(::db_orm::OrmError::Decode(format!(\"{name}: {{other:?}}\"))),\n        }}\n    }}\n}}"
        );
        let _ = writeln!(
            w,
            "impl ::db_orm::typed::JsonMember for {name} {{\n    fn to_json(self) -> ::db_orm::serde_json::Value {{\n        match ::db_orm::typed::IntoValue::into_value(self) {{\n            ::db_orm::Value::Text(text) => ::db_orm::serde_json::Value::String(text),\n            _ => ::db_orm::serde_json::Value::Null,\n        }}\n    }}\n    fn from_json(value: ::db_orm::serde_json::Value) -> ::db_orm::Result<Self> {{\n        match value {{\n            ::db_orm::serde_json::Value::String(text) => {{\n                ::db_orm::typed::FromValue::from_value(::db_orm::Value::Text(text))\n            }}\n            other => Err(::db_orm::OrmError::Decode(format!(\"{name}: {{other}}\"))),\n        }}\n    }}\n}}\nimpl ::db_orm::typed::JsonScalar for {name} {{\n    const KIND: ::db_orm::JsonKind = ::db_orm::JsonKind::Text;\n}}\n"
        );
    }

    // Declared JSON types: plain structs that convert to and from a JSON object.
    for t in &schema.types {
        let name = types.claim(type_ident(&t.name))?;
        let mut members = Names::new(format!("type {}", t.name), &[]);
        let members: Vec<(String, &TypeField)> = t
            .fields
            .iter()
            .map(|f| Ok((members.claim(ident(&f.name))?, f)))
            .collect::<Result<_>>()?;
        let _ = writeln!(
            w,
            "#[derive(Debug, Clone, PartialEq)]\npub struct {name} {{"
        );
        for (member, f) in &members {
            let ty = rust_json_type(&f.ty);
            if f.nullable {
                let _ = writeln!(
                    w,
                    "    /// Absent or `null` when `None`.\n    pub {member}: Option<{ty}>,"
                );
            } else {
                let _ = writeln!(w, "    pub {member}: {ty},");
            }
        }
        // `[key] T`: the other keys and their values, under the label's name.
        let extra = match &t.extra {
            Some(extra) => {
                let label = ident(&extra.name);
                if members.iter().any(|(member, _)| *member == label) {
                    return Err(SchemaError::new(format!(
                        "type {}: `[{}]` has the name of a field; rename one",
                        t.name, extra.name
                    )));
                }
                let ty = match extra.nullable {
                    true => format!("Option<{}>", rust_json_type(&extra.ty)),
                    false => rust_json_type(&extra.ty),
                };
                let _ = writeln!(
                    w,
                    "    /// Keys beyond the declared ones.\n    pub {label}: ::std::collections::BTreeMap<String, {ty}>,"
                );
                Some(label)
            }
            None => None,
        };
        let _ = writeln!(
            w,
            "}}\nimpl ::db_orm::typed::JsonMember for {name} {{\n    fn to_json(self) -> ::db_orm::serde_json::Value {{\n        let mut object = ::db_orm::serde_json::Map::new();"
        );
        if let Some(label) = &extra {
            let _ = writeln!(
                w,
                "        for (key, value) in self.{label} {{\n            ::db_orm::typed::put_member(&mut object, &key, value);\n        }}"
            );
        }
        for (member, f) in &members {
            let _ = writeln!(
                w,
                "        ::db_orm::typed::put_member(&mut object, \"{}\", self.{member});",
                f.name
            );
        }
        let _ = writeln!(
            w,
            "        ::db_orm::serde_json::Value::Object(object)\n    }}\n    fn from_json(value: ::db_orm::serde_json::Value) -> ::db_orm::Result<Self> {{\n        let mut object = ::db_orm::typed::json_object(value, \"{}\")?;\n        Ok(Self {{",
            t.name
        );
        for (member, f) in &members {
            let _ = writeln!(
                w,
                "            {member}: ::db_orm::typed::take_member(&mut object, \"{}\")?,",
                f.name
            );
        }
        // Last, so only the keys the declared members did not take remain.
        if let Some(label) = &extra {
            let _ = writeln!(
                w,
                "            {label}: ::db_orm::typed::take_rest(&mut object)?,"
            );
        }
        let _ = writeln!(w, "        }})\n    }}\n}}");
        // Filters on a member: `Type::member(model::field())`.
        let _ = writeln!(w, "impl {name} {{");
        for (member, f) in &members {
            if matches!(f.ty, Type::Array(_) | Type::Json) {
                continue;
            }
            let _ = writeln!(
                w,
                "    pub fn {member}<M>(\n        base: impl Into<::db_orm::typed::JsonCol<M, {name}>>,\n    ) -> ::db_orm::typed::JsonCol<M, {}> {{\n        base.into().member(\"{}\")\n    }}",
                rust_json_type(&f.ty),
                f.name
            );
        }
        let _ = writeln!(w, "}}\n");
    }

    let mut modules = Names::new(
        "schema",
        &[
            "new",
            "connect",
            "transaction",
            "orm",
            "db_orm",
            "std",
            "core",
        ],
    );
    let mut models = Vec::new();
    for m in &schema.models {
        models.push((
            m,
            types.claim(type_ident(&m.name))?,
            modules.claim(ident(&m.name))?,
        ));
    }
    let lookup = |name: &str| {
        models
            .iter()
            .find(|(m, _, _)| m.name == name)
            .map(|(_, ty, module)| (ty.clone(), module.clone()))
            .ok_or_else(|| SchemaError::new(format!("unknown model `{name}`")))
    };

    for (m, ty, module) in &models {
        let mut fields = Names::new(format!("model {}", m.name), &[]);
        let idents: Vec<(String, &Field)> = m
            .fields
            .iter()
            .map(|f| Ok((fields.claim(ident(&f.name))?, f)))
            .collect::<Result<_>>()?;

        let _ = writeln!(w, "#[derive(Debug, Clone, PartialEq)]\npub struct {ty} {{");
        for (name, f) in &idents {
            match &f.kind {
                FieldKind::Scalar(s) => {
                    let _ = writeln!(w, "    pub {name}: {},", field_type(s));
                }
                FieldKind::Relation(r) => {
                    let target = lookup(&r.model)?.0;
                    let shape = if r.arity == Arity::Many {
                        format!("Vec<{target}>")
                    } else {
                        format!("Box<{target}>")
                    };
                    let _ = writeln!(
                        w,
                        "    /// Loaded only when included.\n    pub {name}: Option<{shape}>,"
                    );
                }
            }
        }
        let _ = writeln!(
            w,
            "}}\nimpl ::db_orm::typed::Model for {ty} {{\n    const NAME: &'static str = \"{}\";\n    type Unique = {module}::Unique;\n    type Create = {module}::Create;\n    type Update = {module}::Update;\n    fn from_record(mut record: ::db_orm::Record) -> ::db_orm::Result<Self> {{\n        Ok(Self {{",
            m.name
        );
        for (name, f) in &idents {
            let reader = match &f.kind {
                FieldKind::Scalar(_) => "take",
                FieldKind::Relation(r) if r.arity == Arity::Many => "many",
                FieldKind::Relation(_) => "one",
            };
            let _ = writeln!(
                w,
                "            {name}: ::db_orm::typed::{reader}(&mut record, \"{}\")?,",
                f.name
            );
        }
        let _ = writeln!(
            w,
            "        }})\n    }}\n}}\npub mod {module} {{\n    use super::*;\n"
        );

        for (name, f) in &idents {
            match &f.kind {
                FieldKind::Scalar(s) => {
                    let _ = writeln!(
                        w,
                        "    pub fn {name}() -> ::db_orm::typed::Col<{ty}, {}> {{\n        ::db_orm::typed::Col::new(\"{}\")\n    }}",
                        field_type(s),
                        f.name
                    );
                }
                FieldKind::Relation(r) => {
                    let _ = writeln!(
                        w,
                        "    pub fn {name}() -> ::db_orm::typed::Rel<{ty}, {}> {{\n        ::db_orm::typed::Rel::new(\"{}\")\n    }}",
                        lookup(&r.model)?.0,
                        f.name
                    );
                }
            }
        }

        // Unique keys: the primary key, then each distinct unique set.
        let mut sets: Vec<&Vec<String>> = vec![&m.primary_key];
        for set in m
            .unique
            .iter()
            .chain(m.indexes.iter().filter(|i| i.unique).map(|i| &i.fields))
        {
            if !sets.contains(&set) {
                sets.push(set);
            }
        }
        let mut variants = Names::new(format!("model {} unique keys", m.name), &[]);
        let _ = writeln!(
            w,
            "\n    /// A key that identifies one record.\n    #[derive(Debug, Clone, PartialEq)]\n    pub enum Unique {{"
        );
        let mut arms = String::new();
        for set in sets {
            let variant = variants.claim(set.iter().map(|f| type_ident(f)).collect())?;
            let scalars: Vec<&Scalar> = set.iter().filter_map(|f| m.scalar(f)).collect();
            let tys: Vec<String> = scalars.iter().map(|s| field_type(s)).collect();
            let binds: Vec<String> = (0..set.len()).map(|i| format!("k{i}")).collect();
            let pairs: Vec<String> = set
                .iter()
                .zip(&binds)
                .map(|(f, b)| {
                    format!("(\"{f}\".to_string(), ::db_orm::typed::IntoValue::into_value({b}))")
                })
                .collect();
            let _ = writeln!(w, "        {variant}({}),", tys.join(", "));
            let _ = writeln!(
                arms,
                "                Self::{variant}({}) => vec![{}],",
                binds.join(", "),
                pairs.join(", ")
            );
        }
        let _ = writeln!(
            w,
            "    }}\n    impl ::db_orm::typed::UniqueKey for Unique {{\n        fn into_key(self) -> ::db_orm::Key {{\n            match self {{\n{arms}            }}\n        }}\n    }}"
        );

        let owned: BTreeSet<&String> = m
            .relations()
            .filter(|(_, r)| r.owns_key())
            .flat_map(|(_, r)| &r.fields)
            .collect();
        for update in [false, true] {
            let name = if update { "Update" } else { "Create" };
            let mut methods = Names::new(
                format!("model {} {name} input", m.name),
                &["new", "into_write"],
            );
            let required: Vec<&(String, &Field)> = idents
                .iter()
                .filter(|(_, f)| {
                    matches!(&f.kind, FieldKind::Scalar(s) if !update && !s.nullable && s.default.is_none() && !owned.contains(&f.name))
                })
                .collect();
            let doc = if update {
                "Fields to change; untouched fields keep their value."
            } else {
                "A new record. `new` takes the fields that have no default; setters cover the rest."
            };
            let _ = writeln!(
                w,
                "\n    /// {doc}\n    #[derive(Debug, Clone, Default, PartialEq)]\n    pub struct {name}(::db_orm::Write);\n    impl {name} {{"
            );
            let args: Vec<String> = required
                .iter()
                .filter_map(|(id, f)| match &f.kind {
                    FieldKind::Scalar(s) => Some(format!("{id}: {}", field_type(s))),
                    FieldKind::Relation(_) => None,
                })
                .collect();
            let _ = writeln!(w, "        pub fn new({}) -> Self {{", args.join(", "));
            if required.is_empty() {
                let _ = writeln!(w, "            Self::default()");
            } else {
                let _ = writeln!(w, "            let mut write = ::db_orm::Write::default();");
                for (id, f) in &required {
                    let _ = writeln!(
                        w,
                        "            ::db_orm::typed::set(&mut write, \"{}\", {id});",
                        f.name
                    );
                }
                let _ = writeln!(w, "            Self(write)");
            }
            let _ = writeln!(w, "        }}");
            for (id, f) in &idents {
                match &f.kind {
                    FieldKind::Scalar(s) => {
                        let in_new = required.iter().any(|(_, r)| r.name == f.name);
                        if in_new || (update && m.primary_key.contains(&f.name)) {
                            continue;
                        }
                        let method = methods.claim(id.clone())?;
                        let _ = writeln!(
                            w,
                            "        pub fn {method}(mut self, value: {}) -> Self {{\n            ::db_orm::typed::set(&mut self.0, \"{}\", value);\n            self\n        }}",
                            field_type(s),
                            f.name
                        );
                    }
                    FieldKind::Relation(r) => {
                        let target = lookup(&r.model)?.1;
                        let plain = snake(&f.name);
                        let nullable = if r.owns_key() {
                            r.arity == Arity::Optional
                        } else {
                            schema
                                .owner(m, r)
                                .is_some_and(|(_, owner)| owner.arity == Arity::Optional)
                        };
                        let method = |verb: &str,
                                      arg: &str,
                                      nested: &str,
                                      methods: &mut Names,
                                      w: &mut String|
                         -> Result<()> {
                            let method = methods.claim(format!("{verb}_{plain}"))?;
                            let _ = writeln!(
                                w,
                                "        pub fn {method}(mut self{arg}) -> Self {{\n            ::db_orm::typed::nest(&mut self.0, \"{}\", ::db_orm::Nested::{nested});\n            self\n        }}",
                                f.name
                            );
                            Ok(())
                        };
                        let key = format!("super::{target}::Unique");
                        let input = format!("super::{target}::Create");
                        if r.owns_key() {
                            method(
                                "connect",
                                &format!(", key: {key}"),
                                "Connect(vec![::db_orm::typed::UniqueKey::into_key(key)])",
                                &mut methods,
                                w,
                            )?;
                            method(
                                "create",
                                &format!(", input: {input}"),
                                "Create(vec![::db_orm::typed::Input::into_write(input)])",
                                &mut methods,
                                w,
                            )?;
                            if update && nullable {
                                method(
                                    "disconnect",
                                    "",
                                    "Disconnect(Vec::new())",
                                    &mut methods,
                                    w,
                                )?;
                            }
                        } else {
                            let keys = format!(", keys: Vec<{key}>");
                            method(
                                "create",
                                &format!(", inputs: Vec<{input}>"),
                                "Create(::db_orm::typed::writes(inputs))",
                                &mut methods,
                                w,
                            )?;
                            method(
                                "connect",
                                &keys,
                                "Connect(::db_orm::typed::keys(keys))",
                                &mut methods,
                                w,
                            )?;
                            if update {
                                method(
                                    "delete",
                                    &keys,
                                    "Delete(::db_orm::typed::keys(keys))",
                                    &mut methods,
                                    w,
                                )?;
                                if nullable {
                                    method(
                                        "disconnect",
                                        &keys,
                                        "Disconnect(::db_orm::typed::keys(keys))",
                                        &mut methods,
                                        w,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
            let _ = writeln!(
                w,
                "    }}\n    impl ::db_orm::typed::Input for {name} {{\n        fn into_write(self) -> ::db_orm::Write {{\n            self.0\n        }}\n    }}"
            );
        }
        let _ = writeln!(w, "}}\n");
    }

    let _ = writeln!(
        w,
        "/// The generated client: one delegate per model over a shared connection.\n\
         pub struct UnifiedDb<E: ::db_orm::Executor = ::db_orm::Client> {{\n    pub orm: ::db_orm::Orm<E>,\n}}\n\
         impl UnifiedDb<::db_orm::Client> {{\n    pub fn connect(config: &::db_orm::ClientConfig) -> ::db_orm::Result<Self> {{\n        Self::new(::db_orm::Client::connect(config)?)\n    }}\n}}\n\
         impl<E: ::db_orm::Executor> UnifiedDb<E> {{\n    pub fn new(executor: E) -> ::db_orm::Result<Self> {{\n        Ok(Self {{\n            orm: ::db_orm::Orm::from_json(executor, SCHEMA)?,\n        }})\n    }}\n\
         \x20   /// Runs `work` in one transaction: committed on `Ok`, rolled back on `Err`.\n\
         \x20   pub fn transaction<T>(&mut self, work: impl FnOnce(&mut Self) -> ::db_orm::Result<T>) -> ::db_orm::Result<T> {{\n        let opened = self.orm.begin()?;\n        let result = work(self);\n        self.orm.finish(opened, result.is_ok())?;\n        result\n    }}"
    );
    for (_, ty, module) in &models {
        let _ = writeln!(
            w,
            "    pub fn {module}(&mut self) -> ::db_orm::typed::Delegate<'_, {ty}, E> {{\n        ::db_orm::typed::Delegate::new(&mut self.orm)\n    }}"
        );
    }
    let _ = writeln!(w, "}}");
    Ok(out)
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

/// Members of the client's `fn` object: one per function and procedure. Arguments are
/// encoded as the schema types them and travel as parameters, never inside the statement.
fn ts_calls(schema: &Schema) -> Result<String> {
    use crate::logic::RoutineKind;
    let mut out = String::new();
    for routine in &schema.routines {
        let returns = match &routine.kind {
            RoutineKind::Trigger { .. } => continue,
            RoutineKind::Function { returns } => Some(returns),
            RoutineKind::Procedure => None,
        };
        let (mut params, mut values, mut marks) = (Vec::new(), Vec::new(), Vec::new());
        for (i, param) in routine.params.iter().enumerate() {
            if JS_RESERVED.contains(&param.name.as_str()) {
                return Err(SchemaError::new(format!(
                    "{}: `{}` cannot name a parameter in TypeScript; rename it",
                    routine.name, param.name
                )));
            }
            let ty =
                serde_json::to_string(&param.ty).map_err(|e| SchemaError::new(e.to_string()))?;
            params.push(format!("{}: {}", param.name, ts_type(&param.ty, true)));
            values.push(format!("rt.encode({ty}, {0}, \"{0}\")", param.name));
            marks.push(format!("${}", i + 1));
        }
        let name = format!("\"public\".\"{}\"", routine.name);
        let js =
            |sql: String| serde_json::to_string(&sql).map_err(|e| SchemaError::new(e.to_string()));
        let (params, values) = (params.join(", "), values.join(", "));
        let _ = match returns {
            Some(returns) => {
                let ty = ts_type(returns, false);
                let sql = js(format!("SELECT {name}({})", marks.join(", ")))?;
                writeln!(
                    out,
                    "    {}: async ({params}): Promise<{ty} | null> =>\n      (await this.orm.queryRaw({sql}, [{values}])).rows[0][0] as {ty} | null,",
                    routine.name
                )
            }
            None => {
                let sql = js(format!("CALL {name}({})", marks.join(", ")))?;
                writeln!(
                    out,
                    "    {}: async ({params}): Promise<void> => {{\n      await this.orm.executeRaw({sql}, [{values}]);\n    }},",
                    routine.name
                )
            }
        };
    }
    Ok(out)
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
        Type::File | Type::Unsupported(_) => "rt.Value".into(),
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
    let wrapper = match &scalar.ty {
        Type::Text | Type::Varchar(_) => "TextFilter",
        Type::Decimal { .. } | Type::Interval | Type::Json | Type::File | Type::Unsupported(_) => {
            "Ops"
        }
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
        names.push(source.name.as_str());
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
pub fn typescript_index(datasources: &[&str]) -> String {
    let mut out = String::from(
        "// @generated by `unified-db generate`. Do not edit; regenerate from the schema file.\n",
    );
    for name in datasources {
        let _ = writeln!(
            out,
            "import {{ createClient as open_{name} }} from \"./unified_db_{name}.ts\";"
        );
    }
    let adapters: Vec<String> = datasources
        .iter()
        .map(|name| format!("{name:?}: Parameters<typeof open_{name}>[0]"))
        .collect();
    let opened: Vec<String> = datasources
        .iter()
        .map(|name| format!("open_{name}(adapters[{name:?}])"))
        .collect();
    let fields: Vec<String> = datasources
        .iter()
        .enumerate()
        .map(|(i, name)| format!("    {name:?}: clients[{i}],\n"))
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
    let kv = schema.datasource().is_some_and(|d| d.provider == "redis");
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
        "// @generated by `unified-db generate`. Do not edit; regenerate from the schema file.\n\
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
    let mut delegates = Names::new(
        "schema",
        &[
            "orm",
            "redis",
            "transaction",
            "close",
            "connect",
            "constructor",
            "fn",
        ],
    );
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
                let optional = if s.nullable { "?" } else { "" };
                let _ = writeln!(w, "  {name}{optional}: {};", ts_field(s, true));
            }
            let _ = writeln!(w, "}}\n");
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
        for set in m
            .unique
            .iter()
            .chain(m.indexes.iter().filter(|i| i.unique).map(|i| &i.fields))
        {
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
            "/** The generated client: one store per model over a shared Redis connection. A row is found by its key; no call spans two rows. */\nexport class UnifiedDb {{\n  readonly redis: kv.RedisAdapter;"
        );
        for (m, ty, delegate) in &models {
            let key = m.primary_key.first().and_then(|k| m.scalar(k));
            let key = key.map_or("never".into(), |s| ts_field(s, true));
            let _ = writeln!(
                w,
                "  readonly {delegate}: kv.Store<{ty}, {ty}Create, {key}>;"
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
        return Ok(out);
    }
    let _ = writeln!(
        w,
        "/** The generated client: one delegate per model over a shared connection. */\nexport class UnifiedDb {{\n  readonly orm: rt.Orm;"
    );
    for (_, ty, delegate) in &models {
        let _ = writeln!(w, "  readonly {delegate}: rt.Delegate<{ty}Types>;");
    }
    let calls = ts_calls(schema)?;
    if !calls.is_empty() {
        let _ = writeln!(
            w,
            "  /** The schema's functions and procedures. PostgreSQL only; a function's result is null when it returns null. */\n  readonly fn = {{\n{calls}  }};"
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
            "  /** Runs `work` in one transaction as the role `auth` names, with the `auth` values set for that transaction only: the database's rules for the role decide what `tx` sees and changes. */\n  as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>): Promise<T> {\n    return this.orm.as(auth, (orm) => work(new UnifiedDb(orm)));\n  }\n".to_string(),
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
    let _ = writeln!(
        w,
        "  }}\n\
         \x20 /** Runs `work` in one transaction: committed if it resolves, rolled back if it throws. Use `tx`, not the outer client, inside. */\n\
         \x20 transaction<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T> {{\n    return this.orm.transaction((orm) => work(new UnifiedDb(orm)));\n  }}\n\
         {as_method}{shard_method}\
         \x20 close(): void {{\n    (this.orm.client as {{ close?(): void }}).close?.();\n  }}\n}}\n\n\
         /**\n * A client over PostgreSQL through an adapter from ./adapters, such as\n * `await createClient(nodePostgres(url))`. With `tenant`, `@@tenant` models use that tenant's tables.\n */\n\
         export async function createClient(adapter: Adapter | Promise<Adapter>, options: {{ tenant?: string{shard_option} }} = {{}}): Promise<UnifiedDb> {{\n  return new UnifiedDb(await connect(await adapter, SCHEMA, options));\n}}{auth_type}"
    );
    Ok(out)
}
