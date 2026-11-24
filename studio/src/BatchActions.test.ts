import { describe, expect, test } from "bun:test";
import { fittingActions } from "./BatchActions";

describe("batch toolbar overflow", () => {
  const widths = [90, 100, 80, 70];
  test("everything fits without reserving the More button", () => {
    expect(fittingActions(364, widths, 28)).toBe(4);
  });
  test("one pixel short moves the rest behind More, which needs room too", () => {
    expect(fittingActions(363, widths, 28)).toBe(3);
    expect(fittingActions(322, widths, 28)).toBe(3);
    expect(fittingActions(321, widths, 28)).toBe(2);
  });
  test("no room keeps every action in the menu", () => {
    expect(fittingActions(0, widths, 28)).toBe(0);
    expect(fittingActions(-50, widths, 28)).toBe(0);
  });
});
