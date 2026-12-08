import { render } from "@solidjs/web";
import "@wfe/components/styles.css";
import { Inventory } from "./app";
import "./inventory.css";

const root = document.getElementById("app")!;
const mount = new URL(".", document.baseURI).pathname;

async function start() {
  const response = await fetch(`${mount}config.json`, { cache: "no-cache", signal: AbortSignal.timeout(10_000) });
  if (!response.ok) throw new Error(`The inventory configuration returned HTTP ${response.status}.`);
  const configuration: unknown = await response.json();
  const values = configuration as { org?: unknown; org_host?: unknown; project?: unknown } | null;
  if (typeof values?.org !== "string" || !values.org)
    throw new Error("The inventory configuration is missing the org.");
  if (typeof values.project !== "string" || !values.project)
    throw new Error("The inventory configuration is missing the project.");
  if (typeof values.org_host !== "string" || !values.org_host)
    throw new Error("The inventory configuration is missing the org hostname.");
  const { org, org_host: orgHost, project } = values;
  render(() => <Inventory org={org} orgHost={orgHost} project={project} mount={mount} />, root);
}

void start().catch((error: unknown) => {
  root.textContent = error instanceof Error ? error.message : String(error);
});
