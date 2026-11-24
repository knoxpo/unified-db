//! Live metadata projections. They contain no user records and never acquire a Store.
use super::*;

impl Database {
    pub(super) fn require_writable(&self) -> Result<()> {
        if self.read_only {
            Err(Error::Unsupported("system catalog is read-only".into()))
        } else {
            Ok(())
        }
    }

    /// Trusted host entry point. Each source catalog is an independently pinned snapshot.
    /// The projection carries metadata as rows, never as grants authorizing this database.
    pub fn system_catalog(
        &self,
        session: &Session,
        sources: Vec<(String, AdminCatalog)>,
        principals: Vec<SystemPrincipal>,
    ) -> Result<Database> {
        self.admin(session)?;
        if sources.len() > 32 || principals.len() > 4096 {
            return Err(Error::ResourceLimit(
                "system catalog source metadata".into(),
            ));
        }
        let mut database = Database::memory()?.with_limits(self.limits.clone());
        let owner = database.administrative_session(session.principal(), session.tenant());
        let mut tx = database.begin(&owner)?;
        let names = [
            "databases",
            "namespaces",
            "collections",
            "columns",
            "indexes",
            "routines",
            "triggers",
            "roles",
            "memberships",
            "policies",
            "principals",
            "tenants",
            "authentication",
            "json_schemas",
            "named_types",
        ];
        for name in names {
            tx.create_table(Table::new(
                name,
                vec![
                    Column {
                        name: "id".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    },
                    Column {
                        name: "database".into(),
                        data_type: DataType::Text,
                        nullable: true,
                    },
                    Column {
                        name: "tenant".into(),
                        data_type: DataType::Text,
                        nullable: true,
                    },
                    Column {
                        name: "name".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    },
                    Column {
                        name: "definition".into(),
                        data_type: DataType::Json { schema: None },
                        nullable: false,
                    },
                ],
                vec!["id".into()],
                StoragePolicy::MemoryOnly,
            ))?;
        }
        tx.commit("system-catalog-schema")?;
        let mut tx = database.begin(&owner)?;
        let mut number = 0u64;
        add(
            &mut tx,
            &mut number,
            "databases",
            Some("unified"),
            None,
            "unified",
            &serde_json::json!({"system":true,"read_only":true,"persistent":false}),
        )?;
        let mut tenants = BTreeSet::new();
        let mut identities = BTreeMap::new();
        let mut certificate_counts = BTreeMap::<(String, String), (usize, usize)>::new();
        for principal in principals {
            tenants.insert(principal.tenant.clone());
            let counts = certificate_counts
                .entry((principal.tenant, principal.principal))
                .or_default();
            if principal.administrator {
                counts.0 += 1;
            } else {
                counts.1 += 1;
            }
        }
        for (identity, (administrative, ordinary)) in certificate_counts {
            identities.insert(
                identity,
                serde_json::json!({
                    "source": "host certificate mapping", "administrator_certificate_count": administrative,
                    "ordinary_certificate_count": ordinary,
                    "authentication": "mTLS", "host_controlled": true
                }),
            );
        }
        for (name, catalog) in sources {
            for (type_name, definition) in &catalog.named_types {
                add(
                    &mut tx,
                    &mut number,
                    "named_types",
                    Some(&name),
                    None,
                    type_name,
                    definition,
                )?;
            }
            for (schema_name, versions) in &catalog.schemas {
                add(
                    &mut tx,
                    &mut number,
                    "json_schemas",
                    Some(&name),
                    None,
                    schema_name,
                    versions,
                )?;
            }
            add(
                &mut tx,
                &mut number,
                "databases",
                Some(&name),
                None,
                &name,
                &serde_json::json!({"catalog_epoch": catalog.catalog_epoch, "security_epoch": catalog.security_epoch,
                "snapshot_scope": "one database; independent stores are not globally atomic"}),
            )?;
            for namespace in &catalog.namespaces {
                add(
                    &mut tx,
                    &mut number,
                    "namespaces",
                    Some(&name),
                    None,
                    namespace,
                    &serde_json::json!({}),
                )?;
            }
            for table in &catalog.tables {
                // Schemas only: no records, keys, record counts, or volatile payloads are inspected.
                add(
                    &mut tx,
                    &mut number,
                    "collections",
                    Some(&name),
                    None,
                    &table.name,
                    table,
                )?;
                for column in &table.columns {
                    add(
                        &mut tx,
                        &mut number,
                        "columns",
                        Some(&name),
                        None,
                        &format!("{}.{}", table.name, column.name),
                        column,
                    )?;
                }
                for (kind, definitions) in [
                    ("ordered", serde_json::to_value(&table.indexes)),
                    ("json_path", serde_json::to_value(&table.json_indexes)),
                    ("full_text", serde_json::to_value(&table.search)),
                ] {
                    let definitions = definitions.map_err(|_| Error::Corruption)?;
                    for definition in definitions.as_array().ok_or(Error::Corruption)? {
                        add(
                            &mut tx,
                            &mut number,
                            "indexes",
                            Some(&name),
                            None,
                            &table.name,
                            &serde_json::json!({"kind": kind, "definition": definition}),
                        )?;
                    }
                }
            }
            for routine in &catalog.routines {
                add(
                    &mut tx,
                    &mut number,
                    "routines",
                    Some(&name),
                    None,
                    &routine.name,
                    routine,
                )?;
            }
            for trigger in &catalog.triggers {
                add(
                    &mut tx,
                    &mut number,
                    "triggers",
                    Some(&name),
                    None,
                    &trigger.name,
                    trigger,
                )?;
            }
            for role in &catalog.roles {
                tenants.insert(role.tenant.clone());
                add(
                    &mut tx,
                    &mut number,
                    "roles",
                    Some(&name),
                    Some(&role.tenant),
                    &role.name,
                    role,
                )?;
                for (resource, policy) in &role.grants {
                    add(
                        &mut tx,
                        &mut number,
                        "policies",
                        Some(&name),
                        Some(&role.tenant),
                        resource,
                        &serde_json::json!({"subject_kind":"role", "subject":role.name, "policy":policy}),
                    )?;
                }
            }
            for membership in &catalog.memberships {
                tenants.insert(membership.tenant.clone());
                identities
                    .entry((membership.tenant.clone(), membership.principal.clone()))
                    .or_insert(
                        serde_json::json!({"source":"catalog reference", "host_controlled":true}),
                    );
                add(
                    &mut tx,
                    &mut number,
                    "memberships",
                    Some(&name),
                    Some(&membership.tenant),
                    &membership.principal,
                    membership,
                )?;
            }
            for grant in &catalog.grants {
                tenants.insert(grant.tenant.clone());
                identities
                    .entry((grant.tenant.clone(), grant.principal.clone()))
                    .or_insert(
                        serde_json::json!({"source":"catalog reference", "host_controlled":true}),
                    );
                add(
                    &mut tx,
                    &mut number,
                    "policies",
                    Some(&name),
                    Some(&grant.tenant),
                    &grant.resource,
                    grant,
                )?;
            }
        }
        for ((tenant, principal), definition) in identities {
            add(
                &mut tx,
                &mut number,
                "principals",
                None,
                Some(&tenant),
                &principal,
                &definition,
            )?;
        }
        for tenant in tenants {
            add(
                &mut tx,
                &mut number,
                "tenants",
                None,
                Some(&tenant),
                &tenant,
                &serde_json::json!({"source":"host mappings and catalog references"}),
            )?;
        }
        add(
            &mut tx,
            &mut number,
            "authentication",
            None,
            None,
            "mTLS",
            &serde_json::json!({"host_controlled":true,"password_accounts":false,
            "description":"Certificate identities and root administrator authority are configured on the host."}),
        )?;
        tx.working.access = build_access(&tx.working)?;
        tx.working.text_stats = build_text_stats(&tx.working)?;
        tx.working.totals = build_totals(&tx.working)?;
        tx.validate_all_constraints()?;
        tx.commit("system-catalog-build")?;
        database.read_only = true;
        Ok(database)
    }
}

fn add(
    tx: &mut Transaction,
    number: &mut u64,
    table: &str,
    database: Option<&str>,
    tenant: Option<&str>,
    name: &str,
    definition: &impl Serialize,
) -> Result<()> {
    *number += 1;
    if *number > 20_000 {
        return Err(Error::ResourceLimit("system catalog rows".into()));
    }
    let definition = serde_json::to_value(definition).map_err(|_| Error::Corruption)?;
    let row = BTreeMap::from([
        ("id".into(), Value::Text(number.to_string())),
        (
            "database".into(),
            database.map_or(Value::Null, |v| Value::Text(v.into())),
        ),
        (
            "tenant".into(),
            tenant.map_or(Value::Null, |v| Value::Text(v.into())),
        ),
        ("name".into(), Value::Text(name.into())),
        ("definition".into(), Value::Json(definition)),
    ]);
    // Trusted initialization only: avoid a full snapshot clone for each projected row.
    // Reuse canonical validation, key encoding, derived structures and final commit budgets.
    tx.charge(1)?;
    let definition = tx.table(table)?;
    definition.validate(&row)?;
    let key = definition.key(&row)?;
    let identity = record_key(&definition, tx.tenant(), &key)?;
    let record = StoredRow {
        table: table.into(),
        tenant: tx.tenant().into(),
        key,
        derived: derive(&definition, &row)?,
        row: row.into(),
        version: tx.snapshot.sequence + 1,
        revision: random_id()?,
        expires_unix_ms: None,
    };
    tx.bytes = tx
        .bytes
        .checked_add(encode(&record)?.len())
        .ok_or_else(|| Error::ResourceLimit("system catalog bytes".into()))?;
    if tx.bytes > tx.database.limits.transaction_bytes {
        return Err(Error::ResourceLimit("system catalog bytes".into()));
    }
    tx.durable_effect(Provenance::Volatile, StoragePolicy::MemoryOnly)?;
    if tx
        .working
        .records
        .insert(identity.clone(), Arc::new(record))?
        .is_some()
    {
        return Err(Error::Constraint);
    }
    tx.writes.insert(identity);
    tx.write_tables.insert(table.into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_bulk_projection_preserves_certificate_scoped_authority_and_database_scope() {
        let source = Database::memory().unwrap();
        let admin = source.admin_session("tenant");
        let catalog = AdminCatalog {
            tables: (0..1000)
                .map(|n| {
                    Table::new(
                        format!("table_{n}"),
                        vec![Column {
                            name: "id".into(),
                            data_type: DataType::Text,
                            nullable: false,
                        }],
                        vec!["id".into()],
                        StoragePolicy::MemoryOnly,
                    )
                })
                .collect(),
            ..AdminCatalog::default()
        };
        let sealed = source
            .system_catalog(
                &admin,
                vec![("one".into(), catalog.clone()), ("two".into(), catalog)],
                vec![
                    SystemPrincipal {
                        principal: "same".into(),
                        tenant: "tenant".into(),
                        administrator: true,
                    },
                    SystemPrincipal {
                        principal: "same".into(),
                        tenant: "tenant".into(),
                        administrator: false,
                    },
                ],
            )
            .unwrap();
        sealed.check_integrity().unwrap();
        let mut tx = sealed.begin(&sealed.admin_session("tenant")).unwrap();
        assert_eq!(tx.scan("collections").unwrap().rows.len(), 2000);
        let users = tx.scan("principals").unwrap();
        assert_eq!(users.rows.len(), 1);
        let Value::Json(definition) = users.rows[0].values()["definition"].clone() else {
            panic!()
        };
        assert_eq!(definition["administrator_certificate_count"], 1);
        assert_eq!(definition["ordinary_certificate_count"], 1);
        assert!(sealed.inner.lock().unwrap().state.grants.is_empty());
        let limited = Database::memory().unwrap().with_limits(Limits {
            transaction_bytes: 128,
            ..Limits::default()
        });
        assert!(matches!(
            limited.system_catalog(&limited.admin_session("tenant"), vec![], vec![]),
            Err(Error::ResourceLimit(_))
        ));
    }
    #[test]
    fn sealed_catalog_cannot_authorize_or_publish_writes() {
        let source = Database::memory().unwrap();
        let admin = source.admin_session("a");
        let catalog = source.begin(&admin).unwrap().admin_catalog().unwrap();
        assert!(
            source
                .system_catalog(&source.session("user", "a"), vec![], vec![])
                .is_err()
        );
        let sealed = source
            .system_catalog(
                &admin,
                vec![("default".into(), catalog)],
                vec![SystemPrincipal {
                    principal: "root".into(),
                    tenant: "b".into(),
                    administrator: true,
                }],
            )
            .unwrap();
        let owner = sealed.admin_session("a");
        let mut read = sealed.begin(&owner).unwrap();
        assert_eq!(read.scan("principals").unwrap().rows.len(), 1);
        assert!(
            sealed
                .begin(&owner)
                .unwrap()
                .delete("principals", &vec![Value::Text("1".into())])
                .is_err()
        );
        assert!(
            sealed
                .begin(&owner)
                .unwrap()
                .create_namespace("evil")
                .is_err()
        );
        assert!(
            sealed
                .begin(&owner)
                .unwrap()
                .change_role(RoleChange::Save(Role {
                    tenant: "a".into(),
                    name: "evil".into(),
                    ..Role::default()
                }))
                .is_err()
        );
        assert!(
            sealed
                .begin(&owner)
                .unwrap()
                .commit("no-publication")
                .is_err()
        );
        assert!(sealed.checkpoint(&owner).is_err());
        assert!(
            sealed
                .backup(&owner, Path::new("/tmp/never-system-backup"))
                .is_err()
        );
        assert_eq!(sealed.status(&owner).unwrap().sequence, 2);
        assert_eq!(source.status(&admin).unwrap().sequence, 0);
        assert!(sealed.inner.lock().unwrap().store.is_none());
    }
}
