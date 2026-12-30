import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { createTransport } from "@wamn/web-runtime";
import { createAddress, matchPath } from "../src/address";
import { user } from "../src/control-client";
import { ControlNavigation } from "../src/control-navigation";
import { Shell } from "../src/shell";
// The shell loads its layout lazily. Loading it here keeps module transform
// time out of the first render that the tests wait for.
import Layout from "../src/layout";
import { Appearance } from "../src/appearance";
import { controlSections } from "../src/projects";
import { userSections } from "../src/users";
import { CONTROL, identity, input, renderControl } from "./fixtures";

const environmentStatus = {
  backup: { enabled: false, archiving: null, last_success: null, problem: null },
  workloads: [],
  rollout: { replicas: 0, updated_replicas: 0, ready_replicas: 0, available_replicas: 0 },
  users_with_role: null,
  roles: null,
  memberships: null,
};

function mount(path: string, orgAdmin = true, projects = ["widgets", "gadgets"]) {
  const session = identity(true, {
    org_admin: orgAdmin,
    projects: projects.map((project) => ({ project, admin_envs: ["dev", "prod"] })),
  });
  const calls: string[] = [];
  const writes: unknown[] = [];
  let members = [
    {
      principal_id: "alex",
      display_name: "Alex",
      email: "alex@example.invalid",
      org_admin: false,
      admin_envs: [],
      envs: ["dev", "prod"],
    },
    {
      principal_id: "sam",
      display_name: "Sam",
      email: "sam@example.invalid",
      org_admin: false,
      admin_envs: ["prod"],
      envs: ["prod"],
    },
  ];
  // As the server does, an environment keeps its members and only its name.
  const environmentMembers = (encoded: string | null) => {
    if (encoded === null) return members;
    const env: string = JSON.parse(encoded);
    return members.filter((entry) => entry.envs.includes(env)).map((entry) => ({ ...entry, envs: [env] }));
  };
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const { pathname: route, searchParams } = new URL(String(url), "http://localhost");
    calls.push(route);
    if (/\/(grant|revoke)$/.test(route)) {
      const body = JSON.parse(String(init?.body))[0];
      writes.push(body.value);
      if (route.endsWith("/member/revoke"))
        members = members.map((entry) =>
          entry.principal_id === body.value.principal_id
            ? { ...entry, envs: entry.envs.filter((env) => env !== body.value.env) }
            : entry,
        );
      return new Response(JSON.stringify([{ request_id: body.request_id, value: {} }]));
    }
    if (route.endsWith(user.access.route.template)) {
      const selected = members.find((entry) => JSON.stringify(entry.principal_id) === searchParams.get("principal_id"));
      const value = {
        user: selected ? { ...selected, status: "active", principal_status: "active" } : null,
        projects: selected
          ? projects.map((project) => ({
              project,
              state: "active",
              envs: selected.envs.map((name) => ({
                name,
                state: "active",
                admin: selected.admin_envs.includes(name),
                member: true,
              })),
            }))
          : [],
        next_cursor: null,
        total: null,
        restarted: false,
      };
      return new Response(JSON.stringify([{ value }]));
    }
    const value = route.endsWith("/project/list")
      ? { projects: projects.map((name) => ({ name, active: true })) }
      : route.endsWith("/env/list")
        ? {
            envs: [
              { name: "dev", state: "active" },
              { name: "prod", state: "active" },
            ],
          }
        : route.endsWith("/member/list")
          ? { members: environmentMembers(new URL(String(url), "http://localhost").searchParams.get("env")) }
          : route.endsWith("/user/list")
            ? { users: members.map((entry) => ({ ...entry, status: "active" })) }
            : route.endsWith("/env/status")
              ? environmentStatus
              : undefined;
    return value ? new Response(JSON.stringify([{ value }])) : session.fetch(url, init);
  };
  window.history.pushState({}, "", `/${CONTROL}${path ? `/${path}` : ""}`);
  vi.stubGlobal("fetch", fetch);
  render(() => <Shell title="WAMN" org="acme" controlSections={[...controlSections, ...userSections]} />);
  return { calls, writes };
}

async function switcher(name: string) {
  return screen.findByRole("button", { name: `Change context: ${name}` });
}
function mountNavigation(path: string) {
  window.history.pushState({}, "", `/${CONTROL}/${path}`);
  const params = [...controlSections, ...userSections]
    .flatMap((section) => [...section.screens, ...(section.routes ?? [])])
    .map((route) => matchPath(route.path, path))
    .find((params) => params !== undefined)!;
  const transport = createTransport({
    baseUrl: "http://localhost",
    fetch: async () => new Response(JSON.stringify([{ value: { envs: [{ name: "dev", state: "active" }] } }])),
  });
  const [compact, setCompact] = createSignal(false);
  render(() => (
    <nav aria-label="Primary navigation">
      <ControlNavigation
        org="acme"
        aud={CONTROL}
        mine={{
          org_admin: true,
          projects: ["widgets", "gadgets"].map((project) => ({ project, admin_envs: ["dev", "prod"] })),
        }}
        projectActive
        holds={() => true}
        params={params}
        address={createAddress()}
        transport={transport}
        navigation={{ compact, close: () => {}, mobile: () => false }}
      />
    </nav>
  ));
  return { setCompact };
}

async function selectedTarget(name: string) {
  await waitFor(() => {
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    const selected = [
      ...pane.queryAllByRole("link", { current: "page" }),
      ...pane.queryAllByRole("button", { pressed: true }),
    ];
    expect(selected).toHaveLength(1);
    const target =
      pane.queryByRole("link", { name, current: "page" }) ?? pane.getByRole("button", { name, pressed: true });
    expect(selected[0]).toBe(target);
  });
}

function disclose(label: string) {
  fireEvent.click(within(screen.getByRole("navigation", { name: "Primary navigation" })).getByText(label));
  flush();
}

describe("control hierarchy navigation", () => {
  it.each([
    ["projects", "Organization acme", "Projects"],
    ["create-project", "Organization acme", "Projects"],
    ["users", "Organization acme", "Users"],
    ["invite-user", "Organization acme", "Users"],
    ["users/alex", "Organization acme", "Users"],
    ["users/alex/projects", "Organization acme", "Project access"],
    ["users/alex/projects/widgets", "Organization acme", "Project access"],
    ["users/alex/projects/widgets/grant", "Organization acme", "Project access"],
    ["users/alex/memberships", "Organization acme", "Memberships"],
    ["users/alex/memberships/grant", "Organization acme", "Memberships"],
    ["projects/widgets", "Project widgets", "widgets"],
    ["projects/widgets/envs", "Project widgets", "Environments"],
    ["projects/widgets/members", "Project widgets", "Members"],
    ["projects/widgets/members/grant", "Project widgets", "Members"],
    ["projects/widgets/members/alex", "Project widgets", "Members"],
    ["projects/widgets/members/alex/grant", "Project widgets", "Members"],
    ["projects/widgets/dev", "Environment widgets/dev", "dev"],
    ["projects/widgets/dev/workloads", "Environment widgets/dev", "Workloads"],
    ["projects/widgets/dev/live-releases", "Environment widgets/dev", "Live releases"],
    ["projects/widgets/dev/members", "Environment widgets/dev", "Members"],
    ["projects/widgets/dev/members/grant", "Environment widgets/dev", "Members"],
    ["projects/widgets/dev/members/alex", "Environment widgets/dev", "Members"],
    ["projects/widgets/dev/members/alex/grant", "Environment widgets/dev", "Members"],
  ])("opens the route context and its navigation controls at %s", async (path, context, selected) => {
    const { setCompact } = mountNavigation(path);
    await switcher(context);
    if (selected === "Projects" || selected === "Environments" || (selected === "Users" && path.startsWith("users/"))) {
      setCompact(true);
      flush();
      await selectedTarget(selected);
      setCompact(false);
      flush();
    } else {
      await selectedTarget(selected);
    }
    if (context === "Organization acme") {
      const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
      expect(pane.getByRole("link", { name: "widgets" }).closest("details")?.open).toBe(true);
      expect(pane.getByRole("link", { name: "gadgets" })).toBeTruthy();
    }
  });

  it.each([
    ["projects/widgets", "Project widgets", "Projects", "widgets"],
    ["projects/widgets/dev", "Environment widgets/dev", "Environments", "dev"],
    ["users/alex/projects/widgets", "Organization acme", "Users", "Project access"],
  ])("collapses and reopens the current group at %s", async (path, context, group, selected) => {
    const { setCompact } = mountNavigation(path);
    await switcher(context);
    await selectedTarget(selected);
    disclose(group);
    expect(
      within(screen.getByRole("navigation", { name: "Primary navigation" }))
        .getByText(group)
        .closest("details")?.open,
    ).toBe(false);
    setCompact(true);
    flush();
    await selectedTarget(group);
    setCompact(false);
    flush();
    expect(
      within(screen.getByRole("navigation", { name: "Primary navigation" }))
        .getByText(group)
        .closest("details")?.open,
    ).toBe(false);
    disclose(group);
    await selectedTarget(selected);
    setCompact(true);
    flush();
    await selectedTarget(group);
    setCompact(false);
    flush();
    await selectedTarget(selected);
  });

  it.each([
    ["projects/new-project", "Project new-project", "new-project"],
    ["projects/widgets/new-env", "Environment widgets/new-env", "new-env"],
  ])("opens the current context before its list includes it at %s", async (path, context, selected) => {
    mount(path);
    await switcher(context);
    await selectedTarget(selected);
  });

  it("expands held projects and switches project and environment contexts with searchable siblings and parents", async () => {
    mount("projects");
    await switcher("Organization acme");
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    expect(pane.getByRole("link", { name: "Users" })).toBeTruthy();
    fireEvent.click(pane.getByRole("link", { name: "widgets" }));
    await switcher("Project widgets");
    await selectedTarget("widgets");
    expect(pane.queryByRole("link", { name: "Users" })).toBeNull();
    expect(pane.getByRole("link", { name: "Members" }).getAttribute("href")).toBe(
      `/${CONTROL}/projects/widgets/members`,
    );
    fireEvent.click(await switcher("Project widgets"));
    input(await screen.findByRole("textbox", { name: "Search contexts" }), "gad");
    fireEvent.click(screen.getByRole("button", { name: "Project gadgets" }));
    await switcher("Project gadgets");
    expect(window.location.pathname).toBe(`/${CONTROL}/projects/gadgets`);
    fireEvent.click(await pane.findByRole("link", { name: "dev" }));
    await switcher("Environment gadgets/dev");
    await pane.findByRole("link", { name: "prod" });

    fireEvent.click(await switcher("Environment gadgets/dev"));
    input(await screen.findByRole("textbox", { name: "Search contexts" }), "prod");
    fireEvent.click(screen.getByRole("button", { name: "Environment gadgets/prod" }));
    await switcher("Environment gadgets/prod");
    fireEvent.click(await switcher("Environment gadgets/prod"));
    fireEvent.click(await screen.findByRole("button", { name: "Up one level: Project gadgets" }));
    await switcher("Project gadgets");
    fireEvent.click(await switcher("Project gadgets"));
    fireEvent.click(await screen.findByRole("button", { name: "Up one level: Organization acme" }));
    await screen.findByRole("heading", { name: "Control" });
    expect(window.location.pathname).toBe(`/${CONTROL}`);
  });

  it.each([
    ["projects/widgets/envs", "Project widgets"],
    ["projects/widgets/members/grant", "Project widgets"],
    ["projects/widgets/dev/members/alex", "Environment widgets/dev"],
    ["users/alex/projects/widgets", "Organization acme"],
  ])("derives the initial pane from %s and follows browser history", async (path, context) => {
    mount(path);
    await switcher(context);
    window.history.pushState({}, "", `/${CONTROL}/projects/gadgets/prod/workloads`);
    window.dispatchEvent(new PopStateEvent("popstate"));
    await switcher("Environment gadgets/prod");
    await selectedTarget("Workloads");
  });

  it("omits the environment link from breadcrumbs for a stopped project", async () => {
    renderControl(
      "projects/widgets/dev/members",
      controlSections,
      async () => Response.json([{ value: { projects: [{ name: "widgets", active: false }] } }]),
      { org_admin: true, projects: [] },
    );
    const trail = within(await screen.findByRole("navigation", { name: "Platform location" }));
    await trail.findByRole("heading", { name: "Members" });
    expect(trail.queryByRole("link", { name: "dev" })).toBeNull();
  });

  it("keeps the activation result when the project list fails to refresh", async () => {
    let activated = false;
    renderControl(
      "projects/widgets",
      controlSections,
      async (url, init) => {
        const path = new URL(String(url), "http://localhost").pathname;
        if (path.endsWith("/project/list"))
          return activated
            ? new Response(null, { status: 503 })
            : Response.json([{ value: { projects: [{ name: "widgets", active: false }] } }]);
        if (path.endsWith("/env/list")) return Response.json([{ value: { envs: [{ name: "dev", state: "active" }] } }]);
        const [{ request_id }] = JSON.parse(String(init?.body));
        activated = true;
        return Response.json([{ request_id, value: { project: "widgets", status: "active", jobs: [] } }]);
      },
      { org_admin: true, projects: [] },
    );
    fireEvent.click(await screen.findByRole("button", { name: "Activate project" }));
    await screen.findByRole("alert");
    expect(screen.getByText("active")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Deactivate project" })).toBeTruthy();
    await screen.findByRole("link", { name: "dev" });
  });

  it("updates environment links after project activation and deactivation", async () => {
    let active = false;
    renderControl(
      "projects/widgets",
      controlSections,
      async (url, init) => {
        const path = new URL(String(url), "http://localhost").pathname;
        if (path.endsWith("/project/list"))
          return Response.json([{ value: { projects: [{ name: "widgets", active }] } }]);
        if (path.endsWith("/env/list")) return Response.json([{ value: { envs: [{ name: "dev", state: "active" }] } }]);
        if (path.endsWith("/member/list")) return Response.json([{ value: { members: [] } }]);
        if (path.endsWith("/env/status")) return Response.json([{ value: environmentStatus }]);
        active = path.endsWith("/project/activate");
        const [{ request_id }] = JSON.parse(String(init?.body));
        return Response.json([
          { request_id, value: { project: "widgets", status: active ? "active" : "inactive", jobs: [] } },
        ]);
      },
      { org_admin: true, projects: [] },
    );
    const activate = await screen.findByRole("button", { name: "Activate project" });
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    expect(pane.queryByRole("link", { name: "dev" })).toBeNull();
    fireEvent.click(activate);
    await pane.findByRole("link", { name: "dev" });
    const deactivate = await screen.findByRole<HTMLButtonElement>("button", { name: "Deactivate project" });
    await waitFor(() => expect(deactivate.disabled).toBe(false));
    fireEvent.click(deactivate);
    const dialog = within(await screen.findByRole("alertdialog"));
    fireEvent.click(dialog.getByRole("button", { name: "Deactivate project" }));
    await screen.findByRole("button", { name: "Activate project" });
    await waitFor(() => expect(pane.queryByRole("link", { name: "dev" })).toBeNull());
  });

  it("opens the Control splash for multiple held projects", async () => {
    mount("");
    await screen.findByRole("heading", { name: "Control" });
    expect(window.location.pathname).toBe(`/${CONTROL}`);
    await screen.findByRole("region", { name: "widgets" });
    await screen.findByRole("region", { name: "gadgets" });
    await selectedTarget("Control home");
  });

  it.each([true, false])("opens one held project directly (org admin: %s), and allows return to org", async (admin) => {
    const { calls } = mount("", admin, ["widgets"]);
    await screen.findByRole("heading", { name: "widgets" });
    expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets`);
    await selectedTarget("widgets");
    fireEvent.click(await switcher("Project widgets"));
    fireEvent.click(await screen.findByRole("button", { name: "Up one level: Organization acme" }));
    await screen.findByRole("heading", { name: "Control" });
    expect(window.location.pathname).toBe(`/${CONTROL}`);
    await selectedTarget("Control home");
    if (!admin) expect(calls.some((path) => path.endsWith("/project/list"))).toBe(false);
  });

  it("keeps user access links in the org pane and removes the old link row", async () => {
    mount("users/alex");
    await screen.findByRole("heading", { name: "Alex" });
    const pane = within(screen.getByRole("navigation", { name: "Primary navigation" }));
    fireEvent.click(pane.getByRole("link", { name: "Project access" }));
    await screen.findByRole("table", { name: "Project access" });
    await switcher("Organization acme");
    fireEvent.click(pane.getByRole("link", { name: "Memberships" }));
    await screen.findByRole("table", { name: "Memberships" });
  });

  it("views Members, membership actions and grants to the current environment", async () => {
    const { writes } = mount("projects/widgets/dev/members");
    const table = within(await screen.findByRole("table", { name: "Members" }));
    fireEvent.click(await table.findByRole("link", { name: "Alex" }));
    expect(table.queryByRole("link", { name: "Sam" })).toBeNull();
    const memberships = within(await screen.findByRole("table", { name: "Memberships for alex@example.invalid" }));
    expect(memberships.queryByRole("link", { name: "prod" })).toBeNull();
    fireEvent.click(memberships.getByRole("button", { name: "Revoke membership" }));
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/dev/members`));
    await screen.findByRole("table", { name: "Members" });
    fireEvent.click(await screen.findByRole("button", { name: "Grant membership" }));
    await screen.findByRole("textbox", { name: "User ID" });
    flush();
    input(screen.getByRole("textbox", { name: "User ID" }), "alex");
    expect(screen.getByRole("textbox", { name: "User ID" })).toHaveProperty("value", "alex");
    expect(screen.queryByRole("button", { name: "Environment" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Grant membership" }));
    await waitFor(() => {
      expect(writes).toHaveLength(2);
      for (const write of writes) {
        expect(write).toHaveProperty("project", "widgets");
        expect(write).toHaveProperty("env", "dev");
        expect(write).toHaveProperty("principal_id", "alex");
      }
    });
    await waitFor(() => expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/dev/members`));
    await switcher("Environment widgets/dev");
  });
});

it("keeps field focus when navigation labels change and focuses the heading on a new path", async () => {
  const [label, setLabel] = createSignal("Edit");
  const edit = { path: "edit", label: "Edit", operation: "edit", component: () => <input aria-label="Name" /> };
  const next = { ...edit, path: "other", label: "Other" };
  const routes = [{ label: "Edit", screens: [edit], routes: [next] }];
  window.history.replaceState({}, "", `/${CONTROL}/edit`);
  render(() => {
    const address = createAddress();
    return (
      <Appearance>
        <Layout
          title="acme"
          user="alex"
          aud={CONTROL}
          sections={[{ ...routes[0]!, label: label() }]}
          routes={routes}
          holds={() => true}
          controlMine={{ org_admin: true, projects: [] }}
          address={address}
          transport={createTransport({ baseUrl: "" })}
          signOut={async () => {}}
        />
      </Appearance>
    );
  });
  const field = await screen.findByRole("textbox", { name: "Name" });
  field.focus();
  setLabel("Editor");
  flush();
  expect(document.title).toContain("Editor");
  expect(document.activeElement).toBe(field);
  window.history.pushState({}, "", `/${CONTROL}/other`);
  window.dispatchEvent(new PopStateEvent("popstate"));
  const heading = await screen.findByRole("heading", { level: 1, name: "Other" });
  expect(document.activeElement).toBe(heading);
});
