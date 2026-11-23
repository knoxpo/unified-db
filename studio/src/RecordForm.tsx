import { useEffect, useId, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  Database,
  KeyRound,
  LoaderCircle,
  Save,
  X,
} from "lucide-react";
import { isLosslessNumber, parse, stringify } from "lossless-json";
import "./record-form.css";
import { nativeRequest } from "./native";

export interface RecordColumn {
  name: string;
  data_type: unknown;
  nullable: boolean;
}
export interface RecordTable {
  name: string;
  columns: RecordColumn[];
  primary_key: string[];
}
export interface RecordFieldDraft {
  present: boolean;
  sqlNull: boolean;
  text: string;
  boolean: boolean;
}
export type RecordMode = "insert" | "patch" | "cas";

function exactJson(value: unknown, space?: number): string {
  return stringify(value, undefined, space) ?? "";
}
function parseValue(text: string, limit = 1024 * 1024): unknown {
  if (text.length > limit) throw Error("Encoded field exceeds its size limit.");
  return parse(text, null, {
    onDuplicateKey: ({ key }) => {
      throw Error(`Duplicate JSON key: ${key}`);
    },
  });
}
export function recordFieldKind(column: RecordColumn): string {
  // TIME(p) and TIMESTAMP(p) are edited as their base type; the server rounds.
  const domain = (column.data_type as any)?.Domain;
  if (domain && domain.round != null)
    return recordFieldKind({ ...column, data_type: domain.base });
  return typeof column.data_type === "string"
    ? column.data_type
    : column.data_type && typeof column.data_type === "object"
      ? (Object.keys(column.data_type)[0] ?? "Unknown")
      : "Unknown";
}
function numericValue(text: string, minimum: bigint, maximum: bigint): unknown {
  if (!/^-?(0|[1-9]\d*)$/.test(text))
    throw Error("Enter an integer without exponent notation or leading zeros.");
  const value = BigInt(text);
  if (value < minimum || value > maximum)
    throw Error("Integer is outside the supported range.");
  return parseValue(text);
}
const i64min = -(1n << 63n),
  i64max = (1n << 63n) - 1n;
// The engine's bounds: days of the years 0001 to 9999, and microseconds of one day.
const dateMin = -719162n,
  dateMax = 2932896n,
  timeMax = 86_399_999_999n;
/** Days since 1970-01-01 as `YYYY-MM-DD`. */
export function dateText(days: number): string {
  const date = new Date(days * 86_400_000);
  return Number.isFinite(date.getTime()) ? date.toISOString().slice(0, 10) : "";
}
function dateDays(text: string): number {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text.trim());
  const date = new Date(0);
  // setUTCFullYear takes years below 100 as written, unlike Date.UTC.
  if (match) date.setUTCFullYear(+match[1], +match[2] - 1, +match[3]);
  const days = date.getTime() / 86_400_000;
  if (!match || dateText(days) !== text.trim())
    throw Error("Enter a calendar date as YYYY-MM-DD, years 0001 to 9999.");
  return days;
}
/** Microseconds since midnight as `HH:MM:SS`, with the fraction only when it is not zero. */
export function timeText(micros: number): string {
  const part = (value: number, width = 2) =>
    String(Math.floor(value)).padStart(width, "0");
  const fraction = micros % 1_000_000;
  return (
    `${part(micros / 3_600_000_000)}:${part((micros / 60_000_000) % 60)}:${part((micros / 1_000_000) % 60)}` +
    (fraction ? `.${part(fraction, 6)}` : "")
  );
}
function timeMicros(text: string): number {
  const match =
    /^([01]\d|2[0-3]):([0-5]\d)(?::([0-5]\d)(?:\.(\d{1,6}))?)?$/.exec(
      text.trim(),
    );
  if (!match)
    throw Error("Enter a time of day as HH:MM:SS, optionally with .ffffff.");
  return (
    (+match[1] * 3600 + +match[2] * 60 + +(match[3] ?? 0)) * 1_000_000 +
    +(match[4] ?? "").padEnd(6, "0")
  );
}
/** Microseconds since 1970 as `YYYY-MM-DDTHH:MM:SS[.ffffff]Z`; the integer itself outside years 0001 to 9999. */
export function timestampText(micros: bigint): string {
  const day = 86_400_000_000n;
  const rest = ((micros % day) + day) % day;
  const days = (micros - rest) / day;
  return days < dateMin || days > dateMax
    ? String(micros)
    : `${dateText(Number(days))}T${timeText(Number(rest))}Z`;
}
/** The exact microseconds of a UTC date and time, or of a plain integer. */
function timestampMicros(text: string): bigint {
  const trimmed = text.trim();
  if (/^-?\d+$/.test(trimmed)) return BigInt(trimmed);
  const match = /^(\d{4}-\d{2}-\d{2})[T ](.+?)Z?$/.exec(trimmed);
  if (!match)
    throw Error(
      "Enter a UTC timestamp as YYYY-MM-DDTHH:MM:SSZ, or whole microseconds since 1970.",
    );
  return (
    BigInt(dateDays(match[1])) * 86_400_000_000n + BigInt(timeMicros(match[2]))
  );
}
function validateTaggedValue(value: unknown, depth = 0): void {
  if (depth > 64) throw Error("Typed value nesting exceeds 64 levels.");
  if (value === "Null") return;
  if (
    !value ||
    typeof value !== "object" ||
    Array.isArray(value) ||
    Object.keys(value).length !== 1
  )
    throw Error('Enter one tagged value, for example {"Text":"hello"}.');
  const [tag, body] = Object.entries(value)[0];
  if (tag === "Text") {
    if (typeof body !== "string") throw Error("Text requires a string.");
  } else if (tag === "Bool") {
    if (typeof body !== "boolean") throw Error("Bool requires true or false.");
  } else if (tag === "Int" || tag === "Timestamp") {
    if (typeof body !== "number" && !isLosslessNumber(body))
      throw Error(`${tag} requires a JSON number.`);
    numericValue(String(body), i64min, i64max);
  } else if (tag === "Date" || tag === "Time") {
    if (typeof body !== "number" && !isLosslessNumber(body))
      throw Error(`${tag} requires a JSON number.`);
    if (tag === "Date") numericValue(String(body), dateMin, dateMax);
    else numericValue(String(body), 0n, timeMax);
  } else if (tag === "Interval") {
    const interval = body as Record<string, unknown> | null;
    if (
      !interval ||
      typeof interval !== "object" ||
      Array.isArray(interval) ||
      Object.keys(interval).sort().join(",") !== "micros,months"
    )
      throw Error("Interval requires months and micros.");
    numericValue(String(interval.months), -(1n << 31n), (1n << 31n) - 1n);
    numericValue(String(interval.micros), i64min, i64max);
  } else if (tag === "Float") {
    if (typeof body !== "number" && !isLosslessNumber(body))
      throw Error("Float requires a finite JSON number.");
    try {
      if (!Number.isFinite(Number(body))) throw Error("nonfinite");
    } catch {
      throw Error("Float requires a finite 64-bit JSON number.");
    }
  } else if (tag === "Decimal") {
    if (
      !body ||
      typeof body !== "object" ||
      Array.isArray(body) ||
      Object.keys(body).sort().join(",") !== "coefficient,scale"
    )
      throw Error("Decimal requires coefficient and scale.");
    const decimal = body as Record<string, unknown>;
    if (
      (typeof decimal.coefficient !== "number" &&
        !isLosslessNumber(decimal.coefficient)) ||
      (typeof decimal.scale !== "number" && !isLosslessNumber(decimal.scale))
    )
      throw Error("Decimal coefficient and scale must be JSON numbers.");
    numericValue(String(decimal.coefficient), -(1n << 127n), (1n << 127n) - 1n);
    numericValue(String(decimal.scale), 0n, (1n << 32n) - 1n);
  } else if (tag === "Bytes" || tag === "Uuid") {
    if (!Array.isArray(body) || (tag === "Uuid" && body.length !== 16))
      throw Error(
        tag === "Uuid"
          ? "Uuid requires exactly 16 bytes."
          : "Bytes requires a byte array.",
      );
    for (const byte of body) {
      if (typeof byte !== "number" && !isLosslessNumber(byte))
        throw Error("Bytes must be JSON numbers.");
      numericValue(String(byte), 0n, 255n);
    }
  } else if (tag === "Array") {
    if (!Array.isArray(body))
      throw Error("Array requires a tagged-value array.");
    for (const item of body) validateTaggedValue(item, depth + 1);
  } else if (tag !== "Json") throw Error(`Unknown value tag: ${tag}`);
}

export function decodeRecordField(
  column: RecordColumn,
  value?: unknown,
): RecordFieldDraft {
  const kind = recordFieldKind(column);
  if (value === undefined)
    return { present: false, sqlNull: false, text: "", boolean: false };
  if (value === "Null")
    return { present: true, sqlNull: true, text: "", boolean: false };
  const tagged =
    value && typeof value === "object" && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : {};
  if (kind === "Text" || kind === "Enum")
    return {
      present: true,
      sqlNull: false,
      text: typeof tagged.Text === "string" ? tagged.Text : "",
      boolean: false,
    };
  if (kind === "Bool")
    return {
      present: true,
      sqlNull: false,
      text: "",
      boolean: tagged.Bool === true,
    };
  if (kind === "Int" || kind === "Timestamp" || kind === "Float")
    return {
      present: true,
      sqlNull: false,
      text:
        tagged[kind] === undefined
          ? ""
          : kind === "Timestamp" && /^-?\d+$/.test(String(tagged[kind]))
            ? timestampText(BigInt(String(tagged[kind])))
            : String(tagged[kind]),
      boolean: false,
    };
  if (kind === "Date" || kind === "Time")
    return {
      present: true,
      sqlNull: false,
      text:
        tagged[kind] === undefined
          ? ""
          : (kind === "Date" ? dateText : timeText)(
              Number(String(tagged[kind])),
            ),
      boolean: false,
    };
  if (kind === "Json")
    return {
      present: true,
      sqlNull: false,
      text: Object.hasOwn(tagged, "Json") ? exactJson(tagged.Json, 2) : "",
      boolean: false,
    };
  return {
    present: true,
    sqlNull: false,
    text: exactJson(value, kind === "ObjectStorage" ? undefined : 2),
    boolean: false,
  };
}
export function encodeRecordField(
  column: RecordColumn,
  draft: RecordFieldDraft,
): unknown {
  if (!draft.present)
    throw Error("Field is missing; enter a value or select SQL NULL.");
  if (draft.sqlNull) {
    if (!column.nullable) throw Error("This column does not allow SQL NULL.");
    return "Null";
  }
  const kind = recordFieldKind(column);
  if (kind === "Text" || kind === "Enum") {
    if (
      kind === "Enum" &&
      column.data_type &&
      typeof column.data_type === "object"
    ) {
      const labels = (column.data_type as { Enum?: unknown }).Enum;
      if (Array.isArray(labels) && !labels.includes(draft.text))
        throw Error("Choose a declared enum value.");
    }
    return { Text: draft.text };
  }
  if (kind === "Bool") return { Bool: draft.boolean };
  if (kind === "Int" || kind === "Timestamp")
    return {
      [kind]: numericValue(
        kind === "Int"
          ? draft.text.trim()
          : String(timestampMicros(draft.text)),
        i64min,
        i64max,
      ),
    };
  if (kind === "Date")
    return {
      Date: numericValue(String(dateDays(draft.text)), dateMin, dateMax),
    };
  if (kind === "Time")
    return { Time: numericValue(String(timeMicros(draft.text)), 0n, timeMax) };
  if (kind === "Float") {
    const number = parseValue(draft.text.trim());
    validateTaggedValue({ Float: number });
    return { Float: number };
  }
  if (kind === "Json") return { Json: parseValue(draft.text) };
  if (kind === "ObjectStorage") {
    const file = parseValue(draft.text, 16 * 1024 * 1024) as any;
    if (file && typeof file === "object" && Object.hasOwn(file, "File"))
      return file;
    validateTaggedValue(file);
    if (!Array.isArray(file?.Bytes) || file.Bytes.length > 2 * 1024 * 1024)
      throw Error("Choose a file of at most 2 MiB.");
    return file;
  }
  const value = parseValue(draft.text);
  if (value === "Null")
    throw Error("Use the SQL NULL switch for a null value.");
  validateTaggedValue(value);
  if (
    kind !== "Domain" &&
    (!value || typeof value !== "object" || !Object.hasOwn(value, kind))
  )
    throw Error(`Expected a ${kind} tagged value.`);
  return value;
}
export function buildRecordOperation(
  table: RecordTable,
  fields: Record<string, RecordFieldDraft>,
  mode: RecordMode,
  row?: Record<string, unknown>,
  version?: unknown,
): unknown {
  const entries: [string, unknown][] = [];
  for (const column of table.columns) {
    if (mode === "patch" && row && !Object.hasOwn(row, column.name)) continue;
    if (mode === "patch" && table.primary_key.includes(column.name)) continue;
    if (mode === "cas" && row && table.primary_key.includes(column.name)) {
      if (!Object.hasOwn(row, column.name))
        throw Error("The complete readable primary key is required.");
      entries.push([column.name, row[column.name]]);
      continue;
    }
    try {
      const value = encodeRecordField(
        column,
        fields[column.name] ?? {
          present: false,
          sqlNull: false,
          text: "",
          boolean: false,
        },
      );
      if (
        mode !== "patch" ||
        !row ||
        exactJson(value) !== exactJson(row[column.name])
      )
        entries.push([column.name, value]);
    } catch (error) {
      throw Error(
        `${column.name}: ${error instanceof Error ? error.message : "Invalid value"}`,
      );
    }
  }
  if (mode === "insert")
    return { Insert: { table: table.name, row: Object.fromEntries(entries) } };
  const source = row ?? Object.fromEntries(entries);
  const key = table.primary_key.map((name) => {
    if (
      !Object.hasOwn(source, name) ||
      source[name] === undefined ||
      source[name] === "Null"
    )
      throw Error("The complete readable primary key is required.");
    return source[name];
  });
  if (!key.length)
    throw Error("The complete readable primary key is required.");
  if (mode === "patch") {
    if (!entries.length) throw Error("No changed fields to save.");
    return {
      Patch: { table: table.name, key, changes: Object.fromEntries(entries) },
    };
  }
  if (version === undefined)
    throw Error("Load a versioned record before using compare-and-set.");
  return {
    Cas: {
      table: table.name,
      key,
      expected: version,
      row: Object.fromEntries(entries),
    },
  };
}
function initialFields(
  table: RecordTable,
  row?: Record<string, unknown>,
): Record<string, RecordFieldDraft> {
  return Object.fromEntries(
    table.columns.map((column) => {
      if (row)
        return [column.name, decodeRecordField(column, row[column.name])];
      const kind = recordFieldKind(column);
      if (kind === "Text" || kind === "Enum")
        return [
          column.name,
          { present: true, sqlNull: false, text: "", boolean: false },
        ];
      if (kind === "Bool")
        return [
          column.name,
          { present: true, sqlNull: false, text: "", boolean: false },
        ];
      return [
        column.name,
        { present: false, sqlNull: false, text: "", boolean: false },
      ];
    }),
  );
}
function casRejected(result: unknown): boolean {
  if (!result || typeof result !== "object") return false;
  const envelope = result as Record<string, unknown>;
  const value =
    envelope.data ??
    (typeof envelope.raw === "string" ? parseValue(envelope.raw) : result);
  return (
    !!value &&
    typeof value === "object" &&
    ((value as { Bool?: unknown }).Bool === false ||
      (!!(value as { Value?: unknown }).Value &&
        typeof (value as { Value?: unknown }).Value === "object" &&
        (value as { Value: { Bool?: unknown } }).Value.Bool === false))
  );
}

export function RecordForm({
  table,
  row,
  version,
  mode = row ? "patch" : "insert",
  busy,
  onSave,
  onClose,
}: {
  table: RecordTable;
  row?: Record<string, unknown>;
  version?: unknown;
  mode?: RecordMode;
  busy: boolean;
  onSave: (operation: unknown | string) => Promise<unknown>;
  onClose: () => void;
}) {
  const [fields, setFields] = useState(() => initialFields(table, row));
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const dialog = useRef<HTMLDivElement>(null);
  const title = useId();
  const locked = busy || saving;
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const first = dialog.current?.querySelector<HTMLElement>(
      "input:not([disabled]),textarea:not([disabled]),button:not([disabled])",
    );
    first?.focus();
    return () => previous?.focus();
  }, []);
  function update(name: string, change: Partial<RecordFieldDraft>) {
    setFields((current) => ({
      ...current,
      [name]: { ...current[name], ...change },
    }));
  }
  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (locked) return;
    setError("");
    try {
      const operation = buildRecordOperation(table, fields, mode, row, version);
      setSaving(true);
      const result = await onSave(exactJson(operation));
      if (
        result &&
        typeof result === "object" &&
        (result as { ok?: boolean }).ok === false
      )
        throw Error(
          String(
            (result as { error?: unknown }).error ?? "Record was not saved.",
          ),
        );
      if (mode === "cas" && casRejected(result))
        throw Error(
          "Compare-and-set did not match. Reload the record and review its latest version.",
        );
      onClose();
    } catch (failure) {
      setError(
        failure instanceof Error
          ? failure.message
          : "Record could not be saved.",
      );
    } finally {
      setSaving(false);
    }
  }
  return (
    <div className="record-form-overlay">
      <div
        className="record-form"
        role="dialog"
        aria-modal="true"
        aria-labelledby={title}
        ref={dialog}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.stopPropagation();
            if (!locked) {
              event.preventDefault();
              onClose();
            }
          }
          if (event.key === "Tab") {
            const items = [
              ...(dialog.current?.querySelectorAll<HTMLElement>(
                'button:not([disabled]),input:not([disabled]),textarea:not([disabled]),[tabindex="0"]',
              ) ?? []),
            ];
            const first = items[0],
              last = items.at(-1);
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
        <header className="rf-heading">
          <div>
            <Database size={18} />
            <h2 id={title}>
              {mode === "insert"
                ? "Create record"
                : mode === "cas"
                  ? "Compare-and-set record"
                  : "Edit record"}
            </h2>
            <code title={table.name}>{table.name}</code>
          </div>
          <button
            className="icon"
            aria-label="Close record form"
            onClick={onClose}
            disabled={locked}
          >
            <X size={17} />
          </button>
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
              {table.columns.map((column) => {
                const kind = recordFieldKind(column);
                const field = fields[column.name];
                const absent = !!row && !Object.hasOwn(row, column.name);
                const primary = table.primary_key.includes(column.name);
                const readonly = locked || absent || (!!row && primary);
                const complex = ![
                  "Text",
                  "Enum",
                  "Bool",
                  "Int",
                  "Timestamp",
                  "Date",
                  "Time",
                  "Float",
                ].includes(kind);
                const enumeration =
                  kind === "Enum" &&
                  typeof column.data_type === "object" &&
                  column.data_type
                    ? (column.data_type as { Enum?: unknown }).Enum
                    : null;
                return (
                  <div
                    className={`rf-field ${complex ? "rf-field--wide" : ""} ${absent ? "rf-field--missing" : ""}`}
                    key={column.name}
                  >
                    <div className="rf-field-heading">
                      <label htmlFor={`${title}-${column.name}`}>
                        {primary && <KeyRound size={12} />} {column.name}
                        <span>{kind}</span>
                      </label>
                      {column.nullable && !absent && (
                        <label className="rf-null">
                          <input
                            type="checkbox"
                            aria-label={`${column.name} SQL NULL`}
                            checked={field.sqlNull}
                            onChange={(event) =>
                              update(column.name, {
                                sqlNull: event.target.checked,
                                present: true,
                              })
                            }
                            disabled={readonly}
                          />
                          SQL NULL
                        </label>
                      )}
                    </div>
                    {absent ? (
                      <div className="rf-missing">
                        Not present in this projection. Preserved unchanged.
                      </div>
                    ) : field.sqlNull ? (
                      <div className="rf-null-value">SQL NULL</div>
                    ) : kind === "ObjectStorage" ? (
                      <div>
                        <p>
                          {field.text.includes('"Remote"')
                            ? "Remote file"
                            : field.text.includes('"Inline"')
                              ? "Inline file"
                              : "Choose a file"}
                        </p>
                        <input
                          id={`${title}-${column.name}`}
                          type="file"
                          aria-label={`${column.name} file`}
                          disabled={readonly}
                          onChange={async (event) => {
                            const file = event.target.files?.[0];
                            if (!file) return;
                            if (file.size > 2 * 1024 * 1024) {
                              setError("Maximum file size is 2 MiB.");
                              event.target.value = "";
                              return;
                            }
                            setSaving(true);
                            try {
                              update(column.name, {
                                text: JSON.stringify({
                                  Bytes: Array.from(
                                    new Uint8Array(await file.arrayBuffer()),
                                  ),
                                }),
                                sqlNull: false,
                                present: true,
                              });
                            } catch (error) {
                              setError(String(error));
                            } finally {
                              setSaving(false);
                            }
                          }}
                        />
                        {row && (
                          <button
                            type="button"
                            className="button compact"
                            disabled={locked}
                            onClick={async () => {
                              try {
                                const access = await nativeRequest({
                                  FileAccess: {
                                    table: table.name,
                                    key: table.primary_key.map(
                                      (name) => row[name],
                                    ),
                                    field: column.name,
                                  },
                                });
                                if (access.SignedUrl) {
                                  const url = new URL(access.SignedUrl.url);
                                  if (
                                    !["https:", "http:"].includes(url.protocol)
                                  )
                                    throw Error("Unsupported download URL.");
                                  const link = document.createElement("a");
                                  link.href = url.href;
                                  link.target = "_blank";
                                  link.rel = "noopener noreferrer";
                                  link.click();
                                } else if (Array.isArray(access.Inline)) {
                                  const url = URL.createObjectURL(
                                    new Blob([new Uint8Array(access.Inline)], {
                                      type: "application/octet-stream",
                                    }),
                                  );
                                  const link = document.createElement("a");
                                  link.href = url;
                                  link.download = column.name;
                                  link.click();
                                  setTimeout(
                                    () => URL.revokeObjectURL(url),
                                    1000,
                                  );
                                }
                              } catch (error) {
                                setError(String(error));
                              }
                            }}
                          >
                            Download stored file
                          </button>
                        )}
                      </div>
                    ) : kind === "Bool" ? (
                      <label className="rf-boolean">
                        <input
                          id={`${title}-${column.name}`}
                          type="checkbox"
                          checked={field.boolean}
                          onChange={(event) =>
                            update(column.name, {
                              boolean: event.target.checked,
                              present: true,
                            })
                          }
                          disabled={readonly}
                        />
                        {field.boolean ? "true" : "false"}
                        <span>Unchecked stores false.</span>
                      </label>
                    ) : complex ? (
                      <textarea
                        id={`${title}-${column.name}`}
                        aria-label={`${column.name} value`}
                        value={field.text}
                        onChange={(event) =>
                          update(column.name, {
                            text: event.target.value,
                            present: true,
                          })
                        }
                        disabled={readonly}
                        spellCheck={false}
                        placeholder={
                          kind === "Json"
                            ? '{"example":"value"}'
                            : kind === "Decimal"
                              ? '{"Decimal":{"coefficient":1234,"scale":2}}'
                              : kind === "Array"
                                ? '{"Array":[{"Text":"item"}]}'
                                : kind === "Bytes"
                                  ? '{"Bytes":[0,255]}'
                                  : kind === "Interval"
                                    ? '{"Interval":{"months":1,"micros":0}}'
                                    : kind === "Uuid"
                                      ? '{"Uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]}'
                                      : '{"Text":"domain value"}'
                        }
                      />
                    ) : (
                      <input
                        id={`${title}-${column.name}`}
                        aria-label={`${column.name} value`}
                        className={
                          kind === "Text" || kind === "Enum" ? "" : "rf-numeric"
                        }
                        value={field.text}
                        onChange={(event) =>
                          update(column.name, {
                            text: event.target.value,
                            present: true,
                          })
                        }
                        disabled={readonly}
                        spellCheck={false}
                        type={kind === "Date" ? "date" : "text"}
                        placeholder={kind === "Time" ? "HH:MM:SS" : undefined}
                        inputMode={
                          kind === "Float"
                            ? "decimal"
                            : kind === "Int" || kind === "Timestamp"
                              ? "numeric"
                              : "text"
                        }
                      />
                    )}
                    {!absent && (
                      <p className="rf-help">
                        {primary && row
                          ? "Primary key is read-only."
                          : kind === "Json"
                            ? "Raw JSON. JSON null stays distinct from the SQL NULL switch."
                            : kind === "Decimal"
                              ? "Exact coefficient and scale as a tagged Decimal value."
                              : kind === "Timestamp"
                                ? "UTC date and time as YYYY-MM-DDTHH:MM:SSZ with up to six fraction digits, or whole microseconds since 1970."
                                : kind === "Date"
                                  ? "Calendar date, years 0001 to 9999; no time zone."
                                  : kind === "Time"
                                    ? "Time of day as HH:MM:SS, optionally with up to six fraction digits."
                                    : kind === "Interval"
                                      ? "Whole months, and microseconds for days and smaller units, as a tagged Interval value."
                                      : kind === "Int"
                                        ? "Exact signed 64-bit integer."
                                        : kind === "Float"
                                          ? "Finite 64-bit floating-point value."
                                          : kind === "Text"
                                            ? "Empty text is an empty string, not SQL NULL."
                                            : Array.isArray(enumeration)
                                              ? `Allowed values: ${enumeration.join(", ")}`
                                              : complex
                                                ? "Enter the complete tagged value. The core validates its declared type."
                                                : ""}
                      </p>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
          <footer className="rf-footer">
            <span>
              <Check size={14} />
              {mode === "patch"
                ? "Only changed fields are submitted."
                : "One authorized record operation."}
            </span>
            <div>
              <button
                type="button"
                className="button compact"
                disabled={locked}
                onClick={onClose}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="button primary compact"
                disabled={locked}
              >
                {locked ? (
                  <LoaderCircle size={15} className="spin" />
                ) : (
                  <Save size={15} />
                )}
                Save record
              </button>
            </div>
          </footer>
        </form>
      </div>
    </div>
  );
}
