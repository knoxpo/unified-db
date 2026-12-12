import { useEffect, useRef, useState } from "react";
import { bytes, count, duration, percent, rate, stats } from "./api";
import { headline, lag, verdict } from "./cluster";
import type {
  ClusterStatus,
  PgSample,
  RedisSample,
  Sample,
  Source,
} from "./types";

/** Readings kept for the charts: five minutes at one every two seconds. */
const HISTORY = 150;
const INTERVAL_MS = 2000;
type Reading = { at: number; sample: Sample };

function Spark({
  values,
  label,
}: {
  values: (number | null)[];
  label: string;
}) {
  const points = values.filter((v): v is number => v !== null);
  if (points.length < 2)
    return (
      <svg
        className="spark"
        role="img"
        aria-label={`${label}: not enough readings yet`}
      />
    );
  const max = Math.max(...points, 1e-9);
  const min = Math.min(...points, 0);
  const span = max - min || 1;
  const path = points
    .map(
      (v, i) =>
        `${((i / (points.length - 1)) * 100).toFixed(2)},${(28 - ((v - min) / span) * 26).toFixed(2)}`,
    )
    .join(" ");
  return (
    <svg
      className="spark"
      viewBox="0 0 100 30"
      preserveAspectRatio="none"
      role="img"
      aria-label={`${label} over the last ${points.length} readings`}
    >
      <polyline
        points={path}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
        vectorEffect="non-scaling-stroke"
      />
    </svg>
  );
}

function Tile({
  label,
  value,
  detail,
  series,
}: {
  label: string;
  value: string;
  detail?: string;
  series?: (number | null)[];
}) {
  return (
    <div className="tile">
      <div className="tile-label">{label}</div>
      <div className="tile-value">{value}</div>
      {detail && <div className="tile-detail">{detail}</div>}
      {series && <Spark values={series} label={label} />}
    </div>
  );
}

/** A counter as a per-second series across the readings. */
function rates(
  history: Reading[],
  read: (sample: Sample) => number,
): (number | null)[] {
  return history
    .slice(1)
    .map((reading, i) =>
      rate(
        read(reading.sample),
        read(history[i].sample),
        (reading.at - history[i].at) / 1000,
      ),
    );
}
const last = (series: (number | null)[]) => series.at(-1) ?? null;
const perSecond = (value: number | null) =>
  value === null ? "–" : `${value.toFixed(value < 10 ? 1 : 0)}/s`;

/**
 * The server's replication beside the schema's `cluster` block: standbys with their lag and
 * slot, slots with the write-ahead log each holds back, the declared parameters, the
 * publications, and every difference `udb` found, marked.
 */
function Cluster({ status }: { status: ClusterStatus }) {
  const none = (
    <tr>
      <td colSpan={6}>none</td>
    </tr>
  );
  return (
    <>
      <h3>Cluster</h3>
      <p className="monitor-server">{headline(status)}</p>
      <table className="plain-table">
        <thead>
          <tr>
            <th>Standby</th>
            <th>State</th>
            <th>Sync</th>
            <th>Lag</th>
            <th>Slot</th>
            <th>Schema</th>
          </tr>
        </thead>
        <tbody>
          {status.standbys.length === 0 && none}
          {status.standbys.map((s) => (
            <tr key={s.name}>
              <td>{s.name || "standby"}</td>
              <td>{s.connected ? s.state : "not connected"}</td>
              <td>{s.sync || "—"}</td>
              <td>{lag(s, bytes)}</td>
              <td>{s.slot ?? "—"}</td>
              <td>
                {s.declared
                  ? `${verdict(status, `standby ${s.name}`)}${s.routed ? " · clients may read from it" : ""}`
                  : "not in the schema"}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {status.slots.length > 0 && (
        <table className="plain-table">
          <thead>
            <tr>
              <th>Slot</th>
              <th>Kind</th>
              <th>In use</th>
              <th className="num">WAL held back</th>
              <th>Schema</th>
            </tr>
          </thead>
          <tbody>
            {status.slots.map((s) => (
              <tr key={s.name}>
                <td>{s.name}</td>
                <td>{s.kind}</td>
                <td>
                  {s.active ? "yes" : "no"}
                  {s.wal_status ? ` (${s.wal_status})` : ""}
                </td>
                <td className="num">
                  {s.retained_bytes === null ? "—" : bytes(s.retained_bytes)}
                </td>
                <td>{verdict(status, `slot ${s.name}`)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {status.settings.length > 0 && (
        <table className="plain-table">
          <thead>
            <tr>
              <th>Parameter</th>
              <th>Scope</th>
              <th>Schema sets</th>
              <th>Server holds</th>
              <th>Schema</th>
            </tr>
          </thead>
          <tbody>
            {status.settings.map((s) => (
              <tr key={`${s.scope}.${s.name}`}>
                <td>{s.name}</td>
                <td>{s.scope}</td>
                <td>{s.set}</td>
                <td>{s.held ?? "—"}</td>
                <td>
                  {s.pending_restart
                    ? "restart needed"
                    : verdict(status, `setting ${s.name}`)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {status.publications.length > 0 && (
        <table className="plain-table">
          <thead>
            <tr>
              <th>Publication</th>
              <th>Tables</th>
              <th>Schema</th>
            </tr>
          </thead>
          <tbody>
            {status.publications.map((p) => (
              <tr key={p.name}>
                <td>{p.name}</td>
                <td>{p.tables.join(", ") || "none"}</td>
                <td>
                  {verdict(status, `publication ${p.name}`)}
                  {p.managed ? " · made by udb" : ""}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {(status.subscriptions ?? []).length > 0 && (
        <table className="plain-table">
          <thead>
            <tr>
              <th>Subscription</th>
              <th>Publications</th>
              <th>State</th>
              <th>Schema</th>
            </tr>
          </thead>
          <tbody>
            {(status.subscriptions ?? []).map((s) => (
              <tr key={s.name}>
                <td>{s.name}</td>
                <td>{s.publications.join(", ")}</td>
                <td>
                  {!s.enabled
                    ? "disabled"
                    : s.running
                      ? "receiving"
                      : "its worker is not running"}
                </td>
                <td>
                  {s.declared
                    ? verdict(status, `subscription ${s.name}`)
                    : "not in the schema"}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {status.drift.length > 0 && (
        <ul className="drift">
          {status.drift.map((d, i) => (
            <li key={i}>
              {d.what}: {d.problem}
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

function Postgres({
  sample,
  history,
}: {
  sample: PgSample;
  history: Reading[];
}) {
  const pg = (read: (s: PgSample) => number) => (s: Sample) =>
    read(s as PgSample);
  const transactions = rates(
    history,
    pg((s) => s.commits + s.rollbacks),
  );
  const writes = rates(
    history,
    pg((s) => s.rows_inserted + s.rows_updated + s.rows_deleted),
  );
  const reads = rates(
    history,
    pg((s) => s.rows_fetched),
  );
  const c = sample.connections;
  const tables = [...sample.tables].sort((a, b) => b.bytes - a.bytes);
  return (
    <>
      <p className="monitor-server">
        PostgreSQL {sample.version} · database {sample.database} · up{" "}
        {duration(sample.uptime_seconds)}
      </p>
      <div className="tiles">
        <Tile
          label="Connections"
          value={`${c.total} of ${c.max}`}
          detail={`${c.active} active · ${c.idle} idle · ${c.idle_in_transaction} idle in transaction`}
          series={history.map((r) => (r.sample as PgSample).connections.total)}
        />
        <Tile
          label="Transactions"
          value={perSecond(last(transactions))}
          detail={`${count(sample.commits)} committed · ${count(sample.rollbacks)} rolled back`}
          series={transactions}
        />
        <Tile
          label="Rows written"
          value={perSecond(last(writes))}
          detail={`${count(sample.rows_inserted)} inserted · ${count(sample.rows_updated)} updated · ${count(sample.rows_deleted)} deleted`}
          series={writes}
        />
        <Tile
          label="Rows fetched"
          value={perSecond(last(reads))}
          detail={`${count(sample.rows_fetched)} in all`}
          series={reads}
        />
        <Tile
          label="Cache hit ratio"
          value={percent(sample.cache_hit_ratio)}
          detail={`${count(sample.blocks_hit)} hits · ${count(sample.blocks_read)} reads`}
        />
        <Tile
          label="Database size"
          value={bytes(sample.database_bytes)}
          detail={`temp files ${bytes(sample.temp_bytes)}`}
          series={history.map((r) => (r.sample as PgSample).database_bytes)}
        />
        <Tile
          label="Longest running query"
          value={
            sample.longest_query_seconds === null
              ? "none"
              : `${sample.longest_query_seconds.toFixed(1)}s`
          }
          detail={`${sample.deadlocks} deadlocks`}
        />
        {/* With a cluster reading the panel below says more than this tile can. */}
        {!sample.cluster && (
          <Tile
            label="Replicas"
            value={String(sample.replicas.length)}
            detail={
              sample.replicas
                .map(
                  (r) =>
                    `${r.name || "standby"} ${r.state}${r.lag_bytes === null ? "" : `, lag ${bytes(r.lag_bytes)}`}`,
                )
                .join(" · ") || "none streaming, or not visible to this role"
            }
          />
        )}
      </div>
      {sample.cluster && <Cluster status={sample.cluster} />}
      <h3>Tables</h3>
      <table className="plain-table">
        <thead>
          <tr>
            <th>Table</th>
            <th className="num">Rows (estimate)</th>
            <th className="num">Size</th>
            <th className="num">Inserts</th>
            <th className="num">Updates</th>
            <th className="num">Deletes</th>
          </tr>
        </thead>
        <tbody>
          {tables.map((t) => (
            <tr key={`${t.schema}.${t.name}`}>
              <td>
                {t.schema === "public" ? t.name : `${t.schema}.${t.name}`}
              </td>
              <td className="num">
                {t.rows === null ? "not analyzed" : count(Math.round(t.rows))}
              </td>
              <td className="num">{bytes(t.bytes)}</td>
              <td className="num">{count(t.inserts)}</td>
              <td className="num">{count(t.updates)}</td>
              <td className="num">{count(t.deletes)}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <h3>Slowest statements</h3>
      {sample.statements === null ? (
        <p className="quiet">
          The pg_stat_statements extension is not installed in this database, so
          statements are not timed.
        </p>
      ) : sample.statements.length === 0 ? (
        <p className="quiet">No statements recorded yet.</p>
      ) : (
        <table className="plain-table">
          <thead>
            <tr>
              <th>Statement</th>
              <th className="num">Calls</th>
              <th className="num">Total</th>
              <th className="num">Mean</th>
              <th className="num">Rows</th>
            </tr>
          </thead>
          <tbody>
            {sample.statements.map((s, i) => (
              <tr key={i}>
                <td className="statement">{s.query}</td>
                <td className="num">{count(s.calls)}</td>
                <td className="num">{s.total_ms.toFixed(0)} ms</td>
                <td className="num">{s.mean_ms.toFixed(2)} ms</td>
                <td className="num">{count(s.rows)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </>
  );
}

function Redis({
  sample,
  history,
}: {
  sample: RedisSample;
  history: Reading[];
}) {
  const redis = (read: (s: RedisSample) => number) => (s: Sample) =>
    read(s as RedisSample);
  const cpu = rates(
    history,
    redis((s) => s.cpu_seconds),
  ).map((v) => (v === null ? null : v * 100));
  const keys = Object.entries(sample.keys);
  return (
    <>
      <p className="monitor-server">
        Redis {sample.version} · {sample.role} · up{" "}
        {duration(sample.uptime_seconds)}
      </p>
      <div className="tiles">
        <Tile
          label="Memory used"
          value={bytes(sample.used_memory_bytes)}
          detail={`peak ${bytes(sample.peak_memory_bytes)} · ${sample.max_memory_bytes === null ? "no limit" : `limit ${bytes(sample.max_memory_bytes)}`}`}
          series={history.map(
            (r) => (r.sample as RedisSample).used_memory_bytes,
          )}
        />
        <Tile
          label="Commands"
          value={`${count(sample.ops_per_second)}/s`}
          detail={`${count(sample.total_commands)} in all`}
          series={history.map((r) => (r.sample as RedisSample).ops_per_second)}
        />
        <Tile
          label="Clients"
          value={String(sample.connected_clients)}
          detail={`${sample.blocked_clients} blocked`}
          series={history.map(
            (r) => (r.sample as RedisSample).connected_clients,
          )}
        />
        <Tile
          label="Key hit ratio"
          value={percent(sample.hit_ratio)}
          detail={`${count(sample.keyspace_hits)} hits · ${count(sample.keyspace_misses)} misses`}
        />
        <Tile
          label="Keys"
          value={count(keys.reduce((sum, [, n]) => sum + n, 0))}
          detail={
            keys.map(([db, n]) => `${db}: ${count(n)}`).join(" · ") || "no keys"
          }
        />
        <Tile
          label="Expired · evicted"
          value={`${count(sample.expired_keys)} · ${count(sample.evicted_keys)}`}
        />
        <Tile
          label="Server CPU"
          value={last(cpu) === null ? "–" : `${last(cpu)!.toFixed(1)}%`}
          detail={`${sample.cpu_seconds.toFixed(1)}s used in all, of one core`}
          series={cpu}
        />
      </div>
    </>
  );
}

/** Live statistics of one datasource, read every two seconds while the page is visible. */
export function Monitor({ source }: { source: Source }) {
  const [history, setHistory] = useState<Reading[]>([]);
  const [error, setError] = useState("");
  const busy = useRef(false);
  useEffect(() => {
    setHistory([]);
    setError("");
    let live = true;
    const read = async () => {
      if (busy.current || document.hidden) return;
      busy.current = true;
      const reply = await stats(source.name);
      busy.current = false;
      if (!live) return;
      if (!reply.ok || !reply.stats)
        return setError(reply.error ?? "No statistics were returned.");
      setError("");
      const reading = { at: Date.now(), sample: reply.stats };
      // The server shares one reading among tabs for two seconds; keep each once.
      setHistory((h) =>
        JSON.stringify(h.at(-1)?.sample) === JSON.stringify(reading.sample)
          ? h
          : [...h, reading].slice(-HISTORY),
      );
    };
    void read();
    const timer = setInterval(read, INTERVAL_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [source.name]);
  const sample = history.at(-1)?.sample;
  return (
    <section className="monitor" aria-label={`Statistics of ${source.name}`}>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {!sample && !error && <p className="quiet">Reading statistics…</p>}
      {sample?.provider === "postgresql" && (
        <Postgres sample={sample} history={history} />
      )}
      {sample?.provider === "redis" && (
        <Redis sample={sample} history={history} />
      )}
      {sample && (
        <p className="quiet">
          These are the server's own counters since its statistics were last
          reset. The host's CPU, memory and disk are not visible to a database
          connection.
        </p>
      )}
    </section>
  );
}
