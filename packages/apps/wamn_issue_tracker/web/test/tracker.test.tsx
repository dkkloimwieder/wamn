import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Tracker } from "../src/app";
import type { Operation, Result } from "../src/client";
import type { IssueRow } from "../src/data";
import { operations } from "../src/generated/operations";

const mount = "/project/wamn-issue-tracker/";
const id = "00000000-0000-4000-8000-000000000001";
const user = "00000000-0000-4000-8000-000000000002";

const issue = {
  id,
  number: "ISS000001",
  title: "Confirm the shipment",
  type_id: 4,
  status_id: 1,
  priority_id: 3,
  description: "Original description",
  acceptance_criteria: "",
  assignee_id: null,
  parent_id: null,
  app: null,
  scheduled_start_at: null,
  scheduled_end_at: null,
  actual_start_at: null,
  actual_end_at: null,
  row_version: 1,
};
const issueRow: IssueRow = {
  ...issue,
  cursor: "next-issue",
  type_code: "task",
  type_name: "Task",
  status_code: "backlog",
  status_name: "Backlog",
  priority_code: "normal",
  priority_name: "Normal",
  parent_number: null,
  open_child_count: "0",
  done_child_count: "0",
  cancelled_child_count: "0",
  unsatisfied_blocker_count: "0",
};
const document = {
  id,
  title: "Work instructions",
  body: "Original instructions",
  archived: false,
  row_version: 1,
  created_at: "2026-12-15T13:00:00Z",
  updated_at: "2026-12-15T13:00:00Z",
  created_by: user,
  updated_by: user,
};

const page = (item: unknown[]) => ({ item, next_cursor: null });
type Request = {
  operation: Operation;
  query: URLSearchParams;
  requestId?: string;
  value?: Record<string, unknown>;
  body?: string;
};

function start(
  path: string,
  reply: (request: Request) => Response | Promise<Response> | undefined,
  upload?: () => Response,
) {
  window.history.replaceState({}, "", `${mount}${path}`);
  vi.stubGlobal("fetch", (url: string, options: RequestInit) => {
    if (url === "/password/renew") {
      return Promise.resolve(
        Response.json({
          sub: user,
          expires_at: Date.now() / 1000 + 3600,
          login_expires_at: Date.now() / 1000 + 7200,
        }),
      );
    }
    const target = new URL(url, window.location.origin);
    if (target.pathname === `${mount}api/files` && options.method === "POST" && upload)
      return Promise.resolve(upload());
    const matched = Object.entries(operations).find(
      ([, binding]) =>
        target.pathname === `${mount}api${binding.route.template}` && binding.route.method === options.method,
    );
    if (!matched) throw new Error(`Unexpected request ${url}`);
    const [name, binding] = matched;
    const operation = name as Operation;
    const body = options.body === undefined ? undefined : String(options.body);
    const { request_id, ...fields } = body === undefined ? {} : JSON.parse(body)[0];
    const request = {
      operation,
      query: target.searchParams,
      requestId: request_id,
      value: binding.wrapped ? fields.value : fields,
      body,
    };
    const answer = reply(request);
    if (answer) return Promise.resolve(answer);

    switch (operation) {
      case "issue.get":
        return Promise.resolve(success(issue));
      case "issue.list":
        return Promise.resolve(success({ rows: [] }));
      case "issue_type.query":
        return Promise.resolve(success(page([{ id: 4, code: "task", name: "Task", sort_order: 4 }])));
      case "issue_status.query":
        return Promise.resolve(
          success(
            page([
              {
                id: 1,
                code: "backlog",
                name: "Backlog",
                closed: false,
                completed: false,
                content_required: false,
                sort_order: 1,
              },
            ]),
          ),
        );
      case "issue_priority.query":
        return Promise.resolve(success(page([{ id: 3, code: "normal", name: "Normal", sort_order: 3 }])));
      default:
        throw new Error(`Unexpected operation ${operation}`);
    }
  });

  return render(() => <Tracker org="acme" mount={mount} />);
}

function success(value: unknown, request_id?: string) {
  return Response.json([{ value, request_id }]);
}
function grants(...allowed: Operation[]) {
  return success({ admin: false, permissions: allowed.map((name) => operations[name].reference) });
}

beforeEach(() => {
  HTMLElement.prototype.scrollIntoView = () => {};
  vi.stubGlobal("matchMedia", (media: string) => ({
    media,
    matches: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it.each(["issues", "board"])("T12 hides command actions on the populated %s view for a reader", async (path) => {
  start(path, ({ operation }) => {
    if (operation === "permission.mine")
      return grants("issue.list", "issue.get", ...(path === "board" ? (["issue_status.query"] as const) : []));
    if (operation === "issue.list") return success({ rows: [issueRow] });
  });
  expect(await screen.findByRole("link", { name: /Confirm the shipment/ })).toBeDefined();
  expect(screen.queryByRole("link", { name: "New issue" })).toBeNull();
  expect(screen.queryByRole("button", { name: /move/i })).toBeNull();
  expect(screen.queryByRole("option", { name: "In progress" })).toBeNull();
  expect(screen.queryByRole("option", { name: "Review" })).toBeNull();
});

it("T12 reports a command refusal and updates the actions from permission.mine", async () => {
  let canEdit = true;
  const refusalMessage = "Your tracker permissions changed.";
  start(`issues/${id}`, ({ operation }) => {
    if (operation === "permission.mine") return grants("issue.get", canEdit ? "issue.edit" : "issue.status_change");
    if (operation === "issue.edit") {
      canEdit = false;
      return Response.json(
        {
          error: {
            code: "permission_denied",
            message: refusalMessage,
            detail: { operation: operations["issue.edit"].reference },
          },
        },
        { status: 403 },
      );
    }
  });
  fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
  await screen.findByRole("textbox", { name: "Description" });
  expect(screen.queryByRole("button", { name: "Status" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Save issue" }));
  expect((await screen.findByRole("alert")).textContent).toContain(refusalMessage);
  await waitFor(() => expect(screen.queryByRole("button", { name: "Edit" })).toBeNull());
  expect(screen.queryByRole("button", { name: "Assign to me" })).toBeNull();
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>("button", { name: "Status" }).disabled).toBe(false));
});

it.each(["Reload", "Reapply"] as const)(
  "uses the generated document conflict binding and offers %s",
  async (action) => {
    let current = document;
    let granted = false;
    const writes: Record<string, unknown>[] = [];
    start(`documents/${id}`, ({ operation, requestId, value }) => {
      if (operation === "permission.mine")
        return grants("document.get", "document.update", ...(granted ? (["issue.list"] as const) : []));
      if (operation === "document.get") return success(current);
      if (operation === "document.update") {
        writes.push(value!);
        if (writes.length === 1) {
          current = { ...document, title: "Server title", body: "Revised instructions", row_version: 2 };
          granted = true;
          return Response.json([
            {
              request_id: requestId,
              error: {
                code: "concurrency_conflict",
                detail: { expected_row_version: 1, observed_row_version: 2 },
              },
            },
          ]);
        }
        const change = value!.change as { body?: string };
        current = { ...current, body: change.body ?? current.body, row_version: 3 };
        return success(current, requestId);
      }
    });
    fireEvent.click(await screen.findByRole("button", { name: "Edit document" }));
    const draft = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Body" });
    fireEvent.input(draft, { target: { value: "My draft instructions" } });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Save document" }));
    const comparison = await screen.findByRole("region", { name: "Current server values" });
    expect(screen.getByRole("link", { name: "Issues" })).toBeDefined();
    expect(draft.value).toBe("My draft instructions");
    expect(within(comparison).getByText("Revised instructions")).toBeDefined();
    fireEvent.click(within(comparison).getByRole("button", { name: action }));
    if (action === "Reapply") {
      await waitFor(() =>
        expect(writes.at(-1)).toMatchObject({
          expected_row_version: 2,
          change: { body: "My draft instructions" },
        }),
      );
      expect(await screen.findByText("My draft instructions")).toBeDefined();
    } else {
      expect(await screen.findByText("Revised instructions")).toBeDefined();
      expect(writes).toHaveLength(1);
    }
  },
);

it("reuses document create keys for retries and gives a fresh form its own key", async () => {
  const writes: (string | undefined)[] = [];
  start("documents", ({ operation, requestId, body, value }) => {
    if (operation === "permission.mine") return grants("document.query", "document.create");
    if (operation === "document.query") return success(page([]));
    if (operation === "document.create") {
      writes.push(body);
      if (writes.length === 1 || writes.length === 3) return new Response("", { status: 502 });
      return success({ ...document, id: value?.id }, requestId);
    }
  });
  fireEvent.click(await screen.findByRole("button", { name: "New document" }));
  fireEvent.input(await screen.findByRole("textbox", { name: "Title" }), { target: { value: "New instructions" } });
  flush();
  fireEvent.click(screen.getByRole("button", { name: "Create document" }));
  await screen.findByRole("alert");
  const first = JSON.parse(writes[0]!)[0];
  expect(first.id).toMatch(/^[\da-f]{8}-[\da-f]{4}-7[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/);
  expect(first.idempotency_key).toBeTruthy();
  const retry = screen.getByRole<HTMLButtonElement>("button", { name: "Create document" });
  await waitFor(() => expect(retry.disabled).toBe(false));
  fireEvent.click(retry);
  await waitFor(() => expect(screen.queryByRole("button", { name: "Create document" })).toBeNull());
  expect(writes[1]).toBe(writes[0]);

  const open = screen.getByRole<HTMLButtonElement>("button", { name: "New document" });
  fireEvent.click(open);
  const title = await screen.findByRole("textbox", { name: "Title" });
  fireEvent.input(title, { target: { value: "New instructions" } });
  flush();
  fireEvent.click(screen.getByRole("button", { name: "Create document" }));
  await waitFor(() => expect(writes[2]).toBeDefined());
  await waitFor(() => expect(open.disabled).toBe(false));
  fireEvent.click(open);
  await waitFor(() => expect(screen.queryByRole("button", { name: "Create document" })).toBeNull());
  fireEvent.click(open);
  fireEvent.click(await screen.findByRole("button", { name: "Create document" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "Create document" })).toBeNull());
  const abandoned = JSON.parse(writes[2]!)[0];
  const fresh = JSON.parse(writes[3]!)[0];
  expect(fresh.title).toBe(abandoned.title);
  expect(fresh.id).not.toBe(abandoned.id);
  expect(fresh.idempotency_key).not.toBe(abandoned.idempotency_key);
});

it("retries issue.open with exactly the submitted body after a lost reply", async () => {
  const writes: (string | undefined)[] = [];
  start("issues/new", ({ operation, requestId, body }) => {
    if (operation === "permission.mine") return grants("issue.open", "issue.list", "issue_type.query");
    if (operation === "issue.open") {
      writes.push(body);
      if (writes.length === 1) return new Response("", { status: 502 });
      return success({ id, row_version: 1 }, requestId);
    }
  });
  fireEvent.input(await screen.findByRole("textbox", { name: "Title" }), { target: { value: "New task" } });
  const type = screen.getByRole("combobox", { name: "Type" });
  type.focus();
  fireEvent.keyDown(type, { key: "ArrowDown" });
  fireEvent.click(await screen.findByRole("option", { name: "Task" }));
  const create = screen.getByRole<HTMLButtonElement>("button", { name: "Create issue" });
  await waitFor(() => expect(create.disabled).toBe(false));
  fireEvent.click(create);
  await screen.findByRole("alert");
  await waitFor(() => expect(create.disabled).toBe(false));
  fireEvent.click(create);
  await screen.findByRole("columnheader", { name: "Issue" });
  expect(writes[1]).toBe(writes[0]);
});

it.each(["attached", "missing"])(
  "resolves a lost attach reply with the same submission when the file is %s",
  async (outcome) => {
    const file = { file_id: user, created_at: document.created_at, created_by: user, cursor: user };
    let attached = false;
    const writes: (string | undefined)[] = [];
    start(
      `issues/${id}`,
      ({ operation, body, requestId }) => {
        if (operation === "permission.mine")
          return success({
            admin: false,
            permissions: [
              ...["issue.get", "issue.files", "issue.attach_file", "file.delete"].map(
                (name) => operations[name as Operation].reference,
              ),
              "wamn-control:file/put",
            ],
          });
        if (operation === "issue.files") return success({ rows: attached ? [file] : [] });
        if (operation === "issue.attach_file") {
          writes.push(body);
          if (writes.length === 1) return new Response("", { status: 502 });
          if (outcome === "missing")
            return Response.json([
              { request_id: requestId, error: { code: "invalid_reference", detail: { field: "file" } } },
            ]);
          attached = true;
          return success({ id }, requestId);
        }
      },
      () => Response.json({ file_id: file.file_id }),
    );
    fireEvent.click(await screen.findByRole("tab", { name: "Files" }));
    const files = within(await screen.findByRole("tabpanel", { name: "Files" }));
    const input = files.getByLabelText("File to attach", { selector: "input" });
    fireEvent.change(input, { target: { files: [new File(["content"], "attachment.txt", { type: "text/plain" })] } });
    const upload = files.getByRole<HTMLButtonElement>("button", { name: "Upload and attach" });
    await waitFor(() => expect(upload.disabled).toBe(false));
    fireEvent.click(upload);
    if (outcome === "attached") {
      expect(await files.findByText(new RegExp(file.file_id))).toBeDefined();
    } else {
      await waitFor(() => expect(writes[1]).toBeDefined());
      expect(await files.findByLabelText("File to attach", { selector: "input" })).toBeDefined();
      expect(files.queryByRole("button", { name: "Retry attachment" })).toBeNull();
    }
    expect(writes[1]).toBe(writes[0]);
    expect(screen.queryByRole("button", { name: "Delete file" })).toBeNull();
  },
);

it("recovers both delete offers when two detach replies are lost", async () => {
  const a = "00000000-0000-4000-8000-000000000006";
  const b = "00000000-0000-4000-8000-000000000007";
  const attempts = new Map<string, string | undefined>();
  start(`issues/${id}`, ({ operation, value, body, requestId }) => {
    if (operation === "permission.mine") return grants("issue.get", "issue.files", "issue.detach_file", "file.delete");
    if (operation === "issue.files")
      return success({
        rows: [a, b]
          .filter((id) => !attempts.has(id))
          .map((file_id) => ({
            file_id,
            created_at: document.created_at,
            created_by: user,
            cursor: file_id,
          })),
      });
    if (operation === "issue.detach_file") {
      const fileId = String(value?.file_id);
      if (attempts.has(fileId)) {
        expect(body).toBe(attempts.get(fileId));
        return success({ id }, requestId);
      }
      attempts.set(fileId, body);
      return new Response("", { status: 502 });
    }
  });
  fireEvent.click(await screen.findByRole("tab", { name: "Files" }));
  const files = within(await screen.findByRole("tabpanel", { name: "Files" }));
  const buttons = await files.findAllByRole<HTMLButtonElement>("button", { name: "Detach" });
  const aButton = buttons.find((button) => button.closest("li")?.textContent?.includes(a))!;
  const bButton = buttons.find((button) => button.closest("li")?.textContent?.includes(b))!;
  fireEvent.click(aButton);
  await waitFor(() => expect(attempts.has(a)).toBe(true));
  await waitFor(() => expect(bButton.disabled).toBe(false));
  fireEvent.click(bButton);
  await waitFor(() => expect(attempts.has(b)).toBe(true));
  await waitFor(() => expect(aButton.disabled).toBe(false));
  fireEvent.click(aButton);
  const offer = await files.findByRole("button", { name: "Delete file" });
  expect(offer.closest("li")?.textContent).toContain(a);
  const retry = await files.findByRole<HTMLButtonElement>("button", { name: "Retry detach" });
  expect(retry.closest("li")?.textContent).toContain(b);
  await waitFor(() => expect(retry.disabled).toBe(false));
  fireEvent.click(retry);
  await waitFor(() => {
    const offers = files.getAllByRole("button", { name: "Delete file" });
    expect(offers.some((button) => button.closest("li")?.textContent?.includes(a))).toBe(true);
    expect(offers.some((button) => button.closest("li")?.textContent?.includes(b))).toBe(true);
  });
});

it.each(["Reload", "Reapply"] as const)(
  "keeps the draft after a lost reply and a stale revision, then offers %s",
  async (action) => {
    let current = issue;
    const writes: Record<string, unknown>[] = [];
    const requests: (string | undefined)[] = [];
    start(`issues/${id}`, ({ operation, requestId, value, body }) => {
      if (operation === "permission.mine") return grants("issue.get", "issue.edit");
      if (operation === "issue.get") return success(current);
      if (operation === "issue.edit") {
        writes.push(value!);
        requests.push(body);
        if (writes.length === 1) return new Response("", { status: 502 });
        if (writes.length === 2) {
          current = {
            ...issue,
            title: "Server title",
            description: "Description saved by another user",
            row_version: 2,
          };
          return Response.json([
            {
              request_id: requestId,
              error: {
                code: "stale_revision",
                detail: { expected_row_version: 1, observed_row_version: 2 },
              },
            },
          ]);
        }
        current = { ...current, description: String(value!.description), row_version: 3 };
        return success({ id, row_version: 3 }, requestId);
      }
    });
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
    const input = (await screen.findByRole("textbox", { name: "Description" })) as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: "My draft description" } });
    flush();
    const save = screen.getByRole<HTMLButtonElement>("button", { name: "Save issue" });
    fireEvent.click(save);
    await screen.findByRole("alert");
    await waitFor(() => expect(save.disabled).toBe(false));
    fireEvent.click(save);
    const comparison = await screen.findByRole("region", { name: "Current server values" });
    expect(requests[1]).toBe(requests[0]);
    expect(input.value).toBe("My draft description");
    expect(within(comparison).getByText("Description saved by another user")).toBeDefined();
    const resolve = within(comparison).getByRole<HTMLButtonElement>("button", { name: action });
    await waitFor(() => expect(resolve.disabled).toBe(false));
    fireEvent.click(resolve);
    if (action === "Reapply") {
      await waitFor(() =>
        expect(writes.at(-1)).toMatchObject({ expected_row_version: 2, description: "My draft description" }),
      );
      expect(writes[2]?.idempotency_key).toBeTruthy();
      expect(writes[2]?.idempotency_key).not.toBe(writes[1]?.idempotency_key);
      expect(await screen.findByText("My draft description")).toBeDefined();
    } else {
      expect(await screen.findByText("Description saved by another user")).toBeDefined();
      expect(writes).toHaveLength(2);
    }
  },
);

it("queries both dependency directions with closed issues included", async () => {
  const queries: URLSearchParams[] = [];
  start(`issues/${id}`, ({ operation, query }) => {
    if (operation === "permission.mine") return grants("issue.get", "issue.list");
    if (operation === "issue.list") queries.push(query);
  });
  fireEvent.click(await screen.findByRole("tab", { name: "Dependencies" }));
  for (const filter of ["blocks", "blocked_by"]) {
    await waitFor(() =>
      expect(
        queries.some((query) => query.get(filter) === JSON.stringify(id) && query.get("include_closed") === "true"),
      ).toBe(true),
    );
  }
});

it("clears the blocker picker after adding the selected issue", async () => {
  const blocker = { ...issueRow, id: user, number: "ISS000002", title: "Ship the parts" };
  start(`issues/${id}`, ({ operation, query, requestId }) => {
    if (operation === "permission.mine") return grants("issue.get", "issue.list", "issue.add_dependency");
    if (operation === "issue.list" && query.get("limit") === "25") return success({ rows: [blocker] });
    if (operation === "issue.add_dependency") return success({ id }, requestId);
  });
  fireEvent.click(await screen.findByRole("tab", { name: "Dependencies" }));
  const panel = within(await screen.findByRole("tabpanel", { name: "Dependencies" }));
  const picker = panel.getByRole<HTMLInputElement>("combobox", { name: "Blocker" });
  picker.focus();
  fireEvent.keyDown(picker, { key: "ArrowDown" });
  fireEvent.click(await screen.findByRole("option", { name: /Ship the parts/ }));
  await waitFor(() => expect(picker.value).toContain(blocker.title));
  fireEvent.click(panel.getByRole("button", { name: "Add blocker" }));
  await waitFor(() => expect(picker.value).toBe(""));
});

it("shows the comment editor by permission and attributes edits through user.lookup", async () => {
  const author = "00000000-0000-4000-8000-000000000003";
  const editor = "00000000-0000-4000-8000-000000000004";
  const comment: Result<"issue_comment.get"> = {
    id: "00000000-0000-4000-8000-000000000005",
    issue_id: id,
    body: "Original handoff",
    row_version: 2,
    created_at: "2026-12-15T13:00:00.000000Z",
    updated_at: "2026-12-15T13:00:00.000001Z",
    created_by: author,
    updated_by: editor,
  };
  let granted = false;
  let current = comment;
  let posted: typeof comment | undefined;
  let stalePage: typeof comment | undefined;
  const updateBodies: (string | undefined)[] = [];
  let reapplied: Record<string, unknown> | undefined;
  function reply({ operation, value, requestId, body }: Request) {
    switch (operation) {
      case "permission.mine":
        return grants(
          "issue.get",
          "issue_comment.query",
          "user.lookup",
          ...(granted ? (["issue_comment.update", "issue_comment.create"] as const) : []),
        );
      case "issue_comment.query":
        return success(page(posted ? [stalePage ?? current, posted] : [current]));
      case "issue_comment.create":
        posted = {
          ...comment,
          id: String(value?.id),
          body: String(value?.body),
          created_by: user,
          updated_by: user,
          updated_at: comment.created_at,
        };
        if (current.row_version === 3) {
          current = { ...current, body: "Newest server handoff", row_version: 4 };
        }
        return success(posted, requestId);
      case "user.lookup":
        return success({
          users: [
            { id: author, type: "user", active: true, email: "author@example.test", display_name: "Avery Author" },
            { id: editor, type: "user", active: true, email: "editor@example.test", display_name: "Riley Editor" },
            { id: user, type: "user", active: true, email: "reviewer@example.test", display_name: "Casey Reviewer" },
          ],
        });
      case "issue_comment.update":
        updateBodies.push(body);
        if (updateBodies.length === 1) return new Response("", { status: 502 });
        if (current.row_version === 2) {
          current = { ...current, body: "Revised server handoff", row_version: 3 };
          return Response.json([
            {
              request_id: requestId,
              error: {
                code: "concurrency_conflict",
                detail: { expected_row_version: 2, observed_row_version: 3 },
              },
            },
          ]);
        }
        if (current.row_version === 5) return success(current, requestId);
        reapplied = value;
        stalePage = current;
        current = {
          ...current,
          body: (value?.change as { body: string }).body,
          row_version: 5,
          updated_by: user,
          updated_at: "2026-12-15T13:00:01.000000Z",
        };
        return new Response("", { status: 502 });
    }
  }
  async function comments() {
    start(`issues/${id}`, reply);
    fireEvent.click(await screen.findByRole("tab", { name: "Comments" }));
    return within(await screen.findByRole("tabpanel", { name: "Comments" }));
  }

  const reader = await comments();
  expect(await reader.findByText("edited by Riley Editor")).toBeDefined();
  expect(reader.queryByRole("button", { name: "Edit comment" })).toBeNull();
  cleanup();

  granted = true;
  const editing = await comments();
  fireEvent.click(await editing.findByRole("button", { name: "Edit comment" }));
  const draft = await editing.findByRole<HTMLTextAreaElement>("textbox", { name: "Comment text" });
  fireEvent.input(draft, { target: { value: "My handoff draft" } });
  flush();
  const save = editing.getByRole<HTMLButtonElement>("button", { name: "Save comment" });
  fireEvent.click(save);
  await screen.findByRole("alert");
  await waitFor(() => expect(save.disabled).toBe(false));
  fireEvent.click(save);
  let conflict = within(await editing.findByRole("region", { name: "Current server comment" }));
  expect(conflict.getByText("Revised server handoff")).toBeDefined();
  expect(conflict.getByRole("button", { name: "Reload" })).toBeDefined();
  expect(draft.value).toBe("My handoff draft");
  expect(updateBodies[1]).toBe(updateBodies[0]);

  fireEvent.input(editing.getByRole("textbox", { name: "Comment" }), {
    target: { value: "Another comment during the edit" },
  });
  flush();
  fireEvent.click(editing.getByRole("button", { name: "Post comment" }));
  expect(await editing.findByText("Another comment during the edit")).toBeDefined();
  expect(editing.getByRole<HTMLTextAreaElement>("textbox", { name: "Comment text" }).value).toBe("My handoff draft");
  conflict = within(editing.getByRole("region", { name: "Current server comment" }));
  expect(conflict.getByText("Newest server handoff")).toBeDefined();
  const reapply = conflict.getByRole<HTMLButtonElement>("button", { name: "Reapply" });
  await waitFor(() => expect(reapply.disabled).toBe(false));
  fireEvent.click(reapply);
  await waitFor(() => expect(updateBodies[2]).toBeDefined());
  await waitFor(() => expect(reapply.disabled).toBe(false));
  fireEvent.click(reapply);
  expect(await editing.findByText("edited by Casey Reviewer")).toBeDefined();
  expect(updateBodies[3]).toBe(updateBodies[2]);
  const firstRequestId = JSON.parse(updateBodies[1]!)[0].request_id;
  const reappliedRequestId = JSON.parse(updateBodies[2]!)[0].request_id;
  expect(reappliedRequestId).toBeTruthy();
  expect(reappliedRequestId).not.toBe(firstRequestId);
  expect(await editing.findByText("My handoff draft")).toBeDefined();
  expect(reapplied).toEqual({ id: comment.id, expected_row_version: 4, change: { body: "My handoff draft" } });

  fireEvent.input(editing.getByRole("textbox", { name: "Comment" }), {
    target: { value: "Comment that refreshes from an older snapshot" },
  });
  flush();
  fireEvent.click(editing.getByRole("button", { name: "Post comment" }));
  expect(await editing.findByText("Comment that refreshes from an older snapshot")).toBeDefined();
  expect(editing.getByText("My handoff draft")).toBeDefined();
});

it("recovers a comment conflict and reloads after an uncertain reapply", async () => {
  const original: Result<"issue_comment.get"> = {
    id: "00000000-0000-4000-8000-000000000005",
    issue_id: id,
    body: "Original handoff",
    row_version: 2,
    created_at: document.created_at,
    updated_at: document.created_at,
    created_by: user,
    updated_by: user,
  };
  const current = { ...original, body: "Cached server handoff", row_version: 3 };
  const newer = { ...current, body: "Newer server handoff", row_version: 4 };
  let server = original;
  let failNextRead = false;
  let reads = 0;
  const revisions: unknown[] = [];
  const confirmDiscard = vi.spyOn(window, "confirm").mockReturnValue(false);
  start(`issues/${id}`, ({ operation, value, requestId }) => {
    if (operation === "permission.mine") return grants("issue.get", "issue_comment.query", "issue_comment.update");
    if (operation === "issue_comment.query") {
      reads++;
      if (failNextRead) {
        failNextRead = false;
        return new Response("", { status: 502 });
      }
      return success(page([server]));
    }
    if (operation === "issue_comment.update") {
      const revision = value?.expected_row_version;
      revisions.push(revision);
      if (server.row_version < newer.row_version) {
        server = server === original ? current : newer;
        failNextRead = server === newer;
        return Response.json([
          {
            request_id: requestId,
            error: {
              code: "concurrency_conflict",
              detail: { expected_row_version: revision, observed_row_version: server.row_version },
            },
          },
        ]);
      }
      const { body } = value?.change as { body: string };
      server = { ...newer, body, row_version: 5 };
      failNextRead = true;
      return new Response("", { status: 502 });
    }
  });
  fireEvent.click(await screen.findByRole("tab", { name: "Comments" }));
  const comments = within(await screen.findByRole("tabpanel", { name: "Comments" }));
  fireEvent.click(await comments.findByRole("button", { name: "Edit comment" }));
  const draft = await comments.findByRole<HTMLTextAreaElement>("textbox", { name: "Comment text" });
  const draftText = "My conflict draft";
  fireEvent.input(draft, { target: { value: draftText } });
  flush();
  fireEvent.click(comments.getByRole("button", { name: "Save comment" }));
  const conflict = within(await comments.findByRole("region", { name: "Current server comment" }));
  expect(conflict.getByText(current.body)).toBeDefined();
  const reload = conflict.getByRole<HTMLButtonElement>("button", { name: "Reload" });
  const reapply = conflict.getByRole<HTMLButtonElement>("button", { name: "Reapply" });
  expect(reload.disabled).toBe(false);
  fireEvent.click(reapply);
  await waitFor(() => expect(conflict.queryByText(current.body)).toBeNull());
  expect(reload.disabled).toBe(true);
  expect(reapply.disabled).toBe(true);
  const cancel = comments.getByRole<HTMLButtonElement>("button", { name: "Cancel edit" });
  expect(cancel.disabled).toBe(false);
  fireEvent.click(cancel);
  expect(confirmDiscard).toHaveBeenCalled();
  expect(comments.getByRole<HTMLTextAreaElement>("textbox", { name: "Comment text" }).value).toBe(draftText);

  fireEvent.click(conflict.getByRole("button", { name: "Retry read" }));
  expect(await conflict.findByText(newer.body)).toBeDefined();
  expect(revisions).toEqual([original.row_version, current.row_version]);
  expect(reload.disabled).toBe(false);
  expect(draft.value).toBe(draftText);
  fireEvent.click(reapply);
  await waitFor(() => expect(revisions.at(-1)).toBe(newer.row_version));
  await waitFor(() => expect(reload.disabled).toBe(false));

  const readsBeforeReload = reads;
  fireEvent.click(reload);
  await waitFor(() => expect(reads).toBeGreaterThan(readsBeforeReload));
  await waitFor(() => expect(reload.disabled).toBe(false));
  expect(comments.getByRole<HTMLTextAreaElement>("textbox", { name: "Comment text" }).value).toBe(draftText);

  fireEvent.click(reload);
  await waitFor(() => expect(comments.queryByRole("textbox", { name: "Comment text" })).toBeNull());
  expect(await comments.findByText(draftText)).toBeDefined();
  expect(revisions).toEqual([original.row_version, current.row_version, newer.row_version]);
});

it("excludes archived documents by default and removes the filter on request", async () => {
  const queries: URLSearchParams[] = [];
  start("documents", ({ operation, query }) => {
    if (operation === "permission.mine") return grants("document.query");
    if (operation === "document.query") {
      queries.push(query);
      return success(page([]));
    }
  });
  const toggle = await screen.findByRole("checkbox", { name: "Include archived" });
  await waitFor(() => expect(JSON.parse(queries.at(-1)?.get("filter") ?? "{}").archived).toEqual([false]));
  fireEvent.click(toggle);
  await waitFor(() => expect(queries.at(-1)?.has("filter")).toBe(false));
});

function changes() {
  let current: EventTarget;
  const connect = (source: EventTarget) => {
    current = source;
  };
  vi.stubGlobal(
    "EventSource",
    class extends EventTarget {
      constructor() {
        super();
        connect(this);
      }
      close() {}
    },
  );
  return (...names: Operation[]) => {
    const data = JSON.stringify(names.map((name) => operations[name].reference));
    current.dispatchEvent(new MessageEvent("changed", { data }));
  };
}

it("keeps both pages mounted until the fresh cursor finishes", async () => {
  const changed = changes();
  let fresh = false;
  let finish: (() => void) | undefined;
  start("issues", ({ operation, query }) => {
    if (operation === "permission.mine") return grants("issue.list", "issue.get");
    if (operation !== "issue.list") return;
    const cursor = query.get("after_cursor");
    if (!cursor) {
      const rows = Array.from({ length: Number(query.get("limit")) }, (_, index) => ({
        ...issueRow,
        id: String(index),
        cursor: fresh ? "fresh" : "old",
        title: fresh ? "Updated" : "Initial",
      }));
      return success({ rows });
    }
    if (cursor === JSON.stringify("old")) return success({ rows: [{ ...issueRow, title: "Earlier" }] });
    if (cursor === JSON.stringify("fresh")) {
      const reply = success({ rows: [{ ...issueRow, title: "Later" }] });
      return new Promise<Response>((resolve) => {
        finish = () => resolve(reply);
      });
    }
  });
  fireEvent.click(await screen.findByRole("button", { name: "Load more" }));
  const previous = await screen.findByText(/Earlier/);
  const row = previous.closest("tr");
  fresh = true;
  changed("issue.list");
  await waitFor(() => expect(finish).toBeDefined());
  expect(screen.queryByText("Loading…")).toBeNull();
  expect(previous.isConnected).toBe(true);
  expect(screen.queryByText(/Updated/)).toBeNull();
  finish!();
  const updated = await screen.findByText(/Later/);
  expect(updated.closest("tr")).toBe(row);
  expect(updated).toBe(previous);
});

it("refreshes the issue and comments without replacing drafts or advancing the edit revision", async () => {
  const changed = changes();
  let revision = issue.row_version;
  let submitted: unknown;
  start(`issues/${id}`, ({ operation, value }) => {
    if (operation === "permission.mine")
      return grants("issue.get", "issue.edit", "issue_comment.query", "issue_comment.update");
    if (operation === "issue.get") return success({ ...issue, title: `Version ${revision}`, row_version: revision });
    if (operation === "issue.edit") {
      submitted = value?.expected_row_version;
      return new Response("", { status: 503 });
    }
    if (operation === "issue_comment.query") {
      const row = { ...document, issue_id: id, row_version: revision };
      return success(page([row, { ...row, id: user, body: `Other comment ${revision}` }]));
    }
  });
  fireEvent.click(await screen.findByRole("tab", { name: "Comments" }));
  fireEvent.click((await screen.findAllByRole("button", { name: "Edit comment" }))[0]!);
  fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
  const title = await screen.findByRole<HTMLInputElement>("textbox", { name: "Title" });
  const draft = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Comment text" });
  fireEvent.input(title, { target: { value: "My title" } });
  fireEvent.input(draft, { target: { value: "My comment" } });
  flush();
  const other = (await screen.findByText("Other comment 1")).closest("article");
  revision++;
  changed("issue.get", "issue_comment.query");
  await screen.findByRole("heading", { name: /Version 2/ });
  expect((await screen.findByText("Other comment 2")).closest("article")).toBe(other);
  expect(title.isConnected && title.value).toBe("My title");
  expect(draft.isConnected && draft.value).toBe("My comment");
  fireEvent.click(screen.getByRole("button", { name: "Save issue" }));
  await waitFor(() => expect(submitted).toBe(issue.row_version));
});
