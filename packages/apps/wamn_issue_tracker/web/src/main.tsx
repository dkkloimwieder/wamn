import { render } from "@solidjs/web";
import "@wfe/components/styles.css";
import { Tracker } from "./app";
import "./tracker.css";

const root = document.getElementById("app")!;
const mount = new URL(".", document.baseURI).pathname;

async function start() {
  const response = await fetch(`${mount}config.json`, { cache: "no-cache", signal: AbortSignal.timeout(10_000) });
  if (!response.ok) throw new Error(`The tracker configuration returned HTTP ${response.status}.`);
  const configuration: unknown = await response.json();
  if (
    !configuration ||
    typeof configuration !== "object" ||
    !("org" in configuration) ||
    typeof configuration.org !== "string" ||
    !configuration.org
  ) {
    throw new Error("The tracker configuration is missing the org.");
  }
  const { org } = configuration;
  render(() => <Tracker org={org} mount={mount} />, root);
}

void start().catch((error: unknown) => {
  root.textContent = error instanceof Error ? error.message : String(error);
});
