//! A PostgreSQL server's replication: one reading of it, the comparison of that reading with
//! a schema's `cluster` block, and the statements that make the server match the block where
//! the connected role may.
//!
//! The reading is one read-only statement that returns one JSON document. The declared
//! values enter it as a quoted literal and are joined to the server's views, so the server
//! computes the drift. `udb stats`, the Studio and the generated clients send this statement
//! and read this document; there is no second comparison to disagree with it.
//!
//! No address is read or returned: not `client_addr`, not `conninfo`. Names and states are
//! the server's text and are bounded by the statement.
use crate::{Result, ident, literal, qualified};
use postgres::GenericClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use udb_schema::{Schema, cluster::Cluster};

/// What a server reports of its replication, and how that differs from what was declared.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// `primary` or `standby`.
    pub role: String,
    /// The write position of a primary, the replay position of a standby.
    pub position: Option<String>,
    /// Whether the role may read other sessions' statistics. Without that the standbys it
    /// lists are only what it may see, and none is reported as missing.
    pub visible: bool,
    pub synchronous_commit: String,
    pub synchronous_standby_names: String,
    pub standbys: Vec<Standby>,
    pub slots: Vec<Slot>,
    /// The declared parameters, with what the server holds for each.
    pub settings: Vec<Setting>,
    pub publications: Vec<Publication>,
    /// The subscriptions of this database: what it receives by logical replication.
    #[serde(default)]
    pub subscriptions: Vec<Subscription>,
    /// On a standby: the state of its receiver and the slot it streams through.
    pub receiver: Option<Receiver>,
    /// On a standby: seconds since the last commit it replayed.
    pub replay_age_seconds: Option<f64>,
    /// Every difference between the declaration and the server.
    pub drift: Vec<Drift>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Standby {
    pub name: String,
    pub state: String,
    pub sync: String,
    pub lag_bytes: Option<i64>,
    pub write_lag_seconds: Option<f64>,
    pub flush_lag_seconds: Option<f64>,
    pub replay_lag_seconds: Option<f64>,
    /// From the declaration: its slot, its bound, whether clients may read from it.
    pub slot: Option<String>,
    pub within_lag: Option<bool>,
    pub routed: bool,
    pub declared: bool,
    pub connected: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub name: String,
    /// `physical` or `logical`.
    pub kind: String,
    pub active: bool,
    pub wal_status: Option<String>,
    /// Bytes of write-ahead log the server keeps for it.
    pub retained_bytes: Option<i64>,
    pub declared: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    /// `system` or `database`.
    pub scope: String,
    pub name: String,
    /// What the schema sets.
    pub set: String,
    /// What the server holds: the running value of a `system` parameter, the value stored
    /// for the database of a `database` one. None when it holds none.
    pub held: Option<String>,
    pub same: bool,
    /// Whether the server has such a parameter at all.
    pub known: bool,
    pub pending_restart: bool,
    /// When a change takes effect: `postmaster` (restart), `sighup` (reload), `user`, ….
    pub context: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Publication {
    pub name: String,
    pub tables: Vec<String>,
    pub declared: bool,
    /// Made by udb: only those are ever changed or dropped.
    pub managed: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub name: String,
    /// The publications it subscribes to, as the server has them.
    pub publications: Vec<String>,
    pub enabled: bool,
    /// Whether its apply worker is running: a conflict on the subscriber stops it.
    pub running: bool,
    pub declared: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Receiver {
    pub status: Option<String>,
    pub slot: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Drift {
    /// `standby eu`, `slot old_etl`, `setting wal_level`, `publication feed`.
    pub what: String,
    pub problem: String,
    /// `standby`, `slot`, `setting`, `parameter`, `publication`, `subscription`,
    /// `subscription-missing`, `worker`, `extra`, `restart` or `hidden`: what kind of difference it is, which decides whether a push refuses it.
    pub kind: String,
}

/// The comment that marks a publication as made by udb.
pub const MANAGED: &str = "udb: managed publication";

/// The block as the status statement takes it: what should exist, with each publication's
/// tables as the server names them. No variable name and no address is in it.
pub fn declared(schema: &Schema, cluster: &Cluster) -> Result<Value> {
    let mut publications = Vec::new();
    for publication in &cluster.publications {
        let mut tables = Vec::new();
        for name in &publication.tables {
            let model = (schema.model(name)).ok_or_else(|| format!("unknown model {name}"))?;
            tables.push(format!("{}.{}", model.namespace, model.table));
        }
        tables.sort();
        publications.push(json!({"name": publication.name, "tables": tables}));
    }
    let standbys: Vec<Value> = (cluster.standbys.iter())
        .map(|s| {
            let sync = (cluster.synchronous.as_ref()).is_some_and(|c| c.names.contains(&s.name));
            json!({"name": s.name, "slot": s.slot, "lag_ms": s.lag_ms, "routed": s.routed, "synchronous": sync})
        })
        .collect();
    let subscriptions: Vec<Value> = (cluster.subscriptions.iter())
        .map(|s| json!({"name": s.name, "publication": s.publication}))
        .collect();
    Ok(json!({
        "subscriptions": subscriptions,
        "system": cluster.system,
        "database": cluster.database,
        "synchronous": cluster.synchronous.as_ref().map(|s| s.text()),
        "standbys": standbys,
        "publications": publications,
    }))
}

/// A parameter value in a form two spellings of one value share: `1GB` and `1024MB`, `on`
/// and `true`, `5min` and `300s`. `unit` is the parameter's own unit, for a bare number.
fn normal(value: &str) -> String {
    let size = "'^[0-9]+ ?(B|kB|MB|GB|TB)$'";
    let time = "'^[0-9]+ ?(us|ms|s|min|h|d)$'";
    format!(
        "CASE WHEN {value} IS NULL THEN NULL \
         WHEN p.vartype = 'bool' AND lower({value}) ~ '^(on|off|true|false|yes|no|1|0)$' THEN (lower({value})::bool)::text \
         WHEN {value} ~ {size} THEN pg_size_bytes({value})::text || 'B' \
         WHEN {value} ~ {time} THEN ((regexp_replace({value}, '[^0-9]', '', 'g'))::numeric * \
           CASE regexp_replace({value}, '[0-9 ]', '', 'g') WHEN 'us' THEN 0.001 WHEN 'ms' THEN 1 WHEN 's' THEN 1000 \
             WHEN 'min' THEN 60000 WHEN 'h' THEN 3600000 ELSE 86400000 END)::float8::text || 'ms' \
         WHEN {value} ~ '^-?[0-9]+$' AND p.unit IN ('B', 'kB', '8kB', 'MB') THEN ({value}::numeric * \
           CASE p.unit WHEN 'B' THEN 1 WHEN 'kB' THEN 1024 WHEN '8kB' THEN 8192 ELSE 1048576 END)::text || 'B' \
         WHEN {value} ~ '^-?[0-9]+$' AND p.unit IN ('ms', 's', 'min') THEN ({value}::numeric * \
           CASE p.unit WHEN 'ms' THEN 1 WHEN 's' THEN 1000 ELSE 60000 END)::float8::text || 'ms' \
         ELSE lower(btrim({value})) END"
    )
}

/// The one statement: a JSON document of the server's replication and, with `declared`,
/// of how it differs from the declaration. It only reads.
pub fn status_sql(declared: Option<&Value>) -> String {
    let declared = literal(&declared.cloned().unwrap_or_else(|| json!({})).to_string());
    let (set, held) = (normal("w.set"), normal("w.held"));
    format!(
        r#"WITH d AS (SELECT {declared}::jsonb AS c),
me AS (SELECT pg_is_in_recovery() AS standby,
  (pg_has_role(current_user, 'pg_read_all_stats', 'MEMBER') OR (SELECT rolsuper FROM pg_roles WHERE rolname = current_user)) AS visible),
r AS (SELECT left(coalesce(application_name, ''), 63) AS name, left(coalesce(state, ''), 32) AS state,
    left(coalesce(sync_state, ''), 32) AS sync,
    CASE WHEN (SELECT standby FROM me) THEN NULL ELSE pg_wal_lsn_diff(pg_current_wal_lsn(), replay_lsn)::int8 END AS lag_bytes,
    extract(epoch FROM write_lag)::float8 AS write_lag, extract(epoch FROM flush_lag)::float8 AS flush_lag,
    extract(epoch FROM replay_lag)::float8 AS replay_lag
  FROM pg_stat_replication),
s AS (SELECT slot_name::text AS name, slot_type::text AS kind, coalesce(active, FALSE) AS active, wal_status::text AS wal_status,
    CASE WHEN (SELECT standby FROM me) THEN NULL ELSE pg_wal_lsn_diff(pg_current_wal_lsn(), restart_lsn)::int8 END AS retained
  FROM pg_replication_slots),
ds AS (SELECT x->>'name' AS name, x->>'slot' AS slot, (x->>'lag_ms')::float8 / 1000 AS lag,
    coalesce((x->>'routed')::bool, FALSE) AS routed, coalesce((x->>'synchronous')::bool, FALSE) AS synchronous
  FROM d, jsonb_array_elements(coalesce(d.c->'standbys', '[]'::jsonb)) x),
w AS (SELECT q.scope, q.name, q.set,
    CASE q.scope WHEN 'system' THEN (SELECT setting FROM pg_settings WHERE name = q.name)
      ELSE (SELECT substr(c, length(q.name) + 2) FROM pg_db_role_setting g, unnest(g.setconfig) c
            WHERE g.setdatabase = (SELECT oid FROM pg_database WHERE datname = current_database()) AND g.setrole = 0
              AND split_part(c, '=', 1) = q.name LIMIT 1) END AS held
  FROM (SELECT 'system' AS scope, x->>0 AS name, x->>1 AS set FROM d, jsonb_array_elements(coalesce(d.c->'system', '[]'::jsonb)) x
        UNION ALL SELECT 'database', x->>0, x->>1 FROM d, jsonb_array_elements(coalesce(d.c->'database', '[]'::jsonb)) x
        UNION ALL SELECT 'system', 'synchronous_standby_names', d.c->>'synchronous' FROM d WHERE d.c->>'synchronous' IS NOT NULL) q),
st AS (SELECT w.scope, w.name, w.set, w.held, p.name IS NOT NULL AS known, coalesce(p.pending_restart, FALSE) AS pending_restart,
    p.context::text AS context, coalesce(({set}) = ({held}), FALSE) AS same
  FROM w LEFT JOIN pg_settings p ON p.name = w.name),
pub AS (SELECT p.pubname::text AS name,
    coalesce((SELECT jsonb_agg(t.schemaname || '.' || t.tablename ORDER BY t.schemaname, t.tablename)
              FROM pg_publication_tables t WHERE t.pubname = p.pubname), '[]'::jsonb) AS tables,
    coalesce(obj_description(p.oid, 'pg_publication') = {managed}, FALSE) AS managed
  FROM pg_publication p),
dp AS (SELECT x->>'name' AS name, x->'tables' AS tables FROM d, jsonb_array_elements(coalesce(d.c->'publications', '[]'::jsonb)) x),
sub AS (SELECT s.subname::text AS name, s.subenabled AS enabled, to_jsonb(s.subpublications) AS publications,
    EXISTS (SELECT 1 FROM pg_stat_subscription a WHERE a.subid = s.oid AND a.pid IS NOT NULL) AS running
  FROM pg_subscription s WHERE s.subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())),
dsub AS (SELECT x->>'name' AS name, x->>'publication' AS publication FROM d, jsonb_array_elements(coalesce(d.c->'subscriptions', '[]'::jsonb)) x),
drift AS (
  SELECT 0 AS ord, 'cluster' AS what, 'the role may not read replication statistics (grant it pg_monitor), so standbys cannot be checked' AS problem, 'hidden' AS kind
    FROM me WHERE NOT visible AND EXISTS (SELECT 1 FROM ds)
  UNION ALL SELECT 1, 'standby ' || ds.name, 'not connected', 'standby' FROM ds, me
    WHERE me.visible AND NOT EXISTS (SELECT 1 FROM r WHERE r.name = ds.name)
  UNION ALL SELECT 1, 'standby ' || ds.name, 'is `' || r.state || '`, not streaming', 'standby' FROM ds JOIN r ON r.name = ds.name, me
    WHERE me.visible AND r.state <> 'streaming'
  UNION ALL SELECT 2, 'standby ' || ds.name, 'slot `' || ds.slot || '` does not exist', 'slot' FROM ds
    WHERE ds.slot IS NOT NULL AND NOT EXISTS (SELECT 1 FROM s WHERE s.name = ds.slot)
  UNION ALL SELECT 2, 'standby ' || ds.name, 'slot `' || ds.slot || '` is ' || s.kind || ', not physical', 'standby' FROM ds JOIN s ON s.name = ds.slot
    WHERE s.kind <> 'physical'
  UNION ALL SELECT 2, 'standby ' || ds.name, 'slot `' || ds.slot || '` has lost its WAL; the standby must be rebuilt', 'standby' FROM ds JOIN s ON s.name = ds.slot
    WHERE s.wal_status = 'lost'
  UNION ALL SELECT 2, 'standby ' || ds.name, 'slot `' || ds.slot || '` is not in use', 'standby' FROM ds JOIN s ON s.name = ds.slot, me
    WHERE s.kind = 'physical' AND NOT s.active AND s.wal_status IS DISTINCT FROM 'lost'
      AND me.visible AND EXISTS (SELECT 1 FROM r WHERE r.name = ds.name)
  UNION ALL SELECT 3, 'standby ' || ds.name, 'is ' || round(r.replay_lag::numeric, 2) || 's behind; the schema allows ' || round(ds.lag::numeric, 3) || 's', 'standby'
    FROM ds JOIN r ON r.name = ds.name WHERE r.state = 'streaming' AND r.replay_lag > ds.lag
  UNION ALL SELECT 3, 'standby ' || ds.name, 'is `async`; the schema makes it synchronous', 'standby'
    FROM ds JOIN r ON r.name = ds.name JOIN st ON st.name = 'synchronous_standby_names' AND st.same
    WHERE ds.synchronous AND r.state = 'streaming' AND r.sync = 'async'
  UNION ALL SELECT 4, 'slot ' || s.name, s.kind || ', ' || CASE WHEN s.active THEN 'active' ELSE 'inactive' END || ', not in the schema', 'extra' FROM s
    WHERE s.kind = 'physical' AND NOT EXISTS (SELECT 1 FROM ds WHERE ds.slot = s.name) AND EXISTS (SELECT 1 FROM d WHERE d.c <> '{{}}'::jsonb)
  UNION ALL SELECT 5, 'setting ' || st.name, 'is not a parameter of this server', 'parameter' FROM st WHERE NOT st.known
  UNION ALL SELECT 5, 'setting ' || st.name, CASE WHEN st.held IS NULL THEN 'not set' ELSE 'holds "' || left(st.held, 200) || '"' END || ', the schema sets "' || st.set || '"', 'setting'
    FROM st WHERE st.known AND NOT st.same
  UNION ALL SELECT 6, 'setting ' || st.name, 'restart needed', 'restart' FROM st WHERE st.pending_restart
  UNION ALL SELECT 7, 'publication ' || dp.name, 'does not exist', 'publication' FROM dp WHERE NOT EXISTS (SELECT 1 FROM pub WHERE pub.name = dp.name)
  UNION ALL SELECT 7, 'publication ' || dp.name, 'publishes ' || pub.tables::text || '; the schema lists ' || dp.tables::text, 'publication'
    FROM dp JOIN pub ON pub.name = dp.name WHERE pub.tables <> dp.tables
  UNION ALL SELECT 8, 'publication ' || pub.name, 'made by udb and not in the schema', 'extra' FROM pub
    WHERE pub.managed AND NOT EXISTS (SELECT 1 FROM dp WHERE dp.name = pub.name) AND EXISTS (SELECT 1 FROM d WHERE d.c <> '{{}}'::jsonb)
  UNION ALL SELECT 9, 'subscription ' || dsub.name, 'does not exist', 'subscription-missing' FROM dsub
    WHERE NOT EXISTS (SELECT 1 FROM sub WHERE sub.name = dsub.name)
  UNION ALL SELECT 9, 'subscription ' || dsub.name, 'subscribes to ' || sub.publications::text || '; the schema names ' || dsub.publication, 'subscription'
    FROM dsub JOIN sub ON sub.name = dsub.name WHERE sub.publications <> jsonb_build_array(dsub.publication)
  UNION ALL SELECT 9, 'subscription ' || dsub.name, 'is disabled', 'subscription' FROM dsub JOIN sub ON sub.name = dsub.name WHERE NOT sub.enabled
  UNION ALL SELECT 9, 'subscription ' || dsub.name, 'its worker is not running', 'worker' FROM dsub JOIN sub ON sub.name = dsub.name
    WHERE sub.enabled AND NOT sub.running)
SELECT jsonb_build_object(
  'role', CASE WHEN me.standby THEN 'standby' ELSE 'primary' END,
  'position', CASE WHEN me.standby THEN pg_last_wal_replay_lsn()::text ELSE pg_current_wal_lsn()::text END,
  'visible', me.visible,
  'synchronous_commit', current_setting('synchronous_commit'),
  'synchronous_standby_names', left(current_setting('synchronous_standby_names'), 400),
  'standbys', coalesce((SELECT jsonb_agg(jsonb_build_object(
      'name', coalesce(r.name, ds.name), 'state', coalesce(r.state, ''), 'sync', coalesce(r.sync, ''), 'lag_bytes', r.lag_bytes,
      'write_lag_seconds', r.write_lag, 'flush_lag_seconds', r.flush_lag, 'replay_lag_seconds', r.replay_lag,
      'slot', ds.slot, 'within_lag', CASE WHEN ds.lag IS NULL OR r.name IS NULL THEN NULL ELSE coalesce(r.replay_lag <= ds.lag, TRUE) END,
      'routed', coalesce(ds.routed, FALSE), 'declared', ds.name IS NOT NULL, 'connected', r.name IS NOT NULL)
      ORDER BY coalesce(r.name, ds.name)) FROM r FULL JOIN ds ON ds.name = r.name), '[]'::jsonb),
  'slots', coalesce((SELECT jsonb_agg(jsonb_build_object('name', s.name, 'kind', s.kind, 'active', s.active, 'wal_status', s.wal_status,
      'retained_bytes', s.retained, 'declared', EXISTS (SELECT 1 FROM ds WHERE ds.slot = s.name)) ORDER BY s.name) FROM s), '[]'::jsonb),
  'settings', coalesce((SELECT jsonb_agg(jsonb_build_object('scope', st.scope, 'name', st.name, 'set', st.set, 'held', left(st.held, 400),
      'same', st.same, 'known', st.known, 'pending_restart', st.pending_restart, 'context', st.context) ORDER BY st.scope DESC, st.name) FROM st), '[]'::jsonb),
  'publications', coalesce((SELECT jsonb_agg(jsonb_build_object('name', pub.name, 'tables', pub.tables, 'managed', pub.managed,
      'declared', EXISTS (SELECT 1 FROM dp WHERE dp.name = pub.name)) ORDER BY pub.name) FROM pub), '[]'::jsonb),
  'subscriptions', coalesce((SELECT jsonb_agg(jsonb_build_object('name', sub.name, 'publications', sub.publications, 'enabled', sub.enabled,
      'running', sub.running, 'declared', EXISTS (SELECT 1 FROM dsub WHERE dsub.name = sub.name)) ORDER BY sub.name) FROM sub), '[]'::jsonb),
  'receiver', (SELECT jsonb_build_object('status', v.status, 'slot', v.slot_name) FROM pg_stat_wal_receiver v LIMIT 1),
  'replay_age_seconds', CASE WHEN me.standby THEN extract(epoch FROM now() - pg_last_xact_replay_timestamp())::float8 END,
  'drift', coalesce((SELECT jsonb_agg(jsonb_build_object('what', what, 'problem', problem, 'kind', kind) ORDER BY ord, what, problem) FROM drift), '[]'::jsonb)
)::text FROM me"#,
        managed = literal(MANAGED),
    )
}

/// Reads the server's replication, compared with `declared` when there is a declaration.
pub fn read(client: &mut impl GenericClient, declared: Option<&Value>) -> Result<Status> {
    let row = client
        .query_one(&status_sql(declared), &[])
        .map_err(|e| format!("cluster status: {e}"))?;
    serde_json::from_str(&row.get::<_, String>(0)).map_err(|e| format!("cluster status: {e}"))
}

/// Whether a reading has anything to show: a server that replicates nothing and was
/// declared nothing has no cluster.
pub fn any(status: &Status) -> bool {
    status.role != "primary"
        || !status.standbys.is_empty()
        || !status.slots.is_empty()
        || !status.settings.is_empty()
        || !status.publications.is_empty()
        || !status.subscriptions.is_empty()
}

fn seconds(value: Option<f64>) -> String {
    value.map_or("?".into(), |s| format!("{s:.2}s"))
}

/// The reading as lines of `label`, `text`: one per standby, slot, setting and publication,
/// each with its drift.
pub fn lines(status: &Status) -> Vec<(String, String)> {
    let clean = |text: &str| -> String { text.chars().filter(|c| !c.is_control()).collect() };
    let noted = |what: &str| -> String {
        let found: Vec<&str> = (status.drift.iter())
            .filter(|d| d.what == what)
            .map(|d| d.problem.as_str())
            .collect();
        match (
            found.is_empty(),
            found.iter().all(|p| *p == "restart needed"),
        ) {
            (true, _) => String::new(),
            (false, true) => "   restart needed".into(),
            (false, false) => format!("   DRIFT: {}", clean(&found.join("; "))),
        }
    };
    let mut out = Vec::new();
    let sync = match status.synchronous_standby_names.is_empty() {
        true => "no synchronous standby".to_string(),
        false => format!("synchronous {}", clean(&status.synchronous_standby_names)),
    };
    out.push((
        "cluster".to_string(),
        format!(
            "{} at {}, {sync}, commit {}{}",
            status.role,
            status.position.as_deref().unwrap_or("?"),
            clean(&status.synchronous_commit),
            noted("cluster")
        ),
    ));
    for s in &status.standbys {
        let name = clean(&s.name);
        let text = match s.connected {
            false => "not connected".to_string(),
            true => format!(
                "{}, {}, lag {} / {}{}",
                clean(&s.state),
                clean(&s.sync),
                s.lag_bytes.map_or("?".into(), crate::stats::bytes),
                seconds(s.replay_lag_seconds),
                s.slot
                    .as_ref()
                    .map(|slot| format!(", slot {slot}"))
                    .unwrap_or_default()
            ),
        };
        let drift = noted(&format!("standby {}", s.name));
        out.push((format!("standby {name}"), format!("{text}{drift}")));
    }
    for s in &status.slots {
        let held = s.retained_bytes.map_or("?".into(), crate::stats::bytes);
        let active = if s.active { "active" } else { "inactive" };
        let lost = s.wal_status.as_deref() == Some("lost");
        let text = format!(
            "{}, {active}, holds {held} of WAL{}{}",
            clean(&s.kind),
            if lost { ", WAL lost" } else { "" },
            noted(&format!("slot {}", s.name))
        );
        out.push((format!("slot {}", clean(&s.name)), text));
    }
    for s in &status.settings {
        let held = s
            .held
            .as_deref()
            .map_or("not set".into(), |h| format!("holds \"{}\"", clean(h)));
        let drift = noted(&format!("setting {}", s.name));
        out.push((
            format!("setting {}", s.name),
            format!("{held}, set \"{}\" ({}){drift}", s.set, s.scope),
        ));
    }
    for p in &status.publications {
        let drift = noted(&format!("publication {}", p.name));
        out.push((
            format!("publication {}", clean(&p.name)),
            format!("{}{drift}", clean(&p.tables.join(", "))),
        ));
    }
    for s in &status.subscriptions {
        let state = match (s.enabled, s.running) {
            (false, _) => "disabled",
            (true, true) => "receiving",
            (true, false) => "its worker is not running",
        };
        let drift = noted(&format!("subscription {}", s.name));
        out.push((
            format!("subscription {}", clean(&s.name)),
            format!("{} ({state}){drift}", clean(&s.publications.join(", "))),
        ));
    }
    out
}

/// What the connected role may change, asked of the server before anything is changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Modes {
    /// Each `system` parameter (and `synchronous_standby_names`) the role may `ALTER SYSTEM`.
    pub system: Vec<String>,
    pub database: bool,
    pub slots: bool,
    pub publications: bool,
    /// Whether the role may create a subscription here.
    pub subscriptions: bool,
    /// Why what is verified is not applied, one line per capability.
    pub reasons: Vec<(String, String)>,
}

/// Detects, per capability, whether a push applies or verifies. Nothing is tried: every
/// answer is read from the catalogs.
pub fn modes(client: &mut impl GenericClient, schema: &Schema, cluster: &Cluster) -> Result<Modes> {
    let sql = |e: postgres::Error| format!("cluster: {e}");
    let mut modes = Modes::default();
    let role: String = client
        .query_one("SELECT current_user::text", &[])
        .map_err(sql)?
        .get(0);
    let who = format!("role \"{role}\"");
    if cluster.verify_only {
        let all = ["system", "database", "slot", "publication", "subscription"];
        modes.reasons = (all.iter())
            .map(|c| {
                (
                    c.to_string(),
                    "the schema says manage \"verify\"".to_string(),
                )
            })
            .collect();
        return Ok(modes);
    }
    let row = client
        .query_one(
            "SELECT r.rolsuper, r.rolreplication, \
               coalesce(current_setting('allow_alter_system', TRUE), 'on') <> 'off', \
               (SELECT datdba = r.oid FROM pg_database WHERE datname = current_database()), \
               has_database_privilege(current_database(), 'CREATE'), \
               (SELECT count(*) FROM pg_replication_slots) < current_setting('max_replication_slots')::int8, \
               coalesce((SELECT bool_or(pg_has_role(current_user, g.oid, 'MEMBER')) FROM pg_roles g \
                         WHERE g.rolname = 'pg_create_subscription'), FALSE) \
             FROM pg_roles r WHERE r.rolname = current_user",
            &[],
        )
        .map_err(sql)?;
    let (superuser, replication, alter_system, owner, create, room): (
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
    ) = (
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
        row.get(5),
    );
    // A subscription: a superuser, or a member of pg_create_subscription with CREATE here.
    let subscriber: bool = row.get(6);
    modes.subscriptions = superuser || (subscriber && create);
    if !modes.subscriptions && !cluster.subscriptions.is_empty() {
        modes.reasons.push((
            "subscription".into(),
            format!("{who} is not superuser, nor a member of pg_create_subscription with CREATE on the database"),
        ));
    }
    // `system`: per parameter, as PostgreSQL grants it.
    let mut names: Vec<&str> = cluster
        .system
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    if cluster.synchronous.is_some() {
        names.push("synchronous_standby_names");
    }
    for name in &names {
        let granted: bool = client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_settings WHERE name = $1) \
                   AND has_parameter_privilege(current_user, $1, 'ALTER SYSTEM')",
                &[name],
            )
            .map_err(sql)?
            .get(0);
        if alter_system && (superuser || granted) {
            modes.system.push(name.to_string());
        }
    }
    if modes.system.len() < names.len() {
        let why = match alter_system {
            false => "the server has allow_alter_system off".to_string(),
            true => {
                format!("{who} is not superuser and holds no ALTER SYSTEM grant on every parameter")
            }
        };
        modes.reasons.push(("system".into(), why));
    }
    modes.database = superuser || owner;
    if !modes.database {
        modes.reasons.push((
            "database".into(),
            format!("{who} does not own the database"),
        ));
    }
    modes.slots = (superuser || replication) && room;
    if !modes.slots {
        let why = match superuser || replication {
            false => format!("{who} has no REPLICATION attribute"),
            true => "max_replication_slots has no room".to_string(),
        };
        modes.reasons.push(("slot".into(), why));
    }
    // A publication's tables must be the role's own, or the role a superuser.
    let mut owned = true;
    for publication in &cluster.publications {
        for name in &publication.tables {
            let model = (schema.model(name)).ok_or_else(|| format!("unknown model {name}"))?;
            let other: bool = client
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                       WHERE n.nspname = $1 AND c.relname = $2 AND NOT pg_has_role(current_user, c.relowner, 'USAGE'))",
                    &[&model.namespace, &model.table],
                )
                .map_err(sql)?
                .get(0);
            owned &= !other;
        }
    }
    modes.publications = superuser || (create && owned);
    if !modes.publications {
        let why = match create {
            false => format!("{who} has no CREATE on the database"),
            true => format!("{who} does not own every published table"),
        };
        modes.reasons.push(("publication".into(), why));
    }
    Ok(modes)
}

/// The mode table a push prints first: what it will apply, what it only verifies, and why.
pub fn mode_lines(cluster: &Cluster, modes: &Modes) -> Vec<String> {
    let reason = |capability: &str| -> String {
        (modes.reasons.iter())
            .find(|(c, _)| c == capability)
            .map(|(_, why)| format!("   {why}"))
            .unwrap_or_default()
    };
    let word = |apply: bool| if apply { "apply" } else { "verify" };
    let mut out = Vec::new();
    let system = cluster.system.len() + usize::from(cluster.synchronous.is_some());
    if system > 0 {
        let all = modes.system.len() == system;
        let some = match (all, modes.system.is_empty()) {
            (true, _) | (_, true) => String::new(),
            _ => format!(
                "   applies {}; the rest is verified:",
                modes.system.join(", ")
            ),
        };
        out.push(format!(
            "  system        {}{some}{}",
            word(all),
            reason("system")
        ));
    }
    if !cluster.database.is_empty() {
        out.push(format!(
            "  database      {}{}",
            word(modes.database),
            reason("database")
        ));
    }
    let slots: Vec<&str> = (cluster.standbys.iter())
        .filter_map(|s| s.slot.as_deref())
        .collect();
    if !slots.is_empty() {
        out.push(format!(
            "  slot {}   {}{}",
            slots.join(", "),
            word(modes.slots),
            reason("slot")
        ));
    }
    if !cluster.publications.is_empty() {
        out.push(format!(
            "  publication   {}{}",
            word(modes.publications),
            reason("publication")
        ));
    }
    if !cluster.subscriptions.is_empty() {
        out.push(format!(
            "  subscription  {}{}",
            word(modes.subscriptions),
            reason("subscription")
        ));
    }
    let standbys: Vec<&str> = cluster.standbys.iter().map(|s| s.name.as_str()).collect();
    if !standbys.is_empty() {
        out.push(format!(
            "  standby {}   verify (always)",
            standbys.join(", ")
        ));
    }
    out
}

/// What a push does about a reading: refuse it, or run these statements.
#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    /// Differences nothing here may change: the push is refused with them.
    pub refused: Vec<String>,
    /// Outside the schema transaction, each idempotent and recorded on its own:
    /// `ALTER SYSTEM`, a reload, slots.
    pub outside: Vec<String>,
    /// Inside the schema transaction, after the tables exist: `ALTER DATABASE … SET`,
    /// publications.
    pub inside: Vec<String>,
    /// Left as they are and reported: what is live and not in the schema, restarts due.
    pub notes: Vec<String>,
    /// The declared subscriptions to create, by name: after every datasource's schema
    /// transaction, since each needs its tables here and its publication there.
    pub subscribe: Vec<String>,
}

/// Decides, for each difference of a reading, between applying, refusing and reporting.
/// `tables` gives each declared publication's tables as the server names them. With
/// `prune`, what udb made and the schema no longer has is removed too.
pub fn steps(
    status: &Status,
    cluster: &Cluster,
    modes: &Modes,
    database: &str,
    tables: &Value,
    prune: bool,
) -> Steps {
    let mut steps = Steps::default();
    let line = |d: &Drift| format!("{}: {}", d.what, d.problem);
    let mut reload = false;
    for drift in &status.drift {
        let name = drift.what.split_once(' ').map_or("", |(_, name)| name);
        match drift.kind.as_str() {
            "standby" | "hidden" | "parameter" | "subscription" => steps.refused.push(line(drift)),
            "subscription-missing" if modes.subscriptions => steps.subscribe.push(name.to_string()),
            "subscription-missing" => steps.refused.push(format!(
                "{}; create it on this server, on publication `{}`",
                line(drift),
                (cluster.subscriptions.iter())
                    .find(|s| s.name == name)
                    .map_or("", |s| s.publication.as_str())
            )),
            "slot" => {
                let slot = (cluster.standbys.iter())
                    .find(|s| s.name == name)
                    .and_then(|s| s.slot.clone());
                match (modes.slots, slot) {
                    (true, Some(slot)) => steps.outside.push(format!(
                        "SELECT pg_create_physical_replication_slot({}, TRUE)",
                        literal(&slot)
                    )),
                    _ => steps.refused.push(line(drift)),
                }
            }
            "setting" => {
                let Some(setting) = status.settings.iter().find(|s| s.name == name) else {
                    continue;
                };
                let value = literal(&setting.set);
                match setting.scope.as_str() {
                    "system" if modes.system.iter().any(|n| n == name) => {
                        steps
                            .outside
                            .push(format!("ALTER SYSTEM SET {} = {value}", ident(name)));
                        reload = true;
                    }
                    "database" if modes.database => steps.inside.push(format!(
                        "ALTER DATABASE {} SET {} = {value}",
                        ident(database),
                        ident(name)
                    )),
                    _ => steps.refused.push(line(drift)),
                }
            }
            "publication" => {
                let wanted = (tables["publications"].as_array().into_iter().flatten())
                    .find(|p| p["name"] == name)
                    .and_then(|p| p["tables"].as_array())
                    .cloned()
                    .unwrap_or_default();
                let list: Vec<String> = (wanted.iter())
                    .filter_map(|t| t.as_str()?.split_once('.'))
                    .map(|(schema, table)| qualified(&(schema.to_string(), table.to_string())))
                    .collect();
                let live = status.publications.iter().find(|p| p.name == name);
                match (modes.publications, live) {
                    (false, _) => steps.refused.push(line(drift)),
                    // One udb did not make is another owner's; it is never changed.
                    (true, Some(found)) if !found.managed => steps.refused.push(format!(
                        "{}: exists and was not made by udb; drop it or rename the one in the schema",
                        drift.what
                    )),
                    (true, Some(_)) => steps.inside.push(format!(
                        "ALTER PUBLICATION {} SET TABLE {}",
                        ident(name),
                        list.join(", ")
                    )),
                    (true, None) => {
                        steps.inside.push(format!(
                            "CREATE PUBLICATION {} FOR TABLE {}",
                            ident(name),
                            list.join(", ")
                        ));
                        steps.inside.push(format!(
                            "COMMENT ON PUBLICATION {} IS {}",
                            ident(name),
                            literal(MANAGED)
                        ));
                    }
                }
            }
            "extra" if prune && drift.what.starts_with("publication ") && modes.publications => {
                steps
                    .inside
                    .push(format!("DROP PUBLICATION {}", ident(name)));
            }
            // A slot is dropped only when nothing uses it: its consumer would have to be rebuilt.
            "extra" if prune && drift.what.starts_with("slot ") && modes.slots => {
                match status.slots.iter().find(|s| s.name == name) {
                    Some(slot) if !slot.active => steps.outside.push(format!(
                        "SELECT pg_drop_replication_slot({})",
                        literal(name)
                    )),
                    _ => steps
                        .notes
                        .push(format!("{}; kept: it is in use", line(drift))),
                }
            }
            _ => steps.notes.push(line(drift)),
        }
    }
    if reload {
        steps.outside.push("SELECT pg_reload_conf()".into());
    }
    steps
}

/// The declaration of a datasource's part of a schema, when it has a `cluster` block.
pub fn declared_of(part: &Schema) -> Result<Option<Value>> {
    match part.datasource().and_then(|d| d.cluster.as_ref()) {
        Some(cluster) => declared(part, cluster).map(Some),
        None => Ok(None),
    }
}

/// The `system` values already written to the server's own configuration file, for a role
/// that may read it. A parameter that changes only at a restart keeps its old running value
/// after `ALTER SYSTEM`, and this is how a later push sees that the value is written and
/// waits, instead of writing it again. Empty for a role that may not read the file.
pub fn written(client: &mut impl GenericClient) -> Vec<(String, String)> {
    let superuser = client
        .query_one(
            "SELECT rolsuper FROM pg_roles WHERE rolname = current_user",
            &[],
        )
        .is_ok_and(|row| row.get::<_, bool>(0));
    if !superuser {
        return Vec::new();
    }
    let rows = client.query(
        "SELECT DISTINCT ON (name) name::text, setting::text FROM pg_file_settings \
         WHERE sourcefile LIKE '%postgresql.auto.conf' AND error IS NULL ORDER BY name, seqno DESC",
        &[],
    );
    (rows.unwrap_or_default().iter())
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "datasource main {\n  provider \"postgresql\"\n  url env(\"MAIN_DB_URL\")\n  cluster {\n    database {\n      work_mem \"8MB\"\n    }\n    standby eu {\n      lag \"5s\"\n      url env(\"MAIN_EU_URL\")\n    }\n    publication feed {\n      tables Note\n    }\n  }\n}\n\nmodel Note {\n  id Int @id\n  body Text\n}\n";

    /// A datasource with a `cluster` block gets the status call in both generated clients,
    /// carrying the statement `udb stats` sends; one without gets nothing. The statement
    /// holds what was declared and never where a server is.
    #[test]
    fn generated_clients_carry_the_status_statement_only_with_a_cluster_block() {
        let mut schema = udb_schema::parse(SCHEMA).unwrap();
        let plain = udb_schema::generate::typescript(&schema).unwrap();
        let plain_go = crate::go::generate(&schema, "main").unwrap().remove(0).1;
        assert!(!plain.contains("clusterStatus"));
        assert!(!plain_go.contains("func (d *DB) Cluster("));

        let declared = declared_of(&schema).unwrap().unwrap();
        let sql = status_sql(Some(&declared));
        schema.cluster_status_sql = Some(sql.clone());
        let ts = udb_schema::generate::typescript(&schema).unwrap();
        assert!(
            ts.contains("readonly cluster = { status: (): Promise<rt.ClusterStatus> => this.orm.clusterStatus(\""),
            "{ts}"
        );
        assert!(ts.contains(&serde_json::to_string(&sql).unwrap()));
        let go = crate::go::generate(&schema, "main").unwrap().remove(0).1;
        assert!(
            go.contains("func (d *DB) Cluster(ctx context.Context) (*ClusterStatus, error) {"),
            "{go}"
        );
        assert!(go.contains(&serde_json::to_string(&sql).unwrap()));
        // Names and bounds are in the statement; variables and addresses are not.
        assert!(sql.contains("work_mem") && sql.contains("eu") && sql.contains("feed"));
        for text in [&sql, &ts, &go] {
            assert!(!text.contains("MAIN_DB_URL") && !text.contains("MAIN_EU_URL"));
            assert!(!text.contains("://"));
        }
        // A model whose name the status call takes is refused, not shadowed.
        let clash = SCHEMA.replace("Note", "Cluster");
        let mut clash = udb_schema::parse(&clash).unwrap();
        clash.cluster_status_sql = Some(sql);
        assert!(udb_schema::generate::typescript(&clash).is_err());
        assert!(crate::go::generate(&clash, "main").is_err());
    }

    /// The clients' types name every field of the reading: one definition, three readers.
    #[test]
    fn the_clients_status_types_have_every_field_of_the_reading() {
        let status = Status {
            standbys: vec![Standby::default()],
            slots: vec![Slot::default()],
            settings: vec![Setting::default()],
            publications: vec![Publication::default()],
            subscriptions: vec![Subscription::default()],
            receiver: Some(Receiver::default()),
            drift: vec![Drift::default()],
            ..Status::default()
        };
        let mut keys = std::collections::BTreeSet::new();
        fn walk(value: &Value, keys: &mut std::collections::BTreeSet<String>) {
            match value {
                Value::Object(map) => {
                    for (key, inner) in map {
                        keys.insert(key.clone());
                        walk(inner, keys);
                    }
                }
                Value::Array(items) => items.iter().for_each(|item| walk(item, keys)),
                _ => {}
            }
        }
        walk(&serde_json::to_value(&status).unwrap(), &mut keys);
        assert!(keys.len() > 30, "{keys:?}");
        let go = include_str!("runtime.go");
        let ts = include_str!("../../../clients/typescript/runtime/orm.ts");
        let ts = &ts[ts.find("export interface ClusterStatus").unwrap()..];
        let ts = &ts[..ts.find("\n}\n").unwrap()];
        for key in keys {
            assert!(go.contains(&format!("`json:\"{key}\"`")), "Go: {key}");
            assert!(ts.contains(&format!("{key}: ")), "TypeScript: {key}");
        }
    }
}

#[cfg(test)]
mod mirror_tests {
    /// The client of a subscribing datasource reads a mirror and has nothing that writes it;
    /// the publishing datasource's client is what it was.
    #[test]
    fn generated_clients_give_a_mirror_only_what_reads() {
        let schema = udb_schema::parse(
            "datasource main {\n  provider \"postgresql\"\n  url env(\"A\")\n\n  cluster {\n    publication feed {\n      tables Customer\n    }\n  }\n}\n\ndatasource reports {\n  provider \"postgresql\"\n  url env(\"B\")\n\n  cluster {\n    subscription feed {\n      from main.feed\n      connect env(\"A_FROM_B\")\n    }\n  }\n}\n\nmodel Customer in main {\n  id Int @id\n  name Text\n}\n\nmodel Report in reports {\n  id Int @id\n}\n",
        )
        .unwrap();
        let (main, reports) = (schema.narrow("main"), schema.narrow("reports"));
        let ts = udb_schema::generate::typescript(&reports).unwrap();
        assert!(
            ts.contains("  readonly customer: rt.Mirror<CustomerTypes>;"),
            "{ts}"
        );
        assert!(ts.contains("  readonly report: rt.Delegate<ReportTypes>;"));
        let go = crate::go::generate(&reports, "reports")
            .unwrap()
            .remove(0)
            .1;
        assert!(go.contains("model: \"Customer\", mirror: true},"), "{go}");
        assert!(go.contains("model: \"Report\"},"));
        // Where it is published it is written as any model.
        let ts = udb_schema::generate::typescript(&main).unwrap();
        assert!(
            ts.contains("  readonly customer: rt.Delegate<CustomerTypes>;")
                && !ts.contains("rt.Mirror")
        );
        let go = crate::go::generate(&main, "main").unwrap().remove(0).1;
        assert!(!go.contains("mirror: true"));
        // The table a push creates for the mirror has its columns and key, and nothing else.
        let state = crate::desired(&reports).unwrap();
        let tables: Vec<&str> = state.tables.keys().map(|(_, t)| t.as_str()).collect();
        assert_eq!(tables, ["Customer", "Report"]);
    }
}
