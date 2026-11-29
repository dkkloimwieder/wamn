import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { administrationSections } from "../src/administration";
import { Shell } from "../src/shell";
import { AUD, MOUNT, identity, input } from "./fixtures";

const READ = "sample:item/read";
const ADMIN_ONLY = "wamn-control:role/list";

function mount(
  path = "roles",
  options: {
    admin?: boolean;
    fail?: string;
    many?: boolean;
    manyRoles?: boolean;
    granted?: boolean;
    held?: string[];
  } = {},
) {
  const session = identity(true, { admin: options.admin ?? true, permissions: [] });
  let roles = ["admin", "reader", ...Array.from({ length: options.manyRoles ? 25 : 0 }, (_, i) => `role-${i}`)];
  const selected = new Set<string>(options.granted ? [`reader:${READ}`] : []);
  const held = new Set<string>(options.held ?? ["admin"]);
  const writes: { path: string; value: Record<string, string> }[] = [];
  const calls: string[] = [];
  let failure = options.fail;
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const route = new URL(String(url), "http://localhost");
    const path = route.pathname;
    calls.push(path);
    const answer = (value: unknown) => new Response(JSON.stringify([{ value }]));
    if (/\/(create|deactivate|grant|revoke)$/.test(path)) {
      const body = JSON.parse(String(init?.body))[0];
      writes.push({ path, value: body.value });
      if (failure && path.endsWith(failure))
        return new Response(
          JSON.stringify([
            { request_id: body.request_id, error: { code: "permission_denied", detail: { operation: path } } },
          ]),
        );
      if (path.endsWith("/role/create")) roles.push(body.value.role);
      if (path.endsWith("/role/deactivate")) roles = roles.filter((name) => name !== body.value.role);
      if (path.endsWith("/permission/grant")) selected.add(`${body.value.role}:${body.value.operation}`);
      if (path.endsWith("/permission/revoke")) selected.delete(`${body.value.role}:${body.value.operation}`);
      if (path.endsWith("/user_role/grant")) held.add(body.value.role);
      if (path.endsWith("/user_role/revoke")) held.delete(body.value.role);
      return new Response(
        JSON.stringify([
          {
            request_id: body.request_id,
            value: { created: true, deactivated: true, rows_added: 1, granted: true, revoked: true },
          },
        ]),
      );
    }
    if (path.endsWith("/role/list")) return answer({ roles });
    if (path.endsWith("/permission/list")) {
      const name = JSON.parse(route.searchParams.get("role")!) as string;
      return answer({
        role: name,
        admin: name === "admin",
        operations: [
          ...Array.from({ length: options.many ? 26 : 1 }, (_, i) => ({
            operation: i ? `${READ}-${i}` : READ,
            served: true,
            grantable: true,
            admin_only: false,
            selected: selected.has(`${name}:${i ? `${READ}-${i}` : READ}`),
          })),
          { operation: ADMIN_ONLY, served: true, grantable: false, admin_only: true, selected: false },
          { operation: "old:item/read", served: false, grantable: false, admin_only: false, selected: false },
        ],
      });
    }
    if (path.endsWith("/user/list"))
      return answer({
        users: Array.from({ length: options.many ? 26 : 1 }, (_, i) => ({
          id: i ? `user-${i}` : "alex",
          email: `alex${i}@example.invalid`,
          display_name: i ? `User ${i}` : "Alex",
          roles: [...held],
        })),
      });
    return session.fetch(url, init);
  };
  window.history.pushState({}, "", `/${AUD}/administration/${path}`);
  vi.stubGlobal("fetch", fetch);
  render(() => <Shell title="WAMN" org="acme" mount={MOUNT} sections={administrationSections} />);
  return {
    writes,
    calls,
    fail: (next?: string) => {
      failure = next;
    },
  };
}

async function confirm(label: string) {
  const trigger = await screen.findByRole("button", { name: label });

  fireEvent.click(trigger);
  const dialog = await screen.findByRole("alertdialog");
  const action = within(dialog).getByRole("button", { name: label });
  expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeTruthy();
  fireEvent.click(action);
}

describe("application roles", () => {
  it("lists roles with granted operation counts and row deletion", async () => {
    const { writes } = mount("roles", { granted: true });
    const reader = await screen.findByRole("link", { name: "reader" }, { timeout: 5000 });
    expect(within(reader.closest("tr")!).getByRole("cell", { name: "1" })).toBeTruthy();

    expect(within(reader.closest("tr")!).getByRole("button", { name: "Deactivate role reader" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Deactivate role admin" })).toBeNull();
    expect(within(screen.getByRole("table")).queryByRole("checkbox")).toBeNull();
    fireEvent.click(reader);
    await screen.findByRole("table", { name: "Permissions for reader" });
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });
  it.each(["admin", "reader"])("uses served rows and protects %s permissions", async (name) => {
    const { writes } = mount(`roles/${name}/permissions`);
    const cell = await screen.findByRole("checkbox", { name: `${READ} ${name}` });
    if (name === "admin") {
      expect(cell).toHaveProperty("checked", true);
      fireEvent.click(cell);
      expect(cell).toHaveProperty("checked", true);
    }
    expect(screen.getByRole("checkbox", { name: `${ADMIN_ONLY} ${name}` })).toHaveProperty("disabled", true);
    expect(screen.queryByRole("checkbox", { name: /old:item/ })).toBeNull();
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });
  it("sends exactly one command per change and shows the saved value", async () => {
    const { writes } = mount("roles/reader/permissions");
    await screen.findByRole("checkbox", { name: `${READ} reader` }, { timeout: 5000 });
    const cell = () => screen.getByRole("checkbox", { name: `${READ} reader` });
    fireEvent.click(cell());
    await screen.findByText(`Granted ${READ} to reader.`);
    expect(cell()).toHaveProperty("checked", true);
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "path"], `${MOUNT}api/wamn_control/permission/grant`);
      expect(observed).toHaveProperty(["0", "value", "role"], "reader");
      expect(observed).toHaveProperty(["0", "value", "operation"], READ);
    }
    await waitFor(() => expect(cell()).toHaveProperty("disabled", false));
    fireEvent.click(cell());
    await waitFor(() => expect(screen.getByText(`Revoked ${READ} from reader.`)).toBeTruthy());
    expect(cell()).toHaveProperty("checked", false);
    expect(writes).toHaveLength(2);
    expect(writes[1]?.path).toBe(`${MOUNT}api/wamn_control/permission/revoke`);
  });
  it.each([false, true])("reverts a refused change from granted=%s and allows retry", async (granted) => {
    const state = mount("roles/reader/permissions", {
      granted,
      fail: granted ? "/permission/revoke" : "/permission/grant",
    });
    await screen.findByRole("checkbox", { name: `${READ} reader` }, { timeout: 5000 });
    const cell = () => screen.getByRole("checkbox", { name: `${READ} reader` });
    fireEvent.click(cell());
    await screen.findByRole("alert");
    expect(cell()).toHaveProperty("checked", granted);
    expect(state.writes).toHaveLength(1);
    state.fail();
    await waitFor(() => expect(cell()).toHaveProperty("disabled", false));
    fireEvent.click(cell());
    await screen.findByText(granted ? `Revoked ${READ} from reader.` : `Granted ${READ} to reader.`);
    expect(cell()).toHaveProperty("checked", !granted);
    expect(state.writes).toHaveLength(2);
  });
  it("creates on its own form screen, cancels, and confirms deactivation", async () => {
    const { writes } = mount();
    await screen.findByRole("link", { name: "reader" });
    fireEvent.click(screen.getByRole("button", { name: "Create role" }));
    input(await screen.findByRole("textbox", { name: "Role" }), "clerk");
    expect(screen.queryByRole("table")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await screen.findByRole("table", { name: "Roles" });
    expect(writes).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Create role" }));
    input(await screen.findByRole("textbox", { name: "Role" }), "clerk");
    fireEvent.click(screen.getByRole("button", { name: "Create role" }));
    await screen.findByRole("link", { name: "clerk" });
    fireEvent.click(screen.getByRole("button", { name: "Deactivate role clerk" }));
    fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Cancel" }));
    expect(writes).toHaveLength(1);
    await confirm("Deactivate role clerk");
    await waitFor(() => expect(screen.queryByRole("link", { name: "clerk" })).toBeNull());
    {
      const observed = writes.map((entry) => entry.path);
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0"], `${MOUNT}api/wamn_control/role/create`);
      expect(observed).toHaveProperty(["1"], `${MOUNT}api/wamn_control/role/deactivate`);
    }
  });
  it("opens a role named create without colliding with the create form", async () => {
    mount("roles/create");
    input(await screen.findByRole("textbox", { name: "Role" }), "create");
    fireEvent.click(screen.getByRole("button", { name: "Create role" }));
    fireEvent.click(await screen.findByRole("link", { name: "create" }));
    await screen.findByRole("table", { name: "Permissions for create" });
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    fireEvent.click(pane.getByRole("link", { name: "Users" }));
    await screen.findByRole("table", { name: "Users with create" });
    fireEvent.click(
      within(screen.getByRole("navigation", { name: "Platform location" })).getByRole("link", { name: "CREATE" }),
    );
    await screen.findByRole("table", { name: "Permissions for create" });
  });
  it("keeps failed create and deactivate actions visible with their errors", async () => {
    const state = mount("roles/create", { fail: "/role/create" });
    input(await screen.findByRole("textbox", { name: "Role" }), "clerk");
    fireEvent.click(screen.getByRole("button", { name: "Create role" }));
    await screen.findByText(/permission_denied/);
    expect(screen.getByRole("textbox", { name: "Role" })).toHaveProperty("value", "clerk");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    state.fail("/role/deactivate");
    await confirm("Deactivate role reader");
    await screen.findByRole("alert");
    expect(screen.getByRole("link", { name: "reader", hidden: true })).toBeTruthy();
  });
  it("pages growing operation rows", async () => {
    mount("roles/reader/permissions", { many: true });
    await screen.findByRole("checkbox", { name: `${READ} reader` }, { timeout: 5000 });
    expect(screen.queryByRole("checkbox", { name: `${READ}-25 reader` })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("checkbox", { name: `${READ}-25 reader` });
  });
});

describe("role users", () => {
  it("grants from its own form, links to the user, and revokes with confirmation", async () => {
    const { writes } = mount("roles/reader/users");
    await screen.findByRole("table", { name: "Users with reader" });
    expect(screen.queryByRole("link", { name: "Alex" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Grant to user" }));
    fireEvent.keyDown(await screen.findByRole("button", { name: "User" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "Alex" }), { key: "Enter" });
    flush();
    expect(screen.queryByRole("table")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Grant to user" }));
    const userLink = await screen.findByRole("link", { name: "Alex" });
    expect(userLink.getAttribute("href")).toBe(`/${AUD}/administration/users/alex`);
    fireEvent.click(screen.getByRole("button", { name: "Revoke reader from Alex" }));
    fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Cancel" }));
    expect(writes).toHaveLength(1);
    await confirm("Revoke reader from Alex");
    await waitFor(() => expect(screen.queryByRole("link", { name: "Alex" })).toBeNull());
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0", "path"], `${MOUNT}api/wamn_control/user_role/grant`);
      expect(observed).toHaveProperty(["0", "value", "user_id"], "alex");
      expect(observed).toHaveProperty(["0", "value", "role"], "reader");
      expect(observed).toHaveProperty(["1", "path"], `${MOUNT}api/wamn_control/user_role/revoke`);
      expect(observed).toHaveProperty(["1", "value", "user_id"], "alex");
      expect(observed).toHaveProperty(["1", "value", "role"], "reader");
    }
  });
  it("retains failed grants and revocations with errors", async () => {
    const state = mount("roles/reader/users/grant", { fail: "/user_role/grant" });
    fireEvent.keyDown(await screen.findByRole("button", { name: "User" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "Alex" }), { key: "Enter" });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Grant to user" }));
    await screen.findByText(/permission_denied/);
    expect(window.location.pathname).toBe(`/${AUD}/administration/roles/reader/users/grant`);
    state.fail();
    fireEvent.click(screen.getByRole("button", { name: "Grant to user" }));
    await screen.findByRole("link", { name: "Alex" });
    state.fail("/user_role/revoke");
    await confirm("Revoke reader from Alex");
    await screen.findByRole("alert");
    expect(screen.getByRole("link", { name: "Alex", hidden: true })).toBeTruthy();
  });
  it("cancels the grant form without a command", async () => {
    const { writes } = mount("roles/reader/users/grant");
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    await screen.findByRole("table", { name: "Users with reader" });
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });
  it("excludes users who already hold the role from the grant form", async () => {
    mount("roles/admin/users/grant");
    fireEvent.keyDown(await screen.findByRole("button", { name: "User" }), { key: "Enter" });
    expect(screen.queryByRole("option", { name: "Alex" })).toBeNull();
  });
  it("protects admin-covered users from revocation", async () => {
    mount("roles/admin/users");
    await screen.findByRole("link", { name: "Alex" });
    expect(screen.queryByRole("button", { name: "Revoke admin from Alex" })).toBeNull();
  });
  it("pages users holding the role", async () => {
    mount("roles/admin/users", { many: true });
    await screen.findByRole("link", { name: "Alex" });
    expect(screen.queryByRole("link", { name: "User 25" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("link", { name: "User 25" });
  });
});

describe("permissions overview", () => {
  it("shows granted marks without edit or delete controls", async () => {
    const { writes } = mount("permissions", { granted: true });
    await screen.findByRole("columnheader", { name: "reader" });
    const table = screen.getByRole("table", { name: "Permissions overview" });
    const row = within(table).getByRole("cell", { name: READ }).closest("tr")!;
    expect(within(row).getAllByRole("img", { name: "Yes" })).toHaveLength(2);
    const adminOnly = within(table).getByRole("cell", { name: ADMIN_ONLY }).closest("tr")!;
    expect(within(adminOnly).getByRole("img", { name: "Yes" })).toBeTruthy();
    expect(within(adminOnly).getByRole("img", { name: "No" })).toBeTruthy();
    expect(within(table).queryByText("old:item/read")).toBeNull();
    expect(within(screen.getByRole("table")).queryByRole("checkbox")).toBeNull();
    expect(screen.queryByRole("button", { name: /Deactivate role|Create role/ })).toBeNull();
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });
  it("pages operation rows", async () => {
    mount("permissions", { many: true });
    await screen.findByRole("cell", { name: READ });
    expect(screen.queryByRole("cell", { name: `${READ}-25` })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("cell", { name: `${READ}-25` });
  });
});

describe("application users", () => {
  it("links the name to the roles table and grants and revokes with confirmation", async () => {
    const { writes } = mount("users");
    fireEvent.click(await screen.findByRole("link", { name: "Alex" }));
    await screen.findByRole("table", { name: "Roles for Alex" });
    expect(screen.queryByRole("button", { name: "Revoke role admin" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Grant role" }));
    fireEvent.keyDown(await screen.findByRole("button", { name: "Role" }), { key: "Enter" });
    flush();
    fireEvent.keyDown(await screen.findByRole("option", { name: "reader" }), { key: "Enter" });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Grant role" }));
    await screen.findByRole("button", { name: "Revoke role reader" });
    await confirm("Revoke role reader");
    await waitFor(() => expect(screen.queryByRole("button", { name: "Revoke role reader" })).toBeNull());
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0", "path"], `${MOUNT}api/wamn_control/user_role/grant`);
      expect(observed).toHaveProperty(["0", "value", "user_id"], "alex");
      expect(observed).toHaveProperty(["0", "value", "role"], "reader");
      expect(observed).toHaveProperty(["1", "path"], `${MOUNT}api/wamn_control/user_role/revoke`);
      expect(observed).toHaveProperty(["1", "value", "user_id"], "alex");
      expect(observed).toHaveProperty(["1", "value", "role"], "reader");
    }
  });
  it("links roles to their screens and expands read-only granted operations", async () => {
    const { writes } = mount("users/alex", { granted: true, held: ["admin", "reader"] });
    const link = await screen.findByRole("link", { name: "reader" });
    const row = link.closest("tr")!;
    fireEvent.click(row.querySelector("[data-subtable-toggle]")!);
    const table = await screen.findByRole("table", { name: "Granted operations for reader" });
    expect(within(table).getByRole("cell", { name: READ })).toBeTruthy();
    expect(within(table).queryByText(ADMIN_ONLY)).toBeNull();
    expect(within(table).queryByRole("checkbox")).toBeNull();
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
    fireEvent.click(link);
    await screen.findByRole("table", { name: "Permissions for reader" });
  });
  it("keeps refused grants and revocations visible and cancels a revoke without a command", async () => {
    const state = mount("users/alex/grant", { fail: "/user_role/grant" });
    fireEvent.keyDown(await screen.findByRole("button", { name: "Role" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "reader" }), { key: "Enter" });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Grant role" }));
    await screen.findByText(/permission_denied/);
    expect(window.location.pathname).toBe(`/${AUD}/administration/users/alex/grant`);
    state.fail();
    fireEvent.click(screen.getByRole("button", { name: "Grant role" }));
    fireEvent.click(await screen.findByRole("button", { name: "Revoke role reader" }));
    fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Cancel" }));
    expect(state.writes).toHaveLength(2);
    state.fail("/user_role/revoke");
    await confirm("Revoke role reader");
    await screen.findByRole("alert");
    expect(
      within(screen.getByRole("table", { name: "Roles for Alex", hidden: true })).getByText("reader"),
    ).toBeTruthy();
  });
  it("cancels the grant form without a command", async () => {
    const { writes } = mount("users/alex/grant");
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    await screen.findByRole("table", { name: "Roles for Alex" });
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });
  it("pages users with one fact per column", async () => {
    mount("users", { many: true });
    await screen.findByRole("link", { name: "Alex" });

    expect(screen.queryByRole("link", { name: "User 25" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("link", { name: "User 25" });
  });
});

describe("application administration navigation", () => {
  it("shows Roles and Users in the application context with literal uppercase breadcrumbs", async () => {
    mount();
    await screen.findByRole("button", { name: "Change context: Application widgets/stock" });
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    expect(pane.getByRole("link", { name: "Roles" })).toBeTruthy();
    expect(pane.getByRole("link", { name: "Permissions overview" })).toBeTruthy();
    fireEvent.click(pane.getByRole("link", { name: "Users" }));
    await screen.findByRole("link", { name: "Alex" });
    {
      const observed = within(screen.getByRole("navigation", { name: "Platform location" }))
        .getAllByRole("listitem")
        .map((entry) => entry.querySelector("a, [aria-current]")?.textContent);
      expect(observed).toHaveProperty(["length"], 4);
      expect(observed).toHaveProperty(["0"], "ACME");
      expect(observed).toHaveProperty(["1"], "WIDGETS");
      expect(observed).toHaveProperty(["2"], "STOCK");
      expect(observed).toHaveProperty(["3"], "USERS");
    }
  });
  it("places Permissions and Users under the selected role with uppercase breadcrumbs", async () => {
    mount("roles/reader/permissions");
    await screen.findByRole("button", { name: "Change context: Role reader" });
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    fireEvent.click(pane.getByRole("link", { name: "Users" }));
    await screen.findByRole("table", { name: "Users with reader" });
    {
      const observed = within(screen.getByRole("navigation", { name: "Platform location" }))
        .getAllByRole("listitem")
        .map((entry) => entry.querySelector("a, [aria-current]")?.textContent);
      expect(observed).toHaveProperty(["length"], 6);
      expect(observed).toHaveProperty(["0"], "ACME");
      expect(observed).toHaveProperty(["1"], "WIDGETS");
      expect(observed).toHaveProperty(["2"], "STOCK");
      expect(observed).toHaveProperty(["3"], "ROLES");
      expect(observed).toHaveProperty(["4"], "READER");
      expect(observed).toHaveProperty(["5"], "USERS");
    }
    fireEvent.click(pane.getByRole("link", { name: "Permissions" }));
    await screen.findByRole("table", { name: "Permissions for reader" });
  });
  it("pages the role table", async () => {
    mount("roles", { manyRoles: true });
    await screen.findByRole("link", { name: "reader" });
    expect(screen.queryByRole("link", { name: "role-24" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("link", { name: "role-24" });
  });
  it.each(["roles/missing", "roles/missing/users", "roles/missing/users/grant", "users/missing"])(
    "refuses missing records at %s",
    async (path) => {
      mount(path);
      await screen.findByRole("heading", { name: "No page here" });
    },
  );
  it.each([
    "roles",
    "roles/create",
    "roles/reader",
    "roles/reader/permissions",
    "roles/reader/users",
    "roles/reader/users/grant",
    "users",
    "users/alex",
    "users/alex/grant",
    "permissions",
  ])("hides %s and refuses direct navigation for non-admins", async (path) => {
    const { calls } = mount(path, { admin: false });
    await screen.findByRole("heading", { name: "No page here" });
    expect(screen.queryByRole("navigation", { name: "Primary navigation" })).toBeNull();
    {
      const observed = calls.filter((path) => path.startsWith(`${MOUNT}api/`));
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0"], `${MOUNT}api/wamn_control/permission/mine`);
    }
  });
});
