import { useEffect, useMemo, useRef, useState } from "react";
import { Maximize, Minus, Plus, RotateCcw } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import type { NativeTable } from "./types";
import {
  BOX_WIDTH,
  HEADER,
  ROW,
  erdLayout,
  erdLinks,
  loadPositions,
  savePositions,
  typeLabel,
  type Positions,
} from "./erd-layout";
import "./erd.css";

type View = { x: number; y: number; w: number; h: number };
type Drag = {
  node?: string;
  startX: number;
  startY: number;
  originX: number;
  originY: number;
  moved: boolean;
};
const PAD = 40;

export function Erd({
  tables,
  storageKey,
  onOpen,
}: {
  tables: NativeTable[];
  storageKey: string;
  onOpen: (table: string) => void;
}) {
  const [moved, setMoved] = useState<Positions>(() =>
    loadPositions(localStorage, storageKey),
  );
  const nodes = useMemo(
    () =>
      erdLayout(tables).map((node) => ({
        ...node,
        ...(moved[node.name] ?? {}),
      })),
    [tables, moved],
  );
  const links = useMemo(() => erdLinks(tables), [tables]);
  const fit = (): View => {
    if (!nodes.length) return { x: 0, y: 0, w: 800, h: 500 };
    const right = Math.max(...nodes.map((node) => node.x + node.width));
    const bottom = Math.max(...nodes.map((node) => node.y + node.height));
    const left = Math.min(...nodes.map((node) => node.x));
    const top = Math.min(...nodes.map((node) => node.y));
    return {
      x: left - PAD,
      y: top - PAD,
      w: Math.max(700, right - left + PAD * 2),
      h: Math.max(420, bottom - top + PAD * 2),
    };
  };
  const [view, setView] = useState<View>(fit);
  const svg = useRef<SVGSVGElement>(null);
  const drag = useRef<Drag | null>(null);
  useEffect(() => {
    setMoved(loadPositions(localStorage, storageKey));
  }, [storageKey]);
  useEffect(() => {
    setView(fit());
    // Refit only when the set of collections changes, not on every drag.
  }, [tables.map((table) => table.name).join("|")]);

  const scale = () => {
    const box = svg.current?.getBoundingClientRect();
    return box?.width ? Math.max(view.w / box.width, view.h / box.height) : 1;
  };
  const zoom = (factor: number) =>
    setView((old) => {
      const w = Math.min(20000, Math.max(300, old.w * factor));
      const h = (old.h * w) / old.w;
      return { x: old.x + (old.w - w) / 2, y: old.y + (old.h - h) / 2, w, h };
    });
  const by = new Map(nodes.map((node) => [node.name, node]));
  const columnsOf = new Map(tables.map((table) => [table.name, table]));
  const rowY = (table: string, columns: string[]) => {
    const node = by.get(table)!;
    const index = columnsOf
      .get(table)!
      .columns.findIndex((column) => column.name === columns[0]);
    return index < 0
      ? node.y + HEADER / 2
      : node.y + HEADER + (index + 0.5) * ROW;
  };

  return (
    <div className="erd">
      <div className="erd-toolbar" role="toolbar" aria-label="Diagram controls">
        <span>
          {tables.filter((t) => t.kind !== "enum").length} tables ·{" "}
          {links.filter((l) => l.kind !== "enum").length} relationships
        </span>
        <Button
          className="icon bordered"
          aria-label="Zoom in"
          title="Zoom in"
          onClick={() => zoom(0.8)}
        >
          <Plus size={15} />
        </Button>
        <Button
          className="icon bordered"
          aria-label="Zoom out"
          title="Zoom out"
          onClick={() => zoom(1.25)}
        >
          <Minus size={15} />
        </Button>
        <Button
          className="icon bordered"
          aria-label="Fit diagram"
          title="Fit diagram"
          onClick={() => setView(fit())}
        >
          <Maximize size={15} />
        </Button>
        <Button
          className="icon bordered"
          aria-label="Reset layout"
          title="Reset layout"
          disabled={!Object.keys(moved).length}
          onClick={() => {
            setMoved({});
            savePositions(localStorage, storageKey, {});
          }}
        >
          <RotateCcw size={15} />
        </Button>
      </div>
      {!tables.length ? (
        <p className="erd-empty">No collections in this namespace yet.</p>
      ) : (
        <svg
          ref={svg}
          className="erd-canvas"
          role="group"
          aria-label="Entity relationship diagram"
          viewBox={`${view.x} ${view.y} ${view.w} ${view.h}`}
          onWheel={(event) => zoom(event.deltaY > 0 ? 1.1 : 0.9)}
          onPointerDown={(event) => {
            const node = (event.target as Element)
              .closest("[data-erd-node]")
              ?.getAttribute("data-erd-node");
            const origin = node ? by.get(node)! : view;
            drag.current = {
              node: node ?? undefined,
              startX: event.clientX,
              startY: event.clientY,
              originX: origin.x,
              originY: origin.y,
              moved: false,
            };
            event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerMove={(event) => {
            const current = drag.current;
            if (!current) return;
            const dx = (event.clientX - current.startX) * scale();
            const dy = (event.clientY - current.startY) * scale();
            if (Math.abs(dx) + Math.abs(dy) > 3 * scale()) current.moved = true;
            if (!current.moved) return;
            if (current.node)
              setMoved((old) => ({
                ...old,
                [current.node!]: {
                  x: current.originX + dx,
                  y: current.originY + dy,
                },
              }));
            else
              setView((old) => ({
                ...old,
                x: current.originX - dx,
                y: current.originY - dy,
              }));
          }}
          onPointerUp={() => {
            const current = drag.current;
            drag.current = null;
            if (!current) return;
            if (current.node && !current.moved) {
              if (columnsOf.get(current.node)?.kind !== "enum")
                onOpen(current.node);
            } else if (current.node)
              savePositions(localStorage, storageKey, moved);
          }}
        >
          {links.map((link, index) => {
            const from = by.get(link.from)!;
            const to = by.get(link.to)!;
            const y1 = rowY(link.from, link.fromColumns);
            const y2 = rowY(link.to, link.toColumns);
            // Leave each box on the side facing the other; a self-reference loops on the right.
            const same = Math.abs(from.x - to.x) < BOX_WIDTH / 2;
            const d1 = same || to.x > from.x ? 1 : -1;
            const d2 = same ? 1 : -d1;
            const x1 = d1 > 0 ? from.x + from.width : from.x;
            const x2 = d2 > 0 ? to.x + to.width : to.x;
            const bend = same ? 70 : Math.max(40, Math.abs(x2 - x1) / 2);
            return (
              <g key={index} className={`erd-link ${link.kind}`}>
                <title>
                  {`${link.from} (${link.fromColumns.join(", ")}) → ${link.to} (${link.toColumns.join(", ")})`}
                </title>
                <path
                  d={`M${x1 + d1 * 12},${y1} C${x1 + d1 * bend},${y1} ${x2 + d2 * bend},${y2} ${x2 + d2 * 10},${y2}`}
                />
                {/* Crow's foot on the many side, a bar on the one side. */}
                {link.kind !== "enum" && (
                  <>
                    <path
                      d={`M${x1 + d1 * 12},${y1} L${x1},${y1 - 6} M${x1 + d1 * 12},${y1} L${x1},${y1} M${x1 + d1 * 12},${y1} L${x1},${y1 + 6}`}
                    />
                    <path
                      d={`M${x2},${y2} L${x2 + d2 * 10},${y2} M${x2 + d2 * 7},${y2 - 6} L${x2 + d2 * 7},${y2 + 6}`}
                    />
                  </>
                )}
              </g>
            );
          })}
          {nodes.map((node) => {
            const table = columnsOf.get(node.name)!;
            const foreign = new Set(
              links
                .filter(
                  (link) => link.from === node.name && link.kind !== "enum",
                )
                .flatMap((link) => link.fromColumns),
            );
            return (
              <g
                key={node.name}
                className={`erd-node${table.edge ? " edge" : ""}${table.kind === "enum" ? " enum" : ""}`}
                data-erd-node={node.name}
                transform={`translate(${node.x},${node.y})`}
                tabIndex={0}
                role="button"
                aria-label={
                  table.kind === "enum"
                    ? `Enum ${node.name}: ${table.columns.map((c) => c.name).join(", ")}`
                    : `Open ${node.name}, ${table.columns.length} columns`
                }
                onKeyDown={(event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    if (table.kind !== "enum") onOpen(node.name);
                  }
                }}
              >
                <rect
                  className="erd-box"
                  width={node.width}
                  height={node.height}
                  rx={6}
                />
                <path className="erd-head" d={`M0,${HEADER} H${node.width}`} />
                <text className="erd-title" x={12} y={20}>
                  {node.name}
                </text>
                {(table.edge || table.kind === "enum") && (
                  <text className="erd-tag" x={node.width - 12} y={20}>
                    {table.kind === "enum" ? "enum" : "edge"}
                  </text>
                )}
                {table.columns.map((column, index) => {
                  const primary = table.primary_key.includes(column.name);
                  return (
                    <g
                      key={column.name}
                      transform={`translate(0,${HEADER + index * ROW})`}
                    >
                      <text
                        className={`erd-column${primary ? " primary" : ""}`}
                        x={12}
                        y={15}
                      >
                        {primary ? "◆ " : foreign.has(column.name) ? "◇ " : ""}
                        {column.name}
                      </text>
                      <text className="erd-type" x={node.width - 12} y={15}>
                        {typeLabel(column.data_type)}
                        {column.nullable ? "?" : ""}
                      </text>
                    </g>
                  );
                })}
              </g>
            );
          })}
        </svg>
      )}
      <p className="erd-legend">
        ◆ primary key · ◇ foreign key · three-pronged end = many, bar = one ·
        dashed box = enum and its values · drag a box to move it, drag the
        background to pan, click a box to open it
      </p>
    </div>
  );
}
