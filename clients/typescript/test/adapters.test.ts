// The driver-free pieces the adapters rely on: PostgreSQL array text and parameter inlining.
import assert from "node:assert/strict";
import { test } from "node:test";
import { inlineParameters, parseArray } from "../runtime/postgres.ts";

test("array text reads back as nested arrays, quotes and NULL included", () => {
  assert.deepEqual(parseArray("{}"), []);
  assert.deepEqual(parseArray("{1,2}"), ["1", "2"]);
  assert.deepEqual(parseArray('{"a b","c\\"d","e\\\\f",NULL,"NULL"}'), ["a b", 'c"d', "e\\f", null, "NULL"]);
  assert.deepEqual(parseArray("{{1,2},{3,4}}"), [["1", "2"], ["3", "4"]]);
  assert.deepEqual(parseArray("[0:1]={7,8}"), ["7", "8"]);
  for (const bad of ["", "{1,2", "{1,2}x", '{"open}']) {
    assert.throws(() => parseArray(bad), { code: "Protocol" }, bad);
  }
});

test("parameters become escape-string literals only where they are placeholders", () => {
  assert.equal(inlineParameters("SELECT $1, $2", ["it's", null]), "SELECT E'it''s', NULL");
  // $10 is the tenth, not the first followed by 0.
  const ten = Array.from({ length: 10 }, (_, i) => String(i + 1));
  assert.equal(inlineParameters("SELECT $10, $1", ten), "SELECT E'10', E'1'");
  // Strings, quoted names, comments and dollar quotes are left as written.
  const kept = `SELECT '$1', "a$1", $f$ $1 $f$, $$ $1 $$ -- $1\n/* $1 */ , $1`;
  assert.equal(inlineParameters(kept, ["x"]), kept.replace(/, \$1$/, ", E'x'"));
  // Backslashes and quotes are both doubled, so neither can end the literal early, whatever
  // standard_conforming_strings is.
  assert.equal(inlineParameters("SELECT $1", ["a\\'; DROP TABLE t; --"]), "SELECT E'a\\\\''; DROP TABLE t; --'");
  assert.throws(() => inlineParameters("SELECT $2", ["x"]), { code: "Invalid" });
});

const url = process.env.UDB_PG_URL;
test("an inlined literal reads back as the exact text, either way strings are read", { skip: !url && "set UDB_PG_URL" }, async () => {
  const { nodePostgres } = await import("../adapters/node-postgres.ts");
  const db = await nodePostgres(url!);
  try {
    const tricky = "a\\b'c\\'; --\n\t\\x41 é";
    for (const setting of ["on", "off"]) {
      await db.query(`SET standard_conforming_strings = ${setting}`, []);
      const { rows } = await db.query(inlineParameters("SELECT $1::text", [tricky]), []);
      assert.equal(rows[0][0], tricky, setting);
    }
  } finally {
    await db.close();
  }
});
