// @vitest-environment node
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";
import { test } from "vitest";

async function assertChunksParse(configFile: URL): Promise<void> {
  const out = mkdtempSync(join(tmpdir(), "wamn-bundle-"));
  try {
    await build({
      configFile: fileURLToPath(configFile),
      mode: "production",
      logLevel: "silent",
      build: { outDir: out, emptyOutDir: true },
    });
    const chunks = readdirSync(out, { encoding: "utf8", recursive: true }).filter((name) => name.endsWith(".js"));
    if (chunks.length === 0) throw new Error("the build emitted no script");
    for (const chunk of chunks) {
      const module = join(out, `${chunk.replaceAll("/", "_")}.mjs`);
      copyFileSync(join(out, chunk), module);
      try {
        execFileSync(process.execPath, ["--check", module], { stdio: "pipe" });
      } catch (error) {
        throw new Error(`${chunk} does not parse`, { cause: error });
      }
    }
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
}

test("every built chunk of the platform UI parses as a module", async () => {
  await assertChunksParse(new URL("../vite.config.ts", import.meta.url));
}, 180_000);
