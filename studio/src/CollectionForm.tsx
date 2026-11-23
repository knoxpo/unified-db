import { Fragment, useEffect, useId, useRef, useState } from "react";
import { parse, stringify as losslessStringify } from "lossless-json";
import { ChevronDown, ChevronRight, Plus, Trash2, X } from "lucide-react";
import { Select } from "./Select";
import "./collection-form.css";
import { JsonSchemaEditor } from "./JsonSchemaEditor";

type ForeignKey = {
  columns: string[];
  parent_table: string;
  parent_columns: string[];
  on_delete?: "Restrict" | "Cascade" | "SetNull";
};
type Edge = {
  from_table: string;
  to_table: string;
  from_columns: string[];
  to_columns: string[];
  on_delete?: "Restrict" | "Cascade" | "SetNull";
};
export interface NativeTable {
  name: string;
  namespace?: string;
  storage: "Durable" | "MemoryOnly";
  columns: { name: string; data_type: unknown; nullable: boolean }[];
  primary_key: string[];
  id?: unknown;
  version?: unknown;
  unique?: string[][];
  foreign_keys?: ForeignKey[];
  checks?: unknown[];
  edge?: Edge | null;
  hidden_fields?: string[];
  indexes?: unknown[];
  json_indexes?: unknown[];
  search?: unknown[];
}
export type ColumnDraft = {
  key: string;
  original?: string;
  name: string;
  type: string;
  advanced: string;
  nullable: boolean;
  primary: boolean;
  removed: boolean;
  defaultValue: string;
  conversion: string;
};
export type CollectionDraft = {
  name: string;
  storage: "Durable" | "MemoryOnly";
  columns: ColumnDraft[];
  primaryOrder: string[];
  unique: string[][];
  foreignKeys: ForeignKey[];
  checks: string;
  edge: Edge | null;
  cascade: boolean;
  drop: boolean;
};
type Props = {
  table?: NativeTable;
  initialStorage?: "Durable" | "MemoryOnly";
  tables: NativeTable[];
  catalogEpoch: unknown;
  securityEpoch: unknown;
  busy: boolean;
  run: (op: unknown | string) => Promise<any>;
  onSaved: () => void;
  onClose: () => void;
};
const types = [
  "Bool",
  "Int",
  "Float",
  "Text",
  "Bytes",
  "Uuid",
  "Timestamp",
  "Date",
  "Time",
  "Interval",
  "ObjectStorage",
];
const text = (value: unknown, indent?: number) =>
  losslessStringify(value, undefined, indent) ?? "null";
function json(source: string, label: string): any {
  try {
    return parse(source);
  } catch {
    throw new Error(`${label} must be valid JSON.`);
  }
}
function columnDraft(column?: NativeTable["columns"][number]): ColumnDraft {
  const type = column?.data_type ?? "Text";
  return {
    key: crypto.randomUUID(),
    original: column?.name,
    name: column?.name ?? "",
    type:
      typeof type === "string" && types.includes(type)
        ? type
        : typeof type === "object" && type && "Json" in type
          ? "Json"
          : typeof type === "object" && type && "ObjectStorage" in type
            ? "ObjectStorage"
            : "Advanced",
    advanced: text(type, 2),
    nullable: column?.nullable ?? true,
    primary: false,
    removed: false,
    defaultValue: "",
    conversion: "",
  };
}
export function collectionDraft(table?: NativeTable): CollectionDraft {
  return {
    name: table?.name ?? "",
    storage: table?.storage ?? "Durable",
    columns: table
      ? table.columns.map((column) => ({
          ...columnDraft(column),
          primary: table.primary_key.includes(column.name),
        }))
      : [columnDraft()],
    primaryOrder: [...(table?.primary_key ?? [])],
    unique: table?.unique?.map((group) => [...group]) ?? [],
    foreignKeys:
      table?.foreign_keys?.map((key) => ({
        ...key,
        columns: [...key.columns],
        parent_columns: [...key.parent_columns],
      })) ?? [],
    checks: text(table?.checks ?? [], 2),
    edge: table?.edge
      ? {
          ...table.edge,
          from_columns: [...table.edge.from_columns],
          to_columns: [...table.edge.to_columns],
        }
      : null,
    cascade: false,
    drop: false,
  };
}
const dataType = (column: ColumnDraft) =>
  column.type === "ObjectStorage"
    ? column.original && column.advanced.includes('"ObjectStorage"')
      ? json(column.advanced, `Type for ${column.name}`)
      : { ObjectStorage: { connection: null } }
    : column.type === "Advanced" || column.type === "Json"
      ? json(column.advanced, `Type for ${column.name}`)
      : column.type;
function primaryKey(draft: CollectionDraft) {
  const selected = draft.columns
    .filter((column) => !column.removed && column.primary)
    .map((column) => column.name);
  return [
    ...draft.primaryOrder.filter((name) => selected.includes(name)),
    ...selected.filter((name) => !draft.primaryOrder.includes(name)),
  ];
}
function renameCheck(expression: any, renames: Map<string, string>): any {
  if (!expression || typeof expression !== "object") return expression;
  if ("Column" in expression)
    return { Column: renames.get(expression.Column) ?? expression.Column };
  if ("Binary" in expression)
    return {
      Binary: {
        ...expression.Binary,
        left: renameCheck(expression.Binary.left, renames),
        right: renameCheck(expression.Binary.right, renames),
      },
    };
  if ("Not" in expression) return { Not: renameCheck(expression.Not, renames) };
  if ("IsNull" in expression)
    return { IsNull: renameCheck(expression.IsNull, renames) };
  if ("Call" in expression)
    return {
      Call: {
        ...expression.Call,
        args: expression.Call.args.map((arg: unknown) =>
          renameCheck(arg, renames),
        ),
      },
    };
  return expression; // Literal values, including JSON objects, remain opaque.
}
/** Build native definitions without passing exact numbers through Number or JSON.stringify. */
export function buildCollectionDraft(
  draft: CollectionDraft,
  table?: NativeTable,
  conversions: Record<string, unknown> = {},
) {
  if (table && draft.drop) return [{ DropTable: { table: table.name } }];
  const columns = draft.columns.filter((column) => !column.removed);
  const names = new Set(columns.map((column) => column.name));
  if (
    !draft.name.trim() ||
    !columns.length ||
    columns.some((column) => !column.name.trim())
  )
    throw new Error("A collection and every column need a name.");
  if (names.size !== columns.length)
    throw new Error("Column names must be unique.");
  const primary_key = primaryKey(draft);
  if (!primary_key.length)
    throw new Error("Select at least one primary key column.");
  if (columns.some((column) => column.primary && column.nullable))
    throw new Error("Primary key columns cannot be nullable.");
  if (
    draft.unique.some(
      (group) => !group.length || group.some((name) => !names.has(name)),
    )
  )
    throw new Error("Unique constraints need existing columns.");
  if (
    draft.foreignKeys.some(
      (key) =>
        !key.parent_table ||
        !key.columns.length ||
        key.columns.length !== key.parent_columns.length ||
        key.columns.some((name) => !names.has(name)),
    )
  )
    throw new Error(
      "Foreign keys need a parent and matching ordered local and parent columns.",
    );
  const checks = json(draft.checks, "Check expressions");
  if (!Array.isArray(checks))
    throw new Error(
      "Check expressions must be a JSON array of expression definitions.",
    );
  const renames = new Map(
    columns
      .filter((column) => column.original && column.original !== column.name)
      .map((column) => [column.original!, column.name]),
  );
  const rules = {
    primary_key,
    unique: draft.unique,
    foreign_keys: draft.foreignKeys,
    checks: checks.map((expression) => renameCheck(expression, renames)),
  };
  if (!table) {
    if (
      draft.edge &&
      (!draft.edge.from_table ||
        !draft.edge.to_table ||
        !draft.edge.from_columns.length ||
        !draft.edge.to_columns.length ||
        [...draft.edge.from_columns, ...draft.edge.to_columns].some(
          (name) => !names.has(name),
        ))
    )
      throw new Error("Choose graph endpoints and their local columns.");
    return {
      id: 0,
      version: 1,
      name: draft.name,
      storage: draft.storage,
      columns: columns.map((column) => ({
        name: column.name,
        data_type: dataType(column),
        nullable: column.nullable,
      })),
      ...rules,
      search: [],
      edge: draft.edge,
      hidden_fields: [],
      indexes: [],
      json_indexes: [],
    };
  }
  const changes: unknown[] = [];
  const drops: unknown[] = [];
  for (const column of draft.columns) {
    const old = table.columns.find(
      (candidate) => candidate.name === column.original,
    );
    if (column.removed) {
      if (old)
        drops.push({ DropColumn: { table: table.name, column: old.name } });
      continue;
    }
    const data_type = dataType(column);
    if (!old) {
      if (!column.nullable && !column.defaultValue.trim())
        throw new Error(
          `A typed default is required for nonnullable column ${column.name}.`,
        );
      const value = column.defaultValue.trim()
        ? json(column.defaultValue, `Default for ${column.name}`)
        : null;
      if (!column.nullable && (value === null || value === "Null"))
        throw new Error(`The default for ${column.name} cannot be SQL NULL.`);
      changes.push({
        AddColumn: {
          table: table.name,
          column: { name: column.name, data_type, nullable: column.nullable },
          default: value,
        },
      });
      continue;
    }
    if (old.name !== column.name)
      changes.push({
        RenameColumn: {
          table: table.name,
          column: old.name,
          new_name: column.name,
        },
      });
    const changedType = text(old.data_type) !== text(data_type);
    if (
      changedType &&
      (!column.conversion.trim() || !(column.key in conversions))
    )
      throw new Error(
        `An explicit compiled conversion expression is required for ${column.name}.`,
      );
    if (changedType || old.nullable !== column.nullable)
      changes.push({
        AlterColumn: {
          table: table.name,
          column: column.name,
          data_type: changedType ? data_type : null,
          nullable: old.nullable !== column.nullable ? column.nullable : null,
          conversion: changedType ? conversions[column.key] : null,
        },
      });
  }
  const rename = (names: string[]) =>
    names.map((name) => renames.get(name) ?? name);
  const oldRules = {
    primary_key: rename(table.primary_key),
    unique: (table.unique ?? []).map(rename),
    foreign_keys: (table.foreign_keys ?? []).map((foreign) => ({
      ...foreign,
      columns: rename(foreign.columns),
      parent_columns:
        foreign.parent_table === table.name
          ? rename(foreign.parent_columns)
          : foreign.parent_columns,
    })),
    checks: (table.checks ?? []).map((expression) =>
      renameCheck(expression, renames),
    ),
  };
  if (text(rules) !== text(oldRules))
    changes.push({ Constraints: { table: table.name, ...rules } });
  changes.push(...drops);
  if (draft.name !== table.name)
    changes.push({ RenameTable: { table: table.name, new_name: draft.name } });
  if (!changes.length)
    throw new Error("There are no schema changes to preview.");
  return changes;
}
function unwrap(result: any, kind: string) {
  if (result?.ok === false || result?.Err || result?.result?.Err)
    throw new Error(text(result.error ?? result.Err ?? result.result.Err));
  const value = result?.result?.Ok ?? result;
  return value?.[kind] ?? value;
}
function Choices({
  label,
  names,
  value,
  onChange,
}: {
  label: string;
  names: string[];
  value: string[];
  onChange: (value: string[]) => void;
}) {
  return (
    <fieldset className="cf-choices">
      <legend>{label}</legend>
      {names.map((name) => (
        <label key={name}>
          <input
            type="checkbox"
            checked={value.includes(name)}
            onChange={(event) =>
              onChange(
                event.target.checked
                  ? [...value, name]
                  : value.filter((item) => item !== name),
              )
            }
          />
          {name}
        </label>
      ))}
      <small>Order: {value.join(" → ") || "none"}</small>
    </fieldset>
  );
}
export function CollectionForm({
  table,
  initialStorage,
  tables,
  catalogEpoch,
  securityEpoch,
  busy,
  run,
  onSaved,
  onClose,
}: Props) {
  const [draft, setDraft] = useState(() => ({
    ...collectionDraft(table),
    storage: table?.storage ?? initialStorage ?? "Durable",
  }));
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const focusRow = useRef<string | null>(null);
  const [preview, setPreview] = useState<{
    fingerprint: string;
    migration: unknown;
    affected: string[];
    warnings: string[];
  } | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const opener = useRef(document.activeElement);
  const titleId = useId();
  const locked = busy || pending;
  const fingerprint = text([draft, catalogEpoch, securityEpoch, table]);
  const reviewed = preview?.fingerprint === fingerprint;
  const columns = draft.columns.filter(
    (column) => !column.removed && column.name,
  );
  const names = columns.map((column) => column.name);
  const options = [
    { value: "", label: "Select collection…" },
    ...tables.map((item) => ({ value: item.name, label: item.name })),
    ...(!table && draft.name && !tables.some((item) => item.name === draft.name)
      ? [{ value: draft.name, label: `${draft.name} (this collection)` }]
      : []),
  ];
  const update = (change: Partial<CollectionDraft>) => {
    setDraft((old) => ({ ...old, ...change }));
    setError("");
  };
  function addColumn() {
    const column = columnDraft();
    focusRow.current = `column-${column.key}`;
    if (table) setExpanded((current) => new Set(current).add(column.key));
    update({ columns: [...draft.columns, column] });
  }
  function addUnique() {
    focusRow.current = `unique-${draft.unique.length}`;
    update({ unique: [...draft.unique, []] });
  }
  function addForeign() {
    focusRow.current = `foreign-${draft.foreignKeys.length}`;
    update({
      foreignKeys: [
        ...draft.foreignKeys,
        { columns: [], parent_table: "", parent_columns: [] },
      ],
    });
  }
  function singleUnique(name: string, checked: boolean) {
    setDraft((current) => ({
      ...current,
      unique: checked
        ? current.unique.some(
            (group) => group.length === 1 && group[0] === name,
          )
          ? current.unique
          : [...current.unique, [name]]
        : current.unique.filter(
            (group) => group.length !== 1 || group[0] !== name,
          ),
    }));
    setError("");
  }
  useEffect(() => {
    if (!focusRow.current) return;
    const row = dialog.current?.querySelector<HTMLElement>(
      `[data-cf-row="${focusRow.current}"]`,
    );
    if (!row) return;
    const details = row.querySelector("details");
    if (details) details.open = true;
    row.scrollIntoView({ block: "nearest" });
    row
      .querySelector<HTMLElement>(
        "input:not(:disabled),button:not(:disabled),summary",
      )
      ?.focus();
    focusRow.current = null;
  }, [draft.columns.length, draft.unique.length, draft.foreignKeys.length]);
  function updateColumn(key: string, change: Partial<ColumnDraft>) {
    setDraft((previous) => {
      const old = previous.columns.find((column) => column.key === key);
      const next = {
        ...previous,
        columns: previous.columns.map((column) =>
          column.key === key ? { ...column, ...change } : column,
        ),
      };
      if (old && change.primary !== undefined)
        next.primaryOrder = change.primary
          ? [
              ...previous.primaryOrder.filter((name) => name !== old.name),
              old.name,
            ]
          : previous.primaryOrder.filter((name) => name !== old.name);
      if (old && change.name !== undefined && change.name !== old.name) {
        const replace = (values: string[]) =>
          values.map((name) => (name === old.name ? change.name! : name));
        next.primaryOrder = replace(next.primaryOrder);
        next.unique = next.unique.map(replace);
        next.foreignKeys = next.foreignKeys.map((key) => ({
          ...key,
          columns: replace(key.columns),
          parent_columns:
            key.parent_table === (table?.name ?? previous.name)
              ? replace(key.parent_columns)
              : key.parent_columns,
        }));
        if (next.edge)
          next.edge = {
            ...next.edge,
            from_columns: replace(next.edge.from_columns),
            to_columns: replace(next.edge.to_columns),
          };
      }
      return next;
    });
    setError("");
  }
  useEffect(() => {
    return () => {
      if (opener.current instanceof HTMLElement) opener.current.focus();
    };
  }, []);
  async function prepare() {
    const conversions: Record<string, unknown> = {};
    if (table && !draft.drop)
      for (const column of columns) {
        const old = table.columns.find(
          (candidate) => candidate.name === column.original,
        );
        if (old && text(old.data_type) !== text(dataType(column))) {
          if (!column.conversion.trim())
            throw new Error(
              `An explicit conversion expression is required for ${column.name}.`,
            );
          conversions[column.key] = unwrap(
            await run({
              CompileExpression: {
                source: column.conversion,
                columns: ["value"],
              },
            }),
            "Expression",
          );
        }
      }
    const changes = buildCollectionDraft(draft, table, conversions);
    return table
      ? {
          catalog_epoch: catalogEpoch,
          security_epoch: securityEpoch,
          changes,
          cascade: draft.cascade,
        }
      : changes;
  }
  async function previewMigration() {
    if (locked) return;
    setPending(true);
    setError("");
    setPreview(null);
    try {
      const migration = await prepare();
      const result = unwrap(
        await run({ PreviewMigration: migration }),
        "MigrationPreview",
      );
      if (!Array.isArray(result?.affected) || !Array.isArray(result?.warnings))
        throw new Error("The server did not return a migration preview.");
      setPreview({
        fingerprint,
        migration,
        affected: result.affected,
        warnings: result.warnings,
      });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setPending(false);
    }
  }
  async function save() {
    if (locked) return;
    setPending(true);
    setError("");
    try {
      if (table) {
        if (!reviewed || !preview)
          throw new Error("Preview this exact draft before applying it.");
        unwrap(await run({ ApplyMigration: preview.migration }), "Receipt");
      } else unwrap(await run({ CreateTable: await prepare() }), "Receipt");
      onSaved();
      onClose();
    } catch (cause) {
      setPreview(null);
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setPending(false);
    }
  }
  return (
    <div className="cf-overlay">
      <dialog
        open
        aria-modal="true"
        tabIndex={-1}
        ref={dialog}
        className="collection-form"
        aria-labelledby={titleId}
        onCancel={(event) => {
          event.preventDefault();
          if (!locked) onClose();
        }}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            if (!locked) onClose();
          }
          if (event.key !== "Tab") return;
          const elements = [
            ...(dialog.current?.querySelectorAll<HTMLElement>(
              'button:not(:disabled), input:not(:disabled), textarea:not(:disabled), summary, [tabindex="0"]',
            ) ?? []),
          ].filter((element) => element.getClientRects().length > 0);
          const first = elements[0],
            last = elements.at(-1);
          if (!elements.length) {
            event.preventDefault();
            dialog.current?.focus();
          }
          if (event.shiftKey && document.activeElement === first) {
            event.preventDefault();
            last?.focus();
          } else if (!event.shiftKey && document.activeElement === last) {
            event.preventDefault();
            first?.focus();
          }
        }}
      >
        <header>
          <div>
            <strong id={titleId}>
              {table ? `Manage ${table.name}` : "Create collection"}
            </strong>
            <span>
              {table
                ? "Preview a version-checked schema migration"
                : "One collection across data models"}
            </span>
          </div>
          <button
            type="button"
            className="cf-icon"
            aria-label="Close collection editor"
            disabled={locked}
            onClick={onClose}
          >
            <X size={17} />
          </button>
        </header>
        <div className="cf-body">
          <fieldset disabled={locked} className="cf-fields">
            <div className="cf-basic">
              <label>
                Collection name
                <input
                  value={draft.name}
                  onChange={(event) => update({ name: event.target.value })}
                  autoFocus
                />
              </label>
              <label>
                Storage
                <Select
                  label="Collection storage"
                  value={draft.storage}
                  disabled={!!table || !!initialStorage || locked}
                  options={[
                    { value: "Durable", label: "Durable" },
                    { value: "MemoryOnly", label: "Memory only" },
                  ]}
                  onChange={(value) =>
                    update({ storage: value as CollectionDraft["storage"] })
                  }
                />
                {table && (
                  <small>
                    Storage conversion requires an authorized explicit copy.
                  </small>
                )}
              </label>
            </div>
            <section className="cf-section">
              <div className="cf-section-heading">
                <h3>Columns</h3>
                <button type="button" className="cf-button" onClick={addColumn}>
                  <Plus size={13} />
                  Add column
                </button>
              </div>
              <div
                className="cf-table-scroll"
                role="region"
                aria-label="Column editor"
                tabIndex={0}
              >
                <table
                  className="cf-schema-table"
                  aria-label="Column definitions"
                >
                  <thead>
                    <tr>
                      <th scope="col">Name</th>
                      <th scope="col">Type</th>
                      <th scope="col" className="cf-flag-cell">
                        Primary
                      </th>
                      <th scope="col" className="cf-flag-cell">
                        Unique
                      </th>
                      <th scope="col" className="cf-flag-cell">
                        Nullable
                      </th>
                      <th scope="col" className="cf-action-cell">
                        Actions
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {draft.columns.map((column, index) => {
                      const old = table?.columns.find(
                        (candidate) => candidate.name === column.original,
                      );
                      let changedType = false;
                      if (old) {
                        try {
                          changedType =
                            text(old.data_type) !== text(dataType(column));
                        } catch {
                          changedType = true;
                        }
                      }
                      const extra =
                        column.type === "Json" ||
                        column.type === "Advanced" ||
                        (!!table && !column.original) ||
                        changedType;
                      const open = expanded.has(column.key);
                      const label = column.name || `column ${index + 1}`;
                      return (
                        <Fragment key={column.key}>
                          <tr
                            data-cf-row={`column-${column.key}`}
                            className={column.removed ? "cf-removed" : ""}
                          >
                            <td>
                              <input
                                aria-label={`Column name ${index + 1}`}
                                disabled={column.removed}
                                value={column.name}
                                onChange={(event) =>
                                  updateColumn(column.key, {
                                    name: event.target.value,
                                  })
                                }
                              />
                              {!column.removed && changedType && (
                                <small className="cf-row-note">
                                  Conversion required
                                </small>
                              )}
                              {!column.removed &&
                                table &&
                                !column.original &&
                                !column.nullable && (
                                  <small className="cf-row-note">
                                    Typed default required
                                  </small>
                                )}
                            </td>
                            <td>
                              <Select
                                label={`Type for ${label}`}
                                disabled={column.removed || locked}
                                value={column.type}
                                options={[...types, "Json", "Advanced"].map(
                                  (value) => ({
                                    value,
                                    label:
                                      value === "Advanced"
                                        ? "Structured type…"
                                        : value,
                                  }),
                                )}
                                onChange={(value) => {
                                  updateColumn(column.key, {
                                    type: value,
                                    ...(value === "Json" &&
                                    column.type !== "Json"
                                      ? {
                                          advanced: text(
                                            { Json: { schema: null } },
                                            2,
                                          ),
                                        }
                                      : {}),
                                  });
                                  if (
                                    value === "Json" ||
                                    value === "Advanced" ||
                                    old
                                  )
                                    setExpanded((current) =>
                                      new Set(current).add(column.key),
                                    );
                                }}
                              />
                            </td>
                            <td className="cf-flag-cell">
                              <input
                                type="checkbox"
                                aria-label={`Primary key for ${label}`}
                                disabled={column.removed || !column.name}
                                checked={column.primary}
                                onChange={(event) =>
                                  updateColumn(column.key, {
                                    primary: event.target.checked,
                                    ...(event.target.checked
                                      ? { nullable: false }
                                      : {}),
                                  })
                                }
                              />
                            </td>
                            <td className="cf-flag-cell">
                              <input
                                type="checkbox"
                                aria-label={`Unique constraint for ${label}`}
                                disabled={column.removed || !column.name}
                                checked={draft.unique.some(
                                  (group) =>
                                    group.length === 1 &&
                                    group[0] === column.name,
                                )}
                                onChange={(event) =>
                                  singleUnique(
                                    column.name,
                                    event.target.checked,
                                  )
                                }
                              />
                            </td>
                            <td className="cf-flag-cell">
                              <input
                                type="checkbox"
                                aria-label={`Nullable ${label}`}
                                disabled={column.removed || column.primary}
                                checked={column.nullable}
                                onChange={(event) =>
                                  updateColumn(column.key, {
                                    nullable: event.target.checked,
                                  })
                                }
                              />
                            </td>
                            <td className="cf-action-cell">
                              <div className="cf-row-actions">
                                {extra && !column.removed && (
                                  <button
                                    type="button"
                                    className="cf-icon"
                                    aria-label={`Details for ${label}`}
                                    aria-expanded={open}
                                    aria-controls={`${titleId}-${column.key}`}
                                    onClick={() =>
                                      setExpanded((current) => {
                                        const next = new Set(current);
                                        if (next.has(column.key))
                                          next.delete(column.key);
                                        else next.add(column.key);
                                        return next;
                                      })
                                    }
                                  >
                                    {open ? (
                                      <ChevronDown size={14} />
                                    ) : (
                                      <ChevronRight size={14} />
                                    )}
                                  </button>
                                )}
                                <button
                                  type="button"
                                  className="cf-icon"
                                  aria-label={
                                    column.removed
                                      ? `Restore ${label}`
                                      : `Remove ${label}`
                                  }
                                  onClick={() =>
                                    column.original
                                      ? updateColumn(column.key, {
                                          removed: !column.removed,
                                        })
                                      : update({
                                          columns: draft.columns.filter(
                                            (item) => item.key !== column.key,
                                          ),
                                        })
                                  }
                                >
                                  {column.removed ? (
                                    "Restore"
                                  ) : (
                                    <Trash2 size={14} />
                                  )}
                                </button>
                              </div>
                            </td>
                          </tr>
                          {extra && open && !column.removed && (
                            <tr
                              className="cf-column-detail"
                              id={`${titleId}-${column.key}`}
                            >
                              <td colSpan={6}>
                                <div className="cf-detail-fields">
                                  {column.type === "Json" && (
                                    <JsonSchemaEditor
                                      source={column.advanced}
                                      onChange={(advanced) =>
                                        updateColumn(column.key, { advanced })
                                      }
                                    />
                                  )}
                                  {column.type === "Advanced" && (
                                    <label>
                                      Native type definition
                                      <textarea
                                        aria-label={`Native type definition for ${label}`}
                                        rows={3}
                                        value={column.advanced}
                                        onChange={(event) =>
                                          updateColumn(column.key, {
                                            advanced: event.target.value,
                                          })
                                        }
                                        spellCheck={false}
                                        placeholder={
                                          '{"Decimal":{"precision":20,"scale":2}}'
                                        }
                                      />
                                    </label>
                                  )}
                                  {table && !column.original && (
                                    <label>
                                      Typed default{" "}
                                      {column.nullable
                                        ? "(optional)"
                                        : "(required)"}
                                      <input
                                        aria-label={`Typed default for ${label}`}
                                        value={column.defaultValue}
                                        onChange={(event) =>
                                          updateColumn(column.key, {
                                            defaultValue: event.target.value,
                                          })
                                        }
                                        placeholder={
                                          '{"Int":123} · {"Text":"example"} · "Null"'
                                        }
                                        spellCheck={false}
                                      />
                                    </label>
                                  )}
                                  {changedType && (
                                    <label>
                                      Conversion expression (required for this
                                      type change)
                                      <input
                                        aria-label={`Conversion expression for ${label}`}
                                        value={column.conversion}
                                        onChange={(event) =>
                                          updateColumn(column.key, {
                                            conversion: event.target.value,
                                          })
                                        }
                                        placeholder="Use value for the old field value"
                                        spellCheck={false}
                                      />
                                      <small>
                                        Compiled by the server; conversions are
                                        never inferred.
                                      </small>
                                    </label>
                                  )}
                                </div>
                              </td>
                            </tr>
                          )}
                        </Fragment>
                      );
                    })}
                  </tbody>
                </table>
              </div>
              <small className="cf-key-order">
                Primary key order: {primaryKey(draft).join(" → ") || "none"}.
                Single-column uniqueness is reflected in the constraint rows
                below.
              </small>
            </section>
            <section className="cf-section">
              <div className="cf-section-heading">
                <h3>Unique constraints</h3>
                <button type="button" className="cf-button" onClick={addUnique}>
                  <Plus size={13} />
                  Add constraint
                </button>
              </div>
              <div
                className="cf-table-scroll"
                role="region"
                aria-label="Unique constraint editor"
                tabIndex={0}
              >
                <table
                  className="cf-constraint-table"
                  aria-label="Unique constraints"
                >
                  <thead>
                    <tr>
                      <th scope="col">Constraint</th>
                      <th scope="col">Ordered columns</th>
                      <th scope="col" className="cf-action-cell">
                        Actions
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {draft.unique.map((group, index) => (
                      <tr key={index} data-cf-row={`unique-${index}`}>
                        <th scope="row">Unique {index + 1}</th>
                        <td>
                          <details>
                            <summary>
                              {group.join(" → ") || "Choose columns in order"}
                            </summary>
                            <Choices
                              label={`Unique group ${index + 1}`}
                              names={names}
                              value={group}
                              onChange={(value) =>
                                update({
                                  unique: draft.unique.map((item, position) =>
                                    position === index ? value : item,
                                  ),
                                })
                              }
                            />
                          </details>
                        </td>
                        <td className="cf-action-cell">
                          <button
                            type="button"
                            className="cf-icon"
                            aria-label={`Remove unique group ${index + 1}`}
                            onClick={() =>
                              update({
                                unique: draft.unique.filter(
                                  (_, position) => position !== index,
                                ),
                              })
                            }
                          >
                            <Trash2 size={14} />
                          </button>
                        </td>
                      </tr>
                    ))}
                    {!draft.unique.length && (
                      <tr>
                        <td className="cf-table-empty" colSpan={3}>
                          No unique constraints. Use a column's Unique checkbox
                          or add an ordered group.
                        </td>
                      </tr>
                    )}
                  </tbody>
                </table>
              </div>
            </section>
            <section className="cf-section">
              <div className="cf-section-heading">
                <h3>Foreign keys</h3>
                <button
                  type="button"
                  className="cf-button"
                  onClick={addForeign}
                >
                  <Plus size={13} />
                  Add foreign key
                </button>
              </div>
              <div
                className="cf-table-scroll"
                role="region"
                aria-label="Foreign key editor"
                tabIndex={0}
              >
                <table className="cf-foreign-table" aria-label="Foreign keys">
                  <thead>
                    <tr>
                      <th scope="col">Local columns</th>
                      <th scope="col">Parent collection</th>
                      <th scope="col">Parent columns</th>
                      <th scope="col" className="cf-action-cell">
                        Actions
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {draft.foreignKeys.map((foreign, index) => {
                      const change = (value: Partial<ForeignKey>) =>
                        update({
                          foreignKeys: draft.foreignKeys.map(
                            (item, position) =>
                              position === index ? { ...item, ...value } : item,
                          ),
                        });
                      const parentColumns =
                        foreign.parent_table === (table?.name ?? draft.name)
                          ? names
                          : (tables
                              .find(
                                (item) => item.name === foreign.parent_table,
                              )
                              ?.columns.map((column) => column.name) ?? []);
                      return (
                        <tr key={index} data-cf-row={`foreign-${index}`}>
                          <td>
                            <details>
                              <summary>
                                {foreign.columns.join(" → ") ||
                                  "Choose local columns"}
                              </summary>
                              <Choices
                                label={`Local columns for foreign key ${index + 1}`}
                                names={names}
                                value={foreign.columns}
                                onChange={(value) => change({ columns: value })}
                              />
                            </details>
                          </td>
                          <td>
                            <Select
                              disabled={locked}
                              label={`Parent for foreign key ${index + 1}`}
                              value={foreign.parent_table}
                              options={options}
                              onChange={(value) =>
                                change({
                                  parent_table: value,
                                  parent_columns: [],
                                })
                              }
                            />
                          </td>
                          <td>
                            <details>
                              <summary>
                                {foreign.parent_columns.join(" → ") ||
                                  "Choose parent columns"}
                              </summary>
                              <Choices
                                label={`Parent columns for foreign key ${index + 1}`}
                                names={parentColumns}
                                value={foreign.parent_columns}
                                onChange={(value) =>
                                  change({ parent_columns: value })
                                }
                              />
                            </details>
                          </td>
                          <td className="cf-action-cell">
                            <button
                              type="button"
                              className="cf-icon"
                              aria-label={`Remove foreign key ${index + 1}`}
                              onClick={() =>
                                update({
                                  foreignKeys: draft.foreignKeys.filter(
                                    (_, position) => position !== index,
                                  ),
                                })
                              }
                            >
                              <Trash2 size={14} />
                            </button>
                          </td>
                        </tr>
                      );
                    })}
                    {!draft.foreignKeys.length && (
                      <tr>
                        <td className="cf-table-empty" colSpan={4}>
                          No foreign keys. Add a row to map ordered local
                          columns to a parent collection.
                        </td>
                      </tr>
                    )}
                  </tbody>
                </table>
              </div>
            </section>
            <section className="cf-section">
              <h3>Graph endpoints</h3>
              {table ? (
                <p>
                  {table.edge
                    ? `${table.edge.from_table} (${table.edge.from_columns.join(", ")}) → ${table.edge.to_table} (${table.edge.to_columns.join(", ")})`
                    : "No graph endpoint definition."}{" "}
                  Change endpoints from the Relationships tab.
                </p>
              ) : (
                <>
                  <label className="cf-check">
                    <input
                      type="checkbox"
                      checked={!!draft.edge}
                      onChange={(event) =>
                        update({
                          edge: event.target.checked
                            ? {
                                from_table: "",
                                to_table: "",
                                from_columns: [],
                                to_columns: [],
                              }
                            : null,
                        })
                      }
                    />
                    Define an edge collection
                  </label>
                  {draft.edge &&
                    (["from", "to"] as const).map((direction) => {
                      const edge = draft.edge!;
                      return (
                        <div className="cf-rule-content" key={direction}>
                          <label>
                            {direction === "from" ? "From" : "To"} collection
                            <Select
                              disabled={locked}
                              label={`${direction} endpoint`}
                              value={edge[`${direction}_table`]}
                              options={options}
                              onChange={(value) =>
                                update({
                                  edge: {
                                    ...edge,
                                    [`${direction}_table`]: value,
                                  },
                                })
                              }
                            />
                          </label>
                          <Choices
                            label="Local endpoint columns (in parent primary key order)"
                            names={names}
                            value={edge[`${direction}_columns`]}
                            onChange={(value) =>
                              update({
                                edge: {
                                  ...edge,
                                  [`${direction}_columns`]: value,
                                },
                              })
                            }
                          />
                          <small>
                            Endpoint key:{" "}
                            {tables
                              .find(
                                (item) =>
                                  item.name === edge[`${direction}_table`],
                              )
                              ?.primary_key.join(" → ") ||
                              "select a collection"}
                          </small>
                        </div>
                      );
                    })}
                </>
              )}
            </section>
            <details className="cf-section">
              <summary>Advanced check expressions</summary>
              <p>
                Native expression definitions. Literals remain unchanged during
                structural renames.
              </p>
              <textarea
                aria-label="Check expression definitions"
                rows={5}
                value={draft.checks}
                onChange={(event) => update({ checks: event.target.value })}
                spellCheck={false}
              />
            </details>
            {table && (
              <>
                <section className="cf-section cf-danger">
                  <label className="cf-check">
                    <input
                      type="checkbox"
                      checked={draft.drop}
                      onChange={(event) =>
                        update({ drop: event.target.checked })
                      }
                    />
                    Drop this collection
                  </label>
                  <small>
                    Previews only collection removal. Review every affected
                    object before applying.
                  </small>
                </section>
                <label className="cf-check cf-cascade">
                  <input
                    type="checkbox"
                    checked={draft.cascade}
                    onChange={(event) =>
                      update({ cascade: event.target.checked })
                    }
                  />
                  Explicit CASCADE — include dependent objects in the preview
                </label>
              </>
            )}
          </fieldset>
          {preview && (
            <section className="cf-preview" aria-live="polite">
              <strong>
                {reviewed
                  ? "Migration preview"
                  : "Draft changed — preview again"}
              </strong>
              {preview.affected.length ? (
                <>
                  <p>Affected objects</p>
                  <ul>
                    {preview.affected.map((item) => (
                      <li key={item}>{item}</li>
                    ))}
                  </ul>
                </>
              ) : (
                <p>No dependent objects reported.</p>
              )}
              {preview.warnings.map((warning, index) => (
                <p className="cf-warning" key={index}>
                  {warning}
                </p>
              ))}
              <details>
                <summary>Exact migration</summary>
                <pre>{text(preview.migration, 2)}</pre>
              </details>
            </section>
          )}
          {error && (
            <div className="cf-error" role="alert">
              {error}
            </div>
          )}
        </div>
        <footer>
          <span>
            {pending
              ? "Waiting for server…"
              : table
                ? "Default: RESTRICT · no automatic mutation retries"
                : "Validated by the database core"}
          </span>
          <button
            type="button"
            className="cf-button"
            disabled={locked}
            onClick={onClose}
          >
            Cancel
          </button>
          {table && (
            <button
              type="button"
              className="cf-button"
              disabled={locked}
              onClick={() => void previewMigration()}
            >
              Preview migration
            </button>
          )}
          <button
            type="button"
            className={`cf-button cf-primary${draft.drop ? " cf-destructive" : ""}`}
            disabled={locked || (!!table && !reviewed)}
            onClick={() => void save()}
          >
            {table ? "Apply reviewed migration" : "Create collection"}
          </button>
        </footer>
      </dialog>
    </div>
  );
}
