import { createMemo, createSignal, For, Show } from "solid-js";
import { InlineAlert } from "@wfe/components/display";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import type { Posting, PreparedPost } from "./client";
import {
  allRows,
  loadOnce,
  readStockLookups,
  type Screen,
  type StockLookups,
} from "./data";
import {
  createPosting,
  noChoice,
  postingHeader,
  PostingDialog,
  type PostingRefusal,
  type RefreshStock,
} from "./posting-dialog";

type LineDraft = {
  key: string;
  item_id: string;
  item_revision_id: string;
  location_id: string;
  type_id: string;
  status_id: string;
  quantity: string;
};

type Draft = { reason: string; time: string; memo: string; line: readonly LineDraft[] };
type Choice = { value: string; label: string };
type OpenLine = Posting<"inventory.open">["line"][number];

const operation = "inventory.open";
const noRevision = { value: noChoice, label: "None" };

function numberedChoice(row: { id: string; number: string; name: string | null }) {
  return { value: row.id, label: row.name ? `${row.number} · ${row.name}` : row.number };
}

function idChoice({ id, name }: { id: number; name: string }) {
  return { id, value: String(id), label: name };
}

function labelFor(choices: readonly Choice[], value: string) {
  return choices.find((choice) => choice.value === value)?.label ?? (value === noChoice ? "—" : value);
}

function refusedLine(refusal: PostingRefusal, lines: readonly LineDraft[]) {
  if (refusal.code !== "invalid_input") return;
  const envelope = refusal.detail;
  const detail = envelope && typeof envelope === "object" && "detail" in envelope ? envelope.detail : envelope;
  if (!detail || typeof detail !== "object") return;
  const field = "field" in detail ? detail.field : undefined;
  if (typeof field !== "string") return;
  const indexed = lines.find((_line, index) => {
    const path = `value.line[${index}]`;
    return field === path || field.startsWith(`${path}.`);
  });
  if (indexed) return indexed.key;
  if (lines.length === 1 && field.startsWith("value.line[].")) return lines[0]!.key;
}

export function OpenDialog(props: {
  screen: Screen;
  refresh: RefreshStock;
  lookups?: () => StockLookups | undefined;
  trigger?: HTMLButtonElement;
  saved?: PreparedPost<typeof operation>;
}) {
  const { client } = props.screen;
  const fallback = props.lookups ? undefined : readStockLookups(client);
  const lookups = () => props.lookups?.() ?? fallback;
  const locationStates = loadOnce((signal) =>
    allRows((cursor) => client.value("location_status.query", cursor ? { cursor } : {}, signal)),
  );
  const facilityStates = loadOnce((signal) =>
    allRows((cursor) => client.value("facility_status.query", cursor ? { cursor } : {}, signal)),
  );
  const revisions = loadOnce((signal) =>
    allRows((cursor) => client.value("item_revision.query", cursor ? { cursor } : {}, signal)),
  );
  const revisionStates = loadOnce((signal) =>
    allRows((cursor) => client.value("item_revision_status.query", cursor ? { cursor } : {}, signal)),
  );
  const types = loadOnce((signal) =>
    allRows((cursor) => client.value("inventory_type.query", cursor ? { cursor } : {}, signal)),
  );
  const itemChoices = createMemo(() => (lookups()?.items.value() ?? []).map(numberedChoice));
  const locationChoices = createMemo(() => {
    const activeLocation = locationStates.value()?.find((row) => row.code === "active");
    const activeFacility = facilityStates.value()?.find((row) => row.code === "active");
    if (!activeLocation || !activeFacility) return [];
    const sites = new Map(
      lookups()?.facilities.value()
        ?.filter((row) => row.status_id === activeFacility.id)
        .map(({ id, number }) => [id, number]),
    );
    return (lookups()?.locations.value() ?? []).flatMap((row) => {
      const site = sites.get(row.facility_id);
      return site !== undefined && row.status_id === activeLocation.id
        ? [{ value: row.id, label: `${site} · ${row.number}` }]
        : [];
    });
  });
  const typeChoices = createMemo(() => (types.value() ?? []).filter((row) => !row.composite).map(idChoice));
  const statusChoices = createMemo(() => (lookups()?.statuses.value() ?? []).filter((row) => row.usable).map(idChoice));
  const revisionChoices = (row: LineDraft) => {
    const active = revisionStates.value()?.find((state) => state.code === "active");
    return [
      noRevision,
      ...(revisions.value() ?? [])
        .filter((revision) => revision.item_id === row.item_id && revision.status_id === active?.id)
        .map(({ id, revision }) => ({ value: id, label: revision })),
    ];
  };

  const header = postingHeader(props.screen, true, props.saved);
  const posting = createPosting({
    screen: props.screen,
    operation,
    refresh: props.refresh,
    saved: props.saved,
  });
  let nextKey = 0;
  const createRow = (): LineDraft => ({
    key: String(++nextKey),
    item_id: noChoice,
    item_revision_id: noChoice,
    location_id: noChoice,
    type_id: noChoice,
    status_id: noChoice,
    quantity: "",
  });
  const defaults: Draft = {
    ...header.defaults,
    line: props.saved?.item.value.line.map((line) => ({
      ...line,
      key: String(++nextKey),
      item_revision_id: line.item_revision_id ?? noChoice,
      type_id: String(line.type_id),
      status_id: String(line.status_id),
    })) ?? [createRow()],
  };
  const [draft, setDraft] = createSignal(defaults);
  const description = {
    id: operation,
    fields: [
      ...header.fields,
      {
        field: "line",
        control: "repeat",
        label: "Lines",
        layout: "compact",
        fields: [
          { field: "item_id", control: "select", label: "Item", required: true },
          { field: "item_revision_id", control: "select", label: "Revision" },
          { field: "location_id", control: "select", label: "Location", required: true },
          { field: "type_id", control: "select", label: "Type", required: true },
          { field: "status_id", control: "select", label: "Status", required: true },
          { field: "quantity", control: "decimal", label: "Quantity", min: "0", required: true },
        ],
      },
    ],
    submit: { id: "post", label: "Post" },
  } as const satisfies FormDescription<Draft>;

  const form = createForm<Draft>({
    values: draft,
    defaults: () => defaults,
    onValuesChange: (values) => {
      const previous = new Map(draft().line.map((row) => [row.key, row.item_id]));
      setDraft({
        ...values,
        line: values.line.map((row) =>
          previous.get(row.key) === row.item_id ? row : { ...row, item_revision_id: noChoice },
        ),
      });
    },
    validate: (values) => ({
      fields: header.errors(values),
      rows: {
        line: Object.fromEntries(values.line.map((row) => [row.key, { fields: {
          item_id: row.item_id === noChoice ? "Select an item." : undefined,
          location_id: row.location_id === noChoice ? "Select a location." : undefined,
          type_id: row.type_id === noChoice ? "Select a type." : undefined,
          status_id: row.status_id === noChoice ? "Select a status." : undefined,
          quantity: row.quantity === "" ? "Enter a quantity." : undefined,
        } }])),
      },
    }),
    onSubmit: async (values) => {
      const refusal = await posting.post(
        (requestId) => {
          const fields = header.value(values);
          if (fields.reason_id === null) return;
          const line: OpenLine[] = [];
          for (const row of values.line) {
            const type = typeChoices().find((choice) => choice.value === row.type_id);
            const status = statusChoices().find((choice) => choice.value === row.status_id);
            if (!type || !status) return;
            line.push({
              item_id: row.item_id,
              item_revision_id: row.item_revision_id === noChoice ? null : row.item_revision_id,
              location_id: row.location_id,
              type_id: type.id,
              status_id: status.id,
              quantity: row.quantity,
            });
          }
          return client.preparePost(operation, { ...fields, reason_id: fields.reason_id, line }, requestId);
        },
        [],
        (result) => refusedLine(result, values.line),
      );
      if (refusal) return { ok: false, errors: { rows: { line: { [refusal.key]: { row: refusal.message } } } } };
      return { ok: true };
    },
  });

  return (
    <PostingDialog
      screen={props.screen}
      operation={operation}
      label="Open"
      trigger={props.trigger}
      posting={posting}
      showRecords
    >
      <FormView
        description={description}
        messages={{ addRow: "Add line", removeRow: "Remove line", removeRowLabel: (_label, line) => `Remove line ${line}` }}
        bindings={{
          form,
          choices: { reason: header.reasonChoices },
          repeated: {
            line: {
              rowKey: (row) => row.key,
              createRow,
              maxRows: 100,
              removeEnabled: () => draft().line.length > 1,
              disabled: (field, row) => field === "item_revision_id" && revisionChoices(row).length === 1,
              choices: {
                item_id: () => [{ value: noChoice, label: "Select an item" }, ...itemChoices()],
                item_revision_id: revisionChoices,
                location_id: () => [{ value: noChoice, label: "Select a location" }, ...locationChoices()],
                type_id: () => [{ value: noChoice, label: "Select a type" }, ...typeChoices()],
                status_id: () => [{ value: noChoice, label: "Select a status" }, ...statusChoices()],
              },
            },
          },
          disabled: posting.locked,
          submitHidden: posting.needsResolution,
          submitDisabled: () => posting.locked() || !client.holds(operation),
        }}
      />
      <Show when={header.error() || lookups()?.facilities.error() || lookups()?.items.error() ||
        lookups()?.locations.error() || lookups()?.statuses.error() ||
        locationStates.error() || facilityStates.error() || revisions.error() || revisionStates.error() || types.error()}>
        {(error) => <InlineAlert tone="error" announce="assertive">{error()}</InlineAlert>}
      </Show>
      <div class="inventory-table">
        <table aria-label="Posting preview">
          <thead>
            <tr><th>Item</th><th>Revision</th><th>Location</th><th>Type</th><th>Status</th><th>Quantity</th></tr>
          </thead>
          <tbody>
            <For each={draft().line}>
              {(row) => (
                <tr>
                  <td>{labelFor(itemChoices(), row.item_id)}</td>
                  <td>{labelFor(revisionChoices(row), row.item_revision_id)}</td>
                  <td>{labelFor(locationChoices(), row.location_id)}</td>
                  <td>{labelFor(typeChoices(), row.type_id)}</td>
                  <td>{labelFor(statusChoices(), row.status_id)}</td>
                  <td>{row.quantity || "—"}</td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
    </PostingDialog>
  );
}
