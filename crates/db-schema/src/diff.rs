//! Plans the operations that take a live catalog to a schema.
//!
//! The plan is a list of ordinary wire operations meant to run inside one transaction:
//! namespaces, index drops, new collections, a single migration, index creation, then
//! search settings.
use crate::{
    ir::*,
    lower::{lower, managed, rename_settings},
};
use db_core::{
    AdminCatalog, Column, DataType, Expr, ForeignKey, SchemaChange, SchemaMigration, StoragePolicy,
    Table, Value, wire::Operation,
};
use std::collections::{BTreeMap, BTreeSet};

/// The collection that records every applied push: when, what changed, and the schema
/// text that was pushed. The tool owns it; a schema file cannot declare or drop it.
pub const LEDGER: &str = "_schema_migrations";

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Also drop collections the schema does not declare.
    pub prune: bool,
    /// Backfill value for a required `@default(now())` field added to an existing collection.
    pub now_micros: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub operations: Vec<Operation>,
    /// One line per planned change, in execution order.
    pub summary: Vec<String>,
    /// Changes that discard stored data. A caller must have explicit consent to run them.
    pub destructive: Vec<String>,
    pub notes: Vec<String>,
}
impl Plan {
    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
    }
}

fn sorted<T: Clone + Ord>(items: &[T]) -> Vec<T> {
    let mut items = items.to_vec();
    items.sort();
    items
}
fn same_keys(a: &[ForeignKey], b: &[ForeignKey]) -> bool {
    let key = |f: &ForeignKey| format!("{f:?}");
    sorted(&a.iter().map(key).collect::<Vec<_>>()) == sorted(&b.iter().map(key).collect::<Vec<_>>())
}
/// A bound JSON schema is managed outside the schema language, so it is not a type change.
fn same_type(live: &DataType, desired: &DataType) -> bool {
    match (live, desired) {
        (DataType::Json { .. }, DataType::Json { schema: None }) => true,
        (DataType::Array(a), DataType::Array(b)) => same_type(a, b),
        _ => live == desired,
    }
}
fn rename_in(names: &mut [String], old: &str, new: &str) {
    for name in names.iter_mut().filter(|n| *n == old) {
        *name = new.to_string();
    }
}

/// The plan that makes `catalog` match `schema`. Empty when they already agree.
pub fn plan(schema: &Schema, catalog: &AdminCatalog, options: Options) -> Result<Plan> {
    let desired = lower(schema)?;
    if desired.iter().any(|t| t.name == LEDGER) {
        return Err(SchemaError::new(format!(
            "{LEDGER} is reserved for the migration history"
        )));
    }
    let mut plan = Plan::default();
    // The catalog as it will look once the steps planned so far have run.
    let mut live: BTreeMap<String, Table> = catalog
        .tables
        .iter()
        .map(|t| (t.name.clone(), t.clone()))
        .collect();
    let mut changes = Vec::new();
    let (mut index_drops, mut creates, mut index_creates) = (Vec::new(), Vec::new(), Vec::new());
    let mut settings_updates = Vec::new();

    for namespace in schema
        .models
        .iter()
        .map(|m| &m.namespace)
        .collect::<BTreeSet<_>>()
    {
        if !catalog.namespaces.contains(namespace) {
            plan.summary.push(format!("create namespace {namespace}"));
            plan.operations.push(Operation::NamespaceCreate {
                name: namespace.clone(),
            });
        }
    }

    // Collection renames first: everything after refers to the new names.
    let wanted: BTreeSet<&str> = desired.iter().map(|t| t.name.as_str()).collect();
    let mut original = BTreeMap::new();
    for (model, table) in schema.models.iter().zip(&desired) {
        let Some(old) = model
            .was
            .as_ref()
            .map(|was| canonical(&model.namespace, was))
        else {
            continue;
        };
        if live.contains_key(&table.name) || wanted.contains(old.as_str()) {
            continue;
        }
        let Some(mut renamed) = live.remove(&old) else {
            continue;
        };
        renamed.name = table.name.clone();
        live.insert(table.name.clone(), renamed);
        for other in live.values_mut() {
            for fk in other
                .foreign_keys
                .iter_mut()
                .filter(|f| f.parent_table == old)
            {
                fk.parent_table = table.name.clone();
            }
            if let Some(edge) = &mut other.edge {
                for endpoint in [&mut edge.from_table, &mut edge.to_table] {
                    if *endpoint == old {
                        *endpoint = table.name.clone();
                    }
                }
            }
        }
        plan.summary
            .push(format!("rename collection {old} to {}", table.name));
        changes.push(SchemaChange::RenameTable {
            table: old.clone(),
            new_name: table.name.clone(),
        });
        original.insert(table.name.clone(), old);
    }

    let mut column_drops = Vec::new();
    for (model, want) in schema.models.iter().zip(&desired) {
        let name = &want.name;
        if !live.contains_key(name) {
            if catalog.tables.iter().any(|t| &t.name == name) {
                return Err(SchemaError::new(format!(
                    "{name}: the name is still held by a collection being renamed; push in two steps"
                )));
            }
            // Keys and endpoints are attached by the migration, once every collection exists.
            let mut table = want.clone();
            table.foreign_keys.clear();
            table.edge = None;
            plan.summary.push(format!("create collection {name}"));
            creates.push(Operation::CreateTable(table.clone()));
            let from_indexes: Vec<_> = table
                .indexes
                .iter()
                .filter(|i| i.unique)
                .map(|i| i.columns.clone())
                .collect();
            table.unique.extend(from_indexes);
            live.insert(name.clone(), table);
            continue;
        }
        if live[name].storage != want.storage {
            return Err(SchemaError::new(format!(
                "{name}: storage policy of an existing collection cannot change"
            )));
        }
        for (field, scalar) in model.scalars() {
            let Some(old) = &scalar.was else { continue };
            let have = &live[name];
            let has = |column: &str| have.columns.iter().any(|c| c.name == column);
            if has(&scalar.column) || !has(old) || want.columns.iter().any(|c| &c.name == old) {
                continue;
            }
            let new = &scalar.column;
            for other in live.values_mut() {
                for fk in other
                    .foreign_keys
                    .iter_mut()
                    .filter(|f| &f.parent_table == name)
                {
                    rename_in(&mut fk.parent_columns, old, new);
                }
            }
            let t = live
                .get_mut(name)
                .ok_or_else(|| SchemaError::new("planner state"))?;
            for column in t.columns.iter_mut().filter(|c| &c.name == old) {
                column.name = new.clone();
            }
            rename_in(&mut t.primary_key, old, new);
            t.unique.iter_mut().for_each(|u| rename_in(u, old, new));
            t.foreign_keys
                .iter_mut()
                .for_each(|f| rename_in(&mut f.columns, old, new));
            t.indexes
                .iter_mut()
                .for_each(|i| rename_in(&mut i.columns, old, new));
            for index in t.json_indexes.iter_mut().filter(|i| &i.field == old) {
                index.field = new.clone();
            }
            for index in &mut t.search {
                if let Some(weight) = index.fields.remove(old) {
                    index.fields.insert(new.clone(), weight);
                }
                rename_settings(&mut index.settings, &|f| {
                    if f == old { new.clone() } else { f.to_string() }
                });
            }
            if let Some(edge) = &mut t.edge {
                rename_in(&mut edge.from_columns, old, new);
                rename_in(&mut edge.to_columns, old, new);
            }
            plan.summary
                .push(format!("rename {name}.{old} to {new} (field {field})"));
            changes.push(SchemaChange::RenameColumn {
                table: name.clone(),
                column: old.clone(),
                new_name: new.clone(),
            });
        }
        let have = live[name].clone();
        for column in &want.columns {
            let Some(current) = have.columns.iter().find(|c| c.name == column.name) else {
                let default = model
                    .scalars()
                    .find(|(_, s)| s.column == column.name)
                    .and_then(|(_, s)| s.default.as_ref());
                let backfill = match default {
                    Some(DefaultValue::Literal(value)) => Some(value.clone()),
                    Some(DefaultValue::Now) => Some(Value::Timestamp(options.now_micros)),
                    Some(DefaultValue::Uuid | DefaultValue::Call(_)) | None => None,
                };
                if backfill.is_none() && !column.nullable {
                    return Err(SchemaError::new(format!(
                        "{name}.{}: a required field added to an existing collection needs a literal or now() @default to fill existing rows",
                        column.name
                    )));
                }
                plan.summary.push(format!("add {name}.{}", column.name));
                changes.push(SchemaChange::AddColumn {
                    table: name.clone(),
                    column: column.clone(),
                    default: backfill,
                });
                continue;
            };
            let retype = !same_type(&current.data_type, &column.data_type);
            if retype || current.nullable != column.nullable {
                if retype {
                    plan.notes.push(format!(
                        "{name}.{}: the type changes without converting values; every stored value must already fit",
                        column.name
                    ));
                }
                plan.summary.push(format!("alter {name}.{}", column.name));
                changes.push(SchemaChange::AlterColumn {
                    table: name.clone(),
                    column: column.name.clone(),
                    data_type: retype.then(|| column.data_type.clone()),
                    nullable: (current.nullable != column.nullable).then_some(column.nullable),
                    conversion: retype.then(|| Expr::column("value")),
                });
            }
        }
        for column in &have.columns {
            if !want.columns.iter().any(|c| c.name == column.name) {
                plan.destructive
                    .push(format!("drop {name}.{} and its values", column.name));
                column_drops.push(SchemaChange::DropColumn {
                    table: name.clone(),
                    column: column.name.clone(),
                });
            }
        }

        // Indexes are dropped before the migration and created after it, by name.
        let before = original.get(name).unwrap_or(name).clone();
        let mut drop_index = |index: &str, plan: &mut Plan| {
            plan.summary.push(format!("drop index {index} on {before}"));
            index_drops.push(Operation::DropIndex {
                table: before.clone(),
                name: index.to_string(),
            });
        };
        let t = live
            .get_mut(name)
            .ok_or_else(|| SchemaError::new("planner state"))?;
        for index in have.indexes {
            if !want.indexes.iter().any(|w| {
                w.name == index.name && w.columns == index.columns && w.unique == index.unique
            }) {
                drop_index(&index.name, &mut plan);
                t.indexes.retain(|i| i.name != index.name);
                if index.unique
                    && let Some(at) = t.unique.iter().rposition(|u| *u == index.columns)
                {
                    t.unique.remove(at);
                }
            }
        }
        for index in have.json_indexes {
            let managed = matches!(
                index.data_type,
                DataType::Int | DataType::Text | DataType::Bool
            );
            let kept = want.json_indexes.iter().any(|w| {
                w.name == index.name
                    && w.field == index.field
                    && w.path == index.path
                    && w.data_type == index.data_type
            });
            if !kept && (managed || want.json_indexes.iter().any(|w| w.name == index.name)) {
                drop_index(&index.name, &mut plan);
                t.json_indexes.retain(|i| i.name != index.name);
            }
        }
        for index in have.search {
            let declared = want.search.iter().find(|w| w.name == index.name);
            let kept = declared.is_some_and(|w| {
                w.fields == index.fields
                    && w.k1 == index.k1
                    && w.b == index.b
                    && w.analyzer == index.analyzer
                    && w.stop_words == index.stop_words
            });
            if !kept
                && ((index.synonyms.is_empty() && index.related.is_empty()) || declared.is_some())
            {
                drop_index(&index.name, &mut plan);
                t.search.retain(|i| i.name != index.name);
            }
        }
        for index in &want.indexes {
            if !t.indexes.iter().any(|i| i.name == index.name) {
                plan.summary
                    .push(format!("create index {} on {name}", index.name));
                index_creates.push(Operation::CreateIndex {
                    table: name.clone(),
                    index: index.clone(),
                });
            }
        }
        for index in &want.json_indexes {
            if !t.json_indexes.iter().any(|i| i.name == index.name) {
                plan.summary
                    .push(format!("create JSON index {} on {name}", index.name));
                index_creates.push(Operation::CreateJsonIndex {
                    table: name.clone(),
                    index: index.clone(),
                });
            }
        }
        for index in &want.search {
            let Some(live) = t.search.iter().find(|i| i.name == index.name) else {
                plan.summary
                    .push(format!("create search index {} on {name}", index.name));
                index_creates.push(Operation::CreateSearchIndex {
                    table: name.clone(),
                    index: index.clone(),
                });
                continue;
            };
            if managed(&live.settings) != managed(&index.settings) {
                // Query-time only: no postings change. What the language does not state is kept.
                let mut settings = index.settings.clone();
                for facet in &mut settings.facets {
                    if let Some(kept) = live.settings.facets.iter().find(|f| f.field == facet.field)
                    {
                        (facet.size, facet.order) = (kept.size, kept.order);
                    }
                }
                settings.typo = db_core::TypoTolerance {
                    enabled: settings.typo.enabled,
                    ..live.settings.typo.clone()
                };
                plan.summary
                    .push(format!("set search settings of {} on {name}", index.name));
                settings_updates.push(Operation::UpdateSearchSettings {
                    table: name.clone(),
                    index: index.name.clone(),
                    settings,
                });
            }
        }
    }

    for want in &desired {
        let have = &live[&want.name];
        // Unique indexes that exist while the migration runs keep their entry in the list.
        let mut unique = want.unique.clone();
        unique.extend(
            have.indexes
                .iter()
                .filter(|i| i.unique)
                .map(|i| i.columns.clone()),
        );
        if have.primary_key != want.primary_key
            || sorted(&have.unique) != sorted(&unique)
            || !same_keys(&have.foreign_keys, &want.foreign_keys)
            || (!want.checks.is_empty() && have.checks != want.checks)
        {
            plan.summary
                .push(format!("set keys and relations of {}", want.name));
            changes.push(SchemaChange::Constraints {
                table: want.name.clone(),
                primary_key: want.primary_key.clone(),
                unique,
                foreign_keys: want.foreign_keys.clone(),
                // A schema that declares no check leaves existing ones alone.
                checks: if want.checks.is_empty() {
                    have.checks.clone()
                } else {
                    want.checks.clone()
                },
            });
        }
        if have.edge != want.edge {
            plan.summary
                .push(format!("set graph endpoints of {}", want.name));
            changes.push(SchemaChange::Edge {
                table: want.name.clone(),
                edge: want.edge.clone(),
            });
        }
    }
    for change in column_drops {
        if let SchemaChange::DropColumn { table, column } = &change {
            plan.summary.push(format!("drop {table}.{column}"));
        }
        changes.push(change);
    }

    let mut extra: Vec<&Table> = live
        .values()
        .filter(|t| !wanted.contains(t.name.as_str()) && t.name != LEDGER)
        .collect();
    if options.prune {
        // Referencing collections go first so no drop leaves a dangling reference.
        while !extra.is_empty() {
            let refers = |t: &Table, to: &str| {
                t.name != to
                    && (t.foreign_keys.iter().any(|f| f.parent_table == to)
                        || t.edge
                            .as_ref()
                            .is_some_and(|e| e.from_table == to || e.to_table == to))
            };
            let next = extra
                .iter()
                .position(|t| !extra.iter().any(|other| refers(other, &t.name)))
                .unwrap_or(0);
            let table = extra.remove(next);
            plan.destructive
                .push(format!("drop collection {} and its rows", table.name));
            plan.summary.push(format!("drop collection {}", table.name));
            changes.push(SchemaChange::DropTable {
                table: table.name.clone(),
            });
        }
    } else if !extra.is_empty() {
        let names: Vec<&str> = extra.iter().map(|t| t.name.as_str()).collect();
        plan.notes.push(format!(
            "not in the schema and left untouched: {}",
            names.join(", ")
        ));
    }

    plan.operations.extend(index_drops);
    plan.operations.extend(creates);
    if !changes.is_empty() {
        plan.operations
            .push(Operation::ApplyMigration(SchemaMigration {
                catalog_epoch: catalog.catalog_epoch,
                security_epoch: catalog.security_epoch,
                changes,
                cascade: false,
            }));
    }
    plan.operations.extend(index_creates);
    plan.operations.extend(settings_updates);
    // Summary lines were gathered per collection; the note explains the fixed execution order.
    if plan.operations.len() > 1 {
        plan.notes
            .push("runs as one transaction: namespaces, index drops, new collections, one migration, new indexes, search settings".into());
    }
    Ok(plan)
}

impl Plan {
    /// Appends the history entry for this plan, creating the ledger on first use. The entry
    /// is part of the plan, so it commits or rolls back with the change it describes.
    pub fn record(&mut self, catalog: &AdminCatalog, source: &str, label: &str, now_micros: i64) {
        if !catalog.tables.iter().any(|t| t.name == LEDGER) {
            let column = |name: &str, data_type| Column {
                name: name.into(),
                data_type,
                nullable: false,
            };
            self.operations.push(Operation::CreateTable(Table::new(
                LEDGER,
                vec![
                    column("applied_at", DataType::Timestamp),
                    column("summary", DataType::Text),
                    column("destructive", DataType::Bool),
                    column("schema", DataType::Text),
                ],
                vec!["applied_at".into()],
                StoragePolicy::Durable,
            )));
        }
        let mut lines = self.summary.clone();
        if !label.is_empty() {
            lines.insert(0, label.to_string());
        }
        let row = [
            ("applied_at", Value::Timestamp(now_micros)),
            ("summary", Value::Text(lines.join("\n"))),
            ("destructive", Value::Bool(!self.destructive.is_empty())),
            ("schema", Value::Text(source.into())),
        ];
        self.operations.push(Operation::Insert {
            table: LEDGER.into(),
            row: row.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        });
    }

    /// Runs the plan on an open transaction of an embedded database, through the same
    /// engine entry points the server uses for these operations.
    pub fn apply(&self, tx: &mut db_core::Transaction) -> db_core::Result<Vec<String>> {
        let mut warnings = Vec::new();
        for operation in self.operations.clone() {
            match operation {
                Operation::NamespaceCreate { name } => tx.create_namespace(&name)?,
                Operation::DropIndex { table, name } => tx.drop_index(&table, &name)?,
                Operation::CreateTable(table) => tx.create_table(table)?,
                Operation::ApplyMigration(migration) => {
                    warnings.extend(tx.apply_migration(&migration)?.warnings)
                }
                Operation::CreateIndex { table, index } => tx.create_index(&table, index)?,
                Operation::CreateJsonIndex { table, index } => {
                    tx.create_json_index(&table, index)?
                }
                Operation::CreateSearchIndex { table, index } => {
                    tx.create_search_index(&table, index)?
                }
                Operation::UpdateSearchSettings {
                    table,
                    index,
                    settings,
                } => tx.update_search_settings(&table, &index, settings)?,
                Operation::Insert { table, row } if table == LEDGER => tx.insert(&table, row)?,
                _ => {
                    return Err(db_core::Error::Unsupported(
                        "operation outside a schema plan".into(),
                    ));
                }
            }
        }
        Ok(warnings)
    }
}
