import { createRoot } from "solid-js";
import { expect, it, vi } from "vitest";
import { createAddress } from "../src/address";

it("reloads once when a chunk fails and lets Vite report a failure after reload", () => {
  const reload = vi.fn();
  const location = { href: window.location.href, reload };
  vi.stubGlobal("window", Object.assign(new EventTarget(), { history: window.history, location }));
  const fail = () =>
    createRoot((dispose) => {
      createAddress();
      const event = new Event("vite:preloadError", { cancelable: true });
      window.dispatchEvent(event);
      dispose();
      return event.defaultPrevented;
    });

  try {
    expect(fail()).toBe(true);
    expect(fail()).toBe(false);
    expect(reload).toHaveBeenCalledOnce();
  } finally {
    vi.unstubAllGlobals();
    window.history.replaceState(null, "");
  }
});
