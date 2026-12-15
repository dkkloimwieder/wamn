import { readFileSync } from "node:fs";
import { defineConfig } from "@hey-api/openapi-ts";

export default defineConfig({
  input: JSON.parse(
    readFileSync(new URL("../../packages/target/wamn/platform_ui/control.openapi.json", import.meta.url), "utf8"),
  ),
  output: "src/generated/control",
  plugins: ["@hey-api/typescript"],
});
