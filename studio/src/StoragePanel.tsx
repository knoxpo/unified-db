import { useEffect, useState } from "react";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Cloud,
  Database,
  FolderOpen,
  LoaderCircle,
  Plus,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import { Field, FieldDescription, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { Tabs, TabsList, TabsPanel, TabsTab } from "@ui-sdk/react/tabs";
import type { NativeTable } from "./CollectionForm";
import { Select } from "./Select";
import "./storage-panel.css";

export const defaultStorageConnection = {
  name: "files",
  endpoint: "https://s3.amazonaws.com",
  bucket: "",
  region: "us-east-1",
  prefix: "unified",
  path_style: false,
  credential_alias: "FILES",
  enabled: true,
};
type Connection = typeof defaultStorageConnection;
type Tab = "connections" | "fields" | "cleanup";

export function StoragePanel({
  run,
  tables,
  busy,
}: {
  run: (operation: unknown) => Promise<any>;
  tables: NativeTable[];
  busy: boolean;
}) {
  const [tab, setTab] = useState<Tab>("connections");
  const [connections, setConnections] = useState<Connection[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [draft, setDraft] = useState({ ...defaultStorageConnection });
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [pending, setPending] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [cleanupName, setCleanupName] = useState("");
  const [preview, setPreview] = useState<any>(null);
  const [backupsReleased, setBackupsReleased] = useState(false);
  const locked = busy || pending;
  const fields = tables.flatMap((table) =>
    table.columns
      .filter(
        (column) =>
          typeof column.data_type === "object" &&
          column.data_type !== null &&
          "ObjectStorage" in column.data_type,
      )
      .map((column) => ({
        table,
        column,
        connection: (
          column.data_type as { ObjectStorage: { connection: string | null } }
        ).ObjectStorage.connection,
      })),
  );

  useEffect(() => {
    let mounted = true;
    setPending(true);
    void run("StorageConnections")
      .then((value: Connection[]) => {
        if (!mounted) return;
        setConnections(value);
        if (value[0]) {
          setSelected(value[0].name);
          setDraft({ ...value[0] });
          setCleanupName(value[0].name);
        }
      })
      .catch((error) => {
        if (mounted) setError(String(error));
      })
      .finally(() => {
        if (mounted) setPending(false);
      });
    return () => {
      mounted = false;
    };
  }, []);
  useEffect(() => {
    setPreview(null);
    setBackupsReleased(false);
  }, [cleanupName]);

  async function action(operation: unknown, message: string, reload = true) {
    setPending(true);
    setError("");
    setNotice("");
    try {
      const value = await run(operation);
      if (reload) {
        setConnections(await run("StorageConnections"));
        setPreview(null);
      }
      setNotice(message);
      return value;
    } catch (error) {
      setError(String(error));
      return undefined;
    } finally {
      setPending(false);
    }
  }
  function choose(connection: Connection) {
    setSelected(connection.name);
    setDraft({ ...connection });
    setConfirmRemove(false);
    setError("");
    setNotice("");
  }
  function create() {
    setSelected(null);
    setDraft({
      ...defaultStorageConnection,
      name: connections.some((c) => c.name === "files") ? "" : "files",
    });
    setConfirmRemove(false);
    setError("");
    setNotice("");
  }
  function edit<K extends keyof Connection>(key: K, value: Connection[K]) {
    setDraft((draft) => ({ ...draft, [key]: value }));
    setNotice("");
  }
  function field(
    key:
      | "name"
      | "endpoint"
      | "bucket"
      | "region"
      | "prefix"
      | "credential_alias",
    label: string,
    placeholder: string,
    hint?: string,
    wide = false,
  ) {
    const immutable = selected !== null && key !== "credential_alias";
    return (
      <Field className={`storage-field${wide ? " storage-field-wide" : ""}`}>
        <FieldLabel>{label}</FieldLabel>
        <div className="input-group">
          <Input
            value={draft[key]}
            required={key !== "prefix"}
            placeholder={placeholder}
            disabled={locked}
            readOnly={immutable}
            autoComplete="off"
            spellCheck={false}
            onChange={(event) => edit(key, event.currentTarget.value)}
          />
        </div>
        {hint && (
          <FieldDescription className="storage-hint">{hint}</FieldDescription>
        )}
      </Field>
    );
  }
  function tick(
    checked: boolean,
    onChange: (checked: boolean) => void,
    disabled?: boolean,
  ) {
    return (
      <Checkbox
        className="ui-checkbox"
        checked={checked}
        disabled={disabled}
        onCheckedChange={(next) => onChange(next === true)}
      >
        <CheckboxIndicator>
          <Check size={12} aria-hidden="true" />
        </CheckboxIndicator>
      </Checkbox>
    );
  }
  function changeTab(next: Tab) {
    setTab(next);
    setError("");
    setNotice("");
  }

  return (
    <Tabs
      render={
        <section
          className="storage-panel"
          aria-label="Object storage settings"
        />
      }
      value={tab}
      onValueChange={(next) => {
        if (next) changeTab(next as Tab);
      }}
    >
      <header className="storage-heading">
        <Cloud size={18} />
        <div>
          <h1>Object storage</h1>
          <p>Connect a bucket and choose where file uploads are stored.</p>
        </div>
        <span className="storage-limit">2 MiB per file</span>
      </header>
      <TabsList className="storage-tabs" aria-label="Storage settings">
        {(
          [
            { id: "connections", label: "Connections" },
            { id: "fields", label: "File fields" },
            { id: "cleanup", label: "Cleanup" },
          ] as const
        ).map((item) => (
          <TabsTab key={item.id} value={item.id}>
            {item.label}
            <span>
              {item.id === "connections"
                ? connections.length
                : item.id === "fields"
                  ? fields.length
                  : null}
            </span>
          </TabsTab>
        ))}
      </TabsList>
      {error && (
        <div className="storage-message storage-message-error" role="alert">
          <AlertTriangle size={16} />
          <span>{error}</span>
        </div>
      )}
      {notice && (
        <div className="storage-message storage-message-success" role="status">
          <CheckCircle2 size={16} />
          <span>{notice}</span>
        </div>
      )}
      <TabsPanel
        value="connections"
        className="storage-content storage-connections"
      >
        <>
          <aside className="storage-list" aria-label="Storage connections">
            <div className="storage-list-heading">
              <span>Connections</span>
              <Button
                className="icon bordered"
                aria-label="New connection"
                title="New connection"
                disabled={locked}
                onClick={create}
              >
                <Plus size={15} />
              </Button>
            </div>
            {connections.length ? (
              connections.map((connection) => (
                <Button
                  key={connection.name}
                  className={`storage-connection${selected === connection.name ? " active" : ""}`}
                  disabled={locked}
                  onClick={() => choose(connection)}
                >
                  <Cloud size={16} />
                  <span>
                    <strong>{connection.name}</strong>
                    <small>{connection.bucket}</small>
                  </span>
                  <i
                    className={connection.enabled ? "enabled" : ""}
                    title={connection.enabled ? "Enabled" : "Disabled"}
                  />
                </Button>
              ))
            ) : (
              <div className="storage-list-empty">
                <Cloud size={24} />
                <strong>No connections yet</strong>
                <p>Add your first S3-compatible bucket to get started.</p>
              </div>
            )}
          </aside>
          <div className="storage-editor">
            <form
              onSubmit={(event) => {
                event.preventDefault();
                if (
                  !selected &&
                  connections.some(
                    (connection) => connection.name === draft.name,
                  )
                ) {
                  setError(
                    "A connection with this name already exists. Choose another name.",
                  );
                  return;
                }
                void action(
                  { SaveStorageConnection: draft },
                  selected ? "Connection updated." : "Connection created.",
                ).then((value) => {
                  if (value !== undefined) {
                    setSelected(draft.name);
                    setCleanupName(draft.name);
                  }
                });
              }}
            >
              <div className="storage-editor-heading">
                <div>
                  <h2>{selected ?? "New connection"}</h2>
                  <p>
                    {selected
                      ? "Manage credentials and availability for this bucket."
                      : "Use AWS S3 or an S3-compatible storage service."}
                  </p>
                </div>
                <span className="storage-badge">S3 compatible</span>
              </div>
              <fieldset disabled={locked}>
                <legend>Connection details</legend>
                <div className="storage-form-grid">
                  {field(
                    "name",
                    "Connection name",
                    "e.g. product-images",
                    undefined,
                    true,
                  )}
                  {field("bucket", "Bucket name", "my-bucket")}
                  {field("region", "Region", "us-east-1")}
                  {field(
                    "endpoint",
                    "Endpoint URL",
                    "https://s3.amazonaws.com",
                    undefined,
                    true,
                  )}
                </div>
                {selected && (
                  <p className="storage-hint">
                    Bucket location is fixed. Create a new connection to use
                    another bucket.
                  </p>
                )}
              </fieldset>
              <fieldset disabled={locked}>
                <legend>Credentials & availability</legend>
                {field(
                  "credential_alias",
                  "Credential alias",
                  "FILES",
                  "Use an alias configured on the database server. Secret keys stay on the server.",
                )}
                <label className="storage-checkbox storage-enable">
                  {tick(draft.enabled, (checked) => edit("enabled", checked))}
                  <span>
                    <strong>Enable uploads</strong>
                    <small>
                      Allow file fields to upload through this connection.
                    </small>
                  </span>
                </label>
              </fieldset>
              <details className="storage-advanced">
                <summary>Advanced settings</summary>
                <div className="storage-advanced-body">
                  {field(
                    "prefix",
                    "Folder prefix",
                    "unified",
                    "Optional prefix for managed objects.",
                  )}
                  <label className="storage-checkbox">
                    {tick(
                      draft.path_style,
                      (checked) => edit("path_style", checked),
                      locked || selected !== null,
                    )}
                    <span>
                      <strong>Path-style addressing</strong>
                      <small>
                        Enable if your storage provider requires it.
                      </small>
                    </span>
                  </label>
                </div>
              </details>
              {confirmRemove && (
                <div className="storage-remove-confirm" role="alert">
                  <strong>Remove {selected}?</strong>
                  <p>
                    Connections used by file fields or existing files cannot be
                    removed.
                  </p>
                  <div>
                    <Button
                      type="button"
                      className="button compact"
                      disabled={locked}
                      onClick={() => setConfirmRemove(false)}
                    >
                      Cancel
                    </Button>
                    <Button
                      type="button"
                      className="button danger compact"
                      disabled={locked}
                      onClick={() =>
                        void action(
                          { RemoveStorageConnection: { name: selected } },
                          "Connection removed.",
                        ).then((value) => {
                          if (value !== undefined) {
                            create();
                            setNotice("Connection removed.");
                          }
                        })
                      }
                    >
                      Confirm removal
                    </Button>
                  </div>
                </div>
              )}
              <footer className="storage-form-actions">
                {selected && (
                  <Button
                    type="button"
                    className="storage-remove"
                    disabled={locked}
                    onClick={() => setConfirmRemove(true)}
                  >
                    <Trash2 size={14} />
                    Remove connection
                  </Button>
                )}
                <div>
                  <Button
                    type="button"
                    className="button"
                    disabled={
                      locked ||
                      !draft.bucket.trim() ||
                      !draft.credential_alias.trim()
                    }
                    onClick={() =>
                      void action(
                        { ValidateStorageConnection: draft },
                        "Connection is reachable.",
                        false,
                      )
                    }
                  >
                    {pending ? (
                      <LoaderCircle size={14} className="spin" />
                    ) : (
                      <ShieldCheck size={14} />
                    )}
                    Test connection
                  </Button>
                  <Button
                    className="button primary"
                    type="submit"
                    disabled={locked}
                  >
                    {selected ? "Save changes" : "Create connection"}
                  </Button>
                </div>
              </footer>
            </form>
          </div>
        </>
      </TabsPanel>
      <TabsPanel value="fields" className="storage-content">
        <div className="storage-section">
          <h2>File field connections</h2>
          <p className="storage-description">
            Choose a destination for new uploads. Existing files stay where they
            are.
          </p>
          {fields.length ? (
            <div className="storage-field-list">
              {fields.map(({ table, column, connection }) => (
                <div
                  className="storage-binding"
                  key={`${table.name}.${column.name}`}
                >
                  <Database size={17} />
                  <div>
                    <strong>{column.name}</strong>
                    <small>
                      {table.name}
                      {table.storage === "MemoryOnly" ? " · Memory only" : ""}
                    </small>
                  </div>
                  <Select
                    label={`Storage for ${table.name}.${column.name}`}
                    value={connection ?? ""}
                    disabled={locked || table.storage === "MemoryOnly"}
                    options={[
                      { value: "", label: "Inline storage" },
                      ...connections
                        .filter((c) => c.enabled || c.name === connection)
                        .map((c) => ({
                          value: c.name,
                          label: `${c.name}${c.enabled ? "" : " (disabled)"}`,
                        })),
                      ...(connection &&
                      !connections.some((c) => c.name === connection)
                        ? [
                            {
                              value: connection,
                              label: `${connection} (unavailable)`,
                            },
                          ]
                        : []),
                    ]}
                    onChange={(value) =>
                      void action(
                        {
                          BindStorageConnection: {
                            table: table.name,
                            field: column.name,
                            connection: value || null,
                          },
                        },
                        "File field connection updated.",
                      )
                    }
                  />
                </div>
              ))}
            </div>
          ) : (
            <div className="storage-empty">
              <FolderOpen size={28} />
              <h3>No file fields yet</h3>
              <p>
                Add an ObjectStorage field to a collection to choose its upload
                destination here.
              </p>
            </div>
          )}
        </div>
      </TabsPanel>
      <TabsPanel value="cleanup" className="storage-content">
        <div className="storage-section">
          <h2>Clean up unused files</h2>
          <p className="storage-description">
            Files are retained when records change or are deleted. Preview
            unused files before removing them permanently.
          </p>
          {connections.length ? (
            <>
              <div className="storage-cleanup-picker">
                <label>Connection</label>
                <Select
                  label="Cleanup connection"
                  value={cleanupName}
                  options={connections.map((c) => ({
                    value: c.name,
                    label: c.name,
                  }))}
                  disabled={locked}
                  onChange={setCleanupName}
                />
                <Button
                  className="button"
                  disabled={
                    locked ||
                    !connections.some(
                      (c) => c.name === cleanupName && c.enabled,
                    )
                  }
                  onClick={() => {
                    setPreview(null);
                    setBackupsReleased(false);
                    void action(
                      { PreviewStorageCleanup: { connection: cleanupName } },
                      "",
                      false,
                    ).then((value) => {
                      if (value) setPreview(value);
                    });
                  }}
                >
                  Preview cleanup
                </Button>
              </div>
              {preview && (
                <div className="storage-cleanup-preview">
                  <h3>
                    {preview.objects.length} unused{" "}
                    {preview.objects.length === 1 ? "file" : "files"}
                  </h3>
                  {preview.objects.length ? (
                    <>
                      <ul>
                        {preview.objects.map((key: string) => (
                          <li key={key}>{key}</li>
                        ))}
                      </ul>
                      <div className="storage-cleanup-warning">
                        <AlertTriangle size={17} />
                        <p>
                          Deletion is permanent. Only continue if retained
                          backups and restored databases no longer need these
                          files.
                        </p>
                      </div>
                      <label className="storage-checkbox">
                        {tick(backupsReleased, setBackupsReleased, locked)}
                        <span>
                          I confirm retained backups no longer need these files.
                        </span>
                      </label>
                      <Button
                        className="button danger"
                        disabled={locked || !backupsReleased}
                        onClick={() =>
                          void action(
                            {
                              ApplyStorageCleanup: {
                                preview,
                                backups_released: backupsReleased,
                              },
                            },
                            "Unused files deleted.",
                            false,
                          ).then((value) => {
                            if (value !== undefined) setPreview(null);
                          })
                        }
                      >
                        <Trash2 size={14} />
                        Permanently delete listed files
                      </Button>
                    </>
                  ) : (
                    <p className="storage-description">
                      Everything is in use. No files will be deleted.
                    </p>
                  )}
                </div>
              )}
            </>
          ) : (
            <div className="storage-empty">
              <Cloud size={28} />
              <h3>No storage connection</h3>
              <p>Add a connection before previewing unused files.</p>
              <Button className="button" onClick={() => setTab("connections")}>
                Add a connection
              </Button>
            </div>
          )}
        </div>
      </TabsPanel>
    </Tabs>
  );
}
