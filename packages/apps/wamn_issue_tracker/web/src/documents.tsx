import { createEffect, createSignal, For, Show } from "solid-js";
import { Button } from "@wfe/components/fields";
import type { Input, Result } from "./client";
import { documentPath, pages, type Screen } from "./data";
import { Action, IssueDate, Markdown, MarkdownEditor, Text } from "./fields";
import { IssueLink, LoadMore } from "./work";

type Document = Result<"document.get">;

export function Documents(props: { screen: Screen }) {
  const { screen } = props;
  const submission = screen.client.submission();
  const [search, setSearch] = createSignal("");
  const [archived, setArchived] = createSignal(false);
  const [creating, setCreating] = createSignal(false);
  const [title, setTitle] = createSignal("");
  const [body, setBody] = createSignal("");
  const [pending, setPending] = createSignal(false);
  const page = pages(
    () => ({ search: search().trim(), archived: archived() }),
    async (filter, cursor) => {
      const result = await screen.client.call("document.query", {
        ...(filter.archived ? {} : { filter: { archived: [false] } }),
        ...(filter.search ? { search: filter.search } : {}),
        ...(cursor ? { cursor } : {}),
      });
      if (result.status === "completed") return { rows: result.value.item, next: result.value.next_cursor };
    },
  );

  async function create(event: SubmitEvent) {
    event.preventDefault();
    if (pending() || !title().trim()) return;
    setPending(true);
    try {
      const result = await submission.call("document.create", {
        title: title(),
        body: body(),
      });
      if (result.status !== "completed") return;
      if (screen.client.holds("document.get")) screen.open(documentPath(result.value.id));
      else {
        setCreating(false);
        setTitle("");
        setBody("");
        page.refresh();
      }
    } finally {
      setPending(false);
    }
  }

  return (
    <section class="tracker-screen">
      <div class="tracker-toolbar">
        <Text label="Search document titles" value={search()} set={setSearch} />
        <label>
          <input type="checkbox" checked={archived()} onChange={(event) => setArchived(event.currentTarget.checked)} />{" "}
          Include archived
        </label>
        <Action
          client={screen.client}
          operation="document.create"
          disabled={pending()}
          onClick={() => {
            submission.reset();
            setCreating(!creating());
          }}
        >
          New document
        </Action>
      </div>
      <Show when={creating() && screen.client.holds("document.create")}>
        <form class="tracker-form" onSubmit={(event) => void create(event)}>
          <Text label="Title" value={title()} set={setTitle} required />
          <MarkdownEditor label="Body" value={body()} set={setBody} />
          <Button type="submit" disabled={pending() || !title().trim()}>
            Create document
          </Button>
        </form>
      </Show>
      <div class="tracker-table">
        <table>
          <thead>
            <tr>
              <th>Title</th>
              <th>Updated</th>
            </tr>
          </thead>
          <tbody>
            <For each={page.rows()}>
              {(row) => (
                <tr>
                  <td>
                    <Show when={screen.client.holds("document.get")} fallback={row.title}>
                      <a href={screen.href(documentPath(row.id))}>{row.title}</a>
                    </Show>
                    <Show when={row.archived}> (archived)</Show>
                  </td>
                  <td>
                    <IssueDate value={row.updated_at} />
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={!page.pending() && !page.rows().length}>
        <p>No documents match these filters.</p>
      </Show>
      <LoadMore page={page} />
    </section>
  );
}

export function DocumentDetail(props: { screen: Screen; id: string }) {
  const client = props.screen.client;
  const [record, setRecord] = createSignal<Document>();
  createEffect(
    () => props.id,
    (id) => {
      setRecord(undefined);
      let active = true;
      void client.call("document.get", { id }).then((reply) => {
        if (active && reply.status === "completed") setRecord(reply.value);
      });
      return () => {
        active = false;
      };
    },
  );
  return (
    <Show when={record()}>{(row) => <DocumentEditor screen={props.screen} record={row()} accept={setRecord} />}</Show>
  );
}

type Changes = NonNullable<Input<"document.update">["change"]>;

function DocumentEditor(props: { screen: Screen; record: Document; accept: (record: Document) => void }) {
  const [editing, setEditing] = createSignal(false);
  const [title, setTitle] = createSignal("");
  const [body, setBody] = createSignal("");
  const [pending, setPending] = createSignal(false);
  const [conflict, setConflict] = createSignal<{ current: Document; changes: Changes }>();
  const { client } = props.screen;
  const submission = client.submission();
  const links = pages(
    () => ({ document_id: props.record.id, allowed: client.holds("document.issues") }),
    async ({ document_id, allowed }, cursor) => {
      if (!allowed) return;
      const reply = await client.call("document.issues", { document_id, ...(cursor ? { after_cursor: cursor } : {}) });
      if (reply.status !== "completed") return;
      const { rows } = reply.value;
      return { rows, next: rows.length === 100 ? rows.at(-1)?.cursor : undefined };
    },
  );

  function edit() {
    submission.reset();
    setTitle(props.record.title);
    setBody(props.record.body);
    setEditing(true);
  }

  async function save(changes: Changes, current = props.record) {
    if (pending()) return;
    setPending(true);
    try {
      const reply = await submission.call("document.update", {
        id: current.id,
        expected_row_version: current.row_version,
        change: changes,
      });
      if (reply.status === "completed") {
        props.accept(reply.value);
        setEditing(false);
        setConflict(undefined);
      } else if (reply.status === "refused" && reply.code === "concurrency_conflict") {
        const latest = await client.call("document.get", { id: current.id });
        if (latest.status === "completed") setConflict({ current: latest.value, changes });
      }
    } finally {
      setPending(false);
    }
  }

  const blocked = () => pending() || Boolean(conflict());
  return (
    <section class="tracker-screen">
      <h2>
        {props.record.title}
        <Show when={props.record.archived}> (archived)</Show>
      </h2>
      <p>
        Updated <IssueDate value={props.record.updated_at} />
      </p>
      <div class="tracker-actions">
        <Action
          client={client}
          operation="document.update"
          disabled={blocked() || props.record.archived || editing()}
          onClick={edit}
        >
          Edit document
        </Action>
        <Action
          client={client}
          operation="document.update"
          disabled={blocked() || editing()}
          onClick={() => void save({ archived: !props.record.archived })}
        >
          {props.record.archived ? "Restore document" : "Archive document"}
        </Action>
      </div>
      <Show when={editing() && client.holds("document.update")} fallback={<Markdown value={props.record.body} />}>
        <form
          class="tracker-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (!blocked() && title().trim())
              void save({
                ...(title() !== props.record.title ? { title: title() } : {}),
                ...(body() !== props.record.body ? { body: body() } : {}),
              });
          }}
        >
          <fieldset class="tracker-form" disabled={blocked()}>
            <Text label="Title" value={title()} set={setTitle} required />
            <MarkdownEditor label="Body" value={body()} set={setBody} />
          </fieldset>
          <div class="tracker-actions">
            <Button type="submit" disabled={blocked() || !title().trim()}>
              Save document
            </Button>
            <Button
              type="button"
              disabled={blocked()}
              onClick={() => {
                submission.reset();
                setEditing(false);
              }}
            >
              Cancel edit
            </Button>
          </div>
        </form>
      </Show>
      <Show when={conflict()} keyed>
        {(stale) => (
          <section class="tracker-editor" aria-label="Current server values">
            <h3>Current server values</h3>
            <p>
              {stale.current.title}
              <Show when={stale.current.archived}> (archived)</Show>
            </p>
            <Markdown value={stale.current.body} />
            <div class="tracker-actions">
              <Button
                type="button"
                disabled={pending()}
                onClick={() => {
                  props.accept(stale.current);
                  setConflict(undefined);
                  setEditing(false);
                }}
              >
                Reload
              </Button>
              <Action
                client={client}
                operation="document.update"
                disabled={pending() || (stale.current.archived && editing())}
                onClick={() => void save(stale.changes, stale.current)}
              >
                Reapply
              </Action>
            </div>
          </section>
        )}
      </Show>
      <Show when={client.holds("document.issues")}>
        <h3>Linked issues</h3>
        <ul>
          <For each={links.rows()}>
            {(row) => (
              <li>
                <IssueLink screen={props.screen} row={row} children={`${row.number} ${row.title}`} />
              </li>
            )}
          </For>
        </ul>
        <LoadMore page={links} />
      </Show>
    </section>
  );
}
