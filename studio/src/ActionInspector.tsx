import { useState, useSyncExternalStore, type ReactNode } from "react";
import { highlightTree, tagHighlighter, tags } from "@lezer/highlight";
import { Button } from "@ui-sdk/react/button";
import { unifiedSql } from "./sql-completion";
import { actionInspector, type InspectedAction } from "./native";

const sqlTokens = tagHighlighter([
  { tag: tags.keyword, class: "ai-keyword" },
  { tag: tags.name, class: "ai-name" },
  { tag: tags.typeName, class: "ai-type" },
  { tag: [tags.string, tags.character], class: "ai-string" },
  { tag: tags.number, class: "ai-number" },
  { tag: [tags.bool, tags.null], class: "ai-keyword" },
  { tag: tags.comment, class: "ai-comment" },
]);
function highlighted(source: string, sql: boolean): ReactNode[] {
  const spans: Array<{ from: number; to: number; token: string }> = [];
  if (sql) {
    highlightTree(
      unifiedSql.language.parser.parse(source),
      sqlTokens,
      (from, to, token) => {
        spans.push({ from, to, token });
      },
    );
  } else {
    const lexical =
      /"(?:[^"\\]|\\[\s\S])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|\b(?:true|false|null)\b/g;
    for (const match of source.matchAll(lexical)) {
      const from = match.index,
        text = match[0];
      spans.push({
        from,
        to: from + text.length,
        token: text.startsWith('"')
          ? /^\s*:/.test(source.slice(from + text.length))
            ? "ai-name"
            : "ai-string"
          : /^[\-\d]/.test(text)
            ? "ai-number"
            : "ai-keyword",
      });
    }
  }
  const nodes: ReactNode[] = [];
  let offset = 0;
  for (const span of spans) {
    if (span.from > offset) nodes.push(source.slice(offset, span.from));
    nodes.push(
      <span key={span.from} className={span.token}>
        {source.slice(span.from, span.to)}
      </span>,
    );
    offset = span.to;
  }
  if (offset < source.length) nodes.push(source.slice(offset));
  return nodes;
}
function CapturedEntry({ entry }: { entry: InspectedAction }) {
  const [open, setOpen] = useState(false);
  return (
    <details
      className="action-inspector-entry"
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        <span>{entry.label}</span>{" "}
        <span className={`action-status ${entry.status}`}>
          {entry.status === "unknown" ? "outcome unknown" : entry.status}
        </span>{" "}
        <span>
          {entry.status === "pending"
            ? "running"
            : `${Math.round(entry.elapsedMs)} ms`}
        </span>
        {entry.repeats > 1 && (
          <span> · {entry.repeats} refreshes · latest request shown</span>
        )}
      </summary>
      {open && (
        <div className="action-inspector-detail">
          <p>
            <strong>Context:</strong> {entry.context.connection} /{" "}
            {entry.context.database} / {entry.context.namespace}
          </p>
          <p>
            <strong>Request:</strong> <code>{entry.requestId}</code>
            {entry.transaction && (
              <>
                {" "}
                · Transaction <code>{entry.transaction}</code>
              </>
            )}
          </p>
          <p>
            <time dateTime={new Date(entry.startedAt).toISOString()}>
              {new Date(entry.startedAt).toLocaleTimeString()}
            </time>{" "}
            · Elapsed time measured by this browser
          </p>
          <p>
            {entry.kind === "sql"
              ? "SQL statement"
              : entry.kind === "native"
                ? "Exact native operation JSON"
                : "Exact typed Studio request · bridge execution is not represented as SQL"}
          </p>
          {entry.truncated && (
            <p role="note">
              Truncated capture: the displayed prefix is incomplete. Request
              execution was not truncated.
            </p>
          )}
          <pre tabIndex={0}>
            <code>{highlighted(entry.source, entry.kind === "sql")}</code>
          </pre>
          {entry.parameters !== undefined && (
            <>
              <p>Exact SQL parameter text</p>
              <pre tabIndex={0}>
                <code>{highlighted(entry.parameters, false)}</code>
              </pre>
            </>
          )}
          {entry.error && <p role="note">{entry.error}</p>}
        </div>
      )}
    </details>
  );
}
export function ActionInspector() {
  const entries = useSyncExternalStore(
    actionInspector.subscribe,
    actionInspector.getSnapshot,
    actionInspector.getSnapshot,
  );
  return (
    <details className="action-inspector">
      <summary>
        Action inspector <span>· {entries.length} recent actions</span>
      </summary>
      <div className="action-inspector-body">
        <div className="action-inspector-toolbar">
          <span>
            In this tab only · latest 20 · 256 KiB limit · response records are
            not captured
          </span>
          <Button
            onClick={() => actionInspector.clear()}
            disabled={!entries.length}
          >
            Clear
          </Button>
        </div>
        {entries.length ? (
          entries.map((entry) => (
            <CapturedEntry key={entry.key} entry={entry} />
          ))
        ) : (
          <p>Run a query or browse data to inspect its exact request.</p>
        )}
      </div>
    </details>
  );
}
export default ActionInspector;
