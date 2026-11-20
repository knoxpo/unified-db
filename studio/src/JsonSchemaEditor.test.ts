import { expect, test } from "bun:test";
import { graphicalSchema, schemaProperty } from "./JsonSchemaEditor";
import { buildCollectionDraft, collectionDraft } from "./CollectionForm";
test("graphical JSON schemas retain nested object/list structure and never simplify advanced constraints", () => {
  let schema: any = {
    type: "object",
    properties: {
      items: {
        type: "array",
        items: {
          type: "object",
          properties: { id: { type: "integer" } },
          required: ["id"],
          additionalProperties: false,
        },
      },
    },
    additionalProperties: false,
  };
  expect(graphicalSchema(schema)).toBe(true);
  schema = schemaProperty(schema, "__proto__");
  expect(Object.hasOwn(schema.properties, "__proto__")).toBe(true);
  expect(() => schemaProperty(schema, "items")).toThrow("already exists");
  expect(graphicalSchema({ ...schema, minimum: 1 })).toBe(false);
  expect(graphicalSchema({ type: ["null", "string"] })).toBe(false);
  schema.required = ["items"];
  schema = schemaProperty(schema, "items", true);
  expect(schema.required).toEqual([]);
  expect(schema.properties.items).toBeUndefined();
});
test("JSON column definitions remain exact through collection editing", () => {
  const table: any = {
    name: "docs",
    storage: "Durable",
    primary_key: ["id"],
    columns: [
      { name: "id", data_type: "Int", nullable: false },
      {
        name: "doc",
        data_type: {
          Json: {
            schema: {
              type: "object",
              properties: { n: { type: "integer" } },
              additionalProperties: false,
            },
          },
        },
        nullable: true,
      },
    ],
  };
  const draft = collectionDraft(table);
  expect(draft.columns[1].type).toBe("Json");
  expect(() => buildCollectionDraft(draft, table)).toThrow(
    "There are no schema changes",
  );
  const create = collectionDraft();
  create.name = "docs";
  create.columns[0] = {
    ...create.columns[0],
    name: "id",
    primary: true,
    nullable: false,
  };
  create.columns.push({ ...draft.columns[1], original: undefined });
  expect((buildCollectionDraft(create) as any).columns[1].data_type).toEqual(
    table.columns[1].data_type,
  );
});
