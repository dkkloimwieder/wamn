import { createEffect, createSignal } from "solid-js";
import { createForm } from "@wfe/form";
import { FormView } from "@wfe/generator";
import type { Outcome } from "@wamn/web-runtime";
import { errorMessage, value } from "./outcome";
import { createLoad, createWrite } from "./records";
import type { ScreenProps } from "./shell";

export function withRefusalMessage<T>(result: Outcome<T>): Outcome<T> {
  if (result.status === "refused") {
    const envelope = result.detail;
    const detail = envelope && typeof envelope === "object" && "detail" in envelope && envelope.detail;
    if (detail && typeof detail === "object" && "message" in detail && typeof detail.message === "string")
      throw new Error(detail.message);
  }
  return result;
}

export function scope(screen: ScreenProps) {
  return { project: screen.params.project!, env: screen.params.env! };
}

export function createRows<T>(read: () => Promise<readonly T[]>) {
  const load = createLoad();
  const [rows, setRows] = createSignal<readonly T[]>();
  let generation = 0;
  async function refresh() {
    const current = ++generation;
    load.setTrouble(undefined);
    try {
      const result = await read();
      if (load.active() && current === generation) setRows(result);
    } catch (error) {
      if (load.active() && current === generation) {
        setRows(undefined);
        load.setTrouble(errorMessage(error));
      }
    }
  }
  createEffect(
    () => read,
    () => load.run(refresh),
  );
  return { rows, refresh, trouble: load.trouble, ...createWrite(load, refresh) };
}

export function SingleFieldForm(props: {
  id: string;
  label: string;
  submit: string;
  choices?: () => { value: string; label: string }[];
  invoke: (input: string) => Promise<Outcome<unknown>>;
  refresh: () => Promise<void>;
}) {
  const defaults = { input: "" };
  const [values, setValues] = createSignal(defaults);
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: setValues,
    validate: ({ input }) => (input.trim() ? {} : { form: `${props.label} is required.` }),
    onSubmit: async ({ input }, context) => {
      try {
        value(await props.invoke(input));
        if (!context.signal.aborted) {
          setValues(defaults);
          await props.refresh();
        }
        return { ok: true };
      } catch (error) {
        return { ok: false, errors: { form: errorMessage(error) } };
      }
    },
  });
  const submit = { id: "submit", label: props.submit };
  return props.choices ? (
    <FormView
      description={
        {
          id: props.id,
          fields: [{ field: "input", label: props.label, control: "select" }],
          submit,
        } as const
      }
      bindings={{ form, choices: { input: props.choices } }}
    />
  ) : (
    <FormView
      description={
        {
          id: props.id,
          fields: [{ field: "input", label: props.label, control: "text" }],
          submit,
        } as const
      }
      bindings={{ form }}
    />
  );
}
