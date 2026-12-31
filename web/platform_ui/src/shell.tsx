import { createEffect, createSignal, lazy, onCleanup, Show, Loading, type Component } from "solid-js";
import type { JSX } from "@solidjs/web";
import { DashboardPanel, type DashboardShellProps } from "@wfe/components/layout";
import { Button } from "@wfe/components/fields";
import { control, controlHolds, member, type ControlMineResult } from "./control-client";
import { createTransport, keepSession, type SessionState, type Transport } from "@wamn/web-runtime";
import { createAddress, type Address } from "./address";
import { orgAudience, type Config } from "./config";
import { canAdministerControl } from "./host-client";
import { identityPage, SignInForm } from "./identity";
import { Appearance } from "./appearance";
import { callbackPath, OAuthCallback, type Callback } from "./oauth-callback";
import { Landing } from "./landing";
import { EntryPage, Frame, NotFound, NotFoundBoundary } from "./page";
import { errorMessage, value } from "./outcome";

const Layout = lazy(() => import("./layout"));

export interface ScreenProps {
  readonly reportProjectActive?: (active: boolean) => void;
  readonly reportPrincipal?: (record: { display_name: string; email: string }) => void;
  readonly transport: Transport;
  readonly holds: Holds;
  readonly controlMine?: Pick<ControlMineResult, "org_admin" | "projects">;
  readonly params: Readonly<Record<string, string | undefined>>;
  readonly search: Readonly<Record<string, string | undefined>>;
  readonly open: (path: string) => void;
}
export interface ShellRoute {
  readonly label?: string;
  readonly path: string;
  readonly operation: string;
  readonly component: Component<ScreenProps>;
  readonly scroll?: DashboardShellProps["scroll"];
}
export interface ShellScreen extends ShellRoute {
  readonly label: string;
}
export interface ShellSection {
  readonly label: string;
  readonly screens: readonly ShellScreen[];
  readonly routes?: readonly ShellRoute[];
}
export interface ShellProps extends Config {
  readonly title: string;
  readonly callback?: Callback;
  readonly controlSections?: readonly ShellSection[];
  readonly openApp?: (url: string) => void;
}
type Holds = ReturnType<typeof controlHolds>;
interface View {
  readonly holds: Holds;
  readonly sections: readonly ShellSection[];
  readonly controlMine?: Pick<ControlMineResult, "org_admin" | "projects">;
}

async function controlView(transport: Transport, sections: readonly ShellSection[]): Promise<View> {
  const mine = value(await control.mine(transport, [{}]));
  if (!canAdministerControl(mine)) return { holds: () => false, sections: [] };
  const holds = controlHolds(mine);
  const projects = mine.projects
    .filter((entry) => holds(member.list.route.operation, entry.project))
    .map((entry) => entry.project);
  return {
    holds,
    controlMine: mine,
    sections: sections
      .map((section) => ({
        ...section,
        screens: section.screens
          .filter((screen) => holds(screen.operation))
          .flatMap((screen) =>
            screen.path.includes(":project")
              ? projects.map((project) => ({
                  ...screen,
                  path: screen.path.replace(":project", encodeURIComponent(project)),
                  label: project,
                }))
              : [screen],
          ),
      }))
      .filter((section) => section.screens.length > 0),
  };
}

export function Shell(props: ShellProps): JSX.Element {
  const address = createAddress();
  const control = orgAudience(props.org);
  const route = () => {
    const path = address.url().pathname;
    if (path === callbackPath) return callbackPath;
    return path === "/" || path.split("/")[1] === control ? control : undefined;
  };
  return (
    <Appearance>
      <Loading>
        <Show
          when={identityPage(address.url().pathname)}
          keyed
          fallback={
            <Show when={route()} keyed fallback={<NotFound />}>
              {(path) => <Session {...props} aud={control} address={address} isCallback={path === callbackPath} />}
            </Show>
          }
        >
          {(Identity) => <Identity org={props.org} />}
        </Show>
      </Loading>
    </Appearance>
  );
}

function signInReturn(url: URL): string | undefined {
  const path = url.searchParams.get("return_to");
  if (!path?.startsWith("/") || path.startsWith("//") || path.startsWith("/\\")) return;
  try {
    if (new URL(path, url.origin).origin === url.origin) return path;
  } catch {
    return;
  }
}

function Session(props: ShellProps & { aud: string; address: Address; isCallback: boolean }): JSX.Element {
  const [state, setState] = createSignal<SessionState | null>(null);
  const [view, setView] = createSignal<View>();
  const [trouble, setTrouble] = createSignal<string>();
  const [signOutError, setSignOutError] = createSignal<string>();
  const callback = props.isCallback;
  const homePath = `/${props.aud}`;
  const userId = () => {
    const current = state();
    return current?.status === "signedIn" ? current.userId : undefined;
  };
  const sections = props.controlSections ?? [];
  const transport = createTransport({ baseUrl: "" });
  const openApp = props.openApp ?? ((url: string) => window.location.replace(url));
  let active = true;
  let generation = 0;
  let signedInUserId: string | undefined;
  let returning = false;
  function show(shown: View): void {
    setView(shown);
    const first = shown.sections[0]?.screens[0];
    if (props.address.url().pathname.replace(/\/$/, "") === homePath && first) {
      const projects = shown.controlMine?.projects.filter((entry) =>
        shown.holds(member.list.route.operation, entry.project),
      );
      const home =
        projects?.length === 1
          ? `projects/${encodeURIComponent(projects[0]!.project)}`
          : shown.sections.some((section) => section.routes?.some((route) => route.path === ""))
            ? undefined
            : first.path;
      if (home !== undefined) props.address.navigate(`/${props.aud}/${home}`, true);
    }
  }
  const keeper = keepSession({
    aud: props.aud,
    onState: (next) => {
      if (callback) {
        setState(next);
        return;
      }
      if (returning) return;
      if (next.status === "signedIn" && signedInUserId === undefined) {
        const path = signInReturn(props.address.url());
        if (path) {
          returning = true;
          openApp(path);
          return;
        }
      }
      setState(next);
      if (next.status === "unreachable") return;
      if (next.status === "signedIn" && next.userId === signedInUserId) return;
      signedInUserId = next.status === "signedIn" ? next.userId : undefined;
      const current = ++generation;
      setView(undefined);
      if (next.status === "signedIn") {
        setTrouble(undefined);
        setSignOutError(undefined);
        controlView(transport, sections).then(
          (shown) => {
            if (active && generation === current) show(shown);
          },
          (error: unknown) => {
            if (active && generation === current) setTrouble(errorMessage(error));
          },
        );
      }
    },
  });
  let signingOut = false;
  const signOut = async () => {
    if (signingOut) return;
    signingOut = true;
    setSignOutError(undefined);
    try {
      await keeper.signOut();
    } catch {
      if (active) setSignOutError("Sign out failed. Try again.");
    } finally {
      signingOut = false;
    }
  };
  createEffect(
    () => !callback && state()?.status === "signedIn" && props.address.url().pathname !== "/" && !view(),
    (pending) => {
      if (pending) document.title = "Control | WAMN";
    },
  );
  if (!callback && props.address.url().pathname !== "/") void Layout.preload();
  onCleanup(() => {
    active = false;
    keeper.stop();
  });
  return (
    <Show
      when={userId()}
      keyed
      fallback={
        <EntryPage title="Sign in">
          <Show when={state() !== null}>
            <SignInForm
              address={props.address}
              trouble={failure(state())}
              submit={(email, password) => keeper.signIn(email, password)}
            />
          </Show>
        </EntryPage>
      }
    >
      {(id) => {
        if (callback) return <OAuthCallback aud={props.aud} transport={transport} callback={props.callback} />;
        return (
          <Show
            when={props.address.url().pathname !== "/"}
            fallback={
              <Show when={view() || trouble()}>
                <Landing
                  page={props.address.url()}
                  aud={props.aud}
                  transport={transport}
                  orgAdmin={view()?.controlMine?.org_admin === true}
                  controlError={trouble()}
                  signOut={signOut}
                  signOutError={signOutError()}
                  openApp={openApp}
                />
              </Show>
            }
          >
            <Show
              when={view()}
              fallback={
                <Frame header={<span>{props.title}</span>}>
                  <DashboardPanel>
                    <Show when={trouble()}>
                      {(text) => (
                        <>
                          <p role="alert">{text()}</p>
                          <Show when={signOutError()}>{(message) => <p role="alert">{message()}</p>}</Show>
                          <Button onClick={() => void signOut()}>Sign out</Button>
                        </>
                      )}
                    </Show>
                  </DashboardPanel>
                </Frame>
              }
            >
              {(shown) => (
                <NotFoundBoundary home={homePath} path={props.address.url().pathname}>
                  <Layout
                    user={id}
                    title={props.org}
                    aud={props.aud}
                    sections={shown().sections}
                    holds={shown().holds}
                    controlMine={shown().controlMine}
                    transport={transport}
                    address={props.address}
                    signOut={signOut}
                    signOutError={signOutError()}
                    routes={sections}
                  />
                </NotFoundBoundary>
              )}
            </Show>
          </Show>
        );
      }}
    </Show>
  );
}

function failure(state: SessionState | null): string | null {
  return state?.status === "failed" || state?.status === "unreachable"
    ? `The session could not be renewed: ${state.reason}.`
    : null;
}
