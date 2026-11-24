import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { StoragePanel, defaultStorageConnection } from "./StoragePanel";
import {
  RecordForm,
  encodeRecordField,
  decodeRecordField,
  buildRecordOperation,
} from "./RecordForm";
import {
  collectionDraft,
  buildCollectionDraft,
  type NativeTable,
} from "./CollectionForm";
import { stringify } from "lossless-json";
import { recordValues } from "./native";

const table: NativeTable = {
  name: "files",
  storage: "Durable",
  columns: [
    { name: "id", data_type: "Int", nullable: false },
    {
      name: "file",
      data_type: { ObjectStorage: { connection: "s3" } },
      nullable: false,
    },
  ],
  primary_key: ["id"],
};
test("storage settings start with labelled controls and separate field and cleanup tabs", () => {
  const html = renderToStaticMarkup(
    createElement(StoragePanel, {
      tables: [table],
      busy: false,
      run: async () => [],
    }),
  );
  expect(html).toContain("Test connection");
  expect(html).toContain("File fields");
  expect(html).toContain("Cleanup");
  expect(html).toContain("Bucket name");
  expect(html).toContain("Endpoint URL");
  expect(html).toContain("Create connection");
  expect(html).not.toContain("Preview cleanup");
  expect(html).not.toContain("Completed.");
  expect(html).not.toContain('type="password"');
  expect(defaultStorageConnection.enabled).toBe(true);
});
test("file form preserves remote descriptors on unrelated edits and accepts bounded bytes", () => {
  const file = {
    File: {
      Remote: {
        connection: "s3",
        tenant: "tenant",
        key: "immutable",
        sha256: Array(32).fill(0),
        byte_length: 1,
        content_type: "application/octet-stream",
      },
    },
  };
  const draft = decodeRecordField(table.columns[1], file);
  expect(stringify(encodeRecordField(table.columns[1], draft))).toBe(
    JSON.stringify(file),
  );
  expect(
    stringify(
      encodeRecordField(table.columns[1], {
        ...draft,
        text: '{"Bytes":[0,255]}',
      }),
    ),
  ).toBe('{"Bytes":[0,255]}');
  expect(() =>
    encodeRecordField(table.columns[1], { ...draft, text: '{"Bytes":[256]}' }),
  ).toThrow();
  expect(() =>
    encodeRecordField(table.columns[1], {
      ...draft,
      text: JSON.stringify({ Bytes: Array(2 * 1024 * 1024 + 1).fill(0) }),
    }),
  ).toThrow("2 MiB");
  const html = renderToStaticMarkup(
    createElement(RecordForm, {
      table,
      row: { id: { Int: 1 }, file },
      busy: false,
      onSave: async () => {},
      onClose: () => {},
    }),
  );
  expect(html).toContain('type="file"');
  expect(html).toContain("Remote file");
  expect(html).toContain("Download stored file");
  expect(() =>
    buildRecordOperation(
      table,
      { id: decodeRecordField(table.columns[0], { Int: 1 }), file: draft },
      "patch",
      { id: { Int: 1 }, file },
    ),
  ).toThrow("No changed fields");
});
test("collection edits preserve selected storage connection", () => {
  const draft = collectionDraft(table);
  expect(draft.columns[1].advanced).toContain("s3");
  expect(() => buildCollectionDraft(draft, table)).toThrow("no schema changes");
});

test("deferred inline file cells retain exact edit values without substituting empty bytes", () => {
  const cells = [
    { kind: "Int", text: "9007199254740993", raw: '{"Int":9007199254740993}' },
    { kind: "File", text: "2 bytes inline", raw: "", deferred: true },
  ];
  const result = {
    ok: true,
    request_id: "files",
    elapsed_ms: 0,
    kind: "Rows",
    columns: ["id", "file"],
    rows: [cells],
    data_raw:
      '{"columns":["id","file"],"rows":[[{"Int":9007199254740993},{"File":{"Inline":[0,255]}}]],"affected":0}',
  };
  const row = recordValues(result, cells);
  expect(stringify(row)).toBe(
    '{"id":{"Int":9007199254740993},"file":{"File":{"Inline":[0,255]}}}',
  );
  expect(() => recordValues({ ...result, rows: [] }, cells)).toThrow("Reload");
});
test("storage settings tabs, labelled fields and checkboxes keep their contracts", () => {
  const html = renderToStaticMarkup(
    createElement(StoragePanel, {
      tables: [table],
      busy: false,
      run: async () => [],
    }),
  );
  expect(html).toContain('aria-label="Storage settings"');
  for (const name of ["Connections", "File fields", "Cleanup"])
    expect(html).toMatch(new RegExp(`role="tab"[^>]*>${name}<span>`));
  expect(html.match(/aria-selected="true"/g)?.length).toBe(1);
  expect(html.match(/role="tabpanel"/g)?.length).toBe(1);
  const [, control] = html.match(
    /<label[^>]*for="([^"]+)"[^>]*>Bucket name<\/label>/,
  )!;
  expect(html).toContain(`id="${control}"`);
  const [, hint] = html.match(
    /id="([^"]+)"[^>]*>Use an alias configured on the database server/,
  )!;
  expect(html).toContain(`aria-describedby="${hint}"`);
  expect(html.match(/role="checkbox"/g)?.length).toBe(2);
  expect(html).toMatch(/<button[^>]*type="submit"[^>]*>Create connection/);
  expect(html).toContain('aria-label="New connection"');
});
