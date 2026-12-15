import { createSignal, Show, untrack } from "solid-js";
import { Button } from "@wfe/components/fields";
import type { Input } from "./client";
import { issuePath, lookupColor, memberName, readIssues, type Issue, type Screen } from "./data";
import { DateFields, dateFields, MarkdownEditor, Picker, RemotePicker, Text, type Choice, type Dates } from "./fields";

type Draft = Dates & {
  title: string;
  type_id?: number;
  priority_id?: number;
  description: string;
  acceptance_criteria: string;
  app: string;
};
type Edits = Omit<Partial<Input<"issue.edit">>, "id" | "expected_row_version">;

function issueDraft(issue?: Issue): Draft {
  return {
    title: issue?.title ?? "",
    description: issue?.description ?? "",
    acceptance_criteria: issue?.acceptance_criteria ?? "",
    type_id: issue?.type_id,
    priority_id: issue?.priority_id,
    app: issue?.app ?? "",
    ...Object.fromEntries(dateFields.map(([field]) => [field, issue?.[field] ?? null])),
  };
}

export function choices(
  group: "type" | "priority" | "status",
  rows: readonly { id: number; code: string; name: string }[],
) {
  return rows.map((row) => ({ id: String(row.id), label: row.name, color: lookupColor(group, row.code) }));
}

export function assignees(screen: Screen): Choice[] {
  const users = screen.lookups.members();
  return users
    .filter((user) => user.active && user.type === "user")
    .map((user) => ({ id: user.id, label: memberName(users, user.id) }));
}

export function IssuePicker(props: {
  screen: Screen;
  label: string;
  exclude?: string;
  selected?: Choice;
  set: (choice: Choice | undefined) => void;
}) {
  return (
    <RemotePicker
      label={props.label}
      selected={props.selected}
      search={async (search) => {
        const result = await readIssues(props.screen.client, {
          include_closed: true,
          limit: 25,
          ...(search ? { search } : {}),
        });
        if (result.status !== "completed") return [];
        return result.value.rows
          .filter((row) => row.id !== props.exclude)
          .map((row) => ({ id: row.id, label: `${row.number} ${row.title}` }));
      }}
      set={props.set}
    />
  );
}

function FormFields(props: {
  screen: Screen;
  draft: Draft;
  change: <K extends keyof Draft>(field: K, value: Draft[K]) => void;
}) {
  const { types, priorities } = props.screen.lookups;
  return (
    <>
      <Text label="Title" value={props.draft.title} set={(value) => props.change("title", value)} required />
      <Picker
        label="Type"
        choices={choices("type", types())}
        id={props.draft.type_id?.toString() ?? null}
        set={(id) => props.change("type_id", id ? Number(id) : undefined)}
      />
      <Picker
        label="Priority"
        choices={choices("priority", priorities())}
        id={props.draft.priority_id?.toString() ?? null}
        set={(id) => props.change("priority_id", id ? Number(id) : undefined)}
      />
      <Text label="Application" value={props.draft.app} set={(value) => props.change("app", value)} />
      <MarkdownEditor
        label="Description"
        value={props.draft.description}
        set={(value) => props.change("description", value)}
      />
      <MarkdownEditor
        label="Acceptance criteria"
        value={props.draft.acceptance_criteria}
        set={(value) => props.change("acceptance_criteria", value)}
      />
      <DateFields values={props.draft} set={props.change} />
    </>
  );
}

export function EditIssueForm(props: { screen: Screen; issue: Issue; pending: boolean; save: (edits: Edits) => void }) {
  const initial = untrack(() => issueDraft(props.issue));
  const [draft, setDraft] = createSignal(initial);
  const change = <K extends keyof Draft>(field: K, value: Draft[K]) =>
    setDraft((previous) => ({ ...previous, [field]: value }));
  const valid = () => draft().title.trim() && draft().type_id != null && draft().priority_id != null;
  function save(event: SubmitEvent) {
    event.preventDefault();
    if (props.pending || !valid()) return;
    const changed = Object.fromEntries(
      Object.entries(draft()).filter(([field, value]) => value !== initial[field as keyof Draft]),
    ) as Edits;
    if (changed.app === "") changed.app = null;
    props.save(changed);
  }
  return (
    <form class="tracker-form" onSubmit={save}>
      <fieldset class="tracker-form" disabled={props.pending}>
        <FormFields screen={props.screen} draft={draft()} change={change} />
      </fieldset>
      <Button type="submit" disabled={props.pending || !valid()}>
        Save issue
      </Button>
    </form>
  );
}

export function NewIssue(props: { screen: Screen }) {
  const { screen } = props;
  const submission = screen.client.submission();
  const [draft, setDraft] = createSignal(issueDraft());
  const [assignee, setAssignee] = createSignal<string | null>(null);
  const parentId = screen.search.get("parent");
  const [parent, setParent] = createSignal<Choice | undefined>(
    parentId ? { id: parentId, label: screen.search.get("parent_number") || parentId } : undefined,
  );
  const [pending, setPending] = createSignal(false);
  const change = <K extends keyof Draft>(field: K, value: Draft[K]) =>
    setDraft((previous) => ({ ...previous, [field]: value }));
  async function save(event: SubmitEvent) {
    event.preventDefault();
    const { type_id, priority_id, app, title, description, acceptance_criteria } = draft();
    if (pending() || type_id == null || !title.trim()) return;
    setPending(true);
    try {
      const result = await submission.call("issue.open", {
        title,
        description,
        acceptance_criteria,
        ...Object.fromEntries(
          dateFields.flatMap(([field]) => {
            const date = draft()[field];
            return date ? [[field, date]] : [];
          }),
        ),
        type_id,
        priority_id,
        app: app || undefined,
        assignee_id: assignee() ?? undefined,
        parent_id: parent()?.id,
      });
      if (result.status === "completed")
        screen.open(screen.client.holds("issue.get") ? issuePath(result.value.id) : "issues");
    } finally {
      setPending(false);
    }
  }
  return (
    <section class="tracker-screen">
      <form class="tracker-form" onSubmit={(event) => void save(event)}>
        <FormFields screen={screen} draft={draft()} change={change} />
        <Show when={screen.client.holds("user.lookup")}>
          <Picker label="Assignee" choices={assignees(screen)} id={assignee()} set={setAssignee} />
        </Show>
        <Show
          when={screen.client.holds("issue.list")}
          fallback={<Show when={parent()}>{(choice) => <p>Parent {choice().label}</p>}</Show>}
        >
          <IssuePicker screen={screen} label="Parent issue" selected={parent()} set={setParent} />
        </Show>
        <Button type="submit" disabled={pending() || !draft().title.trim() || draft().type_id == null}>
          Create issue
        </Button>
      </form>
    </section>
  );
}
