/** The path of the org configuration at the host root. */
const CONFIG_PATH = "/config.json";
const CONFIG_REQUEST_TIMEOUT_MS = 10_000;

/** The org of one deployment. */
export interface Config {
  readonly org: string;
}

export function orgAudience(org: string): string {
  return `urn:wamn:org:${org}`;
}

/** Read the org configuration at the host root. */
export async function readConfig(): Promise<Config> {
  const response = await fetch(CONFIG_PATH, {
    cache: "no-cache",
    signal: AbortSignal.timeout(CONFIG_REQUEST_TIMEOUT_MS),
  });
  if (!response.ok) throw new Error(`${CONFIG_PATH} answered ${response.status}`);
  const body: unknown = await response.json();
  const org = typeof body === "object" && body !== null ? (body as Record<string, unknown>).org : undefined;
  if (typeof org !== "string" || org === "") throw new Error(`${CONFIG_PATH} has no org`);
  return { org };
}
