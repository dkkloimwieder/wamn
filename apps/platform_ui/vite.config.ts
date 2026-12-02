import { execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import solid from "@solidjs/vite-plugin";
import type { Plugin } from "vite";
import { defineConfig, type ViteUserConfig as UserConfig } from "vitest/config";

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

function parseChunks(): Plugin {
  return {
    name: "parse-chunks",
    writeBundle(_options, bundle) {
      const chunks = Object.values(bundle).filter((item) => item.type === "chunk");
      if (chunks.length === 0) this.error("The build emitted no script");
      for (const chunk of chunks) {
        try {
          execFileSync(process.execPath, ["--input-type=module", "--check"], { input: chunk.code });
        } catch (error) {
          throw new Error(`${chunk.fileName} does not parse`, { cause: error });
        }
      }
    },
  };
}

function solidApplication(): Required<Pick<UserConfig, "plugins" | "resolve" | "test">> {
  return {
    plugins: [solid({ performanceTracks: false }), solidVersion(), parseChunks()],
    resolve: {
      conditions: ["browser", "development|production"],
      dedupe: ["solid-js", "@solidjs/web", "@solidjs/signals"],
    },
    test: { environment: "jsdom", server: { deps: { inline: true } }, testTimeout: 15_000 },
  };
}

export default defineConfig(solidApplication());
