/** The shell on a stub identity service and control host. */

import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { afterEach, beforeEach, vi } from "vitest";

import { member, user } from "../src/control-client";

import { flush } from "solid-js";

import { Shell, type ShellSection } from "../src/shell";

const CONTROL_SECTIONS: readonly ShellSection[] = [
  {
    label: "Org",
    screens: [{ path: "org", operation: user.list.route.operation, label: "org", component: () => <p>members</p> }],
  },
  {
    label: "Projects",
    screens: [
      {
        path: "projects/:project",
        operation: member.list.route.operation,
        label: "project",
        component: (props) => <p>members of {props.params.project}</p>,
      },
    ],
  },
];

export const CONTROL = "urn:wamn:org:acme";

/** What `control.mine` answers an org-admin of two projects. */
const ORG_ADMIN = {
  org_admin: true,
  projects: [
    { project: "gadgets", project_admin: true },
    { project: "widgets", project_admin: true },
  ],
};

export function identity(signedIn: boolean, control = ORG_ADMIN) {
  const state = {
    signedIn,
    userId: "00000000-0000-4000-8000-0000000000a1",
    calls: [] as string[],
    queries: [] as Record<string, string>[],
  };
  const times = () =>
    new Response(
      JSON.stringify({
        sub: state.userId,
        expires_at: Date.now() / 1000 + 3600,
        login_expires_at: Date.now() / 1000 + 86400,
      }),
      { status: 200 },
    );
  const fetch = (url: string | URL | Request) => {
    const address = new URL(String(url), "http://fixture");
    const path = address.pathname;
    state.queries.push(Object.fromEntries(address.searchParams));
    state.calls.push(path);
    // A control session calls its host with no prefix.
    if (path.startsWith("/wamn_control/control/mine")) {
      return Promise.resolve(
        new Response(JSON.stringify([{ value: { ...control, next_cursor: null, total: null } }]), {
          status: 200,
        }),
      );
    }
    switch (path) {
      case "/password/session":
        state.signedIn = true;
        return Promise.resolve(times());
      case "/password/renew":
        return Promise.resolve(state.signedIn ? times() : new Response("", { status: 401 }));
      case "/password/logout":
        state.signedIn = false;
        return Promise.resolve(new Response(null, { status: 204 }));
      default:
        return Promise.resolve(new Response("", { status: 404 }));
    }
  };
  return { state, fetch: fetch as typeof globalThis.fetch };
}

export function open(path: string, fetch: typeof globalThis.fetch) {
  window.history.pushState({}, "", path);
  vi.stubGlobal("fetch", fetch);
  return render(() => <Shell title="WAMN" org="acme" controlSections={CONTROL_SECTIONS} />);
}

export function renderControl(
  path: string,
  sections: readonly ShellSection[],
  fetch: typeof globalThis.fetch,
  mine?: typeof ORG_ADMIN,
) {
  const session = identity(true, mine);
  vi.stubGlobal("fetch", ((url, init) => {
    const route = new URL(String(url), "http://fixture").pathname;
    return route.startsWith("/wamn_control/") && route !== "/wamn_control/control/mine"
      ? fetch(url, init)
      : session.fetch(url, init);
  }) satisfies typeof globalThis.fetch);
  window.history.pushState({}, "", `/${CONTROL}/${path}`);
  return render(() => <Shell title="WAMN" org="acme" controlSections={sections} />);
}

/** Signs in once the form shows, which is after the renewal answers. */
export async function signIn() {
  input(await screen.findByLabelText("Email"), "someone@wamn.dev");
  input(screen.getByLabelText("Password"), "a long password string");
  flush();
  fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
}

beforeEach(() => {
  // jsdom does not scroll elements, but the menu scrolls its keyboard target.
  HTMLElement.prototype.scrollIntoView = () => undefined;
  // jsdom has no media queries, and the sidebar asks whether the page is narrow.
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  })) as unknown as typeof window.matchMedia;
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** Browser input events settle before the next user event. */
export function input(element: HTMLElement, value: string): void {
  fireEvent.input(element, { target: { value } });
  flush();
}
