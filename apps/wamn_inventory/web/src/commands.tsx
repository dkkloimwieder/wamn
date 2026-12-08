import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { InlineAlert } from "@wfe/components/display";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import type { Client, PreparedPost } from "./client";
import { OpenDialog } from "./open-dialog";
import { AdjustDialog, SplitDialog } from "./quantity-dialogs";
import { createPosting, noChoice, postingHeader, PostingButton, PostingDialog, type RefreshStock } from "./posting-dialog";
import {
  allRows,
  inventoryPath,
  loadOnce,
  stockLocations,
  stockStatuses,
  type Screen,
  type PostingRow,
  type StockLookups,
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
const adjust = { name: "inventory.adjust", label: "Adjust", flag: "adjust" } as const;
const split = { name: "inventory.split", label: "Split", flag: "split" } as const;
const stockActions = [actions[0], actions[1], adjust, split, actions[2]];
type StockAction = (typeof stockActions)[number];

function commandReason(
  action: StockAction,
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

type LocationRows = ReturnType<typeof stockLocations>;

export function stockCommands(props: {
  screen: Screen;
  rows: () => readonly StockRow[];
  statuses: () => readonly StockStatus[] | undefined;
  locations?: LocationRows;
  refresh: RefreshStock;
  refreshCreated?: RefreshStock;
  single?: boolean;
}) {
  let mounted = true;
  onCleanup(() => {
    mounted = false;
  });
  const refresh: RefreshStock = (ids, signal) => (mounted ? props.refresh : props.screen.refreshPage)(ids, signal);
  return () => (
    <div class="inventory-controls">
      <For each={stockActions.filter((action) =>
        action.name === "inventory.merge" ? !props.single : action.name !== "inventory.split" || props.rows().length === 1,
      )}>
        {(action) => {
          const reason = createMemo(() =>
            commandReason(action, props.rows(), props.statuses(), props.screen.client.holds),
          );
          return (
            <PostingButton
              label={action.label}
              reason={reason()}
              onOpen={(trigger) => {
                const rows = props.rows();
                const statuses = props.statuses() ?? [];
                props.screen.showDialog(() => {
                  if (action.name === "inventory.adjust") {
                    return <AdjustDialog screen={props.screen} rows={rows} trigger={trigger} refresh={refresh} />;
                  }
                  if (action.name === "inventory.split") {
                    const row = rows[0]!;
                    return (
                      <SplitDialog
                        screen={props.screen}
                        row={row}
                        trigger={trigger}
                        refresh={(ids, signal) =>
                          props.refreshCreated && ids.some((id) => id !== row.id)
                            ? props.refreshCreated(ids, signal)
                            : refresh(ids, signal)
                        }
                      />
                    );
                  }
                  return (
                    <CommandDialog
                      action={action}
                      rows={rows}
                      trigger={trigger}
                      screen={props.screen}
                      statuses={statuses}
                      locations={props.locations}
                      refresh={refresh}
                    />
                  );
                });
              }}
            />
          );
        }}
      </For>
    </div>
  );
}

type Draft = { destination: string; reason: string; time: string; memo: string };
type Choice = { value: string; label: string; id?: number };

export function ResumePost(props: {
  saved: PendingPost;
  screen: Screen;
  refresh: RefreshStock;
  lookups?: () => StockLookups | undefined;
}) {
  const saved = props.saved.posting;
  if (saved.operation === "inventory.open") {
    return <OpenDialog screen={props.screen} refresh={props.refresh} saved={saved} lookups={props.lookups} />;
  }
  if (saved.operation === "inventory.adjust") {
    return <AdjustDialog screen={props.screen} rows={props.saved.rows} refresh={props.refresh} saved={saved} />;
  }
  if (saved.operation === "inventory.split") {
    return <SplitDialog screen={props.screen} row={props.saved.rows[0]!} refresh={props.refresh} saved={saved} />;
  }
  const action = actions.find(({ name }) => name === saved.operation);
  if (!action) return;
  const statuses = action.flag === "status_change" ? stockStatuses(props.screen.client) : undefined;
  return (
    <CommandDialog
      action={action}
      rows={props.saved.rows}
      screen={props.screen}
      statuses={statuses?.value() ?? []}
      refresh={props.refresh}
      saved={saved}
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
  saved?: PreparedPost<Action["name"]>;
}) {
  const { client } = props.screen;
  const action = props.action.name;
  const needsReason = action === "inventory.status_change";
  const first = props.rows[0]!;
  const header = postingHeader(props.screen, needsReason, props.saved);
  const posting = createPosting({
    screen: props.screen,
    operation: action,
    refresh: props.refresh,
    saved: props.saved,
    savedRows: props.rows,
  });
  const previous = props.saved?.item.value;
  const line = previous?.line[0];
  const savedStatusId = line && "dst_status_id" in line ? line.dst_status_id : undefined;
  const defaults = {
    destination:
      previous && "dst_inventory_id" in previous
        ? previous.dst_inventory_id
        : line && "dst_location_id" in line
          ? line.dst_location_id
          : savedStatusId !== undefined
            ? String(savedStatusId)
            : noChoice,
    ...header.defaults,
  };
  const [draft, setDraft] = createSignal(defaults);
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
      ...header.fields,
    ],
    submit: { id: "post", label: "Post" },
  } as const satisfies FormDescription<Draft>;

  function preparePost(snapshot: Draft, requestId: string) {
    const lines = props.rows.map((row) => ({ inventory_id: row.id, expected_row_version: row.row_version }));
    const fields = header.value(snapshot);
    switch (action) {
      case "inventory.move":
        return client.preparePost(
          action,
          {
            ...fields,
            line: lines.map((line) => ({ ...line, dst_location_id: snapshot.destination })),
          },
          requestId,
        );
      case "inventory.status_change": {
        const statusId = destinations().find((choice) => choice.value === snapshot.destination)?.id;
        if (statusId === undefined || fields.reason_id === null) return;
        return client.preparePost(
          action,
          {
            ...fields,
            reason_id: fields.reason_id,
            line: lines.map((line) => ({ ...line, dst_status_id: statusId })),
          },
          requestId,
        );
      }
      case "inventory.merge":
        return client.preparePost(
          action,
          { ...fields, dst_inventory_id: snapshot.destination, line: lines },
          requestId,
        );
    }
  }

  const form = createForm({
    values: draft,
    defaults: () => defaults,
    onValuesChange: setDraft,
    validate: (values) => ({
      fields: {
        destination: destination() ? undefined : "Select a destination.",
        ...header.errors(values),
      },
    }),
    onSubmit: async (snapshot) => {
      await posting.post((requestId) => preparePost(snapshot, requestId), props.rows);
      return { ok: true };
    },
  });

  return (
    <PostingDialog
      screen={props.screen}
      operation={action}
      label={props.action.label}
      trigger={props.trigger}
      posting={posting}
    >
      <FormView
        description={description}
        bindings={{
          form,
          choices: {
            destination: () => [{ value: noChoice, label: "Select a destination" }, ...destinations()],
            reason: header.reasonChoices,
          },
          disabled: posting.locked,
          submitHidden: posting.needsResolution,
          submitDisabled: () =>
            posting.locked() || !destination() || !client.holds(action) || (needsReason && draft().reason === noChoice),
        }}
      />
      <Show when={locations?.error() || locationStates?.error() || header.error()}>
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
                  if (action === "inventory.merge") {
                    return row.id === choice.value ? `receives ${props.rows.length - 1} records` : "closes";
                  }
                  const location = action === "inventory.move" ? choice.label : row.location_number;
                  const status = action === "inventory.status_change" ? choice.label : row.status_name;
                  return `${row.quantity} ${row.uom_code} · ${location} · ${status}`;
                };
                return (
                  <tr>
                    <th scope="row">
                      <Show when={!posting.pending()} fallback={row.id}>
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
    </PostingDialog>
  );
}
