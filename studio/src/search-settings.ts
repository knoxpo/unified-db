/** Pure helpers for the Search tab: an editable draft of one index and how to save it. */
import { parse, stringify } from "lossless-json";

export const RANKING_RULES = [
  {
    id: "Typo",
    label: "Typo",
    hint: "Fewer spelling edits first.",
  },
  {
    id: "Attribute",
    label: "Attribute",
    hint: "A match in a more important searchable attribute first.",
  },
  {
    id: "Proximity",
    label: "Proximity",
    hint: "Query words closer together first.",
  },
  {
    id: "Exactness",
    label: "Exactness",
    hint: "More whole, unedited word matches first.",
  },
  {
    id: "Score",
    label: "Relevance score",
    hint: "Higher BM25 score first. Scores rarely tie, so rules below it seldom apply.",
  },
] as const;
export type RankingRule = (typeof RANKING_RULES)[number]["id"];
export type PrefixMode = "None" | "Last" | "All";

/** One hop along a foreign key: the referenced row, or with `many` the referencing rows. */
export type SearchRelation = {
  alias: string;
  table: string;
  columns: string[];
  many: boolean;
};

export type SearchDraft = {
  name: string;
  /** Indexed text, most important first. A related field is named `alias.column`. */
  fields: { name: string; weight: string }[];
  /** Rows one foreign key away whose text the index also searches. */
  related: SearchRelation[];
  analyzer: string;
  /** One per line. */
  stopWords: string;
  k1: string;
  b: string;
  /** Alternatives are comma separated. */
  synonyms: { word: string; alternatives: string }[];
  facets: {
    field: string;
    kind: "terms" | "histogram";
    size: string;
    interval: string;
    order: "Count" | "Alpha";
  }[];
  typo: {
    enabled: boolean;
    minOne: string;
    minTwo: string;
    disabledFields: string[];
    /** One per line. */
    exemptWords: string;
  };
  prefix: PrefixMode;
  ranking: RankingRule[];
  customRanking: { field: string; descending: boolean }[];
  distinct: string;
  snippets: { field: string; words: string }[];
  defaultLimit: string;
  defaultHighlight: string[];
  /** Order of the hits when a request names none; an empty field means relevance. */
  defaultSort: { field: string; descending: boolean };
};

type Loose = Record<string, any>;
const text = (value: unknown, fallback: string) =>
  value === undefined || value === null ? fallback : String(value);
const lines = (value: string) => [
  ...new Set(
    value
      .split(/\n/)
      .map((line) => line.trim())
      .filter(Boolean),
  ),
];

/** The draft of a stored definition, or of a new index when there is none. */
export function draftFromIndex(index?: unknown): SearchDraft {
  const stored = (index ?? {}) as Loose;
  const settings = (stored.settings ?? {}) as Loose;
  const typo = (settings.typo ?? {}) as Loose;
  const weights = (stored.fields ?? {}) as Loose;
  const order: string[] = (settings.attribute_order ?? []).filter(
    (field: string) => field in weights,
  );
  const names = [
    ...order,
    ...Object.keys(weights)
      .filter((field) => !order.includes(field))
      .sort(),
  ];
  return {
    name: text(stored.name, ""),
    fields: names.map((name) => ({ name, weight: String(weights[name]) })),
    related: Object.entries((stored.related ?? {}) as Loose).map(
      ([alias, relation]) => ({
        alias,
        table: String(relation.table),
        columns: [...(relation.columns ?? [])],
        many: relation.many === true,
      }),
    ),
    analyzer: text(stored.analyzer, "unicode_v1"),
    stopWords: (stored.stop_words ?? []).join("\n"),
    k1: text(stored.k1, "1.2"),
    b: text(stored.b, "0.75"),
    synonyms: Object.entries((stored.synonyms ?? {}) as Loose).map(
      ([word, alternatives]) => ({
        word,
        alternatives: (alternatives as string[]).join(", "),
      }),
    ),
    facets: (settings.facets ?? []).map((facet: Loose) => {
      const histogram =
        facet.kind && typeof facet.kind === "object" && facet.kind.Histogram;
      return {
        field: String(facet.field),
        kind: histogram ? "histogram" : "terms",
        size: text(facet.size, "10"),
        interval: text(histogram?.interval, "10"),
        order: facet.order === "Alpha" ? "Alpha" : "Count",
      };
    }),
    typo: {
      enabled: typo.enabled === true,
      minOne: text(typo.min_len_one, "4"),
      minTwo: text(typo.min_len_two, "8"),
      disabledFields: [...(typo.disabled_fields ?? [])],
      exemptWords: (typo.exempt_words ?? []).join("\n"),
    },
    prefix: ["Last", "All"].includes(settings.prefix)
      ? settings.prefix
      : "None",
    ranking: [...(settings.ranking ?? [])],
    customRanking: (settings.custom_ranking ?? []).map((rank: Loose) => ({
      field: String(rank.field),
      descending: rank.descending === true,
    })),
    distinct: text(settings.distinct, ""),
    snippets: Object.entries((settings.snippets ?? {}) as Loose).map(
      ([field, words]) => ({ field, words: String(words) }),
    ),
    defaultLimit: text(settings.default_limit, ""),
    defaultHighlight: [...(settings.default_highlight ?? [])],
    defaultSort: {
      field: text(settings.default_sort?.field, ""),
      descending: settings.default_sort?.descending === true,
    },
  };
}

function whole(value: string, low: number, high: number, what: string) {
  const number = Number(value);
  if (!/^\d+$/.test(value.trim()) || number < low || number > high)
    throw Error(`${what} must be a whole number from ${low} to ${high}.`);
  return number;
}
/** A decimal kept exactly as typed, so no precision is lost on the way to the engine. */
function exact(value: string, valid: (n: number) => boolean, what: string) {
  const number = Number(value);
  if (value.trim() === "" || !Number.isFinite(number) || !valid(number))
    throw Error(what);
  return parse(value.trim());
}
function once(names: string[], what: string) {
  if (new Set(names).size !== names.length)
    throw Error(`${what} can be listed only once each.`);
}

/**
 * The definition the engine stores, checked against the same bounds the engine enforces
 * so mistakes are reported before anything is sent.
 */
export function indexFromDraft(draft: SearchDraft) {
  const name = draft.name.trim();
  if (!name) throw Error("Name the search index.");
  if (!draft.fields.length)
    throw Error("Select at least one searchable attribute.");
  const indexed = draft.fields.map((field) => field.name);
  const inIndex = (fields: string[], what: string) => {
    if (fields.some((field) => !indexed.includes(field)))
      throw Error(`${what} must be searchable attributes of this index.`);
  };
  const synonyms: Record<string, string[]> = {};
  for (const row of draft.synonyms) {
    const word = row.word.trim();
    const alternatives = row.alternatives
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean);
    if (!word && !alternatives.length) continue;
    if (!word || !alternatives.length || alternatives.length > 16)
      throw Error("Each synonym needs a word and 1 to 16 alternatives.");
    if ([word, ...alternatives].some((item) => /\s/.test(item)))
      throw Error("Synonyms are single words.");
    synonyms[word] = [...new Set([...(synonyms[word] ?? []), ...alternatives])];
  }
  once(
    draft.facets.map((facet) => facet.field),
    "Facet attributes",
  );
  if (draft.facets.length > 16) throw Error("At most 16 facets.");
  const minOne = whole(draft.typo.minOne, 1, 64, "Word length for one typo");
  const minTwo = whole(draft.typo.minTwo, 1, 64, "Word length for two typos");
  if (minOne > minTwo)
    throw Error("Two typos need a word at least as long as one typo does.");
  inIndex(draft.typo.disabledFields, "Attributes with typos disabled");
  const exempt = lines(draft.typo.exemptWords);
  if (exempt.some((word) => /\s/.test(word)))
    throw Error("Words exempt from typo tolerance are single words.");
  once(draft.ranking, "Ranking rules");
  once(
    draft.customRanking.map((rank) => rank.field),
    "Custom ranking attributes",
  );
  if (draft.customRanking.length > 8)
    throw Error("At most 8 custom ranking attributes.");
  once(
    draft.snippets.map((snippet) => snippet.field),
    "Snippet attributes",
  );
  inIndex(
    draft.snippets.map((snippet) => snippet.field),
    "Snippet attributes",
  );
  inIndex(draft.defaultHighlight, "Highlighted attributes");
  for (const relation of draft.related)
    if (!indexed.some((field) => field.startsWith(`${relation.alias}.`)))
      throw Error(`Select at least one text column of ${relation.table}.`);
  return {
    name,
    fields: Object.fromEntries(
      draft.fields.map((field) => [
        field.name,
        exact(
          field.weight,
          (n) => n > 0,
          `Weight of ${field.name} must be a positive number.`,
        ),
      ]),
    ),
    stop_words: lines(draft.stopWords),
    k1: exact(draft.k1, (n) => n > 0, "BM25 k1 must be positive."),
    b: exact(draft.b, (n) => n >= 0 && n <= 1, "BM25 b must be within 0..1."),
    analyzer: draft.analyzer,
    synonyms,
    ...(draft.related.length
      ? {
          related: Object.fromEntries(
            draft.related.map(({ alias, ...relation }) => [alias, relation]),
          ),
        }
      : {}),
    settings: {
      facets: draft.facets.map((facet) => ({
        field: facet.field,
        kind:
          facet.kind === "histogram"
            ? {
                Histogram: {
                  interval: whole(
                    facet.interval,
                    1,
                    Number.MAX_SAFE_INTEGER,
                    `Bucket width of ${facet.field}`,
                  ),
                },
              }
            : "Terms",
        size: whole(facet.size, 1, 1000, `Facet size of ${facet.field}`),
        order: facet.order,
      })),
      typo: {
        enabled: draft.typo.enabled,
        min_len_one: minOne,
        min_len_two: minTwo,
        disabled_fields: draft.typo.disabledFields,
        exempt_words: exempt,
      },
      prefix: draft.prefix,
      ranking: draft.ranking,
      attribute_order: indexed,
      custom_ranking: draft.customRanking,
      distinct: draft.distinct || null,
      snippets: Object.fromEntries(
        draft.snippets.map((snippet) => [
          snippet.field,
          whole(snippet.words, 1, 200, `Snippet length of ${snippet.field}`),
        ]),
      ),
      default_limit: draft.defaultLimit.trim()
        ? whole(draft.defaultLimit, 1, 1000, "Default page size")
        : null,
      default_highlight: draft.defaultHighlight,
      default_sort: draft.defaultSort.field ? draft.defaultSort : null,
    },
  };
}

/** The part of a draft that postings depend on; changing it rebuilds the index. */
function structure(draft: SearchDraft) {
  return stringify({
    fields: [...draft.fields]
      .sort((a, b) => a.name.localeCompare(b.name))
      .map((field) => [field.name, Number(field.weight)]),
    related: [...draft.related].sort((a, b) => a.alias.localeCompare(b.alias)),
    analyzer: draft.analyzer,
    stopWords: lines(draft.stopWords).sort(),
    k1: Number(draft.k1),
    b: Number(draft.b),
    synonyms: draft.synonyms
      .map((row) => [
        row.word.trim(),
        row.alternatives
          .split(",")
          .map((item) => item.trim())
          .filter(Boolean)
          .sort(),
      ])
      .filter(([word]) => word)
      .sort(),
  });
}

export type SaveKind = "create" | "settings" | "rebuild";

/**
 * What saving a draft sends. A change to ranking, facets, typo tolerance, typeahead or
 * display is a settings update that rewrites no index data; a change to the searchable
 * attributes, language or synonyms replaces the index and rebuilds it. Nothing changed:
 * `null`.
 */
export function saveOperation(
  table: string,
  original: unknown | undefined,
  draft: SearchDraft,
): { kind: SaveKind; operation: unknown } | null {
  const index = indexFromDraft(draft);
  if (original === undefined)
    return {
      kind: "create",
      operation: { CreateSearchIndex: { table, index } },
    };
  const before = draftFromIndex(original);
  if (structure(before) !== structure(draft))
    return {
      kind: "rebuild",
      operation: { ReplaceSearchIndex: { table, index } },
    };
  if (stringify(before) === stringify(draft)) return null;
  return {
    kind: "settings",
    operation: {
      UpdateSearchSettings: {
        table,
        index: index.name,
        settings: index.settings,
      },
    },
  };
}

/** Adds a synonym; a two-way one also maps every alternative back to the word. */
export function addSynonym(
  synonyms: SearchDraft["synonyms"],
  word: string,
  alternatives: string,
  twoWay: boolean,
): SearchDraft["synonyms"] {
  const next = [...synonyms, { word: word.trim(), alternatives }];
  if (twoWay)
    for (const alternative of alternatives
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean))
      next.push({ word: alternative, alternatives: word.trim() });
  return next;
}

export function move<T>(items: T[], position: number, by: -1 | 1): T[] {
  const target = position + by;
  if (target < 0 || target >= items.length) return items;
  const next = [...items];
  [next[position], next[target]] = [next[target], next[position]];
  return next;
}

/** Drops a searchable attribute together with every setting that names it. */
export function removeField(draft: SearchDraft, name: string): SearchDraft {
  const fields = draft.fields.filter((field) => field.name !== name);
  return {
    ...draft,
    fields,
    // A relation with no field left is dropped with its last field.
    related: draft.related.filter((relation) =>
      fields.some((field) => field.name.startsWith(`${relation.alias}.`)),
    ),
    typo: {
      ...draft.typo,
      disabledFields: draft.typo.disabledFields.filter(
        (field) => field !== name,
      ),
    },
    snippets: draft.snippets.filter((snippet) => snippet.field !== name),
    defaultHighlight: draft.defaultHighlight.filter((field) => field !== name),
  };
}

/**
 * The draft of an index that does not exist yet: a copy of `from` under a free name, or
 * a new one over the collection's text columns.
 */
export function freshDraft(
  table: string,
  taken: string[],
  textColumns: string[],
  from?: unknown,
): SearchDraft {
  const draft = draftFromIndex(from);
  const base = from
    ? `${draft.name}_copy`
    : `${table.replace(/\W/g, "_")}_search`;
  let name = base;
  for (let n = 2; taken.includes(name); n++) name = `${base}_${n}`;
  return {
    ...draft,
    name,
    fields: from
      ? draft.fields
      : textColumns.map((column) => ({ name: column, weight: "1" })),
  };
}

type Related = {
  name: string;
  columns: { name: string; data_type: unknown }[];
  primary_key: string[];
  foreign_keys?: {
    columns: string[];
    parent_table: string;
    parent_columns: string[];
  }[];
};

/**
 * The relations an index on `table` can read: each of its foreign keys onto another
 * collection's primary key, and each foreign key of another collection onto its own.
 */
export function relationChoices(table: Related, tables: Related[]) {
  const same = (a: string[], b: string[]) => a.join("\0") === b.join("\0");
  const text = (other: Related) =>
    other.columns
      .filter((column) => column.data_type === "Text")
      .map((column) => column.name);
  const choices: (Omit<SearchRelation, "alias"> & {
    alias: string;
    textColumns: string[];
  })[] = [];
  for (const key of table.foreign_keys ?? []) {
    const parent = tables.find((other) => other.name === key.parent_table);
    if (
      parent &&
      parent.name !== table.name &&
      same(key.parent_columns, parent.primary_key)
    )
      choices.push({
        alias: key.columns.join("_").replace(/_id$/, ""),
        table: parent.name,
        columns: key.columns,
        many: false,
        textColumns: text(parent),
      });
  }
  for (const child of tables)
    for (const key of child.foreign_keys ?? [])
      if (
        child.name !== table.name &&
        key.parent_table === table.name &&
        same(key.parent_columns, table.primary_key)
      )
        choices.push({
          alias: child.name.replace(/\W/g, "_"),
          table: child.name,
          columns: key.columns,
          many: true,
          textColumns: text(child),
        });
  // Two relations may suggest one alias, and an alias may not look like an own column.
  const taken = new Set(table.columns.map((column) => column.name));
  for (const choice of choices) {
    let alias = choice.alias;
    for (let n = 2; taken.has(alias); n++) alias = `${choice.alias}_${n}`;
    taken.add((choice.alias = alias));
  }
  return choices.filter((choice) => choice.textColumns.length);
}

/** Adds or removes one related text column, with its relation and every setting naming it. */
export function toggleRelated(
  draft: SearchDraft,
  relation: SearchRelation,
  column: string,
  on: boolean,
): SearchDraft {
  const stored = draft.related.find(
    (item) =>
      item.table === relation.table &&
      item.many === relation.many &&
      item.columns.join("\0") === relation.columns.join("\0"),
  ) ?? {
    alias: relation.alias,
    table: relation.table,
    columns: relation.columns,
    many: relation.many,
  };
  const name = `${stored.alias}.${column}`;
  if (on)
    return {
      ...draft,
      related: draft.related.includes(stored)
        ? draft.related
        : [...draft.related, stored],
      fields: [...draft.fields, { name, weight: "1" }],
    };
  return removeField(draft, name);
}
