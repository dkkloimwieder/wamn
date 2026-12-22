import { createMemo, createSignal, onCleanup, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { createTransport, keepSession } from "@wamn/web-runtime";
import { defineShell, ShellView } from "@wfe/shell";
import { Theme } from "@wfe/components";
import { InlineAlert } from "@wfe/components/display";
import { createClient } from "./client";
import { ResumePost } from "./commands";
import { RecordPage, TransactionPage } from "./records";
import { Stock } from "./stock";
import { errorText, readStockLookups, readStockRows, type PendingPost, type Screen } from "./data";
import { savedPost } from "./saved-post";

const pendingPostKey = "wamn-inventory:pending-post";
type SavedPost = PendingPost & { userId: string; mount: string };

function readPost(userId: string, mount: string): PendingPost | undefined {
  try {
    const stored = sessionStorage.getItem(pendingPostKey);
    if (stored === null) return;
    let restored: PendingPost | undefined;
    try {
      restored = savedPost(JSON.parse(stored), userId, mount);
    } finally {
      if (!restored) sessionStorage.removeItem(pendingPostKey);
    }
    return restored;
  } catch {
    // The browser can deny access to session storage.
  }
}

const shell = defineShell({
  id: "inventory",
  title: "Inventory",
  audiences: [{ id: "inventory", label: "Inventory" }],
  routes: [
    { id: "stock", label: "Stock", view: "page" },
    { id: "record", label: "Inventory record", view: "page" },
    { id: "transaction", label: "Transaction", view: "page" },
    { id: "missing", label: "Page not found", view: "page" },
  ],
});

export function Inventory(props: {
  org: string;
  orgHost: string;
  project: string;
  mount: string;
  replaceLocation?: (path: string) => void;
}) {
  const dark = window.matchMedia("(prefers-color-scheme: dark)");
  const [mode, setMode] = createSignal<"light" | "dark">(dark.matches ? "dark" : "light");
  const changeMode = (event: MediaQueryListEvent) => setMode(event.matches ? "dark" : "light");
  dark.addEventListener("change", changeMode);
  onCleanup(() => dark.removeEventListener("change", changeMode));

  const mount = props.mount;
  const href = (path: string) => `${mount}${path}`;
  const orgLanding = new URL("/", window.location.href);
  orgLanding.hostname = props.orgHost;
  const [path, setPath] = createSignal(window.location.pathname);
  const [pageVersion, setPageVersion] = createSignal(0);
  const [dialog, setDialog] = createSignal<() => JSX.Element>();
  const [user, setUser] = createSignal<string>();
  const [postSaveError, setPostSaveError] = createSignal<string>();
  let pendingPost: PendingPost | undefined;
  let postStored = false;
  function storePost(post: PendingPost, userId: string) {
    sessionStorage.setItem(pendingPostKey, JSON.stringify({ ...post, userId, mount } satisfies SavedPost));
    postStored = true;
  }
  const rememberPost: Screen["rememberPost"] = (post, keepSignInError) => {
    pendingPost = post;
    if (post) {
      const userId = user();
      if (userId) {
        try {
          storePost(post, userId);
        } catch {
          // Try again before redirecting to sign-in.
        }
      }
      return;
    }
    if (!keepSignInError) setPostSaveError(undefined);
    if (postStored) {
      try {
        sessionStorage.removeItem(pendingPostKey);
        postStored = false;
      } catch {
        // The browser can deny access to session storage.
      }
    }
  };
  const showDialog: Screen["showDialog"] = (view) => {
    if (!view) rememberPost();
    setDialog(() => view);
  };
  const update = () => {
    if (!pendingPost && path() !== window.location.pathname) {
      setPostSaveError(undefined);
      setDialog(undefined);
    }
    setPath(window.location.pathname);
  };
  window.addEventListener("popstate", update);
  onCleanup(() => window.removeEventListener("popstate", update));
  const open = (path: string) => {
    window.history.pushState(null, "", href(path));
    update();
  };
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
    const target = new URL(link.href);
    if (target.origin !== window.location.origin || !target.pathname.startsWith(mount)) return;
    event.preventDefault();
    open(target.pathname.slice(mount.length) + target.search + target.hash);
  }

  let leaving = false;
  function signIn() {
    if (leaving) return;
    const userId = user();
    if (pendingPost && userId) {
      try {
        storePost(pendingPost, userId);
      } catch (error) {
        setPostSaveError(`Could not save the pending posting. ${errorText(error)}`);
        return;
      }
    }
    setPostSaveError(undefined);
    leaving = true;
    const { pathname, search, hash } = window.location;
    const replaceLocation = props.replaceLocation ?? ((path: string) => window.location.replace(path));
    replaceLocation(`/?${new URLSearchParams({ return_to: pathname + search + hash })}`);
  }
  const client = createClient(createTransport({ baseUrl: href("api") }), signIn);
  async function refreshPage(ids: readonly string[], signal: AbortSignal) {
    await readStockRows(client, ids, signal);
    if (!signal.aborted) setPageVersion((version) => version + 1);
  }
  const screen: Screen = { href, open, client, refreshPage, showDialog, rememberPost, postSaveError, signIn };
  const [sessionError, setSessionError] = createSignal<string>();
  const keeper = keepSession({
    aud: `urn:wamn:org:${props.org}`,
    onState: (state) => {
      if (state.status === "signedOut") signIn();
      if (state.status === "signedIn") {
        if (user() !== state.userId) {
          client.clearPermissions();
          showDialog();
          setUser(state.userId);
          const saved = readPost(state.userId, mount);
          if (saved) {
            pendingPost = saved;
            postStored = true;
            const lookups = path() === href("") ? stockLookups : undefined;
            showDialog(() => <ResumePost saved={saved} screen={screen} refresh={refreshPage} lookups={lookups} />);
          }
          void client.loadPermissions();
        }
        setSessionError(undefined);
      }
      if (state.status === "unreachable" || state.status === "failed") setSessionError(state.reason);
    },
  });
  onCleanup(keeper.stop);
  onCleanup(client.clearPermissions);

  const route = createMemo(() => {
    pageVersion();
    return matchPage(path().startsWith(mount) ? path().slice(mount.length) : undefined);
  });
  const canRead = () => {
    const page = route();
    return client.holds(page.type === "transaction" ? "inventory.transaction" : "inventory.current");
  };
  const stockUser = createMemo(() => (route().type === "stock" && canRead() ? user() : undefined));
  const stockLookups = createMemo(() => (stockUser() ? readStockLookups(client) : undefined));

  return (
    <Theme preset="clean-alt" mode={mode()}>
      <div class="inventory-app" onClick={follow}>
        <Show when={sessionError() || client.permissionError()}>
          {(error) => (
            <InlineAlert tone="error" announce="assertive">
              {error()}
            </InlineAlert>
          )}
        </Show>
        <Show
          when={user()}
          keyed
          fallback={
            <Show when={!sessionError()}>
              <p role="status">Opening inventory…</p>
            </Show>
          }
        >
          {(signedInUser) => (
            <>
              <ShellView
                description={shell}
                header={
                  <div class="inventory-header">
                    <span>Org {props.org}</span>
                    <span>Project {props.project}</span>
                    <span>Signed in as {signedInUser}</span>
                    <a href={orgLanding.href}>Org landing page</a>
                  </div>
                }
                bindings={{
                  audience: () => "inventory",
                  route: () => route().type,
                  href: (id) => (id === "stock" ? href("") : path()),
                  views: {
                    page: () => (
                      <main class="inventory-page">
                        <Show when={route().type !== "missing"} fallback={<NotFound href={href("")} />}>
                          <Show
                            when={client.mine()}
                            fallback={
                              <Show when={!client.permissionError()}>
                                <p role="status">Loading permissions…</p>
                              </Show>
                            }
                          >
                            <Show when={canRead()} fallback={<p>no access</p>}>
                              <Show when={route()} keyed>
                                {(page) => {
                                  switch (page.type) {
                                    case "stock":
                                      return <Stock screen={screen} lookups={stockLookups()!} />;
                                    case "record":
                                      return <RecordPage screen={screen} id={page.id} />;
                                    case "transaction":
                                      return <TransactionPage screen={screen} id={page.id} />;
                                  }
                                }}
                              </Show>
                            </Show>
                          </Show>
                        </Show>
                      </main>
                    ),
                  },
                  onAudienceChange: () => {},
                  onNavigate: (id) => {
                    if (id === "stock") open("");
                  },
                }}
                navigation={(controls) => (
                  <Show when={client.holds("inventory.current")}>
                    <div class="ui-dashboard-menu">
                      <a
                        href={href("")}
                        aria-current={route().type === "stock" ? "page" : undefined}
                        onClick={controls.close}
                      >
                        Stock
                      </a>
                    </div>
                  </Show>
                )}
              />
              <Show when={dialog()} keyed>
                {(view) => view()}
              </Show>
            </>
          )}
        </Show>
      </div>
    </Theme>
  );
}

type Page = { type: "stock" | "missing" } | { type: "record" | "transaction"; id: string };

function matchPage(path?: string): Page {
  if (path === "") return { type: "stock" };
  const match = /^(inventory|transaction)\/([^/]+)\/?$/.exec(path ?? "");
  if (match) {
    try {
      const id = decodeURIComponent(match[2]!);
      if (match[1] === "inventory") return { type: "record", id };
      if (/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)) {
        return { type: "transaction", id: id.toLowerCase() };
      }
    } catch {
      return { type: "missing" };
    }
  }
  return { type: "missing" };
}

function NotFound(props: { href: string }) {
  return (
    <>
      <h1>Page not found</h1>
      <a href={props.href}>Back to Stock</a>
    </>
  );
}
