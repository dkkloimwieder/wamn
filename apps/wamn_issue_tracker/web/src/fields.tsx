import { createSignal, createUniqueId, For, Show } from "solid-js";
import { DateTimePicker } from "@wfe/components";
import { Combobox } from "@wfe/components/combobox";
import { Button, Input as TextInput, Textarea } from "@wfe/components/fields";
import { MarkdownView } from "@wfe/components/markdown";
import type { JSX } from "@solidjs/web";
import type { Client, Operation } from "./client";

export function Action(props: {
  client: Client;
  operation: Operation | "file.put";
  onClick: JSX.EventHandler<HTMLButtonElement, MouseEvent>;
  disabled?: boolean;
  label?: string;
  children: JSX.Element;
}) {
  return (
    <Show when={props.client.holds(props.operation)}>
      <Button type="button" disabled={props.disabled} aria-label={props.label} onClick={props.onClick}>
        {props.children}
      </Button>
    </Show>
  );
}

export function Text(props: { label: string; value: string; set: (value: string) => void; required?: boolean }) {
  const id = createUniqueId();
  return (
    <label for={id}>
      {props.label}
      <TextInput
        id={id}
        value={props.value}
        required={props.required}
        onInput={(e) => props.set(e.currentTarget.value)}
      />
    </label>
  );
}

export function MarkdownEditor(props: {
  label: string;
  value: string;
  set: (value: string) => void;
  required?: boolean;
}) {
  const id = createUniqueId();
  return (
    <label for={id}>
      {props.label}
      <Textarea
        id={id}
        rows={6}
        value={props.value}
        required={props.required}
        onInput={(e) => props.set(e.currentTarget.value)}
      />
    </label>
  );
}

export function Markdown(props: { value: string }) {
  return <MarkdownView value={props.value} />;
}

export function IssueDate(props: { value?: string | null; timeZone?: string }) {
  const date = () => (props.value ? new Date(props.value) : undefined);
  const formatter = () =>
    new Intl.DateTimeFormat(undefined, {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
      timeZoneName: "short",
      timeZone: props.timeZone,
    });
  return (
    <Show when={date()}>
      {(instant) => <time datetime={instant().toISOString()}>{formatter().format(instant())}</time>}
    </Show>
  );
}

export const dateFields = [
  ["scheduled_start_at", "Scheduled start"],
  ["scheduled_end_at", "Scheduled end"],
  ["actual_start_at", "Actual start"],
  ["actual_end_at", "Actual end"],
] as const;
export type Dates = { [Field in (typeof dateFields)[number][0]]?: string | null };

export function DateFields(props: { values: Dates; set: (field: keyof Dates, value: string | null) => void }) {
  return (
    <For each={dateFields}>
      {([field, label]) => {
        const pickerValue = () => {
          const stored = props.values[field];
          return stored ? new Date(stored).toISOString() : undefined;
        };
        return (
          <DateTimePicker
            label={label}
            value={pickerValue()}
            timeZone="browser"
            onValueChange={(value) => props.set(field, value ? new Date(value).toISOString() : null)}
          />
        );
      }}
    </For>
  );
}

export type Choice = { id: string; label: string; color?: string };
export function Picker(props: {
  label: string;
  choices: readonly Choice[];
  id: string | null;
  set: (id: string | null) => void;
  search?: (query: string) => void;
}) {
  return (
    <Combobox<Choice>
      options={[...props.choices]}
      optionValue="id"
      optionTextValue="label"
      optionLabel="label"
      value={props.choices.find((choice) => choice.id === props.id) ?? null}
      onValueChange={(choice) => props.set(Array.isArray(choice) ? null : (choice?.id ?? null))}
      onInputChange={props.search}
      defaultFilter={props.search ? () => true : "contains"}
      itemComponent={(item) => (
        <Combobox.Item item={item.item}>
          <Combobox.ItemLabel>
            <span style={{ color: item.item.rawValue.color }}>{item.item.rawValue.label}</span>
          </Combobox.ItemLabel>
        </Combobox.Item>
      )}
    >
      <Combobox.Label>{props.label}</Combobox.Label>
      <Combobox.Control<Choice>>
        <Combobox.Input />
        <Combobox.Trigger aria-label={`Show ${props.label.toLowerCase()} choices`}>
          <Combobox.Icon />
        </Combobox.Trigger>
      </Combobox.Control>
      <Combobox.Portal>
        <Combobox.Content>
          <Combobox.Listbox />
        </Combobox.Content>
      </Combobox.Portal>
      <Show when={props.id}>
        <Button type="button" aria-label={`Clear ${props.label.toLowerCase()}`} onClick={() => props.set(null)}>
          Clear
        </Button>
      </Show>
    </Combobox>
  );
}

export function RemotePicker(props: {
  label: string;
  search: (query: string) => Promise<readonly Choice[]>;
  selected?: Choice;
  set: (choice: Choice | undefined) => void;
}) {
  const [options, setOptions] = createSignal<readonly Choice[]>([]);
  let request = 0;
  const search = async (query: string) => {
    const current = ++request;
    const results = await props.search(query);
    if (current === request) setOptions(results);
  };
  void search("");
  return (
    <>
      <Picker
        label={props.label}
        search={(query) => void search(query)}
        choices={
          props.selected && !options().some((item) => item.id === props.selected?.id)
            ? [props.selected, ...options()]
            : options()
        }
        id={props.selected?.id ?? null}
        set={(id) => {
          const choice =
            options().find((item) => item.id === id) ?? (props.selected?.id === id ? props.selected : undefined);
          props.set(choice);
        }}
      />
    </>
  );
}
