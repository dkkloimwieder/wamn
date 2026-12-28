import { fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { expect, it } from "vitest";
import "../src/layout";
import { controlSections } from "../src/projects";
import { input, renderControl } from "./fixtures";

const scope = { project: "widgets", env: "dev" };
const request = { ...scope, role: "editor" };
const service = "00000000-0000-4000-8000-000000000002";
const unavailable = "Cannot read the configuration of workload tracker.";

function mount(path: string, options: { inactive?: boolean; unavailable?: boolean; invalidRole?: boolean } = {}) {
  const writes: unknown[] = [];
  const roles = [
    { name: "editor", active: !options.inactive, admin: false },
    { name: "admin", active: true, admin: true },
  ];
  const shared = {
    operation: "items.edit",
    apps: ["inventory", "tracker"],
    host_route: false,
    served: true,
    grantable: true,
    admin_only: false,
    selected: false,
  };
  const operations = [
    shared,
    { ...shared, operation: "old.read", apps: [], served: false, selected: true },
    { ...shared, operation: "user.lookup", host_route: true, grantable: false },
  ];
  const users = [
    {
      id: "00000000-0000-4000-8000-000000000001",
      display_name: "Alex",
      email: "alex@example.invalid",
      type: "user",
      roles: ["admin"],
      admin_covered: true,
    },
    {
      id: service,
      display_name: "Sync",
      email: "sync@example.invalid",
      type: "service",
      roles: [] as string[],
      admin_covered: false,
    },
  ];
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const address = new URL(String(url), "http://fixture");
    const route = address.pathname.slice("/wamn_control/".length);
    const result = (value: unknown) => Response.json([{ value }]);
    switch (route) {
      case "env/list":
        return result({ envs: [{ name: "dev", state: "active" }] });
      case "role/list":
        return result({ roles });
      case "user_role/list":
        return result({ users });
      case "permission/list": {
        if (options.unavailable)
          return Response.json([
            { error: { code: "app_operations_unavailable", detail: { field: "env", message: unavailable } } },
          ]);
        const role = JSON.parse(address.searchParams.get("role")!);
        return result({ role, admin: role === "admin", operations: role === "admin" ? [shared] : operations });
      }
    }
    const body = JSON.parse(String(init?.body));
    writes.push([route, body]);
    const [{ value, request_id }] = body;
    switch (route) {
      case "role/create":
        if (options.invalidRole)
          return Response.json([{ request_id, error: { code: "invalid_input", detail: { field: "role" } } }]);
        roles.push({ name: value.role, active: true, admin: false });
        break;
      case "role/activate":
      case "role/deactivate":
        roles[0]!.active = route === "role/activate";
        break;
      case "permission/grant":
      case "permission/revoke":
        operations.find((row) => row.operation === value.operation)!.selected = route === "permission/grant";
        break;
      case "user_role/grant":
      case "user_role/revoke":
        users.find((row) => row.id === value.user_id)!.roles = route === "user_role/grant" ? [value.role] : [];
        break;
    }
    return Response.json([{ request_id, value: {} }]);
  };
  renderControl("projects/widgets/" + path, controlSections, fetch, {
    org_admin: false,
    projects: [{ project: "widgets", admin_envs: ["dev"] }],
  });
  return writes;
}

const write = (route: string, value: unknown) => [route, [{ request_id: expect.any(String), value }]];

it.each(["prod/roles", "prod/roles/details/editor"])("keeps a dev admin out of %s", async (path) => {
  mount(path);
  await screen.findByRole("heading", { name: "No page here" });
  expect(screen.queryByRole("link", { name: "Roles" })).toBeNull();
});

it("shows the role name rules when control refuses a name", async () => {
  mount("dev/roles", { invalidRole: true });
  input(await screen.findByRole("textbox", { name: "Role" }), "Reader");
  fireEvent.click(screen.getByRole("button", { name: "Create role" }));
  await screen.findByText(
    "Use lowercase letters, digits and hyphens. Start with a letter or digit and use at most 64 bytes.",
  );
});

it("creates roles in dev and changes state from the list and detail", async () => {
  const writes = mount("dev/roles", { inactive: true });
  const table = within(await screen.findByRole("table", { name: "Roles" }));
  expect(
    within(screen.getByRole("navigation", { name: "Primary navigation" })).getByRole("link", { name: "Roles" }),
  ).toBeTruthy();
  const admin = await table.findByRole("link", { name: "admin" });
  expect(within(admin.closest("tr")!).queryByRole("button")).toBeNull();
  input(screen.getByRole("textbox", { name: "Role" }), "reader");
  fireEvent.click(screen.getByRole("button", { name: "Create role" }));
  await table.findByRole("link", { name: "reader" });
  fireEvent.click(table.getByRole("button", { name: "Activate" }));
  await waitFor(() => expect(table.queryByRole("button", { name: "Activate" })).toBeNull());
  fireEvent.click(table.getByRole("link", { name: "editor" }));
  await screen.findByRole("table", { name: "Users and services" });
  const breadcrumbs = within(screen.getByRole("navigation", { name: "Platform location" }));
  expect(breadcrumbs.getByRole("link", { name: "Roles" })).toBeTruthy();
  fireEvent.click(await screen.findByRole("button", { name: "Deactivate" }));
  await screen.findByText(/Activate this role/);
  expect(screen.queryByRole("button", { name: /^Grant/ })).toBeNull();
  expect(await screen.findByRole("button", { name: "Revoke" })).toBeTruthy();
  expect(writes).toEqual([
    write("role/create", { ...scope, role: "reader" }),
    write("role/activate", request),
    write("role/deactivate", request),
  ]);
});

it("groups shared operations once and revokes an unserved permission", async () => {
  const writes = mount("dev/roles/details/editor");
  const shared = within(await screen.findByRole("table", { name: "inventory, tracker" }));
  expect(shared.getByText("items.edit")).toBeTruthy();
  expect(screen.getAllByText("items.edit")).toHaveLength(1);
  expect(within(screen.getByRole("table", { name: "Platform" })).getByText("Every member")).toBeTruthy();
  fireEvent.click(shared.getByRole("button", { name: "Grant" }));
  await waitFor(() => expect(screen.getAllByRole("button", { name: "Revoke" })).toHaveLength(2));
  const old = within(screen.getByRole("table", { name: "Not served by an app" }));
  expect(old.getByText(/old.read.*not served/)).toBeTruthy();
  fireEvent.click(old.getByRole("button", { name: "Revoke" }));
  await waitFor(() =>
    expect(writes).toEqual([
      write("permission/grant", { ...request, operation: "items.edit" }),
      write("permission/revoke", { ...request, operation: "old.read" }),
    ]),
  );
});

it("shows where admin comes from and its holders without role actions", async () => {
  mount("dev/roles/details/admin");
  await screen.findByText(/project admin for this environment or org admin/);
  await screen.findByText("Alex");
  await screen.findByText("items.edit");
  expect(screen.queryByRole("button", { name: /^(Grant|Revoke|Activate|Deactivate)/ })).toBeNull();
});

it("manages a service while the workload read fails", async () => {
  const writes = mount("dev/roles/details/editor", { unavailable: true });
  await screen.findByText(unavailable);
  fireEvent.keyDown(await screen.findByRole("button", { name: "User or service" }), { key: "Enter" });
  fireEvent.keyDown(await screen.findByRole("option", { name: /Sync/ }), { key: "Enter" });
  flush();
  fireEvent.click(screen.getByRole("button", { name: "Grant role" }));
  const table = within(screen.getByRole("table", { name: "Users and services" }));
  await table.findByText("Sync");
  fireEvent.click(table.getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(table.queryByText("Sync")).toBeNull());
  const body = { ...request, user_id: service };
  expect(writes).toEqual([write("user_role/grant", body), write("user_role/revoke", body)]);
});
