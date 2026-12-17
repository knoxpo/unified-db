import type * as PageTree from 'fumadocs-core/page-tree';
import { experimental_useSearch as useSearch } from 'fumadocs-core/search/client';
import {
  CodeBlock,
  CodeBlockTab,
  CodeBlockTabs,
  CodeBlockTabsList,
  CodeBlockTabsTrigger,
  Pre,
} from 'fumadocs-ui/components/codeblock';
import {
  SearchDialog,
  SearchDialogClose,
  SearchDialogContent,
  SearchDialogHeader,
  SearchDialogIcon,
  SearchDialogInput,
  SearchDialogList,
  SearchDialogOverlay,
} from 'fumadocs-ui/components/dialog/search';
import { buttonVariants } from 'fumadocs-ui/components/ui/button';
import type { SharedProps } from 'fumadocs-ui/contexts/search';
import { DocsLayout } from 'fumadocs-ui/layouts/notebook';
import {
  DocsBody,
  DocsDescription,
  DocsPage,
  DocsTitle,
  EditOnGitHub,
} from 'fumadocs-ui/layouts/notebook/page';
import { RootProvider } from 'fumadocs-ui/provider/react-router';
import { type MouseEvent, StrictMode, useMemo, useState } from 'react';
import { createRoot } from 'react-dom/client';
import {
  createBrowserRouter,
  Route,
  RouterProvider,
  Routes,
  ScrollRestoration,
  useLocation,
  useNavigate,
} from 'react-router';
import { Home } from './home';
import { withIcons } from './icons';
import { markdownPath, type ReferencePage, type SyntaxToken } from './model';
import { restoreSearch } from './search';
import { Brand, MobileSectionLinks, repository, SectionLinks, VersionBadge } from './site';
import './style.css';

interface ReferenceData {
  pages: ReferencePage[];
  search: Record<string, string>;
  tree: PageTree.Root;
  /** The workspace version in Cargo.toml. */
  version: string;
  /** The highlighted listing of the home page. */
  home: SyntaxToken[];
}

/** Deployment base path, for example `/unified-db/` on GitHub Pages. */
const base = import.meta.env.BASE_URL;

/** Prefix root-relative links in build-rendered HTML when the site is served below a base path. */
function withBase(html: string) {
  return base === '/' ? html : html.replace(/(href|src)="\//g, `$1="${base}`);
}

/** Tab groups whose choice persists across pages, by the group a page's `::tabs` names. */
const tabGroups: Record<string, { groupId: string; persist: true }> = {
  client: { groupId: 'udb-client', persist: true },
  output: { groupId: 'udb-output', persist: true },
};

type Segment =
  | { kind: 'html'; html: string }
  | { kind: 'code'; code: string; lines: number }
  | { kind: 'tabs'; group?: string; tabs: Array<{ label: string; segments: Segment[] }> };

/**
 * Split build-rendered HTML into prose, Shiki code blocks and tab groups, so code renders through
 * the Fumadocs code block: card, copy button and line numbers.
 */
function segmentsOf(html: string): Segment[] {
  const segments: Segment[] = [];
  const pattern =
    /<!--udb-tabs(?::([\w-]+))?-->([\s\S]*?)<!--udb-end-tabs-->|<pre class="shiki[^"]*"[^>]*>([\s\S]*?)<\/pre>/g;
  let last = 0;
  for (const match of html.matchAll(pattern)) {
    if (match.index > last) segments.push({ kind: 'html', html: html.slice(last, match.index) });
    if (match[2] !== undefined) {
      const panels = match[2].split(/<!--udb-tab:([^>]*?)-->/).slice(1);
      const tabs = [];
      for (let i = 0; i < panels.length; i += 2)
        tabs.push({ label: panels[i], segments: segmentsOf(panels[i + 1]) });
      segments.push({ kind: 'tabs', group: match[1], tabs });
    } else {
      const code = match[3];
      segments.push({ kind: 'code', code, lines: code.split('class="line"').length - 1 });
    }
    last = match.index + match[0].length;
  }
  if (last < html.length) segments.push({ kind: 'html', html: html.slice(last) });
  return segments.filter((segment) => segment.kind !== 'html' || segment.html.trim());
}

function Body({ segments }: { segments: Segment[] }) {
  return segments.map((segment, index) => {
    // Segments of static HTML never reorder, so their position is a stable key.
    if (segment.kind === 'code')
      return (
        <CodeBlock key={index} data-line-numbers={segment.lines > 1 || undefined}>
          <Pre className="shiki" dangerouslySetInnerHTML={{ __html: segment.code }} />
        </CodeBlock>
      );
    if (segment.kind === 'html')
      // Repository Markdown, rendered with raw HTML disabled during the build.
      return <div key={index} dangerouslySetInnerHTML={{ __html: withBase(segment.html) }} />;
    return (
      <CodeBlockTabs
        key={index}
        {...(segment.group ? tabGroups[segment.group] : undefined)}
        defaultValue={segment.tabs[0]?.label}
      >
        <CodeBlockTabsList>
          {segment.tabs.map((tab) => (
            <CodeBlockTabsTrigger key={tab.label} value={tab.label}>
              {tab.label}
            </CodeBlockTabsTrigger>
          ))}
        </CodeBlockTabsList>
        {segment.tabs.map((tab) => (
          <CodeBlockTab key={tab.label} value={tab.label} className="udb-tab">
            <Body segments={tab.segments} />
          </CodeBlockTab>
        ))}
      </CodeBlockTabs>
    );
  });
}

/** Route clicks on links inside build-rendered Markdown through the client router. */
function useInternalLinks() {
  const navigate = useNavigate();
  return (event: MouseEvent<HTMLElement>) => {
    const anchor = (event.target as HTMLElement).closest('a');
    const href = anchor?.getAttribute('href');
    if (!href || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey)
      return;
    if (!href.startsWith(`${base}docs`)) return;
    event.preventDefault();
    navigate(href.slice(base.length - 1));
  };
}

/**
 * Hand the page to an assistant: copy or open its Markdown twin, or start a chat that reads it.
 * The site is static, so answers come from the reader's own assistant, not a hosted one.
 */
function AskAi({ page }: { page: ReferencePage }) {
  const [copied, setCopied] = useState(false);
  const site = new URL(base, location.origin).href;
  const markdown = `${site}${markdownPath(page.url).slice(1)}`;
  const question = encodeURIComponent(
    `Read ${markdown} so I can ask questions about it. The index of the whole Unified DB documentation is ${site}llms.txt.`,
  );
  const button = buttonVariants({ color: 'secondary', size: 'sm' });
  const copy = async () => {
    // A promised item keeps the write inside the click, which Safari requires.
    await navigator.clipboard.write([
      new ClipboardItem({
        'text/plain': fetch(markdown).then(async (response) => {
          if (!response.ok) throw new Error(`No Markdown for ${page.url}`);
          return new Blob([await response.text()], { type: 'text/plain' });
        }),
      }),
    ]);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };
  const external = { target: '_blank', rel: 'noreferrer', className: button };
  return (
    <div className="not-prose flex flex-wrap gap-2" data-ask-ai>
      <button type="button" className={button} onClick={copy}>
        {copied ? 'Copied' : 'Copy as Markdown'}
      </button>
      <a href={markdown} {...external}>
        View as Markdown
      </a>
      <a href={`https://claude.ai/new?q=${question}`} {...external}>
        Ask Claude
      </a>
      <a href={`https://chatgpt.com/?hints=search&q=${question}`} {...external}>
        Ask ChatGPT
      </a>
      <a href={`${site}llms.txt`} {...external}>
        llms.txt
      </a>
    </div>
  );
}

function Article({ page }: { page: ReferencePage }) {
  const onClick = useInternalLinks();
  const segments = useMemo(() => segmentsOf(page.html), [page.html]);
  return (
    <DocsPage toc={page.toc} breadcrumb={{ includeSeparator: true }}>
      <DocsTitle>{page.title}</DocsTitle>
      <AskAi page={page} />
      <DocsBody onClick={onClick}>
        <Body segments={segments} />
      </DocsBody>
      <EditOnGitHub href={`${repository}/blob/main/${page.source}`} />
    </DocsPage>
  );
}

function NotFound() {
  return (
    <DocsPage>
      <DocsTitle>Page not found</DocsTitle>
      <DocsDescription>
        This page does not exist. Use search or the sidebar to find what you need.
      </DocsDescription>
    </DocsPage>
  );
}

function Search({ data, ...props }: SharedProps & { data: ReferenceData }) {
  const index = useMemo(() => restoreSearch(data.search), [data]);
  const search = useSearch((query) =>
    index.search(query.trim(), { limit: 20 }).map((id) => {
      const page = data.pages[Number(id)];
      return {
        id: page.url,
        url: page.url,
        type: 'page' as const,
        content: page.title,
        breadcrumbs: [page.section],
      };
    }),
  );
  return (
    <SearchDialog {...search} {...props}>
      <SearchDialogOverlay />
      <SearchDialogContent>
        <SearchDialogHeader>
          <SearchDialogIcon />
          <SearchDialogInput aria-label="Search documentation" />
          <SearchDialogClose />
        </SearchDialogHeader>
        <SearchDialogList Empty={() => <p className="p-4 text-sm">No matching pages.</p>} />
      </SearchDialogContent>
    </SearchDialog>
  );
}

function Documentation({ data }: { data: ReferenceData }) {
  const { pathname } = useLocation();
  const page = data.pages.find((entry) => entry.url === pathname.replace(/\/$/, ''));
  const tree = useMemo(() => withIcons(data.tree), [data.tree]);
  return (
    <DocsLayout
      tree={tree}
      nav={{
        title: <Brand />,
        url: '/',
        mode: 'top',
        children: (
          <>
            <VersionBadge version={data.version} />
            <SectionLinks />
          </>
        ),
      }}
      sidebar={{
        banner: ({ children, ...props }) => (
          <div {...props} className="flex flex-col gap-2 p-4 pb-2">
            <MobileSectionLinks />
            {children}
          </div>
        ),
      }}
      githubUrl={repository}
    >
      {page ? <Article key={page.url} page={page} /> : <NotFound />}
    </DocsLayout>
  );
}

function App({ data }: { data: ReferenceData }) {
  const SearchDialogWithData = useMemo(
    () => (props: SharedProps) => <Search {...props} data={data} />,
    [data],
  );
  return (
    <RootProvider search={{ SearchDialog: SearchDialogWithData }}>
      {/* A new page starts at the top (or at its #anchor); Back and Forward restore the
          position the reader left. Data routers only manage scroll when this is rendered. */}
      <ScrollRestoration />
      <Routes>
        <Route path="/" element={<Home listing={data.home} version={data.version} />} />
        <Route path="*" element={<Documentation data={data} />} />
      </Routes>
    </RootProvider>
  );
}

const container = document.getElementById('root');
if (!container) throw new Error('Missing documentation root');
const root = createRoot(container);
try {
  const response = await fetch(`${base}reference.json`);
  if (!response.ok) throw new Error(`Could not load documentation (HTTP ${response.status})`);
  const data: ReferenceData = await response.json();
  // Fumadocs' React Router provider revalidates through the data router APIs.
  const router = createBrowserRouter([{ path: '*', element: <App data={data} /> }], {
    basename: base.replace(/\/$/, ''),
  });
  root.render(
    <StrictMode>
      <RouterProvider router={router} />
    </StrictMode>,
  );
} catch (error) {
  root.render(<main role="alert">{String(error)}</main>);
}
