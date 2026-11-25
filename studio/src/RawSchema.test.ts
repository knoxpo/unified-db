import { expect, test } from "bun:test";
import { modelLine } from "./RawSchema";

const source = `enum Role {
  ADMIN
}

model Post {
  id Int @id

  @@namespace("blog")
}

model User {
  id Int @id

  @@map("users")
}
`;

test("the raw schema opens at the selected collection's model", () => {
  expect(modelLine(source, "blog.Post")).toBe(4);
  // A mapped collection is found through @@map, not a model of the same name.
  expect(modelLine(source, "users")).toBe(10);
  expect(modelLine(source, "missing")).toBe(0);
});
