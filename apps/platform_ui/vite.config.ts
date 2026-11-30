import { createRequire } from "node:module";
import solid from "@solidjs/vite-plugin";
import type { Plugin } from "vite";
import { configDefaults, defineConfig, type ViteUserConfig as UserConfig } from "vitest/config";

/** Require the bundle to use the resolved Solid version. */
function solidVersion(): Plugin {
  const require = createRequire(import.meta.url);
  const { version } = require("solid-js/package.json") as { version: string };
  return {
    name: "solid-version",
    generateBundle(_options, bundle) {
      const modules = Object.values(bundle).flatMap((item) => (item.type === "chunk" ? Object.keys(item.modules) : []));
      const solidModules = modules.filter((id) => /\/solid-js\//.test(id));
      if (solidModules.length === 0 || solidModules.some((id) => !id.includes(`solid-js@${version}/`))) {
        this.error(`The platform bundle must contain only Solid ${version}: ${solidModules.join(", ")}`);
      }
    },
  };
}

function solidApplication(): Required<Pick<UserConfig, "plugins" | "resolve" | "test">> {
  return {
    plugins: [solid({ performanceTracks: false }), solidVersion()],
    resolve: {
      conditions: ["browser", "development|production"],
      dedupe: ["solid-js", "@solidjs/web", "@solidjs/signals"],
    },
    test: { environment: "jsdom", server: { deps: { inline: true } } },
  };
}

const application = solidApplication();
const bundle = "test/bundle.test.ts";

// The bundle test runs a Vite build in its worker. It runs after the UI tests,
// so the build never takes the CPU that their findBy waits need.
export default defineConfig({
  ...application,
  test: {
    ...application.test,
    testTimeout: 15_000,
    projects: [
      {
        extends: true,
        test: { name: "ui", exclude: [...configDefaults.exclude, bundle], sequence: { groupOrder: 0 } },
      },
      { extends: true, test: { name: "bundle", include: [bundle], sequence: { groupOrder: 1 } } },
    ],
  },
});
