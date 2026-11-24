import { Fragment, useLayoutEffect, useRef, useState } from "react";
import {
  Check,
  Copy,
  CopyPlus,
  Download,
  Ellipsis,
  PencilLine,
  Trash2,
  X,
} from "lucide-react";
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
import {
  encodeRecordField,
  recordFieldKind,
  type RecordColumn,
} from "./RecordForm";
import { Select } from "./Select";

export type ExportKind = "copy-json" | "json" | "csv";
type BatchAction = "set-field" | "duplicate" | "export" | "delete";
const ACTIONS: BatchAction[] = ["set-field", "duplicate", "export", "delete"];
const GAP = 6;
const exportKinds = new Set(["copy-json", "json", "csv"]);

// Actions keep their order; the More button only takes space when something overflows.
export function fittingActions(
  available: number,
  widths: number[],
  moreWidth: number,
): number {
  let used = 0;
  for (let index = 0; index < widths.length; index++) {
    used += widths[index] + GAP;
    const reserve = index === widths.length - 1 ? 0 : moreWidth + GAP;
    if (used + reserve > available) return index;
  }
  return widths.length;
}

const actionLabels: Record<BatchAction, [typeof Copy, string]> = {
  "set-field": [PencilLine, "Set field"],
  duplicate: [CopyPlus, "Duplicate"],
  export: [Download, "Export"],
  delete: [Trash2, "Delete"],
};

function ActionLabel({ action }: { action: BatchAction }) {
  const [Icon, text] = actionLabels[action];
  return (
    <>
      <Icon size={14} aria-hidden="true" />
      {text}
    </>
  );
}

function ExportItems() {
  return (
    <>
      <MenuItem value="copy-json">
        <Copy size={14} aria-hidden="true" />
        Copy as JSON
      </MenuItem>
      <MenuSeparator />
      <MenuItem value="json">Download JSON</MenuItem>
      <MenuItem value="csv">Download CSV</MenuItem>
    </>
  );
}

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
  const [shown, setShown] = useState(ACTIONS.length);
  const wrap = useRef<HTMLDivElement>(null);
  const sizes = useRef<HTMLDivElement>(null);
  const records = `${count} ${count === 1 ? "record" : "records"}`;
  useLayoutEffect(() => {
    const root = wrap.current;
    const probe = sizes.current;
    if (!root || !probe) return;
    const fit = () => {
      const [badge, more, clear, ...widths] = [...probe.children].map(
        (child) => child.getBoundingClientRect().width,
      );
      // badge margin, separator with its margins, and the gaps around it
      const fixed = badge + 4 + 5 + GAP * 2 + clear + 2;
      setShown(fittingActions(root.clientWidth - fixed, widths, more));
    };
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(root);
    return () => observer.disconnect();
  }, [count]);
  const disabled = (action: BatchAction) =>
    action === "export"
      ? false
      : busy || readOnly || (action === "set-field" && !columns.length);
  const run = (action: BatchAction) => {
    if (action === "set-field") setEditing(true);
    else if (action === "delete") setConfirm(true);
    else if (action === "duplicate") void onDuplicate().catch(() => {});
  };
  const overflow = ACTIONS.slice(shown);
  return (
    <div className="batch-wrap" ref={wrap}>
      <Toolbar aria-label="Selected records" className="batch-bar">
        <span className="batch-count" aria-live="polite">
          {count} selected
        </span>
        {ACTIONS.slice(0, shown).map((action) =>
          action === "export" ? (
            <Menu
              key={action}
              onAction={(value) => onExport(String(value) as ExportKind)}
            >
              <ToolbarButton
                render={<MenuTrigger />}
                className="button compact"
              >
                <ActionLabel action={action} />
              </ToolbarButton>
              <MenuContent className="select-menu menu-popup" sideOffset={4}>
                <ExportItems />
              </MenuContent>
            </Menu>
          ) : (
            <ToolbarButton
              key={action}
              className={`button compact${action === "delete" ? " danger" : ""}`}
              disabled={disabled(action)}
              onClick={() => run(action)}
            >
              <ActionLabel action={action} />
            </ToolbarButton>
          ),
        )}
        {overflow.length > 0 && (
          <Menu
            onAction={(value) => {
              const choice = String(value);
              if (exportKinds.has(choice)) onExport(choice as ExportKind);
              else run(choice as BatchAction);
            }}
          >
            <ToolbarButton
              render={<MenuTrigger />}
              className="icon bordered"
              aria-label="More actions"
            >
              <Ellipsis size={14} aria-hidden="true" />
            </ToolbarButton>
            <MenuContent
              className="select-menu menu-popup"
              sideOffset={4}
              align="end"
            >
              {overflow.map((action, index) =>
                action === "export" ? (
                  <Fragment key={action}>
                    {index > 0 && <MenuSeparator />}
                    <ExportItems />
                    {index < overflow.length - 1 && <MenuSeparator />}
                  </Fragment>
                ) : (
                  <MenuItem
                    key={action}
                    value={action}
                    disabled={disabled(action)}
                    className={action === "delete" ? "danger" : undefined}
                  >
                    <ActionLabel action={action} />
                  </MenuItem>
                ),
              )}
            </MenuContent>
          </Menu>
        )}
        <ToolbarSeparator className="batch-separator" />
        <ToolbarButton
          className="icon"
          aria-label="Clear selection"
          onClick={onClear}
        >
          <X size={14} aria-hidden="true" />
        </ToolbarButton>
      </Toolbar>
      <div className="batch-probe" ref={sizes} aria-hidden="true">
        <span className="batch-count">{count} selected</span>
        <span className="icon bordered" />
        <span className="icon" />
        {ACTIONS.map((action) => (
          <span key={action} className="button compact">
            <ActionLabel action={action} />
          </span>
        ))}
      </div>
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
    </div>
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
