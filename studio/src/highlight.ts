import { PostgreSQL } from "@codemirror/lang-sql";
import { classHighlighter, highlightTree } from "@lezer/highlight";

/** A run of code and the `tok-…` classes that colour it; no class for plain text. */
export type Token = { text: string; cls?: string };

/** SQL as tokens, by the grammar the console's editor uses. */
export function highlightSql(code: string): Token[] {
  const tokens: Token[] = [];
  let at = 0;
  highlightTree(
    PostgreSQL.language.parser.parse(code),
    classHighlighter,
    (from, to, cls) => {
      if (from > at) tokens.push({ text: code.slice(at, from) });
      tokens.push({ text: code.slice(from, to), cls });
      at = to;
    },
  );
  if (at < code.length) tokens.push({ text: code.slice(at) });
  return tokens;
}

// ponytail: a few patterns, enough for the TypeScript and Go client calls the Studio writes itself. Use a
// real grammar if this ever colours code somebody else wrote.
const TS =
  /(\/\/[^\n]*)|("(?:[^"\\\n]|\\.)*")|\b(const|await|for|of|true|false|null|nil|err|ctx)\b|\b(\d+(?:\.\d+)?)\b|(?<=\.)([A-Za-z_]\w*)(?=\()|([A-Za-z_]\w*)(?=\s*:)/g;
const TS_CLASSES = [
  "tok-comment",
  "tok-string",
  "tok-keyword",
  "tok-number",
  "tok-variableName tok-function",
  "tok-propertyName",
];
export function highlightClient(code: string): Token[] {
  const tokens: Token[] = [];
  let at = 0;
  for (const match of code.matchAll(TS)) {
    if (match.index > at) tokens.push({ text: code.slice(at, match.index) });
    tokens.push({
      text: match[0],
      cls: TS_CLASSES[match.slice(1).findIndex((group) => group !== undefined)],
    });
    at = match.index + match[0].length;
  }
  if (at < code.length) tokens.push({ text: code.slice(at) });
  return tokens;
}
