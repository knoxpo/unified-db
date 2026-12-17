import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { createHighlighterCore } from '@shikijs/core';
import { createJavaScriptRegexEngine } from '@shikijs/engine-javascript';
import go from '@shikijs/langs/go';
import json from '@shikijs/langs/json';
import lua from '@shikijs/langs/lua';
import rust from '@shikijs/langs/rust';
import shellscript from '@shikijs/langs/shellscript';
import sql from '@shikijs/langs/sql';
import toml from '@shikijs/langs/toml';
import typescript from '@shikijs/langs/typescript';
import githubDark from '@shikijs/themes/github-dark';
import githubLight from '@shikijs/themes/github-light';
import type { SyntaxToken } from '../src/model';

// The schema language is highlighted by the grammar the VS Code extension ships.
const udb = {
  ...JSON.parse(
    await readFile(
      resolve(import.meta.dirname, '../../../editors/vscode/syntaxes/udb.tmLanguage.json'),
      'utf8',
    ),
  ),
  name: 'udb',
};
const shiki = await createHighlighterCore({
  langs: [udb, typescript, go, sql, lua, shellscript, json, toml, rust],
  themes: [githubLight, githubDark],
  engine: createJavaScriptRegexEngine({ forgiving: true }),
});
const themes = { light: 'github-light', dark: 'github-dark' } as const;
const aliases: Record<string, string> = {
  ts: 'typescript',
  js: 'typescript',
  sh: 'shellscript',
  bash: 'shellscript',
  zsh: 'shellscript',
  shell: 'shellscript',
  console: 'shellscript',
  golang: 'go',
  plpgsql: 'sql',
  rs: 'rust',
};

/** Light and dark token colors of one listing, for the home page's code window. */
export function highlightTokens(code: string, lang: string): SyntaxToken[] {
  const lines = shiki.codeToTokens(code.trimEnd(), { lang, themes }).tokens;
  return lines.flatMap((line, index) => [
    ...(index ? [{ text: '\n', color: '', dark: '' }] : []),
    ...line.map((token) => ({
      text: token.content,
      color: token.htmlStyle?.color ?? token.color ?? '',
      dark: token.htmlStyle?.['--shiki-dark'] ?? '',
    })),
  ]);
}

function decode(html: string) {
  return html
    .replaceAll('&lt;', '<')
    .replaceAll('&gt;', '>')
    .replaceAll('&quot;', '"')
    .replaceAll('&#39;', "'")
    .replaceAll('&amp;', '&');
}

/** Replace the plain fenced code blocks of rendered Markdown with dual-theme Shiki markup. */
export function highlightHtml(html: string) {
  return html.replace(
    /<pre><code(?: class="language-([\w-]+)")?>([\s\S]*?)<\/code><\/pre>/g,
    (_, language: string | undefined, body: string) => {
      const lang = aliases[language ?? ''] ?? language ?? 'text';
      const known = shiki.getLoadedLanguages().includes(lang);
      return shiki.codeToHtml(decode(body).replace(/\n$/, ''), {
        lang: known ? lang : 'text',
        themes,
        defaultColor: false,
      });
    },
  );
}
