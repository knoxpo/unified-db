use super::*;

fn find_table<'a>(catalog: &'a mut AdminCatalog, name: &str) -> Result<&'a mut Table> {
    catalog
        .tables
        .iter_mut()
        .find(|t| t.name == name)
        .ok_or(Error::NotFound)
}
fn expression_columns(expr: &Expr, columns: &BTreeSet<String>) -> Result<()> {
    match expr {
        Expr::Column(name) if !columns.contains(name) => {
            return Err(Error::Validation(format!(
                "unknown constraint column {name}"
            )));
        }
        Expr::Binary { left, right, .. } => {
            expression_columns(left, columns)?;
            expression_columns(right, columns)?;
        }
        Expr::Not(v) | Expr::IsNull(v) => expression_columns(v, columns)?,
        Expr::Call { args, .. } => {
            for arg in args {
                expression_columns(arg, columns)?;
            }
        }
        _ => {}
    }
    Ok(())
}
impl Transaction {
    pub fn preview_migration(&mut self, migration: &SchemaMigration) -> Result<MigrationPreview> {
        self.statement(|tx| {
            let point = tx.capture(0);
            let result = tx.migrate_inner(migration);
            tx.restore(point);
            result
        })
    }
    pub fn apply_migration(&mut self, migration: &SchemaMigration) -> Result<MigrationPreview> {
        self.statement(|tx| tx.migrate_inner(migration))
    }
    fn migrate_inner(&mut self, migration: &SchemaMigration) -> Result<MigrationPreview> {
        self.require_management()?;
        if migration.catalog_epoch != self.working.catalog_epoch
            || migration.security_epoch != self.working.security_epoch
        {
            return Err(Error::Conflict);
        }
        if migration.changes.is_empty() || migration.changes.len() > 1000 {
            return Err(Error::ResourceLimit("migration changes 1..1000".into()));
        }
        self.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
        let mut catalog = self.admin_catalog()?;
        let original = catalog.clone();
        // Schema rewrites already inspect every row and keep an isolated bulk staging map.
        let mut rows: BTreeMap<_, _> = self
            .working
            .records
            .iter()
            .map(|(key, row)| (key.clone(), row.clone()))
            .collect();
        let mut affected = BTreeSet::new();
        let mut warnings = Vec::new();
        let mut aliases: BTreeMap<String, String> = BTreeMap::new();
        let dependency_work = dependencies::inspection_work(&catalog)?;
        let resolve = |name: &str, aliases: &BTreeMap<String, String>| -> String {
            let mut name = name.to_string();
            for _ in 0..1000 {
                if let Some(next) = aliases.get(&name) {
                    name = next.clone();
                } else {
                    break;
                }
            }
            name
        };
        for change in &migration.changes {
            self.charge(dependency_work)?;
            match change {
                SchemaChange::RenameNamespace { name, new_name } => {
                    if name == "public" {
                        return Err(Error::Unsupported(
                            "public namespace is host-protected".into(),
                        ));
                    }
                    if !catalog.namespaces.contains(name) {
                        return Err(Error::NotFound);
                    }
                    if !valid_name(new_name) || catalog.namespaces.contains(new_name) {
                        return Err(Error::Constraint);
                    }
                    catalog.namespaces.insert(new_name.clone());
                    let owned = catalog
                        .tables
                        .iter()
                        .filter(|table| &table.namespace == name)
                        .map(|table| table.name.clone())
                        .collect::<Vec<_>>();
                    for old in owned {
                        self.charge(dependency_work)?;
                        let local = old.rsplit('.').next().ok_or(Error::Corruption)?;
                        let target = namespaces::canonical(new_name, local)?;
                        affected.extend(dependencies::rename_table(&mut catalog, &old, &target)?);
                        find_table(&mut catalog, &target)?.namespace = new_name.clone();
                        for row in rows.values_mut().filter(|r| r.table == old) {
                            Arc::make_mut(row).table = target.clone();
                        }
                        aliases.insert(old.clone(), target.clone());
                        affected.insert(format!("table:{old}"));
                        affected.insert(format!("table:{target}"));
                    }
                    catalog.namespaces.remove(name);
                    affected.insert(format!("namespace:{name}"));
                    affected.insert(format!("namespace:{new_name}"));
                }
                SchemaChange::DropNamespace { name } => {
                    if name == "public" {
                        return Err(Error::Unsupported(
                            "public namespace is host-protected".into(),
                        ));
                    }
                    if !catalog.namespaces.contains(name) {
                        return Err(Error::NotFound);
                    }
                    let owned = catalog
                        .tables
                        .iter()
                        .filter(|table| &table.namespace == name)
                        .map(|table| table.name.clone())
                        .collect::<Vec<_>>();
                    if !owned.is_empty() && !migration.cascade {
                        return Err(Error::Validation(
                            "namespace is not empty; review explicit CASCADE".into(),
                        ));
                    }
                    for name in owned {
                        self.charge(dependency_work)?;
                        let deps = dependencies::dependencies(&catalog, &name, None)?;
                        self.charge(deps.len() as u64)?;
                        let (labels, notes) =
                            dependencies::cascade_drop(&mut catalog, &name, None)?;
                        affected.extend(labels);
                        warnings.extend(notes);
                        catalog.tables.retain(|t| t.name != name);
                        rows.retain(|_, r| r.table != name);
                        catalog.triggers.retain(|t| t.table != name);
                        for grant in &mut catalog.grants {
                            if grant.resource == name {
                                grant.policy = AccessPolicy::default();
                            }
                        }
                        for role in &mut catalog.roles {
                            role.grants.remove(&name);
                        }
                        affected.insert(format!("table:{name}"));
                    }
                    catalog.namespaces.remove(name);
                    affected.insert(format!("namespace:{name}"));
                }
                SchemaChange::RenameTable { table, new_name } => {
                    let name = resolve(table, &aliases);
                    let namespace = find_table(&mut catalog, &name)?.namespace.clone();
                    let new_name = namespaces::canonical(
                        &namespace,
                        new_name
                            .strip_prefix(&format!("{namespace}."))
                            .unwrap_or(new_name),
                    )?;
                    if catalog.tables.iter().any(|t| t.name == new_name) {
                        return Err(Error::Constraint);
                    }
                    affected.extend(dependencies::rename_table(&mut catalog, &name, &new_name)?);
                    for row in rows.values_mut().filter(|r| r.table == name) {
                        Arc::make_mut(row).table = new_name.clone();
                    }
                    aliases.insert(name.clone(), new_name.clone());
                    affected.insert(format!("table:{name}"));
                    affected.insert(format!("table:{new_name}"));
                }
                SchemaChange::RenameColumn {
                    table,
                    column,
                    new_name,
                } => {
                    let name = resolve(table, &aliases);
                    if !valid_name(new_name) || new_name == "__edge_id" {
                        return Err(Error::Validation("column name".into()));
                    }
                    affected.extend(dependencies::rename_column(
                        &mut catalog,
                        &name,
                        column,
                        new_name,
                    )?);
                    for row in rows.values_mut().filter(|r| r.table == name) {
                        let row = Arc::make_mut(row);
                        let value = row.row.remove(column).ok_or(Error::Corruption)?;
                        row.row.insert(new_name.clone(), value);
                    }
                    affected.insert(format!("table:{name}"));
                }
                SchemaChange::AddColumn {
                    table,
                    column,
                    default,
                } => {
                    let name = resolve(table, &aliases);
                    let routines = dependencies::row_map_dependencies(&catalog, &name)?;
                    if !routines.is_empty() {
                        if !migration.cascade {
                            return Err(Error::Validation(format!(
                                "added columns require explicit replacement of full-row routines, or CASCADE removal: {}",
                                routines.join(", ")
                            )));
                        }
                        self.charge(routines.len() as u64)?;
                        affected.extend(dependencies::cascade_routines(&mut catalog, &routines)?);
                    }
                    let t = find_table(&mut catalog, &name)?;
                    if !valid_name(&column.name)
                        || column.name == "__edge_id"
                        || t.columns.iter().any(|c| c.name == column.name)
                    {
                        return Err(Error::Validation("new column name".into()));
                    }
                    validate_type_definition(&column.data_type, 0)?;
                    let mut value = default.clone().unwrap_or(Value::Null);
                    // The backfill is an assignment like any other: it rounds.
                    if let DataType::Domain {
                        round: Some(digits),
                        ..
                    } = &column.data_type
                    {
                        value = crate::model::round_time(&value, *digits)?;
                    }
                    if value == Value::Null && !column.nullable {
                        return Err(Error::Validation(
                            "non-nullable added column requires a typed backfill value".into(),
                        ));
                    }
                    if value != Value::Null {
                        validate_value(&column.data_type, &value)?;
                    }
                    t.columns.push(column.clone());
                    for row in rows.values_mut().filter(|r| r.table == name) {
                        Arc::make_mut(row)
                            .row
                            .insert(column.name.clone(), value.clone());
                    }
                    warnings.push(format!(
                        "{}: backfill is explicit; future inserts must provide non-nullable fields",
                        column.name
                    ));
                    affected.insert(format!("table:{name}"));
                }
                SchemaChange::AlterColumn {
                    table,
                    column,
                    data_type,
                    nullable,
                    conversion,
                } => {
                    let name = resolve(table, &aliases);
                    let old_type = find_table(&mut catalog, &name)?
                        .columns
                        .iter()
                        .find(|c| c.name == *column)
                        .ok_or(Error::NotFound)?
                        .data_type
                        .clone();
                    let changing = data_type.as_ref().is_some_and(|t| t != &old_type);
                    if changing {
                        let routines: Vec<_> =
                            dependencies::dependencies(&catalog, &name, Some(column))?
                                .into_iter()
                                .filter(|label| label.starts_with("routine:"))
                                .collect();
                        if !routines.is_empty() {
                            if !migration.cascade {
                                return Err(Error::Validation(format!(
                                    "type changes require explicit dependent routine replacement, or CASCADE removal: {}",
                                    routines.join(", ")
                                )));
                            }
                            self.charge(routines.len() as u64)?;
                            affected
                                .extend(dependencies::cascade_routines(&mut catalog, &routines)?);
                        }
                    }
                    let table = find_table(&mut catalog, &name)?;
                    let c = table
                        .columns
                        .iter_mut()
                        .find(|c| c.name == *column)
                        .ok_or(Error::NotFound)?;
                    // A change of fractional-second precision alone needs no conversion:
                    // assignment to the new type rounds, as it does for every later write.
                    fn clock(t: &DataType) -> &DataType {
                        match t {
                            DataType::Domain {
                                base,
                                round: Some(_),
                                ..
                            } => base,
                            other => other,
                        }
                    }
                    let precision_only = data_type.as_ref().is_some_and(|new| {
                        clock(new) == clock(&old_type)
                            && matches!(clock(new), DataType::Time | DataType::Timestamp)
                    });
                    if changing && conversion.is_none() && !precision_only {
                        return Err(Error::Validation(
                            "type changes require an explicit conversion expression over value"
                                .into(),
                        ));
                    }
                    if let Some(t) = data_type {
                        validate_type_definition(t, 0)?;
                        c.data_type = t.clone();
                    }
                    if let Some(n) = nullable {
                        c.nullable = *n;
                    }
                    if let Some(expr) = conversion {
                        expression_columns(expr, &BTreeSet::from(["value".into()]))?;
                        fn pure(expr: &Expr) -> bool {
                            match expr {
                                Expr::Call { name, args } => {
                                    [
                                        "COALESCE",
                                        "JSON_PARSE",
                                        "JSON_EXTRACT",
                                        "JSON_VALUE",
                                        "JSON_QUERY",
                                        "JSON_EXISTS",
                                    ]
                                    .contains(&name.as_str())
                                        && args.iter().all(pure)
                                }
                                Expr::Binary { left, right, .. } => pure(left) && pure(right),
                                Expr::Not(v) | Expr::IsNull(v) => pure(v),
                                _ => true,
                            }
                        }
                        if !pure(expr) {
                            return Err(Error::Unsupported("migration conversions cannot call routines, search, or graph operations".into()));
                        }
                        for row in rows.values_mut().filter(|r| r.table == name) {
                            self.charge(1)?;
                            let row = Arc::make_mut(row);
                            let value = row.row.get(column).cloned().ok_or(Error::Corruption)?;
                            let value = self
                                .evaluate(
                                    expr,
                                    &LabeledRow::input(BTreeMap::from([("value".into(), value)])),
                                    &[],
                                )?
                                .value()
                                .clone();
                            row.row.insert(column.clone(), value);
                        }
                    }
                    if changing
                        && let Some(DataType::Domain {
                            round: Some(digits),
                            ..
                        }) = data_type
                    {
                        // Keys and indexes are rebuilt from these values below, so two
                        // rows rounding onto one key fail the whole migration.
                        for row in rows.values_mut().filter(|r| r.table == name) {
                            self.charge(1)?;
                            let row = Arc::make_mut(row);
                            let value = row.row.get(column).ok_or(Error::Corruption)?;
                            let value = crate::model::round_time(value, *digits)?;
                            row.row.insert(column.clone(), value);
                        }
                    }
                    affected.insert(format!("table:{name}"));
                }
                SchemaChange::Constraints {
                    table,
                    primary_key,
                    unique,
                    foreign_keys,
                    checks,
                } => {
                    let name = resolve(table, &aliases);
                    let t = find_table(&mut catalog, &name)?;
                    let key_changed = t.primary_key != *primary_key;
                    let unique_changed = t.unique != *unique;
                    t.primary_key = primary_key.clone();
                    t.unique = unique.clone();
                    t.foreign_keys = foreign_keys.clone();
                    t.checks = checks.clone();
                    if key_changed || unique_changed {
                        let (labels, notes) = dependencies::changed_primary_key(
                            &mut catalog,
                            &name,
                            key_changed,
                            migration.cascade,
                        )?;
                        self.charge(labels.len() as u64)?;
                        affected.extend(labels);
                        warnings.extend(notes);
                    }
                    affected.insert(format!("table:{name}"));
                }
                SchemaChange::Edge { table, edge } => {
                    let name = resolve(table, &aliases);
                    find_table(&mut catalog, &name)?.edge = edge.clone();
                    affected.insert(format!("table:{name}"));
                }
                SchemaChange::DropColumn { table, column } => {
                    let name = resolve(table, &aliases);
                    let deps = dependencies::dependencies(&catalog, &name, Some(column))?;
                    if !migration.cascade && !deps.is_empty() {
                        return Err(Error::Validation(format!(
                            "column has dependencies: {}",
                            deps.join(", ")
                        )));
                    }
                    if migration.cascade {
                        self.charge(deps.len() as u64)?;
                        let (labels, notes) =
                            dependencies::cascade_drop(&mut catalog, &name, Some(column))?;
                        affected.extend(labels);
                        warnings.extend(notes);
                    }
                    let t = find_table(&mut catalog, &name)?;
                    if t.primary_key.contains(column) {
                        return Err(Error::Validation(
                            "replace the primary key before dropping its column".into(),
                        ));
                    }
                    let before = t.columns.len();
                    t.columns.retain(|c| &c.name != column);
                    if before == t.columns.len() {
                        return Err(Error::NotFound);
                    }
                    for row in rows.values_mut().filter(|r| r.table == name) {
                        Arc::make_mut(row).row.remove(column);
                    }
                    affected.insert(format!("table:{name}"));
                }
                SchemaChange::DropTable { table } => {
                    let name = resolve(table, &aliases);
                    find_table(&mut catalog, &name)?;
                    let deps = dependencies::dependencies(&catalog, &name, None)?;
                    if !migration.cascade && !deps.is_empty() {
                        return Err(Error::Validation(format!(
                            "collection has dependencies: {}",
                            deps.join(", ")
                        )));
                    }
                    if migration.cascade {
                        self.charge(deps.len() as u64)?;
                        let (labels, notes) =
                            dependencies::cascade_drop(&mut catalog, &name, None)?;
                        affected.extend(labels);
                        warnings.extend(notes);
                    }
                    catalog.tables.retain(|t| t.name != name);
                    rows.retain(|_, r| r.table != name);
                    catalog.triggers.retain(|t| t.table != name);
                    for grant in &mut catalog.grants {
                        if grant.resource == name {
                            grant.policy = AccessPolicy::default();
                        }
                    }
                    for role in &mut catalog.roles {
                        role.grants.remove(&name);
                    }
                    affected.insert(format!("table:{name}"));
                }
            }
        }
        // Validate the complete new catalog, including references across every tenant's rows.
        for table in &catalog.tables {
            self.charge(1)?;
            if !namespaces::valid_collection_name(&table.name)
                || !catalog.namespaces.contains(&table.namespace)
                || namespaces::canonical(
                    &table.namespace,
                    table.name.rsplit('.').next().unwrap_or_default(),
                )? != table.name
                || table.primary_key.is_empty()
            {
                return Err(Error::Validation(
                    "collection name and primary key required".into(),
                ));
            }
            let fields: BTreeSet<_> = table.columns.iter().map(|c| c.name.clone()).collect();
            if fields.len() != table.columns.len()
                || table.primary_key.iter().any(|c| !fields.contains(c))
                || table.unique.iter().flatten().any(|c| !fields.contains(c))
            {
                return Err(Error::Constraint);
            }
            for c in &table.columns {
                if !valid_name(&c.name) || c.name == "__edge_id" {
                    return Err(Error::Validation("column name".into()));
                }
                validate_type_definition(&c.data_type, 0)?;
            }
            for check in &table.checks {
                expression_columns(check, &fields)?;
            }
            for fk in &table.foreign_keys {
                let parent = catalog
                    .tables
                    .iter()
                    .find(|t| t.name == fk.parent_table)
                    .ok_or(Error::Constraint)?;
                if parent.storage != table.storage
                    || fk.columns.is_empty()
                    || fk.columns.len() != fk.parent_columns.len()
                    || fk.parent_columns != parent.primary_key
                        && !parent.unique.contains(&fk.parent_columns)
                {
                    return Err(Error::Constraint);
                }
                for (a, b) in fk.columns.iter().zip(&fk.parent_columns) {
                    let a = table
                        .columns
                        .iter()
                        .find(|c| &c.name == a)
                        .ok_or(Error::Constraint)?;
                    let b = parent
                        .columns
                        .iter()
                        .find(|c| &c.name == b)
                        .ok_or(Error::Constraint)?;
                    if a.data_type != b.data_type {
                        return Err(Error::Validation(format!(
                            "foreign-key type dependency {}.{} -> {}.{} requires explicit matching AlterColumn changes and conversion expressions",
                            table.name, a.name, parent.name, b.name
                        )));
                    }
                }
            }
            if let Some(edge) = &table.edge {
                for (name, columns) in [
                    (&edge.from_table, &edge.from_columns),
                    (&edge.to_table, &edge.to_columns),
                ] {
                    let parent = catalog
                        .tables
                        .iter()
                        .find(|t| &t.name == name)
                        .ok_or(Error::Constraint)?;
                    if parent.storage != table.storage || columns.len() != parent.primary_key.len()
                    {
                        return Err(Error::Constraint);
                    }
                    for (a, b) in columns.iter().zip(&parent.primary_key) {
                        let a = table
                            .columns
                            .iter()
                            .find(|c| &c.name == a)
                            .ok_or(Error::Constraint)?;
                        let b = parent
                            .columns
                            .iter()
                            .find(|c| &c.name == b)
                            .ok_or(Error::Constraint)?;
                        if a.data_type != b.data_type || a.nullable {
                            return Err(Error::Validation(format!(
                                "graph endpoint dependency {}.{} -> {}.{} requires explicit matching AlterColumn changes and nonnullable endpoint columns",
                                table.name, a.name, parent.name, b.name
                            )));
                        }
                    }
                }
            }
            validate_referential_actions(table)?;
            let mut validated = table.clone();
            validate_initial_indexes(&mut validated)?;
        }
        let mut rebuilt = BTreeMap::new();
        let mut bytes = 0usize;
        for (old_key, original_row) in &rows {
            self.charge(1)?;
            let table = catalog
                .tables
                .iter()
                .find(|t| t.name == original_row.table)
                .ok_or(Error::Corruption)?;
            let mut row = (**original_row).clone();
            table.validate(&row.row)?;
            // Replaced checks must hold for the rows already stored, as they would on write.
            if original
                .tables
                .iter()
                .find(|t| t.id == table.id)
                .is_none_or(|old| old.checks != table.checks)
            {
                let labeled = LabeledRow::input((*row.row).clone());
                for check in &table.checks {
                    let outcome = self.evaluate(check, &labeled, &[])?;
                    if outcome.value() != &Value::Null && !outcome.value().as_bool()? {
                        return Err(Error::Constraint);
                    }
                }
            }
            row.key = table.key(&row.row)?;
            row.derived = derive(table, &row.row)?;
            let key = record_key(table, &row.tenant, &row.key)?;
            if rebuilt.insert(key, Arc::new(row.clone())).is_some() {
                return Err(Error::Constraint);
            }
            if original.tables.iter().find(|t| t.id == table.id) != Some(table)
                || self
                    .working
                    .records
                    .get(old_key)
                    .is_none_or(|r| r.row != row.row)
            {
                bytes = bytes.saturating_add(encode(&row)?.len());
            }
        }
        if bytes > self.limits().transaction_bytes {
            return Err(Error::ResourceLimit("migration transaction bytes".into()));
        }
        for table in &mut catalog.tables {
            if original.tables.iter().find(|t| t.id == table.id) != Some(table) {
                table.version = table
                    .version
                    .checked_add(1)
                    .ok_or(Error::StorageUnavailable)?;
            }
        }
        for name in self.working.tables.keys() {
            self.read_tables.insert(name.clone());
            self.write_tables.insert(name.clone());
        }
        for table in &catalog.tables {
            self.read_tables.insert(table.name.clone());
            self.write_tables.insert(table.name.clone());
        }
        let original_records = self.working.records.clone();
        for (key, row) in original_records.iter() {
            if rebuilt.get(&key).is_none_or(|new| {
                new.table != row.table
                    || new.row != row.row
                    || new.key != row.key
                    || new.derived != row.derived
            }) {
                self.writes.insert(key.clone());
            }
        }
        for (key, row) in &rebuilt {
            if original_records.get(key).is_none_or(|old| {
                old.table != row.table
                    || old.row != row.row
                    || old.key != row.key
                    || old.derived != row.derived
            }) {
                self.writes.insert(key.clone());
            }
        }
        self.working.namespaces = catalog.namespaces.into();
        self.working.records = rebuilt.into_iter().collect();
        self.working.tables = catalog
            .tables
            .into_iter()
            .map(|t| (t.name.clone(), t))
            .collect();
        self.working.grants.clear();
        for grant in catalog.grants {
            self.working
                .grants
                .entry(scope(&grant.principal, &grant.tenant))
                .or_default()
                .insert(grant.resource, grant.policy);
        }
        self.working.roles = catalog
            .roles
            .into_iter()
            .map(|r| (scope(&r.name, &r.tenant), r))
            .collect();
        for routine in &catalog.routines {
            if original.routines.iter().find(|r| r.name == routine.name) != Some(routine) {
                if catalog.routine_sources.contains_key(&routine.name) {
                    catalog.routine_source_stale.insert(routine.name.clone());
                }
                warnings.push(format!("routine:{}: compiled definition updated; preserved authored source requires review before recompilation",routine.name));
            }
        }
        self.working.routines = catalog
            .routines
            .into_iter()
            .map(|r| (r.name.clone(), r))
            .collect();
        self.working.routine_sources = catalog.routine_sources.into();
        self.working.routine_source_stale = catalog.routine_source_stale.into();
        self.working.triggers = catalog.triggers.into();
        self.working.access = build_access(&self.working);
        self.working.text_stats = build_text_stats(&self.working);
        self.working.totals = build_totals(&self.working);
        self.rederive_related()?;
        self.validate_all_constraints()?;
        self.metadata = true;
        self.security = true;
        self.routine_metadata = true;
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(MigrationPreview {
            catalog_epoch: migration.catalog_epoch,
            security_epoch: migration.security_epoch,
            affected: affected.into_iter().collect(),
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn column(name: &str) -> Column {
        Column {
            name: name.into(),
            data_type: DataType::Int,
            nullable: false,
        }
    }
    fn collection(name: &str, storage: StoragePolicy) -> Table {
        Table::new(
            name,
            vec![column("id"), column("value")],
            vec!["id".into()],
            storage,
        )
    }
    fn request(tx: &Transaction, changes: Vec<SchemaChange>, cascade: bool) -> SchemaMigration {
        let catalog = tx.admin_catalog().unwrap();
        SchemaMigration {
            catalog_epoch: catalog.catalog_epoch,
            security_epoch: catalog.security_epoch,
            changes,
            cascade,
        }
    }
    fn fixture(storage: StoragePolicy) -> (tempfile::TempDir, Database, Session) {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::open(directory.path(), [71; 32]).unwrap();
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        tx.create_table(collection("parent", storage)).unwrap();
        let mut child = collection("child", storage);
        child.foreign_keys.push(ForeignKey {
            on_delete: Default::default(),
            columns: vec!["id".into()],
            parent_table: "parent".into(),
            parent_columns: vec!["id".into()],
        });
        tx.create_table(child).unwrap();
        let mut edge = Table::new(
            "edges",
            vec![column("id"), column("from_id"), column("to_id")],
            vec!["id".into()],
            storage,
        );
        edge.edge = Some(EdgeType {
            on_delete: Default::default(),
            from_table: "parent".into(),
            to_table: "parent".into(),
            from_columns: vec!["from_id".into()],
            to_columns: vec!["to_id".into()],
        });
        tx.create_table(edge).unwrap();
        tx.commit("schema").unwrap();
        let mut tx = db.begin(&session).unwrap();
        for name in ["parent", "child"] {
            tx.insert(
                name,
                Row::from([
                    ("id".into(), Value::Int(1)),
                    ("value".into(), Value::Int(9)),
                ]),
            )
            .unwrap();
        }
        tx.insert(
            "edges",
            Row::from([
                ("id".into(), Value::Int(1)),
                ("from_id".into(), Value::Int(1)),
                ("to_id".into(), Value::Int(1)),
            ]),
        )
        .unwrap();
        tx.commit("rows").unwrap();
        (directory, db, session)
    }
    #[test]
    fn cascade_preview_preserves_state_and_memory_rows_stay_volatile_after_metadata_commit() {
        let (directory, db, session) = fixture(StoragePolicy::MemoryOnly);
        let mut tx = db.begin(&session).unwrap();
        let restricted = request(
            &tx,
            vec![SchemaChange::DropTable {
                table: "parent".into(),
            }],
            false,
        );
        assert!(matches!(
            tx.preview_migration(&restricted),
            Err(Error::Validation(_))
        ));
        tx.rollback().unwrap();
        let mut tx = db.begin(&session).unwrap();
        let migration = request(&tx, restricted.changes, true);
        let preview = tx.preview_migration(&migration).unwrap();
        assert!(tx.table("parent").is_ok());
        assert!(tx.table("edges").unwrap().edge.is_some());
        assert_eq!(tx.scan("child").unwrap().rows.len(), 1);
        assert!(preview.affected.contains(&"table:child".into()));
        assert!(preview.affected.contains(&"table:edges".into()));
        assert!(!preview.warnings.is_empty());
        let applied = tx.apply_migration(&migration).unwrap();
        assert_eq!(applied.affected, preview.affected);
        assert!(tx.table("parent").is_err());
        assert!(tx.table("edges").unwrap().edge.is_none());
        assert!(tx.table("child").unwrap().foreign_keys.is_empty());
        assert_eq!(tx.scan("child").unwrap().rows.len(), 1);
        assert_eq!(tx.scan("edges").unwrap().rows.len(), 1);
        tx.commit("cascade").unwrap();
        db.checkpoint(&session).unwrap();
        drop(db);
        let reopened = Database::open(directory.path(), [71; 32]).unwrap();
        let mut tx = reopened.begin(&reopened.admin_session("tenant")).unwrap();
        assert!(tx.table("parent").is_err());
        assert!(tx.table("edges").unwrap().edge.is_none());
        assert!(tx.scan("child").unwrap().rows.is_empty());
        assert!(tx.scan("edges").unwrap().rows.is_empty());
    }
    #[test]
    fn endpoint_and_foreign_key_types_need_explicit_matching_conversions() {
        let (_directory, db, session) = fixture(StoragePolicy::Durable);
        let target = DataType::Domain {
            name: "identifier".into(),
            base: Box::new(DataType::Int),
            check: None,
            round: None,
        };
        let alter = |table: &str, column: &str| SchemaChange::AlterColumn {
            table: table.into(),
            column: column.into(),
            data_type: Some(target.clone()),
            nullable: None,
            conversion: Some(Expr::Column("value".into())),
        };
        let mut tx = db.begin(&session).unwrap();
        let migration = request(&tx, vec![alter("parent", "id")], false);
        let error = tx.preview_migration(&migration).unwrap_err();
        assert!(
            matches!(error,Error::Validation(message) if message.contains("explicit matching AlterColumn"))
        );
        tx.rollback().unwrap();
        let mut tx = db.begin(&session).unwrap();
        let migration = request(
            &tx,
            vec![
                alter("parent", "id"),
                alter("child", "id"),
                alter("edges", "from_id"),
                alter("edges", "to_id"),
            ],
            false,
        );
        tx.apply_migration(&migration).unwrap();
        tx.commit("matched-types").unwrap();
        let mut tx = db.begin(&session).unwrap();
        assert_eq!(tx.table("child").unwrap().columns[0].data_type, target);
        assert_eq!(tx.scan("edges").unwrap().rows.len(), 1);
    }
    #[test]
    fn primary_key_changes_do_not_reinterpret_existing_edge_endpoints() {
        let (_directory, db, session) = fixture(StoragePolicy::Durable);
        let mut tx = db.begin(&session).unwrap();
        let changes = vec![SchemaChange::Constraints {
            table: "parent".into(),
            primary_key: vec!["value".into()],
            unique: vec![],
            foreign_keys: vec![],
            checks: vec![],
        }];
        let migration = request(&tx, changes.clone(), false);
        assert!(
            matches!(tx.preview_migration(&migration),Err(Error::Validation(message)) if message.contains("primary-key changes"))
        );
        tx.rollback().unwrap();
        let mut tx = db.begin(&session).unwrap();
        let migration = request(&tx, changes, true);
        let preview = tx.apply_migration(&migration).unwrap();
        assert!(preview.affected.contains(&"table:edges".into()));
        assert!(tx.table("edges").unwrap().edge.is_none());
        assert!(tx.table("child").unwrap().foreign_keys.is_empty());
        assert_eq!(tx.scan("edges").unwrap().rows.len(), 1);
        tx.commit("new-key").unwrap();
    }
    #[test]
    fn add_column_requires_full_row_routine_review_instead_of_guessing_future_values() {
        let (_directory, db, session) = fixture(StoragePolicy::Durable);
        let mut tx = db.begin(&session).unwrap();
        tx.register_routine(Routine {
            name: "writer".into(),
            params: vec![],
            param_types: vec![],
            return_type: None,
            read_only: false,
            body: vec![Instruction::Insert {
                table: "parent".into(),
                fields: BTreeMap::from([
                    ("id".into(), Expr::Literal(Value::Int(2))),
                    ("value".into(), Expr::Literal(Value::Int(5))),
                ]),
            }],
        })
        .unwrap();
        tx.commit("writer").unwrap();
        let mut tx = db.begin(&session).unwrap();
        let changes = vec![SchemaChange::AddColumn {
            table: "parent".into(),
            column: column("added"),
            default: Some(Value::Int(7)),
        }];
        let migration = request(&tx, changes.clone(), false);
        assert!(
            matches!(tx.preview_migration(&migration),Err(Error::Validation(message)) if message.contains("full-row routines"))
        );
        tx.rollback().unwrap();
        let mut tx = db.begin(&session).unwrap();
        let migration = request(&tx, changes, true);
        let preview = tx.apply_migration(&migration).unwrap();
        assert!(preview.affected.contains(&"routine:writer".into()));
        assert!(tx.admin_catalog().unwrap().routines.is_empty());
        assert_eq!(
            tx.get("parent", &vec![Value::Int(1)])
                .unwrap()
                .unwrap()
                .values()["added"],
            Value::Int(7)
        );
        tx.commit("added-column").unwrap();
    }
}
