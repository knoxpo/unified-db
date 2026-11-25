import { expect, test } from "bun:test";
import { parse } from "lossless-json";
import { encodeNative } from "./native";
import {
  grantingRoles,
  hidesField,
  setFieldHidden,
  type VisibilityRole,
} from "./field-visibility";

const role = parse(
  '{"tenant":"acme","name":"support","parents":["base"],"grants":{"users":{"read":true,"write":false,"export_volatile":false,"denied_fields":["ssn"],"limit":9007199254740993},"posts":{"read":true,"write":true,"export_volatile":false,"denied_fields":[]}}}',
) as unknown as VisibilityRole;
const other = { ...role, name: "audit", grants: {} };

test("only roles with a grant on the collection are offered", () => {
  expect(grantingRoles([role, other], "users")).toEqual([role]);
  expect(hidesField(role, "users", "ssn")).toBe(true);
  expect(hidesField(role, "posts", "ssn")).toBe(false);
});
test("hiding changes one grant's denied fields and keeps everything else exact", () => {
  expect(encodeNative(setFieldHidden(role, "users", "email", true))).toBe(
    '{"RoleChange":{"Save":{"name":"support","tenant":"acme","parents":["base"],"grants":{"users":{"read":true,"write":false,"export_volatile":false,"denied_fields":["email","ssn"],"limit":9007199254740993},"posts":{"read":true,"write":true,"export_volatile":false,"denied_fields":[]}}}}}',
  );
});
test("showing removes the field, and hiding twice does not duplicate it", () => {
  const save = (op: ReturnType<typeof setFieldHidden>) =>
    op.RoleChange.Save.grants.users.denied_fields;
  expect(save(setFieldHidden(role, "users", "ssn", false))).toEqual([]);
  expect(save(setFieldHidden(role, "users", "ssn", true))).toEqual(["ssn"]);
});
test("a role without a grant is refused rather than given one", () => {
  expect(() => setFieldHidden(other, "users", "ssn", true)).toThrow("no grant");
});
