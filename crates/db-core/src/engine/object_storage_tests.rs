use super::*;
use std::sync::atomic::AtomicUsize;

#[derive(Default)]
struct Backend {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    puts: AtomicUsize,
    fail_at: AtomicUsize,
    unknown: AtomicBool,
    hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl ObjectStorage for Backend {
    fn validate(&self, _: &StorageConnection) -> Result<()> {
        Ok(())
    }
    fn put(&self, _: &StorageConnection, object: &ObjectReference, bytes: &[u8]) -> Result<()> {
        let call = self.puts.fetch_add(1, Ordering::SeqCst) + 1;
        if call == self.fail_at.load(Ordering::SeqCst) {
            return Err(if self.unknown.load(Ordering::SeqCst) {
                Error::UploadUnknown
            } else {
                Error::StorageUnavailable
            });
        }
        let mut objects = self.objects.lock().unwrap();
        assert!(
            !objects.contains_key(&object.key),
            "objects must be immutable"
        );
        assert_eq!(object.sha256, <[u8; 32]>::from(Sha256::digest(bytes)));
        objects.insert(object.key.clone(), bytes.to_vec());
        drop(objects);
        if let Some(hook) = self.hook.lock().unwrap().take() {
            hook();
        }
        Ok(())
    }
    fn sign_get(&self, _: &StorageConnection, object: &ObjectReference) -> Result<String> {
        Ok(format!("https://private.example/{}?signed", object.key))
    }
    fn list(&self, _: &StorageConnection, prefix: &str) -> Result<Vec<String>> {
        Ok(self
            .objects
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }
    fn delete(&self, _: &StorageConnection, key: &str) -> Result<()> {
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }
}
fn connection() -> StorageConnection {
    StorageConnection {
        name: "files".into(),
        endpoint: "https://storage.example".into(),
        bucket: "private".into(),
        region: "us-east-1".into(),
        prefix: "db".into(),
        path_style: true,
        credential_alias: "FILES".into(),
        enabled: true,
    }
}
fn fixture() -> (tempfile::TempDir, Database, Arc<Backend>) {
    let directory = tempfile::tempdir().unwrap();
    let backend = Arc::new(Backend::default());
    let db = Database::open(directory.path(), [33; 32])
        .unwrap()
        .with_object_storage(backend.clone());
    let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
    tx.save_storage_connection(connection()).unwrap();
    for name in ["inline", "remote"] {
        tx.create_table(Table::new(
            name,
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "file".into(),
                    data_type: DataType::ObjectStorage {
                        connection: (name == "remote").then(|| "files".into()),
                    },
                    nullable: true,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    }
    tx.commit("setup").unwrap();
    (directory, db, backend)
}
fn row(id: i64, bytes: &[u8]) -> Row {
    BTreeMap::from([
        ("id".into(), Value::Int(id)),
        ("file".into(), Value::Bytes(bytes.into())),
    ])
}
fn begin(db: &Database) -> Transaction {
    db.begin(&db.admin_session("tenant")).unwrap()
}
fn value(db: &Database, table: &str, id: i64) -> Value {
    begin(db)
        .get(table, &vec![Value::Int(id)])
        .unwrap()
        .unwrap()
        .values()["file"]
        .clone()
}

#[test]
fn files_inline_remote_reopen_and_private_access() {
    let (directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"remote bytes")).unwrap();
    tx.insert("inline", row(1, b"inline bytes")).unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 0);
    assert!(matches!(
        tx.file_access("remote", &vec![Value::Int(1)], "file"),
        Err(Error::Denied)
    ));
    // A failed statement needs an explicit savepoint rollback; start a new transaction.
    tx.rollback().unwrap();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"remote bytes")).unwrap();
    tx.insert("inline", row(1, b"inline bytes")).unwrap();
    tx.commit("files").unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        value(&db, "inline", 1),
        Value::File(FileValue::Inline(b"inline bytes".to_vec()))
    );
    let stored = value(&db, "remote", 1);
    let access = begin(&db)
        .file_access("remote", &vec![Value::Int(1)], "file")
        .unwrap();
    assert!(
        matches!(access, FileAccess::SignedUrl { expires_unix, .. } if expires_unix >= now() + 299 && expires_unix <= now() + 300)
    );
    assert_eq!(
        db.status(&db.admin_session("tenant"))
            .unwrap()
            .experimental_format,
        4
    );
    drop(db);
    let db = Database::open(directory.path(), [33; 32])
        .unwrap()
        .with_object_storage(backend.clone());
    assert_eq!(value(&db, "remote", 1), stored);
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        begin(&db).storage_connections().unwrap(),
        vec![connection()]
    );
}

#[test]
fn upload_failure_preserves_old_row_and_multi_file_commit_is_atomic() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"old")).unwrap();
    tx.commit("old").unwrap();
    let old = value(&db, "remote", 1);
    backend.fail_at.store(3, Ordering::SeqCst);
    let mut tx = begin(&db);
    tx.put("remote", row(1, b"replacement")).unwrap();
    tx.insert("remote", row(2, b"second")).unwrap();
    assert_eq!(tx.commit("failed"), Err(Error::StorageUnavailable));
    assert_eq!(value(&db, "remote", 1), old);
    assert!(
        begin(&db)
            .get("remote", &vec![Value::Int(2)])
            .unwrap()
            .is_none()
    );
    assert_eq!(
        backend.objects.lock().unwrap().len(),
        2,
        "one orphan survives a partial upload"
    );
    assert!(
        db.lookup_receipt(&db.admin_session("tenant"), "failed")
            .unwrap()
            .is_none()
    );
}

#[test]
fn rollback_savepoint_delete_and_superseded_files_never_upload() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"rollback")).unwrap();
    tx.rollback().unwrap();
    let mut tx = begin(&db);
    let point = tx.savepoint();
    tx.insert("remote", row(1, b"savepoint")).unwrap();
    tx.rollback_to(point).unwrap();
    tx.insert("remote", row(1, b"deleted")).unwrap();
    tx.delete("remote", &vec![Value::Int(1)]).unwrap();
    tx.insert("remote", row(2, b"superseded")).unwrap();
    tx.put("remote", row(2, b"final")).unwrap();
    tx.commit("final-only").unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.objects.lock().unwrap().values().next().unwrap(),
        b"final"
    );
}

#[test]
fn conflicts_configuration_changes_and_receipt_replay_precede_uploads() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"first")).unwrap();
    tx.commit("same").unwrap();
    let mut tx = begin(&db);
    tx.put("remote", row(1, b"first")).unwrap();
    tx.commit("same").unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
    let mut stale = begin(&db);
    stale.put("remote", row(1, b"stale")).unwrap();
    let mut other = begin(&db);
    other.put("remote", row(1, b"new")).unwrap();
    other.commit("new").unwrap();
    assert_eq!(stale.commit("conflict"), Err(Error::Conflict));
    let mut pending = begin(&db);
    pending.insert("remote", row(2, b"disabled")).unwrap();
    let mut config = begin(&db);
    let mut disabled = connection();
    disabled.enabled = false;
    config.save_storage_connection(disabled).unwrap();
    config.commit("disable").unwrap();
    assert_eq!(pending.commit("changed"), Err(Error::Conflict));
    let mut tx = begin(&db);
    assert_eq!(
        tx.insert("remote", row(2, b"no fallback")),
        Err(Error::StorageUnavailable)
    );
    assert_eq!(backend.puts.load(Ordering::SeqCst), 2);
}

#[test]
fn unknown_upload_stops_writes_without_publishing_record() {
    let (_directory, db, backend) = fixture();
    backend.fail_at.store(1, Ordering::SeqCst);
    backend.unknown.store(true, Ordering::SeqCst);
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"unknown")).unwrap();
    assert_eq!(tx.commit("unknown"), Err(Error::UploadUnknown));
    assert!(matches!(
        db.begin(&db.admin_session("tenant")),
        Err(Error::StorageUnavailable)
    ));
    let inner = db.inner.lock().unwrap();
    assert!(inner.state.records.is_empty());
}

#[test]
fn forged_handles_tenant_denial_provenance_and_limits_do_not_upload() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"secret")).unwrap();
    tx.commit("secret").unwrap();
    let remote = value(&db, "remote", 1);
    let mut forged = row(2, b"");
    forged.insert("file".into(), remote);
    assert_eq!(begin(&db).insert("remote", forged), Err(Error::Denied));
    let mut outsider = db.begin(&db.session("untrusted", "tenant")).unwrap();
    assert_eq!(
        outsider.insert("remote", row(2, b"denied")),
        Err(Error::Denied)
    );
    let mut cross_tenant = db.begin(&db.admin_session("other")).unwrap();
    assert!(
        cross_tenant
            .get("remote", &vec![Value::Int(1)])
            .unwrap()
            .is_none()
    );
    let mut labeled = LabeledRow::input(row(2, b"volatile"));
    labeled.provenance = Provenance::Volatile;
    assert_eq!(
        begin(&db).insert_labeled("remote", labeled),
        Err(Error::VolatilePersistence)
    );
    assert_eq!(
        begin(&db).insert("remote", row(2, &vec![0; MAX_FILE_BYTES + 1])),
        Err(Error::ResourceLimit("file bytes".into()))
    );
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
}

#[test]
fn cleanup_protects_snapshots_and_requires_fresh_preview_and_backup_confirmation() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"old")).unwrap();
    tx.commit("old").unwrap();
    let snapshot = begin(&db);
    let mut tx = begin(&db);
    tx.put("remote", row(1, b"new")).unwrap();
    tx.commit("new").unwrap();
    assert!(
        begin(&db)
            .preview_storage_cleanup("files")
            .unwrap()
            .objects
            .is_empty()
    );
    drop(snapshot);
    let tx = begin(&db);
    let preview = tx.preview_storage_cleanup("files").unwrap();
    assert_eq!(preview.objects.len(), 1);
    assert_eq!(
        tx.apply_storage_cleanup(&preview, false),
        Err(Error::Denied)
    );
    tx.apply_storage_cleanup(&preview, true).unwrap();
    assert_eq!(backend.objects.lock().unwrap().len(), 1);
    assert_eq!(
        tx.apply_storage_cleanup(&preview, true),
        Err(Error::Conflict)
    );
    assert_eq!(
        begin(&db).remove_storage_connection("files"),
        Err(Error::Constraint)
    );
}

#[test]
fn null_unbinding_and_connection_immutability_preserve_existing_files() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"remote")).unwrap();
    tx.commit("remote").unwrap();
    let old = value(&db, "remote", 1);
    let mut tx = begin(&db);
    tx.bind_storage_connection("remote", "file", None).unwrap();
    tx.commit("unbind").unwrap();
    assert_eq!(value(&db, "remote", 1), old);
    let mut tx = begin(&db);
    tx.insert("remote", row(2, b"inline")).unwrap();
    tx.patch_labeled(
        "remote",
        &vec![Value::Int(1)],
        LabeledRow::input(BTreeMap::from([("file".into(), Value::Null)])),
    )
    .unwrap();
    tx.commit("inline-null").unwrap();
    assert_eq!(value(&db, "remote", 1), Value::Null);
    assert!(matches!(
        value(&db, "remote", 2),
        Value::File(FileValue::Inline(_))
    ));
    let mut changed = connection();
    changed.bucket = "different".into();
    assert!(matches!(
        begin(&db).save_storage_connection(changed),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
}

#[test]
fn trigger_writes_use_the_same_pending_upload_and_commit_boundary() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.register_routine(Routine {
        name: "attach".into(),
        params: vec![],
        param_types: vec![],
        return_type: None,
        read_only: false,
        body: vec![Instruction::Insert {
            table: "remote".into(),
            fields: BTreeMap::from([
                ("id".into(), Expr::Literal(Value::Int(1))),
                (
                    "file".into(),
                    Expr::Literal(Value::Bytes(b"trigger".to_vec())),
                ),
            ]),
        }],
    })
    .unwrap();
    tx.register_trigger(Trigger {
        name: "attachment".into(),
        table: "inline".into(),
        event: TriggerEvent::Insert,
        timing: TriggerTiming::After,
        order: 0,
        routine: "attach".into(),
    })
    .unwrap();
    tx.commit("trigger-schema").unwrap();
    let mut tx = begin(&db);
    tx.insert("inline", row(1, b"parent")).unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 0);
    tx.commit("trigger").unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.objects.lock().unwrap().values().next().unwrap(),
        b"trigger"
    );
}

#[test]
fn authorization_and_configuration_are_revalidated_after_external_io() {
    let (_directory, db, backend) = fixture();
    let valid = Arc::new(AtomicBool::new(true));
    let validity = valid.clone();
    let session = db
        .admin_session("tenant")
        .with_revalidator(move || validity.load(Ordering::SeqCst));
    let mut tx = db.begin(&session).unwrap();
    tx.insert("remote", row(1, b"revoked")).unwrap();
    *backend.hook.lock().unwrap() = Some(Box::new(move || valid.store(false, Ordering::SeqCst)));
    assert_eq!(tx.commit("revoked"), Err(Error::Denied));
    assert!(
        begin(&db)
            .get("remote", &vec![Value::Int(1)])
            .unwrap()
            .is_none()
    );
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"changed")).unwrap();
    let database = db.clone();
    *backend.hook.lock().unwrap() = Some(Box::new(move || {
        let mut tx = begin(&database);
        let mut config = connection();
        config.enabled = false;
        tx.save_storage_connection(config).unwrap();
        tx.commit("changed-during-upload").unwrap();
    }));
    assert_eq!(tx.commit("catalog-conflict"), Err(Error::Conflict));
    assert!(
        begin(&db)
            .get("remote", &vec![Value::Int(1)])
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_synced_commit_with_lost_outcome_recovers_without_reupload() {
    let (directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"durable")).unwrap();
    db.inject_storage_fault(Some(storage::FaultPoint::AfterSync))
        .unwrap();
    assert_eq!(tx.commit("lost-commit"), Err(Error::CommitUnknown));
    drop(db);
    let db = Database::open(directory.path(), [33; 32])
        .unwrap()
        .with_object_storage(backend.clone());
    assert!(matches!(
        value(&db, "remote", 1),
        Value::File(FileValue::Remote(_))
    ));
    assert!(
        db.lookup_receipt(&db.admin_session("tenant"), "lost-commit")
            .unwrap()
            .is_some()
    );
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
}

#[test]
fn file_keys_indexes_and_nested_types_are_rejected_and_memory_files_do_not_upload() {
    let (_directory, db, backend) = fixture();
    let column = Column {
        name: "file".into(),
        data_type: DataType::ObjectStorage { connection: None },
        nullable: false,
    };
    let mut tx = begin(&db);
    assert!(
        tx.create_table(Table::new(
            "bad_key",
            vec![column.clone()],
            vec!["file".into()],
            StoragePolicy::Durable
        ))
        .is_err()
    );
    assert!(
        begin(&db)
            .register_type(
                "nested",
                DataType::Array(Box::new(column.data_type.clone()))
            )
            .is_err()
    );
    let mut tx = begin(&db);
    let mut memory = tx.table("inline").unwrap();
    memory.name = "volatile_files".into();
    memory.id = 0;
    memory.storage = StoragePolicy::MemoryOnly;
    tx.create_table(memory).unwrap();
    tx.commit("memory-schema").unwrap();
    let mut tx = begin(&db);
    tx.insert("volatile_files", row(1, b"volatile bytes"))
        .unwrap();
    tx.commit("volatile").unwrap();
    assert_eq!(
        begin(&db).bind_storage_connection("volatile_files", "file", Some("files".into())),
        Err(Error::VolatilePersistence)
    );
    assert!(matches!(
        db.start_copy(&db.admin_session("tenant"), "volatile_files", "remote", 1),
        Err(Error::Denied)
    ));
    assert_eq!(backend.puts.load(Ordering::SeqCst), 0);
    let mut tx = begin(&db);
    tx.grant(
        "bootstrap",
        "tenant",
        "volatile_files",
        AccessPolicy {
            read: true,
            export_volatile: true,
            ..AccessPolicy::default()
        },
    )
    .unwrap();
    tx.commit("authorize-export").unwrap();
    let mut copy = db
        .start_copy(&db.admin_session("tenant"), "volatile_files", "remote", 1)
        .unwrap();
    assert!(copy.next_chunk("copy-file").unwrap().complete);
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
    assert!(matches!(
        value(&db, "remote", 1),
        Value::File(FileValue::Remote(_))
    ));
}

#[test]
fn denied_file_fields_cannot_mint_download_urls() {
    let (_directory, db, _backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"private")).unwrap();
    tx.grant(
        "reader",
        "tenant",
        "remote",
        AccessPolicy {
            read: true,
            denied_fields: BTreeSet::from(["file".into()]),
            ..AccessPolicy::default()
        },
    )
    .unwrap();
    tx.commit("restricted").unwrap();
    let mut tx = db.begin(&db.session("reader", "tenant")).unwrap();
    assert!(matches!(
        tx.file_access("remote", &vec![Value::Int(1)], "file"),
        Err(Error::Denied)
    ));
}

#[test]
fn enabling_a_connection_does_not_migrate_unchanged_inline_values() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    tx.insert("inline", row(1, b"stay inline")).unwrap();
    tx.commit("inline").unwrap();
    let mut tx = begin(&db);
    tx.bind_storage_connection("inline", "file", Some("files".into()))
        .unwrap();
    tx.commit("bind").unwrap();
    let mut tx = begin(&db);
    tx.patch_labeled("inline", &vec![Value::Int(1)], LabeledRow::default())
        .unwrap();
    tx.commit("unchanged").unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 0);
    assert!(matches!(
        value(&db, "inline", 1),
        Value::File(FileValue::Inline(_))
    ));
    let mut tx = begin(&db);
    tx.put("inline", row(1, b"explicit replacement")).unwrap();
    tx.commit("replace").unwrap();
    assert_eq!(backend.puts.load(Ordering::SeqCst), 1);
}

#[test]
fn a_client_cannot_retarget_a_pending_handle_to_another_connection() {
    let (_directory, db, backend) = fixture();
    let mut tx = begin(&db);
    let mut second = connection();
    second.name = "second".into();
    second.prefix = "second-prefix".into();
    tx.save_storage_connection(second).unwrap();
    let mut table = tx.table("remote").unwrap();
    table.name = "second_files".into();
    table.id = 0;
    table.columns[1].data_type = DataType::ObjectStorage {
        connection: Some("second".into()),
    };
    tx.create_table(table).unwrap();
    tx.commit("second-schema").unwrap();
    let mut tx = begin(&db);
    tx.insert("remote", row(1, b"staged")).unwrap();
    let Value::File(FileValue::Remote(mut object)) = tx
        .get("remote", &vec![Value::Int(1)])
        .unwrap()
        .unwrap()
        .values()["file"]
        .clone()
    else {
        panic!("remote file");
    };
    object.connection = "second".into();
    let mut forged = row(1, b"");
    forged.insert("file".into(), Value::File(FileValue::Remote(object)));
    assert_eq!(tx.insert("second_files", forged), Err(Error::Denied));
    assert_eq!(backend.puts.load(Ordering::SeqCst), 0);
}
