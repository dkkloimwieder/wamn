/**
 * The transport that turns one HTTP reply into one outcome.
 *
 * Tests read the cases in `web/runtime/test/classification-cases.json`.
 * The transport classifies reply shapes and trusts the platform to enforce field contracts.
 */

import { en } from "zod/locales";
import * as z from "zod/mini";

import { encodeReadQuery } from "./readQuery.js";
import type {
  InvokeOptions,
  JsonValue,
  OperationRoute,
  Outcome,
  ResponseContract,
  Transport,
  WireRequest,
} from "./wire.js";

/** Run an SDK write through the caller's authenticated transport. */
export function transportFetch(transport: Transport, route: OperationRoute): typeof fetch {
  return async (input, init) => {
    const request = input instanceof Request && init === undefined ? input : new Request(input, init);
    const items: readonly JsonValue[] = await request.json();
    const outcome = await transport.invoke({ ...route, items }, { signal: request.signal });
    return Response.json(outcome);
  };
}

/** One HTTP reply, as the transport reads it. */
interface HttpReply {
  /** The status the release returned. */
  readonly status: number;
  /** The body, as text. */
  readonly body: string;
}

interface TransportOptions {
  /** The API base URL. The route supplies the rest of the path. */
  readonly baseUrl: string;
  /** The fetch to call. The global one is the default. */
  readonly fetch?: typeof globalThis.fetch;
}

// zod/mini carries no messages of its own. The generated forms show a refused
// value's message to the operator, so every page reads the English ones. Each
// page loads this module, because every call goes through it.
z.config(en());

/** One submitted item, as far as the transport reads it. */
const ITEM = z.looseObject({
  request_id: z.optional(z.string()),
  value: z.optional(z.unknown()),
  error: z.optional(z.looseObject({ code: z.optional(z.string()) })),
});

/** The complete envelope: exactly one outcome for one submitted item. */
const ONE_OUTCOME = z.array(ITEM).check(z.length(1));

/** The refusal envelope that ingress returns before any item runs. */
const ERROR_ENVELOPE = z.looseObject({
  error: z.looseObject({
    code: z.string(),
    data: z.optional(z.unknown()),
    operation: z.optional(z.string()),
  }),
});

/** The complete refusals that ingress states with a code and nothing else. */
const COMPLETE_REFUSALS: ReadonlyArray<readonly [number, string]> = [
  [400, "schema-invalid"],
  [400, "malformed-json"],
  [413, "mapped-payload-too-large"],
  [429, "route-capacity-exhausted"],
];

/** The plain-text body that ingress returns when a request is too large. */
const BODY_LIMIT = /^request body exceeds (\d+)-byte limit\n$/;

function uncertain(reason: string, retryRefusal: JsonValue | null = null): Outcome<JsonValue> {
  return { status: "uncertain", reason, retryRefusal };
}

function refused(code: string | null, detail: JsonValue): Outcome<JsonValue> {
  return { status: "refused", code, detail };
}

/**
 * Everything one refusal states besides its code, or null when it states
 * nothing else.
 */
function withoutCode(error: { [key: string]: unknown }): JsonValue {
  const rest: { [key: string]: JsonValue } = {};
  for (const [name, member] of Object.entries(error)) {
    if (name !== "code") {
      rest[name] = member as JsonValue;
    }
  }
  return Object.keys(rest).length === 0 ? null : rest;
}

/** Include the refusal code from the reply when it names one. */
function reported(reason: string, document: unknown): Outcome<JsonValue> {
  const items = z.array(z.unknown()).check(z.length(1)).safeParse(document);
  const outcome = items.success ? items.data[0] : document;
  const parsed = ERROR_ENVELOPE.safeParse(outcome);
  if (!parsed.success) {
    return uncertain(reason);
  }
  return uncertain(`${reason}; the server reported ${parsed.data.error.code}`);
}

/**
 * Turn one reply into one outcome of the submitted intent.
 *
 * `requestId` is the identity the caller wrote into the item it sent. The
 * release echoes it, and a reply that does not carry it back establishes
 * nothing about this submission. It is `null` for a read, which carries no
 * request identity: its one outcome matches its one item by position, and an
 * outcome that carries an identity establishes nothing.
 */
export function classify(contract: ResponseContract, requestId: string | null, reply: HttpReply): Outcome<JsonValue> {
  if (reply.status === 401) {
    return refused("unauthenticated", null);
  }
  if (reply.status === 413 && BODY_LIMIT.test(reply.body)) {
    return refused(null, reply.body);
  }
  let document: unknown;
  try {
    document = JSON.parse(reply.body);
  } catch {
    return uncertain("the response is not valid JSON");
  }

  const envelope = ERROR_ENVELOPE.safeParse(document);
  if (envelope.success) {
    const { code, operation } = envelope.data.error;
    const bare = Object.keys(envelope.data).length === 1 && Object.keys(envelope.data.error).length === 1;
    if (bare && COMPLETE_REFUSALS.some(([status, literal]) => reply.status === status && literal === code)) {
      return refused(code, null);
    }
    if (reply.status === 400 && code === "schema-invalid" && isPointerOnly(envelope.data.error)) {
      return refused(code, withoutCode(envelope.data.error));
    }
    if (reply.status === 403) {
      if (code === "permission-denied" && operation !== undefined && operation !== "") {
        return refused(code, withoutCode(envelope.data.error));
      }
      return reported("the authorization response is malformed", document);
    }
  } else if (reply.status === 403) {
    return reported("the authorization response is malformed", document);
  }

  if (reply.status !== 200) {
    return reported("the response does not establish completion", document);
  }
  const outcomes = ONE_OUTCOME.safeParse(document);
  if (!outcomes.success) {
    return reported("the response must contain exactly one outcome", document);
  }
  const item = outcomes.data[0];
  if (item === undefined || !matchesRequest(requestId, item.request_id)) {
    return reported("the response does not match the submitted request", document);
  }
  if (item.value !== undefined && item.error === undefined) {
    if (item.value === null || typeof item.value !== "object" || Array.isArray(item.value)) {
      return reported("the result violates its field contract", document);
    }
    return { status: "completed", value: item.value as JsonValue };
  }
  if (item.value === undefined && item.error !== undefined && confirmed(contract, item.error)) {
    const code = item.error.code ?? null;
    const detail = withoutCode(item.error);
    // A declared refusal carries the text its operation declares for the code.
    const text = contract.errors.find((case_) => case_.literal === code)?.text ?? null;
    return text === null ? refused(code, detail) : { status: "refused", code, detail, text };
  }
  // The reply must contain either a completed value or a declared refusal.
  return reported("the response does not establish the submission outcome", document);
}

/** A confirmed refusal has a declared code, the required details, and a known source. */
function confirmed(contract: ResponseContract, error: { code?: string | undefined; detail?: unknown }): boolean {
  const declared = contract.errors.find((case_) => case_.literal === error.code);
  if (declared === undefined) {
    return false;
  }
  const detail = error.detail;
  const present = declared.required.every((name) => {
    const value =
      detail !== null && typeof detail === "object" ? (detail as { [key: string]: unknown })[name] : undefined;
    return typeof value === "string" && value !== "";
  });
  return present && declared.sources.length > 0 && declared.sources.every((source) => KNOWN_SOURCES.includes(source));
}

/** The declared origins that a client accepts as a confirmed refusal. */
const KNOWN_SOURCES: readonly string[] = ["malformed_input", "permission_denied", "transaction_invariant"];

/** Whether the refusal states a schema pointer and nothing else. */
function isPointerOnly(error: { [key: string]: unknown }): boolean {
  const keys = Object.keys(error);
  if (keys.length !== 2 || !keys.includes("code") || !keys.includes("data")) {
    return false;
  }
  const data = error["data"];
  if (data === null || typeof data !== "object") {
    return false;
  }
  const inner = data as { [key: string]: unknown };
  return Object.keys(inner).length === 1 && typeof inner["pointer"] === "string";
}

/** Create the transport that the platform UI uses with its session cookie. */
export function createTransport({ baseUrl, fetch: call = globalThis.fetch }: TransportOptions): Transport {
  return {
    async invoke(request: WireRequest, options?: InvokeOptions): Promise<Outcome<JsonValue>> {
      const read = request.method === "GET";
      const init: RequestInit = { method: request.method, credentials: "include" };
      if (options?.signal !== undefined) init.signal = options.signal;
      let target = request.template;
      if (read) {
        // A read carries its one request element in the query string.
        const item = request.items[0];
        if (request.items.length !== 1 || item === null || typeof item !== "object" || Array.isArray(item)) {
          return uncertain("a read sends exactly one request element");
        }
        const query = encodeReadQuery(item as { readonly [name: string]: JsonValue });
        if (query !== "") target += `?${query}`;
        init.cache = "no-store";
      } else {
        init.headers = { "content-type": "application/json" };
        init.body = JSON.stringify(request.items);
      }

      const requestId = read ? null : itemRequestId(request.items[0]);
      let reply: HttpReply;
      try {
        const response = await call(`${baseUrl}${target}`, init);
        reply = { status: response.status, body: await response.text() };
      } catch (error) {
        return uncertain(`the request did not complete: ${String(error)}`);
      }
      return classify(request.contract, requestId, reply);
    },
  };
}

/** Whether an echoed identity matches the submitted one, or is absent for a read. */
function matchesRequest(requestId: string | null, echoed: string | undefined): boolean {
  return requestId === null ? echoed === undefined : requestId !== "" && echoed === requestId;
}

/** The request identity of one submitted item, or "" when it carries none. */
function itemRequestId(item: JsonValue | undefined): string {
  if (item === undefined || item === null || typeof item !== "object" || Array.isArray(item)) {
    return "";
  }
  const value = (item as { [key: string]: JsonValue })["request_id"];
  return typeof value === "string" ? value : "";
}
