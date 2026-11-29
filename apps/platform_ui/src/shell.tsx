import { createSignal, lazy, onCleanup, Show, Loading, type Component } from "solid-js";
import type { JSX } from "@solidjs/web";
import { DashboardPanel, type DashboardShellProps } from "@wfe/components/layout";
import {
  appRoutes,
  control,
  envRoutes,
  member,
  operation,
  orgAdmin,
  project,
  projectAdmin,
  schema,
  user,
  type ControlMineResult,
} from "./control-client";
import { createTransport, keepSession, type SessionState, type Transport } from "@wamn/web-runtime";
import { createAddress, type Address } from "./address";
import type { Config } from "./config";
import { identityPage, SignInForm } from "./identity";
import { Landing } from "./landing";
import { EntryPage, Frame, NotFound, NotFoundBoundary } from "./page";

const Layout = lazy(() => import("./layout"));

const API_BASE = "/api";

export interface ScreenProps {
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
  readonly controlSections?: readonly ShellSection[];
}
type Holds = (operation: string, project?: string) => boolean;
interface View {
  readonly holds: Holds;
  readonly sections: readonly ShellSection[];
  readonly controlMine?: Pick<ControlMineResult, "org_admin" | "projects">;
}

function controlHolds(mine: Pick<ControlMineResult, "org_admin" | "projects">): Holds {
  const projectOperations = new Set([
    appRoutes.deploy.route.operation,
    appRoutes.stop.route.operation,
    appRoutes.rollback.route.operation,
    schema.diff.route.operation,
    schema.apply.route.operation,
    schema.reset.route.operation,
    operation.status.route.operation,
    envRoutes.list.route.operation,
    envRoutes.status.route.operation,
    member.list.route.operation,
    member.grant.route.operation,
    member.revoke.route.operation,
    projectAdmin.grant.route.operation,
    projectAdmin.revoke.route.operation,
  ]);
  const orgOperations = new Set([
    user.list.route.operation,
    user.invite.route.operation,
    user.activate.route.operation,
    user.deactivate.route.operation,
    orgAdmin.grant.route.operation,
    orgAdmin.revoke.route.operation,
    project.list.route.operation,
    project.create.route.operation,
    project.activate.route.operation,
    project.deactivate.route.operation,
    envRoutes.activate.route.operation,
    envRoutes.deactivate.route.operation,
  ]);
  return (operation, config) => {
    if (operation === control.mine.route.operation)
      return mine.org_admin || mine.projects.some((entry) => entry.project_admin);
    if (orgOperations.has(operation)) return mine.org_admin;
    return (
      projectOperations.has(operation) &&
      (mine.org_admin ||
        mine.projects.some((entry) => entry.project_admin && (config === undefined || entry.project === config)))
    );
  };
}

async function controlView(transport: Transport, sections: readonly ShellSection[]): Promise<View> {
  const outcome = await control.mine(transport, [{}]);
  if (outcome.status !== "completed") return { holds: () => false, sections: [] };
  const projects = outcome.value.projects.filter((entry) => entry.project_admin).map((entry) => entry.project);
  const holds = controlHolds(outcome.value);
  return {
    holds,
    controlMine: outcome.value,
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
  const control = `urn:wamn:org:${props.org}`;
  const route = () => {
    const path = address.url().pathname;
    return path === "/" || path.split("/")[1] === control ? control : undefined;
  };
  return (
    <Loading>
      <Show
        when={identityPage(address.url().pathname)}
        keyed
        fallback={
          <Show when={route()} keyed fallback={<NotFound />}>
            {(aud) => <Session {...props} aud={aud} address={address} />}
          </Show>
        }
      >
        {(Identity) => <Identity address={address} />}
      </Show>
    </Loading>
  );
}

function Session(props: ShellProps & { aud: string; address: Address }): JSX.Element {
  const [state, setState] = createSignal<SessionState | null>(null);
  const [view, setView] = createSignal<View>();
  const [trouble, setTrouble] = createSignal<string>();
  const homePath = `/${props.aud}`;
  const userId = () => {
    const current = state();
    return current?.status === "signedIn" ? current.userId : undefined;
  };
  const sections = props.controlSections ?? [];
  const transport = createTransport({ baseUrl: API_BASE });
  let active = true;
  let generation = 0;
  let signedIn = false;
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
      setState(next);
      if (next.status === "unreachable") return;
      if (next.status !== "signedIn") {
        signedIn = false;
        generation += 1;
        setView(undefined);
      } else {
        if (signedIn) return;
        signedIn = true;
        const current = ++generation;
        setTrouble(undefined);
        controlView(transport, sections).then(
          (shown) => {
            if (active && generation === current) show(shown);
          },
          (error: unknown) => {
            if (active && generation === current) setTrouble(String(error));
          },
        );
      }
    },
  });
  void Layout.preload();
  onCleanup(() => {
    active = false;
    keeper.stop();
  });
  return (
    <Show
      when={state()?.status === "signedIn"}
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
      <Show
        when={props.address.url().pathname !== "/"}
        fallback={
          <Landing
            page={props.address.url()}
            navigate={props.address.navigate}
            aud={props.aud}
            transport={transport}
            orgAdmin={view()?.controlMine?.org_admin === true}
            signOut={keeper.signOut}
            openApp={(url) => window.location.replace(url)}
          />
        }
      >
        <Show
          when={view()}
          fallback={
            <Frame header={<span>{props.title}</span>}>
              <DashboardPanel>
                <Show when={trouble()}>{(text) => <p role="alert">{text()}</p>}</Show>
              </DashboardPanel>
            </Frame>
          }
        >
          {(shown) => (
            // A different user mounts the screens again, so no screen keeps the old user's state.
            <Show when={userId()} keyed>
              {(_userId) => (
                <NotFoundBoundary home={homePath} path={props.address.url().pathname}>
                  <Layout
                    title={props.org}
                    aud={props.aud}
                    sections={shown().sections}
                    holds={shown().holds}
                    controlMine={shown().controlMine}
                    transport={transport}
                    address={props.address}
                    signOut={keeper.signOut}
                    routes={sections}
                  />
                </NotFoundBoundary>
              )}
            </Show>
          )}
        </Show>
      </Show>
    </Show>
  );
}

function failure(state: SessionState | null): string | null {
  return state?.status === "failed" || state?.status === "unreachable"
    ? `The session could not be renewed: ${state.reason}.`
    : null;
}
