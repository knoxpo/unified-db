import { useEffect, useState } from "react";
import { Pencil, Plus, Trash2 } from "lucide-react";
import type { NativeTable } from "./CollectionForm";
import { Select } from "./Select";
import { Dialog } from "./WorkspaceSwitcher";
import "./index-manager.css";

type OnDelete = "Restrict" | "Cascade" | "SetNull";
type ForeignKey = NonNullable<NativeTable["foreign_keys"]>[number];
type Edge = NonNullable<NativeTable["edge"]>;
export type Relationship = {
  id: string;
  kind: "Foreign key" | "Graph edge";
  /** Collection that declares it: the referencing collection or the edge collection. */
  owner: string;
  /** Position in the owner's foreign keys; absent for an edge. */
  position?: number;
  from: string;
  to: string;
  onDelete: OnDelete;
};
export type RelationshipDraft = {
  kind: "foreign" | "edge";
  /** Owner collection; empty with `newName` set creates a new edge collection. */
  owner: string;
  newName: string;
  parent: string;
  parentColumns: string[];
  columns: string[];
  toTable: string;
  toColumns: string[];
  onDelete: OnDelete;
};
const actions: Record<OnDelete, string> = {
  Restrict: "Restrict",
  Cascade: "Cascade",
  SetNull: "Set null",
};
const side = (table: string, columns: string[]) =>
  `${table} (${columns.join(", ")})`;
const same = (a: unknown, b: unknown) =>
  JSON.stringify(a) === JSON.stringify(b);

/** Foreign keys and graph edges that start at, end at, or are declared by `selected`. */
export function relationships(
  tables: NativeTable[],
  selected: string,
): Relationship[] {
  const rows: Relationship[] = [];
  for (const table of tables) {
    (table.foreign_keys ?? []).forEach((key, position) => {
      if (table.name === selected || key.parent_table === selected)
        rows.push({
          id: `${table.name}:fk:${position}`,
          kind: "Foreign key",
          owner: table.name,
          position,
          from: side(table.name, key.columns),
          to: side(key.parent_table, key.parent_columns),
          onDelete: key.on_delete ?? "Restrict",
        });
    });
    const edge = table.edge;
    if (edge && [table.name, edge.from_table, edge.to_table].includes(selected))
      rows.push({
        id: `${table.name}:edge`,
        kind: "Graph edge",
        owner: table.name,
        from: side(edge.from_table, edge.from_columns),
        to: side(edge.to_table, edge.to_columns),
        onDelete: edge.on_delete ?? "Restrict",
      });
  }
  return rows;
}

const find = (tables: NativeTable[], name: string) => {
  const table = tables.find((candidate) => candidate.name === name);
  if (!table) throw Error(`Choose an existing collection for ${name || "it"}.`);
  return table;
};
/** Replaces the owner's whole constraint set; every other rule is sent back unchanged. */
function constraints(table: NativeTable, foreign_keys: ForeignKey[]) {
  return {
    Constraints: {
      table: table.name,
      primary_key: table.primary_key,
      unique: table.unique ?? [],
      foreign_keys,
      checks: table.checks ?? [],
    },
  };
}
function endpoints(
  owner: NativeTable,
  target: NativeTable,
  columns: string[],
  label: string,
) {
  if (columns.length !== target.primary_key.length || columns.some((c) => !c))
    throw Error(
      `Choose one ${label} column for each primary-key column of ${target.name}.`,
    );
  columns.forEach((name, position) => {
    const local = owner.columns.find((column) => column.name === name);
    const remote = target.columns.find(
      (column) => column.name === target.primary_key[position],
    );
    if (!local || local.nullable || !same(local.data_type, remote?.data_type))
      throw Error(
        `${label} column ${name} must be NOT NULL with the type of ${target.name}.${target.primary_key[position]}.`,
      );
  });
}
/**
 * The native operation for a relationship draft: a schema change for an existing owner,
 * or a `CreateTable` for a new edge collection. `replace` is the foreign key being edited.
 */
export function relationshipOperation(
  tables: NativeTable[],
  draft: RelationshipDraft,
  replace?: number,
): { change: unknown } | { create: unknown } {
  if (draft.kind === "foreign") {
    const owner = find(tables, draft.owner);
    const parent = find(tables, draft.parent);
    const targets = [parent.primary_key, ...(parent.unique ?? [])];
    if (!targets.some((target) => same(target, draft.parentColumns)))
      throw Error(
        "Reference the parent primary key or one of its unique keys.",
      );
    if (
      draft.columns.length !== draft.parentColumns.length ||
      draft.columns.some((column) => !column)
    )
      throw Error("Choose a local column for each referenced column.");
    draft.columns.forEach((name, position) => {
      const local = owner.columns.find((column) => column.name === name);
      const remote = parent.columns.find(
        (column) => column.name === draft.parentColumns[position],
      );
      if (!local || !same(local.data_type, remote?.data_type))
        throw Error(
          `Column ${name} must have the type of ${parent.name}.${draft.parentColumns[position]}.`,
        );
      if (
        draft.onDelete === "SetNull" &&
        (!local.nullable || owner.primary_key.includes(name))
      )
        throw Error(
          `Set null needs ${name} to be nullable and outside the primary key.`,
        );
    });
    const key: ForeignKey = {
      columns: draft.columns,
      parent_table: parent.name,
      parent_columns: draft.parentColumns,
      on_delete: draft.onDelete,
    };
    const keys = [...(owner.foreign_keys ?? [])];
    if (replace === undefined) keys.push(key);
    else keys[replace] = key;
    return { change: constraints(owner, keys) };
  }
  if (draft.onDelete === "SetNull")
    throw Error("Graph endpoints are never null; use Restrict or Cascade.");
  const from = find(tables, draft.parent);
  const to = find(tables, draft.toTable);
  if (draft.owner) {
    const owner = find(tables, draft.owner);
    endpoints(owner, from, draft.columns, "From");
    endpoints(owner, to, draft.toColumns, "To");
    const edge: Edge = {
      from_table: from.name,
      to_table: to.name,
      from_columns: draft.columns,
      to_columns: draft.toColumns,
      on_delete: draft.onDelete,
    };
    return { change: { Edge: { table: owner.name, edge } } };
  }
  if (!/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(draft.newName))
    throw Error(
      "Use a collection name of 1–128 letters, digits or underscores.",
    );
  if (from.storage !== to.storage)
    throw Error("Both endpoint collections must use the same storage.");
  const copy = (target: NativeTable, prefix: string) =>
    target.primary_key.map((name) => ({
      name: `${prefix}_${name}`,
      data_type: target.columns.find((column) => column.name === name)!
        .data_type,
      nullable: false,
    }));
  const source = copy(from, "from");
  const destination = copy(to, "to");
  return {
    create: {
      id: 0,
      version: 1,
      name: draft.newName,
      storage: from.storage,
      columns: [
        { name: "id", data_type: "Text", nullable: false },
        ...source,
        ...destination,
      ],
      primary_key: ["id"],
      unique: [],
      foreign_keys: [],
      checks: [],
      search: [],
      edge: {
        from_table: from.name,
        to_table: to.name,
        from_columns: source.map((column) => column.name),
        to_columns: destination.map((column) => column.name),
        on_delete: draft.onDelete,
      },
      hidden_fields: [],
      indexes: [],
      json_indexes: [],
    },
  };
}
/** The schema change that removes a relationship; records always stay. */
export function removeRelationship(tables: NativeTable[], row: Relationship) {
  const owner = find(tables, row.owner);
  return row.position === undefined
    ? { Edge: { table: owner.name, edge: null } }
    : constraints(
        owner,
        (owner.foreign_keys ?? []).filter((_, i) => i !== row.position),
      );
}

function unwrap(result: any) {
  if (result?.ok === false || result?.Err || result?.result?.Err)
    throw Error(
      JSON.stringify(result.error ?? result.Err ?? result.result.Err),
    );
  return result?.result?.Ok ?? result;
}
const NEW = "\u0000new";

export function Relationships({
  tables,
  selected,
  admin,
  catalogEpoch,
  securityEpoch,
  busy,
  run,
  onSaved,
}: {
  tables: NativeTable[];
  selected: string;
  admin: boolean;
  catalogEpoch: unknown;
  securityEpoch: unknown;
  busy: boolean;
  run: (operation: unknown) => Promise<any>;
  onSaved: () => void;
}) {
  const blank = (): RelationshipDraft => ({
    kind: "foreign",
    owner: selected,
    newName: "",
    parent: "",
    parentColumns: [],
    columns: [],
    toTable: "",
    toColumns: [],
    onDelete: "Restrict",
  });
  const [draft, setDraft] = useState<RelationshipDraft | null>(null),
    [editing, setEditing] = useState<Relationship | null>(null),
    [pending, setPending] = useState(""),
    [warnings, setWarnings] = useState<string[] | null>(null),
    [error, setError] = useState(""),
    [working, setWorking] = useState(false);
  useEffect(() => {
    setDraft(null);
    setPending("");
    setError("");
  }, [selected]);
  const locked = busy || working;
  const rows = relationships(tables, selected);
  const update = (patch: Partial<RelationshipDraft>) => {
    setWarnings(null);
    setDraft((old) => (old ? { ...old, ...patch } : old));
  };
  const table = (name: string) => tables.find((t) => t.name === name);
  const names = tables.map((t) => ({ value: t.name, label: t.name }));
  function open(row?: Relationship) {
    setError("");
    setPending("");
    setWarnings(null);
    setEditing(row ?? null);
    if (!row) return setDraft(blank());
    const owner = table(row.owner)!;
    const key = owner.foreign_keys?.[row.position ?? -1];
    setDraft(
      key
        ? {
            ...blank(),
            owner: owner.name,
            parent: key.parent_table,
            parentColumns: key.parent_columns,
            columns: key.columns,
            onDelete: key.on_delete ?? "Restrict",
          }
        : {
            ...blank(),
            kind: "edge",
            owner: owner.name,
            parent: owner.edge!.from_table,
            columns: owner.edge!.from_columns,
            toTable: owner.edge!.to_table,
            toColumns: owner.edge!.to_columns,
            onDelete: owner.edge!.on_delete ?? "Restrict",
          },
    );
  }
  const migration = (change: unknown) => ({
    catalog_epoch: catalogEpoch,
    security_epoch: securityEpoch,
    changes: [change],
    cascade: false,
  });
  async function attempt(work: () => Promise<void>) {
    setError("");
    setWorking(true);
    try {
      await work();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setWorking(false);
    }
  }
  const save = () =>
    attempt(async () => {
      const operation = relationshipOperation(
        tables,
        draft!,
        editing?.position,
      );
      if ("create" in operation)
        unwrap(await run({ CreateTable: operation.create }));
      else {
        const request = migration(operation.change);
        // Warnings are shown once; the same submit then applies the change.
        if (!warnings) {
          const preview = unwrap(await run({ PreviewMigration: request }));
          const found = (preview?.MigrationPreview ?? preview)?.warnings ?? [];
          if (found.length) return setWarnings(found);
        }
        unwrap(await run({ ApplyMigration: request }));
      }
      setDraft(null);
      onSaved();
    });
  const remove = (row: Relationship) =>
    attempt(async () => {
      unwrap(
        await run({
          ApplyMigration: migration(removeRelationship(tables, row)),
        }),
      );
      setPending("");
      onSaved();
    });

  const owner = draft && table(draft.owner);
  const parent = draft && table(draft.parent);
  const target = draft && table(draft.toTable);
  /** Local column pickers, one per referenced column. */
  function columnPickers(
    label: string,
    referenced: string[],
    from: NativeTable | null | undefined,
    value: string[],
    change: (columns: string[]) => void,
  ) {
    return referenced.map((name, position) => (
      <label key={`${label}:${name}`}>
        {label} column for {name}
        <Select
          searchable
          label={`${label} column for ${name}`}
          value={value[position] ?? ""}
          placeholder="Select a column…"
          options={(owner?.columns ?? [])
            .filter((column) =>
              same(
                column.data_type,
                from?.columns.find((c) => c.name === name)?.data_type,
              ),
            )
            .map((column) => ({ value: column.name, label: column.name }))}
          onChange={(column) => {
            const next = referenced.map((_, i) => value[i] ?? "");
            next[position] = column;
            change(next);
          }}
        />
      </label>
    ));
  }
  return (
    <section className="rel-panel" aria-label="Relationships">
      <header className="im-toolbar">
        <div>
          <strong>Relationships</strong>
          <p>
            Foreign keys link relational rows; graph edges are collections whose
            records connect two endpoints.
            {!admin && " Foreign keys are visible to administrators only."}
          </p>
        </div>
        {admin && (
          <button
            className="button primary compact"
            disabled={locked}
            onClick={() => open()}
          >
            <Plus size={14} />
            New relationship
          </button>
        )}
      </header>
      {error && !draft && (
        <div className="error" role="alert">
          {error}
        </div>
      )}
      <div className="im-table-wrap">
        <table aria-label="Collection relationships">
          <thead>
            <tr>
              <th>Kind</th>
              <th>Declared by</th>
              <th>From</th>
              <th>To</th>
              <th>On delete</th>
              {admin && <th>Actions</th>}
            </tr>
          </thead>
          <tbody>
            {rows.length ? (
              rows.map((row) => (
                <tr key={row.id}>
                  <td>{row.kind}</td>
                  <td>
                    <code>{row.owner}</code>
                  </td>
                  <td>{row.from}</td>
                  <td>{row.to}</td>
                  <td>{actions[row.onDelete]}</td>
                  {admin && (
                    <td>
                      {pending === row.id ? (
                        <span className="im-actions">
                          <button
                            className="button danger compact"
                            disabled={locked}
                            onClick={() => void remove(row)}
                          >
                            Confirm removal
                          </button>
                          <button
                            className="button compact"
                            disabled={locked}
                            onClick={() => setPending("")}
                          >
                            Cancel
                          </button>
                        </span>
                      ) : (
                        <span className="im-actions">
                          <button
                            className="icon"
                            aria-label={`Edit relationship ${row.from} to ${row.to}`}
                            disabled={locked}
                            onClick={() => open(row)}
                          >
                            <Pencil size={14} />
                          </button>
                          <button
                            className="icon"
                            aria-label={`Remove relationship ${row.from} to ${row.to}`}
                            disabled={locked}
                            onClick={() => setPending(row.id)}
                          >
                            <Trash2 size={14} />
                          </button>
                        </span>
                      )}
                    </td>
                  )}
                </tr>
              ))
            ) : (
              <tr>
                <td colSpan={admin ? 6 : 5} className="im-empty">
                  No relationships touch this collection.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      {draft && (
        <Dialog
          title={editing ? "Edit relationship" : "New relationship"}
          busy={working}
          onClose={() => setDraft(null)}
          className="im-dialog"
          closeLabel="Close relationship dialog"
        >
          <form
            className="im-create"
            onSubmit={(event) => {
              event.preventDefault();
              void save();
            }}
          >
            <fieldset disabled={locked}>
              <p>
                {draft.kind === "foreign"
                  ? "A foreign key requires each non-null value to match a row of the parent collection."
                  : "A graph edge collection stores one record per connection; both endpoints must exist."}{" "}
                Changing a referenced key is always restricted.
              </p>
              {error && (
                <div className="error" role="alert">
                  {error}
                </div>
              )}
              {warnings && (
                <div className="error" role="status">
                  {warnings.join(" ")} Submit again to apply.
                </div>
              )}
              <div className="im-fields">
                <label>
                  Kind
                  <Select
                    label="Relationship kind"
                    value={draft.kind}
                    disabled={!!editing}
                    options={[
                      { value: "foreign", label: "Foreign key (relational)" },
                      { value: "edge", label: "Graph edge" },
                    ]}
                    onChange={(kind) =>
                      setDraft({
                        ...blank(),
                        kind: kind as RelationshipDraft["kind"],
                        // An edge usually gets its own collection.
                        owner: kind === "edge" ? "" : selected,
                      })
                    }
                  />
                </label>
                <label>
                  {draft.kind === "foreign"
                    ? "Referencing collection"
                    : "Edge collection"}
                  <Select
                    searchable
                    label="Relationship collection"
                    value={draft.owner || NEW}
                    disabled={!!editing}
                    options={[
                      ...(draft.kind === "edge"
                        ? [{ value: NEW, label: "New edge collection…" }]
                        : []),
                      ...names.filter(
                        (option) =>
                          draft.kind === "foreign" ||
                          option.value === draft.owner ||
                          !table(option.value)?.edge,
                      ),
                    ]}
                    onChange={(value) =>
                      update({
                        owner: value === NEW ? "" : value,
                        columns: [],
                        toColumns: [],
                      })
                    }
                  />
                </label>
                {draft.kind === "edge" && !draft.owner && (
                  <label>
                    New collection name
                    <input
                      aria-label="New edge collection name"
                      required
                      value={draft.newName}
                      onChange={(event) =>
                        update({ newName: event.target.value })
                      }
                    />
                  </label>
                )}
              </div>
              <div className="im-fields rel-side">
                <label>
                  {draft.kind === "foreign"
                    ? "Parent collection"
                    : "From collection"}
                  <Select
                    searchable
                    label="Relationship source collection"
                    value={draft.parent}
                    placeholder="Select a collection…"
                    options={names}
                    onChange={(value) =>
                      update({
                        parent: value,
                        parentColumns: table(value)?.primary_key ?? [],
                        columns: [],
                      })
                    }
                  />
                </label>
                {draft.kind === "foreign" && parent && (
                  <label>
                    Referenced key
                    <Select
                      label="Referenced key"
                      value={draft.parentColumns.join(",")}
                      options={[
                        parent.primary_key,
                        ...(parent.unique ?? []),
                      ].map((key, position) => ({
                        value: key.join(","),
                        label: `${key.join(", ")} (${position ? "unique" : "primary key"})`,
                      }))}
                      onChange={(value) =>
                        update({ parentColumns: value.split(","), columns: [] })
                      }
                    />
                  </label>
                )}
                {owner &&
                  parent &&
                  columnPickers(
                    draft.kind === "foreign" ? "Local" : "From",
                    draft.kind === "foreign"
                      ? draft.parentColumns
                      : parent.primary_key,
                    parent,
                    draft.columns,
                    (columns) => update({ columns }),
                  )}
              </div>
              {draft.kind === "edge" && (
                <div className="im-fields rel-side">
                  <label>
                    To collection
                    <Select
                      searchable
                      label="Relationship target collection"
                      value={draft.toTable}
                      placeholder="Select a collection…"
                      options={names}
                      onChange={(value) =>
                        update({ toTable: value, toColumns: [] })
                      }
                    />
                  </label>
                  {owner &&
                    target &&
                    columnPickers(
                      "To",
                      target.primary_key,
                      target,
                      draft.toColumns,
                      (toColumns) => update({ toColumns }),
                    )}
                </div>
              )}
              {draft.kind === "edge" && !draft.owner && (
                <p>
                  The new collection gets a text <code>id</code> primary key and
                  one <code>from_…</code> / <code>to_…</code> column per
                  endpoint key column. Add more columns with Edit collection.
                </p>
              )}
              <div className="im-fields rel-side">
                <label>
                  When the referenced record is deleted
                  <Select
                    label="On delete"
                    value={draft.onDelete}
                    options={(Object.keys(actions) as (keyof typeof actions)[])
                      .filter(
                        (action) =>
                          draft.kind === "foreign" || action !== "SetNull",
                      )
                      .map((action) => ({
                        value: action,
                        label:
                          action === "Restrict"
                            ? "Restrict — refuse the delete"
                            : action === "Cascade"
                              ? `Cascade — delete the ${draft.kind === "foreign" ? "referencing rows" : "edge records"} too`
                              : "Set null — clear the reference",
                      }))}
                    onChange={(value) =>
                      update({ onDelete: value as OnDelete })
                    }
                  />
                </label>
              </div>
            </fieldset>
            <footer>
              <span>
                {draft.kind === "edge" && !draft.owner
                  ? "Creates a collection"
                  : "Existing rows are checked before it applies"}
              </span>
              <span className="im-actions">
                <button
                  type="button"
                  className="button compact"
                  disabled={working}
                  onClick={() => setDraft(null)}
                >
                  Cancel
                </button>
                <button className="button primary compact" disabled={locked}>
                  {working
                    ? "Saving…"
                    : warnings
                      ? "Apply anyway"
                      : editing
                        ? "Save relationship"
                        : "Create relationship"}
                </button>
              </span>
            </footer>
          </form>
        </Dialog>
      )}
    </section>
  );
}
