/**
 * The platform login, carried by cookie.
 *
 * The web proxy sets the session and renewal cookies at sign-in.
 * The body holds the user id and two expiry times. The page keeps no token
 * in browser storage. The keeper renews on load and schedules the next renewal.
 */

import * as z from "zod/mini";
import { requestSignal } from "./request-signal.js";

/** The user id and expiry times of the session token and login, in Unix seconds. */
export interface SessionTimes {
  readonly userId: string;
  readonly expiresAt: number;
  readonly loginExpiresAt: number;
}

/** What a caller supplies to reach the web proxy. */
export interface SessionOptions {
  /** Where the web proxy is served. The same origin is the default. */
  readonly baseUrl?: string;
  /** The fetch to call. The global one is the default. */
  readonly fetch?: typeof globalThis.fetch;
}

/** The web response body for sign-in and renewal. */
const TIMES = z.looseObject({
  sub: z.string(),
  expires_at: z.number(),
  login_expires_at: z.number(),
});

async function post(path: string, body: unknown, options: SessionOptions, signal = requestSignal()): Promise<Response> {
  const call = options.fetch ?? globalThis.fetch;
  return call(`${options.baseUrl ?? ""}${path}`, {
    method: "POST",
    credentials: "include",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
    signal,
  });
}

function refusedBy(path: string, response: Response): Error {
  return new Error(`${path} answered ${response.status}`);
}

async function times(response: Response): Promise<SessionTimes> {
  const parsed = TIMES.safeParse(await response.json().catch(() => undefined));
  if (!parsed.success) {
    throw new Error("The session reply could not be read.");
  }
  const { sub, expires_at, login_expires_at } = parsed.data;
  return { userId: sub, expiresAt: expires_at, loginExpiresAt: login_expires_at };
}

/**
 * Set the first password of the account that an emailed invitation names.
 * A refusal throws with the text the identity service answered.
 */
export async function enroll(
  principalId: string,
  invitation: string,
  password: string,
  options: SessionOptions = {},
): Promise<void> {
  const response = await post("/password/enroll", { principal_id: principalId, invitation, password }, options);
  if (!response.ok) {
    throw await refusalOf("/password/enroll", response);
  }
}

/**
 * Ask for a password reset mail. The identity service answers the same for
 * every address, so a reply says nothing about the account. A refusal throws
 * with the text the identity service answered.
 */
export async function recover(email: string, org: string, options: SessionOptions = {}): Promise<void> {
  const response = await post("/password/recover", { email, org }, options);
  if (!response.ok) {
    throw await refusalOf("/password/recover", response);
  }
}

/**
 * Replace the password with the secret of a reset mail. A refusal throws with
 * the text the identity service answered.
 */
export async function resetPassword(
  email: string,
  secret: string,
  password: string,
  options: SessionOptions = {},
): Promise<void> {
  const response = await post("/password/reset", { email, secret, password }, options);
  if (!response.ok) {
    throw await refusalOf("/password/reset", response);
  }
}

/** The error of a refused call, with the text the identity service answered. */
async function refusalOf(path: string, response: Response): Promise<Error> {
  const answer = (await response.json().catch(() => null)) as { error?: unknown } | null;
  return new Error(typeof answer?.error === "string" ? answer.error : `${path} answered ${response.status}`);
}

/** Sign in to one org. The web proxy sets the cookies. */
export async function signIn(
  email: string,
  password: string,
  aud: string,
  options: SessionOptions = {},
): Promise<SessionTimes> {
  const response = await post("/password/session", { email, password, aud }, options);
  if (!response.ok) {
    throw refusedBy("/password/session", response);
  }
  return times(response);
}

/** A renewal failure that the keeper can retry. */
class Unreachable extends Error {
  constructor(
    message: string,
    readonly retryAfterMs?: number,
  ) {
    super(message);
  }
}

/**
 * Renew the session from its renewal cookie, or null when the identity service
 * refuses, because the login ended or the browser holds no session.
 */
export async function renew(aud: string, options: SessionOptions = {}): Promise<SessionTimes | null> {
  const signal = requestSignal();
  let response: Response | undefined;
  try {
    response = await post("/password/renew", { aud }, options, signal);
    if (response.status === 401) return null;
    if (response.status === 429 || response.status >= 500) {
      const seconds = response.headers.get("retry-after");
      const retryAfterMs = seconds !== null && /^\d+$/.test(seconds) ? Number(seconds) * 1_000 : undefined;
      throw new Unreachable(refusedBy("/password/renew", response).message, retryAfterMs);
    }
    if (!response.ok) throw refusedBy("/password/renew", response);
    return await times(response);
  } catch (error) {
    if (response === undefined || signal.aborted) {
      throw new Unreachable(`/password/renew did not answer: ${String(signal.reason ?? error)}`);
    }
    throw error;
  }
}

/** End the login. Identity revokes it and the web proxy clears the cookies. */
export async function signOut(aud: string, options: SessionOptions = {}): Promise<void> {
  const response = await post("/password/logout", { aud }, options);
  if (!response.ok) {
    throw refusedBy("/password/logout", response);
  }
}

/** The session as the keeper reports it. */
export type SessionState =
  | ({ readonly status: "signedIn" } & SessionTimes)
  | { readonly status: "signedOut" }
  /** The first renewal could not reach the identity service. The keeper keeps trying. */
  | { readonly status: "unreachable"; readonly reason: string }
  | { readonly status: "failed"; readonly reason: string };

/** What the keeper needs besides the identity service. */
export interface KeeperOptions extends SessionOptions {
  /** The org audience of the deployment. */
  readonly aud: string;
  /** Called on every change of the session. */
  readonly onState: (state: SessionState) => void;
}

/** The running keeper of one session. */
export interface SessionKeeper {
  /** Sign in, and keep the new session. It throws when the service refuses. */
  signIn(email: string, password: string): Promise<void>;
  /** Sign out and stop renewing. If sign-out fails, keep the session and throw. */
  signOut(): Promise<void>;
  /** Stop renewing, and keep the session as it is. */
  stop(): void;
}

/** How long before the token expires the keeper renews it, in milliseconds. */
const RENEW_BEFORE = 60_000;

/** The first wait before a renewal that could not reach the service is tried again, in milliseconds. Each attempt doubles it. */
const RETRY_FIRST = 5_000;

/** The longest default retry delay, in milliseconds. */
const RETRY_MOST = 60_000;

/**
 * Keep one cookie session alive.
 *
 * It renews on load to restore the session. After success, it waits at least 5 s.
 * It aims to renew a minute before token expiry, or at login expiry if the token
 * cannot be extended. A 401 reports sign-out and stops renewal.
 * A temporary failure keeps the session as it is. The keeper uses the retry
 * delay from the service, or starts at 5 s and doubles the wait up to 60 s.
 * It retries at once when the network returns. Any other failure reports why
 * and stops.
 */
export function keepSession(options: KeeperOptions): SessionKeeper {
  const onlineTarget = typeof window === "undefined" ? undefined : window;
  // The generation marks which replies still belong to this session.
  let generation = 0;
  let stopGeneration = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  // The number of consecutive temporary failures.
  let retries = 0;
  let reported: SessionState | null = null;

  function report(state: SessionState): void {
    reported = state;
    options.onState(state);
  }

  function halt(): number {
    clearTimeout(timer);
    timer = undefined;
    retries = 0;
    generation += 1;
    return generation;
  }

  function keep(current: number, session: SessionTimes): void {
    if (current !== generation) {
      return;
    }
    retries = 0;
    report({ status: "signedIn", ...session });
    const renewAt =
      session.expiresAt >= session.loginExpiresAt
        ? session.loginExpiresAt * 1000
        : session.expiresAt * 1000 - RENEW_BEFORE;
    const delay = Math.max(RETRY_FIRST, renewAt - Date.now());
    timer = setTimeout(() => void renewal(current), delay);
  }

  function fail(current: number, error: unknown): void {
    if (current === generation) {
      halt();
      report({ status: "failed", reason: String(error) });
    }
  }

  function retry(current: number, error: Unreachable): void {
    if (current !== generation) {
      return;
    }
    retries += 1;
    if (reported?.status !== "signedIn" && reported?.status !== "unreachable") {
      report({ status: "unreachable", reason: error.message });
    }
    const delay = error.retryAfterMs ?? Math.min(RETRY_FIRST * 2 ** (retries - 1), RETRY_MOST);
    timer = setTimeout(() => void renewal(current), delay);
  }

  async function renewal(current: number): Promise<void> {
    timer = undefined;
    try {
      const session = await renew(options.aud, options);
      if (current !== generation) {
        return;
      }
      if (session === null) {
        halt();
        report({ status: "signedOut" });
        return;
      }
      keep(current, session);
    } catch (error) {
      if (error instanceof Unreachable) retry(current, error);
      else fail(current, error);
    }
  }

  function retryOnline(): void {
    if (retries > 0 && timer !== undefined) {
      clearTimeout(timer);
      void renewal(generation);
    }
  }
  onlineTarget?.addEventListener("online", retryOnline);
  void renewal(halt());

  return {
    async signIn(email, password) {
      const currentStop = stopGeneration;
      const session = await signIn(email, password, options.aud, options);
      if (currentStop === stopGeneration) keep(halt(), session);
    },
    async signOut() {
      const current = halt();
      try {
        await signOut(options.aud, options);
        if (current === generation) {
          report({ status: "signedOut" });
        }
      } catch (error) {
        if (reported?.status === "signedIn") keep(current, reported);
        throw error;
      }
    },
    stop() {
      stopGeneration += 1;
      onlineTarget?.removeEventListener("online", retryOnline);
      halt();
    },
  };
}
