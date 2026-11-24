import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { GraphExplorer } from "./GraphExplorer";

test("Graph controls keep their accessible names and submit role", () => {
  const render = (loading: boolean) =>
    renderToStaticMarkup(
      createElement(GraphExplorer, {
        tables: [
          {
            name: "links",
            edge: {
              from_table: "a",
              to_table: "a",
              from_columns: ["from"],
              to_columns: ["to"],
            },
          },
        ],
        data: null,
        loading,
        onExplore: () => {},
        onInspect: () => {},
      }),
    );
  const html = render(false);
  expect(html).toMatch(/<input[^>]*aria-label="Graph start key"/);
  expect(html).not.toMatch(/aria-label="Graph start key"[^>]*aria-labelledby/);
  expect(html).toMatch(
    /<label class="ge-inbound"><button[^>]*role="checkbox"[^>]*aria-checked="false"/,
  );
  expect(html).toContain("Inbound</label>");
  expect(html).toMatch(/<button[^>]*type="submit"[^>]*>.*Explore<\/button>/);
  expect(html).toMatch(
    /<button[^>]*aria-label="Zoom graph out"[^>]*type="button"/,
  );
  const busy = render(true);
  expect(busy).toMatch(/role="checkbox"[^>]*disabled/);
  expect(busy).toMatch(/aria-label="Graph start key"[^>]*disabled=""/);
});
