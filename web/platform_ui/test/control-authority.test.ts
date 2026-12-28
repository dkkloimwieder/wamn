import { expect, it } from "vitest";
import document from "../../../packages/target/wamn/platform_ui/control.openapi.json";
import { controlHolds } from "../src/control-client";

it("uses the declared authority of every control operation", () => {
  const projects = [
    { project: "widgets", admin_envs: ["dev"] },
    { project: "gadgets", admin_envs: [] },
  ];
  const orgAdmin = controlHolds({ org_admin: true, projects: [] });
  const projectAdmin = controlHolds({ org_admin: false, projects });
  const member = controlHolds({
    org_admin: false,
    projects: projects.filter((entry) => entry.admin_envs.length === 0),
  });

  for (const methods of Object.values(document.paths)) {
    for (const {
      operationId,
      "x-wamn-contract": { authority },
    } of Object.values(methods)) {
      expect(orgAdmin(operationId, "gadgets"), operationId).toBe(true);
      expect(projectAdmin(operationId), operationId).toBe(authority !== "org-admin");
      expect(projectAdmin(operationId, "widgets"), operationId).toBe(authority !== "org-admin");
      expect(projectAdmin(operationId, "widgets", "dev"), operationId).toBe(authority !== "org-admin");
      expect(projectAdmin(operationId, "widgets", "prod"), operationId).toBe(
        authority === "member" || authority === "org-or-project-admin" || authority === "any-env-admin",
      );
      expect(orgAdmin(operationId, "widgets", "prod"), operationId).toBe(true);
      expect(projectAdmin(operationId, "gadgets"), operationId).toBe(
        authority === "member" || authority === "org-or-project-admin",
      );
      expect(member(operationId), operationId).toBe(authority === "member");
    }
  }
  expect(orgAdmin("unknown")).toBe(false);
});
