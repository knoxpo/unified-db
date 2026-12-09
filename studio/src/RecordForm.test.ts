import { expect, test } from "bun:test";
import { changedValues, type RecordField } from "./RecordForm";

const field = (name: string, key = false): RecordField => ({
  name,
  data_type: "text",
  nullable: true,
  key,
});
const draft = (text: string, touched = true, isNull = false) => ({
  text,
  touched,
  isNull,
});

test("a new record sends only what was set, so defaults stay defaults", () => {
  expect(
    changedValues([field("id", true), field("name"), field("note")], {
      id: draft("", false),
      name: draft("Ada"),
      note: draft("", true, true),
    }),
  ).toEqual({ name: "Ada", note: null });
});

test("an edit sends only fields that differ and never the key", () => {
  const row = { id: "1", name: "Ada", note: null, empty: "" };
  expect(
    changedValues(
      [field("id", true), field("name"), field("note"), field("empty")],
      {
        id: draft("2"),
        name: draft("Ada"),
        note: draft("now set"),
        empty: draft("", true, true),
      },
      row,
    ),
  ).toEqual({ note: "now set", empty: null });
});
