// udb:owned 15c49a20ad67406a — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
//! The runtime every generated Rust client of a PostgreSQL datasource runs on: typed tables,
//! conditions and queries over tokio-postgres, with connections from a deadpool-postgres
//! pool. Every statement is prepared once per connection and reused (`prepare_cached`), and
//! values travel in PostgreSQL's binary format. Build the pool yourself, with TLS if the
//! server needs it, or with [`pool`], and pass it to the generated `Db::new`.
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::hash::Hash;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deadpool_postgres::Object;
use futures_util::TryStreamExt;
use futures_util::future::try_join_all;
use tokio_postgres::types::{FromSql, FromSqlOwned, IsNull, Kind, ToSql, Type, to_sql_checked};

pub use deadpool_postgres::Pool;
pub use rust_decimal::Decimal;
pub use tokio_postgres::Row;
pub use tokio_postgres::types::Json;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// One argument of a statement, owned: values only ever travel as arguments, never inside
/// the statement's text.
pub type Arg = Box<dyn ToSql + Sync + Send>;
/// One argument of a statement, borrowed.
pub type Param<'a> = &'a (dyn ToSql + Sync);

/// Boxes a value as an argument, for [`Cond::raw`].
pub fn arg<T: ToSql + Sync + Send + 'static>(value: T) -> Arg {
    Box::new(value)
}

type BoxError = Box<dyn std::error::Error + Sync + Send>;

/// What a call of the client fails with. Nothing here panics on a database error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// PostgreSQL refused or failed a statement, or the connection did; [`Error::sql_state`]
    /// reads its SQLSTATE.
    #[error("{}", database_text(.0))]
    Database(#[from] tokio_postgres::Error),
    /// No connection could be taken from the pool.
    #[error("connection pool: {0}")]
    Pool(#[from] deadpool_postgres::PoolError),
    /// The client refused the call before anything was sent.
    #[error("{0}")]
    Invalid(String),
    /// A statement returned something this client cannot read.
    #[error("{0}")]
    Decode(String),
    /// A redis write an action queued could not be made. The writes are queued in the
    /// action's PostgreSQL transaction and made after it commits: PostgreSQL stays committed,
    /// and the write that failed, and those after it, wait in the outbox for the next
    /// `drain`. Nothing is lost.
    #[error(
        "action {action}: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: {source}"
    )]
    Action { action: String, source: Box<Error> },
    /// Queued redis writes that a drain could not make; they stay queued.
    #[error("{failed} queued redis writes could not be made and stay queued; the first: {first}")]
    Drain { failed: usize, first: String },
    /// An error of the program's own, returned from inside `tx`, `read` or `run_as`.
    #[error(transparent)]
    Other(BoxError),
}

impl Error {
    /// The five-character SQLSTATE of a database error, such as 23505 for a unique
    /// violation, or `None` when this is not one.
    pub fn sql_state(&self) -> Option<&str> {
        match self {
            Error::Database(e) => e.code().map(|code| code.code()),
            Error::Action { source, .. } => source.sql_state(),
            _ => None,
        }
    }

    /// Wraps an error of the program's own, to return it from inside a transaction.
    pub fn other(error: impl Into<BoxError>) -> Error {
        Error::Other(error.into())
    }
}

/// What the server said, with its SQLSTATE; the driver's own text says only "db error".
fn database_text(error: &tokio_postgres::Error) -> String {
    match (error.as_db_error(), std::error::Error::source(error)) {
        (Some(db), _) => format!("{} (SQLSTATE {})", db.message(), db.code().code()),
        (None, Some(cause)) => format!("{error}: {cause}"),
        (None, None) => error.to_string(),
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Invalid(message.into()))
}

/// A pool of up to `size` connections to the server at `url`, without TLS. For TLS, build a
/// `deadpool_postgres::Pool` with your connector and pass that to `Db::new` instead.
pub fn pool(url: &str, size: usize) -> Result<Pool> {
    use deadpool_postgres::{Manager, ManagerConfig, RecyclingMethod};
    let config: tokio_postgres::Config = url.parse()?;
    let manager = Manager::from_config(
        config,
        tokio_postgres::NoTls,
        ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        },
    );
    Pool::builder(manager)
        .max_size(size.max(1))
        .build()
        .map_err(|e| Error::Invalid(e.to_string()))
}

// ---- connections and transactions ----

const BEGIN: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ";
const BEGIN_READ: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// One connection inside a transaction. If it is dropped while the transaction is open (the
/// future running it was cancelled), the transaction is rolled back before the connection
/// goes back to the pool.
struct Tx {
    conn: Option<Object>,
    open: AtomicBool,
}

impl Tx {
    fn conn(&self) -> Result<&Object> {
        match &self.conn {
            Some(conn) if self.open.load(Ordering::Acquire) => Ok(conn),
            _ => invalid("the transaction has ended: use the client only inside its callback"),
        }
    }

    async fn end(&self, statement: &str) -> Result<()> {
        let conn = self.conn()?;
        self.open.store(false, Ordering::Release);
        Ok(conn.batch_execute(statement).await?)
    }
}

impl Drop for Tx {
    fn drop(&mut self) {
        if !self.open.load(Ordering::Acquire) {
            return;
        }
        let Some(conn) = self.conn.take() else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let _ = conn.batch_execute("ROLLBACK").await;
                });
            }
            // No runtime to roll back on: close the connection, which rolls back too.
            Err(_) => drop(Object::take(conn)),
        }
    }
}

/// Where statements run: a pool, or the one connection of an open transaction.
#[derive(Clone)]
enum Exec {
    Pool(Pool),
    Tx(Arc<Tx>),
}

async fn rows_on<'a, T, I>(
    conn: &Object,
    sql: &str,
    params: I,
    mut map: impl FnMut(&Row) -> Result<T>,
) -> Result<Vec<T>>
where
    I: IntoIterator<Item = Param<'a>>,
    I::IntoIter: ExactSizeIterator,
{
    let statement = conn.prepare_cached(sql).await?;
    let rows = conn.query_raw(&statement, params).await?;
    let mut rows = std::pin::pin!(rows);
    let mut out = Vec::new();
    while let Some(row) = rows.try_next().await? {
        out.push(map(&row)?);
    }
    Ok(out)
}

async fn execute_on<'a, I>(conn: &Object, sql: &str, params: I) -> Result<u64>
where
    I: IntoIterator<Item = Param<'a>>,
    I::IntoIter: ExactSizeIterator,
{
    let statement = conn.prepare_cached(sql).await?;
    Ok(conn.execute_raw(&statement, params).await?)
}

impl Exec {
    /// Runs a statement and reads each row with `map`.
    async fn rows<'a, T, I>(
        &self,
        sql: &str,
        params: I,
        map: impl FnMut(&Row) -> Result<T>,
    ) -> Result<Vec<T>>
    where
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
    {
        match self {
            Exec::Pool(pool) => rows_on(&pool.get().await?, sql, params, map).await,
            Exec::Tx(tx) => rows_on(tx.conn()?, sql, params, map).await,
        }
    }

    /// Runs a statement that returns no rows; gives how many it changed.
    async fn execute<'a, I>(&self, sql: &str, params: I) -> Result<u64>
    where
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
    {
        match self {
            Exec::Pool(pool) => execute_on(&pool.get().await?, sql, params).await,
            Exec::Tx(tx) => execute_on(tx.conn()?, sql, params).await,
        }
    }

    /// The single value of a statement that returns one row; `None` when it is NULL.
    async fn value<'a, T, I>(&self, sql: &str, params: I) -> Result<Option<T>>
    where
        T: FromSqlOwned,
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
    {
        let mut rows = self
            .rows(sql, params, |row| Ok(row.try_get::<_, Option<T>>(0)?))
            .await?;
        match rows.pop() {
            Some(value) => Ok(value),
            None => Err(Error::Decode("the statement returned no row".into())),
        }
    }

    /// Statements without arguments, sent as they are.
    async fn batch(&self, sql: &str) -> Result<()> {
        match self {
            Exec::Pool(pool) => Ok(pool.get().await?.batch_execute(sql).await?),
            Exec::Tx(tx) => Ok(tx.conn()?.batch_execute(sql).await?),
        }
    }

    fn pooled(&self) -> bool {
        matches!(self, Exec::Pool(_))
    }

    /// Runs `work` in a transaction at REPEATABLE READ: committed if it returns `Ok`, rolled
    /// back otherwise. Inside a transaction already, `work` runs in a savepoint of it. A
    /// transaction that only reads is always rolled back: there is nothing to commit.
    async fn transaction<T, Fut>(
        &self,
        read_only: bool,
        work: impl FnOnce(Exec) -> Fut,
    ) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        match self {
            Exec::Pool(pool) => {
                let tx = Arc::new(Tx {
                    conn: Some(pool.get().await?),
                    open: AtomicBool::new(true),
                });
                tx.conn()?
                    .batch_execute(if read_only { BEGIN_READ } else { BEGIN })
                    .await?;
                let out = work(Exec::Tx(tx.clone())).await;
                let ended = match out.is_ok() && !read_only {
                    true => tx.end("COMMIT").await,
                    false => tx.end("ROLLBACK").await,
                };
                // The work's own error says more than a failed rollback after it.
                match (out, ended) {
                    (Ok(_), Err(e)) => Err(e),
                    (out, _) => out,
                }
            }
            Exec::Tx(_) if read_only => invalid(
                "read runs its own transaction: call it on the client itself, not inside tx",
            ),
            Exec::Tx(tx) => {
                tx.conn()?.batch_execute("SAVEPOINT udb_tx").await?;
                let out = work(self.clone()).await;
                let end = match out.is_ok() {
                    true => "RELEASE SAVEPOINT udb_tx",
                    false => "ROLLBACK TO SAVEPOINT udb_tx",
                };
                let ended = tx.conn()?.batch_execute(end).await;
                match (out, ended) {
                    (Ok(_), Err(e)) => Err(e.into()),
                    (out, _) => out,
                }
            }
        }
    }
}

// ---- read routing ----

/// Where the last read that could go to a standby went. `target` is "primary" or "standby";
/// `standby` names it; `pinned` says why a read stayed on the primary: "after-write" (no
/// standby shows this client's last write yet), "lag" (none is within its bound) or
/// "standby-error".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub target: &'static str,
    pub standby: Option<String>,
    pub pinned: Option<&'static str>,
}

impl Route {
    fn primary(pinned: Option<&'static str>) -> Route {
        Route {
            target: "primary",
            standby: None,
            pinned,
        }
    }
}

/// A standby a client may read from: its name in the schema, its pool, and how far behind
/// the primary a read from it may be.
pub struct Standby {
    pub name: &'static str,
    pub pool: Option<Pool>,
    pub lag: Duration,
}

struct StandbyConn {
    name: &'static str,
    exec: Exec,
    lag: Duration,
}

#[derive(Default)]
struct Freshness {
    /// Until when the last check holds.
    fresh_until: Option<Instant>,
    /// When set, the primary's position after this client's last write: nothing older is
    /// read from the standby.
    must_see: Option<String>,
}

struct RouterState {
    turn: usize,
    samples: VecDeque<(Instant, String)>,
    standbys: Vec<Freshness>,
}

/// Sends reads outside a transaction to a standby and keeps everything else on the primary.
/// A client never reads from a standby anything older than its own last write: after a write
/// the primary's position is taken, and a standby is used only once it has replayed up to
/// it. Otherwise a standby must have replayed the position the primary had its lag ago; that
/// is asked at most once a second per standby, so a read may be up to one second staler than
/// the bound.
struct Router {
    primary: Exec,
    standbys: Vec<StandbyConn>,
    /// Whatever went to the primary may have written.
    written: AtomicBool,
    // ponytail: one pick at a time, as in the Go client; the lock is held while a standby is
    // asked its position, at most once a second each. Per-standby locks if that ever shows.
    state: tokio::sync::Mutex<RouterState>,
    last: Mutex<Route>,
}

impl Router {
    fn note(&self, route: Route) {
        if let Ok(mut last) = self.last.lock() {
            *last = route;
        }
    }

    async fn position(&self, state: &mut RouterState, now: Instant) -> Option<String> {
        let lsn = self
            .primary
            .value::<String, _>("SELECT pg_current_wal_lsn()::text", [])
            .await
            .ok()??;
        state.samples.push_back((now, lsn.clone()));
        Some(lsn)
    }

    /// The standby the next read may use, or `None`: then it runs on the primary.
    async fn pick(&self) -> Option<usize> {
        let mut state = self.state.lock().await;
        let now = Instant::now();
        if self.written.swap(false, Ordering::AcqRel) {
            let Some(lsn) = self.position(&mut state, now).await else {
                self.written.store(true, Ordering::Release);
                self.note(Route::primary(Some("standby-error")));
                return None;
            };
            for standby in &mut state.standbys {
                standby.must_see = Some(lsn.clone());
            }
        }
        let mut pinned = "lag";
        let count = self.standbys.len();
        for i in 0..count {
            let at = (state.turn + i) % count;
            let standby = &self.standbys[at];
            let fresh = &state.standbys[at];
            if fresh.must_see.is_none() && fresh.fresh_until.is_some_and(|until| until > now) {
                state.turn = (at + 1) % count;
                self.note(Route {
                    target: "standby",
                    standby: Some(standby.name.into()),
                    pinned: None,
                });
                return Some(at);
            }
            let after_write = fresh.must_see.is_some();
            let bound = match &fresh.must_see {
                Some(lsn) => lsn.clone(),
                None => {
                    let recent = state
                        .samples
                        .back()
                        .is_some_and(|(at, _)| *at + Duration::from_secs(1) > now);
                    if !recent {
                        if self.position(&mut state, now).await.is_none() {
                            pinned = "standby-error";
                            continue;
                        }
                        // Keep what the longest bound needs, and one sample older than that.
                        let longest = self.standbys.iter().map(|s| s.lag).max()?;
                        let keep = longest + Duration::from_secs(2);
                        while state.samples.len() > 1 && state.samples[1].0 + keep < now {
                            state.samples.pop_front();
                        }
                    }
                    // The newest position at least lag old. Before one exists the oldest known
                    // position stands in: it is stricter, never looser.
                    let mut bound = state.samples.front()?.1.clone();
                    for (at, lsn) in &state.samples {
                        if *at + standby.lag <= now {
                            bound.clone_from(lsn);
                        }
                    }
                    bound
                }
            };
            let reached = standby
                .exec
                .value::<bool, _>(
                    "SELECT pg_last_wal_replay_lsn() >= $1::text::pg_lsn",
                    [&bound as Param],
                )
                .await;
            match reached {
                Ok(Some(true)) => {
                    state.standbys[at] = Freshness {
                        fresh_until: Some(now + Duration::from_secs(1)),
                        must_see: None,
                    };
                    state.turn = (at + 1) % count;
                    self.note(Route {
                        target: "standby",
                        standby: Some(standby.name.into()),
                        pinned: None,
                    });
                    return Some(at);
                }
                Err(_) => pinned = "standby-error",
                Ok(_) if after_write => pinned = "after-write",
                Ok(_) => {}
            }
            state.standbys[at].fresh_until = None;
        }
        self.note(Route::primary(Some(pinned)));
        None
    }

    /// A standby failed a read: it is checked again before it is used again.
    async fn failed(&self, at: usize) {
        self.state.lock().await.standbys[at].fresh_until = None;
        self.note(Route::primary(Some("standby-error")));
    }

    /// Where a transaction that only reads runs: a standby the next read may use, else the
    /// primary itself, not marked as written to.
    async fn reader(&self) -> &Exec {
        match self.pick().await {
            Some(at) => &self.standbys[at].exec,
            None => &self.primary,
        }
    }
}

// ---- the client's core ----

/// What a generated `Db` holds: where its statements run and, after `route`, the standbys
/// its reads may go to.
#[derive(Clone)]
pub struct Core {
    exec: Exec,
    router: Option<Arc<Router>>,
}

impl Core {
    pub fn new(pool: Pool) -> Core {
        Core {
            exec: Exec::Pool(pool),
            router: None,
        }
    }

    /// The primary as everything but a routed read uses it. Whatever is sent through it may
    /// have written, so the next routed read checks a standby against the primary's position
    /// first. Marking a statement that only read costs that check and nothing else.
    fn primary(&self) -> &Exec {
        if let Some(router) = &self.router {
            router.written.store(true, Ordering::Release);
        }
        &self.exec
    }

    /// Runs a read where it may be served: on a standby after `route`, else on the primary.
    /// A standby that fails it (it cancelled the query to replay, or is gone) is retried once
    /// on the primary, which is safe because nothing was written.
    async fn read_rows<'a, T, I>(
        &self,
        routed: bool,
        sql: &str,
        params: I,
        mut map: impl FnMut(&Row) -> Result<T>,
    ) -> Result<Vec<T>>
    where
        I: IntoIterator<Item = Param<'a>> + Clone,
        I::IntoIter: ExactSizeIterator,
    {
        let Some(router) = self.router.as_ref().filter(|_| routed) else {
            return self.primary().rows(sql, params, map).await;
        };
        if let Some(at) = router.pick().await {
            let standby = &router.standbys[at].exec;
            match standby.rows(sql, params.clone(), &mut map).await {
                Ok(rows) => return Ok(rows),
                Err(_) => router.failed(at).await,
            }
        }
        router.primary.rows(sql, params, map).await
    }

    /// The result of a function: `None` when it returns null.
    pub async fn function<'a, T, I>(&self, sql: &str, params: I) -> Result<Option<T>>
    where
        T: FromSqlOwned,
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
    {
        self.primary().value(sql, params).await
    }

    /// The result of a function proven to only read: after `route` it may run on a standby.
    pub async fn reading_function<'a, T, I>(&self, sql: &str, params: I) -> Result<Option<T>>
    where
        T: FromSqlOwned,
        I: IntoIterator<Item = Param<'a>> + Clone,
        I::IntoIter: ExactSizeIterator,
    {
        let mut rows = self
            .read_rows(true, sql, params, |row| Ok(row.try_get::<_, Option<T>>(0)?))
            .await?;
        match rows.pop() {
            Some(value) => Ok(value),
            None => Err(Error::Decode("the statement returned no row".into())),
        }
    }

    /// Runs a procedure.
    pub async fn procedure<'a, I>(&self, sql: &str, params: I) -> Result<()>
    where
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
    {
        self.primary().execute(sql, params).await.map(|_| ())
    }

    /// The rows of a statement the generated client wrote, such as a graph walk.
    pub async fn query<'a, M: Model, I>(&self, sql: &str, params: I) -> Result<Vec<M>>
    where
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
    {
        self.primary()
            .rows(sql, params, |row| M::from_row(row, 0))
            .await
    }

    /// Runs `work` in one transaction: committed if it returns `Ok`, rolled back otherwise.
    /// Inside a transaction, a savepoint of it.
    pub async fn tx<T, Fut>(&self, work: impl FnOnce(Core) -> Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        self.primary()
            .transaction(false, |exec| work(Core { exec, router: None }))
            .await
    }

    /// Runs `work` in one transaction that only reads, against one snapshot: on a standby
    /// when the client has one to use (after `route`), else on the primary. The server
    /// refuses any write in it (SQLSTATE 25006).
    pub async fn read<T, Fut>(&self, work: impl FnOnce(Core) -> Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        let exec = match &self.router {
            Some(router) => router.reader().await,
            None => &self.exec,
        };
        exec.transaction(true, |exec| work(Core { exec, router: None }))
            .await
    }

    /// Gives the client standbys to read from. It checks first that the client's own
    /// connection is the primary and each standby is one, and refuses otherwise, so that a
    /// miswired address is refused before any call. A standby without a pool is left out.
    pub async fn route(&self, standbys: Vec<Standby>) -> Result<Core> {
        if !self.exec.pooled() {
            return invalid("route needs the client itself, not one inside a transaction");
        }
        let recovering = |exec: Exec| async move {
            exec.value::<bool, _>("SELECT pg_is_in_recovery()", [])
                .await
                .map(|found| found == Some(true))
        };
        if recovering(self.exec.clone()).await? {
            return invalid("the client's own connection is a standby: it must be the primary");
        }
        let mut conns = Vec::new();
        for standby in standbys {
            let Some(pool) = standby.pool else { continue };
            let exec = Exec::Pool(pool);
            if !recovering(exec.clone()).await? {
                return invalid(format!(
                    "{} is not a standby: it is not in recovery",
                    standby.name
                ));
            }
            conns.push(StandbyConn {
                name: standby.name,
                exec,
                lag: standby.lag,
            });
        }
        let state = RouterState {
            turn: 0,
            samples: VecDeque::new(),
            standbys: conns.iter().map(|_| Freshness::default()).collect(),
        };
        let router = Router {
            primary: self.exec.clone(),
            standbys: conns,
            written: AtomicBool::new(false),
            state: tokio::sync::Mutex::new(state),
            last: Mutex::new(Route::primary(None)),
        };
        Ok(Core {
            exec: self.exec.clone(),
            router: Some(Arc::new(router)).filter(|r| !r.standbys.is_empty()),
        })
    }

    /// Where the last read that could go to a standby went, and why.
    pub fn routed(&self) -> Route {
        let last = self.router.as_ref().and_then(|r| r.last.lock().ok());
        last.map_or(Route::primary(None), |last| last.clone())
    }

    /// Runs `work` in a transaction in which the tables of `@@tenant` models are that
    /// tenant's (schema `t_<tenant>`); shared tables are unchanged. The search path is set
    /// for that transaction only, so a pooled connection goes back to the pool without it. It
    /// fails when the tenant has no schema rather than letting PostgreSQL skip it and read
    /// shared tables.
    pub async fn in_tenant<T, Fut>(&self, tenant: &str, work: impl FnOnce(Core) -> Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        let valid = (1..=40).contains(&tenant.len())
            && tenant.starts_with(|c: char| c.is_ascii_lowercase())
            && tenant
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return invalid(
                "tenant: use 1 to 40 lowercase letters, digits and underscores, starting with a letter",
            );
        }
        let schema = format!("t_{tenant}");
        let path = format!("\"{schema}\", public");
        self.tx(|tx| async move {
            let exists = tx
                .exec
                .value::<bool, _>(
                    "SELECT to_regnamespace($1::text) IS NOT NULL",
                    [&schema as Param],
                )
                .await?;
            if exists != Some(true) {
                return invalid(format!(
                    "tenant {tenant} has no schema; create it with udb push --tenant {tenant}"
                ));
            }
            tx.exec
                .rows(
                    "SELECT set_config('search_path', $1, true)",
                    [&path as Param],
                    |_| Ok(()),
                )
                .await?;
            work(tx).await
        })
        .await
    }

    /// Runs `work` in a transaction as a role, one of `roles`, with each setting set for that
    /// transaction only, so the database's rules for that role decide what `work` sees and
    /// changes. `resolve` says which role and settings; it runs first, in the same
    /// transaction and as the program's own login, so it may read the row a user's role comes
    /// from.
    ///
    /// With `read`, the transaction only reads, on a standby or the primary. When `lookup`
    /// says `resolve` reads a row, it does so on the primary first and in a transaction of
    /// its own: on a standby a role just taken away would go on applying for as long as the
    /// standby is behind.
    pub async fn run_as<T, Who, Fut>(
        &self,
        read: bool,
        lookup: bool,
        roles: &[&str],
        resolve: impl FnOnce(Core) -> Who,
        work: impl FnOnce(Core) -> Fut,
    ) -> Result<T>
    where
        Who: Future<Output = Result<(String, Vec<(&'static str, String)>)>>,
        Fut: Future<Output = Result<T>>,
    {
        if !self.exec.pooled() {
            return invalid(
                "run_as runs its own transaction: call it on the client itself, not inside tx",
            );
        }
        if !read {
            return self
                .tx(|tx| async move {
                    let (role, settings) = resolve(tx.clone()).await?;
                    enter_role(&tx, roles, &role, &settings).await?;
                    work(tx).await
                })
                .await;
        }
        let (role, settings) = match lookup {
            true => {
                self.exec
                    .transaction(true, |exec| resolve(Core { exec, router: None }))
                    .await?
            }
            false => resolve(self.clone()).await?,
        };
        self.read(|tx| async move {
            enter_role(&tx, roles, &role, &settings).await?;
            work(tx).await
        })
        .await
    }

    /// Reads the cluster as the server reports it, with the statement the generated client
    /// embeds: the one `udb stats` and `udb cluster check` send.
    pub async fn cluster(&self, sql: &str) -> Result<ClusterStatus> {
        let text = self.primary().value::<String, _>(sql, []).await?;
        text.and_then(|text| serde_json::from_str(&text).ok())
            .ok_or_else(|| {
                Error::Decode("the cluster status statement returned no document".into())
            })
    }
}

/// Switches `tx` to `role` with its settings.
async fn enter_role(
    tx: &Core,
    roles: &[&str],
    role: &str,
    settings: &[(&'static str, String)],
) -> Result<()> {
    if !roles.contains(&role) {
        return invalid(format!("{role:?} is not a role of the schema"));
    }
    tx.exec
        .batch(&format!("SET LOCAL ROLE \"{}\"", role.replace('"', "\"\"")))
        .await?;
    if settings.is_empty() {
        return Ok(());
    }
    // Every setting in one statement: one round trip, however many there are.
    let (mut sql, mut params) = (String::from("SELECT "), Vec::<Param>::new());
    for (i, (name, value)) in settings.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&format!("set_config(${}, ${}, true)", 2 * i + 1, 2 * i + 2));
        params.push(name);
        params.push(value);
    }
    tx.exec.rows(&sql, params, |_| Ok(())).await.map(|_| ())
}

/// An auth value in the text form PostgreSQL reads it back from a setting.
pub trait AuthText {
    fn auth_text(&self) -> String;
}

macro_rules! auth_text {
    ($($ty:ty),*) => {$(
        impl AuthText for $ty {
            fn auth_text(&self) -> String {
                self.to_string()
            }
        }
    )*};
}
auth_text!(
    bool,
    i64,
    f64,
    String,
    uuid::Uuid,
    Decimal,
    chrono::NaiveDate
);

impl AuthText for chrono::DateTime<chrono::Utc> {
    fn auth_text(&self) -> String {
        self.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    }
}

/// What a server reports of its replication, and how that differs from the schema's cluster
/// block: the reading of `Db::cluster`, `udb stats --json` and `udb cluster check`. No
/// address, host or connection string is in it.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterStatus {
    /// "primary" or "standby".
    pub role: String,
    /// The write position of a primary, the replay position of a standby.
    pub position: Option<String>,
    /// Whether the role may read other sessions' statistics. Without that no standby is
    /// reported as missing.
    pub visible: bool,
    pub synchronous_commit: String,
    pub synchronous_standby_names: String,
    #[serde(default)]
    pub standbys: Vec<ClusterStandby>,
    #[serde(default)]
    pub slots: Vec<ClusterSlot>,
    /// The declared parameters, with what the server holds for each.
    #[serde(default)]
    pub settings: Vec<ClusterSetting>,
    #[serde(default)]
    pub publications: Vec<ClusterPublication>,
    /// What this database receives by logical replication.
    #[serde(default)]
    pub subscriptions: Vec<ClusterSubscription>,
    /// On a standby: its receiver's state and slot.
    pub receiver: Option<ClusterReceiver>,
    /// On a standby: seconds since the last commit it replayed.
    pub replay_age_seconds: Option<f64>,
    /// Every difference between the schema's block and the server.
    #[serde(default)]
    pub drift: Vec<ClusterDrift>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterStandby {
    pub name: String,
    pub state: String,
    pub sync: String,
    pub lag_bytes: Option<i64>,
    pub write_lag_seconds: Option<f64>,
    pub flush_lag_seconds: Option<f64>,
    pub replay_lag_seconds: Option<f64>,
    /// From the schema: its slot, whether it is within its lag, whether clients may read
    /// from it.
    pub slot: Option<String>,
    pub within_lag: Option<bool>,
    pub routed: bool,
    pub declared: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterSlot {
    pub name: String,
    pub kind: String,
    pub active: bool,
    pub wal_status: Option<String>,
    pub retained_bytes: Option<i64>,
    pub declared: bool,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterSetting {
    pub scope: String,
    pub name: String,
    pub set: String,
    pub held: Option<String>,
    pub same: bool,
    pub known: bool,
    pub pending_restart: bool,
    pub context: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterPublication {
    pub name: String,
    pub tables: Vec<String>,
    pub declared: bool,
    pub managed: bool,
}

/// `running` is false when a subscription's worker has stopped.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterSubscription {
    pub name: String,
    pub publications: Vec<String>,
    pub enabled: bool,
    pub running: bool,
    pub declared: bool,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterReceiver {
    pub status: Option<String>,
    pub slot: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ClusterDrift {
    pub what: String,
    pub problem: String,
    pub kind: String,
}

// ---- actions and the outbox ----

/// The connection to a redis datasource, for actions that write redis. `command` runs one
/// command, its name and then its arguments; every call this module makes is one FCALL of
/// the library `udb push` loaded. A crate that also holds the redis datasource's client has
/// this implemented for its connection already. Over redis-rs:
///
/// ```ignore
/// impl Redis for MyRedis {
///     async fn command(&self, args: Vec<String>) -> Result<(), String> {
///         let mut conn = self.0.clone(); // a redis::aio::MultiplexedConnection
///         let mut command = redis::Cmd::new();
///         command.arg(&args);
///         command
///             .query_async::<redis::Value>(&mut conn)
///             .await
///             .map(|_| ())
///             .map_err(|e| e.to_string())
///     }
/// }
/// ```
pub trait Redis: Sync {
    fn command(
        &self,
        args: Vec<String>,
    ) -> impl Future<Output = std::result::Result<(), String>> + Send;
}

/// For actions that write nothing to redis.
pub struct NoRedis;

impl Redis for NoRedis {
    async fn command(&self, _: Vec<String>) -> std::result::Result<(), String> {
        Err("this action was given no redis connection".into())
    }
}

#[derive(serde::Deserialize)]
struct QueuedWrite {
    source: String,
    model: String,
    k: Option<String>,
    #[serde(default)]
    f: Vec<String>,
    set: Option<Vec<String>>,
    #[serde(default)]
    del: Vec<String>,
}

const OUTBOX: &str = r#""public"."_udb_outbox""#;

impl Core {
    /// Makes the redis writes that committed actions queued, in the order of their versions,
    /// and removes each from the outbox once it is made; gives how many it made. One drain
    /// runs at a time for a database; another waits for it, up to five seconds, so the writes
    /// of an action are made by the time its call returns, or the caller is told. A write
    /// that fails is recorded with its error and stays queued; the drain goes on with the
    /// rest, since the order between rows does not matter: making a write twice, or after a
    /// newer one of the same row, changes nothing, the row's version decides.
    pub async fn drain(&self, redis: &impl Redis) -> Result<usize> {
        if !self.exec.pooled() {
            return invalid("call drain on the client itself, not inside tx or run_as");
        }
        let (mut made, mut failed, mut first) = (0usize, 0usize, None::<String>);
        // Past the rows this drain has seen, so one that failed is not tried again in this call.
        let (mut after_v, mut after_id) = (i64::MIN, String::new());
        loop {
            let seen = (after_v, after_id.clone());
            let batch = self
                .tx(|tx| async move {
                    tx.exec
                        .batch("SET LOCAL lock_timeout = '5s'; SELECT pg_advisory_xact_lock(hashtext('_udb_outbox'))")
                        .await?;
                    let select = format!(
                        r#"SELECT "id"::text, "v", "op"::text FROM {OUTBOX} WHERE ("v", "id"::text) > ($1, $2) ORDER BY "v", "id"::text LIMIT 100"#
                    );
                    let queued = tx
                        .exec
                        .rows(&select, [&seen.0 as Param, &seen.1], |row| {
                            Ok((
                                row.try_get::<_, String>(0)?,
                                row.try_get::<_, i64>(1)?,
                                row.try_get::<_, String>(2)?,
                            ))
                        })
                        .await?;
                    let mut outcome = Vec::with_capacity(queued.len());
                    for (id, v, op) in queued {
                        let op: QueuedWrite = serde_json::from_str(&op).map_err(|e| {
                            Error::Decode(format!(
                                "the outbox holds a write this client cannot read: {e}"
                            ))
                        })?;
                        let (shape, values) = match op.set {
                            Some(set) => (
                                serde_json::json!({"op": "set", "v": v.to_string(), "f": op.f}),
                                set,
                            ),
                            None => (
                                serde_json::json!({"op": "delete", "v": v.to_string()}),
                                op.del,
                            ),
                        };
                        let mut args = vec![
                            "FCALL".to_string(),
                            format!("udb_{}_apply", op.source),
                            "0".to_string(),
                            op.model.clone(),
                            shape.to_string(),
                        ];
                        args.extend(values);
                        let error = redis.command(args).await.err();
                        match &error {
                            Some(error) => {
                                let update = format!(
                                    r#"UPDATE {OUTBOX} SET "attempts" = "attempts" + 1, "error" = $2 WHERE "id" = $1::text::uuid"#
                                );
                                tx.exec.execute(&update, [&id as Param, error]).await?;
                            }
                            // Made: it goes, and with it the older writes of the same redis row
                            // that are still queued. The library would refuse them as older;
                            // left to wait, one could outlive the version a delete leaves
                            // behind and bring the row back.
                            None => {
                                let delete = format!(
                                    r#"DELETE FROM {OUTBOX} WHERE "id" = $1::text::uuid OR ("v" < $2 AND "op"->>'source' = $3 AND "op"->>'model' = $4 AND "op"->>'k' = $5)"#
                                );
                                tx.exec
                                    .execute(
                                        &delete,
                                        [&id as Param, &v, &op.source, &op.model, &op.k],
                                    )
                                    .await?;
                            }
                        }
                        outcome.push((id, v, error));
                    }
                    Ok(outcome)
                })
                .await?;
            let rows = batch.len();
            for (id, v, error) in batch {
                (after_v, after_id) = (v, id);
                match error {
                    None => made += 1,
                    Some(error) => {
                        failed += 1;
                        first.get_or_insert(error);
                    }
                }
            }
            if rows < 100 {
                return match first {
                    Some(first) => Err(Error::Drain { failed, first }),
                    None => Ok(made),
                };
            }
        }
    }

    /// Runs an action's function in one transaction; `read` takes its result, a JSON
    /// document, in that transaction. The redis writes it makes are rows of the outbox,
    /// committed with everything else, and made by a drain once the transaction has
    /// committed. `redis` is `None` for an action that writes nothing to redis, which may run
    /// inside `tx` as part of it.
    pub async fn action<'a, T, I, R, Fut>(
        &self,
        name: &str,
        sql: &str,
        params: I,
        redis: Option<&R>,
        read: impl FnOnce(Core, serde_json::Value) -> Fut,
    ) -> Result<T>
    where
        I: IntoIterator<Item = Param<'a>>,
        I::IntoIter: ExactSizeIterator,
        R: Redis,
        Fut: Future<Output = Result<T>>,
    {
        if redis.is_some() && !self.exec.pooled() {
            return invalid(format!(
                "action {name} writes redis after its transaction commits: call it on the client itself, not inside tx or run_as"
            ));
        }
        let out = self
            .tx(|tx| async move {
                let text = tx.exec.value::<String, _>(sql, params).await?;
                let document = text
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .ok_or_else(|| Error::Decode(format!("action {name} returned no result")))?;
                let result = document.get("result").cloned();
                read(tx, result.unwrap_or(serde_json::Value::Null)).await
            })
            .await?;
        if let Some(redis) = redis {
            self.drain(redis).await.map_err(|e| Error::Action {
                action: name.into(),
                source: Box::new(e),
            })?;
        }
        Ok(out)
    }

    /// Reads the value an action returned, text or null, with `sql`, which casts it back.
    pub async fn action_value<T: FromSqlOwned>(
        &self,
        sql: &str,
        result: serde_json::Value,
    ) -> Result<Option<T>> {
        match result {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(text) => self.exec.value(sql, [&text as Param]).await,
            _ => Err(Error::Decode(
                "an action returned a value that is not text".into(),
            )),
        }
    }

    /// Reads the rows an action returned, each a JSON array of its columns as text, with
    /// `sql`, which casts each back to its column's type. `one`: the result is a single row,
    /// or null.
    pub async fn action_rows<M: Model>(
        &self,
        sql: &str,
        result: serde_json::Value,
        one: bool,
    ) -> Result<Vec<M>> {
        if result.is_null() {
            return Ok(Vec::new());
        }
        let document = match one {
            true => serde_json::Value::Array(vec![result]).to_string(),
            false => result.to_string(),
        };
        self.exec
            .rows(sql, [&document as Param], |row| M::from_row(row, 0))
            .await
    }
}

// ---- value types ----

/// A pgvector value.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Vector(pub Vec<f32>);

impl From<Vec<f32>> for Vector {
    fn from(values: Vec<f32>) -> Vector {
        Vector(values)
    }
}

impl ToSql for Vector {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut tokio_postgres::types::private::BytesMut,
    ) -> std::result::Result<IsNull, BoxError> {
        let length = u16::try_from(self.0.len()).map_err(|_| "a vector holds too many values")?;
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        for value in &self.0 {
            out.extend_from_slice(&value.to_be_bytes());
        }
        Ok(IsNull::No)
    }
    fn accepts(ty: &Type) -> bool {
        ty.name() == "vector"
    }
    to_sql_checked!();
}

impl<'a> FromSql<'a> for Vector {
    fn from_sql(_: &Type, raw: &'a [u8]) -> std::result::Result<Vector, BoxError> {
        let bad = || BoxError::from("not a vector");
        let (head, body) = raw.split_at_checked(4).ok_or_else(bad)?;
        let length = usize::from(u16::from_be_bytes([head[0], head[1]]));
        if body.len() != 4 * length {
            return Err(bad());
        }
        let values = body.chunks_exact(4);
        Ok(Vector(
            values
                .map(|b| f32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
        ))
    }
    fn accepts(ty: &Type) -> bool {
        ty.name() == "vector"
    }
}

/// A vector distance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Cosine,
    L2,
    /// Orders by negative inner product, as pgvector defines it.
    InnerProduct,
}

/// A duration as PostgreSQL holds it: months, days and microseconds, each on its own.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub struct Interval {
    pub months: i32,
    pub days: i32,
    pub micros: i64,
}

impl ToSql for Interval {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut tokio_postgres::types::private::BytesMut,
    ) -> std::result::Result<IsNull, BoxError> {
        out.extend_from_slice(&self.micros.to_be_bytes());
        out.extend_from_slice(&self.days.to_be_bytes());
        out.extend_from_slice(&self.months.to_be_bytes());
        Ok(IsNull::No)
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::INTERVAL
    }
    to_sql_checked!();
}

impl<'a> FromSql<'a> for Interval {
    fn from_sql(_: &Type, raw: &'a [u8]) -> std::result::Result<Interval, BoxError> {
        let raw: [u8; 16] = raw.try_into().map_err(|_| "not an interval")?;
        let part = |from: usize| [raw[from], raw[from + 1], raw[from + 2], raw[from + 3]];
        Ok(Interval {
            micros: i64::from_be_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]),
            days: i32::from_be_bytes(part(8)),
            months: i32::from_be_bytes(part(12)),
        })
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::INTERVAL
    }
}

/// Declares an enum of the schema: its values as PostgreSQL and JSON spell them.
#[allow(unused_macros)]
macro_rules! pg_enum {
    ($name:ident { $($variant:ident = $value:literal),* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $(#[serde(rename = $value)] $variant),*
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

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = $crate::runtime::Error;
            fn from_str(text: &str) -> $crate::runtime::Result<$name> {
                match text {
                    $($value => Ok($name::$variant),)*
                    other => Err($crate::runtime::Error::Decode(format!(
                        "{other:?} is not a value of {}",
                        stringify!($name)
                    ))),
                }
            }
        }

        impl tokio_postgres::types::ToSql for $name {
            fn to_sql(
                &self,
                _: &tokio_postgres::types::Type,
                out: &mut tokio_postgres::types::private::BytesMut,
            ) -> std::result::Result<tokio_postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
                out.extend_from_slice(self.as_str().as_bytes());
                Ok(tokio_postgres::types::IsNull::No)
            }
            fn accepts(ty: &tokio_postgres::types::Type) -> bool {
                $crate::runtime::enum_or_text(ty)
            }
            tokio_postgres::types::to_sql_checked!();
        }

        impl<'a> tokio_postgres::types::FromSql<'a> for $name {
            fn from_sql(
                _: &tokio_postgres::types::Type,
                raw: &'a [u8],
            ) -> std::result::Result<$name, Box<dyn std::error::Error + Sync + Send>> {
                Ok(std::str::from_utf8(raw)?.parse::<$name>()?)
            }
            fn accepts(ty: &tokio_postgres::types::Type) -> bool {
                $crate::runtime::enum_or_text(ty)
            }
        }

        impl $crate::runtime::AuthText for $name {
            fn auth_text(&self) -> String {
                self.as_str().to_string()
            }
        }

        $crate::runtime::scalar_key!($name);
    };
}
#[allow(unused_imports)]
pub(crate) use pg_enum;

/// Whether a PostgreSQL type holds an enum's value: an enum type, or text.
pub fn enum_or_text(ty: &Type) -> bool {
    matches!(ty.kind(), Kind::Enum(_)) || matches!(*ty, Type::TEXT | Type::VARCHAR)
}

// ---- conditions ----

enum Part {
    Text(Cow<'static, str>),
    Arg(Arg),
}

/// A condition over one table's columns. The default `Cond` matches every row in a read;
/// `update` and `delete` refuse it, so say [`Cond::all`] to mean every row there.
#[derive(Default)]
pub struct Cond {
    parts: Vec<Part>,
}

fn text(text: &'static str) -> Part {
    Part::Text(Cow::Borrowed(text))
}

impl Cond {
    /// Matches every row.
    pub fn all() -> Cond {
        Cond {
            parts: vec![text("TRUE")],
        }
    }

    /// A condition the typed columns cannot express. Write `?` for each argument and `??`
    /// for a literal question mark. Values only ever travel as arguments, never inside the
    /// text. An argument must have the Rust type PostgreSQL's type for it maps to.
    pub fn raw(sql: &str, args: Vec<Arg>) -> Cond {
        let (mut parts, mut args) = (Vec::new(), args.into_iter());
        let mut pending = String::new();
        let mut chars = sql.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '?' if chars.peek() == Some(&'?') => {
                    chars.next();
                    pending.push('?');
                }
                '?' => match args.next() {
                    Some(arg) => {
                        parts.push(Part::Text(Cow::Owned(std::mem::take(&mut pending))));
                        parts.push(Part::Arg(arg));
                    }
                    // No argument for it: PostgreSQL refuses the statement by position.
                    None => pending.push('?'),
                },
                other => pending.push(other),
            }
        }
        parts.push(Part::Text(Cow::Owned(pending)));
        Cond { parts }
    }

    fn join(self, op: &'static str, other: Cond) -> Cond {
        if self.parts.is_empty() {
            return other;
        }
        if other.parts.is_empty() {
            return self;
        }
        let mut parts = Vec::with_capacity(self.parts.len() + other.parts.len() + 3);
        parts.push(text("("));
        parts.extend(self.parts);
        parts.push(text(op));
        parts.extend(other.parts);
        parts.push(text(")"));
        Cond { parts }
    }

    pub fn and(self, other: Cond) -> Cond {
        self.join(" AND ", other)
    }

    pub fn or(self, other: Cond) -> Cond {
        self.join(" OR ", other)
    }

    /// Inverts the condition. Not of the default `Cond` is the default `Cond`.
    #[allow(clippy::should_implement_trait)]
    pub fn not(mut self) -> Cond {
        if !self.parts.is_empty() {
            self.parts.insert(0, text("NOT ("));
            self.parts.push(text(")"));
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Writes the condition into `sql`, numbering its arguments after those already in `args`.
    fn render(self, sql: &mut String, args: &mut Vec<Arg>) {
        use std::fmt::Write;
        for part in self.parts {
            match part {
                Part::Text(text) => sql.push_str(&text),
                Part::Arg(arg) => {
                    args.push(arg);
                    let _ = write!(sql, "${}", args.len());
                }
            }
        }
    }

    /// The condition as SQL, its arguments numbered from `$1`: for logs and tests.
    pub fn to_sql(&self) -> String {
        let (mut sql, mut n) = (String::new(), 0);
        for part in &self.parts {
            match part {
                Part::Text(text) => sql.push_str(text),
                Part::Arg(_) => {
                    n += 1;
                    sql.push_str(&format!("${n}"));
                }
            }
        }
        sql
    }
}

fn params(args: &[Arg]) -> impl ExactSizeIterator<Item = Param<'_>> + Clone {
    args.iter().map(|arg| &**arg as Param)
}

/// A column holding `T`. A nullable column still compares against `T`; see `is_null`.
pub struct Col<T> {
    name: &'static str,
    holds: PhantomData<fn() -> T>,
}

impl<T> Clone for Col<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Col<T> {}

impl<T> Col<T> {
    pub const fn new(name: &'static str) -> Col<T> {
        Col {
            name,
            holds: PhantomData,
        }
    }

    pub fn is_null(self) -> Cond {
        Cond {
            parts: vec![text(self.name), text(" IS NULL")],
        }
    }

    pub fn not_null(self) -> Cond {
        Cond {
            parts: vec![text(self.name), text(" IS NOT NULL")],
        }
    }

    pub fn asc(self) -> Order {
        Order {
            column: self.name,
            desc: false,
        }
    }

    pub fn desc(self) -> Order {
        Order {
            column: self.name,
            desc: true,
        }
    }

    /// Sets the column to NULL in an update.
    pub fn set_null(self) -> Assign {
        Assign {
            column: self.name,
            arg: None,
        }
    }
}

impl<T: ToSql + Sync + Send + 'static> Col<T> {
    fn compare(self, op: &'static str, value: T) -> Cond {
        Cond {
            parts: vec![text(self.name), text(op), Part::Arg(Box::new(value))],
        }
    }
    pub fn eq(self, value: impl Into<T>) -> Cond {
        self.compare(" = ", value.into())
    }
    pub fn ne(self, value: impl Into<T>) -> Cond {
        self.compare(" <> ", value.into())
    }
    pub fn lt(self, value: impl Into<T>) -> Cond {
        self.compare(" < ", value.into())
    }
    pub fn lte(self, value: impl Into<T>) -> Cond {
        self.compare(" <= ", value.into())
    }
    pub fn gt(self, value: impl Into<T>) -> Cond {
        self.compare(" > ", value.into())
    }
    pub fn gte(self, value: impl Into<T>) -> Cond {
        self.compare(" >= ", value.into())
    }

    /// Matches any of the values; with none it matches nothing. The values travel as one
    /// array, so the statement is the same, and stays prepared, however many there are.
    pub fn in_list<V: Into<T>>(self, values: impl IntoIterator<Item = V>) -> Cond {
        let values: Vec<T> = values.into_iter().map(Into::into).collect();
        Cond {
            parts: vec![
                text(self.name),
                text(" = ANY("),
                Part::Arg(Box::new(values)),
                text(")"),
            ],
        }
    }

    /// Sets the column in an update.
    pub fn set(self, value: impl Into<T>) -> Assign {
        Assign {
            column: self.name,
            arg: Some(Box::new(value.into())),
        }
    }
}

/// Text matching. The pattern characters `%` and `_` in the value match themselves.
impl Col<String> {
    fn like(self, op: &'static str, before: &str, value: &str, after: &str) -> Cond {
        let mut pattern = String::with_capacity(value.len() + 2);
        pattern.push_str(before);
        for c in value.chars() {
            if matches!(c, '\\' | '%' | '_') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        pattern.push_str(after);
        self.compare(op, pattern)
    }
    pub fn contains(self, value: &str) -> Cond {
        self.like(" LIKE ", "%", value, "%")
    }
    pub fn starts_with(self, value: &str) -> Cond {
        self.like(" LIKE ", "", value, "%")
    }
    pub fn ends_with(self, value: &str) -> Cond {
        self.like(" LIKE ", "%", value, "")
    }
    /// `contains`, whatever the case of the letters.
    pub fn contains_fold(self, value: &str) -> Cond {
        self.like(" ILIKE ", "%", value, "%")
    }
}

/// One ORDER BY term.
#[derive(Debug, Clone, Copy)]
pub struct Order {
    column: &'static str,
    desc: bool,
}

/// Sets one column in an update.
pub struct Assign {
    column: &'static str,
    arg: Option<Arg>,
}

/// Selects rows for `find_many` and `find_first`.
#[derive(Default)]
pub struct Query {
    filter: Cond,
    order: Vec<Order>,
    limit: Option<i64>,
    offset: Option<i64>,
}

impl Query {
    pub fn new() -> Query {
        Query::default()
    }
    /// Only rows that pass `cond`; called again, those that pass both.
    pub fn filter(mut self, cond: Cond) -> Query {
        self.filter = std::mem::take(&mut self.filter).and(cond);
        self
    }
    pub fn order_by(mut self, order: Order) -> Query {
        self.order.push(order);
        self
    }
    /// At most this many rows.
    pub fn limit(mut self, limit: u32) -> Query {
        self.limit = Some(limit.into());
        self
    }
    /// Passes over this many rows first.
    pub fn offset(mut self, offset: u32) -> Query {
        self.offset = Some(offset.into());
        self
    }
}

impl From<Cond> for Query {
    fn from(cond: Cond) -> Query {
        Query::new().filter(cond)
    }
}

// ---- keys ----

/// The primary key of a model: one value, or a tuple of up to four.
pub trait Key: Clone + Send + Sync + 'static {
    /// The key's parts, borrowed as arguments.
    fn params(&self) -> impl ExactSizeIterator<Item = Param<'_>> + Clone + Send;
    /// The key's parts, owned as arguments.
    fn into_args(self, args: &mut Vec<Arg>);
}

macro_rules! scalar_key {
    ($($ty:ty),*) => {$(
        impl $crate::runtime::Key for $ty {
            fn params(&self) -> impl ExactSizeIterator<Item = $crate::runtime::Param<'_>> + Clone + Send {
                [self as $crate::runtime::Param].into_iter()
            }
            fn into_args(self, args: &mut Vec<$crate::runtime::Arg>) {
                args.push(Box::new(self));
            }
        }
    )*};
}
#[allow(unused_imports)]
pub(crate) use scalar_key;
scalar_key!(
    bool,
    i64,
    String,
    uuid::Uuid,
    Decimal,
    chrono::DateTime<chrono::Utc>,
    chrono::NaiveDate,
    chrono::NaiveTime,
    Vec<u8>
);

/// Keys of relations, as tuples: they are sent as one array per column and matched by value.
pub trait Keys: Sized + Eq + Hash + Clone {
    fn columns(keys: Vec<Self>) -> Vec<Arg>;
}

macro_rules! tuple_keys {
    ($(($($part:ident $at:tt),+))*) => {$(
        impl<$($part: ToSql + Sync + Send + Clone + 'static),+> Key for ($($part,)+) {
            fn params(&self) -> impl ExactSizeIterator<Item = Param<'_>> + Clone + Send {
                [$(&self.$at as Param),+].into_iter()
            }
            fn into_args(self, args: &mut Vec<Arg>) {
                $(args.push(Box::new(self.$at));)+
            }
        }

        impl<$($part: ToSql + Sync + Send + Eq + Hash + Clone + 'static),+> Keys for ($($part,)+) {
            fn columns(keys: Vec<Self>) -> Vec<Arg> {
                let mut columns = ($(Vec::<$part>::with_capacity(keys.len()),)+);
                for key in keys {
                    $(columns.$at.push(key.$at);)+
                }
                vec![$(Box::new(columns.$at) as Arg),+]
            }
        }
    )*};
}
tuple_keys! { (A 0) (A 0, B 1) (A 0, B 1, C 2) (A 0, B 1, C 2, D 3) }

// ---- tables ----

/// A full-text index of a model: its name, the indexed tsvector expression, the text search
/// configuration as a literal, and the field weights in ts_rank's D, C, B, A order.
pub struct SearchIndex {
    pub name: &'static str,
    pub document: &'static str,
    pub config: &'static str,
    pub weights: &'static str,
}

/// What the generated code says of one model.
pub trait Model: Sized + Send + 'static {
    /// The input of `create`.
    type Create: Send;
    type Key: Key;
    /// The model's name in the schema.
    const NAME: &'static str;
    /// The table, quoted.
    const TABLE: &'static str;
    /// The columns, quoted and separated by commas, in the order `from_row` reads them.
    const COLUMNS: &'static str;
    /// The primary key's columns, quoted.
    const KEY: &'static [&'static str];
    /// `SELECT columns FROM table`.
    const SELECT: &'static str;
    /// `SELECT columns FROM table WHERE key = $1 …`.
    const FIND_ONE: &'static str;
    const SEARCH: &'static [SearchIndex] = &[];
    /// A mirror: another datasource publishes the table and replication fills it here, so
    /// this client only reads it.
    const MIRROR: bool = false;
    /// Whether its reads may go to a standby. A `@@storage(MemoryOnly)` table is unlogged: a
    /// standby does not have it.
    const ROUTED: bool = true;

    /// Reads a row whose columns start at `at`.
    fn from_row(row: &Row, at: usize) -> Result<Self>;
    /// The columns an input sets, and their values.
    fn insert(input: Self::Create, columns: &mut Vec<&'static str>, args: &mut Vec<Arg>);
    fn key(&self) -> Self::Key;
}

/// A full-text match and its ts_rank score.
#[derive(Debug, Clone)]
pub struct Hit<M> {
    pub record: M,
    pub score: f64,
}

/// A nearest-neighbor match and its distance.
#[derive(Debug, Clone)]
pub struct Near<M> {
    pub record: M,
    pub distance: f64,
}

/// One page of `find_page`: its rows, and the key to pass as `after` for the page behind
/// it, or `None` at the end.
#[derive(Debug, Clone)]
pub struct Page<M: Model> {
    pub rows: Vec<M>,
    pub next: Option<M::Key>,
}

/// Reads and writes one model's rows.
pub struct Table<'a, M> {
    core: &'a Core,
    model: PhantomData<fn() -> M>,
}

fn key_list<M: Model>() -> String {
    M::KEY.join(", ")
}

impl<'a, M: Model> Table<'a, M> {
    pub fn new(core: &'a Core) -> Self {
        Table {
            core,
            model: PhantomData,
        }
    }

    /// The refusal of a write to a mirror: a write here would not reach the datasource that
    /// publishes the table, and could stop replication into it.
    fn writable(&self) -> Result<()> {
        match M::MIRROR {
            true => invalid(format!(
                "{} is a mirror of another datasource: it is read here and written where it is published",
                M::NAME
            )),
            false => Ok(()),
        }
    }

    /// The row with this primary key, or `None`. The statement is fixed, so nothing is built
    /// or boxed for it.
    pub async fn find_one(&self, key: &M::Key) -> Result<Option<M>> {
        let mut rows = self
            .core
            .read_rows(M::ROUTED, M::FIND_ONE, key.params(), |row| {
                M::from_row(row, 0)
            })
            .await?;
        Ok(rows.pop())
    }

    /// The rows a query selects.
    pub async fn find_many(&self, query: impl Into<Query>) -> Result<Vec<M>> {
        let query = query.into();
        let (mut sql, mut args) = (String::with_capacity(M::SELECT.len() + 64), Vec::new());
        sql.push_str(M::SELECT);
        if !query.filter.is_empty() {
            sql.push_str(" WHERE ");
            query.filter.render(&mut sql, &mut args);
        }
        for (i, order) in query.order.iter().enumerate() {
            sql.push_str(if i == 0 { " ORDER BY " } else { ", " });
            sql.push_str(order.column);
            sql.push_str(if order.desc { " DESC" } else { " ASC" });
        }
        // Arguments, not text: the statement stays the same from page to page.
        for (word, value) in [(" LIMIT $", query.limit), (" OFFSET $", query.offset)] {
            if let Some(value) = value {
                args.push(Box::new(value));
                sql.push_str(word);
                sql.push_str(&args.len().to_string());
            }
        }
        self.core
            .read_rows(M::ROUTED, &sql, params(&args), |row| M::from_row(row, 0))
            .await
    }

    /// The first row a query selects, or `None` when there is none.
    pub async fn find_first(&self, query: impl Into<Query>) -> Result<Option<M>> {
        let mut query = query.into();
        query.limit = Some(1);
        Ok(self.find_many(query).await?.pop())
    }

    /// One page of the rows that pass `filter`, in primary key order: at most `take` rows
    /// after the key `after`, and the key to pass as `after` for the page behind it. A page
    /// reads its own rows only, however far in it is, and rows written or removed between
    /// two pages neither repeat nor hide a row that stayed.
    pub async fn find_page(
        &self,
        filter: Cond,
        after: Option<M::Key>,
        take: u32,
    ) -> Result<Page<M>> {
        if take == 0 {
            return invalid("find_page needs a take above zero");
        }
        let (mut sql, mut args) = (String::with_capacity(M::SELECT.len() + 96), Vec::new());
        sql.push_str(M::SELECT);
        let mut word = " WHERE ";
        if !filter.is_empty() {
            sql.push_str(word);
            filter.render(&mut sql, &mut args);
            word = " AND ";
        }
        let keys = key_list::<M>();
        if let Some(after) = after {
            let from = args.len();
            after.into_args(&mut args);
            let marks: Vec<String> = (from + 1..=args.len()).map(|n| format!("${n}")).collect();
            sql.push_str(&format!("{word}({keys}) > ({})", marks.join(", ")));
        }
        // One row more than asked for says whether a page follows.
        args.push(Box::new(i64::from(take) + 1));
        sql.push_str(&format!(" ORDER BY {keys} LIMIT ${}", args.len()));
        let mut rows = self
            .core
            .read_rows(M::ROUTED, &sql, params(&args), |row| M::from_row(row, 0))
            .await?;
        let more = rows.len() > take as usize;
        rows.truncate(take as usize);
        let next = rows.last().filter(|_| more).map(M::key);
        Ok(Page { rows, next })
    }

    /// How many rows match.
    pub async fn count(&self, filter: Cond) -> Result<i64> {
        let (mut sql, mut args) = (format!("SELECT count(*) FROM {}", M::TABLE), Vec::new());
        if !filter.is_empty() {
            sql.push_str(" WHERE ");
            filter.render(&mut sql, &mut args);
        }
        let mut rows = self
            .core
            .read_rows(M::ROUTED, &sql, params(&args), |row| {
                Ok(row.try_get::<_, i64>(0)?)
            })
            .await?;
        rows.pop()
            .ok_or_else(|| Error::Decode("count returned no row".into()))
    }

    fn insert_sql(columns: &[&'static str]) -> String {
        let mut sql = format!("INSERT INTO {}", M::TABLE);
        if columns.is_empty() {
            sql.push_str(" DEFAULT VALUES");
        } else {
            let marks: Vec<String> = (1..=columns.len()).map(|n| format!("${n}")).collect();
            sql.push_str(&format!(
                " ({}) VALUES ({})",
                columns.join(", "),
                marks.join(", ")
            ));
        }
        sql.push_str(" RETURNING ");
        sql.push_str(M::COLUMNS);
        sql
    }

    /// Inserts one row and returns it as stored, with the database's defaults filled in.
    pub async fn create(&self, input: M::Create) -> Result<M> {
        self.writable()?;
        let (mut columns, mut args) = (Vec::new(), Vec::new());
        M::insert(input, &mut columns, &mut args);
        let exec = self.core.primary();
        let mut rows = exec
            .rows(&Self::insert_sql(&columns), params(&args), |row| {
                M::from_row(row, 0)
            })
            .await?;
        rows.pop()
            .ok_or_else(|| Error::Decode("the insert returned no row".into()))
    }

    /// Inserts every row in one transaction, or none of them, and returns them as stored, in
    /// the order given. The inserts are sent together on one connection without waiting for
    /// each other's reply (pipelined), so the batch costs about one round trip.
    pub async fn create_many(&self, inputs: Vec<M::Create>) -> Result<Vec<M>> {
        self.writable()?;
        self.core
            .tx(|tx| async move {
                let table = Table::<M>::new(&tx);
                try_join_all(inputs.into_iter().map(|input| table.create(input))).await
            })
            .await
    }

    /// Changes the matching rows and returns them as stored.
    pub async fn update(
        &self,
        filter: Cond,
        set: impl IntoIterator<Item = Assign>,
    ) -> Result<Vec<M>> {
        self.writable()?;
        if filter.is_empty() {
            return invalid("a condition is required; use Cond::all() to mean every row");
        }
        let (mut sql, mut args) = (format!("UPDATE {} SET ", M::TABLE), Vec::new());
        for (i, assign) in set.into_iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(assign.column);
            match assign.arg {
                Some(arg) => {
                    args.push(arg);
                    sql.push_str(&format!(" = ${}", args.len()));
                }
                None => sql.push_str(" = NULL"),
            }
        }
        if sql.ends_with("SET ") {
            return invalid("nothing to set");
        }
        sql.push_str(" WHERE ");
        filter.render(&mut sql, &mut args);
        sql.push_str(" RETURNING ");
        sql.push_str(M::COLUMNS);
        let exec = self.core.primary();
        exec.rows(&sql, params(&args), |row| M::from_row(row, 0))
            .await
    }

    /// Removes the matching rows and returns how many there were.
    pub async fn delete(&self, filter: Cond) -> Result<u64> {
        self.writable()?;
        if filter.is_empty() {
            return invalid("a condition is required; use Cond::all() to mean every row");
        }
        let (mut sql, mut args) = (format!("DELETE FROM {} WHERE ", M::TABLE), Vec::new());
        filter.render(&mut sql, &mut args);
        self.core.primary().execute(&sql, params(&args)).await
    }

    /// Full-text matches in one of the model's `@@search` indexes, best first. The text is
    /// PostgreSQL's web search syntax: words, "phrases", or, -word.
    pub async fn search(&self, index: &str, query: &str, limit: u32) -> Result<Vec<Hit<M>>> {
        let Some(found) = M::SEARCH
            .iter()
            .find(|i| i.name == index)
            .filter(|_| limit > 0)
        else {
            return invalid(format!(
                "search needs one of the model's index names and a limit above zero, got {index:?} and {limit}"
            ));
        };
        let sql = format!(
            "SELECT ts_rank('{}', ({}), _udb_q)::float8, {} FROM {}, websearch_to_tsquery({}, $1) _udb_q WHERE ({}) @@ _udb_q ORDER BY 1 DESC, {} LIMIT $2",
            found.weights,
            found.document,
            M::COLUMNS,
            M::TABLE,
            found.config,
            found.document,
            key_list::<M>()
        );
        let limit = i64::from(limit);
        let exec = self.core.primary();
        exec.rows(&sql, [&query as Param, &limit], |row| {
            Ok(Hit {
                score: row.try_get(0)?,
                record: M::from_row(row, 1)?,
            })
        })
        .await
    }

    /// The rows whose vector is nearest to `vector`, nearest first. Rows without a vector are
    /// never returned. Pass `Cond::default()` for no further condition.
    pub async fn nearest(
        &self,
        column: Col<Vector>,
        vector: Vector,
        metric: Metric,
        limit: u32,
        filter: Cond,
    ) -> Result<Vec<Near<M>>> {
        if limit == 0 {
            return invalid("nearest needs a limit above zero");
        }
        let operator = match metric {
            Metric::Cosine => "<=>",
            Metric::L2 => "<->",
            Metric::InnerProduct => "<#>",
        };
        let mut args: Vec<Arg> = vec![Box::new(vector)];
        let mut sql = format!(
            "SELECT ({} {operator} $1::vector)::float8, {} FROM {} WHERE {} IS NOT NULL",
            column.name,
            M::COLUMNS,
            M::TABLE,
            column.name
        );
        if !filter.is_empty() {
            sql.push_str(" AND ");
            filter.render(&mut sql, &mut args);
        }
        args.push(Box::new(i64::from(limit)));
        sql.push_str(&format!(" ORDER BY 1 LIMIT ${}", args.len()));
        let exec = self.core.primary();
        exec.rows(&sql, params(&args), |row| {
            Ok(Near {
                distance: row.try_get(0)?,
                record: M::from_row(row, 1)?,
            })
        })
        .await
    }
}

// ---- relations ----

/// Matches rows whose `local` columns equal the `remote` columns of a row in `table` that
/// satisfies `cond`; the default `Cond` asks only that such a row exists. Rows with a NULL
/// remote column are left out, so `not()` of it means "no related row matches".
pub fn related(
    local: &'static str,
    table: &'static str,
    remote: &'static [&'static str],
    cond: Cond,
) -> Cond {
    let mut parts = vec![
        text("("),
        text(local),
        text(") IN (SELECT "),
        Part::Text(Cow::Owned(remote.join(", "))),
        text(" FROM "),
        text(table),
        text(" WHERE "),
        Part::Text(Cow::Owned(remote.join(" IS NOT NULL AND "))),
        text(" IS NOT NULL"),
    ];
    if !cond.parts.is_empty() {
        parts.push(text(" AND "));
        parts.extend(cond.parts);
    }
    parts.push(text(")"));
    Cond { parts }
}

/// Fills one relation on every record with a single query: the target rows whose key
/// columns equal a record's local key, in primary key order. `sql` selects them by one array
/// per key column. `local` gives `None` when the record's key holds a NULL, which relates it
/// to nothing.
pub async fn load<R, T, K>(
    core: &Core,
    records: &mut [R],
    sql: &'static str,
    local: impl Fn(&R) -> Option<K>,
    remote: impl Fn(&T) -> Option<K>,
    set: impl Fn(&mut R, Vec<T>),
) -> Result<()>
where
    T: Model + Clone,
    K: Keys,
{
    let mut keys: Vec<K> = records.iter().filter_map(&local).collect();
    if keys.is_empty() {
        records
            .iter_mut()
            .for_each(|record| set(record, Vec::new()));
        return Ok(());
    }
    let unique: std::collections::HashSet<K> = keys.drain(..).collect();
    let args = K::columns(unique.into_iter().collect());
    let rows: Vec<T> = core
        .read_rows(T::ROUTED, sql, params(&args), |row| T::from_row(row, 0))
        .await?;
    let mut found: HashMap<K, Vec<T>> = HashMap::new();
    for row in rows {
        if let Some(key) = remote(&row) {
            found.entry(key).or_default().push(row);
        }
    }
    for record in records {
        let related = local(record).and_then(|key| found.get(&key).cloned());
        set(record, related.unwrap_or_default());
    }
    Ok(())
}
