import { Link, useLocation } from 'react-router';
import dark from '../../../assets/logo-dark.svg';
import light from '../../../assets/logo.svg';

export const repository = 'https://github.com/knoxpo/unified-db';

/** The site's sections, in header order. */
export const siteLinks = [
  { text: 'Docs', url: '/docs' },
  { text: 'CLI', url: '/docs/cli' },
  { text: 'Language', url: '/docs/language' },
  { text: 'Reference', url: '/docs/reference' },
  { text: 'Clients', url: '/docs/clients' },
];

/** The mark, drawn for the current theme. */
export function Logo({ className = 'size-7' }: { className?: string }) {
  return (
    <>
      <img src={light} alt="" className={`udb-logo-light ${className}`} />
      <img src={dark} alt="" className={`udb-logo-dark ${className}`} />
    </>
  );
}

/** Mark and name, for the header of the home page and of the docs. */
export function Brand() {
  return (
    <span className="inline-flex items-center gap-2 font-semibold">
      <Logo />
      Unified DB
    </span>
  );
}

/** The section a docs URL belongs to: the longest section URL that prefixes it. */
export function activeSection(pathname: string) {
  const path = pathname.replace(/\/$/, '');
  return siteLinks
    .filter((link) => path === link.url || path.startsWith(`${link.url}/`))
    .sort((a, b) => b.url.length - a.url.length)[0]?.url;
}

/** The version of the checkout the site was built from. */
export function VersionBadge({ version }: { version: string }) {
  return (
    <span
      className="ms-2 rounded-full border bg-fd-secondary/60 px-2 py-0.5 font-mono text-[11px] leading-4 text-fd-muted-foreground"
      title={`Unified DB ${version}, experimental`}
    >
      v{version}
    </span>
  );
}

/** Header navigation of the docs: one link per section, with the current section marked. */
export function SectionLinks() {
  const active = activeSection(useLocation().pathname);
  return (
    <nav aria-label="Sections" className="ms-4 flex items-center gap-1 max-lg:hidden">
      {siteLinks.map((link) => (
        <Link
          key={link.url}
          to={link.url}
          aria-current={active === link.url ? 'page' : undefined}
          className="rounded-md px-2.5 py-1.5 text-sm text-fd-muted-foreground transition-colors hover:text-fd-foreground aria-[current=page]:bg-fd-accent aria-[current=page]:font-medium aria-[current=page]:text-fd-foreground"
        >
          {link.text}
        </Link>
      ))}
    </nav>
  );
}

/** Section links for narrow screens, where the header has no room for them. */
export function MobileSectionLinks() {
  const active = activeSection(useLocation().pathname);
  return (
    <nav aria-label="Sections" className="flex flex-wrap gap-1 lg:hidden">
      {siteLinks.map((link) => (
        <Link
          key={link.url}
          to={link.url}
          aria-current={active === link.url ? 'page' : undefined}
          className="rounded-md border px-2 py-1 text-xs text-fd-muted-foreground aria-[current=page]:border-fd-primary/40 aria-[current=page]:bg-fd-primary/10 aria-[current=page]:text-fd-primary"
        >
          {link.text}
        </Link>
      ))}
    </nav>
  );
}
