import {
  createChange,
  createResize,
  definePrimitive,
  live,
  type ResizeBox,
  type ResizeDraft,
} from "@ui-sdk/core";

export type ColumnBoxes = Record<string, ResizeBox>;
type ColumnResizeOptions = {
  defaultBoxes?: ColumnBoxes;
  onBoxesChange?: (boxes: ColumnBoxes) => void;
  labels?: Record<string, string>;
};

export const minColumnWidth = 60;
export const maxColumnWidth = 1200;

export function columnWidthVars(widths: Record<string, number>): string {
  return Object.entries(widths)
    .map(([key, width]) => `--col-${key}:${Math.round(width)}px`)
    .join(";");
}

export const columnResize = definePrimitive({
  name: "column-resize",
  options: {
    defaultBoxes: "value",
    onBoxesChange: "callback",
    labels: "value",
  },
  live: ["draft"],
  state: (options: ColumnResizeOptions) => ({
    boxes: options.defaultBoxes ?? ({} as ColumnBoxes),
    draft: null as ResizeDraft | null,
  }),
  api: (context) => {
    const change = createChange(context);
    const resize = createResize(context, {
      boxes: (state) => state.boxes,
      draft: "draft",
      set: (value, details) => change("boxes", value, details),
      min: () => ({ width: minColumnWidth, height: 1 }),
      max: () => ({ width: maxColumnWidth, height: 1 }),
      step: () => 8,
      label: (key) => context.options().labels?.[key],
    });
    // A column has no box until its first resize: measure the header cell then.
    const ensure = (key: string, el: HTMLElement) => {
      const { boxes } = context.store.get();
      if (boxes[key]) return;
      const cell = el.closest("th");
      const width = Math.max(minColumnWidth, cell?.offsetWidth ?? 160);
      context.store.set({
        boxes: { ...boxes, [key]: { x: 0, y: 0, width, height: 1 } },
      });
    };
    return { resize, ensure };
  },
  slots: (slot) => ({
    root: slot({
      live: live((state, { api }) => ({
        style: columnWidthVars(
          Object.fromEntries(
            Object.keys(state.boxes).map((key) => [
              key,
              api.resize.box(state, key).width,
            ]),
          ),
        ),
      })),
    }),
    handle: slot<{ value: string }>({
      props: { value: "string" },
      attrs: (_state, { api }) => ({
        type: "button",
        ...api.resize.handleAttrs("e"),
      }),
      on: {
        pointerdown: (event, { el, api, key }) => {
          if (!el) return;
          api.ensure(key, el);
          api.resize.pointerdown(event, key, "e", el);
        },
        keydown: (event, { el, api, key }) => {
          if (!el || !["ArrowLeft", "ArrowRight"].includes(event.key)) return;
          api.ensure(key, el);
          api.resize.keydown(event, key, "e");
        },
      },
    }),
  }),
});
