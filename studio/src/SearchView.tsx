import { ChevronLeft, ChevronRight, Search, X } from "lucide-react";
import { useId, useRef, useState } from "react";
import "./search-view.css";
import {
  completionTarget,
  excerpt,
  highlightSegments,
  SEARCH_PAGE,
  searchRequest,
  smallInteger,
  suggestRequest,
  type SearchFilterChip,
  type SearchSortChoice,
} from "./search-view";

type Bucket = { value: unknown; count: unknown };
type Facet = { field: string; buckets: Bucket[]; other_values: unknown };
type Hit = {
  key: unknown[];
  row: Record<string, unknown>;
  score: unknown;
  highlights: { field: string; ranges: [unknown, unknown][] }[];
};
type Response = { hits: Hit[]; total: unknown; facets: Facet[] };

/** Search screen for one index: query, facet sidebar, highlighted hits and paging. */
export function SearchView({
  table,
  index,
  indexFields,
  columns,
  execute,
  cell,
}: {
  table: string;
  index: string;
  /** Text fields of the index; their matches are highlighted. */
  indexFields: string[];
  /** Readable columns offered as facets and sort keys. */
  columns: string[];
  execute: (
    operation: unknown,
    independent?: boolean,
    quiet?: boolean,
  ) => Promise<any>;
  cell: (value: unknown) => string;
}) {
  const [query, setQuery] = useState("");
  const [facetFields, setFacetFields] = useState<string[]>([]);
  const [filters, setFilters] = useState<SearchFilterChip[]>([]);
  const [sort, setSort] = useState<SearchSortChoice>("score");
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
      sort?: SearchSortChoice;
      offset?: number;
    } = {},
  ) {
    const state = {
      filters: next.filters ?? filters,
      facetFields: next.facetFields ?? facetFields,
      sort: next.sort ?? sort,
      offset: next.offset ?? 0,
    };
    setFilters(state.filters);
    setFacetFields(state.facetFields);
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

  const total = response ? smallInteger(response.total) : 0;
  const sortValue =
    sort === "score"
      ? "score"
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
          <input
            aria-label="Search query"
            placeholder='cotton~ (twill OR "blue denim") NOT wool'
            value={query}
            list={completionList}
            autoComplete="off"
            onChange={(event) => {
              setQuery(event.target.value);
              void complete(event.target.value);
            }}
          />
          <datalist id={completionList}>
            {completions.map((completion) => (
              <option key={completion} value={completion} />
            ))}
          </datalist>
        </label>
        <button
          type="submit"
          className="button primary compact"
          disabled={busy || !query.trim()}
        >
          Search
        </button>
        <label className="sv-sort">
          Sort
          <select
            value={sortValue}
            onChange={(event) => {
              const [field, direction] = event.target.value.split(":");
              void run({
                sort:
                  event.target.value === "score"
                    ? "score"
                    : { field, descending: direction === "desc" },
              });
            }}
          >
            <option value="score">Best match</option>
            {columns.flatMap((column) => [
              <option key={`${column}:asc`} value={`${column}:asc`}>
                {column} ascending
              </option>,
              <option key={`${column}:desc`} value={`${column}:desc`}>
                {column} descending
              </option>,
            ])}
          </select>
        </label>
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
                <input
                  type="checkbox"
                  checked={facetFields.includes(column)}
                  onChange={(event) =>
                    void run({
                      facetFields: event.target.checked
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
          {filters.length > 0 && (
            <ul className="sv-chips" aria-label="Active filters">
              {filters.map((filter, position) => (
                <li key={`${filter.field}:${cell(filter.value)}`}>
                  {filter.field}: {cell(filter.value)}
                  <button
                    type="button"
                    aria-label={`Remove filter ${filter.field} ${cell(filter.value)}`}
                    onClick={() =>
                      void run({
                        filters: filters.filter((_, i) => i !== position),
                      })
                    }
                  >
                    <X size={12} aria-hidden="true" />
                  </button>
                </li>
              ))}
            </ul>
          )}
          {response?.facets.map((facet) => (
            <section key={facet.field} className="sv-facet">
              <h4>{facet.field}</h4>
              {facet.buckets.length === 0 && <p>No values</p>}
              <ul>
                {facet.buckets.map((bucket) => (
                  <li key={cell(bucket.value)}>
                    <button
                      type="button"
                      disabled={filters.some(
                        (filter) =>
                          filter.field === facet.field &&
                          cell(filter.value) === cell(bucket.value),
                      )}
                      onClick={() =>
                        void run({
                          filters: [
                            ...filters.filter(
                              (filter) => filter.field !== facet.field,
                            ),
                            { field: facet.field, value: bucket.value },
                          ],
                        })
                      }
                    >
                      <span>{cell(bucket.value)}</span>
                      <span>{smallInteger(bucket.count)}</span>
                    </button>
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
                <button
                  type="button"
                  className="icon bordered"
                  aria-label="Previous page"
                  disabled={busy || offset === 0}
                  onClick={() =>
                    void run({ offset: Math.max(0, offset - SEARCH_PAGE) })
                  }
                >
                  <ChevronLeft size={15} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  className="icon bordered"
                  aria-label="Next page"
                  disabled={busy || offset + SEARCH_PAGE >= total}
                  onClick={() => void run({ offset: offset + SEARCH_PAGE })}
                >
                  <ChevronRight size={15} aria-hidden="true" />
                </button>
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
