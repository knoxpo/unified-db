import { copyFile, mkdir, readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';

/** Give every documentation route its own HTML entry so static hosts serve deep links directly. */
const dist = resolve(import.meta.dirname, '../dist');
const { pages } = JSON.parse(await readFile(join(dist, 'reference.json'), 'utf8')) as {
  pages: Array<{ url: string }>;
};
const shell = join(dist, 'index.html');
for (const page of pages) {
  const directory = join(dist, page.url);
  await mkdir(directory, { recursive: true });
  await copyFile(shell, join(directory, 'index.html'));
}
await copyFile(shell, join(dist, '404.html'));
console.log(`Wrote static entries for ${pages.length} documentation routes.`);
