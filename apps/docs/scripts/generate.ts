import { mkdir, readdir, readFile, stat, writeFile } from 'node:fs/promises';
import { basename, dirname, join, relative, resolve } from 'node:path';
import { Index } from 'flexsearch';
import { loader, type StaticSource } from 'fumadocs-core/source';
import { markdownPath, type ReferencePage, type TocEntry } from '../src/model';
import { highlightHtml, highlightTokens } from './highlight';

const docsDir = resolve(import.meta.dirname, '..');
const root = resolve(docsDir, '../..');
const content = join(docsDir, 'content/docs');
const figures = join(docsDir, 'content/figures');
const output = join(docsDir, '.source');

type PageData = Omit<ReferencePage, 'url'>;
interface MetaData {
  title?: string;
  description?: string;
  pages?: string[];
  defaultOpen?: boolean;
  /** A root folder is one sidebar tab with its own navigation tree. */
  root?: boolean;
}
type File =
  | { type: 'page'; path: string; data: PageData }
  | { type: 'meta'; path: string; data: MetaData };

interface Source {
  /** Absolute Markdown path. */
  path: string;
  /** Loader path, which decides the URL. */
  page: string;
  section: string;
}

const isDirectory = async (path: string) =>
  (await stat(path).catch(() => null))?.isDirectory() ?? false;
const titleOf = (markdown: string, path: string) => {
  const title = markdown.match(/^# (.+)$/m)?.[1];
  if (!title) throw new Error(`Expected a "# Title" line in ${relative(root, path)}`);
  return title;
};

/**
 * `content/docs/meta.json` lists the modules (sidebar tabs), their sections and pages. A page
 * that is a folder has `index.md` as its overview and its own `meta.json` ordering the rest,
 * with optional `---Group---` labels. A page no `meta.json` lists stops the build.
 */
async function sources() {
  const meta: {
    modules: Array<{
      title: string;
      description: string;
      sections: Array<{ title: string; pages: string[] }>;
    }>;
  } = JSON.parse(await readFile(join(content, 'meta.json'), 'utf8'));
  const list: Source[] = [];
  const files: File[] = [];
  const listed = new Set<string>();
  for (const { title, description, sections } of meta.modules) {
    // A group folder keeps URLs at `/docs/<slug>` while forming one root folder per module.
    const folder = `(${title.toLowerCase()})`;
    const order: string[] = [];
    const slugs = sections.flatMap((section) => section.pages);
    for (const section of sections) {
      order.push(`---${section.title}---`);
      for (const slug of section.pages) {
        order.push(slug);
        listed.add(slug);
        const directory = join(content, slug);
        if (!(await isDirectory(directory))) {
          list.push({
            path: join(content, `${slug}.md`),
            page: `${folder}/${slug}.md`,
            section: section.title,
          });
          continue;
        }
        const nested: { pages: string[] } = JSON.parse(
          await readFile(join(directory, 'meta.json'), 'utf8'),
        );
        const names = new Set(nested.pages);
        const missing = (await readdir(directory)).filter(
          (name) =>
            name.endsWith('.md') && name !== 'index.md' && !names.has(basename(name, '.md')),
        );
        if (missing.length)
          throw new Error(`Add ${missing.join(', ')} to content/docs/${slug}/meta.json`);
        const index = join(directory, 'index.md');
        const folderTitle = titleOf(await readFile(index, 'utf8'), index);
        list.push({ path: index, page: `${folder}/${slug}/index.md`, section: section.title });
        for (const page of nested.pages.filter((entry) => !entry.startsWith('---')))
          list.push({
            path: join(directory, `${page}.md`),
            page: `${folder}/${slug}/${page}.md`,
            section: folderTitle,
          });
        files.push({
          type: 'meta',
          path: `${folder}/${slug}/meta.json`,
          // A module that is one folder opens it; the others start collapsed.
          data: { title: folderTitle, defaultOpen: slugs.length === 1, pages: nested.pages },
        });
      }
    }
    files.push({
      type: 'meta',
      path: `${folder}/meta.json`,
      data: { title, description, root: true, pages: order },
    });
  }
  const unlisted = (await readdir(content, { withFileTypes: true }))
    .map((entry) => (entry.isDirectory() ? entry.name : basename(entry.name, '.md')))
    .filter((name) => name !== 'meta.json' && !listed.has(name));
  if (unlisted.length) throw new Error(`Add ${unlisted.join(', ')} to content/docs/meta.json`);
  files.push({
    type: 'meta',
    path: 'meta.json',
    data: { pages: meta.modules.map((module) => `(${module.title.toLowerCase()})`) },
  });
  return { list, files };
}

/**
 * `::tabs [group]`, `::tab Label` and `::end-tabs`, each a paragraph of its own, become HTML
 * comments the page splits on. A named group remembers the reader's choice across pages.
 */
function tabs(html: string) {
  return html
    .replace(/<p>::tabs(?: ([\w-]+))?<\/p>/g, (_, group?: string) =>
      group ? `<!--udb-tabs:${group}-->` : '<!--udb-tabs-->',
    )
    .replaceAll('<p>::end-tabs</p>', '<!--udb-end-tabs-->')
    .replace(/<p>::tab ([^<]+)<\/p>/g, (_, label: string) => `<!--udb-tab:${label.trim()}-->`);
}

/** `::figure name` inlines `content/figures/name.svg`, which draws in the theme's own colors. */
async function inlineFigures(html: string, path: string) {
  for (const [whole, name] of html.matchAll(/<p>::figure ([\w-]+)<\/p>/g)) {
    const svg = await readFile(join(figures, `${name}.svg`), 'utf8').catch(() => {
      throw new Error(`Unknown figure ${name} in ${relative(root, path)}`);
    });
    html = html.replace(whole, `<div class="udb-figure">${svg}</div>`);
  }
  return html;
}

/** Wide tables scroll inside the page on a phone instead of running off the screen. */
const scrollableTables = (html: string) =>
  html
    .replace(/<table>/g, '<div class="udb-table-scroll"><table>')
    .replace(/<\/table>/g, '</table></div>');

function tableOfContents(html: string): TocEntry[] {
  return Array.from(html.matchAll(/<h([23]) id="([^"]+)">([\s\S]*?)<\/h\1>/g), (match) => ({
    depth: Number(match[1]),
    url: `#${match[2]}`,
    title: match[3]
      .replace(/<[^>]+>/g, '')
      .replaceAll('&amp;', '&')
      .replaceAll('&lt;', '<')
      .replaceAll('&gt;', '>')
      .replaceAll('&quot;', '"'),
  }));
}

const { list, files } = await sources();
/** Each page as published Markdown, keyed by its repository path, for `llms.txt`. */
const published = new Map<string, string>();
for (const { path, page, section } of list) {
  const markdown = await readFile(path, 'utf8');
  const [heading, ...rest] = markdown.trim().split('\n');
  if (!heading.startsWith('# '))
    throw new Error(`Expected a "# Title" first line in ${relative(root, path)}`);
  const title = heading.slice(2);
  const body = rest.join('\n');
  const html = scrollableTables(
    await inlineFigures(
      tabs(
        highlightHtml(
          Bun.markdown.html(body, {
            headings: { ids: true },
            noHtmlBlocks: true,
            noHtmlSpans: true,
            tagFilter: true,
          }),
        ),
      ),
      path,
    ),
  );
  const prose = body.replace(/^::(?:tabs|tab|end-tabs|figure)[^\n]*$/gm, '');
  const text = Bun.markdown.render(prose, {
    paragraph: (children) => `${children}\n`,
    heading: (children) => `${children}\n`,
  });
  const description =
    text
      .trim()
      .split('\n')
      .find((line) => line.length > 65)
      ?.split(/(?<=\.)\s/)[0] ?? title;
  published.set(
    relative(root, path),
    `# ${title}\n${body}`
      .replace(/^::(?:tabs|end-tabs|figure)[^\n]*\n+/gm, '')
      .replace(/^::tab (.+)$/gm, '**$1**'),
  );
  files.push({
    type: 'page',
    path: page,
    data: {
      title,
      description,
      section,
      source: relative(root, path),
      toc: tableOfContents(html),
      html,
      searchText: text,
    },
  });
}

const source = loader({
  source: { files: files as StaticSource<{ pageData: PageData; metaData: MetaData }>['files'] },
  baseUrl: '/docs',
});
const tree = source.getPageTree();
const pages: ReferencePage[] = source.getPages().map((page) => ({ ...page.data, url: page.url }));
const byUrl = new Map(pages.map((page) => [page.url, page]));
if (byUrl.size !== pages.length) throw new Error('Two pages have the same URL');

// Every link between pages names a page that exists and, with a fragment, one of its headings.
const broken: string[] = [];
for (const page of pages) {
  const ids = (target: ReferencePage) =>
    new Set(Array.from(target.html.matchAll(/<h[1-6] id="([^"]+)"/g), (match) => match[1]));
  for (const [, href] of page.html.matchAll(/href="([^"]+)"/g)) {
    if (/^(?:https?:|mailto:)/.test(href)) continue;
    const [path, fragment] = href.split('#');
    const target = path ? byUrl.get(path.replace(/\/$/, '')) : page;
    if (!target || (fragment && !ids(target).has(fragment))) broken.push(`${page.source}: ${href}`);
  }
}
if (broken.length) throw new Error(`Broken documentation links:\n${broken.join('\n')}`);

const index = new Index({ tokenize: 'forward' });
for (const [id, page] of pages.entries())
  index.add(id, [page.title, page.section, page.description, page.searchText].join(' '));
const search: Record<string, string> = {};
await index.export((key, data) => {
  search[key] = data;
});

const cargo = await readFile(join(root, 'Cargo.toml'), 'utf8');
const version = cargo.match(/^\[workspace\.package\][^[]*?^version = "([^"]+)"/ms)?.[1];
if (!version) throw new Error('No [workspace.package] version in Cargo.toml');

// The home page shows the store example's own schema, so it cannot drift from what `udb` accepts.
const store = await readFile(join(root, 'examples/store/models.udb'), 'utf8');
const model = store.match(/^model Order in store \{[\s\S]*?^\}/m)?.[0];
if (!model) throw new Error('examples/store/models.udb has no Order model for the home page');
const home = highlightTokens(model.replace(/^\s*\/\/.*\n/gm, ''), 'udb');

await mkdir(output, { recursive: true });
await writeFile(
  join(output, 'reference.json'),
  JSON.stringify({ pages, search, tree, version, home }),
);

// What agents read instead of the JavaScript site: an index, one file with every page, and one
// Markdown file beside each route. DOCS_URL is the deployed address; without it links stay
// root-relative.
const site = (process.env.DOCS_URL || process.env.DOCS_BASE || '').replace(/\/$/, '');
const summary =
  'Unified DB (UDB) is an experimental schema language and toolchain over PostgreSQL and Redis: one .udb schema describes models, access rules and logic; the udb command line checks it, pushes it, writes migrations, and generates typed TypeScript, Go and Rust clients.';
const link = (url: string) => `${site}${markdownPath(url.replace(/\/$/, ''))}`;
const sections = new Map<string, ReferencePage[]>();
const full: string[] = [];
for (const page of pages) {
  const body = (published.get(page.source) ?? '').replace(
    /\]\((\/docs[^)#\s]*)/g,
    (_, url: string) => `](${link(url)}`,
  );
  const path = join(output, markdownPath(page.url));
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, `${body}\n`);
  sections.set(page.section, [...(sections.get(page.section) ?? []), page]);
  full.push(body);
}
await writeFile(
  join(output, 'llms.txt'),
  `${[
    '# Unified DB',
    `> ${summary}`,
    `Every page of this documentation is also plain Markdown: add \`.md\` to its URL. [llms-full.txt](${site}/llms-full.txt) holds every page in one file.`,
    ...[...sections].map(
      ([title, entries]) =>
        `## ${title}\n\n${entries
          .map((page) => `- [${page.title}](${link(page.url)}): ${page.description}`)
          .join('\n')}`,
    ),
  ].join('\n\n')}\n`,
);
await writeFile(
  join(output, 'llms-full.txt'),
  `${[`# Unified DB\n\n> ${summary}`, ...full].join('\n\n---\n\n')}\n`,
);
console.log(`${pages.length} pages rendered to .source/.`);
process.exit(0);
