// Runs alone in a frame: Mermaid styles its drawings inline, which the Studio page's own
// content security policy refuses. This document allows inline styles and nothing else.
import mermaid from "mermaid";
import { fit, zoomAt, type View } from "./pan-zoom";

const target = document.getElementById("diagram")!;
let turn = 0;
let view: View = { x: 0, y: 0, scale: 1 };
let size = { width: 0, height: 0 };
target.style.cssText = "position:absolute;left:0;top:0;transform-origin:0 0";
const place = (next: View) => {
  view = next;
  target.style.transform = `translate(${view.x}px,${view.y}px) scale(${view.scale})`;
};
const fitted = () =>
  place(fit(size.width || 1, size.height || 1, innerWidth, innerHeight));
const zoom = (factor: number, px = innerWidth / 2, py = innerHeight / 2) =>
  place(zoomAt(view, px, py, factor));

window.addEventListener(
  "wheel",
  (event) => {
    event.preventDefault();
    // As in the database diagram: the wheel zooms at the pointer, a drag pans.
    zoom(
      Math.exp(-event.deltaY * (event.deltaMode ? 0.05 : 0.002)),
      event.clientX,
      event.clientY,
    );
  },
  { passive: false },
);
let drag: { x: number; y: number; from: View } | null = null;
window.addEventListener("pointerdown", (event) => {
  drag = { x: event.clientX, y: event.clientY, from: view };
  document.body.setPointerCapture(event.pointerId);
  document.body.style.cursor = "grabbing";
});
window.addEventListener("pointermove", (event) => {
  if (drag)
    place({
      ...drag.from,
      x: drag.from.x + event.clientX - drag.x,
      y: drag.from.y + event.clientY - drag.y,
    });
});
for (const end of ["pointerup", "pointercancel"] as const)
  window.addEventListener(end, () => {
    drag = null;
    document.body.style.cursor = "grab";
  });
window.addEventListener("keydown", (event: KeyboardEvent) => {
  const step = 60;
  if (event.key === "+" || event.key === "=") zoom(1.25);
  else if (event.key === "-") zoom(0.8);
  else if (event.key === "0") fitted();
  else if (event.key === "ArrowLeft") place({ ...view, x: view.x + step });
  else if (event.key === "ArrowRight") place({ ...view, x: view.x - step });
  else if (event.key === "ArrowUp") place({ ...view, y: view.y + step });
  else if (event.key === "ArrowDown") place({ ...view, y: view.y - step });
  else return;
  event.preventDefault();
});

window.addEventListener("message", async (event) => {
  if (event.origin !== location.origin || event.source !== parent) return;
  const {
    source,
    dark,
    zoom: asked,
  } = event.data as {
    source?: unknown;
    dark?: unknown;
    zoom?: unknown;
  };
  if (asked === "in") return zoom(1.25);
  if (asked === "out") return zoom(0.8);
  if (asked === "fit") return fitted();
  if (typeof source !== "string") return;
  const mine = ++turn;
  document.body.style.cssText = `margin:0;height:100vh;overflow:hidden;cursor:grab;touch-action:none;user-select:none;background:transparent;color:${dark ? "#e6e9ea" : "#1c2327"};font:13px system-ui,sans-serif`;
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
    // Mermaid sizes a drawing to its container; give it its own size so the view scales it.
    const drawing = target.querySelector("svg");
    const box = drawing?.viewBox.baseVal;
    if (drawing && box?.width) {
      size = { width: box.width, height: box.height };
      drawing.setAttribute("width", String(box.width));
      drawing.setAttribute("height", String(box.height));
      drawing.style.maxWidth = "none";
      drawing.style.display = "block";
    }
    fitted();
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
