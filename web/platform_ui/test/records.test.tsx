import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { createServerPage, Records } from "../src/records";

import "./fixtures";

type ServerPage<Row> = Awaited<ReturnType<Parameters<typeof createServerPage<Row>>[0]>>;

describe("Records pagination", () => {
  it("pages returned rows, keeps row actions attached, and handles shrinking and empty results", () => {
    const all = Array.from({ length: 51 }, (_, index) => ({ id: String(index + 1) }));
    const [rows, setRows] = createSignal(all);
    let opened = "";
    render(() => (
      <Records
        refresh={() => {}}
        id="records"
        title="Records"
        rows={rows()}
        rowKey={(row) => row.id}
        columns={[{ id: "id", header: "Record" }]}
        cells={{ id: (cell) => <button onClick={() => (opened = cell.row.id)}>{cell.row.id}</button> }}
      />
    ));
    const table = screen.getByRole("table", { name: "Records" });
    const pages = within(screen.getByRole("navigation", { name: "Table pages" }));
    const previous = pages.getByRole("button", { name: "Previous page" }) as HTMLButtonElement;
    const next = pages.getByRole("button", { name: "Next page" }) as HTMLButtonElement;
    const visible = () =>
      within(table)
        .queryAllByRole("button")
        .map((button) => button.textContent);
    expect(visible()).toEqual(all.slice(0, 25).map((row) => row.id));
    expect(
      Array.from(pages.getByRole("status").textContent?.matchAll(/\d+/g) ?? [], ([value]) => Number(value)),
    ).toEqual([1, 3]);
    expect(previous.disabled).toBe(true);
    fireEvent.click(next);
    flush();
    expect(visible()).toEqual(all.slice(25, 50).map((row) => row.id));
    fireEvent.click(within(table).getByRole("button", { name: "26" }));
    expect(opened).toBe("26");
    fireEvent.click(next);
    flush();
    {
      const observed = visible();
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0"], "51");
    }
    expect(next.disabled).toBe(true);
    expect(
      Array.from(pages.getByRole("status").textContent?.matchAll(/\d+/g) ?? [], ([value]) => Number(value)),
    ).toEqual([3, 3]);
    fireEvent.click(previous);
    flush();
    expect(visible()).toEqual(all.slice(25, 50).map((row) => row.id));
    setRows(all.slice(0, 2));
    flush();
    {
      const observed = visible();
      expect(observed).toHaveProperty(["length"], 2);
      expect(observed).toHaveProperty(["0"], "1");
      expect(observed).toHaveProperty(["1"], "2");
    }
    expect(previous.disabled).toBe(true);
    expect(next.disabled).toBe(true);
    expect(
      Array.from(pages.getByRole("status").textContent?.matchAll(/\d+/g) ?? [], ([value]) => Number(value)),
    ).toEqual([1, 1]);
    setRows([]);
    flush();
    {
      const observed = visible();
      expect(observed).toHaveProperty(["length"], 0);
    }
    expect(previous.disabled).toBe(true);
    expect(next.disabled).toBe(true);
  });
  it("keeps all child rows reachable through the shared pagination and refreshes expanded details", () => {
    const [children, setChildren] = createSignal(Array.from({ length: 26 }, (_, index) => String(index + 1)));
    render(() => (
      <Records
        refresh={() => {}}
        id="parents"
        title="Parents"
        rows={["parent"]}
        rowKey={(row) => row}
        columns={[{ id: "name", header: "Name", accessorFn: (row) => row }]}
        details={() => (
          <Records
            refresh={() => {}}
            id="children"
            title="Children"
            rows={children()}
            rowKey={(row) => row}
            columns={[{ id: "name", header: "Name", accessorFn: (row) => row }]}
          />
        )}
      />
    ));
    fireEvent.click(screen.getByRole("button", { name: "Expand details for row parent" }));
    flush();
    const child = within(screen.getByRole("table", { name: "Children" }));
    expect(child.getAllByRole("cell")).toHaveLength(25);
    expect(screen.getAllByRole("button", { name: "Refresh results" })).toHaveLength(1);
    const pages = screen.getAllByRole("navigation", { name: "Table pages" });
    expect(pages).toHaveLength(2);
    const childPages = pages.find((page) => page.closest("td"))!;
    fireEvent.click(within(childPages).getByRole("button", { name: "Next page" }));
    flush();
    {
      const observed = child.getAllByRole("cell").map((cell) => cell.textContent);
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0"], "26");
    }
    setChildren(["changed"]);
    flush();
    {
      const observed = child.getAllByRole("cell").map((cell) => cell.textContent);
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0"], "changed");
    }
    expect(screen.getAllByRole("navigation", { name: "Table pages" })).toHaveLength(1);
  });
});

describe("Records server pages", () => {
  it("keeps accepted rows on failure, follows cursor history, and resets on reload", async () => {
    const requests: { limit: number; cursor?: string }[] = [];
    const waiting: { resolve: (page: ServerPage<{ id: string }>) => void; reject: (error: Error) => void }[] = [];
    let page!: ReturnType<typeof createServerPage<{ id: string }>>;
    function Harness() {
      page = createServerPage<{ id: string }>((input) => {
        requests.push(input);
        return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
      });
      return (
        <Records
          id="server"
          title="Server"
          rows={page.rows()}
          paging={page}
          refresh={page.refresh}
          rowKey={(row) => row.id}
          columns={[{ id: "id", header: "ID", accessorKey: "id" }]}
        />
      );
    }
    render(() => <Harness />);
    void page.refresh();
    flush();
    const next = () => screen.getByRole("button", { name: "Next page" }) as HTMLButtonElement;
    const previous = () => screen.getByRole("button", { name: "Previous page" }) as HTMLButtonElement;
    {
      const observed = requests;
      expect(observed).toHaveProperty(["length"], 1);
      expect(observed).toHaveProperty(["0", "limit"], 25);
    }
    expect(next().disabled).toBe(true);
    waiting.shift()!.resolve({ rows: [{ id: "first" }], next_cursor: "second", total: null });
    await screen.findByRole("cell", { name: "first" });
    expect(page.pagination()).not.toHaveProperty("totalRows");
    expect(
      Array.from(
        within(screen.getByRole("navigation", { name: "Table pages" }))
          .getByRole("status")
          .textContent?.matchAll(/\d+/g) ?? [],
        ([value]) => Number(value),
      ),
    ).toEqual([1]);
    fireEvent.click(next());
    flush();
    expect(next().disabled).toBe(true);
    expect(previous().disabled).toBe(true);
    expect(screen.getByRole("cell", { name: "first" })).toBeTruthy();
    waiting.shift()!.reject(new Error("page refused"));
    await screen.findByRole("alert");
    expect(screen.getByRole("cell", { name: "first" })).toBeTruthy();
    expect(previous().disabled).toBe(true);
    fireEvent.click(next());
    waiting.shift()!.resolve({ rows: [{ id: "second" }], next_cursor: "third", total: null });
    await screen.findByRole("cell", { name: "second" });
    expect(screen.queryByRole("cell", { name: "first" })).toBeNull();
    fireEvent.click(next());
    waiting.shift()!.resolve({ rows: [{ id: "third" }], next_cursor: null, total: null });
    await screen.findByRole("cell", { name: "third" });
    expect(next().disabled).toBe(true);
    expect(
      Array.from(
        within(screen.getByRole("navigation", { name: "Table pages" }))
          .getByRole("status")
          .textContent?.matchAll(/\d+/g) ?? [],
        ([value]) => Number(value),
      ),
    ).toEqual([3]);
    fireEvent.click(previous());
    waiting.shift()!.resolve({ rows: [{ id: "second" }], next_cursor: "third", total: null });
    await screen.findByRole("cell", { name: "second" });
    fireEvent.click(previous());
    waiting.shift()!.resolve({ rows: [{ id: "first" }], next_cursor: "second", total: null });
    await screen.findByRole("cell", { name: "first" });
    {
      const observed = requests;
      expect(observed).toHaveProperty(["length"], 6);
      expect(observed).toHaveProperty(["0", "limit"], 25);
      expect(observed).toHaveProperty(["1", "limit"], 25);
      expect(observed).toHaveProperty(["1", "cursor"], "second");
      expect(observed).toHaveProperty(["2", "limit"], 25);
      expect(observed).toHaveProperty(["2", "cursor"], "second");
      expect(observed).toHaveProperty(["3", "limit"], 25);
      expect(observed).toHaveProperty(["3", "cursor"], "third");
      expect(observed).toHaveProperty(["4", "limit"], 25);
      expect(observed).toHaveProperty(["4", "cursor"], "second");
      expect(observed).toHaveProperty(["5", "limit"], 25);
    }
    fireEvent.click(screen.getByRole("button", { name: "Refresh results" }));
    waiting.shift()!.resolve({ rows: [], next_cursor: null, total: 0 });
    await waitFor(() => expect(page.pagination().totalRows).toBe(0));
    expect(within(screen.getByRole("table")).queryAllByRole("cell")).toHaveLength(0);
    expect(previous().disabled).toBe(true);
    expect(next().disabled).toBe(true);
  });

  it("drops the old view rows when the new view's first load fails", async () => {
    const waiting: { resolve: (page: ServerPage<string>) => void; reject: (error: Error) => void }[] = [];
    let page!: ReturnType<typeof createServerPage<string>>;
    function Harness() {
      page = createServerPage<string>(() => new Promise((resolve, reject) => waiting.push({ resolve, reject })));
      return (
        <Records
          id="view"
          title="View"
          rows={page.rows()}
          paging={page}
          refresh={page.refresh}
          rowKey={(row) => row}
          columns={[{ id: "id", header: "ID", accessorFn: (row) => row }]}
        />
      );
    }
    render(() => <Harness />);
    void page.refresh();
    waiting.shift()!.resolve({ rows: ["old view"], next_cursor: null, total: 1 });
    await screen.findByRole("cell", { name: "old view" });
    page.reset();
    const failed = page.refresh();
    waiting.shift()!.reject(new Error("view refused"));
    await expect(failed).rejects.toThrow();
    flush();
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    expect(screen.queryByRole("cell", { name: "old view" })).toBeNull();
  });

  it("discards an old view response after a new traversal starts", async () => {
    const waiting: ((page: ServerPage<string>) => void)[] = [];
    let page!: ReturnType<typeof createServerPage<string>>;
    function Harness() {
      page = createServerPage<string>(() => new Promise((resolve) => waiting.push(resolve)));
      return (
        <Records
          id="view"
          title="View"
          rows={page.rows()}
          paging={page}
          refresh={page.refresh}
          rowKey={(row) => row}
          columns={[{ id: "id", header: "ID", accessorFn: (row) => row }]}
        />
      );
    }
    render(() => <Harness />);
    const old = page.refresh();
    const current = page.refresh();
    waiting[1]!({ rows: ["new view"], next_cursor: null, total: 1 });
    await current;
    waiting[0]!({ rows: ["old view"], next_cursor: "old cursor", total: null });
    await old;
    flush();
    expect(screen.getByRole("cell", { name: "new view" })).toBeTruthy();
    expect(screen.queryByRole("cell", { name: "old view" })).toBeNull();
    {
      const observed = page.pagination();
      expect(observed).toHaveProperty(["hasPrevious"], false);
      expect(observed).toHaveProperty(["hasNext"], false);
      expect(observed).toHaveProperty(["pending"], false);
      expect(observed).toHaveProperty(["totalRows"], 1);
    }
  });
});
