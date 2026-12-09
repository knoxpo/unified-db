import { useId, useState } from "react";
import {
  AlertCircle,
  Check,
  Database,
  KeyRound,
  LoaderCircle,
  Save,
  X,
} from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import {
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  DialogTitle,
} from "@ui-sdk/react/dialog";
import { Input } from "@ui-sdk/react/input";
import { Textarea } from "@ui-sdk/react/textarea";
import { cut, type Cell, type Column, type Reply } from "./types";
import "./record-form.css";

export type RecordField = Column & { key: boolean; fixed?: boolean };
type Draft = { text: string; isNull: boolean; touched: boolean };

/** The values a save sends: what was touched on a new record, what differs on an edit. */
export function changedValues(
  fields: RecordField[],
  drafts: Record<string, Draft>,
  row?: Record<string, Cell>,
): Record<string, Cell> {
  const values: Record<string, Cell> = {};
  for (const field of fields) {
    const draft = drafts[field.name];
    if (!draft.touched || field.fixed || (row && field.key)) continue;
    const value = draft.isNull ? null : draft.text;
    if (!row || row[field.name] !== value) values[field.name] = value;
  }
  return values;
}

const wide = (type: string) =>
  /json|text\[\]|\[\]|xml|vector|bytea/i.test(type);

export function RecordForm({
  table,
  fields,
  row,
  onSave,
  onClose,
}: {
  table: string;
  fields: RecordField[];
  row?: Record<string, Cell>;
  onSave: (values: Record<string, Cell>) => Promise<Reply>;
  onClose: () => void;
}) {
  const [drafts, setDrafts] = useState<Record<string, Draft>>(() =>
    Object.fromEntries(
      fields.map((field) => {
        const value = row ? (row[field.name] ?? null) : null;
        return [
          field.name,
          {
            text: value ?? "",
            isNull: !!row && value === null,
            touched: false,
          },
        ];
      }),
    ),
  );
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const title = useId();
  const update = (name: string, change: Partial<Draft>) =>
    setDrafts((current) => ({
      ...current,
      [name]: { ...current[name], ...change, touched: true },
    }));
  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (saving) return;
    const values = changedValues(fields, drafts, row);
    if (row && !Object.keys(values).length) return onClose();
    setError("");
    setSaving(true);
    const reply = await onSave(values);
    setSaving(false);
    if (reply.ok) onClose();
    else setError(reply.error ?? "The record was not saved.");
  }
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      dismissible={!saving}
      closeOnOutsidePress={false}
    >
      <DialogBackdrop className="ui-backdrop" />
      <DialogContent className="ui-dialog record-form">
        <header className="rf-heading">
          <div>
            <Database size={18} />
            <DialogTitle>{row ? "Edit record" : "Create record"}</DialogTitle>
            <code title={table}>{table}</code>
          </div>
          <DialogClose
            className="icon"
            aria-label="Close record form"
            disabled={saving}
          >
            <X size={17} />
          </DialogClose>
        </header>
        <form onSubmit={(event) => void save(event)}>
          <div className="rf-body">
            {error && (
              <div className="rf-error" role="alert">
                <AlertCircle size={16} />
                <span>{error}</span>
              </div>
            )}
            <div className="rf-fields">
              {fields.map((field) => {
                const draft = drafts[field.name];
                const long = !!row && cut(row[field.name] ?? null);
                const readonly =
                  saving || field.fixed || long || (!!row && field.key);
                const boolean = field.data_type === "boolean";
                const big = wide(field.data_type);
                const id = `${title}-${field.name}`;
                return (
                  <div
                    className={`rf-field ${big ? "rf-field--wide" : ""}`}
                    key={field.name}
                  >
                    <div className="rf-field-heading">
                      <label htmlFor={id}>
                        {field.key && <KeyRound size={12} />} {field.name}
                        <span>{field.data_type}</span>
                      </label>
                      {field.nullable && !readonly && (
                        <label className="rf-null">
                          <Checkbox
                            className="ui-checkbox"
                            aria-label={`${field.name} NULL`}
                            checked={draft.isNull}
                            onCheckedChange={(checked) =>
                              update(field.name, { isNull: checked === true })
                            }
                          >
                            <CheckboxIndicator>
                              <Check size={10} aria-hidden="true" />
                            </CheckboxIndicator>
                          </Checkbox>
                          NULL
                        </label>
                      )}
                    </div>
                    {draft.isNull ? (
                      <Input id={id} value="NULL" disabled readOnly />
                    ) : boolean ? (
                      <label className="rf-boolean">
                        <Checkbox
                          id={id}
                          className="ui-checkbox"
                          checked={draft.text === "true" || draft.text === "t"}
                          onCheckedChange={(checked) =>
                            update(field.name, {
                              text: checked === true ? "true" : "false",
                            })
                          }
                          disabled={readonly}
                        >
                          <CheckboxIndicator>
                            <Check size={10} aria-hidden="true" />
                          </CheckboxIndicator>
                        </Checkbox>
                        {draft.text === "true" || draft.text === "t"
                          ? "true"
                          : "false"}
                      </label>
                    ) : big ? (
                      <Textarea
                        id={id}
                        value={draft.text}
                        onChange={(event) =>
                          update(field.name, { text: event.target.value })
                        }
                        disabled={readonly}
                        spellCheck={false}
                      />
                    ) : (
                      <Input
                        id={id}
                        className={
                          /int|numeric|real|double|serial/.test(field.data_type)
                            ? "rf-numeric"
                            : ""
                        }
                        type={field.data_type === "date" ? "date" : "text"}
                        value={draft.text}
                        onChange={(event) =>
                          update(field.name, { text: event.target.value })
                        }
                        disabled={readonly}
                        spellCheck={false}
                      />
                    )}
                    <p className="rf-help">
                      {row && field.key
                        ? "The key finds the record and is read-only."
                        : field.fixed
                          ? "Set by the server."
                          : long
                            ? "Too long to show whole; change it in the console."
                            : row
                              ? ""
                              : draft.touched
                                ? ""
                                : "Left untouched, the column takes its default."}
                    </p>
                  </div>
                );
              })}
            </div>
          </div>
          <footer className="rf-footer">
            <span>
              <Check size={14} />
              {row
                ? "Only changed fields are submitted."
                : "Only fields you set are submitted."}
            </span>
            <div>
              <DialogClose
                type="button"
                className="button compact"
                disabled={saving}
              >
                Cancel
              </DialogClose>
              <Button
                type="submit"
                className="button primary compact"
                disabled={saving}
              >
                {saving ? (
                  <LoaderCircle size={15} className="spin" />
                ) : (
                  <Save size={15} />
                )}
                Save record
              </Button>
            </div>
          </footer>
        </form>
      </DialogContent>
    </Dialog>
  );
}
