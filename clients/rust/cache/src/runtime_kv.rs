// udb:owned a907a316b62464a3 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
//! The runtime of a generated Rust client for a redis datasource, over redis-rs on Tokio. A
//! row is one hash; its unique values, indexes, defaults and relations are kept by the
//! function library `udb push` loads into the server. Nothing here holds storage logic:
//! every call encodes its arguments, runs one FCALL, and decodes the reply. A field travels
//! as its tagged value in JSON text (`{"Int":7}`, `{"Text":"a"}`, `"Null"`), the text the
//! TypeScript and Go clients store, so a row one client writes the others read.
#![allow(dead_code)]

use std::marker::PhantomData;

/// The connection every store shares: one socket, multiplexed, cheap to clone. Calls from
/// many tasks are pipelined on it. This file is yours: to reconnect after a lost connection,
/// make this `redis::aio::ConnectionManager` (feature `connection-manager` of the redis
/// crate), which is used the same way.
pub type Conn = redis::aio::MultiplexedConnection;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why the library, or this client before anything is sent, refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    Invalid,
    /// A key or unique value is taken.
    Conflict,
    /// A relation does not hold.
    Constraint,
    /// A push is rebuilding indexes.
    Busy,
    Range,
    /// A routine's `raise`.
    Raised,
    /// The server has no library: run `udb push`.
    Configuration,
    Other,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A refusal of the library, or of this client before anything is sent.
    #[error("{code:?}: {message}")]
    Refused { code: Code, message: String },
    /// The connection or the server failed the command.
    #[error(transparent)]
    Redis(#[from] redis::RedisError),
    /// The server answered with something this client cannot read.
    #[error("{0}")]
    Decode(String),
}

impl Error {
    /// The code of a refusal, or `None` for anything else.
    pub fn code(&self) -> Option<Code> {
        match self {
            Error::Refused { code, .. } => Some(*code),
            _ => None,
        }
    }
}

fn refused<T>(code: Code, message: impl Into<String>) -> Result<T> {
    Err(Error::Refused {
        code,
        message: message.into(),
    })
}

fn decode<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Decode(message.into()))
}

/// Reads a refusal of the library out of a server error: `UDB:<Code> <message>`.
fn refusal(error: redis::RedisError, function: &str) -> Error {
    let text = error.to_string();
    if let Some(at) = text.find("UDB:") {
        let rest = &text[at + 4..];
        // The code is the word after the mark; a driver may put a colon behind it.
        let end = rest.find(|c: char| !c.is_ascii_alphanumeric());
        let (code, message) = rest.split_at(end.unwrap_or(rest.len()));
        let message = message.trim_start_matches([':', ' ']);
        let message = message.split(" script: ").next().unwrap_or(message);
        let code = match code {
            "Invalid" => Code::Invalid,
            "Conflict" => Code::Conflict,
            "Constraint" => Code::Constraint,
            "Busy" => Code::Busy,
            "Range" => Code::Range,
            "Raised" => Code::Raised,
            "Configuration" => Code::Configuration,
            _ => Code::Other,
        };
        return Error::Refused {
            code,
            message: message.trim_end().to_string(),
        };
    }
    if text.to_lowercase().contains("function not found") {
        return Error::Refused {
            code: Code::Configuration,
            message: format!("the server has no function {function}: run udb push"),
        };
    }
    Error::Redis(error)
}

/// Runs one function of the library and gives its reply.
async fn call<'a>(
    conn: &Conn,
    lib: &str,
    name: &str,
    head: &[&str],
    values: impl IntoIterator<Item = &'a String>,
) -> Result<redis::Value> {
    let function = format!("{lib}_{name}");
    let mut command = redis::cmd("FCALL");
    command.arg(&function).arg(0);
    for arg in head {
        command.arg(arg);
    }
    for value in values {
        command.arg(value);
    }
    let mut conn = conn.clone();
    command
        .query_async(&mut conn)
        .await
        .map_err(|e| refusal(e, &function))
}

/// Sixteen random bytes in hex: what every `uuid()` default of one call is made from.
fn random() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

const NULL: &str = "\"Null\"";

fn reply_text(value: &redis::Value) -> Option<String> {
    match value {
        redis::Value::BulkString(bytes) => String::from_utf8(bytes.clone()).ok(),
        redis::Value::SimpleString(text) => Some(text.clone()),
        redis::Value::VerbatimString { text, .. } => Some(text.clone()),
        redis::Value::Int(n) => Some(n.to_string()),
        redis::Value::Okay => Some("OK".into()),
        _ => None,
    }
}

fn reply_list(value: redis::Value) -> Option<Vec<redis::Value>> {
    match value {
        redis::Value::Array(items) | redis::Value::Set(items) => Some(items),
        _ => None,
    }
}

// ---- values ----

/// A value as the library stores it, and read back.
pub trait Value: Sized {
    fn enc(&self) -> String;
    fn dec(text: &str) -> Result<Self>;
}

/// The body of a stored value whose tag is `tag`; an error for null or another tag.
fn untag<'a>(text: &'a str, tag: &str) -> Result<&'a str> {
    if text.is_empty() || text == NULL {
        return decode("a required column is null");
    }
    let body = text
        .strip_prefix("{\"")
        .and_then(|rest| rest.strip_prefix(tag))
        .and_then(|rest| rest.strip_prefix("\":"))
        .and_then(|rest| rest.strip_suffix('}'));
    match body {
        Some(body) => Ok(body),
        None => decode(format!(
            "a stored value is not a {tag}: {}",
            text.chars().take(60).collect::<String>()
        )),
    }
}

fn parsed<T: serde::de::DeserializeOwned>(body: &str, tag: &str) -> Result<T> {
    serde_json::from_str(body).or_else(|_| decode(format!("a stored value is not a {tag}")))
}

impl Value for bool {
    fn enc(&self) -> String {
        format!("{{\"Bool\":{self}}}")
    }
    fn dec(text: &str) -> Result<bool> {
        parsed(untag(text, "Bool")?, "Bool")
    }
}

impl Value for i64 {
    fn enc(&self) -> String {
        format!("{{\"Int\":{self}}}")
    }
    fn dec(text: &str) -> Result<i64> {
        untag(text, "Int")?
            .parse()
            .or_else(|_| decode("a stored value is not an Int"))
    }
}

impl Value for f64 {
    fn enc(&self) -> String {
        // JSON has no spelling for NaN or infinity; the library refuses this text. A whole
        // number is written without a fraction, as the other clients write it.
        match self.is_finite() {
            false => "{\"Float\":invalid}".into(),
            true if self.fract() == 0.0 && self.abs() < 1e15 => format!("{{\"Float\":{self:.0}}}"),
            true => format!("{{\"Float\":{self}}}"),
        }
    }
    fn dec(text: &str) -> Result<f64> {
        parsed(untag(text, "Float")?, "Float")
    }
}

impl Value for String {
    fn enc(&self) -> String {
        format!("{{\"Text\":{}}}", serde_json::Value::from(self.as_str()))
    }
    fn dec(text: &str) -> Result<String> {
        parsed(untag(text, "Text")?, "Text")
    }
}

impl Value for chrono::DateTime<chrono::Utc> {
    fn enc(&self) -> String {
        format!("{{\"Timestamp\":{}}}", self.timestamp_micros())
    }
    fn dec(text: &str) -> Result<Self> {
        let micros = untag(text, "Timestamp")?.parse().ok();
        micros
            .and_then(chrono::DateTime::from_timestamp_micros)
            .ok_or_else(|| Error::Decode("a stored value is not a Timestamp".into()))
    }
}

fn bytes(tag: &str, bytes: &[u8]) -> String {
    let parts: Vec<String> = bytes.iter().map(u8::to_string).collect();
    format!("{{\"{tag}\":[{}]}}", parts.join(","))
}

impl Value for Vec<u8> {
    fn enc(&self) -> String {
        bytes("Bytes", self)
    }
    fn dec(text: &str) -> Result<Vec<u8>> {
        parsed(untag(text, "Bytes")?, "Bytes")
    }
}

impl Value for uuid::Uuid {
    fn enc(&self) -> String {
        bytes("Uuid", self.as_bytes())
    }
    fn dec(text: &str) -> Result<uuid::Uuid> {
        let bytes: Vec<u8> = parsed(untag(text, "Uuid")?, "Uuid")?;
        uuid::Uuid::from_slice(&bytes).or_else(|_| decode("a stored value is not a UUID"))
    }
}

impl Value for serde_json::Value {
    fn enc(&self) -> String {
        format!("{{\"Json\":{self}}}")
    }
    fn dec(text: &str) -> Result<serde_json::Value> {
        parsed(untag(text, "Json")?, "Json")
    }
}

impl<T: Value> Value for Vec<T> {
    fn enc(&self) -> String {
        let parts: Vec<String> = self.iter().map(Value::enc).collect();
        format!("{{\"Array\":[{}]}}", parts.join(","))
    }
    fn dec(text: &str) -> Result<Vec<T>> {
        let parts: Vec<serde_json::Value> = parsed(untag(text, "Array")?, "Array")?;
        parts.iter().map(|part| T::dec(&part.to_string())).collect()
    }
}

/// A nullable value: `None` is null.
impl<T: Value> Value for Option<T> {
    fn enc(&self) -> String {
        match self {
            Some(value) => value.enc(),
            None => NULL.into(),
        }
    }
    fn dec(text: &str) -> Result<Option<T>> {
        match text.is_empty() || text == NULL {
            true => Ok(None),
            false => T::dec(text).map(Some),
        }
    }
}

/// Declares an enum of the schema: its values as the library stores them, as text.
#[allow(unused_macros)]
macro_rules! kv_enum {
    ($name:ident { $($variant:ident = $value:literal),* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($variant),*
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),*];

            /// The value as the schema spells it.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $value),*
                }
            }
        }

        impl $crate::runtime_kv::Value for $name {
            fn enc(&self) -> String {
                self.as_str().to_string().enc()
            }
            fn dec(text: &str) -> $crate::runtime_kv::Result<$name> {
                match String::dec(text)?.as_str() {
                    $($value => Ok($name::$variant),)*
                    other => Err($crate::runtime_kv::Error::Decode(format!(
                        "{other:?} is not a value of {}",
                        stringify!($name)
                    ))),
                }
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use kv_enum;

// ---- rows ----

/// The fields of one stored row, as the server gave them.
pub struct Fields(Vec<(String, String)>);

impl Fields {
    /// Reads one field; a field the row lacks reads as null.
    pub fn get<T: Value>(&self, name: &str) -> Result<T> {
        let found = self.0.iter().find(|(field, _)| field == name);
        T::dec(found.map_or("", |(_, value)| value)).map_err(|e| match e {
            Error::Decode(message) => Error::Decode(format!("{name}: {message}")),
            other => other,
        })
    }
}

/// What the generated code says of one model.
pub trait Row: Sized {
    /// A row to write. A `None` field takes its default, or null.
    type Input;
    type Key;
    const MODEL: &'static str;
    fn read(fields: &Fields) -> Result<Self>;
    /// The fields an input sets, and their values.
    fn write(input: &Self::Input, fields: &mut Vec<&'static str>, values: &mut Vec<String>);
    /// The values a key is sent as.
    fn key(key: &Self::Key, values: &mut Vec<String>);
}

/// One condition of a query, made by a field: `session::CUSTOMER_ID.eq(7)`.
pub struct Cond {
    field: &'static str,
    op: &'static str,
    value: String,
}

/// One field's new value in an update, made by a field: `session::NOTE.set("x")`.
pub struct Change {
    field: &'static str,
    value: String,
}

/// A field of a model: it makes conditions and changes with its own Rust type.
pub struct Field<T> {
    name: &'static str,
    holds: PhantomData<fn() -> T>,
}

impl<T> Clone for Field<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Field<T> {}

impl<T: Value> Field<T> {
    pub const fn new(name: &'static str) -> Field<T> {
        Field {
            name,
            holds: PhantomData,
        }
    }
    fn cond(self, op: &'static str, value: String) -> Cond {
        Cond {
            field: self.name,
            op,
            value,
        }
    }
    pub fn eq(self, value: impl Into<T>) -> Cond {
        self.cond("==", value.into().enc())
    }
    pub fn ne(self, value: impl Into<T>) -> Cond {
        self.cond("!=", value.into().enc())
    }
    pub fn lt(self, value: impl Into<T>) -> Cond {
        self.cond("<", value.into().enc())
    }
    pub fn lte(self, value: impl Into<T>) -> Cond {
        self.cond("<=", value.into().enc())
    }
    pub fn gt(self, value: impl Into<T>) -> Cond {
        self.cond(">", value.into().enc())
    }
    pub fn gte(self, value: impl Into<T>) -> Cond {
        self.cond(">=", value.into().enc())
    }
    pub fn is_null(self) -> Cond {
        self.cond("==", NULL.into())
    }
    pub fn set(self, value: impl Into<T>) -> Change {
        Change {
            field: self.name,
            value: value.into().enc(),
        }
    }
    pub fn set_null(self) -> Change {
        Change {
            field: self.name,
            value: NULL.into(),
        }
    }
}

/// What `find` reads: the rows that pass every condition, in the order of the index that
/// answers them (`desc` for the other way), at most `take` of them when set. The server
/// refuses a query that no key, unique value or index answers.
///
/// A model with `@@paging(offset)` takes `skip`: that many rows are passed over first, read
/// and thrown away each time, so skip + take is at most the model's max. A model with
/// `@@paging(cursor)` takes `after` in `find_page`. The server refuses either on a model
/// whose schema did not pick it.
#[derive(Default)]
pub struct Query {
    filter: Vec<Cond>,
    take: Option<u32>,
    desc: bool,
    skip: Option<u32>,
    after: Option<String>,
}

impl Query {
    pub fn new() -> Query {
        Query::default()
    }
    pub fn filter(mut self, cond: Cond) -> Query {
        self.filter.push(cond);
        self
    }
    pub fn take(mut self, take: u32) -> Query {
        self.take = Some(take);
        self
    }
    pub fn desc(mut self) -> Query {
        self.desc = true;
        self
    }
    pub fn skip(mut self, skip: u32) -> Query {
        self.skip = Some(skip);
        self
    }
    /// The cursor a page gave, for the page behind it.
    pub fn after(mut self, cursor: impl Into<String>) -> Query {
        self.after = Some(cursor.into());
        self
    }

    fn shape(&self) -> serde_json::Value {
        let filter: Vec<[&str; 2]> = self.filter.iter().map(|c| [c.field, c.op]).collect();
        let mut shape = serde_json::json!({ "w": filter });
        if let Some(take) = self.take.filter(|take| *take > 0) {
            shape["take"] = take.into();
        }
        if self.desc {
            shape["desc"] = true.into();
        }
        shape
    }
}

impl From<Cond> for Query {
    fn from(cond: Cond) -> Query {
        Query::new().filter(cond)
    }
}

/// One page of `find_page`: its rows, and the cursor to pass as `after` for the page behind
/// it, or `None` at the end.
#[derive(Debug, Clone)]
pub struct Page<R> {
    pub rows: Vec<R>,
    pub next: Option<String>,
}

/// When a row is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ttl {
    /// There is no such row.
    Missing,
    /// It stays for good.
    Forever,
    Seconds(u64),
}

/// The rows of one model.
pub struct Store<'a, R> {
    conn: &'a Conn,
    lib: &'static str,
    row: PhantomData<fn() -> R>,
}

impl<'a, R: Row> Store<'a, R> {
    pub fn new(conn: &'a Conn, lib: &'static str) -> Self {
        Store {
            conn,
            lib,
            row: PhantomData,
        }
    }

    async fn run(
        &self,
        op: &str,
        shape: serde_json::Value,
        values: &[String],
    ) -> Result<redis::Value> {
        let shape = shape.to_string();
        call(self.conn, self.lib, op, &[R::MODEL, &shape], values).await
    }

    /// Reads a reply of field, value, field, value.
    fn row(reply: redis::Value) -> Result<R> {
        let Some(flat) = reply_list(reply) else {
            return decode(format!("{}: the library answered with no row", R::MODEL));
        };
        let mut fields = Vec::with_capacity(flat.len() / 2);
        let mut flat = flat.iter();
        while let (Some(field), Some(value)) = (flat.next(), flat.next()) {
            if let (Some(field), Some(value)) = (reply_text(field), reply_text(value)) {
                fields.push((field, value));
            }
        }
        R::read(&Fields(fields)).map_err(|e| match e {
            Error::Decode(message) => Error::Decode(format!("{}: {message}", R::MODEL)),
            other => other,
        })
    }

    fn rows(reply: redis::Value) -> Result<Vec<R>> {
        let found = reply_list(reply).unwrap_or_default();
        found.into_iter().map(Self::row).collect()
    }

    fn key(key: &R::Key) -> Vec<String> {
        let mut values = Vec::new();
        R::key(key, &mut values);
        values
    }

    fn input(row: &R::Input) -> (serde_json::Value, Vec<String>) {
        let (mut fields, mut values) = (Vec::new(), Vec::new());
        R::write(row, &mut fields, &mut values);
        (serde_json::json!({ "f": fields, "rand": random() }), values)
    }

    /// The row with this key, or `None`.
    pub async fn get(&self, key: &R::Key) -> Result<Option<R>> {
        let reply = self
            .run("get", serde_json::json!({}), &Self::key(key))
            .await?;
        match reply {
            redis::Value::Nil => Ok(None),
            reply => Self::row(reply).map(Some),
        }
    }

    /// Writes the whole row, replacing any row with its key, and starts the model's `@@ttl`
    /// anew. A `None` field takes its default, or null. One call: a reader sees the old row
    /// or the new one, with its unique values and index entries, never a mix.
    pub async fn set(&self, row: &R::Input) -> Result<()> {
        let (shape, values) = Self::input(row);
        self.run("set", shape, &values).await.map(|_| ())
    }

    /// Writes a new row and gives it back with its defaults filled in. A key or unique value
    /// that is taken is refused with `Code::Conflict`.
    pub async fn create(&self, row: &R::Input) -> Result<R> {
        let (shape, values) = Self::input(row);
        Self::row(self.run("create", shape, &values).await?)
    }

    /// Changes the fields given of the row with this key and gives the row back; `None` when
    /// there is none. The key is not changed.
    pub async fn update(
        &self,
        key: &R::Key,
        changes: impl IntoIterator<Item = Change>,
    ) -> Result<Option<R>> {
        let (mut fields, mut values) = (Vec::new(), Self::key(key));
        for change in changes {
            fields.push(change.field);
            values.push(change.value);
        }
        let reply = self
            .run("update", serde_json::json!({ "f": fields }), &values)
            .await?;
        match reply {
            redis::Value::Nil => Ok(None),
            reply => Self::row(reply).map(Some),
        }
    }

    /// The rows that pass every condition of the query.
    pub async fn find(&self, query: impl Into<Query>) -> Result<Vec<R>> {
        let query = query.into();
        if query.after.is_some() {
            return refused(
                Code::Invalid,
                format!("{}: a cursor pages find_page, not find", R::MODEL),
            );
        }
        let mut shape = query.shape();
        if let Some(skip) = query.skip.filter(|skip| *skip > 0) {
            shape["skip"] = skip.into();
        }
        let values: Vec<String> = query.filter.into_iter().map(|c| c.value).collect();
        Self::rows(self.run("find", shape, &values).await?)
    }

    /// One page of the rows that pass every condition, on a model with `@@paging(cursor)`:
    /// at most `take` rows in the index's order, and the cursor to pass as `after` for the
    /// page behind it. A page reads its own rows only, however far in it is. The cursor is
    /// the index entry the page stopped at (the last value and the row's key), so rows
    /// written or removed between two pages neither repeat nor hide a row that stayed. It
    /// belongs to this filter and direction.
    pub async fn find_page(&self, query: impl Into<Query>) -> Result<Page<R>> {
        let query = query.into();
        if query.skip.is_some_and(|skip| skip > 0) {
            return refused(
                Code::Invalid,
                format!(
                    "{}: a query pages by a cursor or by skip, not both",
                    R::MODEL
                ),
            );
        }
        let mut shape = query.shape();
        shape["page"] = true.into();
        let mut values: Vec<String> = query.filter.into_iter().map(|c| c.value).collect();
        values.push(query.after.unwrap_or_default());
        let reply = self.run("find", shape, &values).await?;
        let mut parts = reply_list(reply).unwrap_or_default().into_iter();
        let (Some(rows), Some(next), None) = (parts.next(), parts.next(), parts.next()) else {
            return decode(format!("{}: the library answered with no page", R::MODEL));
        };
        Ok(Page {
            rows: Self::rows(rows)?,
            next: reply_text(&next),
        })
    }

    /// How many rows pass every condition.
    pub async fn count(&self, filter: impl IntoIterator<Item = Cond>) -> Result<i64> {
        let (mut shape, mut values) = (Vec::new(), Vec::new());
        for cond in filter {
            shape.push([cond.field, cond.op]);
            values.push(cond.value);
        }
        match self
            .run("count", serde_json::json!({ "w": shape }), &values)
            .await?
        {
            redis::Value::Int(count) => Ok(count),
            _ => decode(format!("{}: the library answered with no count", R::MODEL)),
        }
    }

    /// Removes the row, and what its relations say goes with it; false when there was none.
    pub async fn delete(&self, key: &R::Key) -> Result<bool> {
        let reply = self
            .run("delete", serde_json::json!({}), &Self::key(key))
            .await?;
        Ok(reply == redis::Value::Int(1))
    }

    /// When the row is removed.
    pub async fn ttl(&self, key: &R::Key) -> Result<Ttl> {
        match self
            .run("ttl", serde_json::json!({}), &Self::key(key))
            .await?
        {
            redis::Value::Int(-2) => Ok(Ttl::Missing),
            redis::Value::Int(-1) => Ok(Ttl::Forever),
            redis::Value::Int(seconds) if seconds >= 0 => Ok(Ttl::Seconds(seconds as u64)),
            _ => decode(format!("{}: the library answered with no expiry", R::MODEL)),
        }
    }

    /// Removes the row after `seconds`, or keeps it for good with `None`; false when there
    /// is no row.
    pub async fn expire(&self, key: &R::Key, seconds: Option<u64>) -> Result<bool> {
        let shape = match seconds {
            Some(0) => {
                return refused(
                    Code::Invalid,
                    "expire: 1 second or more, or None to keep the row",
                );
            }
            Some(seconds) => serde_json::json!({ "seconds": seconds }),
            None => serde_json::json!({}),
        };
        let reply = self.run("expire", shape, &Self::key(key)).await?;
        Ok(reply == redis::Value::Int(1))
    }
}

/// Runs a function or procedure of the library and gives its result as stored text, or
/// `None` for none.
pub async fn routine(
    conn: &Conn,
    lib: &str,
    name: &str,
    args: &[String],
) -> Result<Option<String>> {
    let name = format!("fn_{name}");
    let reply = call(conn, lib, &name, &[&random()], args).await?;
    Ok(reply_text(&reply))
}

/// The result of a function: `None` when it returns null.
pub async fn function<T: Value>(
    conn: &Conn,
    lib: &str,
    name: &str,
    args: &[String],
) -> Result<Option<T>> {
    let text = routine(conn, lib, name, args).await?;
    Option::<T>::dec(text.as_deref().unwrap_or(""))
}

/// Runs a procedure whose loop has `chunk`: each call handles one chunk of rows and answers
/// where it stopped, and the call is repeated from there until the rows are done. Each call
/// runs alone on the server; the calls together do not, so another client's writes may fall
/// between two of them, and a failure leaves the chunks before it made.
pub async fn chunked(conn: &Conn, lib: &str, name: &str, args: &[String]) -> Result<()> {
    let mut args = args.to_vec();
    args.push(String::new());
    loop {
        match routine(conn, lib, name, &args).await? {
            Some(next) if !next.is_empty() => {
                if let Some(cursor) = args.last_mut() {
                    *cursor = next;
                }
            }
            _ => return Ok(()),
        }
    }
}
