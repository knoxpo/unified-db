import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { parse, stringify } from "lossless-json";
import {
  addSynonym,
  draftFromIndex,
  freshDraft,
  indexFromDraft,
  move,
  relationChoices,
  removeField,
  saveOperation,
  toggleRelated,
} from "./search-settings";
import { SearchSettingsPanel } from "./SearchSettings";

/** A stored definition as Studio receives it: numbers are lossless objects. */
const stored = parse(`{
  "name": "text",
  "fields": {"title": 2.5, "body": 1},
  "stop_words": ["the"],
  "k1": 1.2,
  "b": 0.75,
  "analyzer": "english_v1",
  "synonyms": {"sofa": ["couch", "settee"]},
  "settings": {
    "facets": [
      {"field": "brand", "kind": "Terms", "size": 5, "order": "Alpha"},
      {"field": "price", "kind": {"Histogram": {"interval": 50}}, "size": 10, "order": "Count"}
    ],
    "typo": {"enabled": true, "min_len_one": 4, "min_len_two": 8,
             "disabled_fields": ["body"], "exempt_words": ["ikea"]},
    "prefix": "Last",
    "ranking": ["Typo", "Attribute", "Score"],
    "attribute_order": ["title", "body"],
    "custom_ranking": [{"field": "sales", "descending": true}],
    "distinct": "brand",
    "snippets": {"body": 30},
    "default_limit": 20,
    "default_highlight": ["title"],
    "default_sort": {"field": "sales", "descending": true}
  }
}`);
const json = (value: unknown) => parse(stringify(value) ?? "null");

describe("search settings draft", () => {
  test("a stored definition survives the round trip through a draft unchanged", () => {
    expect(stringify(indexFromDraft(draftFromIndex(stored)))).toBe(
      stringify(stored),
    );
    // In particular the synonyms the old editor dropped on every save.
    expect(indexFromDraft(draftFromIndex(stored)).synonyms).toEqual({
      sofa: ["couch", "settee"],
    });
  });
  test("a definition written before settings existed opens with the engine defaults", () => {
    const draft = draftFromIndex(
      json({
        name: "old",
        fields: { title: 1 },
        stop_words: [],
        k1: 1.2,
        b: 0.75,
      }),
    );
    expect(draft.analyzer).toBe("unicode_v1");
    expect(draft.typo).toEqual({
      enabled: false,
      minOne: "4",
      minTwo: "8",
      disabledFields: [],
      exemptWords: "",
    });
    expect(draft.prefix).toBe("None");
    expect(draft.ranking).toEqual([]);
    expect(
      saveOperation("docs", json(indexFromDraft(draft)), draft),
    ).toBeNull();
  });
  test("settings changes update in place; structural changes rebuild; no change sends nothing", () => {
    const draft = draftFromIndex(stored);
    expect(saveOperation("docs", stored, draft)).toBeNull();
    for (const settingsOnly of [
      { ranking: ["Score" as const] },
      { prefix: "All" as const },
      { distinct: "" },
      { typo: { ...draft.typo, enabled: false } },
      { facets: [] },
      { defaultLimit: "" },
      // Order of the searchable attributes is a ranking setting, not index data.
      { fields: move(draft.fields, 0, 1) },
    ]) {
      const saved = saveOperation("docs", stored, {
        ...draft,
        ...settingsOnly,
      });
      expect(saved?.kind).toBe("settings");
      const operation = saved?.operation as any;
      expect(operation.UpdateSearchSettings.table).toBe("docs");
      expect(operation.UpdateSearchSettings.index).toBe("text");
    }
    for (const structural of [
      { analyzer: "folded_v1" },
      { stopWords: "the\na" },
      { k1: "1.5" },
      removeField(draft, "body"),
      { fields: [{ ...draft.fields[0], weight: "3" }, draft.fields[1]] },
      { synonyms: [] },
    ]) {
      const saved = saveOperation("docs", stored, { ...draft, ...structural });
      expect(saved?.kind).toBe("rebuild");
      // A rebuild carries the whole definition, settings and synonyms included.
      const index = (saved?.operation as any).ReplaceSearchIndex.index;
      expect(index.settings.distinct).toBe("brand");
      if (!("synonyms" in structural))
        expect(index.synonyms).toEqual({ sofa: ["couch", "settee"] });
    }
    const created = saveOperation("docs", undefined, { ...draft, name: "new" });
    expect(created?.kind).toBe("create");
    expect((created?.operation as any).CreateSearchIndex.index.name).toBe(
      "new",
    );
  });
  test("exact decimals reach the engine as typed", () => {
    const draft = draftFromIndex(stored);
    draft.fields[0].weight = "1.0000000000000000001";
    expect(stringify(indexFromDraft(draft).fields)).toContain(
      "1.0000000000000000001",
    );
  });
  test("bounds the engine enforces are reported before anything is sent", () => {
    const draft = draftFromIndex(stored);
    const invalid: Partial<typeof draft>[] = [
      { name: " " },
      { fields: [] },
      { fields: [{ name: "title", weight: "0" }] },
      { k1: "0" },
      { b: "1.5" },
      { typo: { ...draft.typo, minOne: "0" } },
      { typo: { ...draft.typo, minOne: "9" } },
      { typo: { ...draft.typo, minTwo: "65" } },
      { typo: { ...draft.typo, disabledFields: ["brand"] } },
      { typo: { ...draft.typo, exemptWords: "two words" } },
      { facets: [{ ...draft.facets[0], size: "0" }] },
      { facets: [{ ...draft.facets[0], size: "1001" }] },
      { facets: [draft.facets[0], draft.facets[0]] },
      { facets: [{ ...draft.facets[1], interval: "0" }] },
      { ranking: ["Typo", "Typo"] },
      { customRanking: [draft.customRanking[0], draft.customRanking[0]] },
      { snippets: [{ field: "body", words: "201" }] },
      { snippets: [{ field: "brand", words: "10" }] },
      { defaultLimit: "1001" },
      { defaultHighlight: ["brand"] },
      { synonyms: [{ word: "sofa", alternatives: "" }] },
      { synonyms: [{ word: "sofa", alternatives: "day bed" }] },
    ];
    for (const patch of invalid)
      expect(() => indexFromDraft({ ...draft, ...patch })).toThrow();
    // Removing a searchable attribute that settings still name is caught as well.
    expect(() =>
      indexFromDraft({ ...draft, fields: [draft.fields[0]] }),
    ).toThrow("searchable attributes");
  });
  test("a two-way synonym is one entry in each direction, merged with existing ones", () => {
    const synonyms = addSynonym(
      [{ word: "sofa", alternatives: "couch" }],
      " sofa ",
      "settee, divan",
      true,
    );
    const draft = { ...draftFromIndex(stored), synonyms };
    expect(indexFromDraft(draft).synonyms).toEqual({
      sofa: ["couch", "settee", "divan"],
      settee: ["sofa"],
      divan: ["sofa"],
    });
    expect(
      addSynonym([], "sofa", "couch", false).map((row) => row.word),
    ).toEqual(["sofa"]);
  });
  test("moving keeps every item and ignores moves past either end", () => {
    expect(move(["a", "b", "c"], 0, 1)).toEqual(["b", "a", "c"]);
    expect(move(["a", "b", "c"], 2, 1)).toEqual(["a", "b", "c"]);
    expect(move(["a", "b", "c"], 0, -1)).toEqual(["a", "b", "c"]);
  });
  test("a duplicate keeps every setting under a free name and saves as a new index", () => {
    const copy = freshDraft("notes", ["text", "text_copy"], ["title"], stored);
    expect(copy.name).toBe("text_copy_2");
    expect({ ...copy, name: "text" }).toEqual(draftFromIndex(stored));
    expect(saveOperation("notes", undefined, copy)?.kind).toBe("create");
    // Changing only the order of an existing index rewrites no index data.
    const resorted = {
      ...draftFromIndex(stored),
      defaultSort: { field: "", descending: false },
    };
    const saved = saveOperation("notes", stored, resorted);
    expect(saved?.kind).toBe("settings");
    expect(indexFromDraft(resorted).settings.default_sort).toBeNull();
  });
  test("related fields round-trip, rebuild on change and leave with their relation", () => {
    const people = {
      name: "people",
      columns: [
        { name: "id", data_type: "Int" },
        { name: "name", data_type: "Text" },
      ],
      primary_key: ["id"],
    };
    const notes = {
      name: "notes",
      columns: [
        { name: "id", data_type: "Int" },
        { name: "author_id", data_type: "Int" },
        { name: "body", data_type: "Text" },
      ],
      primary_key: ["id"],
      foreign_keys: [
        {
          columns: ["author_id"],
          parent_table: "people",
          parent_columns: ["id"],
        },
      ],
    };
    // One foreign key is a to-one relation from its owner and a to-many one from its target.
    const [author] = relationChoices(notes, [people, notes]);
    expect(author).toMatchObject({
      alias: "author",
      table: "people",
      many: false,
      textColumns: ["name"],
    });
    expect(relationChoices(people, [people, notes])[0]).toMatchObject({
      alias: "notes",
      table: "notes",
      columns: ["author_id"],
      many: true,
      textColumns: ["body"],
    });
    const base = draftFromIndex(stored);
    const draft = toggleRelated(base, author, "name", true);
    const index = indexFromDraft(draft);
    expect(json(index.related)).toEqual({
      author: { table: "people", columns: ["author_id"], many: false },
    });
    expect(Object.keys(index.fields)).toContain("author.name");
    expect(draftFromIndex(json(index))).toEqual(draft);
    expect(saveOperation("notes", stored, draft)?.kind).toBe("rebuild");
    expect(toggleRelated(draft, author, "name", false)).toEqual(base);
    expect(removeField(draft, "author.name").related).toEqual([]);
  });
  test("a new index starts over the text columns under a valid free name", () => {
    const draft = freshDraft("shop.notes", [], ["title", "body"]);
    expect(draft.name).toBe("shop_notes_search");
    expect(draft.fields.map((field) => field.name)).toEqual(["title", "body"]);
  });
});

describe("search settings panel markup", () => {
  const table: any = {
    name: "docs",
    columns: [
      { name: "id", data_type: "Int" },
      { name: "title", data_type: "Text" },
    ],
    primary_key: ["id"],
    search: [json(stored)],
  };
  const render = (canManage: boolean) =>
    renderToStaticMarkup(
      createElement(SearchSettingsPanel, {
        table,
        tables: [table],
        execute: async () => null,
        busy: false,
        canManage,
        cell: String,
      }),
    );

  test("sections are named tabs with exactly one selected and a labelled panel", () => {
    const html = render(true);
    expect(html).toContain('role="tablist"');
    expect(html).toContain('aria-label="Search settings"');
    const tabs = [...html.matchAll(/<button[^>]*role="tab"[^>]*>([^<]*)</g)];
    expect(tabs.map((tab) => tab[1])).toEqual([
      "Attributes",
      "Related data",
      "Facets",
      "Ranking",
      "Typos",
      "Language",
      "Synonyms",
      "Typeahead",
      "Display",
      "Maintenance",
    ]);
    expect(
      tabs.filter((tab) => tab[0].includes('aria-selected="true"')),
    ).toHaveLength(1);
    expect(html).toMatch(
      /role="tabpanel"[^>]*aria-label="Attributes"|aria-label="Attributes"[^>]*role="tabpanel"/,
    );
    // Rebuilding sections still warn before anything is changed.
    expect(html).toContain('title="Changes here rebuild the index"');
  });

  test("row controls keep their accessible names and the delete confirm stays closed", () => {
    const html = render(true);
    for (const name of [
      "title weight",
      "Move title up",
      "Move title down",
      "Remove title",
      "Duplicate text",
      "Delete text",
      "New index",
    ])
      expect(html).toContain(`aria-label="${name}"`);
    // The weight input is connected to its visible label.
    expect(html).toMatch(
      /<label[^>]*data-slot="field-label"[^>]*>Weight<\/label>/,
    );
    expect(html).not.toContain('role="alertdialog"');
  });

  test("a reader without manage rights sees no editor tabs", () => {
    expect(render(false)).not.toContain('role="tab"');
  });
});
