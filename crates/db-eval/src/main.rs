//! Reproducible, isolated database service evaluation. See specs/evaluation.md.
mod engine;
mod evidence;
mod fixture;
mod lab;
mod operations;
mod resources;
mod security;
mod stats;
mod transport;
use engine::{Engine, Kind, Oracle};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use stats::{Outcome, Sample};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, Barrier},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub struct Failure {
    pub outcome: Outcome,
    pub message: String,
}
impl Failure {
    pub fn error(message: &str) -> Self {
        Self {
            outcome: Outcome::Error,
            message: message.into(),
        }
    }
    pub fn invalid(message: &str) -> Self {
        Self {
            outcome: Outcome::Invalid,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.outcome.name(), self.message)
    }
}
impl std::error::Error for Failure {}
impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Self {
            outcome: if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                Outcome::Timeout
            } else {
                Outcome::Error
            },
            message: format!("I/O {:?}; details redacted", e.kind()),
        }
    }
}
type Result<T> = std::result::Result<T, Failure>;
fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let mut f = OpenOptions::new().create_new(true).write(true).open(path)?;
    serde_json::to_writer_pretty(&mut f, value)
        .map_err(|_| Failure::error("report JSON encoding"))?;
    writeln!(f)?;
    f.sync_all()?;
    Ok(())
}
fn ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}
fn clock() -> Instant {
    static CLOCK: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *CLOCK.get_or_init(Instant::now)
}
fn process_elapsed_ns() -> u64 {
    ns(clock().elapsed())
}

struct Options {
    output: PathBuf,
    seconds: u64,
    repeats: usize,
    rows: Vec<usize>,
    clients: Vec<usize>,
    engines: Vec<Kind>,
    profiles: Vec<String>,
    cases: Vec<String>,
    warmup: usize,
    rate: u64,
    unified_image: String,
    smoke: bool,
    overhead: bool,
    unified_service_admission_bytes: Option<usize>,
}
impl Options {
    fn parse() -> Result<Self> {
        let mut o = Self {
            output: PathBuf::new(),
            seconds: 60,
            repeats: 3,
            rows: vec![100_000, 1_000_000],
            clients: vec![1, 8, 32],
            engines: vec![
                Kind::Unified,
                Kind::Postgres,
                Kind::Redis,
                Kind::Elasticsearch,
                Kind::Meilisearch,
            ],
            profiles: vec!["service".into(), "constrained".into()],
            cases: [
                "get",
                "put",
                "mixed",
                "durable_put",
                "index",
                "join",
                "in",
                "limit",
                "batch",
                "expire",
            ]
            .into_iter()
            .chain(fixture::SEARCH_NAMES)
            .map(String::from)
            .collect(),
            warmup: 100,
            rate: 1000,
            unified_image: "unified-db-eval:local".into(),
            smoke: false,
            overhead: false,
            unified_service_admission_bytes: None,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--smoke" => {
                    o.smoke = true;
                    continue;
                }
                "--overhead" => {
                    o.overhead = true;
                    continue;
                }
                "--help" => {
                    println!(
                        "db-eval --output NEW_DIRECTORY [--seconds 60] [--repeats 3] [--rows 100000,1000000] [--clients 1,8,32] [--engines unified,postgres,redis,elasticsearch,meilisearch] [--profiles service,constrained] [--cases get,put,mixed,durable_put,index,join,in,limit,batch,expire,common,rare,and,or,prefix,typo,phrase,filter,facet] [--rate 1000] [--warmup 100] [--unified-image IMAGE] [--unified-service-admission-bytes N] [--overhead] [--smoke]\nrate is aggregate scheduled operations/s; zero selects closed-loop saturation. Smoke requires explicit small settings and is never eligible for comparison."
                    );
                    std::process::exit(0)
                }
                _ => (),
            }
            let v = args
                .next()
                .ok_or_else(|| Failure::error("missing option value"))?;
            let number = || v.parse().map_err(|_| Failure::error("invalid number"));
            let numbers = || {
                v.split(',')
                    .map(|s| s.parse().map_err(|_| Failure::error("invalid number list")))
                    .collect::<Result<Vec<usize>>>()
            };
            match arg.as_str() {
                "--output" => o.output = v.into(),
                "--seconds" => o.seconds = number()? as u64,
                "--repeats" => o.repeats = number()?,
                "--rows" => o.rows = numbers()?,
                "--clients" => o.clients = numbers()?,
                "--engines" => {
                    o.engines = v
                        .split(',')
                        .map(|s| match s {
                            "unified" => Ok(Kind::Unified),
                            "postgres" => Ok(Kind::Postgres),
                            "redis" => Ok(Kind::Redis),
                            "elasticsearch" => Ok(Kind::Elasticsearch),
                            "meilisearch" => Ok(Kind::Meilisearch),
                            _ => Err(Failure::error("unknown engine")),
                        })
                        .collect::<Result<_>>()?
                }
                "--profiles" => o.profiles = v.split(',').map(String::from).collect(),
                "--cases" => o.cases = v.split(',').map(String::from).collect(),
                "--warmup" => o.warmup = number()?,
                "--rate" => o.rate = number()? as u64,
                "--unified-image" => o.unified_image = v,
                "--unified-service-admission-bytes" => {
                    o.unified_service_admission_bytes = Some(number()?)
                }
                _ => return Err(Failure::error("unknown option")),
            }
        }
        if o.output.as_os_str().is_empty()
            || o.seconds == 0
            || o.seconds > 3600
            || o.repeats == 0
            || o.repeats > 20
            || (!o.smoke && (o.seconds < 60 || o.repeats < 3))
            || o.rows.iter().any(|n| !(10..=10_000_000).contains(n))
            || o.clients.iter().any(|n| ![1, 8, 32].contains(n))
            || o.rows
                .iter()
                .any(|rows| o.clients.iter().any(|clients| rows < clients))
            || o.rate.saturating_mul(o.seconds) > 10_000_000
            || o.profiles
                .iter()
                .any(|p| !["service", "constrained"].contains(&p.as_str()))
            || o.cases
                .iter()
                .any(|s| !o.engines.iter().any(|k| k.supports(s)))
            || o.rate > 1_000_000
            || o.warmup > 100_000
            || o.unified_service_admission_bytes
                .is_some_and(|n| !((64 << 20)..=(2 << 30)).contains(&n))
        {
            return Err(Failure::error(
                "invalid matrix or full-run minimums; see --help",
            ));
        }
        Ok(o)
    }
}
fn bootstrap(lab: &mut lab::Lab) -> Result<Engine> {
    if lab.kind == Kind::Unified {
        let source = lab::docker(&[
            "exec",
            &lab.name,
            "cat",
            "/usr/local/share/evaluation-source.sha256",
        ])?;
        let mut checked = 0;
        for line in source.lines() {
            let (expected, path) = line
                .split_once("  ")
                .ok_or_else(|| Failure::invalid("image source inventory format"))?;
            if path.starts_with("crates/db-eval/") {
                continue;
            }
            if path == "Cargo.toml" || path == "Cargo.lock" || path.starts_with("crates/") {
                if evidence::hash(Path::new(path))? != expected {
                    return Err(Failure::invalid(
                        "image source differs from this checkout; rebuild evaluation image",
                    ));
                }
                checked += 1;
            } else {
                return Err(Failure::invalid("unexpected image source path"));
            }
        }
        if checked < 3 {
            return Err(Failure::invalid("incomplete image source inventory"));
        }
        write_json(
            &lab.directory.join("image-source.json"),
            &json!({"status":"verified", "files":checked,"host_driver":"separately hashed in source-files.json; its image copy is not executed",
            "binary_hashes":lab::docker(&["exec", &lab.name, "sha256sum", "/usr/local/bin/db-server", "/usr/local/bin/db-admin", "/usr/local/bin/cold_memory"])?}),
        )?;
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut admin = loop {
        match engine::connect(lab.kind, &lab.admin) {
            Ok(c) => break c,
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    let version = match &mut admin {
        Engine::Unified(c) => serde_json::to_value(
            c.execute(
                None,
                db_client::request_id(),
                db_core::wire::Operation::Capabilities,
            )
            .map_err(|_| Failure::error("capabilities request failed"))?,
        )
        .map_err(|_| Failure::error("capabilities encoding"))?,
        Engine::Postgres(c) => json!(c.query("SELECT version()")?),
        Engine::Redis(c) => json!(c.command(&["INFO", "server"])?),
        Engine::Elastic(http) => http.call("GET", "/", "application/json", b"")?,
        Engine::Meili(http) => http.call("GET", "/version", "application/json", b"")?,
    };
    write_json(&lab.directory.join("runtime-version.json"), &version)?;
    match &mut admin {
        Engine::Postgres(c) => {
            c.query("CREATE ROLE bench LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION; REVOKE CREATE ON SCHEMA public FROM PUBLIC")?;
        }
        Engine::Elastic(http) => {
            let key=http.json("POST","/_security/api_key",&json!({"name":"udb-eval-admin","expiration":"12h","role_descriptors":{"loader":{"cluster":[],"indices":[{"names":["docs"],"privileges":["create_index","write","read","view_index_metadata","maintenance"]}]}}}))?;
            let path = lab.private_directory.join("admin-token");
            lab.secrets
                .push(key["encoded"].as_str().unwrap_or("").into());
            fs::write(
                &path,
                key["encoded"]
                    .as_str()
                    .ok_or_else(|| Failure::invalid("Elasticsearch API key response"))?,
            )?;
            let key=http.json("POST","/_security/api_key",&json!({"name":"udb-eval-query","expiration":"12h","role_descriptors":{"reader":{"cluster":[],"indices":[{"names":["docs"],"privileges":["read"]}]}}}))?;
            let bench = lab.private_directory.join("bench-token");
            lab.secrets
                .push(key["encoded"].as_str().unwrap_or("").into());
            fs::write(
                &bench,
                key["encoded"]
                    .as_str()
                    .ok_or_else(|| Failure::invalid("Elasticsearch query key response"))?,
            )?;
            lab.admin.credential_file = Some(path);
            lab.admin.username = "apikey".into();
            lab.bench.credential_file = Some(bench);
            lab.bench.username = "apikey".into();
            admin = engine::connect(lab.kind, &lab.admin)?;
        }
        Engine::Meili(http) => {
            let key=http.json("POST","/keys",&json!({"description":"udb-eval-query","actions":["search"],"indexes":["docs"],"expiresAt":null}))?;
            let path = lab.private_directory.join("bench-token");
            lab.secrets.push(key["key"].as_str().unwrap_or("").into());
            fs::write(
                &path,
                key["key"]
                    .as_str()
                    .ok_or_else(|| Failure::invalid("Meilisearch query key response"))?,
            )?;
            lab.bench.credential_file = Some(path);
        }
        _ => (),
    }
    Ok(admin)
}
fn validate_search(
    engine: &mut Engine,
    kind: Kind,
    case: &str,
    rows: usize,
    oracle: &Oracle,
) -> Result<Vec<Json>> {
    let mut evidence = Vec::new();
    for n in 0..fixture::QUERY_COUNT {
        let q = fixture::query(case, n, rows);
        let answer = engine.search(&q, rows)?;
        if kind != Kind::Meilisearch {
            let (expected, facets) = oracle.expected(&q);
            if !answer.exact
                || answer.total != expected.len() as u64
                || answer.ids.iter().any(|id| !expected.contains(id))
            {
                return Err(Failure::invalid(
                    "search result disagrees with independent matching oracle",
                ));
            }
            if q.facet {
                let measured = normalize_facets(kind, &answer.facets)?;
                if measured != facets {
                    return Err(Failure::invalid(
                        "facet counts disagree with independent oracle",
                    ));
                }
            }
        }
        evidence.push(json!({"query":q.text,"answer":answer,"semantic_class":if kind==Kind::Meilisearch{"engine-specific matching; estimated totals; no exact equivalence claim"}else{"exact matching oracle checked; ranking is engine-specific"}}));
    }
    Ok(evidence)
}
fn normalize_facets(kind: Kind, value: &Json) -> Result<std::collections::BTreeMap<String, u64>> {
    let buckets = if kind == Kind::Unified {
        value[0]["buckets"].as_array()
    } else {
        value["category"]["buckets"].as_array()
    }
    .ok_or_else(|| Failure::invalid("missing facet buckets"))?;
    let mut answer = std::collections::BTreeMap::new();
    for b in buckets {
        let key = if kind == Kind::Unified {
            b["value"]["Text"]
                .as_str()
                .or_else(|| b["value"]["value"].as_str())
        } else {
            b["key"].as_str()
        }
        .ok_or_else(|| Failure::invalid("facet value encoding"))?;
        let count = b[if kind == Kind::Unified {
            "count"
        } else {
            "doc_count"
        }]
        .as_u64()
        .ok_or_else(|| Failure::invalid("facet count"))?;
        if answer.insert(key.into(), count).is_some() {
            return Err(Failure::invalid("duplicate facet bucket"));
        }
    }
    Ok(answer)
}

fn acknowledged_writes(
    samples: &[Sample],
    case: &str,
    rows: usize,
    clients: usize,
) -> Vec<std::collections::BTreeMap<usize, usize>> {
    let mut random: Vec<_> = (0..clients)
        .map(|worker| fixture::Random(fixture::OPERATION_SEED ^ worker as u64))
        .collect();
    let mut expected = vec![std::collections::BTreeMap::new(); clients];
    for sample in samples {
        let id = fixture::worker_key(&mut random[sample.worker], rows, clients, sample.worker);
        let write = ["put", "durable_put"].contains(&case)
            || (case == "mixed" && sample.iteration.is_multiple_of(5));
        if write && sample.outcome == Outcome::Ok {
            expected[sample.worker].insert(id, sample.iteration);
        }
    }
    expected
}
fn measure(
    lab: &lab::Lab,
    case: &str,
    rows: usize,
    clients: usize,
    options: &Options,
    directory: &Path,
) -> Result<stats::Summary> {
    let mut connections = Vec::new();
    for worker in 0..clients {
        let mut c = engine::connect(lab.kind, &lab.bench)?;
        for n in 0..options.warmup {
            c.operation(case, (n * clients + worker) % rows, n, rows)?;
        }
        connections.push(c);
    }
    let barrier = Arc::new(Barrier::new(clients + 1));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Release workers together after connections and warmup. Each worker keeps an
    // independent scheduled stream; backlog is included instead of resetting the clock.
    let origin = Instant::now() + Duration::from_millis(100);
    let phase_start = ns(origin.duration_since(clock()));
    let mut handles = Vec::new();
    let files = (0..clients)
        .map(|worker| {
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(directory.join(format!("worker-{worker}.csv")))
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    for (worker, (mut c, file)) in connections.into_iter().zip(files).enumerate() {
        let case = case.to_owned();
        let barrier = barrier.clone();
        let stop = stop.clone();
        let seconds = options.seconds;
        let rate = options.rate;
        handles.push(std::thread::spawn(move||->Result<(Vec<Sample>,u64)>{
            barrier.wait();
            let mut csv=BufWriter::new(file);writeln!(csv,"worker,iteration,scheduled_ns,started_ns,finished_ns,service_ns,response_ns,outcome")?;
            let mut samples=Vec::new();let mut random=fixture::Random(fixture::OPERATION_SEED^worker as u64);let duration=Duration::from_secs(seconds);
            if let Some(delay)=origin.checked_duration_since(Instant::now()){std::thread::sleep(delay);}
            let mut n=0usize;
            while Instant::now().duration_since(origin)<duration && n < 1_000_000 && !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let scheduled=if rate==0{Instant::now()}else{origin+Duration::from_nanos((((n as u128*clients as u128+worker as u128)*1_000_000_000)/rate as u128).min(u64::MAX as u128) as u64)};
                if scheduled>=origin+duration{break;}
                if let Some(delay)=scheduled.checked_duration_since(Instant::now()){std::thread::sleep(delay);}
                if stop.load(std::sync::atomic::Ordering::Relaxed) { break; }
                let id=fixture::worker_key(&mut random,rows,clients,worker);
                let started=Instant::now();let outcome=c.operation(&case,id,n,rows).err().map_or(Outcome::Ok,|e|e.outcome);let finished=Instant::now();
                let sample=Sample{worker,iteration:n,scheduled_ns:ns(scheduled.duration_since(origin)),started_ns:ns(started.duration_since(origin)),finished_ns:ns(finished.duration_since(origin)),outcome};
                writeln!(csv,"{worker},{n},{},{},{},{},{},{}",sample.scheduled_ns,sample.started_ns,sample.finished_ns,sample.service(),sample.response(),outcome.name())?;
                samples.push(sample);n+=1;
                if outcome == Outcome::Unknown { stop.store(true, std::sync::atomic::Ordering::Relaxed); }
                if matches!(outcome,Outcome::Unknown|Outcome::Invalid|Outcome::Timeout){break;}
            }
            csv.flush()?;csv.get_ref().sync_all()?;Ok((samples,ns(Instant::now().duration_since(origin))))
        }));
    }
    barrier.wait();
    let mut samples = Vec::new();
    let mut elapsed = 0;
    for handle in handles {
        let (mut own, finished) = handle
            .join()
            .map_err(|_| Failure::error("benchmark worker panicked"))??;
        samples.append(&mut own);
        elapsed = elapsed.max(finished);
    }
    let wall_elapsed = elapsed;
    write_json(
        &directory.join("phase.json"),
        &json!({
            "measurement_start_process_ns": phase_start,
            "measurement_end_process_ns": phase_start.saturating_add(wall_elapsed),
            "clock": "shared process monotonic clock; correlate with resources.jsonl process_elapsed_ns; setup and warmup excluded",
        }),
    )?;
    if ["put", "durable_put", "mixed"].contains(&case)
        && !samples.iter().any(|s| s.outcome == Outcome::Unknown)
    {
        let expected = acknowledged_writes(&samples, case, rows, clients);
        let checked: usize = expected.iter().map(std::collections::BTreeMap::len).sum();
        let mut verifiers = Vec::new();
        for values in expected {
            let endpoint = lab.bench.clone();
            let kind = lab.kind;
            verifiers.push(std::thread::spawn(move || {
                engine::connect(kind, &endpoint)?.verify_point_writes(&values)
            }));
        }
        for verifier in verifiers {
            verifier
                .join()
                .map_err(|_| Failure::invalid("post-write verifier panicked"))??;
        }
        write_json(
            &directory.join("post-writes.json"),
            &json!({"status":"passed","verified_keys":checked,
            "invariant":"last successful measured point update per key matches the complete expected value; failed attempts and mixed-workload reads never change the expected state",
            "timing":"verification uses new workload-identity connections after the measured phase; excluded from throughput and latency"}),
        )?;
    }
    if options.rate > 0 && samples.len() as u64 == options.rate * options.seconds {
        elapsed = elapsed.max(ns(Duration::from_secs(options.seconds)));
    }
    let sample_cap_hit = samples.iter().any(|sample| sample.iteration == 999_999);
    let mut summary = stats::summarize(&samples, elapsed as f64 / 1e9, !sample_cap_hit);
    if options.smoke {
        summary.eligible_for_comparison = false;
    }
    // Unissued scheduled requests are explicit load-shedding evidence, never successes.
    write_json(
        &directory.join("schedule.json"),
        &json!({"aggregate_target_ops_per_second":options.rate,"scheduled_slots":if options.rate==0{None}else{Some(options.rate*options.seconds)},"issued":samples.len(),"sample_cap_hit":sample_cap_hit,"wall_elapsed_ns":wall_elapsed,"unissued_slots":if options.rate==0{None}else{Some((options.rate*options.seconds).saturating_sub(samples.len() as u64))},"queue_policy":"each worker executes its scheduled stream until the measurement deadline; outstanding scheduled slots are unissued, not fabricated latency samples","retries":"SDK retries are included in latency but not separately observable; retry_count is null"}),
    )?;
    if options.rate != 0 && (samples.len() as u64) < options.rate * options.seconds {
        summary.eligible_for_comparison = false;
    }
    Ok(summary)
}
fn report(root: &Path, results: &[Json]) -> Result<()> {
    let mut f = File::create(root.join("report.md"))?;
    writeln!(
        f,
        "# Unified DB evaluation\n\nExperimental development evidence; see manifest.json for the exact environment. No overall winner or production certification."
    )?;
    let tuning: Json = serde_json::from_slice(&fs::read(root.join("tuning.json"))?)
        .map_err(|_| Failure::invalid("tuning evidence JSON"))?;
    if let Some(bytes) = tuning["unified_service_admission_bytes"].as_u64() {
        writeln!(
            f,
            "\nUnified DB service admission is explicitly configured to **{bytes} bytes** for this single-database experiment. The service hard limit is 6 GiB; constrained-profile defaults are unchanged. See tuning.json and each native run's server-limits.json."
        )?;
    } else {
        writeln!(
            f,
            "\nUnified DB uses default per-database admission settings in this run."
        )?;
    }
    writeln!(
        f,
        "\n| Engine | Profile | Rows | Repeat | Clients | Transport | Workload | Status | Successful ops/s | p50 response µs | p95 response µs | p99 response µs |\n|---|---|---:|---:|---:|---|---|---|---:|---:|---:|---:|---:|"
    )?;
    for r in results {
        let number = |path: &str| {
            r.pointer(path)
                .and_then(Json::as_f64)
                .map(|n| format!("{n:.1}"))
                .unwrap_or_else(|| "N/A".into())
        };
        let latency = |path: &str| {
            r.pointer(path)
                .and_then(Json::as_u64)
                .map(|n| format!("{:.1}", n as f64 / 1000.0))
                .unwrap_or_else(|| "N/A".into())
        };
        writeln!(
            f,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r["engine"].as_str().unwrap_or("?"),
            r["profile"].as_str().unwrap_or("?"),
            r["rows"],
            r["repeat"],
            r["clients"],
            r["transport"].as_str().unwrap_or("?"),
            r["case"].as_str().unwrap_or("?"),
            r["status"].as_str().unwrap_or("?"),
            number("/summary/successful_ops_per_second"),
            latency("/summary/response_successful/p50_ns"),
            latency("/summary/response_successful/p95_ns"),
            latency("/summary/response_successful/p99_ns")
        )?;
    }
    writeln!(
        f,
        "\nNo physical-device write amplification or physical power-loss claim. First-open is not cold OS cache. Meilisearch estimates and ranking are not exact-search equivalence. Transport/security and durability settings differ: consult contracts in manifest.json. Smoke and failed cells are ineligible for comparisons.\n\nSee each run's recovery.json and backup-restore.json for executed operational checks. Missing files are unexecuted checks. The 10M storage probes, independent security review and complete release gates require separate evidence."
    )?;
    f.sync_all()?;
    let mut svg = String::from(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1000\" height=\"HEIGHT\"><rect width=\"100%\" height=\"100%\" fill=\"white\"/><text x=\"20\" y=\"25\" font-family=\"sans-serif\">Successful throughput by cell (ineligible cells excluded)</text>",
    );
    let eligible: Vec<_> = results
        .iter()
        .filter(|r| r["summary"]["eligible_for_comparison"] == true)
        .collect();
    let max = eligible
        .iter()
        .filter_map(|r| r["summary"]["successful_ops_per_second"].as_f64())
        .fold(1.0, f64::max);
    for (i, r) in eligible.iter().enumerate() {
        let y = 55 + i * 26;
        let width = r["summary"]["successful_ops_per_second"]
            .as_f64()
            .unwrap_or(0.0)
            / max
            * 430.0;
        svg.push_str(&format!("<text x=\"20\" y=\"{y}\" font-family=\"monospace\" font-size=\"12\">{} / {} / {} / c{} / {}</text><rect x=\"530\" y=\"{}\" width=\"{width:.1}\" height=\"16\" fill=\"#2563eb\"/>",r["engine"].as_str().unwrap_or("?"),r["profile"].as_str().unwrap_or("?"),r["rows"],r["clients"],r["case"].as_str().unwrap_or("?"),y-13));
    }
    svg.push_str("</svg>");
    fs::write(
        root.join("throughput.svg"),
        svg.replace("HEIGHT", &(80 + eligible.len() * 26).to_string()),
    )?;
    Ok(())
}
fn run(options: Options) -> Result<()> {
    let _ = clock();
    fs::create_dir(&options.output)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&options.output, fs::Permissions::from_mode(0o700))?;
    }
    let root = fs::canonicalize(&options.output)?;
    let docker = lab::capture("docker", &["info", "--format", "{{json .}}"]);
    let manifest = json!({"schema_version":1,"experimental":true,"smoke":options.smoke,"unix_time":SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|Failure::error("system clock"))?.as_secs(),"source":lab::capture("git",&["rev-parse","HEAD"]),"changes":lab::capture("git",&["status","--short"]),"tracked_diff_sha256":format!("{:x}",Sha256::digest(lab::command("git",&["diff","HEAD"])?.stdout)),"lock_sha256":format!("{:x}",Sha256::digest(fs::read("Cargo.lock")?)),"rustc":lab::capture("rustc",&["-vV"]),"host":lab::capture("uname",&["-a"]),"filesystem":lab::capture("df",&["-Pk","."]),"docker":docker,"matrix":{"seconds":options.seconds,"repeats":options.repeats,"rows":options.rows,"clients":options.clients,"engines":options.engines,"profiles":options.profiles,"cases":options.cases,"warmup_per_worker":options.warmup,"rate":options.rate,"overhead":options.overhead},"contracts":{"unified":"mTLS; non-admin tenant bench; encrypted durable WAL, serializable; non-root server uid 65532 after root-only volume and key initialization","postgres":"certificate-auth TLS; non-superuser bench; fsync and synchronous_commit on; UNLOGGED only for volatile comparison, not equivalent to no persistence","redis":"TLS + ACL bench key scope; AOF and snapshots off; no durable-write comparison","elasticsearch":"verified TLS + docs-scoped API key; one shard, no replicas; refresh included in load; exact counts; ranking engine-specific","meilisearch":"verified TLS + search-only docs key; async indexing completion included in load; estimated totals and engine-specific matching","overhead":"only supported plaintext loopback transports with authentication; Unified DB and certificate-auth PostgreSQL are N/A","driver":"host process outside container quota; workload/validation CPU and memory are not charged to server; full evaluation requires quiet-host/resource evidence","cache":"first-open is not cold OS cache","retry_count":"not observable inside Unified DB SDK; null, not zero"}});
    write_json(&root.join("manifest.json"), &manifest)?;
    write_json(
        &root.join("driver-binary.json"),
        &json!({
            "sha256": evidence::hash(&std::env::current_exe()?)?,
            "package_version": env!("CARGO_PKG_VERSION"),
            "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        }),
    )?;
    write_json(
        &root.join("tuning.json"),
        &json!({
            "unified_service_admission_bytes": options.unified_service_admission_bytes,
            "constrained_admission_override": null,
            "contract": "explicit optional single-database service tuning; container memory/CPU limits and constrained defaults remain fixed; default-refusal evidence is retained separately",
        }),
    )?;
    write_json(
        &root.join("source-files.json"),
        &evidence::source_inventory()?,
    )?;
    if docker["exit"] != 0 {
        write_json(
            &root.join("blocked.json"),
            &json!({"status":"blocked","reason":"Docker daemon unavailable; no competitive results measured"}),
        )?;
        return Err(Failure::error("Docker unavailable; evidence retained"));
    }
    let private = root.join("private");
    lab::prepare_tls(&private)?;
    let mut pins = std::collections::BTreeMap::new();
    for kind in &options.engines {
        if let Ok(id) = lab::image(*kind, &options.unified_image) {
            pins.insert(kind.name(), id);
        }
    }
    write_json(&root.join("image-pins.json"), &pins)?;
    let mut capabilities = File::create(root.join("capabilities.csv"))?;
    writeln!(capabilities, "engine,workload,support")?;
    for kind in &options.engines {
        for case in &options.cases {
            writeln!(
                capabilities,
                "{},{},{}",
                kind.name(),
                case,
                if kind.supports(case) {
                    "supported"
                } else {
                    "N/A"
                }
            )?;
        }
    }
    capabilities.sync_all()?;
    let mut results = Vec::new();
    let mut sequence = 0;
    let mut random = fixture::Random(20261126);
    for profile in &options.profiles {
        for &rows in &options.rows {
            for repeat in 0..options.repeats {
                let mut engines = options.engines.clone();
                for n in (1..engines.len()).rev() {
                    let other = random.next() as usize % (n + 1);
                    engines.swap(n, other);
                }
                for kind in engines {
                    for family in ["durable", "volatile", "search"] {
                        let cases: Vec<_> = options
                            .cases
                            .iter()
                            .filter(|case| {
                                kind.supports(case)
                                    && if family == "search" {
                                        fixture::SEARCH_NAMES.contains(&case.as_str())
                                    } else if family == "volatile" {
                                        ["get", "put", "mixed", "expire"].contains(&case.as_str())
                                    } else {
                                        !fixture::SEARCH_NAMES.contains(&case.as_str())
                                            && !["get", "put", "mixed", "expire"]
                                                .contains(&case.as_str())
                                    }
                            })
                            .cloned()
                            .collect();
                        if cases.is_empty() {
                            continue;
                        }
                        for plaintext in [false, true] {
                            if plaintext
                                && (!options.overhead
                                    || matches!(kind, Kind::Unified | Kind::Postgres))
                            {
                                continue;
                            }
                            sequence += 1;
                            let prefix = format!(
                                "{sequence:04}-{}-{profile}-{rows}-r{repeat}-{family}-{}",
                                kind.name(),
                                if plaintext { "plaintext" } else { "tls" }
                            );
                            eprintln!("starting {prefix}");
                            let outcome = (|| -> Result<()> {
                                let mut lab = lab::Lab::start(
                                    &root,
                                    &private,
                                    kind,
                                    lab::Profile {
                                        name: profile,
                                        unified_service_admission_bytes: options
                                            .unified_service_admission_bytes,
                                    },
                                    pins.get(kind.name()).ok_or_else(|| {
                                        Failure::error("pinned engine image unavailable")
                                    })?,
                                    sequence,
                                    plaintext,
                                )?;
                                write_json(
                                    &lab.directory.join("image.json"),
                                    &json!({"id":lab.image,"metadata":lab::capture("docker",&["image","inspect",&lab.image]),"profile":profile,"family":family,"rows":rows,"repeat":repeat,"plaintext":plaintext}),
                                )?;
                                let mut admin = bootstrap(&mut lab)?;
                                let _sampler =
                                    resources::Sampler::start(&lab.directory, &lab.name)?;
                                let start = Instant::now();
                                admin.prepare(rows, family == "search", family == "volatile")?;
                                let load = start.elapsed().as_secs_f64();
                                let verify = Instant::now();
                                admin.verify_fixture(
                                    rows,
                                    family == "search",
                                    family == "volatile",
                                )?;
                                security::check(&lab)?;
                                write_json(
                                    &lab.directory.join("load.json"),
                                    &json!({"load_including_schema_and_visibility_seconds":load,"verification_seconds":verify.elapsed().as_secs_f64(),"fixture_sha256":fixture::digest(rows,family=="search",family=="volatile"),"fixture_verified":true}),
                                )?;
                                let oracle = if family == "search" && kind != Kind::Meilisearch {
                                    Some(Oracle::new(rows))
                                } else {
                                    None
                                };
                                for case in &cases {
                                    let mut validation = engine::connect(kind, &lab.bench)?;
                                    if family == "search" {
                                        let evidence = if let Some(oracle) = &oracle {
                                            validate_search(
                                                &mut validation,
                                                kind,
                                                case,
                                                rows,
                                                oracle,
                                            )?
                                        } else {
                                            (0..fixture::QUERY_COUNT).map(|n|validation.search(&fixture::query(case,n,rows),rows).map(|answer|json!({"answer":answer,"exact_equivalence":false}))).collect::<Result<Vec<_>>>()?
                                        };
                                        write_json(
                                            &lab.directory.join(format!("validation-{case}.json")),
                                            &evidence,
                                        )?;
                                    }
                                    for &clients in &options.clients {
                                        let cell = lab.directory.join(format!("{case}-c{clients}"));
                                        fs::create_dir(&cell)?;
                                        lab.snapshot(&format!("before-{case}-c{clients}"));
                                        let mut summary =
                                            measure(&lab, case, rows, clients, &options, &cell)?;
                                        let engine_specific = kind == Kind::Meilisearch;
                                        if engine_specific {
                                            summary.eligible_for_comparison = false;
                                        }
                                        lab.snapshot(&format!("after-{case}-c{clients}"));
                                        write_json(&cell.join("summary.json"), &summary)?;
                                        results.push(json!({"engine":kind.name(),"profile":profile,"rows":rows,"repeat":repeat,"clients":clients,"case":case,"transport":if plaintext{"plaintext"}else{"tls"},"family":family,"comparison_class":if engine_specific{"engine-specific matching and estimated totals"}else{family},"status":if options.smoke{"smoke"}else if engine_specific && summary.successful==summary.attempted{"engine-specific"}else if summary.eligible_for_comparison{"measured"}else{"ineligible"},"summary":summary,"evidence":cell.strip_prefix(&root).unwrap().to_string_lossy()}));
                                        report(&root, &results)?;
                                        write_json(
                                            &root.join(format!(
                                                "progress-{:05}.json",
                                                results.len()
                                            )),
                                            &results.last(),
                                        )?;
                                        if summary.outcomes.get("unknown").copied().unwrap_or(0) > 0
                                        {
                                            return Err(Failure { outcome: Outcome::Unknown, message: "unknown outcome stopped this run; no further workload requests issued".into() });
                                        }
                                    }
                                }
                                operations::run(&mut lab, &mut admin, family, rows)?;
                                Ok(())
                            })();
                            if let Err(error) = outcome {
                                eprintln!("{prefix}: {error}");
                                results.push(json!({"engine":kind.name(),"profile":profile,"rows":rows,"repeat":repeat,"case":family,"clients":null,"status":"failed","outcome":error.outcome,"reason":error.message}));
                                report(&root, &results)?;
                            }
                        }
                    }
                }
            }
        }
    }
    write_json(&root.join("results.json"), &results)?;
    report(&root, &results)?;
    evidence::seal(&root)?;
    if results
        .iter()
        .any(|r| r["status"] == "failed" || (!options.smoke && r["status"] == "ineligible"))
    {
        return Err(Failure::error(
            "evaluation contains failed or ineligible cells; inspect report",
        ));
    }
    Ok(())
}
fn main() {
    if let Err(e) = Options::parse().and_then(run) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acknowledged_state_ignores_failed_updates_and_mixed_reads() {
        let samples: Vec<_> = (0..4)
            .map(|iteration| Sample {
                worker: 0,
                iteration,
                scheduled_ns: 0,
                started_ns: 0,
                finished_ns: 1,
                outcome: if iteration.is_multiple_of(2) {
                    Outcome::Ok
                } else {
                    Outcome::Conflict
                },
            })
            .collect();
        assert_eq!(
            acknowledged_writes(&samples, "put", 1, 1)[0].get(&0),
            Some(&2)
        );
        let samples: Vec<_> = (0..6)
            .map(|iteration| Sample {
                worker: 0,
                iteration,
                scheduled_ns: 0,
                started_ns: 0,
                finished_ns: 1,
                outcome: if iteration == 5 {
                    Outcome::Conflict
                } else {
                    Outcome::Ok
                },
            })
            .collect();
        let expected = acknowledged_writes(&samples, "mixed", 1, 1);
        assert_eq!(expected[0].len(), 1);
        assert_eq!(expected[0].get(&0), Some(&0));
    }
}
