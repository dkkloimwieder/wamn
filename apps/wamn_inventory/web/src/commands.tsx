import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Dialog, Tooltip } from "@wfe/components";
import { InlineAlert } from "@wfe/components/display";
import { Button } from "@wfe/components/fields";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import type { Outcome } from "@wamn/web-runtime";
import { message, type Client, type Command, type PreparedPost, type Result } from "./client";
import {
  allRows,
  errorText,
  inventoryPath,
  loadOnce,
  stockLocations,
  stockStatuses,
  transactionPath,
  type Screen,
  type PostingRow,
  type StockRow,
  type StockStatus,
  type PendingPost,
} from "./data";

const actions = [
  { name: "inventory.move", label: "Move", flag: "move" },
  { name: "inventory.status_change", label: "Status", flag: "status_change" },
  { name: "inventory.merge", label: "Merge", flag: "merge" },
] as const;
type Action = (typeof actions)[number];

function commandReason(
  action: Action,
  rows: readonly StockRow[],
  statuses: readonly StockStatus[] | undefined,
  holds: Client["holds"],
): string | undefined {
  if (rows.length === 0) return "Select at least one row.";
  if (rows.length > 100) return "Select no more than 100 rows.";
  if (!holds(action.name)) return "You do not have permission for this command.";
  if (!statuses) return "Inventory statuses are unavailable.";
  if (rows.some((row) => !statuses.find((status) => status.id === row.status_id)?.[action.flag])) {
    return "A selected row’s status does not allow this command.";
  }
  if (action.name === "inventory.move" && rows.some((row) => row.facility_id !== rows[0]!.facility_id)) {
    return "Select rows from one facility.";
  }
  if (action.name === "inventory.merge") {
    if (rows.length < 2) return "Select at least two rows to merge.";
    const first = rows[0]!;
    if (
      rows.some(
        (row) =>
          row.item_id !== first.item_id ||
          row.item_revision_id !== first.item_revision_id ||
          row.uom_id !== first.uom_id ||
          row.location_id !== first.location_id ||
          row.status_id !== first.status_id ||
          row.type_id !== first.type_id,
      )
    )
      return "Select rows with the same item, revision, unit, location, status, and type.";
  }
}

type RefreshStock = Screen["refreshPage"];
type LocationRows = ReturnType<typeof stockLocations>;

export function stockCommands(props: {
  screen: Screen;
  rows: () => readonly StockRow[];
  statuses: () => readonly StockStatus[] | undefined;
  locations?: LocationRows;
  refresh: RefreshStock;
  single?: boolean;
}) {
  let mounted = true;
  onCleanup(() => {
    mounted = false;
  });
  const refresh: RefreshStock = (ids, signal) => (mounted ? props.refresh : props.screen.refreshPage)(ids, signal);
  return () => (
    <div class="inventory-controls">
      <For each={props.single ? actions.slice(0, 2) : actions}>
        {(action) => {
          const reason = createMemo(() =>
            commandReason(action, props.rows(), props.statuses(), props.screen.client.holds),
          );
          return (
            <Tooltip openDelay={0} closeDelay={0}>
              <Tooltip.Trigger
                class="inventory-command"
                aria-disabled={reason() ? "true" : undefined}
                onClick={(event) => {
                  if (reason()) return;
                  const rows = props.rows();
                  const statuses = props.statuses() ?? [];
                  const trigger = event.currentTarget;
                  props.screen.showDialog(() => (
                    <CommandDialog
                      action={action}
                      rows={rows}
                      trigger={trigger}
                      screen={props.screen}
                      statuses={statuses}
                      locations={props.locations}
                      refresh={refresh}
                    />
                  ));
                }}
              >
                {action.label}
              </Tooltip.Trigger>
              <Show when={reason()}>
                {(text) => (
                  <Tooltip.Portal>
                    <Tooltip.Content>{text()}</Tooltip.Content>
                  </Tooltip.Portal>
                )}
              </Show>
            </Tooltip>
          );
        }}
      </For>
    </div>
  );
}

type Draft = { destination: string; reason: string; time: string; memo: string };
type Choice = { value: string; label: string; id?: number };
type PostResult = Result<Command>;
const noChoice = "none";

export function ResumePost(props: { saved: PendingPost; screen: Screen; refresh: RefreshStock }) {
  const action = actions.find(({ name }) => name === props.saved.posting.operation);
  if (!action) return;
  const statuses = action.flag === "status_change" ? stockStatuses(props.screen.client) : undefined;
  return (
    <CommandDialog
      action={action}
      rows={props.saved.rows}
      screen={props.screen}
      statuses={statuses?.value() ?? []}
      refresh={props.refresh}
      saved={props.saved.posting}
    />
  );
}

function CommandDialog(props: {
  action: Action;
  rows: readonly PostingRow[];
  trigger?: HTMLButtonElement;
  screen: Screen;
  statuses: readonly StockStatus[];
  locations?: LocationRows;
  refresh: RefreshStock;
  saved?: PreparedPost;
}) {
  const { client } = props.screen;
  const action = props.action.name;
  const needsReason = action === "inventory.status_change";
  const first = props.rows[0]!;
  let requestId = props.saved?.item.request_id ?? crypto.randomUUID();
  const previous = props.saved?.item.value;
  const line = previous?.line[0];
  const savedStatusId = line && "dst_status_id" in line ? line.dst_status_id : undefined;
  const savedReasonId = previous?.reason_id;
  const defaults = {
    destination:
      previous && "dst_inventory_id" in previous
        ? previous.dst_inventory_id
        : line && "dst_location_id" in line
          ? line.dst_location_id
          : savedStatusId !== undefined
            ? String(savedStatusId)
            : noChoice,
    reason: savedReasonId == null ? noChoice : String(savedReasonId),
    time: previous?.occurred_at ?? new Date().toISOString(),
    memo: previous?.memo ?? "",
  };
  const [draft, setDraft] = createSignal(defaults);
  const [outcome, setOutcome] = createSignal<Outcome<PostResult> | undefined>(
    props.saved ? { status: "uncertain", reason: "The result is not known" } : undefined,
  );
  const [retryRefusal, setRetryRefusal] = createSignal<string>();
  const [refreshError, setRefreshError] = createSignal<string>();
  const [pending, setPending] = createSignal(false);
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const reasons = loadOnce((signal) =>
    allRows((cursor) => client.value("inv_trx_reason.query", cursor ? { cursor } : {}, signal)),
  );
  const reasonChoices = () => {
    const rows = reasons.value() ?? [];
    const choices = [
      { value: noChoice, label: needsReason ? "Select a reason" : "None", id: null },
      ...rows.filter((row) => row.active).map(({ id, name }) => ({ value: String(id), label: name, id })),
    ];
    if (savedReasonId != null && !choices.some((choice) => choice.id === savedReasonId)) {
      const label = rows.find((row) => row.id === savedReasonId)?.name ?? defaults.reason;
      choices.push({ value: defaults.reason, label, id: savedReasonId });
    }
    return choices;
  };
  const locations = action === "inventory.move" ? (props.locations ?? stockLocations(client)) : undefined;
  const locationStates = locations
    ? loadOnce((signal) => allRows((cursor) => client.value("location_status.query", cursor ? { cursor } : {}, signal)))
    : undefined;
  const activeDestinations = (): readonly Choice[] => {
    if (locations) {
      const active = locationStates?.value()?.find((row) => row.code === "active");
      return (
        locations
          .value()
          ?.filter((row) => row.facility_id === first.facility_id && row.status_id === active?.id)
          .map((row) => ({ value: row.id, label: row.number })) ?? []
      );
    }
    if (action === "inventory.status_change") {
      return props.statuses
        .filter((status) => status.active)
        .map(({ id, name }) => ({ value: String(id), label: name, id }));
    }
    return props.rows.map(({ id }) => ({ value: id, label: id }));
  };
  const destinations = (): readonly Choice[] => {
    const choices = activeDestinations();
    const value = defaults.destination;
    if (!props.saved || choices.some((choice) => choice.value === value)) return choices;
    const label =
      action === "inventory.move"
        ? locations?.value()?.find((row) => row.id === value)?.number
        : props.statuses.find((status) => status.id === savedStatusId)?.name;
    return [...choices, { value, label: label ?? value, id: savedStatusId }];
  };
  const destination = createMemo(() => destinations().find((choice) => choice.value === draft().destination));
  const description = {
    id: action,
    fields: [
      {
        field: "destination",
        label:
          action === "inventory.move"
            ? "Destination location"
            : needsReason
              ? "Destination status"
              : "Destination inventory",
        control: "select",
        required: true,
      },
      { field: "reason", label: "Reason", control: "select", required: needsReason },
      {
        field: "time",
        label: "Business time",
        control: "datetime",
        timeFormat: "HH:mm:ss",
        disambiguation: "earlier",
        required: true,
      },
      { field: "memo", label: "Memo", control: "textarea" },
    ],
    submit: { id: "post", label: "Post" },
  } as const satisfies FormDescription<Draft>;

  async function updateRows(ids: readonly string[]) {
    setRefreshError(undefined);
    try {
      await props.refresh(ids, controller.signal);
      return !controller.signal.aborted;
    } catch (failure) {
      if (!controller.signal.aborted) setRefreshError(errorText(failure));
      return false;
    }
  }

  function preparePost(snapshot: Draft) {
    const lines = props.rows.map((row) => ({ inventory_id: row.id, expected_row_version: row.row_version }));
    let occurred_at = snapshot.time;
    if (occurred_at !== defaults.time) {
      const editedTime = new Date(occurred_at);
      editedTime.setUTCMilliseconds(0);
      occurred_at = editedTime.toISOString();
    }
    const reasonId = reasonChoices().find((choice) => choice.value === snapshot.reason)?.id ?? null;
    const header = {
      occurred_at,
      memo: snapshot.memo || null,
      reason_id: reasonId,
    };
    switch (action) {
      case "inventory.move":
        return client.preparePost(
          action,
          {
            ...header,
            line: lines.map((line) => ({ ...line, dst_location_id: snapshot.destination })),
          },
          requestId,
        );
      case "inventory.status_change": {
        const statusId = destinations().find((choice) => choice.value === snapshot.destination)?.id;
        if (statusId === undefined || reasonId === null) return;
        return client.preparePost(
          action,
          {
            ...header,
            reason_id: reasonId,
            line: lines.map((line) => ({ ...line, dst_status_id: statusId })),
          },
          requestId,
        );
      }
      case "inventory.merge":
        return client.preparePost(
          action,
          { ...header, dst_inventory_id: snapshot.destination, line: lines },
          requestId,
        );
    }
  }

  let submitted = props.saved;
  async function send() {
    const posting = submitted;
    if (!posting) return;
    const wasUncertain = outcome()?.status === "uncertain";
    setRetryRefusal(undefined);
    const result = await client.sendPost(posting, controller.signal);
    if (controller.signal.aborted) return;
    const permissionDenied = result.status === "refused" && result.code === "permission_denied";
    if (wasUncertain && result.status === "refused") {
      setRetryRefusal(message(result));
    } else {
      setOutcome(result);
      if (result.status === "refused") {
        props.screen.rememberPost(undefined, result.code === "unauthenticated");
        submitted = undefined;
        requestId = crypto.randomUUID();
      }
    }
    if (result.status === "completed") {
      props.screen.rememberPost();
      await updateRows(result.value.inventory.map((row) => row.id));
    }
    if (permissionDenied) void client.loadPermissions();
  }

  async function run(task: () => Promise<void>) {
    if (pending()) return;
    setPending(true);
    try {
      await task();
    } finally {
      if (!controller.signal.aborted) setPending(false);
    }
  }

  const form = createForm({
    values: draft,
    defaults: () => defaults,
    onValuesChange: setDraft,
    validate: (values) => ({
      fields: {
        destination: destination() ? undefined : "Select a destination.",
        reason: needsReason && values.reason === noChoice ? "Select a reason." : undefined,
        time: !values.time ? "Enter a business time." : undefined,
      },
    }),
    onSubmit: async (snapshot) => {
      if (!submitted && client.holds(action)) {
        submitted = preparePost(snapshot);
        if (submitted) {
          props.screen.rememberPost({ posting: submitted, rows: props.rows });
          setOutcome(undefined);
          await run(send);
        }
      }
      return { ok: true };
    },
  });

  function reload() {
    void run(async () => {
      const result = outcome();
      const changed = result?.status === "completed" ? result.value.inventory : props.rows;
      const loaded = await updateRows(changed.map((row) => row.id));
      if (loaded && result?.status !== "completed") props.screen.showDialog();
    });
  }

  const needsResolution = () => {
    const result = outcome();
    return !!result && (result.status !== "refused" || result.code === "stale_revision");
  };
  const locked = () => pending() || needsResolution();
  const mergeQuantity = action === "inventory.merge" ? sumQuantities(props.rows.map((row) => row.quantity)) : "";
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !pending()) props.screen.showDialog();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay />
        <Dialog.Content
          class="inventory-dialog"
          restoreFocus={props.trigger}
          onEscapeKeyDown={(event) => {
            if (pending()) event.preventDefault();
          }}
        >
          <Dialog.Title>{props.action.label}</Dialog.Title>
          <FormView
            description={description}
            bindings={{
              form,
              choices: {
                destination: () => [{ value: noChoice, label: "Select a destination" }, ...destinations()],
                reason: reasonChoices,
              },
              disabled: locked,
              submitHidden: needsResolution,
              submitDisabled: () =>
                locked() || !destination() || !client.holds(action) || (needsReason && draft().reason === noChoice),
            }}
          />
          <Show when={locations?.error() || locationStates?.error() || reasons.error()}>
            {(error) => (
              <InlineAlert tone="error" announce="assertive">
                {error()}
              </InlineAlert>
            )}
          </Show>
          <div class="inventory-table">
            <table aria-label="Posting preview">
              <thead>
                <tr>
                  <th>Inventory number</th>
                  <th>Now</th>
                  <th>After posting</th>
                </tr>
              </thead>
              <tbody>
                <For each={props.rows}>
                  {(row) => {
                    const before = () =>
                      `${row.quantity} ${row.uom_code} · ${row.location_number} · ${row.status_name}`;
                    const after = () => {
                      const choice = destination();
                      if (!choice) return "Select a destination";
                      if (action === "inventory.merge" && row.id !== choice.value) return "closes";
                      const quantity = action === "inventory.merge" ? mergeQuantity : row.quantity;
                      const location = action === "inventory.move" ? choice.label : row.location_number;
                      const status = action === "inventory.status_change" ? choice.label : row.status_name;
                      return `${quantity} ${row.uom_code} · ${location} · ${status}`;
                    };
                    return (
                      <tr>
                        <th scope="row">
                          <Show when={!pending()} fallback={row.id}>
                            <a href={props.screen.href(inventoryPath(row.id))}>{row.id}</a>
                          </Show>
                        </th>
                        <td>{before()}</td>
                        <td>{after()}</td>
                      </tr>
                    );
                  }}
                </For>
              </tbody>
            </table>
          </div>
          <Show when={outcome()} keyed>
            {(result) => (
              <InlineAlert
                tone={result.status === "completed" ? "success" : "error"}
                announce={result.status === "completed" ? "polite" : "assertive"}
              >
                {result.status === "completed" ? (
                  <>
                    Transaction{" "}
                    <a href={props.screen.href(transactionPath(result.value.transaction_id))}>
                      {result.value.transaction_number}
                    </a>
                  </>
                ) : result.status === "uncertain" ? (
                  <>
                    The result is not known{" "}
                    <Button disabled={pending() || !client.holds(action)} onClick={() => void run(send)}>
                      Send again
                    </Button>
                    <Show when={retryRefusal()}>{(text) => <p>Retry refused. {text()}</p>}</Show>
                  </>
                ) : result.code === "stale_revision" ? (
                  <>
                    changed since you loaded it{" "}
                    <Button disabled={pending()} onClick={reload}>
                      Reload
                    </Button>
                  </>
                ) : (
                  message(result)
                )}
              </InlineAlert>
            )}
          </Show>
          <Show when={props.screen.postSaveError()}>
            {(error) => (
              <InlineAlert tone="error" announce="assertive">
                {error()} <Button onClick={props.screen.signIn}>Try sign-in again</Button>
              </InlineAlert>
            )}
          </Show>
          <Show when={refreshError()}>
            {(error) => (
              <InlineAlert tone="error" announce="assertive">
                {error()}
                <Show when={outcome()?.status === "completed"}>
                  <Button disabled={pending()} onClick={reload}>
                    Reload
                  </Button>
                </Show>
              </InlineAlert>
            )}
          </Show>
          <Dialog.CloseButton aria-label="Close" class="ui-button" disabled={pending()}>
            Close
          </Dialog.CloseButton>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog>
  );
}

function sumQuantities(quantities: readonly string[]): string {
  const digits = quantities.map((quantity) => {
    const [whole = "", fraction = ""] = quantity.split(".");
    return { integer: BigInt(whole + fraction), scale: fraction.length };
  });
  const scale = Math.max(0, ...digits.map((value) => value.scale));
  const total = digits.reduce((sum, value) => sum + value.integer * 10n ** BigInt(scale - value.scale), 0n);
  if (scale === 0) return total.toString();
  const text = total.toString().padStart(scale + 1, "0");
  return `${text.slice(0, -scale)}.${text.slice(-scale)}`;
}
