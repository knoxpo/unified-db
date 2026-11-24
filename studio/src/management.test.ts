import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { hierarchyOperation } from "./HierarchyManager";
import { collectionLogic, logicGroups, ModelPanels } from "./ModelPanels";
import {
  CollectionForm,
  collectionDraft,
  buildCollectionDraft,
} from "./CollectionForm";
import { indexOperation, IndexManager, replaceIndex } from "./IndexManager";
import { Select, selectItems } from "./Select";
const table: any = {
  name: "reports.items",
  namespace: "reports",
  storage: "Durable",
  columns: [
    { name: "id", data_type: "Int", nullable: false },
    { name: "doc", data_type: { Json: { schema: null } }, nullable: true },
  ],
  primary_key: ["id"],
  unique: [],
  foreign_keys: [],
};
test("hierarchy writes require explicit reviewed tokens and retain typed destructive scope", () => {
  expect(
    hierarchyOperation("database", "analytics", { Delete: { cascade: false } }),
  ).toEqual({
    PreviewDatabaseChange: {
      name: "analytics",
      action: { Delete: { cascade: false } },
    },
  });
  expect(
    hierarchyOperation(
      "namespace",
      "reports",
      { Rename: { new_name: "reporting" } },
      "exact-token",
    ),
  ).toEqual({
    ApplyNamespaceChange: {
      name: "reports",
      action: { Rename: { new_name: "reporting" } },
      expected_token: "exact-token",
    },
  });
});
test("collection logic follows typed references/calls and ignores identifier-like literal data", () => {
  const catalog: any = {
    routines: [
      {
        name: "direct",
        body: [{ ForEach: { table: "reports.items", binding: "r", body: [] } }],
      },
      { name: "caller", body: [{ Call: { routine: "direct", args: [] } }] },
      { name: "trigger", body: [{ Return: { Literal: { Text: "x" } } }] },
      {
        name: "unrelated",
        body: [
          {
            Return: {
              Literal: {
                Json: { table: "reports.items", Call: { routine: "direct" } },
              },
            },
          },
        ],
      },
    ],
    triggers: [
      { name: "mine", table: "reports.items", routine: "trigger" },
      { name: "other", table: "other", routine: "unrelated" },
    ],
  };
  const scoped = collectionLogic(catalog, "reports.items")!;
  expect(scoped.routines?.map((r) => r.name)).toEqual([
    "direct",
    "caller",
    "trigger",
  ]);
  expect(scoped.triggers?.map((t) => t.name)).toEqual(["mine"]);
  expect(catalog.routines).toHaveLength(4);
});
test("schema editor uses column, unique and foreign key tables without irrelevant conversion inputs", () => {
  const prior = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: { activeElement: null },
  });
  let html: string;
  try {
    html = renderToStaticMarkup(
      createElement(CollectionForm, {
        table,
        tables: [table],
        catalogEpoch: 1,
        securityEpoch: 1,
        busy: false,
        run: async () => ({}),
        onSaved: () => {},
        onClose: () => {},
      }),
    );
  } finally {
    if (prior) Object.defineProperty(globalThis, "document", prior);
    else Reflect.deleteProperty(globalThis, "document");
  }
  expect(html).toContain("<table");
  for (const label of ["Primary", "Unique", "Nullable"])
    expect(html).toContain(label);
  expect(html).not.toContain(
    "Conversion expression (required when changing type)",
  );
  const draft = collectionDraft(table);
  draft.unique = [["doc"]];
  expect(
    (buildCollectionDraft(draft, table) as any[]).some(
      (value) => value.Constraints?.unique[0][0] === "doc",
    ),
  ).toBe(true);
});
test("index forms preserve explicit key order, validate JSON fields and show a bounded inventory", () => {
  expect(
    indexOperation(
      table,
      "ordered",
      "by_doc",
      ["id", "doc"],
      true,
      "$",
      "Text",
    ),
  ).toEqual({
    CreateIndex: {
      table: "reports.items",
      index: {
        name: "by_doc",
        columns: ["id", "doc"],
        unique: true,
        state: "Ready",
      },
    },
  });
  expect(() =>
    indexOperation(table, "json", "bad", ["id"], false, "$.value", "Text"),
  ).toThrow("JSON column");
  expect(() =>
    indexOperation(
      table,
      "ordered",
      "duplicate",
      ["id", "id"],
      false,
      "$",
      "Text",
    ),
  ).toThrow("existing columns");
  expect(
    indexOperation(table, "json", "doc_path", ["doc"], false, "$.value", "Int"),
  ).toEqual({
    CreateJsonIndex: {
      table: "reports.items",
      index: {
        name: "doc_path",
        field: "doc",
        path: "$.value",
        data_type: "Int",
        state: "Ready",
      },
    },
  });
  const html = renderToStaticMarkup(
    createElement(IndexManager, {
      table,
      run: async () => ({}),
      onRefresh: () => {},
      busy: false,
    }),
  );
  // With no definitions the inventory shows its empty state instead of a blank grid.
  expect(html).toContain("No user-created indexes.");
  // The create and edit form opens in a dialog, not inline under the table.
  expect(html).toContain("Create index");
  expect(html).not.toContain('aria-label="Index key order"');
  expect(html).not.toContain('role="dialog"');
  const listed = renderToStaticMarkup(
    createElement(IndexManager, {
      table: {
        ...table,
        indexes: [{ name: "by_doc", columns: ["id", "doc"], unique: true }],
        search: [{ name: "text_search", fields: { doc: 1 } }],
      },
      run: async () => ({}),
      onRefresh: () => {},
      busy: false,
    }),
  );
  expect(listed).toContain(
    '<table class="data-table" aria-label="Collection indexes">',
  );
  expect(listed).toContain("id → doc");
  expect(listed).toContain('aria-label="Edit index by_doc"');
  expect(listed).toContain('aria-label="Remove index by_doc"');
  // Full-text definitions are edited in the Search tab, so they offer removal only.
  expect(listed).not.toContain('aria-label="Edit index text_search"');
  expect(listed).toContain('aria-label="Remove index text_search"');
});
test("editing an index drops it, creates the new definition and restores the original on failure", async () => {
  const original = {
    kind: "Ordered",
    value: { name: "by_doc", columns: ["doc"], unique: false, state: "Ready" },
  };
  const next = { CreateIndex: { table: "t", index: { name: "by_doc" } } };
  const sent: any[] = [];
  await replaceIndex(async (op) => void sent.push(op), "t", original, next);
  expect(sent).toEqual([{ DropIndex: { table: "t", name: "by_doc" } }, next]);
  sent.length = 0;
  const failing = async (op: any) => {
    sent.push(op);
    if (op === next) throw Error("duplicate key");
  };
  await expect(replaceIndex(failing, "t", original, next)).rejects.toThrow(
    "original index was restored",
  );
  expect(sent[2]).toEqual({
    CreateIndex: { table: "t", index: original.value },
  });
});
test("search filtering preserves exact values and performs no remote work", () => {
  const choices = [
    { value: "reports", label: "Reports" },
    { value: "public", label: "public" },
  ];
  expect(selectItems(choices)).toEqual([
    { value: "reports", label: "Reports", keywords: ["reports"] },
    { value: "public", label: "public", keywords: ["public"] },
  ]);
  expect(choices).toEqual([
    { value: "reports", label: "Reports" },
    { value: "public", label: "public" },
  ]);
});
test("select trigger is named, shows the chosen label, and falls back to the placeholder", () => {
  const options = [
    { value: "default", label: "default (default)" },
    { value: "audit", label: "audit" },
  ];
  const render = (value: string, choices = options) =>
    renderToStaticMarkup(
      createElement(Select, {
        label: "Database",
        value,
        options: choices,
        onChange: () => {},
        placeholder: "Choose database",
        searchable: true,
      }),
    );
  const chosen = render("audit");
  expect(chosen).toContain('aria-label="Database"');
  expect(chosen).toContain('class="select-trigger"');
  expect(chosen).toContain(">audit<");
  expect(chosen).not.toContain("Choose database");
  expect(render("missing")).toContain("Choose database");
  expect(render("audit", [])).toMatch(/<button[^>]*disabled/);
});

test("collection-scoped Logic keeps authoritative categories and excludes unrelated native and trigger definitions", () => {
  const catalog = {
    routines: [
      {
        name: "item_function",
        params: [],
        param_types: [],
        body: [{ ForEach: { table: "reports.items", binding: "r", body: [] } }],
      },
      {
        name: "item_procedure",
        params: [],
        param_types: [],
        body: [{ Call: { routine: "item_function", args: [] } }],
      },
      { name: "item_hook", params: [], param_types: [], body: [] },
      {
        name: "unrelated_native",
        body: [{ Return: { Literal: { Json: { table: "reports.items" } } } }],
      },
    ],
    routine_kinds: {
      item_function: "Function",
      item_procedure: "Procedure",
      item_hook: "Native",
      unrelated_native: "Native",
    },
    triggers: [
      {
        name: "item_trigger",
        table: "reports.items",
        event: "Insert",
        timing: "Before",
        order: 0,
        routine: "item_hook",
      },
      {
        name: "unrelated_trigger",
        table: "other.items",
        event: "Insert",
        timing: "Before",
        order: 0,
        routine: "unrelated_native",
      },
    ],
  };
  const scoped = collectionLogic(catalog, "reports.items")!,
    groups = logicGroups(scoped);
  expect(groups.functions.map((value) => value.name)).toEqual([
    "item_function",
  ]);
  expect(groups.procedures.map((value) => value.name)).toEqual([
    "item_procedure",
  ]);
  expect(groups.native.map((value) => value.name)).toEqual(["item_hook"]);
  expect(groups.triggers.map((value) => value.name)).toEqual(["item_trigger"]);
  // Each kind lists under its own tab.
  const tab = (logicTab: "functions" | "procedures" | "triggers") =>
    renderToStaticMarkup(
      createElement(ModelPanels, {
        workspace: "logic",
        logicTab,
        tables: [table],
        selectedTable: table.name,
        collectionScoped: true,
        catalog,
        run: async () => {},
        busy: false,
        onRefresh: () => {},
      }),
    );
  const html = tab("functions") + tab("procedures") + tab("triggers");
  expect(tab("functions")).toContain("item_function");
  expect(tab("functions")).toContain("item_hook");
  expect(tab("functions")).not.toContain("<code>item_procedure</code>");
  expect(tab("procedures")).toContain("<code>item_procedure</code>");
  expect(tab("triggers")).toContain("<code>item_trigger</code>");
  expect(html).not.toContain("unrelated_native");
  expect(html).not.toContain("unrelated_trigger");
  expect(html).not.toContain("Save routine");
  expect(html).not.toContain("Save trigger");
  expect(catalog.routines).toHaveLength(4);
  expect(catalog.triggers).toHaveLength(2);
});

test("nonadministrator global Logic permits explicit routine calls without exposing management metadata or requiring collections", () => {
  let requests = 0;
  const html = renderToStaticMarkup(
    createElement(ModelPanels, {
      workspace: "logic",
      tables: [],
      catalog: null,
      run: async () => {
        requests++;
      },
      busy: false,
      onRefresh: () => {},
    }),
  );
  expect(html).toContain("Call an authorized routine");
  expect(html).toContain("Typed call arguments");
  expect(html).not.toContain("Add function");
  expect(html).not.toContain("Add procedure");
  expect(html).not.toContain("Add trigger");
  expect(html).not.toContain("Create a collection to use this workspace");
  expect(requests).toBe(0);
});
