export type Column = { name: string; data_type: string; nullable: boolean };
export type Table = {
  name: string;
  namespace?: string;
  columns: Column[];
  primary_key: string[];
  storage: "Durable" | "MemoryOnly";
};
export type Cell = {
  kind: string;
  text: string;
  raw: string;
  deferred?: boolean;
};
export type Result = {
  ok: boolean;
  error?: string;
  error_code?: string;
  unknown_outcome?: boolean;
  request_id: string;
  elapsed_ms: number;
  kind: string;
  data_raw?: string;
  tables?: Table[];
  columns?: string[];
  rows?: Cell[][];
  affected?: string;
  raw?: string;
  found?: boolean;
};
export type Action =
  | { action: "native"; operation: string; transaction?: string }
  | { action: "catalog" }
  | {
      action: "browse";
      table: string;
      page: number;
      page_size: number;
      sort: string | null;
      descending: boolean;
      transaction?: string;
    }
  | { action: "sql"; query: string; parameters: string; transaction?: string }
  | { action: "outcome"; id: string }
  | { action: "schema_pull" }
  | { action: "schema_diff"; source: string; prune: boolean }
  | {
      action: "schema_push";
      source: string;
      prune: boolean;
      accept_data_loss: boolean;
    };
export const quote = (name: string) => `"${name.replaceAll('"', '""')}"`;
export const quoteTable = (name: string) =>
  name.split(".").map(quote).join(".");
export function tableQuery(table?: Table) {
  if (!table) return "SELECT 1;";
  const columns = table.columns.map((column) => quote(column.name)).join(", ");
  return `SELECT ${columns || "*"}\nFROM ${quoteTable(table.name)}\nLIMIT 25;`;
}
