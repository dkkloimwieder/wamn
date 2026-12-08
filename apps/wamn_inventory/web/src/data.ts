import { createEffect, createSignal, onCleanup } from "solid-js";
import type { JSX } from "@solidjs/web";
import type { Client, PreparedPost, Result } from "./client";

export const pageSize = 100;
export type StockRow = Result<"inventory.current">["rows"][number];
export type StockStatus = Result<"inventory_status.query">["item"][number];
export type Effect = Result<"inventory.transaction">["rows"][number];

export type PostingRow = Pick<
  StockRow,
  "id" | "row_version" | "facility_id" | "uom_code" | "quantity" | "location_number" | "status_name"
>;
export type PendingPost = { posting: PreparedPost; rows: readonly PostingRow[] };

export type Screen = {
  client: Client;
  href: (path: string) => string;
  open: (path: string) => void;
  refreshPage: (ids: readonly string[], signal: AbortSignal) => Promise<void>;
  showDialog: (view?: () => JSX.Element) => void;
  rememberPost: (pending?: PendingPost, keepSignInError?: boolean) => void;
  postSaveError: () => string | undefined;
  signIn: () => void;
};

export const inventoryPath = (id: string) => `inventory/${encodeURIComponent(id)}`;
export const transactionPath = (id: string) => `transaction/${encodeURIComponent(id)}`;

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export async function allRows<Row>(
  read: (cursor?: string) => Promise<{ item: Row[]; next_cursor: string | null } | { rows: unknown[] }>,
): Promise<Row[]> {
  const rows: Row[] = [];
  let cursor: string | undefined;
  do {
    const page = await read(cursor);
    if (!("item" in page)) throw new Error("The lookup did not return a list.");
    rows.push(...page.item);
    cursor = page.next_cursor ?? undefined;
  } while (cursor);
  return rows;
}

export function loadOnce<T>(load: (signal: AbortSignal) => Promise<T>) {
  const [value, setValue] = createSignal<T>();
  const [error, setError] = createSignal<string>();
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  void load(controller.signal).then(
    (data) => {
      if (!controller.signal.aborted) setValue(() => data);
    },
    (failure: unknown) => {
      if (!controller.signal.aborted) setError(errorText(failure));
    },
  );
  return { value, error };
}

export function stockStatuses(client: Client) {
  return loadOnce((signal) =>
    allRows((cursor) => client.value("inventory_status.query", cursor ? { cursor } : {}, signal)),
  );
}

export function stockLocations(client: Client) {
  return loadOnce((signal) => allRows((cursor) => client.value("location.query", cursor ? { cursor } : {}, signal)));
}

export function readStockLookups(client: Client) {
  return {
    facilities: loadOnce((signal) => allRows((cursor) => client.value("facility.query", cursor ? { cursor } : {}, signal))),
    items: loadOnce((signal) => allRows((cursor) => client.value("item.query", cursor ? { cursor } : {}, signal))),
    locations: stockLocations(client),
    statuses: stockStatuses(client),
  };
}

export type StockLookups = ReturnType<typeof readStockLookups>;

export async function readStockRows(client: Client, ids: readonly string[], signal?: AbortSignal) {
  const records = await Promise.all(ids.map((id) => client.value("inventory.current", { id }, signal)));
  return records.flatMap(({ rows }) => rows);
}

type Page<Row> = { rows: Row[]; next?: string };

export function cursorPages<Key, Row>(
  key: () => Key,
  load: (key: Key, cursor: string | undefined, signal: AbortSignal) => Promise<Page<Row>>,
  onPageChange?: () => void,
) {
  const [rows, setRows] = createSignal<Row[]>([]);
  const [pending, setPending] = createSignal(true);
  const [error, setError] = createSignal<string>();
  const [refreshError, setRefreshError] = createSignal<string>();
  const [page, setPage] = createSignal(0);
  const [next, setNext] = createSignal<string>();
  let cursors: (string | undefined)[] = [undefined];
  let active: AbortController | undefined;
  onCleanup(() => active?.abort());

  async function request(filter: Key, used: (string | undefined)[], refresh?: { signal?: AbortSignal }) {
    active?.abort();
    const controller = new AbortController();
    const signal = refresh?.signal ? AbortSignal.any([controller.signal, refresh.signal]) : controller.signal;
    active = controller;
    setPending(true);
    setError(undefined);
    try {
      const result = await load(filter, used.at(-1), signal);
      if (signal.aborted) return;
      cursors = used;
      if (!refresh) onPageChange?.();
      setPage(used.length - 1);
      setRows(result.rows);
      setNext(result.next);
      setRefreshError(undefined);
    } catch (failure) {
      if (!signal.aborted) {
        if (refresh) {
          setRefreshError(errorText(failure));
          throw failure;
        }
        setError(errorText(failure));
      }
    } finally {
      if (!controller.signal.aborted) setPending(false);
    }
  }

  createEffect(key, (filter) => {
    cursors = [undefined];
    setPage(0);
    setRows([]);
    setNext(undefined);
    setRefreshError(undefined);
    onPageChange?.();
    void request(filter, cursors);
  });

  return {
    rows,
    setRows,
    pending,
    error,
    refreshError,
    refresh: (signal?: AbortSignal) => request(key(), cursors, { signal }),
    pagination: () => ({
      hasPrevious: page() > 0,
      hasNext: next() !== undefined && !refreshError(),
      onPrevious: () => void request(key(), cursors.slice(0, -1)),
      onNext: () => void request(key(), [...cursors, next()]),
      pending: pending(),
      status: `Page ${page() + 1}`,
    }),
  };
}
