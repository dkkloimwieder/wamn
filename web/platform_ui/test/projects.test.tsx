import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { member } from "../src/control-client";
import { Shell } from "../src/shell";
// Load the layout before the first render.
import "../src/layout";
import { controlSections } from "../src/projects";
import { CONTROL, identity, input, renderControl } from "./fixtures";

describe("Projects and Project", () => {
  it.each(["envs", "members"] as const)("requests %s by project and cursor", async (table) => {
    const requests: unknown[] = [];
    const fetch: typeof globalThis.fetch = async (url) => {
      const address = new URL(String(url), "http://fixture");
      if (address.pathname.endsWith("/project/list"))
        return new Response(
          JSON.stringify([{ value: { projects: [{ name: "widgets", active: true }], next_cursor: null, total: 1 } }]),
        );
      if (address.pathname.endsWith("/env/list") && !address.searchParams.has("limit"))
        return new Response(JSON.stringify([{ value: { envs: [] } }]));
      const input = Object.fromEntries([...address.searchParams].map(([name, value]) => [name, JSON.parse(value)]));
      requests.push(input);
      const label = input.cursor ? "Second" : "First";
      const rows =
        table === "envs"
          ? [{ name: label, state: "active" }]
          : [
              {
                principal_id: label,
                email: `${label}@example.invalid`,
                display_name: label,
                org_admin: false,
                admin_envs: [],
                envs: [],
              },
            ];
      return new Response(
        JSON.stringify([{ value: { [table]: rows, next_cursor: input.cursor ? null : "next", total: null } }]),
      );
    };
    renderControl(`projects/widgets/${table}`, controlSections, fetch);
    const grid = within(await screen.findByRole("table", { name: table === "envs" ? "Environments" : "Members" }));
    await grid.findByRole("link", { name: "First" });
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await grid.findByRole("link", { name: "Second" });
    expect(grid.queryByRole("link", { name: "First" })).toBeNull();
    {
      const observed = requests;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0", "project"], "widgets");
      expect(observed).toHaveProperty(["0", "limit"], 25);
      expect(observed).toHaveProperty(["1", "project"], "widgets");
      expect(observed).toHaveProperty(["1", "limit"], 25);
      expect(observed).toHaveProperty(["1", "cursor"], "next");
    }
  });

  const stoppedProject: typeof globalThis.fetch = async (url) =>
    Response.json([
      {
        value: String(url).includes("/project/list")
          ? { projects: [{ name: "widgets", active: false }] }
          : { envs: [{ name: "dev", state: "active" }] },
      },
    ]);

  it("lists environments as text for a stopped project", async () => {
    renderControl("projects/widgets/envs", controlSections, stoppedProject);
    const table = within(await screen.findByRole("table", { name: "Environments" }));
    const row = within(await table.findByRole("row", { name: /dev/ }));
    expect(row.getByRole("cell", { name: "active" })).toBeTruthy();
    expect(row.queryByRole("link")).toBeNull();
    expect(screen.queryByRole("button", { name: "Open environment" })).toBeNull();
  });

  it("blocks a direct membership grant for a stopped project", async () => {
    renderControl("projects/widgets/members/grant", controlSections, stoppedProject);
    await screen.findByRole("heading", { name: "No page here" });
    expect(screen.queryByRole("button", { name: "Grant membership" })).toBeNull();
  });

  it("requests the members of the selected environment and filters nothing", async () => {
    const requests: unknown[] = [];
    const fetch: typeof globalThis.fetch = async (url) => {
      const address = new URL(String(url), "http://fixture");
      if (address.pathname.endsWith("/env/list"))
        return new Response(JSON.stringify([{ value: { envs: [{ name: "dev", state: "active" }] } }]));
      if (address.pathname.endsWith("/project/list"))
        return new Response(JSON.stringify([{ value: { projects: [{ name: "widgets", active: true }] } }]));
      requests.push(Object.fromEntries([...address.searchParams].map(([name, value]) => [name, JSON.parse(value)])));
      // The browser shows these rows as the server returns them.
      const members = ["Alex", "Blair"].map((name, index) => ({
        principal_id: name,
        email: `${name}@example.invalid`,
        display_name: name,
        org_admin: false,
        admin_envs: [],
        envs: index === 0 ? ["dev", "prod"] : [],
      }));
      return new Response(JSON.stringify([{ value: { members, next_cursor: null, total: 2 } }]));
    };
    renderControl("projects/widgets/dev/members", controlSections, fetch);
    const members = await screen.findByRole("table", { name: "Members" });
    await within(members).findByRole("link", { name: "Alex" });
    expect(within(members).getByRole("link", { name: "Blair" })).toBeTruthy();
    const alex = within(members).getByRole("link", { name: "Alex" }).closest("tr")!;
    expect(within(alex).getByRole("cell", { name: "2" })).toBeTruthy();
    {
      const observed = requests;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "project"], "widgets");
      expect(observed).toHaveProperty(["0", "env"], "dev");
      expect(observed).toHaveProperty(["0", "limit"], 25);
    }
  });

  it("lists only control.mine projects for a project admin without calling project.list", async () => {
    const session = identity(true, {
      org_admin: false,
      projects: [
        { project: "widgets", admin_envs: ["dev"] },
        { project: "gadgets", admin_envs: [] },
      ],
    });
    window.history.pushState({}, "", `/${CONTROL}/projects`);
    vi.stubGlobal("fetch", session.fetch);
    render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
    await within(await screen.findByRole("table", { name: "Projects" })).findByRole(
      "link",
      { name: "widgets" },
      { timeout: 5000 },
    );
    expect(window.location.pathname).toBe(`/${CONTROL}/projects`);
    expect(screen.queryByRole("link", { name: "gadgets" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Create project" })).toBeNull();
    const table = within(screen.getByRole("table", { name: "Projects" }));

    expect(table.getByRole("cell", { name: "dev" })).toBeTruthy();
    expect(table.getByRole("img", { name: "No" })).toBeTruthy();
    {
      const observed = session.state.calls;
      expect(observed).toHaveProperty(["length"], 3);
      expect(observed).toHaveProperty(["0"], "/password/renew");
      expect(observed).toHaveProperty(["1"], "/wamn_control/control/mine");
      expect(observed).toHaveProperty(["2"], "/wamn_control/control/mine");
    }
    expect(session.state.queries[1]).toEqual({});
    {
      const observed = session.state.queries[2];
      expect(observed).toHaveProperty(["limit"], "25");
    }
    fireEvent.click(screen.getByRole("button", { name: "Refresh results" }));
    await waitFor(() => expect(session.state.calls.filter((call) => call.endsWith("/control/mine"))).toHaveLength(3));
  });
  it("lands Control on its splash and reads control.mine once", async () => {
    const session = identity(true);
    const fetch: typeof globalThis.fetch = async (url, init) =>
      String(url).startsWith("/wamn_control/project/list")
        ? new Response(JSON.stringify([{ value: { projects: [{ name: "widgets", active: true }] } }]))
        : session.fetch(url, init);
    window.history.pushState({}, "", `/${CONTROL}`);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
    await screen.findByRole("heading", { name: "Control" });
    expect(window.location.pathname).toBe(`/${CONTROL}`);
    fireEvent.click(screen.getByRole("link", { name: "All projects" }));
    await screen.findByRole("table", { name: "Projects" });
    await within(screen.getByRole("table", { name: "Projects" })).findByRole("link", { name: "widgets" });
    expect(
      await within(screen.getByRole("table", { name: "Projects" })).findByRole("cell", { name: "active" }),
    ).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "State" })).toBeTruthy();
    expect(window.location.pathname).toBe(`/${CONTROL}/projects`);
    expect(session.state.calls.filter((path) => path.endsWith("/control/mine"))).toHaveLength(1);
  });

  it("creates a project named create and keeps its detail address reachable", async () => {
    const projects: string[] = [];
    const writes: unknown[] = [];
    const session = identity(true);
    const fetch: typeof globalThis.fetch = async (url, init) => {
      if (!String(url).includes("/wamn_control/project/")) return session.fetch(url, init);
      if (String(url).endsWith("/project/create")) {
        const body = JSON.parse(String(init?.body));
        writes.push(body);
        projects.push(body[0].value.project);
        return new Response(
          JSON.stringify([{ request_id: body[0].request_id, value: { project: body[0].value.project } }]),
        );
      }
      return new Response(JSON.stringify([{ value: { projects: projects.map((name) => ({ name, active: false })) } }]));
    };
    window.history.pushState({}, "", `/${CONTROL}/projects`);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
    await screen.findByRole("table", { name: "Projects" });
    fireEvent.click(screen.getByRole("button", { name: "Create project" }));
    await screen.findByRole("heading", { name: "Create project" });
    expect(window.location.pathname).toBe(`/${CONTROL}/create-project`);
    expect(screen.queryByRole("table", { name: "Projects" })).toBeNull();
    input(screen.getByLabelText("Project name"), "create");
    fireEvent.click(screen.getByRole("button", { name: "Create project" }));
    await screen.findByRole("link", { name: "create" });
    expect(window.location.pathname).toBe(`/${CONTROL}/projects`);
    expect(screen.queryByLabelText("Project name")).toBeNull();
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "length"], 1);
      expect(observed).toHaveProperty(["0", "0", "request_id"], expect.any(String));
      expect(observed).toHaveProperty(["0", "0", "value", "project"], "create");
    }

    expect(
      within(screen.getByRole("table", { name: "Projects" })).getByRole("cell", { name: "inactive" }),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("link", { name: "create" }));
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/projects/create`));
  });

  it("opens the create form directly and cancels to Projects without writing", async () => {
    const session = identity(true);
    const fetch: typeof globalThis.fetch = async (url, init) =>
      String(url).includes("/project/list")
        ? new Response(JSON.stringify([{ value: { projects: [] } }]))
        : session.fetch(url, init);
    window.history.pushState({}, "", `/${CONTROL}/create-project`);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
    await screen.findByRole("heading", { name: "Create project" });
    const location = within(screen.getByRole("navigation", { name: "Platform location" }));
    expect(location.getByRole("link", { name: "Projects" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await screen.findByRole("table", { name: "Projects" });
    expect(window.location.pathname).toBe(`/${CONTROL}/projects`);
    {
      const observed = session.state.calls;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0"], "/password/renew");
      expect(observed).toHaveProperty(["1"], "/wamn_control/control/mine");
    }
  });

  it("rejects incomplete membership input without reporting success", async () => {
    const writes: RequestInit[] = [];
    const fetch: typeof globalThis.fetch = async (url, init) => {
      if (init?.method === "POST") writes.push(init);
      const value = String(url).includes("/env/list")
        ? { envs: [{ name: "dev", state: "active" }] }
        : String(url).includes("/project/list")
          ? { projects: [{ name: "widgets", active: true }] }
          : { members: [] };
      return new Response(JSON.stringify([{ value }]));
    };
    renderControl("projects/widgets/members/grant", controlSections, fetch);
    fireEvent.click(await screen.findByRole("button", { name: "Grant membership" }));
    expect((await screen.findByRole("alert")).textContent).not.toBe("");
    expect(screen.queryByRole("status")).toBeNull();
    expect(writes).toHaveLength(0);
  });

  it("shows every environment and member field and links to the member screen", async () => {
    const principalId = "12345678-1234-4000-8000-000000000001";
    const calls: string[] = [];
    const fetch: typeof globalThis.fetch = async (url) => {
      const path = new URL(String(url), "http://localhost").pathname;
      if (!path.endsWith("/env/list")) calls.push(path);
      const value = path.endsWith("/env/list")
        ? { envs: [{ name: "envs", state: "inactive" }] }
        : path.endsWith("/project/list")
          ? { projects: [{ name: "widgets", active: true }] }
          : {
              members: [
                {
                  principal_id: principalId,
                  display_name: "Alex",
                  email: "alex@example.invalid",
                  org_admin: true,
                  admin_envs: ["envs"],
                  envs: ["envs"],
                },
              ],
            };
      return new Response(JSON.stringify([{ value }]));
    };
    renderControl("projects/widgets/members", controlSections, fetch);
    await screen.findByText("Alex");
    const members = screen.getByRole("table", { name: "Members" });

    expect(within(members).getByText("alex@example.invalid")).toBeTruthy();
    expect(within(members).getAllByRole("img", { name: "Yes" })).toBeTruthy();
    expect(within(members).getByRole("img", { name: principalId }).getAttribute("title")).toBe(principalId);
    expect(screen.queryByRole("table", { name: "Memberships for alex@example.invalid" })).toBeNull();
    {
      const observed = calls.sort();
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0"], "/wamn_control/member/list");
      expect(observed).toHaveProperty(["1"], "/wamn_control/project/list");
    }
    fireEvent.click(within(members).getByRole("link", { name: "Alex" }));
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/members/${principalId}`));
    const memberships = await screen.findByRole("table", { name: "Memberships for alex@example.invalid" });
    expect(within(memberships).getByRole("link", { name: "envs" }).getAttribute("href")).toBe(
      `/${CONTROL}/projects/widgets/%65nvs`,
    );
  });
});

describe("Project page errors", () => {
  it("shows a failed member page load once", async () => {
    const fetch: typeof globalThis.fetch = async (url) => {
      if (String(url).includes("/env/list")) return new Response(JSON.stringify([{ value: { envs: [] } }]));
      if (String(url).includes("/member/list"))
        return new Response(
          JSON.stringify([
            {
              error: { code: "permission_denied", detail: { operation: member.list.route.operation } },
            },
          ]),
        );
      return new Response(JSON.stringify([{ value: { projects: [{ name: "widgets", active: true }] } }]));
    };
    renderControl("projects/widgets/members", controlSections, fetch);
    expect(await screen.findByRole("alert")).toBeTruthy();
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });
});

describe("Project member", () => {
  it.each([false, true])("changes admin for one environment at a time (org admin: %s)", async (orgAdmin) => {
    const principal_id = "12345678-1234-4000-8000-000000000001";
    const writes: unknown[] = [];
    let admin = false;
    const fetch: typeof globalThis.fetch = async (url, init) => {
      const path = new URL(String(url), "http://fixture").pathname;
      if (path.endsWith("/project/list"))
        return Response.json([{ value: { projects: [{ name: "widgets", active: true }] } }]);
      if (path.endsWith("/env/list"))
        return Response.json([{ value: { envs: ["dev", "prod"].map((name) => ({ name, state: "active" })) } }]);
      if (path.endsWith("/member/list"))
        return Response.json([
          {
            value: {
              members: [
                {
                  principal_id,
                  display_name: "Alex",
                  email: "alex@example.invalid",
                  org_admin: false,
                  admin_envs: admin ? ["dev"] : [],
                  envs: ["dev"],
                },
              ],
            },
          },
        ]);
      const [request] = JSON.parse(String(init?.body));
      writes.push({ path, value: request.value });
      admin = path.endsWith("/grant");
      return Response.json([{ request_id: request.request_id, value: { ...request.value, project_admin: admin } }]);
    };
    renderControl(`projects/widgets/members/${principal_id}`, controlSections, fetch, {
      org_admin: orgAdmin,
      projects: [{ project: "widgets", admin_envs: ["dev"] }],
    });
    const table = within(await screen.findByRole("table", { name: "Memberships for alex@example.invalid" }));
    const dev = within((await table.findByRole("link", { name: "dev" })).closest("tr")!);
    expect(dev.getByRole("button", { name: "Revoke membership" })).toBeTruthy();
    if (orgAdmin) {
      const prod = within(table.getByRole("link", { name: "prod" }).closest("tr")!);
      expect(prod.getByRole("button", { name: "Grant project admin" })).toBeTruthy();
      expect(prod.getByRole("button", { name: /Grant membership/ })).toBeTruthy();
    } else {
      expect(screen.queryByRole("link", { name: "prod" })).toBeNull();
      expect(table.getByRole("button", { name: "Grant project admin" })).toBeTruthy();
    }
    fireEvent.click(dev.getByRole("button", { name: "Grant project admin" }));
    const revoke = await table.findByRole<HTMLButtonElement>("button", { name: "Revoke project admin" });
    await waitFor(() => expect(revoke.disabled).toBe(false));
    fireEvent.click(revoke);
    await waitFor(() => expect(table.queryByRole("button", { name: "Revoke project admin" })).toBeNull());
    const value = { project: "widgets", env: "dev", principal_id };
    expect(writes).toEqual([
      { path: "/wamn_control/project_admin/grant", value },
      { path: "/wamn_control/project_admin/revoke", value },
    ]);
  });

  it.each(["Revoke membership", "Revoke project admin"])(
    "returns to Members when %s removes the member from the project",
    async (action) => {
      const principalId = "12345678-1234-4000-8000-000000000001";
      let removed = false;
      const session = identity(true, {
        org_admin: false,
        projects: [{ project: "widgets", admin_envs: ["dev"] }],
      });
      const fetch: typeof globalThis.fetch = async (url, init) => {
        const path = new URL(String(url), "http://localhost").pathname;
        if (path.endsWith("/env/list"))
          return new Response(JSON.stringify([{ value: { envs: [{ name: "dev", state: "active" }] } }]));
        if (path.endsWith("/member/list"))
          return new Response(
            JSON.stringify([
              {
                value: {
                  members: removed
                    ? []
                    : [
                        {
                          principal_id: principalId,
                          display_name: "Alex",
                          email: "alex@example.invalid",
                          org_admin: false,
                          admin_envs: action === "Revoke project admin" ? ["dev"] : [],
                          envs: action === "Revoke membership" ? ["dev"] : [],
                        },
                      ],
                },
              },
            ]),
          );
        if (path.endsWith("/revoke")) {
          const [request] = JSON.parse(String(init?.body));
          removed = true;
          return new Response(
            JSON.stringify([
              {
                request_id: request.request_id,
                value: { ...request.value, member: false, project_admin: false },
              },
            ]),
          );
        }
        return session.fetch(url, init);
      };
      window.history.pushState({}, "", `/${CONTROL}/projects/widgets/members/${principalId}`);
      vi.stubGlobal("fetch", fetch);
      render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
      fireEvent.click(await screen.findByRole("button", { name: action }));
      await screen.findByRole("table", { name: "Members" });
      expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/members`);
      expect(screen.queryByRole("link", { name: "Alex" })).toBeNull();
      expect(screen.queryByRole("heading", { name: "No page here" })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Grant membership" }));
      await screen.findByRole("heading", { name: "Grant membership" });
      expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/members/grant`);
      expect(await screen.findByRole("textbox", { name: "User ID" })).toBeTruthy();
    },
  );

  it("lets a project admin open a member and grant or revoke one membership per command", async () => {
    const principalId = "12345678-1234-4000-8000-000000000001";
    let envs = ["dev"];
    const writes: unknown[] = [];
    const session = identity(true, {
      org_admin: false,
      projects: [{ project: "widgets", admin_envs: ["dev"] }],
    });
    const fetch: typeof globalThis.fetch = async (url, init) => {
      const path = new URL(String(url), "http://localhost").pathname;
      if (path.endsWith("/env/list"))
        return new Response(JSON.stringify([{ value: { envs: [{ name: "dev", state: "active" }] } }]));
      if (path.endsWith("/member/list"))
        return new Response(
          JSON.stringify([
            {
              value: {
                members: [
                  {
                    principal_id: principalId,
                    display_name: "Alex",
                    email: "alex@example.invalid",
                    org_admin: false,
                    admin_envs: [],
                    envs,
                  },
                ],
              },
            },
          ]),
        );
      if (path.endsWith("/member/grant") || path.endsWith("/member/revoke")) {
        const [request] = JSON.parse(String(init?.body));
        writes.push({ path, value: request.value });
        envs = path.endsWith("/grant") ? ["dev"] : [];
        return new Response(
          JSON.stringify([{ request_id: request.request_id, value: { ...request.value, member: envs.length > 0 } }]),
        );
      }
      return session.fetch(url, init);
    };
    window.history.pushState({}, "", `/${CONTROL}/projects/widgets/members`);
    vi.stubGlobal("fetch", fetch);
    render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
    fireEvent.click(await screen.findByRole("link", { name: "Alex" }));
    const table = await screen.findByRole("table", { name: "Memberships for alex@example.invalid" });
    expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/members/${principalId}`);
    expect(table.closest("td")).toBeNull();
    expect(screen.queryByRole("table", { name: "Members" })).toBeNull();
    const breadcrumbs = within(screen.getByRole("navigation", { name: "Platform location" }));
    expect(breadcrumbs.getByRole("link", { name: "Members" })).toBeTruthy();
    expect(breadcrumbs.getByRole("link", { name: "widgets" })).toBeTruthy();
    const revoke = within(table).getByRole("button", { name: "Revoke membership" });

    fireEvent.click(revoke);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Revoke membership" })).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Grant membership" }));
    await screen.findByRole("heading", { name: "Grant membership" });
    expect(screen.queryByRole("table")).toBeNull();
    fireEvent.keyDown(await screen.findByRole("button", { name: "Environment" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "dev" }), { key: "Enter" });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Grant membership" }));
    await screen.findByRole("button", { name: "Revoke membership" });
    {
      const observed = writes;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0", "path"], "/wamn_control/member/revoke");
      expect(observed).toHaveProperty(["0", "value", "project"], "widgets");
      expect(observed).toHaveProperty(["0", "value", "env"], "dev");
      expect(observed).toHaveProperty(["0", "value", "principal_id"], principalId);
      expect(observed).toHaveProperty(["1", "path"], "/wamn_control/member/grant");
      expect(observed).toHaveProperty(["1", "value", "project"], "widgets");
      expect(observed).toHaveProperty(["1", "value", "env"], "dev");
      expect(observed).toHaveProperty(["1", "value", "principal_id"], principalId);
    }
    {
      const observed = session.state.calls;
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0"], "/password/renew");
      expect(observed).toHaveProperty(["1"], "/wamn_control/control/mine");
    }
  });
});

describe("project state action", () => {
  function setup(partial = false) {
    const jobs = [
      { env: "dev", job: "stop-dev" },
      { env: "prod", job: "stop-prod" },
    ];
    const states = new Map(jobs.map(({ env }) => [env, "running"]));
    const writes: string[] = [];
    const reads: unknown[] = [];
    let active = true;
    let lists = 0;
    renderControl("projects/widgets", controlSections, async (url, init) => {
      const address = new URL(String(url), "http://fixture");
      const path = address.pathname;
      if (path.endsWith("/project/deactivate")) {
        writes.push(path);
        active = false;
        if (partial) {
          const error = { code: "job_not_started", detail: { env: ["prod"], completed: [jobs[0]] } };
          return new Response(JSON.stringify({ error }), { status: 400 });
        }
        return new Response(
          JSON.stringify([
            {
              request_id: JSON.parse(String(init?.body))[0].request_id,
              value: { project: "widgets", status: "inactive", jobs },
            },
          ]),
        );
      }
      if (path.endsWith("/env/operation_status")) {
        const params = Object.fromEntries([...address.searchParams].map(([key, value]) => [key, JSON.parse(value)]));
        reads.push(params);
        return new Response(JSON.stringify([{ value: { job: params.job, state: states.get(params.env), log: "" } }]));
      }
      if (path.endsWith("/project/list")) {
        lists++;
        return new Response(JSON.stringify([{ value: { projects: [{ name: "widgets", active }] } }]));
      }
      return new Response(JSON.stringify([{ value: path.endsWith("/env/list") ? { envs: [] } : { members: [] } }]));
    });
    return { jobs, states, writes, reads, lists: () => lists };
  }

  async function confirmDeactivate() {
    fireEvent.click(await screen.findByRole("button", { name: "Deactivate project" }));
    return within(await screen.findByRole("alertdialog"));
  }

  it("explains what stops and stays and sends nothing on cancel", async () => {
    const data = setup();
    const dialog = await confirmDeactivate();
    expect(dialog.getByText(/In every environment/).textContent).toMatch(
      /apps and the change reader .*stop.*hosts lose access to the database.*database, event streams, installed releases and unfinished workflow runs stay.*Activate project/,
    );
    fireEvent.click(dialog.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(data.writes).toEqual([]);
  });

  it("tracks both project Jobs and names the environment of a failed Job", async () => {
    const data = setup();
    const dialog = await confirmDeactivate();
    fireEvent.click(dialog.getByRole("button", { name: "Deactivate project" }));
    await screen.findByRole("button", { name: "Activate project" });
    const status = (env: string) =>
      within(screen.getByRole("region", { name: `Operation status for ${env}` })).getByRole("status").textContent;
    for (const job of data.jobs) {
      await waitFor(() => expect(status(job.env)).toContain("running"));
      expect(data.reads).toContainEqual({ project: "widgets", ...job });
    }
    const reads = data.lists();
    data.states.set("dev", "failed");
    await waitFor(() => expect(status("dev")).toContain("failed"), { timeout: 3000 });
    expect(screen.getByRole("alert").textContent).toContain("dev");
    expect(status("prod")).toContain("running");
    data.states.set("prod", "succeeded");
    await waitFor(() => expect(status("prod")).toContain("succeeded"), { timeout: 3000 });
    await waitFor(() => expect(data.lists()).toBeGreaterThan(reads));
    expect(status("dev")).toContain("failed");
  });

  it("shows the refusal and tracks the Jobs that started", async () => {
    const data = setup(true);
    data.states.set("dev", "succeeded");
    const dialog = await confirmDeactivate();
    fireEvent.click(dialog.getByRole("button", { name: "Deactivate project" }));
    const job = within(await screen.findByRole("region", { name: "Operation status for dev" }));
    await waitFor(() => expect(job.getByRole("status").textContent).toContain("succeeded"));
    expect(screen.getByRole("alert").textContent).toContain("prod");
    expect(screen.queryByRole("region", { name: "Operation status for prod" })).toBeNull();
  });

  it.each(["active", "inactive"] as const)(
    "shows only the action for %s and refreshes after writing",
    async (initial) => {
      let state = initial;
      const writes: string[] = [];
      const fetch: typeof globalThis.fetch = async (url, init) => {
        const path = String(url);
        if (path.endsWith("/project/activate") || path.endsWith("/project/deactivate")) {
          writes.push(path);
          const body = JSON.parse(String(init?.body));
          {
            const observed = body[0].value;
            expect(observed).toHaveProperty(["project"], "widgets");
          }
          state = state === "active" ? "inactive" : "active";
          return new Response(
            JSON.stringify([
              { request_id: body[0].request_id, value: { project: "widgets", status: state, jobs: [] } },
            ]),
          );
        }
        const value = path.includes("/project/list")
          ? { projects: [{ name: "widgets", active: state === "active" }] }
          : path.includes("/env/list")
            ? { envs: [] }
            : { members: [] };
        return new Response(JSON.stringify([{ value }]));
      };
      renderControl("projects/widgets", controlSections, fetch);
      const action = initial === "active" ? "Deactivate project" : "Activate project";
      const next = initial === "active" ? "Activate project" : "Deactivate project";
      await screen.findByRole("button", { name: action });
      expect(screen.queryByRole("button", { name: next })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: action }));
      if (initial === "active") {
        const dialog = within(await screen.findByRole("alertdialog"));
        fireEvent.click(dialog.getByRole("button", { name: action }));
      }
      await screen.findByRole("button", { name: next });
      expect(screen.queryByRole("button", { name: action })).toBeNull();
      {
        const observed = writes;
        expect(observed).toHaveProperty(["length"], 1);
        expect(observed).toHaveProperty(
          ["0"],
          initial === "active" ? "/wamn_control/project/deactivate" : "/wamn_control/project/activate",
        );
      }
    },
  );
});
