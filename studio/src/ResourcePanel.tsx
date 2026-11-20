import { useState } from "react";
import {
  Activity,
  Cpu,
  Database,
  HardDrive,
  MemoryStick,
  Network,
} from "lucide-react";
import "./resource-panel.css";

type Counter = number | string;
export interface CollectionUsage {
  table: string;
  storage: string;
  records: Counter;
  base_bytes: Counter;
  json_bytes: Counter;
  ordered_index_bytes: Counter;
  json_index_bytes: Counter;
  search_index_bytes: Counter;
  adjacency_bytes: Counter;
}
export interface ResourceSample {
  sampled_unix_ms: Counter;
  cpu_percent: number | null;
  logical_cores: Counter | null;
  rss_bytes: Counter | null;
  system_total_bytes: Counter | null;
  system_available_bytes: Counter | null;
  admission_limit_bytes: Counter;
  disk_total_bytes: Counter | null;
  disk_available_bytes: Counter | null;
  database_bytes: Counter | null;
  wal_bytes: Counter | null;
  checkpoint_bytes: Counter | null;
  active_connections: Counter;
  max_connections: Counter;
  active_transactions: Counter;
  collections: CollectionUsage[];
  operations: Record<
    string,
    { requests: Counter; errors: Counter; elapsed_micros: Counter }
  >;
}

export function exactCounter(value: Counter | null | undefined): bigint | null {
  if (
    value == null ||
    (typeof value === "string" && !/^\d+$/.test(value)) ||
    (typeof value === "number" && !Number.isSafeInteger(value))
  )
    return null;
  try {
    const parsed = BigInt(value);
    return parsed >= 0n ? parsed : null;
  } catch {
    return null;
  }
}
export function formatCount(value: Counter | null | undefined): string {
  return exactCounter(value)?.toLocaleString("en-US") ?? "Unavailable";
}
function decimal(value: bigint, divisor: bigint): string {
  const scaled = (value * 100n + divisor / 2n) / divisor;
  const fraction = (scaled % 100n)
    .toString()
    .padStart(2, "0")
    .replace(/0+$/, "");
  return `${scaled / 100n}${fraction ? `.${fraction}` : ""}`;
}
export function formatBytes(value: Counter | null | undefined): string {
  const bytes = exactCounter(value);
  if (bytes === null) return "Unavailable";
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
  let unit = 0;
  let divisor = 1n;
  while (unit < units.length - 1 && bytes >= divisor * 1024n) {
    divisor *= 1024n;
    unit++;
  }
  return `${decimal(bytes, divisor)} ${units[unit]}`;
}
export function formatMicros(value: Counter | null | undefined): string {
  const micros = exactCounter(value);
  if (micros === null) return "Unavailable";
  if (micros < 1000n) return `${micros} µs`;
  if (micros < 1_000_000n) return `${decimal(micros, 1000n)} ms`;
  return `${decimal(micros, 1_000_000n)} s`;
}
export function usageRatio(
  used: Counter | null | undefined,
  capacity: Counter | null | undefined,
): number | null {
  const amount = exactCounter(used);
  const total = exactCounter(capacity);
  if (amount === null || total === null || total === 0n) return null;
  return Number(((amount > total ? total : amount) * 10_000n) / total) / 10_000;
}
export function collectionBytes(collection: CollectionUsage): bigint | null {
  const fields = [
    collection.base_bytes,
    collection.json_bytes,
    collection.ordered_index_bytes,
    collection.json_index_bytes,
    collection.search_index_bytes,
    collection.adjacency_bytes,
  ];
  let total = 0n;
  for (const field of fields) {
    const bytes = exactCounter(field);
    if (bytes === null) return null;
    total += bytes;
  }
  return total;
}

function percent(value: number | null | undefined): string {
  return value != null && Number.isFinite(value) && value >= 0
    ? `${value.toFixed(1)}%`
    : "Warming / unavailable";
}
function chartValue(value: Counter | null | undefined): number | null {
  const exact = exactCounter(value);
  if (exact === null) return null;
  const result = Number(exact);
  return Number.isFinite(result) ? result : null;
}
function Sparkline({
  values,
  label,
}: {
  values: (number | null)[];
  label: string;
}) {
  const samples = values.slice(-150);
  const valid = samples.filter(
    (value): value is number =>
      value !== null && Number.isFinite(value) && value >= 0,
  );
  if (valid.length < 2)
    return <div className="rp-chart-empty">Collecting trend samples…</div>;
  const maximum = Math.max(...valid, 1);
  const segments: string[][] = [[]];
  samples.forEach((value, index) => {
    if (value === null || !Number.isFinite(value) || value < 0) {
      if (segments.at(-1)?.length) segments.push([]);
      return;
    }
    segments
      .at(-1)!
      .push(
        `${((index / Math.max(samples.length - 1, 1)) * 216 + 2).toFixed(2)},${(40 - (Math.max(0, value) / maximum) * 36).toFixed(2)}`,
      );
  });
  return (
    <svg
      className="rp-sparkline"
      viewBox="0 0 220 44"
      role="img"
      aria-label={label}
      preserveAspectRatio="none"
    >
      <line x1="0" y1="41" x2="220" y2="41" className="rp-sparkline-baseline" />
      {segments
        .filter((segment) => segment.length > 1)
        .map((segment, index) => (
          <polyline key={index} points={segment.join(" ")} />
        ))}
    </svg>
  );
}
function Meter({ ratio, label }: { ratio: number | null; label: string }) {
  return ratio === null ? (
    <span className="rp-meter-unavailable">Unavailable</span>
  ) : (
    <meter
      className="rp-meter"
      min="0"
      max="1"
      value={ratio}
      aria-label={label}
    />
  );
}

/** `backup-YYYYMMDD-HHMMSS` in UTC: a simple name the server accepts as a file name. */
function defaultBackupName() {
  const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
  return `backup-${stamp.replace("T", "-")}`;
}

export function ResourcePanel({
  sample,
  history,
  compact = false,
  heading = true,
  onCheckpoint,
  onBackup,
}: {
  sample: ResourceSample | null;
  history: ResourceSample[];
  compact?: boolean;
  heading?: boolean;
  /** Administrators only; the server authorizes the request again. */
  onCheckpoint?: () => Promise<unknown>;
  /** Administrators only. The name is a file name inside the server's backup root. */
  onBackup?: (destination: string) => Promise<unknown>;
}) {
  const [checkpoint, setCheckpoint] = useState("");
  const [backupName, setBackupName] = useState(defaultBackupName);
  const [backup, setBackup] = useState("");
  if (!sample)
    return (
      <section
        className={`resource-panel ${compact ? "resource-panel--compact" : ""}`}
        aria-label="Server resources"
      >
        <p className="rp-empty">
          <Activity size={15} />
          {compact
            ? "Telemetry unavailable"
            : "Waiting for authorized server telemetry. Resource data requires administrator access."}
        </p>
      </section>
    );
  const connectionRatio = usageRatio(
    sample.active_connections,
    sample.max_connections,
  );
  const rssRatio = usageRatio(sample.rss_bytes, sample.system_total_bytes);
  if (compact)
    return (
      <section
        className="resource-panel resource-panel--compact"
        aria-label="Server resources"
      >
        <div className="rp-mini-row">
          <Network size={13} />
          <span>Connections</span>
          <strong>
            {formatCount(sample.active_connections)} /{" "}
            {formatCount(sample.max_connections)}
          </strong>
        </div>
        <Meter ratio={connectionRatio} label="Connection capacity" />
        <div className="rp-mini-row">
          <Cpu size={13} />
          <span>Server CPU</span>
          <strong>{percent(sample.cpu_percent)}</strong>
        </div>
        <div className="rp-mini-row">
          <MemoryStick size={13} />
          <span>Server RSS</span>
          <strong>{formatBytes(sample.rss_bytes)}</strong>
        </div>
        <div className="rp-mini-row">
          <HardDrive size={13} />
          <span>Database</span>
          <strong>{formatBytes(sample.database_bytes)}</strong>
        </div>
        <div className="rp-mini-caption">Measured on database host</div>
      </section>
    );

  const collections = sample.collections ?? [];
  const totals = collections.reduce(
    (sum, collection) => {
      const bytes = collectionBytes(collection);
      const group = collection.storage === "MemoryOnly" ? "memory" : "durable";
      sum[group] =
        sum[group] === null || bytes === null ? null : sum[group] + bytes;
      return sum;
    },
    { memory: 0n as bigint | null, durable: 0n as bigint | null },
  );
  const sampled = exactCounter(sample.sampled_unix_ms);
  const timestamp =
    sampled !== null && sampled <= BigInt(Number.MAX_SAFE_INTEGER)
      ? new Date(Number(sampled))
      : null;
  return (
    <section
      className="resource-panel resource-panel--dashboard"
      aria-label="Server resource dashboard"
    >
      {heading && (
        <header className="rp-heading">
          <div>
            <Activity size={19} />
            <h1>Overview</h1>
          </div>
          <span>
            {timestamp && Number.isFinite(timestamp.valueOf())
              ? `Sampled ${timestamp.toLocaleTimeString()}`
              : "Sample time unavailable"}
          </span>
        </header>
      )}
      <div className="rp-dashboard-scroll">
        <div className="rp-cards">
          <article className="rp-card">
            <h2>
              <Cpu size={16} />
              Server CPU
            </h2>
            <div className="rp-card-value">{percent(sample.cpu_percent)}</div>
            <p>
              {formatCount(sample.logical_cores)} logical cores · one core =
              100%
            </p>
            <Sparkline
              values={history.map((item) => item.cpu_percent)}
              label="Server CPU trend over the retained five-minute window"
            />
          </article>
          <article className="rp-card">
            <h2>
              <MemoryStick size={16} />
              Process memory
            </h2>
            <div className="rp-card-value">{formatBytes(sample.rss_bytes)}</div>
            <p>Measured resident set (RSS)</p>
            <Sparkline
              values={history.map((item) => chartValue(item.rss_bytes))}
              label="Server RSS trend over the retained five-minute window"
            />
            <Meter ratio={rssRatio} label="Server RSS relative to system RAM" />
          </article>
          <article className="rp-card">
            <h2>
              <Network size={16} />
              Connections
            </h2>
            <div className="rp-card-value">
              {formatCount(sample.active_connections)}
              <span> / {formatCount(sample.max_connections)}</span>
            </div>
            <p>
              {formatCount(sample.active_transactions)} active transactions in
              selected database
            </p>
            <Sparkline
              values={history.map((item) =>
                chartValue(item.active_connections),
              )}
              label="Active connection trend over the retained five-minute window"
            />
            <Meter
              ratio={connectionRatio}
              label="Active connections relative to server limit"
            />
          </article>
          <article className="rp-card">
            <h2>
              <Database size={16} />
              Database footprint
            </h2>
            <div className="rp-card-value">
              {formatBytes(sample.database_bytes)}
            </div>
            <p>Measured files in database directory</p>
            <Sparkline
              values={history.map((item) => chartValue(item.database_bytes))}
              label="Database file size trend over the retained five-minute window"
            />
          </article>
        </div>
        <div className="rp-capacity-grid">
          <article className="rp-section">
            <h2>RAM capacity</h2>
            <dl className="rp-facts">
              <div>
                <dt>System RAM</dt>
                <dd>{formatBytes(sample.system_total_bytes)}</dd>
              </div>
              <div>
                <dt>System available</dt>
                <dd>{formatBytes(sample.system_available_bytes)}</dd>
              </div>
              <div>
                <dt>Database RSS</dt>
                <dd>{formatBytes(sample.rss_bytes)}</dd>
              </div>
              <div>
                <dt>Selected database admission limit</dt>
                <dd>{formatBytes(sample.admission_limit_bytes)}</dd>
              </div>
            </dl>
            <p className="rp-note">
              The admission limit bounds the core's data estimate. It is
              separate from total RAM and process RSS.
            </p>
          </article>
          <article className="rp-section">
            <h2>Disk capacity</h2>
            <dl className="rp-facts">
              <div>
                <dt>Filesystem capacity</dt>
                <dd>{formatBytes(sample.disk_total_bytes)}</dd>
              </div>
              <div>
                <dt>Filesystem free</dt>
                <dd>{formatBytes(sample.disk_available_bytes)}</dd>
              </div>
              <div>
                <dt>WAL files</dt>
                <dd>{formatBytes(sample.wal_bytes)}</dd>
              </div>
              <div>
                <dt>Checkpoint files</dt>
                <dd>{formatBytes(sample.checkpoint_bytes)}</dd>
              </div>
            </dl>
            <p className="rp-note">
              Shared WAL and checkpoint files are measured separately from
              collection estimates.
            </p>
            {onCheckpoint && (
              <p className="rp-action">
                <button
                  type="button"
                  className="button compact"
                  disabled={checkpoint === "Checkpointing…"}
                  onClick={() => {
                    setCheckpoint("Checkpointing…");
                    onCheckpoint().then(
                      () => setCheckpoint("Checkpoint complete"),
                      (error) => setCheckpoint(String(error)),
                    );
                  }}
                >
                  Checkpoint now
                </button>
                <span role="status">{checkpoint}</span>
              </p>
            )}
            {onBackup && (
              <form
                className="rp-action"
                onSubmit={(event) => {
                  event.preventDefault();
                  setBackup("Backing up…");
                  onBackup(backupName).then(
                    () =>
                      setBackup(`Backup ${backupName} written and verified`),
                    (error) => setBackup(String(error)),
                  );
                }}
              >
                <label className="input-group">
                  <input
                    aria-label="Backup name"
                    value={backupName}
                    required
                    maxLength={128}
                    pattern="[A-Za-z0-9._\-]+"
                    title="Letters, digits, dot, dash and underscore"
                    onChange={(event) => setBackupName(event.target.value)}
                  />
                </label>
                <button
                  type="submit"
                  className="button compact"
                  disabled={backup === "Backing up…"}
                >
                  Back up now
                </button>
                <span role="status">{backup}</span>
              </form>
            )}
          </article>
        </div>
        <article className="rp-section">
          <div className="rp-section-heading">
            <h2>Collection memory composition</h2>
            <span className="rp-estimate-badge">Estimated bytes</span>
          </div>
          <p className="rp-note">
            Current record payloads and derived index structures. These columns
            are disjoint estimates, not an allocation of measured RSS.
            Snapshots, allocator overhead, and shared structures remain outside
            this breakdown.
          </p>
          <div className="rp-storage-totals">
            <span>
              Memory-only{" "}
              <strong>{formatBytes(totals.memory?.toString())}</strong>
            </span>
            <span>
              Durable <strong>{formatBytes(totals.durable?.toString())}</strong>
            </span>
            <span>
              Total estimate{" "}
              <strong>
                {formatBytes(
                  totals.memory === null || totals.durable === null
                    ? null
                    : (totals.memory + totals.durable).toString(),
                )}
              </strong>
            </span>
          </div>
          <div className="rp-table-scroll">
            <table className="rp-table">
              <thead>
                <tr>
                  <th>Collection</th>
                  <th>Storage</th>
                  <th>Records</th>
                  <th>Base payload</th>
                  <th>JSON payload</th>
                  <th>Ordered indexes</th>
                  <th>JSON indexes</th>
                  <th>Full-text</th>
                  <th>Adjacency</th>
                  <th>Total estimate</th>
                </tr>
              </thead>
              <tbody>
                {collections.length ? (
                  collections.map((collection) => (
                    <tr key={collection.table}>
                      <th scope="row">{collection.table}</th>
                      <td>
                        {collection.storage === "MemoryOnly"
                          ? "Memory only"
                          : "Durable"}
                      </td>
                      <td>{formatCount(collection.records)}</td>
                      <td>{formatBytes(collection.base_bytes)}</td>
                      <td>{formatBytes(collection.json_bytes)}</td>
                      <td>{formatBytes(collection.ordered_index_bytes)}</td>
                      <td>{formatBytes(collection.json_index_bytes)}</td>
                      <td>{formatBytes(collection.search_index_bytes)}</td>
                      <td>{formatBytes(collection.adjacency_bytes)}</td>
                      <td>
                        {formatBytes(collectionBytes(collection)?.toString())}
                      </td>
                    </tr>
                  ))
                ) : (
                  <tr>
                    <td colSpan={10} className="rp-table-empty">
                      No collection estimates available.
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </article>
        <article className="rp-section">
          <h2>Operation totals</h2>
          <p className="rp-note">
            Elapsed request time is not CPU attribution. SQL totals may include
            work across several data models.
          </p>
          <div className="rp-table-scroll">
            <table className="rp-table">
              <thead>
                <tr>
                  <th>Operation family</th>
                  <th>Requests</th>
                  <th>Errors</th>
                  <th>Elapsed time</th>
                </tr>
              </thead>
              <tbody>
                {Object.keys(sample.operations ?? {}).length ? (
                  Object.entries(sample.operations)
                    .sort(([a], [b]) => a.localeCompare(b))
                    .map(([family, operation]) => (
                      <tr key={family}>
                        <th scope="row">{family}</th>
                        <td>{formatCount(operation.requests)}</td>
                        <td>{formatCount(operation.errors)}</td>
                        <td>{formatMicros(operation.elapsed_micros)}</td>
                      </tr>
                    ))
                ) : (
                  <tr>
                    <td colSpan={4} className="rp-table-empty">
                      No operation totals available.
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </article>
        <p className="rp-bottom-note">
          Measurements come from the database host. Missing values remain
          unavailable; the first CPU sample may need to warm up. History stays
          in browser memory.
        </p>
      </div>
    </section>
  );
}
