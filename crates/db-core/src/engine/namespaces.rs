use super::*;

pub(super) fn canonical(namespace: &str, name: &str) -> Result<String> {
    if !valid_name(namespace) || !valid_name(name) {
        return Err(Error::Validation(
            "namespace or collection identifier".into(),
        ));
    }
    Ok(if namespace == "public" {
        name.into()
    } else {
        format!("{namespace}.{name}")
    })
}
pub(super) fn valid_collection_name(name: &str) -> bool {
    match name.split_once('.') {
        Some((namespace, local)) => {
            valid_name(namespace) && valid_name(local) && namespace != "public"
        }
        None => valid_name(name),
    }
}
impl Transaction {
    fn namespace_change_migration(
        &self,
        name: &str,
        action: &HierarchyAction,
        cascade: bool,
    ) -> SchemaMigration {
        SchemaMigration {
            catalog_epoch: self.working.catalog_epoch,
            security_epoch: self.working.security_epoch,
            cascade,
            changes: vec![match action {
                HierarchyAction::Rename { new_name } => SchemaChange::RenameNamespace {
                    name: name.into(),
                    new_name: new_name.clone(),
                },
                HierarchyAction::Delete { .. } => SchemaChange::DropNamespace { name: name.into() },
            }],
        }
    }
    fn namespace_change_token(&self, name: &str, action: &HierarchyAction) -> Result<String> {
        let bytes = encode(&(
            self.database.incarnation,
            self.snapshot.sequence,
            self.working.catalog_epoch,
            self.working.security_epoch,
            name,
            action,
        ))?;
        Ok(hex(&Sha256::digest(bytes)))
    }
    pub fn preview_namespace_change(
        &mut self,
        name: &str,
        action: &HierarchyAction,
    ) -> Result<HierarchyPreview> {
        self.charge(0)?;
        self.require_management()?;
        if !self.working.namespaces.contains(name) {
            return Err(Error::NotFound);
        }
        let mut result = HierarchyPreview {
            token: self.namespace_change_token(name, action)?,
            sequence: self.snapshot.sequence,
            affected: vec![format!("namespace:{name}")],
            warnings: vec![],
            blocked: vec![],
            records: 0,
        };
        if name == "public" {
            result
                .blocked
                .push("The public namespace is protected.".into());
            return Ok(result);
        }
        let owned = self
            .working
            .tables
            .values()
            .filter(|t| t.namespace == name)
            .map(|t| t.name.clone())
            .collect::<BTreeSet<_>>();
        let mut records = 0usize;
        for r in self.working.records.values() {
            if owned.contains(&r?.table) {
                records += 1;
            }
        }
        result.records = records as u64;
        let (objects, _) = self.hierarchy_objects()?;
        for object in objects {
            if owned.iter().any(|table| {
                object == format!("table:{table}")
                    || object.split_once(':').is_some_and(|(_, resource)| {
                        resource == table
                            || resource.starts_with(&format!("{table}."))
                            || resource.starts_with(&format!("{table}:"))
                    })
            }) {
                result.affected.push(object);
            }
        }
        if matches!(action, HierarchyAction::Delete { cascade: false }) && !owned.is_empty() {
            result.blocked.push("RESTRICT: namespace contains collections. Review CASCADE to remove them and their dependencies.".into());
        }
        let migration = self.namespace_change_migration(name, action, true);
        let prior_failed = self.failed;
        let inspected = self.preview_migration(&migration);
        self.failed = prior_failed;
        match inspected {
            Ok(preview) => {
                result.affected.extend(preview.affected);
                result.warnings.extend(preview.warnings);
            }
            Err(error) => {
                result.blocked.push(error.to_string());
            }
        }
        result.affected.sort();
        result.affected.dedup();
        Ok(result)
    }
    pub fn apply_namespace_change(
        &mut self,
        name: &str,
        action: &HierarchyAction,
        expected_token: &str,
    ) -> Result<MigrationPreview> {
        self.require_management()?;
        if self.has_writes() {
            return Err(Error::Unsupported(
                "namespace management requires a fresh transaction".into(),
            ));
        }
        if self.namespace_change_token(name, action)? != expected_token {
            return Err(Error::Conflict);
        }
        let cascade = matches!(action, HierarchyAction::Delete { cascade: true });
        let migration = self.namespace_change_migration(name, action, cascade);
        self.apply_migration(&migration)
    }
    pub fn management_sequence(&self) -> Result<u64> {
        self.require_management()?;
        Ok(self.snapshot.sequence)
    }
    pub fn hierarchy_objects(&self) -> Result<(Vec<String>, u64)> {
        let catalog = self.admin_catalog()?;
        let mut objects = BTreeSet::new();
        for name in &catalog.namespaces {
            objects.insert(format!("namespace:{name}"));
        }
        for table in &catalog.tables {
            objects.insert(format!("table:{}", table.name));
            if !table.primary_key.is_empty() {
                objects.insert(format!("primary-key:{}", table.name));
            }
            for column in &table.columns {
                objects.insert(format!("column:{}.{}", table.name, column.name));
            }
            for index in &table.indexes {
                objects.insert(format!("index:{}:{}", table.name, index.name));
            }
            for index in &table.json_indexes {
                objects.insert(format!("index:{}:{}", table.name, index.name));
            }
            for index in &table.search {
                objects.insert(format!("index:{}:{}", table.name, index.name));
            }
            if table.edge.is_some() {
                objects.insert(format!("adjacency:{}", table.name));
            }
            for (i, _) in table.foreign_keys.iter().enumerate() {
                objects.insert(format!("foreign-key:{}:{i}", table.name));
            }
            for (i, _) in table.unique.iter().enumerate() {
                objects.insert(format!("unique:{}:{i}", table.name));
            }
            for (i, _) in table.checks.iter().enumerate() {
                objects.insert(format!("check:{}:{i}", table.name));
            }
        }
        for routine in &catalog.routines {
            objects.insert(format!("routine:{}", routine.name));
        }
        for trigger in &catalog.triggers {
            objects.insert(format!("trigger:{}", trigger.name));
        }
        for grant in &catalog.grants {
            objects.insert(format!(
                "grant:{}:{}:{}",
                grant.tenant, grant.principal, grant.resource
            ));
        }
        for role in &catalog.roles {
            objects.insert(format!("role:{}:{}", role.tenant, role.name));
        }
        for member in &catalog.memberships {
            objects.insert(format!("membership:{}:{}", member.tenant, member.principal));
        }
        for (schema, versions) in &catalog.schemas {
            for version in versions.keys() {
                objects.insert(format!("json-schema:{schema}@{version}"));
            }
        }
        for name in catalog.named_types.keys() {
            objects.insert(format!("type:{name}"));
        }
        let records = self.working.records.len()? as u64;
        if objects.len() > 10_000 {
            return Err(Error::ResourceLimit("hierarchy preview objects".into()));
        }
        Ok((objects.into_iter().collect(), records))
    }
    pub fn initialize_catalog(&mut self) -> Result<()> {
        self.require_management()?;
        if self.snapshot.sequence != 0 || !self.working.tables.is_empty() {
            return Err(Error::Constraint);
        }
        self.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
        self.metadata = true;
        Ok(())
    }
    pub fn namespace(&self) -> &str {
        &self.namespace
    }
    pub fn set_namespace(&mut self, name: &str) -> Result<()> {
        self.check_epoch()?;
        if self.has_writes() {
            return Err(Error::Unsupported(
                "select a namespace before beginning writes".into(),
            ));
        }
        if !self
            .namespace_names()?
            .iter()
            .any(|candidate| candidate == name)
        {
            return Err(if self.session.admin {
                Error::NotFound
            } else {
                Error::Denied
            });
        }
        self.namespace = name.into();
        Ok(())
    }
    pub fn namespace_names(&self) -> Result<Vec<String>> {
        self.check_epoch()?;
        let mut names = BTreeSet::from([public_namespace()]);
        if self.session.admin {
            return Ok(self.working.namespaces.iter().cloned().collect());
        }
        for table in self.working.tables.values() {
            let access =
                self.access_for(&self.session.principal, &self.session.tenant, &table.name)?;
            if access.candidates.iter().any(|p| p.read || p.write) {
                names.insert(table.namespace.clone());
            }
        }
        Ok(names.into_iter().collect())
    }
    pub fn has_database_access(&self) -> Result<bool> {
        self.check_epoch()?;
        if self.session.admin {
            return Ok(true);
        }
        for resource in self.working.tables.keys().cloned().chain(
            self.working
                .routines
                .keys()
                .map(|r| format!("@routine:{r}")),
        ) {
            if self
                .access_for(&self.session.principal, &self.session.tenant, &resource)?
                .candidates
                .iter()
                .any(|p| p.read || p.write)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn create_namespace(&mut self, name: &str) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            if !valid_name(name) {
                return Err(Error::Validation("namespace identifier".into()));
            }
            if tx.working.namespaces.len() >= 256 {
                return Err(Error::ResourceLimit("namespaces 256".into()));
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            if !tx.working.namespaces.insert(name.into()) {
                return Err(Error::Constraint);
            }
            tx.metadata = true;
            Ok(())
        })
    }
    /// Native catalog names are canonical; SQL resolves unqualified names in the selected namespace.
    pub fn resolve_sql_name(&self, name: &str) -> Result<String> {
        self.check_epoch()?;
        let (namespace, local) = name.split_once('.').unwrap_or((&self.namespace, name));
        if !self.working.namespaces.contains(namespace) {
            return Err(if self.session.admin {
                Error::NotFound
            } else {
                Error::Denied
            });
        }
        canonical(namespace, local)
    }
    pub(super) fn normalize_collection(&self, table: &mut Table) -> Result<()> {
        let (namespace, local) = table
            .name
            .split_once('.')
            .unwrap_or((&table.namespace, &table.name));
        if table.namespace != "public" && namespace != table.namespace {
            return Err(Error::Validation("collection namespace mismatch".into()));
        }
        if !self.working.namespaces.contains(namespace) {
            return Err(Error::NotFound);
        }
        let namespace = namespace.to_string();
        table.name = canonical(&namespace, local)?;
        table.namespace = namespace;
        Ok(())
    }
}

impl Database {
    /// Host metadata publication shares the core revision fence. No record data leaves this guard.
    pub fn publish_lifecycle(
        &self,
        session: &Session,
        expected_sequence: u64,
        id: &str,
        digest: [u8; 32],
        retire: bool,
        publish: impl FnOnce(&CommitReceipt) -> Result<()>,
    ) -> Result<CommitReceipt> {
        self.require_writable()?;
        if session.database != self.incarnation || !session.admin || !session.valid() {
            return Err(Error::Denied);
        }
        if id.is_empty() || id.len() > 256 {
            return Err(Error::Validation("request ID length".into()));
        }
        let mut inner = self.settled()?;
        if inner.stopped {
            return Err(Error::StorageUnavailable);
        }
        cache::purge_expired(&mut inner, cache::now_ms()?)?;
        if inner.state.sequence != expected_sequence {
            return Err(Error::Conflict);
        }
        let mut next = (*inner.state).clone();
        next.sequence = next
            .sequence
            .checked_add(1)
            .ok_or(Error::StorageUnavailable)?;
        next.catalog_epoch = next
            .catalog_epoch
            .checked_add(1)
            .ok_or(Error::StorageUnavailable)?;
        next.security_epoch = next
            .security_epoch
            .checked_add(1)
            .ok_or(Error::StorageUnavailable)?;
        let receipt = CommitReceipt {
            incarnation: self.incarnation,
            sequence: next.sequence,
            request_id: id.into(),
            digest,
            durable: true,
            expires_unix: now().saturating_add(self.limits.receipt_retention_seconds),
        };
        if let Err(error) = publish(&receipt) {
            inner.stopped = true;
            return Err(error);
        }
        inner.state = Arc::new(next);
        if retire {
            inner.stopped = true;
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn table(name: &str) -> Table {
        Table::new(
            name,
            vec![Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            }],
            vec!["id".into()],
            StoragePolicy::Durable,
        )
    }
    #[test]
    fn public_and_named_namespaces_are_distinct_core_objects_with_scoped_grants() {
        let db = Database::memory().unwrap();
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        assert_eq!(tx.namespace_names().unwrap(), vec!["public"]);
        tx.create_namespace("analytics").unwrap();
        tx.create_table(table("items")).unwrap();
        tx.create_table(table("analytics.items")).unwrap();
        assert_eq!(tx.resolve_sql_name("items").unwrap(), "items");
        tx.grant(
            "reader",
            "tenant",
            "analytics.items",
            AccessPolicy {
                read: true,
                ..Default::default()
            },
        )
        .unwrap();
        tx.commit("scoped-schema").unwrap();
        let mut tx = db.begin(&db.session("reader", "tenant")).unwrap();
        tx.set_namespace("analytics").unwrap();
        assert_eq!(tx.resolve_sql_name("items").unwrap(), "analytics.items");
        assert_eq!(tx.resolve_sql_name("public.items").unwrap(), "items");
        assert_eq!(tx.catalog().unwrap()[0].namespace, "analytics");
        assert!(matches!(tx.readable_table("items"), Err(Error::Denied)));
        assert!(matches!(tx.create_namespace("private"), Err(Error::Denied)));
    }
    #[test]
    fn namespaces_survive_recovery_and_default_database_initialization_has_durable_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        {
            let db = Database::open(&path, [8; 32]).unwrap();
            let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
            tx.initialize_catalog().unwrap();
            assert!(tx.commit("initialize").unwrap().durable);
            let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
            tx.create_namespace("analytics").unwrap();
            tx.create_table(table("analytics.items")).unwrap();
            tx.commit("schema").unwrap();
        }
        let db = Database::open(path, [8; 32]).unwrap();
        let tx = db.begin(&db.admin_session("tenant")).unwrap();
        assert_eq!(tx.namespace_names().unwrap(), vec!["analytics", "public"]);
        assert_eq!(tx.table("analytics.items").unwrap().namespace, "analytics");
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    fn descriptor(name: &str, storage: StoragePolicy) -> Table {
        Table::new(
            name,
            vec![Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            }],
            vec!["id".into()],
            storage,
        )
    }
    fn row(id: i64) -> Row {
        BTreeMap::from([("id".into(), Value::Int(id))])
    }
    #[test]
    fn namespace_rename_preserves_memory_ttl_roles_routines_and_recovery_without_persisting_cache()
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        {
            let db = Database::open(&path, [51; 32]).unwrap();
            let session = db.admin_session("tenant");
            let mut tx = db.begin(&session).unwrap();
            tx.create_namespace("reports").unwrap();
            tx.create_table(descriptor("reports.items", StoragePolicy::Durable))
                .unwrap();
            tx.create_table(descriptor("reports.cache", StoragePolicy::MemoryOnly))
                .unwrap();
            tx.insert("reports.items", row(1)).unwrap();
            tx.change_role(RoleChange::Save(Role {
                tenant: "tenant".into(),
                name: "reader".into(),
                parents: BTreeSet::new(),
                grants: BTreeMap::from([(
                    "reports.items".into(),
                    AccessPolicy {
                        read: true,
                        ..Default::default()
                    },
                )]),
            }))
            .unwrap();
            tx.register_routine(Routine {
                name: "scan_items".into(),
                params: vec![],
                param_types: vec![],
                return_type: Some(DataType::Text),
                read_only: true,
                body: vec![
                    Instruction::ForEach {
                        table: "reports.items".into(),
                        binding: "row".into(),
                        body: vec![],
                    },
                    Instruction::Return(Expr::Literal(Value::Text("reports.items".into()))),
                ],
            })
            .unwrap();
            tx.set_routine_source("scan_items", "authored reports.items literal".into())
                .unwrap();
            tx.commit("setup").unwrap();
            let mut tx = db.begin(&session).unwrap();
            tx.insert("reports.cache", row(2)).unwrap();
            tx.expire("reports.cache", &vec![Value::Int(2)], Some(60_000))
                .unwrap();
            tx.commit("volatile").unwrap();
            let mut tx = db.begin(&session).unwrap();
            let action = HierarchyAction::Rename {
                new_name: "analytics".into(),
            };
            let preview = tx.preview_namespace_change("reports", &action).unwrap();
            assert_eq!(preview.records, 2);
            assert!(preview.blocked.is_empty());
            tx.apply_namespace_change("reports", &action, &preview.token)
                .unwrap();
            tx.commit("rename").unwrap();
            let mut tx = db.begin(&session).unwrap();
            assert!(
                tx.get("analytics.cache", &vec![Value::Int(2)])
                    .unwrap()
                    .is_some()
            );
            assert!(
                matches!(tx.ttl_ms("analytics.cache",&vec![Value::Int(2)]).unwrap().value(),Value::Int(n) if *n>0)
            );
            let catalog = tx.admin_catalog().unwrap();
            assert!(catalog.roles[0].grants.contains_key("analytics.items"));
            assert!(!catalog.roles[0].grants.contains_key("reports.items"));
            assert_eq!(
                catalog.routine_sources["scan_items"],
                "authored reports.items literal"
            );
            assert!(catalog.routine_source_stale.contains("scan_items"));
            assert_eq!(
                tx.call("scan_items", &[]).unwrap().value(),
                &Value::Text("reports.items".into())
            );
            db.checkpoint(&session).unwrap();
        }
        let db = Database::open(&path, [51; 32]).unwrap();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        assert!(
            tx.get("analytics.items", &vec![Value::Int(1)])
                .unwrap()
                .is_some()
        );
        assert!(
            tx.get("analytics.cache", &vec![Value::Int(2)])
                .unwrap()
                .is_none()
        );
        assert!(!tx.namespace_names().unwrap().contains(&"reports".into()));
    }
    #[test]
    fn blocked_preview_never_poisons_existing_transaction_and_protected_names_cannot_change() {
        let db = Database::memory().unwrap();
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        tx.create_namespace("one").unwrap();
        tx.create_namespace("two").unwrap();
        tx.commit("setup").unwrap();
        let mut tx = db.begin(&session).unwrap();
        let preview = tx
            .preview_namespace_change(
                "one",
                &HierarchyAction::Rename {
                    new_name: "two".into(),
                },
            )
            .unwrap();
        assert!(!preview.blocked.is_empty());
        tx.create_namespace("three").unwrap();
        tx.commit("still-usable").unwrap();
        let mut tx = db.begin(&session).unwrap();
        assert!(
            !tx.preview_namespace_change("public", &HierarchyAction::Delete { cascade: true })
                .unwrap()
                .blocked
                .is_empty()
        );
        assert!(matches!(
            db.begin(&db.session("reader", "tenant"))
                .unwrap()
                .preview_namespace_change("one", &HierarchyAction::Delete { cascade: true }),
            Err(Error::Denied)
        ));
    }
    #[test]
    fn durable_host_publication_fences_older_autocommit_snapshots() {
        let db = Database::memory().unwrap();
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        tx.create_table(descriptor("items", StoragePolicy::MemoryOnly))
            .unwrap();
        tx.commit("setup").unwrap();
        let mut old = db.begin(&session).unwrap();
        old.insert("items", row(1)).unwrap();
        let sequence = db.begin(&session).unwrap().management_sequence().unwrap();
        db.publish_lifecycle(&session, sequence, "rename", [4; 32], false, |_| Ok(()))
            .unwrap();
        assert!(matches!(
            old.commit("must-conflict"),
            Err(Error::Denied) | Err(Error::Conflict)
        ));
    }
}
