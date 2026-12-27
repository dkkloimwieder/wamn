import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { Card } from "@wfe/components";
import { KanbanBoard, KanbanColumn, KanbanItem } from "@wfe/components/kanban";
import { createSortable } from "@wfe/components/sortable";
import { Button } from "@wfe/components/fields";
import { Action, IssueDate, Picker, Text, type Choice } from "./fields";
import { assignees, choices, IssuePicker } from "./issue-form";
import {
  issuePage,
  issuePath,
  lookupColor,
  memberName,
  type Filters,
  type Issue,
  type IssueRow,
  type Screen,
  type Status,
} from "./data";

const presets = ["All", "Ready to start", "Blocked", "In progress", "Review", "Assigned to me"] as const;
type Preset = (typeof presets)[number];
const presetStatuses = { "In progress": "in_progress", Review: "review" } as const;

const textFilters = [
  ["search", "Search number or title"],
  ["app", "Application"],
] as const;
const issueFilters = [
  ["parent_id", "Parent issue"],
  ["blocks", "Blocks issue"],
  ["blocked_by", "Blocked by issue"],
] as const;
const flags = [
  ["roots_only", "Root issues"],
  ["leaves_only", "Issues without children"],
  ["unassigned", "Unassigned"],
  ["include_closed", "Include closed"],
] as const;

export function LoadMore(props: { page: { next: () => unknown; pending: () => boolean; more: () => void } }) {
  return (
    <>
      <Show when={props.page.pending()}>
        <p role="status">Loading…</p>
      </Show>
      <Show when={props.page.next()}>
        <Button type="button" disabled={props.page.pending()} onClick={props.page.more}>
          Load more
        </Button>
      </Show>
    </>
  );
}

export function IssueLink(props: {
  screen: Screen;
  row: Pick<IssueRow, "id" | "number" | "title">;
  children?: string;
}) {
  return (
    <Show when={props.screen.client.holds("issue.get")} fallback={props.children ?? props.row.title}>
      <a href={props.screen.href(issuePath(props.row.id))}>{props.children ?? props.row.title}</a>
    </Show>
  );
}

export function IssueBadges(props: { row: IssueRow }) {
  return (
    <span class="tracker-badges">
      <span style={{ "--tracker-badge": lookupColor("type", props.row.type_code) }}>{props.row.type_name}</span>
      <span style={{ "--tracker-badge": lookupColor("status", props.row.status_code) }}>{props.row.status_name}</span>
      <span style={{ "--tracker-badge": lookupColor("priority", props.row.priority_code) }}>
        {props.row.priority_name}
      </span>
    </span>
  );
}

export function Work(props: { screen: Screen; view: "issues" | "board" | "milestones" }) {
  const { screen } = props;
  const { client, lookups } = screen;
  lookups.follow("issue.list");
  const [preset, setPreset] = createSignal<Preset>("All");
  const [showFilters, setShowFilters] = createSignal(
    Boolean(screen.search.get("blocks") || screen.search.get("blocked_by")),
  );
  const [filters, setFilters] = createSignal<Filters>({
    include_closed: screen.search.get("include_closed") === "true",
  });
  const [related, setRelated] = createSignal<Partial<Record<(typeof issueFilters)[number][0], Choice>>>(
    Object.fromEntries(
      issueFilters.flatMap(([name]) => {
        const id = screen.search.get(name);
        return id ? [[name, { id, label: id }]] : [];
      }),
    ),
  );
  function set<K extends keyof Filters>(key: K, value: Filters[K]) {
    setFilters((previous) => ({ ...previous, [key]: value }));
  }
  const presetStatus = (entry: keyof typeof presetStatuses) =>
    lookups.statuses().find((status) => status.code === presetStatuses[entry]);
  const availablePresets = createMemo(() =>
    presets.filter((entry) => (entry !== "In progress" && entry !== "Review") || presetStatus(entry)),
  );
  const activePreset = () => (availablePresets().includes(preset()) ? preset() : "All");
  const query = createMemo<Filters>(
    () => {
      const filter = Object.fromEntries(
        Object.entries(filters()).filter(([, value]) => value !== undefined),
      ) as Filters;
      for (const [field] of issueFilters) {
        const choice = related()[field];
        if (choice) filter[field] = choice.id;
      }
      switch (activePreset()) {
        case "Ready to start":
          return { ...filter, ready_to_start: true };
        case "Blocked":
          return { ...filter, blocked: true };
        case "In progress": {
          return { ...filter, status_ids: [presetStatus("In progress")!.id] };
        }
        case "Review": {
          return { ...filter, status_ids: [presetStatus("Review")!.id] };
        }
        case "Assigned to me":
          return { ...filter, assignee_id: screen.userId() };
        default:
          return filter;
      }
    },
    { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) },
  );

  return (
    <section class="tracker-screen">
      <div class="tracker-toolbar">
        <Show when={client.holds("issue.open") && props.view !== "milestones"}>
          <a href={screen.href("issues/new")}>New issue</a>
        </Show>
        <Show when={props.view !== "milestones"}>
          <label>
            Preset{" "}
            <select value={activePreset()} onChange={(e) => setPreset(e.currentTarget.value as Preset)}>
              <For each={availablePresets()}>
                {(entry) => <option disabled={entry === "Assigned to me" && !screen.userId()}>{entry}</option>}
              </For>
            </select>
          </label>
        </Show>
        <label>
          Order{" "}
          <select
            value={filters().order ?? "manual"}
            onChange={(e) => set("order", e.currentTarget.value === "priority" ? "priority" : "manual")}
          >
            <option value="manual">Manual</option>
            <option value="priority">Priority</option>
          </select>
        </label>
      </div>
      <details open={showFilters()} onToggle={(event) => setShowFilters(event.currentTarget.open)}>
        <summary>Filters</summary>
        <Show when={showFilters()}>
          <div class="tracker-form">
            <For each={textFilters}>
              {([name, label]) => (
                <Text label={label} value={filters()[name] ?? ""} set={(value) => set(name, value || undefined)} />
              )}
            </For>
            <For each={issueFilters}>
              {([name, label]) => (
                <IssuePicker
                  screen={screen}
                  label={label}
                  selected={related()[name]}
                  set={(choice) => setRelated((prior) => ({ ...prior, [name]: choice }))}
                />
              )}
            </For>
            <For each={flags}>
              {([name, label]) => (
                <label>
                  <input
                    type="checkbox"
                    checked={filters()[name] === true}
                    onChange={(e) => set(name, e.currentTarget.checked || undefined)}
                  />{" "}
                  {label}
                </label>
              )}
            </For>
            <Show when={props.view !== "milestones"}>
              <Picker
                label="Type"
                choices={choices("type", lookups.types())}
                id={filters().type_ids?.[0]?.toString() ?? null}
                set={(id) => set("type_ids", id ? [Number(id)] : undefined)}
              />
            </Show>
            <Picker
              label="Status"
              choices={choices("status", lookups.statuses())}
              id={filters().status_ids?.[0]?.toString() ?? null}
              set={(id) => set("status_ids", id ? [Number(id)] : undefined)}
            />
            <Picker
              label="Priority"
              choices={choices("priority", lookups.priorities())}
              id={filters().priority_ids?.[0]?.toString() ?? null}
              set={(id) => set("priority_ids", id ? [Number(id)] : undefined)}
            />
            <Picker
              label="Assignee"
              choices={assignees(screen)}
              id={filters().assignee_id ?? null}
              set={(id) => set("assignee_id", id ?? undefined)}
            />
          </div>
        </Show>
      </details>
      <Show
        when={props.view === "milestones"}
        fallback={
          <Show when={props.view === "board"} fallback={<IssueTable screen={screen} query={query} reorder />}>
            <StatusBoard screen={screen} query={query} />
          </Show>
        }
      >
        <Show when={lookups.types().find((type) => type.code === "milestone")} keyed>
          {(type) => <IssueTable screen={screen} query={() => ({ ...query(), type_ids: [type.id] })} milestones />}
        </Show>
      </Show>
    </section>
  );
}

function IssueTable(props: { screen: Screen; query: () => Filters; reorder?: boolean; milestones?: boolean }) {
  const client = props.screen.client;
  const submission = client.submission();
  const page = issuePage(client, props.query);
  const [moving, setMoving] = createSignal(false);

  async function move(id: string, neighbor: IssueRow, before: boolean) {
    if (moving()) return;
    setMoving(true);
    try {
      const result = await submission.call(
        "issue.reorder",
        before ? { id, before_id: neighbor.id } : { id, after_id: neighbor.id },
      );
      if (result.status === "completed") page.refresh();
    } finally {
      setMoving(false);
    }
  }

  const manual = () => props.reorder && props.query().order !== "priority" && client.holds("issue.reorder");
  return (
    <>
      <div class="tracker-table">
        <table>
          <thead>
            <tr>
              <th>Issue</th>
              <th>Type, status and priority</th>
              <th>Assignee</th>
              <th>{props.milestones ? "Target" : "Scheduled end"}</th>
              <Show when={manual()}>
                <th>Order</th>
              </Show>
            </tr>
          </thead>
          <tbody>
            <For each={page.rows()} keyed={(row) => row.id}>
              {(row, index) => (
                <tr>
                  <td>
                    <IssueLink screen={props.screen} row={row()} children={`${row().number} ${row().title}`} />
                    <Show when={Number(row().unsatisfied_blocker_count) > 0}>
                      <small> · {row().unsatisfied_blocker_count} unsatisfied blockers</small>
                    </Show>
                  </td>
                  <td>
                    <IssueBadges row={row()} />
                  </td>
                  <td>{memberName(props.screen.lookups.members(), row().assignee_id)}</td>
                  <td>
                    <IssueDate value={row().scheduled_end_at} />
                  </td>
                  <Show when={manual()}>
                    <td class="tracker-actions">
                      <Action
                        client={client}
                        operation="issue.reorder"
                        label={`Move ${row().number} up`}
                        disabled={index() === 0 || moving()}
                        onClick={() => void move(row().id, page.rows()[index() - 1]!, true)}
                      >
                        Up
                      </Action>
                      <Action
                        client={client}
                        operation="issue.reorder"
                        label={`Move ${row().number} down`}
                        disabled={index() + 1 >= page.rows().length || moving()}
                        onClick={() => void move(row().id, page.rows()[index() + 1]!, false)}
                      >
                        Down
                      </Action>
                    </td>
                  </Show>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={page.rows().length === 0 && !page.pending()}>
        <p>No issues match these filters.</p>
      </Show>
      <LoadMore page={page} />
    </>
  );
}

function StatusBoard(props: { screen: Screen; query: () => Filters }) {
  const { client, lookups } = props.screen;
  const submission = client.submission();
  const [moving, setMoving] = createSignal(false);
  const [revision, setRevision] = createSignal(0);
  const [conflict, setConflict] = createSignal<{ current: Issue; target: number }>();
  const [columns, setColumns] = createSignal<readonly Status[]>([]);
  const [rows, setRows] = createSignal<ReadonlyMap<number, readonly IssueRow[]>>(new Map());
  function update(id: number, cards: readonly IssueRow[]) {
    setRows((previous) => {
      const next = new Map(previous).set(id, cards);
      // A move can reach the destination column before the source column reloads.
      const incoming = new Map(cards.map((card) => [card.id, card.row_version]));
      for (const [other, items] of previous) {
        if (other === id) continue;
        for (const item of items) {
          const version = incoming.get(item.id);
          if (version === undefined) continue;
          const stale = version < item.row_version ? id : other;
          next.set(
            stale,
            next.get(stale)!.filter((card) => card.id !== item.id),
          );
        }
      }
      return next;
    });
  }
  async function change(row: Pick<IssueRow, "id" | "row_version">, statusId: number) {
    if (moving()) return;
    setMoving(true);
    try {
      const result = await submission.call("issue.status_change", {
        id: row.id,
        status_id: statusId,
        expected_row_version: row.row_version,
      });
      if (result.status === "completed") {
        setConflict(undefined);
        setRevision((previous) => previous + 1);
      } else if (result.status === "refused" && result.code === "stale_revision" && client.holds("issue.get")) {
        const latest = await client.call("issue.get", { id: row.id });
        if (latest.status === "completed") setConflict({ current: latest.value, target: statusId });
      }
    } finally {
      setMoving(false);
    }
  }
  const sortable = createSortable({
    get containers() {
      return columns().map((status) => ({ id: status.id, items: (rows().get(status.id) ?? []).map((row) => row.id) }));
    },
    get disabled() {
      return !client.holds("issue.status_change") || moving() || Boolean(conflict());
    },
    canMove: (move) => move.source.containerId !== move.destination.containerId,
    onMove: (move) => {
      const row = rows()
        .get(Number(move.source.containerId))
        ?.find((card) => card.id === move.itemId);
      if (row) void change(row, Number(move.destination.containerId));
    },
  });
  // Sortable cancels a drag if the column or card order changes.
  createEffect(
    () => (sortable.dragDrop.operation() ? undefined : lookups.statuses()),
    (statuses) => {
      if (statuses) setColumns(statuses.filter((status) => !status.closed));
    },
  );
  return (
    <>
      <Show when={conflict()} keyed>
        {(stale) => (
          <section class="tracker-editor" aria-label="Current server values">
            <h3>Current server values</h3>
            <p>
              {stale.current.title} ·{" "}
              {lookups.statuses().find((status) => status.id === stale.current.status_id)?.name ??
                stale.current.status_id}
            </p>
            <div class="tracker-actions">
              <Button
                type="button"
                disabled={moving()}
                onClick={() => {
                  setConflict(undefined);
                  setRevision((previous) => previous + 1);
                }}
              >
                Reload
              </Button>
              <Action
                client={client}
                operation="issue.status_change"
                disabled={moving()}
                onClick={() => void change(stale.current, stale.target)}
              >
                Reapply
              </Action>
            </div>
          </section>
        )}
      </Show>
      <KanbanBoard aria-label="Open issues by status">
        <For each={columns()} keyed={(status) => status.id}>
          {(status) => (
            <BoardColumn
              screen={props.screen}
              status={status()}
              query={props.query}
              revision={revision}
              cards={rows().get(status().id)}
              update={update}
              sortable={sortable}
            />
          )}
        </For>
      </KanbanBoard>
    </>
  );
}

function BoardColumn(props: {
  screen: Screen;
  status: Status;
  query: () => Filters;
  revision: () => number;
  cards: readonly IssueRow[] | undefined;
  update: (id: number, cards: readonly IssueRow[]) => unknown;
  sortable: ReturnType<typeof createSortable>;
}) {
  const statusId = props.status.id;
  const page = issuePage(props.screen.client, () => {
    const query = props.query();
    if (query.status_ids && !query.status_ids.includes(statusId)) return;
    return { ...query, status_ids: [statusId], include_closed: false };
  });
  createEffect(props.revision, (_, previous) => {
    if (previous !== undefined) page.reload();
  });
  createEffect(
    () => (props.sortable.dragDrop.operation() ? undefined : page.rows()),
    (cards) => {
      if (cards) props.update(statusId, cards);
    },
  );
  return (
    <KanbanColumn
      id={props.status.id}
      title={props.status.name}
      sortable={props.sortable}
      style={{ "border-block-start": `3px solid ${lookupColor("status", props.status.code)}` }}
    >
      <For each={props.cards} keyed={(row) => row.id}>
        {(row) => {
          const title = () => <IssueLink screen={props.screen} row={row()} />;
          const body = () => (
            <>
              <IssueBadges row={row()} />
              <p>
                {memberName(props.screen.lookups.members(), row().assignee_id)}{" "}
                <IssueDate value={row().scheduled_end_at} />
              </p>
            </>
          );
          return (
            <Show
              when={props.screen.client.holds("issue.status_change")}
              fallback={
                <Card class="ui-kanban-item">
                  <h3 class="ui-kanban-item-title">{title()}</h3>
                  {body()}
                </Card>
              }
            >
              <KanbanItem id={row().id} label={row().number} sortable={props.sortable} title={title()}>
                {body()}
              </KanbanItem>
            </Show>
          );
        }}
      </For>
      <LoadMore page={page} />
    </KanbanColumn>
  );
}
