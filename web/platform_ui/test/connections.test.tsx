import { fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { expect, it, vi } from "vitest";
import "../src/layout";
import { Connection, Connections } from "../src/connections";
import { controlSections } from "../src/projects";
import type { ScreenProps } from "../src/shell";
import { catalog } from "./connection-types";
import { renderControl } from "./fixtures";

const scope = { project: "widgets", env: "dev" };
const request = { ...scope, name: "orders" };
const list = "dev/connections";
const detail = list + "/details/orders";
const parameters = { path: "/orders" };
const oauth = "oauth2_authorization_code";
const redirect = "https://mgmt.acme.example/oauth/callback";
const write = (route: string, value: unknown) => [route, [{ request_id: expect.any(String), value }]];

function mount(
  path: string,
  options: {
    auth?: string;
    disabled?: boolean;
    edgeOnly?: boolean;
    missing?: boolean;
    readOnly?: boolean;
    provider?: string;
    failure?: string;
  } = {},
) {
  const reads: unknown[] = [];
  const writes: unknown[] = [];
  const openProvider = vi.fn();
  const row = {
    ...request,
    integration_type: "http",
    auth_type: options.auth ?? "basic",
    status: options.disabled ? "disabled" : "active",
    parameters,
    authority: "orders.example",
    external_system_id: null,
    log_level: "info",
    log_payload: false,
    active_generation: 7,
    credential_created_at: "2026-01-01T12:00:00Z",
    credential_created_by: "alex",
    refresh_status: null,
    expires_at: null,
  };
  const edge = { ...row, name: "scale", integration_type: "edge" };
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const address = new URL(String(url), "http://fixture");
    const route = address.pathname.slice("/wamn_control/".length);
    const result = (value: unknown) => Response.json([{ value }]);
    if (route === "env/list") return result({ envs: [{ name: "dev", state: "active" }] });
    if (!init?.body) {
      const input = Object.fromEntries([...address.searchParams].map(([key, value]) => [key, JSON.parse(value)]));
      reads.push([route, input]);
      if (route === "integration_type/list") return result({ integration_types: catalog() });
      if (route === "external_system/list") return result({ external_systems: [] });
      if (route === "connection/list") return result({ connections: options.edgeOnly ? [edge] : [edge, row] });
      if (route === "connection/get") {
        if (options.missing) return Response.json([{ error: { code: "not_found", detail: { field: "connection" } } }]);
        if (input.name === edge.name) return result(edge);
        return result(row.auth_type === oauth ? { ...row, redirect_uri: redirect } : row);
      }
      if (route === "connection/events") {
        const older = input.before != null;
        return result({
          events: [
            {
              id: older ? "first" : "second",
              event_type: older ? "created" : "updated",
              occurred_at: older ? "2026-01-01T12:00:00Z" : "2026-02-01T12:00:00Z",
              principal_id: "alex",
              generation: older ? 1 : 2,
              outcome: "ok",
            },
          ],
          next_before: older ? null : "second",
        });
      }
      return new Response(null, { status: 404 });
    }
    const body = JSON.parse(String(init.body));
    writes.push([route, body]);
    const [{ request_id }] = body;
    if (route === "connection/deactivate") row.status = "disabled";
    const value =
      route === "connection/authorize"
        ? { authorization_url: options.provider }
        : route === "connection/test"
          ? { ok: !options.failure, error: options.failure }
          : { name: row.name, env: row.env, principal_id: "alex", id: "orders" };
    return Response.json([{ request_id, value }]);
  };
  const sections = controlSections.map((section) => ({
    ...section,
    routes: section.routes?.map((route) => {
      if (route.component !== Connection && route.component !== Connections) return route;
      return {
        ...route,
        component: (props: ScreenProps) => {
          const holds = options.readOnly ? () => false : props.holds;
          return route.component === Connection ? (
            <Connection {...props} holds={holds} openProvider={openProvider} />
          ) : (
            <Connections {...props} holds={holds} />
          );
        },
      };
    }),
  }));
  renderControl("projects/widgets/" + path, sections, fetch, {
    org_admin: false,
    projects: [{ project: "widgets", admin_envs: ["dev"] }],
  });
  return { reads, writes, openProvider };
}

it("lists non-edge connections and opens their details", async () => {
  const { reads } = mount(list);
  const table = within(await screen.findByRole("table", { name: "Connections" }));
  const link = await table.findByRole("link", { name: request.name });
  expect(screen.getByRole("link", { name: "Connections" })).toBeTruthy();
  expect(table.queryByText("scale")).toBeNull();
  expect(table.getByText("http")).toBeTruthy();
  expect(table.getByText("basic")).toBeTruthy();
  expect(table.getByText("active")).toBeTruthy();
  fireEvent.click(link);
  await screen.findByText("alex");
  expect(screen.queryByText("Redirect address")).toBeNull();
  for (const [label, path] of [
    ["Edit", "edit"],
    ["Replace credential", "credential"],
    ["Copy", "copy"],
  ] as const)
    expect(screen.getByRole("link", { name: label }).getAttribute("href")).toBe(window.location.pathname + "/" + path);
  expect(screen.queryByRole("link", { name: "Activate" })).toBeNull();
  expect(reads).toEqual([
    ["connection/list", scope],
    ["connection/get", request],
  ]);
});

it("omits Replace credential when the connection uses no authentication", async () => {
  mount(detail, { auth: "none" });
  await screen.findByRole("link", { name: "Edit" });
  expect(screen.queryByRole("link", { name: "Replace credential" })).toBeNull();
  expect(screen.queryByText("Set credential")).toBeNull();
  expect(screen.queryByText(/wamn connection set-credential/)).toBeNull();
});

it("offers creation when only edge devices exist", async () => {
  mount(list, { edgeOnly: true });
  await screen.findByText(/no connections in this environment/);
  fireEvent.click(screen.getByRole("button", { name: "Create connection" }));
  await screen.findByLabelText("Integration type");
  await waitFor(() => expect(window.location.pathname).toMatch(/projects\/widgets\/dev\/connections\/create$/));
});

it.each(["scale", "missing"])("rejects details for %s", async (name) => {
  mount(list + "/details/" + name, { missing: name === "missing" });
  await screen.findByRole("heading", { name: "No page here" });
});

it.each([undefined, "Unreachable"])("tests saved parameters and shows the answer (%s)", async (failure) => {
  const { writes } = mount(detail, { failure });
  fireEvent.click(await screen.findByRole("button", { name: "Test" }));
  await screen.findByText(failure ? `The test failed: ${failure}.` : "The test passed.");
  expect(screen.queryByRole("button", { name: "Authorize" })).toBeNull();
  expect(writes).toEqual([write("connection/test", { ...request, parameters, credential: null, version: null })]);
});

it("confirms deactivation and refreshes details", async () => {
  const { writes } = mount(detail);
  fireEvent.click(await screen.findByRole("button", { name: "Deactivate" }));
  const dialog = within(await screen.findByRole("alertdialog"));
  expect(writes).toEqual([]);
  fireEvent.click(dialog.getByRole("button", { name: "Deactivate" }));
  await screen.findByText("disabled");
  expect(writes).toEqual([write("connection/deactivate", request)]);
  expect(screen.queryByRole("button", { name: /^(Test|Deactivate)$/ })).toBeNull();
});

it("hides authorization and deactivation when disabled", async () => {
  mount(detail, { auth: oauth, disabled: true });
  await screen.findByText("disabled");
  expect(screen.queryByRole("button", { name: /^(Authorize|Deactivate)$/ })).toBeNull();
});

it.each(["http", "https"])("opens an %s provider for OAuth", async (protocol) => {
  const provider = protocol + "://provider.example/start";
  const { openProvider, writes } = mount(detail, { auth: oauth, provider });
  await screen.findByText(redirect);
  expect(screen.queryByRole("button", { name: "Test" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Authorize" }));
  await waitFor(() => expect(openProvider).toHaveBeenCalledWith(provider));
  expect(writes).toEqual([write("connection/authorize", request)]);
});

it.each(["data:,invalid", "/relative"])("rejects provider address %s", async (provider) => {
  const { openProvider } = mount(detail, { auth: oauth, provider });
  fireEvent.click(await screen.findByRole("button", { name: "Authorize" }));
  await screen.findByRole("alert");
  expect(openProvider).not.toHaveBeenCalled();
});

it("appends older events and refreshes from newest", async () => {
  const { reads } = mount(detail);
  fireEvent.click(await screen.findByRole("link", { name: "Events" }));
  const older = { name: "Load older events" };
  fireEvent.click(await screen.findByRole("button", older));
  await screen.findByText("created");
  const table = within(screen.getByRole("table", { name: "Connection events" }));
  expect(table.getAllByText(/^(created|updated)$/).map((cell) => cell.textContent)).toEqual(["updated", "created"]);
  expect(screen.queryByRole("button", older)).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Refresh results" }));
  await screen.findByRole("button", older);
  expect(screen.queryByText("created")).toBeNull();
  expect(reads).toEqual([
    ["connection/get", request],
    ["connection/events", request],
    ["connection/events", { ...request, before: "second" }],
    ["connection/events", request],
  ]);
});

it("hides unheld details and creation links", async () => {
  mount(list, { readOnly: true });
  await screen.findByText(request.name);
  expect(screen.queryByRole("link", { name: request.name })).toBeNull();
  expect(screen.queryByRole("button", { name: "Create connection" })).toBeNull();
  expect(screen.queryByText(/wamn connection/)).toBeNull();
});

it.each(["basic", oauth])("hides unheld actions and commands for %s", async (auth) => {
  mount(detail, { auth, readOnly: true });
  await screen.findByText("alex");
  expect(screen.queryByRole("link", { name: "Events" })).toBeNull();
  expect(screen.queryByRole("link", { name: /^(Edit|Replace credential|Copy|Activate)$/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /^(Test|Authorize|Deactivate)$/ })).toBeNull();
  expect(screen.queryByText(/wamn connection/)).toBeNull();
});

it.each([list, detail, detail + "/events"])("keeps an admin of another environment out of %s", async (path) => {
  const { reads } = mount(path.replace("dev/", "prod/"));
  await screen.findByRole("heading", { name: "No page here" });
  expect(reads).toEqual([]);
});

it("hides Activate without the route on a disabled connection", async () => {
  mount(detail, { disabled: true, readOnly: true });
  await screen.findByText("disabled");
  expect(screen.queryByRole("link", { name: "Activate" })).toBeNull();
});
