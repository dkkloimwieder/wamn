import * as z from "zod/mini";

const references = z.array(z.string());
const fields = { reference: z.string(), topic: z.string(), body: z.string() };
const topicEvent = z.union([
  z.strictObject({ ...fields, device: z.string() }),
  z.strictObject({ ...fields, app: z.string() }),
]);
export type TopicMessage = Omit<z.infer<typeof topicEvent>, "reference"> &
  ({ device: string; app?: never } | { app: string; device?: never });

type TopicOptions = {
  message: (message: TopicMessage) => void;
  devices?: readonly string[];
  apps?: readonly string[];
  connected?: (connected: boolean) => void;
};

function notifyConnected(options: TopicOptions, value: boolean) {
  try {
    options.connected?.(value);
  } catch (error) {
    reportError(error);
  }
}

function unfiltered(options: TopicOptions) {
  return !options.devices?.length && !options.apps?.length;
}

const interval = 10_000;
type Reader = { read: () => void; cancel: () => void };

/** Share one stream across the mounted queries and topics of a tab. Screens own their initial reads. */
export function createUpdates(baseUrl: string) {
  const readers = new Map<string, Set<Reader>>();
  const topics = new Map<string, Set<TopicOptions>>();
  let connected = false;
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

  function setConnected(value: boolean) {
    if (connected === value) return;
    connected = value;
    for (const group of topics.values()) for (const options of group) notifyConnected(options, value);
  }

  function close() {
    source?.close();
    source = undefined;
    ready.clear();
    for (const callbacks of readers.values()) for (const reader of callbacks) reader.cancel();
    clearTimeout(retry);
    setConnected(false);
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
        setConnected(true);
        read();
      } else {
        read((name) => names.includes(name));
      }
    }
    stream.addEventListener("ready", receive);
    stream.addEventListener("changed", receive);
    stream.addEventListener("message", (event) => {
      if (source !== stream) return;
      let data: z.infer<typeof topicEvent>;
      try {
        data = topicEvent.parse(JSON.parse(event.data));
      } catch {
        failed();
        return;
      }
      const { reference, ...message } = data;
      const group = topics.get(reference);
      if (!group) return;
      for (const options of group) {
        const matches =
          "device" in message ? options.devices?.includes(message.device) : options.apps?.includes(message.app);
        if (!matches && !unfiltered(options)) continue;
        try {
          options.message(message);
        } catch (error) {
          reportError(error);
        }
      }
    });
  }

  function sync() {
    if (document.hidden || !readers.size) {
      clearInterval(poll);
      poll = undefined;
    } else {
      poll ??= setInterval(() => read((name) => !ready.has(name)), interval);
    }
    if (document.hidden || (!readers.size && !topics.size)) {
      close();
      requested = "";
      delay = interval;
      return;
    }
    const params = new URLSearchParams();
    for (const name of [...readers.keys()].sort()) params.append("query", name);
    for (const reference of [...topics.keys()].sort()) {
      params.append("topic", reference);
      const group = [...topics.get(reference)!];
      if (group.some(unfiltered)) continue;
      const devices = new Set(group.flatMap((options) => options.devices ?? []));
      const apps = new Set(group.flatMap((options) => options.apps ?? []));
      for (const device of [...devices].sort()) params.append("device", device);
      for (const app of [...apps].sort()) params.append("app", app);
    }
    if (params.toString() === requested) return;
    close();
    requested = params.toString();
    open();
  }

  function visibility() {
    sync();
    if (!document.hidden) read();
  }

  function subscribe<T>(groups: Map<string, Set<T>>, reference: string, item: T) {
    if (!readers.size && !topics.size) document.addEventListener("visibilitychange", visibility);
    const group = groups.get(reference) ?? new Set<T>();
    groups.set(reference, group);
    group.add(item);
    queueMicrotask(sync);
    return () => {
      if (!group.delete(item)) return;
      if (!group.size) groups.delete(reference);
      if (!readers.size && !topics.size) {
        document.removeEventListener("visibilitychange", visibility);
        sync();
      } else queueMicrotask(sync);
    };
  }

  function followTopic(reference: string, options: TopicOptions) {
    const stop = subscribe(topics, reference, { ...options });
    notifyConnected(options, connected);
    return () => {
      const wasConnected = connected;
      stop();
      if (wasConnected && !connected) notifyConnected(options, false);
    };
  }

  function follow(reference: string, reload: () => Promise<boolean>) {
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
    const stop = subscribe(readers, reference, { read, cancel });
    return () => {
      cancel();
      stop();
    };
  }

  return { follow, followTopic };
}
