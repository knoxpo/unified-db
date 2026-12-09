import { expect, test } from "bun:test";
import { fit, MAX_SCALE, MIN_SCALE, zoomAt } from "./pan-zoom";

test("zooming keeps the point under the pointer still, within the scale limits", () => {
  const start = { x: 40, y: -20, scale: 1 };
  const [px, py] = [300, 200];
  const drawn = (v: typeof start) => [
    (px - v.x) / v.scale,
    (py - v.y) / v.scale,
  ];
  const zoomed = zoomAt(start, px, py, 1.5);
  expect(zoomed.scale).toBe(1.5);
  expect(drawn(zoomed)[0]).toBeCloseTo(drawn(start)[0]);
  expect(drawn(zoomed)[1]).toBeCloseTo(drawn(start)[1]);
  expect(zoomAt(start, px, py, 1000).scale).toBe(MAX_SCALE);
  expect(zoomAt(start, px, py, 0.0001).scale).toBe(MIN_SCALE);
});

test("fit shows a large drawing whole and leaves a small one at its own size", () => {
  const large = fit(2000, 1000, 1032, 600);
  expect(large.scale).toBe(0.5);
  expect([large.x, large.y]).toEqual([16, 50]);
  const small = fit(200, 100, 1000, 600);
  expect(small).toEqual({ scale: 1, x: 400, y: 250 });
});
