import { cleanup, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { Shell } from "../src/shell";
// Load the lazy layout before the test starts waiting for its contents.
import "../src/layout";
import { CONTROL, identity, open } from "./fixtures";

describe("the control shell", () => {
  it("renders an empty control layout and refuses unknown paths", async () => {
    const { fetch } = identity(true);
    const home = `/${CONTROL}`;
    window.history.pushState({}, "", home);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" />);
    expect(await screen.findByText("ACME")).toBeDefined();
    expect(await screen.findByRole("button", { name: "User menu" })).toBeDefined();
    expect(screen.getByRole("link", { name: "Choose an audience" }).getAttribute("href")).toBe("/");
    expect(screen.queryByRole("navigation", { name: "Primary navigation" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Navigation" })).toBeNull();
    expect(screen.getAllByRole("heading", { level: 1 })).toHaveLength(1);
    expect(screen.queryByRole("combobox", { name: "Audience" })).toBeNull();
    expect(screen.queryByRole("link", { name: "Go to audience home" })).toBeNull();
    window.history.pushState({}, "", `${home}/unknown`);
    window.dispatchEvent(new PopStateEvent("popstate"));
    expect(await screen.findByRole("link", { name: "Go to audience home" })).toBeDefined();
    expect(screen.getByRole("link", { name: "Go to audience home" }).getAttribute("href")).toBe(home);
    window.history.pushState({}, "", home);
    window.dispatchEvent(new PopStateEvent("popstate"));
    expect(await screen.findByRole("button", { name: "User menu" })).toBeDefined();
    expect(screen.queryByRole("link", { name: "Go to audience home" })).toBeNull();
  });

  it("refuses a control address that names another org", async () => {
    const { state, fetch } = identity(false);
    open("/urn:wamn:org:other/projects", fetch);
    expect(await screen.findByRole("link", { name: "Choose an audience" })).toBeDefined();
    expect(screen.getByRole("link", { name: "Choose an audience" }).getAttribute("href")).toBe("/");
    {
      const observed = state.calls;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });

  it("shows a project-admin only the projects it administers, and no org destination", async () => {
    const mine = { org_admin: false, projects: [{ project: "widgets", project_admin: true }] };
    const { fetch } = identity(true, mine);
    open(`/${CONTROL}`, fetch);
    expect(await screen.findByText("members of widgets")).toBeDefined();
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets`));
    cleanup();
    open(`/${CONTROL}/org`, fetch);
    expect(await screen.findByRole("link", { name: "Go to audience home" })).toBeDefined();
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
    expect(await screen.findByRole("link", { name: "Choose an audience" })).toBeDefined();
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
