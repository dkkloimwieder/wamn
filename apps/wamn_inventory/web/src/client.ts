import { createSignal } from "solid-js";
import { callOperation, type JsonValue, type Outcome, type Transport } from "@wamn/web-runtime";
import { operations, type OperationTypes } from "./generated/operations";

type Data<Name extends Operation> = OperationTypes[Name]["data"];
type Value<Row> = Row extends { value: infer Result } ? Result : never;
export type Operation = keyof OperationTypes;
export type Result<Name extends Operation> = Value<OperationTypes[Name]["response"][number]>;
export type ReadName = {
  [Name in Operation]: Data<Name> extends { body: readonly unknown[] } ? never : Name;
}[Operation];
export type Query<Name extends ReadName> = [NonNullable<Data<Name>["query"]>] extends [never]
  ? Record<string, never>
  : NonNullable<Data<Name>["query"]>;
export type Command =
  | "inventory.open"
  | "inventory.adjust"
  | "inventory.move"
  | "inventory.status_change"
  | "inventory.split"
  | "inventory.merge";
export type Posting<Name extends Command> = Omit<Data<Name>["body"][number]["value"], "idempotency_key">;
export type PreparedPost<Name extends Command = Command> = {
  [Key in Name]: { operation: Key; item: Data<Key>["body"][number] };
}[Name];

export function message(outcome: Exclude<Outcome<unknown>, { status: "completed" }>): string {
  if (outcome.status === "uncertain") return outcome.reason;
  if (outcome.code === "permission_denied") return "You may not do this";
  const detail = outcome.detail;
  const fields = detail && typeof detail === "object" && "detail" in detail ? detail.detail : detail;
  let text = outcome.text;
  for (const value of [fields, detail]) {
    if (!text && value && typeof value === "object" && "message" in value && typeof value.message === "string") {
      text = value.message;
    }
  }
  if (!text) {
    switch (outcome.code) {
      case "invalid_input":
        text = "Invalid input";
        break;
      case "check_violation":
        text = "A rule refused this request";
        break;
      case "unique_violation":
        text = "This request conflicts with an existing record";
        break;
      default:
        text = outcome.code?.replaceAll("_", " ") ?? "The request was refused.";
    }
  }
  if (fields && typeof fields === "object") {
    if ("field" in fields && typeof fields.field === "string") return `${text} (field ${fields.field})`;
    if ("constraint" in fields && typeof fields.constraint === "string") {
      return `${text} (constraint ${fields.constraint})`;
    }
  }
  return text;
}

export function createClient(transport: Transport, signedOut: () => void) {
  const [mine, setMine] = createSignal<Result<"permission.mine">>();
  const [permissionError, setPermissionError] = createSignal<string>();
  let permissionRequest: AbortController | undefined;

  async function call<Name extends Operation>(name: Name, item: JsonValue, signal?: AbortSignal) {
    const result = await callOperation<Result<Name>>(transport, operations[name], [item], { signal });
    if (!signal?.aborted && result.status === "refused" && result.code === "unauthenticated") signedOut();
    return result;
  }

  async function loadPermissions() {
    permissionRequest?.abort();
    const request = new AbortController();
    permissionRequest = request;
    setPermissionError(undefined);
    const outcome = await call("permission.mine", {}, request.signal);
    if (request.signal.aborted) return;
    if (outcome.status === "completed") setMine(outcome.value);
    else {
      setMine(undefined);
      setPermissionError(message(outcome));
    }
  }

  function clearPermissions() {
    permissionRequest?.abort();
    setMine(undefined);
    setPermissionError(undefined);
  }

  function read<Name extends ReadName>(name: Name, query: Query<Name>, signal?: AbortSignal) {
    return call(name, query as JsonValue, signal);
  }

  async function value<Name extends ReadName>(name: Name, query: Query<Name>, signal?: AbortSignal) {
    const outcome = await read(name, query, signal);
    if (outcome.status === "completed") return outcome.value;
    throw new Error(message(outcome));
  }

  function requestItem<Name extends Command>(name: Name, input: Posting<Name>, request_id: string): JsonValue {
    const binding = operations[name];
    const value = { ...input, [binding.idempotencyField]: request_id };
    return (binding.wrapped ? { request_id, value } : { ...value, request_id }) as JsonValue;
  }

  return {
    mine,
    permissionError,
    clearPermissions,
    loadPermissions,
    holds: (name: Operation) =>
      mine()?.admin === true || mine()?.permissions.includes(operations[name].reference) === true,
    value,
    preparePost<Name extends Command>(name: Name, input: Posting<Name>, requestId: string): PreparedPost<Name> {
      return { operation: name, item: requestItem(name, input, requestId) } as PreparedPost<Name>;
    },
    sendPost: (posting: PreparedPost, signal?: AbortSignal) => call(posting.operation, posting.item, signal),
  };
}

export type Client = ReturnType<typeof createClient>;
