import { cleanup, render, screen, waitFor, within } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
import type { EnvStatusResult } from "../src/control-client";
import { createTransport } from "@wamn/web-runtime";
import { EnvironmentTiles } from "../src/status-tiles";
import { ControlHome } from "../src/control-home";
import { CONTROL } from "./fixtures";

const status: EnvStatusResult = {
  backup: { enabled: true, archiving: true, last_success: "2026-12-01T02:00:00Z", problem: null },
  rollout: { replicas: 2, updated_replicas: 2, ready_replicas: 2, available_replicas: 2 },
  users_with_role: 3,
  roles: 4,
  memberships: 5,
  workloads: [
    {
      name: "http",
      app: "orders",
      package_digest: "sha256:release",
      revision: 2,
      conditions: [{ type: "Ready", status: "True" }],
    },
  ],
};

function tile(label: string, expected: readonly number[], view: Pick<typeof screen, "getByRole"> = screen) {
  const group = view.getByRole("group", { name: label });
  const measured = Array.from(group.textContent?.matchAll(/\d+/g) ?? [], ([value]) => Number(value));
  expect(measured).toEqual(expected);
  expect(within(group).queryByRole("button")).toBeNull();
  expect(within(group).queryByRole("link")).toBeNull();
}

describe("Environment tiles", () => {
  it("warns about WAL failure and keeps the last successful backup visible", () => {
    const backup = { ...status.backup, archiving: false, problem: "archiving_failed" } as const;
    render(() => <EnvironmentTiles status={{ ...status, backup }} />);
    const group = screen.getByRole("group", { name: "Database backup" });
    expect(group.dataset.state).toBe("warning");
    expect(group.textContent).toContain(backup.last_success);
  });

  it("warns about a missing database even with backups off", () => {
    const backup = { enabled: false, archiving: null, last_success: null, problem: "cluster_missing" } as const;
    render(() => <EnvironmentTiles status={{ ...status, backup }} />);
    const group = screen.getByRole("group", { name: "Database backup" });
    expect(group.dataset.state).toBe("warning");
  });

  it("shows a complete rollout, counts and ready workloads from one snapshot", () => {
    render(() => <EnvironmentTiles status={status} />);
    tile("Host replicas", [2, 2]);
    tile("Users with a role", [3]);
    tile("Roles", [4]);
    tile("Memberships", [5]);
    tile("Workloads", [1, 0]);
  });

  it("keeps missing counters unknown without hiding measured workloads and replicas", () => {
    render(() => <EnvironmentTiles status={{ ...status, users_with_role: null, roles: null, memberships: null }} />);
    for (const label of ["Users with a role", "Roles", "Memberships"]) tile(label, []);
    tile("Workloads", [1, 0]);
    tile("Host replicas", [2, 2]);
    cleanup();
    render(() => <EnvironmentTiles />);
    for (const group of screen.getAllByRole("group")) {
      expect(Array.from(group.textContent?.matchAll(/\d+/g) ?? [])).toHaveLength(0);
    }
  });

  it("preserves measured zeros", () => {
    render(() => (
      <EnvironmentTiles status={{ ...status, users_with_role: 0, roles: 0, memberships: 0, workloads: [] }} />
    ));
    for (const label of ["Users with a role", "Roles", "Memberships"]) tile(label, [0]);
    tile("Workloads", [0, 0]);
  });

  it("warns for false, unknown and absent Ready conditions", () => {
    render(() => (
      <EnvironmentTiles
        status={{
          ...status,
          workloads: [
            ...status.workloads,
            { ...status.workloads[0]!, name: "false", conditions: [{ type: "Ready", status: "False" }] },
            { ...status.workloads[0]!, name: "unknown", conditions: [{ type: "Ready", status: "Unknown" }] },
            { ...status.workloads[0]!, name: "missing", conditions: [{ type: "Scheduled", status: "True" }] },
          ],
        }}
      />
    ));
    tile("Workloads", [1, 3]);
  });
});

describe("Control splash", () => {
  it("skips links and status reads for stopped projects", async () => {
    const reads: string[] = [];
    const transport = createTransport({
      baseUrl: "",
      fetch: async (url) => {
        const address = new URL(String(url), "http://localhost");
        if (address.pathname.endsWith("/project/list"))
          return Response.json([
            {
              value: {
                projects: [
                  { name: "old", active: false },
                  { name: "current", active: true },
                ],
              },
            },
          ]);
        const project = JSON.parse(address.searchParams.get("project")!);
        if (address.pathname.endsWith("/env/list"))
          return Response.json([{ value: { envs: [{ name: project, state: "active" }] } }]);
        reads.push(project);
        return Response.json([{ value: status }]);
      },
    });
    render(() => (
      <ControlHome
        transport={transport}
        holds={() => true}
        controlMine={{ org_admin: true, projects: [] }}
        params={{ aud: CONTROL }}
        search={{}}
        open={() => {}}
      />
    ));
    await screen.findByRole("link", { name: "current" });
    expect(screen.getByRole("heading", { level: 2, name: "old" })).toBeTruthy();
    expect(screen.queryByRole("link", { name: "old" })).toBeNull();
    expect(reads).toEqual(["current"]);
  });

  it.each([true, false])(
    "groups environments by project and isolates failed reads (org admin: %s)",
    async (orgAdmin) => {
      const calls: string[] = [];
      const opened: string[] = [];
      const envs = new Map([
        ["widgets", ["dev", "prod"]],
        ["gadgets", ["dev"]],
      ]);
      const transport = createTransport({
        baseUrl: "",
        fetch: async (url) => {
          const address = new URL(String(url), "http://localhost");
          const path = address.pathname;
          const input = Object.fromEntries([...address.searchParams].map(([name, value]) => [name, JSON.parse(value)]));
          calls.push(`${path}:${input.project ?? ""}/${input.env ?? ""}`);
          if (path.endsWith("/project/list"))
            return new Response(
              JSON.stringify([
                {
                  value: {
                    projects: [...envs.keys()].map((name) => ({ name, active: true })),
                  },
                },
              ]),
            );
          if (path.endsWith("/env/list"))
            return new Response(
              JSON.stringify([
                {
                  value: {
                    envs: (envs.get(input.project) ?? []).map((name) => ({
                      name,
                      state: "active",
                    })),
                  },
                },
              ]),
            );
          if (input.env === "prod") throw new Error("status unavailable");
          return new Response(
            JSON.stringify([
              {
                value: {
                  rollout: { replicas: 2, updated_replicas: 2, ready_replicas: 2, available_replicas: 2 },
                  backup: status.backup,
                  users_with_role: input.project === "widgets" ? 3 : 8,
                  roles: 4,
                  memberships: 5,
                  workloads: status.workloads,
                },
              },
            ]),
          );
        },
      });
      render(() => (
        <ControlHome
          transport={transport}
          holds={() => true}
          controlMine={{
            org_admin: orgAdmin,
            projects: [
              { project: "widgets", admin_envs: ["dev", "prod"] },
              { project: "gadgets", admin_envs: ["dev", "prod"] },
              { project: "unheld", admin_envs: [] },
            ],
          }}
          params={{ aud: CONTROL }}
          search={{}}
          open={(path) => opened.push(path)}
        />
      ));
      const widgets = within(await screen.findByRole("region", { name: "widgets" }));
      const gadgets = within(await screen.findByRole("region", { name: "gadgets" }));
      expect(widgets.getByRole("heading", { level: 2 }).textContent).toBe("widgets");
      expect(gadgets.getByRole("heading", { level: 2 }).textContent).toBe("gadgets");
      await waitFor(() => tile("Users with a role", [8], within(gadgets.getByRole("region", { name: "dev" }))));
      tile("Users with a role", [3], within(widgets.getByRole("region", { name: "dev" })));
      expect(widgets.getByRole("region", { name: "prod" })).toBeTruthy();
      expect(screen.queryByRole("region", { name: "unheld" })).toBeNull();
      expect(widgets.getByRole("link", { name: "dev" }).getAttribute("href")).toBe(`/${CONTROL}/projects/widgets/dev`);
      widgets.getByRole("link", { name: "dev" }).click();
      {
        const observed = opened;
        expect(observed).toHaveProperty(["length"], 1);
        expect(observed).toHaveProperty(["0"], "projects/widgets/dev");
      }
      expect(calls.filter((call) => call.includes("/env/status:")).sort()).toEqual(
        [...envs]
          .flatMap(([project, names]) => names.map((name) => `/wamn_control/env/status:${project}/${name}`))
          .sort(),
      );
      expect(calls.filter((call) => call.includes("/project/list:"))).toHaveLength(orgAdmin ? 1 : 0);
    },
  );
});
