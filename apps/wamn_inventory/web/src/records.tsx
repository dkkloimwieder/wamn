import { createMemo, createSignal, onCleanup, Show } from "solid-js";
import { NumberInput, Tabs } from "@wfe/components";
import { InlineAlert } from "@wfe/components/display";
import { Button, Input } from "@wfe/components/fields";
import { SelectField } from "@wfe/components/select";
import { createTable, ReadOnlyTable, TablePagination } from "@wfe/components/table";
import type { Query, Result } from "./client";
import { stockCommands } from "./commands";
import {
  errorText,
  inventoryPath,
  loadOnce,
  readStockRows,
  stockStatuses,
  transactionPath,
  type Effect,
  type Screen,
} from "./data";

const localTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "long" });

function Time(props: { value: string }) {
  return <time datetime={props.value}>{localTime.format(new Date(props.value))}</time>;
}

export function RecordPage(props: { id: string; screen: Screen }) {
  const { client } = props.screen;
  const loaded = loadOnce((signal) => readStockRows(client, [props.id], signal));
  const statuses = stockStatuses(client);
  const [updated, setUpdated] = createSignal<Awaited<ReturnType<typeof readStockRows>>>();
  const rows = () => updated() ?? loaded.value();
  const row = () => rows()?.[0];
  const commandButtons = stockCommands({
    screen: props.screen,
    rows: () => rows() ?? [],
    statuses: statuses.value,
    single: true,
    async refresh(ids, signal) {
      const refreshed = await readStockRows(client, ids, signal);
      if (!signal.aborted) setUpdated(refreshed.filter((row) => row.id === props.id));
    },
  });
  const [tab, setTab] = createSignal("history");
  return (
    <>
      <h1>Inventory {props.id}</h1>
      <Show when={loaded.error() || statuses.error()}>
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error()}
          </InlineAlert>
        )}
      </Show>
      <Show
        when={rows()}
        fallback={
          <Show when={!loaded.error()}>
            <p role="status">Loading record…</p>
          </Show>
        }
      >
        <Show when={row()} fallback={<p>Inventory record not found.</p>}>
          {(current) => (
            <>
              <dl>
                <dt>Inventory number</dt>
                <dd>{current().id}</dd>
                <dt>Item</dt>
                <dd>
                  {current().item_number} · {current().item_name}
                </dd>
                <dt>Revision</dt>
                <dd>{current().item_revision ?? "—"}</dd>
                <dt>Location</dt>
                <dd>{current().location_number}</dd>
                <dt>Quantity</dt>
                <dd>
                  {current().quantity} {current().uom_code}
                </dd>
                <dt>Type</dt>
                <dd>{current().type_name}</dd>
                <dt>Status</dt>
                <dd>{current().status_name}</dd>
                <dt>Row version</dt>
                <dd>{current().row_version}</dd>
              </dl>
              {commandButtons()}
              <Tabs value={tab()} onValueChange={setTab}>
                <Tabs.List aria-label="Inventory details">
                  <Tabs.Trigger value="history">History</Tabs.Trigger>
                  <Tabs.Trigger value="trace">Trace</Tabs.Trigger>
                </Tabs.List>
                <Tabs.Content value="history">
                  <Show when={tab() === "history"}>
                    <Show when={client.holds("inventory.history")} fallback={<p>no access</p>}>
                      <Show when={current()} keyed>
                        {(record) => <History screen={props.screen} id={record.id} unit={record.uom_code} />}
                      </Show>
                    </Show>
                  </Show>
                </Tabs.Content>
                <Tabs.Content value="trace">
                  <Show when={tab() === "trace"}>
                    <Show when={client.holds("inventory.trace")} fallback={<p>no access</p>}>
                      <Show when={current()} keyed>
                        {(record) => <Trace screen={props.screen} id={record.id} />}
                      </Show>
                    </Show>
                  </Show>
                </Tabs.Content>
              </Tabs>
            </>
          )}
        </Show>
      </Show>
    </>
  );
}

function History(props: { screen: Screen; id: string; unit: string }) {
  type HistoryRow = Result<"inventory.history">["rows"][number];
  const [pages, setPages] = createSignal<HistoryRow[][]>([]);
  const [page, setPage] = createSignal(0);
  const [canReadOlder, setCanReadOlder] = createSignal(false);
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const current = () => pages()[page()];

  async function readPage(before_cursor?: string) {
    if (controller.signal.aborted || pending()) return;
    setPending(true);
    setError(undefined);
    try {
      const { rows } = await props.screen.client.value(
        "inventory.history",
        { inventory_id: props.id, ...(before_cursor === undefined ? { newest_first: true } : { before_cursor }) },
        controller.signal,
      );
      if (controller.signal.aborted) return;
      setCanReadOlder(rows.length > 0);
      const previous = pages().slice(0, before_cursor === undefined ? 0 : page() + 1);
      if (before_cursor === undefined || rows.length > 0) {
        setPages([...previous, [...rows].reverse()]);
        setPage(previous.length);
      } else {
        setPages(previous);
      }
    } catch (failure) {
      if (!controller.signal.aborted) setError(errorText(failure));
    } finally {
      if (!controller.signal.aborted) setPending(false);
    }
  }

  function nextPage() {
    const oldest = current()?.at(-1);
    if (oldest) void readPage(oldest.cursor);
  }

  queueMicrotask(() => void readPage());
  return (
    <>
      <Show when={error()}>
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error()}
          </InlineAlert>
        )}
      </Show>
      <Show
        when={current()}
        fallback={
          <Show when={!error()}>
            <p role="status">Loading history…</p>
          </Show>
        }
      >
        {(rows) => (
          <>
            <Effects screen={props.screen} rows={rows().map((row) => row.effect)} view="history" unit={props.unit} />
            <TablePagination
              label="History pages"
              status={`Page ${page() + 1}`}
              hasPrevious={page() > 0}
              hasNext={page() + 1 < pages().length || canReadOlder()}
              pending={pending()}
              onPrevious={() => {
                setError(undefined);
                setPage((value) => value - 1);
              }}
              onNext={nextPage}
            />
          </>
        )}
      </Show>
    </>
  );
}

type Direction = Query<"inventory.trace">["direction"];

function Trace(props: { screen: Screen; id: string }) {
  const [direction, setDirection] = createSignal<Direction>("backward");
  const [depth, setDepth] = createSignal(12);
  const [other, setOther] = createSignal("");
  const [data, setData] = createSignal<Result<"inventory.trace">>();
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const controller = new AbortController();
  onCleanup(() => controller.abort());

  async function read() {
    const requestedDepth = depth();
    if (controller.signal.aborted || pending() || !Number.isInteger(requestedDepth)) return;
    setPending(true);
    setError(undefined);
    setData(undefined);
    try {
      const result = await props.screen.client.value(
        "inventory.trace",
        {
          inventory_id: props.id,
          direction: direction(),
          depth: requestedDepth,
          ...(direction() === "between" ? { target_inventory_id: other().trim() } : {}),
        },
        controller.signal,
      );
      if (!controller.signal.aborted) setData(result);
    } catch (failure) {
      if (!controller.signal.aborted) setError(errorText(failure));
    } finally {
      if (!controller.signal.aborted) setPending(false);
    }
  }

  queueMicrotask(() => void read());
  return (
    <>
      <form
        class="inventory-controls"
        onSubmit={(event) => {
          event.preventDefault();
          void read();
        }}
      >
        <label>
          Direction
          <SelectField
            label="Direction"
            value={direction()}
            choices={[
              { value: "backward", label: "Backward" },
              { value: "forward", label: "Forward" },
              { value: "between", label: "Between records" },
            ]}
            onValueChange={(value) => {
              if (value) setDirection(value as Direction);
            }}
          />
        </label>
        <Show when={direction() === "between"}>
          <label>
            Other inventory number <Input required value={other()} onValueChange={setOther} />
          </label>
        </Show>
        <label>
          Depth
          <NumberInput
            required
            min={0}
            max={32}
            step={1}
            allowEmpty={false}
            value={depth()}
            invalid={!Number.isInteger(depth())}
            onValueChange={(value) => {
              if (value !== undefined) setDepth(value);
            }}
          />
        </label>
        <Button
          type="submit"
          disabled={pending() || !Number.isInteger(depth()) || (direction() === "between" && !other().trim())}
        >
          Trace inventory
        </Button>
      </form>
      <Show when={error()}>
        {(text) => (
          <InlineAlert tone="error" announce="assertive">
            {text()}
          </InlineAlert>
        )}
      </Show>
      <Show when={pending()}>
        <p role="status">Loading trace…</p>
      </Show>
      <Show when={data()}>
        {(result) => (
          <>
            <Show when={result().truncated}>
              <p>The trace shows only part of the result.</p>
            </Show>
            <Effects screen={props.screen} rows={result().effects} view="trace" />
          </>
        )}
      </Show>
    </>
  );
}

export function TransactionPage(props: { id: string; screen: Screen }) {
  const data = loadOnce((signal) =>
    props.screen.client.value("inventory.transaction", { transaction_id: props.id }, signal),
  );
  const first = () => data.value()?.rows[0];
  return (
    <>
      <h1>Transaction{first() ? ` ${first()!.transaction_number}` : ""}</h1>
      <Show when={data.error()}>
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error()}
          </InlineAlert>
        )}
      </Show>
      <Show
        when={data.value()}
        fallback={
          <Show when={!data.error()}>
            <p role="status">Loading transaction…</p>
          </Show>
        }
      >
        {(result) => (
          <Show when={first()} fallback={<p>Transaction not found.</p>}>
            {(header) => (
              <>
                <dl>
                  <dt>Business time</dt>
                  <dd>
                    <Time value={header().occurred_at} />
                  </dd>
                  <dt>Recorded time</dt>
                  <dd>
                    <Time value={header().created_at} />
                  </dd>
                  <dt>Reason</dt>
                  <dd>{header().reason_name ?? "—"}</dd>
                  <dt>Memo</dt>
                  <dd>{header().memo ?? "—"}</dd>
                </dl>
                <Effects rows={result().rows} screen={props.screen} view="transaction" />
              </>
            )}
          </Show>
        )}
      </Show>
    </>
  );
}

function Effects(props: {
  rows: readonly Effect[];
  screen: Screen;
  view: "history" | "trace" | "transaction";
  unit?: string;
}) {
  const hasTimes = props.view !== "transaction";
  const quantity = (text: string) => (props.unit ? `${text} ${props.unit}` : text);
  const columns: [keyof Effect, string][] = [];
  if (hasTimes) columns.push(["occurred_at", "Business time"], ["created_at", "Recorded time"]);
  if (props.view === "transaction") columns.push(["line_number", "Line number"]);
  columns.push(["action_name", "Action"]);
  if (props.view !== "history") columns.push(["inventory_id", "Inventory number"]);
  columns.push(
    ["src_quantity", "Quantity before"],
    ["dst_quantity", "Quantity after"],
    ["src_location_number", "Location before"],
    ["dst_location_number", "Location after"],
    ["src_status_code", "Status before"],
    ["dst_status_code", "Status after"],
  );
  if (props.view === "history") columns.push(["reason_name", "Reason"], ["effect_memo", "Memo"]);
  if (hasTimes) columns.push(["transaction_number", "Transaction number"]);

  const rowsByPosition = createMemo(() => new Map(props.rows.map((row, index) => [String(index), row])));
  const table = createTable<Effect>({
    columns: columns.map(([id, header]) => ({ id, header, accessorKey: id })),
    source: { ids: () => [...rowsByPosition().keys()], get: (id) => rowsByPosition().get(id) },
  });
  return (
    <Show when={props.rows.length} fallback={<p>No effects found.</p>}>
      <ReadOnlyTable
        title="Inventory effects"
        table={table}
        headerEnabled={false}
        footerEnabled={false}
        controls={{ sorting: false, filtering: false, search: false, grouping: false, columnReordering: false }}
        renderCell={(cell) => {
          const row = cell.row.original;
          if (!row) return;
          switch (cell.column.id) {
            case "occurred_at":
              return <Time value={row.occurred_at} />;
            case "created_at":
              return <Time value={row.created_at} />;
            case "inventory_id":
              return (
                <Show when={props.screen.client.holds("inventory.current")} fallback={row.inventory_id}>
                  <a href={props.screen.href(inventoryPath(row.inventory_id))}>{row.inventory_id}</a>
                </Show>
              );
            case "transaction_number":
              return (
                <Show when={props.screen.client.holds("inventory.transaction")} fallback={row.transaction_number}>
                  <a href={props.screen.href(transactionPath(row.transaction_id))}>{row.transaction_number}</a>
                </Show>
              );
            case "src_quantity":
              return quantity(row.src_quantity);
            case "dst_quantity":
              return quantity(row.dst_quantity);
            case "effect_memo":
              return row.effect_memo ?? row.memo ?? "—";
            default:
              return String(cell.getValue() ?? "—");
          }
        }}
      />
    </Show>
  );
}
