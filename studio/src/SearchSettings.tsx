import { useState, type ReactNode } from "react";
import {
  ArrowDown,
  ArrowUp,
  Copy,
  Plus,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { stringify } from "lossless-json";
import type { NativeTable } from "./CollectionForm";
import { SearchView } from "./SearchView";
import { Dialog } from "./WorkspaceSwitcher";
import { SEARCH_ANALYZERS, suggestRequest } from "./search-view";
import {
  addSynonym,
  draftFromIndex,
  freshDraft,
  indexFromDraft,
  move,
  RANKING_RULES,
  relationChoices,
  removeField,
  saveOperation,
  toggleRelated,
  type PrefixMode,
  type SearchDraft,
} from "./search-settings";
import "./search-settings.css";

type Execute = (
  operation: unknown,
  independent?: boolean,
  quiet?: boolean,
) => Promise<any>;

const SECTIONS = [
  ["searchable", "Attributes"],
  ["related", "Related data"],
  ["facets", "Facets"],
  ["ranking", "Ranking"],
  ["typos", "Typos"],
  ["language", "Language"],
  ["synonyms", "Synonyms"],
  ["typeahead", "Typeahead"],
  ["display", "Display"],
  ["maintenance", "Maintenance"],
] as const;
type Section = (typeof SECTIONS)[number][0];
/** Sections whose changes replace the index and rebuild its data. */
const REBUILDS: Section[] = ["searchable", "related", "language", "synonyms"];

function Reorder({
  label,
  position,
  count,
  onMove,
  onRemove,
}: {
  label: string;
  position: number;
  count: number;
  onMove: (by: -1 | 1) => void;
  onRemove: () => void;
}) {
  return (
    <span className="ss-row-actions">
      <button
        type="button"
        className="icon"
        aria-label={`Move ${label} up`}
        disabled={position === 0}
        onClick={() => onMove(-1)}
      >
        <ArrowUp size={14} />
      </button>
      <button
        type="button"
        className="icon"
        aria-label={`Move ${label} down`}
        disabled={position === count - 1}
        onClick={() => onMove(1)}
      >
        <ArrowDown size={14} />
      </button>
      <button
        type="button"
        className="icon"
        aria-label={`Remove ${label}`}
        onClick={onRemove}
      >
        <X size={14} />
      </button>
    </span>
  );
}

/** A native select that adds the chosen column to a list and resets itself. */
function AddColumn({
  label,
  options,
  onAdd,
}: {
  label: string;
  options: string[];
  onAdd: (column: string) => void;
}) {
  if (!options.length) return null;
  return (
    <label className="ss-add">
      <Plus size={14} aria-hidden="true" />
      <select
        aria-label={label}
        value=""
        onChange={(event) => event.target.value && onAdd(event.target.value)}
      >
        <option value="">{label}…</option>
        {options.map((option) => (
          <option key={option} value={option}>
            {option}
          </option>
        ))}
      </select>
    </label>
  );
}

function Checks({
  legend,
  options,
  value,
  onChange,
}: {
  legend: string;
  options: string[];
  value: string[];
  onChange: (value: string[]) => void;
}) {
  return (
    <fieldset className="ss-checks">
      <legend>{legend}</legend>
      {options.map((option) => (
        <label key={option}>
          <input
            type="checkbox"
            checked={value.includes(option)}
            onChange={(event) =>
              onChange(
                event.target.checked
                  ? [...value, option]
                  : value.filter((item) => item !== option),
              )
            }
          />
          {option}
        </label>
      ))}
    </fieldset>
  );
}

function Labeled({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <label className="ss-field">
      <span>{label}</span>
      {children}
      {hint && <small>{hint}</small>}
    </label>
  );
}

/** The Search tab of a collection: index settings beside a live preview. */
export function SearchSettingsPanel({
  table,
  tables,
  execute,
  busy,
  canManage,
  cell,
}: {
  table: NativeTable;
  /** Every collection of the namespace, for the relations an index can read. */
  tables: NativeTable[];
  execute: Execute;
  busy: boolean;
  canManage: boolean;
  cell: (value: unknown) => string;
}) {
  const indexes = (table.search ?? []) as Array<
    Record<string, any> & { name: string }
  >;
  const [selected, setSelected] = useState(indexes[0]?.name ?? "");
  const [creating, setCreating] = useState(false);
  const [section, setSection] = useState<Section>("searchable");
  const [error, setError] = useState("");
  const [removing, setRemoving] = useState(false);
  const [synonym, setSynonym] = useState({
    word: "",
    alternatives: "",
    twoWay: true,
  });
  const [typed, setTyped] = useState("");
  const [completions, setCompletions] = useState<
    { term: string; documents: unknown }[]
  >([]);
  const original = creating
    ? undefined
    : (indexes.find((index) => index.name === selected) ?? indexes[0]);
  // The draft restarts whenever the stored definition it was made from changes.
  const source = stringify(original) ?? "new";
  const [edited, setEdited] = useState<{
    source: string;
    draft: SearchDraft;
  } | null>(null);
  const draft =
    edited?.source === source ? edited.draft : draftFromIndex(original);
  const change = (patch: Partial<SearchDraft>) =>
    setEdited({ source, draft: { ...draft, ...patch } });

  const columns = table.columns.map((column) => column.name);
  const textColumns = table.columns
    .filter((column) => column.data_type === "Text")
    .map((column) => column.name);
  const histogramColumns = table.columns
    .filter(
      (column) =>
        column.data_type === "Int" || column.data_type === "Timestamp",
    )
    .map((column) => column.name);
  const indexed = draft.fields.map((field) => field.name);
  const relations = relationChoices(table, tables);

  let pending: ReturnType<typeof saveOperation> = null;
  let invalid = "";
  try {
    pending = saveOperation(table.name, original, draft);
  } catch (failure) {
    invalid = failure instanceof Error ? failure.message : String(failure);
  }
  async function attempt(job: () => Promise<unknown>) {
    setError("");
    try {
      await job();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    }
  }
  const save = () =>
    attempt(async () => {
      if (!pending) return;
      const name = indexFromDraft(draft).name;
      await execute(pending.operation);
      setCreating(false);
      setSelected(name);
      setEdited(null);
    });
  async function complete(prefix: string) {
    setTyped(prefix);
    if (!original || prefix.trim().length < 2) return setCompletions([]);
    try {
      setCompletions(
        await execute(
          suggestRequest({
            table: table.name,
            index: original.name,
            field: null,
            prefix: prefix.trim(),
          }),
          true,
          true,
        ),
      );
    } catch {
      setCompletions([]);
    }
  }

  const preview = original && (
    <section className="ss-preview" aria-label="Live preview">
      <h3>Preview</h3>
      <p className="ss-note">
        Searches <code>{original.name}</code> with its saved settings.
      </p>
      <SearchView
        key={`${table.name}:${source}`}
        table={table.name}
        index={original.name}
        indexFields={Object.keys(original.fields ?? {})}
        columns={columns}
        histogramColumns={histogramColumns}
        defaultFacets={draftFromIndex(original)
          .facets.filter((facet) => facet.kind === "terms")
          .map((facet) => facet.field)}
        execute={execute}
        cell={cell}
      />
    </section>
  );
  const editor: Record<Section, ReactNode> = {
    searchable: (
      <>
        <p className="ss-note">
          Text columns the index searches, most important first. Order feeds the
          Attribute ranking rule; weight scales each column&apos;s share of the
          relevance score.
        </p>
        <ol className="ss-list" aria-label="Searchable attributes">
          {draft.fields.map((field, position) => (
            <li key={field.name}>
              <span className="ss-order">{position + 1}</span>
              <code>{field.name}</code>
              <label className="ss-inline">
                Weight
                <input
                  aria-label={`${field.name} weight`}
                  value={field.weight}
                  onChange={(event) =>
                    change({
                      fields: draft.fields.map((item) =>
                        item === field
                          ? { ...item, weight: event.target.value }
                          : item,
                      ),
                    })
                  }
                />
              </label>
              <Reorder
                label={field.name}
                position={position}
                count={draft.fields.length}
                onMove={(by) =>
                  change({ fields: move(draft.fields, position, by) })
                }
                onRemove={() => change(removeField(draft, field.name))}
              />
            </li>
          ))}
        </ol>
        <AddColumn
          label="Add text column"
          options={textColumns.filter((column) => !indexed.includes(column))}
          onAdd={(name) =>
            change({ fields: [...draft.fields, { name, weight: "1" }] })
          }
        />
      </>
    ),
    related: (
      <>
        <p className="ss-note">
          Text from rows one relationship away, searched as if it were this
          collection&apos;s own. It stays current: a write to either collection
          updates the index in the same commit. Results still return only this
          collection&apos;s rows.
        </p>
        {relations.length === 0 && (
          <p className="mp-empty">
            No relationship of this collection reaches a text column. Add a
            foreign key in the Relationships tab first.
          </p>
        )}
        {relations.map((relation) => {
          const stored = draft.related.find(
            (item) =>
              item.table === relation.table &&
              item.many === relation.many &&
              item.columns.join() === relation.columns.join(),
          );
          const alias = stored?.alias ?? relation.alias;
          return (
            <fieldset
              className="ss-checks ss-relation"
              key={`${relation.table}:${relation.columns.join()}:${relation.many}`}
            >
              <legend>
                {relation.many ? "Has many " : "Belongs to "}
                <code>{relation.table}</code> via{" "}
                <code>
                  {relation.many ? `${relation.table}.` : ""}
                  {relation.columns.join(", ")}
                </code>
              </legend>
              {relation.textColumns.map((column) => (
                <label key={column}>
                  <input
                    type="checkbox"
                    checked={indexed.includes(`${alias}.${column}`)}
                    onChange={(event) =>
                      change(
                        toggleRelated(
                          draft,
                          relation,
                          column,
                          event.target.checked,
                        ),
                      )
                    }
                  />
                  <code>
                    {alias}.{column}
                  </code>
                </label>
              ))}
              {relation.many && (
                <small>
                  Needs an ordered index on the referencing column. A record
                  with more than 256 related rows refuses the write that adds
                  one.
                </small>
              )}
            </fieldset>
          );
        })}
        <p className="ss-note">
          Selected fields join the Attributes list, where order and weight are
          set. Searching them needs read access to the related collection.
        </p>
      </>
    ),
    facets: (
      <>
        <p className="ss-note">
          Columns counted beside results so people can narrow a search. Stored
          facets are returned when a request asks for the configured ones.
        </p>
        <ul className="ss-list" aria-label="Facets">
          {draft.facets.map((facet, position) => {
            const edit = (patch: Partial<typeof facet>) =>
              change({
                facets: draft.facets.map((item) =>
                  item === facet ? { ...item, ...patch } : item,
                ),
              });
            return (
              <li key={facet.field}>
                <code>{facet.field}</code>
                {histogramColumns.includes(facet.field) && (
                  <select
                    aria-label={`${facet.field} facet kind`}
                    value={facet.kind}
                    onChange={(event) =>
                      edit({ kind: event.target.value as typeof facet.kind })
                    }
                  >
                    <option value="terms">Values</option>
                    <option value="histogram">Histogram</option>
                  </select>
                )}
                {facet.kind === "histogram" ? (
                  <label className="ss-inline">
                    Bucket width
                    <input
                      aria-label={`${facet.field} bucket width`}
                      value={facet.interval}
                      onChange={(event) =>
                        edit({ interval: event.target.value })
                      }
                    />
                  </label>
                ) : (
                  <>
                    <label className="ss-inline">
                      Show
                      <input
                        aria-label={`${facet.field} facet size`}
                        value={facet.size}
                        onChange={(event) => edit({ size: event.target.value })}
                      />
                    </label>
                    <select
                      aria-label={`${facet.field} facet order`}
                      value={facet.order}
                      onChange={(event) =>
                        edit({
                          order: event.target.value as typeof facet.order,
                        })
                      }
                    >
                      <option value="Count">Most frequent first</option>
                      <option value="Alpha">By value</option>
                    </select>
                  </>
                )}
                <Reorder
                  label={`${facet.field} facet`}
                  position={position}
                  count={draft.facets.length}
                  onMove={(by) =>
                    change({ facets: move(draft.facets, position, by) })
                  }
                  onRemove={() =>
                    change({
                      facets: draft.facets.filter((item) => item !== facet),
                    })
                  }
                />
              </li>
            );
          })}
        </ul>
        <AddColumn
          label="Add facet"
          options={columns.filter(
            (column) => !draft.facets.some((facet) => facet.field === column),
          )}
          onAdd={(field) =>
            change({
              facets: [
                ...draft.facets,
                {
                  field,
                  kind: "terms",
                  size: "10",
                  interval: "10",
                  order: "Count",
                },
              ],
            })
          }
        />
      </>
    ),
    ranking: (
      <>
        <p className="ss-note">
          Results are ordered by each rule in turn; a later rule only breaks
          ties left by the ones above it. With no rule, the relevance score
          alone decides. The primary key settles what is still tied.
        </p>
        <ol className="ss-list" aria-label="Ranking rules">
          {draft.ranking.map((id, position) => {
            const rule = RANKING_RULES.find((rule) => rule.id === id);
            return (
              <li key={id}>
                <span className="ss-order">{position + 1}</span>
                <span className="ss-rule">
                  <strong>{rule?.label ?? id}</strong>
                  <small>{rule?.hint}</small>
                </span>
                <Reorder
                  label={`${rule?.label ?? id} rule`}
                  position={position}
                  count={draft.ranking.length}
                  onMove={(by) =>
                    change({ ranking: move(draft.ranking, position, by) })
                  }
                  onRemove={() =>
                    change({
                      ranking: draft.ranking.filter((item) => item !== id),
                    })
                  }
                />
              </li>
            );
          })}
        </ol>
        <div className="ss-chips">
          {RANKING_RULES.filter((rule) => !draft.ranking.includes(rule.id)).map(
            (rule) => (
              <button
                type="button"
                key={rule.id}
                title={rule.hint}
                onClick={() => change({ ranking: [...draft.ranking, rule.id] })}
              >
                <Plus size={12} aria-hidden="true" />
                {rule.label}
              </button>
            ),
          )}
        </div>
        <h4>Custom ranking</h4>
        <p className="ss-note">
          Business columns, such as popularity or date, applied after the rules
          above. Rows without a value come last.
        </p>
        <ol className="ss-list" aria-label="Custom ranking">
          {draft.customRanking.map((rank, position) => (
            <li key={rank.field}>
              <span className="ss-order">{position + 1}</span>
              <code>{rank.field}</code>
              <select
                aria-label={`${rank.field} direction`}
                value={rank.descending ? "desc" : "asc"}
                onChange={(event) =>
                  change({
                    customRanking: draft.customRanking.map((item) =>
                      item === rank
                        ? { ...item, descending: event.target.value === "desc" }
                        : item,
                    ),
                  })
                }
              >
                <option value="desc">Highest first</option>
                <option value="asc">Lowest first</option>
              </select>
              <Reorder
                label={`${rank.field} ranking`}
                position={position}
                count={draft.customRanking.length}
                onMove={(by) =>
                  change({
                    customRanking: move(draft.customRanking, position, by),
                  })
                }
                onRemove={() =>
                  change({
                    customRanking: draft.customRanking.filter(
                      (item) => item !== rank,
                    ),
                  })
                }
              />
            </li>
          ))}
        </ol>
        <AddColumn
          label="Add ranking column"
          options={columns.filter(
            (column) =>
              !draft.customRanking.some((rank) => rank.field === column),
          )}
          onAdd={(field) =>
            change({
              customRanking: [
                ...draft.customRanking,
                { field, descending: true },
              ],
            })
          }
        />
        <h4>Default sort</h4>
        <Labeled
          label="Order results by"
          hint="Used when a request names no order. A request can still ask for relevance or another column."
        >
          <select
            aria-label="Default sort"
            value={
              draft.defaultSort.field
                ? `${draft.defaultSort.field}:${draft.defaultSort.descending ? "desc" : "asc"}`
                : ""
            }
            onChange={(event) => {
              const [field, direction] = event.target.value.split(":");
              change({
                defaultSort: {
                  field: field ?? "",
                  descending: direction === "desc",
                },
              });
            }}
          >
            <option value="">Relevance and the rules above</option>
            {columns.flatMap((column) => [
              <option key={`${column}:asc`} value={`${column}:asc`}>
                {column} ascending
              </option>,
              <option key={`${column}:desc`} value={`${column}:desc`}>
                {column} descending
              </option>,
            ])}
          </select>
        </Labeled>
        <h4>Distinct</h4>
        <Labeled
          label="Keep one result per value of"
          hint="Only the best-ranked row of each value is returned. Facet counts still describe every matching row."
        >
          <select
            value={draft.distinct}
            onChange={(event) => change({ distinct: event.target.value })}
          >
            <option value="">Off</option>
            {columns.map((column) => (
              <option key={column} value={column}>
                {column}
              </option>
            ))}
          </select>
        </Labeled>
      </>
    ),
    typos: (
      <>
        <label className="ss-switch">
          <input
            type="checkbox"
            checked={draft.typo.enabled}
            onChange={(event) =>
              change({ typo: { ...draft.typo, enabled: event.target.checked } })
            }
          />
          Match words with spelling mistakes
        </label>
        <p className="ss-note">
          Applies to plain words. Phrases, <code>NOT</code> terms and words
          written with <code>*</code>, <code>?</code> or <code>~</code> keep
          their own meaning; <code>word~0</code> keeps one word exact. A
          tolerant word reads the whole term dictionary of each attribute.
        </p>
        <div className="ss-pair">
          <Labeled label="Word length for 1 typo">
            <input
              inputMode="numeric"
              value={draft.typo.minOne}
              onChange={(event) =>
                change({ typo: { ...draft.typo, minOne: event.target.value } })
              }
            />
          </Labeled>
          <Labeled label="Word length for 2 typos">
            <input
              inputMode="numeric"
              value={draft.typo.minTwo}
              onChange={(event) =>
                change({ typo: { ...draft.typo, minTwo: event.target.value } })
              }
            />
          </Labeled>
        </div>
        <Checks
          legend="Attributes that must match exactly"
          options={indexed}
          value={draft.typo.disabledFields}
          onChange={(disabledFields) =>
            change({ typo: { ...draft.typo, disabledFields } })
          }
        />
        <Labeled
          label="Words that must match exactly (one per line)"
          hint="Brand names and codes are common choices."
        >
          <textarea
            rows={3}
            spellCheck={false}
            value={draft.typo.exemptWords}
            onChange={(event) =>
              change({
                typo: { ...draft.typo, exemptWords: event.target.value },
              })
            }
          />
        </Labeled>
      </>
    ),
    language: (
      <>
        <Labeled
          label="Analyzer"
          hint="unicode_v1 splits words and lowercases; folded_v1 also strips accents; language analyzers also stem, so plural and singular forms match."
        >
          <select
            value={draft.analyzer}
            onChange={(event) => change({ analyzer: event.target.value })}
          >
            {SEARCH_ANALYZERS.map((analyzer) => (
              <option key={analyzer} value={analyzer}>
                {analyzer}
              </option>
            ))}
          </select>
        </Labeled>
        <Labeled
          label="Stop words (one per line)"
          hint="Ignored when indexing and searching. There is no built-in list per language."
        >
          <textarea
            rows={4}
            spellCheck={false}
            value={draft.stopWords}
            onChange={(event) => change({ stopWords: event.target.value })}
          />
        </Labeled>
        <details className="ss-advanced">
          <summary>Relevance score tuning</summary>
          <div className="ss-pair">
            <Labeled label="BM25 k1" hint="How much repeats of a word add.">
              <input
                value={draft.k1}
                onChange={(event) => change({ k1: event.target.value })}
              />
            </Labeled>
            <Labeled label="BM25 b" hint="How much long texts are discounted.">
              <input
                value={draft.b}
                onChange={(event) => change({ b: event.target.value })}
              />
            </Labeled>
          </div>
        </details>
      </>
    ),
    synonyms: (
      <>
        <p className="ss-note">
          A searched word also matches its alternatives. Synonyms are single
          words; a two-way synonym is stored as one entry in each direction.
        </p>
        <table className="ss-table">
          <thead>
            <tr>
              <th>Word</th>
              <th>Also matches</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {draft.synonyms.map((row, position) => {
              const edit = (patch: Partial<typeof row>) =>
                change({
                  synonyms: draft.synonyms.map((item, at) =>
                    at === position ? { ...item, ...patch } : item,
                  ),
                });
              return (
                <tr key={position}>
                  <td>
                    <input
                      aria-label={`Synonym word ${position + 1}`}
                      value={row.word}
                      onChange={(event) => edit({ word: event.target.value })}
                    />
                  </td>
                  <td>
                    <input
                      aria-label={`Alternatives of ${row.word || "word"}`}
                      value={row.alternatives}
                      onChange={(event) =>
                        edit({ alternatives: event.target.value })
                      }
                    />
                  </td>
                  <td>
                    <button
                      type="button"
                      className="icon"
                      aria-label={`Remove synonym ${row.word}`}
                      onClick={() =>
                        change({
                          synonyms: draft.synonyms.filter(
                            (_, at) => at !== position,
                          ),
                        })
                      }
                    >
                      <X size={14} />
                    </button>
                  </td>
                </tr>
              );
            })}
            <tr>
              <td>
                <input
                  aria-label="New synonym word"
                  placeholder="sofa"
                  value={synonym.word}
                  onChange={(event) =>
                    setSynonym({ ...synonym, word: event.target.value })
                  }
                />
              </td>
              <td>
                <input
                  aria-label="New synonym alternatives"
                  placeholder="couch, settee"
                  value={synonym.alternatives}
                  onChange={(event) =>
                    setSynonym({ ...synonym, alternatives: event.target.value })
                  }
                />
              </td>
              <td>
                <button
                  type="button"
                  className="button compact"
                  disabled={
                    !synonym.word.trim() || !synonym.alternatives.trim()
                  }
                  onClick={() => {
                    change({
                      synonyms: addSynonym(
                        draft.synonyms,
                        synonym.word,
                        synonym.alternatives,
                        synonym.twoWay,
                      ),
                    });
                    setSynonym({ ...synonym, word: "", alternatives: "" });
                  }}
                >
                  Add
                </button>
              </td>
            </tr>
          </tbody>
        </table>
        <label className="ss-switch">
          <input
            type="checkbox"
            checked={synonym.twoWay}
            onChange={(event) =>
              setSynonym({ ...synonym, twoWay: event.target.checked })
            }
          />
          Add as two-way
        </label>
      </>
    ),
    typeahead: (
      <>
        <fieldset className="ss-checks">
          <legend>Match the start of a word</legend>
          {(
            [
              ["None", "Off: only whole words match"],
              ["Last", "Last word: the word still being typed"],
              ["All", "All words"],
            ] as [PrefixMode, string][]
          ).map(([mode, label]) => (
            <label key={mode}>
              <input
                type="radio"
                name="ss-prefix"
                checked={draft.prefix === mode}
                onChange={() => change({ prefix: mode })}
              />
              {label}
            </label>
          ))}
        </fieldset>
        <p className="ss-note">
          With “Last word”, <code>blue den</code> finds <em>blue denim</em>{" "}
          while a trailing space ends the word. Applies to plain words only.
        </p>
        <h4>Term completions</h4>
        <Labeled
          label="Try a prefix"
          hint="Indexed terms that complete it, with the rows that hold each."
        >
          <input
            value={typed}
            placeholder="co"
            disabled={!original}
            onChange={(event) => void complete(event.target.value)}
          />
        </Labeled>
        <ul className="ss-chips" aria-label="Completions">
          {completions.map((completion) => (
            <li key={completion.term}>
              {completion.term}
              <small>{String(completion.documents)}</small>
            </li>
          ))}
        </ul>
      </>
    ),
    display: (
      <>
        <Labeled
          label="Default page size"
          hint="Used when a request does not say how many results it wants. Empty: every request must say."
        >
          <input
            inputMode="numeric"
            placeholder="none"
            value={draft.defaultLimit}
            onChange={(event) => change({ defaultLimit: event.target.value })}
          />
        </Labeled>
        <Checks
          legend="Highlight matches in"
          options={indexed}
          value={draft.defaultHighlight}
          onChange={(defaultHighlight) => change({ defaultHighlight })}
        />
        <h4>Snippets</h4>
        <p className="ss-note">
          For long text, return the run of words that holds the most matches.
        </p>
        <ul className="ss-list" aria-label="Snippets">
          {draft.snippets.map((snippet) => (
            <li key={snippet.field}>
              <code>{snippet.field}</code>
              <label className="ss-inline">
                Words
                <input
                  aria-label={`${snippet.field} snippet words`}
                  value={snippet.words}
                  onChange={(event) =>
                    change({
                      snippets: draft.snippets.map((item) =>
                        item === snippet
                          ? { ...item, words: event.target.value }
                          : item,
                      ),
                    })
                  }
                />
              </label>
              <span className="ss-row-actions">
                <button
                  type="button"
                  className="icon"
                  aria-label={`Remove ${snippet.field} snippet`}
                  onClick={() =>
                    change({
                      snippets: draft.snippets.filter(
                        (item) => item !== snippet,
                      ),
                    })
                  }
                >
                  <X size={14} />
                </button>
              </span>
            </li>
          ))}
        </ul>
        <AddColumn
          label="Add snippet"
          options={indexed.filter(
            (field) =>
              !draft.snippets.some((snippet) => snippet.field === field),
          )}
          onAdd={(field) =>
            change({ snippets: [...draft.snippets, { field, words: "30" }] })
          }
        />
      </>
    ),
    maintenance: (
      <>
        <p className="ss-note">
          Rebuilding re-derives every index of this collection from its rows.
        </p>
        <div className="mp-actions">
          <button
            type="button"
            className="button compact"
            disabled={busy}
            onClick={() =>
              void attempt(() =>
                execute({ RebuildIndexes: { table: table.name } }),
              )
            }
          >
            Rebuild all collection indexes
          </button>
        </div>
      </>
    ),
  };

  const names = indexes.map((index) => index.name);
  const start = (from?: unknown) => {
    setCreating(true);
    setEdited({
      source: "new",
      draft: freshDraft(table.name, names, textColumns, from),
    });
    setSection("searchable");
    setError("");
  };
  const list = (
    <aside className="ss-indices" aria-label="Search indices">
      <header>
        <strong>Indices</strong>
        <span>{indexes.length}</span>
        {canManage && (
          <button
            type="button"
            className="icon bordered"
            aria-label="New index"
            title="New index"
            disabled={busy || !!edited}
            onClick={() => start()}
          >
            <Plus size={14} />
          </button>
        )}
      </header>
      <ul>
        {creating && (
          <li>
            <button type="button" className="active" aria-current="true">
              <strong>{draft.name || "New index"}</strong>
              <small>Not saved yet</small>
            </button>
          </li>
        )}
        {indexes.map((index) => {
          const stored = draftFromIndex(index);
          const active = !creating && index.name === original?.name;
          return (
            <li key={index.name}>
              <button
                type="button"
                className={active ? "active" : ""}
                aria-current={active}
                disabled={!active && !!edited}
                title={!active && edited ? "Save or discard changes first" : ""}
                onClick={() => {
                  setSelected(index.name);
                  setCreating(false);
                  setError("");
                }}
              >
                <strong>{index.name}</strong>
                <small>
                  {stored.fields.length} attribute
                  {stored.fields.length === 1 ? "" : "s"} ·{" "}
                  {stored.defaultSort.field
                    ? `${stored.defaultSort.field} ${stored.defaultSort.descending ? "↓" : "↑"}`
                    : "relevance"}
                </small>
              </button>
            </li>
          );
        })}
      </ul>
    </aside>
  );
  if (!original && !creating)
    return (
      <div className="ss">
        {list}
        <section className="ss-empty">
          <Search size={30} aria-hidden="true" />
          <h3>No search indices yet</h3>
          <p>
            An index makes this collection&apos;s text searchable, with its own
            attributes, ranking, facets and typo tolerance. A collection can
            hold several, each ordered differently.
          </p>
          {canManage && (
            <button
              type="button"
              className="button primary compact"
              disabled={busy}
              onClick={() => start()}
            >
              <Plus size={14} aria-hidden="true" />
              Create index
            </button>
          )}
        </section>
      </div>
    );
  if (!canManage)
    return (
      <div className="ss">
        {list}
        <div className="ss-work">
          <div className="ss-panes">{preview}</div>
        </div>
      </div>
    );

  const title = SECTIONS.find(([id]) => id === section)?.[1];
  return (
    <div className="ss">
      {list}
      <div className="ss-work">
        <header className="ss-bar">
          {creating ? (
            <input
              className="ss-name"
              aria-label="Index name"
              placeholder="products_search"
              value={draft.name}
              onChange={(event) => change({ name: event.target.value })}
            />
          ) : (
            <strong className="ss-name">{original?.name}</strong>
          )}
          <span className="ss-status" role="status">
            {pending?.kind === "rebuild" &&
              "Unsaved · saving rebuilds this index"}
            {pending?.kind === "settings" && "Unsaved · applies instantly"}
            {pending?.kind === "create" && "New index"}
            {!pending && !invalid && "Saved"}
            {invalid && !pending && edited ? invalid : ""}
          </span>
          {original && (
            <>
              <button
                type="button"
                className="icon bordered"
                aria-label={`Duplicate ${original.name}`}
                title="Duplicate, to order the same data differently"
                disabled={busy || !!edited}
                onClick={() => start(original)}
              >
                <Copy size={14} />
              </button>
              <button
                type="button"
                className="icon bordered"
                aria-label={`Delete ${original.name}`}
                title="Delete index"
                disabled={busy}
                onClick={() => setRemoving(true)}
              >
                <Trash2 size={14} />
              </button>
            </>
          )}
          <button
            type="button"
            className="button compact"
            disabled={busy || !edited}
            onClick={() => {
              setEdited(null);
              setCreating(false);
            }}
          >
            Discard
          </button>
          <button
            type="button"
            className="button primary compact"
            disabled={busy || !pending}
            onClick={() => void save()}
          >
            {pending?.kind === "create"
              ? "Create index"
              : pending?.kind === "rebuild"
                ? "Save and rebuild"
                : "Save"}
          </button>
        </header>
        {error && (
          <p className="mp-error" role="alert">
            {error}
          </p>
        )}
        <nav className="ss-tabs" role="tablist" aria-label="Search settings">
          {SECTIONS.map(([id, label]) => (
            <button
              type="button"
              key={id}
              role="tab"
              aria-selected={section === id}
              className={section === id ? "active" : ""}
              title={
                REBUILDS.includes(id) ? "Changes here rebuild the index" : ""
              }
              onClick={() => setSection(id)}
            >
              {label}
            </button>
          ))}
        </nav>
        <div className="ss-panes">
          <section className="ss-editor" role="tabpanel" aria-label={title}>
            <h3>{title}</h3>
            {editor[section]}
          </section>
          {preview || (
            <section className="ss-preview" aria-label="Preview">
              <h3>Preview</h3>
              <p className="ss-note">Create the index to search it here.</p>
            </section>
          )}
        </div>
      </div>
      {removing && original && (
        <Dialog
          title={`Delete ${original.name}?`}
          busy={busy}
          onClose={() => setRemoving(false)}
          className="im-dialog"
          closeLabel="Close delete dialog"
        >
          <div className="im-create">
            <fieldset>
              <p>
                Removes the index with its settings and synonyms. Rows of{" "}
                {table.name} are not changed.
              </p>
            </fieldset>
            <footer>
              <span />
              <span className="im-actions">
                <button
                  type="button"
                  className="button compact"
                  onClick={() => setRemoving(false)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="button compact danger"
                  disabled={busy}
                  onClick={() =>
                    void attempt(async () => {
                      setRemoving(false);
                      setEdited(null);
                      await execute({
                        DropIndex: { table: table.name, name: original.name },
                      });
                    })
                  }
                >
                  Delete index
                </button>
              </span>
            </footer>
          </div>
        </Dialog>
      )}
    </div>
  );
}
