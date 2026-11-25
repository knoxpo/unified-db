import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { parse, stringify } from "lossless-json";
import {
  buildRecordOperation,
  decodeRecordField,
  encodeRecordField,
  type RecordColumn,
} from "./RecordForm";
import {
  buildCollectionDraft,
  CollectionForm,
  collectionDraft,
  type NativeTable,
} from "./CollectionForm";
import {
  collectionBytes,
  ResourcePanel,
  exactCounter,
  formatBytes,
  formatCount,
  formatMicros,
  usageRatio,
  type CollectionUsage,
} from "./ResourcePanel";
import {
  graphIdentity,
  GraphExplorer,
  graphLayout,
  type GraphEdge,
  type GraphNode,
} from "./GraphExplorer";
import { conditionValue, policyDraft, policyValue } from "./AccessPanel";

const column = (
  name: string,
  data_type: unknown,
  nullable = false,
): RecordColumn => ({ name, data_type, nullable });
const draft = (text: string) => ({
  present: true,
  sqlNull: false,
  text,
  boolean: false,
});
const id = column("id", "Int"),
  title = column("title", "Text"),
  document = column("document", { Json: { schema: null } }, true);
const table: NativeTable = {
  name: "records",
  storage: "Durable",
  columns: [id, title, document],
  primary_key: ["id"],
  unique: [],
  foreign_keys: [],
  checks: [],
};

describe("record form value preservation", () => {
  test("integer and JSON numeric literals survive decode, edit, encode without Number", () => {
    expect(stringify(encodeRecordField(id, draft("9007199254740993")))).toBe(
      '{"Int":9007199254740993}',
    );
    expect(decodeRecordField(id, parse('{"Int":9007199254740993}')).text).toBe(
      "9007199254740993",
    );
    expect(
      stringify(
        encodeRecordField(
          document,
          draft('{"id":9007199254740993,"null":null}'),
        ),
      ),
    ).toBe('{"Json":{"id":9007199254740993,"null":null}}');
    expect(() => encodeRecordField(id, draft("9223372036854775808"))).toThrow(
      "range",
    );
    expect(() => encodeRecordField(id, draft("1e2"))).toThrow("integer");
  });
  test("missing projected fields, SQL NULL, JSON null, empty text and false remain distinct", () => {
    expect(decodeRecordField(document).present).toBe(false);
    expect(() =>
      encodeRecordField(document, decodeRecordField(document)),
    ).toThrow("missing");
    expect(
      encodeRecordField(document, { ...draft("null"), sqlNull: true }),
    ).toBe("Null");
    expect(stringify(encodeRecordField(document, draft("null")))).toBe(
      '{"Json":null}',
    );
    expect(encodeRecordField(title, draft(""))).toEqual({ Text: "" });
    expect(encodeRecordField(column("active", "Bool"), draft(""))).toEqual({
      Bool: false,
    });
    expect(() =>
      encodeRecordField(title, { ...draft(""), sqlNull: true }),
    ).toThrow("does not allow");
  });
  test("patch sends only changed visible fields and never trusts an edited primary-key draft", () => {
    const row = parse(
      '{"id":{"Int":9007199254740993},"title":{"Text":"old"}}',
    ) as Record<string, unknown>;
    const fields = {
      id: draft("2"),
      title: draft("new"),
      document: decodeRecordField(document),
    };
    expect(stringify(buildRecordOperation(table, fields, "patch", row))).toBe(
      '{"Patch":{"table":"records","key":[{"Int":9007199254740993}],"changes":{"title":{"Text":"new"}}}}',
    );
    expect(() =>
      buildRecordOperation(
        table,
        { ...fields, title: draft("old") },
        "patch",
        row,
      ),
    ).toThrow("No changed");
    expect(() =>
      buildRecordOperation(table, fields, "patch", { title: { Text: "old" } }),
    ).toThrow("primary key");
  });
  test("CAS requires complete record and version while retaining exact original key and version", () => {
    const row = parse(
      '{"id":{"Int":9007199254740993},"title":{"Text":"old"}}',
    ) as Record<string, unknown>;
    const fields = {
      id: draft("2"),
      title: draft("new"),
      document: decodeRecordField(document),
    };
    expect(() =>
      buildRecordOperation(
        table,
        fields,
        "cas",
        row,
        parse("9007199254740995"),
      ),
    ).toThrow("missing");
    const complete = { ...row, document: { Json: null } };
    const filled = { ...fields, document: draft("null") };
    expect(() => buildRecordOperation(table, filled, "cas", complete)).toThrow(
      "versioned",
    );
    expect(
      stringify(
        buildRecordOperation(
          table,
          filled,
          "cas",
          complete,
          parse("9007199254740995"),
        ),
      ),
    ).toBe(
      '{"Cas":{"table":"records","key":[{"Int":9007199254740993}],"expected":9007199254740995,"row":{"id":{"Int":9007199254740993},"title":{"Text":"new"},"document":{"Json":null}}}}',
    );
  });
  test("advanced exact Decimal and malformed nested tagged values are checked", () => {
    expect(
      stringify(
        encodeRecordField(
          column("d", { Decimal: { precision: 38, scale: 2 } }),
          draft('{"Decimal":{"coefficient":9007199254740993,"scale":2}}'),
        ),
      ),
    ).toBe('{"Decimal":{"coefficient":9007199254740993,"scale":2}}');
    for (const value of [
      '{"Array":[{"Int":"1"}]}',
      '{"Array":[{"Float":[]}]}',
      '{"Array":[{"Bytes":[true]}]}',
    ])
      expect(() =>
        encodeRecordField(column("a", { Array: "Int" }), draft(value)),
      ).toThrow();
    for (const value of ["1e999", "[]", "{}", "true", "null", '"1"'])
      expect(() =>
        encodeRecordField(column("f", "Float"), draft(value)),
      ).toThrow("finite");
    expect(() => encodeRecordField(document, draft('{"a":1,"a":2}'))).toThrow(
      "Duplicate",
    );
  });
});

describe("collection migration drafts", () => {
  test("composite primary key keeps its declared order when column display order differs", () => {
    const composite: NativeTable = {
      ...table,
      columns: [column("a", "Int"), column("b", "Int")],
      primary_key: ["b", "a"],
    };
    const draft = collectionDraft(composite);
    const created = buildCollectionDraft(draft) as NativeTable;
    expect(created.primary_key).toEqual(["b", "a"]);
    draft.name = "renamed";
    expect(buildCollectionDraft(draft, composite)).toEqual([
      { RenameTable: { table: "records", new_name: "renamed" } },
    ]);
  });
  test("added column default retains unsafe integer literal and nullable omission stays explicit", () => {
    const changed = collectionDraft(table);
    changed.columns.push({
      ...changed.columns[0],
      key: "new-column",
      original: undefined,
      name: "counter",
      primary: false,
      type: "Int",
      nullable: false,
      defaultValue: '{"Int":9007199254740993}',
    });
    expect(stringify(buildCollectionDraft(changed, table))).toBe(
      '[{"AddColumn":{"table":"records","column":{"name":"counter","data_type":"Int","nullable":false},"default":{"Int":9007199254740993}}}]',
    );
    changed.columns.at(-1)!.defaultValue = "";
    expect(() => buildCollectionDraft(changed, table)).toThrow("typed default");
    changed.columns.at(-1)!.nullable = true;
    expect(stringify(buildCollectionDraft(changed, table))).toContain(
      '"default":null',
    );
  });
  test("incompatible type edits require explicit compiled conversions", () => {
    const changed = collectionDraft(table);
    const target = changed.columns.find((c) => c.name === "title")!;
    target.type = "Int";
    expect(() => buildCollectionDraft(changed, table)).toThrow(
      "explicit compiled conversion",
    );
    target.conversion = "CAST(title AS INTEGER)";
    expect(() => buildCollectionDraft(changed, table)).toThrow(
      "explicit compiled conversion",
    );
    const conversion = { Column: "title" };
    expect(
      stringify(
        buildCollectionDraft(changed, table, { [target.key]: conversion }),
      ),
    ).toContain('"conversion":{"Column":"title"}');
  });
  test("renames structurally update check references and preserve identifier-like literal data", () => {
    const literal = {
      Literal: { Json: { Column: "title", message: "records.title" } },
    };
    const expression = {
      Binary: { left: { Column: "title" }, op: "Eq", right: literal },
    };
    const original = { ...table, checks: [expression] };
    const changed = collectionDraft(original);
    changed.columns.find((c) => c.name === "title")!.name = "heading";
    expect(buildCollectionDraft(changed, original)).toEqual([
      {
        RenameColumn: {
          table: "records",
          column: "title",
          new_name: "heading",
        },
      },
    ]);
    changed.checks = stringify([
      expression,
      {
        Binary: {
          left: { Column: "title" },
          op: "Ne",
          right: { Literal: { Text: "title" } },
        },
      },
    ])!;
    const serialized = stringify(buildCollectionDraft(changed, original))!;
    expect(serialized).toContain('"left":{"Column":"heading"}');
    expect(serialized).toContain(
      '"Json":{"Column":"title","message":"records.title"}',
    );
    expect(serialized).toContain('"Literal":{"Text":"title"}');
  });
});

const usage: CollectionUsage = {
  table: "records",
  storage: "MemoryOnly",
  records: 2,
  base_bytes: 10,
  json_bytes: 20,
  ordered_index_bytes: 30,
  json_index_bytes: 40,
  search_index_bytes: 50,
  adjacency_bytes: 60,
};
describe("resource quantities", () => {
  test("unavailable telemetry is labeled and never rendered as fabricated measurements", () => {
    const html = renderToStaticMarkup(
      createElement(ResourcePanel, {
        sample: null,
        history: [],
        compact: true,
      }),
    );
    expect(html).toContain("Telemetry unavailable");
    expect(html).not.toContain("0 B");
  });
  test("unavailable and unsafe counters never substitute a measured zero", () => {
    for (const value of [
      null,
      undefined,
      -1,
      NaN,
      Infinity,
      9007199254740992,
      "bad",
      "",
      " ",
      "0x10",
    ]) {
      expect(exactCounter(value)).toBe(null);
      expect(formatCount(value)).toBe("Unavailable");
      expect(formatBytes(value)).toBe("Unavailable");
    }
    expect(formatCount(0)).toBe("0");
    expect(formatBytes(0)).toBe("0 B");
  });
  test("large counts and units remain exact", () => {
    expect(exactCounter("9007199254740993")).toBe(9007199254740993n);
    expect(formatCount("9007199254740993")).toBe("9,007,199,254,740,993");
    expect(formatBytes(1024)).toBe("1 KiB");
    expect(formatMicros(1000)).toBe("1 ms");
    expect(formatMicros(1000000)).toBe("1 s");
    expect(usageRatio("9007199254740993", "18014398509481986")).toBe(0.5);
    expect(usageRatio(1, 0)).toBe(null);
    expect(usageRatio(2, 1)).toBe(1);
  });
  test("disjoint estimates sum each payload/index component exactly once and propagate unavailable", () => {
    expect(collectionBytes(usage)).toBe(210n);
    expect(
      collectionBytes({ ...usage, records: 999999, storage: "Durable" }),
    ).toBe(210n);
    expect(collectionBytes({ ...usage, json_index_bytes: "bad" })).toBe(null);
  });
});

const node = (table: string, n: number): GraphNode => ({
  table,
  key: [{ Int: n }],
  row: { title: { Text: `Node ${n}` } },
});
const edge = (from: GraphNode, to: GraphNode, n = 0): GraphEdge => ({
  table: "links",
  key: [{ Int: n }],
  from_table: from.table,
  from: from.key,
  to_table: to.table,
  to: to.key,
  row: {},
});
describe("bounded graph identity and layout", () => {
  test("graph renders bounded warning, automatic adjacency and safe record labels", () => {
    const a = node("a", 1),
      b = node("a", 2);
    a.row.title = { Text: "<script>alert(1)</script>" };
    const html = renderToStaticMarkup(
      createElement(GraphExplorer, {
        tables: [
          {
            name: "links",
            edge: {
              from_table: "a",
              to_table: "a",
              from_columns: ["from"],
              to_columns: ["to"],
            },
          },
        ],
        data: { nodes: [a, b], edges: [edge(a, b)], partial: true },
        loading: false,
        onExplore: () => {},
        onInspect: () => {},
      }),
    );
    expect(html).toContain("Partial graph view");
    expect(html).toContain("Automatic adjacency structures");
    expect(html).not.toContain("<script>");
    expect(html).toContain("&lt;script&gt;");
  });
  test("node identity includes collection and exact typed key", () => {
    const key = parse('[{"Int":9007199254740993}]') as unknown[];
    expect(graphIdentity("a", key)).toBe('["a",[{"Int":9007199254740993}]]');
    expect(graphIdentity("a", key)).not.toBe(graphIdentity("b", key));
  });
  test("cycles, self loops and disconnected nodes remain finite and unique", () => {
    const a = node("a", 1),
      b = node("a", 2),
      c = node("a", 3),
      other = node("b", 1);
    const data = graphLayout({
      nodes: [a, b, c, other, a],
      edges: [edge(a, b), edge(b, c), edge(c, a), edge(a, a)],
      partial: false,
    });
    expect(data.nodes).toHaveLength(4);
    expect(data.edges).toHaveLength(4);
    expect(data.partial).toBe(false);
    expect(
      data.nodes.every((n) => Number.isFinite(n.x) && Number.isFinite(n.y)),
    ).toBe(true);
    expect(new Set(data.nodes.map((n) => `${n.x},${n.y}`)).size).toBe(4);
  });
  test("client enforces 200 nodes / 500 edges and excludes missing endpoints", () => {
    const nodes = Array.from({ length: 201 }, (_, n) => node("n", n));
    const data = graphLayout({
      nodes,
      edges: Array.from({ length: 501 }, (_, n) => edge(nodes[0], nodes[1], n)),
      partial: false,
    });
    expect(data.nodes).toHaveLength(200);
    expect(data.edges).toHaveLength(500);
    expect(data.partial).toBe(true);
    const missing = graphLayout({
      nodes: [nodes[0]],
      edges: [edge(nodes[0], nodes[1])],
      partial: false,
    });
    expect(missing.edges).toHaveLength(0);
    expect(missing.omittedEdges).toBe(1);
  });
});

describe("access condition and grant exactness", () => {
  test("condition builder keeps exact integer literals and field denial policies", () => {
    const condition = conditionValue("owner", "Eq", "Int", "9007199254740993");
    expect(stringify(condition)).toBe(
      '{"Binary":{"left":{"Column":"owner"},"op":"Eq","right":{"Literal":{"Int":9007199254740993}}}}',
    );
    const original = {
      read: true,
      write: true,
      denied_fields: ["secret"],
      denied_paths: { document: ["$.secret"] },
      using: condition,
      check: condition,
    };
    const result = policyValue(policyDraft(original));
    expect(stringify(result.using)).toBe(stringify(condition));
    expect(stringify(result.check)).toBe(stringify(condition));
    expect(result.denied_fields).toEqual(["secret"]);
    expect(result.denied_paths).toEqual({ document: ["$.secret"] });
  });
  test("literal JSON null and SQL NULL are distinct in policy conditions", () => {
    expect(stringify(conditionValue("x", "Eq", "Json", "null"))).toContain(
      '"Literal":{"Json":null}',
    );
    expect(stringify(conditionValue("x", "Eq", "Null", ""))).toContain(
      '"Literal":"Null"',
    );
    expect(() => conditionValue("", "Eq", "Text", "x")).toThrow();
    expect(() => conditionValue("x", "Eq", "Bool", "yes")).toThrow();
  });
});

describe("date, time and interval fields", () => {
  const day = column("day", "Date"),
    slot = column("slot", "Time"),
    span = column("span", "Interval");
  test("dates and times round-trip between their text and the engine's integers", () => {
    for (const [text, days] of [
      ["1970-01-01", 0],
      ["2026-11-23", 20780],
      ["1969-12-31", -1],
      ["2024-02-29", 19782],
      ["0001-01-01", -719162],
      ["9999-12-31", 2932896],
    ] as const) {
      expect(stringify(encodeRecordField(day, draft(text)))).toBe(
        `{"Date":${days}}`,
      );
      expect(decodeRecordField(day, parse(`{"Date":${days}}`)).text).toBe(text);
    }
    for (const [text, micros, shown] of [
      ["00:00:00", 0, "00:00:00"],
      ["10:15", 36_900_000_000, "10:15:00"],
      ["23:59:59.999999", 86_399_999_999, "23:59:59.999999"],
      ["08:00:00.5", 28_800_500_000, "08:00:00.500000"],
    ] as const) {
      expect(stringify(encodeRecordField(slot, draft(text)))).toBe(
        `{"Time":${micros}}`,
      );
      expect(decodeRecordField(slot, parse(`{"Time":${micros}}`)).text).toBe(
        shown,
      );
    }
  });
  test("timestamps round-trip exactly between UTC text and microseconds", () => {
    const at = column("at", "Timestamp");
    for (const [text, micros, shown] of [
      ["2026-11-23T10:00:00Z", "1795428000000000", "2026-11-23T10:00:00Z"],
      [
        "2026-11-23 10:00:00.25",
        "1795428000250000",
        "2026-11-23T10:00:00.250000Z",
      ],
      ["1969-12-31T23:59:59.999999Z", "-1", "1969-12-31T23:59:59.999999Z"],
      [
        "9999-12-31T23:59:59.999999Z",
        "253402300799999999",
        "9999-12-31T23:59:59.999999Z",
      ],
      ["0001-01-01T00:00Z", "-62135596800000000", "0001-01-01T00:00:00Z"],
      ["9223372036854775807", "9223372036854775807", "9223372036854775807"],
    ] as const) {
      expect(stringify(encodeRecordField(at, draft(text)))).toBe(
        `{"Timestamp":${micros}}`,
      );
      expect(decodeRecordField(at, parse(`{"Timestamp":${micros}}`)).text).toBe(
        shown,
      );
    }
    for (const text of [
      "2026-02-30T10:00:00Z",
      "2026-11-23",
      "2026-11-23T24:00:00Z",
      "noon",
    ])
      expect(() => encodeRecordField(at, draft(text))).toThrow();
  });
  test("a fractional-second precision column is edited as its base type", () => {
    const precise = (base: string, check: unknown = null, round?: number) =>
      column("at", { Domain: { name: "d", base, check, round } });
    const slot1 = precise("Time", null, 1);
    expect(stringify(encodeRecordField(slot1, draft("10:15")))).toBe(
      '{"Time":36900000000}',
    );
    expect(decodeRecordField(slot1, parse('{"Time":36900000000}')).text).toBe(
      "10:15:00",
    );
    expect(
      stringify(encodeRecordField(precise("Timestamp", null, 0), draft("5"))),
    ).toBe('{"Timestamp":5}');
    // Any other domain keeps the tagged-value input.
    expect(() => encodeRecordField(precise("Time"), draft("10:15"))).toThrow();
  });
  test("impossible dates and times are refused, never rolled over", () => {
    for (const text of ["2026-02-30", "2025-02-29", "26-1-1", ""])
      expect(() => encodeRecordField(day, draft(text))).toThrow("YYYY-MM-DD");
    expect(() => encodeRecordField(day, draft("0000-01-01"))).toThrow("range");
    for (const text of ["24:00:00", "10:60", "10:15:30.1234567", "noon", ""])
      expect(() => encodeRecordField(slot, draft(text))).toThrow("HH:MM:SS");
  });
  test("intervals are exact tagged values with both parts", () => {
    const value = '{"Interval":{"months":14,"micros":-9007199254740993}}';
    expect(stringify(encodeRecordField(span, draft(value)))).toBe(value);
    for (const bad of [
      '{"Interval":{"months":1}}',
      '{"Interval":{"months":2147483648,"micros":0}}',
      '{"Interval":{"months":1.5,"micros":0}}',
      '{"Date":1}',
    ])
      expect(() => encodeRecordField(span, draft(bad))).toThrow();
  });
});

describe("collection editor markup", () => {
  const render = (props: Partial<Parameters<typeof CollectionForm>[0]> = {}) =>
    renderToStaticMarkup(
      createElement(CollectionForm, {
        table,
        tables: [table],
        catalogEpoch: 1,
        securityEpoch: 1,
        busy: false,
        run: async () => ({}),
        onSaved: () => {},
        onClose: () => {},
        ...props,
      }),
    );
  test("the editor is a labelled modal dialog with a named close button", () => {
    const html = render();
    expect(html).toContain('role="dialog"');
    expect(html).toContain('aria-modal="true"');
    expect(html).toMatch(
      /aria-labelledby="([^"]+)"[\s\S]*<h2[^>]*id="\1"[^>]*>Manage records<\/h2>/,
    );
    expect(html).toContain('aria-label="Close collection editor"');
    expect(html).toContain("Apply reviewed migration");
  });
  test("column flags are named checkboxes that reflect the draft", () => {
    const html = render();
    expect(html).toContain('aria-label="Column definitions"');
    const primary = html.match(
      /<button[^>]*aria-label="Primary key for id"[^>]*>/,
    )?.[0];
    expect(primary).toContain('role="checkbox"');
    expect(primary).toContain('aria-checked="true"');
    expect(
      html.match(/<button[^>]*aria-label="Nullable document"[^>]*>/)?.[0],
    ).toContain('aria-checked="true"');
    // A primary key column can never be made nullable.
    expect(
      html.match(/<button[^>]*aria-label="Nullable id"[^>]*>/)?.[0],
    ).toContain("disabled");
    expect(html).toContain("No unique constraints.");
    expect(html).toContain("No foreign keys.");
  });
  test("inline, the editor is a plain table whose cells open for editing on request", () => {
    const html = render({ inline: true });
    expect(html).not.toContain('role="dialog"');
    expect(html).toContain('aria-label="records schema"');
    // Names and types are text until asked for; each has a named way in.
    expect(html).not.toMatch(/<input[^>]*aria-label="Column name/);
    expect(html).toContain('aria-label="Rename id"');
    expect(html).toContain('aria-label="Change type of id"');
    expect(html).toContain("Add column");
    expect(html).not.toContain("Apply reviewed migration");
    // Constraints, rename and drop live in Settings; foreign keys in Relationships.
    expect(html).not.toContain("Drop this collection");
    expect(html).not.toContain("Foreign keys");
  });
  test("settings hold the rename, unique groups, checks and drop controls", () => {
    const html = render({ inline: true, settingsOpen: true });
    expect(html).toContain("records settings");
    expect(html).toContain("Collection name");
    expect(html).toContain("Unique constraints");
    expect(html).toContain("Drop this collection");
    expect(html).not.toContain("Foreign keys");
  });
  test("a busy editor disables every control and its close button", () => {
    const html = render({ busy: true });
    expect(html).toMatch(/<fieldset disabled=""/);
    expect(
      html.match(/<button[^>]*aria-label="Close collection editor"[^>]*>/)?.[0],
    ).toContain("disabled");
  });
});
