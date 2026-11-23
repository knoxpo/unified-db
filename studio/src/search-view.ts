/** Pure helpers for the search screen: request building and highlight rendering data. */

export type TaggedValue = unknown;
/** One value, or with `upper` the half-open range a histogram bucket covers. */
export type SearchFilterChip = {
  field: string;
  value: TaggedValue;
  upper?: TaggedValue;
};
export type SearchHistogram = { field: string; interval: number };

/** A histogram width typed by hand: a positive whole number, or nothing yet. */
export function histogramInterval(text: string): number | null {
  const interval = Number(text);
  return /^\d+$/.test(text.trim()) &&
    Number.isSafeInteger(interval) &&
    interval > 0
    ? interval
    : null;
}
/** `default` leaves the order to the index's stored default sort. */
export type SearchSortChoice =
  | "default"
  | "score"
  | { field: string; descending: boolean };

export const SEARCH_PAGE = 20;
export const SEARCH_ANALYZERS = [
  "unicode_v1",
  "folded_v1",
  "arabic_v1",
  "danish_v1",
  "dutch_v1",
  "english_v1",
  "finnish_v1",
  "french_v1",
  "german_v1",
  "greek_v1",
  "hungarian_v1",
  "italian_v1",
  "norwegian_v1",
  "portuguese_v1",
  "romanian_v1",
  "russian_v1",
  "spanish_v1",
  "swedish_v1",
  "tamil_v1",
  "turkish_v1",
];

/** Exact numbers arrive as lossless objects; counts and offsets are small integers. */
export function smallInteger(value: unknown): number {
  const number = Number(String(value));
  if (!Number.isSafeInteger(number) || number < 0)
    throw Error("Expected a small non-negative integer.");
  return number;
}

export const SUGGESTIONS = 8;

/**
 * The word being typed at the end of a query, if it is one a term can complete: at
 * least two letters or digits, not an operator, and not a fuzzy distance or boost
 * number. `field` is set when the word follows `field:` for a field of the index.
 */
export function completionTarget(
  query: string,
  indexFields: string[],
): { head: string; prefix: string; field: string | null } | null {
  const match = /^(.*?)([\p{L}\p{N}]{2,})$/su.exec(query);
  if (!match) return null;
  const [, head, prefix] = match;
  if (/[~^]$/.test(head) || ["AND", "OR", "NOT"].includes(prefix)) return null;
  const scope = /([\p{L}\p{N}_]+):$/u.exec(head)?.[1];
  return {
    head,
    prefix,
    field: scope && indexFields.includes(scope) ? scope : null,
  };
}

export function suggestRequest(options: {
  table: string;
  index: string;
  field: string | null;
  prefix: string;
}) {
  return { SearchSuggest: { ...options, limit: SUGGESTIONS } };
}

export function searchRequest(options: {
  table: string;
  index: string;
  query: string;
  filters: SearchFilterChip[];
  facetFields: string[];
  histogram?: SearchHistogram | null;
  statFields?: string[];
  sort: SearchSortChoice;
  offset: number;
  highlight: string[];
}) {
  return {
    SearchRequest: {
      table: options.table,
      index: options.index,
      query: options.query,
      filters: options.filters.map(({ field, value, upper }) =>
        upper === undefined || upper === null
          ? { Equals: { field, value } }
          : { Range: { field, lower: [value, true], upper: [upper, false] } },
      ),
      facets: [
        ...options.facetFields.map((field) => ({
          Terms: { field, size: 10 },
        })),
        ...(options.histogram ? [{ Histogram: options.histogram }] : []),
      ],
      sort:
        options.sort === "default"
          ? null
          : options.sort === "score"
            ? "Score"
            : {
                Field: {
                  field: options.sort.field,
                  descending: options.sort.descending,
                },
              },
      offset: options.offset,
      limit: SEARCH_PAGE,
      after: null,
      highlight: options.highlight,
      stats: options.statFields ?? [],
    },
  };
}

export type Segment = { text: string; marked: boolean };

/**
 * Splits text into marked and unmarked runs. Ranges count Unicode scalar values, as the
 * database reports them; out-of-order, overlapping or out-of-bounds ranges are clipped
 * rather than trusted.
 */
export function highlightSegments(
  text: string,
  ranges: [number, number][],
): Segment[] {
  const scalars = Array.from(text);
  const segments: Segment[] = [];
  let position = 0;
  const push = (end: number, marked: boolean) => {
    if (end > position)
      segments.push({ text: scalars.slice(position, end).join(""), marked });
    position = Math.max(position, end);
  };
  for (const [start, end] of [...ranges].sort((a, b) => a[0] - b[0])) {
    const from = Math.min(Math.max(start, position), scalars.length);
    const to = Math.min(Math.max(end, from), scalars.length);
    push(from, false);
    push(to, true);
  }
  push(scalars.length, false);
  return segments;
}

/**
 * Keeps long text readable: the first `limit` scalars around the first match, with
 * ellipses where text was cut. Marks are preserved.
 */
export function excerpt(segments: Segment[], limit = 240): Segment[] {
  const total = segments.reduce((n, s) => n + Array.from(s.text).length, 0);
  if (total <= limit) return segments;
  const firstMark = segments.findIndex((segment) => segment.marked);
  let before = 0;
  for (let i = 0; i < Math.max(firstMark, 0); i++)
    before += Array.from(segments[i].text).length;
  const start = Math.max(0, Math.min(before - 40, total - limit));
  const end = start + limit;
  const out: Segment[] = [];
  if (start > 0) out.push({ text: "…", marked: false });
  let position = 0;
  for (const segment of segments) {
    const scalars = Array.from(segment.text);
    const from = Math.max(start - position, 0);
    const to = Math.min(end - position, scalars.length);
    if (to > from)
      out.push({
        text: scalars.slice(from, to).join(""),
        marked: segment.marked,
      });
    position += scalars.length;
  }
  if (end < total) out.push({ text: "…", marked: false });
  return out;
}
