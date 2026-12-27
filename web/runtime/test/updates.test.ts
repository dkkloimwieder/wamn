import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createUpdates } from "../src/index.js";

const streams: Stream[] = [];
class Stream extends EventTarget {
  close = vi.fn();
  onerror?: () => void;
  constructor(readonly url: string) {
    super();
    streams.push(this);
  }
  send(type: string, ...names: string[]) {
    this.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(names) }));
  }
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("document", Object.assign(new EventTarget(), { hidden: false }));
  vi.stubGlobal("EventSource", Stream);
});
afterEach(() => {
  streams.length = 0;
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("shares references, rereads all on ready and only affected inputs on changed", async () => {
  const { follow } = createUpdates("/app/api");
  const first = vi.fn(),
    second = vi.fn(),
    other = vi.fn();
  follow("app:issue/list", first);
  follow("app:issue/list", second);
  await Promise.resolve();
  const old = streams[0]!;
  const stop = follow("app:issue/get", other);
  await Promise.resolve();
  expect(old.close).toHaveBeenCalled();
  const current = streams[1]!;
  expect(new URL(current.url, "https://example.test").searchParams.getAll("query")).toEqual([
    "app:issue/get",
    "app:issue/list",
  ]);
  old.send("ready");
  expect(first).not.toHaveBeenCalled();
  current.send("ready", "app:issue/list");
  current.send("changed", "app:issue/list");
  expect(first).toHaveBeenCalledTimes(2);
  expect(second).toHaveBeenCalledTimes(2);
  expect(other).toHaveBeenCalledOnce();
  vi.advanceTimersByTime(10000);
  expect(first).toHaveBeenCalledTimes(2);
  expect(other).toHaveBeenCalledTimes(2);
  stop();
  await Promise.resolve();
  expect(current.close).toHaveBeenCalled();
});

it("polls without a stream and backs off until ready", async () => {
  const read = vi.fn();
  createUpdates("/api").follow("list", read);
  await Promise.resolve();
  for (const seconds of [10, 20, 40, 60, 60, 10]) {
    const stream = streams.at(-1)!;
    stream.onerror!();
    expect(stream.close).toHaveBeenCalled();
    vi.advanceTimersByTime(seconds * 1000 - 1);
    expect(streams.at(-1)).toBe(stream);
    vi.advanceTimersByTime(1);
    expect(streams.at(-1)).not.toBe(stream);
    expect(read).toHaveBeenCalledTimes(seconds / 10);
    if (streams.length === 6) streams.at(-1)!.send("ready", "list");
    read.mockClear();
  }
});

it("pauses while hidden and reads on return and on empty ready", async () => {
  const read = vi.fn();
  const stop = createUpdates("/api").follow("list", read);
  await Promise.resolve();
  function hide(hidden: boolean) {
    Object.assign(document, { hidden });
    document.dispatchEvent(new Event("visibilitychange"));
  }
  hide(true);
  expect(streams[0]!.close).toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
  hide(false);
  expect(read).toHaveBeenCalledOnce();
  streams[1]!.send("ready");
  vi.advanceTimersByTime(10000);
  expect(read).toHaveBeenCalledTimes(3);
  stop();
  expect(vi.getTimerCount()).toBe(0);
});

it("retries a failed read on a healthy stream until it succeeds", async () => {
  const read = vi.fn<() => Promise<boolean>>().mockResolvedValue(true);
  createUpdates("/api").follow("list", read);
  await Promise.resolve();
  const stream = streams[0]!;
  stream.send("ready", "list");
  read.mockResolvedValueOnce(false).mockResolvedValueOnce(false);
  stream.send("changed", "list");
  await vi.advanceTimersByTimeAsync(9999);
  expect(read).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(10001);
  expect(read).toHaveBeenCalledTimes(4);
  await vi.advanceTimersByTimeAsync(10000);
  expect(read).toHaveBeenCalledTimes(4);
});
