import { createEffect, createMemo, createSignal, createUniqueId, For, Show } from "solid-js";
import { Tabs } from "@wfe/components";
import { TableDetailRow, TableDetailToggle } from "@wfe/components/table";
import { Button } from "@wfe/components/fields";
import type { Client, Input, ReadOptions, Result } from "./client";
import {
  documentPath,
  issuePage,
  issuePath,
  lookupColor,
  memberName,
  pages,
  readIssues,
  type Filters,
  type Issue,
  type IssueRow,
  type Screen,
} from "./data";
import { Action, dateFields, IssueDate, Markdown, MarkdownEditor, Picker, RemotePicker, type Choice } from "./fields";
import { assignees, choices, EditIssueForm, IssuePicker } from "./issue-form";
import { IssueFiles } from "./files";
import { IssueBadges, IssueLink, LoadMore } from "./work";

const tabs = ["Description", "Acceptance", "Children", "Dependencies", "Documents", "Files", "Comments"] as const;
const edits = [
  ["Edit", "issue.edit"],
  ["Status", "issue.status_change"],
  ["Assign", "issue.edit"],
  ["Set parent", "issue.edit"],
] as const;
type Edit = (typeof edits)[number][0];
type Changes = Partial<Input<"issue.edit">>;
type EditOperation = (typeof edits)[number][1];
type Conflict = { current: Issue; operation: EditOperation; retry: (current: Issue) => Promise<void> };

export function IssueDetail(props: { screen: Screen; id: string }) {
  const { screen } = props;
  const [issue, setIssue] = createSignal<Issue>();
  screen.lookups.follow("issue.get");
  function saveIssue(row: Issue) {
    setIssue((previous) => (previous && previous.row_version > row.row_version ? previous : row));
  }
  const page = pages(
    () => props.id,
    async (id, _, options) => {
      const result = await screen.client.call("issue.get", { id }, options);
      if (result.status === "completed") return { rows: [result.value] };
    },
    (rows) => saveIssue(rows[0]!),
  );
  screen.client.follow("issue.get", page.reload);
  return <Show when={issue()}>{(row) => <IssueContent screen={screen} issue={row()} saveIssue={saveIssue} />}</Show>;
}

function IssueValues(props: { screen: Screen; issue: Issue }) {
  const { lookups } = props.screen;
  const status = () => lookups.statuses().find((row) => row.id === props.issue.status_id);
  const type = () => lookups.types().find((row) => row.id === props.issue.type_id);
  const priority = () => lookups.priorities().find((row) => row.id === props.issue.priority_id);
  return (
    <dl class="tracker-record">
      <dt>Title</dt>
      <dd>{props.issue.title}</dd>
      <dt>Type</dt>
      <dd style={{ color: type() && lookupColor("type", type()!.code) }}>{type()?.name ?? props.issue.type_id}</dd>
      <dt>Status</dt>
      <dd style={{ color: status() && lookupColor("status", status()!.code) }}>
        {status()?.name ?? props.issue.status_id}
      </dd>
      <dt>Priority</dt>
      <dd style={{ color: priority() && lookupColor("priority", priority()!.code) }}>
        {priority()?.name ?? props.issue.priority_id}
      </dd>
      <dt>Assignee</dt>
      <dd>{memberName(lookups.members(), props.issue.assignee_id)}</dd>
      <Show when={props.issue.app}>
        <dt>Application</dt>
        <dd>{props.issue.app}</dd>
      </Show>
      <For each={dateFields}>
        {([field, label]) => (
          <Show when={props.issue[field]}>
            <dt>{type()?.code === "milestone" && field === "scheduled_end_at" ? "Target" : label}</dt>
            <dd>
              <IssueDate value={props.issue[field]} />
            </dd>
          </Show>
        )}
      </For>
    </dl>
  );
}

function IssueContent(props: { screen: Screen; issue: Issue; saveIssue: (issue: Issue) => void }) {
  const { screen } = props;
  const { client, lookups } = screen;
  const submission = client.submission();
  const issueId = props.issue.id;
  let opened = props.issue;
  const [panel, setPanel] = createSignal<Edit>();
  const [status, setStatus] = createSignal<string | null>(null);
  const [assignee, setAssignee] = createSignal<string | null>(null);
  const [parent, setParent] = createSignal<Choice>();
  const [pending, setPending] = createSignal(false);
  const [conflict, setConflict] = createSignal<Conflict>();
  const [updated, setUpdated] = createSignal(0);
  const [tab, setTab] = createSignal<string>("Description");
  const ancestors = pages(
    () => ({ id: issueId, revision: updated(), allowed: client.holds("issue.ancestors") }),
    async ({ id, allowed }, _, options) => {
      if (!allowed) return;
      const reply = await client.call("issue.ancestors", { id }, options);
      if (reply.status === "completed") return { rows: reply.value.rows };
    },
  );
  client.follow("issue.ancestors", ancestors.reload);
  const children = () => client.holds("issue.list");
  const milestone = () => lookups.types().some((type) => type.id === props.issue.type_id && type.code === "milestone");
  const closed = () => lookups.statuses().some((status) => status.id === props.issue.status_id && status.closed);

  function show(edit: Edit) {
    submission.reset();
    opened = props.issue;
    setStatus(String(opened.status_id));
    setAssignee(props.issue.assignee_id ?? null);
    const last = ancestors.rows().at(-1);
    setParent(
      props.issue.parent_id
        ? { id: props.issue.parent_id, label: last ? `${last.number} ${last.title}` : props.issue.parent_id }
        : undefined,
    );
    setPanel(edit);
  }

  async function change(
    operation: EditOperation,
    request: (current: Issue) => ReturnType<typeof submission.call<"issue.edit">>,
    current = panel() ? opened : props.issue,
  ) {
    if (pending()) return;
    setPending(true);
    try {
      const outcome = await request(current);
      if (outcome.status === "completed") {
        const latest = await client.call("issue.get", { id: current.id });
        if (latest.status === "completed") props.saveIssue(latest.value);
        setConflict(undefined);
        setPanel(undefined);
        setUpdated((revision) => revision + 1);
      } else if (outcome.status === "refused" && outcome.code === "stale_revision") {
        const latest = await client.call("issue.get", { id: current.id });
        if (latest.status === "completed" && client.holds(operation))
          setConflict({ current: latest.value, operation, retry: (next) => change(operation, request, next) });
      }
    } finally {
      setPending(false);
    }
  }
  const edit = (fields: Changes) =>
    change("issue.edit", (current) =>
      submission.call("issue.edit", { ...fields, id: current.id, expected_row_version: current.row_version }),
    );
  const canEdit = () => (panel() === "Status" ? client.holds("issue.status_change") : client.holds("issue.edit"));
  createEffect(
    () => Boolean(panel()) && !canEdit(),
    (lost) => {
      if (lost) {
        submission.reset();
        setPanel(undefined);
      }
    },
  );
  createEffect(
    () => {
      const stale = conflict();
      return stale && !client.holds(stale.operation);
    },
    (lost) => {
      if (lost) setConflict(undefined);
    },
  );
  const blocked = () => pending() || Boolean(conflict());
  const editing = () => blocked() || Boolean(panel());

  return (
    <section class="tracker-screen">
      <Show when={ancestors.rows().length > 0}>
        <nav aria-label="Parent issues">
          <ol class="tracker-path">
            <For each={ancestors.rows()} keyed={(ancestor) => ancestor.id}>
              {(ancestor) => (
                <li>
                  <IssueLink screen={screen} row={ancestor()} />
                </li>
              )}
            </For>
          </ol>
        </nav>
      </Show>
      <h2>
        {props.issue.number} {props.issue.title}
      </h2>
      <IssueValues screen={screen} issue={props.issue} />
      <Show when={children()}>
        <ChildCounts screen={screen} issue={props.issue} closed={closed()} revision={updated()} />
      </Show>
      <Show when={milestone() && client.holds("issue.blocker_summary")}>
        <BlockerSummary screen={screen} id={issueId} revision={updated()} />
      </Show>
      <div class="tracker-actions">
        <For each={edits}>
          {([label, operation]) => (
            <Show when={(label !== "Assign" || client.holds("user.lookup")) && (label !== "Set parent" || children())}>
              <Action client={client} operation={operation} disabled={editing()} onClick={() => show(label)}>
                {label}
              </Action>
            </Show>
          )}
        </For>
        <Show when={screen.userId()}>
          {(user) => (
            <Action
              client={client}
              operation="issue.edit"
              disabled={editing() || props.issue.assignee_id === user()}
              onClick={() => void edit({ assignee_id: user() })}
            >
              Assign to me
            </Action>
          )}
        </Show>
        <Show when={children() && client.holds("issue.add_dependency")}>
          <Button type="button" onClick={() => setTab("Dependencies")}>
            Add blocker
          </Button>
        </Show>
        <Show when={client.holds("document.query") && client.holds("issue.link_document")}>
          <Button type="button" onClick={() => setTab("Documents")}>
            Link document
          </Button>
        </Show>
        <Show when={client.holds("issue_comment.create")}>
          <Button type="button" onClick={() => setTab("Comments")}>
            Comment
          </Button>
        </Show>
      </div>
      <Show when={panel() && canEdit()}>
        <div class="tracker-editor">
          <Show when={panel() === "Edit"}>
            <EditIssueForm screen={screen} issue={opened} pending={blocked()} save={(fields) => void edit(fields)} />
          </Show>
          <Show when={panel() === "Status"}>
            <Picker label="Status" choices={choices("status", lookups.statuses())} id={status()} set={setStatus} />
            <Action
              client={client}
              operation="issue.status_change"
              disabled={blocked() || !status()}
              onClick={() => {
                const status_id = Number(status());
                void change("issue.status_change", (current) =>
                  submission.call("issue.status_change", {
                    id: current.id,
                    expected_row_version: current.row_version,
                    status_id,
                  }),
                );
              }}
            >
              Save status
            </Action>
          </Show>
          <Show when={panel() === "Assign"}>
            <Picker label="Assignee" choices={assignees(screen)} id={assignee()} set={setAssignee} />
            <Action
              client={client}
              operation="issue.edit"
              disabled={blocked()}
              onClick={() => void edit({ assignee_id: assignee() })}
            >
              Save assignee
            </Action>
          </Show>
          <Show when={panel() === "Set parent"}>
            <IssuePicker screen={screen} label="Parent issue" exclude={issueId} selected={parent()} set={setParent} />
            <Action
              client={client}
              operation="issue.edit"
              disabled={blocked()}
              onClick={() => void edit({ parent_id: parent()?.id ?? null })}
            >
              Save parent
            </Action>
          </Show>
          <Button
            type="button"
            disabled={blocked()}
            onClick={() => {
              submission.reset();
              setPanel(undefined);
            }}
          >
            Cancel edit
          </Button>
        </div>
      </Show>
      <Show when={conflict()} keyed>
        {(stale) => (
          <section class="tracker-editor" aria-label="Current server values">
            <h3>Current server values</h3>
            <IssueValues screen={screen} issue={stale.current} />
            <Show when={stale.current.parent_id}>
              <p>
                Parent <a href={screen.href(issuePath(stale.current.parent_id!))}>{stale.current.parent_id}</a>
              </p>
            </Show>
            <h4>Description</h4>
            <Markdown value={stale.current.description} />
            <h4>Acceptance criteria</h4>
            <Markdown value={stale.current.acceptance_criteria} />
            <div class="tracker-actions">
              <Button
                type="button"
                disabled={pending()}
                onClick={() => {
                  props.saveIssue(stale.current);
                  setConflict(undefined);
                  setPanel(undefined);
                  setUpdated((revision) => revision + 1);
                }}
              >
                Reload
              </Button>
              <Show when={client.holds(stale.operation)}>
                <Button type="button" disabled={pending()} onClick={() => void stale.retry(stale.current)}>
                  Reapply
                </Button>
              </Show>
            </div>
          </section>
        )}
      </Show>
      <Tabs value={tab()} onValueChange={setTab}>
        <Tabs.List aria-label="Issue details">
          <For each={tabs}>{(label) => <Tabs.Trigger value={label}>{label}</Tabs.Trigger>}</For>
        </Tabs.List>
        <Tabs.Content value="Description">
          <Markdown value={props.issue.description} />
        </Tabs.Content>
        <Tabs.Content value="Acceptance">
          <Markdown value={props.issue.acceptance_criteria} />
        </Tabs.Content>
        <Tabs.Content value="Children">
          <Show when={client.holds("issue.open")}>
            <a
              href={screen.href(
                `issues/new?${new URLSearchParams({ parent: props.issue.id, parent_number: props.issue.number })}`,
              )}
            >
              New child issue
            </a>
          </Show>
          <Show when={children()}>
            <Children screen={screen} id={issueId} />
          </Show>
        </Tabs.Content>
        <Tabs.Content value="Dependencies">
          <Dependencies screen={screen} id={issueId} onChange={() => setUpdated((revision) => revision + 1)} />
        </Tabs.Content>
        <Tabs.Content value="Documents">
          <IssueDocuments screen={screen} id={issueId} />
        </Tabs.Content>
        <Tabs.Content value="Files">
          <IssueFiles screen={screen} id={issueId} />
        </Tabs.Content>
        <Tabs.Content value="Comments">
          <IssueComments screen={screen} id={issueId} />
        </Tabs.Content>
      </Tabs>
    </section>
  );
}

function ChildCounts(props: { screen: Screen; issue: Issue; closed: boolean; revision: number }) {
  const { client } = props.screen;
  const page = pages(
    () => props.revision,
    async (_revision, _cursor, options) => {
      const issue = props.issue;
      let cursor: string | undefined;
      do {
        const result = await readIssues(
          client,
          {
            search: issue.number,
            include_closed: true,
            limit: 50,
            ...(cursor ? { after_cursor: cursor } : {}),
          },
          options,
        );
        if (options.signal.aborted || (options.background && document.hidden) || result.status !== "completed") return;
        const rows: IssueRow[] = result.value.rows;
        const found = rows.find((row) => row.id === issue.id);
        if (found) return { rows: [found] };
        cursor = rows.length === 50 ? rows.at(-1)?.cursor : undefined;
      } while (cursor);
      return { rows: [] as IssueRow[] };
    },
  );
  client.follow("issue.list", page.reload);
  return (
    <Show when={page.rows()[0]}>
      {(row) => (
        <>
          <p>
            Children: {row().open_child_count} open, {row().done_child_count} done, {row().cancelled_child_count}{" "}
            cancelled
          </p>
          <Show when={props.closed && Number(row().open_child_count) > 0}>
            <p>This closed issue has open children.</p>
          </Show>
        </>
      )}
    </Show>
  );
}

function Children(props: { screen: Screen; id: string }) {
  const page = issuePage(props.screen.client, () => ({ parent_id: props.id, include_closed: true }));
  return (
    <>
      <div class="tracker-table">
        <table>
          <thead>
            <tr>
              <th>Child issue</th>
              <th>Type, status and priority</th>
            </tr>
          </thead>
          <tbody>
            <For each={page.rows()} keyed={(row) => row.id}>
              {(row) => <ChildRow screen={props.screen} row={row()} />}
            </For>
          </tbody>
        </table>
      </div>
      <LoadMore page={page} />
    </>
  );
}

function ChildRow(props: { screen: Screen; row: IssueRow }) {
  const id = props.row.id;
  const [expanded, setExpanded] = createSignal(false);
  const content = createUniqueId();
  let toggle: HTMLButtonElement | undefined;
  return (
    <>
      <tr>
        <td>
          <Show
            when={
              Number(props.row.open_child_count) +
                Number(props.row.done_child_count) +
                Number(props.row.cancelled_child_count) >
              0
            }
          >
            <TableDetailToggle
              rowId={props.row.id}
              contentId={content}
              expanded={expanded()}
              onExpandedChange={setExpanded}
              label={`Children of ${props.row.number}`}
              ref={(node) => {
                toggle = node;
              }}
            />
          </Show>
          <IssueLink screen={props.screen} row={props.row} children={`${props.row.number} ${props.row.title}`} />
        </td>
        <td>
          <IssueBadges row={props.row} />
        </td>
      </tr>
      <TableDetailRow
        id={content}
        rowId={props.row.id}
        expanded={expanded()}
        columnSpan={2}
        restoreFocus={() => toggle}
      >
        <Children screen={props.screen} id={id} />
      </TableDetailRow>
    </>
  );
}

function BlockerSummary(props: { screen: Screen; id: string; revision: number }) {
  const page = pages(
    () => ({ issue_id: props.id, revision: props.revision }),
    async ({ issue_id }, _, options) => {
      const reply = await props.screen.client.call("issue.blocker_summary", { issue_id }, options);
      if (reply.status === "completed") return { rows: reply.value.rows };
    },
  );
  props.screen.client.follow("issue.blocker_summary", page.reload);
  return (
    <Show when={page.rows().length}>
      <h3>Milestone blockers</h3>
      <ul>
        <For each={page.rows()} keyed={(row) => `${row.type_id}/${row.status_id}`}>
          {(row) => (
            <li>
              {props.screen.lookups.types().find((item) => item.id === row().type_id)?.name ?? row().type_id},{" "}
              {props.screen.lookups.statuses().find((item) => item.id === row().status_id)?.name ?? row().status_id}:{" "}
              {row().count}
            </li>
          )}
        </For>
      </ul>
    </Show>
  );
}

function Dependencies(props: { screen: Screen; id: string; onChange: () => void }) {
  const { client } = props.screen;
  const submission = client.submission();
  const [blocker, setBlocker] = createSignal<Choice>();
  const [pending, setPending] = createSignal(false);
  const [revision, refresh] = createSignal(0);
  async function change(
    operation: "issue.add_dependency" | "issue.remove_dependency",
    blocker_id: string,
    blocked_id: string,
  ) {
    if (pending()) return;
    setPending(true);
    try {
      const outcome = await submission.call(operation, { blocker_id, blocked_id });
      if (outcome.status === "completed") {
        setBlocker(undefined);
        refresh((value) => value + 1);
        props.onChange();
      }
    } finally {
      setPending(false);
    }
  }
  return (
    <Show when={client.holds("issue.list")}>
      <Show when={client.holds("issue.add_dependency")}>
        <div class="tracker-editor">
          <IssuePicker screen={props.screen} label="Blocker" exclude={props.id} selected={blocker()} set={setBlocker} />
          <Action
            client={client}
            operation="issue.add_dependency"
            disabled={!blocker() || pending()}
            onClick={() => void change("issue.add_dependency", blocker()!.id, props.id)}
          >
            Add blocker
          </Action>
        </div>
      </Show>
      <div class="tracker-columns">
        <For each={["blocks", "blocked_by"] as const}>
          {(filter) => (
            <DependencyList
              screen={props.screen}
              id={props.id}
              filter={filter}
              revision={revision()}
              pending={pending()}
              remove={(row) =>
                filter === "blocks"
                  ? change("issue.remove_dependency", row.id, props.id)
                  : change("issue.remove_dependency", props.id, row.id)
              }
            />
          )}
        </For>
      </div>
    </Show>
  );
}

function DependencyList(props: {
  screen: Screen;
  id: string;
  filter: "blocks" | "blocked_by";
  revision: number;
  pending: boolean;
  remove: (row: IssueRow) => Promise<void>;
}) {
  const query = createMemo<Filters>(() => ({ [props.filter]: props.id, include_closed: true }));
  const page = issuePage(props.screen.client, query);
  createEffect(
    () => props.revision,
    (_, previous) => {
      if (previous !== undefined) page.reload();
    },
  );
  const url = () => new URLSearchParams({ [props.filter]: props.id, include_closed: "true" });
  const blockers = () => props.filter === "blocks";
  return (
    <section>
      <h3>{blockers() ? "Blocked by" : "Blocks"}</h3>
      <div class="tracker-actions">
        <a href={props.screen.href(`issues?${url()}`)}>View in Issues</a>{" "}
        <a href={props.screen.href(`board?${url()}`)}>View on Board</a>
      </div>
      <ul>
        <For each={page.rows()} keyed={(row) => row.id}>
          {(row) => (
            <li>
              <IssueLink screen={props.screen} row={row()} children={`${row().number} ${row().title}`} /> ·{" "}
              {row().status_name}
              <Show
                when={
                  blockers() &&
                  props.screen.lookups
                    .statuses()
                    .some((status) => status.code === row().status_code && status.completed)
                }
              >
                {" "}
                · Satisfied
              </Show>
              <Action
                client={props.screen.client}
                operation="issue.remove_dependency"
                disabled={props.pending}
                onClick={() => void props.remove(row())}
              >
                Remove dependency
              </Action>
            </li>
          )}
        </For>
      </ul>
      <LoadMore page={page} />
    </section>
  );
}

function IssueDocuments(props: { screen: Screen; id: string }) {
  const { client } = props.screen;
  const submission = client.submission();
  const [selected, setSelected] = createSignal<Choice>();
  const [pending, setPending] = createSignal(false);
  const page = pages(
    () => ({ issue_id: props.id, allowed: client.holds("issue.documents") }),
    async ({ issue_id, allowed }, cursor, options) => {
      if (!allowed) return;
      const reply = await client.call(
        "issue.documents",
        { issue_id, ...(cursor ? { after_cursor: cursor } : {}) },
        options,
      );
      if (reply.status !== "completed") return;
      const { rows } = reply.value;
      return { rows, next: rows.length === 100 ? rows.at(-1)?.cursor : undefined };
    },
  );
  client.follow("issue.documents", page.reload);
  async function change(operation: "issue.link_document" | "issue.unlink_document", document_id: string) {
    if (pending()) return;
    setPending(true);
    try {
      const reply = await submission.call(operation, { issue_id: props.id, document_id });
      if (reply.status === "completed") {
        setSelected(undefined);
        page.refresh();
      }
    } finally {
      setPending(false);
    }
  }

  return (
    <>
      <ul>
        <For each={page.rows()} keyed={(row) => row.id}>
          {(row) => (
            <li>
              <Show when={client.holds("document.get")} fallback={row().title}>
                <a href={props.screen.href(documentPath(row().id))}>{row().title}</a>
              </Show>
              <Show when={row().archived}> (archived)</Show>
              <Action
                client={client}
                operation="issue.unlink_document"
                disabled={pending()}
                onClick={() => void change("issue.unlink_document", row().id)}
              >
                Unlink
              </Action>
            </li>
          )}
        </For>
      </ul>
      <LoadMore page={page} />
      <Show when={client.holds("document.query") && client.holds("issue.link_document")}>
        <RemotePicker
          label="Document"
          selected={selected()}
          set={setSelected}
          search={async (search) => {
            const reply = await client.call("document.query", {
              filter: { archived: [false] },
              ...(search ? { search } : {}),
            });
            return reply.status === "completed"
              ? reply.value.item.map((row) => ({ id: row.id, label: row.title }))
              : [];
          }}
        />
        <Action
          client={client}
          operation="issue.link_document"
          disabled={pending() || !selected()}
          onClick={() => void change("issue.link_document", selected()!.id)}
        >
          Link document
        </Action>
      </Show>
    </>
  );
}

function IssueComments(props: { screen: Screen; id: string }) {
  const { client } = props.screen;
  const submission = client.submission();
  const [text, setText] = createSignal("");
  const [pending, setPending] = createSignal(false);
  const [edits, setEdits] = createSignal<ReadonlyMap<string, CommentEdit>>(new Map());
  const [comments, setComments] = createSignal<ReadonlyMap<string, Comment>>(new Map());
  const visibleIssue = createMemo(() => (client.holds("issue_comment.query") ? props.id : undefined));
  function remember(rows: readonly Comment[]) {
    setComments((previous) => {
      const next = new Map(previous);
      for (const row of rows) {
        const known = next.get(row.id);
        if (!known || row.row_version > known.row_version) next.set(row.id, row);
      }
      return next;
    });
  }
  async function readComments(issueId: string, cursor?: string, options?: ReadOptions) {
    const reply = await client.call(
      "issue_comment.query",
      {
        filter: { issue_id: [issueId] },
        ...(cursor ? { cursor } : {}),
      },
      options,
    );
    if (reply.status === "completed") {
      if (!options) remember(reply.value.item);
      return { rows: reply.value.item, next: reply.value.next_cursor };
    }
  }
  const page = pages(
    visibleIssue,
    async (issueId, cursor, options) => {
      if (issueId) return readComments(issueId, cursor, options);
    },
    remember,
  );
  client.follow("issue_comment.query", page.reload);
  client.follow("issue_comment.query", props.screen.lookups.reloadMembers);
  const visibleIds = createMemo(() => {
    if (!visibleIssue()) return [];
    const ids = new Set(page.rows().map((row) => row.id));
    for (const id of edits().keys()) ids.add(id);
    return [...ids];
  });
  createEffect(
    () => ({ keep: new Set(visibleIds()), saved: comments() }),
    ({ keep, saved }) => {
      if (saved.size > keep.size) setComments(new Map([...saved].filter(([id]) => keep.has(id))));
    },
  );
  function setEdit(id: string, edit: CommentEdit | undefined) {
    setEdits((previous) => {
      const next = new Map(previous);
      if (edit) next.set(id, edit);
      else next.delete(id);
      return next;
    });
  }
  async function readCurrent(comment: Comment) {
    if (client.holds("issue_comment.get")) {
      const result = await client.call("issue_comment.get", { id: comment.id });
      if (result.status === "completed") {
        remember([result.value]);
        return true;
      }
    }
    if (!client.holds("issue_comment.query")) return false;
    let next: string | undefined;
    do {
      const result = await readComments(comment.issue_id, next);
      if (result?.rows.some((row) => row.id === comment.id)) return true;
      next = result?.next ?? undefined;
    } while (next);
    return false;
  }
  async function comment() {
    const submitted = text();
    if (pending() || !submitted.trim()) return;
    setPending(true);
    try {
      const reply = await submission.call("issue_comment.create", {
        issue_id: props.id,
        body: submitted,
      });
      if (reply.status === "completed") {
        setText((current) => (current === submitted ? "" : current));
        page.refresh();
      }
    } finally {
      setPending(false);
    }
  }
  return (
    <>
      <For each={visibleIds()}>
        {(id) => (
          <IssueComment
            screen={props.screen}
            row={comments().get(id)!}
            edit={edits().get(id)}
            setEdit={(edit) => setEdit(id, edit)}
            readCurrent={readCurrent}
            accept={(saved) => {
              remember([saved]);
              setEdit(id, undefined);
            }}
          />
        )}
      </For>
      <LoadMore page={page} />
      <Show when={client.holds("issue_comment.create")}>
        <MarkdownEditor label="Comment" value={text()} set={setText} />
        <Action
          client={client}
          operation="issue_comment.create"
          disabled={pending() || !text().trim()}
          onClick={() => void comment()}
        >
          Post comment
        </Action>
      </Show>
    </>
  );
}

type Comment = Result<"issue_comment.get">;
type CommentEdit = {
  original: Comment;
  body: string;
  submission: ReturnType<Client["submission"]>;
  pending?: boolean;
  conflictRevision?: number;
  retryRevision?: number;
};

function IssueComment(props: {
  screen: Screen;
  row: Comment;
  edit?: CommentEdit;
  setEdit: (edit: CommentEdit | undefined) => void;
  readCurrent: (comment: Comment) => Promise<boolean>;
  accept: (comment: Comment) => void;
}) {
  const { client, lookups } = props.screen;
  const [reading, setReading] = createSignal(false);
  const requiredRevision = () => props.edit?.conflictRevision;
  const blocked = () => props.edit?.pending || requiredRevision() !== undefined;
  const waitingForRevision = () => {
    const revision = requiredRevision();
    return revision !== undefined && props.row.row_version < revision;
  };
  const resolutionDisabled = () => props.edit?.pending || waitingForRevision();
  const edited = () => {
    const { created_at, updated_at } = props.row;
    const delta = Date.parse(updated_at) - Date.parse(created_at);
    // PostgreSQL stamps can differ below JavaScript Date's millisecond precision.
    const fraction = (stamp: string) => Number(/\.\d+/.exec(stamp)?.[0] ?? 0);
    return delta === 0 ? fraction(updated_at) > fraction(created_at) : delta > 0;
  };

  async function retryRead() {
    if (reading() || props.edit?.pending || !waitingForRevision()) return;
    setReading(true);
    try {
      await props.readCurrent(props.row);
    } finally {
      setReading(false);
    }
  }

  async function reload() {
    const edit = props.edit;
    if (!edit || resolutionDisabled()) return;
    if (edit.retryRevision === undefined) {
      props.setEdit(undefined);
      return;
    }

    props.setEdit({ ...edit, pending: true });
    let loaded = false;
    try {
      loaded = await props.readCurrent(props.row);
    } finally {
      if (props.edit?.submission === edit.submission) props.setEdit(loaded ? undefined : { ...edit, pending: false });
    }
  }

  function cancelEdit() {
    const edit = props.edit;
    if (edit && !edit.pending && (edit.body === edit.original.body || window.confirm("Discard this comment draft?")))
      props.setEdit(undefined);
  }

  async function save(current?: Comment) {
    const edit = props.edit;
    if (!edit || edit.pending || !edit.body.trim()) return;
    const record = current ?? edit.original;
    const revision = edit.retryRevision ?? record.row_version;
    let conflictRevision = edit.conflictRevision;
    let retryRevision: number | undefined;
    let saved: Comment | undefined;
    props.setEdit({ ...edit, pending: true });
    try {
      const reply = await edit.submission.call("issue_comment.update", {
        id: record.id,
        expected_row_version: revision,
        change: { body: edit.body },
      });
      if (reply.status === "completed") {
        saved = reply.value;
      } else if (reply.status === "uncertain") {
        retryRevision = revision;
      } else if (reply.status === "refused" && reply.code === "concurrency_conflict") {
        const detail = reply.detail;
        const fields = detail && typeof detail === "object" && "detail" in detail ? detail.detail : null;
        const observed =
          fields && typeof fields === "object" && "observed_row_version" in fields ? fields.observed_row_version : null;
        if (typeof observed === "number") conflictRevision = observed;
        await props.readCurrent(record);
      }
    } finally {
      if (saved) props.accept(saved);
      else if (props.edit?.submission === edit.submission)
        props.setEdit({ ...edit, pending: false, conflictRevision, retryRevision });
    }
  }

  return (
    <article class="tracker-editor">
      <p>
        {memberName(lookups.members(), props.row.created_by)} · <IssueDate value={props.row.created_at} />
        <Show when={edited()}>
          {" · "}
          <span>edited by {memberName(lookups.members(), props.row.updated_by)}</span>
        </Show>
      </p>
      <Show
        when={props.edit && client.holds("issue_comment.update")}
        fallback={
          <>
            <Markdown value={props.row.body} />
            <Action
              client={client}
              operation="issue_comment.update"
              disabled={blocked()}
              onClick={() =>
                props.setEdit({ original: props.row, body: props.row.body, submission: client.submission() })
              }
            >
              Edit comment
            </Action>
          </>
        }
      >
        <fieldset class="tracker-form" disabled={blocked()}>
          <MarkdownEditor
            label="Comment text"
            value={props.edit!.body}
            set={(body) => props.setEdit({ ...props.edit!, body })}
          />
        </fieldset>
        <div class="tracker-actions">
          <Action
            client={client}
            operation="issue_comment.update"
            disabled={blocked() || !props.edit?.body.trim()}
            onClick={() => void save()}
          >
            Save comment
          </Action>
          <Button type="button" disabled={props.edit?.pending} onClick={cancelEdit}>
            Cancel edit
          </Button>
        </div>
      </Show>
      <Show when={requiredRevision() !== undefined}>
        <section class="tracker-editor" aria-label="Current server comment">
          <h3>Current server comment</h3>
          <Show when={!waitingForRevision()}>
            <Markdown value={props.row.body} />
          </Show>
          <div class="tracker-actions">
            <Show when={waitingForRevision()}>
              <Button type="button" disabled={reading() || props.edit?.pending} onClick={() => void retryRead()}>
                Retry read
              </Button>
            </Show>
            <Button type="button" disabled={resolutionDisabled()} onClick={() => void reload()}>
              Reload
            </Button>
            <Action
              client={client}
              operation="issue_comment.update"
              disabled={resolutionDisabled()}
              onClick={() => void save(props.row)}
            >
              Reapply
            </Action>
          </div>
        </section>
      </Show>
    </article>
  );
}
