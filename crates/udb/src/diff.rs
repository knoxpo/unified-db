//! Plans the SQL that takes a live database to a schema file's state.
//!
//! Order: schemas, enum types, renames, drops of stale keys, indexes, checks and triggers,
//! drops of functions whose signature changed, table changes, pruning, functions, then new
//! indexes, checks, foreign keys and triggers. The plan is meant to run inside one
//! transaction.
use crate::{
    HISTORY, LEDGER, Name, Result, Shard, State, Table, ident, idents, literal, normal_default,
    qualified,
};

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub statements: Vec<String>,
    /// Changes that can discard stored data. A caller must have explicit consent to run them.
    pub destructive: Vec<String>,
    pub notes: Vec<String>,
}

fn column_sql(column: &crate::Column) -> String {
    let mut sql = format!("{} {}", ident(&column.name), column.ty);
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    match (&column.default, column.generated) {
        (Some(expr), true) => sql.push_str(&format!(" GENERATED ALWAYS AS ({expr}) STORED")),
        (Some(default), false) => sql.push_str(&format!(" DEFAULT {default}")),
        (None, _) => {}
    }
    sql
}

/// What a column's default needs before the column exists: its sequence.
fn default_before(column: &crate::Column) -> Vec<String> {
    let Some((seq, start, step)) = &column.sequence else {
        return Vec::new();
    };
    vec![format!(
        "CREATE SEQUENCE IF NOT EXISTS {} START WITH {start} INCREMENT BY {step}",
        qualified(seq)
    )]
}

/// What a column's default needs once the column exists: the sequence owned by it, so it
/// goes with the column, and the text of a default PostgreSQL would rewrite, kept as the
/// column's comment.
fn default_after(on: &str, column: &crate::Column) -> Vec<String> {
    let mut sql = Vec::new();
    if let Some((seq, _, _)) = &column.sequence {
        sql.push(format!(
            "ALTER SEQUENCE {} OWNED BY {on}.{}",
            qualified(seq),
            ident(&column.name)
        ));
    }
    if let (true, Some(default)) = (column.noted, &column.default) {
        sql.push(format!(
            "COMMENT ON COLUMN {on}.{} IS {}",
            ident(&column.name),
            literal(&format!("{}{default}", crate::NOTED_DEFAULT))
        ));
    }
    sql
}
fn create_table(name: &Name, table: &Table) -> String {
    let mut lines: Vec<String> = table.columns.iter().map(column_sql).collect();
    if !table.primary_key.is_empty() {
        lines.push(format!("PRIMARY KEY {}", idents(&table.primary_key)));
    }
    let unlogged = if table.unlogged { "UNLOGGED " } else { "" };
    let partition = match &table.partition {
        Some(p) => format!(" PARTITION BY {}", p.by),
        None => String::new(),
    };
    format!(
        "CREATE {unlogged}TABLE {} (\n  {}\n){partition}",
        qualified(name),
        lines.join(",\n  ")
    )
}

/// An enum type, always in `public`, where introspection reads enums and routines name them.
fn public(name: &str) -> String {
    qualified(&("public".to_string(), name.to_string()))
}

/// The statements that make `function` match the file, none when it already does.
fn make_function(live: &State, name: &str, function: &crate::Function) -> Vec<String> {
    let current = live.functions.get(name);
    let same = current
        .is_some_and(|c| c.signature == function.signature && c.definition == function.definition);
    if same {
        return Vec::new();
    }
    let kind = if function.kind == 'p' {
        "PROCEDURE"
    } else {
        "FUNCTION"
    };
    let qualified_name = qualified(&("public".to_string(), name.to_string()));
    let comment = match function.raw {
        // The server names the one function of that name with its parameter types; a second
        // of the same name makes `::regproc` fail, and the push with it.
        true => format!(
            "DO $udb$ BEGIN EXECUTE format('COMMENT ON {kind} %s IS %L', {}::regproc::regprocedure, {}); END $udb$",
            literal(&qualified_name),
            literal(&function.comment())
        ),
        false => format!(
            "COMMENT ON {kind} {qualified_name}({}) IS {}",
            function.args,
            literal(&function.comment())
        ),
    };
    vec![function.create.clone(), comment]
}

fn rename_in(names: &mut [String], old: &str, new: &str) {
    for name in names.iter_mut().filter(|n| *n == old) {
        *name = new.to_string();
    }
}

/// Labels added to an enum, each with the SQL placing it. Removing or reordering labels
/// would rewrite stored values, so it is refused.
fn enum_changes(name: &str, live: &[String], desired: &[String]) -> Result<Vec<String>> {
    let mut kept = desired.iter().filter(|v| live.contains(v));
    if !live.iter().all(|v| kept.next() == Some(v)) {
        return Err(format!(
            "enum {name}: removing or reordering values is not supported on PostgreSQL"
        ));
    }
    let mut known: Vec<&String> = live.iter().collect();
    let mut statements = Vec::new();
    for (at, value) in desired.iter().enumerate() {
        if known.contains(&value) {
            continue;
        }
        let place = match desired[at + 1..].iter().find(|v| known.contains(v)) {
            Some(next) => format!(" BEFORE {}", literal(next)),
            None => String::new(),
        };
        statements.push(format!(
            "ALTER TYPE {} ADD VALUE {}{place}",
            public(name),
            literal(value)
        ));
        known.push(value);
    }
    Ok(statements)
}

/// The pieces `wanted` needs that `current` lacks. Changing how a table is split would move
/// every row, so it is refused, as is changing or removing a list or hash piece; range pieces
/// that fall out of the window are left to [`upkeep`].
fn partition_changes(
    name: &Name,
    wanted: &Table,
    current: Option<&Table>,
    today: Option<&str>,
) -> Result<Vec<String>> {
    let table = qualified(name);
    let (wanted, have) = (
        wanted.partition.as_ref(),
        current.and_then(|c| c.partition.as_ref()),
    );
    if current.is_some() && wanted.map(|p| &p.by) != have.map(|p| &p.by) {
        return Err(format!(
            "{table}: changing how a table is partitioned rewrites every row, which push does \
             not do yet; create the new layout under another name and copy the rows"
        ));
    }
    let Some(wanted) = wanted else {
        return Ok(Vec::new());
    };
    let empty = Default::default();
    let have = have.map_or(&empty, |p| &p.children);
    let mut pieces: Vec<(String, String)> = wanted
        .children
        .iter()
        .map(|(n, b)| (n.clone(), b.clone()))
        .collect();
    if let Some(rule) = &wanted.range {
        let today = today.ok_or("the server's date is needed to place range partitions")?;
        pieces.extend(crate::range_pieces(&name.1, rule, today)?);
    } else if let Some(gone) = have.keys().find(|n| !wanted.children.contains_key(*n)) {
        return Err(format!(
            "{table}: removing partition {gone} would move its rows, which push does not do yet"
        ));
    }
    let mut sql = Vec::new();
    for (piece, bound) in pieces {
        match have.get(&piece) {
            Some(old) if wanted.range.is_some() || *old == bound => {}
            Some(old) => {
                return Err(format!(
                    "{table}: partition {piece} is {old}; changing it to {bound} would move rows, \
                     which push does not do yet"
                ));
            }
            None => sql.push(format!(
                "CREATE TABLE {} PARTITION OF {table} {bound}",
                qualified(&(name.0.clone(), piece))
            )),
        }
    }
    Ok(sql)
}

/// Range partition upkeep: the pieces the window now needs, and, when `drop` is set, the
/// removal of pieces more than `keep` periods old. Pieces this tool did not name are left
/// alone. Only tables already partitioned the way the file says are touched.
pub fn upkeep(desired: &State, live: &State, drop: bool) -> Result<Plan> {
    let mut plan = Plan::default();
    let today = live
        .today
        .as_deref()
        .ok_or("the server's date is needed to place range partitions")?;
    for (name, table) in &desired.tables {
        let Some(rule) = table.partition.as_ref().and_then(|p| p.range) else {
            continue;
        };
        let current = live.tables.get(name);
        if current.and_then(|c| c.partition.as_ref()).map(|p| &p.by)
            != table.partition.as_ref().map(|p| &p.by)
        {
            plan.notes.push(format!(
                "{} is not partitioned as the file says; run push first",
                qualified(name)
            ));
            continue;
        }
        plan.statements
            .extend(partition_changes(name, table, current, Some(today))?);
        let Some(keep) = rule.keep else { continue };
        let oldest = crate::range_pieces(&name.1, &rule, today)?
            .first()
            .and_then(|(piece, _)| crate::piece_period(&name.1, rule.every, piece))
            .ok_or("no current range partition")?
            - i64::from(keep);
        let children = current
            .and_then(|c| c.partition.as_ref())
            .map(|p| &p.children);
        for piece in children.into_iter().flat_map(|c| c.keys()) {
            let Some(n) = crate::piece_period(&name.1, rule.every, piece) else {
                continue;
            };
            if n >= oldest {
                continue;
            }
            let qualified_piece = qualified(&(name.0.clone(), piece.clone()));
            plan.destructive
                .push(format!("drop partition {qualified_piece} and its rows"));
            if drop {
                plan.statements.push(format!(
                    "ALTER TABLE {} DETACH PARTITION {qualified_piece}",
                    qualified(name)
                ));
                plan.statements
                    .push(format!("DROP TABLE {qualified_piece}"));
            }
        }
    }
    sequential(&mut plan, desired, live);
    Ok(plan)
}

/// The plan that makes `live` match `desired`. Empty when they already agree. With `prune`
/// it also drops tables and enum types the schema does not declare.
pub fn plan(desired: &State, live: &State, prune: bool) -> Result<Plan> {
    let mut plan = Plan::default();
    let mut live = live.clone();
    live.tables
        .remove(&("public".to_string(), LEDGER.to_string()));
    live.tables
        .remove(&("public".to_string(), HISTORY.to_string()));
    // Another tenant's schema is not this plan's business: a push for one tenant, or for the
    // shared tables only, never touches it.
    let other_tenant =
        |schema: &String| schema.starts_with("t_") && !desired.schemas.contains(schema);
    live.tables.retain(|(schema, _), _| !other_tenant(schema));
    if let Some(stray) = desired.tenant_tables.iter().find(|t| {
        live.tables
            .contains_key(&("public".to_string(), (*t).clone()))
    }) {
        return Err(format!(
            "public.{stray} has the name of a @@tenant table; a client without a tenant would read it, so rename or drop it first"
        ));
    }
    live.schemas.retain(|schema| !other_tenant(schema));
    let sql = &mut plan.statements;

    for schema in desired.schemas.difference(&live.schemas) {
        sql.push(format!("CREATE SCHEMA {}", ident(schema)));
    }
    // Fails with PostgreSQL's own message when the server does not have the extension.
    for extension in desired.extensions.difference(&live.extensions) {
        // Routines call pgcrypto as `public.gen_random_bytes`, so it goes in `public`.
        let schema = if extension == "pgcrypto" {
            " WITH SCHEMA \"public\""
        } else {
            ""
        };
        sql.push(format!(
            "CREATE EXTENSION IF NOT EXISTS {}{schema}",
            ident(extension)
        ));
    }
    for (name, values) in &desired.enums {
        match live.enums.get(name) {
            None => {
                let values: Vec<String> = values.iter().map(|v| literal(v)).collect();
                sql.push(format!(
                    "CREATE TYPE {} AS ENUM ({})",
                    public(name),
                    values.join(", ")
                ));
            }
            Some(old) => sql.extend(enum_changes(name, old, values)?),
        }
    }

    // Renames, applied to the live picture so everything after sees the new names.
    for (name, table) in &desired.tables {
        let Some(old) = table.was.as_ref().map(|was| (name.0.clone(), was.clone())) else {
            continue;
        };
        if live.tables.contains_key(name) {
            continue;
        }
        if let Some(table) = live.tables.remove(&old) {
            sql.push(format!(
                "ALTER TABLE {} RENAME TO {}",
                qualified(&old),
                ident(&name.1)
            ));
            live.tables.insert(name.clone(), table);
            for key in live.tables.values_mut().flat_map(|t| &mut t.foreign_keys) {
                if key.parent == old {
                    key.parent = name.clone();
                }
            }
        }
    }
    for (name, table) in &desired.tables {
        for column in &table.columns {
            let Some(was) = &column.was else { continue };
            let Some(current) = live.tables.get_mut(name) else {
                continue;
            };
            let has = |c: &str| current.columns.iter().any(|x| x.name == c);
            if has(&column.name) || !has(was) {
                continue;
            }
            sql.push(format!(
                "ALTER TABLE {} RENAME COLUMN {} TO {}",
                qualified(name),
                ident(was),
                ident(&column.name)
            ));
            for c in current.columns.iter_mut().filter(|c| &c.name == was) {
                c.name = column.name.clone();
            }
            rename_in(&mut current.primary_key, was, &column.name);
            for key in &mut current.foreign_keys {
                rename_in(&mut key.columns, was, &column.name);
            }
            // PostgreSQL follows the rename inside plain indexes. An expression index keeps
            // working too, but its recorded definition is stale, so it is rebuilt below.
            for index in current.indexes.values_mut().filter(|i| !i.is_expression()) {
                index.def = index.def.replace(&ident(was), &ident(&column.name));
            }
            for key in live.tables.values_mut().flat_map(|t| &mut t.foreign_keys) {
                if &key.parent == name {
                    rename_in(&mut key.parent_columns, was, &column.name);
                }
            }
        }
    }

    // Stale keys, indexes and checks on tables that stay.
    for (name, table) in &desired.tables {
        let Some(current) = live.tables.get_mut(name) else {
            continue;
        };
        let on = qualified(name);
        current.foreign_keys.retain(|key| {
            let keep = table.foreign_keys.contains(key);
            if !keep {
                sql.push(format!(
                    "ALTER TABLE {on} DROP CONSTRAINT {}",
                    ident(&key.name)
                ));
            }
            keep
        });
        current.checks.retain(|check| {
            let keep = table.checks.iter().any(|c| c.name == check.name);
            if !keep {
                sql.push(format!(
                    "ALTER TABLE {on} DROP CONSTRAINT {}",
                    ident(&check.name)
                ));
            }
            keep
        });
        current.indexes.retain(|index_name, index| {
            let keep = table
                .indexes
                .get(index_name)
                .is_some_and(|d| (d.unique, &d.def) == (index.unique, &index.def));
            if !keep && index.constraint {
                sql.push(format!(
                    "ALTER TABLE {on} DROP CONSTRAINT {}",
                    ident(index_name)
                ));
            } else if !keep {
                sql.push(format!(
                    "DROP INDEX {}.{}",
                    ident(&name.0),
                    ident(index_name)
                ));
            }
            keep
        });
        current.triggers.retain(|trigger, (definition, _)| {
            let keep = table
                .triggers
                .get(trigger)
                .is_some_and(|d| d.0 == *definition);
            if !keep {
                sql.push(format!("DROP TRIGGER {} ON {on}", ident(trigger)));
            }
            keep
        });
    }
    // A table the file no longer declares keeps its rows until --prune, but a trigger on it
    // whose routine is gone must go now, before that routine's function is dropped.
    for (name, current) in live
        .tables
        .iter_mut()
        .filter(|(n, _)| !desired.tables.contains_key(*n))
    {
        current.triggers.retain(|trigger, _| {
            let keep = desired.functions.contains_key(trigger);
            if !keep {
                sql.push(format!(
                    "DROP TRIGGER {} ON {}",
                    ident(trigger),
                    qualified(name)
                ));
            }
            keep
        });
    }

    // A function whose parameters, result or kind changed is dropped and made again: CREATE
    // OR REPLACE cannot change those. One the file no longer declares goes with --prune,
    // except a trigger's, which goes with its trigger.
    let routine = |kind: char| if kind == 'p' { "PROCEDURE" } else { "FUNCTION" };
    let function_name = |name: &str| qualified(&("public".to_string(), name.to_string()));
    for (name, old) in &live.functions {
        let wanted = desired.functions.get(name);
        let changed = wanted.is_some_and(|f| f.signature != old.signature);
        if changed || (wanted.is_none() && (prune || old.kind == 't')) {
            sql.push(format!(
                "DROP {} {}({})",
                routine(old.kind),
                function_name(name),
                old.args
            ));
        } else if wanted.is_none() {
            plan.notes.push(format!(
                "{} {name} is not in the schema file; --prune drops it",
                routine(old.kind).to_lowercase()
            ));
        }
    }

    // A function a column default calls must exist before that column. PostgreSQL also
    // resolves a row variable's table when it makes a function, so one that declares rows of
    // a table this push creates cannot be made this early.
    for (name, function) in desired.functions.iter().filter(|(_, f)| f.early) {
        if let Some(table) = function.rows.iter().find(|t| !live.tables.contains_key(*t)) {
            return Err(format!(
                "{name} is a column default and declares rows of {}, which this push creates; push the table first, then the default",
                qualified(table)
            ));
        }
        sql.extend(make_function(&live, name, function));
    }

    for (name, table) in &desired.tables {
        let on = qualified(name);
        let Some(current) = live.tables.get(name) else {
            sql.extend(table.columns.iter().flat_map(default_before));
            sql.push(create_table(name, table));
            sql.extend(table.columns.iter().flat_map(|c| default_after(&on, c)));
            sql.extend(partition_changes(name, table, None, live.today.as_deref())?);
            continue;
        };
        sql.extend(partition_changes(
            name,
            table,
            Some(current),
            live.today.as_deref(),
        )?);
        for column in &table.columns {
            let quoted = ident(&column.name);
            let Some(old) = current.columns.iter().find(|c| c.name == column.name) else {
                sql.extend(default_before(column));
                sql.push(format!(
                    "ALTER TABLE {on} ADD COLUMN {}",
                    column_sql(column)
                ));
                sql.extend(default_after(&on, column));
                continue;
            };
            // A column becomes or stops being generated only by being made again.
            if old.generated != column.generated {
                plan.destructive
                    .push(format!("remake column {}.{}", name.1, column.name));
                sql.push(format!("ALTER TABLE {on} DROP COLUMN {quoted}"));
                sql.push(format!(
                    "ALTER TABLE {on} ADD COLUMN {}",
                    column_sql(column)
                ));
                sql.extend(default_after(&on, column));
                continue;
            }
            if old.ty != column.ty {
                // ponytail: every type change needs consent, even a widening one; tell
                // widening casts apart when that gets in the way.
                plan.destructive.push(format!(
                    "change {}.{} from {} to {}",
                    name.1, column.name, old.ty, column.ty
                ));
                sql.push(format!(
                    "ALTER TABLE {on} ALTER COLUMN {quoted} TYPE {} USING {quoted}::{}",
                    column.ty, column.ty
                ));
            }
            if old.nullable != column.nullable {
                let action = if column.nullable { "DROP" } else { "SET" };
                sql.push(format!(
                    "ALTER TABLE {on} ALTER COLUMN {quoted} {action} NOT NULL"
                ));
            }
            let normal = |d: &Option<String>| d.as_deref().map(normal_default);
            if normal(&old.default) != normal(&column.default) {
                sql.extend(default_before(column));
                sql.push(match &column.default {
                    Some(expr) if column.generated => {
                        format!("ALTER TABLE {on} ALTER COLUMN {quoted} SET EXPRESSION AS ({expr})")
                    }
                    Some(default) => {
                        format!("ALTER TABLE {on} ALTER COLUMN {quoted} SET DEFAULT {default}")
                    }
                    None => format!("ALTER TABLE {on} ALTER COLUMN {quoted} DROP DEFAULT"),
                });
                sql.extend(default_after(&on, column));
                if old.noted && !column.noted {
                    sql.push(format!("COMMENT ON COLUMN {on}.{quoted} IS NULL"));
                }
            }
        }
        for old in &current.columns {
            if !table.columns.iter().any(|c| c.name == old.name) {
                plan.destructive
                    .push(format!("drop column {}.{}", name.1, old.name));
                sql.push(format!("ALTER TABLE {on} DROP COLUMN {}", ident(&old.name)));
            }
        }
        if current.unlogged != table.unlogged {
            let to = if table.unlogged { "UNLOGGED" } else { "LOGGED" };
            sql.push(format!("ALTER TABLE {on} SET {to}"));
        }
        if current.primary_key != table.primary_key {
            if let Some(pk) = &current.pk_name {
                sql.push(format!("ALTER TABLE {on} DROP CONSTRAINT {}", ident(pk)));
            }
            if !table.primary_key.is_empty() {
                sql.push(format!(
                    "ALTER TABLE {on} ADD PRIMARY KEY {}",
                    idents(&table.primary_key)
                ));
            }
        }
    }

    for name in live
        .tables
        .keys()
        .filter(|n| !desired.tables.contains_key(*n))
    {
        if prune {
            plan.destructive
                .push(format!("drop table {}", qualified(name)));
            sql.push(format!("DROP TABLE {} CASCADE", qualified(name)));
        } else {
            plan.notes.push(format!(
                "table {} is not in the schema file; --prune drops it",
                qualified(name)
            ));
        }
    }

    // A body change alone replaces the function in place and leaves its triggers alone.
    let later = desired.functions.iter().filter(|(_, f)| !f.early);
    sql.extend(later.flat_map(|(name, function)| make_function(&live, name, function)));

    let empty = Table::default();
    for (name, table) in &desired.tables {
        let on = qualified(name);
        let current = live.tables.get(name).unwrap_or(&empty);
        for (index_name, index) in &table.indexes {
            if current.indexes.contains_key(index_name) {
                continue;
            }
            let unique = if index.unique { "UNIQUE " } else { "" };
            sql.push(format!(
                "CREATE {unique}INDEX {} ON {on} {}",
                ident(index_name),
                index.def
            ));
            if index.is_expression() {
                sql.push(format!(
                    "COMMENT ON INDEX {}.{} IS {}",
                    ident(&name.0),
                    ident(index_name),
                    literal(&index.def)
                ));
            }
        }
        for check in &table.checks {
            if !current.checks.iter().any(|c| c.name == check.name) {
                sql.push(format!(
                    "ALTER TABLE {on} ADD CONSTRAINT {} CHECK ({})",
                    ident(&check.name),
                    check.expr
                ));
            }
        }
    }
    // Before keys, so Citus checks each key between sharded tables as it is added; reference
    // tables first, as distributed tables may point at them.
    let mut shards: Vec<(&Name, &Shard)> = Vec::new();
    for (name, table) in &desired.tables {
        let current = live.tables.get(name).and_then(|t| t.shard.as_ref());
        match (&table.shard, live.tables.contains_key(name)) {
            (Some(shard), false) => shards.push((name, shard)),
            (shard, true) if shard.as_ref() != current => {
                return Err(format!(
                    "changing how {} is sharded moves its rows between nodes; do it with Citus (create_distributed_table, undistribute_table or alter_distributed_table), then push",
                    qualified(name)
                ));
            }
            _ => {}
        }
    }
    shards.sort_by_key(|(_, shard)| matches!(shard, Shard::Key(_)));
    for (name, shard) in shards {
        let on = literal(&qualified(name));
        sql.push(match shard {
            Shard::Reference => format!("SELECT create_reference_table({on})"),
            Shard::Key(column) => {
                format!("SELECT create_distributed_table({on}, {})", literal(column))
            }
        });
    }
    // Last, so every parent table and the unique index a key points at exist.
    for (name, table) in &desired.tables {
        let current = live.tables.get(name).unwrap_or(&empty);
        for key in table
            .foreign_keys
            .iter()
            .filter(|k| !current.foreign_keys.contains(k))
        {
            let action = match key.on_delete {
                'c' => "CASCADE",
                'n' => "SET NULL",
                _ => "RESTRICT",
            };
            sql.push(format!(
                "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY {} REFERENCES {} {} ON DELETE {action}",
                qualified(name),
                ident(&key.name),
                idents(&key.columns),
                qualified(&key.parent),
                idents(&key.parent_columns),
            ));
        }
    }
    // Triggers last: their table, columns and function all exist by now.
    for (name, table) in &desired.tables {
        let current = live.tables.get(name).unwrap_or(&empty);
        for (trigger, (definition, create)) in &table.triggers {
            if !current.triggers.contains_key(trigger) {
                sql.push(create.clone());
                sql.push(format!(
                    "COMMENT ON TRIGGER {} ON {} IS {}",
                    ident(trigger),
                    qualified(name),
                    literal(&format!("udb:{definition}"))
                ));
            }
        }
    }

    for name in live
        .enums
        .keys()
        .filter(|n| !desired.enums.contains_key(*n))
    {
        if prune {
            sql.push(format!("DROP TYPE {}", public(name)));
        } else {
            plan.notes.push(format!(
                "enum {name} is not in the schema file; --prune drops it"
            ));
        }
    }
    let rebuild = !plan.statements.is_empty();
    let (before, after) = crate::access::plan(desired, &live, rebuild, &mut plan.notes)?;
    plan.statements.splice(0..0, before);
    plan.statements.extend(after);
    sequential(&mut plan, desired, &live);
    Ok(plan)
}

/// Citus runs DDL on a distributed table in parallel over the nodes, and then refuses further
/// changes in the same transaction; one connection at a time lets a whole plan run as one
/// transaction.
fn sequential(plan: &mut Plan, desired: &State, live: &State) {
    let mut tables = desired.tables.values().chain(live.tables.values());
    if !plan.statements.is_empty() && tables.any(|t| t.shard.is_some()) {
        plan.statements.insert(
            0,
            "SET LOCAL citus.multi_shard_modify_mode TO 'sequential'".into(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired;

    fn state(source: &str) -> State {
        desired(&udb_schema::parse(source).unwrap()).unwrap()
    }

    #[test]
    fn a_state_planned_against_itself_is_empty_and_renames_do_not_drop() {
        let old = state(
            "model User {\n  id Int @id\n  name Text\n  @@map(\"users\")\n  @@index([name], name: \"users_name\")\n}",
        );
        assert!(plan(&old, &old, true).unwrap().statements.is_empty());

        let new = state(
            "model Person {\n  id Int @id\n  fullName Text @map(\"full_name\") @was(\"name\")\n  @@map(\"people\")\n  @@was(\"users\")\n  @@index([fullName], name: \"users_name\")\n}",
        );
        let renamed = plan(&new, &old, true).unwrap();
        assert_eq!(
            renamed.statements,
            [
                "ALTER TABLE \"public\".\"users\" RENAME TO \"people\"",
                "ALTER TABLE \"public\".\"people\" RENAME COLUMN \"name\" TO \"full_name\"",
            ]
        );
        assert!(renamed.destructive.is_empty());
    }

    #[test]
    fn dropping_data_is_reported_and_enum_values_only_grow() {
        let old = state("enum Kind { a c }\nmodel T {\n  id Int @id\n  kind Kind\n  extra Text\n}");
        let new = state("enum Kind { a b c }\nmodel T {\n  id Int @id\n  kind Kind\n}");
        let grown = plan(&new, &old, false).unwrap();
        assert_eq!(
            grown.statements[0],
            "ALTER TYPE \"public\".\"Kind\" ADD VALUE 'b' BEFORE 'c'"
        );
        assert_eq!(grown.destructive, ["drop column T.extra"]);
        assert!(
            plan(&old, &new, false)
                .unwrap_err()
                .contains("removing or reordering")
        );
    }
}
