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

function sendMessage(stream: Stream, data: unknown) {
  stream.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(data) }));
}

it("joins sorted topic filters after queries and delivers by reference and source", async () => {
  const { follow, followTopic } = createUpdates("/api");
  const read = vi.fn();
  const both = vi.fn(),
    device = vi.fn(),
    other = vi.fn();
  followTopic("second", { message: other, apps: ["source"] });
  followTopic("first", { devices: ["b"], apps: ["z", "a"], message: both });
  followTopic("first", { devices: ["b", "a"], apps: [], message: device });
  const stopQuery = follow("list", read);
  await Promise.resolve();
  const stream = streams[0]!;
  expect(stream.url).toBe("/api/updates?query=list&topic=first&device=a&device=b&app=a&app=z&topic=second&app=source");
  stream.send("ready");
  vi.advanceTimersByTime(10000);
  expect(read).toHaveBeenCalledTimes(2);
  const data = { topic: "reading.live", body: "sample" };
  sendMessage(stream, { reference: "first", ...data, device: "a" });
  sendMessage(stream, { reference: "first", ...data, app: "a" });
  sendMessage(stream, { reference: "first", ...data, device: "b" });
  sendMessage(stream, { reference: "first", ...data, app: "source" });
  expect(both.mock.calls).toEqual([[{ ...data, app: "a" }], [{ ...data, device: "b" }]]);
  expect(device.mock.calls).toEqual([[{ ...data, device: "a" }], [{ ...data, device: "b" }]]);
  expect(other).not.toHaveBeenCalled();
  stopQuery();
  await Promise.resolve();
  expect(vi.getTimerCount()).toBe(0);
});

it("removes filters for an unrestricted caller and isolates screen errors", async () => {
  const { followTopic } = createUpdates("/api");
  const connected = vi.fn(),
    message = vi.fn();
  const error = new Error();
  const report = vi.fn();
  vi.stubGlobal("reportError", report);
  followTopic("live", {
    connected,
    devices: ["a"],
    message() {
      throw error;
    },
  });
  await Promise.resolve();
  const old = streams[0]!;
  old.send("ready");
  const stop = followTopic("live", { devices: [], apps: [], message });
  await Promise.resolve();
  expect(old.close).toHaveBeenCalled();
  const current = streams[1]!;
  expect(current.url).toBe("/api/updates?topic=live");
  current.send("ready");
  const data = { reference: "live", topic: "reading.live", device: "a", body: "" };
  sendMessage(old, data);
  sendMessage(current, data);
  sendMessage(current, { ...data, device: "b" });
  expect(report).toHaveBeenCalledWith(error);
  expect(message).toHaveBeenCalledTimes(2);
  expect(current.close).not.toHaveBeenCalled();
  stop();
  sendMessage(current, data);
  expect(message).toHaveBeenCalledTimes(2);
  await Promise.resolve();
  expect(streams[2]!.url).toBe(old.url);
  expect(connected.mock.calls).toEqual([[false], [true], [false], [true], [false]]);
});

it("retries and notifies other screens when connected throws", async () => {
  const { followTopic } = createUpdates("/api");
  const error = new Error();
  const report = vi.fn();
  vi.stubGlobal("reportError", report);
  const stop = followTopic("live", {
    message: vi.fn(),
    connected() {
      throw error;
    },
  });
  const connected = vi.fn();
  const leave = followTopic("live", { message: vi.fn(), connected });
  await Promise.resolve();
  streams[0]!.send("ready");
  streams[0]!.onerror!();
  vi.advanceTimersByTime(10000);
  streams[1]!.send("ready");
  expect(connected.mock.calls).toEqual([[false], [true], [false], [true]]);
  leave();
  stop();
  expect(streams[1]!.close).toHaveBeenCalled();
  expect(report).toHaveBeenCalledWith(error);
});

it("reports readiness, pauses while hidden and stops without polling topics", async () => {
  const { followTopic } = createUpdates("/api");
  const connected = vi.fn(),
    message = vi.fn();
  const stop = followTopic("live", { message, connected });
  await Promise.resolve();
  const stream = streams[0]!;
  stream.send("ready");
  const joined = vi.fn();
  const leave = followTopic("live", { message, connected: joined });
  await Promise.resolve();
  expect(joined.mock.calls).toEqual([[true]]);
  leave();
  expect(vi.getTimerCount()).toBe(0);
  for (const hidden of [true, false]) {
    Object.assign(document, { hidden });
    document.dispatchEvent(new Event("visibilitychange"));
  }
  expect(stream.close).toHaveBeenCalled();
  const next = streams[1]!;
  next.send("ready");
  expect(message).not.toHaveBeenCalled();
  stop();
  expect(next.close).toHaveBeenCalled();
  expect(connected.mock.calls).toEqual([[false], [true], [false], [true], [false]]);
  expect(vi.getTimerCount()).toBe(0);
});

it.each([{}, { app: "a", device: "b" }, { app: "a", body: 1 }])(
  "disconnects and retries on invalid message data",
  async (fields) => {
    const connected = vi.fn(),
      message = vi.fn();
    createUpdates("/api").followTopic("live", { message, connected });
    await Promise.resolve();
    const stream = streams[0]!;
    stream.send("ready");
    sendMessage(stream, { reference: "live", topic: "reading.live", body: "", ...fields });
    expect(stream.close).toHaveBeenCalled();
    expect(connected).toHaveBeenLastCalledWith(false);
    vi.advanceTimersByTime(10000);
    streams[1]!.send("ready");
    expect(connected).toHaveBeenLastCalledWith(true);
    expect(message).not.toHaveBeenCalled();
  },
);
