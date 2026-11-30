/**
 * The transport sends the session cookie. The login calls and session keeper use the same session.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { keepSession, renew, signIn, signOut, type SessionState } from "../src/session.js";
import { createTransport } from "../src/transport.js";
import type { ResponseContract } from "../src/wire.js";

/** One call that a stub fetch saw. */
interface Seen {
  readonly url: string;
  readonly init: RequestInit;
}

/** A fetch that records each call and answers from the queue, in order. */
function stubFetch(replies: Array<() => Response>): {
  fetch: typeof globalThis.fetch;
  seen: Seen[];
} {
  const seen: Seen[] = [];
  const fetch: typeof globalThis.fetch = (url, init) => {
    seen.push({ url: String(url), init: init ?? {} });
    const reply = replies.shift();
    return reply === undefined ? Promise.reject(new Error("no reply is queued")) : Promise.resolve(reply());
  };
  return { fetch, seen };
}

function bodyOf(call: Seen | undefined): unknown {
  return JSON.parse(String(call?.init.body));
}

describe("the session transport", () => {
  const contract: ResponseContract = {
    errors: [],
  };
  const request = {
    operation: "platform-fixture:widget/get@1.0.0",
    method: "POST",
    template: "/widget/get",
    contract,
    items: [{ request_id: "r1" }],
  };
  const completed = (): Response => new Response('[{"request_id":"r1","value":{"id":"a"}}]', { status: 200 });

  it("lets the browser send the session cookie", async () => {
    const stub = stubFetch([completed]);
    const transport = createTransport({ baseUrl: "https://example.test", fetch: stub.fetch });
    await transport.invoke(request);
    const call = stub.seen[0];
    expect(call?.init.credentials).toBe("include");
    const headers = new Headers(call?.init.headers);
    expect(headers.get("content-type")).toBe("application/json");
    expect(headers.has("authorization")).toBe(false);
    expect(headers.has("x-wamn-csrf")).toBe(false);
  });

  it("sends a read as a GET with its one item in the query and no body", async () => {
    const stub = stubFetch([() => new Response('[{"value":{"id":"a"}}]', { status: 200 })]);
    const transport = createTransport({
      baseUrl: "https://example.test",
      fetch: stub.fetch,
    });
    const read = { ...request, method: "GET", items: [{ id: "a" }] };
    {
      const observed = await transport.invoke(read);
      expect(observed).toHaveProperty(["status"], "completed");
      expect(observed).toHaveProperty(["value", "id"], "a");
    }
    const call = stub.seen[0];
    expect(call?.url).toBe("https://example.test/widget/get?id=%22a%22");
    expect(call?.init.method).toBe("GET");
    expect(call?.init.body).toBeUndefined();
    expect(call?.init.cache).toBe("no-store");
    expect(call?.init.credentials).toBe("include");
    expect(new Headers(call?.init.headers).has("authorization")).toBe(false);
    const headers = new Headers(call?.init.headers);
    expect(headers.has("content-type")).toBe(false);
  });

  it("refuses to send a read with more than one item", async () => {
    const stub = stubFetch([completed]);
    const transport = createTransport({ baseUrl: "", fetch: stub.fetch });
    const read = { ...request, method: "GET", items: [{ id: "a" }, { id: "b" }] };
    expect((await transport.invoke(read)).status).toBe("uncertain");
    {
      const observed = stub.seen;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });
});

const TIMES = '{"sub":"user-1","expires_at":1000,"login_expires_at":28000}';

describe("the session calls", () => {
  it("signs in, renews and signs out through the web proxy", async () => {
    const stub = stubFetch([
      () => new Response(TIMES, { status: 200 }),
      () => new Response(TIMES, { status: 200 }),
      () => new Response(null, { status: 204 }),
    ]);
    const options = { baseUrl: "https://id.test", fetch: stub.fetch };
    for (const observed of [await signIn("me@example.test", "pw", "aud-1", options), await renew("aud-1", options)]) {
      expect(observed).not.toBeNull();
      if (observed === null) throw new Error("session expected");
      expect(observed.userId).toBe("user-1");
      expect(observed.expiresAt).toBe(1000);
      expect(observed.loginExpiresAt).toBe(28000);
    }
    await signOut("aud-1", options);

    {
      const observed = stub.seen.map((call) => call.url);
      expect(observed).toHaveProperty(["length"], 3);
      expect(observed).toHaveProperty(["0"], "https://id.test/password/session");
      expect(observed).toHaveProperty(["1"], "https://id.test/password/renew");
      expect(observed).toHaveProperty(["2"], "https://id.test/password/logout");
    }
    {
      const observed = stub.seen.map(bodyOf);
      expect(observed).toHaveProperty(["length"], 3);
      expect(observed).toHaveProperty(["0", "email"], "me@example.test");
      expect(observed).toHaveProperty(["0", "password"], "pw");
      expect(observed).toHaveProperty(["0", "aud"], "aud-1");
      expect(observed).toHaveProperty(["1", "aud"], "aud-1");
      expect(observed).toHaveProperty(["2", "aud"], "aud-1");
    }
    for (const call of stub.seen) {
      expect(call.init.method).toBe("POST");
      expect(call.init.credentials).toBe("include");
      const headers = new Headers(call.init.headers);
      expect(headers.get("content-type")).toBe("application/json");
      expect(headers.has("x-wamn-csrf")).toBe(false);
    }
  });

  it("reads a refused renewal as no session", async () => {
    const stub = stubFetch([() => new Response(null, { status: 401 })]);
    expect(await renew("aud-1", { fetch: stub.fetch })).toBeNull();
  });

  it("throws when the password is refused", async () => {
    const stub = stubFetch([() => new Response(null, { status: 401 })]);
    await expect(signIn("me@example.test", "bad", "aud-1", { fetch: stub.fetch })).rejects.toThrow();
  });
});

/**
 * A reply whose body reads in one microtask.
 *
 * A real `Response` reads its body through the platform stream, whose timing
 * depends on the runtime.
 */
function reply(status: number, document?: unknown): () => Response {
  return () =>
    ({
      ok: status >= 200 && status < 300,
      status,
      headers: new Headers(),
      json: () => Promise.resolve(document),
    }) as Response;
}

function times(expiresAt: number): () => Response {
  return reply(200, { sub: "user-1", expires_at: expiresAt, login_expires_at: 28_000 });
}

describe("the session keeper", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(0);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("renews on start and again a minute before the token expires", async () => {
    vi.setSystemTime(100_000);
    const stub = stubFetch([times(1_000), times(1_900), reply(401)]);
    const states: SessionState[] = [];
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: (state) => states.push(state) });
    await vi.advanceTimersByTimeAsync(0);
    {
      const observed = stub.seen.map((call) => call.url);
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0"], "/password/renew");
    }
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "status"], "signedIn");
      expect(observed).toHaveProperty(["0", "userId"], "user-1");
      expect(observed).toHaveProperty(["0", "expiresAt"], 1_000);
      expect(observed).toHaveProperty(["0", "loginExpiresAt"], 28_000);
    }
    await vi.advanceTimersByTimeAsync(839_999);
    expect(stub.seen).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(stub.seen).toHaveLength(2);
    {
      const observed = states.at(-1);
      expect(observed).toHaveProperty(["status"], "signedIn");
      expect(observed).toHaveProperty(["userId"], "user-1");
      expect(observed).toHaveProperty(["expiresAt"], 1_900);
      expect(observed).toHaveProperty(["loginExpiresAt"], 28_000);
    }
    await vi.advanceTimersByTimeAsync(899_999);
    expect(stub.seen).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(stub.seen).toHaveLength(3);
  });

  it("waits at least five seconds to renew when less than a minute is left", async () => {
    vi.setSystemTime(990_000);
    const stub = stubFetch([times(1_000), reply(401)]);
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: () => undefined });
    await vi.advanceTimersByTimeAsync(4_999);
    expect(stub.seen).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(stub.seen).toHaveLength(2);
  });

  it("stops after a refused renewal", async () => {
    const stub = stubFetch([reply(401)]);
    const states: SessionState[] = [];
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: (state) => states.push(state) });
    await vi.advanceTimersByTimeAsync(0);
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "status"], "signedOut");
    }
    expect(vi.getTimerCount()).toBe(0);
  });

  it("keeps a new sign in and stops after sign out", async () => {
    const stub = stubFetch([reply(401), times(1_000), times(1_900), reply(204)]);
    const states: SessionState[] = [];
    const keeper = keepSession({
      aud: "aud-1",
      fetch: stub.fetch,
      onState: (state) => states.push(state),
    });
    await vi.advanceTimersByTimeAsync(0);
    await keeper.signIn("me@example.test", "pw");
    await vi.advanceTimersByTimeAsync(939_999);
    expect(stub.seen).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    await keeper.signOut();
    {
      const observed = stub.seen.map((call) => call.url);
      expect(observed).toHaveProperty(["length"], 4);
      expect(observed).toHaveProperty(["0"], "/password/renew");
      expect(observed).toHaveProperty(["1"], "/password/session");
      expect(observed).toHaveProperty(["2"], "/password/renew");
      expect(observed).toHaveProperty(["3"], "/password/logout");
    }
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 4);
      expect(observed).toHaveProperty(["0", "status"], "signedOut");
      expect(observed).toHaveProperty(["1", "status"], "signedIn");
      expect(observed).toHaveProperty(["1", "userId"], "user-1");
      expect(observed).toHaveProperty(["1", "expiresAt"], 1_000);
      expect(observed).toHaveProperty(["1", "loginExpiresAt"], 28_000);
      expect(observed).toHaveProperty(["2", "status"], "signedIn");
      expect(observed).toHaveProperty(["2", "expiresAt"], 1_900);
      expect(observed).toHaveProperty(["3", "status"], "signedOut");
    }
    await vi.advanceTimersByTimeAsync(2_000_000);
    expect(stub.seen).toHaveLength(4);
  });

  it("keeps the session and retries when the renewal cannot reach the service", async () => {
    vi.setSystemTime(100_000);
    const offline = () => {
      throw new TypeError("Failed to fetch");
    };
    const stub = stubFetch([times(1_000), offline, reply(503), times(1_900), reply(401)]);
    const states: SessionState[] = [];
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: (state) => states.push(state) });
    await vi.advanceTimersByTimeAsync(840_000);
    expect(states).toHaveLength(1);
    expect(stub.seen).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(states).toHaveLength(1);
    expect(stub.seen).toHaveLength(3);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(stub.seen).toHaveLength(4);
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0", "status"], "signedIn");
      expect(observed).toHaveProperty(["0", "userId"], "user-1");
      expect(observed).toHaveProperty(["0", "expiresAt"], 1_000);
      expect(observed).toHaveProperty(["0", "loginExpiresAt"], 28_000);
      expect(observed).toHaveProperty(["1", "status"], "signedIn");
      expect(observed).toHaveProperty(["1", "userId"], "user-1");
      expect(observed).toHaveProperty(["1", "expiresAt"], 1_900);
      expect(observed).toHaveProperty(["1", "loginExpiresAt"], 28_000);
    }
    await vi.advanceTimersByTimeAsync(884_999);
    expect(stub.seen).toHaveLength(4);
    await vi.advanceTimersByTimeAsync(1);
    expect(stub.seen).toHaveLength(5);
  });

  it("caps the wait between attempts at a minute", async () => {
    const offline = () => {
      throw new TypeError("Failed to fetch");
    };
    const stub = stubFetch([offline, offline, offline, offline, offline, offline, reply(401)]);
    const states: SessionState[] = [];
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: (state) => states.push(state) });
    for (const [attempt, delay] of [5_000, 10_000, 20_000, 40_000, 60_000, 60_000].entries()) {
      await vi.advanceTimersByTimeAsync(delay - 1);
      expect(stub.seen).toHaveLength(attempt + 1);
      expect(states).toHaveLength(1);
      expect(states[0]?.status).toBe("unreachable");
      await vi.advanceTimersByTimeAsync(1);
      expect(stub.seen).toHaveLength(attempt + 2);
    }
  });

  it("signs out when the service refuses a retried renewal", async () => {
    const stub = stubFetch([reply(502), reply(401)]);
    const states: SessionState[] = [];
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: (state) => states.push(state) });
    await vi.advanceTimersByTimeAsync(0);
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "status"], "unreachable");
      expect(observed).toHaveProperty(["0", "reason"], expect.any(String));
    }
    await vi.advanceTimersByTimeAsync(5_000);
    {
      const observed = states.at(-1);
      expect(observed).toHaveProperty(["status"], "signedOut");
    }
    expect(vi.getTimerCount()).toBe(0);
  });

  it("retries at once when the network returns", async () => {
    const offline = () => {
      throw new TypeError("Failed to fetch");
    };
    const stub = stubFetch([offline, times(1_000)]);
    vi.stubGlobal("window", new EventTarget());
    const states: SessionState[] = [];
    const keeper = keepSession({
      aud: "aud-1",
      fetch: stub.fetch,
      onState: (state) => states.push(state),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(stub.seen).toHaveLength(1);
    window.dispatchEvent(new Event("online"));
    await vi.advanceTimersByTimeAsync(0);
    expect(stub.seen).toHaveLength(2);
    {
      const observed = states.at(-1);
      expect(observed).toHaveProperty(["status"], "signedIn");
      expect(observed).toHaveProperty(["userId"], "user-1");
      expect(observed).toHaveProperty(["expiresAt"], 1_000);
      expect(observed).toHaveProperty(["loginExpiresAt"], 28_000);
    }
    // The session is current, so the next online event must leave it alone.
    window.dispatchEvent(new Event("online"));
    await vi.advanceTimersByTimeAsync(0);
    expect(stub.seen).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(stub.seen).toHaveLength(2);
    keeper.stop();
  });

  it("fails on an answer it cannot read", async () => {
    const stub = stubFetch([reply(400)]);
    const states: SessionState[] = [];
    keepSession({ aud: "aud-1", fetch: stub.fetch, onState: (state) => states.push(state) });
    await vi.advanceTimersByTimeAsync(0);
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "status"], "failed");
      expect(observed).toHaveProperty(["0", "reason"], expect.any(String));
    }
    expect(vi.getTimerCount()).toBe(0);
  });

  it("ignores a renewal that answers after sign out", async () => {
    let answer: (response: Response) => void = () => undefined;
    const replies: Array<Promise<Response>> = [
      new Promise((resolve) => {
        answer = resolve;
      }),
      Promise.resolve(reply(204)()),
    ];
    const states: SessionState[] = [];
    const keeper = keepSession({
      aud: "aud-1",
      fetch: () => replies.shift() ?? Promise.reject(new Error("no reply is queued")),
      onState: (state) => states.push(state),
    });
    await keeper.signOut();
    answer(times(1_000)());
    await vi.advanceTimersByTimeAsync(0);
    {
      const observed = states;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "status"], "signedOut");
    }
    expect(vi.getTimerCount()).toBe(0);
  });
});
