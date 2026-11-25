import { useEffect, useRef, useState } from "react";
import { Check } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import { SchemaEditor, type SchemaEditorHandle } from "./SchemaEditor";
import { request } from "./native";
import "./collection-form.css";

type Plan = {
  reviewed: string;
  summary: string[];
  destructive: string[];
  notes: string[];
  warnings: string[];
};

/** The 0-based line where `table`'s model starts, by model name or `@@map`. */
export function modelLine(source: string, table: string): number {
  const name = table.split(".").pop() ?? table;
  const lines = source.split("\n");
  const direct = lines.findIndex((line) => line.startsWith(`model ${name} `));
  if (direct >= 0) return direct;
  const mapped = lines.findIndex(
    (line) => line.trim() === `@@map(${JSON.stringify(name)})`,
  );
  if (mapped < 0) return 0;
  for (let index = mapped; index >= 0; index--)
    if (lines[index].startsWith("model ")) return index;
  return 0;
}

async function ask(action: Parameters<typeof request>[0]): Promise<any> {
  const result = await request(action);
  if (!result.ok) throw Error(result.error || "Schema request failed.");
  return result;
}

export function RawSchema({
  table,
  busy,
  onApplied,
}: {
  table: string;
  busy: boolean;
  onApplied: () => void;
}) {
  const [source, setSource] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [notes, setNotes] = useState<string[]>([]);
  const [plan, setPlan] = useState<Plan | null>(null);
  const [accept, setAccept] = useState(false);
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const area = useRef<SchemaEditorHandle>(null);
  const locked = busy || pending;
  const dirty = source !== null && text !== source;
  const reviewed = plan?.reviewed === text;

  async function work(job: () => Promise<void>) {
    setPending(true);
    setError("");
    try {
      await job();
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      setError(message);
      // Schema errors carry their position; put the cursor there.
      const at = /^schema:(\d+):(\d+):/.exec(message);
      if (at) area.current?.reveal(Number(at[1]), Number(at[2]));
    } finally {
      setPending(false);
    }
  }
  const load = () =>
    work(async () => {
      const result = await ask({ action: "schema_pull" });
      setSource(result.source);
      setText(result.source);
      setNotes(result.notes ?? []);
      setPlan(null);
      setAccept(false);
    });
  useEffect(() => {
    void load();
  }, []);
  useEffect(() => {
    if (source !== null) area.current?.reveal(modelLine(source, table) + 1);
  }, [source, table]);

  const review = () =>
    work(async () => {
      setPlan(null);
      setAccept(false);
      const result = await ask({
        action: "schema_diff",
        source: text,
        prune: false,
      });
      setPlan({ reviewed: text, ...result });
    });
  const apply = () =>
    work(async () => {
      await ask({
        action: "schema_push",
        source: text,
        prune: false,
        accept_data_loss: accept,
      });
      onApplied();
      await load();
    });
  const loses = !!plan?.destructive.length;

  return (
    <div className="collection-form cf-inline raw-schema">
      {source === null ? (
        <p className="raw-schema-loading">
          {error ? "The schema could not be loaded." : "Loading schema…"}
        </p>
      ) : (
        <SchemaEditor
          ref={area}
          value={text}
          readOnly={locked}
          onChange={(next) => {
            setText(next);
            setError("");
          }}
        />
      )}
      {(notes.length > 0 || plan || error) && (
        <div className="raw-schema-report" aria-live="polite">
          {notes.map((note) => (
            <small key={note}>{note}</small>
          ))}
          {plan && (
            <section className="cf-preview">
              <strong>
                {!reviewed
                  ? "Schema changed — review again"
                  : plan.summary.length
                    ? "Planned changes"
                    : "The database already matches this schema"}
              </strong>
              {plan.summary.length > 0 && (
                <ul>
                  {plan.summary.map((line, index) => (
                    <li key={index}>{line}</li>
                  ))}
                </ul>
              )}
              {plan.destructive.map((line, index) => (
                <p className="cf-danger" key={index}>
                  Data loss: {line}
                </p>
              ))}
              {[...plan.notes, ...plan.warnings].map((line, index) => (
                <p className="cf-warning" key={index}>
                  {line}
                </p>
              ))}
              {loses && reviewed && (
                <label className="cf-check">
                  <Checkbox
                    className="ui-checkbox"
                    checked={accept}
                    onCheckedChange={(next) => setAccept(next === true)}
                  >
                    <CheckboxIndicator>
                      <Check size={10} aria-hidden="true" />
                    </CheckboxIndicator>
                  </Checkbox>
                  I accept that this discards stored data
                </label>
              )}
            </section>
          )}
          {error && (
            <div className="cf-error" role="alert">
              {error}
            </div>
          )}
        </div>
      )}
      <footer role="group" aria-label="Schema actions">
        <span>
          {pending
            ? "Waiting for server…"
            : dirty
              ? "Unsaved schema text · nothing applies until you review"
              : "Whole database schema · removed models are kept, not dropped"}
        </span>
        <Button
          className="cf-button"
          disabled={locked}
          onClick={() => void load()}
        >
          {dirty ? "Discard" : "Reload"}
        </Button>
        <Button
          className="cf-button"
          disabled={locked || !dirty}
          onClick={() => void review()}
        >
          Review changes
        </Button>
        <Button
          className={`cf-button cf-primary${loses ? " cf-destructive" : ""}`}
          disabled={
            locked ||
            !dirty ||
            !reviewed ||
            !plan?.summary.length ||
            (loses && !accept)
          }
          onClick={() => void apply()}
        >
          Apply reviewed changes
        </Button>
      </footer>
    </div>
  );
}
