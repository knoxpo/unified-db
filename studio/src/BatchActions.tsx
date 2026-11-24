import { useState } from "react";
import { Copy, CopyPlus, Download, PencilLine, Trash2, X } from "lucide-react";
import {
  AlertDialog,
  AlertDialogBackdrop,
  AlertDialogClose,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogTitle,
} from "@ui-sdk/react/alert-dialog";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import {
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from "@ui-sdk/react/dialog";
import { Field, FieldError, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import {
  Menu,
  MenuContent,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from "@ui-sdk/react/menu";
import { Switch, SwitchThumb } from "@ui-sdk/react/switch";
import {
  Toolbar,
  ToolbarButton,
  ToolbarSeparator,
} from "@ui-sdk/react/toolbar";
import { Check } from "lucide-react";
import {
  encodeRecordField,
  recordFieldKind,
  type RecordColumn,
} from "./RecordForm";
import { Select } from "./Select";

export type ExportKind = "copy-json" | "json" | "csv";

export function BatchActions({
  count,
  columns,
  busy,
  readOnly,
  onClear,
  onDelete,
  onPatch,
  onDuplicate,
  onExport,
}: {
  count: number;
  columns: RecordColumn[];
  busy: boolean;
  readOnly: boolean;
  onClear: () => void;
  onDelete: () => Promise<unknown>;
  onPatch: (column: string, value: unknown) => Promise<unknown>;
  onDuplicate: () => Promise<unknown>;
  onExport: (kind: ExportKind) => void;
}) {
  const [confirm, setConfirm] = useState(false);
  const [editing, setEditing] = useState(false);
  const records = `${count} ${count === 1 ? "record" : "records"}`;
  return (
    <>
      <Toolbar aria-label="Selected records" className="batch-bar">
        <span className="batch-count" aria-live="polite">
          {count} selected
        </span>
        <ToolbarButton
          className="button compact"
          disabled={busy || readOnly || !columns.length}
          onClick={() => setEditing(true)}
        >
          <PencilLine size={14} aria-hidden="true" />
          Set field
        </ToolbarButton>
        <ToolbarButton
          className="button compact"
          disabled={busy || readOnly}
          onClick={() => void onDuplicate().catch(() => {})}
        >
          <CopyPlus size={14} aria-hidden="true" />
          Duplicate
        </ToolbarButton>
        <Menu onAction={(value) => onExport(String(value) as ExportKind)}>
          <ToolbarButton render={<MenuTrigger />} className="button compact">
            <Download size={14} aria-hidden="true" />
            Export
          </ToolbarButton>
          <MenuContent className="select-menu menu-popup" sideOffset={4}>
            <MenuItem value="copy-json">
              <Copy size={14} aria-hidden="true" />
              Copy as JSON
            </MenuItem>
            <MenuSeparator />
            <MenuItem value="json">Download JSON</MenuItem>
            <MenuItem value="csv">Download CSV</MenuItem>
          </MenuContent>
        </Menu>
        <ToolbarButton
          className="button compact danger"
          disabled={busy || readOnly}
          onClick={() => setConfirm(true)}
        >
          <Trash2 size={14} aria-hidden="true" />
          Delete
        </ToolbarButton>
        <ToolbarSeparator className="batch-separator" />
        <ToolbarButton
          className="icon"
          aria-label="Clear selection"
          onClick={onClear}
        >
          <X size={14} aria-hidden="true" />
        </ToolbarButton>
      </Toolbar>
      <ConfirmDelete
        open={confirm}
        onOpenChange={setConfirm}
        title={`Delete ${records}?`}
        description={`All ${records} are deleted in one atomic batch, or none are. The core enforces constraints and triggers.`}
        busy={busy}
        onConfirm={onDelete}
      />
      <SetFieldDialog
        open={editing}
        onOpenChange={setEditing}
        records={records}
        columns={columns}
        busy={busy}
        onSave={onPatch}
      />
    </>
  );
}

export function ConfirmDelete({
  open,
  onOpenChange,
  title,
  description,
  detail,
  busy,
  onConfirm,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description: string;
  detail?: string;
  busy: boolean;
  onConfirm: () => Promise<unknown>;
}) {
  return (
    <AlertDialog
      open={open}
      onOpenChange={(next, details) => {
        if (!next && details.returnValue === "confirm") {
          details.cancel();
          void onConfirm().then(
            () => onOpenChange(false),
            () => {},
          );
          return;
        }
        onOpenChange(next);
      }}
    >
      <AlertDialogBackdrop className="ui-backdrop" />
      <AlertDialogContent className="ui-dialog">
        <AlertDialogTitle>{title}</AlertDialogTitle>
        <AlertDialogDescription>{description}</AlertDialogDescription>
        {detail && <pre>{detail}</pre>}
        <div className="ui-dialog-actions">
          <AlertDialogClose className="button">Cancel</AlertDialogClose>
          <AlertDialogClose
            className="button danger"
            value="confirm"
            disabled={busy}
            data-agent-confirm={description}
          >
            <Trash2 size={14} aria-hidden="true" />
            Delete
          </AlertDialogClose>
        </div>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function SetFieldDialog({
  open,
  onOpenChange,
  records,
  columns,
  busy,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  records: string;
  columns: RecordColumn[];
  busy: boolean;
  onSave: (column: string, value: unknown) => Promise<unknown>;
}) {
  const [name, setName] = useState(columns[0]?.name ?? "");
  const [text, setText] = useState("");
  const [boolean, setBoolean] = useState(false);
  const [sqlNull, setSqlNull] = useState(false);
  const [error, setError] = useState("");
  const column = columns.find((c) => c.name === name) ?? columns[0];
  const kind = column ? recordFieldKind(column) : "Text";
  async function save() {
    if (!column) return;
    let value: unknown;
    try {
      value = encodeRecordField(column, {
        present: true,
        sqlNull,
        text,
        boolean,
      });
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
      return;
    }
    setError("");
    try {
      await onSave(column.name, value);
      onOpenChange(false);
    } catch {}
  }
  return (
    <Dialog open={open} onOpenChange={(next) => onOpenChange(next)}>
      <DialogBackdrop className="ui-backdrop" />
      <DialogContent className="ui-dialog">
        <DialogTitle>Set a field on {records}</DialogTitle>
        <DialogDescription>
          Every selected record gets the same value, in one atomic batch.
        </DialogDescription>
        <form
          className="ui-dialog-form"
          onSubmit={(event) => {
            event.preventDefault();
            void save();
          }}
        >
          <div className="ui-field">
            <span className="ui-field-label">Column</span>
            <Select
              label="Column"
              value={column?.name ?? ""}
              options={columns.map((c) => ({ value: c.name, label: c.name }))}
              onChange={(value) => {
                setName(value);
                setError("");
              }}
            />
          </div>
          {kind === "Bool" ? (
            <label className="ui-field ui-field-row">
              <Switch
                className="ui-switch"
                checked={boolean}
                disabled={sqlNull}
                onCheckedChange={(checked) => setBoolean(checked === true)}
              >
                <SwitchThumb />
              </Switch>
              {boolean ? "true" : "false"}
            </label>
          ) : (
            <Field className="ui-field" invalid={!!error}>
              <FieldLabel className="ui-field-label">Value</FieldLabel>
              <Input
                className="ui-input"
                value={text}
                disabled={sqlNull}
                spellCheck={false}
                placeholder={kind}
                onChange={(event) => setText(event.currentTarget.value)}
              />
              <FieldError className="ui-field-error">{error}</FieldError>
            </Field>
          )}
          {kind === "Bool" && error && (
            <p className="ui-field-error" role="alert">
              {error}
            </p>
          )}
          {column?.nullable && (
            <label className="ui-field-row">
              <Checkbox
                className="ui-checkbox"
                checked={sqlNull}
                onCheckedChange={(checked) => setSqlNull(checked === true)}
              >
                <CheckboxIndicator>
                  <Check size={12} aria-hidden="true" />
                </CheckboxIndicator>
              </Checkbox>
              SQL NULL
            </label>
          )}
          <div className="ui-dialog-actions">
            <DialogClose className="button" type="button">
              Cancel
            </DialogClose>
            <Button className="button primary" type="submit" disabled={busy}>
              Set field
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
