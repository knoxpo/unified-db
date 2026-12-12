//! What a datasource's server reports about itself, for `udb stats` and the Studio.
//!
//! Only reads. These are the server's own counters: the host's CPU, memory and disk are
//! not visible over a database connection and are not reported.
use crate::{Result, advise::TableStats, introspect, printable, redis::Redis};
use postgres::Client;
use serde::Serialize;
use std::{collections::BTreeMap, fmt::Write};

fn sql<T>(result: std::result::Result<T, postgres::Error>) -> Result<T> {
    result.map_err(|e| match e.as_db_error() {
        Some(db) => format!("PostgreSQL: {}", db.message()),
        None => format!("PostgreSQL: {e}"),
    })
}

/// One reading of a datasource. Counters are totals since the server's statistics were
/// last reset; a rate is the difference between two readings.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub enum Sample {
    Postgresql(Box<PgSample>),
    Redis(RedisSample),
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PgSample {
    pub version: String,
    pub uptime_seconds: i64,
    pub database: String,
    pub database_bytes: i64,
    pub connections: Connections,
    /// Seconds the longest statement now running has run, other than this reading's own.
    pub longest_query_seconds: Option<f64>,
    pub commits: i64,
    pub rollbacks: i64,
    pub blocks_read: i64,
    pub blocks_hit: i64,
    /// Share of block reads served from PostgreSQL's buffer cache; `None` before any read.
    pub cache_hit_ratio: Option<f64>,
    pub rows_returned: i64,
    pub rows_fetched: i64,
    pub rows_inserted: i64,
    pub rows_updated: i64,
    pub rows_deleted: i64,
    pub deadlocks: i64,
    pub temp_bytes: i64,
    /// Standbys streaming from this server. Empty on a standby and for a role that may not
    /// read `pg_stat_replication`.
    pub replicas: Vec<Replica>,
    /// The server's replication and how it differs from the schema's `cluster` block.
    /// Absent when nothing was declared and the server replicates nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster: Option<crate::cluster::Status>,
    pub tables: Vec<TableSample>,
    /// The statements that took the most total time, when the `pg_stat_statements`
    /// extension is installed in this database; `None` when it is not.
    pub statements: Option<Vec<Statement>>,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct Connections {
    pub active: i64,
    pub idle: i64,
    pub idle_in_transaction: i64,
    pub total: i64,
    pub max: i64,
}
#[derive(Debug, Clone, Serialize)]
pub struct Replica {
    pub name: String,
    pub state: String,
    /// Bytes of write-ahead log the standby has yet to replay.
    pub lag_bytes: Option<i64>,
}
#[derive(Debug, Clone, Serialize)]
pub struct TableSample {
    pub schema: String,
    pub name: String,
    #[serde(flatten)]
    pub stats: TableStats,
}
#[derive(Debug, Clone, Serialize)]
pub struct Statement {
    pub query: String,
    pub calls: i64,
    pub total_ms: f64,
    pub mean_ms: f64,
    pub rows: i64,
}

/// Reads one sample from the database the client is connected to.
pub fn postgres(client: &mut Client, declared: Option<&serde_json::Value>) -> Result<PgSample> {
    let row = sql(client.query_one(
        "SELECT current_setting('server_version'), \
           extract(epoch FROM now() - pg_postmaster_start_time())::int8, \
           current_database()::text, pg_database_size(current_database())::int8, \
           current_setting('max_connections')::int8, \
           a.active, a.idle, a.idle_in_transaction, a.total, a.longest, \
           d.xact_commit, d.xact_rollback, d.blks_read, d.blks_hit, d.tup_returned, \
           d.tup_fetched, d.tup_inserted, d.tup_updated, d.tup_deleted, d.deadlocks, d.temp_bytes \
         FROM pg_stat_database d, \
           (SELECT count(*) FILTER (WHERE state = 'active') AS active, \
                   count(*) FILTER (WHERE state = 'idle') AS idle, \
                   count(*) FILTER (WHERE state LIKE 'idle in transaction%') AS idle_in_transaction, \
                   count(*) AS total, \
                   (max(extract(epoch FROM now() - query_start)) \
                      FILTER (WHERE state = 'active' AND pid <> pg_backend_pid()))::float8 AS longest \
              FROM pg_stat_activity \
             WHERE datname = current_database() AND backend_type = 'client backend') a \
         WHERE d.datname = current_database()",
        &[],
    ))?;
    let (blocks_read, blocks_hit): (i64, i64) = (row.get(12), row.get(13));
    let mut sample = PgSample {
        version: row.get(0),
        uptime_seconds: row.get(1),
        database: row.get(2),
        database_bytes: row.get(3),
        connections: Connections {
            max: row.get(4),
            active: row.get(5),
            idle: row.get(6),
            idle_in_transaction: row.get(7),
            total: row.get(8),
        },
        longest_query_seconds: row.get(9),
        commits: row.get(10),
        rollbacks: row.get(11),
        blocks_read,
        blocks_hit,
        cache_hit_ratio: ratio(blocks_hit, blocks_read),
        rows_returned: row.get(14),
        rows_fetched: row.get(15),
        rows_inserted: row.get(16),
        rows_updated: row.get(17),
        rows_deleted: row.get(18),
        deadlocks: row.get(19),
        temp_bytes: row.get(20),
        ..PgSample::default()
    };
    // The position columns are NULL for a role that may not read them; a standby has no
    // current write position to measure from.
    for row in sql(client.query(
        "SELECT coalesce(application_name, '')::text, coalesce(state, '')::text, \
           CASE WHEN pg_is_in_recovery() THEN NULL \
                ELSE pg_wal_lsn_diff(pg_current_wal_lsn(), replay_lsn)::int8 END \
         FROM pg_stat_replication ORDER BY 1",
        &[],
    ))? {
        sample.replicas.push(Replica {
            name: row.get(0),
            state: row.get(1),
            lag_bytes: row.get(2),
        });
    }
    let cluster = crate::cluster::read(client, declared)?;
    if declared.is_some() || crate::cluster::any(&cluster) {
        sample.cluster = Some(cluster);
    }
    let live = introspect::state(client)?;
    sample.tables = crate::advise::stats(client, &live)?
        .tables
        .into_iter()
        .map(|((schema, name), stats)| TableSample {
            schema,
            name,
            stats,
        })
        .collect();
    sample.statements = statements(client)?;
    Ok(sample)
}

fn ratio(hits: i64, misses: i64) -> Option<f64> {
    (hits + misses > 0).then(|| hits as f64 / (hits + misses) as f64)
}

/// The view lives in whatever schema the extension was created in, so it is addressed there.
fn statements(client: &mut Client) -> Result<Option<Vec<Statement>>> {
    let Some(row) = sql(client.query_opt(
        "SELECT n.nspname::text FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace \
         WHERE e.extname = 'pg_stat_statements'",
        &[],
    ))?
    else {
        return Ok(None);
    };
    let schema: String = row.get(0);
    // A role without pg_read_all_stats sees other roles' statements as "<insufficient privilege>".
    let rows = sql(client.query(
        &format!(
            "SELECT left(query, 400), calls, total_exec_time, mean_exec_time, rows \
             FROM {}.pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             ORDER BY total_exec_time DESC LIMIT 10",
            crate::ident(&schema)
        ),
        &[],
    ))?;
    Ok(Some(
        rows.iter()
            .map(|row| Statement {
                query: row.get(0),
                calls: row.get(1),
                total_ms: row.get(2),
                mean_ms: row.get(3),
                rows: row.get(4),
            })
            .collect(),
    ))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RedisSample {
    pub version: String,
    pub uptime_seconds: u64,
    /// `master` or `slave`, as the server names its role.
    pub role: String,
    pub connected_clients: u64,
    pub blocked_clients: u64,
    pub used_memory_bytes: u64,
    pub peak_memory_bytes: u64,
    /// The `maxmemory` limit; `None` when the server has none.
    pub max_memory_bytes: Option<u64>,
    pub ops_per_second: u64,
    pub total_commands: u64,
    pub keyspace_hits: u64,
    pub keyspace_misses: u64,
    /// Share of key lookups that found a key; `None` before any lookup.
    pub hit_ratio: Option<f64>,
    pub expired_keys: u64,
    pub evicted_keys: u64,
    /// Processor seconds the server has used, system and user together.
    pub cpu_seconds: f64,
    /// Keys per database number, for databases that hold any.
    pub keys: BTreeMap<String, u64>,
}

/// Reads one sample with `INFO`.
pub fn redis(connection: &mut Redis) -> Result<RedisSample> {
    let reply = connection.command(&["INFO"])?;
    parse_info(reply.text().ok_or("Redis: INFO did not answer with text")?)
}

/// `INFO` is `name:value` lines under `# Section` headings. A field this server does not
/// report reads as zero; a reply without a version is not an `INFO` reply.
pub fn parse_info(info: &str) -> Result<RedisSample> {
    let fields: BTreeMap<&str, &str> = info
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.trim_end().split_once(':'))
        .collect();
    let number = |name: &str| {
        fields
            .get(name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0u64)
    };
    let decimal = |name: &str| {
        fields
            .get(name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0f64)
    };
    let version = fields
        .get("redis_version")
        .ok_or("Redis: INFO reported no redis_version")?;
    let (hits, misses) = (number("keyspace_hits"), number("keyspace_misses"));
    Ok(RedisSample {
        version: version.to_string(),
        uptime_seconds: number("uptime_in_seconds"),
        role: fields.get("role").copied().unwrap_or_default().to_string(),
        connected_clients: number("connected_clients"),
        blocked_clients: number("blocked_clients"),
        used_memory_bytes: number("used_memory"),
        peak_memory_bytes: number("used_memory_peak"),
        max_memory_bytes: Some(number("maxmemory")).filter(|&limit| limit > 0),
        ops_per_second: number("instantaneous_ops_per_sec"),
        total_commands: number("total_commands_processed"),
        keyspace_hits: hits,
        keyspace_misses: misses,
        hit_ratio: ratio(hits as i64, misses as i64),
        expired_keys: number("expired_keys"),
        evicted_keys: number("evicted_keys"),
        cpu_seconds: decimal("used_cpu_sys") + decimal("used_cpu_user"),
        // `db0:keys=3,expires=1,avg_ttl=0`
        keys: fields
            .iter()
            .filter(|(name, _)| {
                name.strip_prefix("db")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .filter_map(|(name, value)| {
                let keys = value
                    .split(',')
                    .find_map(|part| part.strip_prefix("keys="))?;
                Some((name.to_string(), keys.parse().ok()?))
            })
            .collect(),
    })
}

/// Bytes as a short figure: `1.5 GiB`.
pub fn bytes(n: i64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut value, mut unit) = (n as f64, 0);
    while value.abs() >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{n} B"),
        _ => format!("{value:.1} {}", units[unit]),
    }
}

fn percent(ratio: Option<f64>) -> String {
    ratio.map_or("-".into(), |r| format!("{:.1}%", r * 100.0))
}

fn duration(seconds: u64) -> String {
    let (days, hours, minutes) = (
        seconds / 86_400,
        seconds % 86_400 / 3600,
        seconds % 3600 / 60,
    );
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}

/// A sample as the lines `udb stats` prints.
pub fn text(sample: &Sample) -> String {
    let mut out = String::new();
    // Every value may come from the server, so none reaches the terminal with control
    // characters in it: an escape sequence in a statement or a name is shown, not run.
    let mut line = |name: &str, value: String| {
        let _ = writeln!(out, "  {name:<17} {}", printable(&value));
    };
    match sample {
        Sample::Postgresql(s) => {
            line("server", format!("PostgreSQL {}", s.version));
            line("uptime", duration(s.uptime_seconds.max(0) as u64));
            line(
                "database",
                format!("{} ({})", s.database, bytes(s.database_bytes)),
            );
            let c = &s.connections;
            line(
                "connections",
                format!(
                    "{} of {} ({} active, {} idle, {} idle in transaction)",
                    c.total, c.max, c.active, c.idle, c.idle_in_transaction
                ),
            );
            if let Some(seconds) = s.longest_query_seconds {
                line("longest query", format!("{seconds:.1}s"));
            }
            line(
                "transactions",
                format!("{} committed, {} rolled back", s.commits, s.rollbacks),
            );
            line("cache hit ratio", percent(s.cache_hit_ratio));
            line(
                "rows",
                format!(
                    "{} inserted, {} updated, {} deleted, {} fetched",
                    s.rows_inserted, s.rows_updated, s.rows_deleted, s.rows_fetched
                ),
            );
            line("deadlocks", s.deadlocks.to_string());
            line("temp files", bytes(s.temp_bytes));
            for r in &s.replicas {
                let lag = r.lag_bytes.map_or("unknown".into(), bytes);
                line("replica", format!("{} {} (lag {lag})", r.name, r.state));
            }
            for (label, text) in s.cluster.iter().flat_map(crate::cluster::lines) {
                line(&label, text);
            }
            let mut tables: Vec<&TableSample> = s.tables.iter().collect();
            tables.sort_by_key(|t| std::cmp::Reverse(t.stats.bytes));
            for t in tables.iter().take(10) {
                let rows = t.stats.rows.map_or("?".into(), |r| format!("{r:.0}"));
                line(
                    "table",
                    format!(
                        "{}.{}: {} rows, {}",
                        t.schema,
                        t.name,
                        rows,
                        bytes(t.stats.bytes)
                    ),
                );
            }
            if tables.len() > 10 {
                line(
                    "",
                    format!(
                        "… and {} smaller tables (--json lists all)",
                        tables.len() - 10
                    ),
                );
            }
            for q in s.statements.iter().flatten().take(5) {
                let query: String = q.query.split_whitespace().collect::<Vec<_>>().join(" ");
                let short: String = query.chars().take(70).collect();
                line(
                    "statement",
                    format!("{:.0} ms over {} calls: {short}", q.total_ms, q.calls),
                );
            }
        }
        Sample::Redis(s) => {
            line("server", format!("Redis {} ({})", s.version, s.role));
            line("uptime", duration(s.uptime_seconds));
            line(
                "memory",
                format!(
                    "{} used, {} peak, {}",
                    bytes(s.used_memory_bytes as i64),
                    bytes(s.peak_memory_bytes as i64),
                    s.max_memory_bytes
                        .map_or("no limit".into(), |m| format!("limit {}", bytes(m as i64)))
                ),
            );
            line(
                "clients",
                format!(
                    "{} connected, {} blocked",
                    s.connected_clients, s.blocked_clients
                ),
            );
            line(
                "commands",
                format!(
                    "{} per second, {} in all",
                    s.ops_per_second, s.total_commands
                ),
            );
            line("key hit ratio", percent(s.hit_ratio));
            line(
                "keys",
                match s.keys.is_empty() {
                    true => "none".into(),
                    false => s
                        .keys
                        .iter()
                        .map(|(db, keys)| format!("{db}: {keys}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                },
            );
            line(
                "expired, evicted",
                format!("{}, {}", s.expired_keys, s.evicted_keys),
            );
            line("cpu", format!("{:.1}s", s.cpu_seconds));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply recorded from Redis 8, cut to the sections read and a few others.
    const INFO: &str = "# Server\r\nredis_version:8.0.2\r\nredis_mode:standalone\r\nuptime_in_seconds:93784\r\n\r\n\
        # Clients\r\nconnected_clients:3\r\nblocked_clients:1\r\n\r\n\
        # Memory\r\nused_memory:1048576\r\nused_memory_human:1.00M\r\nused_memory_peak:2097152\r\nmaxmemory:0\r\n\r\n\
        # Stats\r\ntotal_commands_processed:1200\r\ninstantaneous_ops_per_sec:7\r\nexpired_keys:4\r\nevicted_keys:0\r\n\
        keyspace_hits:30\r\nkeyspace_misses:10\r\n\r\n\
        # Replication\r\nrole:master\r\n\r\n\
        # CPU\r\nused_cpu_sys:1.5\r\nused_cpu_user:2.25\r\n\r\n\
        # Keyspace\r\ndb0:keys=12,expires=3,avg_ttl=1800000,subexpiry=0\r\ndb3:keys=1,expires=0,avg_ttl=0\r\n";

    #[test]
    fn info_is_read_into_a_sample_and_a_reply_without_a_version_is_refused() {
        let sample = parse_info(INFO).unwrap();
        assert_eq!(
            sample,
            RedisSample {
                version: "8.0.2".into(),
                uptime_seconds: 93_784,
                role: "master".into(),
                connected_clients: 3,
                blocked_clients: 1,
                used_memory_bytes: 1_048_576,
                peak_memory_bytes: 2_097_152,
                max_memory_bytes: None,
                ops_per_second: 7,
                total_commands: 1200,
                keyspace_hits: 30,
                keyspace_misses: 10,
                hit_ratio: Some(0.75),
                expired_keys: 4,
                evicted_keys: 0,
                cpu_seconds: 3.75,
                keys: [("db0".to_string(), 12), ("db3".to_string(), 1)].into(),
            }
        );
        let limited = parse_info(&INFO.replace("maxmemory:0", "maxmemory:4096")).unwrap();
        assert_eq!(limited.max_memory_bytes, Some(4096));
        // No lookups yet: there is no ratio, rather than a division by zero.
        let fresh = INFO.replace("keyspace_hits:30", "keyspace_hits:0");
        let fresh = fresh.replace("keyspace_misses:10", "keyspace_misses:0");
        assert_eq!(parse_info(&fresh).unwrap().hit_ratio, None);
        assert!(parse_info("# Server\r\nuptime_in_seconds:1\r\n").is_err());

        let printed = text(&Sample::Redis(sample));
        for part in [
            "Redis 8.0.2 (master)",
            "1d 2h",
            "1.0 MiB used, 2.0 MiB peak, no limit",
            "75.0%",
            "db0: 12, db3: 1",
        ] {
            assert!(printed.contains(part), "{part}\n{printed}");
        }
        let json = serde_json::to_value(Sample::Redis(parse_info(INFO).unwrap())).unwrap();
        assert_eq!(json["provider"], "redis");
        assert_eq!(json["keys"]["db0"], 12);
    }

    /// A server chooses its version, names and statement text; none may drive the terminal.
    #[test]
    fn server_text_cannot_send_control_characters_to_the_terminal() {
        let hostile = "x\u{1b}[2J\u{1b}]0;title\u{7}\r\nfake line\u{9b}31m";
        let sample = PgSample {
            version: hostile.into(),
            database: hostile.into(),
            replicas: vec![Replica {
                name: hostile.into(),
                state: hostile.into(),
                lag_bytes: None,
            }],
            tables: vec![TableSample {
                schema: hostile.into(),
                name: hostile.into(),
                stats: TableStats::default(),
            }],
            statements: Some(vec![Statement {
                query: hostile.into(),
                calls: 1,
                total_ms: 1.0,
                mean_ms: 1.0,
                rows: 1,
            }]),
            ..PgSample::default()
        };
        let redis = RedisSample {
            version: hostile.into(),
            role: hostile.into(),
            keys: [(hostile.to_string(), 1)].into(),
            ..RedisSample::default()
        };
        for sample in [Sample::Postgresql(Box::new(sample)), Sample::Redis(redis)] {
            let printed = text(&sample);
            assert!(printed.contains("\\u{1b}[2J"), "{printed:?}");
            assert!(
                printed.chars().all(|c| c == '\n' || !c.is_control()),
                "{printed:?}"
            );
            // One line per reading: a carriage return or newline in a value adds none.
            assert!(printed.lines().all(|l| l.starts_with("  ")), "{printed:?}");
        }
    }

    #[test]
    fn figures_are_printed_in_readable_units() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(duration(59), "0m");
        assert_eq!(duration(3 * 3600 + 120), "3h 2m");
        assert_eq!(percent(None), "-");
    }
}
