import solid from "@solidjs/vite-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig({
  base: "./",
  plugins: [solid({ performanceTracks: false })],
  resolve: {
    conditions: ["browser", "development|production"],
    dedupe: ["solid-js", "@solidjs/web", "@solidjs/signals"],
  },
  test: { environment: "jsdom", server: { deps: { inline: true } }, testTimeout: 15_000 },
});
