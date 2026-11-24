import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { SearchView } from "./SearchView";
import {
  completionTarget,
  excerpt,
  highlightSegments,
  histogramInterval,
  searchRequest,
  smallInteger,
  suggestRequest,
} from "./search-view";

test("highlight ranges count scalar values, not UTF-16 units", () => {
  // "é" is one scalar and "𝒳" is one scalar but two UTF-16 units.
  const text = "café 𝒳 crème noir";
  expect(
    highlightSegments(text, [
      [0, 4],
      [7, 12],
    ]),
  ).toEqual([
    { text: "café", marked: true },
    { text: " 𝒳 ", marked: false },
    { text: "crème", marked: true },
    { text: " noir", marked: false },
  ]);
  expect(
    highlightSegments(text, [])
      .map((s) => s.text)
      .join(""),
  ).toBe(text);
});

test("untrusted ranges are clipped and never duplicate or drop text", () => {
  const text = "abcdef";
  for (const ranges of [
    [
      [4, 2],
      [1, 3],
      [2, 5],
    ],
    [[-3, 2]],
    [[4, 99]],
    [
      [0, 6],
      [0, 6],
    ],
  ] as [number, number][][]) {
    const segments = highlightSegments(text, ranges);
    expect(segments.map((s) => s.text).join("")).toBe(text);
    expect(segments.every((s) => s.text.length > 0)).toBe(true);
  }
  expect(
    highlightSegments(text, [
      [1, 3],
      [2, 5],
    ]),
  ).toEqual([
    { text: "a", marked: false },
    { text: "bc", marked: true },
    { text: "de", marked: true },
    { text: "f", marked: false },
  ]);
});

test("excerpts keep the first match and mark where text was cut", () => {
  const text = `${"x".repeat(300)} needle ${"y".repeat(300)}`;
  const cut = excerpt(highlightSegments(text, [[301, 307]]), 100);
  expect(cut[0]).toEqual({ text: "…", marked: false });
  expect(cut.at(-1)).toEqual({ text: "…", marked: false });
  expect(cut.some((s) => s.marked && s.text === "needle")).toBe(true);
  const kept = cut.filter((s) => s.text !== "…");
  expect(kept.reduce((n, s) => n + s.text.length, 0)).toBe(100);
  const short = highlightSegments("short text", [[0, 5]]);
  expect(excerpt(short)).toBe(short);
});

test("requests carry filters, facets, sort and page in the native shape", () => {
  expect(
    searchRequest({
      table: "docs",
      index: "text",
      query: "cotton~ (twill OR denim)",
      filters: [{ field: "kind", value: { Text: "k1" } }],
      facetFields: ["kind"],
      sort: { field: "id", descending: true },
      offset: 40,
      highlight: ["title"],
    }),
  ).toEqual({
    SearchRequest: {
      table: "docs",
      index: "text",
      query: "cotton~ (twill OR denim)",
      filters: [{ Equals: { field: "kind", value: { Text: "k1" } } }],
      facets: [{ Terms: { field: "kind", size: 10 } }],
      sort: { Field: { field: "id", descending: true } },
      offset: 40,
      limit: 20,
      after: null,
      highlight: ["title"],
      stats: [],
    },
  });
  expect(
    searchRequest({
      table: "docs",
      index: "text",
      query: "x",
      filters: [],
      facetFields: [],
      sort: "score",
      offset: 0,
      highlight: [],
    }).SearchRequest.sort,
  ).toBe("Score");
  // Leaving the order to the index sends none, so its stored default sort applies.
  expect(
    searchRequest({
      table: "docs",
      index: "text",
      query: "x",
      filters: [],
      facetFields: [],
      sort: "default",
      offset: 0,
      highlight: [],
    }).SearchRequest.sort,
  ).toBeNull();
});

test("counts from the database must be small non-negative integers", () => {
  expect(smallInteger("42")).toBe(42);
  expect(smallInteger({ toString: () => "7" })).toBe(7);
  for (const bad of ["-1", "1.5", "abc", "9007199254740993"])
    expect(() => smallInteger(bad)).toThrow();
});

test("only a plain trailing word is offered for completion", () => {
  const fields = ["title", "body"];
  expect(completionTarget("cot", fields)).toEqual({
    head: "",
    prefix: "cot",
    field: null,
  });
  expect(completionTarget('blue (denim OR "indigo ya', fields)).toEqual({
    head: 'blue (denim OR "indigo ',
    prefix: "ya",
    field: null,
  });
  // A field of the index scopes the completion; any other name does not.
  expect(completionTarget("wool title:caf", fields)?.field).toBe("title");
  expect(completionTarget("kind:caf", fields)?.field).toBeNull();
  expect(completionTarget("crè", fields)?.prefix).toBe("crè");
  // Too short, finished, operators, fuzzy distances, boosts and patterns.
  for (const query of [
    "",
    "c",
    "cotton ",
    "cotton AND",
    "cotton~12",
    "cotton^25",
    "cot*",
    "co?",
    'cotton"',
  ])
    expect(completionTarget(query, fields)).toBeNull();
});

test("suggest requests use the native shape", () => {
  expect(
    suggestRequest({ table: "t", index: "i", field: null, prefix: "co" }),
  ).toEqual({
    SearchSuggest: {
      table: "t",
      index: "i",
      field: null,
      prefix: "co",
      limit: 8,
    },
  });
});

test("histograms, summaries and bucket ranges use the native shape", () => {
  const request = searchRequest({
    table: "docs",
    index: "text",
    query: "cotton",
    filters: [
      { field: "kind", value: { Text: "k1" } },
      // A histogram bucket filters its half-open range, never a single value.
      { field: "n", value: { Int: "10" }, upper: { Int: "20" } },
    ],
    facetFields: ["kind"],
    histogram: { field: "n", interval: 10 },
    statFields: ["n", "price"],
    sort: "score",
    offset: 0,
    highlight: [],
  }).SearchRequest;
  expect(request.filters).toEqual([
    { Equals: { field: "kind", value: { Text: "k1" } } },
    {
      Range: {
        field: "n",
        lower: [{ Int: "10" }, true],
        upper: [{ Int: "20" }, false],
      },
    },
  ]);
  expect(request.facets).toEqual([
    { Terms: { field: "kind", size: 10 } },
    { Histogram: { field: "n", interval: 10 } },
  ]);
  expect(request.stats).toEqual(["n", "price"]);
});

test("a histogram width must be a positive whole number", () => {
  expect(histogramInterval("10")).toBe(10);
  expect(histogramInterval(" 86400 ")).toBe(86400);
  for (const text of [
    "",
    "0",
    "-5",
    "1.5",
    "1e3",
    "ten",
    "99999999999999999999",
  ])
    expect(histogramInterval(text)).toBeNull();
});

test("the search form keeps named controls for query, sort, facets and histogram", () => {
  const html = renderToStaticMarkup(
    createElement(SearchView, {
      table: "docs",
      index: "text",
      indexFields: ["title"],
      columns: ["brand", "price"],
      histogramColumns: ["price"],
      defaultFacets: ["brand"],
      execute: async () => null,
      cell: String,
    }),
  );
  expect(html).toContain('aria-label="Search query"');
  expect(html).toMatch(/<button[^>]*type="submit"[^>]*>Search<\/button>/);
  expect(html).toContain('aria-label="Sort"');
  expect(html).toContain('aria-label="Histogram column"');
  // One checkbox per column in each of Count by and Summarize; stored facets start checked.
  const boxes = [...html.matchAll(/<button[^>]*role="checkbox"[^>]*>/g)];
  expect(boxes).toHaveLength(4);
  expect(
    boxes.filter((box) => box[0].includes('aria-checked="true"')),
  ).toHaveLength(1);
  expect(html).toMatch(
    /<label[^>]*data-slot="field-label"[^>]*>Bucket width<\/label>/,
  );
});
