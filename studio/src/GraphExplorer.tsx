import { useEffect, useId, useMemo, useState } from "react";
import {
  ArrowDownLeft,
  Braces,
  Check,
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
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import { Input } from "@ui-sdk/react/input";
import { Select } from "./Select";
import { stringify as losslessStringify } from "lossless-json";
import "./graph-explorer.css";

type TaggedValue = unknown;
export interface GraphTable {
  name: string;
  storage?: string;
  primary_key?: string[];
  columns?: { name: string; data_type: unknown; nullable: boolean }[];
  edge?: {
    from_table: string;
    to_table: string;
    from_columns: string[];
    to_columns: string[];
  } | null;
}
export interface GraphNode {
  table: string;
  key: TaggedValue[];
  row: Record<string, TaggedValue>;
}
export interface GraphEdge {
  table: string;
  key: TaggedValue[];
  from_table: string;
  from: TaggedValue[];
  to_table: string;
  to: TaggedValue[];
  row: Record<string, TaggedValue>;
}
export interface GraphData {
  nodes: GraphNode[];
  edges: GraphEdge[];
  partial: boolean;
}
export interface GraphExploreRequest {
  table: string;
  start: string;
  hops: number;
  inbound: boolean;
}

type PositionedNode = GraphNode & { identity: string; x: number; y: number };
function stringify(value: unknown, space?: number): string {
  return losslessStringify(value, undefined, space) ?? "";
}
export function graphIdentity(table: string, key: TaggedValue[]): string {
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
function valueText(value: unknown): string {
  if (value === "Null" || value === null) return "NULL";
  if (typeof value === "string") return value;
  if (
    typeof value === "object" &&
    value &&
    "Text" in value &&
    typeof value.Text === "string"
  )
    return value.Text;
  return stringify(value);
}
function nodeLabel(node: GraphNode): string {
  const name = node.row.name ?? node.row.title ?? node.row.label;
  const text =
    name === undefined ? node.key.map(valueText).join(", ") : valueText(name);
  return text.length > 30 ? `${text.slice(0, 29)}…` : text;
}

export function GraphExplorer({
  tables,
  data,
  loading,
  onExplore,
  onInspect,
}: {
  tables: GraphTable[];
  data: GraphData | null;
  loading: boolean;
  onExplore: (request: GraphExploreRequest) => void;
  onInspect: (table: string, key: string) => void;
}) {
  const edgeTables = tables.filter((table) => table.edge);
  const [edgeName, setEdgeName] = useState(edgeTables[0]?.name ?? "");
  const [start, setStart] = useState("[]");
  const [hops, setHops] = useState(1);
  const [inbound, setInbound] = useState(false);
  const [error, setError] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [zoom, setZoom] = useState(1);
  const marker = useId().replaceAll(":", "");
  const edgeTable = edgeTables.find((table) => table.name === edgeName);
  const layout = useMemo(
    () => graphLayout(data ?? { nodes: [], edges: [], partial: false }),
    [data],
  );
  const inspected = layout.nodes.find((node) => node.identity === selected);
  useEffect(() => {
    if (!edgeTables.some((table) => table.name === edgeName))
      setEdgeName(edgeTables[0]?.name ?? "");
  }, [tables, edgeName]);
  useEffect(() => {
    setSelected(null);
  }, [data]);

  function explore(event: React.FormEvent) {
    event.preventDefault();
    if (loading || !edgeTable) return;
    try {
      const value: unknown = JSON.parse(start);
      if (!Array.isArray(value) || !value.length)
        throw Error("Enter a non-empty tagged JSON key array.");
      setError("");
      setSelected(null);
      onExplore({ table: edgeName, start, hops, inbound });
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "Invalid key JSON");
    }
  }

  return (
    <section className="graph-explorer" aria-label="Graph explorer">
      <header className="ge-heading">
        <div>
          <GitFork size={19} />
          <h1>Graph</h1>
        </div>
        <span>Canonical records and typed edges</span>
      </header>
      {!edgeTables.length ? (
        <div className="ge-empty">
          <GitFork size={30} />
          <h2>No readable edge collections</h2>
          <p>
            Use New relationship above to add a graph edge between collections.
            Adjacency structures are maintained automatically by the core.
          </p>
        </div>
      ) : (
        <>
          <form className="ge-controls" onSubmit={explore}>
            <div className="ge-control">
              <span>Edge collection</span>
              <Select
                label="Edge collection"
                value={edgeName}
                onChange={setEdgeName}
                options={edgeTables.map((table) => ({
                  value: table.name,
                  label: table.name,
                }))}
                disabled={loading}
              />
            </div>
            <label className="ge-key">
              <span>
                Start key <small>Tagged JSON</small>
              </span>
              <Input
                aria-label="Graph start key"
                value={start}
                onChange={(event) => setStart(event.currentTarget.value)}
                placeholder={'[{"Text":"node-1"}]'}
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
                options={Array.from({ length: 8 }, (_, index) => ({
                  value: String(index + 1),
                  label: String(index + 1),
                }))}
                disabled={loading}
              />
            </div>
            <label className="ge-inbound">
              <Checkbox
                className="ui-checkbox"
                checked={inbound}
                onCheckedChange={(checked) => setInbound(checked === true)}
                disabled={loading}
              >
                <CheckboxIndicator>
                  <Check size={10} aria-hidden="true" />
                </CheckboxIndicator>
              </Checkbox>
              <ArrowDownLeft size={14} />
              Inbound
            </label>
            <Button
              className="button primary compact"
              type="submit"
              disabled={loading || !edgeTable}
            >
              {loading ? (
                <LoaderCircle size={15} className="spin" />
              ) : (
                <CirclePlay size={15} />
              )}
              Explore
            </Button>
          </form>
          {edgeTable?.edge && (
            <div className="ge-schema">
              <span>
                <Database size={13} />
                {edgeTable.edge.from_table} (
                {edgeTable.edge.from_columns.join(", ")})
              </span>
              <span>to</span>
              <span>
                <Database size={13} />
                {edgeTable.edge.to_table} (
                {edgeTable.edge.to_columns.join(", ")})
              </span>
              <span className="ge-adjacency">
                Automatic adjacency structures
              </span>
            </div>
          )}
          {error && (
            <div className="ge-warning" role="alert">
              <CircleHelp size={15} />
              {error}
            </div>
          )}
          {layout.partial && (
            <div className="ge-warning" role="status">
              <CircleHelp size={15} />
              Partial graph view. Display is bounded to 200 nodes and 500 edges.
              Narrow the start key or hop count to inspect another neighborhood.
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
                  <h2>Exploring authorized relationships</h2>
                  <p>Reading nodes and edges from one core snapshot.</p>
                </div>
              ) : !layout.nodes.length ? (
                <div className="ge-empty">
                  <Search size={29} />
                  <h2>
                    {data
                      ? "No visible nodes in this exploration"
                      : "Choose a starting record"}
                  </h2>
                  <p>
                    {data
                      ? "The requested neighborhood has no records visible to this session."
                      : "Enter its complete primary key as a tagged JSON array, then explore."}
                  </p>
                </div>
              ) : (
                <svg
                  className="ge-diagram"
                  width={layout.width * zoom}
                  height={layout.height * zoom}
                  viewBox={`0 0 ${layout.width} ${layout.height}`}
                  role="group"
                  aria-label={`${layout.nodes.length} authorized graph nodes and ${layout.edges.length} visible edges`}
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
                  {layout.edges.map((edge, index) => {
                    const from = layout.lookup.get(
                      graphIdentity(edge.from_table, edge.from),
                    )!;
                    const to = layout.lookup.get(
                      graphIdentity(edge.to_table, edge.to),
                    )!;
                    const same = from.identity === to.identity;
                    const x1 = from.x + 180,
                      y1 = from.y + 32,
                      x2 = to.x,
                      y2 = to.y + 32;
                    const path = same
                      ? `M${from.x + 130},${from.y} C${from.x + 210},${from.y - 45} ${from.x - 30},${from.y - 45} ${from.x + 45},${from.y}`
                      : `M${x1},${y1} C${x1 + 35},${y1} ${x2 - 35},${y2} ${x2},${y2}`;
                    return (
                      <path
                        key={`${graphIdentity(edge.table, edge.key)}-${index}`}
                        className="ge-edge"
                        d={path}
                        markerEnd={`url(#${marker}-arrow)`}
                      >
                        <title>{`${edge.table}: ${stringify(edge.key)}`}</title>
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
                  <label>Primary key</label>
                  <pre>{stringify(inspected.key, 2)}</pre>
                  {Object.entries(inspected.row).map(([name, value]) => (
                    <div className="ge-field" key={name}>
                      <label>{name}</label>
                      <pre>
                        {typeof value === "object"
                          ? stringify(value, 2)
                          : valueText(value)}
                      </pre>
                    </div>
                  ))}
                </div>
                <Button
                  className="button compact ge-open-record"
                  onClick={() =>
                    onInspect(inspected.table, stringify(inspected.key))
                  }
                >
                  <Database size={15} />
                  Open key–value record
                </Button>
              </aside>
            )}
          </div>
          <footer className="ge-footer">
            <span>
              {layout.nodes.length} nodes · {layout.edges.length} edges
              {layout.omittedEdges > 0
                ? ` · ${layout.omittedEdges} edges outside displayed bounds`
                : ""}
            </span>
            <span className="ge-limit-note">Bounded view · up to 8 hops</span>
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
        </>
      )}
    </section>
  );
}
