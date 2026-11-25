import { expect, test } from "bun:test";
import { schemaCompletions } from "./schema-language";

const labels = (source: string, explicit = false) =>
  schemaCompletions(source, source.length, explicit)?.options.map(
    (option) => option.label,
  );
const model = "enum Role {\n  ADMIN\n}\n\nmodel User {\n  id Int @id\n";

test("top level offers block keywords only", () => {
  expect(labels("mo")).toEqual(["model", "enum", "type"]);
  expect(labels("model Us")).toBeUndefined();
});
test("a field's type offers scalars and every declared name", () => {
  const types = labels(`${model}  role R`)!;
  expect(types).toContain("Text");
  expect(types).toContain("Role");
  expect(types).toContain("User");
});
test("field names are free text and comments complete nothing", () => {
  expect(labels(`${model}  ro`)).toBeUndefined();
  expect(labels(`${model}  // Te`)).toBeUndefined();
});
test("@ and @@ offer field and model attributes, replacing the prefix", () => {
  const source = `${model}  email Text @un`;
  const field = schemaCompletions(source, source.length)!;
  expect(field.from).toBe(source.length - 3);
  expect(field.options.map((option) => option.label)).toContain("@unique");
  expect(labels(`${model}  @@`)).toContain("@@index([");
  expect(labels(`${model}  @@`)).not.toContain("@unique");
});
test("inside an attribute's parentheses, arguments and values are offered", () => {
  expect(labels(`${model}  a User @relation(fi`)).toContain("fields:");
  expect(
    labels(`${model}  a User @relation(fields: [x], onDelete: C`),
  ).toContain("Cascade");
});
test("nothing pops up without a typed prefix unless asked", () => {
  expect(labels(`${model}  role `)).toBeUndefined();
  expect(labels(`${model}  role `, true)).toContain("Int");
});
