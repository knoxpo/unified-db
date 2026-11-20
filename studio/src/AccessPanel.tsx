import { useId, useState, type FormEvent } from "react";
import {
  KeyRound,
  Plus,
  Save,
  ShieldCheck,
  Trash2,
  Users,
  X,
} from "lucide-react";
import { isLosslessNumber, parse, stringify } from "lossless-json";
import { Select } from "./Select";
import "./access-panel.css";

type Policy = Record<string, unknown> & {
  read?: boolean;
  write?: boolean;
  export_volatile?: boolean;
  constraint_probe?: boolean;
  denied_fields?: string[];
  denied_paths?: Record<string, string[]>;
  using?: unknown;
  check?: unknown;
};
type Role = {
  tenant: string;
  name: string;
  parents: string[];
  grants: Record<string, Policy>;
};
type Membership = { tenant: string; principal: string; roles: string[] };
type Grant = {
  tenant: string;
  principal: string;
  resource: string;
  policy: Policy;
};
export type AccessCatalog = {
  tables?: { name: string; columns: { name: string }[] }[];
  routines?: { name: string }[];
  roles?: Role[];
  memberships?: Membership[];
  grants?: Grant[];
};
export type PolicyDraft = {
  base: Policy;
  read: boolean;
  write: boolean;
  export_volatile: boolean;
  constraint_probe: boolean;
  fields: string;
  paths: string;
  using: string;
  check: string;
};
const json = (value: unknown) => stringify(value, null, 2) ?? "null";
const names = (value: string) => [
  ...new Set(
    value
      .split(",")
      .map((name) => name.trim())
      .filter(Boolean),
  ),
];
const blankPolicy = (): PolicyDraft => policyDraft({});
export function policyDraft(policy: Policy): PolicyDraft {
  return {
    base: policy,
    read: policy.read === true,
    write: policy.write === true,
    export_volatile: policy.export_volatile === true,
    constraint_probe: policy.constraint_probe === true,
    fields: (policy.denied_fields ?? []).join(", "),
    paths: json(policy.denied_paths ?? {}),
    using: json(policy.using ?? null),
    check: json(policy.check ?? null),
  };
}
function expression(text: string, label: string): unknown {
  const value = parse(text);
  if (
    value !== null &&
    (typeof value !== "object" ||
      Array.isArray(value) ||
      isLosslessNumber(value))
  )
    throw new Error(`${label} must be an expression object or null.`);
  return value;
}
export function policyValue(draft: PolicyDraft): Policy {
  const paths = parse(draft.paths);
  if (
    !paths ||
    typeof paths !== "object" ||
    Array.isArray(paths) ||
    Object.values(paths).some(
      (value) =>
        !Array.isArray(value) || value.some((path) => typeof path !== "string"),
    )
  ) {
    throw new Error(
      'Denied paths must map column names to arrays of paths, for example {"document":["$.secret"]}.',
    );
  }
  return {
    ...draft.base,
    read: draft.read,
    write: draft.write,
    export_volatile: draft.export_volatile,
    constraint_probe: draft.constraint_probe,
    denied_fields: names(draft.fields),
    denied_paths: paths as Record<string, string[]>,
    using: expression(draft.using, "USING"),
    check: expression(draft.check, "CHECK"),
  };
}
export function conditionValue(
  field: string,
  operator: string,
  type: string,
  value: string,
): unknown {
  if (!field) throw new Error("Choose a field for this condition.");
  const column = { Column: field };
  if (operator === "IsNull") return { IsNull: column };
  if (operator === "IsNotNull") return { Not: { IsNull: column } };
  let literal: unknown;
  if (type === "Text") literal = { Text: value };
  else if (type === "Null") literal = "Null";
  else if (type === "Bool") {
    if (value !== "true" && value !== "false")
      throw new Error("Boolean values must be true or false.");
    literal = { Bool: value === "true" };
  } else if (type === "Int") {
    if (!/^-?(?:0|[1-9]\d*)$/.test(value))
      throw new Error("Enter an integer without decimals or separators.");
    literal = parse(`{"Int":${value}}`);
  } else if (type === "Json") literal = { Json: parse(value) };
  else throw new Error("Unsupported condition value type.");
  if (!["Eq", "Ne", "Lt", "Le", "Gt", "Ge"].includes(operator))
    throw new Error("Unsupported condition operator.");
  return {
    Binary: { left: column, op: operator, right: { Literal: literal } },
  };
}
function sampleRow(text: string): unknown {
  const row = parse(text);
  if (
    row !== null &&
    (typeof row !== "object" || Array.isArray(row) || isLosslessNumber(row))
  )
    throw new Error("A sample row must be a tagged-value object or null.");
  return row;
}
function errorText(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}
function identity(tenant: string, name: string) {
  return `${tenant.length}:${tenant}${name}`;
}

export function filterMemberships(
  memberships: Membership[],
  query: string,
): Membership[] {
  const text = query.trim().toLowerCase();
  return memberships.filter(
    (member) =>
      !text ||
      [member.tenant, member.principal, ...member.roles].some((value) =>
        value.toLowerCase().includes(text),
      ),
  );
}

export function membershipChange(
  tenant: string,
  principal: string,
  roles: string[],
  catalogRoles: Role[],
): unknown {
  if (!tenant || !principal.trim())
    throw Error("Choose a tenant and enter an authenticated principal.");
  const selected = [...new Set(roles)].sort();
  if (
    selected.some(
      (name) =>
        !catalogRoles.some(
          (role) => role.tenant === tenant && role.name === name,
        ),
    )
  )
    throw Error(
      "Some assigned roles are unavailable in this tenant. Reload roles or remove those assignments.",
    );
  return { RoleChange: { Membership: { tenant, principal, roles: selected } } };
}

function sameRoles(a: string[], b: string[]): boolean {
  const left = [...new Set(a)].sort(),
    right = [...new Set(b)].sort();
  return (
    left.length === right.length &&
    left.every((role, index) => role === right[index])
  );
}

function PolicyEditor({
  value,
  onChange,
  fields,
  routine = false,
}: {
  value: PolicyDraft;
  onChange: (value: PolicyDraft) => void;
  fields: string[];
  routine?: boolean;
}) {
  const id = useId();
  const [field, setField] = useState("");
  const [operator, setOperator] = useState("Eq");
  const [type, setType] = useState("Text");
  const [literal, setLiteral] = useState("");
  const [target, setTarget] = useState("using");
  const [join, setJoin] = useState("replace");
  const [error, setError] = useState("");
  const change = (key: keyof PolicyDraft, next: unknown) =>
    onChange({ ...value, [key]: next });
  function addCondition() {
    try {
      const next = conditionValue(
        fields.includes(field) ? field : (fields[0] ?? ""),
        operator,
        type,
        literal,
      );
      const old = expression(
        target === "using" ? value.using : value.check,
        target,
      );
      const combined =
        old === null || join === "replace"
          ? next
          : { Binary: { left: old, op: join, right: next } };
      change(target as "using" | "check", json(combined));
      setError("");
    } catch (error) {
      setError(errorText(error));
    }
  }
  return (
    <div className="access-policy">
      <div className="access-switches">
        {(
          [
            ["read", routine ? "Execute routine" : "Read records"],
            ["write", "Write records"],
            ["export_volatile", "Export memory-only records"],
            ["constraint_probe", "Allow constraint probes"],
          ] as const
        ).map(([key, label]) => (
          <label key={key}>
            <input
              type="checkbox"
              checked={value[key]}
              disabled={routine && key !== "read"}
              onChange={(event) => change(key, event.target.checked)}
            />
            {label}
          </label>
        ))}
      </div>
      <p className="access-note">
        {routine
          ? "Routine access uses Execute. Table restrictions are not evaluated for a routine grant."
          : "Filtered writes require an explicit constraint-probe grant. Export requires separate permission and the normal read/write grants."}
      </p>
      {!routine && (
        <>
          <label className="access-field">
            Denied fields
            <input
              value={value.fields}
              onChange={(event) => change("fields", event.target.value)}
              placeholder="secret, internal_note"
            />
          </label>
          <details className="access-condition">
            <summary>Build a row condition</summary>
            <div className="access-condition-grid">
              <div className="access-field">
                <span>Field</span>
                <Select
                  label={`${id} condition field`}
                  value={fields.includes(field) ? field : (fields[0] ?? "")}
                  options={fields.map((name) => ({ value: name, label: name }))}
                  onChange={setField}
                />
              </div>
              <div className="access-field">
                <span>Comparison</span>
                <Select
                  label={`${id} condition comparison`}
                  value={operator}
                  options={[
                    ["Eq", "Equals"],
                    ["Ne", "Does not equal"],
                    ["Lt", "Less than"],
                    ["Le", "Less than or equal"],
                    ["Gt", "Greater than"],
                    ["Ge", "Greater than or equal"],
                    ["IsNull", "Is NULL"],
                    ["IsNotNull", "Is not NULL"],
                  ].map(([value, label]) => ({ value, label }))}
                  onChange={setOperator}
                />
              </div>
              {!operator.startsWith("Is") && (
                <>
                  <div className="access-field">
                    <span>Value type</span>
                    <Select
                      label={`${id} condition value type`}
                      value={type}
                      options={["Text", "Int", "Bool", "Null", "Json"].map(
                        (value) => ({ value, label: value }),
                      )}
                      onChange={(next) => {
                        setType(next);
                        setLiteral(
                          next === "Bool"
                            ? "true"
                            : next === "Json"
                              ? "{}"
                              : "",
                        );
                      }}
                    />
                  </div>
                  <label className="access-field">
                    Value
                    <input
                      value={literal}
                      disabled={type === "Null"}
                      placeholder={
                        type === "Bool"
                          ? "true or false"
                          : type === "Int"
                            ? "Exact integer"
                            : "Literal value"
                      }
                      onChange={(event) => setLiteral(event.target.value)}
                    />
                  </label>
                </>
              )}
              <div className="access-field">
                <span>Apply to</span>
                <Select
                  label={`${id} condition target`}
                  value={target}
                  options={[
                    { value: "using", label: "USING: existing rows" },
                    { value: "check", label: "CHECK: new rows" },
                  ]}
                  onChange={setTarget}
                />
              </div>
              <div className="access-field">
                <span>Combine</span>
                <Select
                  label={`${id} condition combination`}
                  value={join}
                  options={[
                    { value: "replace", label: "Replace expression" },
                    { value: "And", label: "Append AND" },
                    { value: "Or", label: "Append OR" },
                  ]}
                  onChange={setJoin}
                />
              </div>
            </div>
            <button
              type="button"
              className="button compact"
              disabled={!fields.length}
              onClick={addCondition}
            >
              <Plus size={14} />
              Apply condition to draft
            </button>
            {error && (
              <p role="alert" className="access-inline-error">
                {error}
              </p>
            )}
          </details>
        </>
      )}
      <details className="access-advanced">
        <summary>Advanced policy expressions</summary>
        <p className="access-note">
          Core expression JSON preserves the complete expression. Use null to
          remove a filter. Numbers retain their exact text.
        </p>
        <div className="access-grid">
          <label className="access-field">
            USING: allowed existing rows
            <textarea
              className="access-json"
              spellCheck={false}
              value={value.using}
              onChange={(event) => change("using", event.target.value)}
            />
          </label>
          <label className="access-field">
            CHECK: allowed new rows
            <textarea
              className="access-json"
              spellCheck={false}
              value={value.check}
              onChange={(event) => change("check", event.target.value)}
            />
          </label>
          <label className="access-field access-span">
            Denied JSON paths
            <textarea
              className="access-json"
              spellCheck={false}
              value={value.paths}
              onChange={(event) => change("paths", event.target.value)}
            />
          </label>
        </div>
      </details>
    </div>
  );
}

export function AccessPanel({
  catalog,
  run,
  busy,
}: {
  catalog: AccessCatalog;
  run: (operation: unknown) => Promise<unknown>;
  busy: boolean;
}) {
  const [tab, setTab] = useState("roles");
  const [filter, setFilter] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [result, setResult] = useState("");
  const [editingRole, setEditingRole] = useState(false);
  const [roleName, setRoleName] = useState("");
  const [roleTenant, setRoleTenant] = useState("");
  const [parents, setParents] = useState<string[]>([]);
  const [roleGrants, setRoleGrants] = useState<
    { resource: string; policy: PolicyDraft }[]
  >([]);
  const [deleteRole, setDeleteRole] = useState(false);
  const [memberTenant, setMemberTenant] = useState("");
  const [memberPrincipal, setMemberPrincipal] = useState("");
  const [memberRoles, setMemberRoles] = useState<string[]>([]);
  const [loadedMembership, setLoadedMembership] = useState<Membership>();
  const [memberSearch, setMemberSearch] = useState("");
  const [memberRoleSearch, setMemberRoleSearch] = useState("");
  const [grantTenant, setGrantTenant] = useState("");
  const [grantPrincipal, setGrantPrincipal] = useState("");
  const [grantResource, setGrantResource] = useState("");
  const [grantPolicy, setGrantPolicy] = useState<PolicyDraft>(blankPolicy);
  const [editingGrant, setEditingGrant] = useState(false);
  const [checkTenant, setCheckTenant] = useState("");
  const [checkPrincipal, setCheckPrincipal] = useState("");
  const [checkResource, setCheckResource] = useState("");
  const [checkWrite, setCheckWrite] = useState(false);
  const [oldRow, setOldRow] = useState("null");
  const [newRow, setNewRow] = useState("null");
  const roles = catalog.roles ?? [];
  const memberships = catalog.memberships ?? [];
  const tenants = [
    ...new Set([
      ...roles.map((role) => role.tenant),
      ...memberships.map((member) => member.tenant),
      ...(catalog.grants ?? []).map((grant) => grant.tenant),
    ]),
  ].sort();
  const memberSaved = memberships.find(
    (member) =>
      member.tenant === memberTenant && member.principal === memberPrincipal,
  );
  const memberConflict = Boolean(memberSaved && !loadedMembership);
  const memberStale = Boolean(
    loadedMembership &&
      (!memberSaved || !sameRoles(memberSaved.roles, loadedMembership.roles)),
  );
  const memberDirty = loadedMembership
    ? !sameRoles(memberRoles, loadedMembership.roles)
    : memberRoles.length > 0;
  const tenantRoles = roles.filter((role) => role.tenant === memberTenant);
  const memberAvailable = tenantRoles.filter(
    (role) =>
      !memberRoleSearch.trim() ||
      [role.name, ...role.parents].some((value) =>
        value.toLowerCase().includes(memberRoleSearch.trim().toLowerCase()),
      ),
  );
  const listedMembers = filterMemberships(memberships, memberSearch);
  const resources = [
    ...(catalog.tables ?? []).map((table) => ({
      value: table.name,
      label: table.name,
    })),
    ...(catalog.routines ?? []).map((routine) => ({
      value: `@routine:${routine.name}`,
      label: `${routine.name} · routine`,
    })),
  ];
  const withResource = (current: string) =>
    resources.some((resource) => resource.value === current) || !current
      ? resources
      : [...resources, { value: current, label: `${current} · unavailable` }];
  const activeResource = (current: string) =>
    current || resources[0]?.value || "";
  const fields = (resource: string) =>
    catalog.tables
      ?.find((table) => table.name === resource)
      ?.columns.map((column) => column.name) ?? [];
  const working = busy || pending;
  async function submit(build: () => unknown, message: string) {
    if (working) return false;
    setPending(true);
    setError("");
    setNotice("");
    setResult("");
    try {
      const operation = stringify(build());
      if (!operation) throw new Error("The operation could not be encoded.");
      const response = await run(operation);
      if (
        response &&
        typeof response === "object" &&
        "ok" in response &&
        response.ok === false
      ) {
        throw new Error(
          "error" in response
            ? String(response.error)
            : "The server rejected the operation.",
        );
      }
      setResult(
        response &&
          typeof response === "object" &&
          "raw" in response &&
          typeof response.raw === "string"
          ? response.raw
          : json(response),
      );
      setNotice(message);
      return true;
    } catch (error) {
      setError(errorText(error));
      return false;
    } finally {
      setPending(false);
    }
  }
  function loadRole(role?: Role) {
    setEditingRole(Boolean(role));
    setDeleteRole(false);
    setRoleName(role?.name ?? "");
    setRoleTenant(role?.tenant ?? "");
    setParents(role?.parents ?? []);
    setRoleGrants(
      Object.entries(role?.grants ?? {}).map(([resource, policy]) => ({
        resource,
        policy: policyDraft(policy),
      })),
    );
    setError("");
    setNotice("");
  }
  function loadMembership(member?: Membership) {
    setLoadedMembership(
      member ? { ...member, roles: [...member.roles] } : undefined,
    );
    setMemberTenant(member?.tenant ?? "");
    setMemberPrincipal(member?.principal ?? "");
    setMemberRoles([...(member?.roles ?? [])]);
    setMemberRoleSearch("");
    setError("");
    setNotice("");
  }
  function selectMemberRole(name: string, selected: boolean) {
    setMemberRoles((current) =>
      selected
        ? [...new Set([...current, name])]
        : current.filter((role) => role !== name),
    );
    setNotice("");
  }
  function saveRole(event: FormEvent) {
    event.preventDefault();
    void submit(() => {
      const grants = Object.fromEntries(
        roleGrants.map((grant) => {
          if (!grant.resource)
            throw new Error("Choose a resource for every role grant.");
          return [grant.resource, policyValue(grant.policy)];
        }),
      );
      if (Object.keys(grants).length !== roleGrants.length)
        throw new Error("A role cannot contain duplicate resource grants.");
      return {
        RoleChange: {
          Save: { name: roleName, tenant: roleTenant, parents, grants },
        },
      };
    }, "Role saved. Effective permissions are revalidated by the core.");
  }
  function changeTab(next: string) {
    setTab(next);
    setError("");
    setNotice("");
    setResult("");
  }
  const filteredRoles = roles.filter(
    (role) =>
      !filter ||
      role.tenant.toLowerCase().includes(filter.toLowerCase()) ||
      role.name.toLowerCase().includes(filter.toLowerCase()),
  );
  return (
    <section className="access-panel" aria-label="Access control">
      <div className="access-heading">
        <ShieldCheck size={18} />
        <h1>Access control</h1>
        <span>Tenant-scoped permissions</span>
      </div>
      <div
        className="access-tabs"
        role="tablist"
        aria-label="Access sections"
        onKeyDown={(event) => {
          const tabs = Array.from(
            event.currentTarget.querySelectorAll<HTMLButtonElement>(
              '[role="tab"]',
            ),
          );
          const current = tabs.indexOf(event.target as HTMLButtonElement);
          let next = current;
          if (event.key === "ArrowRight") next = (current + 1) % tabs.length;
          else if (event.key === "ArrowLeft")
            next = (current + tabs.length - 1) % tabs.length;
          else if (event.key === "Home") next = 0;
          else if (event.key === "End") next = tabs.length - 1;
          else return;
          event.preventDefault();
          tabs[next]?.click();
          tabs[next]?.focus();
        }}
      >
        {[
          ["roles", "Roles & inheritance"],
          ["memberships", "Memberships"],
          ["grants", "Direct grants"],
          ["check", "Policy checker"],
        ].map(([value, label]) => (
          <button
            key={value}
            type="button"
            role="tab"
            aria-selected={tab === value}
            tabIndex={tab === value ? 0 : -1}
            className={tab === value ? "active" : ""}
            onClick={() => changeTab(value)}
          >
            {label}
          </button>
        ))}
      </div>
      <details className="access-rules">
        <summary>How effective access is resolved</summary>
        <p>
          A direct policy overrides inherited roles for that resource, including
          a direct denial. Without a direct policy, one complete inherited grant
          may authorize an operation. Field and JSON-path denials override
          inherited allows. Existing-row and new-row checks must pass within the
          same authorizing grant.
        </p>
        <p>
          Roles stay within one tenant. Cycles and inheritance deeper than 16
          levels are rejected. Certificates and root administrator authority
          remain host-controlled.
        </p>
      </details>
      {error && (
        <div className="access-message access-error" role="alert">
          {error}
        </div>
      )}
      {notice && (
        <div className="access-message access-success" role="status">
          {notice}
        </div>
      )}
      <div
        className="access-layout"
        role="tabpanel"
        aria-label={
          tab === "roles"
            ? "Roles and inheritance"
            : tab === "memberships"
              ? "Memberships"
              : tab === "grants"
                ? "Direct grants"
                : "Policy checker"
        }
      >
        {tab === "roles" && (
          <>
            <aside className="access-list">
              <div className="access-list-tools">
                <input
                  aria-label="Filter roles"
                  placeholder="Find role or tenant…"
                  value={filter}
                  onChange={(event) => setFilter(event.target.value)}
                />
                <button
                  type="button"
                  className="icon bordered"
                  title="New role"
                  aria-label="New role"
                  disabled={working}
                  onClick={() => loadRole()}
                >
                  <Plus size={16} />
                </button>
              </div>
              {filteredRoles.map((role) => (
                <button
                  type="button"
                  key={identity(role.tenant, role.name)}
                  disabled={working}
                  className={
                    editingRole &&
                    roleTenant === role.tenant &&
                    roleName === role.name
                      ? "access-list-item selected"
                      : "access-list-item"
                  }
                  onClick={() => loadRole(role)}
                >
                  <span>
                    <KeyRound size={14} />
                    <strong>{role.name}</strong>
                  </span>
                  <small>{role.tenant}</small>
                  <small>
                    {role.parents.length
                      ? `Inherits ${role.parents.join(", ")}`
                      : "No parent roles"}
                  </small>
                </button>
              ))}
              {!filteredRoles.length && (
                <p className="access-empty">
                  No matching roles. Create a tenant-scoped role to begin.
                </p>
              )}
            </aside>
            <div className="access-editor">
              <form onSubmit={saveRole}>
                <fieldset disabled={working}>
                  <div className="access-form-title">
                    <h2>{editingRole ? `Edit ${roleName}` : "Create role"}</h2>
                    {editingRole && (
                      <button
                        type="button"
                        className="button danger compact"
                        onClick={() => setDeleteRole(true)}
                      >
                        <Trash2 size={14} />
                        Delete role
                      </button>
                    )}
                  </div>
                  <div className="access-grid">
                    <label className="access-field">
                      Tenant
                      <input
                        required
                        value={roleTenant}
                        readOnly={editingRole}
                        onChange={(event) => {
                          setRoleTenant(event.target.value);
                          setParents([]);
                        }}
                        placeholder="tenant name"
                      />
                    </label>
                    <label className="access-field">
                      Role name
                      <input
                        required
                        value={roleName}
                        readOnly={editingRole}
                        onChange={(event) => setRoleName(event.target.value)}
                        placeholder="analyst"
                      />
                    </label>
                  </div>
                  <h3>Inherited roles</h3>
                  <div className="access-choice-list">
                    {roles
                      .filter(
                        (role) =>
                          role.tenant === roleTenant && role.name !== roleName,
                      )
                      .map((role) => (
                        <label key={role.name}>
                          <input
                            type="checkbox"
                            checked={parents.includes(role.name)}
                            onChange={(event) =>
                              setParents(
                                event.target.checked
                                  ? [...parents, role.name]
                                  : parents.filter(
                                      (name) => name !== role.name,
                                    ),
                              )
                            }
                          />
                          {role.name}
                        </label>
                      ))}
                    {parents
                      .filter(
                        (name) =>
                          !roles.some(
                            (role) =>
                              role.tenant === roleTenant && role.name === name,
                          ),
                      )
                      .map((name) => (
                        <label key={name}>
                          <input
                            type="checkbox"
                            checked
                            onChange={() =>
                              setParents(
                                parents.filter((parent) => parent !== name),
                              )
                            }
                          />
                          {name}
                          <small>not in catalog</small>
                        </label>
                      ))}
                    {!roles.some(
                      (role) =>
                        role.tenant === roleTenant && role.name !== roleName,
                    ) &&
                      !parents.length && (
                        <p className="access-note">
                          No other roles in this tenant. Parent roles grant
                          their permissions to this role.
                        </p>
                      )}
                  </div>
                  <div className="access-form-title">
                    <h3>Resource grants</h3>
                    <button
                      type="button"
                      className="button compact"
                      disabled={
                        !resources.some(
                          (resource) =>
                            !roleGrants.some(
                              (grant) => grant.resource === resource.value,
                            ),
                        )
                      }
                      onClick={() => {
                        const resource = resources.find(
                          (resource) =>
                            !roleGrants.some(
                              (grant) => grant.resource === resource.value,
                            ),
                        );
                        if (resource)
                          setRoleGrants([
                            ...roleGrants,
                            { resource: resource.value, policy: blankPolicy() },
                          ]);
                      }}
                    >
                      <Plus size={14} />
                      Add grant
                    </button>
                  </div>
                  {roleGrants.map((grant, index) => (
                    <div className="access-grant" key={index}>
                      <div className="access-grant-heading">
                        <div className="access-field">
                          <span>Resource</span>
                          <Select
                            label={`Role grant ${index + 1} resource`}
                            value={grant.resource}
                            options={withResource(grant.resource)}
                            onChange={(resource) =>
                              setRoleGrants(
                                roleGrants.map((item, i) =>
                                  i === index ? { ...item, resource } : item,
                                ),
                              )
                            }
                          />
                        </div>
                        <button
                          type="button"
                          className="icon"
                          title="Remove grant from draft"
                          aria-label={`Remove role grant ${index + 1}`}
                          onClick={() =>
                            setRoleGrants(
                              roleGrants.filter((_, i) => i !== index),
                            )
                          }
                        >
                          <X size={16} />
                        </button>
                      </div>
                      <PolicyEditor
                        value={grant.policy}
                        fields={fields(grant.resource)}
                        routine={grant.resource.startsWith("@routine:")}
                        onChange={(policy) =>
                          setRoleGrants(
                            roleGrants.map((item, i) =>
                              i === index ? { ...item, policy } : item,
                            ),
                          )
                        }
                      />
                    </div>
                  ))}
                  {!roleGrants.length && (
                    <p className="access-note">
                      This role has no direct resource grants. It can still
                      inherit permissions from its parent roles.
                    </p>
                  )}
                  <div className="access-actions">
                    <button className="button primary" type="submit">
                      <Save size={15} />
                      {working ? "Saving…" : "Save role"}
                    </button>
                  </div>
                  {deleteRole && (
                    <div className="access-delete-confirm" role="alert">
                      <p>
                        Delete role <strong>{roleName}</strong> in tenant{" "}
                        <strong>{roleTenant}</strong>? The core rejects
                        deletion when dependencies remain.
                      </p>
                      <div>
                        <button
                          type="button"
                          className="button secondary compact"
                          onClick={() => setDeleteRole(false)}
                        >
                          Keep role
                        </button>
                        <button
                          type="button"
                          className="button danger compact"
                          onClick={() =>
                            void submit(
                              () => ({
                                RoleChange: {
                                  Remove: {
                                    tenant: roleTenant,
                                    name: roleName,
                                  },
                                },
                              }),
                              "Role deleted.",
                            ).then((saved) => {
                              if (saved) {
                                loadRole();
                                setNotice("Role deleted.");
                              }
                            })
                          }
                        >
                          Confirm role deletion
                        </button>
                      </div>
                    </div>
                  )}
                </fieldset>
              </form>
            </div>
          </>
        )}
        {tab === "memberships" && (
          <>
            <aside className="access-list access-membership-list">
              <div className="access-list-title">
                <Users size={15} />
                Users and role memberships
                <span>{memberships.length}</span>
              </div>
              <div className="access-list-tools">
                <input
                  aria-label="Search memberships"
                  placeholder="Find user, tenant or role…"
                  value={memberSearch}
                  onChange={(event) => setMemberSearch(event.target.value)}
                />
                <button
                  type="button"
                  className="icon bordered"
                  aria-label="New membership"
                  title="New membership"
                  disabled={working}
                  onClick={() => loadMembership()}
                >
                  <Plus size={16} />
                </button>
              </div>
              {listedMembers.map((member) => (
                <button
                  type="button"
                  className={
                    loadedMembership?.tenant === member.tenant &&
                    loadedMembership.principal === member.principal
                      ? "access-list-item selected"
                      : "access-list-item"
                  }
                  disabled={working}
                  key={identity(member.tenant, member.principal)}
                  onClick={() => loadMembership(member)}
                >
                  <span>
                    <Users size={14} />
                    <strong>{member.principal}</strong>
                  </span>
                  <small>Tenant: {member.tenant}</small>
                  <small>
                    {member.roles.length
                      ? `Assigned: ${member.roles.join(", ")}`
                      : "No assigned roles"}
                  </small>
                </button>
              ))}
              {!listedMembers.length && (
                <p className="access-empty">
                  {memberships.length
                    ? "No memberships match this search."
                    : "No saved role memberships. Assign a tenant's roles to an authenticated principal."}
                </p>
              )}
            </aside>
            <div className="access-editor">
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  void submit(() => {
                    if (memberConflict)
                      throw Error(
                        "Load the existing membership before replacing its assigned roles.",
                      );
                    if (memberStale)
                      throw Error(
                        "This membership changed on the server. Reload it before saving.",
                      );
                    return membershipChange(
                      memberTenant,
                      memberPrincipal,
                      memberRoles,
                      roles,
                    );
                  }, `Membership saved for ${memberPrincipal} in ${memberTenant}.`).then(
                    (saved) => {
                      if (saved)
                        setLoadedMembership({
                          tenant: memberTenant,
                          principal: memberPrincipal,
                          roles: [...memberRoles],
                        });
                    },
                  );
                }}
              >
                <fieldset disabled={working}>
                  <div className="access-form-title">
                    <h2>
                      {loadedMembership
                        ? "Edit role membership"
                        : "Assign roles to a user"}
                    </h2>
                    {loadedMembership && (
                      <button
                        type="button"
                        className="button compact"
                        onClick={() => loadMembership()}
                      >
                        New membership
                      </button>
                    )}
                  </div>
                  <p className="access-note">
                    Use the tenant and principal authenticated by the host's
                    client certificate. Certificate identities and administrator
                    authority remain host-controlled.
                  </p>
                  <div className="access-grid">
                    <div className="access-field">
                      <span>Tenant scope</span>
                      {loadedMembership ? (
                        <input
                          aria-label="Membership tenant"
                          readOnly
                          value={memberTenant}
                        />
                      ) : (
                        <Select
                          searchable
                          label="Membership tenant"
                          value={memberTenant}
                          placeholder="Choose tenant"
                          options={tenants.map((tenant) => ({
                            value: tenant,
                            label: tenant,
                          }))}
                          onChange={(tenant) => {
                            setMemberTenant(tenant);
                            setMemberRoles([]);
                            setMemberRoleSearch("");
                            setNotice("");
                          }}
                        />
                      )}
                    </div>
                    <label className="access-field">
                      User / principal
                      <input
                        required
                        aria-label="Membership principal"
                        readOnly={Boolean(loadedMembership)}
                        value={memberPrincipal}
                        placeholder="Authenticated principal name"
                        onChange={(event) => {
                          setMemberPrincipal(event.target.value);
                          setMemberRoles([]);
                          setNotice("");
                        }}
                      />
                    </label>
                  </div>
                  {memberConflict && (
                    <div className="access-membership-alert" role="status">
                      <p>
                        This user already has a membership in this tenant. Load
                        its current roles before editing.
                      </p>
                      <button
                        type="button"
                        className="button compact"
                        onClick={() => loadMembership(memberSaved)}
                      >
                        Load existing membership
                      </button>
                    </div>
                  )}
                  {memberStale && (
                    <div className="access-membership-alert" role="alert">
                      <p>
                        The saved membership changed. Reload its current
                        assignments before saving.
                      </p>
                      {memberSaved && (
                        <button
                          type="button"
                          className="button compact"
                          onClick={() => loadMembership(memberSaved)}
                        >
                          Reload membership
                        </button>
                      )}
                    </div>
                  )}
                  <div className="access-membership-summary">
                    <strong>
                      Assigned roles <span>{memberRoles.length}</span>
                    </strong>
                    <small>
                      {memberTenant
                        ? `Scope: ${memberTenant}`
                        : "Choose a tenant to see its roles"}
                    </small>
                  </div>
                  <div
                    className="access-assigned-roles"
                    aria-label="Assigned membership roles"
                  >
                    {memberRoles.length ? (
                      memberRoles.map((name) => (
                        <button
                          key={name}
                          type="button"
                          aria-label={`Remove assigned role ${name}`}
                          onClick={() => selectMemberRole(name, false)}
                        >
                          <KeyRound size={12} />
                          <span>
                            {name}
                            {!tenantRoles.some((role) => role.name === name)
                              ? " · unavailable"
                              : ""}
                          </span>
                          <X size={12} />
                        </button>
                      ))
                    ) : (
                      <span>No roles selected</span>
                    )}
                  </div>
                  <div className="access-membership-toolbar">
                    <label className="access-field">
                      <span>
                        Available roles{" "}
                        {memberTenant ? `in ${memberTenant}` : "by tenant"}
                      </span>
                      <input
                        aria-label="Search tenant roles"
                        placeholder="Find role or inherited role…"
                        value={memberRoleSearch}
                        onChange={(event) =>
                          setMemberRoleSearch(event.target.value)
                        }
                      />
                    </label>
                    <small>{memberAvailable.length} shown</small>
                  </div>
                  <div
                    className="access-membership-roles"
                    role="group"
                    aria-label="Roles available in selected tenant"
                  >
                    {memberTenant && !memberPrincipal.trim() && (
                      <p className="access-note">
                        Enter an authenticated principal above to assign roles.
                      </p>
                    )}
                    {memberAvailable.map((role) => (
                      <label
                        key={role.name}
                        data-selected={memberRoles.includes(role.name)}
                        data-disabled={
                          !memberPrincipal.trim() ||
                          memberConflict ||
                          memberStale
                        }
                      >
                        <input
                          type="checkbox"
                          aria-label={`Assign role ${role.name}`}
                          checked={memberRoles.includes(role.name)}
                          disabled={
                            !memberPrincipal.trim() ||
                            memberConflict ||
                            memberStale
                          }
                          onChange={(event) =>
                            selectMemberRole(role.name, event.target.checked)
                          }
                        />
                        <span>
                          <strong>{role.name}</strong>
                          <small>
                            {role.parents.length
                              ? `Inherits ${role.parents.join(", ")}`
                              : "No parent roles"}
                          </small>
                          <small>
                            {Object.keys(role.grants).length} direct resource
                            grant
                            {Object.keys(role.grants).length === 1 ? "" : "s"}
                          </small>
                        </span>
                      </label>
                    ))}
                    {!memberAvailable.length && (
                      <p className="access-note">
                        {!memberTenant
                          ? "Choose a tenant scope to see available roles."
                          : tenantRoles.length
                            ? "No roles match this search."
                            : "This tenant has no roles. Create a tenant-scoped role in Roles & inheritance first."}
                      </p>
                    )}
                  </div>
                  <p className="access-note">
                    {loadedMembership && !memberRoles.length
                      ? "Saving with no roles clears this user's role assignments in this tenant. Direct resource grants remain effective."
                      : "Selected roles include their inherited permissions. Direct resource policies continue to override inherited grants."}
                  </p>
                  <div className="access-actions">
                    <button
                      className="button primary"
                      type="submit"
                      disabled={
                        !memberTenant ||
                        !memberPrincipal.trim() ||
                        !memberDirty ||
                        memberConflict ||
                        memberStale
                      }
                    >
                      <Save size={15} />
                      {loadedMembership && !memberRoles.length
                        ? "Save with no roles"
                        : "Save membership"}
                    </button>
                  </div>
                </fieldset>
              </form>
            </div>
          </>
        )}
        {tab === "grants" && (
          <>
            <aside className="access-list">
              <div className="access-list-tools">
                <span>Direct resource grants</span>
                <button
                  type="button"
                  className="icon bordered"
                  title="New direct grant"
                  aria-label="New direct grant"
                  disabled={working}
                  onClick={() => {
                    setEditingGrant(false);
                    setGrantTenant("");
                    setGrantPrincipal("");
                    setGrantResource("");
                    setGrantPolicy(blankPolicy());
                  }}
                >
                  <Plus size={16} />
                </button>
              </div>
              {(catalog.grants ?? []).map((grant) => (
                <button
                  type="button"
                  className="access-list-item"
                  disabled={working}
                  key={`${identity(grant.tenant, grant.principal)}:${grant.resource}`}
                  onClick={() => {
                    setEditingGrant(true);
                    setGrantTenant(grant.tenant);
                    setGrantPrincipal(grant.principal);
                    setGrantResource(grant.resource);
                    setGrantPolicy(policyDraft(grant.policy));
                  }}
                >
                  <strong>{grant.principal}</strong>
                  <small>
                    {grant.tenant} · {grant.resource}
                  </small>
                  <small>
                    {grant.policy.read || grant.policy.write
                      ? "Direct policy overrides roles"
                      : "Direct denial overrides roles"}
                  </small>
                </button>
              ))}
              {!catalog.grants?.length && (
                <p className="access-empty">
                  No direct grants. Effective access may come from roles.
                </p>
              )}
            </aside>
            <div className="access-editor">
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  void submit(
                    () => ({
                      Grant: {
                        principal: grantPrincipal,
                        tenant: grantTenant,
                        table: activeResource(grantResource),
                        policy: policyValue(grantPolicy),
                      },
                    }),
                    "Direct policy saved.",
                  );
                }}
              >
                <fieldset disabled={working}>
                  <h2>
                    {editingGrant
                      ? "Edit direct policy"
                      : "Create direct grant"}
                  </h2>
                  <div className="access-grid">
                    <label className="access-field">
                      Tenant
                      <input
                        required
                        readOnly={editingGrant}
                        value={grantTenant}
                        onChange={(event) => setGrantTenant(event.target.value)}
                      />
                    </label>
                    <label className="access-field">
                      Principal
                      <input
                        required
                        readOnly={editingGrant}
                        value={grantPrincipal}
                        onChange={(event) =>
                          setGrantPrincipal(event.target.value)
                        }
                      />
                    </label>
                    <div className="access-field access-span">
                      <span>Resource</span>
                      <Select
                        label="Direct grant resource"
                        value={activeResource(grantResource)}
                        options={withResource(grantResource)}
                        disabled={editingGrant}
                        onChange={setGrantResource}
                      />
                    </div>
                  </div>
                  <p className="access-note">
                    A direct policy replaces inherited permissions for this
                    resource. With Read and Write unchecked, it explicitly
                    denies table access.
                  </p>
                  <PolicyEditor
                    value={grantPolicy}
                    fields={fields(activeResource(grantResource))}
                    routine={activeResource(grantResource).startsWith(
                      "@routine:",
                    )}
                    onChange={setGrantPolicy}
                  />
                  <div className="access-actions">
                    <button
                      type="submit"
                      className="button primary"
                      disabled={!activeResource(grantResource)}
                    >
                      <Save size={15} />
                      Save direct policy
                    </button>
                  </div>
                </fieldset>
              </form>
            </div>
          </>
        )}
        {tab === "check" && (
          <div className="access-editor access-check-editor">
            <form
              onSubmit={(event) => {
                event.preventDefault();
                void submit(
                  () => ({
                    CheckPolicy: {
                      check: {
                        principal: checkPrincipal,
                        tenant: checkTenant,
                        resource: activeResource(checkResource),
                        write: activeResource(checkResource).startsWith(
                          "@routine:",
                        )
                          ? false
                          : checkWrite,
                        old: sampleRow(oldRow),
                        new: sampleRow(newRow),
                      },
                    },
                  }),
                  "Policy evaluated without saving changes.",
                );
              }}
            >
              <fieldset disabled={working}>
                <h2>Check effective access</h2>
                <p className="access-note">
                  Inspect which direct policy or inherited grants apply.
                  Optional sample rows use the core's tagged values and do not
                  mutate records.
                </p>
                <div className="access-grid">
                  <label className="access-field">
                    Tenant
                    <input
                      required
                      value={checkTenant}
                      onChange={(event) => setCheckTenant(event.target.value)}
                    />
                  </label>
                  <label className="access-field">
                    Principal
                    <input
                      required
                      value={checkPrincipal}
                      onChange={(event) =>
                        setCheckPrincipal(event.target.value)
                      }
                    />
                  </label>
                  <div className="access-field">
                    <span>Resource</span>
                    <Select
                      label="Policy check resource"
                      value={activeResource(checkResource)}
                      options={resources}
                      onChange={setCheckResource}
                    />
                  </div>
                  <label className="access-check">
                    <input
                      type="checkbox"
                      checked={
                        !activeResource(checkResource).startsWith(
                          "@routine:",
                        ) && checkWrite
                      }
                      disabled={activeResource(checkResource).startsWith(
                        "@routine:",
                      )}
                      onChange={(event) => setCheckWrite(event.target.checked)}
                    />
                    {activeResource(checkResource).startsWith("@routine:")
                      ? "Check routine execution"
                      : "Check a write operation"}
                  </label>
                  <label className="access-field">
                    Sample existing row
                    <textarea
                      className="access-json"
                      spellCheck={false}
                      value={oldRow}
                      onChange={(event) => setOldRow(event.target.value)}
                    />
                  </label>
                  <label className="access-field">
                    Sample new row
                    <textarea
                      className="access-json"
                      spellCheck={false}
                      value={newRow}
                      onChange={(event) => setNewRow(event.target.value)}
                    />
                  </label>
                </div>
                <div className="access-actions">
                  <button
                    className="button primary"
                    type="submit"
                    disabled={!activeResource(checkResource)}
                  >
                    <ShieldCheck size={15} />
                    Evaluate policy
                  </button>
                </div>
              </fieldset>
            </form>
          </div>
        )}
      </div>
      {result && (
        <details className="access-result">
          <summary>Last operation response</summary>
          <pre>{result}</pre>
        </details>
      )}
    </section>
  );
}
