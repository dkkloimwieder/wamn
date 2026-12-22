import { createMemo, createSignal, onCleanup, Show, untrack, type Component } from "solid-js";
import { tableMessages, TablePagination, type TablePaginationProps } from "@wfe/components/table";
import {
  createTableCore,
  DisplayTable,
  type TableColumnAlignments,
  type NativeColumnDef,
} from "@wfe/components/table/core";
import { controlsPane } from "@wfe/components/table/controls-pane";
import { columnVisibility } from "@wfe/components/table/column-visibility";
import { details, useTableDetail } from "@wfe/components/table/details";
import { Badge, Icon, IconButton, ValueDisplay, type ValueFormat } from "@wfe/components";
import { Button, FieldError } from "@wfe/components/fields";
import type { Outcome } from "@wamn/web-runtime";
import type { UserListResult } from "./control-client";
import { errorMessage, value } from "./outcome";

export function createLoad() {
  const [trouble, setTrouble] = createSignal<string>();
  let mounted = true;
  onCleanup(() => {
    mounted = false;
  });
  const active = () => mounted;
  const run = (load: (current: () => boolean) => Promise<unknown>) => {
    let cancelled = false;
    const current = () => active() && !cancelled;
    void untrack(() => load(current)).catch((error: unknown) => {
      if (current()) setTrouble(errorMessage(error));
    });
    return () => {
      cancelled = true;
    };
  };
  return { active, trouble, setTrouble, run };
}

export function createWrite({ active, setTrouble }: ReturnType<typeof createLoad>, refresh: () => Promise<unknown>) {
  const [pending, setPending] = createSignal(false);
  const write = async (invoke: () => Promise<Outcome<unknown>>) => {
    if (pending()) return;
    setPending(true);
    setTrouble(undefined);
    try {
      value(await invoke());
      await refresh();
    } catch (error) {
      if (active()) setTrouble(errorMessage(error));
    } finally {
      if (active()) setPending(false);
    }
  };
  return { pending, write };
}

type ListPage = Pick<UserListResult, "next_cursor" | "total">;

interface ServerPage<Row, Cursor> extends Omit<ListPage, "next_cursor"> {
  readonly rows: readonly Row[];
  readonly next_cursor: Cursor | Extract<ListPage["next_cursor"], null>;
  readonly restarted?: boolean;
}

/** Keep accepted pages and cursor history in the application. */
export function createServerPage<Row, Cursor = NonNullable<ListPage["next_cursor"]>>(
  load: (input: { limit: number; cursor?: Cursor }) => Promise<ServerPage<Row, Cursor>>,
) {
  const [rows, setRows] = createSignal<readonly Row[]>([]);
  const [cursors, setCursors] = createSignal<readonly (Cursor | undefined)[]>([undefined]);
  const [next, setNext] = createSignal<ServerPage<Row, Cursor>["next_cursor"]>(null);
  const [total, setTotal] = createSignal<ListPage["total"]>(null);
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  let generation = 0;
  let active = true;
  onCleanup(() => {
    active = false;
    generation++;
  });
  const restart = () => {
    generation++;
    setCursors([undefined]);
    setNext(null);
    setTotal(null);
    setError(undefined);
    setPending(false);
  };
  /** A new filter shows none of the old filter's rows. */
  const reset = () => {
    restart();
    setRows([]);
  };
  const request = async (history: readonly (Cursor | undefined)[]) => {
    if (!active) return;
    const current = ++generation;
    setPending(true);
    setError(undefined);
    try {
      const cursor = history[history.length - 1];
      const result = await load({ limit: 25, ...(cursor === undefined ? {} : { cursor }) });
      if (current !== generation) return;
      setRows(result.rows);
      setCursors(result.restarted ? [undefined] : history);
      setNext(() => result.next_cursor);
      setTotal(result.total);
      return result;
    } catch (failure) {
      if (current === generation) setError(errorMessage(failure));
      throw failure;
    } finally {
      if (current === generation) setPending(false);
    }
  };
  const refresh = () => {
    restart();
    return request([undefined]);
  };
  const pagination = (): TablePaginationProps => ({
    hasPrevious: cursors().length > 1,
    hasNext: next() != null,
    pending: pending(),
    status: `Page ${cursors().length}`,
    ...(total() == null ? {} : { totalRows: total()! }),
    onPrevious: () => {
      if (!pending() && cursors().length > 1) void request(cursors().slice(0, -1)).catch(() => {});
    },
    onNext: () => {
      const cursor = next();
      if (!pending() && cursor != null) void request([...cursors(), cursor]).catch(() => {});
    },
  });
  return { rows, refresh, reset, pagination, error };
}

/** Application-owned rows and columns, presented by the shared table. */
export function Records<Row>(props: {
  id: string;
  title: string;
  embedded?: boolean;
  rows: readonly Row[];
  rowKey: (row: Row) => string;
  columns: readonly NativeColumnDef<Row>[];
  alignment?: TableColumnAlignments;
  formats?: Readonly<Record<string, ValueFormat | "badge">>;
  cells?: Readonly<Record<string, Component<{ row: Row }>>>;
  details?: Component<{ row: Row }>;
  create?: { label: string; run: () => void; disabled?: boolean };
  refresh: () => unknown | Promise<unknown>;
  paging?: { pagination: () => TablePaginationProps; error: () => string | undefined };
}) {
  const [trouble, setTrouble] = createSignal<string>();
  const [refreshing, setRefreshing] = createSignal(false);
  const refresh = async () => {
    if (refreshing()) return;
    setRefreshing(true);
    setTrouble(undefined);
    try {
      await props.refresh();
    } catch (error) {
      setTrouble(errorMessage(error));
    } finally {
      setRefreshing(false);
    }
  };
  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  const Details = untrack(() => props.details);
  const rowDetails = Details
    ? {
        expanded: (id: string) => expanded().has(id),
        onExpandedChange: (id: string, open: boolean) =>
          setExpanded((previous) => {
            const next = new Set(previous);
            if (open) next.add(id);
            else next.delete(id);
            return next;
          }),
        render: (id: string) => (
          <Show when={props.rows.find((row) => props.rowKey(row) === id)} keyed>
            {(row) => <Details row={row} />}
          </Show>
        ),
      }
    : undefined;
  const child = useTableDetail();
  const pageSize = 25;
  const [requestedPage, setPage] = createSignal(0);
  const pageCount = createMemo(() => Math.max(1, Math.ceil(props.rows.length / pageSize)));
  const page = createMemo(() => Math.min(requestedPage(), pageCount() - 1));
  const rows = createMemo(() =>
    props.paging ? props.rows : props.rows.slice(page() * pageSize, (page() + 1) * pageSize),
  );
  const columns = untrack(() => props.columns);
  const pagination = (): TablePaginationProps =>
    props.paging?.pagination() ?? {
      hasPrevious: page() > 0,
      hasNext: page() + 1 < pageCount(),
      onPrevious: () => setPage(page() - 1),
      onNext: () => setPage(page() + 1),
      status: `Page ${page() + 1} of ${pageCount()}`,
      totalRows: props.rows.length,
    };
  const table = createTableCore<Row>({
    source: {
      ids: () => rows().map(props.rowKey),
      get: (id) => rows().find((row) => props.rowKey(row) === id),
    },
    columns,
    features: [
      controlsPane({
        class: "table-component",
        get fill() {
          return !child && !props.embedded;
        },
        defaultControlsCollapsed: true,
        controlsEnabled: !child,
        get label() {
          return props.title;
        },
        get resultsLabel() {
          return props.title + " results";
        },
        get resultsHeader() {
          return props.title;
        },
        get resultsHeaderAction() {
          return (
            <Show when={props.create}>
              {(action) => (
                <Button disabled={action().disabled} onClick={() => action().run()}>
                  {action().label}
                </Button>
              )}
            </Show>
          );
        },
        get footerEnabled() {
          return !child || props.rows.length > pageSize;
        },
      }),
      columnVisibility(),
      details({ rowDetails }),
      () => ({
        toolbar: () =>
          child ? undefined : (
            <IconButton aria-label="Refresh results" disabled={refreshing()} onClick={() => void refresh()}>
              <Icon name="refresh" />
            </IconButton>
          ),
        footer: () => tableMessages.pageRecordCount(rows().length, pagination().totalRows),
        footerActions: () => <TablePagination {...pagination()} />,
      }),
    ],
  });
  const pagingMessage = () => {
    const message = props.paging?.error();
    return message === trouble() ? undefined : message;
  };
  return (
    <>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={pagingMessage()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <DisplayTable
        table={table}
        accessibleLabel={props.title}
        cellWrap="ellipsis"
        minWidth="100%"
        width={table.getVisibleColumns().reduce((sum, column) => sum + column.getSize(), 0)}
        columnAlignment={props.alignment}
        renderCell={(cell) => {
          const id = cell.column.id;
          const Cell = props.cells?.[id];
          const format = props.formats?.[id];
          if (Cell)
            return (
              <Show when={cell.row.original} keyed>
                {(row) => <Cell row={row} />}
              </Show>
            );
          if (format === "badge")
            return <Show when={cell.getValue<string>()}>{(value) => <StateBadge value={value()} />}</Show>;
          if (format) return <ValueDisplay value={cell.getValue()} format={format} />;
          return <>{String(cell.getValue() ?? "")}</>;
        }}
      />
    </>
  );
}

export function StateBadge(props: { value: string }) {
  return <Badge tone={props.value === "inactive" ? "warning" : "neutral"}>{props.value}</Badge>;
}
