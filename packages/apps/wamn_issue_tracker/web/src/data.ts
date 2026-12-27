import { createEffect, createSignal, onCleanup, untrack } from "solid-js";
import type { Client, Input, ReadOptions, Result } from "./client";

export type IssueRow = Result<"issue.list">["rows"][number];
export type Issue = Result<"issue.get">;
export type Status = Result<"issue_status.query">["item"][number];
export type Member = Result<"user.lookup">["users"][number];
export type Filters = Partial<Omit<Input<"issue.list">, "limit" | "after_cursor">>;

export function lookups(client: Client) {
  const types = pages(
    () => client.holds("issue_type.query"),
    async (allowed, _, options) => {
      if (!allowed) return;
      const reply = await client.call("issue_type.query", {}, options);
      if (reply.status === "completed") return { rows: reply.value.item };
    },
  );
  const statuses = pages(
    () => client.holds("issue_status.query"),
    async (allowed, _, options) => {
      if (!allowed) return;
      const reply = await client.call("issue_status.query", {}, options);
      if (reply.status === "completed") return { rows: reply.value.item };
    },
  );
  const priorities = pages(
    () => client.holds("issue_priority.query"),
    async (allowed, _, options) => {
      if (!allowed) return;
      const reply = await client.call("issue_priority.query", {}, options);
      if (reply.status === "completed") return { rows: reply.value.item };
    },
  );
  const members = pages(
    () => client.holds("user.lookup"),
    async (allowed, _, options) => {
      if (!allowed) return { rows: [] };
      const reply = await client.call("user.lookup", {}, options);
      if (reply.status === "completed") return { rows: reply.value.users };
    },
  );
  function follow(owner: "issue.list" | "issue.get") {
    client.follow("issue_type.query", types.reload);
    client.follow("issue_status.query", statuses.reload);
    client.follow("issue_priority.query", priorities.reload);
    client.follow(owner, members.reload);
  }
  return {
    types: types.rows,
    statuses: statuses.rows,
    priorities: priorities.rows,
    members: members.rows,
    reloadMembers: members.reload,
    follow,
  };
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
export function pages<Key, Row>(
  key: () => Key,
  load: (key: Key, cursor: string | undefined, options: ReadOptions) => Promise<Page<Row> | undefined>,
  accept?: (rows: readonly Row[]) => void,
) {
  const [rows, setRows] = createSignal<readonly Row[]>([]);
  const [next, setNext] = createSignal<string>();
  const [pending, setPending] = createSignal(false);
  let controller = new AbortController();
  let depth = 0;
  let running = false;
  let queued: ((result: boolean | PromiseLike<boolean>) => void) | undefined;
  let moreQueued = false;
  function cancel() {
    controller.abort();
    queued?.(true);
    queued = undefined;
  }
  onCleanup(cancel);

  async function request(filter: Key, background: boolean, cursor?: string): Promise<boolean> {
    if (running) {
      queued?.(true);
      return new Promise((resolve) => {
        queued = resolve;
      });
    }
    running = true;
    const { signal } = controller;
    let after = next();
    setPending(!background);
    try {
      const append = cursor !== undefined;
      const collected: Row[] = [];
      let count = 0;
      do {
        const page = await load(filter, cursor, { signal, background });
        if (signal.aborted || (background && document.hidden)) return true;
        if (!page) return false;
        collected.push(...page.rows);
        cursor = page.next ?? undefined;
        count++;
      } while (!append && cursor && count < depth);
      depth = append ? depth + count : count;
      accept?.(collected);
      setRows(append ? [...rows(), ...collected] : collected);
      after = cursor;
      setNext(after);
      return true;
    } finally {
      if (!signal.aborted) {
        running = false;
        setPending(false);
        const append = moreQueued && after;
        moreQueued = false;
        if (append) {
          void request(filter, false, append);
        } else if (queued) {
          const resolve = queued;
          queued = undefined;
          resolve(reload());
        }
      }
    }
  }

  async function reload() {
    if (document.hidden || controller.signal.aborted) return true;
    return request(key(), true);
  }

  createEffect(key, (filter) => {
    cancel();
    controller = new AbortController();
    running = moreQueued = false;
    depth = 0;
    setRows([]);
    setNext(undefined);
    void untrack(() => request(filter, false));
  });
  return {
    rows,
    pending,
    next,
    reload,
    refresh: () => request(key(), false),
    more: () => {
      if (pending() || !next()) return;
      if (running) {
        moreQueued = true;
        setPending(true);
      } else void request(key(), false, next());
    },
  };
}

export function readIssues(client: Client, input: Partial<Input<"issue.list">>, options?: ReadOptions) {
  const { priority_ids = [], status_ids = [], type_ids = [], ...query } = input;
  return client.call("issue.list", { ...query, priority_ids, status_ids, type_ids }, options);
}

export function issuePage(client: Client, filters: () => Filters | undefined, limit = 50) {
  const page = pages(filters, async (query, cursor, options) => {
    if (!client.holds("issue.list") || !query) return { rows: [] };
    const reply = await readIssues(client, { ...query, limit, ...(cursor ? { after_cursor: cursor } : {}) }, options);
    if (reply.status !== "completed") return;
    const { rows } = reply.value;
    return { rows, next: rows.length === limit ? rows.at(-1)?.cursor : undefined };
  });
  client.follow("issue.list", page.reload);
  return page;
}
