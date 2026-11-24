import { Check, ChevronLeft, ChevronRight, Search, X } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { Select } from "./Select";
import { useId, useRef, useState } from "react";
import "./search-view.css";
import {
  completionTarget,
  excerpt,
  highlightSegments,
  histogramInterval,
  SEARCH_PAGE,
  searchRequest,
  smallInteger,
  suggestRequest,
  type SearchFilterChip,
  type SearchHistogram,
  type SearchSortChoice,
} from "./search-view";

type Bucket = { value: unknown; upper?: unknown; count: unknown };
type Stats = {
  field: string;
  count: unknown;
  min: unknown;
  max: unknown;
  sum: unknown;
};
type Facet = { field: string; buckets: Bucket[]; other_values: unknown };
type Hit = {
  key: unknown[];
  row: Record<string, unknown>;
  score: unknown;
  highlights: { field: string; ranges: [unknown, unknown][] }[];
};
type Response = {
  hits: Hit[];
  total: unknown;
  facets: Facet[];
  stats?: Stats[];
};

/** Search screen for one index: query, facet sidebar, highlighted hits and paging. */
export function SearchView({
  table,
  index,
  indexFields,
  columns,
  histogramColumns,
  defaultFacets = [],
  execute,
  cell,
}: {
  table: string;
  index: string;
  /** Text fields of the index; their matches are highlighted. */
  indexFields: string[];
  /** Readable columns offered as facets and sort keys. */
  columns: string[];
  /** Integer and timestamp columns, which can be bucketed by a fixed width. */
  histogramColumns: string[];
  /** Facets counted from the first search on, from the index's stored settings. */
  defaultFacets?: string[];
  execute: (
    operation: unknown,
    independent?: boolean,
    quiet?: boolean,
  ) => Promise<any>;
  cell: (value: unknown) => string;
}) {
  const [query, setQuery] = useState("");
  const [facetFields, setFacetFields] = useState<string[]>(defaultFacets);
  const [filters, setFilters] = useState<SearchFilterChip[]>([]);
  const [statFields, setStatFields] = useState<string[]>([]);
  const [histogramField, setHistogramField] = useState("");
  const [histogramWidth, setHistogramWidth] = useState("10");
  const [sort, setSort] = useState<SearchSortChoice>("default");
  const [offset, setOffset] = useState(0);
  const [response, setResponse] = useState<Response | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [completions, setCompletions] = useState<string[]>([]);
  const completionList = useId();
  const typed = useRef(0);

  /** Offers the query with its last word completed by indexed terms. */
  async function complete(text: string) {
    const turn = ++typed.current;
    const target = completionTarget(text, indexFields);
    let next: string[] = [];
    if (target) {
      try {
        // ponytail: one request per keystroke, no debounce; the engine is local.
        const found: { term: string }[] = await execute(
          suggestRequest({
            table,
            index,
            field: target.field,
            prefix: target.prefix,
          }),
          true,
          true,
        );
        next = found.map(({ term }) => target.head + term);
      } catch {
        // Completion is a convenience; the search itself reports errors.
      }
    }
    if (turn === typed.current) setCompletions(next);
  }

  async function run(
    next: {
      filters?: SearchFilterChip[];
      facetFields?: string[];
      statFields?: string[];
      histogramField?: string;
      histogramWidth?: string;
      sort?: SearchSortChoice;
      offset?: number;
    } = {},
  ) {
    const field = next.histogramField ?? histogramField;
    const width = next.histogramWidth ?? histogramWidth;
    setHistogramField(field);
    setHistogramWidth(width);
    const interval = histogramInterval(width);
    const histogram: SearchHistogram | null =
      field && interval ? { field, interval } : null;
    const state = {
      filters: next.filters ?? filters,
      facetFields: next.facetFields ?? facetFields,
      statFields: next.statFields ?? statFields,
      histogram,
      sort: next.sort ?? sort,
      offset: next.offset ?? 0,
    };
    setFilters(state.filters);
    setFacetFields(state.facetFields);
    setStatFields(state.statFields);
    setSort(state.sort);
    setOffset(state.offset);
    if (!query.trim()) return;
    setBusy(true);
    setError("");
    try {
      setResponse(
        await execute(
          searchRequest({
            table,
            index,
            query,
            highlight: indexFields,
            ...state,
          }),
          true,
        ),
      );
    } catch (failure) {
      setResponse(null);
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  }

  const present = (value: unknown) =>
    value !== null && value !== undefined && value !== "Null";
  /** A value, or the half-open range of a histogram bucket. */
  const chip = (item: { value: unknown; upper?: unknown }) =>
    present(item.upper)
      ? `${cell(item.value)} to ${cell(item.upper)}`
      : cell(item.value);
  const total = response ? smallInteger(response.total) : 0;
  const sortValue =
    typeof sort === "string"
      ? sort
      : `${sort.field}:${sort.descending ? "desc" : "asc"}`;
  return (
    <div className="sv">
      <form
        className="sv-query"
        onSubmit={(event) => {
          event.preventDefault();
          void run();
        }}
      >
        <label className="input-group sv-input">
          <Search size={15} aria-hidden="true" />
          <Input
            aria-label="Search query"
            placeholder='cotton~ (twill OR "blue denim") NOT wool'
            value={query}
            list={completionList}
            autoComplete="off"
            onChange={(event) => {
              setQuery(event.currentTarget.value);
              void complete(event.currentTarget.value);
            }}
          />
          <datalist id={completionList}>
            {completions.map((completion) => (
              <option key={completion} value={completion} />
            ))}
          </datalist>
        </label>
        <Button
          type="submit"
          className="button primary compact"
          disabled={busy || !query.trim()}
        >
          Search
        </Button>
        <span className="sv-sort">
          <span aria-hidden="true">Sort</span>
          <Select
            label="Sort"
            value={sortValue}
            options={[
              { value: "default", label: "Index default" },
              { value: "score", label: "Best match" },
              ...columns.flatMap((column) => [
                { value: `${column}:asc`, label: `${column} ascending` },
                { value: `${column}:desc`, label: `${column} descending` },
              ]),
            ]}
            onChange={(value) => {
              const [field, direction] = value.split(":");
              void run({
                sort:
                  value === "default" || value === "score"
                    ? value
                    : { field, descending: direction === "desc" },
              });
            }}
          />
        </span>
      </form>
      <p className="sv-hint">
        Terms, <code>field:term</code>, <code>"phrases"</code>,{" "}
        <code>prefix*</code>, <code>wild?card</code>, <code>fuzzy~</code>,{" "}
        <code>term^2</code>, <code>AND</code> <code>OR</code> <code>NOT</code>{" "}
        and parentheses.
      </p>
      {error && (
        <p className="mp-error" role="alert">
          {error}
        </p>
      )}
      <div className="sv-body">
        <aside className="sv-facets" aria-label="Facets">
          <fieldset>
            <legend>Count by</legend>
            {columns.map((column) => (
              <label key={column}>
                <Tick
                  checked={facetFields.includes(column)}
                  onChange={(checked) =>
                    void run({
                      facetFields: checked
                        ? [...facetFields, column]
                        : facetFields.filter((field) => field !== column),
                      offset: 0,
                    })
                  }
                />
                {column}
              </label>
            ))}
          </fieldset>
          <fieldset>
            <legend>Summarize</legend>
            {columns.map((column) => (
              <label key={column}>
                <Tick
                  checked={statFields.includes(column)}
                  onChange={(checked) =>
                    void run({
                      statFields: checked
                        ? [...statFields, column]
                        : statFields.filter((field) => field !== column),
                      offset,
                    })
                  }
                />
                {column}
              </label>
            ))}
          </fieldset>
          {histogramColumns.length > 0 && (
            <fieldset>
              <legend>Histogram</legend>
              <Select
                label="Histogram column"
                value={histogramField}
                options={[
                  { value: "", label: "None" },
                  ...histogramColumns.map((column) => ({
                    value: column,
                    label: column,
                  })),
                ]}
                onChange={(field) =>
                  void run({ histogramField: field, offset })
                }
              />
              <Field
                className="sv-width"
                invalid={histogramInterval(histogramWidth) === null}
              >
                <FieldLabel>Bucket width</FieldLabel>
                <Input
                  type="number"
                  min={1}
                  step={1}
                  aria-invalid={histogramInterval(histogramWidth) === null}
                  value={histogramWidth}
                  onChange={(event) =>
                    void run({
                      histogramWidth: event.currentTarget.value,
                      offset,
                    })
                  }
                />
              </Field>
            </fieldset>
          )}
          {filters.length > 0 && (
            <ul className="sv-chips" aria-label="Active filters">
              {filters.map((filter, position) => (
                <li key={`${filter.field}:${chip(filter)}`}>
                  {filter.field}: {chip(filter)}
                  <Button
                    aria-label={`Remove filter ${filter.field} ${chip(filter)}`}
                    onClick={() =>
                      void run({
                        filters: filters.filter((_, i) => i !== position),
                      })
                    }
                  >
                    <X size={12} aria-hidden="true" />
                  </Button>
                </li>
              ))}
            </ul>
          )}
          {response?.stats?.map((stats) => (
            <section key={stats.field} className="sv-facet">
              <h4>{stats.field} summary</h4>
              <dl className="sv-stats">
                <dt>Values</dt>
                <dd>{smallInteger(stats.count)}</dd>
                {present(stats.min) && (
                  <>
                    <dt>Minimum</dt>
                    <dd>{cell(stats.min)}</dd>
                    <dt>Maximum</dt>
                    <dd>{cell(stats.max)}</dd>
                  </>
                )}
                {present(stats.sum) && (
                  <>
                    <dt>Sum</dt>
                    <dd>{cell(stats.sum)}</dd>
                  </>
                )}
              </dl>
            </section>
          ))}
          {response?.facets.map((facet, position) => (
            <section key={`${position}:${facet.field}`} className="sv-facet">
              <h4>
                {facet.field}
                {facet.buckets.some((bucket) => present(bucket.upper)) &&
                  " histogram"}
              </h4>
              {facet.buckets.length === 0 && <p>No values</p>}
              <ul>
                {facet.buckets.map((bucket) => (
                  <li key={chip(bucket)}>
                    <Button
                      disabled={filters.some(
                        (filter) =>
                          filter.field === facet.field &&
                          chip(filter) === chip(bucket),
                      )}
                      onClick={() =>
                        void run({
                          filters: [
                            ...filters.filter(
                              (filter) => filter.field !== facet.field,
                            ),
                            {
                              field: facet.field,
                              value: bucket.value,
                              upper: bucket.upper,
                            },
                          ],
                        })
                      }
                    >
                      <span>{chip(bucket)}</span>
                      <span>{smallInteger(bucket.count)}</span>
                    </Button>
                  </li>
                ))}
              </ul>
              {smallInteger(facet.other_values) > 0 && (
                <p>{smallInteger(facet.other_values)} more values</p>
              )}
            </section>
          ))}
        </aside>
        <section className="sv-results" aria-live="polite">
          {response && (
            <header>
              <strong>
                {total === 0
                  ? "No matches"
                  : `${offset + 1}–${offset + response.hits.length} of ${total}`}
              </strong>
              <span className="sv-pager">
                <Button
                  className="icon bordered"
                  aria-label="Previous page"
                  disabled={busy || offset === 0}
                  onClick={() =>
                    void run({ offset: Math.max(0, offset - SEARCH_PAGE) })
                  }
                >
                  <ChevronLeft size={15} aria-hidden="true" />
                </Button>
                <Button
                  className="icon bordered"
                  aria-label="Next page"
                  disabled={busy || offset + SEARCH_PAGE >= total}
                  onClick={() => void run({ offset: offset + SEARCH_PAGE })}
                >
                  <ChevronRight size={15} aria-hidden="true" />
                </Button>
              </span>
            </header>
          )}
          {!response && !error && (
            <p className="sv-empty">Enter a query to search this index.</p>
          )}
          <ol start={offset + 1}>
            {response?.hits.map((hit) => (
              <li key={cell(hit.key)}>
                <div className="sv-hit-head">
                  <code>{hit.key.map(cell).join(", ")}</code>
                  <span>score {Number(String(hit.score)).toFixed(3)}</span>
                </div>
                {hit.highlights.map((highlight) => {
                  // A related field is searched but not returned: hits hold only own columns.
                  if (!(highlight.field in hit.row))
                    return highlight.ranges.length ? (
                      <p key={highlight.field} className="sv-field">
                        <span>{highlight.field}</span>
                        matched in related data
                      </p>
                    ) : null;
                  const text = cell(hit.row[highlight.field]);
                  const ranges = highlight.ranges.map(
                    ([start, end]) =>
                      [smallInteger(start), smallInteger(end)] as [
                        number,
                        number,
                      ],
                  );
                  return (
                    <p key={highlight.field} className="sv-field">
                      <span>{highlight.field}</span>
                      {excerpt(highlightSegments(text, ranges)).map(
                        (segment, position) =>
                          segment.marked ? (
                            <mark key={position}>{segment.text}</mark>
                          ) : (
                            <span key={position}>{segment.text}</span>
                          ),
                      )}
                    </p>
                  );
                })}
                <dl>
                  {Object.entries(hit.row)
                    .filter(([field]) => !indexFields.includes(field))
                    .slice(0, 8)
                    .map(([field, value]) => (
                      <div key={field}>
                        <dt>{field}</dt>
                        <dd>{cell(value)}</dd>
                      </div>
                    ))}
                </dl>
              </li>
            ))}
          </ol>
        </section>
      </div>
    </div>
  );
}

function Tick({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <Checkbox
      className="ui-checkbox"
      checked={checked}
      onCheckedChange={(next) => onChange(next === true)}
    >
      <CheckboxIndicator>
        <Check size={12} aria-hidden="true" />
      </CheckboxIndicator>
    </Checkbox>
  );
}
