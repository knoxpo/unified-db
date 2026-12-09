//! The Studio's database side. `udb studio FILE` starts the web interface in `studio/`,
//! which runs `udb _studio-session FILE` and talks to it in lines of JSON: one request,
//! one reply. Connection URLs are read from the environment here and never sent on.
use crate::{Name, Result, Table, ident, introspect, qualified, redis::Redis, redis::Reply, stats};
use postgres::{Client, SimpleQueryMessage};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    time::Instant,
};
use udb_schema::{Schema, StoragePolicy};

/// Page sizes the data view offers.
const PAGE_SIZES: [u64; 3] = [25, 50, 100];
const MAX_PAGE: u64 = 10_000;
/// The most rows a console statement shows.
const MAX_ROWS: usize = 5_000;
/// The most characters of one value sent to the browser; the rest is counted, not sent.
const MAX_CELL: usize = 4_096;
/// The most keys one page of a Redis model looks through.
const MAX_SCAN: usize = 20_000;
const MAX_REQUEST: usize = 1024 * 1024;
/// The most rows one relationship adds to one record of the graph.
const GRAPH_FAN: usize = 25;
const MAX_NODES: usize = 200;
const MAX_HOPS: u64 = 3;
/// The name of the one PostgreSQL database of a schema without a `datasource` block.
const DEFAULT: &str = "default";
/// Commands that would change what the shared connection is, or never answer.
const REFUSED: [&str; 14] = [
    "AUTH",
    "CLIENT",
    "HELLO",
    "MONITOR",
    "PSUBSCRIBE",
    "PSYNC",
    "QUIT",
    "RESET",
    "SELECT",
    "SHUTDOWN",
    "SSUBSCRIBE",
    "SUBSCRIBE",
    "SYNC",
    "WAIT",
];

fn sql<T>(result: std::result::Result<T, postgres::Error>) -> Result<T> {
    result.map_err(|e| match e.as_db_error() {
        Some(db) => format!("PostgreSQL: {}", db.message()),
        None => format!("PostgreSQL: {e}"),
    })
}

/// One value for the browser: `null`, or text cut to [`MAX_CELL`] characters.
fn cell(text: Option<&str>) -> Value {
    match text {
        None => Value::Null,
        Some(text) => match text.char_indices().nth(MAX_CELL) {
            None => text.into(),
            Some((at, _)) => format!(
                "{}… (+{} characters)",
                &text[..at],
                text[at..].chars().count()
            )
            .into(),
        },
    }
}

/// A table's name as the Studio shows and sends it: bare in `public`, else `schema.table`.
fn shown(name: &Name) -> String {
    match name.0.as_str() {
        "public" => name.1.clone(),
        schema => format!("{schema}.{}", name.1),
    }
}

/// The statement behind one page of a table. Every name in it comes from the database's own
/// catalog and is quoted; a page is one of [`PAGE_SIZES`] rows, read one past to see whether
/// more follow. The primary key ends the order, so pages do not overlap.
pub fn browse_query(
    tables: &BTreeMap<Name, Table>,
    table: &str,
    page: u64,
    page_size: u64,
    sort: Option<&str>,
    descending: bool,
) -> Result<(String, Vec<String>)> {
    let (name, found) = tables
        .iter()
        .find(|(name, _)| shown(name) == table)
        .ok_or_else(|| format!("the database has no table `{table}`"))?;
    if !PAGE_SIZES.contains(&page_size) || page > MAX_PAGE {
        return Err("a page is 25, 50 or 100 rows, up to page 10000".into());
    }
    let columns: Vec<String> = found.columns.iter().map(|c| c.name.clone()).collect();
    if columns.is_empty() {
        return Err(format!("table `{table}` has no columns"));
    }
    let mut order = Vec::new();
    if let Some(sort) = sort {
        if !columns.iter().any(|c| c == sort) {
            return Err(format!("table `{table}` has no column `{sort}`"));
        }
        let direction = if descending { " DESC" } else { "" };
        order.push(format!("{}{direction} NULLS LAST", ident(sort)));
    }
    order.extend(
        found
            .primary_key
            .iter()
            .filter(|key| sort != Some(key.as_str()))
            .map(|key| ident(key)),
    );
    let order = match order.is_empty() {
        true => String::new(),
        false => format!(" ORDER BY {}", order.join(", ")),
    };
    let select: Vec<String> = columns
        .iter()
        .map(|c| format!("{}::text", ident(c)))
        .collect();
    Ok((
        format!(
            "SELECT {} FROM {}{order} LIMIT {} OFFSET {}",
            select.join(", "),
            qualified(name),
            page_size + 1,
            page * page_size
        ),
        columns,
    ))
}

/// A row of `table` read from parameter `$n`, a JSON object of column values. PostgreSQL
/// converts each value to its column's type, so no statement spells a type or a value.
fn record(table: &Name, n: usize) -> String {
    format!(
        "jsonb_populate_record(NULL::{}, ${n}::text::jsonb)",
        qualified(table)
    )
}

fn find<'a>(tables: &'a BTreeMap<Name, Table>, table: &str) -> Result<(&'a Name, &'a Table)> {
    tables
        .iter()
        .find(|(name, _)| shown(name) == table)
        .ok_or_else(|| format!("the database has no table `{table}`"))
}

/// The statement of one record change: `insert` takes the new values as `$1`; `update` the
/// changed values as `$1` and the key as `$2`; `delete` the key as `$1`. A row is found by
/// its whole primary key, so a table without one is changed in the console instead.
pub fn write_query(
    tables: &BTreeMap<Name, Table>,
    table: &str,
    change: &str,
    columns: &[String],
) -> Result<String> {
    let (name, found) = find(tables, table)?;
    if let Some(unknown) = columns
        .iter()
        .find(|c| !found.columns.iter().any(|known| &known.name == *c))
    {
        return Err(format!("table `{table}` has no column `{unknown}`"));
    }
    let list = |names: &[String]| {
        names
            .iter()
            .map(|c| ident(c))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let at = |n: usize| {
        if found.primary_key.is_empty() {
            return Err(format!(
                "table `{table}` has no primary key to find one row by; change it in the SQL console"
            ));
        }
        let key = list(&found.primary_key);
        Ok(format!(
            "WHERE ({key}) = (SELECT {key} FROM {})",
            record(name, n)
        ))
    };
    let (target, set) = (qualified(name), list(columns));
    match change {
        "insert" if columns.is_empty() => Ok(format!("INSERT INTO {target} DEFAULT VALUES")),
        "insert" => Ok(format!(
            "INSERT INTO {target} ({set}) SELECT {set} FROM {}",
            record(name, 1)
        )),
        "update" if columns.is_empty() => Err("nothing was changed".into()),
        "update" => Ok(format!(
            "UPDATE {target} SET ({set}) = (SELECT {set} FROM {}) {}",
            record(name, 1),
            at(2)?
        )),
        "delete" => Ok(format!("DELETE FROM {target} {}", at(1)?)),
        _ => Err("a record change is insert, update or delete".into()),
    }
}

/// The form's values as the JSON object [`record`] reads. A value is text as PostgreSQL
/// prints it or null; a JSON column's text is the JSON itself.
fn record_json(found: &Table, values: &Value) -> Result<(Vec<String>, String)> {
    let mut object = serde_json::Map::new();
    let empty = serde_json::Map::new();
    let values = match values {
        Value::Null => &empty,
        other => other
            .as_object()
            .ok_or("values are an object of column values")?,
    };
    for (column, value) in values {
        let json = found
            .columns
            .iter()
            .any(|c| &c.name == column && matches!(c.ty.as_str(), "json" | "jsonb"));
        let value = match value {
            Value::Null => Value::Null,
            Value::String(text) if json => {
                serde_json::from_str(text).map_err(|e| format!("`{column}` is not JSON: {e}"))?
            }
            Value::String(text) => text.as_str().into(),
            _ => return Err(format!("`{column}` is text or null")),
        };
        object.insert(column.clone(), value);
    }
    Ok((
        object.keys().cloned().collect(),
        Value::Object(object).to_string(),
    ))
}

/// A console line as Redis arguments: words, with `"…"` and `'…'` holding spaces. Inside
/// double quotes `\"`, `\\`, `\n`, `\r` and `\t` are escapes.
pub fn redis_args(line: &str) -> Result<Vec<String>> {
    let (mut args, mut current, mut open) = (Vec::new(), String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                open = true;
                loop {
                    match chars.next() {
                        None => return Err(format!("a {c} quote is not closed")),
                        Some(end) if end == c => break,
                        Some('\\') if c == '"' => current.push(match chars.next() {
                            Some('n') => '\n',
                            Some('r') => '\r',
                            Some('t') => '\t',
                            Some(other) => other,
                            None => return Err("a \" quote is not closed".into()),
                        }),
                        Some(other) => current.push(other),
                    }
                }
            }
            c if c.is_whitespace() => {
                if open || !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                    open = false;
                }
            }
            c => current.push(c),
        }
    }
    if open || !current.is_empty() {
        args.push(current);
    }
    match args.first() {
        None => Err("write a Redis command, such as HGETALL task:1".into()),
        Some(command) if REFUSED.contains(&command.to_ascii_uppercase().as_str()) => Err(format!(
            "{} would change or block the connection the Studio shares; use redis-cli for it",
            command.to_ascii_uppercase()
        )),
        Some(_) => Ok(args),
    }
}

/// A reply inside another reply, as one line of text.
fn reply_text(reply: &Reply) -> Value {
    fn nested(reply: &Reply) -> Value {
        match reply {
            Reply::Nil => Value::Null,
            Reply::Int(n) => json!(n),
            Reply::Text(text) => json!(text),
            Reply::Array(items) => items.iter().map(nested).collect(),
        }
    }
    match reply {
        Reply::Nil => Value::Null,
        Reply::Int(n) => cell(Some(&n.to_string())),
        Reply::Text(text) => cell(Some(text)),
        array => cell(Some(&nested(array).to_string())),
    }
}

/// A reply as the rows the console shows: an array is a numbered list.
fn reply_rows(reply: &Reply) -> (Vec<&'static str>, Vec<Vec<Value>>, bool) {
    match reply {
        Reply::Array(items) => (
            vec!["#", "value"],
            items
                .iter()
                .take(MAX_ROWS)
                .enumerate()
                .map(|(i, item)| vec![json!((i + 1).to_string()), reply_text(item)])
                .collect(),
            items.len() > MAX_ROWS,
        ),
        scalar => (vec!["result"], vec![vec![reply_text(scalar)]], false),
    }
}

struct Source {
    name: String,
    redis: bool,
    /// The datasource's own part of the schema.
    part: Schema,
    /// The variable that holds its URL.
    url_env: String,
}

pub struct Session {
    sources: Vec<Source>,
    postgres: BTreeMap<String, Client>,
    redis: BTreeMap<String, Redis>,
    /// What `catalog` last read, which is what `browse` may name.
    tables: BTreeMap<String, BTreeMap<Name, Table>>,
}

impl Session {
    pub fn open(file: &str) -> Result<Self> {
        let source = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
        let schema =
            udb_schema::parse_at(&source, Path::new(file)).map_err(|e| format!("{file}:{e}"))?;
        let sources = match schema.datasources.is_empty() {
            true => vec![Source {
                name: DEFAULT.into(),
                redis: false,
                part: schema.clone(),
                url_env: "DATABASE_URL".into(),
            }],
            false => schema
                .datasources
                .iter()
                .map(|d| Source {
                    name: d.name.clone(),
                    redis: d.provider == "redis",
                    part: schema.narrow(&d.name),
                    // DATABASE_URL would name none of several in particular.
                    url_env: match (&d.url_env, schema.datasources.len()) {
                        (Some(name), _) => name.clone(),
                        (None, 1) => "DATABASE_URL".into(),
                        (None, _) => String::new(),
                    },
                })
                .collect(),
        };
        Ok(Session {
            sources,
            postgres: BTreeMap::new(),
            redis: BTreeMap::new(),
            tables: BTreeMap::new(),
        })
    }

    fn source(&self, request: &Value) -> Result<&Source> {
        let name = request["datasource"].as_str().unwrap_or_default();
        self.sources
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("the schema declares no datasource `{name}`"))
    }

    fn url(source: &Source) -> Result<String> {
        if source.url_env.is_empty() {
            return Err(format!(
                "datasource `{}` needs `url env(\"NAME\")`: the schema has several, so DATABASE_URL names none of them",
                source.name
            ));
        }
        std::env::var(&source.url_env).map_err(|_| {
            format!(
                "datasource `{}` reads its URL from {}, which is not set; set it and start the Studio again",
                source.name, source.url_env
            )
        })
    }

    /// The datasource's connection, made on first use and again after it broke.
    fn postgres(&mut self, name: &str) -> Result<&mut Client> {
        if self.postgres.get(name).is_some_and(|c| c.is_closed()) {
            self.postgres.remove(name);
        }
        if !self.postgres.contains_key(name) {
            let source = self
                .sources
                .iter()
                .find(|s| s.name == name)
                .ok_or("no such datasource")?;
            let mut client = introspect::connect(&Self::url(source)?)?;
            let caps = introspect::caps(&mut client)?;
            if !source.part.datasources.is_empty() {
                introspect::check_version(&source.part, &caps)?;
            }
            self.postgres.insert(name.into(), client);
        }
        Ok(self.postgres.get_mut(name).expect("inserted above"))
    }

    /// Runs `work` on the datasource's Redis connection. A failure drops the connection, so
    /// a timed-out or half-read reply never answers the next command.
    fn redis<T>(&mut self, name: &str, work: impl FnOnce(&mut Redis) -> Result<T>) -> Result<T> {
        if !self.redis.contains_key(name) {
            let source = self
                .sources
                .iter()
                .find(|s| s.name == name)
                .ok_or("no such datasource")?;
            self.redis
                .insert(name.into(), Redis::connect(&Self::url(source)?)?);
        }
        let result = work(self.redis.get_mut(name).expect("inserted above"));
        // Reconnecting is cheap; telling a server's error reply from a broken stream is not.
        if result.is_err() {
            self.redis.remove(name);
        }
        result
    }

    fn sources(&self) -> Value {
        let sources: Vec<Value> = self
            .sources
            .iter()
            .map(|s| {
                let declared = s.part.datasource();
                json!({
                    "name": s.name,
                    "provider": if s.redis { "redis" } else { "postgresql" },
                    "versions": declared.map(|d| d.versions.clone()).unwrap_or_default(),
                    "url_env": s.url_env,
                    "configured": !s.url_env.is_empty() && std::env::var_os(&s.url_env).is_some(),
                    "models": s.part.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({"kind": "Sources", "sources": sources})
    }

    fn catalog(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let name = source.name.clone();
        if source.redis {
            // A model is the hashes under its key prefix; the schema file is their catalog.
            let tables: Vec<Value> = source
                .part
                .models
                .iter()
                .map(|m| {
                    let columns: Vec<Value> = m
                        .scalars()
                        .map(|(field, s)| json!({"name": field, "data_type": udb_schema::type_name(&s.ty), "nullable": s.nullable}))
                        .collect();
                    json!({
                        "name": m.table, "model": m.name, "columns": columns,
                        "primary_key": m.primary_key, "foreign_keys": [], "storage": "Durable",
                        "ttl": m.ttl,
                    })
                })
                .collect();
            return Ok(json!({"kind": "Catalog", "tables": tables}));
        }
        let models: BTreeMap<String, String> = source
            .part
            .models
            .iter()
            .map(|m| (m.table.clone(), m.name.clone()))
            .collect();
        let state = introspect::state(self.postgres(&name)?)?;
        let enums: Vec<Value> = state
            .enums
            .iter()
            .map(|(name, values)| json!({"name": name, "values": values}))
            .collect();
        let live = state.tables;
        let tables: Vec<Value> = live
            .iter()
            .map(|(table, found)| {
                let columns: Vec<Value> = found
                    .columns
                    .iter()
                    .map(|c| json!({"name": c.name, "data_type": c.ty, "nullable": c.nullable}))
                    .collect();
                let keys: Vec<Value> = found
                    .foreign_keys
                    .iter()
                    .map(|k| json!({"columns": k.columns, "parent_table": shown(&k.parent), "parent_columns": k.parent_columns}))
                    .collect();
                let storage = match found.unlogged {
                    true => StoragePolicy::MemoryOnly,
                    false => StoragePolicy::Durable,
                };
                json!({
                    "name": shown(table), "namespace": table.0, "columns": columns,
                    "model": (table.0 == "public").then(|| models.get(&table.1)).flatten(),
                    "primary_key": found.primary_key, "foreign_keys": keys, "storage": storage,
                    // udb's own bookkeeping, such as the migration history.
                    "system": table.1.starts_with("_udb_"),
                })
            })
            .collect();
        self.tables.insert(name, live);
        Ok(json!({"kind": "Catalog", "tables": tables, "enums": enums}))
    }

    fn browse(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let table = request["table"]
            .as_str()
            .ok_or("browse needs a table")?
            .to_string();
        let page = request["page"].as_u64().unwrap_or(0);
        let page_size = request["page_size"].as_u64().unwrap_or(PAGE_SIZES[0]);
        if redis {
            return self.browse_keys(&name, &table, page, page_size);
        }
        if !self.tables.contains_key(&name) {
            self.catalog(request)?;
        }
        let (query, columns) = browse_query(
            &self.tables[&name],
            &table,
            page,
            page_size,
            request["sort"].as_str(),
            request["descending"].as_bool().unwrap_or(false),
        )?;
        let found = sql(self.postgres(&name)?.query(&query, &[]))?;
        let rows: Vec<Vec<Value>> = found
            .iter()
            .take(page_size as usize)
            .map(|row| {
                (0..columns.len())
                    .map(|i| cell(row.get::<_, Option<&str>>(i)))
                    .collect()
            })
            .collect();
        Ok(
            json!({"kind": "Rows", "columns": columns, "rows": rows, "more": found.len() > page_size as usize}),
        )
    }

    /// One page of a Redis model: the hashes under its prefix, as `SCAN` finds them. `SCAN`
    /// has no order and no offset, so a page is counted from the start of the scan.
    fn browse_keys(&mut self, name: &str, table: &str, page: u64, page_size: u64) -> Result<Value> {
        if !PAGE_SIZES.contains(&page_size) || page > MAX_PAGE {
            return Err("a page is 25, 50 or 100 rows, up to page 10000".into());
        }
        let source = self
            .sources
            .iter()
            .find(|s| s.name == name)
            .ok_or("no such datasource")?;
        let model = source
            .part
            .models
            .iter()
            .find(|m| m.table == table)
            .ok_or_else(|| format!("datasource `{name}` has no model stored as `{table}`"))?;
        let fields: Vec<String> = model
            .scalars()
            .map(|(field, _)| field.to_string())
            .collect();
        let (skip, want) = ((page * page_size) as usize, page_size as usize + 1);
        let prefix = format!("{table}:");
        self.redis(name, |redis| {
            let (mut keys, mut cursor, mut seen) = (Vec::new(), "0".to_string(), 0usize);
            loop {
                let reply = redis.command(&["SCAN", &cursor, "MATCH", &format!("{prefix}*"), "COUNT", "500"])?;
                let [next, batch] = reply.items() else {
                    return Err("Redis: SCAN answered in an unexpected shape".into());
                };
                keys.extend(batch.items().iter().filter_map(Reply::text).map(str::to_string));
                seen += batch.items().len().max(1);
                cursor = next.text().unwrap_or("0").to_string();
                if cursor == "0" || keys.len() >= skip + want || seen >= MAX_SCAN {
                    break;
                }
            }
            let scanned_out = cursor != "0" && keys.len() < skip + want;
            let more = keys.len() > skip + want - 1;
            let mut rows = Vec::new();
            for key in keys.iter().skip(skip).take(want - 1) {
                let hash = redis.command(&["HGETALL", key])?;
                let stored: BTreeMap<&str, &str> = hash
                    .items()
                    .chunks(2)
                    .filter_map(|pair| Some((pair.first()?.text()?, pair.get(1)?.text()?)))
                    .collect();
                // -1 is a key without an expiry; -2 one that expired since the scan.
                let ttl = match redis.command(&["TTL", key])? {
                    Reply::Int(seconds) if seconds >= 0 => cell(Some(&seconds.to_string())),
                    _ => Value::Null,
                };
                let mut row = vec![cell(key.strip_prefix(&prefix)), ttl];
                row.extend(fields.iter().map(|f| cell(stored.get(f.as_str()).copied())));
                rows.push(row);
            }
            let mut columns = vec!["key".to_string(), "ttl".to_string()];
            columns.extend(fields.iter().cloned());
            Ok(json!({
                "kind": "Rows", "columns": columns, "rows": rows, "more": more,
                "note": scanned_out.then(|| format!("stopped after looking through {MAX_SCAN} keys")),
            }))
        })
    }

    /// One console entry: SQL statements for PostgreSQL, one command for Redis.
    fn query(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let query = request["query"].as_str().ok_or("query needs text")?;
        if redis {
            let args = redis_args(query)?;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            return self.redis(&name, |redis| {
                let reply = redis.command(&args)?;
                let (columns, rows, truncated) = reply_rows(&reply);
                Ok(json!({"kind": "Rows", "columns": columns, "rows": rows, "truncated": truncated}))
            });
        }
        // ponytail: the driver holds the whole result before the row limit applies. Read
        // through a portal if someone's SELECT of a huge table makes that matter.
        let messages = sql(self.postgres(&name)?.simple_query(query))?;
        let (mut columns, mut rows, mut affected, mut truncated) =
            (Vec::new(), Vec::new(), 0u64, false);
        for message in &messages {
            match message {
                // Each statement's result replaces the one before: the console shows the last.
                SimpleQueryMessage::RowDescription(described) => {
                    columns = described.iter().map(|c| c.name().to_string()).collect();
                    rows.clear();
                    truncated = false;
                }
                SimpleQueryMessage::Row(row) if rows.len() < MAX_ROWS => {
                    rows.push((0..row.len()).map(|i| cell(row.get(i))).collect::<Vec<_>>());
                }
                SimpleQueryMessage::Row(_) => truncated = true,
                SimpleQueryMessage::CommandComplete(count) => affected = *count,
                _ => {}
            }
        }
        // A statement that changed something invalidates what `browse` knows of the tables.
        self.tables.remove(&name);
        Ok(match columns.is_empty() {
            true => json!({"kind": "Done", "affected": affected}),
            false => {
                json!({"kind": "Rows", "columns": columns, "rows": rows, "truncated": truncated})
            }
        })
    }

    /// One record change from the data view's form, in a transaction that keeps it only
    /// when it changed exactly the one row.
    fn write(&mut self, request: &Value, change: &str) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let table = request["table"]
            .as_str()
            .ok_or("a record change needs a table")?
            .to_string();
        // Several records are deleted together: every key removes its one row, or none goes.
        let keys: Vec<Value> = match request["keys"].as_array() {
            Some(keys) if change == "delete" && keys.len() <= 100 => keys.clone(),
            Some(_) => return Err("up to 100 records are deleted at once".into()),
            None => vec![request["key"].clone()],
        };
        if redis {
            // ponytail: Redis keys go one by one, not atomically; MULTI if that matters.
            for key in &keys {
                let mut one = request.clone();
                one["key"] = key.clone();
                self.write_hash(&name, &table, &one, change)?;
            }
            return Ok(json!({"kind": "Done", "affected": keys.len()}));
        }
        if !self.tables.contains_key(&name) {
            self.catalog(request)?;
        }
        let (_, found) = find(&self.tables[&name], &table)?;
        let (columns, values) = record_json(found, &request["values"])?;
        let keys = keys
            .iter()
            .map(|key| Ok(record_json(found, key)?.1))
            .collect::<Result<Vec<String>>>()?;
        let query = write_query(&self.tables[&name], &table, change, &columns)?;
        let mut work = sql(self.postgres(&name)?.transaction())?;
        for key in &keys {
            let affected = sql(match change {
                "insert" if columns.is_empty() => work.execute(&query, &[]),
                "insert" => work.execute(&query, &[&values]),
                "update" => work.execute(&query, &[&values, key]),
                _ => work.execute(&query, &[key]),
            })?;
            if affected != 1 {
                return Err(format!(
                    "a change matched {affected} rows, so nothing was changed"
                ));
            }
        }
        sql(work.commit())?;
        Ok(json!({"kind": "Done", "affected": keys.len()}))
    }

    /// A record change on a Redis model: its hash under `table:key`.
    fn write_hash(
        &mut self,
        name: &str,
        table: &str,
        request: &Value,
        change: &str,
    ) -> Result<Value> {
        let source = self
            .sources
            .iter()
            .find(|s| s.name == name)
            .ok_or("no such datasource")?;
        let model = source
            .part
            .models
            .iter()
            .find(|m| m.table == table)
            .ok_or_else(|| format!("datasource `{name}` has no model stored as `{table}`"))?;
        let ttl = model.ttl;
        let fields: Vec<&str> = model.scalars().map(|(field, _)| field).collect();
        let empty = serde_json::Map::new();
        let values = request["values"].as_object().unwrap_or(&empty);
        let (mut set, mut unset) = (Vec::new(), Vec::new());
        for (field, value) in values {
            if !fields.contains(&field.as_str()) {
                return Err(format!("model `{table}` has no field `{field}`"));
            }
            match value {
                Value::Null => unset.push(field.as_str()),
                Value::String(text) => set.extend([field.as_str(), text.as_str()]),
                _ => return Err(format!("`{field}` is text or null")),
            }
        }
        let id = request["key"]["key"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("a record needs its key")?;
        let key = format!("{table}:{id}");
        self.redis(name, |redis| {
            let exists = redis.command(&["EXISTS", &key])? == Reply::Int(1);
            match change {
                "insert" if exists => return Err(format!("`{key}` already exists")),
                "insert" if set.is_empty() => return Err("a hash needs at least one field".into()),
                "update" | "delete" if !exists => return Err(format!("`{key}` is gone")),
                "delete" => {
                    redis.command(&["DEL", &key])?;
                }
                "insert" | "update" => {
                    if !set.is_empty() {
                        let mut args = vec!["HSET", key.as_str()];
                        args.extend(&set);
                        redis.command(&args)?;
                    }
                    if !unset.is_empty() {
                        let mut args = vec!["HDEL", key.as_str()];
                        args.extend(&unset);
                        redis.command(&args)?;
                    }
                    if let (true, Some(seconds)) = (change == "insert", ttl) {
                        redis.command(&["EXPIRE", &key, &seconds.to_string()])?;
                    }
                }
                _ => return Err("a record change is insert, update or delete".into()),
            }
            Ok(json!({"kind": "Done", "affected": 1}))
        })
    }

    /// The records around a start record, following foreign keys: `outbound` to the rows a
    /// record points at, `inbound` to the rows that point at it, up to [`MAX_HOPS`] steps.
    /// Without a start key the table's first rows start it.
    fn graph(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        if source.redis {
            return Err("a Redis datasource has no foreign keys to follow".into());
        }
        let name = source.name.clone();
        let table = request["table"]
            .as_str()
            .ok_or("graph needs a table")?
            .to_string();
        let hops = request["hops"].as_u64().unwrap_or(1).clamp(1, MAX_HOPS);
        let outbound = request["outbound"].as_bool().unwrap_or(true);
        let inbound = request["inbound"].as_bool().unwrap_or(true);
        // Read again each time: a foreign key added since the last look is an edge.
        self.catalog(request)?;
        let tables = self.tables[&name].clone();
        let (start, found) = find(&tables, &table)?;
        let select = |t: &Name| format!("SELECT to_jsonb(t)::text FROM {} t", qualified(t));
        let pairs = |own: &[String], other: &[String], of: &Name| {
            let own: Vec<String> = own.iter().map(|c| format!("t.{}", ident(c))).collect();
            let other: Vec<String> = other.iter().map(|c| format!("r.{}", ident(c))).collect();
            format!(
                "WHERE ({}) = (SELECT {} FROM {} r)",
                own.join(", "),
                other.join(", "),
                record(of, 1)
            )
        };
        let order = match found.primary_key.is_empty() {
            true => String::new(),
            false => format!(
                " ORDER BY {}",
                found
                    .primary_key
                    .iter()
                    .map(|c| ident(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let client = self.postgres(&name)?;
        let mut statements: Vec<String> = Vec::new();
        let mut read =
            |client: &mut Client, query: String, record: Option<&str>| -> Result<Vec<Value>> {
                let rows = sql(match record {
                    Some(record) => client.query(&query, &[&record]),
                    None => client.query(&query, &[]),
                })?;
                if !statements.contains(&query) {
                    statements.push(query);
                }
                rows.iter()
                    .map(|r| {
                        serde_json::from_str(r.get::<_, &str>(0))
                            .map_err(|e| format!("PostgreSQL: {e}"))
                    })
                    .collect()
            };
        let first = match request["key"].as_object().filter(|key| !key.is_empty()) {
            Some(_) => {
                let (_, key) = record_json(found, &request["key"])?;
                if found.primary_key.is_empty() {
                    return Err(format!("table `{table}` has no primary key to start from"));
                }
                let query = format!(
                    "{} {}",
                    select(start),
                    pairs(&found.primary_key, &found.primary_key, start)
                );
                read(client, query, Some(&key))?
            }
            None => read(
                client,
                format!("{}{order} LIMIT {GRAPH_FAN}", select(start)),
                None,
            )?,
        };
        // A record is known by its table and primary key, or the whole row without one.
        let identity = |t: &Name, row: &Value| -> Vec<Value> {
            match tables[t].primary_key.as_slice() {
                [] => vec![row.clone()],
                key => key.iter().map(|c| row[c].clone()).collect(),
            }
        };
        let (mut nodes, mut edges, mut partial) = (Vec::new(), Vec::new(), false);
        let mut seen: Vec<(Name, Vec<Value>)> = Vec::new();
        let mut frontier: Vec<(Name, Value)> = Vec::new();
        let mut add = |t: &Name, row: Value, frontier: &mut Vec<(Name, Value)>| -> bool {
            let id = (t.clone(), identity(t, &row));
            if seen.contains(&id) {
                return true;
            }
            if seen.len() >= MAX_NODES {
                return false;
            }
            let shown_row: serde_json::Map<String, Value> = row
                .as_object()
                .into_iter()
                .flatten()
                .map(|(column, value)| {
                    let text = match value {
                        Value::Null => None,
                        Value::String(text) => Some(text.clone()),
                        other => Some(other.to_string()),
                    };
                    (column.clone(), cell(text.as_deref()))
                })
                .collect();
            nodes.push(json!({"table": shown(t), "key": id.1, "row": shown_row}));
            seen.push(id);
            frontier.push((t.clone(), row));
            true
        };
        for row in first {
            partial |= !add(start, row, &mut frontier);
        }
        // ponytail: one query for each record and relationship. Batch a hop into one query
        // per relationship if graphs of hundreds of records feel slow.
        for _ in 0..hops {
            let mut next = Vec::new();
            for (at, row) in std::mem::take(&mut frontier) {
                let text = row.to_string();
                let from = identity(&at, &row);
                if outbound {
                    for key in &tables[&at].foreign_keys {
                        if !tables.contains_key(&key.parent) {
                            continue;
                        }
                        let query = format!(
                            "{} {} LIMIT 1",
                            select(&key.parent),
                            pairs(&key.parent_columns, &key.columns, &at)
                        );
                        for parent in read(client, query, Some(&text))? {
                            let to = identity(&key.parent, &parent);
                            if add(&key.parent, parent, &mut next) {
                                edges.push(json!({
                                    "from_table": shown(&at), "from": from,
                                    "to_table": shown(&key.parent), "to": to,
                                    "label": key.columns.join(", "),
                                }));
                            } else {
                                partial = true;
                            }
                        }
                    }
                }
                if inbound {
                    for (child, definition) in &tables {
                        for key in definition.foreign_keys.iter().filter(|k| k.parent == at) {
                            let query = format!(
                                "{} {} LIMIT {}",
                                select(child),
                                pairs(&key.columns, &key.parent_columns, &at),
                                GRAPH_FAN + 1
                            );
                            let found = read(client, query, Some(&text))?;
                            partial |= found.len() > GRAPH_FAN;
                            for row in found.into_iter().take(GRAPH_FAN) {
                                let to = identity(child, &row);
                                if add(child, row, &mut next) {
                                    edges.push(json!({
                                        "from_table": shown(child), "from": to,
                                        "to_table": shown(&at), "to": from,
                                        "label": key.columns.join(", "),
                                    }));
                                } else {
                                    partial = true;
                                }
                            }
                        }
                    }
                }
            }
            frontier = next;
        }
        let mut unique: Vec<Value> = Vec::new();
        for edge in edges {
            if !unique.contains(&edge) {
                unique.push(edge);
            }
        }
        Ok(json!({
            "kind": "Graph", "nodes": nodes, "edges": unique, "partial": partial,
            "statements": statements,
        }))
    }

    /// The diagrams `udb generate` writes for this datasource's part of the schema, as
    /// Mermaid text: entities, classes, use cases and one sequence a model with rules.
    fn diagrams(&self, request: &Value) -> Result<Value> {
        use udb_schema::diagram::{Format, Kind, generate};
        let source = self.source(request)?;
        let files =
            generate(&source.part, Format::Mermaid, &Kind::ALL).map_err(|e| e.to_string())?;
        let diagrams: Vec<Value> = files
            .iter()
            .map(|file| json!({"name": file.path.trim_end_matches(".mmd"), "source": file.body}))
            .collect();
        Ok(json!({"kind": "Diagrams", "diagrams": diagrams}))
    }

    fn stats(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let sample = match redis {
            true => stats::Sample::Redis(self.redis(&name, stats::redis)?),
            false => stats::Sample::Postgresql(Box::new(stats::postgres(self.postgres(&name)?)?)),
        };
        Ok(json!({"kind": "Stats", "stats": sample}))
    }

    /// Answers one request. Every reply carries the request's id and how long it took.
    pub fn answer(&mut self, request: &Value) -> Value {
        let started = Instant::now();
        let result = match request["action"].as_str() {
            Some("sources") => Ok(self.sources()),
            Some("catalog") => self.catalog(request),
            Some("browse") => self.browse(request),
            Some("query") => self.query(request),
            Some("stats") => self.stats(request),
            Some(change @ ("insert" | "update" | "delete")) => self.write(request, change),
            Some("graph") => self.graph(request),
            Some("diagrams") => self.diagrams(request),
            _ => Err("unknown action".into()),
        };
        let mut reply = match result {
            Ok(reply) => reply,
            Err(error) => json!({"error": error}),
        };
        reply["ok"] = json!(reply.get("error").is_none());
        reply["request_id"] = request["request_id"].clone();
        reply["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
        reply
    }
}

/// Reads requests, one JSON object a line, and writes one reply line for each.
pub fn serve(file: &str, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut session = Session::open(file)?;
    loop {
        let mut line = Vec::new();
        let read = std::io::Read::take(&mut input, MAX_REQUEST as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > MAX_REQUEST {
            return Err("a Studio request is at most 1 MiB".into());
        }
        let reply = match serde_json::from_slice::<Value>(&line) {
            Ok(request) if request.is_object() => session.answer(&request),
            _ => json!({"ok": false, "error": "a request is one JSON object on a line"}),
        };
        writeln!(output, "{reply}")
            .and_then(|()| output.flush())
            .map_err(|e| e.to_string())?;
    }
}

/// Where the web interface lives: `UDB_STUDIO_DIR`, else `studio/` of the checkout this
/// binary was built from.
fn directory() -> Result<PathBuf> {
    let directory = match std::env::var_os("UDB_STUDIO_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studio"),
    };
    match directory.join("server.ts").is_file() {
        true => Ok(directory),
        false => Err(format!(
            "the Studio's files are not at {}; set UDB_STUDIO_DIR to the studio directory",
            directory.display()
        )),
    }
}

/// Starts the web interface and waits for it. The schema is read first, so a mistake in it
/// is reported here and not in a browser.
pub fn launch(file: &str, port: u16, open: bool) -> Result<()> {
    Session::open(file)?;
    let directory = directory()?;
    let bun = |args: &[&str]| {
        std::process::Command::new("bun")
            .args(args)
            .current_dir(&directory)
            .status()
            .map_err(|e| format!("the Studio runs on Bun, which did not start ({e}); install it from https://bun.sh"))
    };
    if !directory.join("node_modules").is_dir()
        && !bun(&["install", "--frozen-lockfile"])?.success()
    {
        return Err("bun install failed in the Studio directory".into());
    }
    let file = std::fs::canonicalize(file).map_err(|e| format!("{file}: {e}"))?;
    let bridge = std::env::current_exe().map_err(|e| e.to_string())?;
    let (file, bridge, port) = (
        file.to_string_lossy(),
        bridge.to_string_lossy(),
        port.to_string(),
    );
    let mut args = vec![
        "run",
        "server.ts",
        "--schema",
        &file,
        "--bridge",
        &bridge,
        "--port",
        &port,
    ];
    if open {
        args.push("--open");
    }
    match bun(&args)?.success() {
        true => Ok(()),
        false => Err("the Studio stopped with an error".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Column;

    fn tables() -> BTreeMap<Name, Table> {
        let column = |name: &str| Column {
            name: name.into(),
            ty: "text".into(),
            nullable: true,
            default: None,
            was: None,
        };
        let orders = Table {
            columns: vec![column("id"), column("placed at"), column("we\"ird")],
            primary_key: vec!["id".into()],
            ..Table::default()
        };
        let logs = Table {
            columns: vec![column("line")],
            ..Table::default()
        };
        [
            (("public".to_string(), "orders".to_string()), orders),
            (("t_acme".to_string(), "logs".to_string()), logs),
        ]
        .into()
    }

    #[test]
    fn a_record_change_names_only_catalog_columns_and_finds_one_row_by_its_key() {
        let tables = tables();
        let record = "jsonb_populate_record(NULL::\"public\".\"orders\", $";
        assert_eq!(
            write_query(&tables, "orders", "update", &["we\"ird".into()]).unwrap(),
            format!(
                "UPDATE \"public\".\"orders\" SET (\"we\"\"ird\") = (SELECT \"we\"\"ird\" FROM {record}1::text::jsonb)) \
                 WHERE (\"id\") = (SELECT \"id\" FROM {record}2::text::jsonb))"
            )
        );
        assert_eq!(
            write_query(&tables, "orders", "delete", &[]).unwrap(),
            format!(
                "DELETE FROM \"public\".\"orders\" WHERE (\"id\") = (SELECT \"id\" FROM {record}1::text::jsonb))"
            )
        );
        assert_eq!(
            write_query(&tables, "t_acme.logs", "insert", &[]).unwrap(),
            "INSERT INTO \"t_acme\".\"logs\" DEFAULT VALUES"
        );
        for (table, change, columns) in [
            ("orders", "update", vec!["id = 1; --"]),
            ("orders", "update", vec![]),
            ("orders", "truncate", vec!["id"]),
            ("orders\"", "insert", vec!["id"]),
            // No primary key: no way to say which row.
            ("t_acme.logs", "update", vec!["line"]),
            ("t_acme.logs", "delete", vec![]),
        ] {
            let columns: Vec<String> = columns.into_iter().map(String::from).collect();
            assert!(
                write_query(&tables, table, change, &columns).is_err(),
                "{table} {change}"
            );
        }
        // A value is data: it travels as a parameter, and only a JSON column's text is parsed.
        let (columns, values) = record_json(
            &tables[&("public".into(), "orders".into())],
            &json!({"id": "1'; DROP", "placed at": null}),
        )
        .unwrap();
        assert_eq!(columns, ["id", "placed at"]);
        assert_eq!(values, r#"{"id":"1'; DROP","placed at":null}"#);
    }

    #[test]
    fn a_page_names_only_catalog_tables_and_columns_and_is_bounded() {
        let tables = tables();
        let (query, columns) =
            browse_query(&tables, "orders", 2, 25, Some("placed at"), true).unwrap();
        assert_eq!(
            query,
            "SELECT \"id\"::text, \"placed at\"::text, \"we\"\"ird\"::text FROM \"public\".\"orders\" \
             ORDER BY \"placed at\" DESC NULLS LAST, \"id\" LIMIT 26 OFFSET 50"
        );
        assert_eq!(columns, ["id", "placed at", "we\"ird"]);
        // Sorting by the key does not name it twice; a table without a key has no order.
        let (by_key, _) = browse_query(&tables, "orders", 0, 50, Some("id"), false).unwrap();
        assert!(
            by_key.ends_with("ORDER BY \"id\" NULLS LAST LIMIT 51 OFFSET 0"),
            "{by_key}"
        );
        let (plain, _) = browse_query(&tables, "t_acme.logs", 0, 100, None, false).unwrap();
        assert_eq!(
            plain,
            "SELECT \"line\"::text FROM \"t_acme\".\"logs\" LIMIT 101 OFFSET 0"
        );
        for (table, page, size, sort) in [
            ("orders; DROP TABLE orders", 0, 25, None),
            ("\"orders\"", 0, 25, None),
            ("logs", 0, 25, None),
            ("orders", 0, 25, Some("id; DROP TABLE orders")),
            ("orders", 0, 25, Some("id DESC")),
            ("orders", 0, 26, None),
            ("orders", 0, 1_000_000, None),
            ("orders", MAX_PAGE + 1, 25, None),
        ] {
            assert!(
                browse_query(&tables, table, page, size, sort, false).is_err(),
                "{table} {page} {size} {sort:?}"
            );
        }
    }

    #[test]
    fn a_console_line_splits_into_arguments_and_connection_commands_are_refused() {
        assert_eq!(redis_args("HGETALL task:1").unwrap(), ["HGETALL", "task:1"]);
        assert_eq!(
            redis_args("  SET  k \"a b\\n\\\"c\\\"\" 'd \"e\" \\n' \"\" ").unwrap(),
            ["SET", "k", "a b\n\"c\"", "d \"e\" \\n", ""]
        );
        for wrong in ["", "   ", "GET \"open", "GET 'open", "GET \"x\\"] {
            assert!(redis_args(wrong).is_err(), "{wrong:?}");
        }
        for refused in [
            "select 1",
            "SUBSCRIBE news",
            "Monitor",
            "hello 3",
            "client reply off",
            "auth x",
        ] {
            let error = redis_args(refused).unwrap_err();
            assert!(error.contains("redis-cli"), "{refused}: {error}");
        }
    }

    #[test]
    fn replies_become_rows_and_long_values_are_cut_not_dropped() {
        let reply = Reply::Array(vec![
            Reply::Text("a".into()),
            Reply::Nil,
            Reply::Int(3),
            Reply::Array(vec![Reply::Text("x".into()), Reply::Int(1), Reply::Nil]),
        ]);
        let (columns, rows, truncated) = reply_rows(&reply);
        assert_eq!((columns, truncated), (vec!["#", "value"], false));
        assert_eq!(
            json!(rows),
            json!([["1", "a"], ["2", null], ["3", "3"], ["4", "[\"x\",1,null]"]])
        );
        assert_eq!(json!(reply_rows(&Reply::Nil).1), json!([[null]]));
        let many = Reply::Array(vec![Reply::Int(1); MAX_ROWS + 1]);
        let (_, rows, truncated) = reply_rows(&many);
        assert_eq!((rows.len(), truncated), (MAX_ROWS, true));

        assert_eq!(cell(None), Value::Null);
        assert_eq!(cell(Some("é")), json!("é"));
        let long = "é".repeat(MAX_CELL + 10);
        let cut = cell(Some(&long));
        let cut = cut.as_str().unwrap();
        assert!(
            cut.starts_with(&"é".repeat(MAX_CELL)) && cut.ends_with("… (+10 characters)"),
            "{}",
            cut.len()
        );
    }

    #[test]
    fn a_session_lists_sources_and_answers_mistakes_without_a_server() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("schema.udb");
        std::fs::write(
            &file,
            "datasource main {\n  provider \"postgresql\"\n  url env(\"UDB_STUDIO_TEST_UNSET_PG\")\n}\n\
             datasource cache {\n  provider \"redis\"\n  url env(\"UDB_STUDIO_TEST_UNSET_REDIS\")\n}\n\
             model User in main {\n  id Int @id\n}\n\
             model Session in cache {\n  id Text @id\n  user Int\n  @@map(\"sess\")\n  @@ttl(60)\n}\n",
        )
        .unwrap();
        let requests = [
            json!({"request_id": "1", "action": "sources"}),
            json!({"request_id": "2", "action": "catalog", "datasource": "cache"}),
            json!({"request_id": "3", "action": "catalog", "datasource": "nope"}),
            json!({"request_id": "4", "action": "stats", "datasource": "main"}),
            json!({"request_id": "5", "action": "query", "datasource": "cache", "query": "SELECT 1"}),
            json!({"request_id": "6", "action": "drop everything"}),
        ];
        let mut input: Vec<u8> = requests
            .iter()
            .flat_map(|r| format!("{r}\n").into_bytes())
            .collect();
        input.extend_from_slice(b"not json\n[1]\n");
        let mut output = Vec::new();
        serve(file.to_str().unwrap(), &input[..], &mut output).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 8, "one reply a request");
        // Diagrams come from the schema file alone: no server is asked.
        let drawn = Session::open(file.to_str().unwrap())
            .unwrap()
            .answer(&json!({"action": "diagrams", "datasource": "main"}));
        let names: Vec<&str> = drawn["diagrams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert!(names.starts_with(&["er", "class"]), "{drawn}");
        assert!(
            drawn["diagrams"][1]["source"]
                .as_str()
                .unwrap()
                .contains("classDiagram")
        );
        let sources = &replies[0]["sources"];
        assert_eq!(
            (
                sources[0]["name"].as_str(),
                sources[0]["provider"].as_str(),
                sources[0]["configured"].as_bool()
            ),
            (Some("main"), Some("postgresql"), Some(false))
        );
        assert_eq!(sources[1]["models"], json!(["Session"]));
        // The URL variable is named, and nothing the environment holds is sent.
        assert_eq!(sources[1]["url_env"], "UDB_STUDIO_TEST_UNSET_REDIS");
        let cache = &replies[1]["tables"][0];
        assert_eq!(
            (cache["name"].as_str(), cache["ttl"].as_u64()),
            (Some("sess"), Some(60))
        );
        assert_eq!(
            cache["columns"][1],
            json!({"name": "user", "data_type": "Int", "nullable": false})
        );
        assert!(
            replies[2]["error"]
                .as_str()
                .unwrap()
                .contains("no datasource `nope`")
        );
        assert!(
            replies[3]["error"]
                .as_str()
                .unwrap()
                .contains("UDB_STUDIO_TEST_UNSET_PG, which is not set")
        );
        assert!(replies[4]["error"].as_str().unwrap().contains("redis-cli"));
        for (reply, id) in replies.iter().zip(["1", "2", "3", "4", "5", "6"]) {
            assert_eq!(reply["request_id"], id);
            assert_eq!(reply["ok"], json!(reply.get("error").is_none()));
        }
        assert_eq!(
            (replies[6]["ok"].as_bool(), replies[7]["ok"].as_bool()),
            (Some(false), Some(false))
        );
        assert!(Session::open("/nonexistent/schema.udb").is_err());
    }
}
