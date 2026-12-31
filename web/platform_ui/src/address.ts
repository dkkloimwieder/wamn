import { createSignal, onCleanup } from "solid-js";

/** Browser history belongs to the shell. Screens receive an open callback. */
export function createAddress() {
  const read = () => new URL(window.location.href);
  const [url, setUrl] = createSignal(read());
  const changed = () => setUrl(read());
  const reload = (event: Event) => {
    // History state survives a reload and resets on navigation.
    const history = window.history;
    if (history.state?.preloadRetried) return;
    history.replaceState({ ...history.state, preloadRetried: true }, "");
    event.preventDefault();
    window.location.reload();
  };
  window.addEventListener("vite:preloadError", reload);
  onCleanup(() => window.removeEventListener("vite:preloadError", reload));
  window.addEventListener("popstate", changed);
  onCleanup(() => window.removeEventListener("popstate", changed));
  const navigate = (path: string, replace = false) => {
    window.history[replace ? "replaceState" : "pushState"](null, "", path);
    changed();
  };
  return { url, navigate };
}

export type Address = ReturnType<typeof createAddress>;

/** Keep the env named "envs" distinct from the project list at /envs. */
export function envSegment(name: string): string {
  return name === "envs" ? "%65nvs" : encodeURIComponent(name);
}

export function connectionsPath({ project, env }: { project: string; env: string }): string {
  return `projects/${encodeURIComponent(project)}/${envSegment(env)}/connections`;
}

export function connectionDetailsPath(scope: { project: string; env: string }, name: string): string {
  return `${connectionsPath(scope)}/details/${encodeURIComponent(name)}`;
}

export function matchPath(pattern: string, path: string): Record<string, string> | undefined {
  const expected = pattern.split("/");
  const actual = path.split("/");
  if (expected.length !== actual.length) return undefined;
  const params: Record<string, string> = {};
  for (const [index, part] of expected.entries()) {
    const value = actual[index]!;
    if (part.startsWith(":")) {
      try {
        params[part.slice(1)] = decodeURIComponent(value);
      } catch {
        return undefined;
      }
    } else if (part !== value) return undefined;
  }
  return params;
}

/** Keep the first value of each query member. */
export function queryValues(query: URLSearchParams): Record<string, string> {
  const values: Record<string, string> = {};
  for (const [name, value] of query) if (!Object.hasOwn(values, name)) values[name] = value;
  return values;
}
