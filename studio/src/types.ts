export type Column = { name: string; data_type: string; nullable: boolean };
export type ForeignKey = {
  columns: string[];
  parent_table: string;
  parent_columns: string[];
};
/** A PostgreSQL table, or a Redis model: the hashes under one key prefix. */
export type Table = {
  name: string;
  /** A box of the diagram that is an enum and its values, not a table. */
  kind?: "enum";
  /** One of udb's own tables, such as the migration history. */
  system?: boolean;
  namespace?: string;
  /** The schema file's model stored here, when there is one. */
  model?: string | null;
  columns: Column[];
  primary_key: string[];
  foreign_keys?: ForeignKey[];
  storage: "Durable" | "MemoryOnly";
  /** Redis: seconds a row lives, from `@@ttl`. */
  ttl?: number | null;
  edge?: {
    from_table: string;
    to_table: string;
    from_columns: string[];
    to_columns: string[];
  } | null;
};
/** The shape the diagram draws. */
export type NativeTable = Table;
export type Source = {
  name: string;
  provider: "postgresql" | "redis";
  versions: number[];
  /** The environment variable that holds the URL. The URL itself never reaches the page. */
  url_env: string;
  configured: boolean;
  models: string[];
};
/** One value: null, or text as the server spells it. */
export type Cell = string | null;
/** A record of the graph: its table, primary key values and columns as text. */
export type GraphNode = {
  table: string;
  key: unknown[];
  row: Record<string, Cell>;
};
/** A foreign key between two records, from the row that holds it. */
export type GraphEdge = {
  from_table: string;
  from: unknown[];
  to_table: string;
  to: unknown[];
  label: string;
};
export type Reply = {
  ok: boolean;
  error?: string;
  request_id?: string;
  elapsed_ms?: number;
  kind?:
    | "Sources"
    | "Catalog"
    | "Rows"
    | "Done"
    | "Stats"
    | "Graph"
    | "Diagrams";
  diagrams?: { name: string; source: string }[];
  nodes?: GraphNode[];
  edges?: GraphEdge[];
  partial?: boolean;
  statements?: string[];
  /** The generated client's reading of the same graph; null without a model. */
  client?: { typescript: string; go: string } | null;
  sources?: Source[];
  tables?: Table[];
  enums?: { name: string; values: string[] }[];
  columns?: string[];
  rows?: Cell[][];
  more?: boolean;
  truncated?: boolean;
  note?: string | null;
  affected?: number;
  stats?: Sample;
};
export type TableSample = {
  schema: string;
  name: string;
  rows: number | null;
  bytes: number;
  inserts: number;
  updates: number;
  deletes: number;
};
export type PgSample = {
  provider: "postgresql";
  version: string;
  uptime_seconds: number;
  database: string;
  database_bytes: number;
  connections: {
    active: number;
    idle: number;
    idle_in_transaction: number;
    total: number;
    max: number;
  };
  longest_query_seconds: number | null;
  commits: number;
  rollbacks: number;
  blocks_read: number;
  blocks_hit: number;
  cache_hit_ratio: number | null;
  rows_returned: number;
  rows_fetched: number;
  rows_inserted: number;
  rows_updated: number;
  rows_deleted: number;
  deadlocks: number;
  temp_bytes: number;
  replicas: { name: string; state: string; lag_bytes: number | null }[];
  tables: TableSample[];
  statements:
    | {
        query: string;
        calls: number;
        total_ms: number;
        mean_ms: number;
        rows: number;
      }[]
    | null;
};
export type RedisSample = {
  provider: "redis";
  version: string;
  uptime_seconds: number;
  role: string;
  connected_clients: number;
  blocked_clients: number;
  used_memory_bytes: number;
  peak_memory_bytes: number;
  max_memory_bytes: number | null;
  ops_per_second: number;
  total_commands: number;
  keyspace_hits: number;
  keyspace_misses: number;
  hit_ratio: number | null;
  expired_keys: number;
  evicted_keys: number;
  cpu_seconds: number;
  keys: Record<string, number>;
};
export type Sample = PgSample | RedisSample;

export const quote = (name: string) => `"${name.replaceAll('"', '""')}"`;
export const quoteTable = (name: string) =>
  name.split(".").map(quote).join(".");
/** A value the server cut short for display; it cannot be sent back as the value. */
export const cut = (cell: Cell) =>
  cell !== null && /… \(\+\d+ characters\)$/.test(cell);
