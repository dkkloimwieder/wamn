import type { JsonValue, Outcome } from "@wamn/web-runtime";
import { outcomeMessage } from "./host-client";

export type Values = Record<string, string>;
type ObjectValue = Record<string, JsonValue>;

export function object(value: JsonValue | undefined): ObjectValue {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as ObjectValue) : {};
}

export function testMessage(answer: { ok: boolean; error?: string }) {
  return answer.ok ? "The test passed." : `The test failed: ${answer.error ?? "no reason given"}.`;
}

export function connectionError(result: Exclude<Outcome<unknown>, { status: "completed" }>) {
  if (result.status === "refused" && result.code === "invalid_input") {
    const { field, message } = object(object(result.detail).detail);
    if (typeof message === "string" && message) return message;
    if (typeof field === "string") {
      const parts: Values = {
        parameters: "parameters",
        "parameters.auth": "authentication parameters",
        credential: "credential",
        name: "name",
      };
      return `Control refused the ${Object.hasOwn(parts, field) ? parts[field] : field}.`;
    }
  }
  return outcomeMessage(result);
}

function check(schema: ObjectValue, keywords: string[]) {
  for (const key of Object.keys(schema)) {
    if (!["type", "title", "description", ...keywords].includes(key))
      throw new Error(`Unsupported schema keyword ${key}.`);
  }
}

function strings(value: JsonValue | undefined): string[] {
  if (value === undefined) return [];
  if (!Array.isArray(value) || !value.every((entry) => typeof entry === "string"))
    throw new Error("Expected a list of strings in the schema.");
  return value;
}

export function fields(group: "parameters" | "auth" | "credential", source: JsonValue, stored?: ObjectValue) {
  const schema = object(source);
  check(schema, ["properties", "required", "additionalProperties"]);
  if (schema.type !== "object") throw new Error(`Unsupported schema type ${schema.type}.`);
  if (schema.additionalProperties !== undefined && typeof schema.additionalProperties !== "boolean")
    throw new Error("Unsupported schema for additionalProperties.");
  const required = strings(schema.required);
  return Object.entries(object(schema.properties)).map(([key, property]) => {
    const field = object(property);
    const list = field.type === "array";
    check(field, [
      "default",
      "immutable",
      "writeOnly",
      "contentMediaType",
      ...(list ? ["items"] : ["minLength", "pattern", "enum"]),
    ]);
    if (!list && field.type !== "string") throw new Error(`Unsupported schema type ${field.type}.`);
    const item = list ? object(field.items) : field;
    if (list) {
      check(item, ["minLength", "pattern"]);
      if (item.type !== "string") throw new Error(`Unsupported array item type ${item.type}.`);
    }
    const choices = strings(field.enum);
    const needed = required.includes(key);
    const immutable = stored !== undefined && field.immutable === true;
    // A default that joins the stored parameters by itself deletes the OAuth token.
    const initial = stored ? stored[key] : (field.default ?? (needed && choices.length === 1 ? choices[0] : undefined));
    return {
      id: group + "." + key,
      key,
      choices,
      list,
      immutable,
      needed,
      needsInput: needed && (list || field.minLength !== 0),
      label: typeof field.title === "string" ? field.title : key,
      help: typeof field.description === "string" ? field.description : undefined,
      secret: field.writeOnly === true,
      multiline: list || (field.writeOnly === true && field.contentMediaType === "application/x-pem-file"),
      initial: typeof initial === "string" ? initial : strings(initial).join("\n"),
      minLength: typeof item.minLength === "number" ? item.minLength : undefined,
      pattern: typeof item.pattern === "string" ? new RegExp(item.pattern, "u") : undefined,
    };
  });
}

export type Fields = ReturnType<typeof fields>;

export function collect(fields: Fields, values: Values, stored?: ObjectValue) {
  const result = { ...stored };
  for (const field of fields) {
    if (field.immutable) continue;
    const text = values[field.id] ?? field.initial;
    if (stored?.[field.key] !== undefined && text === field.initial) continue;
    const entries = field.list ? text.split(/\r?\n/).filter(Boolean) : text ? [text] : [];
    if (!entries.length && !field.needed) {
      delete result[field.key];
      continue;
    }
    if (!field.list && !text && field.needsInput) throw new Error(`${field.label} is required.`);
    if (
      entries.some(
        (entry) =>
          (field.minLength !== undefined && Array.from(entry).length < field.minLength) ||
          (field.pattern && !field.pattern.test(entry)) ||
          (field.choices.length && !field.choices.includes(entry)),
      )
    )
      throw new Error(`Check ${field.label}.`);
    result[field.key] = field.list ? entries : text;
  }
  return result;
}
