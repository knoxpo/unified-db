/** A documentation page serialized for the Vite host. */
export interface ReferencePage {
  /** Canonical public documentation URL from the Fumadocs loader. */
  url: string;
  /** Title used in navigation and lookup. */
  title: string;
  /** Searchable page summary. */
  description: string;
  /** Sidebar group shown in breadcrumbs and search results. */
  section: string;
  /** Repository path of the authored source, for "Edit on GitHub". */
  source: string;
  /** Headings of the page. */
  toc: TocEntry[];
  /** Build-rendered authored Markdown with raw HTML disabled. */
  html: string;
  /** Plain page text indexed by the static search generator. */
  searchText: string;
}

/** Token of a highlighted listing. */
export interface SyntaxToken {
  /** Original code, including whitespace. */
  text: string;
  /** Light-theme foreground color. */
  color: string;
  /** Dark-theme foreground color. */
  dark?: string;
}

/** One heading in a page's table of contents. */
export interface TocEntry {
  title: string;
  /** Fragment link to the heading. */
  url: string;
  /** Heading level, 2 for `##`. */
  depth: number;
}

/** Path of a page's Markdown twin, written beside its route for agents and "Copy as Markdown". */
export const markdownPath = (url: string) => (url === '/docs' ? '/docs/index.md' : `${url}.md`);
