use super::*;

#[derive(Clone)]
pub(super) struct PendingFile {
    object: ObjectReference,
    bytes: Arc<Vec<u8>>,
}

pub(super) fn format_version(state: &State) -> u16 {
    if state.object_namespace.is_some()
        || !state.storage_connections.is_empty()
        || state
            .named_types
            .values()
            .any(|t| matches!(t, DataType::ObjectStorage { .. }))
        || state.tables.values().any(|t| {
            t.columns
                .iter()
                .any(|c| matches!(c.data_type, DataType::ObjectStorage { .. }))
        })
    {
        4
    } else {
        3
    }
}

impl Database {
    /// Install the trusted transport before handing database clones to adapters.
    pub fn with_object_storage(mut self, storage: Arc<dyn ObjectStorage>) -> Self {
        self.object_storage = Some(storage);
        self
    }
}

impl Transaction {
    pub(super) fn validate_final_files(&self) -> Result<()> {
        for key in &self.writes {
            let Some(row) = self.working.records.get(key)? else {
                continue;
            };
            for value in row.row.values() {
                if let Value::File(FileValue::Remote(object)) = value {
                    let retained = self
                        .snapshot
                        .records
                        .get(key)?
                        .is_some_and(|old| old.row.values().any(|old| old == value));
                    let pending = self
                        .pending_files
                        .get(&object.key)
                        .is_some_and(|pending| &pending.object == object.as_ref());
                    if !retained && !pending {
                        return Err(Error::Denied);
                    }
                }
            }
        }
        Ok(())
    }
    pub fn storage_connections(&self) -> Result<Vec<StorageConnection>> {
        self.require_management()?;
        self.working
            .storage_connections
            .iter()
            .filter_map(|(id, value)| match decode_scope(id) {
                Ok((_, tenant)) if tenant == self.session.tenant => Some(Ok(value.clone())),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    pub fn validate_storage_connection(&self, connection: &StorageConnection) -> Result<()> {
        self.require_management()?;
        connection.validate()?;
        self.database
            .object_storage
            .as_ref()
            .ok_or_else(|| Error::Unsupported("object storage transport is not installed".into()))?
            .validate(connection)
    }

    pub fn save_storage_connection(&mut self, connection: StorageConnection) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            connection.validate()?;
            let id = scope(&connection.name, &tx.session.tenant);
            if let Some(old) = tx.working.storage_connections.get(&id) {
                let mut expected = old.clone();
                expected.enabled = connection.enabled;
                expected.credential_alias = connection.credential_alias.clone();
                if expected != connection {
                    return Err(Error::Unsupported(
                        "storage locations are immutable; create a new connection".into(),
                    ));
                }
            }
            if !tx.working.storage_connections.contains_key(&id)
                && tx.working.storage_connections.len() >= 1024
            {
                return Err(Error::ResourceLimit("storage connections".into()));
            }
            tx.working.storage_connections.insert(id, connection);
            if tx.working.object_namespace.is_none() {
                tx.working.object_namespace = Some(random_id()?);
            }
            tx.metadata = true;
            Ok(())
        })
    }

    pub fn remove_storage_connection(&mut self, name: &str) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let snapshots = tx.database.inner.lock().map_err(|_| Error::StorageUnavailable)?.snapshots.clone();
            let refers = |row: &StoredRow| row.tenant == tx.session.tenant && row.row.values().any(|value| matches!(value, Value::File(FileValue::Remote(object)) if object.connection == name));
            for state in snapshots.iter().filter_map(std::sync::Weak::upgrade) {
                for row in state.records.values() {
                    if refers(&*row?) { return Err(Error::Constraint); }
                }
            }
            for r in tx.working.records.values() {
                if refers(&*r?) { return Err(Error::Constraint); }
            }
            if tx.working.tables.values().any(|t| t.columns.iter().any(|c| matches!(&c.data_type, DataType::ObjectStorage { connection: Some(n) } if n == name)))
            {
                return Err(Error::Constraint);
            }
            tx.working.storage_connections.remove(&scope(name, &tx.session.tenant)).ok_or(Error::NotFound)?;
            tx.metadata = true;
            Ok(())
        })
    }

    pub fn bind_storage_connection(
        &mut self,
        table: &str,
        field: &str,
        connection: Option<String>,
    ) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            if let Some(name) = &connection {
                tx.file_connection(name)?;
            }
            let table = tx.table(table)?;
            if connection.is_some() && table.storage == StoragePolicy::MemoryOnly {
                return Err(Error::VolatilePersistence);
            }
            let mut changed = table.clone();
            let column = changed
                .columns
                .iter_mut()
                .find(|c| c.name == field)
                .ok_or(Error::NotFound)?;
            if !matches!(column.data_type, DataType::ObjectStorage { .. }) {
                return Err(Error::Validation("expected object-storage field".into()));
            }
            column.data_type = DataType::ObjectStorage { connection };
            tx.working.tables.insert(changed.name.clone(), changed);
            tx.metadata = true;
            Ok(())
        })
    }

    fn file_connection(&self, name: &str) -> Result<StorageConnection> {
        let connection = self.stored_file_connection(name)?;
        if !connection.enabled {
            return Err(Error::StorageUnavailable);
        }
        Ok(connection)
    }

    fn stored_file_connection(&self, name: &str) -> Result<StorageConnection> {
        self.working
            .storage_connections
            .get(&scope(name, &self.session.tenant))
            .cloned()
            .ok_or(Error::StorageUnavailable)
    }

    pub(super) fn prepare_files(
        &mut self,
        table: &Table,
        row: &mut LabeledRow,
        old: Option<&StoredRow>,
    ) -> Result<()> {
        for column in &table.columns {
            let DataType::ObjectStorage { connection } = &column.data_type else {
                continue;
            };
            let Some(datum) = row.fields.get(&column.name).cloned() else {
                continue;
            };
            if matches!(datum.value(), Value::File(FileValue::Inline(_)))
                && old.is_some_and(|row| row.row.get(&column.name) == Some(datum.value()))
            {
                continue;
            }
            let bytes = match datum.value() {
                Value::Null => continue,
                Value::Bytes(bytes) | Value::File(FileValue::Inline(bytes)) => bytes,
                Value::File(FileValue::Remote(object)) => {
                    let retained =
                        old.is_some_and(|r| r.row.get(&column.name) == Some(datum.value()));
                    let pending = self.pending_files.get(&object.key).is_some_and(|pending| {
                        &pending.object == object.as_ref()
                            && connection.as_ref() == Some(&object.connection)
                    });
                    if !retained && !pending {
                        return Err(Error::Denied);
                    }
                    continue;
                }
                _ => return Err(Error::Validation("expected file bytes".into())),
            };
            if bytes.len() > MAX_FILE_BYTES {
                return Err(Error::ResourceLimit("file bytes".into()));
            }
            let value = if let Some(name) = connection {
                if table.storage != StoragePolicy::Durable {
                    return Err(Error::VolatilePersistence);
                }
                self.durable_effect(
                    row.provenance().union(datum.provenance()),
                    StoragePolicy::Durable,
                )?;
                let config = self.file_connection(name)?;
                if self.database.object_storage.is_none() {
                    return Err(Error::StorageUnavailable);
                }
                let total = self
                    .pending_files
                    .values()
                    .fold(bytes.len(), |n, v| n.saturating_add(v.bytes.len()));
                if total.saturating_add(self.bytes) > self.database.limits.transaction_bytes {
                    return Err(Error::ResourceLimit("pending file bytes".into()));
                }
                let object = ObjectReference {
                    connection: name.clone(),
                    tenant: self.session.tenant.clone(),
                    key: format!(
                        "{}{}/{}",
                        self.file_prefix(&config)?,
                        hex(&random_id()?),
                        hex(&Sha256::digest(bytes))
                    ),
                    sha256: Sha256::digest(bytes).into(),
                    byte_length: bytes.len() as u64,
                    content_type: "application/octet-stream".into(),
                };
                self.pending_files.insert(
                    object.key.clone(),
                    PendingFile {
                        object: object.clone(),
                        bytes: Arc::new(bytes.clone()),
                    },
                );
                Value::File(FileValue::Remote(Box::new(object)))
            } else {
                Value::File(FileValue::Inline(bytes.clone()))
            };
            row.fields.insert(
                column.name.clone(),
                Datum::derived(value, [datum.provenance()]),
            );
        }
        Ok(())
    }

    pub(super) fn file_digest_row(&self, row: &Row) -> Row {
        row.iter()
            .map(|(field, value)| {
                let value = match value {
                    Value::File(FileValue::Remote(object))
                        if self.pending_files.contains_key(&object.key) =>
                    {
                        Value::File(FileValue::Inline(
                            self.pending_files[&object.key].bytes.as_ref().clone(),
                        ))
                    }
                    value => value.clone(),
                };
                (field.clone(), value)
            })
            .collect()
    }

    pub(super) fn upload_files(&mut self, receipt: &str, digest: [u8; 32]) -> Result<()> {
        if self.pending_files.is_empty() {
            return Ok(());
        }
        self.check_epoch()?;
        self.charge(0)?;
        let pending_bytes = self
            .pending_files
            .values()
            .fold(self.bytes, |n, v| n.saturating_add(v.bytes.len()));
        if pending_bytes > self.database.limits.transaction_bytes {
            return Err(Error::ResourceLimit("pending file bytes".into()));
        }
        {
            let inner = self
                .database
                .inner
                .lock()
                .map_err(|_| Error::StorageUnavailable)?;
            if inner.stopped || inner.store.is_none() {
                return Err(Error::StorageUnavailable);
            }
            if let Some(previous) = inner.state.receipts.get(receipt) {
                if previous.expires_unix <= now() {
                    return Err(Error::ReceiptExpired);
                }
                return if previous.digest == digest {
                    Ok(())
                } else {
                    Err(Error::RequestMismatch)
                };
            }
            if expired_maybe(&inner.state.expired_receipts, receipt) {
                return Err(Error::ReceiptExpired);
            }
            if inner.state.catalog_epoch != self.snapshot.catalog_epoch {
                return Err(Error::Conflict);
            }
            if self.reads_conflict(&inner.state)? {
                return Err(Error::Conflict);
            }
        }
        let mut objects = BTreeMap::new();
        for key in &self.writes {
            if let Some(row) = self.working.records.get(key)? {
                for value in row.row.values() {
                    if let Value::File(FileValue::Remote(object)) = value
                        && self.pending_files.contains_key(&object.key)
                    {
                        objects.insert(object.key.clone(), object.clone());
                    }
                }
            }
        }
        let backend = self
            .database
            .object_storage
            .clone()
            .ok_or(Error::StorageUnavailable)?;
        for object in objects.values() {
            self.check_epoch()?;
            self.charge(0)?;
            let connection = self.file_connection(&object.connection)?;
            let bytes = &self.pending_files[&object.key].bytes;
            if let Err(error) = backend.put(&connection, object, bytes) {
                if error == Error::UploadUnknown {
                    self.database
                        .inner
                        .lock()
                        .map_err(|_| Error::StorageUnavailable)?
                        .stopped = true;
                }
                return Err(error);
            }
        }
        self.check_epoch()?;
        self.charge(0)
    }

    pub fn file_access(&mut self, table: &str, key: &Key, field: &str) -> Result<FileAccess> {
        self.statement(|tx| {
            let row = tx.get(table, key)?.ok_or(Error::NotFound)?;
            let datum = row.fields.get(field).ok_or(Error::Denied)?;
            match datum.value() {
                Value::File(FileValue::Inline(bytes)) => Ok(FileAccess::Inline(bytes.clone())),
                Value::File(FileValue::Remote(object)) => {
                    if datum.provenance() == Provenance::Volatile
                        || tx.pending_files.contains_key(&object.key)
                    {
                        return Err(Error::Denied);
                    }
                    if object.tenant != tx.session.tenant {
                        return Err(Error::Denied);
                    }
                    let connection = tx.stored_file_connection(&object.connection)?;
                    let backend = tx
                        .database
                        .object_storage
                        .as_ref()
                        .ok_or(Error::StorageUnavailable)?;
                    let url = backend.sign_get(&connection, object)?;
                    tx.check_epoch()?;
                    Ok(FileAccess::SignedUrl {
                        url,
                        expires_unix: now().saturating_add(FILE_URL_SECONDS),
                    })
                }
                _ => Err(Error::Validation("expected file field".into())),
            }
        })
    }

    fn file_prefix(&self, connection: &StorageConnection) -> Result<String> {
        let namespace = self
            .working
            .object_namespace
            .ok_or(Error::StorageUnavailable)?;
        let root = connection.prefix.trim_matches('/');
        Ok(format!(
            "{}{}/{}/",
            if root.is_empty() {
                String::new()
            } else {
                format!("{root}/")
            },
            hex(&namespace),
            hex(self.session.tenant.as_bytes())
        ))
    }

    fn cleanup_preview_inner(&self, name: &str) -> Result<StorageCleanupPreview> {
        self.require_management()?;
        let connection = self.file_connection(name)?;
        let backend = self
            .database
            .object_storage
            .as_ref()
            .ok_or(Error::StorageUnavailable)?;
        let prefix = self.file_prefix(&connection)?;
        let mut objects = backend.list(&connection, &prefix)?;
        if objects.len() > 1000
            || objects
                .iter()
                .any(|key| !key.starts_with(&prefix) || key.len() > 1024)
        {
            return Err(Error::ResourceLimit("cleanup object listing".into()));
        }
        let inner = self
            .database
            .inner
            .lock()
            .map_err(|_| Error::StorageUnavailable)?;
        if inner.stopped {
            return Err(Error::StorageUnavailable);
        }
        if inner.state.catalog_epoch != self.snapshot.catalog_epoch {
            return Err(Error::Conflict);
        }
        let mut protected = BTreeSet::new();
        for state in std::iter::once(inner.state.clone())
            .chain(inner.snapshots.iter().filter_map(std::sync::Weak::upgrade))
        {
            for row in state.records.values() {
                let row = row?;
                for value in row.row.values() {
                    if let Value::File(FileValue::Remote(object)) = value {
                        protected.insert(object.key.clone());
                    }
                }
            }
        }
        objects.retain(|key| !protected.contains(key));
        objects.sort();
        objects.dedup();
        let token = Sha256::digest(encode(&(inner.state.sequence, &connection, &objects))?).into();
        Ok(StorageCleanupPreview {
            connection: name.into(),
            token,
            objects,
        })
    }

    pub fn preview_storage_cleanup(&self, name: &str) -> Result<StorageCleanupPreview> {
        let _guard = self
            .database
            .file_gate
            .lock()
            .map_err(|_| Error::StorageUnavailable)?;
        self.cleanup_preview_inner(name)
    }

    pub fn apply_storage_cleanup(
        &self,
        preview: &StorageCleanupPreview,
        backups_released: bool,
    ) -> Result<()> {
        self.require_management()?;
        self.database.require_writable()?;
        if self.has_writes() || !backups_released {
            return Err(Error::Denied);
        }
        let _guard = self
            .database
            .file_gate
            .lock()
            .map_err(|_| Error::StorageUnavailable)?;
        let current = self.cleanup_preview_inner(&preview.connection)?;
        if current.token != preview.token || current.objects != preview.objects {
            return Err(Error::Conflict);
        }
        let connection = self.file_connection(&preview.connection)?;
        let backend = self
            .database
            .object_storage
            .as_ref()
            .ok_or(Error::StorageUnavailable)?;
        for key in &current.objects {
            self.check_epoch()?;
            if let Err(error) = backend.delete(&connection, key) {
                if error == Error::UploadUnknown {
                    self.database
                        .inner
                        .lock()
                        .map_err(|_| Error::StorageUnavailable)?
                        .stopped = true;
                }
                return Err(error);
            }
        }
        Ok(())
    }
}
