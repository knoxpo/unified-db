//! Lazy, snapshot-bound expiration for unconstrained memory-only records.
use super::*;

const MAX_TTL_MS: u64 = 365 * 24 * 60 * 60 * 1_000;

pub(super) fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .ok_or(Error::StorageUnavailable)
}
pub(super) fn next_expiry(state: &State) -> Result<Option<u64>> {
    // Deadlines are ordered; a durable row never carries one, so the first entry answers.
    for (deadline, key) in state.totals.expiring.iter() {
        if memory_only(state, key)? {
            return Ok(Some(*deadline));
        }
    }
    Ok(None)
}
fn memory_only(state: &State, key: &str) -> Result<bool> {
    Ok(state
        .records
        .get(&Identity::from(key))?
        .and_then(|row| state.tables.get(&row.table).cloned())
        .is_some_and(|table| table.storage == StoragePolicy::MemoryOnly))
}
fn table_compatible(state: &State, name: &str) -> Result<()> {
    let table = state.tables.get(name).ok_or(Error::Corruption)?;
    if table.storage != StoragePolicy::MemoryOnly {
        return Err(Error::Unsupported(
            "TTL is available only for memory-only collections".into(),
        ));
    }
    if !table.foreign_keys.is_empty()
        || table.edge.is_some()
        || state.tables.values().any(|other| {
            other
                .foreign_keys
                .iter()
                .any(|foreign| foreign.parent_table == name)
                || other
                    .edge
                    .as_ref()
                    .is_some_and(|edge| edge.from_table == name || edge.to_table == name)
        })
        || state.triggers.iter().any(|trigger| trigger.table == name)
    {
        return Err(Error::Unsupported("TTL does not support incoming/outgoing foreign keys, graph endpoints, or attached triggers".into()));
    }
    Ok(())
}
pub(super) fn expiry_compatible(state: &State) -> Result<()> {
    expiry_compatible_rows(state, state.totals.expiring.iter().map(|(_, key)| key))
}
/// Checks the named records; absent ones and ones without a deadline pass.
pub(super) fn expiry_compatible_rows<'a>(
    state: &State,
    keys: impl Iterator<Item = &'a Identity>,
) -> Result<()> {
    let mut blocked = BTreeSet::new();
    for table in state.tables.values() {
        if table.storage != StoragePolicy::MemoryOnly
            || !table.foreign_keys.is_empty()
            || table.edge.is_some()
        {
            blocked.insert(table.name.as_str());
        }
        for foreign in &table.foreign_keys {
            blocked.insert(foreign.parent_table.as_str());
        }
        if let Some(edge) = &table.edge {
            blocked.insert(edge.from_table.as_str());
            blocked.insert(edge.to_table.as_str());
        }
    }
    blocked.extend(state.triggers.iter().map(|trigger| trigger.table.as_str()));
    for key in keys {
        let Some(row) = state.records.get(key)? else {
            continue;
        };
        if row.expires_unix_ms.is_none() {
            continue;
        }
        if !state.tables.contains_key(&row.table) {
            return Err(Error::Corruption);
        }
        if blocked.contains(row.table.as_str()) {
            return Err(Error::Unsupported("expiring records require memory-only collections without foreign keys, graph endpoints, or attached triggers".into()));
        }
    }
    Ok(())
}
pub(super) fn purge_expired(inner: &mut Inner, timestamp: u64) -> Result<()> {
    if inner
        .next_expiry
        .is_none_or(|deadline| deadline > timestamp)
    {
        return Ok(());
    }
    expiry_compatible(&inner.state)?;
    let mut next = (*inner.state).clone();
    let mut tables = BTreeSet::new();
    let mut due: Vec<Identity> = Vec::new();
    for (deadline, key) in next.totals.expiring.iter() {
        if *deadline > timestamp {
            break;
        }
        if memory_only(&next, key)? {
            due.push(key.clone());
        }
    }
    let mut changed = Vec::new();
    for key in &due {
        // Derived references and totals leave with the row; nothing else is rebuilt.
        if let Some(row) = replace_record_returning(&mut next, key.clone(), None)? {
            tables.insert(row.table.clone());
            changed.push(key.clone());
            changed_entries(&next, &row, &mut changed);
        }
    }
    if tables.is_empty() {
        inner.next_expiry = next_expiry(&next)?;
        return Ok(());
    }
    next.sequence = next
        .sequence
        .checked_add(1)
        .ok_or(Error::StorageUnavailable)?;
    for table in tables {
        next.table_versions.insert(table, next.sequence);
    }
    // Expiry removes rows like a commit does, so range readers see it.
    let sequence = next.sequence;
    next.recent_writes.record(sequence, changed);
    let deadline = next_expiry(&next)?;
    // Publication is one in-memory snapshot swap. No WAL, receipt, audit, or checkpoint operation.
    inner.state = Arc::new(next);
    inner.next_expiry = deadline;
    Ok(())
}
impl Transaction {
    pub fn expire(&mut self, table: &str, key: &Key, ttl: Option<u64>) -> Result<()> {
        self.statement(|tx| {
            tx.charge(1)?;
            if ttl.is_some_and(|ttl| ttl > MAX_TTL_MS) {
                return Err(Error::ResourceLimit(
                    "TTL milliseconds exceed 365 days".into(),
                ));
            }
            let descriptor = tx.table(table)?;
            tx.policy(table, true)?;
            table_compatible(&tx.working, table)?;
            // This authorizes using AND check within one grant, preserves denied fields/paths,
            // and creates a normal versioned write without requiring full-row read permission.
            tx.patch_labeled(
                table,
                key,
                LabeledRow {
                    fields: BTreeMap::new(),
                    provenance: Provenance::Volatile,
                },
            )?;
            if ttl == Some(0) {
                if !tx.delete_labeled(table, key, Provenance::Volatile)? {
                    return Err(Error::NotFound);
                }
                return Ok(());
            }
            let deadline = ttl
                .map(|ttl| {
                    now_ms()?
                        .checked_add(ttl)
                        .ok_or_else(|| Error::ResourceLimit("TTL deadline overflow".into()))
                })
                .transpose()?;
            let identity = record_key(&descriptor, &tx.session.tenant, key)?;
            let added_bytes = {
                let row = tx.working.records.get(&identity)?.ok_or(Error::NotFound)?;
                let before = encode(&row)?.len();
                let mut updated = (*row).clone();
                updated.expires_unix_ms = deadline;
                let after = encode(&updated)?.len();
                // The deadline index changes with the row, as every derived entry does.
                replace_record(&mut tx.working, identity.clone(), Some(Arc::new(updated)))?;
                after.saturating_sub(before)
            };
            tx.bytes = tx
                .bytes
                .checked_add(added_bytes)
                .ok_or_else(|| Error::ResourceLimit("transaction bytes".into()))?;
            if tx.bytes > tx.limits().transaction_bytes {
                return Err(Error::ResourceLimit("transaction bytes".into()));
            }
            expiry_compatible_rows(&tx.working, std::iter::once(&identity))?;
            Ok(())
        })
    }
    pub fn ttl_ms(&mut self, table: &str, key: &Key) -> Result<Datum> {
        self.statement(|tx| {
            let visible = tx.get(table, key)?;
            let descriptor = tx.table(table)?;
            if descriptor.storage != StoragePolicy::MemoryOnly {
                return Err(Error::Unsupported(
                    "TTL is available only for memory-only collections".into(),
                ));
            }
            let remaining = if visible.is_none() {
                -2
            } else {
                let identity = record_key(&descriptor, &tx.session.tenant, key)?;
                match tx
                    .working
                    .records
                    .get(&identity)?
                    .ok_or(Error::Corruption)?
                    .expires_unix_ms
                {
                    None => -1,
                    Some(deadline) => i64::try_from(deadline.saturating_sub(now_ms()?))
                        .map_err(|_| Error::ResourceLimit("TTL remaining milliseconds".into()))?,
                }
            };
            Ok(Datum::derived(
                Value::Int(remaining),
                [Provenance::Volatile, tx.control],
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn collection(name: &str, storage: StoragePolicy) -> Table {
        Table::new(
            name,
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "value".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
                Column {
                    name: "secret".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            storage,
        )
    }
    fn row(id: i64) -> Row {
        BTreeMap::from([
            ("id".into(), Value::Int(id)),
            ("value".into(), Value::Text("active".into())),
            ("secret".into(), Value::Text("protected".into())),
        ])
    }
    fn setup(db: &Database) -> Session {
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        let mut table = collection("cache", StoragePolicy::MemoryOnly);
        table.indexes.push(OrderedIndex {
            name: "by_value".into(),
            columns: vec!["value".into()],
            unique: false,
            state: IndexState::Ready,
        });
        table
            .search
            .push(SearchIndex::new("text", [("value".into(), 1.0)]));
        tx.create_table(table).unwrap();
        tx.create_table(collection("durable", StoragePolicy::Durable))
            .unwrap();
        tx.commit("schema").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.insert("cache", row(1)).unwrap();
        tx.commit("row").unwrap();
        admin
    }
    fn deadline(db: &Database, session: &Session) -> Option<u64> {
        let inner = db.inner.lock().unwrap();
        let table = &inner.state.tables["cache"];
        inner
            .state
            .records
            .get(&record_key(table, &session.tenant, &vec![Value::Int(1)]).unwrap())
            .unwrap()
            .and_then(|row| row.expires_unix_ms)
    }
    fn purge_at(db: &Database, timestamp: u64) {
        purge_expired(&mut db.inner.lock().unwrap(), timestamp).unwrap();
    }
    #[test]
    fn ttl_updates_are_versioned_preserved_by_edits_clearable_and_zero_deletes() {
        let db = Database::memory().unwrap();
        let admin = setup(&db);
        let key = vec![Value::Int(1)];
        let mut tx = db.begin(&admin).unwrap();
        let before = tx.get_versioned("cache", &key).unwrap().unwrap().version;
        let no_expiry = tx.ttl_ms("cache", &key).unwrap();
        assert_eq!(no_expiry.value(), &Value::Int(-1));
        assert_eq!(no_expiry.provenance(), Provenance::Volatile);
        tx.expire("cache", &key, Some(60_000)).unwrap();
        let remaining = tx.ttl_ms("cache", &key).unwrap();
        assert!(matches!(remaining.value(),Value::Int(value) if (0..=60_000).contains(value)));
        assert_eq!(remaining.provenance(), Provenance::Volatile);
        assert_ne!(
            tx.get_versioned("cache", &key).unwrap().unwrap().version,
            before
        );
        assert!(
            !tx.compare_and_set("cache", &key, Some(&before), row(1))
                .unwrap()
        );
        tx.commit("expire").unwrap();
        let expiry = deadline(&db, &admin).unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.patch_labeled(
            "cache",
            &key,
            LabeledRow::input(BTreeMap::from([(
                "value".into(),
                Value::Text("edited".into()),
            )])),
        )
        .unwrap();
        tx.commit("edit").unwrap();
        assert_eq!(deadline(&db, &admin), Some(expiry));
        let mut tx = db.begin(&admin).unwrap();
        tx.expire("cache", &key, None).unwrap();
        assert_eq!(tx.ttl_ms("cache", &key).unwrap().value(), &Value::Int(-1));
        tx.commit("persist-key").unwrap();
        assert!(deadline(&db, &admin).is_none());
        assert!(db.inner.lock().unwrap().next_expiry.is_none());
        let mut tx = db.begin(&admin).unwrap();
        tx.expire("cache", &key, Some(0)).unwrap();
        assert!(tx.get("cache", &key).unwrap().is_none());
        tx.commit("delete").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        let missing = tx.ttl_ms("cache", &key).unwrap();
        assert_eq!(missing.value(), &Value::Int(-2));
        assert_eq!(missing.provenance(), Provenance::Volatile);
        assert_eq!(tx.expire("cache", &key, None), Err(Error::NotFound));
    }
    #[test]
    fn snapshot_purge_removes_indexes_atomically_and_conflicts_with_stale_writers() {
        let db = Database::memory().unwrap();
        let admin = setup(&db);
        let key = vec![Value::Int(1)];
        let mut tx = db.begin(&admin).unwrap();
        tx.expire("cache", &key, Some(60_000)).unwrap();
        tx.commit("expire").unwrap();
        let expiry = deadline(&db, &admin).unwrap();
        let mut snapshot = db.begin(&admin).unwrap();
        let mut writer = db.begin(&admin).unwrap();
        writer
            .patch_labeled(
                "cache",
                &key,
                LabeledRow::input(BTreeMap::from([(
                    "value".into(),
                    Value::Text("stale".into()),
                )])),
            )
            .unwrap();
        let audits = db.audit(&admin).unwrap().len();
        let (original, receipts) = {
            let inner = db.inner.lock().unwrap();
            (inner.state.clone(), inner.state.receipts.hot_len())
        };
        purge_at(&db, expiry - 1);
        assert!(Arc::ptr_eq(&db.inner.lock().unwrap().state, &original));
        purge_at(&db, expiry);
        assert!(snapshot.get("cache", &key).unwrap().is_some());
        let mut fresh = db.begin(&admin).unwrap();
        assert!(fresh.get("cache", &key).unwrap().is_none());
        assert!(
            fresh
                .lookup_index("cache", "by_value", &vec![Value::Text("active".into())])
                .unwrap()
                .rows
                .is_empty()
        );
        assert!(
            fresh
                .search("cache", "text", "active", 10)
                .unwrap()
                .hits
                .is_empty()
        );
        let inner = db.inner.lock().unwrap();
        assert_eq!(inner.state.sequence, original.sequence + 1);
        assert_eq!(inner.state.table_versions["cache"], inner.state.sequence);
        assert_eq!(inner.state.receipts.hot_len(), receipts);
        assert!(inner.state.access.is_empty());
        assert!(inner.next_expiry.is_none());
        drop(inner);
        assert_eq!(db.audit(&admin).unwrap().len(), audits);
        assert_eq!(writer.commit("stale"), Err(Error::Conflict));
        assert!(
            db.begin(&admin)
                .unwrap()
                .get("cache", &key)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn purge_is_tenant_scoped_and_begin_performs_due_expiration_without_a_scheduler() {
        let db = Database::memory().unwrap();
        let admin = setup(&db);
        let other = db.admin_session("other");
        let key = vec![Value::Int(1)];
        let mut tx = db.begin(&other).unwrap();
        tx.insert("cache", row(1)).unwrap();
        tx.expire("cache", &key, Some(120_000)).unwrap();
        tx.commit("other-row").unwrap();
        let other_deadline = deadline(&db, &other).unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.expire("cache", &key, Some(60_000)).unwrap();
        tx.commit("expire").unwrap();
        let expiry = deadline(&db, &admin).unwrap();
        assert!(expiry < other_deadline);
        purge_at(&db, expiry);
        assert!(
            db.begin(&admin)
                .unwrap()
                .get("cache", &key)
                .unwrap()
                .is_none()
        );
        assert!(
            db.begin(&other)
                .unwrap()
                .get("cache", &key)
                .unwrap()
                .is_some()
        );
        assert_eq!(db.inner.lock().unwrap().next_expiry, Some(other_deadline));
        // Inject an elapsed wall-clock deadline to test the admission hook without sleeping.
        {
            let mut inner = db.inner.lock().unwrap();
            let mut next = (*inner.state).clone();
            let keys: Vec<_> = next.records.keys().collect();
            for key in keys {
                let mut record = (*next.records.get(&key).unwrap().unwrap()).clone();
                record.expires_unix_ms = Some(0);
                next.records.insert(key, Arc::new(record)).unwrap();
            }
            // The injection edits records directly, so their derived totals follow by hand.
            next.totals = build_totals(&next).unwrap();
            inner.state = Arc::new(next);
            inner.next_expiry = Some(0);
        }
        assert!(
            db.begin(&other)
                .unwrap()
                .get("cache", &key)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn expiration_authorization_requires_complete_grants_and_preserves_hidden_fields() {
        let db = Database::memory().unwrap();
        let admin = setup(&db);
        let key = vec![Value::Int(1)];
        let mut tx = db.begin(&admin).unwrap();
        let policy = |using: bool, check: bool| AccessPolicy {
            write: true,
            constraint_probe: true,
            using: Some(Expr::Literal(Value::Bool(using))),
            check: Some(Expr::Literal(Value::Bool(check))),
            denied_fields: BTreeSet::from(["secret".into()]),
            ..Default::default()
        };
        for (name, using, check) in [("first", true, false), ("second", false, true)] {
            tx.change_role(RoleChange::Save(Role {
                tenant: "tenant".into(),
                name: name.into(),
                parents: BTreeSet::new(),
                grants: BTreeMap::from([("cache".into(), policy(using, check))]),
            }))
            .unwrap();
        }
        tx.change_role(RoleChange::Membership(Membership {
            principal: "writer".into(),
            tenant: "tenant".into(),
            roles: BTreeSet::from(["first".into(), "second".into()]),
        }))
        .unwrap();
        tx.grant(
            "reader",
            "tenant",
            "cache",
            AccessPolicy {
                read: true,
                using: Some(Expr::Literal(Value::Bool(false))),
                ..Default::default()
            },
        )
        .unwrap();
        tx.commit("grants").unwrap();
        let writer = db.session("writer", "tenant");
        let mut tx = db.begin(&writer).unwrap();
        assert_eq!(tx.expire("cache", &key, Some(60_000)), Err(Error::Denied));
        assert!(deadline(&db, &admin).is_none());
        let mut tx = db.begin(&admin).unwrap();
        tx.change_role(RoleChange::Save(Role {
            tenant: "tenant".into(),
            name: "first".into(),
            parents: BTreeSet::new(),
            grants: BTreeMap::from([("cache".into(), policy(true, true))]),
        }))
        .unwrap();
        tx.commit("complete-grant").unwrap();
        let mut tx = db.begin(&writer).unwrap();
        tx.expire("cache", &key, Some(60_000)).unwrap();
        tx.commit("authorized-expire").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        assert_eq!(
            tx.get("cache", &key).unwrap().unwrap().values()["secret"],
            Value::Text("protected".into())
        );
        let mut tx = db.begin(&writer).unwrap();
        assert_eq!(tx.ttl_ms("cache", &key), Err(Error::Denied));
        let mut tx = db.begin(&db.session("reader", "tenant")).unwrap();
        let hidden = tx.ttl_ms("cache", &key).unwrap();
        assert_eq!(hidden.value(), &Value::Int(-2));
        assert_eq!(hidden.provenance(), Provenance::Volatile);
    }
    #[test]
    fn ttl_limits_storage_and_volatile_provenance_cannot_bypass_core_rules() {
        let db = Database::memory().unwrap();
        let admin = setup(&db);
        let key = vec![Value::Int(1)];
        let mut tx = db.begin(&admin).unwrap();
        assert!(matches!(
            tx.expire("cache", &key, Some(MAX_TTL_MS + 1)),
            Err(Error::ResourceLimit(_))
        ));
        assert!(deadline(&db, &admin).is_none());
        let mut tx = db.begin(&admin).unwrap();
        assert!(matches!(
            tx.expire("durable", &key, Some(1)),
            Err(Error::Unsupported(_))
        ));
        let mut tx = db.begin(&admin).unwrap();
        let ttl = tx.ttl_ms("cache", &key).unwrap();
        let mut data = LabeledRow::input(row(2));
        data.fields.insert(
            "value".into(),
            Datum::derived(Value::Text("derived".into()), [ttl.provenance()]),
        );
        data.provenance = ttl.provenance();
        assert_eq!(
            tx.insert_labeled("durable", data),
            Err(Error::VolatilePersistence)
        );
    }
    #[test]
    fn expiry_guard_rejects_dependencies_and_durable_deadlines_without_partial_publication() {
        let db = Database::memory().unwrap();
        let admin = setup(&db);
        let mut tx = db.begin(&admin).unwrap();
        tx.expire("cache", &vec![Value::Int(1)], Some(60_000))
            .unwrap();
        tx.commit("expiry").unwrap();
        let state = db.inner.lock().unwrap().state.clone();
        for kind in [
            "outgoing", "incoming", "edge", "endpoint", "trigger", "durable",
        ] {
            let mut candidate = (*state).clone();
            match kind {
                "outgoing" => {
                    candidate
                        .tables
                        .get_mut("cache")
                        .unwrap()
                        .foreign_keys
                        .push(ForeignKey {
                            on_delete: Default::default(),
                            columns: vec!["id".into()],
                            parent_table: "other".into(),
                            parent_columns: vec!["id".into()],
                        });
                }
                "incoming" => {
                    let mut table = collection("other", StoragePolicy::MemoryOnly);
                    table.foreign_keys.push(ForeignKey {
                        on_delete: Default::default(),
                        columns: vec!["id".into()],
                        parent_table: "cache".into(),
                        parent_columns: vec!["id".into()],
                    });
                    candidate.tables.insert("other".into(), table);
                }
                "edge" => {
                    candidate.tables.get_mut("cache").unwrap().edge = Some(EdgeType {
                        on_delete: Default::default(),
                        from_table: "other".into(),
                        to_table: "other".into(),
                        from_columns: vec!["id".into()],
                        to_columns: vec!["id".into()],
                    });
                }
                "endpoint" => {
                    let mut table = collection("other", StoragePolicy::MemoryOnly);
                    table.edge = Some(EdgeType {
                        on_delete: Default::default(),
                        from_table: "cache".into(),
                        to_table: "cache".into(),
                        from_columns: vec!["id".into()],
                        to_columns: vec!["id".into()],
                    });
                    candidate.tables.insert("other".into(), table);
                }
                "trigger" => candidate.triggers.push(Trigger {
                    name: "attached".into(),
                    table: "cache".into(),
                    event: TriggerEvent::Delete,
                    timing: TriggerTiming::Before,
                    order: 0,
                    routine: "unused".into(),
                }),
                _ => candidate.tables.get_mut("cache").unwrap().storage = StoragePolicy::Durable,
            };
            assert!(
                matches!(expiry_compatible(&candidate), Err(Error::Unsupported(_))),
                "{kind}"
            );
        }
        let mut tx = db.begin(&admin).unwrap();
        let mut child = collection("child", StoragePolicy::MemoryOnly);
        child.foreign_keys.push(ForeignKey {
            on_delete: Default::default(),
            columns: vec!["id".into()],
            parent_table: "cache".into(),
            parent_columns: vec!["id".into()],
        });
        tx.create_table(child).unwrap();
        assert!(matches!(
            tx.commit("incompatible-schema"),
            Err(Error::Unsupported(_))
        ));
        assert!(db.begin(&admin).unwrap().table("child").is_err());
        let mut inner = db.inner.lock().unwrap();
        let mut next = (*inner.state).clone();
        next.sequence = u64::MAX;
        inner.state = Arc::new(next);
        let snapshot = inner.state.clone();
        let timestamp = inner.next_expiry.unwrap();
        assert_eq!(
            purge_expired(&mut inner, timestamp),
            Err(Error::StorageUnavailable)
        );
        assert!(Arc::ptr_eq(&inner.state, &snapshot));
        assert_eq!(inner.state.records.len().unwrap(), 1);
    }
    #[test]
    fn expiring_payloads_and_deadlines_never_enter_checkpoint_backup_or_recovery() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data");
        let key = [64; 32];
        let db = Database::open(&path, key).unwrap();
        let admin = setup(&db);
        let mut tx = db.begin(&admin).unwrap();
        tx.expire("cache", &vec![Value::Int(1)], Some(60_000))
            .unwrap();
        tx.commit("expire-memory").unwrap();
        assert!(deadline(&db, &admin).is_some());
        {
            let inner = db.inner.lock().unwrap();
            assert!(
                durable_state(&inner.state)
                    .records
                    .values()
                    .all(|record| record.unwrap().expires_unix_ms.is_none())
            );
            assert!(durable_state(&inner.state).records.is_empty());
        }
        db.checkpoint(&admin).unwrap();
        let backup = root.path().join("backup");
        db.backup(&admin, &backup).unwrap();
        let backup_db = Database::open(&backup, key).unwrap();
        let mut tx = backup_db.begin(&backup_db.admin_session("tenant")).unwrap();
        assert!(tx.get("cache", &vec![Value::Int(1)]).unwrap().is_none());
        drop(tx);
        drop(backup_db);
        drop(db);
        let reopened = Database::open(&path, key).unwrap();
        assert!(reopened.inner.lock().unwrap().next_expiry.is_none());
        assert!(
            reopened
                .begin(&reopened.admin_session("tenant"))
                .unwrap()
                .get("cache", &vec![Value::Int(1)])
                .unwrap()
                .is_none()
        );
    }
}
