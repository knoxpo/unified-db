import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { NativeTable } from "./CollectionForm";
import {
  relationshipOperation,
  relationships,
  Relationships,
  removeRelationship,
  type RelationshipDraft,
} from "./RelationshipForm";

const column = (name: string, nullable = false, data_type = "Int") => ({
  name,
  data_type,
  nullable,
});
const tables: NativeTable[] = [
  {
    name: "people",
    storage: "Durable",
    columns: [column("id"), column("email", false, "Text")],
    primary_key: ["id"],
    unique: [["email"]],
  },
  {
    name: "notes",
    storage: "Durable",
    columns: [column("id"), column("owner", true), column("editor")],
    primary_key: ["id"],
    unique: [["editor"]],
    checks: ["kept"],
    foreign_keys: [
      {
        columns: ["editor"],
        parent_table: "people",
        parent_columns: ["id"],
        on_delete: "Cascade",
      },
    ],
  },
  {
    name: "follows",
    storage: "Durable",
    columns: [column("id"), column("src"), column("dst")],
    primary_key: ["id"],
    edge: {
      from_table: "people",
      to_table: "people",
      from_columns: ["src"],
      to_columns: ["dst"],
    },
  },
];
const draft = (patch: Partial<RelationshipDraft>): RelationshipDraft => ({
  kind: "foreign",
  owner: "notes",
  newName: "",
  parent: "people",
  parentColumns: ["id"],
  columns: ["owner"],
  toTable: "",
  toColumns: [],
  onDelete: "SetNull",
  ...patch,
});

test("relationships list incoming and outgoing foreign keys and touching edges", () => {
  expect(
    relationships(tables, "people").map((row) => [row.kind, row.owner]),
  ).toEqual([
    ["Foreign key", "notes"],
    ["Graph edge", "follows"],
  ]);
  expect(relationships(tables, "notes")[0].onDelete).toBe("Cascade");
  expect(relationships(tables, "follows")[0].onDelete).toBe("Restrict");
});
test("a foreign key change keeps every other rule of the collection", () => {
  const added: any = relationshipOperation(tables, draft({}));
  expect(added.change.Constraints).toEqual({
    table: "notes",
    primary_key: ["id"],
    unique: [["editor"]],
    checks: ["kept"],
    foreign_keys: [
      tables[1].foreign_keys![0],
      {
        columns: ["owner"],
        parent_table: "people",
        parent_columns: ["id"],
        on_delete: "SetNull",
      },
    ],
  });
  const edited: any = relationshipOperation(
    tables,
    draft({ columns: ["editor"], onDelete: "Restrict" }),
    0,
  );
  expect(edited.change.Constraints.foreign_keys).toHaveLength(1);
  expect(edited.change.Constraints.foreign_keys[0].on_delete).toBe("Restrict");
  const removed: any = removeRelationship(
    tables,
    relationships(tables, "notes")[0],
  );
  expect(removed.Constraints.foreign_keys).toEqual([]);
  expect(removed.Constraints.unique).toEqual([["editor"]]);
});
test("foreign key drafts reject non-unique targets, type mismatches and impossible set null", () => {
  expect(() =>
    relationshipOperation(tables, draft({ columns: ["editor"] })),
  ).toThrow("nullable");
  expect(() =>
    relationshipOperation(
      tables,
      draft({ parentColumns: ["email"], onDelete: "Restrict" }),
    ),
  ).toThrow("type of people.email");
  expect(() =>
    relationshipOperation(
      tables,
      draft({ parent: "notes", parentColumns: ["owner"] }),
    ),
  ).toThrow("primary key or one of its unique keys");
});
test("graph edges are set on an existing collection, created new, or removed", () => {
  const edge = draft({
    kind: "edge",
    owner: "notes",
    columns: ["editor"],
    toTable: "notes",
    toColumns: ["id"],
    onDelete: "Cascade",
  });
  expect(relationshipOperation(tables, edge)).toEqual({
    change: {
      Edge: {
        table: "notes",
        edge: {
          from_table: "people",
          to_table: "notes",
          from_columns: ["editor"],
          to_columns: ["id"],
          on_delete: "Cascade",
        },
      },
    },
  });
  // Endpoint columns are never null.
  expect(() =>
    relationshipOperation(tables, { ...edge, columns: ["owner"] }),
  ).toThrow("NOT NULL");
  expect(() =>
    relationshipOperation(tables, { ...edge, onDelete: "SetNull" }),
  ).toThrow("never null");
  const created: any = relationshipOperation(tables, {
    ...edge,
    owner: "",
    newName: "wrote",
  });
  expect(created.create.columns.map((c: any) => c.name)).toEqual([
    "id",
    "from_id",
    "to_id",
  ]);
  expect(created.create.edge.from_columns).toEqual(["from_id"]);
  expect(
    removeRelationship(tables, relationships(tables, "follows")[0]),
  ).toEqual({ Edge: { table: "follows", edge: null } });
});
test("the relationship table names its rows' actions for administrators only", () => {
  const props = {
    tables,
    selected: "people",
    catalogEpoch: 1,
    securityEpoch: 1,
    busy: false,
    run: async () => ({}),
    onSaved: () => {},
  };
  const admin = renderToStaticMarkup(
    createElement(Relationships, { ...props, admin: true }),
  );
  expect(admin).toContain('aria-label="Collection relationships"');
  expect(admin).toContain("<code>notes</code>");
  expect(admin).toContain(
    'aria-label="Edit relationship notes (editor) to people (id)"',
  );
  expect(admin).toContain(
    'aria-label="Remove relationship people (src) to people (dst)"',
  );
  const reader = renderToStaticMarkup(
    createElement(Relationships, { ...props, admin: false }),
  );
  expect(reader).not.toContain("Remove relationship");
  expect(reader).not.toContain("New relationship");
  const none = renderToStaticMarkup(
    createElement(Relationships, { ...props, selected: "x", admin: true }),
  );
  expect(none).toContain("No relationships touch this collection.");
});
