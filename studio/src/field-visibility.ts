type Policy = { denied_fields?: string[]; [key: string]: unknown };
export type VisibilityRole = {
  tenant: string;
  name: string;
  parents: string[];
  grants: Record<string, Policy>;
};

export const roleLabel = (role: VisibilityRole) =>
  role.tenant ? `${role.tenant} / ${role.name}` : role.name;

/** Only a role with a grant on the collection can read it at all, so only those can hide a field. */
export function grantingRoles(roles: VisibilityRole[], table: string) {
  return roles.filter((role) => table in role.grants);
}

export const hidesField = (
  role: VisibilityRole,
  table: string,
  field: string,
) => role.grants[table]?.denied_fields?.includes(field) === true;

/** The role saved again with one field added to or removed from its grant's denied fields. */
export function setFieldHidden(
  role: VisibilityRole,
  table: string,
  field: string,
  hidden: boolean,
) {
  const grant = role.grants[table];
  if (!grant) throw Error(`${roleLabel(role)} has no grant on ${table}.`);
  const others = (grant.denied_fields ?? []).filter((name) => name !== field);
  return {
    RoleChange: {
      Save: {
        name: role.name,
        tenant: role.tenant,
        parents: role.parents,
        grants: {
          ...role.grants,
          [table]: {
            ...grant,
            denied_fields: hidden ? [...others, field].sort() : others,
          },
        },
      },
    },
  };
}
