import { useEffect, useRef, useState } from "react";
import {
  CircleHelp,
  Copy,
  Maximize,
  Minus,
  Plus,
  RefreshCw,
} from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Tabs, TabsList, TabsTab } from "@ui-sdk/react/tabs";
import { request } from "./api";
import type { Reply } from "./types";

const TITLES: Record<string, string> = {
  er: "Entities",
  class: "Classes",
  usecase: "Use cases",
};
const title = (name: string) =>
  TITLES[name] ?? name.replace(/^sequence-/, "Sequence · ");
const dark = () =>
  getComputedStyle(document.documentElement).colorScheme.includes("dark") ||
  (document.documentElement.dataset.theme ?? "") === "dark" ||
  (!document.documentElement.dataset.theme &&
    matchMedia("(prefers-color-scheme: dark)").matches);

/** The diagrams `udb generate` writes, drawn from the schema file as it is now. */
export function SchemaDiagrams({
  datasource,
  theme,
}: {
  datasource: string;
  theme: string;
}) {
  const [reply, setReply] = useState<Reply | null>(null);
  const [name, setName] = useState("");
  const [turn, setTurn] = useState(0);
  const [ready, setReady] = useState(false);
  const [failure, setFailure] = useState("");
  const frame = useRef<HTMLIFrameElement>(null);
  useEffect(() => {
    let live = true;
    void request({ action: "diagrams", datasource }).then(
      (next) => live && setReply(next),
    );
    return () => {
      live = false;
    };
  }, [datasource, turn]);
  const diagrams = reply?.diagrams ?? [];
  const shown = diagrams.find((d) => d.name === name) ?? diagrams[0];
  useEffect(() => {
    const heard = (event: MessageEvent) => {
      if (
        event.origin !== location.origin ||
        event.source !== frame.current?.contentWindow
      )
        return;
      if (event.data?.diagram === "ready") setReady(true);
      if (event.data?.diagram === "drawn") setFailure("");
      if (event.data?.diagram === "failed")
        setFailure(
          String(event.data.error ?? "The diagram could not be drawn."),
        );
    };
    addEventListener("message", heard);
    return () => removeEventListener("message", heard);
  }, []);
  useEffect(() => {
    if (ready && shown)
      frame.current?.contentWindow?.postMessage(
        { source: shown.source, dark: dark() },
        location.origin,
      );
  }, [ready, shown?.source, theme]);
  return (
    <section className="schema-diagrams" aria-label="Schema diagrams">
      <div className="schema-diagrams-bar">
        <Tabs
          value={shown?.name ?? null}
          onValueChange={(value) => {
            if (value) setName(String(value));
          }}
        >
          <TabsList className="tabs" aria-label="Schema diagrams">
            {diagrams.map((d) => (
              <TabsTab key={d.name} value={d.name} className="tab">
                {title(d.name)}
              </TabsTab>
            ))}
          </TabsList>
        </Tabs>
        <div>
          {(
            [
              ["in", "Zoom in", Plus],
              ["out", "Zoom out", Minus],
              ["fit", "Fit diagram", Maximize],
            ] as const
          ).map(([zoom, label, Icon]) => (
            <Button
              key={zoom}
              className="icon bordered"
              aria-label={label}
              title={label}
              disabled={!shown}
              onClick={() =>
                frame.current?.contentWindow?.postMessage(
                  { zoom },
                  location.origin,
                )
              }
            >
              <Icon size={15} />
            </Button>
          ))}
          <Button
            className="button compact"
            disabled={!shown}
            title="Copy the Mermaid text of this diagram"
            onClick={() => void navigator.clipboard.writeText(shown!.source)}
          >
            <Copy size={14} />
            Copy Mermaid
          </Button>
          <Button
            className="button compact"
            title="Read the schema file again"
            onClick={() => setTurn((t) => t + 1)}
          >
            <RefreshCw size={14} />
            Reload schema
          </Button>
        </div>
      </div>
      {(failure || (reply && !reply.ok)) && (
        <div className="error" role="alert">
          <CircleHelp size={18} />
          <div>
            <strong>Diagram unavailable</strong>
            <p>{failure || reply?.error}</p>
          </div>
        </div>
      )}
      {reply?.ok && !diagrams.length && (
        <p className="schema-note">This datasource's models draw no diagram.</p>
      )}
      <p className="schema-note schema-diagram-hint">
        Drag to pan · scroll or pinch to zoom · with the diagram focused: + − 0
        and the arrow keys
      </p>
      <iframe
        ref={frame}
        className="schema-diagram-frame"
        title={shown ? `${title(shown.name)} diagram` : "Schema diagram"}
        src="/diagram-frame.html"
      />
    </section>
  );
}
