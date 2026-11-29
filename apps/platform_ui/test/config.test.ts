/**
 * The shell reads its org from `config.json` when the page loads.
 */

import { afterEach, describe, expect, it, vi } from "vitest";

import { envSegment, matchPath } from "../src/address.js";
import { readAppConfig, readConfig } from "../src/index.js";

function answering(status: number, body: string, path = "/config.json") {
  vi.stubGlobal("fetch", async (input: RequestInfo | URL) => {
    expect(String(input)).toBe(path);
    return new Response(body, { status, headers: { "content-type": "application/json" } });
  });
}

afterEach(() => vi.unstubAllGlobals());

describe("the config of the page", () => {
  it("reads the org without a project", async () => {
    answering(200, '{"org":"acme"}');
    const config = await readConfig();
    expect(config.org).toBe("acme");
    expect(config).not.toHaveProperty("project");
  });

  it("reads the same app configuration from its entry and a deep link", async () => {
    const mount = "/warehouse/receiving/";
    answering(200, '{"org":"acme","project":"warehouse"}', `${mount}config.json`);
    for (const pathname of [mount, `${mount}orders/123/edit`]) {
      await expect(readAppConfig(pathname)).resolves.toEqual({ org: "acme", mount });
    }
  });

  it("refuse a missing file", async () => {
    answering(404, "{}");
    await expect(readConfig()).rejects.toThrow();
  });

  it("refuse an empty or missing member", async () => {
    answering(200, '{"org":""}');
    await expect(readConfig()).rejects.toThrow();
    answering(200, '{"project":"receiving"}');
    await expect(readConfig()).rejects.toThrow();
  });
});

it("keeps an environment named envs distinct from the project's list", () => {
  const list = "projects/:project/envs";
  const env = "projects/:project/:env";
  const url = new URL(`https://example.test/projects/shop/${envSegment("envs")}`);
  const path = url.pathname.slice(1);
  expect(matchPath(list, "projects/shop/envs")).toEqual({ project: "shop" });
  expect(matchPath(list, path)).toBeUndefined();
  expect(matchPath(env, path)).toEqual({ project: "shop", env: "envs" });
});
