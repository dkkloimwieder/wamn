import { createSignal, For, Show, untrack } from "solid-js";
import { FieldError } from "@wfe/components/fields";
import {
  envRoutes,
  project,
  type EnvListResultEnvs,
  type EnvStatusResult,
  type ProjectListResultProjects,
} from "./control-client";
import { RecordLink } from "./page";
import { value } from "./outcome";
import { createLoad } from "./records";
import { EnvironmentTiles } from "./status-tiles";
import type { ScreenProps } from "./shell";
import { envSegment } from "./address";

export function ControlHome(props: ScreenProps) {
  const [projects, setProjects] = createSignal<readonly ProjectListResultProjects[]>(
    untrack(() =>
      props.controlMine?.org_admin
        ? []
        : (props.controlMine?.projects
            .filter((entry) => entry.admin_envs.length > 0)
            .map((entry) => ({ name: entry.project, active: true })) ?? []),
    ),
  );
  const { trouble, run } = createLoad();
  if (untrack(() => props.controlMine?.org_admin))
    run(async (current) => {
      const result = value(await project.list(props.transport, [{}]));
      if (current()) setProjects(result.projects);
    });
  return (
    <>
      <Show when={trouble()}>{(message) => <FieldError role="alert">{message()}</FieldError>}</Show>
      <For each={projects()}>
        {(entry) => (
          <section aria-label={entry.name}>
            <h2>{entry.name}</h2>
            <Show when={entry.active}>
              <ProjectStatus screen={props} project={entry.name} />
            </Show>
          </section>
        )}
      </For>
    </>
  );
}

function ProjectStatus(props: { screen: ScreenProps; project: string }) {
  const [envs, setEnvs] = createSignal<readonly EnvListResultEnvs[]>([]);
  const { trouble, run } = createLoad();
  run(async (current) => {
    const result = await envRoutes.list(props.screen.transport, [{ project: props.project }]);
    if (current())
      setEnvs(
        value(result).envs.filter((entry) =>
          props.screen.holds(envRoutes.status.route.operation, props.project, entry.name),
        ),
      );
  });
  return (
    <>
      <Show when={trouble()}>{(message) => <FieldError role="alert">{message()}</FieldError>}</Show>
      <For each={envs()}>{(entry) => <EnvironmentStatus {...props} env={entry.name} />}</For>
    </>
  );
}

export function EnvironmentStatus(props: { screen: ScreenProps; project: string; env: string }) {
  const [status, setStatus] = createSignal<EnvStatusResult>();
  const { trouble, run } = createLoad();
  run(async (current) => {
    const result = await envRoutes.status(props.screen.transport, [{ project: props.project, env: props.env }]);
    if (current()) setStatus(value(result));
  });
  return (
    <section aria-label={props.env}>
      <h3>
        <RecordLink
          screen={props.screen}
          path={`projects/${encodeURIComponent(props.project)}/${envSegment(props.env)}`}
        >
          {props.env}
        </RecordLink>
      </h3>
      <EnvironmentTiles status={status()} error={trouble()} />
    </section>
  );
}
