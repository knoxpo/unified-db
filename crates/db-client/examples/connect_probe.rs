//! Connection-path probe: what a new connection costs next to a request on an open one.
//!
//! `cargo run --release --locked -p db-client --example connect_probe -- /path/to/client.json`
//! `... connect_probe -- /path/to/client.json idle COUNT SECONDS` holds COUNT idle connections
//! so the server's memory can be sampled from outside.
//!
//! Loopback has no network delay, so these figures are processing cost only: add the network
//! round trips yourself. Development evidence only; no performance promise.
use db_client::{Client, ClientConfig, request_id};
use db_core::{
    Row, Value,
    wire::{self, Operation, Request, Response},
};
use rustls::{
    ClientConfig as TlsConfig, ClientConnection, HandshakeKind, RootCertStore, StreamOwned,
    client::Resumption,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use std::{error::Error, net::TcpStream, sync::Arc, time::Instant};

type Res<T> = Result<T, Box<dyn Error>>;

const CONNECTS: usize = 300;
const REQUESTS: usize = 20_000;
const COMMITS: usize = 500;

fn summary(mut micros: Vec<f64>) -> serde_json::Value {
    micros.sort_by(f64::total_cmp);
    let at = |q: f64| micros[((micros.len() - 1) as f64 * q) as usize];
    serde_json::json!({
        "samples": micros.len(),
        "mean_us": micros.iter().sum::<f64>() / micros.len() as f64,
        "min_us": micros[0],
        "p50_us": at(0.5),
        "p99_us": at(0.99),
    })
}

fn micros(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1e6
}

fn tls(config: &ClientConfig, resumption: Resumption) -> Res<Arc<TlsConfig>> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(&config.ca_cert)? {
        roots.add(cert?)?;
    }
    let chain = CertificateDer::pem_file_iter(&config.client_cert)?.collect::<Result<_, _>>()?;
    let key = PrivateKeyDer::from_pem_file(&config.client_key)?;
    let mut tls =
        TlsConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)?;
    tls.resumption = resumption;
    Ok(Arc::new(tls))
}

/// Handshakes on one shared TLS configuration, each followed by one request so the client
/// reads any session ticket the server sends. Returns (handshake, handshake + request, resumed).
fn handshakes(config: &ClientConfig, tls: Arc<TlsConfig>) -> Res<(Vec<f64>, Vec<f64>, usize)> {
    let name = ServerName::try_from(config.server_name.clone())?;
    let (mut handshake, mut first, mut resumed) = (Vec::new(), Vec::new(), 0);
    for _ in 0..CONNECTS {
        let started = Instant::now();
        let mut socket = TcpStream::connect(&config.address)?;
        socket.set_nodelay(true)?;
        let mut connection = ClientConnection::new(tls.clone(), name.clone())?;
        while connection.is_handshaking() {
            connection.complete_io(&mut socket)?;
        }
        handshake.push(micros(started));
        resumed += usize::from(connection.handshake_kind() == Some(HandshakeKind::Resumed));
        let mut stream = StreamOwned::new(connection, socket);
        let id = request_id();
        wire::write_frame(
            &mut stream,
            &Request {
                version: wire::VERSION,
                request_id: id.clone(),
                transaction: None,
                deadline_ms: None,
                operation: Operation::Capabilities,
            },
        )?;
        let response: Response = wire::read_frame(&mut stream)?;
        if response.request_id != id || response.result.is_err() {
            return Err("unexpected first response".into());
        }
        first.push(micros(started));
    }
    Ok((handshake, first, resumed))
}

fn main() -> Res<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: connect_probe CLIENT_JSON")?;
    let config: ClientConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let mode = args.next();
    if mode.as_deref() == Some("idle") {
        let count: usize = args.next().ok_or("idle COUNT SECONDS")?.parse()?;
        let seconds: u64 = args.next().ok_or("idle COUNT SECONDS")?.parse()?;
        let mut held = Vec::new();
        for _ in 0..count {
            let mut client = Client::connect(&config)?;
            // One request proves the server admitted and authenticated the connection.
            client.execute(None, request_id(), Operation::Capabilities)?;
            held.push(client);
        }
        println!("holding {}", held.len());
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        return Ok(());
    }
    if let Some("storm") = mode.as_deref() {
        // Concurrent durable commits, then concurrent new connections (each audited durably).
        let threads: usize = args.next().ok_or("storm THREADS COUNT")?.parse()?;
        let count: usize = args.next().ok_or("storm THREADS COUNT")?.parse()?;
        let _ = Client::connect(&config)?.sql(
            None,
            "CREATE TABLE connect_probe (id INTEGER PRIMARY KEY, v TEXT NOT NULL)",
            vec![],
        );
        let rate = |work: &(dyn Fn(usize, usize) -> Res<()> + Sync), each: usize| {
            let started = Instant::now();
            std::thread::scope(|scope| {
                for thread in 0..threads {
                    scope.spawn(move || (0..each).for_each(|n| work(thread, n).unwrap()));
                }
            });
            (threads * each) as f64 / started.elapsed().as_secs_f64()
        };
        let clients: Vec<_> = (0..threads)
            .map(|_| Client::connect(&config).map(std::sync::Mutex::new))
            .collect::<Result<_, _>>()?;
        let run = std::process::id() as i64 * 1_000_000_000;
        let commits = rate(
            &|thread, n| {
                let row = Row::from([
                    (
                        "id".into(),
                        Value::Int(run + (thread * 1_000_000 + n) as i64),
                    ),
                    ("v".into(), Value::Text("v".into())),
                ]);
                let table = "connect_probe".into();
                let put = Operation::Put { table, row };
                clients[thread]
                    .lock()
                    .unwrap()
                    .execute(None, request_id(), put)?;
                Ok(())
            },
            count,
        );
        let connects = rate(
            &|_, _| {
                Client::connect(&config)?.execute(None, request_id(), Operation::Capabilities)?;
                Ok(())
            },
            count / 10,
        );
        println!(
            "{}",
            serde_json::json!({"threads": threads, "commits_per_second": commits, "new_connections_per_second": connects})
        );
        return Ok(());
    }
    let mut report = serde_json::Map::new();

    // What an SDK user pays today: read certificates, build TLS, connect, first request.
    let (mut connect, mut first) = (Vec::new(), Vec::new());
    for _ in 0..CONNECTS {
        let started = Instant::now();
        let mut client = Client::connect(&config)?;
        connect.push(micros(started));
        client.execute(None, request_id(), Operation::Capabilities)?;
        first.push(micros(started));
    }
    report.insert("sdk_connect".into(), summary(connect));
    report.insert("sdk_connect_and_first_request".into(), summary(first));

    let (handshake, first, resumed) = handshakes(&config, tls(&config, Resumption::disabled())?)?;
    report.insert("full_handshake".into(), summary(handshake));
    report.insert("full_handshake_and_first_request".into(), summary(first));
    assert_eq!(resumed, 0);

    let (handshake, first, resumed) = handshakes(&config, tls(&config, Resumption::default())?)?;
    report.insert("resumption_offered_handshake".into(), summary(handshake));
    report.insert(
        "resumption_offered_handshake_and_first_request".into(),
        summary(first),
    );
    report.insert(
        "resumed_handshakes".into(),
        serde_json::json!({"resumed": resumed, "of": CONNECTS}),
    );

    let mut client = Client::connect(&config)?;
    let mut open = Vec::new();
    for _ in 0..REQUESTS {
        let started = Instant::now();
        client.execute(None, request_id(), Operation::Capabilities)?;
        open.push(micros(started));
    }
    report.insert("open_connection_request".into(), summary(open));

    // A durable autocommit write on the same open connection, for scale.
    let _ = client.sql(
        None,
        "CREATE TABLE connect_probe (id INTEGER PRIMARY KEY, v TEXT NOT NULL)",
        vec![],
    );
    let mut commit = Vec::new();
    for id in 0..COMMITS {
        let row = Row::from([
            ("id".into(), Value::Int(id as i64)),
            ("v".into(), Value::Text("v".into())),
        ]);
        let started = Instant::now();
        let table = "connect_probe".into();
        client.execute(None, request_id(), Operation::Put { table, row })?;
        commit.push(micros(started));
    }
    report.insert("open_connection_durable_commit".into(), summary(commit));

    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
