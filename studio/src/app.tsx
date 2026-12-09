import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  Activity,
  Database,
  KeyRound,
  Network,
  Play,
  RefreshCw,
  Table2,
  TerminalSquare,
} from "lucide-react";
import { request } from "./api";
import { DataTable, type DataColumn } from "./DataTable";
import { Erd } from "./Erd";
import { LocalGate } from "./LocalGate";
import { Monitor } from "./Monitor";
import { SqlEditor } from "./SqlEditor";
import {
  quote,
  quoteTable,
  type Cell,
  type Reply,
  type Source,
  type Table,
} from "./types";
import "./studio.css";

type View = "data" | "console" | "monitor" | "diagram";
const PAGE_SIZES = [25, 50, 100];
const draftKey = (source: string) => `unified-studio.draft.${source}`;

function load(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function save(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* The draft lasts for this page only. */
  }
}

function columnsOf(names: string[]): DataColumn<Cell[]>[] {
  return names.map((name, i) => ({
    id: `${i}:${name}`,
    label: name,
    sortable: true,
    cell: (row) =>
      row[i] === null ? <span className="cell-null">null</span> : row[i],
  }));
}

function Rows({
  reply,
  label,
  storageKey,
  sort,
  descending,
  onSort,
}: {
  reply: Reply;
  label: string;
  storageKey: string;
  sort?: string | null;
  descending?: boolean;
  onSort?: (column: string) => void;
}) {
  const names = reply.columns ?? [];
  const columns = useMemo(() => columnsOf(names), [names.join("\u0000")]);
  return (
    <DataTable
      label={label}
      columns={
        onSort ? columns : columns.map((c) => ({ ...c, sortable: false }))
      }
      rows={reply.rows ?? []}
      rowKey={(_row, i) => String(i)}
      sort={
        sort === null || sort === undefined
          ? null
          : (columns.find((c) => c.label === sort)?.id ?? null)
      }
      descending={descending}
      onSort={
        onSort
          ? (id) => onSort(columns.find((c) => c.id === id)!.label)
          : undefined
      }
      storageKey={storageKey}
      rowNumbers
      empty={<p className="quiet">No rows.</p>}
    />
  );
}

function DataView({ source, table }: { source: Source; table: Table }) {
  const [page, setPage] = useState(0);
  const [pageSize, setPageSize] = useState(PAGE_SIZES[0]);
  const [sort, setSort] = useState<string | null>(null);
  const [descending, setDescending] = useState(false);
  const [reply, setReply] = useState<Reply | null>(null);
  const [turn, setTurn] = useState(0);
  const redis = source.provider === "redis";
  useEffect(() => {
    setPage(0);
    setSort(null);
    setDescending(false);
  }, [source.name, table.name]);
  useEffect(() => {
    let live = true;
    void request({
      action: "browse",
      datasource: source.name,
      table: table.name,
      page,
      page_size: pageSize,
      sort,
      descending,
    }).then((next) => live && setReply(next));
    return () => {
      live = false;
    };
  }, [source.name, table.name, page, pageSize, sort, descending, turn]);
  const onSort = (column: string) => {
    setPage(0);
    if (sort !== column) return (setSort(column), setDescending(false));
    if (!descending) return setDescending(true);
    setSort(null);
    setDescending(false);
  };
  return (
    <section className="pane" aria-label={`Rows of ${table.name}`}>
      <header className="pane-bar">
        <span className="quiet">
          {redis
            ? `Hashes under ${table.name}:`
            : `${table.columns.length} columns`}
          {table.primary_key.length > 0 &&
            ` · key ${table.primary_key.join(", ")}`}
          {table.ttl ? ` · rows live ${table.ttl}s` : ""}
          {table.storage === "MemoryOnly" ? " · unlogged" : ""}
        </span>
        <span className="spacer" />
        <button className="button" onClick={() => setTurn((t) => t + 1)}>
          <RefreshCw size={14} /> Reload
        </button>
      </header>
      {reply && !reply.ok && (
        <p className="error" role="alert">
          {reply.error}
        </p>
      )}
      {reply?.note && <p className="quiet">{reply.note}</p>}
      {reply?.ok && (
        <div className="grid-area">
          <Rows
            reply={reply}
            label={`Rows of ${table.name}`}
            storageKey={`${source.name}.${table.name}`}
            sort={sort}
            descending={descending}
            onSort={redis ? undefined : onSort}
          />
        </div>
      )}
      <footer className="pane-bar">
        <label className="quiet">
          Rows per page{" "}
          <select
            value={pageSize}
            onChange={(event) => (
              setPage(0),
              setPageSize(Number(event.currentTarget.value))
            )}
          >
            {PAGE_SIZES.map((size) => (
              <option key={size}>{size}</option>
            ))}
          </select>
        </label>
        <span className="spacer" />
        <span className="quiet">
          Page {page + 1}
          {reply?.elapsed_ms !== undefined ? ` · ${reply.elapsed_ms} ms` : ""}
        </span>
        <button
          className="button"
          disabled={page === 0}
          onClick={() => setPage(page - 1)}
        >
          Previous
        </button>
        <button
          className="button"
          disabled={!reply?.more}
          onClick={() => setPage(page + 1)}
        >
          Next
        </button>
      </footer>
    </section>
  );
}

function Console({
  source,
  tables,
  table,
  onChanged,
}: {
  source: Source;
  tables: Table[];
  table?: Table;
  onChanged: () => void;
}) {
  const redis = source.provider === "redis";
  const example = redis
    ? table
      ? `SCAN 0 MATCH ${table.name}:* COUNT 100`
      : "INFO keyspace"
    : table
      ? `SELECT ${table.columns.map((c) => quote(c.name)).join(", ") || "*"}\nFROM ${quoteTable(table.name)}\nLIMIT 25;`
      : "SELECT 1;";
  const [text, setText] = useState(
    () => load(draftKey(source.name)) ?? example,
  );
  const [reply, setReply] = useState<Reply | null>(null);
  const [running, setRunning] = useState(false);
  const latest = useRef(text);
  latest.current = text;
  const change = (value: string) => (
    setText(value),
    save(draftKey(source.name), value)
  );
  const run = useCallback(async () => {
    if (!latest.current.trim()) return;
    setRunning(true);
    const next = await request({
      action: "query",
      datasource: source.name,
      query: latest.current,
    });
    setRunning(false);
    setReply(next);
    // A statement may have made or dropped a table.
    if (next.ok && next.kind === "Done") onChanged();
  }, [source.name, onChanged]);
  return (
    <section className="pane" aria-label={`Console of ${source.name}`}>
      <div className="editor">
        {redis ? (
          <textarea
            aria-label="Redis command"
            spellCheck={false}
            value={text}
            onChange={(event) => change(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey))
                void run();
            }}
          />
        ) : (
          <SqlEditor
            value={text}
            onChange={change}
            onRun={() => void run()}
            tables={tables}
            selected={table?.name}
          />
        )}
      </div>
      <header className="pane-bar">
        <button
          className="button primary"
          disabled={running}
          onClick={() => void run()}
        >
          <Play size={14} /> {running ? "Running…" : "Run"}
        </button>
        <span className="quiet">
          {redis
            ? "One Redis command; quote arguments that hold spaces."
            : "SQL runs as written, in the datasource's database; writes are not undone."}{" "}
          Ctrl/⌘ + Enter runs it.
        </span>
        <span className="spacer" />
        <button className="button" onClick={() => change(example)}>
          Example
        </button>
      </header>
      {reply && !reply.ok && (
        <p className="error" role="alert">
          {reply.error}
        </p>
      )}
      {reply?.ok && reply.kind === "Done" && (
        <p className="quiet">
          Done · {reply.affected} rows affected · {reply.elapsed_ms} ms
        </p>
      )}
      {reply?.ok && reply.kind === "Rows" && (
        <>
          <p className="quiet">
            {reply.rows!.length} rows · {reply.elapsed_ms} ms
            {reply.truncated ? " · only the first 5,000 rows are shown" : ""}
          </p>
          <div className="grid-area">
            <Rows
              reply={reply}
              label="Result"
              storageKey={`${source.name}.console`}
            />
          </div>
        </>
      )}
    </section>
  );
}

function Studio() {
  const [sources, setSources] = useState<Source[]>([]);
  const [sourceName, setSourceName] = useState(
    () => load("unified-studio.source") ?? "",
  );
  const [catalog, setCatalog] = useState<Reply | null>(null);
  const [tableName, setTableName] = useState("");
  const [view, setView] = useState<View>("data");
  const [filter, setFilter] = useState("");
  const [failure, setFailure] = useState("");
  const [turn, setTurn] = useState(0);
  useEffect(() => {
    void request({ action: "sources" }).then((reply) => {
      if (!reply.ok)
        return setFailure(
          reply.error ?? "The schema's datasources could not be read.",
        );
      setSources(reply.sources ?? []);
      setSourceName((name) =>
        reply.sources?.some((s) => s.name === name)
          ? name
          : (reply.sources?.[0]?.name ?? ""),
      );
    });
  }, []);
  const source = sources.find((s) => s.name === sourceName);
  useEffect(() => {
    if (!source) return;
    let live = true;
    setCatalog(null);
    save("unified-studio.source", source.name);
    void request({ action: "catalog", datasource: source.name }).then(
      (reply) => live && setCatalog(reply),
    );
    return () => {
      live = false;
    };
  }, [source?.name, turn]);
  const tables = catalog?.ok ? (catalog.tables ?? []) : [];
  const table = tables.find((t) => t.name === tableName) ?? tables[0];
  const shown = tables.filter((t) =>
    t.name.toLowerCase().includes(filter.toLowerCase()),
  );
  const reload = useCallback(() => setTurn((t) => t + 1), []);
  const views: [View, string, typeof Table2][] = [
    ["data", "Data", Table2],
    [
      "console",
      source?.provider === "redis" ? "Commands" : "SQL",
      TerminalSquare,
    ],
    ["monitor", "Monitor", Activity],
    ...(source?.provider === "postgresql"
      ? ([["diagram", "Diagram", Network]] as [View, string, typeof Table2][])
      : []),
  ];
  const current = views.some(([id]) => id === view) ? view : "data";
  return (
    <div className="studio">
      <aside className="side">
        <h1>Unified Studio</h1>
        <h2>Datasources</h2>
        <nav aria-label="Datasources">
          {sources.map((s) => (
            <button
              key={s.name}
              className="side-link"
              aria-current={s.name === sourceName}
              onClick={() => (setSourceName(s.name), setTableName(""))}
            >
              {s.provider === "redis" ? (
                <KeyRound size={15} />
              ) : (
                <Database size={15} />
              )}
              <span className="side-name">{s.name}</span>
              <span className="badge">
                {s.provider === "redis" ? "Redis" : "PostgreSQL"}
                {s.versions.length ? ` ${s.versions.join(", ")}` : ""}
              </span>
            </button>
          ))}
        </nav>
        {source && (
          <>
            <h2>
              {source.provider === "redis" ? "Models" : "Tables"}{" "}
              <span className="badge">{tables.length}</span>
            </h2>
            <input
              className="side-filter"
              type="search"
              placeholder="Filter"
              aria-label="Filter tables"
              value={filter}
              onChange={(event) => setFilter(event.currentTarget.value)}
            />
            <nav className="side-tables" aria-label="Tables">
              {shown.map((t) => (
                <button
                  key={t.name}
                  className="side-link"
                  aria-current={t.name === table?.name}
                  onClick={() => (setTableName(t.name), setView("data"))}
                >
                  <Table2 size={15} />
                  <span className="side-name">{t.name}</span>
                  {t.model && t.model !== t.name && (
                    <span className="badge">{t.model}</span>
                  )}
                </button>
              ))}
              {catalog?.ok && shown.length === 0 && (
                <p className="quiet">
                  {tables.length
                    ? "No table matches."
                    : "Nothing here yet. Push the schema with udb push."}
                </p>
              )}
            </nav>
          </>
        )}
      </aside>
      <main className="main">
        {failure && (
          <p className="error" role="alert">
            {failure}
          </p>
        )}
        {source && (
          <>
            <header className="top">
              <strong>{source.name}</strong>
              {current === "data" && table && (
                <span className="quiet">/ {table.name}</span>
              )}
              <span className="spacer" />
              <div className="tabs" role="tablist">
                {views.map(([id, label, Icon]) => (
                  <button
                    key={id}
                    role="tab"
                    aria-selected={current === id}
                    className="tab"
                    onClick={() => setView(id)}
                  >
                    <Icon size={14} /> {label}
                  </button>
                ))}
              </div>
            </header>
            {!source.configured && (
              <p className="error" role="alert">
                {source.url_env
                  ? `${source.url_env} is not set, so this datasource cannot be reached. Set it and start the Studio again.`
                  : `This datasource names no url env("NAME"); add one to the schema.`}
              </p>
            )}
            {catalog && !catalog.ok && current !== "monitor" && (
              <p className="error" role="alert">
                {catalog.error}
              </p>
            )}
            {current === "data" && table && (
              <DataView source={source} table={table} />
            )}
            {current === "data" && catalog?.ok && !table && (
              <p className="quiet pad">This datasource has no tables yet.</p>
            )}
            {current === "console" && (
              <Console
                key={source.name}
                source={source}
                tables={tables}
                table={tables.find((t) => t.name === tableName)}
                onChanged={reload}
              />
            )}
            {current === "monitor" && <Monitor source={source} />}
            {current === "diagram" && (
              <div className="grid-area">
                <Erd
                  tables={tables}
                  storageKey={`unified-studio.erd.${source.name}`}
                  onOpen={(name) => (setTableName(name), setView("data"))}
                />
              </div>
            )}
          </>
        )}
        {!source && !failure && (
          <p className="quiet pad">Reading the schema's datasources…</p>
        )}
      </main>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  <LocalGate>
    <Studio />
  </LocalGate>,
);
