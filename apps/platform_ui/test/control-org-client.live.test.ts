// @vitest-environment node
/**
 * The control UI calls the org and project routes with OpenAPI types.
 *
 * `generated_org_client_live` in `services/control/src/host_route/tests.rs`
 * serves the native control routes and supplies the endpoint, session tokens
 * and user IDs. This suite skips during regular UI test runs.
 */
import { createTransport } from "@wamn/web-runtime";
import { describe, expect, test } from "vitest";

import { control, member, orgAdmin, project, projectAdmin, user } from "../src/control-client";

// The package has no Node types, and the test reads only its environment.
declare const process: { readonly env: { readonly [name: string]: string | undefined } };

const env = (name: string) => process.env[`WAMN_CONTROL_ORG_CLIENT_${name}`];
const baseUrl = env("BASE_URL");
const boss = env("BOSS_TOKEN");
const cat = env("CAT_TOKEN");
const bossId = env("BOSS_ID") ?? "";
const annId = env("ANN_ID") ?? "";
const danId = env("DAN_ID") ?? "";

function controlTransport(credential: string | undefined) {
  return createTransport({
    baseUrl: baseUrl ?? "",
    fetch: (input, init) => {
      if (credential === undefined) return fetch(input, init);
      const request = new Request(input, init);
      request.headers.set("authorization", `Bearer ${credential}`);
      return fetch(request);
    },
  });
}

describe.skipIf(baseUrl === undefined)("control requests for org and project routes", () => {
  test("admits a project admin to its project only", async () => {
    const transport = controlTransport(cat);
    {
      const observed = await control.mine(transport, [{}]);
      expect(observed).toHaveProperty(["status"], "completed");
    }
    {
      const observed = await user.list(transport, [{}]);
      expect(observed).toHaveProperty(["status"], "completed");
    }
    {
      const observed = await project.list(transport, [{}]);
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "permission-denied");
    }
    {
      const observed = await member.list(transport, [{ project: "billing" }]);
      expect(observed).toHaveProperty(["status"], "completed");
    }
  });

  test("answers and refuses as the contracts declare", async () => {
    const transport = controlTransport(boss);
    {
      const observed = await user.list(transport, [{}]);
      expect(observed).toHaveProperty(["status"], "completed");
    }
    {
      const observed = await project.list(transport, [{}]);
      expect(observed).toHaveProperty(["status"], "completed");
    }
    {
      const observed = await user.activate(transport, [{ principal_id: annId }]);
      expect(observed).toHaveProperty(["status"], "completed");
      expect(observed).toHaveProperty(["value", "principal_id"], annId);
      expect(observed).toHaveProperty(["value", "status"], "active");
    }
    {
      const observed = await user.activate(transport, [{ principal_id: danId }]);
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "user_not_found");
      expect(observed).toHaveProperty(["detail", "detail", "field"], "principal_id");
    }
    {
      const observed = await orgAdmin.grant(transport, [{ principal_id: danId }]);
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "user_not_active");
      expect(observed).toHaveProperty(["detail", "detail", "field"], "principal_id");
    }
    {
      const observed = await member.grant(transport, [{ project: "billing", env: "prod", principal_id: annId }]);
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "env_not_found");
      expect(observed).toHaveProperty(["detail", "detail", "field"], "env");
    }
    {
      const observed = await projectAdmin.grant(transport, [{ project: "nowhere", principal_id: annId }]);
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "project_not_found");
      expect(observed).toHaveProperty(["detail", "detail", "field"], "project");
    }
    {
      const observed = await projectAdmin.revoke(transport, [{ project: "billing", principal_id: bossId }]);
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "admin_covered");
      expect(observed).toHaveProperty(["detail", "detail", "field"], "principal_id");
    }
  });
});
