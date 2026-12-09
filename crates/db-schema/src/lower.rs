//! Schema model to catalog tables, and catalog back to schema model.
use crate::ir::*;
use db_core::{
    AdminCatalog, BinaryOp, Column, DataType, EdgeType, Expr, ForeignKey, IndexState,
    JsonPathIndex, OrderedIndex, SearchIndex, SearchSettings, Table, TypoTolerance, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// The shape `VARCHAR(n)` has in the catalog, shared with the SQL front end.
fn varchar(limit: i64) -> DataType {
    DataType::Domain {
        name: format!("varchar_{limit}"),
        base: Box::new(DataType::Text),
        check: Some(Box::new(Expr::Binary {
            left: Box::new(Expr::Call {
                name: "LENGTH".into(),
                args: vec![Expr::Column("value".into())],
            }),
            op: BinaryOp::Le,
            right: Box::new(Expr::Literal(Value::Int(limit))),
        })),
        round: None,
    }
}

/// The shape `TIME(p)` and `TIMESTAMP(p)` have in the catalog, shared with the SQL front end.
fn rounded(base: DataType, digits: u8) -> DataType {
    DataType::Domain {
        name: format!(
            "{}_{digits}",
            if base == DataType::Time {
                "time"
            } else {
                "timestamp"
            }
        ),
        base: Box::new(base),
        check: None,
        round: Some(digits),
    }
}

/// The JSON schema a type denotes. A nullable member may be absent or `null`; an object
/// accepts no members beyond the declared ones.
pub fn json_schema(schema: &Schema, ty: &Type, nullable: bool) -> Result<serde_json::Value> {
    use serde_json::json;
    let named = |name: &str| match nullable {
        true => json!([name, "null"]),
        false => json!(name),
    };
    Ok(match ty {
        Type::Bool => json!({ "type": named("boolean") }),
        Type::Int => json!({ "type": named("integer") }),
        Type::Float => json!({ "type": named("number") }),
        Type::Text => json!({ "type": named("string") }),
        Type::Json => json!(true),
        Type::Enum(name) => {
            let def = schema
                .enum_def(name)
                .ok_or_else(|| SchemaError::new(format!("unknown type `{name}`")))?;
            let mut values: Vec<serde_json::Value> = def.values.iter().map(|v| json!(v)).collect();
            if nullable {
                values.push(json!(null));
            }
            json!({ "enum": values })
        }
        Type::Array(inner) => json!({
            "type": named("array"),
            "items": json_schema(schema, inner, false)?,
        }),
        Type::Composite(name) => {
            let def = schema
                .type_def(name)
                .ok_or_else(|| SchemaError::new(format!("unknown type `{name}`")))?;
            let member = |f: &TypeField| -> Result<serde_json::Value> {
                let mut member = json_schema(schema, &f.ty, f.nullable)?;
                if let Some(object) = member.as_object_mut() {
                    let number = |v: f64| match f.ty {
                        Type::Int => json!(v as i64),
                        _ => json!(v),
                    };
                    for (key, value) in [("minimum", f.min), ("maximum", f.max)] {
                        if let Some(value) = value {
                            object.insert(key.into(), number(value));
                        }
                    }
                    for (key, value) in [("minItems", f.min_items), ("maxItems", f.max_items)] {
                        if let Some(value) = value {
                            object.insert(key.into(), json!(value));
                        }
                    }
                }
                Ok(member)
            };
            let mut properties = serde_json::Map::new();
            for f in &def.fields {
                properties.insert(f.name.clone(), member(f)?);
            }
            // `[key] T`: every other key holds a T. Otherwise no other key is allowed.
            let others = match &def.extra {
                Some(extra) => member(extra)?,
                None => json!(false),
            };
            // Sorted, so a schema read back from the catalog lowers to the same value.
            let mut required: Vec<&str> = def
                .fields
                .iter()
                .filter(|f| !f.nullable)
                .map(|f| f.name.as_str())
                .collect();
            required.sort_unstable();
            json!({
                "type": named("object"),
                "properties": properties,
                "required": required,
                "additionalProperties": others,
            })
        }
        other => {
            return Err(SchemaError::new(format!(
                "`{}` cannot be checked inside JSON",
                crate::print::type_name(other)
            )));
        }
    })
}

/// Rewrites every field name a search index's settings hold.
pub(crate) fn rename_settings(set: &mut SearchSettings, name: &dyn Fn(&str) -> String) {
    let each = |field: &mut String| *field = name(field);
    set.facets.iter_mut().for_each(|f| each(&mut f.field));
    set.attribute_order.iter_mut().for_each(each);
    set.custom_ranking
        .iter_mut()
        .for_each(|rank| each(&mut rank.field));
    set.distinct.iter_mut().for_each(each);
    set.default_sort
        .iter_mut()
        .for_each(|rank| each(&mut rank.field));
    set.default_highlight.iter_mut().for_each(each);
    set.typo.disabled_fields = set.typo.disabled_fields.iter().map(|f| name(f)).collect();
    set.snippets = std::mem::take(&mut set.snippets)
        .into_iter()
        .map(|(field, words)| (name(&field), words))
        .collect();
}

/// The part of an index's settings the schema language states. Facet sizes and order and
/// the typo word lengths and exemptions are set elsewhere and stay as the database has them.
pub(crate) fn managed(live: &SearchSettings) -> SearchSettings {
    let mut set = live.clone();
    for facet in &mut set.facets {
        (facet.size, facet.order) = (10, Default::default());
    }
    set.typo = TypoTolerance {
        enabled: live.typo.enabled,
        ..Default::default()
    };
    set
}

pub fn data_type(schema: &Schema, ty: &Type) -> Result<DataType> {
    if ty.is_composite() {
        return Ok(DataType::Json {
            schema: Some(json_schema(schema, ty, false)?),
        });
    }
    Ok(match ty {
        Type::Bool => DataType::Bool,
        Type::Int => DataType::Int,
        Type::Decimal { precision, scale } => DataType::Decimal {
            precision: *precision,
            scale: *scale,
        },
        Type::Float => DataType::Float,
        Type::Text => DataType::Text,
        Type::Varchar(n) => varchar(*n),
        Type::Bytes => DataType::Bytes,
        Type::File => DataType::ObjectStorage { connection: None },
        Type::Vector(_) => {
            return Err(SchemaError::new(
                "Vector fields need PostgreSQL; the native engine has no vector type",
            ));
        }
        Type::Uuid => DataType::Uuid,
        Type::Timestamp => DataType::Timestamp,
        Type::TimestampP(p) => rounded(DataType::Timestamp, *p),
        Type::TimeP(p) => rounded(DataType::Time, *p),
        Type::Date => DataType::Date,
        Type::Time => DataType::Time,
        Type::Interval => DataType::Interval,
        Type::Json | Type::Composite(_) => DataType::Json { schema: None },
        Type::Enum(name) => DataType::Enum(
            schema
                .enum_def(name)
                .ok_or_else(|| SchemaError::new(format!("unknown type `{name}`")))?
                .values
                .clone(),
        ),
        Type::Array(inner) => DataType::Array(Box::new(data_type(schema, inner)?)),
        Type::Unsupported(data_type) => data_type.clone(),
    })
}

/// The collections a validated schema describes, in model order. Ids and versions are unset.
pub fn lower(schema: &Schema) -> Result<Vec<Table>> {
    schema.validate()?;
    if schema.datasources.len() > 1 || schema.datasources.iter().any(|d| d.provider == "redis") {
        return Err(SchemaError::new(
            "the native engine takes a schema with at most one datasource, and not a redis one; push this schema with `udb`",
        ));
    }
    if !schema.routines.is_empty() {
        return Err(SchemaError::new(
            "functions, procedures and triggers need PostgreSQL; the native engine does not run them yet",
        ));
    }
    if !schema.roles.is_empty() || schema.models.iter().any(|m| !m.rules.is_empty()) {
        return Err(SchemaError::new(
            "roles and access rules need PostgreSQL; the native engine's grants are managed through its admin interface",
        ));
    }
    if let Some(m) = schema.models.iter().find(|m| m.tenant) {
        return Err(SchemaError::new(format!(
            "model `{}`: @@tenant needs PostgreSQL; the native engine has one namespace per table",
            m.name
        )));
    }
    if let Some(m) = schema.models.iter().find(|m| m.shard.is_some()) {
        return Err(SchemaError::new(format!(
            "model `{}`: @@shard needs PostgreSQL with Citus; the native engine runs on one node",
            m.name
        )));
    }
    if let Some(m) = schema.models.iter().find(|m| m.partition.is_some()) {
        return Err(SchemaError::new(format!(
            "model `{}`: @@partition needs PostgreSQL; the native engine stores a table in one piece",
            m.name
        )));
    }
    let missing = || SchemaError::new("schema refers to an undeclared field");
    let columns = |m: &Model, fields: &[String]| m.columns(fields).ok_or_else(missing);
    let target = |name: &str| schema.model(name).ok_or_else(missing);
    schema
        .models
        .iter()
        .map(|m| {
            let mut table = Table::new(
                m.canonical(),
                m.scalars()
                    .map(|(_, s)| {
                        Ok(Column {
                            name: s.column.clone(),
                            data_type: data_type(schema, &s.ty)?,
                            nullable: s.nullable,
                        })
                    })
                    .collect::<Result<_>>()?,
                columns(m, &m.primary_key)?,
                m.storage,
            );
            table.namespace = m.namespace.clone();
            table.unique = m
                .unique
                .iter()
                .map(|u| columns(m, u))
                .collect::<Result<_>>()?;
            for (_, r) in m.relations().filter(|(_, r)| r.owns_key()) {
                let parent = target(&r.model)?;
                table.foreign_keys.push(ForeignKey {
                    columns: columns(m, &r.fields)?,
                    parent_table: parent.canonical(),
                    parent_columns: columns(parent, &r.references)?,
                    on_delete: r.on_delete,
                });
            }
            for i in &m.indexes {
                table.indexes.push(OrderedIndex {
                    name: i.name.clone(),
                    columns: columns(m, &i.fields)?,
                    unique: i.unique,
                    state: IndexState::Ready,
                });
            }
            for i in &m.json_indexes {
                table.json_indexes.push(JsonPathIndex {
                    name: i.name.clone(),
                    field: m.scalar(&i.field).ok_or_else(missing)?.column.clone(),
                    path: i.path.clone(),
                    data_type: data_type(schema, &i.ty)?,
                    state: IndexState::Ready,
                });
            }
            for s in &m.search {
                let mut index = SearchIndex::new(
                    s.name.clone(),
                    s.fields
                        .iter()
                        .map(|(f, w)| Ok((m.scalar(f).ok_or_else(missing)?.column.clone(), *w)))
                        .collect::<Result<Vec<_>>>()?,
                );
                (index.k1, index.b) = (s.k1, s.b);
                index.analyzer = s.analyzer.clone();
                index.stop_words = s.stop_words.clone();
                index.settings = s.settings.clone();
                rename_settings(&mut index.settings, &|f| {
                    m.scalar(f)
                        .map_or_else(|| f.to_string(), |s| s.column.clone())
                });
                table.search.push(index);
            }
            let names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
            for check in &m.checks {
                table.checks.push(
                    db_sql::compile_expression(check, &names, 0)
                        .map_err(|e| SchemaError::new(format!("@@check `{check}`: {e}")))?,
                );
            }
            if let Some(e) = &m.edge {
                table.edge = Some(EdgeType {
                    from_table: target(&e.from_model)?.canonical(),
                    to_table: target(&e.to_model)?.canonical(),
                    from_columns: columns(m, &e.from_fields)?,
                    to_columns: columns(m, &e.to_fields)?,
                    on_delete: e.on_delete,
                });
            }
            Ok(table)
        })
        .collect()
}

fn lower_first(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|c| c.to_ascii_lowercase().to_string() + chars.as_str())
        .unwrap_or_default()
}
fn pascal(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| part[..1].to_ascii_uppercase() + &part[1..])
        .collect()
}
/// `base`, or `base` with the smallest numeric suffix not yet taken.
fn fresh(base: &str, taken: &mut BTreeSet<String>) -> String {
    let mut name = base.to_string();
    let mut n = 1;
    while !valid_name(&name) || !taken.insert(name.clone()) {
        n += 1;
        name = format!("{base}{n}");
    }
    name
}

struct Enums<'a> {
    catalog: &'a AdminCatalog,
    defs: Vec<EnumDef>,
    types: Vec<TypeDef>,
    taken: BTreeSet<String>,
}
impl Enums<'_> {
    /// The declared type, or lists of one, whose JSON schema is exactly `schema`. Types and
    /// enums are declared as needed. `None` when the language cannot say this schema.
    fn json_type(&mut self, schema: &serde_json::Value, hint: &str) -> Option<Type> {
        let before = (self.defs.len(), self.types.len(), self.taken.clone());
        let found = self
            .shape(schema, hint, 0)
            .filter(|(ty, nullable)| !nullable && ty.is_composite())
            .map(|(ty, _)| ty);
        // Reading is only trusted when writing it back gives the same schema.
        let exact = found.as_ref().is_some_and(|ty| {
            let probe = Schema {
                enums: self.defs.clone(),
                types: self.types.clone(),
                models: Vec::new(),
                ..Schema::default()
            };
            json_schema(&probe, ty, false).ok().as_ref() == Some(schema)
        });
        if !exact {
            self.defs.truncate(before.0);
            self.types.truncate(before.1);
            self.taken = before.2;
            return None;
        }
        found
    }
    fn shape(
        &mut self,
        schema: &serde_json::Value,
        hint: &str,
        depth: usize,
    ) -> Option<(Type, bool)> {
        use serde_json::Value as J;
        let object = match schema {
            J::Bool(true) => return Some((Type::Json, false)),
            J::Object(object) => object,
            _ => return None,
        };
        if let Some(values) = object.get("enum").and_then(J::as_array) {
            let names: Vec<String> = values
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            if names.is_empty() || !names.iter().all(|v| valid_name(v)) {
                return None;
            }
            let nullable = values.iter().any(J::is_null);
            return Some((Type::Enum(self.name(&names, hint)), nullable));
        }
        let (kind, nullable) = match object.get("type")? {
            J::String(kind) => (kind.as_str(), false),
            J::Array(kinds) => match kinds.as_slice() {
                [J::String(kind), J::String(null)] if null == "null" => (kind.as_str(), true),
                _ => return None,
            },
            _ => return None,
        };
        let ty = match kind {
            "boolean" => Type::Bool,
            "integer" => Type::Int,
            "number" => Type::Float,
            "string" => Type::Text,
            "array" => Type::Array(Box::new(self.shape(object.get("items")?, hint, depth)?.0)),
            "object" if depth < 8 => {
                let required: BTreeSet<&str> = object
                    .get("required")?
                    .as_array()?
                    .iter()
                    .filter_map(J::as_str)
                    .collect();
                let mut fields = Vec::new();
                for (name, member) in object.get("properties")?.as_object()? {
                    let (ty, _) = self.shape(member, &format!("{hint}_{name}"), depth + 1)?;
                    fields.push(TypeField {
                        name: name.clone(),
                        ty,
                        nullable: !required.contains(name.as_str()),
                        min: member.get("minimum").and_then(J::as_f64),
                        max: member.get("maximum").and_then(J::as_f64),
                        min_items: member.get("minItems").and_then(J::as_u64),
                        max_items: member.get("maxItems").and_then(J::as_u64),
                    });
                }
                match self.types.iter().find(|t| t.fields == fields) {
                    Some(same) => Type::Composite(same.name.clone()),
                    None => {
                        let base = pascal(hint);
                        let name = fresh(
                            if base.is_empty() { "Type" } else { &base },
                            &mut self.taken,
                        );
                        self.types.push(TypeDef {
                            name: name.clone(),
                            fields,
                            extra: None,
                        });
                        Type::Composite(name)
                    }
                }
            }
            _ => return None,
        };
        Some((ty, nullable))
    }
    fn name(&mut self, values: &[String], hint: &str) -> String {
        if let Some(e) = self.defs.iter().find(|e| e.values == values) {
            return e.name.clone();
        }
        let base = self
            .catalog
            .named_types
            .iter()
            .find(|(_, t)| matches!(t, DataType::Enum(v) if v == values))
            .map_or_else(|| pascal(hint), |(name, _)| pascal(name));
        let name = fresh(
            if base.is_empty() { "Enum" } else { &base },
            &mut self.taken,
        );
        self.defs.push(EnumDef {
            name: name.clone(),
            values: values.to_vec(),
        });
        name
    }
    fn ty(&mut self, data_type: &DataType, hint: &str) -> Type {
        match data_type {
            DataType::Bool => Type::Bool,
            DataType::Int => Type::Int,
            DataType::Decimal { precision, scale } => Type::Decimal {
                precision: *precision,
                scale: *scale,
            },
            DataType::Float => Type::Float,
            DataType::Text => Type::Text,
            DataType::Bytes => Type::Bytes,
            DataType::ObjectStorage { connection: None } => Type::File,
            DataType::Uuid => Type::Uuid,
            DataType::Timestamp => Type::Timestamp,
            DataType::Date => Type::Date,
            DataType::Time => Type::Time,
            DataType::Interval => Type::Interval,
            DataType::Json { schema: None } => Type::Json,
            DataType::Json {
                schema: Some(schema),
            } => self
                .json_type(schema, hint)
                .unwrap_or_else(|| Type::Unsupported(data_type.clone())),
            DataType::Array(inner) => Type::Array(Box::new(self.ty(inner, hint))),
            DataType::Enum(values)
                if values.iter().all(|v| valid_name(v)) && !values.is_empty() =>
            {
                Type::Enum(self.name(values, hint))
            }
            DataType::Domain {
                base,
                round: Some(digits),
                ..
            } if *data_type == rounded((**base).clone(), *digits) => {
                if **base == DataType::Time {
                    Type::TimeP(*digits)
                } else {
                    Type::TimestampP(*digits)
                }
            }
            DataType::Domain { name, .. } => name
                .strip_prefix("varchar_")
                .and_then(|n| n.parse().ok())
                .filter(|n| *data_type == varchar(*n))
                .map_or_else(|| Type::Unsupported(data_type.clone()), Type::Varchar),
            other => Type::Unsupported(other.clone()),
        }
    }
}

/// The schema a live catalog corresponds to, plus notes on what the language cannot show.
///
/// Relation field names and enum names are derived; client-side defaults are not recoverable.
pub fn introspect(catalog: &AdminCatalog) -> Result<(Schema, Vec<String>)> {
    let mut notes = Vec::new();
    let mut taken: BTreeSet<String> = SCALARS.iter().map(|s| s.to_string()).collect();
    let mut model_of = BTreeMap::new();
    // The migration history is the tool's, not part of the schema.
    let mut tables: Vec<&Table> = catalog
        .tables
        .iter()
        .filter(|t| t.name != crate::diff::LEDGER)
        .collect();
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    for t in &tables {
        let local = t.name.rsplit('.').next().unwrap_or(&t.name);
        let name = if taken.contains(local) {
            fresh(&format!("{}_{local}", t.namespace), &mut taken)
        } else {
            fresh(local, &mut taken)
        };
        model_of.insert(t.name.clone(), name);
    }
    let mut enums = Enums {
        catalog,
        defs: Vec::new(),
        types: Vec::new(),
        taken,
    };
    let mut models = Vec::new();
    for t in &tables {
        let name = model_of[&t.name].clone();
        if !t.checks.is_empty() {
            notes.push(format!(
                "{}: check constraints are kept by the database but not shown",
                t.name
            ));
        }
        if !t.hidden_fields.is_empty() {
            notes.push(format!(
                "{}: hidden fields are kept by the database but not shown",
                t.name
            ));
        }
        // A unique index contributes one entry to the table's unique list; show it once.
        let mut unique = t.unique.clone();
        for i in t.indexes.iter().filter(|i| i.unique) {
            if let Some(at) = unique.iter().rposition(|u| *u == i.columns) {
                unique.remove(at);
            }
        }
        let mut search = Vec::new();
        for s in &t.search {
            if s.synonyms.is_empty() && s.related.is_empty() {
                search.push(Search {
                    name: s.name.clone(),
                    fields: s.fields.iter().map(|(f, w)| (f.clone(), *w)).collect(),
                    k1: s.k1,
                    b: s.b,
                    analyzer: s.analyzer.clone(),
                    stop_words: s.stop_words.clone(),
                    settings: managed(&s.settings),
                });
            } else {
                notes.push(format!(
                    "{}: search index `{}` has synonyms or related fields; it is left unmanaged",
                    t.name, s.name
                ));
            }
        }
        models.push(Model {
            datasource: None,
            ttl: None,
            table: t.name.rsplit('.').next().unwrap_or(&t.name).to_string(),
            namespace: t.namespace.clone(),
            storage: t.storage,
            was: None,
            fields: t
                .columns
                .iter()
                .map(|c| Field {
                    name: c.name.clone(),
                    kind: FieldKind::Scalar(Scalar {
                        column: c.name.clone(),
                        ty: enums.ty(&c.data_type, &format!("{name}_{}", c.name)),
                        nullable: c.nullable,
                        default: None,
                        was: None,
                        deny: Vec::new(),
                    }),
                })
                .collect(),
            primary_key: t.primary_key.clone(),
            unique,
            indexes: t
                .indexes
                .iter()
                .map(|i| Index {
                    name: i.name.clone(),
                    fields: i.columns.clone(),
                    unique: i.unique,
                })
                .collect(),
            vector_indexes: Vec::new(),
            json_indexes: t
                .json_indexes
                .iter()
                .filter_map(|i| {
                    let ty = match i.data_type {
                        DataType::Int => Type::Int,
                        DataType::Text => Type::Text,
                        DataType::Bool => Type::Bool,
                        _ => {
                            notes.push(format!(
                                "{}: JSON index `{}` is left unmanaged",
                                t.name, i.name
                            ));
                            return None;
                        }
                    };
                    Some(JsonIndex {
                        name: i.name.clone(),
                        field: i.field.clone(),
                        path: i.path.clone(),
                        ty,
                    })
                })
                .collect(),
            search,
            checks: Vec::new(),
            traversals: Vec::new(),
            partition: None,
            tenant: false,
            shard: None,
            rules: Vec::new(),
            edge: match &t.edge {
                Some(e) => match (model_of.get(&e.from_table), model_of.get(&e.to_table)) {
                    // The engine keeps no end names; a pulled schema calls them `source`
                    // and `target`.
                    (Some(from), Some(to)) => Some(Edge {
                        from_name: "source".into(),
                        to_name: "target".into(),
                        from_model: from.clone(),
                        from_fields: e.from_columns.clone(),
                        to_model: to.clone(),
                        to_fields: e.to_columns.clone(),
                        on_delete: e.on_delete,
                    }),
                    _ => {
                        return Err(SchemaError::new(format!(
                            "{}: edge endpoint is missing",
                            t.name
                        )));
                    }
                },
                None => None,
            },
            name,
        });
    }
    // Relation fields: the child gets the owning side, the parent a back-reference.
    for (child, t) in tables.iter().enumerate() {
        for fk in &t.foreign_keys {
            let parent = tables
                .iter()
                .position(|p| p.name == fk.parent_table)
                .ok_or_else(|| {
                    SchemaError::new(format!("{}: foreign-key parent is missing", t.name))
                })?;
            let several = t
                .foreign_keys
                .iter()
                .filter(|o| o.parent_table == fk.parent_table)
                .count()
                > 1;
            let relation_name =
                several.then(|| format!("{}_{}", models[child].name, fk.columns.join("_")));
            let stem = match fk.columns.as_slice() {
                [one] => one
                    .strip_suffix("_id")
                    .or_else(|| one.strip_suffix("Id"))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                _ => None,
            }
            .unwrap_or_else(|| lower_first(&models[parent].name));
            let optional = fk
                .columns
                .iter()
                .any(|c| t.columns.iter().any(|col| &col.name == c && col.nullable));
            let single = models[child].is_unique(&fk.columns);
            let (child_name, parent_name) =
                (models[child].name.clone(), models[parent].name.clone());
            let names = |model: &Model, base: &str| {
                let mut taken = model.fields.iter().map(|f| f.name.clone()).collect();
                fresh(base, &mut taken)
            };
            let forward = names(&models[child], &stem);
            models[child].fields.push(Field {
                name: forward,
                kind: FieldKind::Relation(Relation {
                    model: parent_name,
                    arity: if optional {
                        Arity::Optional
                    } else {
                        Arity::One
                    },
                    name: relation_name.clone(),
                    fields: fk.columns.clone(),
                    references: fk.parent_columns.clone(),
                    on_delete: fk.on_delete,
                }),
            });
            let back_base = lower_first(&child_name) + if single { "" } else { "s" };
            let back = names(&models[parent], &back_base);
            models[parent].fields.push(Field {
                name: back,
                kind: FieldKind::Relation(Relation {
                    model: child_name,
                    arity: if single { Arity::Optional } else { Arity::Many },
                    name: relation_name,
                    fields: Vec::new(),
                    references: Vec::new(),
                    on_delete: Default::default(),
                }),
            });
        }
    }
    let schema = Schema {
        enums: enums.defs,
        types: enums.types,
        models,
        ..Schema::default()
    };
    schema.validate()?;
    Ok((schema, notes))
}
