import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import {
  WorkspaceSwitcher,
  validDatabaseName,
  validNamespaceName,
  validateConnectionProfile,
} from "./WorkspaceSwitcher";
import { validWorkspaceContext } from "./native";
const profile = {
  id: "default",
  name: "Local",
  config: {
    address: "127.0.0.1:6432",
    server_name: "localhost",
    ca_cert: "/certs/ca.pem",
    client_cert: "/certs/client.pem",
    client_key: "/certs/client.key",
    timeout_ms: 30000,
  },
  default_database: "default",
  default_namespace: "public",
};
test("connection, database and namespace names agree across GUI and transport", () => {
  for (const database of ["default", "analytics", "1db", "_cache", "-cache"]) {
    expect(validDatabaseName(database)).toBe(true);
    expect(
      validWorkspaceContext({
        connection: "default",
        database,
        namespace: "public",
      }),
    ).toBe(true);
  }
  for (const database of ["", "Upper", "../escape", "a".repeat(64)]) {
    expect(validDatabaseName(database)).toBe(false);
    expect(
      validWorkspaceContext({
        connection: "default",
        database,
        namespace: "public",
      }),
    ).toBe(false);
  }
  for (const schema of ["public", "Reporting", "_private"]) {
    expect(validNamespaceName(schema)).toBe(true);
  }
  for (const schema of ["1schema", "a.b", "x".repeat(129)])
    expect(validNamespaceName(schema)).toBe(false);
  expect(validateConnectionProfile(profile)).toEqual(profile);
  expect(() =>
    validateConnectionProfile({
      ...profile,
      config: { ...profile.config, client_key: "-----BEGIN PRIVATE KEY-----" },
    }),
  ).toThrow("filesystem paths");
});
test("hierarchical selectors remain visible while admin-only creation controls stay hidden", () => {
  const props = {
    profiles: [profile],
    revision: 0,
    context: {
      connection: "default",
      database: "default",
      namespace: "public",
    },
    databases: [{ name: "default", is_default: true }],
    namespaces: ["public"],
    admin: false,
    busy: false,
    onSelect: () => {},
    manage: async () => ({}),
    createDatabase: async () => {},
    createNamespace: async () => {},
  };
  const ordinary = renderToStaticMarkup(
    createElement(WorkspaceSwitcher, props),
  );
  for (const name of ["Connection", "Database", "Namespace"])
    expect(ordinary).toContain(`aria-label="${name}"`);
  expect(ordinary).toContain('aria-label="Manage connections"');
  expect(ordinary).not.toContain('aria-label="Create database"');
  expect(ordinary).not.toContain('aria-label="Create namespace"');
  const admin = renderToStaticMarkup(
    createElement(WorkspaceSwitcher, { ...props, admin: true }),
  );
  expect(admin).toContain('aria-label="Create database"');
  expect(admin).toContain('aria-label="Create namespace"');
});

test("profile discovery uses fetched choices and rejects unverified defaults", async () => {
  const {
    connectionDiscovery,
    validateDiscoveredDefaults,
    connectionFingerprint,
  } = await import("./WorkspaceSwitcher");
  const result = connectionDiscovery({
    ok: true,
    database: "analytics",
    databases: [
      { name: "default", is_default: true },
      { name: "analytics", is_default: false },
    ],
    namespaces: ["public", "reports"],
  });
  expect(result.database).toBe("analytics");
  const discovered = {
    key: connectionFingerprint(profile),
    databases: result.databases,
    namespaces: { analytics: result.namespaces },
  };
  expect(() =>
    validateDiscoveredDefaults(
      { ...profile, default_database: "missing" },
      discovered,
    ),
  ).toThrow();
  expect(() =>
    validateDiscoveredDefaults(
      {
        ...profile,
        default_database: "analytics",
        default_namespace: "reports",
      },
      discovered,
    ),
  ).not.toThrow();
});

test("the shared workspace dialog is a titled modal with a named close button", async () => {
  const { Dialog } = await import("./WorkspaceSwitcher");
  const render = (busy: boolean) =>
    renderToStaticMarkup(
      createElement(Dialog, {
        title: "Connection profiles",
        busy,
        onClose: () => {},
        className: "im-dialog",
        closeLabel: "Close index dialog",
        children: createElement("p", null, "Body"),
      }),
    );
  const html = render(false);
  expect(html).toContain('role="dialog"');
  expect(html).toContain('aria-modal="true"');
  expect(html).toContain('class="ws-dialog im-dialog"');
  const title = html.match(/aria-labelledby="([^"]+)"/)?.[1];
  expect(html).toContain(`id="${title}">Connection profiles</h2>`);
  expect(html).toContain('aria-label="Close index dialog"');
  expect(html).toContain("<p>Body</p>");
  expect(render(true)).toMatch(
    /aria-label="Close index dialog"[^>]*disabled=""/,
  );
});
