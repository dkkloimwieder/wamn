/** Shared Vite configuration for applications backed by an installed platform. */

import solid from "@solidjs/vite-plugin";
import type { Plugin } from "vite";
import type { ViteUserConfig as UserConfig } from "vitest/config";

/** The one Solid release that every application bundles. */
const SOLID_VERSION = "2.0.0-rc.18";

/** The build requires the bundle to use only Solid `SOLID_VERSION`. */
function solidVersion(application: string): Plugin {
  return {
    name: "solid-version",
    generateBundle(_options, bundle) {
      const modules = Object.values(bundle).flatMap((item) => (item.type === "chunk" ? Object.keys(item.modules) : []));
      const solid = modules.filter((id) => /\/solid-js\//.test(id));
      if (solid.length === 0 || solid.some((id) => !id.includes(`solid-js@${SOLID_VERSION}/`))) {
        this.error(`The ${application} bundle must contain only Solid ${SOLID_VERSION}: ${solid.join(", ")}`);
      }
    },
  };
}

/**
 * The policy of every Solid application: the Solid compiler, the browser
 * resolution with one copy of Solid, the Solid version test and the test
 * environment. `dedupe` names further packages that must resolve once.
 */
export function solidApplication(
  application: string,
  dedupe: readonly string[] = [],
): Required<Pick<UserConfig, "plugins" | "resolve" | "test">> {
  return {
    plugins: [solid({ performanceTracks: false }), solidVersion(application)],
    resolve: {
      conditions: ["browser", "development|production"],
      dedupe: ["solid-js", "@solidjs/web", "@solidjs/signals", ...dedupe],
    },
    test: { environment: "jsdom", server: { deps: { inline: true } } },
  };
}
