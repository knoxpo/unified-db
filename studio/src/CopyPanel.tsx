import { useState } from "react";
import { parse, stringify } from "lossless-json";
import { AlertCircle, Check, Copy, X } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import type { NativeTable } from "./CollectionForm";
import { Select } from "./Select";
import "./copy-panel.css";

export function copySources(tables: NativeTable[]): NativeTable[] {
  return tables.filter((table) => table.storage === "MemoryOnly");
}
export function copyDestinations(tables: NativeTable[]): NativeTable[] {
  return tables.filter((table) => table.storage === "Durable");
}
export function copyBeginOperation(
  tables: NativeTable[],
  source: string,
  destination: string,
  chunk: string,
  confirmed: boolean,
): unknown {
  if (!confirmed)
    throw Error(
      "Confirm the explicit export of memory-only data to durable storage.",
    );
  if (
    !copySources(tables).some((table) => table.name === source) ||
    !copyDestinations(tables).some((table) => table.name === destination)
  )
    throw Error("Choose a memory-only source and a durable destination.");
  if (!/^[1-9]\d*$/.test(chunk) || BigInt(chunk) > 1000n)
    throw Error("Chunk size must be an integer from 1 through 1000.");
  return { CopyBegin: { source, destination, chunk_rows: parse(chunk) } };
}
export function copyJobOperation(
  kind: "CopyNext" | "CopyCancel",
  id: string,
): unknown {
  if (!/^(0|[1-9]\d*)$/.test(id) || BigInt(id) > (1n << 64n) - 1n)
    throw Error("Invalid native copy job ID.");
  return { [kind]: { job: parse(id) } };
}
const exact = (value: unknown, space?: number) =>
  stringify(value, undefined, space) ?? "null";
function payload(value: any, name: string): any {
  return value && typeof value === "object" && name in value
    ? value[name]
    : value;
}
export interface CopyProgress {
  copied: unknown;
  complete: boolean;
  cancelled: boolean;
  receipts: Array<{
    request_id: string;
    sequence: unknown;
    durable: boolean;
    [key: string]: unknown;
  }>;
}
export function CopyProgressView({
  progress,
}: {
  progress: CopyProgress | null;
}) {
  if (!progress)
    return (
      <p className="cp-note">
        No chunk has been committed yet. Start the job, then advance one chunk
        at a time.
      </p>
    );
  return (
    <div className="cp-progress">
      <dl>
        <div>
          <dt>Status</dt>
          <dd>
            {progress.cancelled
              ? "Cancelled / released"
              : progress.complete
                ? "Complete"
                : "Ready for next chunk"}
          </dd>
        </div>
        <div>
          <dt>Confirmed copied</dt>
          <dd>{String(progress.copied)} records</dd>
        </div>
        <div>
          <dt>Committed chunks</dt>
          <dd>{progress.receipts.length}</dd>
        </div>
      </dl>
      {progress.receipts.length > 0 && (
        <>
          <p className="cp-note">
            Latest {Math.min(progress.receipts.length, 5)} chunk receipts
          </p>
          <ol className="cp-receipts">
            {progress.receipts.slice(-5).map((receipt, index) => (
              <li key={`${receipt.request_id}:${index}`}>
                <span>{receipt.durable ? "Durable" : "Memory-only"}</span>
                <code>{receipt.request_id}</code>
                <span>Sequence {String(receipt.sequence)}</span>
              </li>
            ))}
          </ol>
        </>
      )}
      <details>
        <summary>Inspect exact copy progress and receipts</summary>
        <pre tabIndex={0}>{exact(progress, 2)}</pre>
      </details>
    </div>
  );
}
export function CopyPanel({
  tables,
  run,
  busy,
}: {
  tables: NativeTable[];
  run: (operation: unknown) => Promise<any>;
  busy: boolean;
}) {
  const sources = copySources(tables),
    destinations = copyDestinations(tables);
  const [source, setSource] = useState("");
  const [destination, setDestination] = useState("");
  const [chunk, setChunk] = useState("100");
  const [confirmed, setConfirmed] = useState(false);
  const [job, setJob] = useState<string>();
  const [progress, setProgress] = useState<CopyProgress | null>(null);
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const [unresolved, setUnresolved] = useState(false);
  const selectedSource = sources.some((table) => table.name === source)
    ? source
    : (sources[0]?.name ?? "");
  const selectedDestination = destinations.some(
    (table) => table.name === destination,
  )
    ? destination
    : (destinations[0]?.name ?? "");
  const locked = busy || working;
  async function perform(kind: "CopyBegin" | "CopyNext" | "CopyCancel") {
    if (locked) return;
    setError("");
    let operation: unknown;
    try {
      operation =
        kind === "CopyBegin"
          ? copyBeginOperation(
              tables,
              selectedSource,
              selectedDestination,
              chunk,
              confirmed,
            )
          : copyJobOperation(kind, job ?? "");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      return;
    }
    setWorking(true);
    try {
      const output = await run(operation);
      if (kind === "CopyBegin") {
        const id = String(payload(output, "CopyStarted"));
        copyJobOperation("CopyNext", id);
        setJob(id);
        setProgress(null);
        setUnresolved(false);
      } else {
        const next = payload(output, "CopyProgress");
        if (
          !next ||
          typeof next !== "object" ||
          typeof next.complete !== "boolean" ||
          typeof next.cancelled !== "boolean" ||
          !Array.isArray(next.receipts)
        )
          throw Error(
            "Unrecognized copy progress. Keep the job ID and reconcile the request.",
          );
        setProgress(next);
        if (kind === "CopyCancel") {
          setJob(undefined);
          setConfirmed(false);
          setUnresolved(false);
        }
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      setUnresolved(true);
    } finally {
      setWorking(false);
    }
  }
  return (
    <section className="copy-panel" aria-label="Explicit durable copy">
      <h3>
        <Copy size={15} />
        Copy memory-only records to durable storage
      </h3>
      <p className="cp-note">
        Each chunk commits separately. Cancellation releases the source snapshot
        lease and does not undo committed chunks. The core validates identical
        column types and primary keys, source read/export privileges, all
        readable fields, and destination write privileges.
      </p>
      <div className="cp-fields">
        <label>
          <span>Memory-only source</span>
          <Select
            label="Memory-only copy source"
            value={selectedSource}
            options={sources.map((table) => ({
              value: table.name,
              label: table.name,
            }))}
            onChange={(value) => {
              setSource(value);
              setConfirmed(false);
            }}
            disabled={locked || !!job || unresolved}
          />
        </label>
        <label>
          <span>Durable destination</span>
          <Select
            label="Durable copy destination"
            value={selectedDestination}
            options={destinations.map((table) => ({
              value: table.name,
              label: table.name,
            }))}
            onChange={(value) => {
              setDestination(value);
              setConfirmed(false);
            }}
            disabled={locked || !!job || unresolved}
          />
        </label>
        <Field className="cp-field">
          <FieldLabel>Records per chunk · 1–1000</FieldLabel>
          <Input
            value={chunk}
            inputMode="numeric"
            disabled={locked || !!job || unresolved}
            onChange={(event) => {
              setChunk(event.currentTarget.value);
              setConfirmed(false);
            }}
          />
        </Field>
      </div>
      {(!sources.length || !destinations.length) && (
        <p className="cp-note">
          Create a compatible memory-only source and durable destination first.
        </p>
      )}
      <label className="cp-confirm">
        <Checkbox
          className="ui-checkbox"
          checked={confirmed}
          disabled={locked || !!job || unresolved}
          onCheckedChange={(checked) => setConfirmed(checked === true)}
        >
          <CheckboxIndicator>
            <Check size={10} aria-hidden="true" />
          </CheckboxIndicator>
        </Checkbox>
        I explicitly authorize exporting these memory-only records into durable
        persistence.
      </label>
      <div className="cp-actions">
        <Button
          className="button compact"
          disabled={
            locked ||
            !!job ||
            unresolved ||
            !confirmed ||
            !selectedSource ||
            !selectedDestination
          }
          onClick={() => void perform("CopyBegin")}
        >
          Start copy job
        </Button>
        <Button
          className="button compact"
          disabled={
            locked ||
            !job ||
            unresolved ||
            !!progress?.complete ||
            !!progress?.cancelled
          }
          onClick={() => void perform("CopyNext")}
        >
          Commit next chunk
        </Button>
        <Button
          className="button compact"
          disabled={locked || !job}
          onClick={() => void perform("CopyCancel")}
        >
          <X size={13} />
          {progress?.complete ? "Release completed job" : "Cancel copy job"}
        </Button>
        {job && <code>Job {job}</code>}
      </div>
      {job && (
        <p className="cp-note">
          The source snapshot is held for this connection's lease. Advance
          promptly; expiry, access revocation, and request budgets may stop the
          copy. No chunks run automatically.
        </p>
      )}
      {error && (
        <div className="cp-error" role="alert">
          <AlertCircle size={15} />
          <span>{error}</span>
        </div>
      )}
      {unresolved && (
        <p className="cp-warning">
          Outcome requires reconciliation. The last confirmed copied count and
          job ID are retained. Look up Studio's retained request ID in Commit
          receipt before deciding what to do. No mutation is retried
          automatically.{" "}
          {job
            ? "Cancel/release remains available; committed chunks remain durable."
            : "No job ID was received. Reconnect to release any abandoned snapshot before starting again."}
        </p>
      )}
      <CopyProgressView progress={progress} />
    </section>
  );
}
