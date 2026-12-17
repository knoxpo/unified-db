import type * as PageTree from 'fumadocs-core/page-tree';
import {
  BookOpen,
  BookText,
  Braces,
  Code,
  Database,
  Download,
  Layers,
  type LucideIcon,
  MonitorPlay,
  Network,
  Rocket,
  Server,
  Shapes,
  SquareTerminal,
  Zap,
} from 'lucide-react';
import { type CSSProperties, createElement, type ReactNode } from 'react';

type Icon = [LucideIcon, tone: string];

/** One icon and colour per folder of the guide, by its URL. */
const folders: Record<string, Icon> = {
  '/docs/language': [Braces, '#8b5cf6'],
  '/docs/postgresql': [Database, '#3b82f6'],
  '/docs/redis': [Zap, '#ef4444'],
  '/docs/cli': [SquareTerminal, '#f59e0b'],
  '/docs/reference': [BookText, '#ec4899'],
  '/docs/clients': [Code, '#14b8a6'],
};

/** Single pages, by URL. */
const pages: Record<string, LucideIcon> = {
  '/docs': BookOpen,
  '/docs/installation': Download,
  '/docs/getting-started': Rocket,
  '/docs/architecture': Network,
  '/docs/studio': MonitorPlay,
  '/docs/editors': Code,
  '/docs/diagrams': Shapes,
};

/** Root folders (the modules of the sidebar's menu), by name, drawn as coloured tiles. */
const sections: Record<string, Icon> = {
  Guide: [Layers, '#da7756'],
  CLI: [SquareTerminal, '#f59e0b'],
  Clients: [Server, '#14b8a6'],
};

/** A small rounded tile in the icon's colour, sized by its container. */
export function IconTile({ icon: [Glyph, tone] }: { icon: Icon }) {
  return (
    <span className="udb-tile" style={{ '--udb-tone': tone } as CSSProperties}>
      <Glyph />
    </span>
  );
}

function iconFor(node: PageTree.Node): ReactNode {
  if (node.type === 'separator') return undefined;
  if (node.type === 'folder' && node.root) {
    const section = typeof node.name === 'string' ? sections[node.name] : undefined;
    return section && <IconTile icon={section} />;
  }
  if (node.type === 'page') return pages[node.url] && createElement(pages[node.url]);
  const folder = folders[node.index?.url ?? ''];
  return folder && createElement(folder[0], { style: { color: folder[1] } });
}

function withIcon<T extends PageTree.Node>(node: T): T {
  const icon = node.icon ? undefined : iconFor(node);
  const next = icon ? { ...node, icon } : node;
  if (next.type !== 'folder') return next;
  return {
    ...next,
    index: next.index && withIcon(next.index),
    children: next.children.map(withIcon),
  };
}

/** Add Lucide icons to the serialized page tree, which can only carry plain data. */
export function withIcons(tree: PageTree.Root): PageTree.Root {
  return { ...tree, children: tree.children.map(withIcon) };
}
