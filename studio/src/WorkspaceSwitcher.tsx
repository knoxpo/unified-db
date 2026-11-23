import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  Database,
  Folder,
  Plus,
  RefreshCw,
  Settings2,
  ShieldCheck,
  Trash2,
  X,
} from "lucide-react";
import { stringify } from "lossless-json";
import { Select } from "./Select";
import { isHosted } from "./hosted-auth";
import "./workspace-switcher.css";

export interface WorkspaceContext {
  connection: string;
  database: string;
  namespace: string;
}
export interface ConnectionConfig {
  address: string;
  server_name: string;
  ca_cert: string;
  client_cert: string;
  client_key: string;
  timeout_ms: number;
}
export interface ConnectionProfile {
  id: string;
  name: string;
  config: ConnectionConfig;
  default_database: string;
  default_namespace: string;
}
export interface ConnectionDiscovery {
  databases: { name: string; is_default: boolean }[];
  namespaces: string[];
  database: string;
}
type Discovered = {
  key: string;
  databases: ConnectionDiscovery["databases"];
  namespaces: Record<string, string[]>;
};
export const connectionFingerprint = (profile: ConnectionProfile) =>
  JSON.stringify([
    profile.id,
    profile.config.address,
    profile.config.server_name,
    profile.config.ca_cert,
    profile.config.client_cert,
    profile.config.client_key,
    profile.config.timeout_ms,
  ]);
export function connectionDiscovery(output: unknown): ConnectionDiscovery {
  if (!output || typeof output !== "object")
    throw Error("The server returned no connection discovery.");
  const value = output as Record<string, unknown>;
  if (
    !Array.isArray(value.databases) ||
    !value.databases.length ||
    value.databases.some(
      (database) =>
        !database ||
        typeof database !== "object" ||
        !validDatabaseName(database.name) ||
        typeof database.is_default !== "boolean",
    )
  )
    throw Error(
      "Connected, but the server returned no valid visible databases.",
    );
  const databases = value.databases as ConnectionDiscovery["databases"];
  if (
    typeof value.database !== "string" ||
    !databases.some((database) => database.name === value.database)
  )
    throw Error(
      "Connected, but the server did not identify a visible database.",
    );
  if (
    !Array.isArray(value.namespaces) ||
    value.namespaces.some(
      (namespace) =>
        typeof namespace !== "string" || !validNamespaceName(namespace),
    )
  )
    throw Error("Connected, but namespace discovery returned invalid names.");
  return {
    databases: [
      ...new Map(
        databases.map((database) => [database.name, database]),
      ).values(),
    ],
    database: value.database,
    namespaces: [...new Set(value.namespaces)],
  };
}
export function validateDiscoveredDefaults(
  profile: ConnectionProfile,
  discovery: Discovered,
): void {
  if (connectionFingerprint(profile) !== discovery.key) return;
  if (
    !discovery.databases.some(
      (database) => database.name === profile.default_database,
    )
  )
    throw Error("Choose a discovered default database before saving.");
  if (
    !discovery.namespaces[profile.default_database]?.includes(
      profile.default_namespace,
    )
  )
    throw Error("Choose a discovered default namespace before saving.");
}
const profileFingerprint = (profile: ConnectionProfile) =>
  JSON.stringify([
    profile.id,
    profile.name,
    profile.config.address,
    profile.config.server_name,
    profile.config.ca_cert,
    profile.config.client_cert,
    profile.config.client_key,
    profile.config.timeout_ms,
    profile.default_database,
    profile.default_namespace,
  ]);
export function validDatabaseName(value: string): boolean {
  return value.length <= 63 && /^[a-z0-9_-]+$/.test(value);
}
export function validNamespaceName(value: string): boolean {
  return value.length <= 128 && /^[A-Za-z_][A-Za-z0-9_]*$/.test(value);
}
export function validateConnectionProfile(
  profile: ConnectionProfile,
): ConnectionProfile {
  if (!profile.id.trim() || !profile.name.trim())
    throw Error("A connection ID and name are required.");
  if (!profile.config.address.trim() || !profile.config.server_name.trim())
    throw Error("An address and TLS server name are required.");
  for (const field of ["ca_cert", "client_cert", "client_key"] as const) {
    const path = profile.config[field];
    if (!path.trim() || /[\r\n]/.test(path) || path.includes("-----BEGIN"))
      throw Error(
        "TLS credentials must be filesystem paths, not PEM contents.",
      );
  }
  if (
    !Number.isSafeInteger(profile.config.timeout_ms) ||
    profile.config.timeout_ms <= 0 ||
    profile.config.timeout_ms > 600000
  )
    throw Error("Timeout must be between 1 and 600000 milliseconds.");
  if (!validDatabaseName(profile.default_database))
    throw Error(
      "Default database must use a–z, 0–9, _ or -, and contain 1–63 characters.",
    );
  if (!validNamespaceName(profile.default_namespace))
    throw Error(
      "Default namespace must be an ASCII identifier of at most 128 characters.",
    );
  return profile;
}
export function Dialog({
  title,
  busy,
  onClose,
  children,
  className = "",
  closeLabel = "Close workspace dialog",
}: {
  title: string;
  busy: boolean;
  onClose: () => void;
  children: ReactNode;
  className?: string;
  closeLabel?: string;
}) {
  const label = useId();
  const host = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const background = [...document.body.children].filter(
      (element): element is HTMLElement =>
        element instanceof HTMLElement &&
        element !== host.current?.parentElement,
    );
    const inert = background.map((element) => element.inert);
    background.forEach((element) => {
      element.inert = true;
    });
    host.current
      ?.querySelector<HTMLElement>(
        "input:not([disabled]),button:not([disabled])",
      )
      ?.focus();
    return () => {
      background.forEach((element, index) => {
        element.inert = inert[index];
      });
      if (previous?.isConnected) previous.focus();
    };
  }, []);
  return createPortal(
    <div className="ws-overlay">
      <div
        className={`ws-dialog ${className}`.trim()}
        role="dialog"
        aria-modal="true"
        aria-labelledby={label}
        ref={host}
        onKeyDown={(event) => {
          if (event.key === "Escape" && !busy) {
            event.preventDefault();
            event.stopPropagation();
            onClose();
          }
          if (event.key === "Tab") {
            const controls = [
              ...(host.current?.querySelectorAll<HTMLElement>(
                'input:not([disabled]),button:not([disabled]),textarea:not([disabled]),[tabindex="0"]',
              ) ?? []),
            ];
            const first = controls[0],
              last = controls.at(-1);
            if (event.shiftKey && document.activeElement === first) {
              event.preventDefault();
              last?.focus();
            } else if (!event.shiftKey && document.activeElement === last) {
              event.preventDefault();
              first?.focus();
            }
          }
        }}
      >
        <header>
          <h2 id={label}>{title}</h2>
          <button
            type="button"
            className="icon"
            aria-label={closeLabel}
            disabled={busy}
            onClick={onClose}
          >
            <X size={17} />
          </button>
        </header>
        {children}
      </div>
    </div>,
    document.body,
  );
}
function TextField({
  label,
  value,
  onChange,
  disabled = false,
  hint,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
  hint?: string;
}) {
  return (
    <label className="ws-field">
      <span>{label}</span>
      <input
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
        spellCheck={false}
      />
      {hint && <small>{hint}</small>}
    </label>
  );
}
export function WorkspaceSwitcher({
  profiles,
  revision,
  context,
  databases,
  namespaces,
  admin,
  busy,
  onSelect,
  manage,
  createDatabase,
  createNamespace,
  manageHierarchy,
}: {
  profiles: ConnectionProfile[];
  revision: number;
  context: WorkspaceContext;
  databases: { name: string; is_default: boolean }[];
  namespaces: string[];
  admin: boolean;
  busy: boolean;
  onSelect: (context: WorkspaceContext) => void;
  manage: (request: any) => Promise<any>;
  createDatabase: (name: string) => Promise<void>;
  createNamespace: (name: string) => Promise<void>;
  manageHierarchy?: (kind: "database" | "namespace") => void;
}) {
  const [dialog, setDialog] = useState<
    "connections" | "database" | "namespace"
  >();
  const [editing, setEditing] = useState<ConnectionProfile>();
  const [expanded, setExpanded] = useState(false);
  const [credentials, setCredentials] = useState<
    Partial<Record<"ca_cert" | "client_cert" | "client_key", string>>
  >({});
  const [uploadVersion, setUploadVersion] = useState(0);
  const [editorRevision, setEditorRevision] = useState(revision);
  const [timeout, setTimeout] = useState("10000");
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [testResult, setTestResult] = useState<unknown>();
  const [removeConfirmed, setRemoveConfirmed] = useState(false);
  const [name, setName] = useState("");
  const [discovery, setDiscovery] = useState<Discovered>();
  const editor = useRef(editing);
  const timeoutText = useRef(timeout);
  const savedConnection = useRef("");
  const editorBaseline = useRef("");
  const discoveryTicket = useRef(0);
  const pendingDiscovery = useRef(0);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      discoveryTicket.current++;
    };
  }, []);
  function replaceEditor(profile: ConnectionProfile | undefined) {
    editor.current = profile;
    setEditing(profile);
  }
  function replaceTimeout(value: string) {
    timeoutText.current = value;
    setTimeout(value);
  }
  function clearDiscovery() {
    discoveryTicket.current++;
    setDiscovery(undefined);
    setTestResult(undefined);
  }
  const hierarchyChoicesKey = JSON.stringify([
    databases.map((database) => database.name),
    namespaces,
  ]);
  useEffect(() => {
    clearDiscovery();
  }, [hierarchyChoicesKey]);
  function currentFingerprint() {
    return JSON.stringify([
      editor.current ? profileFingerprint(editor.current) : "",
      timeoutText.current,
    ]);
  }
  const locked = busy || working;
  useEffect(() => {
    const saved = profiles.find((profile) => profile.id === editing?.id);
    if (
      saved &&
      editing &&
      profileFingerprint(saved) === profileFingerprint(editing) &&
      String(saved.config.timeout_ms) === timeout
    )
      setEditorRevision(revision);
  }, [profiles, revision, editing, timeout]);
  useEffect(() => {
    const profile = profiles.find(
      (profile) => profile.id === editor.current?.id,
    );
    if (!profile) {
      if (savedConnection.current) clearDiscovery();
      savedConnection.current = "";
      return;
    }
    const fingerprint = connectionFingerprint(profile);
    if (savedConnection.current && savedConnection.current !== fingerprint)
      clearDiscovery();
    savedConnection.current = fingerprint;
  }, [profiles, editing?.id]);
  function choose(profile: ConnectionProfile) {
    setCredentials({});
    setUploadVersion((value) => value + 1);
    editorBaseline.current = profileFingerprint(profile);
    clearDiscovery();
    replaceEditor({ ...profile, config: { ...profile.config } });
    replaceTimeout(String(profile.config.timeout_ms));
    savedConnection.current = profiles.some((saved) => saved.id === profile.id)
      ? connectionFingerprint(profile)
      : "";
    setEditorRevision(revision);
    setError("");
    setMessage("");
    setTestResult(undefined);
    setRemoveConfirmed(false);
  }
  useEffect(() => {
    const current = editor.current;
    const saved = profiles.find((profile) => profile.id === current?.id);
    if (
      current &&
      saved &&
      editorBaseline.current &&
      profileFingerprint(current) === editorBaseline.current &&
      timeoutText.current === String(current.config.timeout_ms) &&
      profileFingerprint(saved) !== editorBaseline.current
    ) {
      editorBaseline.current = profileFingerprint(saved);
      replaceEditor({ ...saved, config: { ...saved.config } });
      replaceTimeout(String(saved.config.timeout_ms));
      setEditorRevision(revision);
      clearDiscovery();
    }
  }, [profiles, revision]);
  function update(change: Partial<ConnectionProfile>) {
    if (editor.current) replaceEditor({ ...editor.current, ...change });
    setMessage("");
    setError("");
    setTestResult(undefined);
    setRemoveConfirmed(false);
  }
  function updateConfig(
    field: Exclude<keyof ConnectionConfig, "timeout_ms">,
    value: string,
  ) {
    if (editor.current)
      replaceEditor({
        ...editor.current,
        config: { ...editor.current.config, [field]: value },
      });
    clearDiscovery();
    setMessage("");
    setError("");
    setTestResult(undefined);
    setRemoveConfirmed(false);
  }
  function selectConnection(profile: ConnectionProfile) {
    onSelect({
      connection: profile.id,
      database: profile.default_database,
      namespace: profile.default_namespace || "public",
    });
  }
  async function refresh() {
    setError("");
    setWorking(true);
    try {
      await manage({ action: "list" });
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setWorking(false);
    }
  }
  function openConnections() {
    setDialog("connections");
    const current =
      profiles.find((profile) => profile.id === context.connection) ??
      profiles[0];
    if (current) choose(current);
    else replaceEditor(undefined);
    void refresh();
  }
  function newProfile() {
    choose({
      id: crypto.randomUUID(),
      name: "New connection",
      config: {
        address: "127.0.0.1:7443",
        server_name: "localhost",
        ca_cert: isHosted ? "uploaded" : "",
        client_cert: isHosted ? "uploaded" : "",
        client_key: isHosted ? "uploaded" : "",
        timeout_ms: 10000,
      },
      default_database: "default",
      default_namespace: "public",
    });
  }
  function parsedProfile(forDiscovery = false) {
    const profile = editor.current;
    const timeout = timeoutText.current;
    if (!profile) throw Error("Select or add a connection.");
    if (!/^[1-9]\d*$/.test(timeout) || !Number.isSafeInteger(Number(timeout)))
      throw Error("Timeout must be a positive safe integer in milliseconds.");
    return validateConnectionProfile({
      ...profile,
      default_database:
        forDiscovery && !validDatabaseName(profile.default_database)
          ? "default"
          : profile.default_database,
      default_namespace:
        forDiscovery && !validNamespaceName(profile.default_namespace)
          ? "public"
          : profile.default_namespace,
      config: { ...profile.config, timeout_ms: Number(timeout) },
    });
  }
  function uploaded() {
    if (!isHosted || !Object.keys(credentials).length) return {};
    if (
      !credentials.ca_cert ||
      !credentials.client_cert ||
      !credentials.client_key
    )
      throw Error(
        "Choose all three credential files when adding or replacing credentials.",
      );
    return { credentials };
  }
  async function discover(database?: string) {
    if (locked) return;
    const ticket = ++discoveryTicket.current;
    pendingDiscovery.current = ticket;
    const fingerprint = currentFingerprint();
    const applicable = () =>
      mounted.current &&
      discoveryTicket.current === ticket &&
      currentFingerprint() === fingerprint;
    setError("");
    setMessage("");
    setTestResult(undefined);
    if (!database) setDiscovery(undefined);
    setWorking(true);
    try {
      const profile = parsedProfile(true);
      const key = connectionFingerprint(profile);
      const output = await manage({
        action: "test",
        profile,
        ...uploaded(),
        ...(database ? { discover_database: database } : {}),
      });
      if (!applicable()) return;
      if (output?.ok === false || output?.error)
        throw Error(
          typeof output.error === "string"
            ? output.error
            : "Connection discovery failed.",
        );
      setTestResult(output);
      const found = connectionDiscovery(output);
      if (database && found.database !== database)
        throw Error(
          "The server returned a different database during namespace discovery.",
        );
      const current = editor.current!;
      const namespace = found.namespaces.includes(current.default_namespace)
        ? current.default_namespace
        : !current.default_namespace && found.namespaces.includes("public")
          ? "public"
          : "";
      replaceEditor({
        ...current,
        default_database: found.database,
        default_namespace: namespace,
      });
      setDiscovery((previous) => ({
        key,
        databases: found.databases,
        namespaces: {
          ...(previous?.key === key ? previous.namespaces : {}),
          [found.database]: found.namespaces,
        },
      }));
      setMessage(
        "Connection verified. Available databases and namespaces are loaded.",
      );
      if (!found.namespaces.length)
        setError(
          `Connected to ${found.database}, but no namespaces are visible. Choose another discovered database or check access.`,
        );
      else if (!namespace)
        setError(
          "Connection verified. Choose a discovered default namespace before saving.",
        );
    } catch (failure) {
      if (applicable())
        setError(
          `${database ? "Namespace" : "Connection"} discovery failed: ${failure instanceof Error ? failure.message : String(failure)}`,
        );
    } finally {
      if (mounted.current && pendingDiscovery.current === ticket)
        setWorking(false);
    }
  }
  function selectDefaultDatabase(database: string) {
    if (locked || !editor.current) return;
    replaceEditor({ ...editor.current, default_database: database });
    setRemoveConfirmed(false);
    void discover(database);
  }
  async function perform(action: "save" | "test" | "remove") {
    if (locked) return;
    if (action === "test") {
      await discover();
      return;
    }
    setError("");
    setMessage("");
    setWorking(true);
    try {
      if (action === "remove") {
        if (!editing || editing.id === "default" || !removeConfirmed)
          throw Error(
            "The default connection cannot be removed. Confirm removal of a custom profile.",
          );
        await manage({
          action: "remove",
          revision: editorRevision,
          id: editing.id,
        });
        if (editing.id === context.connection) {
          const fallback =
            profiles.find((profile) => profile.id === "default") ??
            profiles.find((profile) => profile.id !== editing.id);
          if (fallback) selectConnection(fallback);
        }
        clearDiscovery();
        replaceEditor(undefined);
        setMessage("Connection removed.");
        setRemoveConfirmed(false);
      } else {
        const profile = parsedProfile();
        if (discovery) validateDiscoveredDefaults(profile, discovery);
        const output = await manage({
          action: "save",
          revision: editorRevision,
          profile,
          ...uploaded(),
        });
        if (
          output &&
          typeof output === "object" &&
          (output.ok === false || output.error)
        )
          throw Error(
            typeof output.error === "string"
              ? output.error
              : "Connection operation failed.",
          );
        editorBaseline.current = profileFingerprint(profile);
        setCredentials({});
        setUploadVersion((value) => value + 1);
        replaceEditor(profile);
        replaceTimeout(String(profile.config.timeout_ms));
        setTestResult(undefined);
        setMessage("Connection saved. Select it in the sidebar when ready.");
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setWorking(false);
    }
  }
  const discovered =
    editing &&
    discovery &&
    connectionFingerprint({
      ...editing,
      config: { ...editing.config, timeout_ms: Number(timeout) },
    }) === discovery.key
      ? discovery
      : undefined;
  const defaultDatabases = discovered
    ? discovered.databases.map((database) => ({
        value: database.name,
        label: `${database.name}${database.is_default ? " (server default)" : ""}`,
      }))
    : editing?.default_database
      ? [
          {
            value: editing.default_database,
            label: `${editing.default_database} · unverified`,
          },
        ]
      : [];
  const defaultNamespaces = discovered
    ? (discovered.namespaces[editing!.default_database] ?? []).map(
        (namespace) => ({ value: namespace, label: namespace }),
      )
    : editing?.default_namespace
      ? [
          {
            value: editing.default_namespace,
            label: `${editing.default_namespace} · unverified`,
          },
        ]
      : [];
  function openCreate(kind: "database" | "namespace") {
    setDialog(kind);
    setName("");
    setError("");
    setMessage("");
  }
  async function create(event: React.FormEvent) {
    event.preventDefault();
    if (locked || !admin) return;
    setError("");
    if (
      dialog === "database"
        ? !validDatabaseName(name)
        : !validNamespaceName(name)
    ) {
      setError(
        dialog === "database"
          ? "Use 1–63 lowercase letters, digits, _ or -."
          : "Use an ASCII identifier of at most 128 characters, starting with a letter or _.",
      );
      return;
    }
    setWorking(true);
    try {
      if (dialog === "database") {
        await createDatabase(name);
        onSelect({ ...context, database: name, namespace: "public" });
      } else {
        await createNamespace(name);
        onSelect({ ...context, namespace: name });
      }
      setDialog(undefined);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setWorking(false);
    }
  }
  return (
    <section
      className="workspace-switcher"
      aria-label="Connection, database and namespace"
    >
      <button
        type="button"
        className="ws-summary"
        aria-expanded={expanded}
        onClick={() => setExpanded((open) => !open)}
      >
        <span className="ws-summary-icon">
          <Database size={15} />
        </span>
        <span className="ws-summary-text">
          <strong>
            {profiles.find((profile) => profile.id === context.connection)
              ?.name ?? "No connection"}
          </strong>
          <small>
            <span>{context.database || "—"}</span>
            <span aria-hidden="true">/</span>
            <span>{context.namespace || "public"}</span>
          </small>
        </span>
        <ChevronDown size={15} className="ws-summary-chevron" />
      </button>
      {/* ponytail: visibility (not inert) hides the closed panel, so the
          narrow top-bar layout can force it visible with CSS alone. */}
      <div className="ws-panel" data-open={expanded || undefined}>
        <div className="ws-panel-clip">
          <div className="ws-panel-body">
            <div className="ws-level">
              <span className="ws-level-label">
                <ShieldCheck size={12} />
                Connection
              </span>
              <div>
                <Select
                  searchable
                  label="Connection"
                  value={context.connection}
                  placeholder="Choose connection"
                  options={profiles.map((profile) => ({
                    value: profile.id,
                    label: `${profile.name} · ${profile.config.address}`,
                  }))}
                  onChange={(id) => {
                    const profile = profiles.find(
                      (profile) => profile.id === id,
                    );
                    if (profile) selectConnection(profile);
                    setExpanded(false);
                  }}
                  disabled={locked}
                />
                <button
                  type="button"
                  className="icon"
                  aria-label="Manage connections"
                  title="Manage connections"
                  disabled={locked}
                  onClick={openConnections}
                >
                  <Settings2 size={15} />
                </button>
              </div>
            </div>
            <div className="ws-level ws-level--nested">
              <span className="ws-level-label">
                <Database size={12} />
                Database
              </span>
              <div>
                <Select
                  searchable
                  label="Database"
                  value={context.database}
                  placeholder={context.database || "Choose database"}
                  options={databases.map((database) => ({
                    value: database.name,
                    label: `${database.name}${database.name === "unified" ? " (system · read-only)" : database.is_default ? " (default)" : ""}`,
                  }))}
                  onChange={(database) => {
                    onSelect({ ...context, database, namespace: "public" });
                    setExpanded(false);
                  }}
                  disabled={locked}
                />
                {admin && (
                  <>
                    {manageHierarchy && (
                      <button
                        type="button"
                        className="icon"
                        aria-label="Manage database"
                        title="Manage database"
                        disabled={
                          locked ||
                          !context.database ||
                          context.database === "unified"
                        }
                        onClick={() => manageHierarchy("database")}
                      >
                        <Settings2 size={14} />
                      </button>
                    )}
                    <button
                      type="button"
                      className="icon"
                      aria-label="Create database"
                      title="Create database"
                      disabled={locked || context.database === "unified"}
                      onClick={() => openCreate("database")}
                    >
                      <Plus size={14} />
                    </button>
                  </>
                )}
              </div>
            </div>
            <div className="ws-level ws-level--nested">
              <span className="ws-level-label">
                <Folder size={12} />
                Namespace
              </span>
              <div>
                <Select
                  searchable
                  label="Namespace"
                  value={context.namespace || "public"}
                  placeholder={context.namespace || "public"}
                  options={[...new Set(namespaces)].map((namespace) => ({
                    value: namespace,
                    label: namespace,
                  }))}
                  onChange={(namespace) => {
                    onSelect({ ...context, namespace });
                    setExpanded(false);
                  }}
                  disabled={locked}
                />
                {admin && (
                  <>
                    {manageHierarchy && (
                      <button
                        type="button"
                        className="icon"
                        aria-label="Manage namespace"
                        title="Manage namespace"
                        disabled={
                          locked ||
                          !context.namespace ||
                          context.database === "unified"
                        }
                        onClick={() => manageHierarchy("namespace")}
                      >
                        <Settings2 size={14} />
                      </button>
                    )}
                    <button
                      type="button"
                      className="icon"
                      aria-label="Create namespace"
                      title="Create namespace"
                      disabled={
                        locked ||
                        !context.database ||
                        context.database === "unified"
                      }
                      onClick={() => openCreate("namespace")}
                    >
                      <Plus size={14} />
                    </button>
                  </>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
      {dialog === "connections" && (
        <Dialog
          title="Connection profiles"
          busy={locked}
          onClose={() => setDialog(undefined)}
        >
          <div className="ws-manager">
            <aside>
              <div className="ws-manager-actions">
                <button
                  type="button"
                  className="button compact"
                  disabled={locked}
                  onClick={newProfile}
                >
                  <Plus size={13} />
                  New
                </button>
                <button
                  type="button"
                  className="icon"
                  aria-label="Refresh connection profiles"
                  disabled={locked}
                  onClick={() => void refresh()}
                >
                  <RefreshCw size={14} />
                </button>
              </div>
              <div className="ws-profile-list">
                {profiles.map((profile) => (
                  <button
                    type="button"
                    key={profile.id}
                    data-active={editing?.id === profile.id}
                    disabled={locked}
                    onClick={() => choose(profile)}
                  >
                    <strong>{profile.name}</strong>
                    <span>{profile.config.address}</span>
                    {profile.id === "default" && (
                      <small>Host default · protected</small>
                    )}
                  </button>
                ))}
              </div>
            </aside>
            <div className="ws-editor">
              {editing ? (
                <form
                  onSubmit={(event) => {
                    event.preventDefault();
                    void perform("save");
                  }}
                >
                  <TextField
                    label="Connection name"
                    value={editing.name}
                    onChange={(name) => update({ name })}
                    disabled={locked}
                  />
                  <div className="ws-field-grid">
                    <TextField
                      label="Server address"
                      value={editing.config.address}
                      onChange={(value) => updateConfig("address", value)}
                      disabled={locked}
                      hint="Host and port, for example db.example:7443"
                    />
                    <TextField
                      label="TLS server name"
                      value={editing.config.server_name}
                      onChange={(value) => updateConfig("server_name", value)}
                      disabled={locked}
                    />
                  </div>
                  {isHosted ? (
                    <div key={`${editing.id}:${uploadVersion}`}>
                      <p>
                        Upload all three PEM files to add or replace
                        credentials. Existing uploads stay private to your
                        account.
                      </p>
                      {(
                        [
                          ["ca_cert", "CA certificate"],
                          ["client_cert", "Client certificate"],
                          ["client_key", "Client private key"],
                        ] as const
                      ).map(([field, label]) => (
                        <label className="ws-field" key={field}>
                          <span>{label}</span>
                          <input
                            type="file"
                            accept=".pem,.crt,.key"
                            disabled={locked}
                            onChange={(event) => {
                              const file = event.target.files?.[0];
                              const id = editing.id;
                              clearDiscovery();
                              if (!file) {
                                setCredentials((old) => {
                                  const next = { ...old };
                                  delete next[field];
                                  return next;
                                });
                                return;
                              }
                              if (file.size > 65536) {
                                setCredentials((old) => ({
                                  ...old,
                                  [field]: "",
                                }));
                                setError(
                                  "Each PEM file must be at most 64 KiB.",
                                );
                                event.target.value = "";
                                return;
                              }
                              void file
                                .text()
                                .then((text) => {
                                  if (editor.current?.id === id)
                                    setCredentials((old) => ({
                                      ...old,
                                      [field]: text,
                                    }));
                                })
                                .catch(() =>
                                  setError("Unable to read credential file."),
                                );
                            }}
                          />
                        </label>
                      ))}
                    </div>
                  ) : (
                    <>
                      <TextField
                        label="CA certificate path"
                        value={editing.config.ca_cert}
                        onChange={(value) => updateConfig("ca_cert", value)}
                        disabled={locked}
                      />
                      <TextField
                        label="Client certificate path"
                        value={editing.config.client_cert}
                        onChange={(value) => updateConfig("client_cert", value)}
                        disabled={locked}
                      />
                      <TextField
                        label="Client private-key path"
                        value={editing.config.client_key}
                        onChange={(value) => updateConfig("client_key", value)}
                        disabled={locked}
                        hint="Paths on the Studio host. PEM contents are never entered or stored here."
                      />
                    </>
                  )}
                  <div className="ws-field-grid">
                    <div className="ws-field">
                      <span>Default database</span>
                      <Select
                        searchable
                        label="Default database"
                        value={editing.default_database}
                        options={defaultDatabases}
                        placeholder="Test connection to discover databases"
                        disabled={locked}
                        onChange={selectDefaultDatabase}
                      />
                    </div>
                    <div className="ws-field">
                      <span>Default namespace</span>
                      <Select
                        searchable
                        label="Default namespace"
                        value={editing.default_namespace}
                        options={defaultNamespaces}
                        placeholder={
                          discovered
                            ? "Choose a discovered namespace"
                            : "Test connection to discover namespaces"
                        }
                        disabled={locked}
                        onChange={(value) =>
                          update({ default_namespace: value })
                        }
                      />
                    </div>
                  </div>
                  <p className="ws-note">
                    Test connection to read available databases and namespaces.
                    Typing filters the discovered lists.
                  </p>
                  <TextField
                    label="Connection timeout (milliseconds)"
                    value={timeout}
                    onChange={(value) => {
                      replaceTimeout(value);
                      clearDiscovery();
                      setMessage("");
                      setError("");
                    }}
                    disabled={locked}
                  />
                  <div className="ws-save-actions">
                    <button
                      type="submit"
                      className="button primary compact"
                      disabled={locked}
                    >
                      Save profile
                    </button>
                    <button
                      type="button"
                      className="button compact"
                      disabled={locked}
                      onClick={() => void perform("test")}
                    >
                      Test connection
                    </button>
                  </div>
                  {editing.id !== "default" &&
                    profiles.some((profile) => profile.id === editing.id) && (
                      <div className="ws-remove">
                        <label>
                          <input
                            type="checkbox"
                            checked={removeConfirmed}
                            disabled={locked}
                            onChange={(event) =>
                              setRemoveConfirmed(event.target.checked)
                            }
                          />
                          Confirm removing {editing.name}
                        </label>
                        <button
                          type="button"
                          className="button compact"
                          disabled={locked || !removeConfirmed}
                          onClick={() => void perform("remove")}
                        >
                          <Trash2 size={13} />
                          Remove profile
                        </button>
                      </div>
                    )}
                </form>
              ) : (
                <p className="ws-note">
                  Select a profile or add a new connection.
                </p>
              )}
            </div>
          </div>
          <div className="ws-feedback" aria-live="polite">
            {working && <p className="ws-note">Working…</p>}
            {error && (
              <p className="ws-error" role="alert">
                <AlertCircle size={15} />
                {error}
              </p>
            )}
            {message && (
              <p className="ws-success">
                <CheckCircle2 size={15} />
                {message}
              </p>
            )}
            {testResult !== undefined && (
              <details>
                <summary>Test capabilities and status</summary>
                <pre tabIndex={0}>{stringify(testResult, undefined, 2)}</pre>
              </details>
            )}
          </div>
        </Dialog>
      )}
      {(dialog === "database" || dialog === "namespace") && (
        <Dialog
          title={dialog === "database" ? "Create database" : "Create namespace"}
          busy={locked}
          onClose={() => setDialog(undefined)}
        >
          <form className="ws-create" onSubmit={(event) => void create(event)}>
            <p className="ws-note">
              {dialog === "database"
                ? "Creates a database on the selected connection."
                : `Creates a namespace in ${context.database} on the selected connection.`}
            </p>
            <TextField
              label={dialog === "database" ? "Database name" : "Namespace name"}
              value={name}
              onChange={setName}
              disabled={locked}
            />
            {error && (
              <p className="ws-error" role="alert">
                <AlertCircle size={15} />
                {error}
              </p>
            )}
            <div className="ws-save-actions">
              <button
                type="button"
                className="button compact"
                disabled={locked}
                onClick={() => setDialog(undefined)}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="button primary compact"
                disabled={locked || !name || !admin}
              >
                Create {dialog}
              </button>
            </div>
          </form>
        </Dialog>
      )}
    </section>
  );
}
