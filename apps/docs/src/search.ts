import { Index } from 'flexsearch';

/** Restore the prebuilt search index; its ids are positions in the ordered page list. */
export function restoreSearch(parts: Record<string, string>) {
  const index = new Index({ tokenize: 'forward' });
  for (const [key, value] of Object.entries(parts)) index.import(key, value);
  return index;
}
