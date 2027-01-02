import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Transport } from "@wamn/web-runtime";
import appOpenApi from "../../../packages/target/wamn/platform_ui/app.openapi.json";
import controlOpenApi from "../../../packages/target/wamn/platform_ui/control.openapi.json";
import { Shell } from "../src/shell";
import type { EnvironmentDocument } from "../src/control-client";
import { JobStatus } from "../src/job-status";
// Load the layout before the first render.
import "../src/layout";
import { controlSections } from "../src/projects";
import { CONTROL, identity, input, renderControl } from "./fixtures";

const releaseDigest = `sha256:${"a".repeat(64)}`;
const projectDocument: EnvironmentDocument = {
  org: "acme",
  env: "dev",
  target: "cloud",
  readiness_budget_seconds: 400,
  revocation_seconds: 30,
  connections: { payments: { version: 2 } },
  projects: [
    {
      name: "billing",
      database: {
        instances: 2,
        storage: "20Gi",
        cpu: "1",
        memory: "2Gi",
        backup: { enabled: true, cadence: "0 0 0 * * *", retention: "1w" },
      },
      schema: { mode: "migrate" },
      apps: {
        orders: { connections: { vendor: "payments" }, client: { package: "orders", web: `sha256:${"b".repeat(64)}` } },
      },
    },
  ],
};

function fixture(initial: "active" | "inactive" = "active", digest: string | null = "sha256:release", refuse = false) {
  let state = initial;
  const job = "toggle-dev";
  const operation = { job, state: "running", log: "" };
  const calls: string[] = [];
  const writes: unknown[] = [];
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const path = String(url);
    calls.push(path);
    if (path.includes("/env/operation_status")) return new Response(JSON.stringify([{ value: operation }]));
    if (path.endsWith("/env/activate") || path.endsWith("/env/deactivate")) {
      const body = JSON.parse(String(init?.body));
      writes.push(body[0].value);
      if (refuse) return new Response("write failed", { status: 503 });
      state = path.endsWith("/env/activate") ? "active" : "inactive";
      return new Response(
        JSON.stringify([
          { request_id: body[0].request_id, value: { project: "widgets", env: "dev", status: state, job } },
        ]),
      );
    }
    if (path.includes("/project/list"))
      return Response.json([{ value: { projects: ["billing", "widgets"].map((name) => ({ name, active: true })) } }]);
    const value = path.includes("/member/list")
      ? { members: [] }
      : path.includes("/env/document")
        ? projectDocument
        : path.includes("/env/list")
          ? { envs: [{ name: "dev", state }] }
          : path.includes("/env/status")
            ? {
                backup: { enabled: true, archiving: null, last_success: null, problem: null },
                users_with_role: 3,
                roles: 4,
                memberships: 5,
                rollout: { replicas: 2, updated_replicas: 1, ready_replicas: 1, available_replicas: 1 },
                workloads: digest
                  ? [
                      {
                        name: "http",
                        app: "orders",
                        package_digest: digest,
                        revision: 2,
                        conditions: [{ type: "Ready", status: "True" }],
                      },
                      {
                        name: "worker",
                        app: "receiving",
                        package_digest: "sha256:other",
                        revision: 1,
                        conditions: [],
                      },
                    ]
                  : [],
              }
            : undefined;
    return new Response(JSON.stringify([{ value }]));
  };
  return { fetch, calls, writes, operation };
}

function mount(data: ReturnType<typeof fixture>, orgAdmin = true) {
  renderControl("projects/widgets/dev", controlSections, data.fetch, {
    org_admin: orgAdmin,
    projects: [{ project: "widgets", admin_envs: ["dev"] }],
  });
}

describe("Environment", () => {
  it.each(["", "/members", "/members/alex", "/members/grant"])(
    "blocks a dev admin from prod%s before loading data",
    async (suffix) => {
      const data = fixture();
      renderControl(`projects/widgets/prod${suffix}`, controlSections, data.fetch, {
        org_admin: false,
        projects: [{ project: "widgets", admin_envs: ["dev"] }],
      });
      await screen.findByRole("link", { name: "Go to audience home" });
      expect(data.calls).toEqual([]);
    },
  );

  it("opens an environment from its project", async () => {
    const data = fixture();
    renderControl("projects/widgets/envs", controlSections, data.fetch, {
      org_admin: false,
      projects: [{ project: "widgets", admin_envs: ["dev"] }],
    });
    const table = await screen.findByRole("table", { name: "Environments" });
    fireEvent.click(await within(table).findByRole("link", { name: "dev" }));
    await screen.findByRole("region", { name: "Environment status" });
    expect(window.location.pathname).toBe(`/${CONTROL}/projects/widgets/dev`);
  });

  it.each(["projects/widgets", "projects/widgets/dev"])("shows a pending first backup on %s", async (path) => {
    const data = fixture();
    renderControl(path, controlSections, data.fetch, {
      org_admin: false,
      projects: [{ project: "widgets", admin_envs: ["dev"] }],
    });
    await waitFor(() => {
      const group = screen.getByRole("group", { name: "Database backup" });
      expect(group.dataset.state).toBe("unknown");
    });
  });

  it("shows environment status", async () => {
    const data = fixture();
    mount(data);
    await waitFor(() =>
      expect(Number(screen.getByRole("group", { name: "Workloads" }).textContent?.match(/\d+/)?.[0])).toBe(1),
    );
    expect(data.calls.filter((path) => path.includes("/env/status"))).toHaveLength(1);
    expect(Number(screen.getByRole("group", { name: "Roles" }).textContent?.match(/\d+/)?.[0])).toBe(4);
  });

  it("expands workload details without changing the address", async () => {
    const data = fixture();
    const base = `/${CONTROL}/projects/widgets/dev`;
    renderControl("projects/widgets/dev", controlSections, data.fetch);
    fireEvent.click(await screen.findByRole("link", { name: "Workloads" }));
    fireEvent.click(await screen.findByRole("button", { name: "Expand details for row http" }));
    const conditions = within(await screen.findByRole("table", { name: "Conditions for http" }));
    {
      const observed = conditions.getAllByRole("cell").map((cell) => cell.textContent);
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0"], "Ready");
      expect(observed).toHaveProperty(["1"], "True");
    }
    expect(window.location.pathname).toBe(`${base}/workloads`);
    expect(screen.getByRole("table", { name: "Conditions for http" }).closest("td")).not.toBeNull();
    expect(screen.getAllByRole("button", { name: "Refresh results" })).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Collapse details for row http" }));
    await waitFor(() => expect(screen.queryByRole("table", { name: "Conditions for http" })).toBeNull());
  });

  it.each(["workloads", "live-releases"])("opens the saved table address %s", async (path) => {
    const data = fixture();
    renderControl(`projects/widgets/dev/${path}`, controlSections, data.fetch);
    await screen.findByRole("table");
    expect(screen.getAllByRole("table")).toHaveLength(1);
    const reads = data.calls.filter((call) => call.includes("/env/status")).length;
    fireEvent.click(screen.getByRole("button", { name: "Refresh results" }));
    await waitFor(() => expect(data.calls.filter((call) => call.includes("/env/status"))).toHaveLength(reads + 1));
  });

  it.each(["workloads/missing", "roles/missing", "operations/missing"])(
    "rejects removed reference routes: %s",
    async (path) => {
      const data = fixture();
      renderControl(`projects/widgets/dev/${path}`, controlSections, data.fetch);
      await screen.findByRole("link", { name: "Go to audience home" });
      expect(screen.getAllByRole("heading")).toHaveLength(1);
      expect(screen.getAllByRole("link")).toHaveLength(1);
      expect(screen.getByRole("link", { name: "Go to audience home" }).getAttribute("href")).toBe(`/${CONTROL}`);
      expect(screen.queryByRole("table")).toBeNull();
      window.history.pushState({}, "", `/${CONTROL}/projects/widgets/dev/workloads`);
      window.dispatchEvent(new PopStateEvent("popstate"));
      await screen.findByRole("table", { name: "Workloads" });
      expect(screen.queryByRole("link", { name: "Go to audience home" })).toBeNull();
    },
  );

  it("uses the standalone page when status confirms that an environment disappeared", async () => {
    const data = fixture();
    renderControl("projects/widgets/dev", controlSections, (url, init) =>
      /\/env\/(status|document)/.test(String(url))
        ? Promise.resolve(
            new Response(JSON.stringify([{ error: { code: "env_not_found", detail: { field: "env" } } }])),
          )
        : data.fetch(url, init),
    );
    await screen.findByRole("heading", { name: "No page here" });
  });

  it.each(["active", "inactive"] as const)(
    "has one action for %s and rereads state after its write",
    async (initial) => {
      const data = fixture(initial);
      mount(data);
      const action = initial === "active" ? "Deactivate environment" : "Activate environment";
      const opposite = initial === "active" ? "Activate environment" : "Deactivate environment";
      const toggle = await screen.findByRole("button", { name: action });
      const reads = data.calls.filter((path) => path.includes("/env/list")).length;
      fireEvent.click(toggle);
      await screen.findByRole("button", { name: opposite });
      expect(screen.queryByRole("button", { name: action })).toBeNull();
      {
        const observed = data.writes;
        expect(observed).toHaveProperty(["length"], 1);
        expect(observed).toHaveProperty(["0", "project"], "widgets");
        expect(observed).toHaveProperty(["0", "env"], "dev");
      }
      expect(data.calls.filter((path) => path.includes("/env/list"))).toHaveLength(reads + 1);
    },
  );

  it.each(["failed", "succeeded"])(
    "keeps the environment toggle disabled until its Job ends as %s",
    async (terminal) => {
      const data = fixture();
      mount(data);
      fireEvent.click(await screen.findByRole("button", { name: "Deactivate environment" }));
      const toggle = await screen.findByRole("button", { name: "Activate environment" });
      const job = within(await screen.findByRole("region", { name: "Operation status for dev" }));
      await waitFor(() => expect(job.getByRole("status").textContent).toContain("running"));
      expect(toggle.hasAttribute("disabled")).toBe(true);
      const reads = () => data.calls.filter((path) => path.includes("/env/list")).length;
      const before = reads();
      data.operation.state = terminal;
      await waitFor(() => expect(job.getByRole("status").textContent).toContain(terminal), { timeout: 3000 });
      await waitFor(() => expect(reads()).toBeGreaterThan(before));
      expect(screen.getByRole("button", { name: "Activate environment" }).hasAttribute("disabled")).toBe(false);
      if (terminal === "failed") expect(screen.getByRole("alert").textContent).toContain("dev");
    },
  );

  it("keeps the current action and reports an unsuccessful write", async () => {
    const data = fixture("active", "sha256:release", true);
    mount(data);
    fireEvent.click(await screen.findByRole("button", { name: "Deactivate environment" }));
    await screen.findByRole("alert");
    expect(screen.queryByRole("button", { name: "Activate environment" })).toBeNull();
    expect(screen.getByLabelText("State").textContent).toBe("active");
  });

  it("shows no workloads when no release is installed", async () => {
    const data = fixture("inactive", null);
    mount(data);
    await screen.findByRole("button", { name: "Activate environment" });
    expect(Number(screen.getByRole("group", { name: "Workloads" }).textContent?.match(/\d+/)?.[0])).toBe(0);
  });

  it("lets a project admin read its environment but offers no status writes", async () => {
    const data = fixture();
    mount(data, false);
    await screen.findByRole("region", { name: "Environment status" });
    expect(screen.queryByRole("button", { name: /environment$/ })).toBeNull();
  });

  it.each(["", "/workloads", "/live-releases"])(
    "refuses an environment address outside the project admin's view: %s",
    async (path) => {
      const session = identity(true, {
        org_admin: false,
        projects: [{ project: "widgets", admin_envs: ["dev"] }],
      });
      window.history.pushState({}, "", `/${CONTROL}/projects/other/dev${path}`);
      vi.stubGlobal("fetch", session.fetch);
      render(() => <Shell title="WAMN" org="acme" controlSections={controlSections} />);
      await screen.findByRole("link", { name: "Go to audience home" });
      {
        const observed = session.state.calls;
        expect(observed).toHaveProperty(["length"], 2);
        expect(observed).toHaveProperty(["0"], "/password/renew");
        expect(observed).toHaveProperty(["1"], "/wamn_control/control/mine");
      }
    },
  );
});

describe("Projects in this environment", () => {
  async function projectAction(scope: ReturnType<typeof within>, name: string) {
    fireEvent.keyDown(await scope.findByRole("button", { name: /^Actions for / }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("menuitem", { name }), { key: "Enter" });
  }
  const panel = async () => within(await screen.findByRole("region", { name: "Projects in this environment" }));

  function setup(initial = projectDocument, path = "projects/widgets/dev", workerError?: string) {
    const base = fixture();
    let document = initial;
    const inactive = new Set(["retired"]);
    let failure: string | undefined;
    let delayList: Promise<void> | undefined;
    let failNextDocument = false;
    const calls: { action: string; request: Record<string, unknown> }[] = [];
    const found = (value: unknown) => new Response(JSON.stringify([{ value }]));
    renderControl(path, controlSections, async (url, init) => {
      const address = new URL(String(url), "http://fixture");
      const action = address.pathname;
      if (action.endsWith("/env/document")) {
        calls.push({ action, request: { env: JSON.parse(address.searchParams.get("env")!) } });
        if (failNextDocument) {
          failNextDocument = false;
          return new Response(null, { status: 503 });
        }
        return found(document);
      }
      if (action.endsWith("/project/list")) {
        const result = found({
          projects: ["billing", "widgets", "retired"].map((name) => ({ name, active: !inactive.has(name) })),
        });
        const delay = delayList;
        delayList = undefined;
        await delay;
        return result;
      }
      if (document.projects.length === 0 && action.endsWith("/env/status")) {
        return new Response(JSON.stringify([{ error: { code: "env_not_found", detail: { field: "env" } } }]));
      }
      if (action.endsWith("/env/operation_status")) {
        calls.push({
          action,
          request: Object.fromEntries([...address.searchParams].map(([key, value]) => [key, JSON.parse(value)])),
        });
        return found({ job: "op-env-project", state: failure ? "failed" : "succeeded", log: failure ?? "" });
      }
      if (action.endsWith("/env/configure") || action.endsWith("/project_env/deactivate")) {
        const [{ request_id, value: request }] = JSON.parse(String(init?.body));
        calls.push({ action, request });
        const submitted: EnvironmentDocument | undefined = request.document;
        const stopped = submitted?.projects.find(({ name }) => inactive.has(name));
        failure = stopped ? `Project ${stopped.name} is inactive. Activate it first.` : workerError;
        if (!failure) {
          document = action.endsWith("/env/configure")
            ? request.document
            : { ...document, projects: document.projects.filter((entry) => entry.name !== request.project) };
        }
        return new Response(JSON.stringify([{ request_id, value: { job: "op-env-project" } }]));
      }
      return base.fetch(url, init);
    });
    return {
      inactive,
      delayNextList: (delay: Promise<void>) => {
        delayList = delay;
      },
      request: (action: string) => calls.find((entry) => entry.action.endsWith(`/${action}`))?.request,
      failDocumentReload: () => {
        failNextDocument = true;
      },
    };
  }

  it("loads the environment document and lists its project settings", async () => {
    const data = setup();
    const scope = await panel();
    const entry = projectDocument.projects[0]!;
    const row = within(await scope.findByRole("row", { name: new RegExp(entry.name) }));
    for (const setting of [
      entry.database.instances,
      entry.database.storage,
      entry.database.cpu,
      entry.database.memory,
      entry.database.backup!.cadence,
      entry.database.backup!.retention,
      ...Object.keys(entry.apps),
    ]) {
      expect(row.getByRole("cell", { name: String(setting) })).toBeTruthy();
    }
    expect(data.request("env/document")).toEqual({ env: projectDocument.env });
  });

  it("opens an empty environment by name and requires a project before Apply", async () => {
    setup({ ...projectDocument, projects: [] }, "projects/widgets/envs");
    input(await screen.findByLabelText("Environment name"), projectDocument.env);
    fireEvent.click(screen.getByRole("button", { name: "Open environment" }));
    const scope = await panel();
    expect(((await scope.findByRole("button", { name: "Apply" })) as HTMLButtonElement).disabled).toBe(true);
    await scope.findByText(/Add a project before applying/);
  });

  it("allows removal but disables Edit and Apply when all projects are inactive", async () => {
    setup({ ...projectDocument, projects: [{ ...projectDocument.projects[0]!, name: "retired" }] });
    const scope = await panel();
    const row = within(await scope.findByRole("row", { name: /retired/ }));
    expect(row.getByRole("cell", { name: "inactive" })).toBeTruthy();
    expect(scope.getByRole<HTMLButtonElement>("button", { name: "Apply" }).disabled).toBe(true);
    expect(scope.getByText(/Apply requires an active project/)).toBeTruthy();
    fireEvent.keyDown(row.getByRole("button", { name: "Actions for retired" }), { key: "Enter" });
    const edit = await screen.findByRole("menuitem", { name: "Edit" });
    expect(edit.getAttribute("aria-disabled")).toBe("true");
    for (const name of ["Remove from environment", "Remove and delete data"]) {
      expect(screen.getByRole("menuitem", { name }).getAttribute("aria-disabled")).not.toBe("true");
    }
  });

  it("applies only active projects and keeps the draft of a stopped project", async () => {
    const entry = projectDocument.projects[0]!;
    const other = { name: "widgets", database: entry.database, apps: {} };
    const data = setup({ ...projectDocument, projects: [entry, other] });
    const scope = await panel();
    await projectAction(within(await scope.findByRole("row", { name: /billing/ })), "Edit");
    const form = within(await scope.findByRole("form", { name: "Edit billing" }));
    input(form.getByLabelText("Storage"), "25Gi");
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    await scope.findByRole("cell", { name: "25Gi" });
    data.inactive.add(entry.name);
    fireEvent.click(scope.getByRole("button", { name: "Refresh results" }));
    await scope.findByRole("cell", { name: "inactive" });
    const apply = scope.getByRole<HTMLButtonElement>("button", { name: "Apply" });
    fireEvent.click(apply);
    const status = within(await scope.findByRole("region", { name: "Operation status" }));
    await status.findByText(/succeeded/);
    await waitFor(() => expect(apply.disabled).toBe(false));
    expect(data.request("env/configure")).toMatchObject({ project: other.name, document: { projects: [other] } });
    expect(within(scope.getByRole("row", { name: /billing/ })).getByRole("cell", { name: "25Gi" })).toBeTruthy();
  });

  it("keeps the active projects from Add project when an older refresh finishes", async () => {
    const data = setup();
    const scope = await panel();
    const refresh = await scope.findByRole<HTMLButtonElement>("button", { name: "Refresh results" });
    let finish!: () => void;
    data.delayNextList(new Promise<void>((resolve) => (finish = resolve)));
    fireEvent.click(refresh);
    await waitFor(() => expect(refresh.disabled).toBe(true));
    data.inactive.add(projectDocument.projects[0]!.name);
    fireEvent.click(scope.getByRole("button", { name: "Add project" }));
    const form = within(await scope.findByRole("form", { name: "Add project" }));
    fireEvent.click(form.getByRole("button", { name: "Cancel" }));
    finish();
    await waitFor(() => expect(refresh.disabled).toBe(false));
    expect(scope.getByRole<HTMLButtonElement>("button", { name: "Apply" }).disabled).toBe(true);
  });

  it("shows the worker refusal when a project stops between the read and Apply", async () => {
    const entry = projectDocument.projects[0]!;
    const refusal = `Project ${entry.name} is inactive. Activate it first.`;
    const data = setup();
    const scope = await panel();
    const apply = await scope.findByRole("button", { name: "Apply" });
    data.inactive.add(entry.name);
    fireEvent.click(apply);
    const status = within(await scope.findByRole("region", { name: "Operation status" }));
    await status.findByText(refusal);
  });

  async function saveAndApply(
    scope: ReturnType<typeof within>,
    form: ReturnType<typeof within>,
    data: ReturnType<typeof setup>,
    name: string,
  ) {
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    const apply = scope.getByRole("button", { name: "Apply" }) as HTMLButtonElement;
    await waitFor(() => expect(apply.disabled).toBe(false));
    fireEvent.click(apply);
    return waitFor(() => {
      const sent = data.request("env/configure")?.document as EnvironmentDocument | undefined;
      const database = sent?.projects.find((entry) => entry.name === name)?.database;
      expect(database).toBeDefined();
      return database!;
    });
  }

  it("removes saved backup settings when editing a project back to Default", async () => {
    const data = setup();
    const scope = await panel();
    await projectAction(scope, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${projectDocument.projects[0]!.name}` }));
    fireEvent.keyDown(form.getByRole("button", { name: /^Backups / }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "Default" }), { key: "Enter" });
    await waitFor(() => {
      expect(form.getByLabelText<HTMLInputElement>("Backup cadence").disabled).toBe(true);
      expect(form.getByLabelText<HTMLInputElement>("Backup retention").disabled).toBe(true);
    });
    const database = await saveAndApply(scope, form, data, projectDocument.projects[0]!.name);
    expect(database).not.toHaveProperty("backup");
  });

  it("keeps database parameters and storage class when editing storage", async () => {
    const entry = projectDocument.projects[0]!;
    const parameters = { work_mem: "8MB" };
    const database = { ...entry.database, parameters, storage_class: "fast" };
    const data = setup({ ...projectDocument, projects: [{ ...entry, database }] });
    const scope = await panel();
    await projectAction(scope, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${entry.name}` }));
    input(form.getByLabelText("Storage"), "25Gi");
    const saved = await saveAndApply(scope, form, data, entry.name);
    expect(saved).toMatchObject({ storage: "25Gi", parameters, storage_class: "fast" });
  });

  it.each(["Default", "On"])("adds a project with backups set to %s and no schedule", async (choice) => {
    const data = setup();
    const scope = await panel();
    fireEvent.click(await scope.findByRole("button", { name: "Add project" }));
    const form = within(await scope.findByRole("form", { name: "Add project" }));
    fireEvent.keyDown(form.getByRole("button", { name: "Project" }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "widgets" }), { key: "Enter" });
    if (choice === "On") {
      fireEvent.keyDown(form.getByRole("button", { name: /^Backups / }), { key: "Enter" });
      fireEvent.keyDown(await screen.findByRole("option", { name: choice }), { key: "Enter" });
    }
    for (const [label, setting] of Object.entries({ Instances: "1", Storage: "20Gi", CPU: "1", Memory: "2Gi" })) {
      input(form.getByLabelText(label), setting);
    }
    const database = await saveAndApply(scope, form, data, "widgets");
    if (choice === "Default") expect(database).not.toHaveProperty("backup");
    else expect(database.backup).toEqual({ enabled: true });
  });

  it("keeps backup omitted when only storage changes", async () => {
    const entry = projectDocument.projects[0]!;
    const data = setup({
      ...projectDocument,
      prod: true,
      projects: [{ ...entry, database: { ...entry.database, backup: undefined } }],
    });
    const scope = await panel();
    await projectAction(scope, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${entry.name}` }));
    input(form.getByLabelText("Storage"), "25Gi");
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    await scope.findByRole("cell", { name: "25Gi" });
    fireEvent.click(scope.getByRole("button", { name: "Apply" }));
    await waitFor(() => {
      const sent = data.request("env/configure")?.document as EnvironmentDocument | undefined;
      expect(sent?.projects[0]?.database.storage).toBe("25Gi");
      expect(sent?.projects[0]?.database.backup).toBeUndefined();
    });
  });

  it("adds an available project with database sizing and empty application selections", async () => {
    const data = setup();
    const scope = await panel();
    fireEvent.click(await scope.findByRole("button", { name: "Add project" }));
    const form = within(await scope.findByRole("form", { name: "Add project" }));
    fireEvent.keyDown(form.getByRole("button", { name: "Project" }), { key: "Enter" });
    const choice = await screen.findByRole("option", { name: "widgets" });
    expect(screen.queryByRole("option", { name: "billing" })).toBeNull();
    fireEvent.keyDown(choice, { key: "Enter" });
    fireEvent.keyDown(form.getByRole("button", { name: /^Backups / }), { key: "Enter" });
    fireEvent.keyDown(await screen.findByRole("option", { name: "On" }), { key: "Enter" });
    for (const [label, setting] of Object.entries({
      Instances: "3",
      Storage: "30Gi",
      CPU: "2",
      Memory: "4Gi",
      "Backup cadence": "0 0 1 * * *",
      "Backup retention": "2w",
    })) {
      input(form.getByLabelText(label), setting);
    }
    fireEvent.click(form.getByRole("button", { name: "Add application" }));
    input(await form.findByLabelText("Application name"), "receiving");
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    await scope.findByRole("row", { name: /widgets/ });
    fireEvent.click(scope.getByRole("button", { name: "Apply" }));
    await waitFor(() =>
      expect(data.request("env/configure")).toMatchObject({
        document: {
          projects: [
            projectDocument.projects[0],
            {
              name: "widgets",
              database: {
                instances: 3,
                storage: "30Gi",
                cpu: "2",
                memory: "4Gi",
                backup: { enabled: true, cadence: "0 0 1 * * *", retention: "2w" },
              },
              apps: { receiving: {} },
            },
          ],
        },
      }),
    );
  });

  it("applies the whole edited document and observes the environment Job", async () => {
    const entry = projectDocument.projects[0]!;
    const initial = { ...projectDocument, projects: [entry, { name: "widgets", database: entry.database, apps: {} }] };
    const data = setup(initial);
    const scope = await panel();
    const row = within(await scope.findByRole("row", { name: new RegExp(entry.name) }));
    await projectAction(row, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${entry.name}` }));
    input(form.getByLabelText("Storage"), "25Gi");
    fireEvent.click(form.getByRole("button", { name: "Add application" }));
    const next = within(await form.findByRole("group", { name: String(Object.keys(entry.apps).length + 1) }));
    input(next.getByLabelText("Application name"), "audit");
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    await scope.findByRole("row", { name: /audit/ });
    fireEvent.click(scope.getByRole("button", { name: "Apply" }));
    const status = within(await scope.findByRole("region", { name: "Operation status" }));
    await status.findByText(/succeeded/);
    expect(data.request("env/configure")).toEqual({
      env: initial.env,
      project: entry.name,
      app: null,
      document: {
        ...initial,
        projects: [
          { ...entry, database: { ...entry.database, storage: "25Gi" }, apps: { ...entry.apps, audit: {} } },
          initial.projects[1],
        ],
      },
    });
    expect(data.request("env/operation_status")).toEqual({
      env: initial.env,
      project: entry.name,
      job: "op-env-project",
    });
  });

  it("saves a trimmed client pin for a new application", async () => {
    const data = setup();
    const scope = await panel();
    const entry = projectDocument.projects[0]!;
    await projectAction(scope, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${entry.name}` }));
    fireEvent.click(form.getByRole("button", { name: "Add application" }));
    const row = within(await form.findByRole("group", { name: String(Object.keys(entry.apps).length + 1) }));
    const client = { package: "reporting", web: releaseDigest };
    input(row.getByLabelText("Application name"), "reports");
    input(await row.findByLabelText("Client package"), ` ${client.package} `);
    input(await row.findByLabelText("Client release digest"), ` ${client.web} `);
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    await scope.findByRole("row", { name: /reports/ });
    fireEvent.click(scope.getByRole("button", { name: "Apply" }));
    await waitFor(() => {
      const sent = data.request("env/configure")?.document as EnvironmentDocument | undefined;
      expect(sent?.projects[0]?.apps.reports?.client).toEqual(client);
    });
  });

  it("shows and removes an existing client pin while preserving settings on rename", async () => {
    const data = setup();
    const scope = await panel();
    const entry = projectDocument.projects[0]!;
    const { client, ...settings } = entry.apps.orders!;
    await projectAction(scope, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${entry.name}` }));
    const packageField = form.getByLabelText<HTMLInputElement>("Client package");
    const digestField = form.getByLabelText<HTMLInputElement>("Client release digest");
    expect(packageField.value).toBe(client!.package);
    expect(digestField.value).toBe(client!.web);
    input(form.getByLabelText("Application name"), "sales");
    input(packageField, " ");
    input(await form.findByLabelText("Client release digest"), " ");
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    const apply = scope.getByRole<HTMLButtonElement>("button", { name: "Apply" });
    await waitFor(() => expect(apply.disabled).toBe(false));
    fireEvent.click(apply);
    await waitFor(() => {
      const sent = data.request("env/configure")?.document as EnvironmentDocument | undefined;
      expect(sent?.projects[0]?.apps).toEqual({ sales: settings });
    });
  });

  it.each([
    { problem: "blank package", clientPackage: " ", web: releaseDigest, field: "Client package" },
    { problem: "blank digest", clientPackage: "orders", web: " ", field: "Client release digest" },
    {
      problem: "uppercase digest",
      clientPackage: "orders",
      web: `sha256:${"A".repeat(64)}`,
      field: "Client release digest",
    },
  ])("refuses a client pin with a $problem", async ({ clientPackage, web, field }) => {
    const data = setup();
    const scope = await panel();
    const entry = projectDocument.projects[0]!;
    await projectAction(scope, "Edit");
    const form = within(await scope.findByRole("form", { name: `Edit ${entry.name}` }));
    input(form.getByLabelText("Client package"), clientPackage);
    input(await form.findByLabelText("Client release digest"), web);
    fireEvent.click(form.getByRole("button", { name: "Save project" }));
    await form.findByRole("textbox", { name: field, description: /./ });
    const apply = scope.getByRole<HTMLButtonElement>("button", { name: "Apply" });
    expect(apply.disabled).toBe(true);
    expect(data.request("env/configure")).toBeUndefined();
  });

  it("shows the worker refusal for an application name shared by two projects", async () => {
    const entry = projectDocument.projects[0]!;
    const initial = { ...projectDocument, projects: [entry, { ...entry, name: "widgets" }] };
    const refusal = `duplicate application ${Object.keys(entry.apps)[0]}`;
    setup(initial, undefined, refusal);
    const scope = await panel();
    fireEvent.click(await scope.findByRole("button", { name: "Apply" }));
    const status = within(await scope.findByRole("region", { name: "Operation status" }));
    await status.findByText(refusal);
  });

  it("removes the project while retaining its data", async () => {
    const data = setup();
    const scope = await panel();
    await projectAction(scope, "Remove from environment");
    const dialog = within(await screen.findByRole("alertdialog"));
    expect(data.request("project_env/deactivate")).toBeUndefined();
    fireEvent.click(dialog.getByRole("button", { name: "Remove from environment" }));
    await waitFor(() =>
      expect(data.request("project_env/deactivate")).toEqual({
        project: projectDocument.projects[0]!.name,
        env: projectDocument.env,
        data: false,
      }),
    );
    await waitFor(() =>
      expect(scope.queryByRole("row", { name: new RegExp(projectDocument.projects[0]!.name) })).toBeNull(),
    );
  });

  it("disables Apply after removal until the environment document reloads", async () => {
    const removed = projectDocument.projects[0]!;
    const retained = { ...removed, name: "widgets" };
    const data = setup({ ...projectDocument, projects: [removed, retained] });
    const scope = await panel();
    const row = within(await scope.findByRole("row", { name: new RegExp(removed.name) }));
    const apply = scope.getByRole<HTMLButtonElement>("button", { name: "Apply" });
    expect(apply.disabled).toBe(false);
    data.failDocumentReload();
    await projectAction(row, "Remove from environment");
    const dialog = within(await screen.findByRole("alertdialog"));
    expect(data.request("project_env/deactivate")).toBeUndefined();
    fireEvent.click(dialog.getByRole("button", { name: "Remove from environment" }));
    await scope.findByRole("alert");
    expect(apply.disabled).toBe(true);

    fireEvent.click(scope.getByRole("button", { name: "Refresh results" }));
    await waitFor(() => expect(apply.disabled).toBe(false));
    fireEvent.click(apply);
    await waitFor(() =>
      expect(data.request("env/configure")).toMatchObject({
        document: { projects: [retained] },
      }),
    );
  });

  it("requires the typed project name to remove the project and delete its data", async () => {
    const data = setup();
    const scope = await panel();
    const name = projectDocument.projects[0]!.name;
    await projectAction(scope, "Remove and delete data");
    const dialog = within(await screen.findByRole("alertdialog"));
    const confirm = dialog.getByRole<HTMLButtonElement>("button", { name: "Delete data" });
    input(dialog.getByLabelText("Project name"), `${name}-other`);
    expect(confirm.disabled).toBe(true);
    expect(data.request("project_env/deactivate")).toBeUndefined();
    input(dialog.getByLabelText("Project name"), name);
    expect(confirm.disabled).toBe(false);
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(data.request("project_env/deactivate")).toEqual({
        project: name,
        env: projectDocument.env,
        data: true,
      }),
    );
  });
});

const paths = { ...appOpenApi.paths, ...controlOpenApi.paths };
const statusParameters = paths["/wamn_control/operation/status"].get.parameters
  .filter((parameter) => parameter.in === "query")
  .map((parameter) => parameter.name)
  .sort();

function operationsFixture(options: { refuse?: boolean; states?: string[] } = {}) {
  const base = fixture();
  const writes: { route: string; body: { request_id: string; value: Record<string, unknown> }[] }[] = [];
  const reads: { params: URLSearchParams; signal: AbortSignal | null | undefined }[] = [];
  const statuses: { job: string; state: string | undefined; log: string }[] = [];
  const states = [...(options.states ?? ["succeeded"])];
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const address = new URL(String(url), "http://localhost");
    if (/\/(app|schema)\//.test(address.pathname)) {
      const body = JSON.parse(String(init?.body));
      writes.push({ route: address.pathname, body });
      return new Response(
        JSON.stringify([
          options.refuse
            ? { request_id: body[0].request_id, error: { code: "permission_denied", detail: { operation: "deploy" } } }
            : { request_id: body[0].request_id, value: { job: "op-job" } },
        ]),
      );
    }
    if (address.pathname.endsWith("/operation/status")) {
      reads.push({ params: address.searchParams, signal: init?.signal });
      const state = states.length > 1 ? states.shift()! : states[0];
      const status = { job: "op-job", state, log: `worker ${state}` };
      statuses.push(status);
      return new Response(JSON.stringify([{ value: status }]));
    }
    return base.fetch(url, init);
  };
  const mounted = renderControl("projects/widgets/dev", controlSections, fetch, {
    org_admin: false,
    projects: [{ project: "widgets", admin_envs: ["dev"] }],
  });
  return { writes, reads, statuses, ...mounted };
}

async function openOperation(action: string, withTarget = true) {
  fireEvent.click(await screen.findByRole("button", { name: new RegExp(`^${action}\\b`, "i") }));
  await screen.findByRole("button", { name: /^Start / });
  const app = screen.queryByRole("textbox", { name: "Application" });
  if (app) input(app, "receiving");
  const release = screen.queryByRole("textbox", { name: /Release digest/ });
  if (release && withTarget) input(release, releaseDigest);
  const revision = screen.queryByRole("textbox", { name: /Revision/ });
  if (revision && withTarget) input(revision, "2");
  fireEvent.click(screen.getByRole("button", { name: /^Start / }));
}

describe("Job status", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    return () => {
      vi.useRealTimers();
    };
  });

  const uncertain = { status: "uncertain", reason: "Disconnected" } as const;
  function watchJob(invoke: Transport["invoke"]) {
    const onDone = vi.fn();
    render(() => (
      <JobStatus transport={{ invoke }} target={{ project: "widgets", env: "dev" }} job="op-job" onDone={onDone} />
    ));
    return onDone;
  }

  it("keeps the last state and log until an uncertain read recovers", async () => {
    const running = { job: "op-job", state: "running", log: "Applying changes" };
    const invoke = vi
      .fn<Transport["invoke"]>()
      .mockResolvedValueOnce({ status: "completed", value: running })
      .mockResolvedValueOnce(uncertain)
      .mockResolvedValueOnce({ status: "completed", value: { ...running, state: "succeeded" } });
    const onDone = watchJob(invoke);
    const region = within(screen.getByRole("region", { name: "Operation status" }));
    const status = region.getByRole("status");
    const message = "Could not read the Job status. Trying again.";
    await vi.advanceTimersByTimeAsync(1000);
    expect(status.textContent).toContain(running.state);
    expect(region.getByLabelText("Log tail").textContent).toBe(running.log);
    expect(status.textContent).toContain(message);
    await vi.advanceTimersByTimeAsync(1999);
    expect(onDone).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(status.textContent).not.toContain(message);
    expect(onDone).toHaveBeenCalledWith(undefined, "succeeded");
  });

  it("ends immediately after one refused status read", async () => {
    const text = "Access denied.";
    const invoke = vi
      .fn<Transport["invoke"]>()
      .mockResolvedValue({ status: "refused", code: null, detail: null, text });
    const onDone = watchJob(invoke);
    await vi.advanceTimersByTimeAsync(0);
    expect(onDone).toHaveBeenCalledWith(text, undefined);
    await vi.advanceTimersByTimeAsync(2000);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("stops after 16 minutes of uncertain status reads", async () => {
    const invoke = vi.fn<Transport["invoke"]>().mockResolvedValue(uncertain);
    const onDone = watchJob(invoke);
    await vi.advanceTimersByTimeAsync(16 * 60_000 - 1);
    expect(invoke.mock.calls.length).toBeGreaterThan(1);
    expect(onDone).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(onDone).toHaveBeenCalledWith(expect.any(String), undefined);
    const reads = invoke.mock.calls.length;
    await vi.advanceTimersByTimeAsync(2000);
    expect(invoke).toHaveBeenCalledTimes(reads);
  });
});

describe("environment operation controls", () => {
  for (const [path, operation] of Object.entries(paths)) {
    const [, family, action] = /^\/wamn_control\/(app|schema)\/([^/]+)$/.exec(path) ?? [];
    if (!family || !action || !("post" in operation)) continue;
    const { properties } = operation.post.requestBody.content["application/json"].schema.items;
    if (!("value" in properties)) throw new Error(`Missing request value schema for ${path}`);
    if (!("properties" in properties.value)) throw new Error(`Missing request fields for ${path}`);
    const valueProperties = properties.value.properties;
    const fields = Object.keys(valueProperties).sort();
    const target = Object.entries(valueProperties).find(([name]) => name === "release" || name === "revision")?.[1];
    const nullableTarget = target && "type" in target && Array.isArray(target.type) && target.type.includes("null");
    for (const withTarget of nullableTarget ? [true, false] : [true]) {
      it(`sends the contract fields for ${family}.${action}, explicit target=${withTarget}`, async () => {
        const data = operationsFixture();
        await openOperation(action, withTarget);
        if (["reset", "apply", "rollback"].includes(action)) {
          const dialog = within(await screen.findByRole("alertdialog"));
          {
            const observed = data.writes;
            expect(observed).toHaveProperty(["length"], 0);
          }
          const scope = dialog.getByText((text) => text.includes("widgets") && text.includes("dev"));
          if (fields.includes("app")) expect(scope.textContent).toContain("receiving");
          fireEvent.click(dialog.getByRole("button", { name: /^Confirm / }));
        }
        const operation = within(await screen.findByRole("region", { name: "Operation status" }));
        await waitFor(() => expect(operation.getByRole("status").textContent).toContain(data.statuses.at(-1)!.state!));
        const write = data.writes[0]!;
        expect(write.route).toBe(path);
        expect(Object.keys(write.body[0]!).sort()).toEqual(Object.keys(properties).sort());
        expect(write.body[0]!.request_id).toBeTruthy();
        const expectedValues: Record<string, unknown> = {
          project: "widgets",
          env: "dev",
          app: "receiving",
          release: withTarget ? releaseDigest : null,
          revision: withTarget ? 2 : null,
        };
        expect(Object.keys(write.body[0]!.value).sort()).toEqual(fields);
        for (const name of fields) expect(write.body[0]!.value[name]).toEqual(expectedValues[name]);
        expect(screen.getByLabelText("Log tail").textContent).toBe(data.statuses.at(-1)!.log);
        expect([...data.reads[0]!.params.keys()].sort()).toEqual(statusParameters);
        {
          const observed = Object.fromEntries(
            [...data.reads[0]!.params].map(([key, value]) => [key, JSON.parse(value)]),
          );
          expect(observed).toHaveProperty(["project"], "widgets");
          expect(observed).toHaveProperty(["env"], "dev");
          expect(observed).toHaveProperty(["job"], "op-job");
        }
      });
    }
  }

  it("requires reset confirmation and cancellation sends nothing", async () => {
    const data = operationsFixture();
    await openOperation("reset");
    const dialog = within(await screen.findByRole("alertdialog"));
    expect(dialog.getByRole("button", { name: "Confirm reset schema" })).toBeTruthy();
    const scope = dialog.getByText((text) => text.includes("widgets") && text.includes("dev"));
    expect(scope).toBeTruthy();
    {
      const observed = data.writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
    fireEvent.click(dialog.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    {
      const observed = data.writes;
      expect(observed).toHaveProperty(["length"], 0);
    }
    {
      const observed = data.reads;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });

  it("shows a refusal code without polling a nonexistent Job", async () => {
    const data = operationsFixture({ refuse: true });
    await openOperation("deploy");
    expect(await screen.findByRole("alert")).toBeTruthy();
    {
      const observed = data.reads;
      expect(observed).toHaveProperty(["length"], 0);
    }
  });

  it.each(["succeeded", "failed"])("polls pending and running to %s, then stops", async (terminal) => {
    const states = ["pending", "running", terminal];
    const data = operationsFixture({ states });
    await openOperation("deploy");
    const operation = within(await screen.findByRole("region", { name: "Operation status" }));
    for (const state of states) {
      await waitFor(
        () => {
          const observed = data.statuses.find((status) => status.state === state);
          expect(observed).toBeDefined();
          expect(screen.getByLabelText("Log tail").textContent).toBe(observed!.log);
          expect(operation.getByRole("status").textContent).toContain(state);
        },
        { timeout: 3000 },
      );
    }
    const reads = data.reads.length;
    await new Promise((resolve) => setTimeout(resolve, 1100));
    expect(data.reads.length).toBe(reads);
  });

  it("aborts status reads and clears polling when leaving the page", async () => {
    const data = operationsFixture({ states: ["running"] });
    await openOperation("deploy");
    await waitFor(() => {
      expect(data.statuses).toHaveLength(1);
      expect(screen.getByLabelText("Log tail").textContent).toBe(data.statuses[0]!.log);
    });
    const signal = data.reads[0]!.signal;
    const reads = data.reads.length;
    data.unmount();
    expect(signal?.aborted).toBe(true);
    await new Promise((resolve) => setTimeout(resolve, 1100));
    expect(data.reads.length).toBe(reads);
  });
});
