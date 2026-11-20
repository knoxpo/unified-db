import { useEffect, useState } from "react";
import { stringify } from "lossless-json";
import type { NativeTable } from "./CollectionForm";
import { Select } from "./Select";
import { Plus, Trash2, RefreshCw, ArrowUp, ArrowDown } from "lucide-react";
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
    [working, setWorking] = useState(false);
  useEffect(() => {
    setName("");
    setFields([]);
    setPending("");
    setError("");
  }, [table.name]);
  const locked = busy || working;
  async function save(op: unknown) {
    setError("");
    setWorking(true);
    try {
      await run(op);
      onRefresh();
      setPending("");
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
  ] as { kind: string; value: any }[];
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
  return (
    <section className="index-manager im-workspace">
      <header className="im-toolbar">
        <div>
          <strong>Collection indexes</strong>
          <p>Inspect access paths and maintain explicit index definitions.</p>
        </div>
        <button
          className="button compact"
          disabled={locked}
          onClick={() => void save({ RebuildIndexes: { table: table.name } })}
        >
          <RefreshCw size={14} />
          Rebuild all indexes
        </button>
      </header>
      {error && (
        <div className="error" role="alert">
          {error}
        </div>
      )}
      <div className="im-table-wrap">
        <table aria-label="Collection indexes">
          <thead>
            <tr>
              <th>Name</th>
              <th>Kind</th>
              <th>Fields / path</th>
              <th>Unique</th>
              <th>Status</th>
              <th>Actions</th>
            </tr>
          </thead>
          <tbody>
            {definitions.length ? (
              definitions.map(({ kind, value }) => (
                <tr key={value.name}>
                  <td>
                    <details>
                      <summary>{value.name}</summary>
                      <pre>{stringify(value, undefined, 2)}</pre>
                    </details>
                  </td>
                  <td>{kind}</td>
                  <td>
                    {value.columns?.join(" → ") ??
                      (value.field
                        ? value.field + " · " + value.path
                        : Object.keys(value.fields ?? {}).join(", "))}
                  </td>
                  <td>{value.unique ? "Yes" : "—"}</td>
                  <td>{value.state ?? "Ready"}</td>
                  <td>
                    {pending === value.name ? (
                      <span className="im-actions">
                        <button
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
                      <button
                        className="icon"
                        aria-label={`Remove index ${value.name}`}
                        disabled={locked}
                        onClick={() => setPending(value.name)}
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                  </td>
                </tr>
              ))
            ) : (
              <tr>
                <td colSpan={6} className="im-empty">
                  No user-created indexes. Primary-key access and graph
                  adjacency are maintained automatically.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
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
        <header>
          <h2>Create index</h2>
          <p>
            Choose its key order explicitly. Full-text ranking and field weights
            are configured in the Full-text tab.
          </p>
        </header>
        <fieldset disabled={locked}>
          <div className="im-fields">
            <label>
              Kind
              <Select
                label="Index kind"
                value={kind}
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
            <label>
              Index name
              <input
                aria-label="Index name"
                required
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            </label>
            {kind === "ordered" ? (
              <label className="im-check">
                <input
                  type="checkbox"
                  checked={unique}
                  onChange={(event) => setUnique(event.target.checked)}
                />
                Unique index
              </label>
            ) : (
              <>
                <label>
                  JSON path
                  <input
                    aria-label="JSON index path"
                    value={path}
                    onChange={(event) => setPath(event.target.value)}
                  />
                </label>
                <label>
                  Scalar type
                  <Select
                    label="JSON index scalar type"
                    value={type}
                    onChange={setType}
                    options={["Text", "Int", "Float", "Bool"].map((value) => ({
                      value,
                      label: value,
                    }))}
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
                  <button
                    className="icon"
                    type="button"
                    aria-label={`Move ${field} up`}
                    disabled={position === 0}
                    onClick={() => move(position, -1)}
                  >
                    <ArrowUp size={13} />
                  </button>
                  <button
                    className="icon"
                    type="button"
                    aria-label={`Move ${field} down`}
                    disabled={position === fields.length - 1}
                    onClick={() => move(position, 1)}
                  >
                    <ArrowDown size={13} />
                  </button>
                  <button
                    type="button"
                    className="icon"
                    aria-label={`Remove key column ${field}`}
                    onClick={() =>
                      setFields((old) => old.filter((value) => value !== field))
                    }
                  >
                    <Trash2 size={13} />
                  </button>
                </li>
              ))}
            </ol>
          </div>
        </fieldset>
        <footer>
          <span>
            {fields.length} key {fields.length === 1 ? "column" : "columns"}
          </span>
          <button
            className="button primary"
            disabled={locked || !name.trim() || !fields.length}
          >
            <Plus size={14} />
            {working ? "Saving…" : "Create index"}
          </button>
        </footer>
      </form>
    </section>
  );
}
