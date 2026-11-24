//! Search probe: the same documents and queries against Unified DB, Elasticsearch and
//! Meilisearch, one connection, one request at a time.
//!
//! ```text
//! search_probe unified CLIENT_JSON        > unified.json
//! search_probe elastic HOST:PORT          > elastic.json
//! search_probe meili   HOST:PORT          > meili.json
//! search_probe compare unified.json elastic.json meili.json
//! ```
//!
//! Each engine gets an empty index, 100,000 generated documents, then nine query shapes.
//! Latency spans the request, the response and parsing it. The first ten hits and the total
//! of every query are kept so `compare` can report agreement, not only speed. Development
//! evidence only; no performance promise.
use db_client::{Client, ClientConfig, request_id};
use db_core::{Row, SearchFacet, SearchFilter, SearchIndex, SearchRequest, Value, wire::Operation};
use serde_json::{Value as Json, json};
use std::{
    error::Error,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::Instant,
};

#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

type Outcome<T> = Result<T, Box<dyn Error>>;

const DOCUMENTS: usize = 100_000;
const VOCABULARY: usize = 5000;
const BATCH: usize = 1000;
const REPEATS: usize = 300;
const LIMIT: usize = 20;

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// A vocabulary rank with a long tail: low ranks are common, high ranks rare.
    fn rank(&mut self) -> usize {
        ((VOCABULARY as f64).powf(self.unit()) as usize).clamp(1, VOCABULARY) - 1
    }
}

/// Six letters, three consonant-vowel syllables; every rank is a distinct word.
fn word(rank: usize) -> String {
    const CONSONANTS: &[u8] = b"bcdfghjklmnprstvwxyz";
    const VOWELS: &[u8] = b"aeiou";
    let mut code = rank * 197 % 1_000_000;
    let mut text = String::with_capacity(6);
    for _ in 0..3 {
        let syllable = code % 100;
        code /= 100;
        text.push(CONSONANTS[syllable / 5] as char);
        text.push(VOWELS[syllable % 5] as char);
    }
    text
}

struct Document {
    id: usize,
    title: Vec<usize>,
    body: Vec<usize>,
    category: String,
    price: usize,
}
fn document(id: usize) -> Document {
    let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (id as u64 + 1).wrapping_mul(0xbf58_476d));
    Document {
        id,
        title: (0..4).map(|_| random.rank()).collect(),
        body: (0..30).map(|_| random.rank()).collect(),
        category: format!("cat{:02}", random.next() % 20),
        price: (random.next() % 1000) as usize,
    }
}
fn words(ranks: &[usize]) -> String {
    ranks
        .iter()
        .map(|rank| word(*rank))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One query in every engine's terms.
struct Query {
    label: &'static str,
    /// Lucene-style text, as Unified DB and Elasticsearch `query_string` read it.
    lucene: String,
    /// Meilisearch text, or `None` where it has no equivalent.
    meili: Option<String>,
    category: Option<String>,
    facet: bool,
}
fn queries() -> Vec<Query> {
    let mut random = Random(42);
    let mut list = Vec::new();
    for n in 0..REPEATS {
        let common = word(10 + n % 30);
        let rare = word(2500 + (random.next() % 2000) as usize);
        let (a, b) = (
            word(40 + n % 60),
            word(100 + (random.next() % 200) as usize),
        );
        let source = document((random.next() % DOCUMENTS as u64) as usize);
        let phrase = words(&source.title[1..3]);
        let middle = word(300 + (random.next() % 700) as usize);
        let mut typo = middle.clone().into_bytes();
        typo[3] = if typo[3] == b'q' { b'j' } else { b'q' };
        let typo = String::from_utf8(typo).expect("ASCII word");
        let category = format!("cat{:02}", n % 20);
        let plain = |label, lucene: String, meili: Option<String>| Query {
            label,
            lucene,
            meili,
            category: None,
            facet: false,
        };
        list.push(plain("1 common term", common.clone(), Some(common.clone())));
        list.push(plain("2 rare term", rare.clone(), Some(rare)));
        list.push(plain(
            "3 two terms, both required",
            format!("{a} AND {b}"),
            Some(format!("{a} {b}")),
        ));
        list.push(plain("4 two terms, either", format!("{a} OR {b}"), None));
        list.push(plain(
            "5 prefix",
            format!("{}*", &middle[..4]),
            Some(middle[..4].to_owned()),
        ));
        list.push(plain("6 one typo", format!("{typo}~1"), Some(typo)));
        list.push(plain(
            "7 phrase",
            format!("\"{phrase}\""),
            Some(format!("\"{phrase}\"")),
        ));
        list.push(Query {
            label: "8 term with a category filter",
            lucene: common.clone(),
            meili: Some(common.clone()),
            category: Some(category),
            facet: false,
        });
        list.push(Query {
            label: "9 term with category counts",
            lucene: common.clone(),
            meili: Some(common),
            category: None,
            facet: true,
        });
    }
    list
}

/// What one engine answered: top identifiers and the total it reports.
struct Answer {
    ids: Vec<i64>,
    total: u64,
}
#[derive(Default)]
struct Report {
    load_seconds: f64,
    rows: Vec<Json>,
}
impl Report {
    fn record(&mut self, query: &Query, micros: f64, answer: Answer) {
        self.rows.push(json!({
            "label": query.label,
            "query": query.lucene,
            "micros": micros,
            "ids": answer.ids.iter().take(10).collect::<Vec<_>>(),
            "total": answer.total,
        }));
    }
    fn print(self, engine: &str, notes: &str) -> Outcome<()> {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "engine": engine,
                "documents": DOCUMENTS,
                "load_seconds": self.load_seconds,
                "notes": notes,
                "queries": self.rows,
            }))?
        );
        Ok(())
    }
}

fn unified(path: &str) -> Outcome<()> {
    let config: ClientConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut client = Client::connect(&config)?;
    client.sql(
        None,
        "CREATE TABLE docs (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL, category TEXT NOT NULL, price INTEGER NOT NULL)",
        vec![],
    )?;
    client.sql(
        None,
        "CREATE INDEX docs_category ON docs (category)",
        vec![],
    )?;
    client.execute(
        None,
        request_id(),
        Operation::CreateSearchIndex {
            table: "docs".into(),
            index: SearchIndex::new("text", [("title".into(), 2.0), ("body".into(), 1.0)]),
        },
    )?;
    let mut report = Report::default();
    let started = Instant::now();
    for start in (0..DOCUMENTS).step_by(BATCH) {
        let operations = (start..start + BATCH)
            .map(|id| {
                let doc = document(id);
                Operation::Insert {
                    table: "docs".into(),
                    row: Row::from([
                        ("id".into(), Value::Int(doc.id as i64)),
                        ("title".into(), Value::Text(words(&doc.title))),
                        ("body".into(), Value::Text(words(&doc.body))),
                        ("category".into(), Value::Text(doc.category)),
                        ("price".into(), Value::Int(doc.price as i64)),
                    ]),
                }
            })
            .collect();
        client.atomic_batch(request_id(), operations)?;
    }
    report.load_seconds = started.elapsed().as_secs_f64();
    // `SEARCH_PROBE_ONLY=8` repeats one query shape, by label number, for a profiler.
    let only = std::env::var("SEARCH_PROBE_ONLY").ok();
    let rounds = if only.is_some() { 20 } else { 1 };
    let chosen: Vec<Query> = queries()
        .into_iter()
        .filter(|query| {
            only.as_ref()
                .is_none_or(|only| query.label.starts_with(only.as_str()))
        })
        .collect();
    for query in (0..rounds).flat_map(|_| chosen.iter()) {
        let request = SearchRequest {
            table: "docs".into(),
            index: "text".into(),
            query: query.lucene.clone(),
            filters: query
                .category
                .iter()
                .map(|category| SearchFilter::Equals {
                    field: "category".into(),
                    value: Value::Text(category.clone()),
                })
                .collect(),
            facets: if query.facet {
                vec![SearchFacet::Terms {
                    field: "category".into(),
                    size: 20,
                }]
            } else {
                vec![]
            },
            sort: None,
            offset: 0,
            limit: Some(LIMIT),
            after: None,
            highlight: Some(vec![]),
            snippets: None,
            distinct: None,
            stats: vec![],
        };
        let started = Instant::now();
        let response = client.search(None, request)?;
        let micros = started.elapsed().as_secs_f64() * 1e6;
        let ids = response
            .hits
            .iter()
            .filter_map(|hit| match hit.key.first() {
                Some(Value::Int(id)) => Some(*id),
                _ => None,
            })
            .collect();
        report.record(
            query,
            micros,
            Answer {
                ids,
                total: response.total,
            },
        );
    }
    report.print(
        "unified-db",
        "mutual TLS over loopback; durable table; index maintained inside each load transaction; exact totals",
    )
}

/// Enough HTTP/1.1 for a local JSON API over one kept-alive connection.
struct Http {
    stream: BufReader<TcpStream>,
    host: String,
}
impl Http {
    fn connect(host: &str) -> Outcome<Self> {
        let stream = TcpStream::connect(host)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream: BufReader::new(stream),
            host: host.into(),
        })
    }
    fn call(&mut self, method: &str, path: &str, kind: &str, body: &[u8]) -> Outcome<Json> {
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            self.host,
            body.len()
        );
        let socket = self.stream.get_mut();
        socket.write_all(head.as_bytes())?;
        socket.write_all(body)?;
        let mut line = String::new();
        self.stream.read_line(&mut line)?;
        let status: u16 = line.split(' ').nth(1).ok_or("status line")?.parse()?;
        let (mut length, mut chunked) = (0usize, false);
        loop {
            line.clear();
            self.stream.read_line(&mut line)?;
            let header = line.trim_end().to_ascii_lowercase();
            if header.is_empty() {
                break;
            }
            if let Some(value) = header.strip_prefix("content-length:") {
                length = value.trim().parse()?;
            }
            chunked |= header.starts_with("transfer-encoding:") && header.contains("chunked");
        }
        let mut payload = Vec::new();
        if chunked {
            loop {
                line.clear();
                self.stream.read_line(&mut line)?;
                let size = usize::from_str_radix(line.trim(), 16)?;
                let mut chunk = vec![0; size + 2];
                self.stream.read_exact(&mut chunk)?;
                if size == 0 {
                    break;
                }
                payload.extend_from_slice(&chunk[..size]);
            }
        } else {
            payload.resize(length, 0);
            self.stream.read_exact(&mut payload)?;
        }
        if !(200..300).contains(&status) {
            return Err(format!(
                "{method} {path}: {status} {}",
                String::from_utf8_lossy(&payload)
            )
            .into());
        }
        Ok(if payload.is_empty() {
            Json::Null
        } else {
            serde_json::from_slice(&payload)?
        })
    }
    fn json(&mut self, method: &str, path: &str, body: &Json) -> Outcome<Json> {
        self.call(method, path, "application/json", &serde_json::to_vec(body)?)
    }
}
fn source(doc: &Document) -> Json {
    json!({
        "id": doc.id,
        "title": words(&doc.title),
        "body": words(&doc.body),
        "category": doc.category,
        "price": doc.price,
    })
}

fn elastic(host: &str) -> Outcome<()> {
    let mut http = Http::connect(host)?;
    http.json(
        "PUT",
        "/docs",
        &json!({
            "settings": {"number_of_shards": 1, "number_of_replicas": 0},
            "mappings": {"properties": {
                "title": {"type": "text"}, "body": {"type": "text"},
                "category": {"type": "keyword"}, "price": {"type": "integer"},
            }},
        }),
    )?;
    let mut report = Report::default();
    let started = Instant::now();
    for start in (0..DOCUMENTS).step_by(BATCH) {
        let mut body = Vec::new();
        for id in start..start + BATCH {
            let doc = document(id);
            serde_json::to_writer(&mut body, &json!({"index": {"_id": id.to_string()}}))?;
            body.push(b'\n');
            serde_json::to_writer(&mut body, &source(&doc))?;
            body.push(b'\n');
        }
        let answer = http.call("POST", "/docs/_bulk", "application/x-ndjson", &body)?;
        if answer["errors"] != json!(false) {
            return Err("bulk load reported errors".into());
        }
    }
    http.call("POST", "/docs/_refresh", "application/json", b"")?;
    report.load_seconds = started.elapsed().as_secs_f64();
    for query in queries() {
        let text = json!({"query_string": {
            "query": query.lucene, "fields": ["title^2", "body"], "default_operator": "AND",
        }});
        let mut body = json!({
            "size": LIMIT,
            "track_total_hits": true,
            "query": {"bool": {"must": [text]}},
        });
        if let Some(category) = &query.category {
            body["query"]["bool"]["filter"] = json!([{"term": {"category": category}}]);
        }
        if query.facet {
            body["aggs"] = json!({"category": {"terms": {"field": "category", "size": 20}}});
        }
        let started = Instant::now();
        let answer = http.json("POST", "/docs/_search", &body)?;
        let micros = started.elapsed().as_secs_f64() * 1e6;
        let ids = answer["hits"]["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|hit| hit["_id"].as_str()?.parse().ok())
            .collect();
        let total = answer["hits"]["total"]["value"].as_u64().unwrap_or(0);
        report.record(&query, micros, Answer { ids, total });
    }
    report.print(
        "elasticsearch",
        "plain HTTP over loopback; one shard; load ends with an explicit refresh; exact totals requested",
    )
}

fn meili(host: &str) -> Outcome<()> {
    let mut http = Http::connect(host)?;
    let wait = |http: &mut Http, task: &Json| -> Outcome<()> {
        let id = task["taskUid"].as_u64().ok_or("task id")?;
        loop {
            let state = http.call("GET", &format!("/tasks/{id}"), "application/json", b"")?;
            match state["status"].as_str() {
                Some("succeeded") => return Ok(()),
                Some("failed" | "canceled") => return Err(format!("task {id}: {state}").into()),
                _ => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
    };
    let task = http.json(
        "POST",
        "/indexes",
        &json!({"uid": "docs", "primaryKey": "id"}),
    )?;
    wait(&mut http, &task)?;
    let task = http.json(
        "PATCH",
        "/indexes/docs/settings",
        &json!({
            "searchableAttributes": ["title", "body"],
            "filterableAttributes": ["category"],
        }),
    )?;
    wait(&mut http, &task)?;
    let mut report = Report::default();
    let started = Instant::now();
    let mut last = Json::Null;
    for start in (0..DOCUMENTS).step_by(BATCH) {
        let batch: Vec<_> = (start..start + BATCH)
            .map(|id| source(&document(id)))
            .collect();
        last = http.json("POST", "/indexes/docs/documents", &Json::Array(batch))?;
    }
    // Indexing is asynchronous and tasks run in order: the last one finishing ends the load.
    wait(&mut http, &last)?;
    report.load_seconds = started.elapsed().as_secs_f64();
    for query in queries() {
        let Some(text) = &query.meili else { continue };
        let mut body = json!({"q": text, "limit": LIMIT, "matchingStrategy": "all"});
        if let Some(category) = &query.category {
            body["filter"] = json!(format!("category = '{category}'"));
        }
        if query.facet {
            body["facets"] = json!(["category"]);
        }
        let started = Instant::now();
        let answer = http.json("POST", "/indexes/docs/search", &body)?;
        let micros = started.elapsed().as_secs_f64() * 1e6;
        let ids = answer["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|hit| hit["id"].as_i64())
            .collect();
        let total = answer["estimatedTotalHits"].as_u64().unwrap_or(0);
        report.record(&query, micros, Answer { ids, total });
    }
    report.print(
        "meilisearch",
        "plain HTTP over loopback; asynchronous indexing timed until the last task succeeds; totals are estimates; prefix and typo tolerance are its defaults, not query operators; no OR",
    )
}

/// Per query shape: mean latency for each engine, and for the others how often their total
/// equals Unified DB's and how much of its first ten they share.
fn compare(paths: &[String]) -> Outcome<()> {
    let files: Vec<Json> = paths
        .iter()
        .map(|path| Ok(serde_json::from_slice(&std::fs::read(path)?)?))
        .collect::<Outcome<_>>()?;
    let rows = |file: &Json, label: &str| -> Vec<Json> {
        file["queries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["label"] == label)
            .cloned()
            .collect()
    };
    let mut labels: Vec<String> = files[0]["queries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["label"].as_str().map(str::to_owned))
        .collect();
    labels.sort();
    labels.dedup();
    for file in &files {
        println!(
            "{}: loaded {} documents in {:.1} s ({})",
            file["engine"].as_str().unwrap_or("?"),
            file["documents"],
            file["load_seconds"].as_f64().unwrap_or(0.0),
            file["notes"].as_str().unwrap_or("")
        );
    }
    for label in labels {
        let reference = rows(&files[0], &label);
        let mut line = format!("{label:<32}");
        for file in &files {
            let own = rows(file, &label);
            if own.is_empty() {
                line.push_str(&format!(
                    " | {:<13} not supported",
                    file["engine"].as_str().unwrap_or("?")
                ));
                continue;
            }
            let mut micros: Vec<f64> = own
                .iter()
                .filter_map(|row| row["micros"].as_f64())
                .collect();
            micros.sort_by(f64::total_cmp);
            let (mut same_total, mut shared, mut compared) = (0usize, 0usize, 0usize);
            for (theirs, ours) in own.iter().zip(&reference) {
                same_total += usize::from(theirs["total"] == ours["total"]);
                let ours: Vec<&Json> = ours["ids"].as_array().into_iter().flatten().collect();
                compared += ours.len();
                shared += theirs["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|id| ours.contains(id))
                    .count();
            }
            line.push_str(&format!(
                " | {:<13} p50 {:>7.0} us p95 {:>7.0} us, total= {:>3}%, top10 {:>3}%",
                file["engine"].as_str().unwrap_or("?"),
                micros[micros.len() / 2],
                micros[micros.len() * 95 / 100],
                same_total * 100 / own.len(),
                if compared == 0 {
                    100
                } else {
                    shared * 100 / compared
                },
            ));
        }
        println!("{line}");
    }
    Ok(())
}

fn main() -> Outcome<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("unified") => unified(arguments.get(1).ok_or("CLIENT_JSON")?),
        Some("elastic") => elastic(arguments.get(1).ok_or("HOST:PORT")?),
        Some("meili") => meili(arguments.get(1).ok_or("HOST:PORT")?),
        Some("compare") if arguments.len() >= 2 => compare(&arguments[1..]),
        _ => Err("usage: search_probe unified CLIENT_JSON | elastic HOST:PORT | meili HOST:PORT | compare FILE...".into()),
    }
}
