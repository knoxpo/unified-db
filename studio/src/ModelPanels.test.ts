import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { stringify } from "lossless-json";
import {
  ModelPanels,
  ModelResult,
  modelCell,
  modelBatch,
  modelInteger,
  modelKey,
  parseModelJSON,
  routineSourceOperation,
  routineStatement,
  logicGroups,
  triggerSaveOperation,
  type ModelWorkspace,
} from "./ModelPanels";
import type { NativeTable } from "./CollectionForm";
const table: NativeTable = {
  name: "records",
  storage: "Durable",
  columns: [
    { name: "id", data_type: "Int", nullable: false },
    { name: "title", data_type: "Text", nullable: false },
    { name: "document", data_type: { Json: { schema: null } }, nullable: true },
  ],
  primary_key: ["id"],
  search: [
    {
      name: "text_search",
      fields: { title: 1 },
      stop_words: [],
      k1: 1.2,
      b: 0.75,
    },
  ],
};
const render = (workspace: ModelWorkspace, admin = false) =>
  renderToStaticMarkup(
    createElement(ModelPanels, {
      workspace,
      tables: [
        workspace === "key-value" ? { ...table, storage: "MemoryOnly" } : table,
      ],
      catalog: admin ? { routines: [], triggers: [], schemas: {} } : null,
      run: async () => {},
      busy: false,
      onRefresh: () => {},
    }),
  );
describe("model operation builders", () => {
  test("keys, version integers and embedded JSON retain unsafe numeric literals", () => {
    expect(stringify(modelKey('[{"Int":9007199254740993}]'))).toBe(
      '[{"Int":9007199254740993}]',
    );
    expect(stringify(modelInteger("18446744073709551615"))).toBe(
      "18446744073709551615",
    );
    expect(() => modelInteger("18446744073709551616")).toThrow();
    for (const invalid of ["-1", "1e2", "01", ""])
      expect(() => modelInteger(invalid)).toThrow();
    expect(
      stringify(parseModelJSON('{"Json":{"a":9007199254740993,"b":null}}')),
    ).toBe('{"Json":{"a":9007199254740993,"b":null}}');
    expect(() => modelKey("[]")).toThrow();
    expect(() => modelKey('{"Int":1}')).toThrow();
  });
  test("duplicate keys and oversized input are rejected before normalization", () => {
    expect(() => parseModelJSON('{"a":1,"a":2}')).toThrow("Duplicate");
    expect(() => parseModelJSON('"' + "a".repeat(1024 * 1024) + '"')).toThrow(
      "1 MiB",
    );
  });
  test("atomic batch excludes transaction control and unsupported management families", () => {
    const patch = parseModelJSON(
      '{"Patch":{"table":"records","key":[{"Int":9007199254740993}],"changes":{"title":{"Text":"new"}}}}',
    );
    expect(stringify(modelBatch([patch]))).toBe(
      '{"AtomicBatch":{"operations":[{"Patch":{"table":"records","key":[{"Int":9007199254740993}],"changes":{"title":{"Text":"new"}}}}]}}',
    );
    for (const operation of [
      "Commit",
      { Commit: {} },
      { DropIndex: { table: "records", name: "x" } },
      { Insert: {}, Put: {} },
      null,
    ])
      expect(() => modelBatch([operation])).toThrow();
    expect(() => modelBatch([])).toThrow();
    expect(() => modelBatch(Array(1001).fill({ Delete: {} }))).toThrow();
  });
  test("routine builder quotes identifiers and source without rewriting body literals", () => {
    const sql = routineStatement(
      "Function",
      'a"b',
      [{ name: 'p"q', type: "TEXT" }],
      "TEXT",
      "BEGIN RETURN 'table.old'; END",
    );
    expect(sql).toBe(
      'CREATE FUNCTION "a""b"("p""q" TEXT) RETURNS TEXT LANGUAGE CORE_SQL AS \'BEGIN RETURN \'\'table.old\'\'; END\'',
    );
    expect(
      routineStatement("Procedure", "p", [], "ignored", "BEGIN END"),
    ).not.toContain("RETURNS");
    expect(() =>
      routineStatement(
        "Function",
        "x",
        [
          { name: "p", type: "TEXT" },
          { name: "p", type: "INT" },
        ],
        "TEXT",
        "BEGIN END",
      ),
    ).toThrow("unique");
    expect(() =>
      routineStatement("Function", "x", [], "TEXT; DROP TABLE x", "BEGIN END"),
    ).toThrow("supported SQL type");
  });
  test("stale source requires review and preserved source stays byte-for-byte intact", () => {
    for (const language of ["CORE_SQL", "KERNEL_SQL"]) {
      const source = `CREATE FUNCTION original() RETURNS TEXT LANGUAGE ${language} AS 'BEGIN RETURN ''old.field''; END'`;
      expect(() => routineSourceOperation(source, true, false)).toThrow(
        "Review stale source",
      );
      expect(routineSourceOperation(source, true, true)).toEqual({
        Sql: { query: source, params: [] },
      });
      expect(routineSourceOperation(source, false, false)).toEqual({
        Sql: { query: source, params: [] },
      });
    }
  });
});
describe("workspace permission boundaries and usable forms", () => {
  test("receipts render concise status and exact sequence with closed raw inspection", () => {
    const value = parseModelJSON(
      '{"request_id":"save-id","durable":true,"sequence":9007199254740993,"digest":[1,2,3],"incarnation":[4,5,6]}',
    );
    const html = renderToStaticMarkup(createElement(ModelResult, { value }));
    expect(html).toContain("Durable commit");
    expect(html).toContain("save-id");
    expect(html).toContain("9007199254740993");
    expect(html).toContain('<details class="mp-native-result">');
    expect(html).not.toContain("<details open");
    expect(html.indexOf("digest")).toBeGreaterThan(html.indexOf("</summary>"));
  });
  test("records and search hits render useful bounded tables without losing native values", () => {
    const value = parseModelJSON(
      '[{"key":[{"Int":9007199254740993}],"score":1.2,"row":{"id":{"Int":9007199254740993},"title":{"Text":"<script>"},"document":{"Json":null}}}]',
    );
    const html = renderToStaticMarkup(createElement(ModelResult, { value }));
    expect(html).toContain("<table>");
    expect(html).toContain("Score");
    expect(html).toContain("9007199254740993");
    expect(html).not.toContain("<script>");
    expect(html).toContain("&lt;script&gt;");
    expect(modelCell(undefined)).toBe("Missing");
    expect(modelCell("Null")).toBe("SQL NULL");
    expect(modelCell({ Json: null })).toBe("null");
    const bounded = renderToStaticMarkup(
      createElement(ModelResult, {
        value: Array.from({ length: 201 }, (_, id) => ({ id: { Int: id } })),
      }),
    );
    expect(bounded).toContain("previewing 200");
    expect((bounded.match(/<tr>/g) ?? []).length).toBe(201);
  });
  test("administrator schema/index/logic controls stay absent from public catalog", () => {
    expect(render("json")).toContain("Save JSON path");
    expect(render("json")).not.toContain("Register version");
    expect(render("json")).not.toContain("Create path index");
    expect(render("full-text")).toContain("Run search");
    expect(render("full-text")).not.toContain("Create index");
    expect(render("full-text")).not.toContain("Drop selected index");
    expect(render("logic")).toContain("Call routine");
    expect(render("logic")).not.toContain("Save routine");
    expect(render("logic")).not.toContain("Save trigger");
  });
  test("administrator workspaces expose graphical actions and keep Logic editors closed until requested", () => {
    expect(render("json", true)).toContain("Register version");
    expect(render("json", true)).toContain("Create path index");
    expect(render("full-text", true)).toContain("Create index");
    expect(render("full-text", true)).toContain(
      "Rebuild all collection indexes",
    );
    expect(render("logic", true)).toContain("Add function");
    expect(render("logic", true)).toContain("Add procedure");
    expect(render("logic", true)).toContain("Add trigger");
    expect(render("logic", true)).not.toContain("Add parameter");
    expect(render("logic", true)).not.toContain("Save routine");
    expect(render("logic", true)).not.toContain("Save trigger");
  });
  test("KV preserves explicit replace and versioned update distinctions", () => {
    const html = render("key-value");
    for (const action of [
      "Get record",
      "Browse range",
      "Put / replace",
      "Edit fields",
      "Compare-and-set",
      "Delete record",
    ])
      expect(html).toContain(action);
  });
  test("transactions expose reconciliation without automatic replay", () => {
    const html = render("transactions");
    for (const action of [
      "Savepoint",
      "Rollback to savepoint",
      "Commit",
      "Rollback",
      "Cancel transaction",
      "Look up receipt",
      "Add operation",
    ])
      expect(html).toContain(action);
    expect(html).toContain("no query replay");
  });
});

describe("Logic categories and trigger edits", () => {
  test("embedded tabs use the existing collection context without another selector or storage badge", () => {
    for (const workspace of ["logic", "full-text", "json"] as const) {
      let requests = 0;
      const html = renderToStaticMarkup(
        createElement(ModelPanels, {
          workspace,
          embedded: true,
          collectionScoped: workspace === "logic",
          selectedTable: table.name,
          tables: [table],
          catalog: { routines: [], triggers: [] },
          run: async () => {
            requests++;
          },
          busy: false,
          onRefresh: () => {},
        }),
      );
      expect(html).not.toContain('class="mp-toolbar"');
      expect(html).not.toContain('aria-label="Collection"');
      expect(html).not.toContain('class="mp-storage"');
      expect(requests).toBe(0);
    }
    expect(render("key-value")).toContain('class="mp-toolbar"');
    expect(render("key-value")).toContain('aria-label="Collection"');
  });
  test("logic filters have accessible placeholder inputs and grouped prefix icons without visible field titles", () => {
    const html = render("logic", true);
    for (const label of [
      "Find a function or native routine",
      "Find a procedure",
      "Find a trigger",
    ]) {
      expect(html).toContain(`aria-label="${label}"`);
      expect(html).toContain(`placeholder="${label}…"`);
      expect(html).not.toContain(`<span>${label}</span>`);
    }
    expect(
      (html.match(/class="input-group mp-logic-search"/g) ?? []).length,
    ).toBe(3);
    expect((html.match(/class="lucide lucide-search"/g) ?? []).length).toBe(3);
    expect(html).not.toContain('role="dialog"');
  });
  test("authoritative kinds distinguish trigger-returning functions from procedures with the same IR signature", () => {
    const fn = {
      name: "check_item",
      read_only: false,
      return_type: null,
      params: [],
      param_types: [],
      body: [],
    };
    const proc = { ...fn, name: "publish_item" };
    const native = parseModelJSON(
      '{"name":"native_readonly","read_only":true,"return_type":"Int","params":[],"param_types":[],"body":[{"Return":{"Literal":{"Int":9007199254740993}}}]}',
    );
    const catalog = {
      routines: [fn, proc, native],
      routine_kinds: {
        check_item: "Function",
        publish_item: "Procedure",
        native_readonly: "Native",
      },
      routine_sources: {
        native_readonly: "CREATE PROCEDURE not_an_authoritative_classifier()",
      },
    };
    const before = stringify(catalog),
      groups = logicGroups(catalog);
    expect(groups.functions).toEqual([fn]);
    expect(groups.procedures).toEqual([proc]);
    expect(groups.native).toEqual([native]);
    expect(groups.native[0]).toBe(native);
    expect(stringify(catalog)).toBe(before);
  });
  test("missing and future routine kinds remain explicitly unclassified without guessing from source or native return types", () => {
    const routines = [
      { name: "missing", read_only: true, return_type: "Int" },
      { name: "future", read_only: false, return_type: null },
    ];
    const groups = logicGroups({
      routines,
      routine_kinds: { future: "FutureKind" },
      routine_sources: { missing: "CREATE FUNCTION x() RETURNS INTEGER" },
    });
    expect(groups.functions).toEqual([]);
    expect(groups.procedures).toEqual([]);
    expect(groups.native).toEqual(routines);
  });
  test("trigger edits atomically remove and re-register the exact immutable name", () => {
    const trigger = parseModelJSON(
      '{"name":"before_item","table":"reports.items","event":"Update","timing":"Before","order":-2147483648,"routine":"check_item"}',
    );
    expect(stringify(triggerSaveOperation(trigger, "before_item"))).toBe(
      '{"AtomicBatch":{"operations":[{"DropTrigger":{"name":"before_item"}},{"RegisterTrigger":{"name":"before_item","table":"reports.items","event":"Update","timing":"Before","order":-2147483648,"routine":"check_item"}}]}}',
    );
    expect(triggerSaveOperation(trigger)).toEqual({ RegisterTrigger: trigger });
    expect(() =>
      triggerSaveOperation({ ...trigger, name: "renamed" }, "before_item"),
    ).toThrow("immutable");
  });
  test("global Logic lists functions, procedures and unclassified natives even with no collections", () => {
    let requests = 0;
    const html = renderToStaticMarkup(
      createElement(ModelPanels, {
        workspace: "logic",
        tables: [],
        catalog: {
          routines: [
            {
              name: "function_one",
              params: [],
              param_types: [],
              return_type: "Int",
            },
            { name: "procedure_one", params: [], param_types: [] },
            { name: "native_one", params: [], param_types: [] },
          ],
          routine_kinds: {
            function_one: "Function",
            procedure_one: "Procedure",
            native_one: "Native",
          },
          triggers: [],
        },
        run: async () => {
          requests++;
        },
        busy: false,
        onRefresh: () => {},
      }),
    );
    for (const text of [
      "Functions",
      "Procedures",
      "Triggers",
      "function_one",
      "procedure_one",
      "native_one",
      "Unclassified native routines",
      "Add function",
      "Add procedure",
      "Add trigger",
      "Find a procedure",
      "Find a trigger",
    ])
      expect(html).toContain(text);
    expect(html).not.toContain("Create a collection to use this workspace");
    expect(html).not.toContain("Save routine");
    expect(html).not.toContain("Save trigger");
    expect(html).not.toContain("Native routine definition");
    expect(requests).toBe(0);
    const addTrigger = [
      ...html.matchAll(/<button([^>]*)>((?:(?!<\/button>)[\s\S])*)<\/button>/g),
    ].find((match) => match[2].includes("Add trigger"));
    expect(addTrigger?.[1]).toContain("disabled");
  });
});

describe("Memory cache availability", () => {
  test("empty memory workspace excludes durable collections and offers creation without a result panel", () => {
    let requests = 0,
      creates = 0;
    const html = renderToStaticMarkup(
      createElement(ModelPanels, {
        workspace: "key-value",
        tables: [table],
        catalog: {},
        run: async () => {
          requests++;
        },
        busy: false,
        onRefresh: () => {},
        onCreateCollection: () => {
          creates++;
        },
      }),
    );
    expect(html).toContain("Memory cache");
    expect(html).toContain("No memory caches yet");
    expect(html).toContain("Create memory cache");
    expect(html).not.toContain('aria-label="Operation result"');
    expect(html).not.toContain("Get record");
    expect(html).not.toContain('value="records"');
    expect(requests).toBe(0);
    expect(creates).toBe(0);
  });
  test("memory workspace's collection selector never offers durable tables", () => {
    const html = renderToStaticMarkup(
      createElement(ModelPanels, {
        workspace: "key-value",
        tables: [
          table,
          { ...table, name: "sessions_cache", storage: "MemoryOnly" },
        ],
        catalog: {},
        run: async () => {},
        busy: false,
        onRefresh: () => {},
      }),
    );
    expect(html).toContain("sessions_cache");
    expect(html).toContain("Get record");
    expect(html).not.toContain("No memory caches yet");
    expect(html).toContain('aria-label="Operation result"');
    const selector = html.match(
      /<button[^>]*aria-label="Collection"[^>]*>[\s\S]*?<\/button>/,
    )?.[0];
    expect(selector).toContain("sessions_cache");
    expect(selector).not.toContain("records");
  });
});
