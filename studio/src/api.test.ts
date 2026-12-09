import { expect, test } from "bun:test";
import { bytes, duration, percent, rate } from "./api";

test("figures read in the same units udb stats prints", () => {
  expect(bytes(0)).toBe("0 B");
  expect(bytes(1536)).toBe("1.5 KiB");
  expect(bytes(5 * 1024 ** 3)).toBe("5.0 GiB");
  expect(duration(59)).toBe("0m");
  expect(duration(3 * 3600 + 120)).toBe("3h 2m");
  expect(duration(93_784)).toBe("1d 2h");
  expect(percent(null)).toBe("–");
  expect(percent(0.75)).toBe("75.0%");
});

test("a rate is the change between readings, and a reset counter has none", () => {
  expect(rate(130, 100, 2)).toBe(15);
  expect(rate(5, 100, 2)).toBeNull();
  expect(rate(5, 5, 0)).toBeNull();
});
