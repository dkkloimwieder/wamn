import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { flush } from "solid-js";
import { user, type UserAccessResult } from "../src/control-client";
import { Shell } from "../src/shell";
// The shell loads its layout lazily. Loading it here keeps module transform
// time out of the first render that the tests wait for.
import "../src/layout";
import { userSections } from "../src/users";
import { CONTROL, identity, input, renderControl } from "./fixtures";

const principalId = "00000000-0000-4000-8000-000000000001";
const invitedUser = {
  principal_id: principalId,
  display_name: "Invited User",
  email: "invite@example.invalid",
  status: "active",
  principal_status: "active",
  org_admin: false,
};
const completed = (value: unknown, requestId?: string) =>
  new Response(JSON.stringify([{ value, ...(requestId ? { request_id: requestId } : {}) }]));
const userAccess = (
  current: typeof invitedUser | null,
  projects: UserAccessResult["projects"] = [],
  next_cursor: string | null = null,
  restarted = false,
) => completed({ user: current, projects, next_cursor, total: null, restarted });
describe("Users decisions", () => {
  it("requests user pages from the server and reloads from the first cursor", async () => {
    const requests: unknown[] = [];
    const fetch: typeof globalThis.fetch = async (url) => {
      const query = new URL(String(url), "http://fixture").searchParams;
      const input = {
        limit: Number(query.get("limit")),
        ...(query.has("cursor") ? { cursor: JSON.parse(query.get("cursor")!) } : {}),
      };
      requests.push(input);
      return completed({
        users: [{ ...invitedUser, display_name: input.cursor ? "Next User" : "First User" }],
        next_cursor: input.cursor ? null : "users-next",
        total: null,
      });
    };
    renderControl("users", userSections, fetch);
    await screen.findByRole("link", { name: "First User" });
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("link", { name: "Next User" });
    expect(screen.queryByRole("link", { name: "First User" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Refresh results" }));
    await screen.findByRole("link", { name: "First User" });
    {
      const observed = requests;
      expect(observed).toHaveProperty(["length"], 3);
      expect(observed).toHaveProperty(["0", "limit"], 25);
      expect(observed).toHaveProperty(["1", "limit"], 25);
      expect(observed).toHaveProperty(["1", "cursor"], "users-next");
      expect(observed).toHaveProperty(["2", "limit"], 25);
    }
  });

  it.each([true, false])("invites without implicit grants and reports delivery=%s", async (delivered) => {
    const writes: unknown[] = [];
    let invited = false;
    const session = identity(true);
    const fetch: typeof globalThis.fetch = async (url, init) => {
      if (String(url).endsWith("/user/invite")) {
        const [request] = JSON.parse(String(init?.body));
        writes.push(request.value);
        invited = true;
        return completed({ principal_id: principalId, invited: delivered, enrolled: !delivered }, request.request_id);
      }
      if (String(url).includes("/user/list")) return completed({ users: invited ? [invitedUser] : [] });
      return session.fetch(url, init);
    };
    window.history.pushState({}, "", `/${CONTROL}/users`);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" controlSections={userSections} />);
    await screen.findByRole("table", { name: "Users" });
    const header = screen.getByRole("button", { name: "Table controls" }).closest("header")!;
    fireEvent.click(within(header).getByRole("button", { name: "Invite user" }));
    await screen.findByRole("heading", { name: "Invite user" });
    expect(window.location.pathname).toBe(`/${CONTROL}/invite-user`);
    expect(screen.queryByRole("table", { name: "Users" })).toBeNull();
    input(screen.getByRole("textbox", { name: /^Email$/ }), invitedUser.email);
    input(screen.getByLabelText("Display name"), invitedUser.display_name);
    fireEvent.click(screen.getByRole("button", { name: "Invite user" }));
    await screen.findByText(delivered ? "User invited." : "User is already enrolled.");
    await screen.findByRole("link", { name: invitedUser.display_name });
    expect(window.location.pathname).toBe(`/${CONTROL}/users`);
    expect(screen.queryByRole("textbox", { name: "Display name" })).toBeNull();
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "email"], invitedUser.email);
      expect(observed).toHaveProperty(["0", "display_name"], invitedUser.display_name);
      expect(observed).toHaveProperty(["0", "memberships", "length"], 0);
      expect(observed).toHaveProperty(["0", "project_admins", "length"], 0);
      expect(observed).toHaveProperty(["0", "org_admin"], false);
    }

    const users = within(screen.getByRole("table", { name: "Users" }));

    expect(users.getByRole("img", { name: principalId }).getAttribute("title")).toBe(principalId);
    expect(users.getByRole("cell", { name: invitedUser.email })).toBeTruthy();
    expect(users.getByRole("cell", { name: "active" })).toBeTruthy();
    expect(users.getByRole("img", { name: "No" })).toBeTruthy();
    fireEvent.click(screen.getByRole("link", { name: invitedUser.display_name }));
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/users/${principalId}`));
  });
  it("keeps a refused invitation on the form with its values and error", async () => {
    const fetch: typeof globalThis.fetch = async (_url, init) => {
      const [request] = JSON.parse(String(init?.body));
      return new Response(
        JSON.stringify([
          {
            request_id: request.request_id,
            error: { code: "permission_denied", detail: { operation: user.invite.route.operation } },
          },
        ]),
      );
    };
    renderControl("invite-user", userSections, fetch);
    input(await screen.findByRole("textbox", { name: "Email" }), invitedUser.email);
    input(screen.getByLabelText("Display name"), invitedUser.display_name);
    fireEvent.click(screen.getByRole("button", { name: "Invite user" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "Email" })).toHaveProperty("value", invitedUser.email);
    expect(window.location.pathname).toBe(`/${CONTROL}/invite-user`);
  });

  it.each(["Deactivate user", "Activate user", "Grant org admin", "Revoke org admin"])(
    "refreshes after %s",
    async (action) => {
      let current = {
        ...invitedUser,
        status: action === "Activate user" ? "inactive" : "active",
        org_admin: action === "Revoke org admin",
      };
      const writes: string[] = [];
      const next: Record<string, string> = {
        "Deactivate user": "Activate user",
        "Activate user": "Deactivate user",
        "Grant org admin": "Revoke org admin",
        "Revoke org admin": "Grant org admin",
      };
      const fetch: typeof globalThis.fetch = async (url, init) => {
        const path = String(url);
        if (path.includes(user.access.route.template)) return userAccess(current);
        const [request] = JSON.parse(String(init?.body));
        {
          const observed = request.value;
          expect(observed).toHaveProperty(["principal_id"], principalId);
        }
        writes.push(path);
        current = {
          ...current,
          status: action === "Deactivate user" ? "inactive" : "active",
          org_admin: action === "Grant org admin",
        };
        return completed(
          { principal_id: principalId, status: current.status, org_admin: current.org_admin },
          request.request_id,
        );
      };
      renderControl(`users/${principalId}`, userSections, fetch);
      fireEvent.click(await screen.findByRole("button", { name: action }));
      await screen.findByRole("button", { name: next[action] });
      expect(screen.queryByRole("button", { name: action })).toBeNull();
      {
        const observed = writes;
        expect(observed).toHaveProperty(["length"], 1);
        expect(observed).toHaveProperty(
          ["0"],
          `/wamn_control/${action.includes("org admin") ? "org_admin" : "user"}/${action.split(" ")[0]!.toLowerCase()}`,
        );
      }
    },
  );
  it("keeps refused state and shows the server error", async () => {
    const fetch: typeof globalThis.fetch = async (url, init) => {
      if (String(url).includes(user.access.route.template)) return userAccess(invitedUser);
      const [request] = JSON.parse(String(init?.body));
      return new Response(
        JSON.stringify([
          {
            request_id: request.request_id,
            error: { code: "permission_denied", detail: { operation: user.deactivate.route.operation } },
          },
        ]),
      );
    };
    renderControl(`users/${principalId}`, userSections, fetch);
    fireEvent.click(await screen.findByRole("button", { name: "Deactivate user" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByLabelText("State").textContent).toBe("active");
    expect(screen.queryByRole("button", { name: "Activate user" })).toBeNull();
  });
});

describe("User decisions", () => {
  it("grants and revokes only dev admin from user project access", async () => {
    const writes: unknown[] = [];
    let admin = false;
    const fetch: typeof globalThis.fetch = async (url, init) => {
      const path = new URL(String(url), "http://fixture").pathname;
      if (path.endsWith(user.access.route.template))
        return userAccess(invitedUser, [
          {
            project: "widgets",
            state: "active",
            envs: [
              { name: "dev", state: "active", member: false, admin },
              { name: "prod", state: "active", member: true, admin: true },
            ],
          },
        ]);
      const [request] = JSON.parse(String(init?.body));
      writes.push({ path, value: request.value });
      admin = path.endsWith("/grant");
      return completed({ ...request.value, project_admin: admin }, request.request_id);
    };
    renderControl(`users/${principalId}/projects/widgets`, userSections, fetch, {
      org_admin: false,
      projects: [{ project: "widgets", admin_envs: ["dev"] }],
    });
    const table = within(await screen.findByRole("table", { name: "Memberships" }));
    await table.findByRole("link", { name: "dev" });
    expect(table.queryByRole("link", { name: "prod" })).toBeNull();
    expect(table.queryByRole("button", { name: "Revoke membership" })).toBeNull();
    expect(table.queryByRole("button", { name: "Revoke project admin" })).toBeNull();
    fireEvent.click(table.getByRole("button", { name: "Grant project admin" }));
    const revoke = await table.findByRole<HTMLButtonElement>("button", { name: "Revoke project admin" });
    await waitFor(() => expect(revoke.disabled).toBe(false));
    fireEvent.click(revoke);
    await table.findByRole("button", { name: "Grant project admin" });
    const value = { project: "widgets", env: "dev", principal_id: principalId };
    expect(writes).toEqual([
      { path: "/wamn_control/project_admin/grant", value },
      { path: "/wamn_control/project_admin/revoke", value },
    ]);
  });

  it.each([true, false])("uses current project grants (org admin at sign-in: %s)", async (orgAdmin) => {
    const writes: unknown[] = [];
    const reads: string[] = [];
    const project = "widgets";
    const previousProject = "old-project";
    const mine = { org_admin: orgAdmin, projects: [{ project: previousProject, admin_envs: ["dev"] }] };
    let revoked = false;
    const fetch: typeof globalThis.fetch = async (url, init) => {
      const { pathname: path, searchParams } = new URL(String(url), "http://localhost");
      if (init?.method === "GET") reads.push(path);
      if (path.endsWith(user.access.route.template)) {
        if (revoked) {
          return new Response(
            JSON.stringify({ error: { code: "permission-denied", operation: user.access.route.operation } }),
            { status: 403 },
          );
        }
        return userAccess(
          invitedUser,
          [
            {
              project: mine.org_admin ? previousProject : project,
              state: "active",
              envs: [{ name: "dev", state: "active", admin: false, member: writes.length > 0 }],
            },
          ],
          mine.org_admin ? "next" : null,
          !mine.org_admin && searchParams.has("cursor"),
        );
      }
      if (path.endsWith("/env/list")) return completed({ envs: [{ name: "dev", state: "active" }] });
      const [request] = JSON.parse(String(init?.body));
      writes.push(request.value);
      return completed({ ...request.value, member: true }, request.request_id);
    };
    renderControl(`users/${principalId}`, userSections, fetch, mine);
    await screen.findByRole("heading", { level: 1, name: invitedUser.display_name });
    if (orgAdmin) {
      fireEvent.click(screen.getByRole("link", { name: "Project access" }));
      const initial = within(await screen.findByRole("table", { name: "Project access" }));
      await initial.findByRole("link", { name: previousProject });
    }
    mine.org_admin = false;
    mine.projects = [
      { project, admin_envs: ["dev"] },
      { project: previousProject, admin_envs: [] },
    ];
    if (orgAdmin) fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    else fireEvent.click(screen.getByRole("link", { name: "Project access" }));
    const access = within(await screen.findByRole("table", { name: "Project access" }));
    await access.findByRole("link", { name: project });
    expect(access.queryByRole("link", { name: previousProject })).toBeNull();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Previous page" }).disabled).toBe(true);
    fireEvent.click(screen.getByRole("link", { name: "Memberships" }));
    const grant = await screen.findByRole("button", { name: "Grant membership" });
    const beforeGrant = reads.length;
    fireEvent.click(grant);
    fireEvent.keyDown(await screen.findByRole("button", { name: "Project" }), { key: "Enter" });
    expect(reads.slice(beforeGrant)).toEqual([user.access.route.template]);
    fireEvent.keyDown(await screen.findByRole("option", { name: project }), { key: "Enter" });
    flush();
    fireEvent.keyDown(screen.getByRole("button", { name: "Environment" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "dev" }), { key: "Enter" });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Grant membership" }));
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/users/${principalId}/memberships`));
    const memberships = within(await screen.findByRole("table", { name: "Memberships" }));
    await memberships.findByRole("link", { name: "dev" });
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "principal_id"], principalId);
      expect(observed).toHaveProperty(["0", "project"], project);
      expect(observed).toHaveProperty(["0", "env"], "dev");
    }
    revoked = true;
    fireEvent.click(screen.getByRole("button", { name: "Refresh results" }));
    await screen.findByRole("alert");
    expect(screen.queryByRole("table", { name: "Memberships" })).toBeNull();
  });
  it("reads project access once and views all four writes to the addressed user", async () => {
    const calls: string[] = [];
    const writes: { path: string; value: unknown }[] = [];
    let envs: string[] = [];
    let projectAdmin = false;
    let unavailable = false;
    const transportFetch: typeof globalThis.fetch = async (url, init) => {
      const { pathname: path, searchParams } = new URL(String(url), "http://localhost");
      calls.push(path);
      if (path.endsWith(user.access.route.template)) {
        if (unavailable) return new Response(null, { status: 503 });
        expect(searchParams.get("principal_id")).toBe(JSON.stringify(principalId));
        const projects: UserAccessResult["projects"] = [
          {
            project: "gadgets",
            state: "active",
            envs: [{ name: "preview", state: "active", admin: false, member: true }],
          },
          {
            project: "widgets",
            state: "active",
            envs: [{ name: "dev", state: "active", admin: projectAdmin, member: envs.includes("dev") }],
          },
        ];
        const project = searchParams.get("project");
        return userAccess(
          invitedUser,
          project === null ? projects : projects.filter((row) => row.project === JSON.parse(project)),
        );
      }
      if (path.endsWith("/project/list")) return completed({ projects: [{ name: "widgets", active: true }] });
      if (path.endsWith("/env/list")) return completed({ envs: [{ name: "dev", state: "active" }] });
      const [request] = JSON.parse(String(init?.body));
      writes.push({ path, value: request.value });
      if (path.endsWith("/member/grant")) envs = ["dev"];
      if (path.endsWith("/member/revoke")) envs = [];
      if (path.endsWith("/project_admin/grant")) projectAdmin = true;
      if (path.endsWith("/project_admin/revoke")) projectAdmin = false;
      return completed({ ...request.value, member: envs.length > 0, project_admin: projectAdmin }, request.request_id);
    };
    renderControl(`users/${principalId}`, userSections, transportFetch);
    await screen.findByRole("heading", { name: invitedUser.display_name });
    expect(document.title).toContain(invitedUser.display_name);
    expect(screen.getByText(invitedUser.email)).toBeTruthy();
    expect(screen.getByLabelText("State").textContent).toBe("active");
    expect(screen.getByTitle(principalId)).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
    const before = calls.length;
    fireEvent.click(screen.getByRole("link", { name: "Project access" }));
    const table = await screen.findByRole("table", { name: "Project access" });
    expect(screen.getAllByRole("table")).toHaveLength(1);
    await within(table).findByRole("link", { name: "widgets" });
    const row = within(table.querySelector<HTMLElement>('tr[data-row="gadgets"]')!);
    expect(row.getByRole("cell", { name: invitedUser.display_name })).toBeTruthy();
    expect(row.getByRole("cell", { name: invitedUser.email })).toBeTruthy();
    expect(row.getByRole("img", { name: principalId }).getAttribute("title")).toBe(principalId);
    expect(row.getByRole("img", { name: "No" })).toBeTruthy();
    expect(row.getByRole("cell", { name: "0" })).toBeTruthy();
    expect(calls.slice(before)).toEqual([user.access.route.template]);
    fireEvent.click(within(table).getByRole("link", { name: "widgets" }));
    await screen.findByRole("table", { name: "Memberships" });
    fireEvent.click(screen.getByRole("button", { name: "Grant membership" }));
    await screen.findByRole("heading", { name: "Grant membership" });
    expect(screen.queryByRole("table")).toBeNull();
    fireEvent.keyDown(await screen.findByRole("button", { name: "Environment" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "dev" }), { key: "Enter" });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Grant membership" }));
    await screen.findByRole("button", { name: "Revoke membership" });
    expect(window.location.pathname).toBe(`/${CONTROL}/users/${principalId}/projects/widgets`);
    const memberships = within(screen.getByRole("table", { name: "Memberships" }));

    expect(memberships.getByRole("cell", { name: "active" })).toBeTruthy();
    expect(screen.queryByRole("form")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Grant project admin" }));
    const revokeAdmin = await screen.findByRole("button", { name: "Revoke project admin" });

    fireEvent.click(revokeAdmin);
    await screen.findByRole("button", { name: "Grant project admin" });
    const revoke = memberships.getByRole("button", { name: "Revoke membership" });

    fireEvent.click(revoke);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Revoke membership" })).toBeNull());
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 4);
      expect(observed).toHaveProperty(["0", "path"], "/wamn_control/member/grant");
      expect(observed).toHaveProperty(["0", "value", "principal_id"], principalId);
      expect(observed).toHaveProperty(["0", "value", "project"], "widgets");
      expect(observed).toHaveProperty(["0", "value", "env"], "dev");
      expect(observed).toHaveProperty(["1", "path"], "/wamn_control/project_admin/grant");
      expect(observed[1]?.value).toEqual({ principal_id: principalId, project: "widgets", env: "dev" });
      expect(observed).toHaveProperty(["2", "path"], "/wamn_control/project_admin/revoke");
      expect(observed[2]?.value).toEqual({ principal_id: principalId, project: "widgets", env: "dev" });
      expect(observed).toHaveProperty(["3", "path"], "/wamn_control/member/revoke");
      expect(observed).toHaveProperty(["3", "value", "principal_id"], principalId);
      expect(observed).toHaveProperty(["3", "value", "project"], "widgets");
      expect(observed).toHaveProperty(["3", "value", "env"], "dev");
    }

    unavailable = true;
    fireEvent.click(screen.getByRole("link", { name: invitedUser.display_name }));
    await screen.findByRole("alert");
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(principalId.slice(0, 8));
  });
  it("shows the missing page when a grant link names an invalid user", async () => {
    renderControl("users/invalid-id/memberships/grant", userSections, async () =>
      Response.json({ error: { code: "schema-invalid", data: { pointer: "/0/principal_id" } } }, { status: 400 }),
    );
    await screen.findByRole("heading", { name: "No page here" });
    expect(screen.queryByRole("button", { name: "Grant membership" })).toBeNull();
  });
});

it.each([true, false])("shows the right covering membership when org admin is %s", async (org_admin) => {
  renderControl(`users/${principalId}/projects/widgets`, userSections, async () =>
    userAccess({ ...invitedUser, org_admin }, [
      {
        project: "widgets",
        state: "active",
        envs: [
          { name: "dev", state: "active", member: true, admin: true },
          { name: "prod", state: "inactive", member: false, admin: false },
        ],
      },
    ]),
  );
  const table = within(await screen.findByRole("table", { name: "Memberships" }));
  expect(table.queryByRole("button", { name: "Revoke membership" })).toBeNull();
  const prod = within(table.getByRole("link", { name: "prod" }).closest("tr")!);
  expect(prod.getAllByRole("cell", { name: "No" })).toHaveLength(2);
  if (org_admin) {
    expect(table.getAllByText("Yes, from org admin")).toHaveLength(2);
    expect(table.queryByRole("button", { name: "Revoke project admin" })).toBeNull();
  } else {
    expect(table.getByText("Yes, from project admin")).toBeTruthy();
    expect(table.getByRole("button", { name: "Revoke project admin" })).toBeTruthy();
  }
});
