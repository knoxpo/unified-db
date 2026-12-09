/** Where a drawing sits in its viewport: moved by x, y pixels, then scaled from its corner. */
export type View = { x: number; y: number; scale: number };
export const MIN_SCALE = 0.1;
export const MAX_SCALE = 8;

/** Scales by `factor`, keeping the drawing's point under (px, py) where it is. */
export function zoomAt(
  view: View,
  px: number,
  py: number,
  factor: number,
): View {
  const scale = Math.min(MAX_SCALE, Math.max(MIN_SCALE, view.scale * factor));
  const by = scale / view.scale;
  return { scale, x: px - (px - view.x) * by, y: py - (py - view.y) * by };
}

/** The whole drawing, centred with a margin; never blown up past its own size. */
export function fit(
  width: number,
  height: number,
  viewWidth: number,
  viewHeight: number,
  margin = 16,
): View {
  const scale = Math.min(
    1,
    Math.max(
      MIN_SCALE,
      Math.min(
        (viewWidth - margin * 2) / width,
        (viewHeight - margin * 2) / height,
      ),
    ),
  );
  return {
    scale,
    x: (viewWidth - width * scale) / 2,
    y: Math.max(margin, (viewHeight - height * scale) / 2),
  };
}
