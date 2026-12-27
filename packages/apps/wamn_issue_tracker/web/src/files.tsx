import { createSignal, For, Show } from "solid-js";
import { FileInput } from "@wfe/components/file-input";
import { type JsonValue } from "@wamn/web-runtime";
import { upload, type ReadOptions } from "./client";
import { Action, IssueDate } from "./fields";
import { memberName, pages, type Screen } from "./data";
import { LoadMore } from "./work";

const binding = "files";

async function fileRefusal(screen: Screen, response: Response) {
  const body = (await response.json().catch(() => undefined)) as
    { error?: { code?: string; message?: string; detail?: JsonValue } } | undefined;
  await screen.client.report({
    status: "refused",
    code: body?.error?.code ?? null,
    text: body?.error?.message ?? (body?.error?.code ? undefined : `File request failed (HTTP ${response.status}).`),
    detail: body?.error?.detail ?? null,
  });
}

export function IssueFiles(props: { screen: Screen; id: string }) {
  const { screen } = props;
  const { client } = screen;
  const attachment = client.submission();
  const [detachments, setDetachments] = createSignal<
    ReadonlyMap<string, { name: string; submission: ReturnType<typeof client.submission> }>
  >(new Map());
  const [selected, setSelected] = createSignal<File[]>([]);
  const [uploaded, setUploaded] = createSignal<{ id: string; name: string }>();
  const [pending, setPending] = createSignal(false);
  const [detached, setDetached] = createSignal<readonly { id: string; name: string }[]>([]);
  const filesUrl = screen.href("api/files");
  const app = screen.mount.split("/").filter(Boolean).at(-1)!;
  async function readLinks(issue_id: string, cursor?: string, options?: ReadOptions) {
    const list = await client.call("issue.files", { issue_id, ...(cursor ? { after_cursor: cursor } : {}) }, options);
    if (list.status !== "completed") return;
    const { rows } = list.value;
    return { rows, next: rows.length === 100 ? rows.at(-1)?.cursor : undefined };
  }
  const page = pages(
    () => ({ issue_id: props.id, allowed: client.holds("issue.files"), lookup: client.holds("file.lookup") }),
    async ({ issue_id, allowed, lookup }, cursor, options) => {
      if (!allowed) return;
      const links = await readLinks(issue_id, cursor, options);
      if (!links || options.signal.aborted || (options.background && document.hidden)) return;
      const { rows } = links;
      const details =
        lookup && rows.length
          ? await client.call("file.lookup", { ids: rows.map((row) => row.file_id) }, options)
          : undefined;
      if (options.background && details && details.status !== "completed") return;
      const files = details?.status === "completed" ? details.value.files : [];
      return {
        rows: rows.map((row) => ({ ...row, name: files.find((file) => file.id === row.file_id)?.name ?? row.file_id })),
        next: links.next,
      };
    },
  );

  client.follow("issue.files", page.reload);
  async function transfer(work: () => Promise<void>) {
    if (pending()) return;
    setPending(true);
    try {
      await work();
    } catch (failure) {
      client.setNotice(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setPending(false);
    }
  }

  const offerDelete = (id: string, name: string) => setDetached((previous) => [...previous, { id, name }]);
  async function attach() {
    let file = uploaded();
    const firstAttempt = !file;
    if (!file) {
      const selection = selected()[0];
      if (!selection) return;
      const query = new URLSearchParams({ binding, name: selection.name });
      const response = await fetch(`${filesUrl}?${query}`, {
        method: "POST",
        body: selection,
        credentials: "include",
        headers: { "Content-Type": selection.type || "application/octet-stream" },
      });
      if (!response.ok) return fileRefusal(screen, response);
      const { file_id } = (await response.json()) as { file_id: string };
      file = { id: file_id, name: selection.name };
      setSelected([]);
      setUploaded(file);
    }
    const input = { issue_id: props.id, file_id: file.id };
    let result = await attachment.call("issue.attach_file", input);
    if (firstAttempt && result.status === "uncertain") result = await attachment.call("issue.attach_file", input);
    if (result.status !== "uncertain") setUploaded(undefined);
    if (result.status === "refused") {
      if (result.code !== "invalid_reference") offerDelete(file.id, file.name);
      return;
    }
    await page.refresh();
  }

  async function download(id: string, name: string) {
    const response = await fetch(`${filesUrl}/${encodeURIComponent(id)}`, { credentials: "include" });
    if (!response.ok) return fileRefusal(screen, response);
    const url = URL.createObjectURL(await response.blob());
    const link = document.createElement("a");
    link.href = url;
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  }

  async function detach(id: string, name: string) {
    const detachment = detachments().get(id) ?? { name, submission: client.submission() };
    const result = await detachment.submission.call("issue.detach_file", { issue_id: props.id, file_id: id });
    setDetachments((previous) => {
      const next = new Map(previous);
      if (result.status === "uncertain") next.set(id, detachment);
      else next.delete(id);
      return next;
    });
    if (result.status === "completed") {
      offerDelete(id, name);
      page.refresh();
    }
  }

  async function remove(id: string) {
    const result = await client.call("file.delete", { app, binding, file_id: id });
    if (result.status === "completed") setDetached((previous) => previous.filter((file) => file.id !== id));
  }

  return (
    <>
      <ul>
        <For each={page.rows()} keyed={(row) => row.file_id}>
          {(row) => (
            <li class="tracker-file">
              <span>
                {row().name} · {memberName(screen.lookups.members(), row().created_by)} ·{" "}
                <IssueDate value={row().created_at} />
              </span>
              <Action
                client={client}
                operation="file.get"
                disabled={pending()}
                onClick={() => void transfer(() => download(row().file_id, row().name))}
              >
                Download
              </Action>
              <Action
                client={client}
                operation="issue.detach_file"
                disabled={pending()}
                onClick={() => void transfer(() => detach(row().file_id, row().name))}
              >
                Detach
              </Action>
            </li>
          )}
        </For>
        <For each={[...detachments()].filter(([id]) => !page.rows().some((row) => row.file_id === id))}>
          {([id, { name }]) => (
            <li class="tracker-file">
              <span>{name}</span>
              <Action
                client={client}
                operation="issue.detach_file"
                disabled={pending()}
                onClick={() => void transfer(() => detach(id, name))}
              >
                Retry detach
              </Action>
            </li>
          )}
        </For>
      </ul>
      <LoadMore page={page} />
      <Show when={client.holds("issue.attach_file") && (uploaded() || client.holds(upload))}>
        <div class="tracker-editor">
          <Show when={!uploaded()}>
            <FileInput
              label="File to attach"
              files={selected()}
              onFilesChange={(files) => setSelected(files.slice(-1))}
              disabled={pending()}
            />
          </Show>
          <Action
            client={client}
            operation={uploaded() ? "issue.attach_file" : upload}
            disabled={pending() || (!uploaded() && !selected().length)}
            onClick={() => void transfer(attach)}
          >
            {uploaded() ? "Retry attachment" : "Upload and attach"}
          </Action>
        </div>
      </Show>
      <Show when={client.holds("file.delete") && detached().length}>
        <ul>
          <For each={detached()}>
            {(file) => (
              <li>
                {file.name} is unattached.
                <Action
                  client={client}
                  operation="file.delete"
                  disabled={pending()}
                  onClick={() => void transfer(() => remove(file.id))}
                >
                  Delete file
                </Action>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </>
  );
}
