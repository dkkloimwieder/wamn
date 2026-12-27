import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { createTransport, createUpdates, keepSession, type SessionState } from "@wamn/web-runtime";
import { defineShell, ShellView } from "@wfe/shell";
import { Theme } from "@wfe/components";
import { Button } from "@wfe/components/fields";
import { createClient, type Operation } from "./client";
import { lookups, type Screen } from "./data";
import { Work } from "./work";
import { NewIssue } from "./issue-form";
import { IssueDetail } from "./issue-detail";
import { DocumentDetail, Documents } from "./documents";

const routes = [
  { id: "issues", path: "issues", label: "Issues", group: "Work", operation: "issue.list" },
  { id: "board", path: "board", label: "Board", group: "Work", operation: "issue.list" },
  { id: "new", path: "issues/new", label: "New issue", group: "Work", operation: "issue.open" },
  { id: "issue", path: "issues/:id", label: "Issue details", operation: "issue.get" },
  { id: "milestones", path: "milestones", label: "Milestones", group: "Plan", operation: "issue.list" },
  { id: "documents", path: "documents", label: "Documents", group: "Plan", operation: "document.query" },
  { id: "document", path: "documents/:id", label: "Document", operation: "document.get" },
] as const satisfies readonly {
  id: string;
  path: string;
  label: string;
  group?: "Work" | "Plan";
  operation: Operation;
}[];
type Route = (typeof routes)[number];

const shell = defineShell({
  id: "tracker",
  title: "Issue Tracker",
  audiences: [{ id: "tracker", label: "Issue Tracker" }],
  routes: [
    ...routes.map(({ id, label }) => ({ id, label, view: "screen" })),
    { id: "unavailable", label: "Page unavailable", view: "screen" },
  ],
});

export function Tracker(props: { org: string; mount: string }) {
  const dark = window.matchMedia("(prefers-color-scheme: dark)");
  const [mode, setMode] = createSignal<"dark" | "light">(dark.matches ? "dark" : "light");
  const changeMode = (event: MediaQueryListEvent) => setMode(event.matches ? "dark" : "light");
  dark.addEventListener("change", changeMode);
  onCleanup(() => dark.removeEventListener("change", changeMode));
  const mount = props.mount;
  const href = (path: string) => `${mount}${path}`;
  const [url, setUrl] = createSignal(new URL(window.location.href));
  const update = () => setUrl(new URL(window.location.href));
  window.addEventListener("popstate", update);
  onCleanup(() => window.removeEventListener("popstate", update));
  const open = (path: string) => {
    window.history.pushState({}, "", href(path));
    update();
  };
  const baseUrl = href("api");
  const client = createClient(createTransport({ baseUrl }), createUpdates(baseUrl));
  const choices = lookups(client);
  const [session, setSession] = createSignal<SessionState>();
  const [sessionNotice, setSessionNotice] = createSignal<string>();
  const keeper = keepSession({
    aud: `urn:wamn:org:${props.org}`,
    onState: (state) => {
      if (state.status !== "unreachable") setSession(state);
      setSessionNotice(state.status === "unreachable" || state.status === "failed" ? state.reason : undefined);
    },
  });
  onCleanup(keeper.stop);

  const signedIn = () => session()?.status === "signedIn";
  const userId = () => {
    const value = session();
    return value?.status === "signedIn" ? value.userId : undefined;
  };
  createEffect(signedIn, (active) => {
    if (active) void client.loadPermissions();
    else client.clearPermissions();
  });

  const requested = createMemo(() => {
    const path = url().pathname.slice(mount.length).replace(/\/$/, "");
    const route = routes.find((entry) => entry.path === path);
    if (route) return { route };
    const match = /^(issues|documents)\/([^/]+)$/.exec(path);
    if (match) {
      const route = routes.find((entry) => entry.path === `${match[1]}/:id`)!;
      try {
        return { route, id: decodeURIComponent(match[2]!) };
      } catch {
        return {};
      }
    }
    return path ? {} : { home: true };
  });
  const navigation = createMemo(() => routes.filter((route) => "group" in route && client.holds(route.operation)));
  const active = createMemo(() => {
    const route = requested().home ? navigation()[0] : requested().route;
    return route && client.holds(route.operation) ? route : undefined;
  });

  function follow(event: MouseEvent) {
    if (
      event.defaultPrevented ||
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    )
      return;
    const link = event.target instanceof Element ? event.target.closest("a") : null;
    if (!link || link.target || link.hasAttribute("download")) return;
    const target = new URL(link.href, window.location.href);
    if (target.origin !== window.location.origin || !target.pathname.startsWith(mount)) return;
    event.preventDefault();
    open(target.pathname.slice(mount.length) + target.search + target.hash);
  }

  const page = createMemo(() => {
    const route = active();
    if (!route) return;
    const screen: Screen = { client, lookups: choices, mount, href, open, userId, search: url().searchParams };
    return { route, screen, id: requested().id };
  });
  const view = () => (
    <Show
      when={page()}
      keyed
      fallback={<p class="tracker-screen">This page is unavailable with your current permissions.</p>}
    >
      {(current) => <RouteView route={current.route} id={current.id} screen={current.screen} />}
    </Show>
  );

  return (
    <Theme class="tracker-theme" preset="clean-alt" mode={mode()}>
      <div class="tracker-app" onClick={follow}>
        <Show when={sessionNotice()}>
          {(notice) => (
            <p class="tracker-message" role="alert">
              {notice()}
            </p>
          )}
        </Show>
        <Show when={session()?.status === "signedOut"}>
          <SignIn signIn={keeper.signIn} />
        </Show>
        <Show when={signedIn()}>
          <Show when={client.notice()}>
            {(notice) => (
              <div class="tracker-message" role="alert">
                <span>{notice()}</span>
                <Button type="button" onClick={() => client.setNotice(undefined)}>
                  Dismiss
                </Button>
              </div>
            )}
          </Show>
          <Show
            when={client.mine()}
            fallback={
              <Show when={!client.notice()}>
                <p role="status">Loading permissions…</p>
              </Show>
            }
          >
            <ShellView
              description={shell}
              header={
                <div class="tracker-header">
                  <h1>Issue Tracker</h1>
                  <Button
                    type="button"
                    onClick={() =>
                      void keeper
                        .signOut()
                        .catch((error: unknown) =>
                          setSessionNotice(error instanceof Error ? error.message : String(error)),
                        )
                    }
                  >
                    Sign out
                  </Button>
                </div>
              }
              bindings={{
                audience: () => "tracker",
                route: () => active()?.id ?? "unavailable",
                href: (id) => {
                  const route = routes.find((entry) => entry.id === id);
                  return route && !route.path.endsWith("/:id") ? href(route.path) : url().pathname;
                },
                views: { screen: view },
                onAudienceChange: () => {},
                onNavigate: (id) => {
                  const route = navigation().find((entry) => entry.id === id);
                  if (route) open(route.path);
                },
              }}
              navigation={(controls) => (
                <div class="ui-dashboard-menu tracker-nav">
                  <For each={["Work", "Plan"] as const}>
                    {(group) => {
                      const entries = createMemo(() =>
                        navigation().filter((entry) => "group" in entry && entry.group === group),
                      );
                      return (
                        <Show when={entries().length}>
                          <h2>{group}</h2>
                          <For each={entries()}>
                            {(entry) => (
                              <a
                                href={href(entry.path)}
                                aria-current={active()?.id === entry.id ? "page" : undefined}
                                onClick={() => controls.close()}
                              >
                                {entry.label}
                              </a>
                            )}
                          </For>
                        </Show>
                      );
                    }}
                  </For>
                </div>
              )}
            />
          </Show>
        </Show>
      </div>
    </Theme>
  );
}

function RouteView(props: { route: Route; id?: string; screen: Screen }) {
  switch (props.route.id) {
    case "issues":
    case "board":
    case "milestones":
      return <Work screen={props.screen} view={props.route.id} />;
    case "new":
      return <NewIssue screen={props.screen} />;
    case "issue":
      return <IssueDetail screen={props.screen} id={props.id!} />;
    case "documents":
      return <Documents screen={props.screen} />;
    case "document":
      return <DocumentDetail screen={props.screen} id={props.id!} />;
  }
}

function SignIn(props: { signIn: (email: string, password: string) => Promise<void> }) {
  const [email, setEmail] = createSignal("");
  const [password, setPassword] = createSignal("");
  const [error, setError] = createSignal<string>();
  const [pending, setPending] = createSignal(false);
  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (pending()) return;
    setPending(true);
    setError(undefined);
    try {
      await props.signIn(email(), password());
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setPending(false);
    }
  }
  return (
    <main class="tracker-screen">
      <h1>Issue Tracker</h1>
      <form class="tracker-form" onSubmit={(event) => void submit(event)}>
        <label>
          Email{" "}
          <input
            type="email"
            autocomplete="username"
            required
            onInput={(event) => setEmail(event.currentTarget.value)}
          />
        </label>
        <label>
          Password{" "}
          <input
            type="password"
            autocomplete="current-password"
            required
            onInput={(event) => setPassword(event.currentTarget.value)}
          />
        </label>
        <Button type="submit" disabled={pending()}>
          Sign in
        </Button>
        <Show when={error()}>{(text) => <p role="alert">{text()}</p>}</Show>
      </form>
    </main>
  );
}
