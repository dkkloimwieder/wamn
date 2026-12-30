import { fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { expect, it } from "vitest";
import "../src/layout";
import { controlSections } from "../src/projects";
import { renderControl } from "./fixtures";

const scope = { project: "widgets", env: "dev" };
const request = { ...scope, name: "scale" };
const list = "dev/edge-devices";
const detail = list + "/details/scale";
const refusal = "This environment is inactive.";
const past = "2001-01-01T12:00:00Z";
const future = "2099-01-01T12:00:00Z";

function mount(
  path: string,
  options: {
    empty?: boolean;
    revoked?: boolean;
    refuse?: string;
    expiry?: string | null;
    failRevoke?: "refusal" | "http";
  } = {},
) {
  const { expiry = past } = options;
  let failure = options.failRevoke;
  const writes: unknown[] = [];
  const reads: unknown[] = [];
  const device = {
    name: request.name,
    display_name: "Plant scale",
    state: options.revoked ? "revoked" : "active",
    allowed_apps: ["archive", "orders"],
    expires_at: expiry,
  };
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const address = new URL(String(url), "http://fixture");
    const route = address.pathname.slice("/wamn_control/".length);
    const result = (value: unknown) => Response.json([{ value }]);
    if (route === "env/list") return result({ envs: [{ name: "dev", state: "active" }] });
    const error = { code: "invalid_input", detail: { field: "env", message: refusal } };
    if (route === "edge_device/list" || route === "env/status") {
      reads.push([
        route,
        Object.fromEntries([...address.searchParams].map(([key, value]) => [key, JSON.parse(value)])),
      ]);
      if (options.refuse === route) return Response.json([{ error }]);
      if (route === "env/status")
        return result({
          workloads: [
            { name: "orders-1", app: "orders" },
            { name: "tracker-1", app: "tracker" },
            { name: "other", app: null },
          ],
        });
      return result({ devices: options.empty ? [] : [device] });
    }
    const body = JSON.parse(String(init?.body));
    writes.push([route, body]);
    const [{ value, request_id }] = body;
    if (options.refuse === route) return Response.json([{ request_id, error }]);
    switch (route) {
      case "connection_app/grant":
        device.allowed_apps.push(value.app);
        break;
      case "connection_app/revoke":
        device.allowed_apps = device.allowed_apps.filter((app) => app !== value.app);
        break;
      case "edge_device/revoke":
        device.state = "revoked";
        if (failure) {
          const response =
            failure === "http" ? new Response(null, { status: 503 }) : Response.json([{ request_id, error }]);
          failure = undefined;
          return response;
        }
        break;
    }
    return Response.json([{ request_id, value: {} }]);
  };
  renderControl("projects/widgets/" + path, controlSections, fetch, {
    org_admin: false,
    projects: [{ project: "widgets", admin_envs: ["dev"] }],
  });
  return { reads, writes };
}

const write = (route: string, value: unknown) => [route, [{ request_id: expect.any(String), value }]];
const apps = () => within(screen.getByRole("table", { name: "Allowed apps" }));
function remove(app: string) {
  fireEvent.click(within(apps().getByText(app).closest("tr")!).getByRole("button", { name: "Remove" }));
}

it("lists devices, marks an expired login and opens the device", async () => {
  const { reads } = mount(list);
  const table = within(await screen.findByRole("table", { name: "Edge devices" }));
  const link = await table.findByRole("link", { name: "scale" });
  expect(screen.getByRole("link", { name: "Edge devices" })).toBeTruthy();
  expect(table.getByText("Plant scale")).toBeTruthy();
  expect(table.getByText("active")).toBeTruthy();
  expect(table.getByText("archive, orders")).toBeTruthy();
  expect(table.getByText("expired").closest("td")?.textContent).toContain("2001");
  expect(screen.getByText(/To renew a login/)).toBeTruthy();
  fireEvent.click(link);
  await screen.findByRole("table", { name: "Allowed apps" });
  expect(screen.getByText("expired")).toBeTruthy();
  expect(reads).toContainEqual(["edge_device/list", scope]);
});

it("shows the create command for an empty environment", async () => {
  mount(list, { empty: true });
  await screen.findByText(/no edge devices in this environment/);
  expect(
    screen.getByText(
      'wamn edge-device create --project widgets --env env.yaml \\ --name <device> --display-name "<text>" --role <role> \\ --lifetime-seconds 86400 --allow-app <app> \\ --output-dir <new private directory>',
    ),
  ).toBeTruthy();
});

it("allows a deployed app and removes deployed and undeployed apps", async () => {
  const { reads, writes } = mount(detail);
  fireEvent.keyDown(await screen.findByRole("button", { name: "Application" }), { key: "Enter" });
  const tracker = await screen.findByRole("option", { name: "tracker" });
  expect(screen.queryByRole("option", { name: "orders" })).toBeNull();
  fireEvent.keyDown(tracker, { key: "Enter" });
  flush();
  fireEvent.click(screen.getByRole("button", { name: "Allow app" }));
  await waitFor(() => expect(apps().getByText("tracker")).toBeTruthy());
  expect(screen.queryByRole("button", { name: "Allow app" })).toBeNull();
  remove("archive");
  await waitFor(() => expect(apps().queryByText("archive")).toBeNull());
  remove("orders");
  await screen.findByRole("button", { name: "Allow app" });
  expect(apps().queryByText("orders")).toBeNull();
  expect(reads).toContainEqual(["env/status", scope]);
  expect(writes).toEqual([
    write("connection_app/grant", { ...request, app: "tracker" }),
    write("connection_app/revoke", { ...request, app: "archive" }),
    write("connection_app/revoke", { ...request, app: "orders" }),
  ]);
});

it("revokes only after confirmation", async () => {
  const { writes } = mount(detail);
  const open = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Revoke device" }));
    return within(await screen.findByRole("alertdialog"));
  };
  const dialog = await open();
  fireEvent.click(dialog.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(writes).toEqual([]);
  fireEvent.click((await open()).getByRole("button", { name: "Revoke device" }));
  await screen.findByText("revoked");
  expect(screen.queryByRole("button", { name: "Revoke device" })).toBeNull();
  expect(writes).toEqual([write("edge_device/revoke", request)]);
});

it.each(["refusal", "http"] as const)(
  "shows the error of a failed revoke and repeats the same request (%s)",
  async (failRevoke) => {
    const { writes } = mount(detail, { expiry: future, failRevoke });
    fireEvent.click(await screen.findByRole("button", { name: "Revoke device" }));
    const dialog = within(await screen.findByRole("alertdialog"));
    fireEvent.click(dialog.getByRole("button", { name: "Revoke device" }));
    const repeat = await screen.findByRole("button", { name: "Repeat revoke" });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain(failRevoke === "refusal" ? refusal : "The result is unknown");
    expect(screen.getByText("revoked")).toBeTruthy();
    expect(
      screen.getByText("If the revoke reported an error, the device can still have a NATS login. Repeat the revoke."),
    ).toBeTruthy();
    fireEvent.click(repeat);
    const revoke = write("edge_device/revoke", request);
    await waitFor(() => {
      expect(writes).toEqual([revoke, revoke]);
      expect(screen.getByRole("button", { name: "Repeat revoke" }).hasAttribute("disabled")).toBe(false);
      expect(screen.queryByRole("alert")).toBeNull();
    });
  },
);

it.each([past, null])("shows a revoked device and its apps without actions (expiry %s)", async (expiry) => {
  mount(detail, { revoked: true, expiry });
  await screen.findByText("revoked");
  expect(apps().getByText("orders")).toBeTruthy();
  expect(screen.queryByRole("button", { name: /^(Allow app|Remove|Revoke device|Repeat revoke)$/ })).toBeNull();
});

it("offers only Repeat revoke for a revoked device with an unexpired login", async () => {
  mount(detail, { revoked: true, expiry: future });
  await screen.findByRole("button", { name: "Repeat revoke" });
  expect(screen.queryByRole("button", { name: /^(Allow app|Remove|Revoke device)$/ })).toBeNull();
});

it("shows the server refusal and keeps the allowed app", async () => {
  const { writes } = mount(detail, { refuse: "connection_app/revoke" });
  await screen.findByRole("table", { name: "Allowed apps" });
  remove("orders");
  await screen.findByText(refusal);
  expect(apps().getByText("orders")).toBeTruthy();
  expect(writes).toEqual([write("connection_app/revoke", { ...request, app: "orders" })]);
});

it("keeps device facts when env.status fails", async () => {
  mount(detail, { refuse: "env/status" });
  await screen.findByText(refusal);
  expect(screen.getByText("Plant scale")).toBeTruthy();
  expect(apps().getByText("archive")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Allow app" })).toBeNull();
});

it("shows no page for an unknown device", async () => {
  mount(list + "/details/missing");
  await screen.findByRole("heading", { name: "No page here" });
});

it.each(["prod/edge-devices", "prod/edge-devices/details/scale"])("keeps a dev admin out of %s", async (path) => {
  const { reads } = mount(path);
  await screen.findByRole("heading", { name: "No page here" });
  expect(screen.queryByRole("link", { name: "Edge devices" })).toBeNull();
  expect(reads).toEqual([]);
});
