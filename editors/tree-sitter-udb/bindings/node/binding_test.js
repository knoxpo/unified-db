import assert from "node:assert";
import { test } from "node:test";
import Parser from "tree-sitter";
import language from "./index.js";

test("parses a schema and flags a broken one", () => {
  const parser = new Parser();
  parser.setLanguage(language);
  assert.equal(parser.parse("model User { id Int @id }").rootNode.hasError, false);
  assert.equal(parser.parse("model User { id Int @id @@ }").rootNode.hasError, true);
});
