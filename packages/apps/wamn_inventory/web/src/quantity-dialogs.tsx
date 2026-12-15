import { createSignal, For, Show } from "solid-js";
import { InlineAlert } from "@wfe/components/display";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import type { PreparedPost } from "./client";
import { inventoryPath, type PostingRow, type Screen } from "./data";
import {
  createPosting,
  postingHeader,
  PostingDialog,
  refusedField,
  refusedLine,
  type RefreshStock,
} from "./posting-dialog";

type DialogProps = {
  screen: Screen;
  trigger?: HTMLButtonElement;
  refresh: RefreshStock;
};

type Header = { reason: string; time: string; memo: string };
type AdjustLine = { key: string; inventory_id: string; now: string; target_quantity: string };
type AdjustDraft = Header & { line: readonly AdjustLine[] };
type SplitDraft = Header & { split_quantity: string };

function QuantityPreview(props: {
  screen: Screen;
  pending: boolean;
  rows: readonly { id: string; now: string; after: string }[];
}) {
  return (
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
            {(row) => (
              <tr>
                <th scope="row">
                  <Show when={!props.pending} fallback={row.id}>
                    <a href={props.screen.href(inventoryPath(row.id))}>{row.id}</a>
                  </Show>
                </th>
                <td>{row.now}</td>
                <td>{row.after}</td>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

export function AdjustDialog(props: DialogProps & {
  rows: readonly PostingRow[];
  saved?: PreparedPost<"inventory.adjust">;
}) {
  const operation = "inventory.adjust";
  const { client } = props.screen;
  const header = postingHeader(props.screen, true, props.saved);
  const posting = createPosting({ ...props, operation, savedRows: props.rows });
  const loaded = props.rows.map((row, index) => [String(index), row] as const);
  const byKey = new Map(loaded);
  const defaults: AdjustDraft = {
    ...header.defaults,
    line: loaded.map(([key, row], index) => ({
      key,
      inventory_id: row.id,
      now: `${row.quantity} ${row.uom_code}`,
      target_quantity: props.saved?.item.value.line[index]?.target_quantity ?? row.quantity,
    })),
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
          { field: "inventory_id", label: "Inventory number", control: "text" },
          { field: "now", label: "Quantity now", control: "text" },
          { field: "target_quantity", label: "Target quantity", control: "decimal", min: "0", required: true },
        ],
      },
    ],
    submit: { id: "post", label: "Post" },
  } as const satisfies FormDescription<AdjustDraft>;
  const form = createForm<AdjustDraft>({
    values: draft,
    defaults: () => defaults,
    onValuesChange: setDraft,
    validate: (values) => ({ fields: header.errors(values) }),
    onSubmit: async (values) => {
      const fields = header.value(values);
      const reason_id = fields.reason_id;
      if (reason_id === null) return { ok: false, errors: { fields: { reason: "Select a reason." } } };
      const rows = values.line.map((line) => byKey.get(line.key)!);
      const refusal = await posting.post(
        (requestId) =>
          client.preparePost(
            operation,
            {
              ...fields,
              reason_id,
              line: values.line.map((line, index) => ({
                inventory_id: rows[index]!.id,
                expected_row_version: rows[index]!.row_version,
                target_quantity: line.target_quantity,
              })),
            },
            requestId,
          ),
        rows,
        (result) => refusedLine(result, values.line),
      );
      if (refusal) return { ok: false, errors: { rows: { line: { [refusal.key]: { row: refusal.message } } } } };
      return { ok: true };
    },
  });

  return (
    <PostingDialog screen={props.screen} operation={operation} label="Adjust" trigger={props.trigger} posting={posting}>
      <FormView
        description={description}
        messages={{ removeRow: "Remove line", removeRowLabel: (_label, line) => `Remove line ${line}` }}
        bindings={{
          form,
          choices: { reason: header.reasonChoices },
          repeated: {
            line: {
              rowKey: (row) => row.key,
              removeEnabled: () => draft().line.length > 1,
              readOnly: (field) => field !== "target_quantity",
            },
          },
          disabled: posting.locked,
          submitHidden: posting.needsResolution,
          submitDisabled: () => posting.locked() || !client.holds(operation),
        }}
      />
      <Show when={header.error()}>
        {(error) => <InlineAlert tone="error" announce="assertive">{error()}</InlineAlert>}
      </Show>
      <QuantityPreview
        screen={props.screen}
        pending={posting.pending()}
        rows={draft().line.map((line) => ({ id: line.inventory_id, now: line.now, after: line.target_quantity || "—" }))}
      />
    </PostingDialog>
  );
}

export function SplitDialog(props: DialogProps & { row: PostingRow; saved?: PreparedPost<"inventory.split"> }) {
  const operation = "inventory.split";
  const { client } = props.screen;
  const row = props.row;
  const header = postingHeader(props.screen, false, props.saved);
  const posting = createPosting({ ...props, operation, savedRows: [row] });
  const defaults: SplitDraft = { ...header.defaults, split_quantity: props.saved?.item.value.split_quantity ?? "" };
  const [draft, setDraft] = createSignal(defaults);
  const description = {
    id: operation,
    fields: [
      ...header.fields,
      { field: "split_quantity", label: "Split quantity", control: "decimal", min: "0", required: true },
    ],
    submit: { id: "post", label: "Post" },
  } as const satisfies FormDescription<SplitDraft>;
  const form = createForm<SplitDraft>({
    values: draft,
    defaults: () => defaults,
    onValuesChange: setDraft,
    validate: (values) => ({ fields: header.errors(values) }),
    onSubmit: async (values) => {
      const refusal = await posting.post(
        (requestId) =>
          client.preparePost(
            operation,
            {
              ...header.value(values),
              inventory_id: row.id,
              expected_row_version: row.row_version,
              split_quantity: values.split_quantity,
            },
            requestId,
          ),
        [row],
        (result) => refusedField(result) === "value.split_quantity" ? "split_quantity" : undefined,
      );
      if (refusal) return { ok: false, errors: { fields: { split_quantity: refusal.message } } };
      return { ok: true };
    },
  });

  return (
    <PostingDialog
      screen={props.screen}
      operation={operation}
      label="Split"
      trigger={props.trigger}
      posting={posting}
      showRecords
      sourceRecord={row.id}
    >
      <FormView
        description={description}
        bindings={{
          form,
          choices: { reason: header.reasonChoices },
          disabled: posting.locked,
          submitHidden: posting.needsResolution,
          submitDisabled: () => posting.locked() || !client.holds(operation),
        }}
      />
      <Show when={header.error()}>
        {(error) => <InlineAlert tone="error" announce="assertive">{error()}</InlineAlert>}
      </Show>
      <QuantityPreview
        screen={props.screen}
        pending={posting.pending()}
        rows={[{
          id: row.id,
          now: `${row.quantity} ${row.uom_code}`,
          after: draft().split_quantity ? `a new record receives ${draft().split_quantity} ${row.uom_code}` : "—",
        }]}
      />
    </PostingDialog>
  );
}
