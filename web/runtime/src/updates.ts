import * as z from "zod/mini";

const references = z.array(z.string());
const interval = 10_000;
type Reader = { read: () => void; cancel: () => void };

/** Share one stream across the mounted queries of a tab. Screens own their initial reads. */
export function createUpdates(baseUrl: string) {
  const readers = new Map<string, Set<Reader>>();
  let source: EventSource | undefined;
  let requested = "";
  let ready = new Set<string>();
  let poll: ReturnType<typeof setInterval> | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let delay = interval;

  function read(matches: (reference: string) => boolean = () => true) {
    for (const [reference, callbacks] of readers) {
      if (matches(reference)) for (const reader of callbacks) reader.read();
    }
  }

  function close() {
    source?.close();
    source = undefined;
    ready.clear();
    for (const callbacks of readers.values()) for (const reader of callbacks) reader.cancel();
    clearTimeout(retry);
  }

  function open() {
    if (typeof EventSource === "undefined") return;
    const stream = new EventSource(`${baseUrl}/updates?${requested}`);
    source = stream;
    function failed() {
      if (source !== stream) return;
      close();
      retry = setTimeout(open, delay);
      delay = Math.min(delay * 2, 60_000);
    }
    stream.onerror = failed;
    function receive(event: MessageEvent<string>) {
      if (source !== stream) return;
      let names: string[];
      try {
        names = references.parse(JSON.parse(event.data));
      } catch {
        failed();
        return;
      }
      if (event.type === "ready") {
        delay = interval;
        ready = new Set(names);
        read();
      } else {
        read((name) => names.includes(name));
      }
    }
    stream.addEventListener("ready", receive);
    stream.addEventListener("changed", receive);
  }

  function sync() {
    if (document.hidden || !readers.size) {
      close();
      clearInterval(poll);
      poll = undefined;
      requested = "";
      delay = interval;
      return;
    }
    poll ??= setInterval(() => read((name) => !ready.has(name)), interval);
    const params = new URLSearchParams();
    for (const name of [...readers.keys()].sort()) params.append("query", name);
    if (params.toString() === requested) return;
    close();
    requested = params.toString();
    open();
  }

  function visibility() {
    sync();
    if (!document.hidden) read();
  }

  function follow(reference: string, reload: () => Promise<boolean>) {
    if (!readers.size) document.addEventListener("visibilitychange", visibility);
    const callbacks = readers.get(reference) ?? new Set();
    readers.set(reference, callbacks);
    let generation = 0;
    let repeat: ReturnType<typeof setTimeout> | undefined;
    function cancel() {
      generation++;
      clearTimeout(repeat);
    }
    async function read() {
      cancel();
      const current = generation;
      let success = false;
      try {
        success = await reload();
      } catch {
        // A rejected read needs the same retry as a failed response.
      }
      if (!success && current === generation && ready.has(reference)) repeat = setTimeout(read, interval);
    }
    const reader = { read, cancel };
    callbacks.add(reader);
    queueMicrotask(sync);
    return () => {
      if (!callbacks.delete(reader)) return;
      cancel();
      if (!callbacks.size) readers.delete(reference);
      if (!readers.size) {
        document.removeEventListener("visibilitychange", visibility);
        sync();
      } else queueMicrotask(sync);
    };
  }

  return { follow };
}
