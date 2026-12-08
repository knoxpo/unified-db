//! Object-relational runtime for Unified DB.
//!
//! [`Orm`] works on any schema by model and field name. Generated clients are thin typed
//! wrappers over it (see [`typed`]). Every statement goes to the server as parameterized SQL
//! or a native operation, so authorization, policies, constraints and index maintenance are
//! the core's; nothing here re-implements or bypasses them.
mod sql;
pub mod typed;

pub use db_client::{Client, ClientConfig, ClientError};
pub use db_core::Value;
pub use db_schema::Schema;
/// Generated clients build JSON through this, so they depend on no other crate.
pub use serde_json;

use db_client::request_id;
use db_core::{
    Error,
    wire::{Operation, Output},
};
use db_schema::{DefaultValue, Model};
use sql::{Builder, Link, MAX_IN, column, find_model, has_relation, invalid, link, quote, table};
use std::{collections::BTreeMap, fmt, sync::Arc};

/// Anything that can run one wire operation. The network client is the usual one.
pub trait Executor {
    fn execute(
        &mut self,
        transaction: Option<u64>,
        request_id: String,
        operation: Operation,
    ) -> std::result::Result<Output, ClientError>;
}
impl Executor for Client {
    fn execute(
        &mut self,
        transaction: Option<u64>,
        request_id: String,
        operation: Operation,
    ) -> std::result::Result<Output, ClientError> {
        Client::execute(self, transaction, request_id, operation)
    }
}

#[derive(Debug)]
pub enum OrmError {
    Client(ClientError),
    /// The commit may or may not have been applied. Look the request up; never replay it blind.
    CommitUnknown {
        request_id: String,
    },
    /// A record the operation requires does not exist or is not visible to this session.
    NotFound,
    /// The request does not fit the schema.
    Invalid(String),
    /// A stored value does not have the shape the generated type expects.
    Decode(String),
}
impl fmt::Display for OrmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(error) => write!(f, "{error:?}"),
            Self::CommitUnknown { request_id } => {
                write!(f, "commit outcome unknown; reconcile request {request_id}")
            }
            Self::NotFound => write!(f, "record not found"),
            Self::Invalid(message) => write!(f, "invalid request: {message}"),
            Self::Decode(message) => write!(f, "unexpected stored value: {message}"),
        }
    }
}
impl std::error::Error for OrmError {}
impl From<ClientError> for OrmError {
    fn from(error: ClientError) -> Self {
        Self::Client(error)
    }
}
pub type Result<T> = std::result::Result<T, OrmError>;

/// Scalar field values by field name.
pub type Row = BTreeMap<String, Value>;
/// Field name and value pairs that identify one record through a unique set.
pub type Key = Vec<(String, Value)>;
/// A read result: scalar fields plus any included relations.
pub type Record = BTreeMap<String, Node>;
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Value(Value),
    One(Option<Box<Record>>),
    Many(Vec<Record>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMode {
    Contains,
    StartsWith,
    EndsWith,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantifier {
    /// At least one related record matches.
    Some,
    /// No related record fails the condition.
    Every,
    /// No related record matches.
    None,
    /// The single related record exists and matches.
    Is,
    /// There is no related record that matches.
    IsNot,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    Compare {
        field: String,
        op: Op,
        value: Value,
    },
    In {
        field: String,
        values: Vec<Value>,
        negated: bool,
    },
    Text {
        field: String,
        mode: TextMode,
        text: String,
        insensitive: bool,
    },
    Relation {
        relation: String,
        quantifier: Quantifier,
        filter: Option<Box<Filter>>,
    },
    /// A member inside a field of a declared JSON type, by its path of member names.
    /// A missing member and a JSON `null` both compare as NULL.
    Json {
        field: String,
        path: Vec<String>,
        kind: JsonKind,
        op: Op,
        value: Value,
    },
}
/// What a JSON member is read as before it is compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonKind {
    Bool,
    Int,
    Text,
    Number,
}
impl Filter {
    pub fn eq(field: impl Into<String>, value: Value) -> Self {
        Self::Compare {
            field: field.into(),
            op: Op::Eq,
            value,
        }
    }
    fn key(key: &[(String, Value)]) -> Self {
        Self::And(
            key.iter()
                .map(|(f, v)| Self::eq(f.clone(), v.clone()))
                .collect(),
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub filter: Option<Filter>,
    /// Field name and whether the order is descending. The primary key breaks ties.
    pub order: Vec<(String, bool)>,
    pub take: Option<u64>,
    pub skip: Option<u64>,
    /// Primary-key values to start at, inclusive. Needs ordering by the primary key.
    pub cursor: Option<Key>,
    /// Scalar fields to return; all of them when absent.
    pub select: Option<Vec<String>>,
    /// Relation name and the query that shapes the related records.
    pub include: Vec<(String, Query)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Nested {
    Create(Vec<Write>),
    Connect(Vec<Key>),
    /// For a to-one relation the list is ignored and the key is set to NULL.
    Disconnect(Vec<Key>),
    Delete(Vec<Key>),
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Write {
    pub values: Vec<(String, Value)>,
    pub nested: Vec<(String, Nested)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Aggregate {
    Count,
    Sum(String),
    Avg(String),
    Min(String),
    Max(String),
}

pub struct Orm<E: Executor = Client> {
    executor: E,
    schema: Arc<Schema>,
    transaction: Option<u64>,
}

fn now_micros() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_micros()).ok())
        .unwrap_or(0)
}
fn random_uuid() -> Result<Value> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|_| OrmError::Invalid("no entropy for uuid()".into()))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(Value::Uuid(bytes))
}
/// Groups rows by key values; values have no total order, their encoding does.
fn group_key(values: &[Value]) -> String {
    serde_json::to_string(values).unwrap_or_default()
}
fn scalar(record: &Record, field: &str) -> Value {
    match record.get(field) {
        Some(Node::Value(value)) => value.clone(),
        _ => Value::Null,
    }
}
fn primary_key(model: &Model, row: &Row) -> Key {
    model
        .primary_key
        .iter()
        .map(|f| (f.clone(), row.get(f).cloned().unwrap_or(Value::Null)))
        .collect()
}

impl<E: Executor> Orm<E> {
    pub fn new(executor: E, schema: Schema) -> Result<Self> {
        schema
            .validate()
            .map_err(|e| OrmError::Invalid(e.to_string()))?;
        Ok(Self {
            executor,
            schema: Arc::new(schema),
            transaction: None,
        })
    }
    /// Builds the runtime from the schema model JSON a generated client embeds.
    pub fn from_json(executor: E, schema: &str) -> Result<Self> {
        Self::new(
            executor,
            serde_json::from_str(schema).map_err(|e| OrmError::Invalid(e.to_string()))?,
        )
    }
    pub fn schema(&self) -> &Schema {
        &self.schema
    }
    pub fn executor(&mut self) -> &mut E {
        &mut self.executor
    }

    /// Starts a transaction unless one is open. Returns whether this call opened it.
    pub fn begin(&mut self) -> Result<bool> {
        if self.transaction.is_some() {
            return Ok(false);
        }
        match self
            .executor
            .execute(None, request_id(), Operation::Begin)?
        {
            Output::Transaction(id) => self.transaction = Some(id),
            _ => return invalid("unexpected response to begin"),
        }
        Ok(true)
    }
    /// Ends the transaction a matching [`Orm::begin`] opened: commit on `commit`, else roll back.
    pub fn finish(&mut self, opened: bool, commit: bool) -> Result<()> {
        if !opened {
            return Ok(());
        }
        let Some(id) = self.transaction.take() else {
            return Ok(());
        };
        if !commit {
            // Best effort: the server discards the transaction with the connection anyway.
            let _ = self
                .executor
                .execute(Some(id), request_id(), Operation::Rollback);
            return Ok(());
        }
        let request = request_id();
        match self
            .executor
            .execute(Some(id), request.clone(), Operation::Commit)
        {
            Ok(_) => Ok(()),
            Err(ClientError::Transport { .. } | ClientError::Database(Error::CommitUnknown)) => {
                Err(OrmError::CommitUnknown {
                    request_id: request,
                })
            }
            Err(error) => Err(error.into()),
        }
    }
    /// Runs `work` in one transaction: committed if it returns `Ok`, rolled back otherwise.
    /// Inside an open transaction it simply joins it. Conflicts are returned, not retried.
    pub fn transaction<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let opened = self.begin()?;
        let result = work(self);
        self.finish(opened, result.is_ok())?;
        result
    }
    /// Runs reads against one snapshot and discards the transaction.
    fn snapshot<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let opened = self.begin()?;
        let result = work(self);
        self.finish(opened, false)?;
        result
    }

    fn run(
        &mut self,
        text: String,
        params: Vec<Value>,
    ) -> Result<(Vec<String>, Vec<Vec<Value>>, u64)> {
        let operation = Operation::Sql {
            query: text,
            params,
        };
        match self
            .executor
            .execute(self.transaction, request_id(), operation)?
        {
            Output::Rows {
                columns,
                rows,
                affected,
            } => Ok((columns, rows, affected)),
            _ => invalid("unexpected response to a statement"),
        }
    }
    /// Runs a query the typed API cannot express. Values go in `params` as `$1`, `$2`, ….
    pub fn query_raw(
        &mut self,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
        self.run(sql.into(), params)
            .map(|(columns, rows, _)| (columns, rows))
    }
    /// Runs a data-changing statement in a transaction and returns the affected row count.
    pub fn execute_raw(&mut self, sql: &str, params: Vec<Value>) -> Result<u64> {
        self.transaction(|orm| orm.run(sql.into(), params).map(|(_, _, affected)| affected))
    }

    fn fetch(&mut self, model_name: &str, query: &Query, extra: &[String]) -> Result<Vec<Record>> {
        let schema = self.schema.clone();
        let model = find_model(&schema, model_name)?;
        let links = query
            .include
            .iter()
            .map(|(relation, _)| link(&schema, model, relation))
            .collect::<Result<Vec<_>>>()?;
        let mut fields: Vec<String> = match &query.select {
            Some(select) => select.clone(),
            None => model.scalars().map(|(name, _)| name.to_string()).collect(),
        };
        let needed = model
            .primary_key
            .iter()
            .chain(extra)
            .chain(links.iter().flat_map(|l| &l.local));
        for field in needed {
            if !fields.contains(field) {
                fields.push(field.clone());
            }
        }
        let mut builder = Builder::new(&schema);
        let columns = fields
            .iter()
            .map(|f| column(model, "t0", f))
            .collect::<Result<Vec<_>>>()?;
        let mut text = format!("SELECT {} FROM {} AS t0", columns.join(", "), table(model));

        let mut order = query.order.clone();
        let mut conditions = Vec::new();
        if let Some(filter) = &query.filter {
            conditions.push(builder.filter(model, "t0", filter, 0)?);
        }
        if let Some(cursor) = &query.cursor {
            let on_key = order
                .iter()
                .map(|(f, _)| f)
                .eq(model.primary_key.iter().take(order.len()));
            let descending = order.first().is_some_and(|(_, d)| *d);
            if !on_key || order.iter().any(|(_, d)| *d != descending) {
                return invalid("a cursor needs ordering by the primary key in one direction");
            }
            if cursor.iter().map(|(f, _)| f).ne(model.primary_key.iter()) {
                return invalid("a cursor lists the primary key fields in order");
            }
            order = model
                .primary_key
                .iter()
                .map(|f| (f.clone(), descending))
                .collect();
            // Lexicographic "at or after": (a > x) OR (a = x AND b > y) OR … OR (all equal).
            let (strict, last) = if descending {
                (Op::Lt, Op::Le)
            } else {
                (Op::Gt, Op::Ge)
            };
            let mut alternatives = Vec::new();
            for (i, (field, value)) in cursor.iter().enumerate() {
                let mut all: Vec<Filter> = cursor[..i]
                    .iter()
                    .map(|(f, v)| Filter::eq(f.clone(), v.clone()))
                    .collect();
                all.push(Filter::Compare {
                    field: field.clone(),
                    op: if i + 1 == cursor.len() { last } else { strict },
                    value: value.clone(),
                });
                alternatives.push(Filter::And(all));
            }
            conditions.push(builder.filter(model, "t0", &Filter::Or(alternatives), 0)?);
        }
        if !conditions.is_empty() {
            text += &format!(" WHERE {}", conditions.join(" AND "));
        }
        for field in &model.primary_key {
            if !order.iter().any(|(f, _)| f == field) {
                order.push((field.clone(), false));
            }
        }
        let order = order
            .iter()
            .map(|(f, descending)| {
                Ok(format!(
                    "{} {}",
                    column(model, "t0", f)?,
                    if *descending { "DESC" } else { "ASC" }
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        text += &format!(" ORDER BY {}", order.join(", "));
        if let Some(take) = query.take {
            text += &format!(" LIMIT {take}");
        }
        if let Some(skip) = query.skip {
            text += &format!(" OFFSET {skip}");
        }
        let (_, rows, _) = self.run(text, builder.params)?;
        let mut records: Vec<Record> = rows
            .into_iter()
            .map(|row| {
                fields
                    .iter()
                    .cloned()
                    .zip(row.into_iter().map(Node::Value))
                    .collect()
            })
            .collect();

        for ((relation, sub), link) in query.include.iter().zip(&links) {
            if sub.cursor.is_some() {
                return invalid("a cursor is not available inside include");
            }
            let mut keys: Vec<Vec<Value>> = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for record in &records {
                let key: Vec<Value> = link.local.iter().map(|f| scalar(record, f)).collect();
                if !key.contains(&Value::Null) && seen.insert(group_key(&key)) {
                    keys.push(key);
                }
            }
            // ponytail: related rows of all parents are read, then sliced per parent in memory.
            // Push take/skip into SQL with a window function if wide fan-out becomes a cost.
            let mut children: BTreeMap<String, Vec<Record>> = BTreeMap::new();
            for chunk in keys.chunks(if link.remote.len() == 1 { MAX_IN } else { 32 }) {
                let by_parent = if let [field] = link.remote.as_slice() {
                    Filter::In {
                        field: field.clone(),
                        values: chunk.iter().map(|k| k[0].clone()).collect(),
                        negated: false,
                    }
                } else {
                    Filter::Or(
                        chunk
                            .iter()
                            .map(|k| {
                                Filter::And(
                                    link.remote
                                        .iter()
                                        .zip(k)
                                        .map(|(f, v)| Filter::eq(f.clone(), v.clone()))
                                        .collect(),
                                )
                            })
                            .collect(),
                    )
                };
                let mut query = sub.clone();
                query.filter = Some(match sub.filter.clone() {
                    Some(filter) => Filter::And(vec![filter, by_parent]),
                    None => by_parent,
                });
                (query.take, query.skip) = (None, None);
                for mut child in self.fetch(&link.target.name, &query, &link.remote)? {
                    let key: Vec<Value> = link.remote.iter().map(|f| scalar(&child, f)).collect();
                    if let Some(select) = &sub.select {
                        child.retain(|name, node| {
                            !matches!(node, Node::Value(_)) || select.contains(name)
                        });
                    }
                    children.entry(group_key(&key)).or_default().push(child);
                }
            }
            for record in &mut records {
                let key: Vec<Value> = link.local.iter().map(|f| scalar(record, f)).collect();
                let related = children.get(&group_key(&key)).cloned().unwrap_or_default();
                let mut related = related.into_iter().skip(sub.skip.unwrap_or(0) as usize);
                let node = if link.many {
                    Node::Many(match sub.take {
                        Some(take) => related.take(take as usize).collect(),
                        None => related.collect(),
                    })
                } else {
                    Node::One(related.next().map(Box::new))
                };
                record.insert(relation.clone(), node);
            }
        }
        if let Some(select) = &query.select {
            for record in &mut records {
                record.retain(|name, node| {
                    !matches!(node, Node::Value(_)) || select.contains(name) || extra.contains(name)
                });
            }
        }
        Ok(records)
    }

    pub fn find_many(&mut self, model: &str, query: &Query) -> Result<Vec<Record>> {
        if query.include.is_empty() {
            self.fetch(model, query, &[])
        } else {
            self.snapshot(|orm| orm.fetch(model, query, &[]))
        }
    }
    pub fn find_first(&mut self, model: &str, query: &Query) -> Result<Option<Record>> {
        let mut query = query.clone();
        query.take = Some(1);
        Ok(self.find_many(model, &query)?.pop())
    }
    /// `key` names the primary key or a declared unique set; `query` supplies select and include.
    pub fn find_unique(&mut self, model: &str, key: &Key, query: &Query) -> Result<Option<Record>> {
        let found = find_model(&self.schema, model)?;
        let mut fields: Vec<String> = key.iter().map(|(f, _)| f.clone()).collect();
        fields.sort();
        let unique = |set: &[String]| {
            let mut set = set.to_vec();
            set.sort();
            set == fields
        };
        if !(unique(&found.primary_key)
            || found.unique.iter().any(|u| unique(u))
            || found.indexes.iter().any(|i| i.unique && unique(&i.fields)))
        {
            return invalid(format!(
                "`{model}`: the key is not the primary key or a unique set"
            ));
        }
        let query = Query {
            filter: Some(Filter::key(key)),
            select: query.select.clone(),
            include: query.include.clone(),
            ..Query::default()
        };
        Ok(self.find_many(model, &query)?.pop())
    }
    fn row_by_key(&mut self, model: &str, key: &Key) -> Result<Option<Row>> {
        Ok(self
            .find_unique(model, key, &Query::default())?
            .map(|record| {
                record
                    .into_iter()
                    .filter_map(|(name, node)| match node {
                        Node::Value(value) => Some((name, value)),
                        _ => None,
                    })
                    .collect()
            }))
    }

    /// `UPDATE … WHERE filter`; the filter may not use relations.
    fn update_where(&mut self, model: &Model, filter: &Filter, values: &Row) -> Result<u64> {
        if values.is_empty() {
            return Ok(0);
        }
        let schema = self.schema.clone();
        let mut builder = Builder::new(&schema);
        let assignments = values
            .iter()
            .map(|(field, value)| {
                Ok(format!(
                    "{} = {}",
                    column(model, "", field)?,
                    builder.bind(value.clone())
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let condition = builder.filter(model, "", filter, 0)?;
        let text = format!(
            "UPDATE {} SET {} WHERE {condition}",
            table(model),
            assignments.join(", ")
        );
        Ok(self.run(text, builder.params)?.2)
    }
    fn delete_where(&mut self, model: &Model, filter: &Filter) -> Result<u64> {
        let schema = self.schema.clone();
        let mut builder = Builder::new(&schema);
        let condition = builder.filter(model, "", filter, 0)?;
        Ok(self
            .run(
                format!("DELETE FROM {} WHERE {condition}", table(model)),
                builder.params,
            )?
            .2)
    }
    /// The filter as one without relations: itself, or the primary keys it selects.
    fn plain_filters(&mut self, model: &Model, filter: Option<&Filter>) -> Result<Vec<Filter>> {
        let Some(filter) = filter else {
            return Ok(vec![Filter::And(vec![])]);
        };
        if !has_relation(filter) {
            return Ok(vec![filter.clone()]);
        }
        let query = Query {
            filter: Some(filter.clone()),
            select: Some(model.primary_key.clone()),
            ..Query::default()
        };
        let keys = self.fetch(&model.name, &query, &[])?;
        Ok(keys
            .chunks(32)
            .map(|chunk| {
                Filter::Or(
                    chunk
                        .iter()
                        .map(|r| {
                            Filter::And(
                                model
                                    .primary_key
                                    .iter()
                                    .map(|f| Filter::eq(f.clone(), scalar(r, f)))
                                    .collect(),
                            )
                        })
                        .collect(),
                )
            })
            .collect())
    }

    /// Resolves the parent a to-one relation points at and copies its key into `values`.
    fn point_at(&mut self, link: &Link, nested: Nested, values: &mut Row) -> Result<()> {
        let parent = match nested {
            Nested::Create(mut writes) if writes.len() == 1 => {
                self.create_row(&link.target.name, writes.remove(0))?
            }
            Nested::Connect(mut keys) if keys.len() == 1 => self
                .row_by_key(&link.target.name, &keys.remove(0))?
                .ok_or(OrmError::NotFound)?,
            Nested::Disconnect(_) if link.nullable => {
                values.extend(link.local.iter().map(|f| (f.clone(), Value::Null)));
                return Ok(());
            }
            _ => {
                return invalid(
                    "a to-one relation takes one create or connect, or a disconnect when optional",
                );
            }
        };
        for (local, remote) in link.local.iter().zip(&link.remote) {
            values.insert(
                local.clone(),
                parent.get(remote).cloned().unwrap_or(Value::Null),
            );
        }
        Ok(())
    }
    /// Applies a nested write to the records that point at `row`.
    fn attach(&mut self, row: &Row, link: &Link, nested: Nested, creating: bool) -> Result<()> {
        let parent_key: Vec<(String, Value)> = link
            .remote
            .iter()
            .zip(&link.local)
            .map(|(remote, local)| {
                (
                    remote.clone(),
                    row.get(local).cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        let owned = |key: &Key| Filter::And(vec![Filter::key(key), Filter::key(&parent_key)]);
        let exactly_one = |affected: u64| {
            if affected == 1 {
                Ok(())
            } else {
                Err(OrmError::NotFound)
            }
        };
        match nested {
            Nested::Create(writes) => {
                for mut write in writes {
                    write.values.retain(|(f, _)| !link.remote.contains(f));
                    write.values.extend(parent_key.clone());
                    self.create_row(&link.target.name, write)?;
                }
            }
            Nested::Connect(keys) => {
                let values: Row = parent_key.iter().cloned().collect();
                for key in keys {
                    exactly_one(self.update_where(link.target, &Filter::key(&key), &values)?)?;
                }
            }
            Nested::Disconnect(keys) if !creating && link.nullable => {
                let values: Row = link
                    .remote
                    .iter()
                    .map(|f| (f.clone(), Value::Null))
                    .collect();
                for key in keys {
                    exactly_one(self.update_where(link.target, &owned(&key), &values)?)?;
                }
            }
            Nested::Delete(keys) if !creating => {
                for key in keys {
                    exactly_one(self.delete_where(link.target, &owned(&key))?)?;
                }
            }
            _ => {
                return invalid(
                    "this nested write does not apply here (disconnect needs an optional relation)",
                );
            }
        }
        Ok(())
    }

    fn create_row(&mut self, model_name: &str, write: Write) -> Result<Row> {
        let schema = self.schema.clone();
        let model = find_model(&schema, model_name)?;
        let mut values: Row = write.values.into_iter().collect();
        let mut later = Vec::new();
        for (relation, nested) in write.nested {
            let link = link(&schema, model, &relation)?;
            if link.owns_key {
                self.point_at(&link, nested, &mut values)?;
            } else {
                later.push((link, nested));
            }
        }
        for (field, scalar) in model.scalars() {
            if values.contains_key(field) {
                continue;
            }
            let value = match &scalar.default {
                Some(DefaultValue::Uuid) => random_uuid()?,
                Some(DefaultValue::Now) => Value::Timestamp(now_micros()),
                // The database runs it.
                Some(DefaultValue::Call(_)) => continue,
                Some(DefaultValue::Literal(value)) => value.clone(),
                None if scalar.nullable => Value::Null,
                None => return invalid(format!("`{model_name}.{field}` is required")),
            };
            values.insert(field.to_string(), value);
        }
        let mut builder = Builder::new(&schema);
        let (mut columns, mut places) = (Vec::new(), Vec::new());
        for (field, value) in &values {
            columns.push(column(model, "", field)?);
            places.push(builder.bind(value.clone()));
        }
        let text = format!(
            "INSERT INTO {} ({}) VALUES ({}) RETURNING *",
            table(model),
            columns.join(", "),
            places.join(", ")
        );
        let (names, mut rows, _) = self.run(text, builder.params)?;
        // The stored row is authoritative: triggers may have changed what was sent.
        if let Some(stored) = rows.pop() {
            for (name, value) in names.iter().zip(stored) {
                if let Some((field, _)) = model.scalars().find(|(_, s)| &s.column == name) {
                    values.insert(field.to_string(), value);
                }
            }
        }
        for (link, nested) in later {
            self.attach(&values, &link, nested, true)?;
        }
        Ok(values)
    }
    fn update_row(&mut self, model_name: &str, key: &Key, write: Write) -> Result<Key> {
        let schema = self.schema.clone();
        let model = find_model(&schema, model_name)?;
        let mut row = self
            .row_by_key(model_name, key)?
            .ok_or(OrmError::NotFound)?;
        let mut values: Row = write.values.into_iter().collect();
        let mut later = Vec::new();
        for (relation, nested) in write.nested {
            let link = link(&schema, model, &relation)?;
            if link.owns_key {
                self.point_at(&link, nested, &mut values)?;
            } else {
                later.push((link, nested));
            }
        }
        let identity = primary_key(model, &row);
        if !values.is_empty() && self.update_where(model, &Filter::key(&identity), &values)? != 1 {
            return Err(OrmError::NotFound);
        }
        row.extend(values);
        for (link, nested) in later {
            self.attach(&row, &link, nested, false)?;
        }
        Ok(primary_key(model, &row))
    }
    fn reload(&mut self, model: &str, key: &Key, query: &Query) -> Result<Record> {
        self.find_unique(model, key, query)?
            .ok_or(OrmError::NotFound)
    }

    /// Creates a record and everything nested in it, atomically. Client-side `@default`
    /// values fill fields the write leaves out.
    pub fn create(&mut self, model: &str, write: Write, query: &Query) -> Result<Record> {
        self.transaction(|orm| {
            let row = orm.create_row(model, write)?;
            let key = primary_key(find_model(&orm.schema.clone(), model)?, &row);
            orm.reload(model, &key, query)
        })
    }
    /// Creates many records in one transaction and returns how many.
    pub fn create_many(&mut self, model: &str, writes: Vec<Write>) -> Result<u64> {
        // ponytail: one INSERT per record; batch into multi-row VALUES when bulk load matters.
        self.transaction(|orm| {
            let count = writes.len() as u64;
            for write in writes {
                orm.create_row(model, write)?;
            }
            Ok(count)
        })
    }
    pub fn update(
        &mut self,
        model: &str,
        key: &Key,
        write: Write,
        query: &Query,
    ) -> Result<Record> {
        self.transaction(|orm| {
            let key = orm.update_row(model, key, write)?;
            orm.reload(model, &key, query)
        })
    }
    pub fn upsert(
        &mut self,
        model: &str,
        key: &Key,
        create: Write,
        update: Write,
        query: &Query,
    ) -> Result<Record> {
        self.transaction(|orm| {
            let key = if orm.row_by_key(model, key)?.is_some() {
                orm.update_row(model, key, update)?
            } else {
                let row = orm.create_row(model, create)?;
                primary_key(find_model(&orm.schema.clone(), model)?, &row)
            };
            orm.reload(model, &key, query)
        })
    }
    /// Deletes one record and returns it as it was.
    pub fn delete(&mut self, model: &str, key: &Key, query: &Query) -> Result<Record> {
        self.transaction(|orm| {
            let record = orm.reload(model, key, query)?;
            let schema = orm.schema.clone();
            let found = find_model(&schema, model)?;
            let identity: Key = found
                .primary_key
                .iter()
                .map(|f| (f.clone(), scalar(&record, f)))
                .collect();
            // A select may have dropped key fields from the record; the lookup key still works.
            let filter = if identity.iter().any(|(_, v)| *v == Value::Null) {
                Filter::key(key)
            } else {
                Filter::key(&identity)
            };
            match orm.delete_where(found, &filter)? {
                1 => Ok(record),
                _ => Err(OrmError::NotFound),
            }
        })
    }
    pub fn update_many(
        &mut self,
        model: &str,
        filter: Option<&Filter>,
        values: Vec<(String, Value)>,
    ) -> Result<u64> {
        self.transaction(|orm| {
            let schema = orm.schema.clone();
            let found = find_model(&schema, model)?;
            let values: Row = values.into_iter().collect();
            let mut affected = 0;
            for filter in orm.plain_filters(found, filter)? {
                affected += orm.update_where(found, &filter, &values)?;
            }
            Ok(affected)
        })
    }
    pub fn delete_many(&mut self, model: &str, filter: Option<&Filter>) -> Result<u64> {
        self.transaction(|orm| {
            let schema = orm.schema.clone();
            let found = find_model(&schema, model)?;
            let mut affected = 0;
            for filter in orm.plain_filters(found, filter)? {
                affected += orm.delete_where(found, &filter)?;
            }
            Ok(affected)
        })
    }

    /// One row of aggregates over the matching records, in the order asked.
    pub fn aggregate(
        &mut self,
        model: &str,
        filter: Option<&Filter>,
        aggregates: &[Aggregate],
    ) -> Result<Vec<Value>> {
        Ok(self
            .group_by(model, &[], filter, aggregates)?
            .pop()
            .map(|(_, values)| values)
            .unwrap_or_default())
    }
    pub fn count(&mut self, model: &str, filter: Option<&Filter>) -> Result<u64> {
        match self.aggregate(model, filter, &[Aggregate::Count])?.first() {
            Some(Value::Int(n)) => Ok(*n as u64),
            _ => Ok(0),
        }
    }
    /// Aggregates per distinct combination of `by`, ordered by those fields.
    pub fn group_by(
        &mut self,
        model: &str,
        by: &[String],
        filter: Option<&Filter>,
        aggregates: &[Aggregate],
    ) -> Result<Vec<(Vec<Value>, Vec<Value>)>> {
        let schema = self.schema.clone();
        let found = find_model(&schema, model)?;
        if by.is_empty() && aggregates.is_empty() {
            return invalid("nothing to aggregate");
        }
        let mut builder = Builder::new(&schema);
        let keys = by
            .iter()
            .map(|f| column(found, "t0", f))
            .collect::<Result<Vec<_>>>()?;
        let mut outputs: Vec<String> = keys
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{k} AS {}", quote(&format!("g{i}"))))
            .collect();
        for (i, aggregate) in aggregates.iter().enumerate() {
            let call = match aggregate {
                Aggregate::Count => "COUNT(*)".to_string(),
                Aggregate::Sum(f) => format!("SUM({})", column(found, "t0", f)?),
                Aggregate::Avg(f) => format!("AVG({})", column(found, "t0", f)?),
                Aggregate::Min(f) => format!("MIN({})", column(found, "t0", f)?),
                Aggregate::Max(f) => format!("MAX({})", column(found, "t0", f)?),
            };
            outputs.push(format!("{call} AS {}", quote(&format!("a{i}"))));
        }
        let mut text = format!("SELECT {} FROM {} AS t0", outputs.join(", "), table(found));
        if let Some(filter) = filter {
            text += &format!(" WHERE {}", builder.filter(found, "t0", filter, 0)?);
        }
        if !keys.is_empty() {
            text += &format!(" GROUP BY {0} ORDER BY {0}", keys.join(", "));
        }
        let (_, rows, _) = self.run(text, builder.params)?;
        Ok(rows
            .into_iter()
            .map(|mut row| {
                let values = row.split_off(by.len().min(row.len()));
                (row, values)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
/// Lets the checked-in generated client name this crate the way a dependent crate does.
#[cfg(test)]
extern crate self as db_orm;
#[cfg(test)]
#[rustfmt::skip]
mod generated_shop;

/// Native graph, text-search and JSON operations, addressed by model and field name.
impl<E: Executor> Orm<E> {
    /// A record's fields by field name, from a stored row keyed by column name. Columns the
    /// model does not declare (such as `__edge_id` on traversal results) keep their name.
    fn record_of(model: &Model, row: db_core::Row) -> Record {
        row.into_iter()
            .map(|(column, value)| {
                let field = model
                    .scalars()
                    .find(|(_, s)| s.column == column)
                    .map(|(name, _)| name.to_string());
                (field.unwrap_or(column), Node::Value(value))
            })
            .collect()
    }
    fn primary_values(&mut self, model: &Model, key: &Key) -> Result<Vec<Value>> {
        let direct: Option<Vec<Value>> = (key.len() == model.primary_key.len())
            .then(|| {
                model
                    .primary_key
                    .iter()
                    .map(|f| {
                        key.iter()
                            .find(|(name, _)| name == f)
                            .map(|(_, v)| v.clone())
                    })
                    .collect()
            })
            .flatten();
        match direct {
            Some(values) => Ok(values),
            None => {
                let row = self
                    .row_by_key(&model.name, key)?
                    .ok_or(OrmError::NotFound)?;
                Ok(primary_key(model, &row)
                    .into_iter()
                    .map(|(_, v)| v)
                    .collect())
            }
        }
    }
    /// Records reachable from `start` over an edge model within `hops` steps. They are
    /// records of the edge's `to` model, or of its `from` model when `inbound`.
    pub fn traverse(
        &mut self,
        edge_model: &str,
        start: &[Value],
        hops: usize,
        inbound: bool,
    ) -> Result<Vec<Record>> {
        let schema = self.schema.clone();
        let model = find_model(&schema, edge_model)?;
        let Some(edge) = &model.edge else {
            return invalid(format!("`{edge_model}` is not an edge model"));
        };
        // A second step would read one model's keys as the other's.
        if edge.from_model != edge.to_model && hops > 1 {
            return invalid(format!(
                "`{edge_model}` joins two models, so it is walked one step: hops is 0 or 1"
            ));
        }
        let reached = find_model(
            &schema,
            if inbound {
                &edge.from_model
            } else {
                &edge.to_model
            },
        )?;
        let operation = Operation::Traverse {
            table: model.canonical(),
            start: start.to_vec(),
            hops,
            inbound,
        };
        match self
            .executor
            .execute(self.transaction, request_id(), operation)?
        {
            Output::Records(rows) => Ok(rows
                .into_iter()
                .map(|row| Self::record_of(reached, row))
                .collect()),
            _ => invalid("unexpected response to traverse"),
        }
    }
    /// Full-text matches of `text` in a `@@search` index, best first, with their scores.
    pub fn search(
        &mut self,
        model: &str,
        index: &str,
        text: &str,
        limit: usize,
    ) -> Result<Vec<(Record, f64)>> {
        let schema = self.schema.clone();
        let found = find_model(&schema, model)?;
        if !found.search.iter().any(|s| s.name == index) {
            return invalid(format!("`{model}` has no search index `{index}`"));
        }
        let operation = Operation::Search {
            table: found.canonical(),
            index: index.into(),
            query: text.into(),
            limit,
        };
        match self
            .executor
            .execute(self.transaction, request_id(), operation)?
        {
            Output::Search(hits) => Ok(hits
                .into_iter()
                .map(|hit| (Self::record_of(found, hit.row), hit.score))
                .collect()),
            _ => invalid("unexpected response to search"),
        }
    }
    /// Replaces the value at `path` inside a JSON field, or removes it when `replacement` is
    /// `None`, leaving sibling paths (including ones this session may not read) untouched.
    pub fn patch_json(
        &mut self,
        model: &str,
        key: &Key,
        field: &str,
        path: &str,
        replacement: Option<Value>,
    ) -> Result<()> {
        self.transaction(|orm| {
            let schema = orm.schema.clone();
            let found = find_model(&schema, model)?;
            let Some(scalar) = found.scalar(field) else {
                return invalid(format!("`{model}` has no scalar field `{field}`"));
            };
            let operation = Operation::PatchJson {
                table: found.canonical(),
                key: orm.primary_values(found, key)?,
                field: scalar.column.clone(),
                path: path.into(),
                replacement,
            };
            orm.executor
                .execute(orm.transaction, request_id(), operation)?;
            Ok(())
        })
    }
}
