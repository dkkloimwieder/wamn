import { createSignal, For, onCleanup, Show } from "solid-js";
import { Tabs } from "@wfe/components";
import { InlineAlert } from "@wfe/components/display";
import { Button, Input } from "@wfe/components/fields";
import { TablePagination } from "@wfe/components/table";
import type { Query, Result } from "./client";
import { stockCommands } from "./commands";
import {
  allRows,
  errorText,
  inventoryPath,
  loadOnce,
  pageSize,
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
      if (!signal.aborted) setUpdated(refreshed);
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
  const [page, setPage] = createSignal(0);
  // The read starts at the oldest effect. Keep the scan so paging needs no more reads.
  const history = loadOnce(async (signal) => {
    const effects = await allRows(async (after_cursor) => {
      const { rows } = await props.screen.client.value(
        "inventory.history",
        { inventory_id: props.id, ...(after_cursor ? { after_cursor } : {}) },
        signal,
      );
      return {
        item: rows.map((row) => row.effect),
        next_cursor: rows.length === pageSize ? rows.at(-1)!.cursor : null,
      };
    });
    return effects.reverse();
  });
  const visible = () => history.value()?.slice(page() * pageSize, (page() + 1) * pageSize) ?? [];
  return (
    <>
      <Show when={history.error()}>
        {(error) => (
          <InlineAlert tone="error" announce="assertive">
            {error()}
          </InlineAlert>
        )}
      </Show>
      <Show
        when={history.value()}
        fallback={
          <Show when={!history.error()}>
            <p role="status">Loading history…</p>
          </Show>
        }
      >
        <Effects screen={props.screen} rows={visible()} view="history" unit={props.unit} />
        <TablePagination
          label="History pages"
          status={`Page ${page() + 1}`}
          hasPrevious={page() > 0}
          hasNext={(page() + 1) * pageSize < (history.value()?.length ?? 0)}
          onPrevious={() => setPage((value) => value - 1)}
          onNext={() => setPage((value) => value + 1)}
        />
      </Show>
    </>
  );
}

type Direction = Query<"inventory.trace">["direction"];

function Trace(props: { screen: Screen; id: string }) {
  const [direction, setDirection] = createSignal<Direction>("backward");
  const [depth, setDepth] = createSignal("12");
  const [other, setOther] = createSignal("");
  const [data, setData] = createSignal<Result<"inventory.trace">>();
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const controller = new AbortController();
  onCleanup(() => controller.abort());

  async function read() {
    if (pending()) return;
    setPending(true);
    setError(undefined);
    setData(undefined);
    try {
      const result = await props.screen.client.value(
        "inventory.trace",
        {
          inventory_id: props.id,
          direction: direction(),
          depth: Number(depth()),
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

  void read();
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
          <select onChange={(event) => setDirection(event.currentTarget.value as Direction)}>
            <option value="backward">Backward</option>
            <option value="forward">Forward</option>
            <option value="between">Between records</option>
          </select>
        </label>
        <Show when={direction() === "between"}>
          <label>
            Other inventory number <Input required value={other()} onValueChange={setOther} />
          </label>
        </Show>
        <label>
          Depth <Input type="number" required min="0" max="32" step="1" value={depth()} onValueChange={setDepth} />
        </label>
        <Button type="submit" disabled={pending() || (direction() === "between" && !other().trim())}>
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
  const hasInventory = props.view !== "history";
  const hasNotes = props.view === "history";
  const quantity = (text: string) => (props.unit ? `${text} ${props.unit}` : text);
  return (
    <Show when={props.rows.length} fallback={<p>No effects found.</p>}>
      <div class="inventory-table">
        <table aria-label="Inventory effects">
          <thead>
            <tr>
              <Show when={hasTimes}>
                <th>Business time</th>
                <th>Recorded time</th>
              </Show>
              <Show when={props.view === "transaction"}>
                <th>Line number</th>
              </Show>
              <th>Action</th>
              <Show when={hasInventory}>
                <th>Inventory number</th>
              </Show>
              <th>Quantity before</th>
              <th>Quantity after</th>
              <th>Location before</th>
              <th>Location after</th>
              <th>Status before</th>
              <th>Status after</th>
              <Show when={hasNotes}>
                <th>Reason</th>
                <th>Memo</th>
              </Show>
              <Show when={hasTimes}>
                <th>Transaction number</th>
              </Show>
            </tr>
          </thead>
          <tbody>
            <For each={props.rows}>
              {(row) => (
                <tr>
                  <Show when={hasTimes}>
                    <td>
                      <Time value={row.occurred_at} />
                    </td>
                    <td>
                      <Time value={row.created_at} />
                    </td>
                  </Show>
                  <Show when={props.view === "transaction"}>
                    <td>{row.line_number}</td>
                  </Show>
                  <td>{row.action_name}</td>
                  <Show when={hasInventory}>
                    <td>
                      <Show when={props.screen.client.holds("inventory.current")} fallback={row.inventory_id}>
                        <a href={props.screen.href(inventoryPath(row.inventory_id))}>{row.inventory_id}</a>
                      </Show>
                    </td>
                  </Show>
                  <td>{quantity(row.src_quantity)}</td>
                  <td>{quantity(row.dst_quantity)}</td>
                  <td>{row.src_location_number ?? "—"}</td>
                  <td>{row.dst_location_number ?? "—"}</td>
                  <td>{row.src_status_code ?? "—"}</td>
                  <td>{row.dst_status_code ?? "—"}</td>
                  <Show when={hasNotes}>
                    <td>{row.reason_name ?? "—"}</td>
                    <td>{row.effect_memo ?? row.memo ?? "—"}</td>
                  </Show>
                  <Show when={hasTimes}>
                    <td>
                      <Show when={props.screen.client.holds("inventory.transaction")} fallback={row.transaction_number}>
                        <a href={props.screen.href(transactionPath(row.transaction_id))}>{row.transaction_number}</a>
                      </Show>
                    </td>
                  </Show>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
    </Show>
  );
}
