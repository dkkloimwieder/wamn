import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { InlineAlert } from "@wfe/components/display";
import { Button, Input } from "@wfe/components/fields";
import { SelectField } from "@wfe/components/select";
import { createTable, ReadOnlyTable } from "@wfe/components/table";
import type { Query } from "./client";
import { stockCommands } from "./commands";
import { OpenDialog } from "./open-dialog";
import { PostingButton } from "./posting-dialog";
import {
  cursorPages,
  errorText,
  inventoryPath,
  pageSize,
  readStockRows,
  type Screen,
  type StockLookups,
  type StockRow,
} from "./data";

type Filter = Omit<Query<"inventory.current">, "after_cursor" | "id">;

const columns = [
  { id: "id", header: "Inventory number", accessorKey: "id" },
  { id: "item_number", header: "Item number", accessorKey: "item_number" },
  { id: "item_name", header: "Item name", accessorKey: "item_name" },
  { id: "revision", header: "Revision", accessorKey: "item_revision" },
  { id: "facility", header: "Facility", accessorKey: "facility_number" },
  { id: "location", header: "Location", accessorKey: "location_number" },
  { id: "quantity", header: "Quantity", accessorKey: "quantity" },
  { id: "unit", header: "Unit", accessorKey: "uom_code" },
  { id: "type", header: "Type", accessorKey: "type_name" },
  { id: "status", header: "Status", accessorKey: "status_name" },
] as const;

const all = { value: "all", label: "All" };

export function Stock(props: { screen: Screen; lookups: StockLookups }) {
  const { client } = props.screen;
  const lookups = props.lookups;
  const { facilities, items, locations, statuses } = lookups;
  const [filters, setFilters] = createSignal<Filter>({});
  const [selected, setSelected] = createSignal<Record<string, boolean>>({});
  const [number, setNumber] = createSignal("");
  const [searchPending, setSearchPending] = createSignal(false);
  const [searchError, setSearchError] = createSignal<string>();
  const searchController = new AbortController();
  onCleanup(() => searchController.abort());
  let mounted = true;
  onCleanup(() => {
    mounted = false;
  });

  let needsRefill = false;
  const pages = cursorPages(
    filters,
    async (filter, cursor, signal) => {
      const { rows } = await client.value(
        "inventory.current",
        { ...filter, ...(cursor ? { after_cursor: cursor } : {}) },
        signal,
      );
      return { rows, next: rows.length === pageSize ? rows.at(-1)?.cursor : undefined };
    },
    () => {
      setSelected({});
      needsRefill = false;
    },
  );

  const rowMap = createMemo(() => new Map(pages.rows().map((row) => [row.id, row])));
  const table = createTable<StockRow>({
    source: { ids: () => pages.rows().map((row) => row.id), get: (id) => rowMap().get(id) },
    columns,
  });

  const selectedRows = createMemo(() =>
    pages.rows().filter((row) => Object.hasOwn(selected(), row.id) && selected()[row.id]),
  );

  async function reload(signal?: AbortSignal) {
    await pages.refresh(signal);
    if (signal?.aborted) return;
    needsRefill = false;
    const present = new Set(pages.rows().map((row) => row.id));
    setSelected((previous) => Object.fromEntries(Object.entries(previous).filter(([id]) => present.has(id))));
  }

  async function refreshCreated(ids: readonly string[], signal: AbortSignal) {
    await readStockRows(client, ids, signal);
    if (signal.aborted) return;
    if (mounted) await reload(signal);
    else await props.screen.refreshPage([], signal);
  }

  const commandButtons = stockCommands({
    screen: props.screen,
    rows: selectedRows,
    statuses: statuses.value,
    locations,
    refreshCreated,
    async refresh(ids, signal) {
      const updated = new Map((await readStockRows(client, ids, signal)).map((row) => [row.id, row]));
      if (signal.aborted) return;
      const filter = filters();
      const removed = new Set<string>();
      const before = pages.rows();
      const rows = before.flatMap((row) => {
        const fresh = updated.get(row.id);
        if (!fresh) return [row];
        if (
          (filter.facility_id == null || filter.facility_id === fresh.facility_id) &&
          (filter.location_id == null || filter.location_id === fresh.location_id) &&
          (filter.item_id == null || filter.item_id === fresh.item_id) &&
          (filter.status_id == null || filter.status_id === fresh.status_id)
        )
          return [fresh];
        removed.add(row.id);
        return [];
      });
      pages.setRows(rows);
      setSelected((previous) => Object.fromEntries(Object.entries(previous).filter(([id]) => !removed.has(id))));
      needsRefill ||= before.length === pageSize && removed.size > 0;
      if (needsRefill) await reload(signal);
    },
  });

  async function search(event: SubmitEvent) {
    event.preventDefault();
    const id = number().trim();
    if (!id || searchPending()) return;
    setSearchPending(true);
    setSearchError(undefined);
    try {
      const [row] = await readStockRows(client, [id], searchController.signal);
      if (searchController.signal.aborted) return;
      if (row) props.screen.open(inventoryPath(row.id));
      else setSearchError("No inventory record has that number.");
    } catch (failure) {
      if (!searchController.signal.aborted) setSearchError(errorText(failure));
    } finally {
      if (!searchController.signal.aborted) setSearchPending(false);
    }
  }

  function focusSearch(input: HTMLInputElement) {
    queueMicrotask(() => {
      if (input.isConnected) input.focus();
    });
  }
  const choices = (rows: readonly { id: string; number: string; name: string | null }[] = []) =>
    rows.map((row) => ({ value: row.id, label: row.name ? `${row.number} · ${row.name}` : row.number }));
  const statusChoices = () => [
    { ...all, id: undefined },
    ...(statuses.value()?.map(({ id, name }) => ({ value: String(id), label: name, id })) ?? []),
  ];

  return (
    <>
      <h1>Stock</h1>
      <form class="inventory-controls" onSubmit={(event) => void search(event)}>
        <label>
          Inventory number
          <Input ref={focusSearch} type="search" value={number()} onValueChange={setNumber} />
        </label>
        <Button type="submit" disabled={searchPending() || !number().trim()}>
          Find inventory
        </Button>
      </form>
      <Show when={searchError()}>
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error()}
          </InlineAlert>
        )}
      </Show>
      <div class="inventory-controls" role="group" aria-label="Stock filters">
        <label>
          Facility
          <SelectField
            label="Facility"
            value={filters().facility_id ?? all.value}
            choices={[all, ...choices(facilities.value())]}
            onValueChange={(value) => {
              if (!value) return;
              setFilters(({ facility_id: _facility, location_id: _location, ...rest }) =>
                value === all.value ? rest : { ...rest, facility_id: value },
              );
            }}
          />
        </label>
        <label>
          Location
          <SelectField
            label="Location"
            value={filters().location_id ?? all.value}
            choices={[
              all,
              ...choices(
                locations.value()?.filter((row) => !filters().facility_id || row.facility_id === filters().facility_id),
              ),
            ]}
            onValueChange={(value) => {
              if (!value) return;
              setFilters(({ location_id: _location, ...rest }) =>
                value === all.value ? rest : { ...rest, location_id: value },
              );
            }}
          />
        </label>
        <label>
          Item
          <SelectField
            label="Item"
            value={filters().item_id ?? all.value}
            choices={[all, ...choices(items.value())]}
            onValueChange={(value) => {
              if (!value) return;
              setFilters(({ item_id: _item, ...rest }) => (value === all.value ? rest : { ...rest, item_id: value }));
            }}
          />
        </label>
        <label>
          Status
          <SelectField
            label="Status"
            value={String(filters().status_id ?? all.value)}
            choices={statusChoices()}
            onValueChange={(value) => {
              const choice = statusChoices().find((choice) => choice.value === value);
              if (!choice) return;
              setFilters(({ status_id: _status, ...rest }) =>
                choice.id === undefined ? rest : { ...rest, status_id: choice.id },
              );
            }}
          />
        </label>
      </div>
      <For
        each={[facilities.error(), locations.error(), items.error(), statuses.error(), pages.error()].filter(Boolean)}
      >
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error}
          </InlineAlert>
        )}
      </For>
      <Show when={pages.refreshError()}>
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error()}{" "}
            <Button disabled={pages.pending()} onClick={() => void reload().catch(() => {})}>
              Reload
            </Button>
          </InlineAlert>
        )}
      </Show>
      <ReadOnlyTable
        title="Current stock"
        table={table}
        filterMode="live"
        refreshEnabled={false}
        controlsEnabled={false}
        controls={{
          sorting: false,
          filtering: false,
          search: false,
          grouping: false,
          columnReordering: false,
          alignment: false,
        }}
        pagination={pages.pagination()}
        rowSelection={{
          get selected() {
            return selected();
          },
          onChange: setSelected,
          selectAll: "page",
        }}
        toolbarActions={
          <>
            <PostingButton
              label="Open"
              reason={client.holds("inventory.open") ? undefined : "You do not have permission for this command."}
              onOpen={(trigger) =>
                props.screen.showDialog(() => (
                  <OpenDialog
                    screen={props.screen}
                    trigger={trigger}
                    refresh={refreshCreated}
                    lookups={() => lookups}
                  />
                ))
              }
            />
            <Show when={selectedRows().length === 0}>{commandButtons()}</Show>
          </>
        }
        bulkActions={commandButtons()}
        renderCell={(cell) =>
          cell.column.id === "id" ? (
            <a href={props.screen.href(inventoryPath(cell.row.id))}>{cell.row.id}</a>
          ) : (
            String(cell.getValue() ?? "—")
          )
        }
      />
    </>
  );
}
