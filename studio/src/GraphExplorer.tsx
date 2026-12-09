import { useEffect, useId, useMemo, useState } from "react";
import {
  Braces,
  ChevronDown,
  ChevronRight,
  Copy,
  CircleHelp,
  CirclePlay,
  Database,
  GitFork,
  LoaderCircle,
  Minus,
  Plus,
  Search,
  X,
} from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Input } from "@ui-sdk/react/input";
import {
  SegmentedControl,
  SegmentedControlIndicator,
  SegmentedControlItem,
} from "@ui-sdk/react/segmented-control";
import { request } from "./api";
import { highlightSql, highlightClient, type Token } from "./highlight";
import { Select } from "./Select";
import type { Cell, GraphEdge, GraphNode, Reply, Table } from "./types";
import "./graph-explorer.css";

export type GraphData = {
  nodes: GraphNode[];
  edges: GraphEdge[];
  partial: boolean;
};
type PositionedNode = GraphNode & { identity: string; x: number; y: number };
const stringify = (value: unknown) => JSON.stringify(value) ?? "";
export function graphIdentity(table: string, key: unknown[]): string {
  return stringify([table, key]);
}
export function graphLayout(data: GraphData) {
  const unique = new Map<string, PositionedNode>();
  for (const node of data.nodes.slice(0, 200)) {
    const identity = graphIdentity(node.table, node.key);
    if (!unique.has(identity))
      unique.set(identity, { ...node, identity, x: 0, y: 0 });
  }
  const nodes = [...unique.values()];
  const edges = data.edges
    .slice(0, 500)
    .filter(
      (edge) =>
        unique.has(graphIdentity(edge.from_table, edge.from)) &&
        unique.has(graphIdentity(edge.to_table, edge.to)),
    );
  const levels = new Map<string, number>();
  const neighbors = new Map<string, string[]>();
  for (const edge of edges) {
    const from = graphIdentity(edge.from_table, edge.from);
    const to = graphIdentity(edge.to_table, edge.to);
    neighbors.set(from, [...(neighbors.get(from) ?? []), to]);
    neighbors.set(to, [...(neighbors.get(to) ?? []), from]);
  }
  let component = 0;
  for (const node of nodes) {
    if (levels.has(node.identity)) continue;
    const queue: [string, number][] = [[node.identity, component]];
    levels.set(node.identity, component);
    for (let index = 0; index < queue.length; index++) {
      const [identity, level] = queue[index];
      for (const neighbor of neighbors.get(identity) ?? []) {
        if (!levels.has(neighbor)) {
          levels.set(neighbor, level + 1);
          queue.push([neighbor, level + 1]);
        }
      }
    }
    component = Math.max(...levels.values(), component) + 1;
  }
  const rows = new Map<number, number>();
  for (const node of nodes) {
    const level = levels.get(node.identity) ?? 0;
    const row = rows.get(level) ?? 0;
    node.x = 30 + level * 230;
    node.y = 44 + row * 98;
    rows.set(level, row + 1);
  }
  return {
    nodes,
    edges,
    lookup: unique,
    width: Math.max(500, 60 + (Math.max(...levels.values(), 0) + 1) * 230),
    height: Math.max(300, 60 + Math.max(...rows.values(), 1) * 98),
    partial: data.partial || data.nodes.length > 200 || data.edges.length > 500,
    omittedEdges: data.edges.slice(0, 500).length - edges.length,
  };
}
function nodeLabel(node: GraphNode): string {
  const name = node.row.name ?? node.row.title ?? node.row.label;
  const text = name ?? node.key.map((v) => String(v)).join(", ");
  return text.length > 30 ? `${text.slice(0, 29)}…` : text;
}
const keyOf = (table: Table, node: GraphNode): Record<string, Cell> =>
  Object.fromEntries(table.primary_key.map((c) => [c, node.row[c] ?? null]));

function Code({
  title,
  note,
  text,
  tokens,
  switcher,
}: {
  title: string;
  note: string;
  text: string;
  tokens: Token[];
  switcher?: React.ReactNode;
}) {
  return (
    <div className="ge-code">
      <div className="ge-code-heading">
        <strong>{title}</strong>
        {switcher}
        <span>{note}</span>
        <Button
          className="icon"
          aria-label={`Copy ${title}`}
          title="Copy"
          disabled={!text}
          onClick={() => void navigator.clipboard.writeText(text)}
        >
          <Copy size={14} />
        </Button>
      </div>
      <pre tabIndex={0} aria-label={title}>
        {tokens.map((token, index) =>
          token.cls ? (
            <span key={index} className={token.cls}>
              {token.text}
            </span>
          ) : (
            token.text
          ),
        )}
      </pre>
    </div>
  );
}

export function GraphExplorer({
  datasource,
  tables,
  initial,
  onOpen,
}: {
  datasource: string;
  tables: Table[];
  initial?: string;
  onOpen: (table: string) => void;
}) {
  const [tableName, setTableName] = useState(initial ?? tables[0]?.name ?? "");
  const [start, setStart] = useState("");
  const [hops, setHops] = useState(1);
  const [follow, setFollow] = useState("both");
  const [reply, setReply] = useState<Reply | null>(null);
  const [loading, setLoading] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [zoom, setZoom] = useState(1);
  const [showQueries, setShowQueries] = useState(true);
  const [language, setLanguage] = useState<"typescript" | "go">("typescript");
  const marker = useId().replaceAll(":", "");
  const table = tables.find((t) => t.name === tableName);
  const data: GraphData | null = reply?.ok
    ? {
        nodes: reply.nodes ?? [],
        edges: reply.edges ?? [],
        partial: !!reply.partial,
      }
    : null;
  const layout = useMemo(
    () => graphLayout(data ?? { nodes: [], edges: [], partial: false }),
    [reply],
  );
  const inspected = layout.nodes.find((node) => node.identity === selected);
  const inspectedTable = tables.find((t) => t.name === inspected?.table);
  useEffect(() => {
    if (!tables.some((t) => t.name === tableName))
      setTableName(tables[0]?.name ?? "");
  }, [tables, tableName]);

  async function explore(name: string, key?: Record<string, Cell>) {
    if (loading || !name) return;
    setLoading(true);
    setSelected(null);
    const next = await request({
      action: "graph",
      datasource,
      table: name,
      key,
      hops,
      outbound: follow !== "in",
      inbound: follow !== "out",
    });
    setLoading(false);
    setReply(next);
  }
  // Without a start key the table's first records start the graph.
  useEffect(() => {
    void explore(tableName);
  }, [datasource]);
  function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!table) return;
    const parts = start.trim()
      ? start.split(",").map((part) => part.trim())
      : [];
    if (parts.length && parts.length !== table.primary_key.length)
      return setReply({
        ok: false,
        error: `${table.name} is keyed by ${table.primary_key.join(", ") || "no primary key"}: give ${table.primary_key.length} value(s), comma-separated, or none.`,
      });
    void explore(
      table.name,
      parts.length
        ? Object.fromEntries(table.primary_key.map((c, i) => [c, parts[i]]))
        : undefined,
    );
  }

  return (
    <section className="graph-explorer" aria-label="Graph explorer">
      <header className="ge-heading">
        <div>
          <GitFork size={19} />
          <h1>Graph</h1>
        </div>
        <span>Records and the foreign keys between them</span>
      </header>
      <form className="ge-controls" onSubmit={submit}>
        <div className="ge-control">
          <span>Start table</span>
          <Select
            label="Start table"
            value={tableName}
            onChange={setTableName}
            options={tables.map((t) => ({ value: t.name, label: t.name }))}
            disabled={loading}
            searchable
          />
        </div>
        <label className="ge-key">
          <span>
            Start key{" "}
            <small>{table?.primary_key.join(", ") || "no primary key"}</small>
          </span>
          <Input
            aria-label="Graph start key"
            value={start}
            onChange={(event) => setStart(event.currentTarget.value)}
            placeholder="Empty starts from the first 25 records"
            spellCheck={false}
            disabled={loading}
          />
        </label>
        <div className="ge-control ge-hops">
          <span>Hops</span>
          <Select
            label="Graph hop count"
            value={String(hops)}
            onChange={(value) => setHops(Number(value))}
            options={[1, 2, 3].map((n) => ({
              value: String(n),
              label: String(n),
            }))}
            disabled={loading}
          />
        </div>
        <div className="ge-control">
          <span>Follow</span>
          <Select
            label="Graph direction"
            value={follow}
            onChange={setFollow}
            options={[
              { value: "both", label: "Both ways" },
              { value: "out", label: "References out" },
              { value: "in", label: "Referenced by" },
            ]}
            disabled={loading}
          />
        </div>
        <Button
          className="button primary compact"
          type="submit"
          disabled={loading || !table}
        >
          {loading ? (
            <LoaderCircle size={15} className="spin" />
          ) : (
            <CirclePlay size={15} />
          )}
          Explore
        </Button>
      </form>
      {reply && !reply.ok && (
        <div className="ge-warning" role="alert">
          <CircleHelp size={15} />
          {reply.error}
        </div>
      )}
      {layout.partial && (
        <div className="ge-warning" role="status">
          <CircleHelp size={15} />
          Partial graph. A view holds up to 200 records and 25 per relationship
          of one record; start from a key or lower the hops to see the rest.
        </div>
      )}
      <div className="ge-workspace">
        <div
          className="ge-canvas-scroll"
          aria-label="Graph topology"
          role="region"
          tabIndex={0}
        >
          {loading ? (
            <div className="ge-empty">
              <LoaderCircle size={26} className="spin" />
              <h2>Following foreign keys</h2>
              <p>Reading records and the rows they reference.</p>
            </div>
          ) : !layout.nodes.length ? (
            <div className="ge-empty">
              <Search size={29} />
              <h2>{data ? "No records here" : "Choose a starting table"}</h2>
              <p>
                {data
                  ? "The start table is empty, or no record has that key."
                  : "Pick a table, optionally a key, then explore."}
              </p>
            </div>
          ) : (
            <svg
              className="ge-diagram"
              width={layout.width * zoom}
              height={layout.height * zoom}
              viewBox={`0 0 ${layout.width} ${layout.height}`}
              role="group"
              aria-label={`${layout.nodes.length} records and ${layout.edges.length} references`}
            >
              <defs>
                <marker
                  id={`${marker}-arrow`}
                  markerWidth="8"
                  markerHeight="8"
                  refX="7"
                  refY="4"
                  orient="auto"
                >
                  <path d="M0,0 L8,4 L0,8 Z" />
                </marker>
              </defs>
              {layout.edges.map((edge) => {
                const from = layout.lookup.get(
                  graphIdentity(edge.from_table, edge.from),
                )!;
                const to = layout.lookup.get(
                  graphIdentity(edge.to_table, edge.to),
                )!;
                const same = from.identity === to.identity;
                const forward = to.x >= from.x;
                const x1 = forward ? from.x + 180 : from.x,
                  y1 = from.y + 32,
                  x2 = forward ? to.x : to.x + 180,
                  y2 = to.y + 32,
                  bend = forward ? 35 : -35;
                const path = same
                  ? `M${from.x + 130},${from.y} C${from.x + 210},${from.y - 45} ${from.x - 30},${from.y - 45} ${from.x + 45},${from.y}`
                  : `M${x1},${y1} C${x1 + bend},${y1} ${x2 - bend},${y2} ${x2},${y2}`;
                return (
                  <path
                    key={`${from.identity}>${to.identity}:${edge.label}`}
                    className="ge-edge"
                    d={path}
                    markerEnd={`url(#${marker}-arrow)`}
                  >
                    <title>{`${edge.from_table}.${edge.label} → ${edge.to_table}`}</title>
                  </path>
                );
              })}
              {layout.nodes.map((node) => (
                <g
                  key={node.identity}
                  transform={`translate(${node.x},${node.y})`}
                  className={`ge-node ${node.identity === selected ? "ge-node--selected" : ""}`}
                  role="button"
                  tabIndex={0}
                  aria-label={`Inspect ${node.table} ${stringify(node.key)}`}
                  onClick={() => setSelected(node.identity)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" || event.key === " ") {
                      event.preventDefault();
                      setSelected(node.identity);
                    }
                  }}
                >
                  <rect width="180" height="64" rx="6" />
                  <text className="ge-node-table" x="12" y="21">
                    {node.table.length > 23
                      ? `${node.table.slice(0, 22)}…`
                      : node.table}
                  </text>
                  <text className="ge-node-key" x="12" y="45">
                    {nodeLabel(node)}
                  </text>
                  <title>{`${node.table} · ${stringify(node.key)}`}</title>
                </g>
              ))}
            </svg>
          )}
        </div>
        {inspected && !loading && (
          <aside className="ge-inspector" aria-label="Graph record details">
            <div className="ge-inspector-heading">
              <span>
                <Braces size={15} />
                Record details
              </span>
              <Button
                className="icon"
                aria-label="Close graph record details"
                onClick={() => setSelected(null)}
              >
                <X size={16} />
              </Button>
            </div>
            <div className="ge-inspector-body">
              <h2>{inspected.table}</h2>
              {Object.entries(inspected.row).map(([name, value]) => (
                <div className="ge-field" key={name}>
                  <label>{name}</label>
                  <pre>{value === null ? "NULL" : value}</pre>
                </div>
              ))}
            </div>
            {inspectedTable && inspectedTable.primary_key.length > 0 && (
              <Button
                className="button compact ge-open-record"
                onClick={() => {
                  setTableName(inspected.table);
                  setStart(
                    inspectedTable.primary_key
                      .map((c) => inspected.row[c] ?? "")
                      .join(", "),
                  );
                  void explore(
                    inspected.table,
                    keyOf(inspectedTable, inspected),
                  );
                }}
              >
                <GitFork size={15} />
                Explore from this record
              </Button>
            )}
            <Button
              className="button compact ge-open-record"
              onClick={() => onOpen(inspected.table)}
            >
              <Database size={15} />
              Open table
            </Button>
          </aside>
        )}
      </div>
      {!!reply?.statements?.length && (
        <section className="ge-queries" aria-label="Query preview">
          <header>
            <Button
              className="ge-queries-toggle"
              aria-expanded={showQueries}
              onClick={() => setShowQueries(!showQueries)}
            >
              {showQueries ? (
                <ChevronDown size={14} />
              ) : (
                <ChevronRight size={14} />
              )}
              Query preview
            </Button>
            <span>one statement · {reply.elapsed_ms} ms</span>
          </header>
          {showQueries && (
            <div className="ge-queries-body">
              <Code
                title="SQL"
                note="Runs as shown in the SQL console"
                text={reply.statements[0]}
                tokens={highlightSql(reply.statements[0])}
              />
              <Code
                title="udb client"
                note={
                  reply.client
                    ? "reach walks edge models; relations are foreign keys"
                    : "No model of the schema is stored in this table"
                }
                text={reply.client?.[language] ?? ""}
                tokens={highlightClient(reply.client?.[language] ?? "")}
                switcher={
                  <SegmentedControl
                    aria-label="Client language"
                    className="dt-density"
                    value={language}
                    onValueChange={(value) => {
                      if (value === "typescript" || value === "go")
                        setLanguage(value);
                    }}
                  >
                    <SegmentedControlIndicator />
                    <SegmentedControlItem value="typescript">
                      TypeScript
                    </SegmentedControlItem>
                    <SegmentedControlItem value="go">Go</SegmentedControlItem>
                  </SegmentedControl>
                }
              />
            </div>
          )}
        </section>
      )}
      <footer className="ge-footer">
        <span>
          {layout.nodes.length} records · {layout.edges.length} references
        </span>
        <span className="ge-limit-note">Bounded view · up to 3 hops</span>
        <div className="ge-zoom">
          <Button
            className="icon"
            aria-label="Zoom graph out"
            onClick={() => setZoom((value) => Math.max(0.5, value - 0.25))}
            disabled={zoom <= 0.5}
          >
            <Minus size={14} />
          </Button>
          <span>{Math.round(zoom * 100)}%</span>
          <Button
            className="icon"
            aria-label="Zoom graph in"
            onClick={() => setZoom((value) => Math.min(1.75, value + 0.25))}
            disabled={zoom >= 1.75}
          >
            <Plus size={14} />
          </Button>
        </div>
      </footer>
    </section>
  );
}
