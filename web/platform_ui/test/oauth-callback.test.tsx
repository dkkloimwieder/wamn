import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { expect, it, vi } from "vitest";
import { takeCallback } from "../src/oauth-callback";
import { Shell } from "../src/shell";
import { CONTROL, identity, signIn } from "./fixtures";

const state = crypto.randomUUID();
const code = crypto.randomUUID();
const success = { value: { project: "widgets", env: "envs", name: "orders" } };
const finish = { name: "Finish" };

function hidden() {
  const html = document.documentElement.outerHTML;
  expect(html.includes(state) || html.includes(code)).toBe(false);
}

function mount(query: Record<string, string>, reply: () => object, session = identity(true), duplicate?: string) {
  const calls: boolean[] = [];
  const fetcher: typeof fetch = async (url, init) => {
    if (String(url) !== "/wamn_control/connection/finish_authorization") return session.fetch(url, init);
    const [{ request_id, value }] = JSON.parse(String(init?.body));
    calls.push(
      init?.method === "POST" &&
        value.state === query.state &&
        value.code === query.code &&
        value.error === query.error &&
        Object.keys(value).length === 2,
    );
    const result = await reply();
    return result instanceof Response ? result : Response.json([{ request_id, ...result }]);
  };
  const params = new URLSearchParams(query);
  if (duplicate) params.append(duplicate, params.get(duplicate)!);
  window.history.replaceState(null, "", `/oauth/callback?${params}`);
  const callback = takeCallback();
  vi.stubGlobal("fetch", fetcher);
  render(() => <Shell title="WAMN" org="acme" callback={callback} />);
  return calls;
}

it("clears the callback before requesting config", async () => {
  const root = document.createElement("div");
  root.id = "app";
  document.body.append(root);
  window.history.replaceState(null, "", `/oauth/callback?${new URLSearchParams({ state, code })}`);
  let cleared = false;
  vi.stubGlobal("fetch", async (url: string) => {
    cleared = url === "/config.json" && location.pathname === "/oauth/callback" && !location.search && !history.state;
    return new Response(null, { status: 503 });
  });
  try {
    await import("../src/main");
    expect(cleared).toBe(true);
    hidden();
  } finally {
    root.remove();
  }
});

it("waits for sign-in and Finish, then links to the authorized connection", async () => {
  let resolve!: (response: typeof success) => void;
  const response = new Promise<typeof success>((accept) => (resolve = accept));
  const calls = mount({ state, code, return_to: "/elsewhere" }, () => response, identity(false));
  await signIn();
  const button = await screen.findByRole("button", finish);
  hidden();
  expect(calls).toHaveLength(0);
  fireEvent.click(button);
  await waitFor(() => expect(button.hasAttribute("disabled")).toBe(true));
  resolve(success);
  const link = await screen.findByRole("link");
  expect(link.getAttribute("href")).toBe(`/${CONTROL}/projects/widgets/%65nvs/connections/details/orders`);
  expect(calls).toEqual([true]);
  hidden();
});

it("records a provider refusal once after sign-in", async () => {
  const error = "access_denied";
  const calls = mount(
    { state, error },
    () => ({ error: { code: "provider_refused", detail: { error } } }),
    identity(false),
  );
  await screen.findByLabelText("Email");
  expect(calls).toHaveLength(0);
  await signIn();
  await screen.findByText("The provider refused the authorization.");
  await screen.findByText("Provider answer: access_denied");
  expect(calls).toEqual([true]);
  expect(screen.queryByRole("button", finish)).toBeNull();
  hidden();
});

it("shows the exchange failure reason below the refusal", async () => {
  mount({ state, code }, () => ({ error: { code: "exchange_failed", detail: { reason: "invalid_client" } } }));
  fireEvent.click(await screen.findByRole("button", finish));
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("The authorization could not be completed. Start the authorization again.");
  await screen.findByText("Reason: invalid_client");
  hidden();
});

it("keeps Finish available after a 401", async () => {
  const calls = mount({ state, code }, () => new Response(null, { status: 401 }));
  fireEvent.click(await screen.findByRole("button", finish));
  await screen.findByText("Unauthenticated.");
  fireEvent.click(screen.getByRole("button", finish));
  await waitFor(() => expect(calls).toEqual([true, true]));
});

it("allows retry after an uncertain result", async () => {
  let retry = false;
  const calls = mount({ state, code }, () => (retry ? { error: { code: "authorization_unknown" } } : {}));
  fireEvent.click(await screen.findByRole("button", finish));
  await screen.findByRole("alert");
  retry = true;
  fireEvent.click(screen.getByRole("button", finish));
  await screen.findByText("This authorization is unknown, used or expired. Start the authorization again.");
  expect(screen.queryByRole("button", finish)).toBeNull();
  expect(calls).toEqual([true, true]);
  hidden();
});

it.each([undefined, "state", "code", "error"])(
  "sends nothing for an empty callback or duplicate %s",
  async (duplicate) => {
    const query: Record<string, string> = !duplicate
      ? {}
      : duplicate === "code"
        ? { state, code }
        : { state, error: "access_denied" };
    const calls = mount(query, () => success, identity(true), duplicate);
    await screen.findByText(
      "This page has no authorization to finish. Start the authorization again from the connection.",
    );
    expect(screen.queryByRole("button", finish)).toBeNull();
    expect(calls).toHaveLength(0);
  },
);

it("keeps the code when the session ends before Finish", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  try {
    const session = identity(true);
    const calls = mount({ state, code }, () => success, session);
    await vi.advanceTimersByTimeAsync(0);
    screen.getByRole("button", finish);
    session.state.signedIn = false;
    await vi.advanceTimersByTimeAsync(59 * 60_000);
    expect(screen.queryByRole("button", finish)).toBeNull();
    await signIn();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual([]);
    fireEvent.click(screen.getByRole("button", finish));
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual([true]);
    screen.getByRole("link", { name: "Open connection" });
  } finally {
    vi.useRealTimers();
  }
});

it("does not resend a provider error on remount while the request is open", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  try {
    const session = identity(true);
    let resolve!: (response: object) => void;
    const response = new Promise<object>((accept) => (resolve = accept));
    const calls = mount({ state, error: "access_denied" }, () => response, session);
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual([true]);
    session.state.signedIn = false;
    await vi.advanceTimersByTimeAsync(59 * 60_000);
    await signIn();
    await vi.advanceTimersByTimeAsync(0);
    screen.getByText("Connection authorization");
    expect(calls).toEqual([true]);
    resolve({ error: { code: "provider_refused" } });
    await vi.advanceTimersByTimeAsync(0);
  } finally {
    vi.useRealTimers();
  }
});
