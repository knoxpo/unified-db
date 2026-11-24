import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  AccessPanel,
  filterMemberships,
  membershipChange,
} from "./AccessPanel";

const roles = [
  { tenant: "team-a", name: "reader", parents: [], grants: {} },
  { tenant: "team-a", name: "writer", parents: ["reader"], grants: {} },
  { tenant: "team-b", name: "reader", parents: [], grants: {} },
  { tenant: "team-b", name: "other_only", parents: [], grants: {} },
];
const memberships = [
  { tenant: "team-a", principal: "Service-Writer", roles: ["writer"] },
  { tenant: "team-b", principal: "Service-Writer", roles: ["reader"] },
  { tenant: "team-a", principal: "billing", roles: [] },
];

describe("membership list and scope invariants", () => {
  test("same principal remains distinct in each tenant", () => {
    expect(filterMemberships(memberships, "service-writer")).toEqual([
      memberships[0],
      memberships[1],
    ]);
    expect(filterMemberships(memberships, " TEAM-B ")).toEqual([
      memberships[1],
    ]);
    expect(
      membershipChange("team-a", "Service-Writer", ["reader"], roles),
    ).toEqual({
      RoleChange: {
        Membership: {
          tenant: "team-a",
          principal: "Service-Writer",
          roles: ["reader"],
        },
      },
    });
    expect(
      membershipChange("team-b", "Service-Writer", ["reader"], roles),
    ).toEqual({
      RoleChange: {
        Membership: {
          tenant: "team-b",
          principal: "Service-Writer",
          roles: ["reader"],
        },
      },
    });
  });

  test("search finds assigned roles without changing saved selections", () => {
    const before = structuredClone(memberships);
    expect(filterMemberships(memberships, "WRITER")).toEqual([
      memberships[0],
      memberships[1],
    ]);
    expect(filterMemberships(memberships, "reader")).toEqual([memberships[1]]);
    expect(filterMemberships(memberships, "not-found")).toEqual([]);
    expect(filterMemberships(memberships, "")).toEqual(memberships);
    expect(memberships).toEqual(before);
  });

  test("role available only in another tenant is rejected", () => {
    expect(() =>
      membershipChange("team-a", "Service-Writer", ["other_only"], roles),
    ).toThrow("unavailable in this tenant");
    expect(() =>
      membershipChange("team-b", "Service-Writer", ["writer"], roles),
    ).toThrow("unavailable in this tenant");
    expect(() =>
      membershipChange("team-a", "Service-Writer", ["Reader"], roles),
    ).toThrow("unavailable in this tenant");
  });

  test("stale or removed role cannot be submitted with valid assignments", () => {
    expect(() =>
      membershipChange(
        "team-a",
        "Service-Writer",
        ["reader", "removed_role"],
        roles,
      ),
    ).toThrow("Reload roles or remove those assignments");
  });
});

describe("membership operation invariants", () => {
  test("assignments deduplicate without altering exact identity or source draft", () => {
    const selected = ["writer", "reader", "writer"];
    expect(
      membershipChange("team-a", "Service-Writer", selected, roles),
    ).toEqual({
      RoleChange: {
        Membership: {
          tenant: "team-a",
          principal: "Service-Writer",
          roles: ["reader", "writer"],
        },
      },
    });
    expect(selected).toEqual(["writer", "reader", "writer"]);
    expect(roles[1].parents).toEqual(["reader"]);
  });

  test("clearing roles emits only membership replacement without grant deletion", () => {
    expect(membershipChange("team-a", "Service-Writer", [], roles)).toEqual({
      RoleChange: {
        Membership: {
          tenant: "team-a",
          principal: "Service-Writer",
          roles: [],
        },
      },
    });
  });

  test("missing tenant or blank principal is rejected before native submission", () => {
    expect(() => membershipChange("", "Service-Writer", [], roles)).toThrow(
      "Choose a tenant",
    );
    expect(() => membershipChange("team-a", " \t ", [], roles)).toThrow(
      "authenticated principal",
    );
  });

  test("access entry points render without automatic native submissions", () => {
    let submitted = 0;
    const html = renderToStaticMarkup(
      createElement(AccessPanel, {
        catalog: { roles, memberships },
        busy: false,
        run: async () => {
          submitted++;
          return { ok: true };
        },
      }),
    );
    expect(submitted).toBe(0);
    expect(html).toContain('aria-label="Filter roles"');
    expect(html).toContain('role="tab"');
    expect(html).toContain("Memberships");
    expect(html).toContain("Certificates and root administrator authority");
  });
});

describe("access panel widget invariants", () => {
  const html = renderToStaticMarkup(
    createElement(AccessPanel, {
      catalog: { roles, memberships },
      busy: false,
      run: async () => ({ ok: true }),
    }),
  );

  test("sections are named tabs with exactly one selected panel", () => {
    expect(html).toContain('role="tablist"');
    expect(html).toContain('aria-label="Access sections"');
    for (const name of [
      "Roles &amp; inheritance",
      "Memberships",
      "Direct grants",
      "Policy checker",
    ])
      expect(html).toMatch(new RegExp(`role="tab"[^>]*>${name}</button>`));
    expect(html.match(/aria-selected="true"/g)?.length).toBe(1);
    expect(html.match(/role="tabpanel"/g)?.length).toBe(1);
    expect(html).toContain('aria-label="Roles and inheritance"');
  });

  test("role editor fields keep their labels and saving still submits the form", () => {
    expect(html).toMatch(/<label[^>]*for="([^"]+)"[^>]*>Tenant<\/label>/);
    const [, control] = html.match(
      /<label[^>]*for="([^"]+)"[^>]*>Role name<\/label>/,
    )!;
    expect(html).toContain(`id="${control}"`);
    expect(html).toMatch(/<button[^>]*type="submit"[^>]*>.*?Save role/);
    expect(html).toContain('aria-label="New role"');
  });

  test("filters are labelled ui-sdk inputs and no native visible checkbox remains", () => {
    expect(html).toMatch(
      /<input[^>]*aria-label="Filter roles"[^>]*data-slot="input"/,
    );
    expect(html).not.toMatch(/<input[^>]*type="checkbox"(?![^>]*hidden)/);
  });
});
