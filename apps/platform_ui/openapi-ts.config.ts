import { readFileSync } from "node:fs";
import { defineConfig } from "@hey-api/openapi-ts";

export default defineConfig({
  input: JSON.parse(readFileSync(new URL("../target/wamn/platform_ui/control.openapi.json", import.meta.url), "utf8")),
  output: "src/generated/wamn_control_org",
  plugins: ["@hey-api/typescript"],
});
