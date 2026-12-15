import { createEffect, createSignal, onCleanup, untrack } from "solid-js";
import type { Client, Input, Result } from "./client";

export type IssueRow = Result<"issue.list">["rows"][number];
export type Issue = Result<"issue.get">;
export type Status = Result<"issue_status.query">["item"][number];
export type Member = Result<"user.lookup">["users"][number];
export type Filters = Partial<Omit<Input<"issue.list">, "limit" | "after_cursor">>;

export function lookups(client: Client) {
  const [types, setTypes] = createSignal<Result<"issue_type.query">["item"]>([]);
  const [statuses, setStatuses] = createSignal<Status[]>([]);
  const [priorities, setPriorities] = createSignal<Result<"issue_priority.query">["item"]>([]);
  const [members, setMembers] = createSignal<Member[]>([]);
  createEffect(
    () => client.holds("issue_type.query"),
    (held) => {
      setTypes([]);
      if (held)
        void client.call("issue_type.query", {}).then((result) => {
          if (result.status === "completed" && client.holds("issue_type.query")) setTypes(result.value.item);
        });
    },
  );
  createEffect(
    () => client.holds("issue_status.query"),
    (held) => {
      setStatuses([]);
      if (held)
        void client.call("issue_status.query", {}).then((result) => {
          if (result.status === "completed" && client.holds("issue_status.query")) setStatuses(result.value.item);
        });
    },
  );
  createEffect(
    () => client.holds("issue_priority.query"),
    (held) => {
      setPriorities([]);
      if (held)
        void client.call("issue_priority.query", {}).then((result) => {
          if (result.status === "completed" && client.holds("issue_priority.query")) setPriorities(result.value.item);
        });
    },
  );
  createEffect(
    () => client.holds("user.lookup"),
    (held) => {
      setMembers([]);
      if (held)
        void client.call("user.lookup", {}).then((result) => {
          if (result.status === "completed" && client.holds("user.lookup")) setMembers(result.value.users);
        });
    },
  );
  return { types, statuses, priorities, members };
}

export type Lookups = ReturnType<typeof lookups>;

export function memberName(members: readonly Member[], id?: string | null) {
  const member = members.find((row) => row.id === id);
  return member?.display_name || member?.email || id || "Unassigned";
}

export function lookupColor(group: "type" | "status" | "priority", code: string) {
  return `var(--tracker-${group}-${code})`;
}

export function issuePath(id: string) {
  return `issues/${encodeURIComponent(id)}`;
}

export function documentPath(id: string) {
  return `documents/${encodeURIComponent(id)}`;
}

export type Screen = {
  client: Client;
  lookups: Lookups;
  mount: string;
  userId: () => string | undefined;
  href: (path: string) => string;
  open: (path: string) => void;
  search: URLSearchParams;
};

type Page<Row> = { rows: readonly Row[]; next?: string | null };
export function pages<Key, Row>(key: () => Key, load: (key: Key, cursor?: string) => Promise<Page<Row> | undefined>) {
  const [rows, setRows] = createSignal<readonly Row[]>([]);
  const [next, setNext] = createSignal<string>();
  const [pending, setPending] = createSignal(false);
  let generation = 0;
  onCleanup(() => generation++);

  async function request(filter: Key, cursor?: string) {
    const current = ++generation;
    setPending(true);
    try {
      const page = await load(filter, cursor);
      if (current !== generation || !page) return;
      setRows(cursor ? [...rows(), ...page.rows] : [...page.rows]);
      setNext(page.next ?? undefined);
    } finally {
      if (current === generation) setPending(false);
    }
  }

  function restart(filter: Key) {
    setRows([]);
    setNext(undefined);
    return request(filter);
  }

  createEffect(key, (filter) => {
    void untrack(() => restart(filter));
  });
  return {
    rows,
    pending,
    next,
    refresh: () => restart(key()),
    more: () => {
      if (!pending() && next()) void request(key(), next());
    },
  };
}

export function readIssues(client: Client, input: Partial<Input<"issue.list">>) {
  const { priority_ids = [], status_ids = [], type_ids = [], ...query } = input;
  return client.call("issue.list", { ...query, priority_ids, status_ids, type_ids });
}

export function issuePage(client: Client, filters: () => Filters | undefined, limit = 50) {
  return pages(filters, async (query, cursor) => {
    if (!client.holds("issue.list") || !query) return;
    const reply = await readIssues(client, { ...query, limit, ...(cursor ? { after_cursor: cursor } : {}) });
    if (reply.status !== "completed") return;
    const { rows } = reply.value;
    return { rows, next: rows.length === limit ? rows.at(-1)?.cursor : undefined };
  });
}
