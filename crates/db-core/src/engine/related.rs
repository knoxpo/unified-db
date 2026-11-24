//! Search fields read through one declared foreign key: the row an indexed row references,
//! or the rows that reference it. Their postings live in the indexed row's derived state,
//! so every write to a related row re-derives the indexed rows it reaches, in the same
//! commit.
use super::*;

/// Referencing rows one indexed row may gather. More is refused, never truncated.
pub(super) const MAX_RELATED_CHILDREN: usize = 256;
/// Positions of consecutive related rows are this far apart, further than any phrase or
/// proximity window reaches, so neither ever spans two rows.
const RELATED_POSITION_GAP: usize = 4096;
const MAX_RELATIONS: usize = 4;
const MAX_FIELDS: usize = 32;

/// `alias.column` split into its parts; an own column has no alias.
pub(super) fn related_field(field: &str) -> Option<(&str, &str)> {
    field.split_once('.')
}

/// The foreign key a relation follows, which must target the parent's primary key.
fn relation_key<'a>(
    t: &'a Table,
    other: &'a Table,
    rel: &SearchRelation,
) -> Option<&'a ForeignKey> {
    let (child, parent) = if rel.many { (other, t) } else { (t, other) };
    child.foreign_keys.iter().find(|key| {
        key.columns == rel.columns
            && key.parent_table == parent.name
            && key.parent_columns == parent.primary_key
    })
}

/// The ordered index on the referencing columns that finds a row's children.
fn child_index<'a>(child: &'a Table, rel: &SearchRelation) -> Option<&'a OrderedIndex> {
    child
        .indexes
        .iter()
        .find(|index| index.columns == rel.columns && index.state == IndexState::Ready)
}

/// Every table's search relations name one declared hop: an existing foreign key onto a
/// primary key, between two tables of one storage policy, reaching text columns.
pub(super) fn validate_relations(tables: &BTreeMap<String, Table>) -> Result<()> {
    let bad = |what: &str| Err(Error::Validation(format!("search relation: {what}")));
    for t in tables.values() {
        for index in &t.search {
            if index.related.len() > MAX_RELATIONS
                || (!index.related.is_empty() && index.fields.len() > MAX_FIELDS)
            {
                return bad("at most 4 relations and 32 fields");
            }
            for (alias, rel) in &index.related {
                let Some(other) = tables.get(&rel.table) else {
                    return bad("unknown table");
                };
                if !valid_name(alias) || rel.table == t.name || other.storage != t.storage {
                    return bad("alias, self reference or storage policy");
                }
                if relation_key(t, other, rel).is_none() {
                    return bad("no foreign key onto a primary key");
                }
                if rel.many && child_index(other, rel).is_none() {
                    return bad("referencing columns need an ordered index");
                }
                if !index
                    .fields
                    .keys()
                    .any(|field| related_field(field).is_some_and(|(a, _)| a == alias))
                {
                    return bad("relation without a field");
                }
            }
            for field in index.fields.keys() {
                let Some((alias, column)) = related_field(field) else {
                    continue;
                };
                let text = index
                    .related
                    .get(alias)
                    .and_then(|rel| tables.get(&rel.table))
                    .is_some_and(|other| {
                        other
                            .columns
                            .iter()
                            .any(|c| c.name == column && c.data_type == DataType::Text)
                    });
                if !text {
                    return bad("field must be a text column of a declared relation");
                }
            }
        }
    }
    Ok(())
}

/// The rows `row` reaches through `rel`, in primary-key order.
fn related_rows(
    s: &State,
    t: &Table,
    tenant: &str,
    row: &Row,
    rel: &SearchRelation,
) -> Result<Vec<Arc<StoredRow>>> {
    let Some(other) = s.tables.get(&rel.table) else {
        return Ok(Vec::new());
    };
    if !rel.many {
        let key = rel
            .columns
            .iter()
            .map(|column| row.get(column).cloned().unwrap_or(Value::Null))
            .collect::<Vec<_>>();
        if key.contains(&Value::Null) {
            return Ok(Vec::new());
        }
        return Ok(s
            .records
            .get(&record_key(other, tenant, &key)?)?
            .into_iter()
            .collect());
    }
    let Some(index) = child_index(other, rel) else {
        return Ok(Vec::new());
    };
    let entry = format!(
        "{}{}:{}",
        access_prefix(other, tenant, "ordered"),
        index.name,
        hex(&encode_key(&t.key(row)?)?)
    );
    let Some(children) = s.access.get(entry.as_str()) else {
        return Ok(Vec::new());
    };
    if children.len() > MAX_RELATED_CHILDREN {
        return Err(Error::ResourceLimit("search relation children".into()));
    }
    let mut rows = Vec::new();
    for key in children.iter() {
        if let Some(row) = s.records.get(key)? {
            rows.push(row);
        }
    }
    Ok(rows)
}

/// The text of a related field for one indexed row: each related row's value on its own
/// line, in primary-key order. Highlight and snippet offsets index into this text.
pub(super) fn related_text(
    s: &State,
    t: &Table,
    index: &SearchIndex,
    stored: &StoredRow,
    field: &str,
) -> Result<Option<String>> {
    let Some((alias, column)) = related_field(field) else {
        return Ok(None);
    };
    let Some(rel) = index.related.get(alias) else {
        return Ok(None);
    };
    let texts = related_rows(s, t, &stored.tenant, &stored.row, rel)?
        .iter()
        .filter_map(|related| match related.row.get(column) {
            Some(Value::Text(text)) => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    Ok((!texts.is_empty()).then(|| texts.join("\n")))
}

/// A row's derived state including its related search fields, and the related rows read.
pub(super) fn derive_row(s: &State, t: &Table, tenant: &str, row: &Row) -> Result<(Derived, u64)> {
    let mut derived = derive(t, row)?;
    let mut work = 0u64;
    for index in &t.search {
        for (alias, rel) in &index.related {
            let rows = related_rows(s, t, tenant, row, rel)?;
            work += 1 + rows.len() as u64;
            for field in index.fields.keys() {
                let Some(column) = related_field(field)
                    .filter(|(a, _)| a == alias)
                    .map(|(_, column)| column)
                else {
                    continue;
                };
                let mut posting = BTreeMap::<String, Vec<usize>>::new();
                let (mut length, mut start, mut found) = (0, 0, false);
                for related in &rows {
                    let Some(Value::Text(text)) = related.row.get(column) else {
                        continue;
                    };
                    found = true;
                    let words = search::analyze(&index.analyzer, text)?;
                    length += words.len();
                    let next = start + words.len() + RELATED_POSITION_GAP;
                    for (position, word) in words.into_iter().enumerate() {
                        if !index.stop_words.contains(&word) {
                            posting.entry(word).or_default().push(start + position);
                        }
                    }
                    start = next;
                }
                if found {
                    let scope = format!("{}:{field}", index.name);
                    derived.lengths.insert(scope.clone(), length);
                    derived.terms.insert(scope, posting);
                }
            }
        }
    }
    Ok((derived, work))
}

impl Transaction {
    /// Derived state for a row this transaction writes, charged, with the related tables
    /// fenced so a concurrent change to them conflicts.
    pub(super) fn derive_written(&mut self, t: &Table, tenant: &str, row: &Row) -> Result<Derived> {
        for rel in t.search.iter().flat_map(|index| index.related.values()) {
            self.read_tables.insert(rel.table.clone());
        }
        let (derived, work) = derive_row(&self.working, t, tenant, row)?;
        self.charge(work)?;
        Ok(derived)
    }

    pub(super) fn check_relations(&self) -> Result<()> {
        validate_relations(&self.working.tables)
    }

    /// Read authority over every field of a search index. A related field needs what
    /// reading the join by hand would: the related table whole and unmasked, the related
    /// column, and the columns that join the two. Anything less is refused; a field is
    /// never dropped from the index silently.
    pub(super) fn check_search_fields(&self, t: &Table, index: &SearchIndex) -> Result<()> {
        for field in index.fields.keys() {
            let Some((alias, column)) = related_field(field) else {
                self.check_field(&t.name, field)?;
                continue;
            };
            let rel = index.related.get(alias).ok_or(Error::Corruption)?;
            let other = self.readable_table(&rel.table)?;
            self.check_field(&rel.table, column)?;
            let joined = if rel.many { &rel.table } else { &t.name };
            for column in &rel.columns {
                self.check_field(joined, column)?;
            }
            if !search::sees_whole_corpus(&other, &self.policy(&rel.table, false)?) {
                return Err(Error::Denied);
            }
        }
        Ok(())
    }

    /// After a write to a row of `t`, re-derives the indexed rows of other tables whose
    /// related fields read it. This is index maintenance, as a rebuild is: it fires no
    /// trigger and needs no write grant on the indexed table.
    pub(super) fn refresh_related(
        &mut self,
        t: &Table,
        old: Option<&StoredRow>,
        new: Option<&StoredRow>,
    ) -> Result<()> {
        let Some(tenant) = new.or(old).map(|row| row.tenant.clone()) else {
            return Ok(());
        };
        // ponytail: every write walks the catalog for indexes that read this table; keep
        // a reverse map on the state if catalogs grow large.
        let readers = self
            .working
            .tables
            .values()
            .filter(|a| {
                a.search
                    .iter()
                    .flat_map(|index| index.related.values())
                    .any(|rel| rel.table == t.name)
            })
            .cloned()
            .collect::<Vec<_>>();
        for a in readers {
            let mut targets = BTreeSet::new();
            for index in &a.search {
                for (alias, rel) in index.related.iter().filter(|(_, rel)| rel.table == t.name) {
                    if rel.many {
                        // `t` holds the referencing rows: the indexed rows are their parents.
                        for row in old.into_iter().chain(new) {
                            let key = rel
                                .columns
                                .iter()
                                .map(|column| row.row.get(column).cloned().unwrap_or(Value::Null))
                                .collect::<Vec<_>>();
                            if !key.contains(&Value::Null) {
                                targets.insert(record_key(&a, &tenant, &key)?);
                            }
                        }
                        continue;
                    }
                    // `t` is the referenced table. An indexed row can only reference a
                    // row that exists, so an insert or delete here reaches none; an
                    // update does when it changes a column the index reads.
                    let (Some(old), Some(new)) = (old, new) else {
                        continue;
                    };
                    let changed = index.fields.keys().any(|field| {
                        related_field(field).is_some_and(|(a, column)| {
                            a == alias && old.row.get(column) != new.row.get(column)
                        })
                    });
                    if !changed {
                        continue;
                    }
                    self.read_tables.insert(a.name.clone());
                    // ponytail: scans the indexed table for referencing rows; use an
                    // ordered index on its foreign-key columns when one exists.
                    let prefix = format!("{:016x}:", a.id);
                    let mut rows = Vec::new();
                    for entry in self
                        .working
                        .records
                        .range(Identity::from(prefix.as_str())..)
                    {
                        let (key, row) = entry?;
                        if !key.starts_with(&prefix) {
                            break;
                        }
                        rows.push((key, row));
                    }
                    for (key, row) in rows {
                        self.charge(1)?;
                        if row.tenant == tenant
                            && rel
                                .columns
                                .iter()
                                .map(|column| row.row.get(column))
                                .eq(new.key.iter().map(Some))
                        {
                            targets.insert(key);
                        }
                    }
                }
            }
            for key in targets {
                let Some(stored) = self.working.records.get(&key)? else {
                    continue;
                };
                let derived = self.derive_written(&a, &stored.tenant, &stored.row)?;
                if derived == stored.derived {
                    continue;
                }
                let mut row = (*stored).clone();
                row.derived = derived;
                row.version = self.snapshot.sequence + 1;
                self.bytes = self
                    .bytes
                    .checked_add(encode(&row)?.len())
                    .ok_or_else(|| Error::ResourceLimit("transaction bytes".into()))?;
                if self.bytes > self.limits().transaction_bytes {
                    return Err(Error::ResourceLimit("transaction bytes".into()));
                }
                replace_record(&mut self.working, key.clone(), Some(Arc::new(row)))?;
                self.writes.insert(key);
                self.write_tables.insert(a.name.clone());
            }
        }
        Ok(())
    }
}

impl Transaction {
    /// Derives related fields again for every row of the tables that have them. A
    /// migration rebuilds rows table by table; related text is only readable once all
    /// of them are in place.
    pub(super) fn rederive_related(&mut self) -> Result<()> {
        let tables = self
            .working
            .tables
            .values()
            .filter(|t| t.search.iter().any(|index| !index.related.is_empty()))
            .cloned()
            .collect::<Vec<_>>();
        if tables.is_empty() {
            return Ok(());
        }
        for t in tables {
            let prefix = format!("{:016x}:", t.id);
            let mut rows = Vec::new();
            for entry in self
                .working
                .records
                .range(Identity::from(prefix.as_str())..)
            {
                let (key, row) = entry?;
                if !key.starts_with(&prefix) {
                    break;
                }
                rows.push((key, row));
            }
            for (key, stored) in rows {
                self.charge(1)?;
                let derived = self.derive_written(&t, &stored.tenant, &stored.row)?;
                if derived != stored.derived {
                    let mut row = (*stored).clone();
                    row.derived = derived;
                    self.working.records.insert(key.clone(), Arc::new(row))?;
                    self.writes.insert(key);
                }
            }
        }
        self.working.access = build_access(&self.working)?;
        self.working.text_stats = build_text_stats(&self.working)?;
        self.working.totals = build_totals(&self.working)?;
        Ok(())
    }
}
