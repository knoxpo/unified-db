import { useEffect, useState } from "react";
import { stringify } from "lossless-json";
import type { NativeTable } from "./CollectionForm";
import { Select } from "./Select";
import {
  Plus,
  Trash2,
  RefreshCw,
  ArrowUp,
  ArrowDown,
  Pencil,
  Check,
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
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { DataTable, type DataColumn } from "./DataTable";
import "./index-manager.css";
export function indexOperation(
  table: NativeTable,
  kind: string,
  name: string,
  fields: string[],
  unique: boolean,
  path: string,
  type: string,
): unknown {
  if (!/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(name))
    throw Error(
      "Use an index name of 1–128 letters, digits or underscores, beginning with a letter or underscore.",
    );
  if (
    !fields.length ||
    new Set(fields).size !== fields.length ||
    fields.some(
      (field) => !table.columns.some((column) => column.name === field),
    )
  )
    throw Error("Choose existing columns in index key order.");
  if (kind === "ordered")
    return {
      CreateIndex: {
        table: table.name,
        index: { name, columns: fields, unique, state: "Ready" },
      },
    };
  if (
    kind !== "json" ||
    fields.length !== 1 ||
    !table.columns.some(
      (column) =>
        column.name === fields[0] &&
        (column.data_type === "Json" ||
          (typeof column.data_type === "object" &&
            column.data_type !== null &&
            "Json" in column.data_type)),
    )
  )
    throw Error("Choose one JSON column.");
  if (!path.trim() || !["Text", "Int", "Float", "Bool"].includes(type))
    throw Error("Choose a JSON path and supported scalar type.");
  return {
    CreateJsonIndex: {
      table: table.name,
      index: { name, field: fields[0], path, data_type: type, state: "Ready" },
    },
  };
}
type Definition = { kind: string; value: any };
/** The core cannot alter an index, so an edit drops it and creates the new definition.
 * If that fails the original is created again; the two steps are not atomic. */
export async function replaceIndex(
  run: (op: unknown) => Promise<unknown>,
  table: string,
  original: Definition,
  next: unknown,
) {
  await run({ DropIndex: { table, name: original.value.name } });
  try {
    await run(next);
  } catch (failure) {
    let restored = true;
    try {
      await run({
        [original.kind === "Ordered" ? "CreateIndex" : "CreateJsonIndex"]: {
          table,
          index: original.value,
        },
      });
    } catch {
      restored = false;
    }
    throw Error(
      `${failure} ${
        restored
          ? "The original index was restored."
          : `Index ${original.value.name} was removed and could not be restored; create it again.`
      }`,
    );
  }
}
export function IndexManager({
  table,
  run,
  onRefresh,
  busy,
}: {
  table: NativeTable;
  run: (op: unknown | string) => Promise<any>;
  onRefresh: () => void;
  busy: boolean;
}) {
  const [kind, setKind] = useState("ordered"),
    [name, setName] = useState(""),
    [fields, setFields] = useState<string[]>([]),
    [unique, setUnique] = useState(false),
    [path, setPath] = useState("$.name"),
    [type, setType] = useState("Text"),
    [error, setError] = useState(""),
    [pending, setPending] = useState(""),
    [working, setWorking] = useState(false),
    // false = closed, true = create, a definition = edit that index
    [form, setForm] = useState<boolean | Definition>(false);
  useEffect(() => {
    setForm(false);
    setPending("");
    setError("");
  }, [table.name]);
  const locked = busy || working;
  const editing = typeof form === "object";
  function open(definition?: Definition) {
    const value = definition?.value;
    setKind(definition?.kind === "JSON path" ? "json" : "ordered");
    setName(value?.name ?? "");
    setFields(value?.columns ?? (value?.field ? [value.field] : []));
    setUnique(value?.unique ?? false);
    setPath(value?.path ?? "$.name");
    setType(value?.data_type ?? "Text");
    setError("");
    setPending("");
    setForm(definition ?? true);
  }
  async function save(op: unknown) {
    setError("");
    setWorking(true);
    try {
      if (typeof form === "object")
        try {
          await replaceIndex(run, table.name, form, op);
        } finally {
          onRefresh();
        }
      else {
        await run(op);
        onRefresh();
      }
      setPending("");
      setForm(false);
    } catch (failure) {
      setError(String(failure));
    } finally {
      setWorking(false);
    }
  }
  const definitions = [
    ...(table.indexes ?? []).map((value) => ({ kind: "Ordered", value })),
    ...(table.json_indexes ?? []).map((value) => ({
      kind: "JSON path",
      value,
    })),
    ...(table.search ?? []).map((value) => ({ kind: "Full-text", value })),
  ] as Definition[];
  function move(position: number, direction: number) {
    setFields((old) => {
      const next = [...old];
      [next[position], next[position + direction]] = [
        next[position + direction],
        next[position],
      ];
      return next;
    });
  }
  const columns: DataColumn<Definition>[] = [
    {
      id: "name",
      label: "Name",
      hideable: false,
      cell: ({ value }) => (
        <details>
          <summary>{value.name}</summary>
          <pre>{stringify(value, undefined, 2)}</pre>
        </details>
      ),
    },
    { id: "kind", label: "Kind", cell: ({ kind }) => kind },
    {
      id: "fields",
      label: "Fields / path",
      cell: ({ value }) =>
        value.columns?.join(" → ") ??
        (value.field
          ? value.field + " · " + value.path
          : Object.keys(value.fields ?? {}).join(", ")),
    },
    {
      id: "unique",
      label: "Unique",
      cell: ({ value }) => (value.unique ? "Yes" : "—"),
    },
    {
      id: "status",
      label: "Status",
      cell: ({ value }) => value.state ?? "Ready",
    },
    {
      id: "actions",
      label: "Actions",
      hideable: false,
      cell: ({ kind, value }) =>
        pending === value.name ? (
          <span className="im-actions">
            <Button
              className="button danger compact"
              disabled={locked}
              onClick={() =>
                void save({
                  DropIndex: {
                    table: table.name,
                    name: value.name,
                  },
                })
              }
            >
              Confirm removal
            </Button>
            <Button
              className="button compact"
              disabled={locked}
              onClick={() => setPending("")}
            >
              Cancel
            </Button>
          </span>
        ) : (
          <span className="im-actions">
            {/* Full-text definitions are edited in the Search tab. */}
            {kind !== "Full-text" && (
              <Button
                className="icon"
                aria-label={`Edit index ${value.name}`}
                disabled={locked}
                onClick={() => open({ kind, value })}
              >
                <Pencil size={14} />
              </Button>
            )}
            <Button
              className="icon"
              aria-label={`Remove index ${value.name}`}
              disabled={locked}
              onClick={() => setPending(value.name)}
            >
              <Trash2 size={14} />
            </Button>
          </span>
        ),
    },
  ];
  return (
    <section className="index-manager im-workspace">
      <header className="im-toolbar">
        <div>
          <strong>Collection indexes</strong>
          <p>Inspect access paths and maintain explicit index definitions.</p>
        </div>
        <span className="im-actions">
          <Button
            className="button compact"
            disabled={locked}
            onClick={() => void save({ RebuildIndexes: { table: table.name } })}
          >
            <RefreshCw size={14} />
            Rebuild all indexes
          </Button>
          <Button
            className="button primary compact"
            disabled={locked}
            onClick={() => open()}
          >
            <Plus size={14} />
            Create index
          </Button>
        </span>
      </header>
      {error && !form && (
        <div className="error" role="alert">
          {error}
        </div>
      )}
      <DataTable
        label="Collection indexes"
        storageKey="indexes"
        className="im-table"
        columns={columns}
        rows={definitions}
        rowKey={({ kind, value }) => `${kind}:${value.name}`}
        empty={
          <p className="im-empty">
            No user-created indexes. Primary-key access and graph adjacency are
            maintained automatically.
          </p>
        }
      />
      <Dialog
        open={!!form}
        dismissible={!working}
        closeOnOutsidePress={false}
        onOpenChange={(next) => {
          if (!next) setForm(false);
        }}
      >
        <DialogBackdrop className="ui-backdrop" />
        <DialogContent className="ui-dialog im-index-dialog">
          <div className="im-dialog-frame">
            <header>
              <DialogTitle>
                {editing ? `Edit index ${form.value.name}` : "Create index"}
              </DialogTitle>
              <DialogClose
                className="icon"
                aria-label="Close index dialog"
                disabled={working}
              >
                <X size={17} aria-hidden="true" />
              </DialogClose>
            </header>
            <form
              className="im-create"
              onSubmit={(event) => {
                event.preventDefault();
                try {
                  void save(
                    indexOperation(
                      table,
                      kind,
                      name.trim(),
                      fields,
                      unique,
                      path,
                      type,
                    ),
                  );
                } catch (failure) {
                  setError(String(failure));
                }
              }}
            >
              <fieldset disabled={locked}>
                <p>
                  Choose its key order explicitly. Full-text ranking and field
                  weights are configured in the Search tab.
                  {editing &&
                    " Saving removes this index and builds the new definition; the two steps are not atomic."}
                </p>
                {error && (
                  <div className="error" role="alert">
                    {error}
                  </div>
                )}
                <div className="im-fields">
                  <label>
                    Kind
                    <Select
                      label="Index kind"
                      value={kind}
                      disabled={editing}
                      options={[
                        { value: "ordered", label: "Ordered / unique" },
                        { value: "json", label: "JSON path" },
                      ]}
                      onChange={(value) => {
                        setKind(value);
                        setFields([]);
                      }}
                    />
                  </label>
                  <Field className="im-field">
                    <FieldLabel>Index name</FieldLabel>
                    <Input
                      required
                      value={name}
                      onChange={(event) => setName(event.currentTarget.value)}
                    />
                  </Field>
                  {kind === "ordered" ? (
                    <label className="im-check">
                      <Checkbox
                        className="ui-checkbox"
                        checked={unique}
                        onCheckedChange={(checked) =>
                          setUnique(checked === true)
                        }
                      >
                        <CheckboxIndicator>
                          <Check size={12} aria-hidden="true" />
                        </CheckboxIndicator>
                      </Checkbox>
                      Unique index
                    </label>
                  ) : (
                    <>
                      <Field className="im-field">
                        <FieldLabel>JSON path</FieldLabel>
                        <Input
                          value={path}
                          onChange={(event) =>
                            setPath(event.currentTarget.value)
                          }
                        />
                      </Field>
                      <label>
                        Scalar type
                        <Select
                          label="JSON index scalar type"
                          value={type}
                          onChange={setType}
                          options={["Text", "Int", "Float", "Bool"].map(
                            (value) => ({
                              value,
                              label: value,
                            }),
                          )}
                        />
                      </label>
                    </>
                  )}
                </div>
                <div className="im-key-builder">
                  <label>
                    {kind === "json" ? "JSON column" : "Add key column"}
                    <Select
                      searchable
                      label="Index column"
                      value=""
                      placeholder="Select a column…"
                      options={table.columns
                        .filter(
                          (column) =>
                            !fields.includes(column.name) &&
                            (kind !== "json" ||
                              column.data_type === "Json" ||
                              (typeof column.data_type === "object" &&
                                column.data_type !== null &&
                                "Json" in column.data_type)),
                        )
                        .map((column) => ({
                          value: column.name,
                          label: column.name,
                        }))}
                      onChange={(field) =>
                        setFields((old) =>
                          kind === "json" ? [field] : [...old, field],
                        )
                      }
                    />
                  </label>
                  <ol aria-label="Index key order">
                    {fields.map((field, position) => (
                      <li key={field}>
                        <span>
                          {position + 1}. <code>{field}</code>
                        </span>
                        <Button
                          className="icon"
                          type="button"
                          aria-label={`Move ${field} up`}
                          disabled={position === 0}
                          onClick={() => move(position, -1)}
                        >
                          <ArrowUp size={13} />
                        </Button>
                        <Button
                          className="icon"
                          type="button"
                          aria-label={`Move ${field} down`}
                          disabled={position === fields.length - 1}
                          onClick={() => move(position, 1)}
                        >
                          <ArrowDown size={13} />
                        </Button>
                        <Button
                          type="button"
                          className="icon"
                          aria-label={`Remove key column ${field}`}
                          onClick={() =>
                            setFields((old) =>
                              old.filter((value) => value !== field),
                            )
                          }
                        >
                          <Trash2 size={13} />
                        </Button>
                      </li>
                    ))}
                  </ol>
                </div>
              </fieldset>
              <footer>
                <span>
                  {fields.length} key{" "}
                  {fields.length === 1 ? "column" : "columns"}
                </span>
                <span className="im-actions">
                  <Button
                    type="button"
                    className="button compact"
                    disabled={working}
                    onClick={() => setForm(false)}
                  >
                    Cancel
                  </Button>
                  <Button
                    type="submit"
                    className="button primary compact"
                    disabled={locked || !name.trim() || !fields.length}
                  >
                    {working
                      ? "Saving…"
                      : editing
                        ? "Save index"
                        : "Create index"}
                  </Button>
                </span>
              </footer>
            </form>
          </div>
        </DialogContent>
      </Dialog>
    </section>
  );
}
