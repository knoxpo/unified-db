import { useEffect, useRef, useState, type ReactNode } from "react";
import { isLosslessNumber, parse, stringify } from "lossless-json";
import {
  AlertCircle,
  Check,
  ChevronLeft,
  ChevronRight,
  ListOrdered,
  MemoryStick,
  Plus,
  Search,
  SquareFunction,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import type { NativeTable } from "./CollectionForm";
import { RecordForm, dateText, timeText } from "./RecordForm";
import { Select } from "./Select";
import "./model-panels.css";
import { CopyPanel } from "./CopyPanel";
import { SearchView } from "./SearchView";
import { SEARCH_ANALYZERS } from "./search-view";
import { NativeRequestError } from "./native";
import { Dialog } from "./WorkspaceSwitcher";

export type ModelWorkspace =
  | "key-value"
  | "json"
  | "full-text"
  | "logic"
  | "transactions";
export interface ModelCatalog {
  routines?: Array<Record<string, unknown> & { name: string }>;
  triggers?: Array<Record<string, unknown> & { name: string }>;
  schemas?: Record<string, Record<string, unknown>>;
  routine_sources?: Record<string, string>;
  routine_source_stale?: string[];
  routine_kinds?: Record<string, string>;
}
type Run = (operation: unknown | string, transaction?: string) => Promise<any>;
type Execute = (
  operation: unknown,
  independent?: boolean,
  quiet?: boolean,
) => Promise<any>;
const json = (value: unknown, indent?: number) =>
  stringify(value, undefined, indent) ?? "null";
export function parseModelJSON(source: string): any {
  if (source.length > 1024 * 1024) throw Error("Input exceeds 1 MiB.");
  return parse(source, null, {
    onDuplicateKey: ({ key }) => {
      throw Error(`Duplicate JSON key: ${key}`);
    },
  });
}
export function modelKey(source: string): unknown[] {
  const key = parseModelJSON(source);
  if (!Array.isArray(key) || !key.length)
    throw Error("Enter a nonempty tagged primary-key array.");
  return key;
}
export function modelInteger(
  source: string,
  maximum = (1n << 64n) - 1n,
): unknown {
  if (!/^(0|[1-9]\d*)$/.test(source) || BigInt(source) > maximum)
    throw Error("Enter an unsigned integer in range.");
  return parseModelJSON(source);
}
const mutationFamilies = new Set([
  "Insert",
  "Put",
  "Patch",
  "Delete",
  "Cas",
  "PatchJson",
  "Expire",
  "Sql",
  "Call",
]);
export function modelBatch(operations: unknown[]): unknown {
  if (!operations.length || operations.length > 1000)
    throw Error("Batch requires 1–1000 operations.");
  for (const operation of operations) {
    if (
      !operation ||
      typeof operation !== "object" ||
      Array.isArray(operation) ||
      Object.keys(operation).length !== 1 ||
      !mutationFamilies.has(Object.keys(operation)[0])
    )
      throw Error(
        "Atomic batches accept Insert, Put, Patch, Delete, Cas, PatchJson, Expire, Sql, and Call only.",
      );
  }
  return { AtomicBatch: { operations } };
}
function payload(value: any, name: string): any {
  return value && typeof value === "object" && name in value
    ? value[name]
    : value;
}
function action(job: () => Promise<unknown>) {
  void job().catch(() => {});
}
function Field({
  label,
  children,
  hint,
}: {
  label: string;
  children: ReactNode;
  hint?: string;
}) {
  return (
    <label className="mp-field">
      <span>{label}</span>
      {children}
      {hint && <small>{hint}</small>}
    </label>
  );
}
function Input({
  label,
  value,
  onChange,
  hint,
  type = "text",
  disabled = false,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  hint?: string;
  type?: string;
  disabled?: boolean;
}) {
  return (
    <Field label={label} hint={hint}>
      <input
        type={type}
        disabled={disabled}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      />
    </Field>
  );
}
function Editor({
  label,
  value,
  onChange,
  hint,
  rows = 5,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  hint?: string;
  rows?: number;
}) {
  return (
    <Field label={label} hint={hint}>
      <textarea
        rows={rows}
        spellCheck={false}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      />
    </Field>
  );
}
function Choice({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: string;
  options: string[];
  onChange: (value: string) => void;
}) {
  return (
    <Field label={label}>
      <Select
        label={label}
        value={value}
        onChange={onChange}
        options={options.map((value) => ({ value, label: value }))}
      />
    </Field>
  );
}
function Card({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="mp-card">
      <h3>{title}</h3>
      {children}
    </section>
  );
}
function Button({
  children,
  onClick,
  disabled = false,
  danger = false,
}: {
  children: ReactNode;
  onClick: () => void;
  disabled?: boolean;
  danger?: boolean;
}) {
  return (
    <button
      type="button"
      className={`button compact ${danger ? "mp-danger" : ""}`}
      disabled={disabled}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

function objectResult(value: unknown): value is Record<string, any> {
  return (
    !!value &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    !isLosslessNumber(value)
  );
}
export function modelCell(value: unknown): string {
  if (value === undefined) return "Missing";
  if (value === "Null") return "SQL NULL";
  if (value === null) return "null";
  if (isLosslessNumber(value)) return String(value);
  if (objectResult(value) && Object.keys(value).length === 1) {
    const [tag, body] = Object.entries(value)[0];
    if (["Text", "Bool", "Int", "Float", "Timestamp"].includes(tag))
      return String(body);
    if (tag === "Date") return dateText(Number(String(body)));
    if (tag === "Time") return timeText(Number(String(body)));
    if (tag === "Json") return json(body);
  }
  return typeof value === "string" ? value : json(value);
}
/** Readable previews stay bounded; the closed native response remains lossless. */
export function ModelResult({ value }: { value: unknown }) {
  let columns: string[] = [];
  let rows: unknown[][] = [];
  let count = 0;
  const receipt =
    objectResult(value) &&
    typeof value.request_id === "string" &&
    typeof value.durable === "boolean" &&
    value.sequence !== undefined;
  if (Array.isArray(value)) {
    count = value.length;
    const preview = value.slice(0, 200);
    if (preview.every(objectResult)) {
      const search =
        preview.length > 0 &&
        preview.every(
          (item) => objectResult(item.row) && Array.isArray(item.key),
        );
      const records = search ? preview.map((item) => item.row) : preview;
      const fields = [
        ...new Set(records.flatMap((record) => Object.keys(record))),
      ].slice(0, 40);
      columns = search ? ["Key", "Score", ...fields] : fields;
      rows = records.map((record, i) =>
        search
          ? [
              preview[i].key,
              preview[i].score,
              ...fields.map((field) => record[field]),
            ]
          : fields.map((field) => record[field]),
      );
    } else {
      columns = ["Value"];
      rows = preview.map((item) => [item]);
    }
  } else if (
    objectResult(value) &&
    Array.isArray(value.columns) &&
    Array.isArray(value.rows)
  ) {
    columns = value.columns.slice(0, 40).map(String);
    count = value.rows.length;
    rows = value.rows
      .slice(0, 200)
      .map((row: unknown) => (Array.isArray(row) ? row.slice(0, 40) : [row]));
  } else if (objectResult(value) && objectResult(value.row)) {
    columns = Object.keys(value.row).slice(0, 40);
    count = 1;
    rows = [columns.map((column) => value.row[column])];
  }
  return (
    <>
      {receipt ? (
        <dl className="mp-receipt">
          <div>
            <dt>Status</dt>
            <dd>{value.durable ? "Durable commit" : "Memory-only commit"}</dd>
          </div>
          <div>
            <dt>Request ID</dt>
            <dd>{value.request_id}</dd>
          </div>
          <div>
            <dt>Sequence</dt>
            <dd>{String(value.sequence)}</dd>
          </div>
        </dl>
      ) : count > 0 && columns.length ? (
        <>
          <p className="mp-result-summary">
            {count} {count === 1 ? "record" : "records"}
            {count > rows.length ? ` · previewing ${rows.length}` : ""}
          </p>
          <div className="mp-result-table" tabIndex={0}>
            <table>
              <thead>
                <tr>
                  {columns.map((column, i) => (
                    <th key={i} scope="col">
                      {column}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {rows.map((row, i) => (
                  <tr key={i}>
                    {row.map((cell, j) => (
                      <td key={j} title={json(cell)}>
                        {modelCell(cell)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </>
      ) : Array.isArray(value) ? (
        <p className="mp-result-summary">No matching records.</p>
      ) : (
        <p className="mp-result-summary">
          {value === "Ok"
            ? "Operation completed."
            : objectResult(value) && value.row === null
              ? "Record not found."
              : modelCell(value)}
        </p>
      )}
      <details className="mp-native-result">
        <summary>Inspect typed native response</summary>
        <pre tabIndex={0}>{json(value, 2)}</pre>
      </details>
    </>
  );
}

export function collectionLogic(
  catalog: ModelCatalog | null,
  table: string,
): ModelCatalog | null {
  if (!catalog) return null;
  const routines = catalog.routines ?? [],
    triggers = (catalog.triggers ?? []).filter(
      (trigger) => trigger.table === table,
    );
  const references = new Map<
    string,
    { tables: Set<string>; calls: Set<string> }
  >();
  for (const routine of routines) {
    const tables = new Set<string>(),
      calls = new Set<string>();
    let remaining = 100000;
    const visit = (value: any, depth = 0) => {
      if (--remaining < 0 || depth > 128)
        throw Error("Routine inspection budget exceeded.");
      if (!value || typeof value !== "object") return;
      if (Array.isArray(value)) {
        value.forEach((child) => visit(child, depth + 1));
        return;
      }
      if (Object.hasOwn(value, "Literal")) return;
      if (typeof value.table === "string") tables.add(value.table);
      if (value.Call && typeof value.Call === "object") {
        const call = value.Call;
        if (typeof call.routine === "string") calls.add(call.routine);
        if (typeof call.name === "string") {
          calls.add(call.name);
          if (
            ["SEARCH_MATCH", "SEARCH_SCORE", "GRAPH_EXISTS"].includes(
              call.name.toUpperCase(),
            ) &&
            typeof call.args?.[0]?.Literal?.Text === "string"
          )
            tables.add(call.args[0].Literal.Text);
        }
      }
      Object.values(value).forEach((child) => visit(child, depth + 1));
    };
    visit(routine.body);
    references.set(routine.name, { tables, calls });
  }
  const visible = new Set<string>(
    triggers.map((trigger) => String(trigger.routine)),
  );
  for (const [name, refs] of references)
    if (refs.tables.has(table)) visible.add(name);
  for (let changed = true; changed; ) {
    changed = false;
    for (const [name, refs] of references) {
      if (visible.has(name)) {
        for (const called of refs.calls)
          if (references.has(called) && !visible.has(called)) {
            visible.add(called);
            changed = true;
          }
      } else if ([...refs.calls].some((called) => visible.has(called))) {
        visible.add(name);
        changed = true;
      }
    }
  }
  return {
    ...catalog,
    routines: routines.filter((routine) => visible.has(routine.name)),
    triggers,
  };
}

export function ModelPanels({
  workspace,
  tables,
  catalog,
  run,
  runCancel,
  busy,
  onRefresh,
  onTransactionChange,
  selectedTable,
  onSelectTable,
  onCreateCollection,
  collectionScoped = false,
  embedded = false,
  logicTab = "functions",
}: {
  workspace: ModelWorkspace;
  /** Logic tab shown first. */
  logicTab?: LogicTab;
  collectionScoped?: boolean;
  embedded?: boolean;
  selectedTable?: string;
  onSelectTable?: (name: string) => void;
  onCreateCollection?: () => void;
  tables: NativeTable[];
  catalog: ModelCatalog | null;
  run: Run;
  runCancel?: (transaction: string) => Promise<unknown>;
  busy: boolean;
  onRefresh: () => void;
  onTransactionChange?: (id: string | undefined) => void;
}) {
  const [selected, setSelected] = useState("");
  const [result, setResult] = useState<unknown>();
  const [error, setError] = useState("");
  const [working, setWorking] = useState(false);
  const [transaction, setTransaction] = useState<string>();
  const [uncertain, setUncertain] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [cancelled, setCancelled] = useState<string>();
  useEffect(() => {
    onTransactionChange?.(transaction);
  }, [transaction, onTransactionChange]);
  const visibleTables =
    workspace === "key-value"
      ? tables.filter((table) => table.storage === "MemoryOnly")
      : tables;
  const table =
    visibleTables.find((t) => t.name === (selectedTable ?? selected)) ??
    visibleTables[0];
  const context = `${workspace}:${workspace === "logic" && !collectionScoped ? "global" : (table?.name ?? "")}:${collectionScoped}`;
  const activeContext = useRef(context);
  activeContext.current = context;
  useEffect(() => {
    setResult(undefined);
    setError("");
  }, [context]);
  const locked = busy || working || cancelling;
  async function executeCancel() {
    if (!transaction || !runCancel || cancelling) return;
    const target = transaction;
    setCancelling(true);
    setError("");
    try {
      await runCancel(target);
      setCancelled(target);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setCancelling(false);
    }
  }
  async function execute(
    operation: unknown,
    independent = false,
    quiet = false,
  ) {
    // Background reads (completion while typing) leave the panel's state alone: no
    // busy lock, result, error banner or catalog refresh.
    if (quiet) return run(json(operation), undefined);
    const startedIn = activeContext.current;
    setError("");
    setWorking(true);
    try {
      if (
        uncertain &&
        !independent &&
        operation !== "Rollback" &&
        operation !== "Cancel"
      )
        throw Error(
          "Reconcile the unresolved outcome before running another operation in this transaction.",
        );
      const output = await run(
        typeof operation === "string" && operation.startsWith("{")
          ? operation
          : json(operation),
        independent ? undefined : transaction,
      );
      if (activeContext.current === startedIn) setResult(output);
      if (
        independent &&
        uncertain &&
        operation &&
        typeof operation === "object" &&
        "Outcome" in operation
      ) {
        const receipt = payload(output, "Outcome");
        if (
          receipt &&
          typeof receipt === "object" &&
          typeof receipt.request_id === "string"
        ) {
          setTransaction(undefined);
          setUncertain(false);
        }
      }
      onRefresh();
      return output;
    } catch (failure) {
      if (activeContext.current === startedIn)
        setError(failure instanceof Error ? failure.message : String(failure));
      throw failure;
    } finally {
      setWorking(false);
    }
  }
  function report(message: string) {
    setError(message);
  }
  async function transact(operation: unknown, kind: string) {
    try {
      const output = await execute(operation, kind === "Begin");
      if (kind === "Begin") {
        const id = String(payload(output, "Transaction"));
        modelInteger(id);
        setTransaction(id);
        setUncertain(false);
      }
      if (kind === "Commit" || kind === "Rollback") {
        setTransaction(undefined);
        setUncertain(false);
      }
      return output;
    } catch (failure) {
      if (kind === "Commit" || kind === "Rollback") {
        if (
          failure instanceof NativeRequestError &&
          failure.code &&
          !failure.unknown
        ) {
          setTransaction(undefined);
          setUncertain(false);
          onRefresh();
        } else setUncertain(true);
      }
      throw failure;
    }
  }
  return (
    <div className="model-panels">
      {(!embedded || transaction || locked) && (
        <header className="mp-toolbar">
          {!embedded && (
            <>
              {workspace === "key-value" && <MemoryStick size={17} />}
              <strong>
                {workspace === "key-value"
                  ? "Memory cache"
                  : workspace === "full-text"
                    ? "Full-text"
                    : workspace[0].toUpperCase() + workspace.slice(1)}
              </strong>
              {workspace !== "transactions" &&
                (workspace !== "logic" || collectionScoped) &&
                !!table && (
                  <Select
                    label="Collection"
                    value={table?.name ?? ""}
                    options={visibleTables.map((t) => ({
                      value: t.name,
                      label: t.name,
                    }))}
                    onChange={(name) => {
                      setSelected(name);
                      onSelectTable?.(name);
                    }}
                  />
                )}
              {table &&
                workspace !== "transactions" &&
                (workspace !== "logic" || collectionScoped) && (
                  <span className="mp-storage">{table.storage}</span>
                )}
            </>
          )}
          {transaction && (
            <span className={`mp-tx ${uncertain ? "mp-tx--uncertain" : ""}`}>
              Transaction {transaction}
              {uncertain
                ? " · outcome unresolved"
                : cancelled === transaction
                  ? " · cancellation requested"
                  : " · uncommitted"}
            </span>
          )}
          {transaction && (
            <Button
              danger
              disabled={!runCancel || cancelling || cancelled === transaction}
              onClick={() => void executeCancel()}
            >
              {cancelling
                ? "Signaling cancellation…"
                : "Cancel active transaction"}
            </Button>
          )}
          {locked && <span role="status">Working…</span>}
        </header>
      )}
      <div
        className={
          workspace === "logic" ? "mp-scroll mp-scroll--flush" : "mp-scroll"
        }
      >
        {error && (
          <div className="mp-error" role="alert">
            <AlertCircle size={15} />
            <span>{error}</span>
          </div>
        )}
        {uncertain && (
          <p className="mp-warning">
            Commit/rollback failed and the native transaction may have been
            consumed. Look up the retained request ID receipt before another
            mutation. No operation is replayed automatically.
          </p>
        )}
        <div hidden={workspace !== "transactions"}>
          <TransactionPanel
            transaction={transaction}
            uncertain={uncertain}
            execute={execute}
            transact={transact}
            busy={locked}
            report={report}
            onCancel={executeCancel}
            cancelDisabled={
              !transaction ||
              !runCancel ||
              cancelling ||
              cancelled === transaction
            }
          />
        </div>
        {workspace === "logic" && (
          <LogicPanel
            key={`${collectionScoped ? (table?.name ?? "empty") : "global"}:${collectionScoped}`}
            table={table}
            tables={tables}
            collectionScoped={collectionScoped}
            initialTab={logicTab}
            availableRoutines={catalog?.routines}
            catalog={
              collectionScoped
                ? table
                  ? collectionLogic(catalog, table.name)
                  : null
                : catalog
            }
            execute={execute}
            busy={locked}
          />
        )}
        {workspace !== "transactions" &&
          workspace !== "logic" &&
          (table ? (
            <div key={`${workspace}:${table.name}`}>
              {workspace === "key-value" && (
                <KeyValuePanel table={table} execute={execute} busy={locked} />
              )}
              {workspace === "json" && (
                <JsonPanel
                  table={table}
                  catalog={catalog}
                  execute={execute}
                  busy={locked}
                />
              )}
              {workspace === "full-text" && (
                <SearchPanel
                  table={table}
                  execute={execute}
                  busy={locked}
                  canManage={!!catalog}
                />
              )}
            </div>
          ) : workspace === "key-value" ? (
            <div className="mp-memory-empty">
              <MemoryStick size={34} />
              <h2>No memory caches yet</h2>
              <p>
                Create a memory-only collection to browse typed keys, set
                values, and manage record expiry.
              </p>
              {onCreateCollection && (
                <Button disabled={locked} onClick={onCreateCollection}>
                  <Plus size={14} />
                  Create memory cache
                </Button>
              )}
            </div>
          ) : (
            <p className="mp-empty">
              Create a collection to use this workspace.
            </p>
          ))}
        <div hidden={workspace !== "transactions"}>
          <CopyPanel
            tables={tables}
            run={(operation) => execute(operation, true)}
            busy={locked}
          />
        </div>
        {(workspace !== "key-value" || !!table) && (
          <section className="mp-result" aria-label="Operation result">
            <div>
              <strong>Result</strong>
              <span>Exact native output · no query replay</span>
            </div>
            {result === undefined ? (
              <p>Run an operation to inspect its result.</p>
            ) : (
              <ModelResult value={result} />
            )}
          </section>
        )}
      </div>
    </div>
  );
}

function KeyValuePanel({
  table,
  execute,
  busy,
}: {
  table: NativeTable;
  execute: Execute;
  busy: boolean;
}) {
  const [key, setKey] = useState('[{"Text":"key"}]');
  const [start, setStart] = useState("");
  const [end, setEnd] = useState("");
  const [limit, setLimit] = useState("200");
  const [ttl, setTtl] = useState("60000");
  const [remaining, setRemaining] = useState<string>();
  const [loaded, setLoaded] = useState<{
    row: Record<string, unknown>;
    version: unknown;
  }>();
  const [modal, setModal] = useState<"insert" | "put" | "patch" | "cas">();
  const [confirm, setConfirm] = useState(false);
  const [localError, setLocalError] = useState("");
  async function attempt(job: () => Promise<unknown>) {
    setLocalError("");
    try {
      return await job();
    } catch (e) {
      setLocalError(e instanceof Error ? e.message : String(e));
      throw e;
    }
  }
  return (
    <div className="mp-grid">
      <Card title="Lookup and versioned edits">
        <p className="mp-note">
          Canonical primary key: {table.primary_key.join(", ")}. Keys are typed
          values in column order.
        </p>
        <Editor
          label="Tagged key"
          value={key}
          onChange={(value) => {
            setKey(value);
            setLoaded(undefined);
            setConfirm(false);
          }}
          rows={2}
        />
        <div className="mp-actions">
          <Button
            disabled={busy}
            onClick={() =>
              action(() =>
                attempt(async () => {
                  setLoaded(undefined);
                  const output = payload(
                    await execute({
                      Get: { table: table.name, key: modelKey(key) },
                    }),
                    "Record",
                  );
                  if (output?.row) setLoaded(output);
                }),
              )
            }
          >
            Get record
          </Button>
          <Button disabled={busy} onClick={() => setModal("insert")}>
            <Plus size={13} />
            Insert
          </Button>
          <Button disabled={busy} onClick={() => setModal("put")}>
            Put / replace
          </Button>
          <Button disabled={busy || !loaded} onClick={() => setModal("patch")}>
            Edit fields
          </Button>
          <Button disabled={busy || !loaded} onClick={() => setModal("cas")}>
            Compare-and-set
          </Button>
        </div>
        <label className="mp-check">
          <input
            type="checkbox"
            checked={confirm}
            onChange={(e) => setConfirm(e.target.checked)}
          />
          Confirm deletion of this exact key
        </label>
        <Button
          danger
          disabled={busy || !confirm}
          onClick={() =>
            action(() =>
              attempt(async () => {
                await execute({
                  Delete: { table: table.name, key: modelKey(key) },
                });
                setLoaded(undefined);
                setConfirm(false);
              }),
            )
          }
        >
          <Trash2 size={13} />
          Delete record
        </Button>
      </Card>
      {table.storage === "MemoryOnly" && (
        <Card title="Key expiry">
          <Input
            label="Time to live (milliseconds)"
            value={ttl}
            onChange={setTtl}
            hint="Maximum 365 days. Zero deletes the key. Existing snapshots remain consistent; new snapshots expire due keys."
          />
          <div className="mp-actions">
            <Button
              disabled={busy}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    const value = await execute({
                      Ttl: { table: table.name, key: modelKey(key) },
                    });
                    const ms = String(value.Int ?? value.Value?.Int);
                    setRemaining(
                      ms === "-2"
                        ? "Key missing or unavailable"
                        : ms === "-1"
                          ? "No expiry"
                          : ms + " ms remaining",
                    );
                  }),
                )
              }
            >
              Inspect expiry
            </Button>
            <Button
              disabled={busy}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    await execute({
                      Expire: {
                        table: table.name,
                        key: modelKey(key),
                        ttl_ms: modelInteger(ttl, 31536000000n),
                      },
                    });
                    setRemaining(undefined);
                    setLoaded(undefined);
                  }),
                )
              }
            >
              Set expiry
            </Button>
            <Button
              disabled={busy}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    await execute({
                      Expire: {
                        table: table.name,
                        key: modelKey(key),
                        ttl_ms: null,
                      },
                    });
                    setRemaining("No expiry");
                    setLoaded(undefined);
                  }),
                )
              }
            >
              Clear expiry
            </Button>
          </div>
          {remaining && <p role="status">{remaining}</p>}
          <p className="mp-note">
            Expiry is core-enforced for memory-only collections without foreign
            keys, relationship endpoints, or attached triggers.
          </p>
        </Card>
      )}
      <Card title="Range and scan">
        <Input
          label="Start key (optional)"
          value={start}
          onChange={setStart}
          hint="Leave blank for the beginning. Native range boundaries are applied by the core."
        />
        <Input label="End key (optional)" value={end} onChange={setEnd} />
        <Input label="Row limit" value={limit} onChange={setLimit} />
        <div className="mp-actions">
          <Button
            disabled={busy}
            onClick={() =>
              action(() =>
                attempt(() =>
                  execute({
                    Range: {
                      table: table.name,
                      start: start.trim() ? modelKey(start) : null,
                      end: end.trim() ? modelKey(end) : null,
                      limit: modelInteger(limit, 1000n),
                    },
                  }),
                ),
              )
            }
          >
            Browse range
          </Button>
          <Button
            disabled={busy}
            onClick={() =>
              action(() => execute({ Scan: { table: table.name } }))
            }
          >
            Scan collection
          </Button>
        </div>
      </Card>
      {localError && (
        <p className="mp-error" role="alert">
          {localError}
        </p>
      )}
      {modal && (
        <RecordForm
          table={table}
          row={modal === "patch" || modal === "cas" ? loaded?.row : undefined}
          version={loaded?.version}
          mode={modal === "put" ? "insert" : modal}
          busy={busy}
          onClose={() => setModal(undefined)}
          onSave={async (operation) => {
            const parsed =
              typeof operation === "string"
                ? parseModelJSON(operation)
                : operation;
            const native =
              modal === "put"
                ? { Put: (parsed as { Insert: unknown }).Insert }
                : parsed;
            const output = await execute(native);
            if (modal === "cas" && payload(output, "Value")?.Bool === false)
              throw Error(
                "Version conflict. Reload and review the latest record.",
              );
            setLoaded(undefined);
            return output;
          }}
        />
      )}
    </div>
  );
}

function JsonPanel({
  table,
  catalog,
  execute,
  busy,
}: {
  table: NativeTable;
  catalog: ModelCatalog | null;
  execute: Execute;
  busy: boolean;
}) {
  const fields = table.columns
    .filter(
      (c) =>
        (typeof c.data_type === "object" &&
          c.data_type &&
          "Json" in c.data_type) ||
        c.data_type === "Json",
    )
    .map((c) => c.name);
  const [field, setField] = useState(fields[0] ?? "");
  const [key, setKey] = useState('[{"Text":"key"}]');
  const [path, setPath] = useState("$");
  const [replacement, setReplacement] = useState("null");
  const [remove, setRemove] = useState(false);
  const [name, setName] = useState("");
  const [version, setVersion] = useState("1");
  const [schema, setSchema] = useState('{"type":"object"}');
  const [error, setError] = useState("");
  const [indexName, setIndexName] = useState("");
  const [indexType, setIndexType] = useState('"Text"');
  async function attempt(job: () => Promise<unknown>) {
    setError("");
    try {
      return await job();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      throw e;
    }
  }
  return (
    <div className="mp-grid">
      <Card title="Document and path editing">
        <Choice
          label="JSON column"
          value={field}
          options={fields}
          onChange={setField}
        />
        <Editor
          label="Tagged primary key"
          value={key}
          onChange={setKey}
          rows={2}
        />
        <Input
          label="JSON path"
          value={path}
          onChange={setPath}
          hint="Core JSON path syntax, starting with $."
        />
        <label className="mp-check">
          <input
            type="checkbox"
            checked={remove}
            onChange={(e) => setRemove(e.target.checked)}
          />
          Remove this path
        </label>
        {!remove && (
          <Editor
            label="Replacement JSON"
            value={replacement}
            onChange={setReplacement}
            hint="JSON null is a value; removal sends no replacement."
          />
        )}
        <Button
          disabled={busy || !field}
          onClick={() =>
            action(() =>
              attempt(() =>
                execute({
                  PatchJson: {
                    table: table.name,
                    key: modelKey(key),
                    field,
                    path,
                    replacement: remove
                      ? null
                      : { Json: parseModelJSON(replacement) },
                  },
                }),
              ),
            )
          }
        >
          Save JSON path
        </Button>
      </Card>
      {catalog && (
        <Card title="Registered schemas">
          <Input label="Schema name" value={name} onChange={setName} />
          <Input label="Schema version" value={version} onChange={setVersion} />
          <Editor
            label="JSON Schema"
            value={schema}
            onChange={setSchema}
            rows={7}
          />
          <div className="mp-actions">
            <Button
              disabled={busy || !name.trim()}
              onClick={() =>
                action(() =>
                  attempt(() =>
                    execute({
                      RegisterJsonSchema: {
                        name: name.trim(),
                        version: modelInteger(version),
                        schema: parseModelJSON(schema),
                      },
                    }),
                  ),
                )
              }
            >
              Register version
            </Button>
            <Button
              disabled={busy || !field || !name.trim()}
              onClick={() =>
                action(() =>
                  attempt(() =>
                    execute({
                      MigrateJsonSchema: {
                        table: table.name,
                        field,
                        name: name.trim(),
                        version: modelInteger(version),
                      },
                    }),
                  ),
                )
              }
            >
              Validate and apply to column
            </Button>
          </div>
          <p className="mp-note">
            Applies a registered schema after validating existing data. Does not
            invent document conversions.
          </p>
          <div className="mp-object-list">
            {Object.entries(catalog?.schemas ?? {}).map(
              ([registered, versions]) => (
                <button
                  type="button"
                  key={registered}
                  onClick={() => {
                    const first = Object.keys(versions)[0];
                    setName(registered);
                    if (first) {
                      setVersion(first);
                      setSchema(json(versions[first], 2));
                    }
                  }}
                >
                  {registered}
                  <span>{Object.keys(versions).join(", ")}</span>
                </button>
              ),
            )}
          </div>
        </Card>
      )}
      {catalog && (
        <Card title="JSON-path index">
          <Input label="Index name" value={indexName} onChange={setIndexName} />
          <Choice
            label="Indexed column"
            value={field}
            options={fields}
            onChange={setField}
          />
          <Input label="Indexed path" value={path} onChange={setPath} />
          <Editor
            label="Native index data type"
            value={indexType}
            onChange={setIndexType}
            rows={2}
            hint={'For example "Text", "Int", or a complete typed definition.'}
          />
          <Button
            disabled={busy || !indexName || !field}
            onClick={() =>
              action(() =>
                attempt(() =>
                  execute({
                    CreateJsonIndex: {
                      table: table.name,
                      index: {
                        name: indexName,
                        field,
                        path,
                        data_type: parseModelJSON(indexType),
                        state: "Building",
                      },
                    },
                  }),
                ),
              )
            }
          >
            Create path index
          </Button>
          <pre>{json(table.json_indexes ?? [], 2)}</pre>
        </Card>
      )}
      {error && (
        <p className="mp-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}

type SearchDefinition = {
  name: string;
  fields: Record<string, unknown>;
  stop_words: string[];
  k1: unknown;
  b: unknown;
  analyzer?: string;
};
function SearchPanel({
  table,
  execute,
  busy,
  canManage,
}: {
  table: NativeTable;
  execute: Execute;
  busy: boolean;
  canManage: boolean;
}) {
  const indexes = (table.search ?? []) as SearchDefinition[];
  const [selected, setSelected] = useState(indexes[0]?.name ?? "");
  const [name, setName] = useState("");
  const [analyzer, setAnalyzer] = useState("unicode_v1");
  const [weights, setWeights] = useState<Record<string, string>>({});
  const [stopWords, setStopWords] = useState("");
  const [k1, setK1] = useState("1.2");
  const [b, setB] = useState("0.75");
  const [editing, setEditing] = useState(false);
  const [confirmed, setConfirmed] = useState(false);
  const [error, setError] = useState("");
  async function attempt(job: () => Promise<unknown>) {
    setError("");
    try {
      return await job();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      throw e;
    }
  }
  function load(index: SearchDefinition) {
    setName(index.name);
    setWeights(
      Object.fromEntries(
        Object.entries(index.fields).map(([k, v]) => [k, String(v)]),
      ),
    );
    setStopWords(index.stop_words.join("\n"));
    setK1(String(index.k1));
    setB(String(index.b));
    setAnalyzer(index.analyzer ?? "unicode_v1");
    setEditing(true);
    setConfirmed(false);
  }
  function definition() {
    const fields = Object.fromEntries(
      Object.entries(weights)
        .filter(([, weight]) => weight !== "")
        .map(([field, weight]) => {
          const n = Number(weight);
          if (!Number.isFinite(n) || n <= 0)
            throw Error("Weights must be positive finite numbers.");
          return [field, parseModelJSON(weight)];
        }),
    );
    if (!Object.keys(fields).length)
      throw Error("Select at least one indexed field.");
    if (
      !Number.isFinite(Number(k1)) ||
      Number(k1) <= 0 ||
      !Number.isFinite(Number(b)) ||
      Number(b) < 0 ||
      Number(b) > 1
    )
      throw Error("BM25 k1 must be positive; b must be within 0..1.");
    return {
      name: name.trim(),
      fields,
      stop_words: [
        ...new Set(
          stopWords
            .split(/\n/)
            .map((v) => v.trim())
            .filter(Boolean),
        ),
      ],
      k1: parseModelJSON(k1),
      b: parseModelJSON(b),
      analyzer,
    };
  }
  return (
    <div className="mp-grid">
      <Card title="Search">
        {indexes.length ? (
          <Choice
            label="Search index"
            value={selected}
            options={indexes.map((i) => i.name)}
            onChange={(value) => {
              setSelected(value);
              setConfirmed(false);
            }}
          />
        ) : (
          <Input
            label="Search index name"
            value={selected}
            onChange={setSelected}
            hint="Enter an index name authorized for this collection."
          />
        )}
        <div className="mp-object-list">
          {indexes.map((index) => (
            <button type="button" key={index.name} onClick={() => load(index)}>
              {index.name}
              <span>Edit definition</span>
            </button>
          ))}
        </div>
      </Card>
      {selected && (
        <section className="mp-card sv-card">
          <h3>Search {selected}</h3>
          <SearchView
            key={`${table.name}:${selected}`}
            table={table.name}
            index={selected}
            indexFields={Object.keys(
              indexes.find((index) => index.name === selected)?.fields ?? {},
            )}
            columns={table.columns.map((column) => column.name)}
            histogramColumns={table.columns
              .filter(
                (column) =>
                  column.data_type === "Int" ||
                  column.data_type === "Timestamp",
              )
              .map((column) => column.name)}
            execute={execute}
            cell={modelCell}
          />
        </section>
      )}
      {canManage && (
        <Card title={editing ? "Edit search index" : "Create search index"}>
          <Input
            label="Index name"
            value={name}
            onChange={setName}
            disabled={editing}
          />
          <p className="mp-note">Enable fields and set their ranking weight.</p>
          <div className="mp-weight-fields">
            {table.columns
              .filter((c) => c.data_type === "Text")
              .map((c) => (
                <label key={c.name}>
                  <input
                    type="checkbox"
                    checked={weights[c.name] !== undefined}
                    onChange={(e) =>
                      setWeights((current) => {
                        const next = { ...current };
                        if (e.target.checked) next[c.name] = "1";
                        else delete next[c.name];
                        return next;
                      })
                    }
                  />
                  <span>{c.name}</span>
                  <input
                    aria-label={`${c.name} weight`}
                    value={weights[c.name] ?? ""}
                    disabled={weights[c.name] === undefined}
                    onChange={(e) =>
                      setWeights({ ...weights, [c.name]: e.target.value })
                    }
                  />
                </label>
              ))}
          </div>
          <Editor
            label="Stop words (one per line)"
            value={stopWords}
            onChange={setStopWords}
            rows={3}
          />
          <Choice
            label="Analyzer"
            value={analyzer}
            options={SEARCH_ANALYZERS}
            onChange={setAnalyzer}
          />
          <p className="mp-note">
            unicode_v1 splits words and lowercases; folded_v1 also strips
            accents; language analyzers also stem. Fixed once created: changing
            it rebuilds the index.
          </p>
          <div className="mp-inline">
            <Input label="BM25 k1" value={k1} onChange={setK1} />
            <Input label="BM25 b" value={b} onChange={setB} />
          </div>
          {editing && (
            <p className="mp-warning">
              Editing replaces the index definition and rebuilds its derived
              data atomically.
            </p>
          )}
          <div className="mp-actions">
            <Button
              disabled={busy || !name.trim()}
              onClick={() =>
                action(() =>
                  attempt(() =>
                    execute({
                      [editing ? "ReplaceSearchIndex" : "CreateSearchIndex"]: {
                        table: table.name,
                        index: definition(),
                      },
                    }),
                  ),
                )
              }
            >
              {editing ? "Save index changes" : "Create index"}
            </Button>
            {editing && (
              <Button
                onClick={() => {
                  setEditing(false);
                  setName("");
                  setWeights({});
                }}
                disabled={busy}
              >
                New index
              </Button>
            )}
          </div>
        </Card>
      )}
      {canManage && (
        <Card title="Index maintenance">
          <Choice
            label="Index to remove"
            value={selected}
            options={indexes.map((i) => i.name)}
            onChange={(value) => {
              setSelected(value);
              setConfirmed(false);
            }}
          />
          <label className="mp-check">
            <input
              type="checkbox"
              checked={confirmed}
              onChange={(e) => setConfirmed(e.target.checked)}
            />
            Confirm removal of {selected || "selected index"}
          </label>
          <div className="mp-actions">
            <Button
              danger
              disabled={busy || !selected || !confirmed}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    await execute({
                      DropIndex: { table: table.name, name: selected },
                    });
                    setConfirmed(false);
                  }),
                )
              }
            >
              Drop selected index
            </Button>
            <Button
              disabled={busy}
              onClick={() =>
                action(() => execute({ RebuildIndexes: { table: table.name } }))
              }
            >
              Rebuild all collection indexes
            </Button>
          </div>
        </Card>
      )}
      {error && (
        <p className="mp-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}

export function routineStatement(
  kind: string,
  name: string,
  params: Array<{ name: string; type: string }>,
  returns: string,
  body: string,
): string {
  if (kind !== "Function" && kind !== "Procedure")
    throw Error("Unsupported routine kind.");
  if (!name.trim()) throw Error("Routine name is required.");
  const identifier = (value: string) => `"${value.replaceAll('"', '""')}"`;
  const allowed = new Set([
    "BOOL",
    "BOOLEAN",
    "INTEGER",
    "INT",
    "BIGINT",
    "FLOAT",
    "DOUBLE",
    "TEXT",
    "BYTEA",
    "UUID",
    "TIMESTAMP",
    "JSON",
    "TRIGGER",
  ]);
  function type(value: string) {
    if (!allowed.has(value.toUpperCase()))
      throw Error(
        "Use a supported SQL type; use native definition mode for structured types.",
      );
    return value.toUpperCase();
  }
  if (
    new Set(params.map((p) => p.name)).size !== params.length ||
    params.some((p) => !p.name.trim())
  )
    throw Error("Parameter names must be present and unique.");
  if (!body.trim()) throw Error("SQL body is required.");
  return `CREATE ${kind === "Procedure" ? "PROCEDURE" : "FUNCTION"} ${identifier(name)}(${params.map((p) => `${identifier(p.name)} ${type(p.type)}`).join(", ")})${kind === "Procedure" ? "" : ` RETURNS ${type(returns)}`} LANGUAGE CORE_SQL AS '${body.replaceAll("'", "''")}'`;
}
export function routineSourceOperation(
  source: string,
  stale: boolean,
  reviewed: boolean,
): unknown {
  if (stale && !reviewed)
    throw Error(
      "Review stale source against the current compiled definition before recompiling.",
    );
  if (!source.trim()) throw Error("SQL source is required.");
  return { Sql: { query: source, params: [] } };
}
export function logicGroups(catalog: ModelCatalog) {
  const routines = catalog.routines ?? [];
  return {
    functions: routines.filter(
      (routine) => catalog.routine_kinds?.[routine.name] === "Function",
    ),
    procedures: routines.filter(
      (routine) => catalog.routine_kinds?.[routine.name] === "Procedure",
    ),
    native: routines.filter(
      (routine) =>
        !["Function", "Procedure"].includes(
          catalog.routine_kinds?.[routine.name] ?? "Native",
        ),
    ),
    triggers: catalog.triggers ?? [],
  };
}
export function triggerSaveOperation(
  trigger: Record<string, unknown> & { name: string },
  originalName?: string,
): unknown {
  if (originalName && trigger.name !== originalName)
    throw Error(
      "An existing trigger name is immutable. Create a new trigger to use another name.",
    );
  return originalName
    ? {
        AtomicBatch: {
          operations: [
            { DropTrigger: { name: originalName } },
            { RegisterTrigger: trigger },
          ],
        },
      }
    : { RegisterTrigger: trigger };
}
type LogicTab = "functions" | "procedures" | "triggers";
function LogicPanel({
  table,
  tables,
  catalog,
  execute,
  busy,
  collectionScoped = false,
  availableRoutines,
  initialTab,
}: {
  initialTab: LogicTab;
  table?: NativeTable;
  tables: NativeTable[];
  collectionScoped?: boolean;
  availableRoutines?: ModelCatalog["routines"];
  catalog: ModelCatalog | null;
  execute: Execute;
  busy: boolean;
}) {
  const [form, setForm] = useState<"function" | "procedure" | "trigger" | null>(
    null,
  );
  const [tab, setTab] = useState<LogicTab>(initialTab);
  const [page, setPage] = useState(0),
    [pageSize, setPageSize] = useState(25);
  const [search, setSearch] = useState({
    functions: "",
    procedures: "",
    triggers: "",
  });
  const [kind, setKind] = useState("Function"),
    [name, setName] = useState("");
  const [params, setParams] = useState<Array<{ name: string; type: string }>>(
      [],
    ),
    [returns, setReturns] = useState("INTEGER");
  const [body, setBody] = useState("BEGIN\n  RETURN 1;\nEND"),
    [native, setNative] = useState(false);
  const [definition, setDefinition] = useState(
    '{"name":"routine","params":[],"param_types":[],"return_type":"Int","read_only":true,"body":[{"Return":{"Literal":{"Int":1}}}]}',
  );
  const [source, setSource] = useState(""),
    [sourceEditing, setSourceEditing] = useState(false),
    [loadedName, setLoadedName] = useState(""),
    [reviewed, setReviewed] = useState(false);
  const [triggerName, setTriggerName] = useState(""),
    [triggerTable, setTriggerTable] = useState(
      table?.name ?? tables[0]?.name ?? "",
    ),
    [loadedTrigger, setLoadedTrigger] = useState("");
  const [event, setEvent] = useState("Insert"),
    [timing, setTiming] = useState("Before"),
    [order, setOrder] = useState("0"),
    [routine, setRoutine] = useState("");
  const [dropName, setDropName] = useState(""),
    [dropTrigger, setDropTrigger] = useState(""),
    [confirm, setConfirm] = useState(false),
    [args, setArgs] = useState("[]"),
    [toolsOpen, setToolsOpen] = useState(false),
    [error, setError] = useState("");
  const routines = catalog?.routines ?? [],
    triggers = catalog?.triggers ?? [];
  const stale =
    !!loadedName && !!catalog?.routine_source_stale?.includes(loadedName);
  async function attempt(job: () => Promise<unknown>) {
    setError("");
    try {
      return await job();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      throw failure;
    }
  }
  function addRoutine(category: "Function" | "Procedure") {
    setKind(category);
    setName("");
    setParams([]);
    setReturns("INTEGER");
    setBody(category === "Function" ? "BEGIN\n  RETURN 1;\nEND" : "BEGIN\nEND");
    setNative(false);
    setSourceEditing(false);
    setSource("");
    setLoadedName("");
    setReviewed(false);
    setError("");
    setForm(category === "Function" ? "function" : "procedure");
  }
  function editRoutine(value: Record<string, unknown> & { name: string }) {
    const category = catalog?.routine_kinds?.[value.name];
    setKind(category === "Procedure" ? "Procedure" : "Function");
    setName(value.name);
    setLoadedName(value.name);
    setReviewed(false);
    setDefinition(json(value, 2));
    const original = catalog?.routine_sources?.[value.name];
    setNative(!original);
    setSourceEditing(!!original);
    setSource(original ?? "");
    setDropName(value.name);
    setConfirm(false);
    setError("");
    setForm(category === "Procedure" ? "procedure" : "function");
  }
  function addTrigger() {
    setTriggerName("");
    setTriggerTable(table?.name ?? tables[0]?.name ?? "");
    setLoadedTrigger("");
    setEvent("Insert");
    setTiming("Before");
    setOrder("0");
    setRoutine("");
    setError("");
    setForm("trigger");
  }
  function editTrigger(value: Record<string, unknown> & { name: string }) {
    setTriggerName(value.name);
    setLoadedTrigger(value.name);
    setTriggerTable(String(value.table));
    setEvent(String(value.event));
    setTiming(String(value.timing));
    setOrder(String(value.order));
    setRoutine(String(value.routine));
    setDropTrigger(value.name);
    setConfirm(false);
    setError("");
    setForm("trigger");
  }
  const matching = (value: { name: string }, term: string) =>
    value.name.toLowerCase().includes(term.toLowerCase());
  function signature(value: Record<string, unknown>) {
    const names = Array.isArray(value.params) ? value.params : [],
      types = Array.isArray(value.param_types) ? value.param_types : [];
    return `(${names.map((name, i) => `${String(name)}: ${typeof types[i] === "string" ? types[i] : json(types[i])}`).join(", ")})${value.return_type ? ` → ${typeof value.return_type === "string" ? value.return_type : json(value.return_type)}` : ""}`;
  }
  function routineRow(
    value: Record<string, unknown> & { name: string },
    unclassified = false,
  ) {
    return (
      <tr key={value.name}>
        <th scope="row">
          <code>{value.name}</code>
          {unclassified && <small>Native definition · kind unspecified</small>}
          {catalog?.routine_source_stale?.includes(value.name) && (
            <small className="mp-stale-source">SQL source needs review</small>
          )}
        </th>
        <td>{signature(value)}</td>
        <td>
          <div className="mp-actions">
            <Button disabled={busy} onClick={() => editRoutine(value)}>
              Edit
            </Button>
            <Button
              disabled={busy}
              onClick={() => {
                setDropName(value.name);
                setDropTrigger("");
                setConfirm(false);
                setToolsOpen(true);
              }}
            >
              Call / remove
            </Button>
          </div>
        </td>
      </tr>
    );
  }
  if (!catalog)
    return (
      <Card title="Call an authorized routine">
        <Input label="Routine name" value={dropName} onChange={setDropName} />
        <Editor label="Typed call arguments" value={args} onChange={setArgs} />
        <Button
          disabled={busy || !dropName}
          onClick={() =>
            action(() =>
              attempt(() => {
                const values = parseModelJSON(args);
                if (!Array.isArray(values))
                  throw Error("Arguments must be an array of tagged values.");
                return execute({ Call: { routine: dropName, args: values } });
              }),
            )
          }
        >
          Call routine
        </Button>
        <p className="mp-note">
          Routine definitions and trigger administration require administrator
          inspection.
        </p>
        {error && (
          <p className="mp-error" role="alert">
            {error}
          </p>
        )}
      </Card>
    );
  const groups = logicGroups(catalog),
    functions = groups.functions.filter((value) =>
      matching(value, search.functions),
    ),
    unknown = groups.native.filter((value) =>
      matching(value, search.functions),
    ),
    procedures = groups.procedures.filter((value) =>
      matching(value, search.procedures),
    ),
    visibleTriggers = groups.triggers.filter((value) =>
      matching(value, search.triggers),
    );
  const triggerTables = [
    ...new Set([
      ...tables.map((table) => table.name),
      ...(triggerTable ? [triggerTable] : []),
    ]),
  ];
  // One list per tab, paged like the Data grid; unclassified native routines follow functions.
  const entry =
    (unclassified: boolean) => (value: (typeof routines)[number]) => ({
      value: value as Record<string, unknown> & { name: string },
      unclassified,
    });
  const kinds = [
    {
      id: "functions",
      label: "Functions",
      icon: SquareFunction,
      count: groups.functions.length + groups.native.length,
      find: "Find a function or native routine",
      add: "Add function",
      none: "No matching functions or native routines.",
      empty: "No functions yet.",
      rows: [...functions.map(entry(false)), ...unknown.map(entry(true))],
    },
    {
      id: "procedures",
      label: "Procedures",
      icon: ListOrdered,
      count: groups.procedures.length,
      find: "Find a procedure",
      add: "Add procedure",
      none: "No matching procedures.",
      empty: "No procedures yet.",
      rows: procedures.map(entry(false)),
    },
    {
      id: "triggers",
      label: "Triggers",
      icon: Zap,
      count: groups.triggers.length,
      find: "Find a trigger",
      add: "Add trigger",
      none: "No matching triggers.",
      empty: "No triggers yet.",
      rows: visibleTriggers.map(entry(false)),
    },
  ] as const;
  const active = kinds.find((kind) => kind.id === tab)!;
  const listed = active.rows;
  const pages = Math.max(1, Math.ceil(listed.length / pageSize));
  const current = Math.min(page, pages - 1);
  const first = current * pageSize;
  const shown = listed.slice(first, first + pageSize);
  return (
    <div className="mp-logic">
      {collectionScoped && table && (
        <p className="mp-note">
          Logic for {table.name}. Related routines may be shared by other
          collections. Recompiling SQL changes the shared definition.
        </p>
      )}
      <div className="tabs" role="tablist" aria-label="Logic kinds">
        {kinds.map((kind) => (
          <button
            key={kind.id}
            type="button"
            role="tab"
            aria-selected={tab === kind.id}
            className={tab === kind.id ? "tab active" : "tab"}
            onClick={() => {
              setTab(kind.id);
              setPage(0);
            }}
          >
            <kind.icon size={15} />
            {kind.label}
            <span className="mp-logic-count">{kind.count}</span>
          </button>
        ))}
      </div>
      <div className="table-toolbar mp-category-toolbar">
        <label className="input-group mp-logic-search">
          <Search size={15} aria-hidden="true" />
          <input
            aria-label={active.find}
            placeholder={`${active.find}…`}
            value={search[tab]}
            onChange={(event) => {
              setSearch({ ...search, [tab]: event.target.value });
              setPage(0);
            }}
          />
        </label>
        {tab === "functions" && groups.native.length > 0 && (
          <span className="mp-native-count">
            {groups.native.length} unclassified native
          </span>
        )}
        <Button
          disabled={busy || (tab === "triggers" && !tables.length)}
          onClick={() =>
            tab === "triggers"
              ? addTrigger()
              : addRoutine(tab === "functions" ? "Function" : "Procedure")
          }
        >
          <Plus size={13} />
          {active.add}
        </Button>
      </div>
      {tab === "triggers" && !tables.length && (
        <p className="mp-note">
          A trigger needs a collection. Functions and procedures can be managed
          without collections.
        </p>
      )}
      <div className="mp-logic-table-scroll">
        <table className="mp-logic-table" aria-label={active.label}>
          <thead>
            <tr>
              <th scope="col">Name</th>
              {tab === "triggers" ? (
                <>
                  <th scope="col">Collection / event</th>
                  <th scope="col">Routine</th>
                </>
              ) : (
                <th scope="col">Signature</th>
              )}
              <th scope="col">Actions</th>
            </tr>
          </thead>
          <tbody>
            {tab === "triggers"
              ? shown.map(({ value }) => (
                  <tr key={value.name}>
                    <th scope="row">
                      <code>{value.name}</code>
                    </th>
                    <td>
                      {String(value.table)}
                      <small>
                        {String(value.timing)} {String(value.event)} · order{" "}
                        {String(value.order)}
                      </small>
                    </td>
                    <td>
                      <code>{String(value.routine)}</code>
                    </td>
                    <td>
                      <div className="mp-actions">
                        <Button
                          disabled={busy}
                          onClick={() => editTrigger(value)}
                        >
                          Edit
                        </Button>
                        <Button
                          disabled={busy}
                          onClick={() => {
                            setDropTrigger(value.name);
                            setDropName("");
                            setConfirm(false);
                            setToolsOpen(true);
                          }}
                        >
                          Remove
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))
              : shown.flatMap(({ value, unclassified }, position) => [
                  unclassified && !shown[position - 1]?.unclassified && (
                    <tr className="mp-list-group" key="unclassified">
                      <th colSpan={3}>
                        Unclassified native routines · no SQL kind is inferred
                      </th>
                    </tr>
                  ),
                  routineRow(value, unclassified),
                ])}
            {!shown.length && (
              <tr>
                <td
                  colSpan={tab === "triggers" ? 4 : 3}
                  className="mp-list-empty"
                >
                  {search[tab] ? active.none : active.empty}
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      <div className="pagination">
        <span>
          {listed.length
            ? `${first + 1}–${first + shown.length} of ${listed.length}`
            : "0"}{" "}
          {search[tab] ? "matching " : ""}
          {active.label.toLowerCase()}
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
              options={[25, 50, 100].map((size) => ({
                value: String(size),
                label: String(size),
              }))}
              align="end"
            />
          </div>
          <button
            type="button"
            className="icon"
            aria-label="Previous page"
            disabled={!current}
            onClick={() => setPage(current - 1)}
          >
            <ChevronLeft size={15} />
          </button>
          <span>
            Page {current + 1} of {pages}
          </span>
          <button
            type="button"
            className="icon"
            aria-label="Next page"
            disabled={current >= pages - 1}
            onClick={() => setPage(current + 1)}
          >
            <ChevronRight size={15} />
          </button>
        </div>
      </div>
      {(form === "function" || form === "procedure") && (
        <Dialog
          busy={busy}
          onClose={() => setForm(null)}
          closeLabel="Close logic editor"
          className="mp-logic-dialog"
          title={
            loadedName
              ? `Edit ${loadedName}`
              : kind === "Procedure"
                ? "Add procedure"
                : "Add function"
          }
        >
          <div className="mp-logic-dialog-body">
            {error && (
              <p className="mp-error" role="alert">
                {error}
              </p>
            )}
            <label className="mp-check">
              <input
                type="checkbox"
                checked={native}
                disabled={busy || (!!loadedName && !source)}
                onChange={(event) => {
                  setNative(event.target.checked);
                  setSourceEditing(!event.target.checked && !!source);
                }}
              />
              Edit lossless native compiled definition
            </label>
            {stale && (
              <p className="mp-warning">
                A schema migration updated the compiled definition. The
                preserved SQL source is stale. Review affected references before
                recompiling.
              </p>
            )}
            {stale && !native && (
              <label className="mp-check">
                <input
                  type="checkbox"
                  checked={reviewed}
                  onChange={(event) => setReviewed(event.target.checked)}
                />
                I reviewed and updated the stale source against the current
                schema.
              </label>
            )}
            {native ? (
              <Editor
                label="Native routine definition"
                value={definition}
                onChange={setDefinition}
                rows={12}
                hint="Source-free routines remain exact typed definitions. No SQL approximation is generated."
              />
            ) : sourceEditing ? (
              <Editor
                label="Preserved editable SQL source"
                value={source}
                onChange={setSource}
                rows={12}
              />
            ) : (
              <>
                <Input label="Routine name" value={name} onChange={setName} />
                <div className="mp-parameters">
                  {params.map((param, index) => (
                    <div key={index}>
                      <Input
                        label={`Parameter ${index + 1}`}
                        value={param.name}
                        onChange={(value) =>
                          setParams(
                            params.map((item, i) =>
                              i === index ? { ...item, name: value } : item,
                            ),
                          )
                        }
                      />
                      <Choice
                        label={`Parameter ${index + 1} type`}
                        value={param.type}
                        options={[
                          "INTEGER",
                          "TEXT",
                          "BOOLEAN",
                          "FLOAT",
                          "JSON",
                          "BYTEA",
                          "UUID",
                          "TIMESTAMP",
                        ]}
                        onChange={(value) =>
                          setParams(
                            params.map((item, i) =>
                              i === index ? { ...item, type: value } : item,
                            ),
                          )
                        }
                      />
                      <Button
                        disabled={busy}
                        onClick={() =>
                          setParams(params.filter((_, i) => i !== index))
                        }
                      >
                        <Trash2 size={13} />
                      </Button>
                    </div>
                  ))}
                </div>
                <Button
                  disabled={busy}
                  onClick={() =>
                    setParams([...params, { name: "", type: "TEXT" }])
                  }
                >
                  <Plus size={13} />
                  Add parameter
                </Button>
                {kind === "Function" && (
                  <Choice
                    label="Return type"
                    value={returns}
                    options={[
                      "INTEGER",
                      "TEXT",
                      "BOOLEAN",
                      "FLOAT",
                      "JSON",
                      "BYTEA",
                      "UUID",
                      "TIMESTAMP",
                      "TRIGGER",
                    ]}
                    onChange={setReturns}
                  />
                )}
                <Editor
                  label="CORE_SQL body"
                  value={body}
                  onChange={setBody}
                  rows={7}
                />
              </>
            )}
          </div>
          <div className="mp-actions mp-logic-dialog-actions">
            <Button
              disabled={busy || (stale && !native && !reviewed)}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    await execute(
                      native
                        ? { RegisterRoutine: parseModelJSON(definition) }
                        : sourceEditing
                          ? routineSourceOperation(source, stale, reviewed)
                          : {
                              Sql: {
                                query: routineStatement(
                                  kind,
                                  name,
                                  params,
                                  returns,
                                  body,
                                ),
                                params: [],
                              },
                            },
                    );
                    setForm(null);
                  }),
                )
              }
            >
              Save routine
            </Button>
            <Button disabled={busy} onClick={() => setForm(null)}>
              <X size={13} />
              Close editor
            </Button>
          </div>
        </Dialog>
      )}
      {form === "trigger" && (
        <Dialog
          busy={busy}
          onClose={() => setForm(null)}
          closeLabel="Close logic editor"
          className="mp-logic-dialog"
          title={
            loadedTrigger ? `Edit trigger ${loadedTrigger}` : "Add trigger"
          }
        >
          <div className="mp-logic-dialog-body">
            {error && (
              <p className="mp-error" role="alert">
                {error}
              </p>
            )}
            <Input
              label="Trigger name"
              value={triggerName}
              onChange={setTriggerName}
              disabled={busy || !!loadedTrigger}
            />
            {collectionScoped && table ? (
              <p className="mp-note">Collection: {table.name}</p>
            ) : (
              <Choice
                label="Trigger collection"
                value={triggerTable}
                options={triggerTables}
                onChange={setTriggerTable}
              />
            )}
            <div className="mp-inline">
              <Choice
                label="Event"
                value={event}
                options={["Insert", "Update", "Delete"]}
                onChange={setEvent}
              />
              <Choice
                label="Timing"
                value={timing}
                options={["Before", "After"]}
                onChange={setTiming}
              />
            </div>
            <Input label="Execution order" value={order} onChange={setOrder} />
            <Choice
              label="Trigger routine"
              value={routine}
              options={(availableRoutines ?? routines).map(
                (value) => value.name,
              )}
              onChange={setRoutine}
            />
            {loadedTrigger && (
              <p className="mp-note">
                The existing name is preserved. Replacement runs as one atomic
                core batch.
              </p>
            )}
          </div>
          <div className="mp-actions mp-logic-dialog-actions">
            <Button
              disabled={busy || !triggerName || !triggerTable || !routine}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    if (
                      !/^-?(0|[1-9]\d*)$/.test(order) ||
                      BigInt(order) < -(1n << 31n) ||
                      BigInt(order) > (1n << 31n) - 1n
                    )
                      throw Error(
                        "Trigger order must be a signed 32-bit integer.",
                      );
                    await execute(
                      triggerSaveOperation(
                        {
                          name: triggerName,
                          table:
                            collectionScoped && table
                              ? table.name
                              : triggerTable,
                          event,
                          timing,
                          order: parseModelJSON(order),
                          routine,
                        },
                        loadedTrigger || undefined,
                      ),
                    );
                    setForm(null);
                  }),
                )
              }
            >
              Save trigger
            </Button>
            <Button disabled={busy} onClick={() => setForm(null)}>
              <X size={13} />
              Close editor
            </Button>
          </div>
        </Dialog>
      )}
      <details
        className="mp-logic-tools"
        open={toolsOpen}
        onToggle={(event) => setToolsOpen(event.currentTarget.open)}
      >
        <summary>Execute and remove logic</summary>
        <Card title="Execution and removal">
          <Choice
            label="Routine"
            value={dropName}
            options={routines.map((value) => value.name)}
            onChange={(value) => {
              setDropName(value);
              setConfirm(false);
            }}
          />
          <Editor
            label="Typed call arguments"
            value={args}
            onChange={setArgs}
            rows={3}
          />
          <Button
            disabled={busy || !dropName}
            onClick={() =>
              action(() =>
                attempt(() => {
                  const values = parseModelJSON(args);
                  if (!Array.isArray(values))
                    throw Error("Arguments must be an array of tagged values.");
                  return execute({ Call: { routine: dropName, args: values } });
                }),
              )
            }
          >
            Call routine
          </Button>
          <Choice
            label="Trigger to remove"
            value={dropTrigger}
            options={triggers.map((value) => value.name)}
            onChange={(value) => {
              setDropTrigger(value);
              setConfirm(false);
            }}
          />
          <label className="mp-check">
            <input
              type="checkbox"
              checked={confirm}
              onChange={(event) => setConfirm(event.target.checked)}
            />
            Confirm selected logic removal
          </label>
          <div className="mp-actions">
            <Button
              danger
              disabled={busy || !confirm || !dropName}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    await execute({
                      DropRoutine: { name: dropName, cascade: false },
                    });
                    setConfirm(false);
                    setDropName("");
                  }),
                )
              }
            >
              Drop routine (RESTRICT)
            </Button>
            <Button
              danger
              disabled={busy || !confirm || !dropTrigger}
              onClick={() =>
                action(() =>
                  attempt(async () => {
                    await execute({ DropTrigger: { name: dropTrigger } });
                    setConfirm(false);
                    setDropTrigger("");
                  }),
                )
              }
            >
              Drop trigger
            </Button>
          </div>
        </Card>
      </details>
      {!form && error && (
        <p className="mp-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}

function TransactionPanel({
  transaction,
  uncertain,
  execute,
  transact,
  busy,
  report,
  onCancel,
  cancelDisabled,
}: {
  transaction?: string;
  uncertain: boolean;
  execute: Execute;
  transact: (operation: unknown, kind: string) => Promise<any>;
  busy: boolean;
  report: (error: string) => void;
  onCancel: () => Promise<void>;
  cancelDisabled: boolean;
}) {
  const [savepoints, setSavepoints] = useState<string[]>([]);
  const [savepoint, setSavepoint] = useState("");
  const [receipt, setReceipt] = useState("");
  const [receiptDomain, setReceiptDomain] = useState("database");
  const [operations, setOperations] = useState<unknown[]>([]);
  const [draft, setDraft] = useState(
    '{"Insert":{"table":"collection","row":{}}}',
  );
  const [batchType, setBatchType] = useState("Insert");
  const [sql, setSql] = useState("");
  function add() {
    try {
      const value =
        batchType === "Sql"
          ? { Sql: { query: sql, params: [] } }
          : parseModelJSON(draft);
      modelBatch([value]);
      setOperations([...operations, value]);
    } catch (e) {
      report(e instanceof Error ? e.message : String(e));
    }
  }
  return (
    <div className="mp-grid">
      <Card title="Explicit transaction">
        <p className="mp-note">
          One native connection belongs to this browser tab. Transactions are
          rolled back on disconnect or expiry. Queries in model workspaces use
          the active transaction.
        </p>
        <div className="mp-actions">
          <Button
            disabled={busy || !!transaction}
            onClick={() =>
              action(async () => {
                await transact("Begin", "Begin");
                setSavepoints([]);
                setSavepoint("");
              })
            }
          >
            Begin
          </Button>
          <Button
            disabled={busy || !transaction || uncertain}
            onClick={() =>
              action(async () => {
                const id = String(
                  payload(
                    await transact("Savepoint", "Savepoint"),
                    "Savepoint",
                  ),
                );
                setSavepoints([...savepoints, id]);
                setSavepoint(id);
              })
            }
          >
            Savepoint
          </Button>
          <Button
            disabled={busy || !transaction || uncertain}
            onClick={() => action(() => transact("Commit", "Commit"))}
          >
            <Check size={13} />
            Commit
          </Button>
          <Button
            disabled={busy || !transaction}
            onClick={() => action(() => transact("Rollback", "Rollback"))}
          >
            Rollback
          </Button>
          <Button
            danger
            disabled={cancelDisabled}
            onClick={() => void onCancel()}
          >
            Cancel transaction
          </Button>
        </div>
        <Choice
          label="Saved point"
          value={savepoint}
          options={savepoints}
          onChange={setSavepoint}
        />
        <Button
          disabled={busy || !transaction || !savepoint || uncertain}
          onClick={() =>
            action(async () => {
              await transact(
                { RollbackTo: { savepoint: modelInteger(savepoint) } },
                "RollbackTo",
              );
              setSavepoints(
                savepoints.slice(0, savepoints.indexOf(savepoint) + 1),
              );
            })
          }
        >
          Rollback to savepoint
        </Button>
        <p className="mp-note">
          Cancellation signals the native transaction; roll it back afterwards.
          Mutations are never automatically retried.
        </p>
      </Card>
      <Card title="Commit receipt">
        <Select
          label="Receipt scope"
          value={receiptDomain}
          options={[
            { value: "database", label: "Selected database" },
            { value: "creation", label: "Server database creation (admin)" },
          ]}
          onChange={setReceiptDomain}
        />
        <Input
          label="Original request ID"
          value={receipt}
          onChange={setReceipt}
          hint="Use the request ID retained by Studio after a transport failure or unknown commit."
        />
        <Button
          disabled={busy || !receipt.trim()}
          onClick={() =>
            action(() =>
              execute(
                receiptDomain === "creation"
                  ? { DatabaseOutcome: { id: receipt.trim() } }
                  : { Outcome: { id: receipt.trim() } },
                true,
              ),
            )
          }
        >
          Look up receipt
        </Button>
      </Card>
      <Card title="Atomic batch">
        <Choice
          label="Composer input"
          value={batchType}
          options={[
            "Insert",
            "Put",
            "Patch",
            "Delete",
            "Cas",
            "PatchJson",
            "Call",
            "Sql",
          ]}
          onChange={(value) => {
            setBatchType(value);
            setDraft(
              json(
                value === "Call"
                  ? { Call: { routine: "routine", args: [] } }
                  : value === "Delete"
                    ? {
                        Delete: { table: "collection", key: [{ Text: "key" }] },
                      }
                    : value === "PatchJson"
                      ? {
                          PatchJson: {
                            table: "collection",
                            key: [{ Text: "key" }],
                            field: "document",
                            path: "$",
                            replacement: { Json: null },
                          },
                        }
                      : value === "Cas"
                        ? {
                            Cas: {
                              table: "collection",
                              key: [{ Text: "key" }],
                              expected: null,
                              row: {},
                            },
                          }
                        : value === "Patch"
                          ? {
                              Patch: {
                                table: "collection",
                                key: [{ Text: "key" }],
                                changes: {},
                              },
                            }
                          : { [value]: { table: "collection", row: {} } },
                2,
              ),
            );
          }}
        />
        {batchType === "Sql" ? (
          <Editor label="Single SQL statement" value={sql} onChange={setSql} />
        ) : (
          <Editor
            label="Native operation (typed values)"
            value={draft}
            onChange={setDraft}
            rows={6}
          />
        )}
        <Button disabled={busy || operations.length >= 1000} onClick={add}>
          <Plus size={13} />
          Add operation
        </Button>
        <ol className="mp-batch-list">
          {operations.map((operation, i) => (
            <li key={i}>
              <details>
                <summary>
                  {i + 1}. {Object.keys(operation as object)[0]}
                </summary>
                <pre>{json(operation, 2)}</pre>
              </details>
              <Button
                disabled={busy}
                onClick={() =>
                  setOperations(operations.filter((_, n) => n !== i))
                }
              >
                <Trash2 size={13} />
              </Button>
            </li>
          ))}
        </ol>
        <Button
          disabled={busy || !operations.length || uncertain}
          onClick={() =>
            action(async () => {
              try {
                await execute(modelBatch(operations));
                setOperations([]);
              } catch {
                /* Preserve composition for reconciliation, never replay. */
              }
            })
          }
        >
          Execute {operations.length} operations atomically
        </Button>
        <p className="mp-note">
          One core statement boundary. Inside an explicit transaction, commit
          remains a separate action. A false CAS is a returned comparison result
          under native batch semantics; it does not promise a batch abort.
        </p>
      </Card>
    </div>
  );
}
