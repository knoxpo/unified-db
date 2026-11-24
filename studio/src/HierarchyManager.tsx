import { useState, type FormEvent } from "react";
import { stringify } from "lossless-json";
import { AlertCircle, Check, X } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import {
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  DialogTitle,
} from "@ui-sdk/react/dialog";
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { Radio, RadioGroup, RadioIndicator } from "@ui-sdk/react/radio";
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
  const locked = busy || working;
  const protectedName =
    kind === "database" ? name === "default" : name === "public";
  const action: HierarchyAction =
    mode === "rename"
      ? { Rename: { new_name: newName } }
      : { Delete: { cascade } };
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
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      dismissible={!locked}
      closeOnOutsidePress={false}
    >
      <DialogBackdrop className="ui-backdrop" />
      <DialogContent className="ui-dialog hm-dialog">
        <header>
          <DialogTitle>
            Manage {kind}: {name}
          </DialogTitle>
          <DialogClose
            className="icon"
            aria-label="Close database or namespace manager"
            disabled={locked}
          >
            <X size={17} />
          </DialogClose>
        </header>
        <form onSubmit={inspect}>
          <fieldset disabled={locked || protectedName}>
            <legend>Operation</legend>
            <RadioGroup
              className="hm-modes"
              name="hierarchy-mode"
              aria-label="Operation"
              value={mode}
              onValueChange={(next) => {
                if (next !== "rename" && next !== "delete") return;
                setMode(next);
                invalidate();
              }}
            >
              <label>
                <Radio className="hm-radio" value="rename">
                  <RadioIndicator />
                </Radio>
                Rename
              </label>
              <label>
                <Radio className="hm-radio" value="delete">
                  <RadioIndicator />
                </Radio>
                Delete
              </label>
            </RadioGroup>
            {mode === "rename" ? (
              <Field className="hm-field">
                <FieldLabel>New {kind} name</FieldLabel>
                <Input
                  value={newName}
                  onChange={(event) => {
                    setNewName(event.currentTarget.value);
                    invalidate();
                  }}
                />
              </Field>
            ) : (
              <label className="hm-cascade">
                <Checkbox
                  className="ui-checkbox"
                  checked={cascade}
                  onCheckedChange={(checked) => {
                    setCascade(checked === true);
                    invalidate();
                  }}
                >
                  <CheckboxIndicator>
                    <Check size={12} aria-hidden="true" />
                  </CheckboxIndicator>
                </Checkbox>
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
          <Button
            className="button"
            disabled={locked || protectedName}
            type="submit"
          >
            Preview changes
          </Button>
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
                <Input
                  aria-label="Confirm database or namespace name"
                  autoComplete="off"
                  value={confirmation}
                  onChange={(event) =>
                    setConfirmation(event.currentTarget.value)
                  }
                />
              </label>
            )}
          </section>
        )}
        <footer>
          <DialogClose className="button" disabled={locked}>
            Cancel
          </DialogClose>
          <Button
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
          </Button>
        </footer>
      </DialogContent>
    </Dialog>
  );
}
