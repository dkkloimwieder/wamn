import solid from "@solidjs/vite-plugin";
import type { Plugin } from "vite";
import { configDefaults, defineConfig, type ViteUserConfig as UserConfig } from "vitest/config";

const SOLID_VERSION = "2.0.0-rc.18";

/** The build requires the bundle to use only Solid `SOLID_VERSION`. */
function solidVersion(): Plugin {
  return {
    name: "solid-version",
    generateBundle(_options, bundle) {
      const modules = Object.values(bundle).flatMap((item) => (item.type === "chunk" ? Object.keys(item.modules) : []));
      const solidModules = modules.filter((id) => /\/solid-js\//.test(id));
      if (solidModules.length === 0 || solidModules.some((id) => !id.includes(`solid-js@${SOLID_VERSION}/`))) {
        this.error(`The platform bundle must contain only Solid ${SOLID_VERSION}: ${solidModules.join(", ")}`);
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
