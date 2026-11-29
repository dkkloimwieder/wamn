/**
 * The request and result types shared by browser transports and client bindings.
 *
 * The OpenAPI documents define the wire field names used by generated clients.
 */

/** Any JSON value. */
export type JsonValue = null | boolean | number | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };

export interface ResponseContract {
  /** Every refusal the operation declares. */
  readonly errors: readonly ErrorCase[];
}

/** One refusal the operation declares. */
export interface ErrorCase {
  /** The wire literal a caller branches on. */
  readonly literal: string;
  /** Detail members that are always present. */
  readonly required: readonly string[];
  /** Declared origins of this refusal. */
  readonly sources: readonly string[];
  /** Authored text a screen shows in place of the code's words, or null. */
  readonly text: string | null;
}

/** One request. It carries no host, no base URL and no credential. */
export interface WireRequest {
  /** The exact canonical operation identity. */
  readonly operation: string;
  /** The method the release publishes. */
  readonly method: string;
  /** The path template the release publishes. */
  readonly template: string;
  /** What the response must satisfy. */
  readonly contract: ResponseContract;
  /** The submitted items, in wire spelling. */
  readonly items: readonly JsonValue[];
}

/** The outcome of one submitted intent. */
export type Outcome<T> =
  | { readonly status: "completed"; readonly value: T }
  | {
      readonly status: "partiallyCompleted";
      readonly committedResult: T;
      readonly failedOutcome: JsonValue;
    }
  | {
      readonly status: "refused";
      readonly code: string | null;
      readonly detail: JsonValue;
      /** The text the operation declares for the code, when it declares one. */
      readonly text?: string;
    }
  | {
      readonly status: "uncertain";
      readonly reason: string;
      readonly retryRefusal: JsonValue | null;
    };

/** Everything one operation sends except its items. */
export type OperationRoute = Omit<WireRequest, "items">;

/** Cancellation for one transport call. */
export interface InvokeOptions {
  readonly signal?: AbortSignal;
}

/**
 * The transport an application supplies.
 *
 * It sets the URL, sends the request with the session cookie, and classifies the reply.
 */
export interface Transport {
  invoke(request: WireRequest, options?: InvokeOptions): Promise<Outcome<JsonValue>>;
}

/** The route a client binding uses to call one operation. */
export interface OperationBinding {
  readonly route: OperationRoute;
}

/** Calls one operation through its binding, as its generated function does. */
export async function callOperation<T>(
  transport: Transport,
  binding: OperationBinding,
  items: readonly JsonValue[],
  options?: InvokeOptions,
): Promise<Outcome<T>> {
  return (await transport.invoke({ ...binding.route, items }, options)) as Outcome<T>;
}
