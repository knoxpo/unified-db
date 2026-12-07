use crate::{
    Failure, Result,
    fixture::{self, BATCH, Query},
    stats::Outcome,
    transport::{Endpoint, Http, Postgres, Redis},
};
use db_client::{Client, ClientConfig, ClientError, request_id};
use db_core::{
    Row, SearchFacet, SearchFilter, SearchIndex, SearchRequest, Value,
    wire::{Operation, Output},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Unified,
    Postgres,
    Redis,
    Elasticsearch,
    Meilisearch,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unified => "unified",
            Self::Postgres => "postgres",
            Self::Redis => "redis",
            Self::Elasticsearch => "elasticsearch",
            Self::Meilisearch => "meilisearch",
        }
    }
    pub fn supports(self, case: &str) -> bool {
        if fixture::SEARCH_NAMES.contains(&case) {
            return matches!(
                self,
                Self::Unified | Self::Elasticsearch | Self::Meilisearch
            ) && !(self == Self::Meilisearch && case == "or");
        }
        match case {
            "get" | "put" | "mixed" => matches!(self, Self::Unified | Self::Postgres | Self::Redis),
            "expire" => matches!(self, Self::Unified | Self::Redis),
            "durable_put" | "index" | "join" | "in" | "limit" | "batch" => {
                matches!(self, Self::Unified | Self::Postgres)
            }
            _ => false,
        }
    }
}
pub enum Engine {
    Unified(Box<Client>),
    Postgres(Postgres),
    Redis(Redis),
    Elastic(Http),
    Meili(Http),
}
fn udb(error: ClientError) -> Failure {
    let limit = match &error {
        ClientError::Database(db_core::Error::ResourceLimit(label)) => match label.as_str() {
            "instance memory" => Some("instance memory"),
            "transaction bytes" => Some("transaction bytes"),
            "scan rows" => Some("scan rows"),
            _ => None,
        },
        _ => None,
    };
    let outcome = match error {
        ClientError::Database(db_core::Error::ResourceLimit(_)) => Outcome::ResourceLimit,
        ClientError::Database(db_core::Error::Denied) => Outcome::Denied,
        ClientError::Database(db_core::Error::Busy { .. }) => Outcome::Busy,
        ClientError::Database(db_core::Error::Conflict) => Outcome::Conflict,
        ClientError::Database(
            db_core::Error::CommitUnknown
            | db_core::Error::UploadUnknown
            | db_core::Error::ReceiptExpired,
        ) => Outcome::Unknown,
        ClientError::Transport {
            request_id: Some(_),
            ..
        } => Outcome::Unknown,
        ClientError::Transport { source, .. }
            if matches!(
                source.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            Outcome::Timeout
        }
        _ => Outcome::Error,
    };
    Failure {
        outcome,
        message: limit.map_or_else(
            || format!("Unified DB {}; details redacted", outcome.name()),
            |limit| format!("Unified DB resource_limit: {limit}"),
        ),
    }
}
pub fn connect(kind: Kind, endpoint: &Endpoint) -> Result<Engine> {
    Ok(match kind {
        Kind::Unified => {
            if endpoint.plaintext {
                return Err(Failure::error("Unified DB has no plaintext transport"));
            }
            let config = ClientConfig {
                address: endpoint.address.clone(),
                server_name: endpoint.server_name.clone(),
                ca_cert: endpoint.ca_cert.clone(),
                client_cert: endpoint
                    .client_cert
                    .clone()
                    .ok_or_else(|| Failure::error("Unified DB client certificate required"))?,
                client_key: endpoint
                    .client_key
                    .clone()
                    .ok_or_else(|| Failure::error("Unified DB client key required"))?,
                timeout_ms: 5000,
            };
            Engine::Unified(Box::new(Client::connect(&config).map_err(udb)?))
        }
        Kind::Postgres => Engine::Postgres(Postgres::connect(endpoint)?),
        Kind::Redis => Engine::Redis(Redis::connect(endpoint)?),
        Kind::Elasticsearch => Engine::Elastic(Http::connect(endpoint)?),
        Kind::Meilisearch => Engine::Meili(Http::connect(endpoint)?),
    })
}
fn row(id: usize, generation: usize) -> Row {
    Row::from([
        ("id".into(), Value::Int(id as i64)),
        ("grp".into(), Value::Int((id / 10) as i64)),
        ("code".into(), Value::Text(format!("c{id:010}"))),
        (
            "body".into(),
            Value::Text(format!("{}:{generation}", fixture::payload(id))),
        ),
    ])
}
fn kv_row(id: usize, generation: usize) -> Row {
    Row::from([
        ("id".into(), Value::Int(id as i64)),
        (
            "body".into(),
            Value::Text(format!("{}:{generation}", fixture::payload(id))),
        ),
    ])
}
fn doc_row(id: usize) -> Row {
    fixture::document(id)
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                if let Some(n) = v.as_i64() {
                    Value::Int(n)
                } else {
                    Value::Text(v.as_str().unwrap().into())
                },
            )
        })
        .collect()
}
fn values(rows: Output) -> Result<Vec<Vec<String>>> {
    if let Output::Rows { rows, .. } = rows {
        rows.into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|v| match v {
                        Value::Int(n) => Ok(n.to_string()),
                        Value::Text(s) => Ok(s),
                        _ => Err(Failure::invalid("unexpected SQL value")),
                    })
                    .collect()
            })
            .collect()
    } else {
        Err(Failure::invalid("expected SQL rows"))
    }
}
fn wait(http: &mut Http, task: &Json) -> Result<()> {
    let id = task["taskUid"]
        .as_u64()
        .ok_or_else(|| Failure::invalid("missing indexing task id"))?;
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let state = http.call("GET", &format!("/tasks/{id}"), "application/json", b"")?;
        match state["status"].as_str() {
            Some("succeeded") => return Ok(()),
            Some("failed" | "canceled") => {
                return Err(Failure::error("indexing task failed; details redacted"));
            }
            Some("enqueued" | "processing") if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => return Err(Failure::error("indexing task invalid or deadline exceeded")),
        }
    }
}
impl Engine {
    pub fn sql(&mut self, query: &str) -> Result<Vec<Vec<String>>> {
        match self {
            Self::Unified(c) => {
                let output = c.sql(None, query, vec![]).map_err(udb)?;
                if matches!(output, Output::Rows { .. }) {
                    values(output)
                } else {
                    Ok(vec![])
                }
            }
            Self::Postgres(c) => c.query(query),
            _ => Err(Failure::error("SQL unsupported by engine")),
        }
    }
    pub fn prepare(&mut self, rows: usize, search: bool, volatile: bool) -> Result<()> {
        if volatile && matches!(self, Self::Unified(_) | Self::Postgres(_)) {
            let unified = matches!(self, Self::Unified(_));
            self.sql(&format!(
                "CREATE {}TABLE bench (id INTEGER PRIMARY KEY, body TEXT NOT NULL){}",
                if unified { "" } else { "UNLOGGED " },
                if unified {
                    " WITH (STORAGE = MEMORY_ONLY)"
                } else {
                    ""
                }
            ))?;
            self.sql("GRANT SELECT, INSERT, UPDATE, DELETE ON bench TO bench")?;
            for start in (0..rows).step_by(BATCH) {
                if let Self::Unified(c) = self {
                    c.atomic_batch(
                        request_id(),
                        (start..rows.min(start + BATCH))
                            .map(|id| Operation::Insert {
                                table: "bench".into(),
                                row: kv_row(id, 0),
                            })
                            .collect(),
                    )
                    .map_err(udb)?;
                } else {
                    let tuples = (start..rows.min(start + BATCH))
                        .map(|id| format!("({id},'{}:0')", fixture::payload(id)))
                        .collect::<Vec<_>>()
                        .join(",");
                    self.sql(&format!("INSERT INTO bench VALUES {tuples}"))?;
                }
            }
            return Ok(());
        }
        match self {
            Self::Unified(c) if search => {
                c.sql(None, "CREATE TABLE docs (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL, category TEXT NOT NULL, price INTEGER NOT NULL)", vec![]).map_err(udb)?;
                c.sql(
                    None,
                    "CREATE INDEX docs_category ON docs (category)",
                    vec![],
                )
                .map_err(udb)?;
                c.execute(
                    None,
                    request_id(),
                    Operation::CreateSearchIndex {
                        table: "docs".into(),
                        index: SearchIndex::new(
                            "text",
                            [("title".into(), 2.0), ("body".into(), 1.0)],
                        ),
                    },
                )
                .map_err(udb)?;
                c.sql(None, "GRANT SELECT ON docs TO bench", vec![])
                    .map_err(udb)?;
                for start in (0..rows).step_by(BATCH) {
                    c.atomic_batch(
                        request_id(),
                        (start..rows.min(start + BATCH))
                            .map(|id| Operation::Insert {
                                table: "docs".into(),
                                row: doc_row(id),
                            })
                            .collect(),
                    )
                    .map_err(udb)?;
                }
            }
            Self::Unified(_) | Self::Postgres(_) => {
                let udb = matches!(self, Self::Unified(_));
                let prefix = if volatile && !udb { "UNLOGGED " } else { "" };
                let suffix = if volatile && udb {
                    " WITH (STORAGE = MEMORY_ONLY)"
                } else {
                    ""
                };
                self.sql(&format!("CREATE {prefix}TABLE bench (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, code TEXT NOT NULL UNIQUE, body TEXT NOT NULL){suffix}"))?;
                self.sql("CREATE INDEX bench_grp ON bench (grp)")?;
                self.sql(&format!("CREATE {prefix}TABLE parent (id INTEGER PRIMARY KEY, name TEXT NOT NULL){suffix}"))?;
                self.sql("GRANT SELECT, INSERT, UPDATE, DELETE ON bench, parent TO bench")?;
                for start in (0..rows).step_by(BATCH) {
                    if let Self::Unified(c) = self {
                        c.atomic_batch(
                            request_id(),
                            (start..rows.min(start + BATCH))
                                .map(|id| Operation::Insert {
                                    table: "bench".into(),
                                    row: row(id, 0),
                                })
                                .collect(),
                        )
                        .map_err(udb_error)?;
                    } else {
                        let tuples = (start..rows.min(start + BATCH))
                            .map(|id| {
                                format!(
                                    "({id},{},'c{id:010}','{}:0')",
                                    id / 10,
                                    fixture::payload(id)
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(",");
                        self.sql(&format!("INSERT INTO bench VALUES {tuples}"))?;
                    }
                }
                for start in (0..rows.div_ceil(10)).step_by(BATCH) {
                    let end = rows.div_ceil(10).min(start + BATCH);
                    if let Self::Unified(c) = self {
                        c.atomic_batch(
                            request_id(),
                            (start..end)
                                .map(|id| Operation::Insert {
                                    table: "parent".into(),
                                    row: Row::from([
                                        ("id".into(), Value::Int(id as i64)),
                                        ("name".into(), Value::Text(format!("p{id}"))),
                                    ]),
                                })
                                .collect(),
                        )
                        .map_err(udb_error)?;
                    } else {
                        let tuples = (start..end)
                            .map(|id| format!("({id},'p{id}')"))
                            .collect::<Vec<_>>()
                            .join(",");
                        self.sql(&format!("INSERT INTO parent VALUES {tuples}"))?;
                    }
                }
            }
            Self::Redis(c) => {
                for start in (0..rows).step_by(BATCH) {
                    let mut args = vec!["MSET".to_owned()];
                    for id in start..rows.min(start + BATCH) {
                        args.extend([format!("bench:{id}"), format!("{}:0", fixture::payload(id))]);
                    }
                    if c.command(&args.iter().map(String::as_str).collect::<Vec<_>>())?
                        != Some("OK".into())
                    {
                        return Err(Failure::invalid("Redis load acknowledgement"));
                    }
                }
            }
            Self::Elastic(http) => {
                http.json("PUT", "/docs", &json!({"settings":{"number_of_shards":1,"number_of_replicas":0},"mappings":{"properties":{"id":{"type":"integer"},"title":{"type":"text"},"body":{"type":"text"},"category":{"type":"keyword"},"price":{"type":"integer"}}}}))?;
                for start in (0..rows).step_by(BATCH) {
                    let mut body = Vec::new();
                    for id in start..rows.min(start + BATCH) {
                        body.extend_from_slice(
                            format!(
                                "{{\"index\":{{\"_id\":\"{id}\"}}}}\n{}\n",
                                fixture::document(id)
                            )
                            .as_bytes(),
                        );
                    }
                    let result = http.call("POST", "/docs/_bulk", "application/x-ndjson", &body)?;
                    if result["errors"] != false {
                        return Err(Failure::invalid("Elasticsearch bulk errors"));
                    }
                }
                http.call("POST", "/docs/_refresh", "application/json", b"")?;
            }
            Self::Meili(http) => {
                let task =
                    http.json("POST", "/indexes", &json!({"uid":"docs","primaryKey":"id"}))?;
                wait(http, &task)?;
                let task=http.json("PATCH","/indexes/docs/settings",&json!({"searchableAttributes":["title","body"],"filterableAttributes":["category"],"pagination":{"maxTotalHits":rows}}))?;
                wait(http, &task)?;
                for start in (0..rows).step_by(BATCH) {
                    let batch: Vec<_> = (start..rows.min(start + BATCH))
                        .map(fixture::document)
                        .collect();
                    let task = http.json("POST", "/indexes/docs/documents", &json!(batch))?;
                    wait(http, &task)?;
                }
            }
        }
        Ok(())
    }
    pub fn verify_fixture(&mut self, rows: usize, search: bool, volatile: bool) -> Result<()> {
        match self {
            Self::Unified(_) | Self::Postgres(_) if !search => {
                let count = self.sql("SELECT COUNT(*) FROM bench")?;
                if count != vec![vec![rows.to_string()]] {
                    return Err(Failure::invalid("fixture row count"));
                }
                // Read every row in bounded primary-key groups, checking the full payload.
                for start in (0..rows).step_by(BATCH) {
                    let answer = self.sql(&format!(
                        "SELECT id, body{} FROM bench WHERE id >= {start} AND id < {} ORDER BY id",
                        if volatile { "" } else { ", grp, code" },
                        rows.min(start + BATCH)
                    ))?;
                    let expected: Vec<_> = (start..rows.min(start + BATCH))
                        .map(|id| {
                            let mut fields =
                                vec![id.to_string(), format!("{}:0", fixture::payload(id))];
                            if !volatile {
                                fields.extend([(id / 10).to_string(), format!("c{id:010}")]);
                            }
                            fields
                        })
                        .collect();
                    if answer != expected {
                        return Err(Failure::invalid("fixture payload mismatch"));
                    }
                }
            }
            Self::Redis(c) => {
                for id in 0..rows {
                    if c.command(&["GET", &format!("bench:{id}")])?
                        != Some(format!("{}:0", fixture::payload(id)))
                    {
                        return Err(Failure::invalid("Redis fixture mismatch"));
                    }
                }
            }
            Self::Unified(c) => {
                for start in (0..rows).step_by(BATCH) {
                    let records = c
                        .range(
                            None,
                            "docs",
                            Some(vec![Value::Int(start as i64)]),
                            Some(vec![Value::Int(rows.min(start + BATCH) as i64)]),
                            BATCH,
                        )
                        .map_err(udb)?;
                    let expected: Vec<_> = (start..rows.min(start + BATCH)).map(doc_row).collect();
                    if records != expected {
                        return Err(Failure::invalid("search fixture mismatch"));
                    }
                }
            }
            Self::Elastic(http) => {
                let count = http.call("GET", "/docs/_count", "application/json", b"")?;
                if count["count"].as_u64() != Some(rows as u64) {
                    return Err(Failure::invalid("Elasticsearch fixture count"));
                }
                for start in (0..rows).step_by(BATCH) {
                    let ids: Vec<_> = (start..rows.min(start + BATCH))
                        .map(|id| id.to_string())
                        .collect();
                    let answer = http.json("POST", "/docs/_mget", &json!({"ids":ids}))?;
                    let docs = answer["docs"]
                        .as_array()
                        .ok_or_else(|| Failure::invalid("Elasticsearch mget"))?;
                    if docs.len() != ids.len() {
                        return Err(Failure::invalid("Elasticsearch fixture length"));
                    }
                    for (id, doc) in (start..rows.min(start + BATCH)).zip(docs) {
                        if doc["_source"] != fixture::document(id) {
                            return Err(Failure::invalid("Elasticsearch fixture payload"));
                        }
                    }
                }
            }
            Self::Meili(http) => {
                for start in (0..rows).step_by(BATCH) {
                    let answer = http.call(
                        "GET",
                        &format!("/indexes/docs/documents?offset={start}&limit={BATCH}"),
                        "application/json",
                        b"",
                    )?;
                    if answer["total"].as_u64() != Some(rows as u64) {
                        return Err(Failure::invalid("Meilisearch fixture count"));
                    }
                    let docs = answer["results"]
                        .as_array()
                        .ok_or_else(|| Failure::invalid("Meilisearch document results"))?;
                    if docs.len() != rows.min(start + BATCH) - start {
                        return Err(Failure::invalid("Meilisearch fixture length"));
                    }
                    for doc in docs {
                        let id = doc["id"]
                            .as_u64()
                            .ok_or_else(|| Failure::invalid("document id"))?
                            as usize;
                        if id >= rows || *doc != fixture::document(id) {
                            return Err(Failure::invalid("Meilisearch fixture payload"));
                        }
                    }
                }
            }
            Self::Postgres(_) => {
                return Err(Failure::error("PostgreSQL search fixture unsupported"));
            }
        }
        Ok(())
    }
    pub fn operation(
        &mut self,
        case: &str,
        id: usize,
        generation: usize,
        rows: usize,
    ) -> Result<()> {
        let mutation = ["put", "durable_put", "batch", "expire"].contains(&case)
            || (case == "mixed" && generation.is_multiple_of(5));
        self.operation_inner(case, id, generation, rows)
            .map_err(|mut error| {
                if mutation && error.message.starts_with("I/O ") {
                    error.outcome = Outcome::Unknown;
                }
                error
            })
    }
    pub fn verify_point_writes(&mut self, expected: &BTreeMap<usize, usize>) -> Result<()> {
        if let Self::Redis(c) = self {
            for (&id, &generation) in expected {
                if c.command(&["GET", &format!("bench:{id}")])?
                    != Some(format!("{}:{generation}", fixture::payload(id)))
                {
                    return Err(Failure::invalid("acknowledged Redis update value mismatch"));
                }
            }
        } else {
            let ids: Vec<_> = expected.keys().copied().collect();
            for ids in ids.chunks(BATCH) {
                let list = ids
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let rows = self.sql(&format!(
                    "SELECT id, body FROM bench WHERE id IN ({list}) ORDER BY id"
                ))?;
                let wanted: Vec<_> = ids
                    .iter()
                    .map(|id| {
                        vec![
                            id.to_string(),
                            format!("{}:{}", fixture::payload(*id), expected[id]),
                        ]
                    })
                    .collect();
                if rows != wanted {
                    return Err(Failure::invalid("acknowledged SQL update value mismatch"));
                }
            }
        }
        Ok(())
    }
    fn operation_inner(
        &mut self,
        case: &str,
        id: usize,
        generation: usize,
        rows: usize,
    ) -> Result<()> {
        if fixture::SEARCH_NAMES.contains(&case) {
            return self
                .search(&fixture::query(case, generation, rows), rows)
                .map(|_| ());
        }
        let write = case == "put"
            || case == "durable_put"
            || (case == "mixed" && generation.is_multiple_of(5));
        if case == "batch" {
            let start = id / BATCH * BATCH;
            let end = rows.min(start + BATCH);
            match self {
                Self::Unified(c) => {
                    c.atomic_batch(
                        request_id(),
                        (start..end)
                            .map(|id| Operation::Put {
                                table: "bench".into(),
                                row: row(id, generation),
                            })
                            .collect(),
                    )
                    .map_err(udb)?;
                }
                Self::Postgres(c) => {
                    let mut sql = "BEGIN;".to_owned();
                    for id in start..end {
                        sql.push_str(&format!(
                            "UPDATE bench SET body='{}:{generation}' WHERE id={id};",
                            fixture::payload(id)
                        ));
                    }
                    sql.push_str("COMMIT;");
                    if let Err(error) = c.query(&sql) {
                        if error.outcome == Outcome::Conflict {
                            c.query("ROLLBACK")?;
                        }
                        return Err(error);
                    }
                }
                _ => return Err(Failure::error("atomic batch unsupported")),
            }
            return Ok(());
        }
        match self {
            Self::Unified(c) if ["get", "put", "mixed", "expire"].contains(&case) => {
                if write {
                    c.execute(
                        None,
                        request_id(),
                        Operation::Put {
                            table: "bench".into(),
                            row: kv_row(id, generation),
                        },
                    )
                    .map_err(udb)?;
                } else if case == "expire" {
                    c.execute(
                        None,
                        request_id(),
                        Operation::Expire {
                            table: "bench".into(),
                            key: vec![Value::Int(id as i64)],
                            ttl_ms: Some(3_600_000),
                        },
                    )
                    .map_err(udb)?;
                } else {
                    match c.execute(None,request_id(),Operation::Get {table:"bench".into(),key:vec![Value::Int(id as i64)]}).map_err(udb)? {
                        Output::Record {row:Some(r),..} if r.get("id")==Some(&Value::Int(id as i64)) && r.get("body").is_some_and(|v|matches!(v,Value::Text(s) if s.starts_with(&format!("{}:",fixture::payload(id)))))=>(),
                        _=>return Err(Failure::invalid("point result mismatch")),
                    }
                }
            }
            Self::Unified(_) | Self::Postgres(_) => {
                let sql = if write {
                    format!(
                        "UPDATE bench SET body='{}:{generation}' WHERE id={id}",
                        fixture::payload(id)
                    )
                } else {
                    match case {
                        "get" | "mixed" => format!("SELECT id, body FROM bench WHERE id={id}"),
                        "index" => {
                            format!("SELECT id FROM bench WHERE grp={} ORDER BY id", id / 10)
                        }
                        "join" => format!(
                            "SELECT bench.id, parent.name FROM bench JOIN parent ON bench.grp=parent.id WHERE bench.id={id}"
                        ),
                        "in" => format!(
                            "SELECT id FROM bench WHERE id IN ({}) ORDER BY id",
                            (0..10)
                                .map(|n| ((id + n * 31) % rows).to_string())
                                .collect::<Vec<_>>()
                                .join(",")
                        ),
                        "limit" => "SELECT id FROM bench ORDER BY id LIMIT 10".into(),
                        "batch" => format!(
                            "UPDATE bench SET body=body WHERE id >= {id} AND id < {}",
                            rows.min(id + BATCH)
                        ),
                        _ => return Err(Failure::error("unsupported SQL workload")),
                    }
                };
                let answer = self.sql(&sql)?;
                if !write && case != "batch" {
                    let expected: Vec<Vec<String>> = match case {
                        "get" | "mixed" => {
                            if answer.len() != 1
                                || answer[0].len() != 2
                                || answer[0][0] != id.to_string()
                                || !answer[0][1].starts_with(&format!("{}:", fixture::payload(id)))
                            {
                                return Err(Failure::invalid("SQL point mismatch"));
                            }
                            return Ok(());
                        }
                        "join" => vec![vec![id.to_string(), format!("p{}", id / 10)]],
                        "index" => (id / 10 * 10..rows.min(id / 10 * 10 + 10))
                            .map(|n| vec![n.to_string()])
                            .collect(),
                        "in" => (0..10)
                            .map(|n| (id + n * 31) % rows)
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .map(|n| vec![n.to_string()])
                            .collect(),
                        "limit" => (0..10.min(rows)).map(|n| vec![n.to_string()]).collect(),
                        _ => vec![],
                    };
                    if answer != expected {
                        return Err(Failure::invalid("SQL result mismatch"));
                    }
                }
            }
            Self::Redis(c) => {
                let key = format!("bench:{id}");
                if write {
                    if c.command(&[
                        "SET",
                        &key,
                        &format!("{}:{generation}", fixture::payload(id)),
                    ])? != Some("OK".into())
                    {
                        return Err(Failure::invalid("Redis SET acknowledgement"));
                    }
                } else if case == "expire" {
                    if c.command(&["PEXPIRE", &key, "3600000"])? != Some("1".into()) {
                        return Err(Failure::invalid("Redis expiry acknowledgement"));
                    }
                } else if !c
                    .command(&["GET", &key])?
                    .is_some_and(|v| v.starts_with(&format!("{}:", fixture::payload(id))))
                {
                    return Err(Failure::invalid("Redis GET mismatch"));
                }
            }
            _ => return Err(Failure::error("unsupported workload")),
        }
        Ok(())
    }
    pub fn search(&mut self, q: &Query, rows: usize) -> Result<SearchAnswer> {
        let answer = match self {
            Self::Unified(c) => {
                let response = c
                    .search(
                        None,
                        SearchRequest {
                            table: "docs".into(),
                            index: "text".into(),
                            query: q.text.clone(),
                            filters: q
                                .category
                                .iter()
                                .map(|s| SearchFilter::Equals {
                                    field: "category".into(),
                                    value: Value::Text(s.clone()),
                                })
                                .collect(),
                            facets: if q.facet {
                                vec![SearchFacet::Terms {
                                    field: "category".into(),
                                    size: 20,
                                }]
                            } else {
                                vec![]
                            },
                            sort: None,
                            offset: 0,
                            limit: Some(20),
                            after: None,
                            highlight: Some(vec![]),
                            snippets: None,
                            distinct: None,
                            stats: vec![],
                        },
                    )
                    .map_err(udb)?;
                let ids = response
                    .hits
                    .iter()
                    .map(|h| match h.key.first() {
                        Some(Value::Int(n)) if *n >= 0 => Ok(*n as usize),
                        _ => Err(Failure::invalid("search hit id")),
                    })
                    .collect::<Result<_>>()?;
                SearchAnswer {
                    ids,
                    total: response.total,
                    exact: true,
                    facets: serde_json::to_value(response.facets)
                        .map_err(|_| Failure::invalid("facet encoding"))?,
                }
            }
            Self::Elastic(http) => {
                let mut body = json!({"size":20,"track_total_hits":true,"query":{"bool":{"must":[{"query_string":{"query":q.text,"fields":["title^2","body"],"default_operator":"AND"}}]}}});
                if let Some(category) = &q.category {
                    body["query"]["bool"]["filter"] = json!([{"term":{"category":category}}]);
                }
                if q.facet {
                    body["aggs"] = json!({"category":{"terms":{"field":"category","size":20}}});
                }
                let r = http.json("POST", "/docs/_search", &body)?;
                if r["timed_out"] != false
                    || r["_shards"]["failed"].as_u64() != Some(0)
                    || r["hits"]["total"]["relation"] != "eq"
                {
                    return Err(Failure::invalid(
                        "partial or inexact Elasticsearch response",
                    ));
                }
                let ids = r["hits"]["hits"]
                    .as_array()
                    .ok_or_else(|| Failure::invalid("missing search hits"))?
                    .iter()
                    .map(|v| {
                        v["_id"]
                            .as_str()
                            .and_then(|s| s.parse::<usize>().ok())
                            .ok_or_else(|| Failure::invalid("search id"))
                    })
                    .collect::<Result<_>>()?;
                SearchAnswer {
                    ids,
                    total: r["hits"]["total"]["value"]
                        .as_u64()
                        .ok_or_else(|| Failure::invalid("search total"))?,
                    exact: true,
                    facets: r["aggregations"].clone(),
                }
            }
            Self::Meili(http) => {
                let mut body = json!({"q":q.meili.as_ref().ok_or_else(||Failure::error("Meilisearch OR unsupported"))?,"limit":20,"matchingStrategy":"all"});
                if let Some(category) = &q.category {
                    body["filter"] = json!(format!("category = '{category}'"));
                }
                if q.facet {
                    body["facets"] = json!(["category"]);
                }
                let r = http.json("POST", "/indexes/docs/search", &body)?;
                let ids = r["hits"]
                    .as_array()
                    .ok_or_else(|| Failure::invalid("missing Meilisearch hits"))?
                    .iter()
                    .map(|v| {
                        v["id"]
                            .as_u64()
                            .map(|n| n as usize)
                            .ok_or_else(|| Failure::invalid("search id"))
                    })
                    .collect::<Result<_>>()?;
                SearchAnswer {
                    ids,
                    total: r["estimatedTotalHits"]
                        .as_u64()
                        .ok_or_else(|| Failure::invalid("estimated search total"))?,
                    exact: false,
                    facets: r["facetDistribution"].clone(),
                }
            }
            _ => return Err(Failure::error("search unsupported")),
        };
        if answer.ids.len() > 20
            || answer.ids.iter().copied().collect::<BTreeSet<_>>().len() != answer.ids.len()
            || answer.ids.iter().any(|id| *id >= rows)
        {
            return Err(Failure::invalid("invalid search page"));
        }
        if answer.exact && answer.ids.len() != (answer.total as usize).min(20) {
            return Err(Failure::invalid(
                "search page length inconsistent with total",
            ));
        }
        Ok(answer)
    }
}
fn udb_error(error: ClientError) -> Failure {
    udb(error)
}
#[derive(Clone, Serialize)]
pub struct SearchAnswer {
    pub ids: Vec<usize>,
    pub total: u64,
    pub exact: bool,
    pub facets: Json,
}

/// Independent token-level oracle. Ranking is deliberately not assumed identical.
pub struct Oracle {
    documents: Vec<Json>,
    postings: BTreeMap<String, BTreeSet<usize>>,
}
impl Oracle {
    pub fn new(rows: usize) -> Self {
        let documents: Vec<_> = (0..rows).map(fixture::document).collect();
        let mut postings: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for (id, doc) in documents.iter().enumerate() {
            for field in ["title", "body"] {
                for word in doc[field].as_str().unwrap().split(' ') {
                    postings.entry(word.into()).or_default().insert(id);
                }
            }
        }
        Self {
            documents,
            postings,
        }
    }
    fn posting(&self, term: &str) -> BTreeSet<usize> {
        self.postings.get(term).cloned().unwrap_or_default()
    }
    pub fn expected(&self, q: &Query) -> (BTreeSet<usize>, BTreeMap<String, u64>) {
        let text = &q.text;
        let mut ids = if let Some((a, b)) = text.split_once(" AND ") {
            self.posting(a)
                .intersection(&self.posting(b))
                .copied()
                .collect()
        } else if let Some((a, b)) = text.split_once(" OR ") {
            self.posting(a).union(&self.posting(b)).copied().collect()
        } else if let Some(prefix) = text.strip_suffix('*') {
            self.postings
                .iter()
                .filter(|(w, _)| w.starts_with(prefix))
                .flat_map(|(_, p)| p.iter().copied())
                .collect()
        } else if let Some(term) = text.strip_suffix("~1") {
            self.postings
                .iter()
                .filter(|(w, _)| edit_one(w, term))
                .flat_map(|(_, p)| p.iter().copied())
                .collect()
        } else if text.starts_with('"') {
            let phrase = text.trim_matches('"');
            let first = phrase.split(' ').next().unwrap_or("");
            self.posting(first)
                .into_iter()
                .filter(|id| {
                    ["title", "body"].iter().any(|field| {
                        self.documents[*id][*field]
                            .as_str()
                            .unwrap()
                            .split(' ')
                            .collect::<Vec<_>>()
                            .windows(2)
                            .any(|pair| pair.join(" ") == phrase)
                    })
                })
                .collect()
        } else {
            self.posting(text)
        };
        if let Some(category) = &q.category {
            ids.retain(|id| self.documents[*id]["category"] == *category);
        }
        let mut facets = BTreeMap::new();
        for id in &ids {
            *facets
                .entry(self.documents[*id]["category"].as_str().unwrap().into())
                .or_insert(0) += 1;
        }
        (ids, facets)
    }
}
fn edit_one(a: &str, b: &str) -> bool {
    // Generated six-letter vocabulary; one substitution or adjacent transposition.
    if a.len() != b.len() {
        return false;
    }
    let differences: Vec<_> = a
        .bytes()
        .zip(b.bytes())
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect();
    differences.len() <= 1
        || (differences.len() == 2
            && differences[1] == differences[0] + 1
            && a.as_bytes()[differences[0]] == b.as_bytes()[differences[1]]
            && a.as_bytes()[differences[1]] == b.as_bytes()[differences[0]])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resource_errors_and_unknown_outcomes_are_typed_without_logging_payloads() {
        let error = udb(ClientError::Database(db_core::Error::ResourceLimit(
            "sensitive value".into(),
        )));
        assert_eq!(error.outcome, Outcome::ResourceLimit);
        assert!(!error.message.contains("sensitive value"));
        assert_eq!(
            udb(ClientError::Database(db_core::Error::ResourceLimit(
                "instance memory".into()
            )))
            .message,
            "Unified DB resource_limit: instance memory"
        );
        assert_eq!(
            udb(ClientError::Database(db_core::Error::CommitUnknown)).outcome,
            Outcome::Unknown
        );
        assert_eq!(
            udb(ClientError::Database(db_core::Error::Conflict)).outcome,
            Outcome::Conflict
        );
    }
    #[test]
    fn capabilities_do_not_approximate_unsupported_operations() {
        assert!(!Kind::Meilisearch.supports("or"));
        assert!(!Kind::Redis.supports("durable_put"));
        assert!(!Kind::Postgres.supports("phrase"));
    }
    #[test]
    fn oracle_handles_boolean_phrase_and_scope() {
        let o = Oracle::new(100);
        let q = fixture::query("phrase", 0, 100);
        let (ids, facets) = o.expected(&q);
        assert!(!ids.is_empty());
        assert_eq!(facets.values().sum::<u64>(), ids.len() as u64);
        let q = fixture::query("filter", 3, 100);
        assert!(
            o.expected(&q)
                .0
                .iter()
                .all(|id| fixture::document(*id)["category"] == *q.category.as_ref().unwrap())
        );
        assert!(edit_one("abcdef", "abcedf"));
        assert!(!edit_one("abcdef", "axxdef"));
    }
}
