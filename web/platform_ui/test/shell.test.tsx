import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { Shell } from "../src/shell";
// Load the lazy layout before the test starts waiting for its contents.
import "../src/layout";
import { CONTROL, identity, open, signIn } from "./fixtures";

describe("the control shell", () => {
  it.each(["screen", "error view"])("keeps the current %s when sign-out fails", async (view) => {
    const { fetch } = identity(true);
    const controlFails = view === "error view";
    const path = `/${CONTROL}${controlFails ? "" : "/org"}`;
    open(path, async (url, init) => {
      if (controlFails && url === "/wamn_control/control/mine") return new Response(null, { status: 401 });
      if (url === "/password/logout") return new Response(null, { status: 503 });
      return fetch(url, init);
    });

    const originalAlert = controlFails ? (await screen.findByRole("alert")).textContent : undefined;
    if (controlFails) {
      fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));
    } else {
      fireEvent.keyDown(await screen.findByRole("button", { name: "Account" }), { key: "Enter" });
      fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Sign out" }), { key: "Enter" });
    }

    expect((await screen.findByText("Sign out failed. Try again.")).getAttribute("role")).toBe("alert");
    expect(window.location.pathname).toBe(path);
    if (controlFails) expect(screen.getAllByRole("alert").map((alert) => alert.textContent)).toContain(originalAlert);
    else expect(screen.getByText("members")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull();
  });

  it("renders an empty control layout and refuses unknown paths", async () => {
    const { fetch } = identity(true);
    const home = `/${CONTROL}`;
    window.history.pushState({}, "", home);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" />);
    expect(await screen.findByRole("heading", { name: "acme" })).toBeDefined();
    expect(await screen.findByRole("button", { name: "Account" })).toBeDefined();
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.getByRole("navigation", { name: "Primary navigation" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Navigation" })).toBeDefined();
    expect(screen.getAllByRole("heading", { level: 1 })).toHaveLength(1);
    expect(screen.queryByRole("combobox", { name: "Audience" })).toBeNull();
    expect(screen.queryByRole("link", { name: "Go to audience home" })).toBeNull();
    window.history.pushState({}, "", `${home}/unknown`);
    window.dispatchEvent(new PopStateEvent("popstate"));
    expect(await screen.findByRole("link", { name: "Go to audience home" })).toBeDefined();
    expect(screen.getByRole("link", { name: "Go to audience home" }).getAttribute("href")).toBe(home);
    window.history.pushState({}, "", home);
    window.dispatchEvent(new PopStateEvent("popstate"));
    expect(await screen.findByRole("button", { name: "Account" })).toBeDefined();
    expect(screen.queryByRole("link", { name: "Go to audience home" })).toBeNull();
  });

  it("refuses a control address that names another org", async () => {
    const { state, fetch } = identity(false);
    open("/urn:wamn:org:other/projects", fetch);
    expect((await screen.findByRole("link")).getAttribute("href")).toBe("/");
    {
      const observed = state.calls;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });

  it.each(["", "/org"])("lets a member without an admin role sign out at the console path %s", async (path) => {
    const session = identity(false, { org_admin: false, projects: [] });
    open(`/${CONTROL}${path}`, session.fetch);
    await signIn();
    const signOut = await screen.findByRole("button", { name: "Sign out" });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("link")).toBeNull();
    fireEvent.click(signOut);
    await screen.findByRole("button", { name: "Sign in" });
    expect(session.state.signedIn).toBe(false);
  });

  it("reloads control permissions only when renewal changes the user", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      const mine = { org_admin: true, projects: [{ project: "widgets", project_admin: true }] };
      const { state, fetch } = identity(true, mine);
      const reads = () => state.calls.filter((path) => path === "/wamn_control/control/mine");
      open(`/${CONTROL}/org`, fetch);
      await vi.advanceTimersByTimeAsync(0);
      const project = screen.getByRole("link", { name: "widgets" });
      const users = screen.getByRole("link", { name: "Users" });
      await vi.advanceTimersByTimeAsync(59 * 60 * 1000);
      expect(state.calls.filter((path) => path === "/password/renew")).toHaveLength(2);
      expect(reads()).toHaveLength(1);
      expect(screen.getByRole("link", { name: "widgets" })).toBe(project);
      expect(screen.getByRole("link", { name: "Users" })).toBe(users);

      state.userId = "00000000-0000-4000-8000-0000000000b2";
      mine.org_admin = false;
      mine.projects = [];
      await vi.advanceTimersByTimeAsync(59 * 60 * 1000);
      expect(reads()).toHaveLength(2);
      expect(screen.queryByRole("link", { name: "widgets" })).toBeNull();
      expect(screen.queryByRole("link", { name: "Users" })).toBeNull();
      expect(screen.queryByText("members")).toBeNull();
      expect(screen.getByRole("button", { name: "Sign out" })).toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows a project-admin only the projects it administers", async () => {
    const mine = { org_admin: false, projects: [{ project: "widgets", project_admin: true }] };
    const { fetch } = identity(true, mine);
    open(`/${CONTROL}`, fetch);
    expect(await screen.findByText("members of widgets")).toBeDefined();
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets`));
    cleanup();
    open(`/${CONTROL}/projects/gadgets`, fetch);
    expect(await screen.findByRole("link", { name: "Go to audience home" })).toBeDefined();
    cleanup();
    open(`/${CONTROL}/pallets`, fetch);
    expect(await screen.findByRole("link", { name: "Go to audience home" })).toBeDefined();
  });

  it("refuses the control audience of another org", async () => {
    const { state, fetch } = identity(false);
    open("/urn:wamn:org:other/org", fetch);
    expect((await screen.findByRole("link")).getAttribute("href")).toBe("/");
    {
      const observed = state.calls;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });

  it.each(["/unknown", "//unknown"])("shows a standalone not-found page at %s", async (path) => {
    const { fetch } = identity(true);
    open(`${window.location.origin}${path}`, fetch);
    await screen.findByRole("heading", { name: "No page here" });

    expect(screen.getAllByRole("heading")).toHaveLength(1);
    expect(screen.getAllByRole("link")).toHaveLength(1);
    expect(screen.getByRole("link").getAttribute("href")).toBe("/");
  });
});

it("restores appearance after remount and ignores an unknown preset", async () => {
  const mount = async () => {
    open(`/${CONTROL}/org`, identity(true).fetch);
    const menu = await screen.findByRole("button", { name: "Account" });
    fireEvent.keyDown(menu, { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Appearance" }), { key: "ArrowRight" });
  };
  try {
    await mount();
    fireEvent.keyDown(await screen.findByRole("menuitemradio", { name: "Vanilla" }), { key: "Enter" });
    await waitFor(() => expect(localStorage.getItem("platform.preset")).toBe("vanilla"));
    cleanup();
    await mount();
    expect((await screen.findByRole("menuitemradio", { name: "Vanilla" })).getAttribute("aria-checked")).toBe("true");
    cleanup();
    localStorage.setItem("platform.preset", "unknown");
    await mount();
    expect((await screen.findByRole("menuitemradio", { name: "Clean Alt" })).getAttribute("aria-checked")).toBe("true");
  } finally {
    localStorage.removeItem("platform.preset");
  }
});
