import { createSignal, Show, untrack } from "solid-js";
import { FieldError } from "@wfe/components/fields";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import { controlFields, envRoutes, listAdministeredProjects, member } from "./control-client";
import { Page } from "./page";
import { errorMessage, value } from "./outcome";
import { createLoad } from "./records";
import type { ScreenProps } from "./shell";

export function GrantMembership(props: ScreenProps & { returnTo: string }) {
  const defaults = untrack(() => ({
    principal_id: props.params.principal ?? "",
    project: props.params.project ?? "",
    env: props.params.env ?? "",
  }));
  const [values, setValues] = createSignal(defaults);
  const [projects, setProjects] = createSignal<readonly { name: string; envs: readonly string[] }[]>([]);
  const [loaded, setLoaded] = createSignal(false);
  const { trouble, run } = createLoad();
  run(async (current) => {
    const names = props.params.project
      ? [props.params.project]
      : (await listAdministeredProjects(props.transport)).projects.map((entry) => entry.name);
    const choices = await Promise.all(
      names.map(async (name) => ({
        name,
        envs: value(await envRoutes.list(props.transport, [{ project: name }])).envs.map((env) => env.name),
      })),
    );
    if (current()) {
      setProjects(choices);
      setLoaded(true);
    }
  });
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: (next) => setValues(next.project === values().project ? next : { ...next, env: "" }),
    validate: (snapshot) =>
      snapshot.principal_id.trim() && snapshot.project && snapshot.env
        ? {}
        : { form: "Enter a user ID and select a project and an environment." },
    onSubmit: async (snapshot, context) => {
      try {
        value(await member.grant(props.transport, [snapshot]));
        if (!context.signal.aborted) props.open(props.returnTo);
        return { ok: true };
      } catch (error) {
        return { ok: false, errors: { form: errorMessage(error) } };
      }
    },
  });
  return (
    <Page title="Grant membership">
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={loaded()}>
        <FormView
          description={
            {
              id: "grant-membership",
              fields: [
                ...(!props.params.principal
                  ? [
                      {
                        field: "principal_id",
                        label: controlFields.grantMember.principal_id.title,
                        control: "text",
                      } as const,
                    ]
                  : []),
                ...(!props.params.project
                  ? [{ field: "project", label: controlFields.grantMember.project.title, control: "select" } as const]
                  : []),
                ...(!props.params.env
                  ? [{ field: "env", label: controlFields.grantMember.env.title, control: "select" } as const]
                  : []),
              ],
              submit: { id: "grant", label: "Grant membership" },
              actions: [{ id: "cancel", label: "Cancel", variant: "ghost" }],
            } as const satisfies FormDescription<typeof defaults>
          }
          bindings={{
            form,
            choices: {
              project: () => projects().map((entry) => ({ value: entry.name, label: entry.name })),
              env: () =>
                (projects().find((entry) => entry.name === form.values.project)?.envs ?? []).map((env) => ({
                  value: env,
                  label: env,
                })),
            },
            actions: { cancel: { run: () => props.open(props.returnTo) } },
          }}
        />
      </Show>
    </Page>
  );
}
