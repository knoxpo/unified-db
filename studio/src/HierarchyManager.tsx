import { useEffect, useRef, useState, type FormEvent } from "react";
import { createPortal } from "react-dom";
import { stringify } from "lossless-json";
import { AlertCircle, X } from "lucide-react";
import { validDatabaseName, validNamespaceName } from "./WorkspaceSwitcher";
import "./hierarchy-manager.css";
export type HierarchyAction =
  | { Rename: { new_name: string } }
  | { Delete: { cascade: boolean } };
export function hierarchyOperation(
  kind: "database" | "namespace",
  name: string,
  action: HierarchyAction,
  token?: string,
) {
  const suffix = kind === "database" ? "DatabaseChange" : "NamespaceChange";
  return {
    [`${token ? "Apply" : "Preview"}${suffix}`]: {
      name,
      action,
      ...(token ? { expected_token: token } : {}),
    },
  };
}
export function HierarchyManager({
  kind,
  name,
  run,
  onClose,
  onApplied,
  busy,
}: {
  kind: "database" | "namespace";
  name: string;
  run: (operation: unknown) => Promise<any>;
  onClose: () => void;
  onApplied: (newName?: string) => Promise<void>;
  busy: boolean;
}) {
  const [mode, setMode] = useState<"rename" | "delete">("rename"),
    [newName, setNewName] = useState(name),
    [cascade, setCascade] = useState(false),
    [confirmation, setConfirmation] = useState(""),
    [preview, setPreview] = useState<any>(),
    [error, setError] = useState(""),
    [working, setWorking] = useState(false);
  const host = useRef<HTMLDivElement>(null);
  const locked = busy || working;
  const protectedName =
    kind === "database" ? name === "default" : name === "public";
  const action: HierarchyAction =
    mode === "rename"
      ? { Rename: { new_name: newName } }
      : { Delete: { cascade } };
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    host.current?.querySelector<HTMLElement>("input,button")?.focus();
    return () => previous?.focus();
  }, []);
  function invalidate() {
    setPreview(undefined);
    setConfirmation("");
    setError("");
  }
  async function inspect(event: FormEvent) {
    event.preventDefault();
    setError("");
    setPreview(undefined);
    if (
      mode === "rename" &&
      (!(kind === "database"
        ? validDatabaseName(newName)
        : validNamespaceName(newName)) ||
        newName === name)
    ) {
      setError("Enter a different valid name.");
      return;
    }
    setWorking(true);
    try {
      const value = await run(hierarchyOperation(kind, name, action));
      setPreview(value.HierarchyPreview ?? value);
    } catch (failure) {
      setError(String(failure));
    } finally {
      setWorking(false);
    }
  }
  async function apply() {
    if (
      !preview?.token ||
      preview.blocked?.length ||
      (mode === "delete" && confirmation !== name)
    )
      return;
    setWorking(true);
    setError("");
    try {
      await run(hierarchyOperation(kind, name, action, preview.token));
      await onApplied(mode === "rename" ? newName : undefined);
      onClose();
    } catch (failure) {
      setError(String(failure));
      setPreview(undefined);
    } finally {
      setWorking(false);
    }
  }
  return createPortal(
    <div className="hm-overlay">
      <div
        className="hm-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="hierarchy-title"
        ref={host}
        onKeyDown={(event) => {
          if (event.key === "Escape" && !locked) onClose();
          if (event.key === "Tab") {
            const all = [
              ...(host.current?.querySelectorAll<HTMLElement>(
                "button:not([disabled]),input:not([disabled])",
              ) ?? []),
            ];
            const first = all[0],
              last = all.at(-1);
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
          <h2 id="hierarchy-title">
            Manage {kind}: {name}
          </h2>
          <button
            className="icon"
            aria-label="Close database or namespace manager"
            disabled={locked}
            onClick={onClose}
          >
            <X size={17} />
          </button>
        </header>
        <form onSubmit={inspect}>
          <fieldset disabled={locked || protectedName}>
            <legend>Operation</legend>
            <label>
              <input
                type="radio"
                name="hierarchy-mode"
                checked={mode === "rename"}
                onChange={() => {
                  setMode("rename");
                  invalidate();
                }}
              />
              Rename
            </label>
            <label>
              <input
                type="radio"
                name="hierarchy-mode"
                checked={mode === "delete"}
                onChange={() => {
                  setMode("delete");
                  invalidate();
                }}
              />
              Delete
            </label>
            {mode === "rename" ? (
              <label className="hm-field">
                New {kind} name
                <input
                  value={newName}
                  onChange={(event) => {
                    setNewName(event.target.value);
                    invalidate();
                  }}
                />
              </label>
            ) : (
              <label className="hm-cascade">
                <input
                  type="checkbox"
                  checked={cascade}
                  onChange={(event) => {
                    setCascade(event.target.checked);
                    invalidate();
                  }}
                />
                CASCADE: delete contained collections and affected dependencies
              </label>
            )}
          </fieldset>
          {protectedName && (
            <p role="status">
              The built-in {name} {kind} is protected. Manage a named {kind}{" "}
              instead.
            </p>
          )}
          <p>
            Preview lists the affected objects. Changes after preview require a
            new review. RESTRICT is the default.
          </p>
          {kind === "database" && mode === "delete" && (
            <p>
              Deletion removes the database from the server and blocks its
              sessions. Encrypted files and keys are retained for offline
              recovery; this action does not reclaim disk space.
            </p>
          )}
          <button
            className="button"
            disabled={locked || protectedName}
            type="submit"
          >
            Preview changes
          </button>
        </form>
        {error && (
          <div className="error" role="alert">
            <AlertCircle size={15} />
            {error}
          </div>
        )}
        {preview && (
          <section className="hm-preview">
            <h3>Dependency preview</h3>
            <p>
              {String(preview.records ?? 0)} records in scope · catalog revision{" "}
              {String(preview.sequence)}
            </p>
            {preview.blocked?.map((message: string) => (
              <p className="error" role="alert" key={message}>
                {message}
              </p>
            ))}
            <ul>
              {preview.affected?.map((object: string) => (
                <li key={object}>
                  <code>{object}</code>
                </li>
              ))}
            </ul>
            {preview.warnings?.map((message: string) => (
              <p key={message}>{message}</p>
            ))}
            <details>
              <summary>Inspect exact preview</summary>
              <pre>{stringify(preview, undefined, 2)}</pre>
            </details>
            {mode === "delete" && (
              <label className="hm-field">
                Type {name} to confirm deletion
                <input
                  aria-label="Confirm database or namespace name"
                  autoComplete="off"
                  value={confirmation}
                  onChange={(event) => setConfirmation(event.target.value)}
                />
              </label>
            )}
          </section>
        )}
        <footer>
          <button className="button" disabled={locked} onClick={onClose}>
            Cancel
          </button>
          <button
            className={`button ${mode === "delete" ? "danger" : "primary"}`}
            disabled={
              locked ||
              !preview?.token ||
              !!preview?.blocked?.length ||
              (mode === "delete" && confirmation !== name)
            }
            onClick={() => void apply()}
          >
            {working
              ? "Working…"
              : mode === "rename"
                ? "Apply reviewed rename"
                : "Delete reviewed " + kind}
          </button>
        </footer>
      </div>
    </div>,
    document.body,
  );
}
