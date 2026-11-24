import { useState } from "react";
import { parse, stringify } from "lossless-json";
import { Check } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { Textarea } from "@ui-sdk/react/textarea";
import { Select } from "./Select";

const kinds = [
  "object",
  "array",
  "string",
  "integer",
  "number",
  "boolean",
  "null",
];
export function graphicalSchema(value: any, depth = 0): boolean {
  if (!value || typeof value !== "object" || Array.isArray(value) || depth > 8)
    return false;
  if (
    !kinds.includes(value.type) ||
    Object.keys(value).some(
      (key) =>
        ![
          "type",
          "properties",
          "required",
          "additionalProperties",
          "items",
        ].includes(key),
    )
  )
    return false;
  if (
    value.properties &&
    (typeof value.properties !== "object" ||
      Array.isArray(value.properties) ||
      !Object.values(value.properties).every((child) =>
        graphicalSchema(child, depth + 1),
      ))
  )
    return false;
  if (value.items && !graphicalSchema(value.items, depth + 1)) return false;
  return (
    (value.required === undefined ||
      (Array.isArray(value.required) &&
        value.required.every((name: unknown) => typeof name === "string"))) &&
    (value.additionalProperties === undefined ||
      typeof value.additionalProperties === "boolean")
  );
}
function blank(kind: string): any {
  return kind === "object"
    ? { type: kind, properties: {}, additionalProperties: false }
    : kind === "array"
      ? { type: kind, items: { type: "string" } }
      : { type: kind };
}
export function schemaProperty(schema: any, name: string, remove = false): any {
  if (
    !name ||
    name.length > 128 ||
    (Object.keys(schema.properties ?? {}).length >= 64 && !remove)
  )
    throw Error(
      "Use a property name of 1–128 characters; at most 64 properties per object.",
    );
  const properties = { ...(schema.properties ?? {}) };
  if (remove) delete properties[name];
  else {
    if (Object.hasOwn(properties, name))
      throw Error("Property already exists.");
    Object.defineProperty(properties, name, {
      value: { type: "string" },
      enumerable: true,
      writable: true,
      configurable: true,
    });
  }
  return {
    ...schema,
    properties,
    ...(remove && schema.required
      ? { required: schema.required.filter((key: string) => key !== name) }
      : {}),
  };
}
function Tick({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <Checkbox
      className="ui-checkbox"
      checked={checked}
      onCheckedChange={(next) => onChange(next === true)}
    >
      <CheckboxIndicator>
        <Check size={10} aria-hidden="true" />
      </CheckboxIndicator>
    </Checkbox>
  );
}
function SchemaNode({
  value,
  change,
  depth = 0,
}: {
  value: any;
  change: (value: any) => void;
  depth?: number;
}) {
  const [name, setName] = useState("");
  const [error, setError] = useState("");
  return (
    <div
      className="cf-json-schema"
      style={{
        marginLeft: depth ? 12 : 0,
        borderLeft: depth ? "1px solid var(--line)" : undefined,
        padding: 8,
      }}
    >
      <Select
        label={`JSON type at depth ${depth}`}
        value={value.type}
        options={kinds
          .filter((kind) => depth < 8 || !["object", "array"].includes(kind))
          .map((kind) => ({ value: kind, label: kind }))}
        onChange={(kind) => change(blank(kind))}
      />
      {value.type === "array" && (
        <fieldset>
          <legend>List item</legend>
          <SchemaNode
            depth={depth + 1}
            value={value.items ?? { type: "string" }}
            change={(items) => change({ ...value, items })}
          />
        </fieldset>
      )}
      {value.type === "object" && (
        <>
          <label className="cf-check">
            <Tick
              checked={value.additionalProperties !== false}
              onChange={(checked) =>
                change({ ...value, additionalProperties: checked })
              }
            />
            Allow additional properties
          </label>
          {Object.entries(value.properties ?? {}).map(([key, child]) => (
            <fieldset key={key}>
              <legend>{key}</legend>
              <label className="cf-check">
                <Tick
                  checked={(value.required ?? []).includes(key)}
                  onChange={(checked) =>
                    change({
                      ...value,
                      required: checked
                        ? [...(value.required ?? []), key]
                        : (value.required ?? []).filter(
                            (item: string) => item !== key,
                          ),
                    })
                  }
                />
                Required
              </label>
              <Button
                aria-label={`Remove property ${key}`}
                onClick={() => change(schemaProperty(value, key, true))}
              >
                Remove property
              </Button>
              <SchemaNode
                depth={depth + 1}
                value={child}
                change={(next) =>
                  change({
                    ...value,
                    properties: { ...value.properties, [key]: next },
                  })
                }
              />
            </fieldset>
          ))}
          <Field>
            <FieldLabel>Property name</FieldLabel>
            <Input
              value={name}
              onChange={(event) => setName(event.currentTarget.value)}
            />
          </Field>
          <Button
            onClick={() => {
              try {
                change(schemaProperty(value, name));
                setName("");
                setError("");
              } catch (failure) {
                setError(String(failure));
              }
            }}
          >
            Add JSON property
          </Button>
          {error && <p role="alert">{error}</p>}
        </>
      )}
    </div>
  );
}
export function JsonSchemaEditor({
  source,
  onChange,
}: {
  source: string;
  onChange: (source: string) => void;
}) {
  let schema: any;
  try {
    const type = parse(source) as any;
    schema = type?.Json?.schema;
  } catch {
    schema = undefined;
  }
  const change = (schema: any) =>
    onChange(stringify({ Json: { schema } }, undefined, 2) ?? "");
  return (
    <div>
      <p>
        JSON values can be typed objects, lists, or scalar values. SQL NULL
        remains separate from JSON null.
      </p>
      {schema == null ? (
        <Button onClick={() => change(blank("object"))}>
          Define JSON schema
        </Button>
      ) : graphicalSchema(schema) ? (
        <SchemaNode value={schema} change={change} />
      ) : (
        <p>
          This schema uses advanced constraints. Edit its exact definition
          below.
        </p>
      )}
      {schema != null && (
        <Button onClick={() => change(null)}>Use unrestricted JSON</Button>
      )}
      <Field>
        <FieldLabel>JSON type definition</FieldLabel>
        <Textarea
          rows={5}
          spellCheck={false}
          value={source}
          onChange={(event) => onChange(event.currentTarget.value)}
        />
      </Field>
    </div>
  );
}
