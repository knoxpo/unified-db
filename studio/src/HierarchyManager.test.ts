import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { HierarchyManager } from "./HierarchyManager";

const render = (name: string, busy = false) =>
  renderToStaticMarkup(
    createElement(HierarchyManager, {
      kind: "database",
      name,
      run: async () => ({}),
      onClose: () => {},
      onApplied: async () => {},
      busy,
    }),
  );

test("hierarchy manager is a titled modal dialog with a radio choice and gated apply", () => {
  const html = render("analytics");
  expect(html).toContain('role="dialog"');
  expect(html).toContain('aria-modal="true"');
  const title = html.match(/aria-labelledby="([^"]+)"/)?.[1];
  expect(html).toContain(`id="${title}">Manage database: analytics</h2>`);
  expect(html).toContain('aria-label="Close database or namespace manager"');
  expect(html).toContain('role="radiogroup"');
  expect(html.match(/role="radio"/g)?.length).toBe(2);
  expect(html).toMatch(/role="radio"[^>]*aria-checked="true"[^>]*>.*Rename/);
  expect(html).toContain("New database name</label>");
  expect(html).toMatch(/type="submit"[^>]*>Preview changes/);
  expect(html).toMatch(/disabled=""[^>]*>Apply reviewed rename/);
});

test("the protected default database keeps every operation disabled", () => {
  const html = render("default");
  expect(html).toContain('role="status"');
  expect(html).toMatch(/<fieldset disabled=""/);
  expect(html).toMatch(/disabled=""[^>]*>Preview changes/);
});
