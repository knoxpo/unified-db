import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { HostedGate } from "./HostedGate";
import { isHosted, studioFetch } from "./hosted-auth";
import { LocalGate } from "./LocalGate";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  CircleHelp,
  Cloud,
  Columns3,
  Database,
  FileJson2,
  KeyRound,
  Layers3,
  LoaderCircle,
  Monitor,
  Moon,
  Sun,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  Play,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  SquareTerminal,
  Table2,
  Trash2,
  X,
} from "lucide-react";
import { tableQuery, type Cell, type Result, type Table } from "./types";
import { Select } from "./Select";
import { SqlEditor, type SqlEditorHandle } from "./SqlEditor";

import {
  request,
  nativeRequest,
  nativeData,
  encodeNative,
  resourceNumbers,
  reconnectSession,
  getWorkspaceContext,
  setWorkspaceContext,
  connectionProfiles,
  workspaceHeaders,
} from "./native";
import { parse } from "lossless-json";
import { AccessPanel } from "./AccessPanel";
import { StoragePanel } from "./StoragePanel";
import { recordValues } from "./native";
import { GraphExplorer, type GraphData } from "./GraphExplorer";
import { ResourcePanel, type ResourceSample } from "./ResourcePanel";
import { RecordForm } from "./RecordForm";
import { CollectionForm, type NativeTable } from "./CollectionForm";
import { RawSchema } from "./RawSchema";
import { Erd } from "./Erd";
import {
  SegmentedControl,
  SegmentedControlIndicator,
  SegmentedControlItem,
} from "@ui-sdk/react/segmented-control";
import { IndexManager } from "./IndexManager";
import { Relationships } from "./RelationshipForm";
import { HierarchyManager } from "./HierarchyManager";
import { ModelPanels, type ModelWorkspace } from "./ModelPanels";
import { DataTable, type DataColumn } from "./DataTable";
import { Tabs, TabsList, TabsTab } from "@ui-sdk/react/tabs";
import { Button } from "@ui-sdk/react/button";
import { Input } from "@ui-sdk/react/input";
import { Textarea } from "@ui-sdk/react/textarea";
import {
  createResizableController,
  Resizable,
  ResizableHandle,
  ResizablePanel,
} from "@ui-sdk/react/resizable";
import { BatchActions, ConfirmDelete, type ExportKind } from "./BatchActions";
import {
  deleteBatch,
  duplicateBatch,
  patchBatch,
  rowsToCsv,
  rowsToJson,
  selectionKeyOf,
} from "./batch";
import {
  Toast,
  ToastDescription,
  ToastRegion,
  ToastTitle,
  toast,
} from "@ui-sdk/react/toast";
import { ActionInspector } from "./ActionInspector";
import {
  WorkspaceSwitcher,
  type ConnectionProfile,
  type WorkspaceContext,
} from "./WorkspaceSwitcher";
import {
  appendQueryHistory,
  contextKey,
  emptyQueryState,
  loadQueryState,
  saveQueryState,
  storageKey,
  type ConsoleDraft,
  type QueryState,
} from "./query-storage";
import {
  Activity,
  Braces,
  GitFork,
  ListTree,
  LockKeyhole,
  MemoryStick,
  Network,
  Settings2,
  Workflow,
} from "lucide-react";
import "./workbench.css";

// ponytail: theme is a root attribute + CSS light-dark(); no context, no provider.
type Theme = "system" | "light" | "dark";
function applyTheme(theme: Theme) {
  if (theme === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = theme;
}
function storedTheme(): Theme {
  try {
    const value = localStorage.getItem("studio-theme");
    return value === "light" || value === "dark" ? value : "system";
  } catch {
    return "system";
  }
}
if (typeof document !== "undefined") applyTheme(storedTheme());
// Sidebar width in px; dragging below COLLAPSE_AT folds it to the icon rail.
const SIDEBAR_MIN = 200;
const SIDEBAR_MAX = 420;
const SIDEBAR_RAIL = 56;
const SIDEBAR_ID = "studio-sidebar";
type SidebarLayout = { width?: number; collapsed: boolean };
function storedSidebar(): SidebarLayout {
  try {
    const saved = JSON.parse(localStorage.getItem("studio-sidebar") ?? "{}");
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
type Workspace =
  | "relational"
  | "diagram"
  | "memory"
  | "overview"
  | "access"
  | "storage"
  | "sql"
  | "logic"
  | "transactions";
const workspaces = [
  { id: "overview", label: "Overview", icon: Activity },
  { id: "relational", label: "Data", icon: Table2 },
  { id: "diagram", label: "Diagram", icon: Network },
  { id: "memory", label: "Memory cache", icon: MemoryStick },
  { id: "logic", label: "Logic", icon: Workflow },
  { id: "transactions", label: "Transactions", icon: ListTree },
  { id: "access", label: "Access", icon: LockKeyhole },
  { id: "storage", label: "Storage", icon: Cloud },
  { id: "sql", label: "SQL console", icon: SquareTerminal },
] as const;
const createExample =
  "CREATE TABLE notes (\n  id TEXT PRIMARY KEY,\n  title TEXT NOT NULL,\n  completed BOOLEAN NOT NULL\n);";
const insertExample =
  "INSERT INTO notes (id, title, completed)\nVALUES ('note-1', 'Explore Unified DB', false);";

function App() {
  const [connectionContext, setConnectionContext] =
    useState<WorkspaceContext>(getWorkspaceContext);
  const [profiles, setProfiles] = useState<ConnectionProfile[]>([]);
  const [profileRevision, setProfileRevision] = useState(0);
  const [databases, setDatabases] = useState<
    { name: string; is_default: boolean }[]
  >([]);
  const [namespaces, setNamespaces] = useState<string[]>(["public"]);
  const [pendingContext, setPendingContext] = useState<WorkspaceContext | null>(
    null,
  );
  const storageBlocked = useRef(false);
  const startupStorageError = useRef("");
  const [queryState, setQueryState] = useState<QueryState>(() => {
    try {
      return isHosted ? emptyQueryState() : loadQueryState(localStorage);
    } catch (error) {
      storageBlocked.current = true;
      startupStorageError.current = String(error);
      return emptyQueryState();
    }
  });
  const [storageError, setStorageError] = useState(startupStorageError.current);
  const [showQueryHistory, setShowQueryHistory] = useState(false);
  const consoleContext = contextKey(connectionContext);
  const consoles = queryState.drafts[consoleContext] ?? [];
  const activeConsole =
    consoles.find((draft) => draft.id === queryState.active[consoleContext]) ??
    consoles[0];
  const activeConsoleId = useRef(activeConsole?.id);
  activeConsoleId.current = activeConsole?.id;
  const newDraft = (query = "SELECT 1;", parameters = "[]"): ConsoleDraft => ({
    id: crypto.randomUUID(),
    title: "Untitled query",
    query,
    parameters,
    updated_at: Date.now(),
  });
  useEffect(() => {
    setQueryState((state) => {
      if (state.drafts[consoleContext]?.length) return state;
      const draft = newDraft();
      return {
        ...state,
        drafts: { ...state.drafts, [consoleContext]: [draft] },
        active: { ...state.active, [consoleContext]: draft.id },
      };
    });
  }, [consoleContext]);
  useEffect(() => {
    if (isHosted || storageBlocked.current) return;
    function persist() {
      try {
        const saved = saveQueryState(localStorage, queryState);
        setStorageError("");
        if (JSON.stringify(saved) !== JSON.stringify(queryState))
          setQueryState(saved);
      } catch (error) {
        setStorageError(String(error));
      }
    }
    const timer = setTimeout(persist, 200);
    const leaving = () => persist();
    window.addEventListener("pagehide", leaving);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("pagehide", leaving);
    };
  }, [queryState]);
  function editConsole(
    change: Partial<Pick<ConsoleDraft, "query" | "parameters" | "title">>,
  ) {
    setQueryState((state) => {
      const list = state.drafts[consoleContext] ?? [],
        id = state.active[consoleContext] ?? list[0]?.id;
      if (!id) return state;
      return {
        ...state,
        drafts: {
          ...state.drafts,
          [consoleContext]: list.map((draft) =>
            draft.id === id
              ? { ...draft, ...change, updated_at: Date.now() }
              : draft,
          ),
        },
      };
    });
  }
  const query = activeConsole?.query ?? "SELECT 1;",
    parameters = activeConsole?.parameters ?? "[]";
  const setQuery = (query: string) => editConsole({ query });
  const setParameters = (parameters: string) => editConsole({ parameters });
  const [tables, setTables] = useState<Table[]>([]);
  const [selected, setSelected] = useState("");
  const [workspace, setWorkspace] = useState<Workspace>("overview");
  const [hierarchy, setHierarchy] = useState<"database" | "namespace">();
  const [storage, setStorage] = useState("all");
  const [capabilities, setCapabilities] = useState<any>(null);
  useEffect(() => {
    if (capabilities && !capabilities.admin && workspace === "overview")
      setWorkspace("relational");
  }, [capabilities, workspace]);
  const [adminCatalog, setAdminCatalog] = useState<any>(null);
  const [theme, setTheme] = useState<Theme>(storedTheme);
  const ThemeIcon = { system: Monitor, light: Sun, dark: Moon }[theme];
  function cycleTheme() {
    const next = ({ system: "light", light: "dark", dark: "system" } as const)[
      theme
    ];
    setTheme(next);
    applyTheme(next);
    try {
      if (next === "system") localStorage.removeItem("studio-theme");
      else localStorage.setItem("studio-theme", next);
    } catch {
      // Storage blocked: the choice lasts for this page only.
    }
  }
  const [sidebar, setSidebar] = useState<SidebarLayout>(storedSidebar);
  useEffect(() => {
    try {
      localStorage.setItem("studio-sidebar", JSON.stringify(sidebar));
    } catch {
      // Storage blocked: the layout lasts for this page only.
    }
  }, [sidebar]);
  const [sidebarPanels] = useState(createResizableController);
  const [graphDefinitions, setGraphDefinitions] = useState<any[]>([]);
  const [managementError, setManagementError] = useState("");
  const [nativeBusy, setNativeBusy] = useState(false);
  const [sample, setSample] = useState<ResourceSample | null>(null);
  const [history, setHistory] = useState<ResourceSample[]>([]);
  const [telemetryError, setTelemetryError] = useState("");
  const [graph, setGraph] = useState<GraphData | null>(null);
  const [record, setRecord] = useState<{
    table: NativeTable;
    row?: Record<string, unknown>;
  } | null>(null);
  const [collection, setCollection] = useState<{
    table?: NativeTable;
    initialStorage?: "MemoryOnly";
  } | null>(null);
  const [deleteRow, setDeleteRow] = useState<unknown[] | null>(null);
  const [activeTransaction, setActiveTransaction] = useState<
    string | undefined
  >();
  const [connectionVersion, setConnectionVersion] = useState(0);
  const [reconnecting, setReconnecting] = useState(false);
  const [confirmReconnect, setConfirmReconnect] = useState(false);
  const [reconnectNotice, setReconnectNotice] = useState("");
  const explorerWorkspace = workspace === "relational";
  const nativeTables: NativeTable[] =
    adminCatalog?.tables ??
    tables.map((table) => ({
      ...table,
      edge: graphDefinitions.find((d) => d.table === table.name)?.edge,
    }));
  const scopedTables = nativeTables.filter(
    (t) =>
      (t.namespace ??
        (t.name.includes(".") ? t.name.split(".")[0] : "public")) ===
      connectionContext.namespace,
  );
  const filteredTables = scopedTables.filter(
    (t) =>
      (workspace !== "memory" || t.storage === "MemoryOnly") &&
      (workspace === "memory" || storage === "all" || t.storage === storage),
  );
  const nativeTable = nativeTables.find((t) => t.name === selected);
  const systemCatalog = connectionContext.database === "unified";
  const [schemaMode, setSchemaMode] = useState<"table" | "raw">("table");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const canManage = !!capabilities?.admin && !systemCatalog;
  useEffect(() => {
    if (systemCatalog && workspace !== "sql") setWorkspace("relational");
  }, [systemCatalog]);
  useEffect(() => {
    if (
      (explorerWorkspace || workspace === "memory") &&
      !filteredTables.some((t) => t.name === selected)
    ) {
      setSelected(filteredTables[0]?.name ?? "");
      setPage(0);
    }
  }, [workspace, storage, adminCatalog, tables, connectionContext.namespace]);
  async function runNative(
    operation: unknown | string,
    transaction?: string,
    reportError = true,
  ): Promise<any> {
    setNativeBusy(true);
    setManagementError("");
    try {
      return await nativeRequest(operation, transaction);
    } catch (error) {
      if (reportError) setManagementError(String(error));
      throw error;
    } finally {
      setNativeBusy(false);
    }
  }
  async function refreshManagement() {
    const started = contextKey(getWorkspaceContext());
    try {
      const cap = await nativeRequest("Capabilities");
      if (started !== contextKey(getWorkspaceContext())) return false;
      if (String(cap.studio_version) !== "4")
        throw Error(
          "Incompatible server: Studio protocol 4 required. Restart with the matching server binary.",
        );
      const [databaseList, namespaceList] = await Promise.all([
        nativeRequest("DatabaseList"),
        nativeRequest("NamespaceList"),
      ]);
      if (started !== contextKey(getWorkspaceContext())) return false;
      const completeCatalog = cap.admin
        ? await nativeRequest("AdminCatalog")
        : null;
      const edges =
        !cap.admin && cap.features.includes("graph")
          ? await nativeRequest("GraphCatalog")
          : [];
      if (started !== contextKey(getWorkspaceContext())) return false;
      setCapabilities(cap);
      setDatabases(databaseList);
      setNamespaces(namespaceList);
      setAdminCatalog(completeCatalog);
      setGraphDefinitions(edges);
      return true;
    } catch (error) {
      if (started === contextKey(getWorkspaceContext()))
        setManagementError(String(error));
      return false;
    }
  }
  useEffect(() => {
    void refreshManagement();
    void manageProfiles({ action: "list" }).catch((error) =>
      setManagementError(String(error)),
    );
  }, []);
  async function manageProfiles(operation: any) {
    if (
      (operation.action === "save" || operation.action === "remove") &&
      activeTransaction
    )
      throw Error(
        "Commit or roll back the active transaction before saving or removing a connection profile.",
      );
    const active = getWorkspaceContext();
    const affected =
      operation.action === "save" ? operation.profile?.id : operation.id;
    const response = await connectionProfiles(operation);
    const result = {
      ...response,
      profiles: response.connections ?? response.profiles,
    };
    if (Array.isArray(result.profiles)) setProfiles(result.profiles);
    if (result.revision !== undefined)
      setProfileRevision(Number(String(result.revision)));
    if (affected === active.connection && operation.action === "save")
      await reconnect(true);
    if (affected === active.connection && operation.action === "remove") {
      const fallback =
        result.profiles?.find(
          (profile: ConnectionProfile) => profile.id === "default",
        ) ?? result.profiles?.[0];
      if (fallback) {
        const next = {
          connection: fallback.id,
          database: fallback.default_database,
          namespace: fallback.default_namespace || "public",
        };
        setWorkspaceContext(next);
        setConnectionContext(next);
        await reconnect(true);
      }
    }
    return result;
  }
  useEffect(() => {
    if (!capabilities?.admin || systemCatalog) return;
    let alive = true,
      reading = false;
    async function poll() {
      if (document.hidden || reading) return;
      reading = true;
      try {
        const response = await studioFetch("/api/telemetry", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            ...workspaceHeaders(),
          },
          body: JSON.stringify({ request_id: crypto.randomUUID() }),
        });
        const result = await response.json();
        if (!response.ok) throw Error(result.error);
        const value = resourceNumbers(nativeData(result)) as ResourceSample;
        if (alive) {
          setSample(value);
          setTelemetryError("");
          setHistory((old) =>
            [
              ...old.filter(
                (s) =>
                  Number(s.sampled_unix_ms) >
                  Number(value.sampled_unix_ms) - 300000,
              ),
              value,
            ]
              .filter(
                (v, i, a) =>
                  i === 0 || v.sampled_unix_ms !== a[i - 1].sampled_unix_ms,
              )
              .slice(-151),
          );
        }
      } catch (error) {
        if (alive) setTelemetryError(String(error));
      } finally {
        reading = false;
      }
    }
    void poll();
    const timer = setInterval(() => void poll(), 2000);
    const visible = () => void poll();
    document.addEventListener("visibilitychange", visible);
    return () => {
      alive = false;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [capabilities?.admin, connectionVersion, systemCatalog]);
  function navigate(next: Workspace) {
    setWorkspace(next);
    if (next === "sql") openConsole();
    else if (next === "memory" || next === "relational") setView("data");
  }
  function changed() {
    void catalog();
    void refreshManagement();
    setRefresh((v) => v + 1);
  }

  const [view, setView] = useState<
    | "data"
    | "schema"
    | "indexes"
    | "logic"
    | "sql"
    | "graph"
    | "json"
    | "full-text"
  >("data");
  const collectionTool =
    workspace === "relational" &&
    ["graph", "json", "full-text", "logic"].includes(view);
  const modelWorkspace =
    workspace === "memory" ||
    workspace === "logic" ||
    workspace === "transactions" ||
    (workspace === "relational" &&
      ["json", "full-text", "logic"].includes(view));
  const modelView: ModelWorkspace =
    workspace === "memory"
      ? "key-value"
      : workspace === "logic" || workspace === "transactions"
        ? workspace
        : workspace === "relational" && modelWorkspace
          ? (view as ModelWorkspace)
          : "transactions";
  const [tableSearch, setTableSearch] = useState("");
  const [filter, setFilter] = useState("");
  const [page, setPage] = useState(0);
  const [pageSize, setPageSize] = useState(25);
  const [sort, setSort] = useState<string | null>(null);
  const [descending, setDescending] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [catalogError, setCatalogError] = useState("");
  const [loading, setLoading] = useState(false);
  const [result, setResult] = useState<Result | null>(null);
  const [inspected, setInspected] = useState<Cell[] | null>(null);
  const [selectedRows, setSelectedRows] = useState<string[]>([]);
  const [queryResult, setQueryResult] = useState<Result | null>(null);
  const [executing, setExecuting] = useState(false);
  const [requestId, setRequestId] = useState("");
  const [outcomeId, setOutcomeId] = useState("");
  const [raw, setRaw] = useState(false);
  const queryInput = useRef<SqlEditorHandle>(null);
  const table = tables.find((item) => item.name === selected);

  async function catalog() {
    const started = contextKey(getWorkspaceContext());
    setCatalogLoading(true);
    const data = await request({ action: "catalog" });
    if (started !== contextKey(getWorkspaceContext())) return;
    if (data.ok) {
      setCatalogError("");
      setTables(data.tables || []);
      setSelected((current) =>
        (data.tables || []).some((table) => table.name === current)
          ? current
          : data.tables?.[0]?.name || "",
      );
    } else {
      setCatalogError(data.error || "Catalog unavailable");
      setTables([]);
      setSelected("");
    }
    setCatalogLoading(false);
  }
  async function reconnect(confirmed = false, nextContext?: WorkspaceContext) {
    if (activeTransaction && !confirmed) {
      setConfirmReconnect(true);
      return;
    }
    setReconnecting(true);
    try {
      await reconnectSession();
      const target = nextContext ?? pendingContext;
      if (target) {
        setWorkspaceContext(target);
        setConnectionContext(target);
      }
      if (managementError || catalogError || requestId)
        setReconnectNotice(
          [
            `Previous context: ${connectionContext.connection} / ${connectionContext.database} / ${connectionContext.namespace}`,
            managementError || catalogError,
            requestId ? `Last SQL request: ${requestId}` : "",
          ]
            .filter(Boolean)
            .join("\n"),
        );
      setManagementError("");
      setCatalogError("");
      setTables([]);
      setCatalogLoading(false);
      setSelected("");
      setCapabilities(null);
      setAdminCatalog(null);
      setGraphDefinitions([]);
      setGraph(null);
      setDatabases([]);
      setNamespaces(["public"]);
      setSample(null);
      setHistory([]);
      setTelemetryError("");
      setActiveTransaction(undefined);
      setConnectionVersion((value) => value + 1);
      setRecord(null);
      setCollection(null);
      setDeleteRow(null);
      setResult(null);
      setQueryResult(null);
      setView("data");
      setTableSearch("");
      setStorage("all");
      setShowQueryHistory(false);
      setPage(0);
      setSort(null);
      setFilter("");
      const refreshedContext = contextKey(getWorkspaceContext());
      const compatible = await refreshManagement();
      if (refreshedContext !== contextKey(getWorkspaceContext())) return;
      if (compatible) await catalog();
      else
        setCatalogError(
          "Server compatibility check failed. Restart the database with the matching build, then reconnect.",
        );
    } catch (error) {
      setManagementError(String(error));
    } finally {
      setReconnecting(false);
      setConfirmReconnect(false);
      setPendingContext(null);
    }
  }
  function selectContext(next: WorkspaceContext) {
    if (contextKey(next) === contextKey(getWorkspaceContext())) return;
    if (activeTransaction) {
      setPendingContext(next);
      setConfirmReconnect(true);
    } else void reconnect(false, next);
  }
  useEffect(() => {
    void catalog();
  }, []);
  useEffect(() => {
    setInspected(null);
    setSelectedRows([]);
    setResult(null);
    if (!selected || workspace !== "relational" || view !== "data") {
      setLoading(false);
      return;
    }
    let current = true;
    const started = contextKey(getWorkspaceContext());
    setLoading(true);
    void request({
      action: "browse",
      transaction: activeTransaction,
      table: selected,
      page,
      page_size: pageSize,
      sort,
      descending,
    }).then((data) => {
      if (current && started === contextKey(getWorkspaceContext())) {
        setResult(data);
        setLoading(false);
      }
    });
    return () => {
      current = false;
    };
  }, [
    selected,
    page,
    pageSize,
    sort,
    descending,
    refresh,
    activeTransaction,
    workspace,
    view,
    connectionVersion,
    consoleContext,
  ]);

  function choose(name: string) {
    setSelected(name);
    setPage(0);
    setSort(null);
    setDescending(false);
    setFilter("");
    setView("data");
    setWorkspace(workspace === "memory" ? "memory" : "relational");
    setRaw(false);
  }
  function draft(sql: string, params = "[]") {
    editConsole({ query: sql, parameters: params });
    setView("sql");
    setWorkspace("sql");
    setQueryResult(null);
    setRaw(false);
    setTimeout(() => queryInput.current?.focus(), 0);
  }
  function openConsole(contextual = false) {
    setWorkspace("sql");
    if (contextual) addConsole(tableQuery(table));
    setView("sql");
    setTimeout(() => queryInput.current?.focus(), 0);
  }
  function addConsole(sql = "SELECT 1;", params = "[]") {
    if (consoles.length >= 12) {
      setStorageError(
        "A context supports at most 12 consoles. Close a console before adding another.",
      );
      return;
    }
    const next = newDraft(sql, params);
    setQueryState((state) => ({
      ...state,
      drafts: {
        ...state.drafts,
        [consoleContext]: [...(state.drafts[consoleContext] ?? []), next],
      },
      active: { ...state.active, [consoleContext]: next.id },
    }));
    setQueryResult(null);
    setWorkspace("sql");
    setView("sql");
  }
  function selectConsole(id: string) {
    setQueryState((state) => ({
      ...state,
      active: { ...state.active, [consoleContext]: id },
    }));
    setQueryResult(null);
    setRaw(false);
  }
  function closeConsole(id: string) {
    if (executing) return;
    setQueryState((state) => {
      let list = (state.drafts[consoleContext] ?? []).filter(
        (draft) => draft.id !== id,
      );
      if (!list.length) list = [newDraft()];
      return {
        ...state,
        drafts: { ...state.drafts, [consoleContext]: list },
        active: {
          ...state.active,
          [consoleContext]:
            state.active[consoleContext] === id
              ? list[0].id
              : state.active[consoleContext],
        },
      };
    });
    setQueryResult(null);
  }
  async function execute(outcome = false) {
    if (
      executing ||
      (outcome && !outcomeId.trim()) ||
      (!outcome && !query.trim())
    )
      return;
    const id = crypto.randomUUID();
    const executedQuery = query,
      executedParameters = parameters,
      executedContext = { ...connectionContext },
      consoleId = activeConsole?.id;
    const executedAt = Date.now();
    setRequestId(id);
    setExecuting(true);
    setQueryResult(null);
    setRaw(false);
    const data = await request(
      outcome
        ? { action: "outcome", id: outcomeId.trim() }
        : {
            action: "sql",
            query: executedQuery,
            parameters: executedParameters,
            transaction: activeTransaction,
          },
      id,
    );
    if (activeConsoleId.current === consoleId) setQueryResult(data);
    if (!outcome) {
      const entry = {
        id: crypto.randomUUID(),
        context: executedContext,
        query: executedQuery,
        parameters: executedParameters,
        request_id: data.request_id || id,
        executed_at: executedAt,
        elapsed_ms: Number.isFinite(data.elapsed_ms)
          ? data.elapsed_ms
          : Date.now() - executedAt,
        status: data.ok
          ? ("success" as const)
          : data.unknown_outcome === false
            ? ("error" as const)
            : ("unknown" as const),
        ...(!data.ok ? { error: data.error ?? "Request failed" } : {}),
      };
      setQueryState((state) => {
        try {
          return appendQueryHistory(state, entry);
        } catch {
          return { ...state, history: [entry, ...state.history].slice(0, 200) };
        }
      });
    }
    setExecuting(false);
    if (data.ok && !outcome) {
      await catalog();
      await refreshManagement();
      setRefresh((value) => value + 1);
    }
  }
  function prepareChange(remove: boolean) {
    if (systemCatalog) return;
    if (!table || !nativeTable || !result?.columns || !inspected) return;
    let row: Record<string, unknown>;
    try {
      row = recordValues(result, inspected);
    } catch (error) {
      setManagementError(String(error));
      return;
    }
    if (remove) {
      if (table.primary_key.some((key) => !(key in row))) {
        setManagementError("Complete readable primary key required.");
        return;
      }
      setDeleteRow(table.primary_key.map((key) => row[key]));
    } else
      setRecord({
        table: {
          ...nativeTable,
          columns: nativeTable.columns.filter((c) =>
            result.columns!.includes(c.name),
          ),
        },
        row,
      });
  }
  function prepareInsert() {
    if (systemCatalog) return;
    if (nativeTable) setRecord({ table: nativeTable });
  }
  const rows = (result?.rows || []).slice(0, pageSize);
  const shownRows = rows.filter((row) =>
    row.some((cell) => cell.text.toLowerCase().includes(filter.toLowerCase())),
  );
  const hasNext = (result?.rows?.length || 0) > pageSize;
  const error =
    workspace === "sql"
      ? queryResult?.ok === false
        ? queryResult.error
        : ""
      : result?.ok === false
        ? result.error
        : catalogError;
  const working =
    loading || executing || catalogLoading || nativeBusy || reconnecting;
  const recordOf = (row: Cell[]): Record<string, unknown> | null => {
    if (!result?.columns) return null;
    try {
      return recordValues(result, row);
    } catch {
      return null;
    }
  };
  const selectKeyOf = (row: Cell[]) => {
    if (systemCatalog || !table) return null;
    const values = recordOf(row);
    return values ? selectionKeyOf(table.primary_key, values) : null;
  };
  const selectedCells = shownRows.filter((row) => {
    const key = selectKeyOf(row);
    return key !== null && selectedRows.includes(key);
  });
  const selectedRecords = () =>
    selectedCells.map((row) => {
      const values = recordOf(row);
      if (!values) throw Error("Reload these records before changing them.");
      return values;
    });
  async function runBatch(build: () => unknown, done: string) {
    let operation: unknown;
    try {
      operation = build();
    } catch (reason) {
      setManagementError(String(reason));
      throw reason;
    }
    await runNative(operation, activeTransaction);
    const count = selectedCells.length;
    setSelectedRows([]);
    changed();
    toast(`${count} ${count === 1 ? "record" : "records"} ${done}`, {
      description: activeTransaction
        ? "Inside the open transaction; commit to keep it."
        : "Committed as one atomic batch.",
    });
  }
  function exportSelected(kind: ExportKind) {
    if (!table || !result?.columns) return;
    const columns = result.columns;
    let text: string;
    try {
      text =
        kind === "csv"
          ? rowsToCsv(columns, selectedCells)
          : rowsToJson(columns, selectedRecords());
    } catch (reason) {
      setManagementError(String(reason));
      return;
    }
    if (kind === "copy-json") {
      void navigator.clipboard.writeText(text).then(
        () => toast(`Copied ${selectedCells.length} records as JSON`),
        (reason) => setManagementError(`Copy failed: ${reason}`),
      );
      return;
    }
    const link = document.createElement("a");
    link.href = URL.createObjectURL(
      new Blob([text], {
        type: kind === "csv" ? "text/csv" : "application/json",
      }),
    );
    link.download = `${table.name}.${kind}`;
    link.click();
    URL.revokeObjectURL(link.href);
  }
  const graphTables = scopedTables.filter(
    (t) =>
      t.edge &&
      (t.name === selected ||
        t.edge.from_table === selected ||
        t.edge.to_table === selected),
  );
  function collectionHeader() {
    if (!table) return null;
    return (
      <>
        <div className="table-heading">
          <div>
            <span className="table-heading-icon">
              <Table2 size={20} />
            </span>
            <h1 title={table.name}>{table.name}</h1>
            <span
              className={`storage-badge ${table.storage === "MemoryOnly" ? "volatile" : ""}`}
            >
              {systemCatalog
                ? "System · read-only"
                : table.storage === "MemoryOnly"
                  ? "Memory only"
                  : "Durable"}
            </span>
          </div>
          <div className="table-heading-actions">
            {canManage && (
              <Button
                className="button compact"
                onClick={() => {
                  setView("schema");
                  setSchemaMode("table");
                  setSettingsOpen(true);
                }}
              >
                <Settings2 size={14} />
                Settings
              </Button>
            )}
            <span className="column-count">{table.columns.length} columns</span>
            <Button
              className="icon bordered"
              aria-label={`Open SQL console for ${table.name}`}
              title="Open table in SQL console"
              onClick={() => openConsole(true)}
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
            {[
              { id: "data", label: "Data", icon: Table2 },
              { id: "schema", label: "Schema", icon: Columns3 },
              ...(!systemCatalog &&
              capabilities?.admin &&
              capabilities?.features.includes("indexes")
                ? [{ id: "indexes", label: "Indexes", icon: ListTree }]
                : []),
              ...(!systemCatalog && capabilities?.features.includes("graph")
                ? [{ id: "graph", label: "Relationships", icon: GitFork }]
                : []),
              ...(!systemCatalog &&
              capabilities?.features.includes("json") &&
              table.columns.some((column) =>
                column.data_type.toLowerCase().includes("json"),
              )
                ? [{ id: "json", label: "JSON", icon: Braces }]
                : []),
              ...(!systemCatalog && capabilities?.features.includes("search")
                ? [{ id: "full-text", label: "Search", icon: Search }]
                : []),
              ...(!systemCatalog && capabilities?.features.includes("routines")
                ? [{ id: "logic", label: "Logic", icon: Workflow }]
                : []),
            ].map((tab) => (
              <TabsTab key={tab.id} value={tab.id} className="tab">
                <tab.icon size={15} aria-hidden="true" />
                {tab.label}
              </TabsTab>
            ))}
          </TabsList>
        </Tabs>
      </>
    );
  }
  async function runCollection(operation: unknown | string) {
    const value =
      typeof operation === "string" ? parse(operation) : (operation as any);
    if (value && typeof value === "object" && "CreateTable" in value) {
      const definition = (value as any).CreateTable;
      const namespace = connectionContext.namespace;
      const parts = definition.name.split(".");
      if (parts.length > 1 && parts[0] !== namespace)
        throw Error(
          "Create the collection in the selected namespace, or switch namespaces first.",
        );
      definition.namespace = namespace;
      if (namespace !== "public" && !definition.name.includes("."))
        definition.name = `${namespace}.${definition.name}`;
    }
    return runNative(value);
  }

  function workspaceSwitcher() {
    return (
      <WorkspaceSwitcher
        profiles={profiles}
        revision={profileRevision}
        context={connectionContext}
        databases={databases}
        namespaces={namespaces}
        admin={!!capabilities?.admin}
        busy={working}
        onSelect={selectContext}
        manage={manageProfiles}
        manageHierarchy={(kind) => {
          if (activeTransaction) {
            setManagementError(
              "Commit or roll back the active transaction before managing databases or namespaces.",
            );
            return;
          }
          setHierarchy(kind);
        }}
        createDatabase={async (name) => {
          await runNative({ DatabaseCreate: { name } });
          await refreshManagement();
        }}
        createNamespace={async (name) => {
          await runNative({ NamespaceCreate: { name } });
          await refreshManagement();
        }}
      />
    );
  }
  return (
    <Resizable
      className={`app${sidebar.collapsed ? " sidebar-collapsed" : ""}`}
      controller={sidebarPanels}
      onLayoutChange={() => {
        const collapsed = sidebarPanels.isCollapsed(SIDEBAR_ID);
        if (collapsed !== sidebar.collapsed)
          setSidebar((current) => ({ ...current, collapsed }));
      }}
      onLayoutCommit={() => {
        const width = document.getElementById(SIDEBAR_ID)?.offsetWidth;
        setSidebar((current) =>
          current.collapsed || !width ? current : { ...current, width },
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
            navigate("overview");
          }}
        >
          <span className="brand-icon">
            <Layers3 size={23} />
          </span>
          <span>
            unified<span className="brand-studio">studio</span>
          </span>
        </a>
        {workspaceSwitcher()}
        <nav aria-label="Workspace" className="workbench-nav">
          {workspaces
            .filter(
              (item) =>
                (!systemCatalog || ["relational", "sql"].includes(item.id)) &&
                (capabilities?.admin ||
                  (item.id === "overview" && !capabilities) ||
                  !["overview", "access", "storage"].includes(item.id)) &&
                (!capabilities ||
                  capabilities.features.includes(
                    {
                      overview: "telemetry",
                      relational: "records",
                      diagram: "records",
                      memory: "records",
                      logic: "routines",
                      transactions: "transactions",
                      access: "roles",
                      storage: "object_storage",
                      sql: "catalog",
                    }[item.id],
                  )),
            )
            .map((item) => (
              <Button
                key={item.id}
                className={workspace === item.id ? "nav active" : "nav"}
                aria-label={item.label}
                title={item.label}
                onClick={() => navigate(item.id)}
              >
                <item.icon size={16} />
                {item.label}
              </Button>
            ))}
        </nav>
        <div className="collections-heading">
          <span>COLLECTIONS</span>
          <span className="count">{filteredTables.length}</span>
          {canManage && (
            <Button
              className="icon"
              title="Create collection"
              aria-label="Create collection"
              onClick={() =>
                setCollection(
                  workspace === "memory"
                    ? { initialStorage: "MemoryOnly" }
                    : {},
                )
              }
            >
              <Plus size={14} />
            </Button>
          )}
          <Button
            className="icon"
            title="Refresh catalog"
            aria-label="Refresh catalog"
            disabled={catalogLoading || executing}
            onClick={changed}
          >
            <RefreshCw size={14} className={catalogLoading ? "spin" : ""} />
          </Button>
        </div>
        {workspace !== "memory" && (
          <Select
            label="Storage filter"
            value={storage}
            onChange={setStorage}
            options={[
              { value: "all", label: "All storage" },
              { value: "Durable", label: "Durable" },
              { value: "MemoryOnly", label: "Memory only" },
            ]}
          />
        )}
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
          {filteredTables
            .filter((table) =>
              table.name.toLowerCase().includes(tableSearch.toLowerCase()),
            )
            .map((item) => (
              <Button
                key={item.name}
                className={`table-link ${(workspace === "relational" || workspace === "memory") && item.name === selected ? "selected" : ""}`}
                onClick={() => choose(item.name)}
              >
                <Table2 size={15} />
                <span>{item.name}</span>
                {item.storage === "MemoryOnly" && (
                  <span title="Memory only" className="memory-dot" />
                )}
              </Button>
            ))}
          {!catalogLoading && !filteredTables.length && (
            <p className="sidebar-empty">
              {catalogError ? "Catalog unavailable" : "No readable tables yet"}
            </p>
          )}
          {tableSearch &&
            filteredTables.length > 0 &&
            !filteredTables.some((table) =>
              table.name.toLowerCase().includes(tableSearch.toLowerCase()),
            ) && <p className="sidebar-empty">No matching tables</p>}
        </div>
        {capabilities?.admin && !systemCatalog && (
          <ResourcePanel compact sample={sample} history={history} />
        )}
        <div className="sidebar-bottom">
          <div>
            <span
              className={`connection-dot ${catalogError ? "offline" : ""}`}
            />
            {catalogLoading
              ? "Connecting…"
              : catalogError
                ? "Connection unavailable"
                : "Connected over mTLS"}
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
            <span title={connectionContext.connection}>
              {connectionContext.database} / {connectionContext.namespace}
            </span>
            <ChevronRight size={13} />
            <strong>
              {workspaces.find((item) => item.id === workspace)?.label}
            </strong>
            {activeTransaction && (
              <span className="transaction-badge">
                Transaction {activeTransaction}
              </span>
            )}
            {workspace === "sql" && table && (
              <>
                <ChevronRight size={13} />
                <span className="breadcrumb-table" title={table.name}>
                  {table.name}
                </span>
              </>
            )}
          </div>
          <div className="topbar-right">
            {workspace !== "sql" && filteredTables.length > 0 && (
              <div className="mobile-table-picker">
                <Select
                  label="Selected table"
                  value={selected}
                  options={filteredTables.map((item) => ({
                    value: item.name,
                    label: item.name,
                  }))}
                  onChange={choose}
                  align="end"
                />
              </div>
            )}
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
              {isHosted ? "Hosted session" : "Local session"}
            </span>
          </div>
        </header>
        <div className="mobile-workspace-switcher">{workspaceSwitcher()}</div>
        <main
          className={
            workspace === "sql"
              ? "studio-main sql-main"
              : explorerWorkspace
                ? "studio-main explorer-main"
                : "studio-main management-main"
          }
        >
          {systemCatalog && (
            <p className="system-catalog-notice" role="note">
              System metadata · read-only. Maintained by Unified DB. Each source
              database is sampled independently; refresh to see changes.
              Certificate identities stay host-controlled.
            </p>
          )}
          {workspace === "sql" && (
            <div className="console-toolbar">
              <div>
                <SquareTerminal size={17} />
                <h1>SQL console</h1>
                {activeTransaction && (
                  <Button
                    className="button danger compact"
                    onClick={() =>
                      void nativeRequest("Cancel", activeTransaction).catch(
                        (error) => setManagementError(String(error)),
                      )
                    }
                  >
                    Cancel active transaction
                  </Button>
                )}
                {table && (
                  <span className="context-table" title={table.name}>
                    {table.name}
                  </span>
                )}
              </div>
              <Button
                className="button compact"
                onClick={() => navigate("relational")}
              >
                <Table2 size={15} />
                Browse data
              </Button>
            </div>
          )}
          {(managementError ||
            (error && (explorerWorkspace || workspace === "sql"))) && (
            <div className="error" role="alert">
              <CircleHelp size={18} />
              <div>
                <strong>Request could not complete</strong>
                <p>{managementError || error}</p>
              </div>
              <Button
                className="button compact"
                disabled={working}
                onClick={() => void reconnect()}
              >
                Reconnect
              </Button>
            </div>
          )}
          {reconnectNotice && (
            <details className="reconnect-note">
              <summary>
                Previous connection error · retain request IDs for unresolved
                writes
              </summary>
              <pre>{reconnectNotice}</pre>
            </details>
          )}
          {storageError && (
            <div className="query-storage-error" role="alert">
              <span>{storageError} Drafts remain available in memory.</span>
              {storageBlocked.current && (
                <Button
                  className="button compact"
                  onClick={() => {
                    try {
                      localStorage.removeItem(storageKey);
                      storageBlocked.current = false;
                      setStorageError("");
                      setQueryState((state) => ({ ...state }));
                    } catch (error) {
                      setStorageError(String(error));
                    }
                  }}
                >
                  Replace unreadable saved data
                </Button>
              )}
            </div>
          )}
          {collectionTool && table && (
            <section className="collection-tool-chrome">
              {collectionHeader()}
            </section>
          )}
          {workspace === "overview" && (
            <>
              <div className="workbench-heading">
                <Activity size={17} />
                <h1>Server overview</h1>
                <span>Live · 2 second refresh</span>
              </div>
              {telemetryError && (
                <p className="error">
                  Measurements unavailable or stale: {telemetryError}
                </p>
              )}
              <ResourcePanel
                sample={sample}
                history={history}
                heading={false}
                onCheckpoint={
                  capabilities?.admin
                    ? () => runNative("Checkpoint", undefined, false)
                    : undefined
                }
                onBackup={
                  capabilities?.admin
                    ? (destination) =>
                        runNative({ Backup: { destination } }, undefined, false)
                    : undefined
                }
              />
            </>
          )}
          {workspace === "diagram" && (
            <Erd
              tables={scopedTables}
              storageKey={contextKey(connectionContext)}
              onOpen={(name) => {
                setSelected(name);
                setPage(0);
                navigate("relational");
              }}
            />
          )}
          {workspace === "storage" && adminCatalog && (
            <StoragePanel
              key={contextKey(connectionContext)}
              tables={adminCatalog.tables}
              busy={nativeBusy}
              run={async (operation) => {
                const result = await runNative(operation, undefined, false);
                await refreshManagement();
                return result;
              }}
            />
          )}
          {workspace === "access" && !adminCatalog && (
            <Empty
              icon={<LoaderCircle className="spin" />}
              title="Loading access catalog"
              text="Reading roles, grants and policies."
            />
          )}
          {workspace === "access" && adminCatalog && (
            <AccessPanel
              catalog={adminCatalog}
              run={async (op) => {
                const value = await runNative(op);
                await refreshManagement();
                return value;
              }}
              busy={nativeBusy}
            />
          )}
          {workspace === "relational" && view === "graph" && (
            <>
              {nativeTable && (
                <Relationships
                  tables={nativeTables}
                  selected={nativeTable.name}
                  admin={!!capabilities?.admin && !!adminCatalog}
                  catalogEpoch={adminCatalog?.catalog_epoch}
                  securityEpoch={adminCatalog?.security_epoch}
                  busy={nativeBusy}
                  run={runCollection}
                  onSaved={changed}
                />
              )}
              <GraphExplorer
                tables={graphTables}
                data={graph}
                loading={nativeBusy}
                onExplore={async (args) => {
                  try {
                    setGraph(
                      await runNative({
                        GraphExplore: { ...args, start: parse(args.start) },
                      }),
                    );
                  } catch {}
                }}
                onInspect={async (name, key) => {
                  try {
                    const value = await runNative({
                      Get: { table: name, key: parse(key) },
                    });
                    const t = nativeTables.find((t) => t.name === name);
                    if (t && value.row)
                      setRecord({
                        table: {
                          ...t,
                          columns: t.columns.filter((c) => c.name in value.row),
                        },
                        row: value.row,
                      });
                  } catch {}
                }}
              />
            </>
          )}
          <div hidden={!modelWorkspace} className="model-workspace">
            <ModelPanels
              key={connectionVersion}
              workspace={modelView}
              onCreateCollection={
                workspace === "memory" && canManage
                  ? () => setCollection({ initialStorage: "MemoryOnly" })
                  : undefined
              }
              tables={
                workspace === "relational" && view === "logic"
                  ? nativeTable
                    ? [nativeTable]
                    : []
                  : workspace === "memory"
                    ? scopedTables.filter(
                        (table) => table.storage === "MemoryOnly",
                      )
                    : scopedTables
              }
              selectedTable={selected}
              embedded={workspace === "relational"}
              collectionScoped={workspace === "relational" && view === "logic"}
              onSelectTable={(name) => {
                setSelected(name);
                setPage(0);
                setGraph(null);
              }}
              catalog={adminCatalog}
              run={runNative}
              busy={nativeBusy}
              onRefresh={changed}
              onTransactionChange={setActiveTransaction}
              runCancel={(transaction) => nativeRequest("Cancel", transaction)}
            />
          </div>
          {workspace === "sql" ? (
            <>
              <div className="console-tabs">
                <Tabs
                  value={activeConsole?.id ?? null}
                  onValueChange={(value) => {
                    if (value) selectConsole(String(value));
                  }}
                >
                  <TabsList
                    className="console-tab-list"
                    aria-label="SQL consoles"
                  >
                    {consoles.map((console) => (
                      <div className="console-tab" key={console.id}>
                        <TabsTab value={console.id} disabled={executing}>
                          {console.title || "Untitled query"}
                        </TabsTab>
                        <Button
                          className="icon"
                          aria-label={`Close ${console.title || "Untitled query"}`}
                          disabled={executing}
                          onClick={() => closeConsole(console.id)}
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
                  aria-label="New SQL console"
                  title="New SQL console"
                  disabled={executing || consoles.length >= 12}
                  onClick={() => addConsole()}
                >
                  <Plus size={15} />
                </Button>
                <Button
                  type="button"
                  className="button compact history-toggle"
                  aria-expanded={showQueryHistory}
                  onClick={() => setShowQueryHistory(!showQueryHistory)}
                >
                  History
                </Button>
              </div>
              <div className="console-context">
                <label>
                  Console name
                  <Input
                    aria-label="Console name"
                    value={activeConsole?.title ?? ""}
                    onChange={(event) =>
                      editConsole({ title: event.target.value })
                    }
                  />
                </label>
                <span>
                  {connectionContext.database} / {connectionContext.namespace} ·
                  {isHosted
                    ? "SQL and binds kept for this session only"
                    : "SQL and binds saved in this browser"}{" "}
                  · results stay in memory
                </span>
              </div>
              {showQueryHistory && (
                <aside className="console-history" aria-label="Query history">
                  <div>
                    <strong>This context's query history</strong>
                    <Button
                      type="button"
                      className="button compact"
                      onClick={() =>
                        setQueryState((state) => ({
                          ...state,
                          history: state.history.filter(
                            (entry) =>
                              contextKey(entry.context) !== consoleContext,
                          ),
                        }))
                      }
                    >
                      Clear history
                    </Button>
                  </div>
                  {queryState.history
                    .filter(
                      (entry) => contextKey(entry.context) === consoleContext,
                    )
                    .map((entry) => (
                      <article key={entry.id}>
                        <span className={`history-status ${entry.status}`}>
                          {entry.status}
                        </span>
                        <div>
                          <code>{entry.query}</code>
                          <small>
                            {new Date(entry.executed_at).toLocaleString()} ·{" "}
                            {entry.elapsed_ms} ms · {entry.request_id}
                          </small>
                          {entry.error && <small>{entry.error}</small>}
                        </div>
                        <Button
                          type="button"
                          className="button compact"
                          disabled={executing || consoles.length >= 12}
                          onClick={() => {
                            addConsole(entry.query, entry.parameters);
                            setShowQueryHistory(false);
                          }}
                        >
                          Load in new console
                        </Button>
                      </article>
                    ))}
                  {!queryState.history.some(
                    (entry) => contextKey(entry.context) === consoleContext,
                  ) && (
                    <p>
                      No queries recorded in this context. Loading history never
                      executes a query.
                    </p>
                  )}
                </aside>
              )}
              <section className="editor-card">
                <div className="editor-heading">
                  <span>
                    <SquareTerminal size={16} /> Query editor
                  </span>
                  <div className="example-label">
                    <span>Examples</span>
                    <Select
                      label="SQL example"
                      value=""
                      placeholder="Choose a statement"
                      align="end"
                      onChange={(sql) => draft(sql)}
                      options={[
                        ...(table
                          ? [
                              {
                                value: tableQuery(table),
                                label: "Read selected table",
                              },
                            ]
                          : []),
                        ...(!systemCatalog
                          ? [
                              {
                                value: createExample,
                                label: "Create a notes table",
                              },
                              { value: insertExample, label: "Insert a note" },
                              {
                                value: "SELECT * FROM notes LIMIT 25;",
                                label: "Read notes",
                              },
                            ]
                          : [
                              {
                                value:
                                  "SELECT name, tenant, definition FROM roles;",
                                label: "Inspect system roles",
                              },
                            ]),
                      ]}
                    />
                  </div>
                </div>
                <SqlEditor
                  ref={queryInput}
                  value={query}
                  onChange={setQuery}
                  onRun={() => void execute()}
                  tables={tables.filter(
                    (t) =>
                      (t.namespace ??
                        (t.name.includes(".")
                          ? t.name.split(".")[0]
                          : "public")) === connectionContext.namespace,
                  )}
                  selected={selected}
                />
                <details className="parameters" open={parameters !== "[]"}>
                  <summary>
                    Parameters <span>Tagged JSON · $1, $2, …</span>
                  </summary>
                  <Textarea
                    aria-label="Query parameters"
                    spellCheck={false}
                    value={parameters}
                    onChange={(event) => setParameters(event.target.value)}
                  />
                  <p>
                    Values use core tags:{" "}
                    {`{"Text":"hello"}, {"Int":42}, {"Bool":true}, "Null"`}.
                    Enter numbers exactly; they are parsed in Rust.
                  </p>
                </details>
                <div className="editor-footer">
                  <span>
                    <ShieldCheck size={15} />
                    One statement ·{" "}
                    {systemCatalog
                      ? "system catalog · read-only"
                      : activeTransaction
                        ? "explicit transaction"
                        : "autocommit"}{" "}
                    · no automatic retries · Ctrl+Space suggestions
                  </span>
                  <Button
                    className="button primary"
                    disabled={executing || !query.trim()}
                    onClick={() => void execute()}
                  >
                    {executing ? (
                      <LoaderCircle size={16} className="spin" />
                    ) : (
                      <Play size={16} />
                    )}{" "}
                    {executing ? "Running…" : "Run query"}
                    <kbd>⌘ ↵</kbd>
                  </Button>
                </div>
              </section>
              <section className="query-results">
                <div className="result-heading">
                  <h2>
                    Results{" "}
                    {queryResult?.ok && (
                      <span className="success-pill">
                        <Check size={13} />
                        Completed in {queryResult.elapsed_ms} ms
                      </span>
                    )}
                  </h2>
                  <Button
                    className={`button compact ${raw ? "selected-button" : ""}`}
                    disabled={!queryResult?.raw}
                    onClick={() => setRaw(!raw)}
                  >
                    <FileJson2 size={15} />
                    {raw ? "Table view" : "Raw response"}
                  </Button>
                </div>
                {executing ? (
                  <Empty
                    icon={<LoaderCircle className="spin" />}
                    title="Executing your statement"
                    text="The request is submitted once through the Rust SDK."
                  />
                ) : queryResult?.ok ? (
                  raw ? (
                    <pre className="raw-result">{queryResult.raw}</pre>
                  ) : queryResult.kind === "Rows" ? (
                    <>
                      <Grid
                        columns={queryResult.columns || []}
                        rows={queryResult.rows || []}
                      />
                      <div className="query-summary">
                        {queryResult.rows?.length || 0} rows returned ·{" "}
                        {queryResult.affected} affected
                      </div>
                    </>
                  ) : (
                    <div className="receipt">
                      <Check size={24} />
                      <h3>
                        {queryResult.kind === "Receipt"
                          ? "Change committed"
                          : queryResult.found
                            ? "Commit receipt found"
                            : "No retained receipt found"}
                      </h3>
                      <p>
                        {queryResult.kind === "Receipt"
                          ? "The database confirmed the commit. Keep this receipt for reference."
                          : queryResult.found
                            ? "The server returned the retained commit receipt."
                            : "A missing receipt does not establish rollback. Expired receipts and volatile writes after restart can remain uncertain."}
                      </p>
                      <pre>{queryResult.raw}</pre>
                    </div>
                  )
                ) : (
                  <Empty
                    icon={<SquareTerminal />}
                    title="Ready when you are"
                    text={
                      systemCatalog
                        ? "Run a SELECT statement to inspect system metadata."
                        : activeTransaction
                          ? "Run a statement in the active transaction. Commit or roll back from Transactions."
                          : "Run a statement to see its results here. Writes commit immediately."
                    }
                  />
                )}
              </section>
              <div className="reconcile">
                <div>
                  <h3>Reconcile a request</h3>
                  <p>
                    Lost a response? Look up its request ID before retrying a
                    write.
                  </p>
                </div>
                <div className="reconcile-controls">
                  <Input
                    aria-label="Request ID to reconcile"
                    placeholder="Paste request ID"
                    value={outcomeId}
                    onChange={(event) => setOutcomeId(event.target.value)}
                  />
                  <Button
                    className="button secondary compact"
                    disabled={executing || !outcomeId.trim()}
                    onClick={() => void execute(true)}
                  >
                    Look up receipt
                  </Button>
                </div>
              </div>
              {requestId && (
                <div className="request-id">
                  Last request <code>{requestId}</code>
                </div>
              )}
            </>
          ) : !explorerWorkspace || collectionTool ? null : !table ? (
            <section className="empty-card">
              <Empty
                icon={
                  catalogLoading ? (
                    <LoaderCircle className="spin" />
                  ) : (
                    <Database />
                  )
                }
                title={
                  catalogLoading
                    ? "Connecting to your database"
                    : catalogError
                      ? "Your database is unavailable"
                      : "A clean slate for your data"
                }
                text={
                  catalogLoading
                    ? "Discovering the tables you can read."
                    : catalogError
                      ? "Check the database server, then refresh the catalog."
                      : "Create a collection with typed columns, or select an existing collection in the sidebar."
                }
              />
              <Button
                className="button primary"
                disabled={working}
                onClick={() =>
                  catalogError
                    ? void reconnect()
                    : capabilities?.admin
                      ? setCollection({})
                      : draft(createExample)
                }
              >
                {catalogError ? <RefreshCw size={16} /> : <Plus size={16} />}{" "}
                {catalogError
                  ? "Reconnect to database"
                  : "Create your first table"}
              </Button>
              <div className="empty-note">
                <ShieldCheck size={16} />
                Query text and binds are{" "}
                {isHosted ? "kept for this session only" : "saved locally"}.
                Results stay in memory.
              </div>
            </section>
          ) : (
            <>
              <section className="data-card">
                {collectionHeader()}
                {view === "indexes" ? (
                  <div className="collection-indexes">
                    {adminCatalog && nativeTable ? (
                      <IndexManager
                        table={nativeTable}
                        run={runNative}
                        onRefresh={changed}
                        busy={nativeBusy}
                      />
                    ) : (
                      <p>Index administration requires administrator access.</p>
                    )}
                  </div>
                ) : view === "schema" ? (
                  canManage && nativeTable && adminCatalog ? (
                    <div className="schema-wrap">
                      <SegmentedControl
                        aria-label="Schema view"
                        className="dt-density schema-mode"
                        value={schemaMode}
                        onValueChange={(value) => {
                          if (value === "table" || value === "raw")
                            setSchemaMode(value);
                        }}
                      >
                        <SegmentedControlIndicator />
                        <SegmentedControlItem value="table">
                          Table
                        </SegmentedControlItem>
                        <SegmentedControlItem value="raw">
                          Raw
                        </SegmentedControlItem>
                      </SegmentedControl>
                      {schemaMode === "raw" ? (
                        <RawSchema
                          key={contextKey(connectionContext)}
                          table={nativeTable.name}
                          busy={nativeBusy}
                          onApplied={changed}
                        />
                      ) : (
                        <CollectionForm
                          // A changed definition restarts the draft; an unchanged refresh keeps it.
                          key={encodeNative(nativeTable)}
                          inline
                          settingsOpen={settingsOpen}
                          onSettingsOpenChange={setSettingsOpen}
                          roles={adminCatalog.roles}
                          table={nativeTable}
                          tables={nativeTables}
                          catalogEpoch={adminCatalog.catalog_epoch}
                          securityEpoch={adminCatalog.security_epoch}
                          busy={nativeBusy}
                          run={runCollection}
                          onSaved={changed}
                          onClose={() => {}}
                        />
                      )}
                    </div>
                  ) : (
                    <div className="schema-wrap">
                      <DataTable
                        label={`${table.name} schema`}
                        storageKey="schema"
                        className="schema-table"
                        columns={[
                          {
                            id: "column",
                            label: "Column",
                            cell: (column) => (
                              <span className="schema-name">
                                <Columns3 size={14} aria-hidden="true" />
                                {column.name}
                              </span>
                            ),
                          },
                          {
                            id: "type",
                            label: "Type",
                            cell: (column) => <code>{column.data_type}</code>,
                          },
                          {
                            id: "nullable",
                            label: "Nullable",
                            cell: (column) => (column.nullable ? "Yes" : "No"),
                          },
                          {
                            id: "key",
                            label: "Key",
                            cell: (column) => {
                              const primary = table.primary_key.includes(
                                column.name,
                              );
                              const unique = nativeTable?.unique?.some(
                                (group) => group.includes(column.name),
                              );
                              return (
                                <>
                                  {primary && (
                                    <span className="key-label">
                                      <KeyRound size={13} aria-hidden="true" />
                                      Primary key
                                    </span>
                                  )}
                                  {unique && (
                                    <span className="key-label">Unique</span>
                                  )}
                                  {!primary && !unique && "—"}
                                </>
                              );
                            },
                          },
                        ]}
                        rows={table.columns}
                        rowKey={(column) => column.name}
                      />
                      <p className="schema-note">
                        Only fully readable columns appear here. Restricted
                        fields and policy expressions are omitted.
                      </p>
                    </div>
                  )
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
                          disabled={working}
                          onClick={() => {
                            changed();
                          }}
                        >
                          <RefreshCw
                            size={15}
                            className={loading ? "spin" : ""}
                          />
                          <span>Refresh</span>
                        </Button>
                        <Button
                          className="button primary compact"
                          disabled={executing || systemCatalog}
                          onClick={prepareInsert}
                        >
                          <Plus size={16} />
                          Insert record
                        </Button>
                      </div>
                    </div>
                    <div className="data-layout">
                      <div className="data-grid-wrap">
                        {loading ? (
                          <Empty
                            icon={<LoaderCircle className="spin" />}
                            title="Loading records"
                            text="Reading an authorized snapshot."
                          />
                        ) : result?.ok ? (
                          <Grid
                            columns={result.columns || []}
                            rows={shownRows}
                            table={table}
                            inspected={inspected}
                            onInspect={setInspected}
                            storageKey={`${contextKey(connectionContext)}:${selected}`}
                            selectKey={systemCatalog ? undefined : selectKeyOf}
                            selection={selectedRows}
                            onSelectionChange={setSelectedRows}
                            toolbar={
                              selectedCells.length > 0 &&
                              table && (
                                <BatchActions
                                  key={selected}
                                  count={selectedCells.length}
                                  columns={(nativeTable?.columns ?? []).filter(
                                    (column) =>
                                      !table.primary_key.includes(
                                        column.name,
                                      ) &&
                                      result.columns!.includes(column.name),
                                  )}
                                  busy={working}
                                  readOnly={systemCatalog}
                                  onClear={() => setSelectedRows([])}
                                  onDelete={() =>
                                    runBatch(
                                      () =>
                                        deleteBatch(
                                          selected,
                                          table.primary_key,
                                          selectedRecords(),
                                        ),
                                      "deleted",
                                    )
                                  }
                                  onPatch={(column, value) =>
                                    runBatch(
                                      () =>
                                        patchBatch(
                                          selected,
                                          table.primary_key,
                                          selectedRecords(),
                                          column,
                                          value,
                                        ),
                                      "updated",
                                    )
                                  }
                                  onDuplicate={() =>
                                    runBatch(
                                      () =>
                                        duplicateBatch(
                                          selected,
                                          table.primary_key,
                                          selectedRecords(),
                                        ),
                                      "duplicated",
                                    )
                                  }
                                  onExport={exportSelected}
                                />
                              )
                            }
                            sort={sort}
                            descending={descending}
                            onSort={(column) => {
                              setDescending(
                                column === sort ? !descending : false,
                              );
                              setSort(column);
                              setPage(0);
                            }}
                          />
                        ) : (
                          <Empty
                            icon={<CircleHelp />}
                            title="Records unavailable"
                            text="See the request error above. You can use the SQL console to narrow your query."
                          />
                        )}
                      </div>
                      {inspected && (
                        <aside
                          className="inspector"
                          aria-label="Record inspector"
                        >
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
                            {result?.columns?.map((column, index) => (
                              <div className="field" key={index}>
                                <label>
                                  {table.primary_key.includes(column) && (
                                    <KeyRound size={12} />
                                  )}{" "}
                                  {column}
                                  <span>{inspected[index]?.kind}</span>
                                </label>
                                <pre>{inspected[index]?.text}</pre>
                              </div>
                            ))}
                          </div>
                          <div className="inspector-actions">
                            <Button
                              className="button secondary compact"
                              disabled={systemCatalog}
                              onClick={() => prepareChange(false)}
                            >
                              <SquareTerminal size={15} />
                              Edit record
                            </Button>
                            <Button
                              className="button danger compact"
                              disabled={systemCatalog}
                              onClick={() => prepareChange(true)}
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
                          : result?.ok
                            ? `${shownRows.length} ${filter ? "matching " : ""}records on this page`
                            : "No records loaded"}
                        {result?.ok && !loading && (
                          <span className="timing">{result.elapsed_ms} ms</span>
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
                            options={[25, 50, 100].map((size) => ({
                              value: String(size),
                              label: String(size),
                            }))}
                            align="end"
                            disabled={working}
                          />
                        </div>
                        <span>Page {page + 1}</span>
                        <Button
                          className="icon bordered"
                          aria-label="Previous page"
                          disabled={page === 0 || working}
                          onClick={() => setPage(page - 1)}
                        >
                          <ChevronLeft size={16} />
                        </Button>
                        <Button
                          className="icon bordered"
                          aria-label="Next page"
                          disabled={!hasNext || working || page >= 10000}
                          onClick={() => setPage(page + 1)}
                        >
                          <ChevronRight size={16} />
                        </Button>
                      </div>
                    </div>
                  </>
                )}
              </section>
            </>
          )}
          <ActionInspector />
        </main>
        {confirmReconnect && (
          <div className="delete-overlay">
            <dialog
              ref={(dialog) => {
                if (dialog && !dialog.open) dialog.showModal();
              }}
              onCancel={() => {
                setConfirmReconnect(false);
                setPendingContext(null);
              }}
              aria-label="Reconnect this tab"
              className="delete-dialog"
            >
              <h2>
                {pendingContext ? "Switch workspace?" : "Reconnect this tab?"}
              </h2>
              <p>
                This ends this tab's transaction and discards uncommitted
                changes. Keep request IDs for any unresolved commit.
              </p>
              {pendingContext && (
                <p>
                  Switching to {pendingContext.database} /{" "}
                  {pendingContext.namespace} on{" "}
                  {profiles.find(
                    (profile) => profile.id === pendingContext.connection,
                  )?.name ?? pendingContext.connection}
                  .
                </p>
              )}
              <div>
                <Button
                  className="button"
                  onClick={() => {
                    setConfirmReconnect(false);
                    setPendingContext(null);
                  }}
                >
                  Cancel
                </Button>
                <Button
                  className="button danger"
                  disabled={reconnecting}
                  onClick={() => void reconnect(true)}
                >
                  {pendingContext
                    ? "End transaction and switch"
                    : "End transaction and reconnect"}
                </Button>
              </div>
            </dialog>
          </div>
        )}
        {hierarchy && (
          <HierarchyManager
            kind={hierarchy}
            name={
              hierarchy === "database"
                ? connectionContext.database
                : connectionContext.namespace
            }
            run={runNative}
            busy={working}
            onClose={() => setHierarchy(undefined)}
            onApplied={async (newName?: string) => {
              const kind = hierarchy;
              let profileFailure = "";
              const currentProfiles = await connectionProfiles({
                action: "list",
              }).catch((failure) => {
                profileFailure =
                  "Database change completed; saved connection defaults need review: " +
                  String(failure);
                return { connections: [], revision: profileRevision };
              });
              if (currentProfiles.connections.length) {
                setProfiles(currentProfiles.connections);
                setProfileRevision(Number(currentProfiles.revision));
              }
              const currentProfile: ConnectionProfile | undefined =
                currentProfiles.connections.find(
                  (profile: ConnectionProfile) =>
                    profile.id === connectionContext.connection,
                );
              let profileUpdate: ConnectionProfile | undefined;
              if (
                currentProfile?.default_database === connectionContext.database
              ) {
                if (kind === "database")
                  profileUpdate = {
                    ...currentProfile,
                    default_database: newName ?? "default",
                    default_namespace: newName
                      ? currentProfile.default_namespace
                      : "public",
                  };
                else if (
                  currentProfile.default_namespace ===
                  connectionContext.namespace
                )
                  profileUpdate = {
                    ...currentProfile,
                    default_namespace: newName ?? "public",
                  };
              }
              if (profileUpdate) {
                try {
                  const saved = await connectionProfiles({
                    action: "save",
                    revision: currentProfiles.revision,
                    profile: profileUpdate,
                  });
                  setProfiles(saved.connections);
                  setProfileRevision(Number(saved.revision));
                } catch (failure) {
                  profileFailure =
                    "Database change completed; saved connection defaults need review: " +
                    String(failure);
                }
              }
              setHierarchy(undefined);
              await reconnect(true, {
                ...connectionContext,
                ...(kind === "database"
                  ? {
                      database: newName ?? "default",
                      namespace: newName
                        ? connectionContext.namespace
                        : "public",
                    }
                  : { namespace: newName ?? "public" }),
              });
              if (profileFailure) setManagementError(profileFailure);
            }}
          />
        )}
        {record && (
          <RecordForm
            table={record.table}
            row={record.row}
            busy={nativeBusy}
            onSave={async (op) => {
              await runNative(op, activeTransaction);
              setRecord(null);
              changed();
            }}
            onClose={() => setRecord(null)}
          />
        )}
        {collection && adminCatalog && (
          <CollectionForm
            table={collection.table}
            initialStorage={collection.initialStorage}
            tables={nativeTables}
            catalogEpoch={adminCatalog.catalog_epoch}
            securityEpoch={adminCatalog.security_epoch}
            busy={nativeBusy}
            run={runCollection}
            onSaved={() => {
              setCollection(null);
              changed();
            }}
            onClose={() => setCollection(null)}
          />
        )}
        <ConfirmDelete
          open={!!deleteRow}
          onOpenChange={(open) => {
            if (!open) setDeleteRow(null);
          }}
          title="Delete this record?"
          description="The core will enforce constraints and triggers."
          detail={deleteRow ? encodeNative(deleteRow) : undefined}
          busy={nativeBusy}
          onConfirm={async () => {
            await runNative(
              { Delete: { table: selected, key: deleteRow } },
              activeTransaction,
            );
            changed();
          }}
        />
        <ToastRegion className="toast-region">
          {() => (
            <Toast className="toast">
              <ToastTitle />
              <ToastDescription />
            </Toast>
          )}
        </ToastRegion>
      </ResizablePanel>
    </Resizable>
  );
}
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
  selectKey,
  selection,
  onSelectionChange,
  toolbar,
  storageKey,
}: {
  columns: string[];
  rows: Cell[][];
  table?: Table;
  inspected?: Cell[] | null;
  onInspect?: (row: Cell[]) => void;
  sort?: string | null;
  descending?: boolean;
  onSort?: (column: string) => void;
  selectKey?: (row: Cell[]) => string | null;
  selection?: string[];
  onSelectionChange?: (value: string[]) => void;
  toolbar?: React.ReactNode;
  storageKey?: string;
}) {
  const definitions: DataColumn<Cell[]>[] = columns.map((column, index) => ({
    id: column,
    label: column,
    header: (
      <>
        {table?.primary_key.includes(column) ? (
          <KeyRound size={12} className="key-icon" aria-hidden="true" />
        ) : (
          <Columns3 size={12} aria-hidden="true" />
        )}
        <span>{column}</span>
        <span className="column-type">
          {table?.columns.find((item) => item.name === column)?.data_type}
        </span>
      </>
    ),
    cellClass: (row) => `cell-${row[index].kind.toLowerCase()}`,
    cell: (row) => {
      const cell = row[index];
      return cell.kind === "Bool" ? (
        <span className={`bool ${cell.text === "true" ? "true" : "false"}`}>
          {cell.text}
        </span>
      ) : (
        <span title={cell.text}>{cell.text}</span>
      );
    },
  }));
  const keys = new Map(rows.map((row, index) => [row, `r${index}`]));
  return (
    <DataTable
      label={table ? `${table.name} records` : "Query results"}
      storageKey={storageKey}
      columns={definitions}
      rows={rows}
      rowKey={(row) => keys.get(row)!}
      rowLabel={(_row, index) => `row ${index + 1}`}
      rowNumbers
      selectKey={selectKey}
      selection={selection}
      onSelectionChange={onSelectionChange}
      sort={sort}
      descending={descending}
      onSort={onSort}
      onRowActivate={onInspect}
      activeKey={inspected ? keys.get(inspected) : null}
      toolbar={toolbar}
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
createRoot(document.getElementById("root")!).render(
  isHosted ? (
    <HostedGate>
      <App />
    </HostedGate>
  ) : (
    <LocalGate>
      <App />
    </LocalGate>
  ),
);
