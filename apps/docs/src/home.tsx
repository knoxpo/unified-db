import { HomeLayout } from 'fumadocs-ui/layouts/home';
import { type CSSProperties, useState } from 'react';
import { Link } from 'react-router';
import type { SyntaxToken } from './model';
import { Brand, Logo, repository, siteLinks, VersionBadge } from './site';

/** What `install.sh` runs, from a checkout of the repository. */
const install = 'cargo install --locked --path crates/udb --bin udb';

const features = [
  {
    title: 'One schema language',
    body: 'Datasources, models, relations, graph edges, enums and types in .udb files that import one another.',
    href: '/docs/language',
    glyph: 'M8 6l-5 6 5 6M16 6l5 6-5 6M13.5 4l-3 16',
  },
  {
    title: 'PostgreSQL',
    body: 'Tables, indexes, full-text and vector search, partitions and replication, pushed in one recorded transaction per datasource.',
    href: '/docs/postgresql',
    glyph: 'M5 6c0-1.700 3.100-3 7-3s7 1.300 7 3v12c0 1.700-3.100 3-7 3s-7-1.300-7-3zM5 6c0 1.700 3.100 3 7 3s7-1.300 7-3M5 12c0 1.700 3.100 3 7 3s7-1.300 7-3',
  },
  {
    title: 'Redis',
    body: 'Models as hashes found by their key, with functions loaded into the server, pushed as steps that are safe to run again.',
    href: '/docs/redis',
    glyph: 'M13 3L5 13h6l-1 8 8-10h-6z',
  },
  {
    title: 'Logic as functions',
    body: 'Every routine is a fn. @procedure, @trigger and @action say what runs it; it compiles to PL/pgSQL or to Lua.',
    href: '/docs/language/functions',
    glyph: 'M4 7h16M4 12h10M4 17h6M17 14l3 3-3 3',
  },
  {
    title: 'Access rules',
    body: 'Roles and @@allow rules beside the model they guard, enforced by the database for whoever the request runs as.',
    href: '/docs/language/access',
    glyph: 'M12 3l7 3v5c0 4.500-3 8-7 10-4-2-7-5.500-7-10V6zM9.500 12l2 2 3.500-4',
  },
  {
    title: 'Typed clients',
    body: 'TypeScript, Go and Rust clients generated into your project with their runtime. Connection URLs stay in the environment.',
    href: '/docs/clients',
    glyph: 'M5 5h5v5H5zM14 14h5v5h-5zM10 7.500h4.500V14',
  },
];

const commands: Array<[string, string]> = [
  ['validate', 'Check a schema file without connecting'],
  ['diff', 'Print the SQL that push would run'],
  ['push', 'Make the database match the schema'],
  ['migrate', 'Write and apply migration files'],
  ['generate', 'Write the clients the generator blocks name'],
  ['explain', 'Show what a routine becomes'],
  ['stats', "Show what each datasource's server reports"],
  ['studio', 'Open the web Studio on every datasource'],
];

function InstallCommand() {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      onClick={async () => {
        await navigator.clipboard.writeText(install).catch(() => undefined);
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      }}
      className="group flex w-full max-w-xl items-center gap-3 rounded-xl border bg-fd-card/80 px-4 py-3 text-left font-mono text-sm shadow-sm backdrop-blur transition hover:bg-fd-accent/40"
      aria-label={`Copy install command: ${install}`}
    >
      <span className="text-fd-primary">$</span>
      <span className="min-w-0 flex-1 overflow-x-auto whitespace-nowrap">{install}</span>
      <span className="text-xs text-fd-muted-foreground group-hover:text-fd-foreground">
        {copied ? 'Copied' : 'Copy'}
      </span>
    </button>
  );
}

function CodeWindow({ listing }: { listing: SyntaxToken[] }) {
  const lines: SyntaxToken[][] = [[]];
  for (const token of listing)
    if (token.text === '\n') lines.push([]);
    else lines.at(-1)?.push(token);
  return (
    <div className="overflow-hidden rounded-2xl border bg-fd-card shadow-2xl shadow-fd-primary/10">
      <div className="flex items-center gap-2 border-b px-4 py-3">
        <span className="size-3 rounded-full bg-red-400/80" />
        <span className="size-3 rounded-full bg-amber-400/80" />
        <span className="size-3 rounded-full bg-emerald-400/80" />
        <span className="ms-3 font-mono text-xs text-fd-muted-foreground">models.udb</span>
        <Link
          to="/docs/postgresql/store-example"
          className="ms-auto text-xs text-fd-muted-foreground hover:text-fd-primary"
        >
          From the store example →
        </Link>
      </div>
      <pre className="shiki max-h-[26rem] overflow-auto p-4 text-[13px] leading-6">
        <code>
          {lines.map((line, row) => (
            // Lines and tokens of a static listing never reorder.
            <div key={row}>
              {line.map((token, column) => (
                <span
                  key={column}
                  style={
                    { '--shiki-light': token.color, '--shiki-dark': token.dark } as CSSProperties
                  }
                >
                  {token.text}
                </span>
              ))}
              {line.length === 0 && ' '}
            </div>
          ))}
        </code>
      </pre>
    </div>
  );
}

const stages: Array<[string, string]> = [
  ['schema.udb', 'models, rules, logic'],
  ['udb validate', 'one schema model, checked per backend'],
  ['udb push · migrate', 'PostgreSQL and Redis match it'],
  ['udb generate', 'typed TypeScript, Go and Rust clients'],
];

export function Home({ listing, version }: { listing: SyntaxToken[]; version: string }) {
  return (
    <HomeLayout
      nav={{ title: <Brand />, url: '/', children: <VersionBadge version={version} /> }}
      githubUrl={repository}
      links={siteLinks}
    >
      <section className="relative isolate overflow-hidden">
        <div className="udb-grid absolute inset-0 -z-10" aria-hidden="true" />
        <div
          className="udb-glow absolute -top-40 left-1/2 -z-10 h-[36rem] w-[60rem] -translate-x-1/2"
          aria-hidden="true"
        />
        <div className="mx-auto grid max-w-6xl items-center gap-12 px-6 pt-20 pb-16 lg:grid-cols-[1.1fr_1fr] lg:pt-28">
          <div>
            <p className="udb-rise inline-flex items-center gap-2 rounded-full border bg-fd-card/70 px-3 py-1 text-xs text-fd-muted-foreground backdrop-blur">
              <span className="size-1.5 rounded-full bg-fd-primary" />
              Experimental · PostgreSQL 17+ · Redis 7+
            </p>
            <h1
              className="udb-rise mt-6 text-5xl font-semibold tracking-tight text-balance sm:text-6xl"
              style={{ animationDelay: '80ms' }}
            >
              One schema for <span className="udb-gradient-text">every database you run.</span>
            </h1>
            <p
              className="udb-rise mt-6 max-w-xl text-lg text-fd-muted-foreground text-pretty"
              style={{ animationDelay: '160ms' }}
            >
              A <code className="font-mono text-base">.udb</code> file describes the models, access
              rules and logic of the databases an application uses. The{' '}
              <code className="font-mono text-base">udb</code> command line checks it, pushes it to
              PostgreSQL and Redis, writes migrations, and generates typed TypeScript, Go and
              Rust clients.
            </p>
            <div
              className="udb-rise mt-8 flex flex-wrap items-center gap-3"
              style={{ animationDelay: '240ms' }}
            >
              <Link
                to="/docs/getting-started"
                className="rounded-xl bg-fd-primary px-5 py-3 text-sm font-medium text-fd-primary-foreground shadow-lg shadow-fd-primary/25 transition hover:opacity-90"
              >
                Get started
              </Link>
              <Link
                to="/docs"
                className="rounded-xl border bg-fd-card/70 px-5 py-3 text-sm font-medium backdrop-blur transition hover:border-fd-primary/60"
              >
                Read the docs
              </Link>
            </div>
            <div className="udb-rise mt-6" style={{ animationDelay: '320ms' }}>
              <InstallCommand />
              <p className="mt-2 text-xs text-fd-muted-foreground">
                From a checkout of the repository. Needs Rust 1.93 or later.
              </p>
            </div>
          </div>
          <div className="relative min-w-0">
            <div className="udb-float absolute -top-28 right-6 z-10 max-lg:hidden">
              <Logo className="size-28 drop-shadow-xl" />
            </div>
            <CodeWindow listing={listing} />
          </div>
        </div>
      </section>

      <section className="mx-auto max-w-6xl px-6 py-20">
        <h2 className="text-3xl font-semibold tracking-tight">One model, every backend</h2>
        <p className="mt-3 max-w-2xl text-fd-muted-foreground">
          The schema is parsed once. Every backend, generator and editor feature reads that one
          model, and a construct a backend cannot honor exactly is an error at its line, not an
          approximation.
        </p>
        <div className="mt-10 grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {features.map((feature) => (
            <Link
              key={feature.title}
              to={feature.href}
              className="udb-card group relative overflow-hidden rounded-2xl border bg-fd-card p-6 transition hover:-translate-y-0.5 hover:border-fd-primary/50"
            >
              <svg
                viewBox="0 0 24 24"
                aria-hidden="true"
                className="size-9 rounded-lg bg-fd-primary/10 p-2 text-fd-primary"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.8"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d={feature.glyph} />
              </svg>
              <h3 className="mt-4 font-semibold">{feature.title}</h3>
              <p className="mt-2 text-sm text-fd-muted-foreground">{feature.body}</p>
              <span className="mt-4 inline-block text-sm text-fd-primary opacity-0 transition group-hover:opacity-100">
                Learn more →
              </span>
            </Link>
          ))}
        </div>
      </section>

      <section className="border-y bg-fd-secondary/40">
        <div className="mx-auto grid max-w-6xl gap-10 px-6 py-20 lg:grid-cols-2">
          <div>
            <h2 className="text-3xl font-semibold tracking-tight">
              Schema in. Database and client out.
            </h2>
            <p className="mt-3 text-fd-muted-foreground">
              A push runs in one transaction per PostgreSQL datasource and is recorded. Data loss
              needs an explicit flag. Connection URLs come from the environment and are never
              written to generated files.
            </p>
            <ol className="mt-8 space-y-2 text-sm">
              {stages.map(([name, detail], index) => (
                <li key={name}>
                  <div className="flex items-center gap-4 rounded-xl border bg-fd-card p-4">
                    <span className="w-40 shrink-0 font-mono text-xs text-fd-primary">{name}</span>
                    <span className="text-fd-muted-foreground">{detail}</span>
                  </div>
                  {index < stages.length - 1 && (
                    <svg
                      viewBox="0 0 24 20"
                      className="mx-auto mt-2 h-5 text-fd-primary"
                      aria-hidden="true"
                    >
                      <path
                        d="M12 0v16m-5-5 5 5 5-5"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        className="udb-flow"
                      />
                    </svg>
                  )}
                </li>
              ))}
            </ol>
            <p className="mt-6 text-sm">
              <Link to="/docs/architecture" className="text-fd-primary hover:underline">
                Architecture and lifecycle →
              </Link>
            </p>
          </div>
          <div className="self-start rounded-2xl border bg-fd-card font-mono text-sm shadow-xl">
            <div className="border-b px-4 py-3 text-xs text-fd-muted-foreground">udb --help</div>
            <ul className="divide-y">
              {commands.map(([command, description]) => (
                <li key={command} className="flex gap-4 px-4 py-2.5">
                  <span className="w-20 shrink-0 text-fd-primary">{command}</span>
                  <span className="text-fd-muted-foreground">{description}</span>
                </li>
              ))}
            </ul>
            <Link
              to="/docs/cli"
              className="block border-t px-4 py-3 text-xs text-fd-muted-foreground hover:text-fd-primary"
            >
              Every command and flag →
            </Link>
          </div>
        </div>
      </section>

      <section className="mx-auto max-w-6xl px-6 py-20">
        <h2 className="text-3xl font-semibold tracking-tight">Around the schema</h2>
        <div className="mt-8 grid gap-4 md:grid-cols-3">
          {[
            [
              'Studio',
              'Browse rows, run a console and watch live statistics on every datasource, from a local web interface.',
              '/docs/studio',
            ],
            [
              'Editors',
              'VS Code and Zed extensions and a tree-sitter grammar, on the language server that udb lsp serves.',
              '/docs/editors',
            ],
            [
              'Diagrams',
              'Entity, class, sequence and use-case diagrams written from the same schema model.',
              '/docs/diagrams',
            ],
          ].map(([title, body, href]) => (
            <Link
              key={title}
              to={href}
              className="rounded-2xl border bg-fd-card p-6 transition hover:border-fd-primary/50"
            >
              <h3 className="font-semibold">{title}</h3>
              <p className="mt-2 text-sm text-fd-muted-foreground">{body}</p>
            </Link>
          ))}
        </div>
      </section>

      <section className="relative isolate overflow-hidden border-t">
        <div
          className="udb-glow absolute -bottom-48 left-1/2 -z-10 h-[30rem] w-[50rem] -translate-x-1/2"
          aria-hidden="true"
        />
        <div className="mx-auto max-w-3xl px-6 py-24 text-center">
          <Logo className="mx-auto size-20" />
          <h2 className="mt-6 text-4xl font-semibold tracking-tight">Write a schema</h2>
          <p className="mt-4 text-fd-muted-foreground">
            Install the command line, check a first schema and push it to a database of your own.
          </p>
          <div className="mt-8 flex justify-center">
            <InstallCommand />
          </div>
          <p className="mt-10 text-xs text-fd-muted-foreground">
            Experimental: formats, commands and generated code may change ·{' '}
            <a href={repository} className="hover:text-fd-foreground">
              GitHub
            </a>
          </p>
        </div>
      </section>
    </HomeLayout>
  );
}
