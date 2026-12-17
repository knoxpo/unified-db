//! What the tests of the generated Rust clients share: a database of their own on the server
//! a `UDB_*_URL` variable names, and the built `udb` to push a schema to it. A test whose
//! variable is unset is skipped, like the Go and TypeScript ones.
use std::path::{Path, PathBuf};
use std::process::Command;

pub use deadpool_postgres::Pool;

/// The built udb: `UDB_BIN`, or the repository's debug build.
fn udb() -> PathBuf {
    match std::env::var_os("UDB_BIN") {
        Some(path) => path.into(),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/udb"),
    }
}

/// Runs `udb` with `args` and the variables `env`; panics with its output when it fails.
pub fn run_udb(args: &[&str], env: &[(&str, &str)]) {
    // One at a time: two pushes of one schema would both make its roles, which a server
    // holds once for all its databases.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let udb = udb();
    assert!(udb.exists(), "build udb first: cargo build -p udb");
    let out = Command::new(udb)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("udb runs");
    assert!(
        out.status.success(),
        "udb {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A path inside the repository, from its root.
pub fn repo(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    root.join(path).to_string_lossy().into_owned()
}

/// A pool of `size` connections to `url`, without TLS.
pub fn pool(url: &str, size: usize) -> Pool {
    let manager = deadpool_postgres::Manager::new(
        url.parse().expect("a PostgreSQL URL"),
        tokio_postgres::NoTls,
    );
    Pool::builder(manager)
        .max_size(size)
        .build()
        .expect("a pool")
}

/// `url` with its database replaced.
pub fn at_database(url: &str, database: &str) -> String {
    let (server, query) = match url.split_once('?') {
        Some((server, query)) => (server, format!("?{query}")),
        None => (url, String::new()),
    };
    let slash = server
        .rfind('/')
        .filter(|at| *at > server.find("://").map_or(0, |i| i + 2));
    format!(
        "{}/{database}{query}",
        &server[..slash.unwrap_or(server.len())]
    )
}

/// A database of the test's own on the server `variable` names, made anew: its URL, or
/// `None`, said aloud, when the variable is unset.
pub async fn scratch(variable: &str, name: &str) -> Option<String> {
    let Ok(server) = std::env::var(variable) else {
        eprintln!("skipped: set {variable}");
        return None;
    };
    let database = format!("udb_rs_{name}");
    let admin = pool(&server, 1).get().await.expect("the server answers");
    // Each alone: neither runs inside a transaction block.
    for statement in [
        format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"),
        format!("CREATE DATABASE {database}"),
    ] {
        admin
            .batch_execute(&statement)
            .await
            .expect("a scratch database");
    }
    Some(at_database(&server, &database))
}
