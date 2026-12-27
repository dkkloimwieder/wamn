import { createEffect, createSignal } from "solid-js";
import { callOperation, type createUpdates, type JsonValue, type Outcome, type Transport } from "@wamn/web-runtime";
import { operations, type OperationTypes } from "./generated/operations";

export type Operation = keyof OperationTypes;
type Value<Row> = Row extends { value: infer Data } ? Data : never;
type WriteInput<Row> = Row extends { value: infer Data }
  ? Omit<Data, "idempotency_key">
  : Omit<Row, "request_id" | "idempotency_key">;
type Data<Name extends Operation> = OperationTypes[Name]["data"];
export type Result<Name extends Operation> = Value<OperationTypes[Name]["response"][number]>;
type WireInput<Name extends Operation> =
  Data<Name> extends { body: readonly (infer Row)[] }
    ? WriteInput<Row>
    : Data<Name> extends { query?: infer Query }
      ? [NonNullable<Query>] extends [never]
        ? Record<string, never>
        : NonNullable<Query>
      : Record<string, never>;
export type Input<Name extends Operation> = Name extends "document.create" | "issue_comment.create"
  ? Omit<WireInput<Name>, "id">
  : WireInput<Name>;

export const upload = "file.put";
const uploadReference = "wamn-control:file/put";

export function message(outcome: Exclude<Outcome<unknown>, { status: "completed" }>): string {
  if (outcome.status === "uncertain") return outcome.reason;
  const detail = outcome.detail;
  if (outcome.text) return outcome.text;
  if (detail && typeof detail === "object" && "message" in detail && typeof detail.message === "string") {
    return detail.message;
  }
  return outcome.code?.replaceAll("_", " ") ?? "The operation was refused.";
}

function uuidV7() {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  const time = Date.now();
  const view = new DataView(bytes.buffer);
  view.setUint16(0, Math.floor(time / 2 ** 32));
  view.setUint32(2, time);
  bytes[6] = (bytes[6]! & 0x0f) | 0x70;
  bytes[8] = (bytes[8]! & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join("-");
}

export type ReadOptions = { signal: AbortSignal; background: boolean };

export function createClient(transport: Transport, updates: ReturnType<typeof createUpdates>) {
  const [mine, setMine] = createSignal<Result<"permission.mine">>();
  const [notice, setNotice] = createSignal<string>();
  let refresh = 0;

  function requestItem<Name extends Operation>(name: Name, input: Input<Name>): JsonValue {
    const binding = operations[name];
    if (binding.route.method === "GET") return input as JsonValue;

    const request_id = crypto.randomUUID();
    const id =
      name === "document.create"
        ? { id: uuidV7() }
        : name === "issue_comment.create"
          ? { id: crypto.randomUUID() }
          : {};
    const key = "idempotencyField" in binding ? { [binding.idempotencyField]: request_id } : {};
    const value = { ...input, ...id, ...key };
    return (binding.wrapped ? { request_id, value } : { ...value, request_id }) as JsonValue;
  }

  function submission() {
    let saved: { intent: string; item: JsonValue } | undefined;
    return {
      reset: () => {
        saved = undefined;
      },
      async call<Name extends Operation>(name: Name, input: Input<Name>) {
        const intent = JSON.stringify([name, input]);
        const retry = saved?.intent === intent ? saved : undefined;
        const attempt = retry ?? { intent, item: requestItem(name, input) };
        saved = attempt;
        const result = await callOperation<Result<Name>>(transport, operations[name], [attempt.item]);
        const refusedRetry =
          retry &&
          result.status === "refused" &&
          result.code !== "stale_revision" &&
          result.code !== "concurrency_conflict" &&
          !(name === "issue.attach_file" && result.code === "invalid_reference");
        if (saved === attempt && result.status !== "uncertain" && !refusedRetry) saved = undefined;
        if (result.status !== "completed") await report(result);
        if (refusedRetry && result.status === "refused") {
          const reason = `The earlier submission is still uncertain. ${message(result)}`;
          setNotice(reason);
          return { status: "uncertain", reason } as const;
        }
        return result;
      },
    };
  }

  async function loadPermissions(background = false) {
    const requested = ++refresh;
    const result = await callOperation<Result<"permission.mine">>(transport, operations["permission.mine"], [{}]);
    if (requested !== refresh) return;
    if (result.status === "completed") setMine(result.value);
    else if (!background) {
      setMine(undefined);
      setNotice(message(result));
    }
  }

  function clearPermissions() {
    refresh++;
    setMine(undefined);
  }

  const holds = (name: Operation | typeof upload) =>
    mine()?.admin === true ||
    mine()?.permissions.includes(name === upload ? uploadReference : operations[name].reference) === true;

  async function report(outcome: Exclude<Outcome<unknown>, { status: "completed" }>) {
    setNotice(message(outcome));
    if (outcome.status === "refused") await loadPermissions();
  }

  function follow(name: Operation, reload: () => Promise<boolean>) {
    createEffect(
      () => holds(name),
      (allowed) => (allowed ? updates.follow(operations[name].reference, reload) : undefined),
    );
  }

  async function call<Name extends Operation>(name: Name, input: Input<Name>, options?: ReadOptions) {
    const result = await callOperation<Result<Name>>(transport, operations[name], [requestItem(name, input)], options);
    if (result.status !== "completed" && !options?.signal.aborted) {
      if (!options?.background) await report(result);
      else if (result.status === "refused" && result.code === "permission_denied") await loadPermissions(true);
    }
    return result;
  }

  return { follow, holds, notice, setNotice, mine, loadPermissions, clearPermissions, call, report, submission };
}
export type Client = ReturnType<typeof createClient>;
