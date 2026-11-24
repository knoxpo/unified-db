import { describe, test, expect } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { parse, stringify } from "lossless-json";
import {
  CopyPanel,
  CopyProgressView,
  copySources,
  copyDestinations,
  copyBeginOperation,
  copyJobOperation,
  type CopyProgress,
} from "./CopyPanel";
import type { NativeTable } from "./CollectionForm";
const tables: NativeTable[] = [
  { name: "volatile", storage: "MemoryOnly", columns: [], primary_key: [] },
  { name: "durable", storage: "Durable", columns: [], primary_key: [] },
];
describe("explicit memory-only export", () => {
  test("source and destination choices respect storage policy", () => {
    expect(copySources(tables).map((t) => t.name)).toEqual(["volatile"]);
    expect(copyDestinations(tables).map((t) => t.name)).toEqual(["durable"]);
    expect(() =>
      copyBeginOperation(tables, "durable", "volatile", "100", true),
    ).toThrow("memory-only source");
  });
  test("export requires explicit confirmation and bounded chunk count", () => {
    expect(() =>
      copyBeginOperation(tables, "volatile", "durable", "100", false),
    ).toThrow("Confirm");
    for (const chunk of ["0", "1001", "-1", "1e2", "01", ""])
      expect(() =>
        copyBeginOperation(tables, "volatile", "durable", chunk, true),
      ).toThrow("1 through 1000");
    for (const chunk of ["1", "1000"])
      expect(
        stringify(
          copyBeginOperation(tables, "volatile", "durable", chunk, true),
        ),
      ).toBe(
        `{"CopyBegin":{"source":"volatile","destination":"durable","chunk_rows":${chunk}}}`,
      );
  });
  test("copy job control retains exact u64 native IDs", () => {
    expect(stringify(copyJobOperation("CopyNext", "9007199254740993"))).toBe(
      '{"CopyNext":{"job":9007199254740993}}',
    );
    expect(
      stringify(copyJobOperation("CopyCancel", "18446744073709551615")),
    ).toBe('{"CopyCancel":{"job":18446744073709551615}}');
    for (const id of ["18446744073709551616", "1e2", "-1", ""])
      expect(() => copyJobOperation("CopyNext", id)).toThrow();
  });
  test("initial controls explain chunk commits and export boundary without automatic work", () => {
    const html = renderToStaticMarkup(
      createElement(CopyPanel, { tables, run: async () => {}, busy: false }),
    );
    for (const text of [
      "Memory-only source",
      "Durable destination",
      "explicitly authorize",
      "Each chunk commits separately",
      "snapshot lease",
      "Commit next chunk",
      "Cancel copy job",
    ])
      expect(html).toContain(text);
    expect(html).toContain("Start copy job");
    expect(html).toContain("disabled");
  });
  test("progress shows compact exact counts and receipts behind closed raw details", () => {
    const progress = parse(
      '{"copied":9007199254740993,"complete":false,"cancelled":false,"receipts":[{"request_id":"chunk-id","sequence":9007199254740995,"durable":true,"digest":[1,2,3]}]}',
    ) as CopyProgress;
    const html = renderToStaticMarkup(
      createElement(CopyProgressView, { progress }),
    );
    expect(html).toContain("9007199254740993 records");
    expect(html).toContain("Sequence 9007199254740995");
    expect(html).toContain("chunk-id");
    expect(html).not.toContain("<details open");
    expect(html.indexOf("digest")).toBeGreaterThan(html.indexOf("</summary>"));
  });
});
describe("copy controls", () => {
  test("export authorization is an unchecked named checkbox and chunk size is a labelled field", () => {
    const html = renderToStaticMarkup(
      createElement(CopyPanel, { tables, run: async () => {}, busy: false }),
    );
    expect(html).toMatch(
      /<label class="cp-confirm"><button[^>]*role="checkbox"[^>]*aria-checked="false"/,
    );
    const label = html.match(
      /<label[^>]*id="([^"]+)"[^>]*for="([^"]+)"[^>]*>Records per chunk/,
    );
    expect(label).not.toBeNull();
    expect(html).toContain(`id="${label![2]}"`);
    expect(html).toMatch(/<input[^>]*inputMode="numeric"[^>]*value="100"/);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Start copy job/);
  });
});
