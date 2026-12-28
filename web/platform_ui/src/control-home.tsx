import { createSignal, For, Show, untrack } from "solid-js";
import { FieldError } from "@wfe/components/fields";
import { envRoutes, project, type EnvListResultEnvs, type EnvStatusResult } from "./control-client";
import { RecordLink } from "./page";
import { value } from "./outcome";
import { createLoad } from "./records";
import { EnvironmentTiles } from "./status-tiles";
import type { ScreenProps } from "./shell";
import { envSegment } from "./address";

export function ControlHome(props: ScreenProps) {
  const [projects, setProjects] = createSignal<string[]>(
    untrack(() =>
      props.controlMine?.org_admin
        ? []
        : (props.controlMine?.projects.filter((entry) => entry.admin_envs.length > 0).map((entry) => entry.project) ??
          []),
    ),
  );
  const { trouble, run } = createLoad();
  if (untrack(() => props.controlMine?.org_admin))
    run(async (current) => {
      const names = value(await project.list(props.transport, [{}])).projects.map((entry) => entry.name);
      if (current()) setProjects(names);
    });
  return (
    <>
      <Show when={trouble()}>{(message) => <FieldError role="alert">{message()}</FieldError>}</Show>
      <For each={projects()}>{(name) => <ProjectStatus screen={props} project={name} />}</For>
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
    <section aria-label={props.project}>
      <h2>{props.project}</h2>
      <Show when={trouble()}>{(message) => <FieldError role="alert">{message()}</FieldError>}</Show>
      <For each={envs()}>{(entry) => <EnvironmentStatus {...props} env={entry.name} />}</For>
    </section>
  );
}

function EnvironmentStatus(props: { screen: ScreenProps; project: string; env: string }) {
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
