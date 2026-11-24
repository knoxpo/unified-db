import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { RecordForm, type RecordTable } from "./RecordForm";

const table: RecordTable = {
  name: "people",
  columns: [
    { name: "id", data_type: "Int", nullable: false },
    { name: "name", data_type: "Text", nullable: true },
    { name: "active", data_type: "Bool", nullable: false },
    { name: "doc", data_type: "Json", nullable: false },
  ],
  primary_key: ["id"],
};

test("record form is a titled modal dialog whose controls keep their names", () => {
  const html = renderToStaticMarkup(
    createElement(RecordForm, {
      table,
      busy: false,
      onSave: async () => {},
      onClose: () => {},
    }),
  );
  expect(html).toContain('role="dialog"');
  expect(html).toContain('aria-modal="true"');
  const title = html.match(/aria-labelledby="([^"]+)"/)?.[1];
  expect(title).toBeTruthy();
  expect(html).toContain(`id="${title}">Create record</h2>`);
  expect(html).toContain('aria-label="Close record form"');
  expect(html).toContain('aria-label="id value"');
  expect(html).toContain('aria-label="doc value"');
  expect(html).toMatch(/<textarea[^>]*aria-label="doc value"/);
  expect(html).toMatch(
    /role="checkbox"[^>]*aria-label="name SQL NULL"|aria-label="name SQL NULL"[^>]*role="checkbox"/,
  );
  expect(html).not.toContain('aria-label="id SQL NULL"');
  expect(html).toMatch(/type="submit"[^>]*>.*Save record/);
  expect(html).not.toContain("record-form-overlay");
});

test("a busy record form disables every way to close or save it", () => {
  const html = renderToStaticMarkup(
    createElement(RecordForm, {
      table,
      busy: true,
      onSave: async () => {},
      onClose: () => {},
    }),
  );
  expect(html).toMatch(/aria-label="Close record form"[^>]*disabled=""/);
  expect(html).toMatch(/disabled=""[^>]*>Cancel</);
  expect(html).toMatch(/type="submit"[^>]*disabled=""/);
});
