import { createSignal, For, onCleanup, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { Dialog, Tooltip } from "@wfe/components";
import { InlineAlert } from "@wfe/components/display";
import { Button } from "@wfe/components/fields";
import type { Outcome } from "@wamn/web-runtime";
import { message, type Command, type PreparedPost, type Result } from "./client";
import { allRows, errorText, inventoryPath, loadOnce, transactionPath, type PostingRow, type Screen } from "./data";

export const noChoice = "none";
export type RefreshStock = Screen["refreshPage"];

export function PostingButton(props: {
  label: string;
  reason?: string;
  onOpen: (trigger: HTMLButtonElement) => void;
}) {
  return (
    <Tooltip openDelay={0} closeDelay={0}>
      <Tooltip.Trigger
        class="inventory-command"
        aria-disabled={props.reason ? "true" : undefined}
        onClick={(event) => {
          if (!props.reason) props.onOpen(event.currentTarget);
        }}
      >
        {props.label}
      </Tooltip.Trigger>
      <Show when={props.reason}>
        {(reason) => (
          <Tooltip.Portal>
            <Tooltip.Content>{reason()}</Tooltip.Content>
          </Tooltip.Portal>
        )}
      </Show>
    </Tooltip>
  );
}

type HeaderDraft = { reason: string; time: string; memo: string };
type PostResult = Result<Command>;
export type PostingRefusal = Extract<Outcome<PostResult>, { status: "refused" }>;
const staleRevisionMessage = "changed since you loaded it";

function refusalDetail(refusal: PostingRefusal) {
  const envelope = refusal.detail;
  const detail = envelope && typeof envelope === "object" && "detail" in envelope ? envelope.detail : envelope;
  return detail && typeof detail === "object" ? detail : undefined;
}

export function refusedField(refusal: PostingRefusal) {
  if (refusal.code !== "invalid_input") return;
  const detail = refusalDetail(refusal);
  if (detail && "field" in detail && typeof detail.field === "string") return detail.field;
}

export function refusedLine(refusal: PostingRefusal, lines: readonly { key: string; inventory_id?: string }[]) {
  if (refusal.code === "stale_revision") {
    const detail = refusalDetail(refusal);
    if (detail && "id" in detail && typeof detail.id === "string") {
      return lines.find((line) => line.inventory_id === detail.id)?.key;
    }
  }
  const field = refusedField(refusal);
  if (!field) return;
  const indexed = lines.find((_line, index) => {
    const path = `value.line[${index}]`;
    return field === path || field.startsWith(`${path}.`);
  });
  if (indexed) return indexed.key;
  if (lines.length === 1 && field.startsWith("value.line[].")) return lines[0]!.key;
}

export function postingHeader(screen: Screen, needsReason: boolean, saved?: PreparedPost) {
  const { client } = screen;
  const previous = saved?.item.value;
  const savedReasonId = previous?.reason_id;
  const defaults = {
    reason: savedReasonId == null ? noChoice : String(savedReasonId),
    time: previous?.occurred_at ?? new Date().toISOString(),
    memo: previous?.memo ?? "",
  };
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
  const fields = [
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
  ] as const;
  function value(snapshot: HeaderDraft) {
    let occurred_at = snapshot.time;
    if (occurred_at !== defaults.time) {
      const editedTime = new Date(occurred_at);
      editedTime.setUTCMilliseconds(0);
      occurred_at = editedTime.toISOString();
    }
    const reasonId = reasonChoices().find((choice) => choice.value === snapshot.reason)?.id ?? null;
    return {
      occurred_at,
      memo: snapshot.memo || null,
      reason_id: reasonId,
    };
  }
  const errors = (snapshot: HeaderDraft) => ({
    reason: needsReason && snapshot.reason === noChoice ? "Select a reason." : undefined,
    time: !snapshot.time ? "Enter a business time." : undefined,
  });
  return { defaults, fields, value, errors, reasonChoices, error: reasons.error };
}

export function createPosting(props: {
  screen: Screen;
  operation: Command;
  refresh: RefreshStock;
  saved?: PreparedPost;
  savedRows?: readonly PostingRow[];
}) {
  const { client } = props.screen;
  let requestId = props.saved?.item.request_id ?? crypto.randomUUID();
  let rows: readonly PostingRow[] = props.savedRows ?? [];
  const [outcome, setOutcome] = createSignal<Outcome<PostResult> | undefined>(
    props.saved ? { status: "uncertain", reason: "The result is not known" } : undefined,
  );
  const [retryRefusal, setRetryRefusal] = createSignal<string>();
  const [refusedOnRow, setRefusedOnRow] = createSignal(false);
  const [refreshError, setRefreshError] = createSignal<string>();
  const [pending, setPending] = createSignal(false);
  const controller = new AbortController();
  onCleanup(() => controller.abort());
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

  let submitted = props.saved;
  async function send(refusedRow?: (refusal: PostingRefusal) => string | undefined) {
    const posting = submitted;
    if (!posting) return;
    const wasUncertain = outcome()?.status === "uncertain";
    setRetryRefusal(undefined);
    const result = await client.sendPost(posting, controller.signal);
    if (controller.signal.aborted) return;
    const permissionDenied = result.status === "refused" && result.code === "permission_denied";
    let rowError: { key: string; message: string } | undefined;
    if (wasUncertain && result.status === "refused") {
      setRetryRefusal(message(result));
    } else {
      if (result.status === "refused") {
        const key = refusedRow?.(result);
        if (key !== undefined) {
          rowError = { key, message: result.code === "stale_revision" ? staleRevisionMessage : message(result) };
        }
        props.screen.rememberPost(undefined, result.code === "unauthenticated");
        submitted = undefined;
        requestId = crypto.randomUUID();
      }
      setRefusedOnRow(!!rowError);
      setOutcome(result);
    }
    if (result.status === "completed") {
      props.screen.rememberPost();
      await updateRows(result.value.inventory.map((row) => row.id));
    }
    if (permissionDenied) void client.loadPermissions();
    return rowError;
  }

  async function run<Value>(task: () => Promise<Value>) {
    if (pending()) return;
    setPending(true);
    try {
      return await task();
    } finally {
      if (!controller.signal.aborted) setPending(false);
    }
  }

  async function post(
    prepare: (requestId: string) => PreparedPost | undefined,
    postedRows: readonly PostingRow[],
    refusedRow?: (refusal: PostingRefusal) => string | undefined,
  ) {
    if (submitted || !client.holds(props.operation)) return;
    const posting = prepare(requestId);
    if (!posting) return;
    submitted = posting;
    rows = postedRows;
    props.screen.rememberPost({ posting, rows });
    setRefusedOnRow(false);
    setOutcome(undefined);
    return run(() => send(refusedRow));
  }

  function reload() {
    void run(async () => {
      const result = outcome();
      const changed = result?.status === "completed" ? result.value.inventory : rows;
      const loaded = await updateRows(changed.map((row) => row.id));
      if (loaded && result?.status !== "completed") props.screen.showDialog();
    });
  }

  const needsResolution = () => {
    const result = outcome();
    return !!result && (result.status !== "refused" || result.code === "stale_revision");
  };
  const locked = () => pending() || needsResolution();
  return {
    post,
    outcome,
    pending,
    locked,
    needsResolution,
    retryRefusal,
    refusedOnRow,
    refreshError,
    reload,
    retry: () => void run(send),
  };
}

export function PostingDialog(props: {
  screen: Screen;
  operation: Command;
  label: string;
  trigger?: HTMLButtonElement;
  posting: ReturnType<typeof createPosting>;
  showRecords?: boolean;
  sourceRecord?: string;
  children: JSX.Element;
}) {
  const { client } = props.screen;
  const { pending, outcome, retry, retryRefusal, refusedOnRow, refreshError, reload } = props.posting;
  const staleOnRow = () => {
    const result = outcome();
    return refusedOnRow() && result?.status === "refused" && result.code === "stale_revision";
  };
  const newRecords = () => {
    const result = outcome();
    return props.showRecords && result?.status === "completed"
      ? result.value.inventory.filter((row) => row.id !== props.sourceRecord)
      : [];
  };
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
          <Dialog.Title>{props.label}</Dialog.Title>
          {props.children}
          <Show when={!refusedOnRow() && outcome()} keyed>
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
                    <Show when={newRecords().length}>
                      <ul aria-label="New inventory">
                        <For each={newRecords()}>
                          {(row) => (
                            <li>
                              <a href={props.screen.href(inventoryPath(row.id))}>{row.id}</a>
                            </li>
                          )}
                        </For>
                      </ul>
                    </Show>
                  </>
                ) : result.status === "uncertain" ? (
                  <>
                    The result is not known{" "}
                    <Button disabled={pending() || !client.holds(props.operation)} onClick={retry}>
                      Send again
                    </Button>
                    <Show when={retryRefusal()}>{(text) => <p>Retry refused. {text()}</p>}</Show>
                  </>
                ) : result.code === "stale_revision" ? (
                  <>
                    {staleRevisionMessage}{" "}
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
          <Show when={staleOnRow()}>
            <Button disabled={pending()} onClick={reload}>
              Reload
            </Button>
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
