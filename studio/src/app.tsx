import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  Activity,
  Check,
  ChevronLeft,
  ChevronRight,
  CircleHelp,
  Columns3,
  Database,
  Download,
  FileJson2,
  GitFork,
  KeyRound,
  Layers3,
  LoaderCircle,
  Monitor as MonitorIcon,
  Moon,
  Network,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  SquareTerminal,
  Sun,
  Table2,
  Trash2,
  X,
} from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import {
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  DialogTitle,
} from "@ui-sdk/react/dialog";
import { Input } from "@ui-sdk/react/input";
import {
  createResizableController,
  Resizable,
  ResizableHandle,
  ResizablePanel,
} from "@ui-sdk/react/resizable";
import { Tabs, TabsList, TabsTab } from "@ui-sdk/react/tabs";
import { Textarea } from "@ui-sdk/react/textarea";
import {
  Toolbar,
  ToolbarButton,
  ToolbarSeparator,
} from "@ui-sdk/react/toolbar";
import { download, rowsToCsv, rowsToJson } from "./batch";
import {
  addConsole,
  closeConsole,
  editConsole,
  loadState,
  MAX_CONSOLES,
  record as recordRun,
  saveState,
} from "./query-storage";
import { request } from "./api";
import { DataTable, type DataColumn } from "./DataTable";
import { Erd } from "./Erd";
import { enumTables } from "./erd-layout";
import { GraphExplorer } from "./GraphExplorer";
import { LocalGate } from "./LocalGate";
import { Monitor } from "./Monitor";
import { RecordForm, type RecordField } from "./RecordForm";
import { SchemaDiagrams } from "./SchemaDiagrams";
import { Select } from "./Select";
import { SqlEditor } from "./SqlEditor";
import {
  cut,
  quote,
  quoteTable,
  type Cell,
  type Column,
  type Reply,
  type Source,
  type Table,
} from "./types";
import "./studio.css";
import "./workbench.css";

// ponytail: theme is a root attribute + CSS light-dark(); no context, no provider.
type Theme = "system" | "light" | "dark";
function applyTheme(theme: Theme) {
  if (theme === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = theme;
}
function load(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function save(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    /* Storage blocked: the setting lasts for this page only. */
  }
}
function storedTheme(): Theme {
  const value = load("studio-theme");
  return value === "light" || value === "dark" ? value : "system";
}
if (typeof document !== "undefined") applyTheme(storedTheme());

const SIDEBAR_MIN = 200;
const SIDEBAR_MAX = 420;
const SIDEBAR_RAIL = 56;
const SIDEBAR_ID = "studio-sidebar";
type SidebarLayout = { width?: number; collapsed: boolean };
function storedSidebar(): SidebarLayout {
  try {
    const saved = JSON.parse(load("studio-sidebar") ?? "{}");
    const width = Number(saved.width);
    return {
      width: Number.isFinite(width)
        ? Math.min(SIDEBAR_MAX, Math.max(SIDEBAR_MIN, width))
        : undefined,
      collapsed: saved.collapsed === true,
    };
  } catch {
    return { collapsed: false };
  }
}

type Workspace = "overview" | "data" | "diagram" | "graph" | "console";
const PAGE_SIZES = [25, 50, 100];

function Empty({
  icon,
  title,
  text,
}: {
  icon: React.ReactNode;
  title: string;
  text: string;
}) {
  return (
    <div className="empty">
      <span className="empty-icon">{icon}</span>
      <h3>{title}</h3>
      <p>{text}</p>
    </div>
  );
}

function Grid({
  columns,
  rows,
  table,
  inspected,
  onInspect,
  sort,
  descending,
  onSort,
  storageKey,
  selectKey,
  selection,
  onSelectionChange,
  toolbar,
}: {
  columns: string[];
  rows: Cell[][];
  table?: Table;
  selectKey?: (row: Cell[]) => string | null;
  selection?: string[];
  onSelectionChange?: (value: string[]) => void;
  toolbar?: React.ReactNode;
  inspected?: Cell[] | null;
  onInspect?: (row: Cell[]) => void;
  sort?: string | null;
  descending?: boolean;
  onSort?: (column: string) => void;
  storageKey?: string;
}) {
  const definitions: DataColumn<Cell[]>[] = useMemo(
    () =>
      columns.map((column, index) => {
        const type = table?.columns.find((c) => c.name === column)?.data_type;
        return {
          id: `${index}:${column}`,
          label: column,
          sortable: !!onSort,
          header: (
            <>
              {table?.primary_key.includes(column) ? (
                <KeyRound size={12} className="key-icon" aria-hidden="true" />
              ) : (
                <Columns3 size={12} aria-hidden="true" />
              )}
              <span>{column}</span>
              <span className="column-type">{type}</span>
            </>
          ),
          cellClass: (row) => (row[index] === null ? "cell-null" : ""),
          cell: (row) => {
            const text = row[index];
            return text === null ? (
              <span className="cell-null">NULL</span>
            ) : type === "boolean" ? (
              <span className={`bool ${text === "true" ? "true" : "false"}`}>
                {text}
              </span>
            ) : (
              <span title={text}>{text}</span>
            );
          },
        };
      }),
    [columns.join("\u0000"), table, !!onSort],
  );
  const keys = new Map(rows.map((row, index) => [row, `r${index}`]));
  const id = (name: string | null | undefined) =>
    definitions.find((d) => d.label === name)?.id ?? null;
  return (
    <DataTable
      label={table ? `${table.name} records` : "Query results"}
      storageKey={storageKey}
      columns={definitions}
      rows={rows}
      rowKey={(row) => keys.get(row)!}
      rowLabel={(_row, index) => `row ${index + 1}`}
      rowNumbers
      sort={id(sort)}
      descending={descending}
      onSort={
        onSort
          ? (column) => onSort(definitions.find((d) => d.id === column)!.label)
          : undefined
      }
      onRowActivate={onInspect}
      selectKey={selectKey}
      selection={selection}
      onSelectionChange={onSelectionChange}
      toolbar={toolbar}
      activeKey={inspected ? keys.get(inspected) : null}
      empty={
        <Empty
          icon={<Table2 />}
          title="No records to show"
          text="The table or query has no matching rows. Try a different query or insert a record."
        />
      }
    />
  );
}

function ConfirmDelete({
  title = "Delete this record?",
  what,
  onConfirm,
  onClose,
}: {
  title?: string;
  what: string;
  onConfirm: () => Promise<Reply>;
  onClose: () => void;
}) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      dismissible={!busy}
    >
      <DialogBackdrop className="ui-backdrop" />
      <DialogContent className="ui-dialog confirm-dialog">
        <DialogTitle>{title}</DialogTitle>
        <p>{what} removed from the database, for good.</p>
        {error && (
          <p className="confirm-error" role="alert">
            {error}
          </p>
        )}
        <div className="confirm-actions">
          <DialogClose className="button compact" disabled={busy}>
            Cancel
          </DialogClose>
          <Button
            className="button danger compact"
            disabled={busy}
            onClick={async () => {
              setBusy(true);
              const reply = await onConfirm();
              setBusy(false);
              if (reply.ok) onClose();
              else setError(reply.error ?? "The record was not deleted.");
            }}
          >
            <Trash2 size={15} />
            Delete
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

function DataView({
  source,
  table,
  onConsole,
  tables,
  onChoose,
}: {
  tables: Table[];
  onChoose: (table: string) => void;
  source: Source;
  table: Table;
  onConsole: () => void;
}) {
  const redis = source.provider === "redis";
  const [view, setView] = useState<"data" | "schema">("data");
  const [page, setPage] = useState(0);
  const [pageSize, setPageSize] = useState(PAGE_SIZES[0]);
  const [sort, setSort] = useState<string | null>(null);
  const [descending, setDescending] = useState(false);
  const [filter, setFilter] = useState("");
  const [reply, setReply] = useState<Reply | null>(null);
  const [loading, setLoading] = useState(true);
  const [turn, setTurn] = useState(0);
  const [inspected, setInspected] = useState<Cell[] | null>(null);
  const [form, setForm] = useState<
    "insert" | "edit" | "delete" | "delete-selected" | null
  >(null);
  const [selection, setSelection] = useState<string[]>([]);
  useEffect(() => {
    setPage(0);
    setSort(null);
    setDescending(false);
    setFilter("");
    setInspected(null);
  }, [source.name, table.name]);
  useEffect(() => {
    let live = true;
    setLoading(true);
    void request({
      action: "browse",
      datasource: source.name,
      table: table.name,
      page,
      page_size: pageSize,
      sort,
      descending,
    }).then((next) => {
      if (!live) return;
      setReply(next);
      setLoading(false);
      setInspected(null);
      setSelection([]);
    });
    return () => {
      live = false;
    };
  }, [source.name, table.name, page, pageSize, sort, descending, turn]);
  const columns = reply?.columns ?? [];
  const rows = reply?.rows ?? [];
  const shown = filter
    ? rows.filter((row) =>
        row.some((cell) => cell?.toLowerCase().includes(filter.toLowerCase())),
      )
    : rows;
  // A Redis model's rows are found by the key after the prefix; its expiry is the server's.
  const keyColumns = redis ? ["key"] : table.primary_key;
  const fields: RecordField[] = redis
    ? [
        { name: "key", data_type: "key", nullable: false, key: true },
        ...table.columns.map((c: Column) => ({
          ...c,
          nullable: true,
          key: false,
        })),
      ]
    : table.columns.map((c) => ({
        ...c,
        key: table.primary_key.includes(c.name),
      }));
  const record = (row: Cell[]) =>
    Object.fromEntries(columns.map((column, i) => [column, row[i]]));
  const keyOf = (row: Cell[]) =>
    Object.fromEntries(keyColumns.map((c) => [c, record(row)[c] ?? null]));
  const editable =
    keyColumns.length > 0 &&
    !!inspected &&
    !Object.values(keyOf(inspected)).some(
      (value) => value === null || cut(value),
    );
  // A row is selected by its key; one whose key is not shown whole cannot be.
  const selectKey = (row: Cell[]) => {
    const key = Object.values(keyOf(row));
    return key.length && !key.some((v) => v === null || cut(v))
      ? JSON.stringify(key)
      : null;
  };
  const selectedRows = rows.filter((row) =>
    selection.includes(selectKey(row) ?? ""),
  );
  const deleteSelected = async () => {
    const next = await request({
      action: "delete",
      datasource: source.name,
      table: table.name,
      keys: selectedRows.map(keyOf),
    });
    if (next.ok) setTurn((t) => t + 1);
    return next;
  };
  const change = async (
    action: "insert" | "update" | "delete",
    values?: Record<string, Cell>,
  ) => {
    let key = inspected && action !== "insert" ? keyOf(inspected) : undefined;
    if (redis && action === "insert" && values) {
      key = { key: values.key ?? null };
      values = Object.fromEntries(
        Object.entries(values).filter(([name]) => name !== "key"),
      );
    }
    const next = await request({
      action,
      datasource: source.name,
      table: table.name,
      key,
      values,
    });
    if (next.ok) setTurn((t) => t + 1);
    return next;
  };
  const onSort = (column: string) => {
    setPage(0);
    if (sort !== column) return (setSort(column), setDescending(false));
    if (!descending) return setDescending(true);
    setSort(null);
    setDescending(false);
  };
  return (
    <section className="data-card">
      <div className="table-heading">
        <div>
          <span className="table-heading-icon">
            <Table2 size={20} />
          </span>
          <h1 className="table-picker" title={table.name}>
            <Select
              label="Table"
              value={table.name}
              onChange={onChoose}
              options={tables.map((t) => ({ value: t.name, label: t.name }))}
              searchable
            />
          </h1>
          <span
            className={`storage-badge ${table.storage === "MemoryOnly" ? "volatile" : ""}`}
          >
            {redis
              ? table.ttl
                ? `Redis · lives ${table.ttl}s`
                : "Redis hashes"
              : table.storage === "MemoryOnly"
                ? "Unlogged"
                : "Durable"}
          </span>
        </div>
        <div className="table-heading-actions">
          <span className="column-count">{table.columns.length} columns</span>
          <Button
            className="icon bordered"
            aria-label={`Open console for ${table.name}`}
            title="Open table in the console"
            onClick={onConsole}
          >
            <SquareTerminal size={17} />
          </Button>
        </div>
      </div>
      <Tabs
        value={view}
        onValueChange={(value) => {
          if (value) setView(value as typeof view);
        }}
      >
        <TabsList className="tabs" aria-label="Collection views">
          <TabsTab value="data" className="tab">
            <Table2 size={15} aria-hidden="true" />
            Data
          </TabsTab>
          <TabsTab value="schema" className="tab">
            <Columns3 size={15} aria-hidden="true" />
            Schema
          </TabsTab>
        </TabsList>
      </Tabs>
      {view === "schema" ? (
        <div className="schema-view">
          <DataTable
            label={`${table.name} columns`}
            columns={[
              { id: "name", label: "Column", cell: (c: Column) => c.name },
              { id: "type", label: "Type", cell: (c: Column) => c.data_type },
              {
                id: "null",
                label: "Nullable",
                cell: (c: Column) => (c.nullable ? "Yes" : "No"),
              },
              {
                id: "key",
                label: "Key",
                cell: (c: Column) => {
                  const parent = table.foreign_keys?.find((k) =>
                    k.columns.includes(c.name),
                  );
                  return (
                    <>
                      {table.primary_key.includes(c.name) && (
                        <span className="key-label">
                          <KeyRound size={13} aria-hidden="true" />
                          Primary key
                        </span>
                      )}
                      {parent && (
                        <span className="key-label">
                          → {parent.parent_table}
                        </span>
                      )}
                      {!table.primary_key.includes(c.name) && !parent && "—"}
                    </>
                  );
                },
              },
            ]}
            rows={table.columns}
            rowKey={(c) => c.name}
          />
          <p className="schema-note">
            {redis
              ? "Fields as the schema file declares them; a hash may hold fewer."
              : "Columns as the database holds them now. Change them in the schema file and run udb push."}
          </p>
        </div>
      ) : (
        <>
          <div className="table-toolbar">
            <label className="data-search input-group">
              <Search size={16} />
              <Input
                aria-label="Search current page"
                placeholder="Search this page…"
                value={filter}
                onChange={(event) => setFilter(event.target.value)}
              />
              {filter && (
                <Button
                  className="icon"
                  aria-label="Clear search"
                  onClick={() => setFilter("")}
                >
                  <X size={14} />
                </Button>
              )}
            </label>
            <div>
              <Button
                className="button compact"
                title="Refresh rows"
                onClick={() => setTurn((t) => t + 1)}
              >
                <RefreshCw size={15} className={loading ? "spin" : ""} />
                <span>Refresh</span>
              </Button>
              <Button
                className="button primary compact"
                disabled={!reply?.ok}
                onClick={() => setForm("insert")}
              >
                <Plus size={16} />
                Insert record
              </Button>
            </div>
          </div>
          {reply?.note && <p className="schema-note">{reply.note}</p>}
          <div className="data-layout">
            <div className="data-grid-wrap">
              {loading && !reply ? (
                <Empty
                  icon={<LoaderCircle className="spin" />}
                  title="Loading records"
                  text="Reading one page from the datasource."
                />
              ) : reply?.ok ? (
                <Grid
                  columns={columns}
                  rows={shown}
                  table={table}
                  inspected={inspected}
                  onInspect={setInspected}
                  storageKey={`${source.name}:${table.name}`}
                  sort={sort}
                  descending={descending}
                  onSort={redis ? undefined : onSort}
                  selectKey={keyColumns.length ? selectKey : undefined}
                  selection={selection}
                  onSelectionChange={setSelection}
                  toolbar={
                    selectedRows.length > 0 && (
                      <div className="batch-wrap">
                        <Toolbar
                          aria-label="Selected records"
                          className="batch-bar"
                        >
                          <span className="batch-count" aria-live="polite">
                            {selectedRows.length} selected
                          </span>
                          <ToolbarButton
                            className="button danger compact"
                            onClick={() => setForm("delete-selected")}
                          >
                            <Trash2 size={14} />
                            Delete
                          </ToolbarButton>
                          <ToolbarButton
                            className="button compact"
                            onClick={() =>
                              download(
                                `${table.name}.csv`,
                                "text/csv",
                                rowsToCsv(columns, selectedRows),
                              )
                            }
                          >
                            <Download size={14} />
                            CSV
                          </ToolbarButton>
                          <ToolbarButton
                            className="button compact"
                            onClick={() =>
                              download(
                                `${table.name}.json`,
                                "application/json",
                                rowsToJson(columns, selectedRows),
                              )
                            }
                          >
                            <Download size={14} />
                            JSON
                          </ToolbarButton>
                          <ToolbarSeparator className="batch-separator" />
                          <ToolbarButton
                            className="icon"
                            aria-label="Clear selection"
                            onClick={() => setSelection([])}
                          >
                            <X size={14} />
                          </ToolbarButton>
                        </Toolbar>
                      </div>
                    )
                  }
                />
              ) : (
                <Empty
                  icon={<CircleHelp />}
                  title="Records unavailable"
                  text={reply?.error ?? "The datasource did not answer."}
                />
              )}
            </div>
            {inspected && (
              <aside className="inspector" aria-label="Record inspector">
                <div className="inspector-heading">
                  <div>
                    <FileJson2 size={16} />
                    <strong>Record details</strong>
                  </div>
                  <Button
                    className="icon"
                    aria-label="Close record inspector"
                    onClick={() => setInspected(null)}
                  >
                    <PanelRightClose size={17} />
                  </Button>
                </div>
                <div className="inspector-body">
                  {columns.map((column, index) => (
                    <div className="field" key={column}>
                      <label>
                        {keyColumns.includes(column) && <KeyRound size={12} />}{" "}
                        {column}
                        <span>
                          {
                            table.columns.find((c) => c.name === column)
                              ?.data_type
                          }
                        </span>
                      </label>
                      <pre>{inspected[index] ?? "NULL"}</pre>
                    </div>
                  ))}
                </div>
                {!editable && (
                  <p className="schema-note">
                    {keyColumns.length
                      ? "This record's key is not shown whole, so it is changed in the console."
                      : "A table without a primary key is changed in the console."}
                  </p>
                )}
                <div className="inspector-actions">
                  <Button
                    className="button secondary compact"
                    disabled={!editable}
                    onClick={() => setForm("edit")}
                  >
                    <Pencil size={15} />
                    Edit record
                  </Button>
                  <Button
                    className="button danger compact"
                    disabled={!editable}
                    onClick={() => setForm("delete")}
                  >
                    <Trash2 size={15} />
                    Delete record
                  </Button>
                </div>
              </aside>
            )}
          </div>
          <div className="pagination">
            <span>
              {loading
                ? "Loading…"
                : reply?.ok
                  ? `${shown.length} ${filter ? "matching " : ""}records on this page`
                  : "No records loaded"}
              {reply?.ok && !loading && (
                <span className="timing">{reply.elapsed_ms} ms</span>
              )}
            </span>
            <div>
              <div className="page-size">
                <span>Rows per page</span>
                <Select
                  label="Rows per page"
                  value={String(pageSize)}
                  onChange={(value) => {
                    setPageSize(Number(value));
                    setPage(0);
                  }}
                  options={PAGE_SIZES.map((size) => ({
                    value: String(size),
                    label: String(size),
                  }))}
                  align="end"
                />
              </div>
              <Button
                className="icon"
                aria-label="Previous page"
                disabled={page === 0 || loading}
                onClick={() => setPage(page - 1)}
              >
                <ChevronLeft size={16} />
              </Button>
              <span>Page {page + 1}</span>
              <Button
                className="icon"
                aria-label="Next page"
                disabled={!reply?.more || loading}
                onClick={() => setPage(page + 1)}
              >
                <ChevronRight size={16} />
              </Button>
            </div>
          </div>
        </>
      )}
      {form === "insert" && (
        <RecordForm
          table={table.name}
          fields={fields}
          onSave={(values) => change("insert", values)}
          onClose={() => setForm(null)}
        />
      )}
      {form === "edit" && inspected && (
        <RecordForm
          table={table.name}
          fields={fields}
          row={record(inspected)}
          onSave={(values) => change("update", values)}
          onClose={() => setForm(null)}
        />
      )}
      {form === "delete-selected" && (
        <ConfirmDelete
          title={`Delete ${selectedRows.length} record${selectedRows.length === 1 ? "" : "s"}?`}
          what={`${selectedRows.length} record${selectedRows.length === 1 ? "" : "s"} of ${table.name} will be`}
          onConfirm={deleteSelected}
          onClose={() => setForm(null)}
        />
      )}
      {form === "delete" && inspected && (
        <ConfirmDelete
          what={`${table.name} ${Object.values(keyOf(inspected)).join(", ")} will be`}
          onConfirm={() => change("delete")}
          onClose={() => setForm(null)}
        />
      )}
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
  const [state, setState] = useState(() => loadState(source.name, example));
  useEffect(() => saveState(source.name, state), [source.name, state]);
  const [showHistory, setShowHistory] = useState(false);
  const active =
    state.consoles.find((c) => c.id === state.active) ?? state.consoles[0];
  const text = active.query;
  const name = (title: string) => title || "Untitled query";
  const [reply, setReply] = useState<Reply | null>(null);
  const [running, setRunning] = useState(false);
  const latest = useRef(text);
  latest.current = text;
  const change = (value: string) =>
    setState((s) => editConsole(s, { query: value }));
  const run = useCallback(async () => {
    if (!latest.current.trim()) return;
    setRunning(true);
    const query = latest.current;
    const next = await request({
      action: "query",
      datasource: source.name,
      query,
    });
    setRunning(false);
    setReply(next);
    setState((s) =>
      recordRun(s, {
        query,
        status: next.ok ? "ok" : "error",
        executed_at: Date.now(),
        elapsed_ms: next.elapsed_ms ?? 0,
        error: next.ok ? undefined : next.error,
      }),
    );
    // A statement may have made or dropped a table.
    if (next.ok && next.kind === "Done") onChanged();
  }, [source.name, onChanged]);
  return (
    <>
      <div className="console-tabs">
        <Tabs
          value={active.id}
          onValueChange={(value) => {
            if (value) setState((s) => ({ ...s, active: String(value) }));
          }}
        >
          <TabsList className="console-tab-list" aria-label="Consoles">
            {state.consoles.map((item) => (
              <div className="console-tab" key={item.id}>
                <TabsTab value={item.id} disabled={running}>
                  {name(item.title)}
                </TabsTab>
                <Button
                  className="icon"
                  aria-label={`Close ${name(item.title)}`}
                  disabled={running}
                  onClick={() => setState((s) => closeConsole(s, item.id))}
                >
                  <X size={12} aria-hidden="true" />
                </Button>
              </div>
            ))}
          </TabsList>
        </Tabs>
        <Button
          type="button"
          className="icon"
          aria-label="New console"
          title="New console"
          disabled={running || state.consoles.length >= MAX_CONSOLES}
          onClick={() => setState((s) => addConsole(s, ""))}
        >
          <Plus size={15} />
        </Button>
        <Button
          type="button"
          className="button compact history-toggle"
          aria-expanded={showHistory}
          onClick={() => setShowHistory(!showHistory)}
        >
          History
        </Button>
      </div>
      <div className="console-context">
        <label>
          Console name
          <Input
            aria-label="Console name"
            value={active.title}
            onChange={(event) =>
              setState((s) => editConsole(s, { title: event.target.value }))
            }
          />
        </label>
        <span>
          {source.name} · queries and history saved in this browser · results
          stay in memory
        </span>
      </div>
      {showHistory && (
        <aside className="console-history" aria-label="Query history">
          <div>
            <strong>Query history of {source.name}</strong>
            <Button
              type="button"
              className="button compact"
              onClick={() => setState((s) => ({ ...s, history: [] }))}
            >
              Clear history
            </Button>
          </div>
          {state.history.map((entry) => (
            <article key={entry.id}>
              <span className={`history-status ${entry.status}`}>
                {entry.status}
              </span>
              <div>
                <code>{entry.query}</code>
                <small>
                  {new Date(entry.executed_at).toLocaleString()} ·{" "}
                  {entry.elapsed_ms} ms
                </small>
                {entry.error && <small>{entry.error}</small>}
              </div>
              <Button
                type="button"
                className="button compact"
                disabled={running || state.consoles.length >= MAX_CONSOLES}
                onClick={() => {
                  setState((s) => addConsole(s, entry.query));
                  setShowHistory(false);
                }}
              >
                Load in new console
              </Button>
            </article>
          ))}
          {!state.history.length && (
            <p>
              Nothing run here yet. Loading from history never runs a query.
            </p>
          )}
        </aside>
      )}
      <section className="editor-card">
        <div className="editor-heading">
          <strong>{redis ? "Command" : "Statement"}</strong>
          <span>
            <Button className="button compact" onClick={() => change(example)}>
              {table ? `Example for ${table.name}` : "Example"}
            </Button>
          </span>
        </div>
        {redis ? (
          <Textarea
            className="command-input"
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
            key={active.id}
            value={text}
            onChange={change}
            onRun={() => void run()}
            tables={tables}
            selected={table?.name}
          />
        )}
        <div className="editor-footer">
          <span>
            <ShieldCheck size={15} />
            {redis
              ? "One command · quote arguments that hold spaces"
              : "Runs as written · writes are not undone · Ctrl+Space suggestions"}
          </span>
          <Button
            className="button primary"
            disabled={running || !text.trim()}
            onClick={() => void run()}
          >
            {running ? (
              <LoaderCircle size={16} className="spin" />
            ) : (
              <Play size={16} />
            )}{" "}
            {running ? "Running…" : redis ? "Run command" : "Run query"}
            <kbd>⌘ ↵</kbd>
          </Button>
        </div>
      </section>
      <section className="query-results">
        <div className="result-heading">
          <h2>
            Results{" "}
            {reply?.ok && (
              <span className="success-pill">
                <Check size={13} />
                Completed in {reply.elapsed_ms} ms
              </span>
            )}
          </h2>
        </div>
        {running ? (
          <Empty
            icon={<LoaderCircle className="spin" />}
            title="Running"
            text="Sent once to the datasource."
          />
        ) : !reply ? (
          <Empty
            icon={<SquareTerminal />}
            title="Nothing run yet"
            text="Results of the last statement appear here."
          />
        ) : !reply.ok ? (
          <div className="error" role="alert">
            <CircleHelp size={18} />
            <div>
              <strong>Request could not complete</strong>
              <p>{reply.error}</p>
            </div>
          </div>
        ) : reply.kind === "Rows" ? (
          <>
            <Grid
              columns={reply.columns ?? []}
              rows={reply.rows ?? []}
              storageKey={`${source.name}:console`}
            />
            <div className="query-summary">
              {reply.rows?.length ?? 0} rows returned
              {reply.truncated ? " · only the first 5,000 are shown" : ""}
            </div>
          </>
        ) : (
          <div className="receipt">
            <Check size={24} />
            <h3>Statement completed</h3>
            <p>{reply.affected} rows affected</p>
          </div>
        )}
      </section>
    </>
  );
}

function Studio() {
  const [sources, setSources] = useState<Source[]>([]);
  const [sourceName, setSourceName] = useState(
    () => load("unified-studio.source") ?? "",
  );
  const [catalog, setCatalog] = useState<Reply | null>(null);
  const [tableName, setTableName] = useState("");
  const [workspace, setWorkspace] = useState<Workspace>("data");
  const [tableSearch, setTableSearch] = useState("");
  const [diagramView, setDiagramView] = useState<"live" | "schema">("live");
  const [failure, setFailure] = useState("");
  const [turn, setTurn] = useState(0);
  const [theme, setTheme] = useState<Theme>(storedTheme);
  const ThemeIcon = { system: MonitorIcon, light: Sun, dark: Moon }[theme];
  function cycleTheme() {
    const next = ({ system: "light", light: "dark", dark: "system" } as const)[
      theme
    ];
    setTheme(next);
    applyTheme(next);
    save("studio-theme", next === "system" ? null : next);
  }
  const sidebarPanels = useMemo(() => createResizableController(), []);
  const [sidebar, setSidebar] = useState<SidebarLayout>(storedSidebar);
  useEffect(() => save("studio-sidebar", JSON.stringify(sidebar)), [sidebar]);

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
  const redis = source?.provider === "redis";
  const catalogLoading = !!source && !catalog;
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
  const table =
    tables.find((t) => t.name === tableName) ??
    tables.find((t) => !t.system) ??
    tables[0];
  const shownTables = tables.filter((t) =>
    t.name.toLowerCase().includes(tableSearch.toLowerCase()),
  );
  // udb's own tables stay out of the diagram and the graph; enums in use join the diagram.
  const diagramTables = useMemo(() => {
    const own = tables.filter((t) => !t.system);
    return [...own, ...enumTables(own, catalog?.enums ?? [])];
  }, [catalog]);
  const reload = useCallback(() => setTurn((t) => t + 1), []);
  const workspaces = [
    { id: "overview", label: "Overview", icon: Activity },
    { id: "data", label: "Data", icon: Table2 },
    ...(redis
      ? []
      : [
          { id: "diagram", label: "Diagram", icon: Network },
          { id: "graph", label: "Graph", icon: GitFork },
        ]),
    {
      id: "console",
      label: redis ? "Command console" : "SQL console",
      icon: SquareTerminal,
    },
  ] as { id: Workspace; label: string; icon: typeof Table2 }[];
  const current = workspaces.some((w) => w.id === workspace)
    ? workspace
    : "data";
  const choose = (name: string) => (setTableName(name), setWorkspace("data"));
  const catalogError = catalog && !catalog.ok ? catalog.error : "";

  return (
    <Resizable
      className={`app${sidebar.collapsed ? " sidebar-collapsed" : ""}`}
      controller={sidebarPanels}
      onLayoutChange={() => {
        const collapsed = sidebarPanels.isCollapsed(SIDEBAR_ID);
        if (collapsed !== sidebar.collapsed)
          setSidebar((value) => ({ ...value, collapsed }));
      }}
      onLayoutCommit={() => {
        const width = document.getElementById(SIDEBAR_ID)?.offsetWidth;
        setSidebar((value) =>
          value.collapsed || !width ? value : { ...value, width },
        );
      }}
    >
      <ResizablePanel
        id={SIDEBAR_ID}
        render={<aside />}
        className="sidebar"
        defaultSize={`${sidebar.collapsed ? SIDEBAR_RAIL : (sidebar.width ?? 224)}px`}
        minSize={`${SIDEBAR_MIN}px`}
        maxSize={`${SIDEBAR_MAX}px`}
        collapsible
        collapsedSize={`${SIDEBAR_RAIL}px`}
      >
        <a
          className="brand"
          aria-label="Unified Studio home"
          href="/"
          onClick={(event) => {
            event.preventDefault();
            setWorkspace("overview");
          }}
        >
          <span className="brand-icon">
            <Layers3 size={23} />
          </span>
          <span>
            unified<span className="brand-studio">studio</span>
          </span>
        </a>
        <div className="source-switcher">
          <Select
            label="Datasource"
            value={sourceName}
            onChange={(name) => (setSourceName(name), setTableName(""))}
            options={sources.map((s) => ({
              value: s.name,
              label: `${s.name} · ${s.provider === "redis" ? "Redis" : "PostgreSQL"}${s.versions.length ? ` ${s.versions.join(", ")}` : ""}`,
            }))}
            placeholder="No datasource"
          />
        </div>
        <nav aria-label="Workspace" className="workbench-nav">
          {workspaces.map((item) => (
            <Button
              key={item.id}
              className={current === item.id ? "nav active" : "nav"}
              aria-label={item.label}
              title={item.label}
              onClick={() => setWorkspace(item.id)}
            >
              <item.icon size={16} />
              {item.label}
            </Button>
          ))}
        </nav>
        <div className="collections-heading">
          <span>{redis ? "MODELS" : "TABLES"}</span>
          <span className="count">{shownTables.length}</span>
          <Button
            className="icon"
            title="Refresh catalog"
            aria-label="Refresh catalog"
            disabled={catalogLoading}
            onClick={reload}
          >
            <RefreshCw size={14} className={catalogLoading ? "spin" : ""} />
          </Button>
        </div>
        <label className="sidebar-search input-group">
          <Search size={15} />
          <Input
            aria-label="Find a table"
            placeholder="Find a table…"
            value={tableSearch}
            onChange={(event) => setTableSearch(event.target.value)}
          />
        </label>
        <div className="table-list">
          {shownTables.map((item) => (
            <Button
              key={item.name}
              className={`table-link ${current === "data" && item.name === table?.name ? "selected" : ""}`}
              onClick={() => choose(item.name)}
            >
              <Table2 size={15} />
              <span>{item.name}</span>
              {item.storage === "MemoryOnly" && (
                <span title="Unlogged" className="memory-dot" />
              )}
            </Button>
          ))}
          {!catalogLoading && !tables.length && (
            <p className="sidebar-empty">
              {catalogError ? "Catalog unavailable" : "No tables yet"}
            </p>
          )}
          {tables.length > 0 && !shownTables.length && (
            <p className="sidebar-empty">No matching tables</p>
          )}
        </div>
        <div className="sidebar-bottom">
          <div>
            <span
              className={`connection-dot ${catalogError || failure ? "offline" : ""}`}
            />
            {catalogLoading
              ? "Connecting…"
              : catalogError || failure
                ? "Connection unavailable"
                : `Connected · ${sources.length} datasource${sources.length === 1 ? "" : "s"}`}
          </div>
          <span>Experimental · v0.1.0</span>
        </div>
      </ResizablePanel>
      <ResizableHandle
        className="sidebar-resizer"
        aria-label="Resize sidebar"
        title="Drag to resize, double-click to collapse"
      />
      <ResizablePanel className="workspace-main">
        <header className="topbar">
          <Button
            type="button"
            className="icon sidebar-toggle"
            aria-label={
              sidebar.collapsed ? "Expand sidebar" : "Collapse sidebar"
            }
            title={sidebar.collapsed ? "Expand sidebar" : "Collapse sidebar"}
            aria-expanded={!sidebar.collapsed}
            onClick={() =>
              sidebar.collapsed
                ? sidebarPanels.expand(SIDEBAR_ID)
                : sidebarPanels.collapse(SIDEBAR_ID)
            }
          >
            {sidebar.collapsed ? (
              <PanelLeftOpen size={16} />
            ) : (
              <PanelLeftClose size={16} />
            )}
          </Button>
          <div className="breadcrumb">
            <Database size={15} />
            <span>
              {source
                ? `${source.name} / ${redis ? "Redis" : "PostgreSQL"}`
                : "No datasource"}
            </span>
            <ChevronRight size={13} />
            <strong>{workspaces.find((w) => w.id === current)?.label}</strong>
            {(current === "data" || current === "console") && table && (
              <>
                <ChevronRight size={13} />
                <span className="breadcrumb-table" title={table.name}>
                  {table.name}
                </span>
              </>
            )}
          </div>
          <div className="topbar-right">
            <Button
              type="button"
              className="theme-switch"
              aria-label={`Theme: ${theme}. Switch theme`}
              title={`Theme: ${theme}`}
              onClick={cycleTheme}
            >
              <ThemeIcon size={15} />
            </Button>
            <span className="local-badge">
              <span />
              Local session
            </span>
          </div>
        </header>
        <main
          className={
            current === "console"
              ? "studio-main sql-main"
              : current === "data" || current === "graph"
                ? "studio-main explorer-main"
                : "studio-main management-main"
          }
        >
          {current === "console" && (
            <div className="console-toolbar">
              <div>
                <SquareTerminal size={17} />
                <h1>{redis ? "Command console" : "SQL console"}</h1>
                {table && (
                  <span className="context-table" title={table.name}>
                    {table.name}
                  </span>
                )}
              </div>
              <Button
                className="button compact"
                onClick={() => setWorkspace("data")}
              >
                <Table2 size={15} />
                Browse data
              </Button>
            </div>
          )}
          {(failure ||
            (source && !source.configured) ||
            (catalogError && current !== "overview")) && (
            <div className="error" role="alert">
              <CircleHelp size={18} />
              <div>
                <strong>Request could not complete</strong>
                <p>
                  {failure ||
                    (source && !source.configured
                      ? source.url_env
                        ? `${source.url_env} is not set, so this datasource cannot be reached. Set it and start the Studio again.`
                        : `This datasource names no url env("NAME"); add one to the schema.`
                      : catalogError)}
                </p>
              </div>
              <Button className="button compact" onClick={reload}>
                Reconnect
              </Button>
            </div>
          )}
          {source && current === "overview" && (
            <>
              <div className="workbench-heading">
                <Activity size={17} />
                <h1>Server overview</h1>
                <span>{source.name}</span>
              </div>
              <Monitor source={source} />
            </>
          )}
          {source && current === "data" && table && (
            <DataView
              key={`${source.name}:${table.name}`}
              source={source}
              table={table}
              tables={tables}
              onChoose={choose}
              onConsole={() => (
                setTableName(table.name),
                setWorkspace("console")
              )}
            />
          )}
          {source && current === "data" && catalog?.ok && !table && (
            <section className="data-card empty-card">
              <Empty
                icon={<Database />}
                title="No tables yet"
                text="Push the schema with udb push, then refresh the catalog."
              />
            </section>
          )}
          {source && current === "console" && (
            <Console
              key={source.name}
              source={source}
              tables={tables}
              table={tables.find((t) => t.name === tableName)}
              onChanged={reload}
            />
          )}
          {source && current === "diagram" && (
            <>
              <div className="workbench-heading">
                <Network size={17} />
                <h1>Diagram</h1>
                <span>
                  {diagramView === "live"
                    ? "Tables and their foreign keys, as the database holds them"
                    : "Drawn from the schema file, as udb generate writes them"}
                </span>
              </div>
              <Tabs
                value={diagramView}
                onValueChange={(value) => {
                  if (value) setDiagramView(value as typeof diagramView);
                }}
              >
                <TabsList
                  className="tabs diagram-tabs"
                  aria-label="Diagram source"
                >
                  <TabsTab value="live" className="tab">
                    Database
                  </TabsTab>
                  <TabsTab value="schema" className="tab">
                    Schema file
                  </TabsTab>
                </TabsList>
              </Tabs>
              {diagramView === "schema" ? (
                <SchemaDiagrams datasource={source.name} theme={theme} />
              ) : (
                <div className="diagram-area">
                  <Erd
                    tables={diagramTables}
                    storageKey={`unified-studio.erd.${source.name}`}
                    onOpen={choose}
                  />
                </div>
              )}
            </>
          )}
          {source && current === "graph" && catalog?.ok && (
            <GraphExplorer
              key={source.name}
              datasource={source.name}
              tables={tables.filter((t) => !t.system)}
              initial={table && !table.system ? table.name : undefined}
              onOpen={choose}
            />
          )}
          {!source && !failure && (
            <Empty
              icon={<LoaderCircle className="spin" />}
              title="Reading the schema"
              text="Listing the datasources the schema file declares."
            />
          )}
        </main>
      </ResizablePanel>
    </Resizable>
  );
}

createRoot(document.getElementById("root")!).render(
  <LocalGate>
    <Studio />
  </LocalGate>,
);
