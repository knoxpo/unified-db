// Runs alone in a frame: Mermaid styles its drawings inline, which the Studio page's own
// content security policy refuses. This document allows inline styles and nothing else.
import mermaid from "mermaid";

const target = document.getElementById("diagram")!;
let turn = 0;

window.addEventListener("message", async (event) => {
  if (event.origin !== location.origin || event.source !== parent) return;
  const { source, dark } = event.data as { source?: unknown; dark?: unknown };
  if (typeof source !== "string") return;
  const mine = ++turn;
  document.body.style.cssText = `margin:0;padding:16px;background:transparent;color:${dark ? "#e6e9ea" : "#1c2327"};font:13px system-ui,sans-serif`;
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    theme: dark ? "dark" : "default",
    fontFamily: "system-ui, sans-serif",
  });
  try {
    const { svg } = await mermaid.render(`diagram-${mine}`, source);
    if (mine !== turn) return;
    target.innerHTML = svg;
    parent.postMessage({ diagram: "drawn" }, location.origin);
  } catch (error) {
    if (mine !== turn) return;
    target.textContent = "";
    parent.postMessage(
      {
        diagram: "failed",
        error: error instanceof Error ? error.message : String(error),
      },
      location.origin,
    );
  }
});
parent.postMessage({ diagram: "ready" }, location.origin);
