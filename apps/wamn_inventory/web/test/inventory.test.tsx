import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import * as runtime from "@wamn/web-runtime";
import { Theme } from "@wfe/components";
import { createSignal, flush } from "solid-js";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Inventory } from "../src/app";
import { createClient, type Operation, type Posting } from "../src/client";
import { stockCommands } from "../src/commands";
import { type StockRow, type StockStatus } from "../src/data";
import { operations, type OperationTypes } from "../src/generated/operations";
import { savedPost } from "../src/saved-post";

type MoveResponse = OperationTypes["inventory.move"]["response"];
type OpenResponse = OperationTypes["inventory.open"]["response"];

const mount = "/project/wamn-inventory/";
const signInPath = `/?${new URLSearchParams({ return_to: mount })}`;
const orgHost = "acme.example.test";
const transaction = { transaction_id: "00000000-0000-4000-8000-000000000001", transaction_number: "TRX002" };
const facility = "00000000-0000-4000-8000-000000000002";
const otherFacility = "00000000-0000-4000-8000-000000000003";
const location = "00000000-0000-4000-8000-000000000004";
const destination = "00000000-0000-4000-8000-000000000005";
const item = "00000000-0000-4000-8000-000000000006";
const user = "00000000-0000-4000-8000-000000000007";
const revision = "00000000-0000-4000-8000-000000000008";
const otherItem = "00000000-0000-4000-8000-000000000009";
const moved = { location_id: destination, location_number: "A02", row_version: 5 };
const status: StockStatus = {
  id: 1,
  code: "active",
  name: "Active",
  active: true,
  move: true,
  status_change: true,
  merge: true,
  adjust: true,
  split: true,
  usable: true,
};

function stock(index: number, patch: Partial<StockRow> = {}): StockRow {
  return {
    id: `INV${index}`,
    cursor: `stock-${index}`,
    facility_id: facility,
    facility_number: "WH01",
    facility_name: "Main",
    item_id: item,
    item_number: "ITEM01",
    item_name: "Rivet",
    item_revision: null,
    item_revision_id: null,
    location_id: location,
    location_number: "A01",
    location_name: "Receiving",
    quantity: "42.6300",
    uom_code: "EA",
    uom_id: "ea",
    uom_name: "Each",
    type_id: 1,
    type_code: "stock",
    type_name: "Stock",
    status_id: status.id,
    status_code: status.code,
    status_name: status.name,
    row_version: 4,
    available: true,
    ...patch,
  };
}

const page = (item: unknown[], next_cursor: string | null = null) => ({ item, next_cursor });
const success = (value: unknown, request_id?: string) => Response.json([{ value, request_id }]);
const grants = (...names: Operation[]) =>
  success({ admin: false, permissions: names.map((name) => operations[name].reference) });

type Call = {
  operation: Operation;
  query: URLSearchParams;
  requestId?: string;
  value?: Record<string, unknown>;
  body?: string;
};

function start(
  forCall: (call: Call) => Response | Promise<Response> | undefined,
  path = "",
  session: { userId?: string; appMount?: string; replaceLocation?: (path: string) => void } = {},
) {
  const appMount = session.appMount ?? mount;
  window.history.replaceState(null, "", appMount + path);
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url === "/password/renew") {
      return Response.json({
        sub: session.userId ?? user,
        expires_at: Date.now() / 1000 + 3600,
        login_expires_at: Date.now() / 1000 + 7200,
      });
    }
    const target = new URL(url, window.location.origin);
    const match = Object.entries(operations).find(
      ([, binding]) =>
        target.pathname === `${appMount}api${binding.route.template}` && init.method === binding.route.method,
    );
    if (!match) throw new Error(`Unexpected request ${url}`);
    const [name, binding] = match;
    const operation = name as Operation;
    const body = init.body === undefined ? undefined : String(init.body);
    const { request_id: requestId, ...fields } = body ? JSON.parse(body)[0] : {};
    const response = forCall({
      operation,
      requestId,
      query: target.searchParams,
      body,
      value: binding.wrapped ? fields.value : fields,
    });
    if (response) return response;

    switch (operation) {
      case "facility.query":
        return success(page([{ id: facility, number: "WH01", name: "Main", status_id: 1 }]));
      case "facility_status.query":
        return success(page([{ id: 1, code: "active" }, { id: 2, code: "inactive" }]));
      case "item.query":
        return success(page([{ id: item, number: "ITEM01", name: "Rivet" }]));
      case "item_revision.query":
        return success(page([{ id: revision, item_id: item, status_id: 1, revision: "R1" }]));
      case "item_revision_status.query":
        return success(page([{ id: 1, code: "active" }]));
      case "inventory_type.query":
        return success(page([{ id: 1, name: "Stock", composite: false }]));
      case "location.query":
        return success(
          page([
            { id: location, number: "A01", facility_id: facility, status_id: 1 },
            { id: destination, number: "A02", facility_id: facility, status_id: 1 },
            { id: "inactive", number: "A03", facility_id: facility, status_id: 2 },
            { id: "remote", number: "B01", facility_id: otherFacility, status_id: 1 },
          ]),
        );
      case "location_status.query":
        return success(
          page([
            { id: 1, code: "active" },
            { id: 2, code: "inactive" },
          ]),
        );
      case "inventory_status.query":
        return success(page([status]));
      case "inv_trx_reason.query":
        return success(
          page([
            { id: 3, name: "Count review", active: true },
            { id: 2, name: "Retired", active: false },
          ]),
        );
      default:
        throw new Error(`Unexpected operation ${operation}`);
    }
  });
  return render(() => (
    <Inventory
      org="acme"
      orgHost={orgHost}
      project="project"
      mount={appMount}
      replaceLocation={session.replaceLocation}
    />
  ));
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
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  sessionStorage.clear();
});

it("uses the last cursor for Next and restores the earlier cursor for Previous", async () => {
  const first = Array.from({ length: 100 }, (_, index) => stock(index + 1));
  const second = Array.from({ length: 100 }, (_, index) => stock(index + 101));
  const last = stock(201);
  const cursors: (string | null)[] = [];
  const read = (cursor: string | null) => {
    if (cursor === JSON.stringify(first.at(-1)?.cursor)) return second;
    if (cursor === JSON.stringify(second.at(-1)?.cursor)) return [last];
    return first;
  };
  start(({ operation, query }) => {
    if (operation === "permission.mine") return grants("inventory.current");
    if (operation === "inventory.current") {
      const cursor = query.get("after_cursor");
      cursors.push(cursor);
      return success({ rows: read(cursor) });
    }
  });
  const next = () => screen.getByRole<HTMLButtonElement>("button", { name: "Next page" });
  const previous = () => screen.getByRole<HTMLButtonElement>("button", { name: "Previous page" });
  await screen.findByRole("link", { name: first[0]!.id });
  expect(previous().disabled).toBe(true);
  expect(next().disabled).toBe(false);
  expect(document.activeElement).toBe(screen.getByRole("searchbox", { name: "Inventory number" }));
  fireEvent.click(next());
  await screen.findByRole("link", { name: second[0]!.id });
  fireEvent.click(next());
  await screen.findByRole("link", { name: last.id });
  expect(next().disabled).toBe(true);
  expect(previous().disabled).toBe(false);
  fireEvent.click(previous());
  await screen.findByRole("link", { name: second[0]!.id });
  fireEvent.click(previous());
  await screen.findByRole("link", { name: first[0]!.id });
  expect(cursors).toEqual([
    null,
    JSON.stringify(first.at(-1)?.cursor),
    JSON.stringify(second.at(-1)?.cursor),
    JSON.stringify(first.at(-1)?.cursor),
    null,
  ]);
});

const same = [stock(1), stock(2)];

async function buttons(rows: StockRow[], statuses: StockStatus[] | (() => StockStatus[]) = [status], admin = true) {
  const fetcher: typeof fetch = async () => success({ admin, permissions: [] });
  const client = createClient(runtime.createTransport({ baseUrl: "/api", fetch: fetcher }), () => {});
  await client.loadPermissions();
  function Controls() {
    const commands = stockCommands({
      screen: {
        client,
        href: (path) => mount + path,
        open: () => {},
        refreshPage: async () => {},
        showDialog: () => {
          throw new Error("A disabled command opened a dialog");
        },
        rememberPost: () => {},
        postSaveError: () => undefined,
        signIn: () => {},
      },
      rows: () => rows,
      statuses: () => (typeof statuses === "function" ? statuses() : statuses),
      refresh: async () => {},
    });
    return (
      <Theme>
        <div role="group" aria-label="Stock commands">
          {commands()}
        </div>
      </Theme>
    );
  }
  render(() => <Controls />);
  return within(screen.getByRole("group", { name: "Stock commands" })).getAllByRole<HTMLButtonElement>("button");
}

async function expectDisabled(button: HTMLButtonElement, reason: RegExp) {
  expect(button.getAttribute("aria-disabled")).toBe("true");
  expect(button.disabled).toBe(false);
  button.focus();
  expect(document.activeElement).toBe(button);
  expect((await screen.findByRole("tooltip")).textContent).toMatch(reason);
  fireEvent.click(button);
  expect(screen.queryByRole("dialog")).toBeNull();
  button.blur();
  await waitFor(() => expect(screen.queryByRole("tooltip")).toBeNull());
}

it("enables the stock commands for matching rows with permission", async () => {
  for (const button of await buttons(same)) expect(button.getAttribute("aria-disabled")).toBeNull();
});

it.each([
  { condition: "nothing is selected", rows: [], reason: /select.*(?:one|1).*row/i },
  {
    condition: "more than 100 rows are selected",
    rows: Array.from({ length: 101 }, (_, index) => stock(index + 1)),
    reason: /100.*row/i,
  },
  { condition: "permission is missing", rows: same, admin: false, reason: /permission/i },
])("explains why the stock commands are off when $condition", async ({ rows, reason, admin }) => {
  for (const button of await buttons(rows, undefined, admin)) await expectDisabled(button, reason);
});

it("explains when a selected status disallows each stock command", async () => {
  const other = { ...status, id: 2 };
  const [statuses, setStatuses] = createSignal([status, other]);
  const controls = await buttons([same[0]!, stock(2, { status_id: other.id })], statuses);
  for (const button of controls) {
    const label = button.textContent?.trim().toLowerCase();
    const field = label === "status" ? "status_change" : label!;
    setStatuses([status, { ...other, [field]: false }]);
    flush();
    await expectDisabled(button, /status.*(?:does not allow|cannot|disallow)/i);
  }
});

it("explains why Move needs one facility", async () => {
  await buttons([same[0]!, stock(2, { facility_id: otherFacility })]);
  await expectDisabled(screen.getByRole("button", { name: "Move" }), /one facility/i);
});

it("explains why Merge needs two rows", async () => {
  await buttons([same[0]!]);
  await expectDisabled(screen.getByRole("button", { name: "Merge" }), /(?:two|2).*row/i);
});

it.each([
  ["item", { item_id: "another-item" }],
  ["revision", { item_revision_id: "another-revision" }],
  ["unit", { uom_id: "another-unit" }],
  ["location", { location_id: "another-location" }],
  ["status", { status_id: 2 }],
  ["type", { type_id: 2 }],
] as const)("explains why Merge is off when the %s differs", async (field, patch) => {
  await buttons([same[0]!, stock(2, patch)], [status, { ...status, id: 2 }]);
  await expectDisabled(screen.getByRole("button", { name: "Merge" }), new RegExp(`same.*${field}`, "i"));
});

async function select(row: StockRow) {
  const checkbox = await screen.findByRole("checkbox", { name: `Select row ${row.id}` });
  fireEvent.click(checkbox);
  flush();
}

async function openChoices(element: HTMLElement) {
  fireEvent.keyDown(element, { key: "ArrowDown" });
  return waitFor(() => {
    const id = element.getAttribute("aria-controls");
    const list = screen.getAllByRole("listbox").find((choiceList) => choiceList.id === id);
    if (!list) throw new Error("The select did not open its list of choices");
    return within(list);
  });
}

async function choose(element: HTMLElement, name: string) {
  const choices = await openChoices(element);
  fireEvent.click(await choices.findByRole("option", { name }));
  flush();
}

async function openInventory() {
  fireEvent.click(await screen.findByRole("button", { name: "Open" }));
  return within(await screen.findByRole("dialog", { name: "Open" }));
}

const openLine = {
  item_id: item,
  item_revision_id: null,
  location_id: location,
  type_id: 1,
  status_id: status.id,
  quantity: "24.0100",
} satisfies Posting<"inventory.open">["line"][number];

async function fillOpenLine(line: ReturnType<typeof within>) {
  await choose(line.getByLabelText("Item"), "ITEM01 · Rivet");
  await choose(line.getByLabelText("Location"), "WH01 · A01");
  await choose(line.getByLabelText("Type"), "Stock");
  await choose(line.getByLabelText("Status"), status.name);
  fireEvent.input(line.getByRole("textbox", { name: "Quantity" }), { target: { value: openLine.quantity } });
  flush();
}

async function fillOpen(dialog: ReturnType<typeof within>) {
  await choose(dialog.getByLabelText("Reason"), "Count review");
  await fillOpenLine(dialog);
}

it("explains why Open is unavailable without permission", async () => {
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current");
    if (operation === "inventory.current") return success({ rows: [] });
  });
  await expectDisabled(await screen.findByRole<HTMLButtonElement>("button", { name: "Open" }), /permission/i);
});

it("posts Open with decimal text and refreshes Stock with links to the new records", async () => {
  const opened = stock(1, { quantity: openLine.quantity });
  let posted: Call | undefined;
  let refreshedById = false;
  const itemCursors: (string | null)[] = [];
  start((call) => {
    const { operation, query } = call;
    if (operation === "permission.mine") return grants("inventory.current", "inventory.open");
    if (operation === "item.query") {
      const cursor = query.get("cursor");
      itemCursors.push(cursor);
      if (cursor) return success(page([{ id: item, number: "ITEM01", name: "Rivet" }]));
      const items = Array.from({ length: 33 }, (_, index) => ({
        id: `item-${index}`, number: `EXTRA${index}`, name: null,
      }));
      return success(page(items, "more-items"));
    }
    if (operation === "inventory.current") {
      if (query.has("id")) refreshedById = query.get("id") === JSON.stringify(opened.id);
      return success({ rows: posted ? [opened] : [] });
    }
    if (operation === "inventory.open") {
      posted = call;
      return success({ ...transaction, inventory: [opened] }, call.requestId);
    }
  });
  const dialog = await openInventory();
  await fillOpen(dialog);
  const preview = within(dialog.getByRole("table", { name: "Posting preview" }));
  expect(preview.getByRole("cell", { name: openLine.quantity })).toBeDefined();
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  const newRecord = await within(await dialog.findByRole("list", { name: "New inventory" })).findByRole("link", {
    name: opened.id,
  });
  expect(newRecord.getAttribute("href")).toBe(`${mount}inventory/${opened.id}`);
  expect(posted?.value).toMatchObject({ reason_id: 3, memo: null, line: [openLine], idempotency_key: posted?.requestId });
  expect(posted?.value?.occurred_at).toEqual(expect.any(String));
  expect(itemCursors).toEqual([null, JSON.stringify("more-items")]);
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  expect(refreshedById).toBe(true);
  fireEvent.click(close);
  const table = within(await screen.findByRole("table", { name: "Current stock" }));
  expect(await table.findByRole("link", { name: opened.id })).toBeDefined();
});

it("clears the Open revision when its item changes", async () => {
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.open");
    if (operation === "inventory.current") return success({ rows: [] });
    if (operation === "item.query") return success(page([
      { id: item, number: "ITEM01", name: "Rivet" },
      { id: otherItem, number: "ITEM02", name: "Bolt" },
    ]));
  });
  const dialog = await openInventory();
  fireEvent.click(dialog.getByRole("button", { name: "Add line" }));
  fireEvent.click(await dialog.findByRole("button", { name: "Remove line 2" }));
  flush();
  const itemField = dialog.getByLabelText("Item");
  const revisionField = dialog.getByLabelText<HTMLButtonElement>("Revision");
  await choose(itemField, "ITEM01 · Rivet");
  await choose(revisionField, "R1");
  await choose(itemField, "ITEM02 · Bolt");
  expect(revisionField.disabled).toBe(true);
  await choose(itemField, "ITEM01 · Rivet");
  expect(revisionField.textContent).toBe("None");
  expect(dialog.queryByRole("button", { name: "Remove line 1" })).toBeNull();
});

it("offers Open locations only in known active facilities", async () => {
  let deliverFacilities!: (reply: Response) => void;
  const facilityReply = new Promise<Response>((resolve) => { deliverFacilities = resolve; });
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.open");
    if (operation === "inventory.current") return success({ rows: [] });
    if (operation === "facility.query") return facilityReply;
  });
  const dialog = await openInventory();
  const choices = await openChoices(dialog.getByLabelText("Location"));
  expect(choices.getAllByRole("option")).toEqual([choices.getByRole("option", { name: "Select a location" })]);
  deliverFacilities(success(page([
    { id: facility, number: "WH01", name: "Main", status_id: 1 },
    { id: otherFacility, number: "WH02", name: "Closed", status_id: 2 },
  ])));
  await choices.findByRole("option", { name: "WH01 · A01" });
  expect(choices.queryByRole("option", { name: /B01/ })).toBeNull();
});

it.each([
  { code: "check_violation", detail: { constraint: "inventory_id_check" }, notice: /inventory_id_check/ },
  { code: "permission_denied", detail: { operation: operations["inventory.open"].reference }, notice: /may not do this/i },
  { code: "uncertain", detail: {}, notice: /result is not known/i },
] as const)("reports the Open $code outcome", async ({ code, detail, notice }) => {
  const permissions = vi.fn(() => grants("inventory.current"))
    .mockImplementationOnce(() => grants("inventory.current", "inventory.open"));
  start(({ operation, requestId }) => {
    if (operation === "permission.mine") return permissions();
    if (operation === "inventory.current") return success({ rows: [] });
    if (operation === "inventory.open") {
      if (code === "uncertain") return new Response(null, { status: 502 });
      const error = { code, detail } as Extract<OpenResponse[number], { error: unknown }>["error"];
      return Response.json([{ request_id: requestId!, error }] satisfies OpenResponse);
    }
  });
  const dialog = await openInventory();
  await fillOpen(dialog);
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  expect((await dialog.findByRole("alert")).textContent).toMatch(notice);
  if (code === "uncertain") expect(dialog.getByRole("button", { name: "Send again" })).toBeDefined();
  if (code === "permission_denied") {
    const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
    await waitFor(() => expect(close.disabled).toBe(false));
    fireEvent.click(close);
    const open = await screen.findByRole("button", { name: "Open" });
    await waitFor(() => expect(open.getAttribute("aria-disabled")).toBe("true"));
  }
});

it.each([
  { case: "a single line", field: "value.line[].quantity", addLine: false, row: "Lines 1" },
  { case: "an indexed line", field: "value.line[1].quantity", addLine: true, row: "Lines 2" },
  { case: "an unindexed line in a batch", field: "value.line[].quantity", addLine: true, row: undefined },
] as const)("places the Open refusal for $case", async ({ field, addLine, row }) => {
  start(({ operation, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.open");
    if (operation === "inventory.current") return success({ rows: [] });
    if (operation === "inventory.open") {
      return Response.json([
        { request_id: requestId!, error: { code: "invalid_input", detail: { field } } },
      ] satisfies OpenResponse);
    }
  });
  const dialog = await openInventory();
  await fillOpen(dialog);
  if (addLine) {
    fireEvent.click(dialog.getByRole("button", { name: "Add line" }));
    await fillOpenLine(within(await dialog.findByRole("group", { name: "Lines 2" })));
  }
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  if (row) {
    const line = dialog.getByRole("group", { name: row });
    await within(line).findByText((text) => text.includes(field));
    for (const copy of dialog.getAllByText((text) => text.includes(field))) {
      expect(line.contains(copy)).toBe(true);
    }
  } else {
    expect((await dialog.findByRole("alert")).textContent).toContain(field);
    for (const line of dialog.getAllByRole("group", { name: /^Lines \d+$/ })) {
      expect(within(line).queryByText((text) => text.includes(field))).toBeNull();
    }
  }
});

it("restores the same Open posting after sign-in", async () => {
  const replaceLocation = vi.fn();
  const writes: Call[] = [];
  function reply(call: Call) {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.open");
    if (call.operation === "inventory.current") return success({ rows: [] });
    if (call.operation === "inventory.open") {
      writes.push(call);
      if (writes.length === 2) return new Response(null, { status: 401 });
      return new Response(null, { status: 502 });
    }
  }
  const visit = start(reply, "", { replaceLocation });
  const dialog = await openInventory();
  await fillOpen(dialog);
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  fireEvent.click(await dialog.findByRole("button", { name: "Send again" }));
  await waitFor(() => expect(replaceLocation).toHaveBeenCalledWith(signInPath));
  visit.unmount();

  start(reply);
  const restored = within(await screen.findByRole("dialog", { name: "Open" }));
  const preview = within(restored.getByRole("table", { name: "Posting preview" }));
  expect(preview.getByRole("cell", { name: openLine.quantity })).toBeDefined();
  const retry = await restored.findByRole<HTMLButtonElement>("button", { name: "Send again" });
  await waitFor(() => expect(retry.disabled).toBe(false));
  fireEvent.click(retry);
  await waitFor(() => expect(writes[2]?.body).toBe(writes[0]?.body));
});

const savedRow = stock(1);
const savedHeader = { reason_id: 3, occurred_at: "2026-12-07T12:00:00.000Z", memo: null };
const savedSelection = { inventory_id: savedRow.id, expected_row_version: savedRow.row_version };
const savedCommands = [
  {
    operation: "inventory.open",
    rows: [],
    value: { ...savedHeader, line: [openLine] },
    malformed: { ...savedHeader, line: [{ ...openLine, quantity: 24 }] },
  },
  {
    operation: "inventory.adjust",
    rows: [savedRow],
    value: { ...savedHeader, line: [{ ...savedSelection, target_quantity: "0.00" }] },
    malformed: { ...savedHeader, line: [{ ...savedSelection, expected_row_version: "4", target_quantity: "0.00" }] },
  },
  {
    operation: "inventory.split",
    rows: [savedRow],
    value: { ...savedHeader, ...savedSelection, split_quantity: "1.00" },
    malformed: { ...savedHeader, ...savedSelection, inventory_id: "INV2", split_quantity: "1.00" },
  },
] as const;

it.each(savedCommands)("accepts complete saved $operation requests and drops malformed ones", ({ operation, rows, value, malformed }) => {
  const entry = (body: object) => ({
    userId: user,
    mount,
    rows,
    posting: { operation, item: { request_id: user, value: { ...body, idempotency_key: user } } },
  });
  const saved = entry(value);
  expect(savedPost(saved, user, mount)?.posting).toEqual(saved.posting);
  expect(savedPost(entry(malformed), user, mount)).toBeUndefined();
});

const quantityCommands = [
  { label: "Adjust", name: "inventory.adjust", quantityLabel: "Target quantity" },
  { label: "Split", name: "inventory.split", quantityLabel: "Split quantity" },
] as const;

type QuantityCommand = (typeof quantityCommands)[number];
type QuantityResponse = OperationTypes[QuantityCommand["name"]]["response"];

async function quantityDialog(label: QuantityCommand["label"]) {
  const button = await screen.findByRole("button", { name: label });
  await waitFor(() => expect(button.getAttribute("aria-disabled")).toBeNull());
  fireEvent.click(button);
  return within(await screen.findByRole("dialog", { name: label }));
}

function enterQuantity(dialog: ReturnType<typeof within>, label: string, value: string) {
  fireEvent.input(dialog.getByRole("textbox", { name: label }), { target: { value } });
  flush();
}

async function fillQuantityDialog(dialog: ReturnType<typeof within>, command: QuantityCommand, value: string) {
  if (command.name === "inventory.adjust") await choose(dialog.getByLabelText("Reason"), "Count review");
  enterQuantity(dialog, command.quantityLabel, value);
}

it.each([
  { permits: false, statusAllows: true, reason: /permission/i },
  { permits: true, statusAllows: false, reason: /status.*does not allow/i },
])("explains why Split is unavailable with permission $permits and status flag $statusAllows", async ({
  permits, statusAllows, reason,
}) => {
  await buttons([stock(1)], [{ ...status, split: statusAllows }], permits);
  await expectDisabled(screen.getByRole<HTMLButtonElement>("button", { name: "Split" }), reason);
});

it("offers Split on Stock only while one record is selected", async () => {
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.split");
    if (operation === "inventory.current") return success({ rows: same });
  });
  await screen.findByRole("link", { name: same[0]!.id });
  expect(screen.queryByRole("button", { name: "Split" })).toBeNull();
  await select(same[0]!);
  expect(screen.getByRole("button", { name: "Split" }).getAttribute("aria-disabled")).toBeNull();
  await select(same[1]!);
  expect(screen.queryByRole("button", { name: "Split" })).toBeNull();
});

it("posts each Adjust target with its loaded record and version and previews zero as entered", async () => {
  const lines = [
    { loaded: stock(1, { row_version: 7 }), target: "0.00", refreshed: "0.0000" },
    { loaded: stock(2, { quantity: "15.1400", row_version: 3 }), target: "21.0300", refreshed: "21.030000" },
  ];
  const updated = lines.map(({ loaded, refreshed }) => ({
    ...loaded,
    quantity: refreshed,
    row_version: loaded.row_version + 1,
  }));
  let post: Call | undefined;
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.adjust");
    if (call.operation === "inventory.current") {
      const id = call.query.get("id");
      return success({ rows: id ? updated.filter((row) => JSON.stringify(row.id) === id) : lines.map(({ loaded }) => loaded) });
    }
    if (call.operation === "inventory.adjust") {
      post = call;
      const inventory = updated.map((row, index) => ({ ...row, quantity: lines[index]!.target }));
      return success({ ...transaction, inventory }, call.requestId);
    }
  });
  for (const { loaded } of lines) await select(loaded);
  const dialog = await quantityDialog("Adjust");
  await choose(dialog.getByLabelText("Reason"), "Count review");
  for (const [index, { target }] of lines.entries()) {
    const line = within(dialog.getByRole("group", { name: `Lines ${index + 1}` }));
    enterQuantity(line, "Target quantity", target);
  }
  const preview = within(dialog.getByRole("table", { name: "Posting preview" }));
  expect(preview.getByRole("cell", { name: "0.00" })).toBeDefined();
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  const transactionLink = await dialog.findByRole("link", { name: transaction.transaction_number });
  expect(transactionLink.getAttribute("href")).toBe(`${mount}transaction/${transaction.transaction_id}`);
  expect(post?.value).toMatchObject({
    reason_id: 3,
    idempotency_key: post?.requestId,
  });
  expect(post?.value?.line).toEqual(lines.map(({ loaded, target }) => ({
    inventory_id: loaded.id,
    expected_row_version: loaded.row_version,
    target_quantity: target,
  })));
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  const table = within(await screen.findByRole("table", { name: "Current stock" }));
  for (const { loaded, refreshed } of lines) {
    const row = (await table.findByRole("link", { name: loaded.id })).closest("tr")!;
    expect(within(row).getByRole("cell", { name: refreshed })).toBeDefined();
  }
});

it("allows removing an Adjust line only while more than one remains", async () => {
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.adjust");
    if (operation === "inventory.current") return success({ rows: same });
  });
  for (const row of same) await select(row);
  const dialog = await quantityDialog("Adjust");
  expect(dialog.queryByRole("button", { name: "Add line" })).toBeNull();
  fireEvent.click(dialog.getByRole("button", { name: "Remove line 2" }));
  flush();
  expect(dialog.queryByRole("group", { name: "Lines 2" })).toBeNull();
  expect(dialog.queryByRole("button", { name: /Remove line/ })).toBeNull();
});

it("requires a reason before submitting Adjust", async () => {
  const row = stock(1);
  const post = vi.fn(() => new Response(null, { status: 502 }));
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.adjust");
    if (operation === "inventory.current") return success({ rows: [row] });
    if (operation === "inventory.adjust") return post();
  }, `inventory/${row.id}`);
  const dialog = await quantityDialog("Adjust");
  const reason = dialog.getByLabelText("Reason");
  const field = reason.closest("[data-generator-field]");
  expect(field?.hasAttribute("data-invalid")).toBe(false);
  enterQuantity(dialog, "Target quantity", "10.00");
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await waitFor(() => expect(field?.hasAttribute("data-invalid")).toBe(true));
  expect(post).not.toHaveBeenCalled();
});

it("shows each Adjust line's inventory number and current quantity with unit as read-only", async () => {
  const rows = [stock(1), stock(2, { quantity: "10.2300", uom_code: "KG" })];
  start(({ operation }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.adjust");
    if (operation === "inventory.current") return success({ rows });
  });
  for (const row of rows) await select(row);
  const dialog = await quantityDialog("Adjust");
  for (const [index, row] of rows.entries()) {
    const line = within(dialog.getByRole("group", { name: `Lines ${index + 1}` }));
    const fields = [["Inventory number", row.id], ["Quantity now", `${row.quantity} ${row.uom_code}`]] as const;
    for (const [name, value] of fields) {
      const input = line.queryByRole<HTMLInputElement>("textbox", { name });
      if (input) {
        expect(input.value).toBe(value);
        input.focus();
        const edit = new InputEvent("beforeinput", {
          bubbles: true,
          cancelable: true,
          inputType: "insertText",
          data: "X",
        });
        if (fireEvent(input, edit) && !input.readOnly) {
          fireEvent.input(input, { target: { value: `${value}X` } });
        }
        flush();
        expect(input.value).toBe(value);
      } else {
        expect(line.getByText(value)).toBeDefined();
      }
    }
  }
});

it("posts Split with decimal text, links the new record, and refreshes the source record", async () => {
  const loaded = stock(2, { row_version: 6 });
  const changed = { ...loaded, quantity: "40.6000", row_version: 7 };
  const opened = stock(1, { quantity: "2.0300" });
  let post: Call | undefined;
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.split");
    if (call.operation === "inventory.current") {
      const id = call.query.get("id");
      if (id === JSON.stringify(loaded.id)) return success({ rows: [post ? changed : loaded] });
      return success({ rows: id === JSON.stringify(opened.id) && post ? [opened] : [] });
    }
    if (call.operation === "inventory.split") {
      post = call;
      return success({ ...transaction, inventory: [opened, { ...changed, quantity: "40.6" }] }, call.requestId);
    }
  }, `inventory/${loaded.id}`);
  const dialog = await quantityDialog("Split");
  enterQuantity(dialog, "Split quantity", opened.quantity);
  const preview = within(dialog.getByRole("table", { name: "Posting preview" }));
  expect(preview.getByRole("cell", { name: `a new record receives ${opened.quantity} ${opened.uom_code}` })).toBeDefined();
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  const transactionLink = await dialog.findByRole("link", { name: transaction.transaction_number });
  expect(transactionLink.getAttribute("href")).toBe(`${mount}transaction/${transaction.transaction_id}`);
  const newRecords = within(await dialog.findByRole("list", { name: "New inventory" }));
  expect(newRecords.getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual([
    `${mount}inventory/${opened.id}`,
  ]);
  expect(post?.value).toMatchObject({
    inventory_id: loaded.id,
    expected_row_version: loaded.row_version,
    split_quantity: opened.quantity,
    reason_id: null,
    idempotency_key: post?.requestId,
  });
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  expect(await screen.findByText(`${changed.quantity} ${changed.uom_code}`)).toBeDefined();
});

it("reloads Stock after Split creates a record", async () => {
  const loaded = stock(1);
  const changed = { ...loaded, quantity: "40.6300", row_version: 5 };
  const opened = stock(2, { quantity: "2.0000" });
  let posted = false;
  start(({ operation, query, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.split");
    if (operation === "inventory.current") {
      const id = query.get("id");
      const rows = posted ? [changed, opened] : [loaded];
      return success({ rows: id ? rows.filter((row) => JSON.stringify(row.id) === id) : rows });
    }
    if (operation === "inventory.split") {
      posted = true;
      return success({ ...transaction, inventory: [changed, opened] }, requestId);
    }
  });
  await select(loaded);
  const dialog = await quantityDialog("Split");
  enterQuantity(dialog, "Split quantity", opened.quantity);
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await dialog.findByRole("list", { name: "New inventory" });
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  const table = within(await screen.findByRole("table", { name: "Current stock" }));
  expect(await table.findByRole("link", { name: opened.id })).toBeDefined();
  expect(table.getByRole("link", { name: loaded.id })).toBeDefined();
});

it("shows the Split quantity refusal on the field and posts the corrected quantity", async () => {
  const row = stock(1);
  const opened = stock(2, { quantity: "2.0000" });
  const changed = { ...row, quantity: "40.6300", row_version: 5 };
  const writes: Call[] = [];
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.split");
    if (call.operation === "inventory.current") {
      const id = call.query.get("id");
      const rows = writes.length > 1 ? [changed, opened] : [row];
      return success({ rows: rows.filter((record) => JSON.stringify(record.id) === id) });
    }
    if (call.operation === "inventory.split") {
      writes.push(call);
      if (call.value?.split_quantity === row.quantity) {
        return Response.json([{
          request_id: call.requestId!,
          error: { code: "invalid_input", detail: { field: "value.split_quantity" } },
        }] satisfies QuantityResponse);
      }
      return success({ ...transaction, inventory: [changed, opened] }, call.requestId);
    }
  }, `inventory/${row.id}`);
  const dialog = await quantityDialog("Split");
  enterQuantity(dialog, "Split quantity", row.quantity);
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await dialog.findByRole("textbox", { name: "Split quantity", description: /value\.split_quantity/ });
  enterQuantity(dialog, "Split quantity", opened.quantity);
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await dialog.findByRole("list", { name: "New inventory" });
  expect(writes.map(({ value }) => value?.split_quantity)).toEqual([row.quantity, opened.quantity]);
});

const quantityOutcomes = [
  { code: "stale_revision", notice: /changed since you loaded it/i },
  { code: "check_violation", notice: /inv_trx_number_check/ },
  { code: "permission_denied", notice: /may not do this/i },
  { code: "uncertain", notice: /result is not known/i },
] as const;

it.each(quantityCommands.flatMap((command) =>
  quantityOutcomes.map((outcome) => ({ command, ...outcome })),
))("reports the $command.label $code outcome", async ({ command, code, notice }) => {
  const row = stock(1);
  const refreshed = { ...row, quantity: "43.2700", row_version: 5 };
  let current = row;
  start(({ operation, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", command.name);
    if (operation === "inventory.current") return success({ rows: [current] });
    if (operation !== command.name) return;
    if (code === "uncertain") return new Response(null, { status: 502 });
    if (code === "stale_revision") current = refreshed;
    const error = code === "stale_revision"
      ? { code, detail: { id: row.id, expected_row_version: row.row_version, observed_row_version: refreshed.row_version } }
      : code === "check_violation"
        ? { code, detail: { constraint: "inv_trx_number_check" } }
        : { code, detail: { operation: operations[command.name].reference } };
    return Response.json([{ request_id: requestId!, error }] satisfies QuantityResponse);
  }, `inventory/${row.id}`);
  const dialog = await quantityDialog(command.label);
  await fillQuantityDialog(dialog, command, "2.00");
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  if (code === "stale_revision" && command.name === "inventory.adjust") {
    const line = within(dialog.getByRole("group", { name: "Lines 1" }));
    expect(await line.findByText(notice)).toBeDefined();
  } else {
    expect((await dialog.findByRole("alert")).textContent).toMatch(notice);
  }
  if (code === "stale_revision") {
    fireEvent.click(await dialog.findByRole("button", { name: "Reload" }));
    expect(await screen.findByText(`${refreshed.quantity} ${refreshed.uom_code}`)).toBeDefined();
  }
  if (code === "uncertain") expect(dialog.getByRole("button", { name: "Send again" })).toBeDefined();
});

it("puts an Adjust line refusal on the submitted row", async () => {
  const field = "value.line[].inventory_id";
  start(({ operation, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.adjust");
    if (operation === "inventory.current") return success({ rows: same });
    if (operation === "inventory.adjust") {
      return Response.json([
        { request_id: requestId!, error: { code: "invalid_input", detail: { field } } },
      ] satisfies QuantityResponse);
    }
  });
  for (const row of same) await select(row);
  const dialog = await quantityDialog("Adjust");
  fireEvent.click(dialog.getByRole("button", { name: "Remove line 1" }));
  flush();
  await choose(dialog.getByLabelText("Reason"), "Count review");
  enterQuantity(dialog, "Target quantity", "24.0100");
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  const line = dialog.getByRole("group", { name: "Lines 1" });
  const matches = (text: string) => text.includes(field);
  await within(line).findByText(matches);
  expect(within(line).getByText(same[1]!.id)).toBeDefined();
  for (const copy of dialog.getAllByText(matches)) expect(line.contains(copy)).toBe(true);
});

it.each(quantityCommands)("restores the same $label posting after sign-in", async (command) => {
  const row = stock(1);
  const path = `inventory/${row.id}`;
  const replaceLocation = vi.fn();
  const writes: Call[] = [];
  function reply(call: Call) {
    if (call.operation === "permission.mine") return grants("inventory.current", command.name);
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation !== command.name) return;
    writes.push(call);
    return new Response(null, { status: writes.length === 2 ? 401 : 502 });
  }
  const visit = start(reply, path, { replaceLocation });
  const dialog = await quantityDialog(command.label);
  await fillQuantityDialog(dialog, command, "2.00");
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  fireEvent.click(await dialog.findByRole("button", { name: "Send again" }));
  const returnTo = `/?${new URLSearchParams({ return_to: mount + path })}`;
  await waitFor(() => expect(replaceLocation).toHaveBeenCalledWith(returnTo));
  visit.unmount();

  start(reply, path);
  const restored = within(await screen.findByRole("dialog", { name: command.label }));
  expect(restored.getByRole<HTMLInputElement>("textbox", { name: command.quantityLabel }).value).toBe("2.00");
  const retry = await restored.findByRole<HTMLButtonElement>("button", { name: "Send again" });
  await waitFor(() => expect(retry.disabled).toBe(false));
  fireEvent.click(retry);
  await waitFor(() => expect(writes[2]?.body).toBe(writes[0]?.body));
});

async function openMove(row: StockRow) {
  await select(row);
  const button = screen.getByRole("button", { name: "Move" });
  await waitFor(() => expect(button.getAttribute("aria-disabled")).toBeNull());
  fireEvent.click(button);
  return within(await screen.findByRole("dialog", { name: "Move" }));
}

async function move(row: StockRow) {
  const dialog = await openMove(row);
  await choose(dialog.getByLabelText("Destination location"), "A02");
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  return dialog;
}

it("offers active Move destinations in the facility and sends the selected location and version", async () => {
  const row = stock(1);
  let posted: Call | undefined;
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation === "inventory.move") {
      posted = call;
      return success({ ...transaction, inventory: [row] }, call.requestId);
    }
  });
  const dialog = await openMove(row);
  const choices = await openChoices(dialog.getByLabelText("Destination location"));
  const active = await choices.findByRole("option", { name: "A02" });
  expect(choices.queryByRole("option", { name: "A03" })).toBeNull();
  expect(choices.queryByRole("option", { name: "B01" })).toBeNull();
  fireEvent.click(active);
  flush();
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await dialog.findByRole("link", { name: transaction.transaction_number });
  expect(posted?.value?.line).toEqual([
    { inventory_id: row.id, expected_row_version: row.row_version, dst_location_id: destination },
  ]);
  expect(posted?.requestId).toBeTruthy();
  expect(posted?.value?.idempotency_key).toBe(posted?.requestId);
});

it("keeps the default business time and posts edits in whole seconds", async () => {
  const opened = new Date(2026, 11, 4, 13, 15, 16, 456);
  const edited = new Date(2026, 11, 4, 13, 15, 17);
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(opened);
  const row = stock(1);
  const times: unknown[] = [];
  start(({ operation, value, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (operation === "inventory.current") return success({ rows: [row] });
    if (operation === "inventory.move") {
      times.push(value?.occurred_at);
      if (times.length === 1) {
        return Response.json([
          {
            request_id: requestId!,
            error: { code: "check_violation", detail: { constraint: "inv_trx_number_check" } },
          },
        ] satisfies MoveResponse);
      }
      return success({ ...transaction, inventory: [row] }, requestId);
    }
  });
  const dialog = await move(row);
  await dialog.findByRole("alert");
  const post = await dialog.findByRole<HTMLButtonElement>("button", { name: "Post" });
  await waitFor(() => expect(post.disabled).toBe(false));
  fireEvent.input(dialog.getByRole("textbox", { name: "Business time" }), {
    target: { value: "2026-12-04 13:15:17" },
  });
  flush();
  fireEvent.click(post);
  await waitFor(() => expect(times).toEqual([opened.toISOString(), edited.toISOString()]));
});

const tests = [
  ["completed", "Transaction"],
  ["stale_revision", "changed since you loaded it"],
  ["check_violation", "inv_trx_number_check"],
  ["invalid_input", "value.line[].dst_location_id"],
  ["permission_denied", "You may not do this"],
  ["uncertain", "The result is not known"],
] as const;

it.each(tests)("shows the %s posting outcome in the dialog", async (outcome, notice) => {
  const original = stock(1);
  let current = original;
  let permissionReads = 0;
  const writes: Call[] = [];
  const readsById: string[] = [];
  function complete(requestId?: string) {
    current = { ...original, ...moved };
    return success({ ...transaction, inventory: [current] }, requestId);
  }
  start((call) => {
    const { operation, requestId, query } = call;
    if (operation === "permission.mine") {
      permissionReads++;
      return permissionReads === 1 ? grants("inventory.current", "inventory.move") : grants("inventory.current");
    }
    if (operation === "inventory.current") {
      const id = query.get("id");
      if (id) readsById.push(JSON.parse(id));
      return success({ rows: [current] });
    }
    if (operation === "inventory.move") {
      writes.push(call);
      if (outcome === "completed") return complete(requestId);
      if (outcome === "uncertain") return new Response(null, { status: 502 });
      if (outcome === "permission_denied") return Response.json({ error: { code: outcome } }, { status: 403 });
      if (outcome === "stale_revision") {
        current = { ...original, ...moved };
        const reply = [
          {
            request_id: requestId!,
            error: {
              code: outcome,
              detail: {
                id: original.id,
                expected_row_version: original.row_version,
                observed_row_version: current.row_version,
              },
            },
          },
        ] satisfies MoveResponse;
        return Response.json(reply);
      }
      const reply = [
        {
          request_id: requestId!,
          error:
            outcome === "invalid_input"
              ? { code: outcome, detail: { field: notice } }
              : { code: outcome, detail: { constraint: notice } },
        },
      ] satisfies MoveResponse;
      return Response.json(reply);
    }
  });
  const dialog = await move(original);
  const alert = outcome === "completed" ? await dialog.findByRole("status") : await dialog.findByRole("alert");
  expect(alert.textContent).toContain(notice);
  if (outcome === "invalid_input" || outcome === "check_violation") {
    expect(dialog.queryByRole("button", { name: "Send again" })).toBeNull();
  }

  if (outcome === "uncertain") {
    fireEvent.click(dialog.getByRole("button", { name: "Send again" }));
    await waitFor(() => expect(writes[1]?.body).toBe(writes[0]?.body));
    return;
  }
  if (outcome === "stale_revision") fireEvent.click(dialog.getByRole("button", { name: "Reload" }));
  if (outcome === "completed") {
    const link = await dialog.findByRole("link", { name: transaction.transaction_number });
    expect(link.getAttribute("href")).toBe(`${mount}transaction/${transaction.transaction_id}`);
    await waitFor(() => expect(dialog.getByRole<HTMLButtonElement>("button", { name: "Close" }).disabled).toBe(false));
    fireEvent.click(dialog.getByRole("button", { name: "Close" }));
  }
  if (outcome === "completed" || outcome === "stale_revision") {
    expect(await screen.findByRole("cell", { name: current.location_number })).toBeDefined();
    expect(readsById).toEqual([original.id]);
  }
  if (outcome === "permission_denied") {
    await waitFor(() => expect(permissionReads).toBe(2));
    fireEvent.click(dialog.getByRole("button", { name: "Close" }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Move" }).getAttribute("aria-disabled")).toBe("true"),
    );
  } else {
    expect(permissionReads).toBe(1);
  }
});

it("previews the Merge record count and shows the refreshed destination quantity after posting", async () => {
  const source = stock(1, { quantity: "9007199254740993.001" });
  const target = stock(2, { quantity: "0.009", row_version: 7 });
  const rows = [source, target];
  const posted = { ...target, quantity: "9007199254740993.01", row_version: 8 };
  const refreshed = { ...posted, quantity: "9007199254740993.0100" };
  const writes: Call[] = [];
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.merge");
    if (call.operation === "inventory.current") {
      return success({ rows: call.query.get("id") === JSON.stringify(target.id) ? [refreshed] : rows });
    }
    if (call.operation === "inventory.merge") {
      writes.push(call);
      return success({ ...transaction, inventory: [posted] }, call.requestId);
    }
  });
  for (const row of rows) await select(row);
  const button = screen.getByRole("button", { name: "Merge" });
  await waitFor(() => expect(button.getAttribute("aria-disabled")).toBeNull());
  fireEvent.click(button);
  const dialog = within(await screen.findByRole("dialog", { name: "Merge" }));
  await choose(dialog.getByLabelText("Destination inventory"), target.id);
  const closingRow = dialog.getByText("closes").closest("tr")!;
  expect(within(closingRow).getByRole("link", { name: source.id }).getAttribute("href")).toBe(
    `${mount}inventory/${source.id}`,
  );
  const receivingRow = dialog.getByRole("cell", { name: "receives 1 records" }).closest("tr")!;
  expect(within(receivingRow).getByRole("link", { name: target.id })).toBeDefined();
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await dialog.findByRole("link", { name: transaction.transaction_number });
  expect(writes[0]?.value).toMatchObject({
    dst_inventory_id: target.id,
    line: rows.map((row) => ({ inventory_id: row.id, expected_row_version: row.row_version })),
  });
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  const stockTable = within(await screen.findByRole("table", { name: "Current stock" }));
  const targetRow = stockTable.getByRole("link", { name: target.id }).closest("tr")!;
  expect(within(targetRow).getByRole("cell", { name: refreshed.quantity })).toBeDefined();
});

function historyEffects(count: number) {
  return Array.from({ length: count }, (_, index) => ({
    cursor: `effect-${index}`,
    effect: {
      occurred_at: "2026-12-03T12:00:00Z",
      created_at: "2026-12-03T13:00:00Z",
      action_name: `Update ${index}`,
      src_quantity: "42.6300",
      dst_quantity: "42.6400",
      transaction_id: transaction.transaction_id,
      transaction_number: transaction.transaction_number,
    },
  }));
}

it("pages through history from newest to oldest until an empty read and reuses pages on Previous", async () => {
  const record = stock(1);
  const history = historyEffects(4);
  const older = history.slice(0, 2);
  const newest = history.slice(2);
  const newestCursor = JSON.stringify(newest[0]!.cursor);
  const olderCursor = JSON.stringify(older[0]!.cursor);
  const reads: URLSearchParams[] = [];
  start(({ operation, query }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.history");
    if (operation === "inventory.current") return success({ rows: [record] });
    if (operation === "inventory.history") {
      reads.push(query);
      const before = query.get("before_cursor");
      if (before === null) return success({ rows: newest });
      if (before === newestCursor) return success({ rows: older });
      if (before === olderCursor) return success({ rows: [] });
    }
  }, `inventory/${record.id}`);
  const panel = within(await screen.findByRole("tabpanel", { name: "History" }));
  const expectedOrder = (rows: typeof history) => rows.map(({ effect }) => effect.action_name).reverse();
  const displayedOrder = () =>
    panel
      .getAllByRole("row")
      .slice(1)
      .map((row) => within(row).getByText(/^Update /).textContent);
  const next = () => panel.getByRole<HTMLButtonElement>("button", { name: "Next page" });
  const previous = () => panel.getByRole<HTMLButtonElement>("button", { name: "Previous page" });

  await panel.findByText(newest.at(-1)!.effect.action_name);
  expect(reads[0]?.get("newest_first")).toBe("true");
  expect(displayedOrder()).toEqual(expectedOrder(newest));

  expect(next().disabled).toBe(false);
  fireEvent.click(next());
  await panel.findByText(older.at(-1)!.effect.action_name);
  expect(displayedOrder()).toEqual(expectedOrder(older));
  await waitFor(() => expect(next().disabled).toBe(false));
  fireEvent.click(next());
  await waitFor(() => {
    expect(previous().disabled).toBe(false);
    expect(next().disabled).toBe(true);
  });
  expect(reads.map((query) => query.get("before_cursor"))).toEqual([null, newestCursor, olderCursor]);
  for (const query of reads) {
    expect(query.get("inventory_id")).toBe(JSON.stringify(record.id));
    expect(query.has("after_cursor")).toBe(false);
  }
  expect(displayedOrder()).toEqual(expectedOrder(older));

  const readsBeforePrevious = reads.length;
  fireEvent.click(previous());
  await panel.findByText(newest.at(-1)!.effect.action_name);
  expect(displayedOrder()).toEqual(expectedOrder(newest));
  expect(reads).toHaveLength(readsBeforePrevious);
});

it("clears a failed older history read when Previous shows a page already read", async () => {
  const record = stock(1);
  const [older, newest] = historyEffects(2);
  start(({ operation, query }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.history");
    if (operation === "inventory.current") return success({ rows: [record] });
    if (operation === "inventory.history") {
      const before = query.get("before_cursor");
      if (before === null) return success({ rows: [newest] });
      if (before === JSON.stringify(newest!.cursor)) return success({ rows: [older] });
      return new Response(null, { status: 502 });
    }
  }, `inventory/${record.id}`);
  const panel = within(await screen.findByRole("tabpanel", { name: "History" }));
  await panel.findByText(newest!.effect.action_name);
  const next = panel.getByRole<HTMLButtonElement>("button", { name: "Next page" });
  fireEvent.click(next);
  await panel.findByText(older!.effect.action_name);
  fireEvent.click(next);
  await panel.findByRole("alert");
  fireEvent.click(panel.getByRole("button", { name: "Previous page" }));
  await panel.findByText(newest!.effect.action_name);
  expect(panel.queryByRole("alert")).toBeNull();
});

it("traces between the same records after choosing the selected direction again", async () => {
  const record = stock(1);
  const other = stock(2);
  const traces: URLSearchParams[] = [];
  start(({ operation, query }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.trace");
    if (operation === "inventory.current") return success({ rows: [record] });
    if (operation === "inventory.trace") {
      traces.push(query);
      return success({ effects: [], truncated: false });
    }
  }, `inventory/${record.id}`);
  fireEvent.click(await screen.findByRole("tab", { name: "Trace" }));
  const panel = within(await screen.findByRole("tabpanel", { name: "Trace" }));
  const trace = panel.getByRole<HTMLButtonElement>("button", { name: "Trace inventory" });
  await waitFor(() => expect(trace.disabled).toBe(false));
  const direction = panel.getByLabelText("Direction");
  await choose(direction, "Between records");
  fireEvent.input(panel.getByRole("textbox", { name: "Other inventory number" }), { target: { value: other.id } });
  await choose(direction, "Between records");
  fireEvent.click(trace);
  await waitFor(() =>
    expect([traces.at(-1)?.get("direction"), traces.at(-1)?.get("target_inventory_id")]).toEqual([
      JSON.stringify("between"),
      JSON.stringify(other.id),
    ]),
  );
});

it("keeps the result unknown when a retry loses permission", async () => {
  const row = stock(1);
  let permissionReads = 0;
  const writes: Call[] = [];
  start((call) => {
    if (call.operation === "permission.mine") {
      return ++permissionReads === 1
        ? grants("inventory.current", "inventory.move")
        : new Response(null, { status: 502 });
    }
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation === "inventory.move") {
      writes.push(call);
      return writes.length === 1
        ? new Response(null, { status: 502 })
        : Response.json({ error: { code: "permission_denied" } }, { status: 403 });
    }
  });
  const dialog = await move(row);
  fireEvent.click(await dialog.findByRole("button", { name: "Send again" }));
  await dialog.findByText(/retry refused.*you may not do this/i);
  expect(dialog.getByRole("alert").textContent).toMatch(/result is not known/i);
  expect(writes.at(-1)?.requestId).toBe(writes[0]?.requestId);
  await waitFor(() => {
    expect(dialog.getByRole<HTMLButtonElement>("button", { name: "Send again" }).disabled).toBe(true);
  });
  expect(permissionReads).toBe(2);
  fireEvent.click(dialog.getByRole("button", { name: "Close" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(screen.queryByRole("link", { name: row.id })).toBeNull();
  expect(screen.queryByRole("button", { name: "Move" })).toBeNull();
});

it("drops the previous user’s rows and dialog before loading the new user’s stock", async () => {
  const previous = stock(1);
  const current = stock(2);
  const nextUser = "00000000-0000-4000-8000-000000000008";
  const renewal = (userId: string) => ({
    status: "signedIn" as const,
    userId,
    expiresAt: Date.now() / 1000 + 3600,
    loginExpiresAt: Date.now() / 1000 + 7200,
  });
  let report: Parameters<typeof runtime.keepSession>[0]["onState"] | undefined;
  vi.spyOn(runtime, "keepSession").mockImplementation(({ onState }) => {
    report = onState;
    queueMicrotask(() => onState(renewal(user)));
    return { stop() {}, async signIn() {}, async signOut() {} };
  });
  let sendPermissions!: (response: Response) => void;
  const permissions = new Promise<Response>((resolve) => {
    sendPermissions = resolve;
  });
  let permissionReads = 0;
  let activeRow = previous;
  start(({ operation }) => {
    if (operation === "permission.mine") {
      return ++permissionReads === 1 ? grants("inventory.current", "inventory.move") : permissions;
    }
    if (operation === "inventory.current") return success({ rows: [activeRow] });
  });
  await select(previous);
  const moveButton = screen.getByRole("button", { name: "Move" });
  await waitFor(() => expect(moveButton.hasAttribute("aria-disabled")).toBe(false));
  fireEvent.click(moveButton);
  await screen.findByRole("dialog", { name: "Move" });

  activeRow = current;
  report!(renewal(nextUser));
  await screen.findByText(/loading permissions/i);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByText(previous.id)).toBeNull();
  expect(screen.queryByText(current.id)).toBeNull();
  sendPermissions(grants("inventory.current"));
  await screen.findByRole("link", { name: current.id });
  expect(screen.getByText(`Signed in as ${nextUser}`)).toBeDefined();
  await select(current);
  expect(screen.getByRole("button", { name: "Move" }).getAttribute("aria-disabled")).toBe("true");
});

it("keeps the stock filters when their selected choices are chosen again", async () => {
  const rows = Array.from({ length: 100 }, (_, index) => stock(index + 1));
  let firstPage: Record<string, string> = {};
  let nextPage: Record<string, string> | undefined;
  start(({ operation, query }) => {
    if (operation === "permission.mine") return grants("inventory.current");
    if (operation === "inventory.current") {
      const { after_cursor, ...filters } = Object.fromEntries(query);
      if (after_cursor !== undefined) {
        nextPage = filters;
        return success({ rows: [] });
      }
      firstPage = filters;
      return success({ rows });
    }
  });
  const filters = within(await screen.findByRole("group", { name: "Stock filters" }));
  const controls = filters.getAllByRole("button").filter((button) => button.getAttribute("aria-haspopup") === "listbox");
  expect(controls.length).toBeGreaterThan(0);
  for (const control of controls) {
    const choices = await openChoices(control);
    const [option] = await choices.findAllByRole("option", { selected: false });
    fireEvent.click(option!);
    flush();
  }
  const next = screen.getByRole<HTMLButtonElement>("button", { name: "Next page" });
  await waitFor(() => expect(next.disabled).toBe(false));
  const beforeReselection = firstPage;
  expect(Object.keys(beforeReselection).length).toBeGreaterThan(0);
  for (const control of controls) {
    const choices = await openChoices(control);
    fireEvent.click(await choices.findByRole("option", { selected: true }));
    flush();
  }
  await waitFor(() => expect(next.disabled).toBe(false));
  fireEvent.click(next);
  await waitFor(() => expect(nextPage).toEqual(beforeReselection));
});

it.each(["location", "status"] as const)("removes a posted row that leaves the %s filter", async (filter) => {
  const row = stock(1);
  const unaffected = stock(2);
  const statusPosting = filter === "status";
  const operation = statusPosting ? "inventory.status_change" : "inventory.move";
  const destStatus = { ...status, id: 2, code: "held", name: "Held" };
  const updated = { ...row, ...(statusPosting ? { status_id: destStatus.id, status_name: destStatus.name } : moved) };
  const filteredReads: string[] = [];
  const updatedReads: string[] = [];
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", operation);
    if (call.operation === "inventory_status.query") return success(page([status, destStatus]));
    if (call.operation === "inventory.current") {
      const id = call.query.get("id");
      if (id) {
        updatedReads.push(JSON.parse(id));
        return success({ rows: [updated] });
      }
      const selection = call.query.get(statusPosting ? "status_id" : "location_id");
      if (selection) filteredReads.push(selection);
      return success({ rows: [row, unaffected] });
    }
    if (call.operation === operation) {
      return success({ ...transaction, inventory: [updated] }, call.requestId);
    }
  });
  const label = statusPosting ? "Status" : "Location";
  const filters = within(await screen.findByRole("group", { name: "Stock filters" }));
  await choose(filters.getByLabelText(label), statusPosting ? status.name : "A01");
  await waitFor(() =>
    expect(filteredReads).toContain(statusPosting ? JSON.stringify(status.id) : JSON.stringify(location)),
  );
  await waitFor(() =>
    expect(screen.getByRole("navigation", { name: "Table pages" }).getAttribute("aria-busy")).not.toBe("true"),
  );
  let dialog: ReturnType<typeof within>;
  if (statusPosting) {
    await select(row);
    fireEvent.click(screen.getByRole("button", { name: "Status" }));
    dialog = within(await screen.findByRole("dialog", { name: "Status" }));
    await choose(dialog.getByLabelText("Destination status"), destStatus.name);
    await choose(dialog.getByLabelText("Reason"), "Count review");
    fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  } else {
    dialog = await move(row);
  }
  await dialog.findByRole("link", { name: transaction.transaction_number });
  const close = dialog.getByRole("button", { name: "Close" }) as HTMLButtonElement;
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  await screen.findByRole("link", { name: unaffected.id });
  expect(updatedReads).toEqual([row.id]);
  expect(screen.queryByRole("link", { name: row.id })).toBeNull();
  expect(screen.queryByRole("checkbox", { name: `Select row ${row.id}` })).toBeNull();
  expect(screen.getByRole("button", { name: statusPosting ? "Status" : "Move" }).getAttribute("aria-disabled")).toBe(
    "true",
  );
});

it("uses the configured org hostname and keeps the page scheme and port", async () => {
  start(({ operation }) => {
    if (operation === "permission.mine") return grants();
  });
  const link = await screen.findByRole<HTMLAnchorElement>("link", { name: "Org landing page" });
  const address = new URL(link.href);
  expect(address.protocol).toBe(window.location.protocol);
  expect(address.port).toBe(window.location.port);
  expect(address.hostname).toBe(orgHost);
  expect(address.pathname).toBe("/");
});

it("keeps the first result unknown when the retry reports an idempotency conflict", async () => {
  const row = stock(1);
  const writes: Call[] = [];
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation === "inventory.move") {
      writes.push(call);
      if (writes.length === 1) return new Response(null, { status: 502 });
      const reply = [
        {
          request_id: call.requestId!,
          error: { code: "idempotency_conflict", detail: { field: "value.idempotency_key" } },
        },
      ] satisfies MoveResponse;
      return Response.json(reply);
    }
  });

  const dialog = await move(row);
  fireEvent.click(await dialog.findByRole("button", { name: "Send again" }));
  const refusal = await dialog.findByText(/retry refused.*idempotency conflict/i);
  expect(refusal.textContent).toContain("value.idempotency_key");
  expect(dialog.getByRole("alert").textContent).toMatch(/result is not known/i);
  expect(dialog.queryByRole("button", { name: "Post" })).toBeNull();
  expect(writes.at(-1)?.body).toBe(writes[0]?.body);
});

it("blocks preview links during posting and lets a refused draft post with a new request ID", async () => {
  const row = stock(1);
  const writes: Call[] = [];
  let respond!: (response: Response) => void;
  const firstResult = new Promise<Response>((resolve) => {
    respond = resolve;
  });
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation === "inventory.move") {
      writes.push(call);
      return writes.length === 1 ? firstResult : success({ ...transaction, inventory: [row] }, call.requestId);
    }
  });

  const dialog = await move(row);
  await waitFor(() => expect(writes[0]?.requestId).toBeTruthy());
  const preview = within(dialog.getByRole("table", { name: "Posting preview" }));
  expect(preview.getByText(row.id)).toBeDefined();
  expect(preview.queryByRole("link", { name: row.id })).toBeNull();
  expect(dialog.getByRole<HTMLButtonElement>("button", { name: "Close" }).disabled).toBe(true);
  expect(window.location.pathname).toBe(mount);
  const reply = [
    {
      request_id: writes[0]!.requestId!,
      error: { code: "invalid_input", detail: { field: "value.memo" } },
    },
  ] satisfies MoveResponse;
  respond(Response.json(reply));
  expect((await dialog.findByRole("alert")).textContent).toContain("value.memo");
  expect(await preview.findByRole("link", { name: row.id })).toBeDefined();

  const memo = dialog.getByLabelText<HTMLTextAreaElement>("Memo");
  expect(memo.disabled).toBe(false);
  fireEvent.input(memo, { target: { value: "Corrected memo" } });
  flush();
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await dialog.findByRole("link", { name: transaction.transaction_number });
  const newRequest = writes.at(-1);
  expect(newRequest?.requestId).toBeTruthy();
  expect(newRequest?.requestId).not.toBe(writes[0]?.requestId);
  expect(newRequest?.value).toMatchObject({ memo: "Corrected memo", idempotency_key: newRequest?.requestId });
});

it.each([false, true])("refreshes a full filtered page after a removal, with more rows: %s", async (hasMore) => {
  const rows = Array.from({ length: hasMore ? 202 : 200 }, (_, index) => stock(index + 1));
  const movedRow = rows[100]!;
  const secondPageCursor = rows[99]!.cursor;
  const newEnd = rows[200];
  const pageReads: (string | undefined)[] = [];
  let posted = false;
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.move") {
      posted = true;
      return success({ ...transaction, inventory: [{ ...movedRow, ...moved }] }, call.requestId);
    }
    if (call.operation === "inventory.current") {
      if (call.query.has("id")) return success({ rows: [{ ...movedRow, ...moved }] });
      if (call.query.get("location_id") !== JSON.stringify(location)) return success({ rows: rows.slice(0, 100) });
      const after = call.query.get("after_cursor");
      const cursor = after ? (JSON.parse(after) as string) : undefined;
      pageReads.push(cursor);
      const filtered = posted ? rows.filter(({ id }) => id !== movedRow.id) : rows;
      const offset = filtered.findIndex((row) => row.cursor === cursor) + 1;
      return success({ rows: filtered.slice(offset, offset + 100) });
    }
  });

  const filters = within(await screen.findByRole("group", { name: "Stock filters" }));
  await choose(filters.getByLabelText("Location"), "A01");
  const next = () => screen.getByRole<HTMLButtonElement>("button", { name: "Next page" });
  await waitFor(() => {
    expect(pageReads).toHaveLength(1);
    expect(next().disabled).toBe(false);
  });
  fireEvent.click(next());
  const dialog = await move(movedRow);
  await dialog.findByRole("link", { name: transaction.transaction_number });
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  const table = within(await screen.findByRole("table", { name: "Current stock" }));
  expect(pageReads.slice(-2)).toEqual([secondPageCursor, secondPageCursor]);
  expect(table.queryByRole("link", { name: movedRow.id })).toBeNull();
  expect(next().disabled).toBe(!hasMore);
  if (newEnd) {
    expect(table.getByRole("link", { name: newEnd.id })).toBeDefined();
    fireEvent.click(next());
    await table.findByRole("link", { name: rows.at(-1)!.id });
    expect(pageReads.at(-1)).toBe(newEnd.cursor);
  }
});

it.each([
  "same user and mount",
  "dismissal after restore",
  "different user",
  "different mount",
  "invalid timestamp",
] as const)("handles the saved posting after sign-in with %s", async (session) => {
  const row = stock(1);
  const writes: Call[] = [];
  const save = vi.spyOn(Storage.prototype, "setItem");
  const replaceLocation = vi.fn();
  function reply(call: Call) {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation === "inventory.move") {
      writes.push(call);
      if (writes.length === 1) return new Response(null, { status: 502 });
      if (writes.length === 2) return new Response(null, { status: 401 });
      return success({ ...transaction, inventory: [row] }, call.requestId);
    }
  }

  const beforeSignIn = start(reply, "", { replaceLocation });
  const original = await openMove(row);
  await choose(original.getByLabelText("Destination location"), "A02");
  await choose(original.getByLabelText("Reason"), "Count review");
  fireEvent.click(original.getByRole("button", { name: "Post" }));
  fireEvent.click(await original.findByRole("button", { name: "Send again" }));
  await waitFor(() => expect(replaceLocation).toHaveBeenCalledWith(signInPath));
  beforeSignIn.unmount();

  const [key, stored] = save.mock.lastCall!;
  if (session === "invalid timestamp") {
    const entry = JSON.parse(stored);
    entry.posting.item.value.occurred_at = "invalid";
    sessionStorage.setItem(key, JSON.stringify(entry));
  }
  start(
    (call) =>
      call.operation === "location.query" || call.operation === "inv_trx_reason.query"
        ? success(page([]))
        : reply(call),
    "",
    {
      userId: session === "different user" ? "another-user" : user,
      appMount: session === "different mount" ? "/other-project/wamn-inventory/" : mount,
    },
  );
  if (session !== "same user and mount" && session !== "dismissal after restore") {
    await screen.findByRole("heading", { name: "Stock" });
    expect(sessionStorage.getItem(key)).toBeNull();
    expect(screen.queryByRole("dialog", { name: "Move" })).toBeNull();
    expect(writes).toHaveLength(2);
    return;
  }
  const restored = within(await screen.findByRole("dialog", { name: "Move" }));
  expect(sessionStorage.getItem(key)).toBe(stored);
  if (session === "dismissal after restore") {
    fireEvent.click(restored.getByRole("button", { name: "Close" }));
    await screen.findByRole("heading", { name: "Stock" });
    expect(sessionStorage.getItem(key)).toBeNull();
    return;
  }
  expect(restored.getByRole("alert").textContent).toMatch(/result is not known/i);
  const preview = within(restored.getByRole("table", { name: "Posting preview" }));
  expect(preview.getByRole("link", { name: row.id })).toBeDefined();
  expect(preview.getByRole("cell", { name: new RegExp(destination) })).toBeDefined();
  expect(restored.getByLabelText("Reason").textContent).toBe("3");
  const retry = restored.getByRole<HTMLButtonElement>("button", { name: "Send again" });
  await waitFor(() => expect(retry.disabled).toBe(false));
  fireEvent.click(retry);
  await restored.findByRole("link", { name: transaction.transaction_number });
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(writes.at(-1)?.requestId).toBe(writes[0]?.requestId);
  expect(writes.at(-1)?.body).toBe(writes[0]?.body);
});

it("keeps Reload after a failed refill and a failed Previous read on page two", async () => {
  const rows = Array.from({ length: 201 }, (_, index) => stock(index + 1));
  const row = rows[100]!;
  const beforePageTwo = JSON.stringify(rows[99]!.cursor);
  let posted = false;
  let fail = true;
  let finishReload!: (response: Response) => void;
  const reloadResponse = new Promise<Response>((resolve) => {
    finishReload = resolve;
  });
  start((call) => {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.move") {
      posted = true;
      return success({ ...transaction, inventory: [{ ...row, ...moved }] }, call.requestId);
    }
    if (call.operation === "inventory.current") {
      if (call.query.has("id")) return success({ rows: [{ ...row, ...moved }] });
      const pageTwo = call.query.get("after_cursor") === beforePageTwo;
      if (!posted) return success({ rows: pageTwo ? rows.slice(100, 200) : rows.slice(0, 100) });
      if (!pageTwo) return Response.json({ error: { code: "previous_unavailable" } }, { status: 503 });
      if (fail) {
        fail = false;
        return Response.json({ error: { code: "unavailable" } }, { status: 503 });
      }
      return reloadResponse;
    }
  });

  const filters = within(await screen.findByRole("group", { name: "Stock filters" }));
  await choose(filters.getByLabelText("Location"), "A01");
  const next = () => screen.getByRole<HTMLButtonElement>("button", { name: "Next page" });
  await waitFor(() => expect(next().disabled).toBe(false));
  fireEvent.click(next());
  const dialog = await move(row);
  await dialog.findByText(/unavailable/i);
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);

  const table = within(await screen.findByRole("table", { name: "Current stock" }));
  expect(table.queryByRole("link", { name: row.id })).toBeNull();
  const reload = await screen.findByRole<HTMLButtonElement>("button", { name: "Reload" });
  expect(reload.closest('[role="alert"]')?.textContent).toMatch(/unavailable/i);
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "Next page" }).disabled).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "Previous page" }));
  await screen.findByText(/previous_unavailable/i);
  expect(next().disabled).toBe(true);
  expect(reload.disabled).toBe(false);
  fireEvent.click(reload);
  await waitFor(() => expect(reload.disabled).toBe(true));
  expect(reload.closest('[role="alert"]')?.textContent).toMatch(/unavailable/i);
  finishReload(success({ rows: rows.slice(101) }));
  await table.findByRole("link", { name: rows.at(-1)!.id });
  expect(screen.queryByRole("button", { name: "Reload" })).toBeNull();
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "Next page" }).disabled).toBe(false);
});

it("keeps the uncertain posting open when saving fails and lets sign-in try again", async () => {
  const row = stock(1);
  let posts = 0;
  let originalRequestId: string | undefined;
  const save = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("Storage is unavailable", "QuotaExceededError");
  });
  const replaceLocation = vi.fn();
  start(
    ({ operation, requestId }) => {
      if (operation === "permission.mine") return grants("inventory.current", "inventory.move");
      if (operation === "inventory.current") return success({ rows: [row] });
      if (operation === "inventory.move") {
        if (++posts === 1) originalRequestId = requestId;
        return new Response(null, { status: posts === 1 ? 502 : 401 });
      }
    },
    "",
    { replaceLocation },
  );

  const dialog = await move(row);
  fireEvent.click(await dialog.findByRole("button", { name: "Send again" }));
  await dialog.findByText(/could not save.*storage is unavailable/i);
  expect(dialog.getByText(/result is not known/i)).toBeDefined();
  expect(replaceLocation).not.toHaveBeenCalled();
  const [key] = save.mock.lastCall!;
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(originalRequestId).toBeTruthy();
  save.mockRestore();
  fireEvent.click(dialog.getByRole("button", { name: "Try sign-in again" }));
  await waitFor(() => expect(replaceLocation).toHaveBeenCalledWith(signInPath));
  expect(JSON.parse(sessionStorage.getItem(key) ?? "null")).toMatchObject({
    posting: { item: { request_id: originalRequestId } },
  });
  expect(posts).toBe(2);
});

it("restores an in-flight first posting across repeated tab reloads", async () => {
  const row = stock(1);
  const writes: Call[] = [];
  const save = vi.spyOn(Storage.prototype, "setItem");
  let finishFirstPost!: (response: Response) => void;
  const firstPost = new Promise<Response>((resolve) => {
    finishFirstPost = resolve;
  });
  function reply(call: Call) {
    if (call.operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (call.operation === "inventory.current") return success({ rows: [row] });
    if (call.operation === "inventory.move") {
      writes.push(call);
      if (writes.length === 1) return firstPost;
      return success({ ...transaction, inventory: [row] }, call.requestId);
    }
  }
  const firstView = start(reply);
  await move(row);
  await waitFor(() => expect(writes).toHaveLength(1));
  const [key, stored] = save.mock.lastCall!;
  expect(sessionStorage.getItem(key)).toBe(stored);
  firstView.unmount();
  finishFirstPost(new Response(null, { status: 502 }));

  const secondView = start(reply);
  const restored = within(await screen.findByRole("dialog", { name: "Move" }));
  expect(restored.getByRole("alert").textContent).toMatch(/result is not known/i);
  expect(sessionStorage.getItem(key)).toBe(stored);
  secondView.unmount();

  start(reply);
  const dialog = within(await screen.findByRole("dialog", { name: "Move" }));
  const retry = await dialog.findByRole<HTMLButtonElement>("button", { name: "Send again" });
  await waitFor(() => expect(retry.disabled).toBe(false));
  fireEvent.click(retry);
  await dialog.findByRole("link", { name: transaction.transaction_number });
  expect(writes[1]?.body).toBe(writes[0]?.body);
});

it("keeps the pending dialog open and the request ID saved when the browser goes back", async () => {
  const row = stock(1);
  const save = vi.spyOn(Storage.prototype, "setItem");
  let finishPost!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => {
    finishPost = resolve;
  });
  const post = vi.fn((_requestId?: string) => pending);
  start(({ operation, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (operation === "inventory.current") return success({ rows: [row] });
    if (operation === "inventory.move") return post(requestId);
  }, "previous-page");
  await screen.findByRole("heading", { name: "Page not found" });
  window.history.pushState(null, "", mount);
  window.dispatchEvent(new PopStateEvent("popstate"));

  await move(row);
  await waitFor(() => expect(post).toHaveBeenCalled());
  const dialog = screen.getByRole("dialog", { name: "Move" });
  const [requestId] = post.mock.calls[0]!;
  expect(requestId).toBeTruthy();
  const [key] = save.mock.lastCall!;
  window.history.back();
  await screen.findByText("Page not found", { selector: "h1" });
  expect(screen.getByRole("dialog", { name: "Move" })).toBe(dialog);
  expect(JSON.parse(sessionStorage.getItem(key) ?? "null")).toMatchObject({
    posting: { item: { request_id: requestId } },
  });
  finishPost(new Response(null, { status: 502 }));
});

it("refreshes Stock when a record Move completes after the browser goes back", async () => {
  let current = stock(1);
  let finishPost: (() => void) | undefined;
  start(({ operation, requestId }) => {
    if (operation === "permission.mine") return grants("inventory.current", "inventory.move");
    if (operation === "inventory.current") return success({ rows: [current] });
    if (operation === "inventory.move") {
      return new Promise<Response>((resolve) => {
        finishPost = () => {
          current = { ...current, ...moved };
          resolve(success({ ...transaction, inventory: [current] }, requestId));
        };
      });
    }
  });
  fireEvent.click(await screen.findByRole("link", { name: current.id }));
  await screen.findByRole("heading", { name: `Inventory ${current.id}` });
  const button = await screen.findByRole("button", { name: "Move" });
  await waitFor(() => expect(button.getAttribute("aria-disabled")).toBeNull());
  fireEvent.click(button);
  const dialog = within(await screen.findByRole("dialog", { name: "Move" }));
  await choose(dialog.getByLabelText("Destination location"), moved.location_number);
  fireEvent.click(dialog.getByRole("button", { name: "Post" }));
  await waitFor(() => expect(finishPost).toBeDefined());

  window.history.back();
  await screen.findByText(current.location_number, { selector: "main.inventory-page td" });
  finishPost!();
  const close = dialog.getByRole<HTMLButtonElement>("button", { name: "Close" });
  await waitFor(() => expect(close.disabled).toBe(false));
  fireEvent.click(close);
  await screen.findByRole("cell", { name: moved.location_number });
});

it("keeps the sign-in retry after a first Post returns 401 while storage is unavailable", async () => {
  const row = stock(1);
  const save = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("Storage is unavailable", "QuotaExceededError");
  });
  const replaceLocation = vi.fn();
  start(
    ({ operation }) => {
      if (operation === "permission.mine") return grants("inventory.current", "inventory.move");
      if (operation === "inventory.current") return success({ rows: [row] });
      if (operation === "inventory.move") return new Response(null, { status: 401 });
    },
    "",
    { replaceLocation },
  );
  const dialog = await move(row);
  const retry = await dialog.findByRole("button", { name: "Try sign-in again" });
  const storageError = retry.closest('[role="alert"]');
  expect(storageError?.textContent).toMatch(/storage is unavailable/i);
  await waitFor(() =>
    expect(dialog.getAllByRole("alert").some((alert) => alert !== storageError && !!alert.textContent?.trim())).toBe(
      true,
    ),
  );
  expect(replaceLocation).not.toHaveBeenCalled();
  fireEvent.click(retry);
  await waitFor(() => expect(replaceLocation).toHaveBeenCalledWith(signInPath));
  expect(sessionStorage.getItem(save.mock.lastCall![0])).toBeNull();
});
