import { afterEach, expect, it, vi } from "vitest";
import { opensOffline, savedUser, savedView } from "../src/saved-user.js";

/** The runtime tests run in Node, which has no local storage. */
function stubStorage(): void {
  const items = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
    removeItem: (key: string) => void items.delete(key),
  });
}

const user = (userId: string, loginExpiresAt = 2_000) => ({ userId, expiresAt: 1_000, loginExpiresAt });

afterEach(() => {
  vi.unstubAllGlobals();
});

it("restores only the last user of the same application and environment", () => {
  stubStorage();
  savedUser("/warehouse/wms/").save(user("first"));
  expect(savedUser("/warehouse/wms/").load()).toEqual(user("first"));
  expect(savedUser("/other/wms/").load()).toBeUndefined();
  expect(savedUser("/warehouse/receiving/").load()).toBeUndefined();
  savedUser("/warehouse/wms/").save(user("second"));
  expect(savedUser("/warehouse/wms/").load()?.userId).toBe("second");
  savedUser("/warehouse/wms/").clear();
  expect(savedUser("/warehouse/wms/").load()).toBeUndefined();
});

it("ignores a saved user without session times", () => {
  stubStorage();
  localStorage.setItem("wamn-user:/warehouse/wms/", "first");
  expect(savedUser("/warehouse/wms/").load()).toBeUndefined();
});

it("allows the page to open when local storage refuses access", () => {
  const denied = () => {
    throw new Error("denied");
  };
  vi.stubGlobal("localStorage", { getItem: denied, setItem: denied, removeItem: denied });
  expect(savedUser("/warehouse/wms/").load()).toBeUndefined();
  expect(() => savedUser("/warehouse/wms/").save(user("user"))).not.toThrow();
  expect(() => savedUser("/warehouse/wms/").clear()).not.toThrow();
  expect(savedView("/warehouse/wms/").load("user")).toBeUndefined();
  expect(() => savedView("/warehouse/wms/").save({ userId: "user", held: [], admin: false })).not.toThrow();
});

it("restores the saved view only for the user who saved it", () => {
  stubStorage();
  const view = { userId: "first", held: ["receiving.load_open_receipt_lines"], admin: false };
  savedView("/warehouse/wms/").save(view);
  expect(savedView("/warehouse/wms/").load("first")).toEqual(view);
  expect(savedView("/warehouse/wms/").load("second")).toBeUndefined();
  expect(savedView("/warehouse/receiving/").load("first")).toBeUndefined();
});

it("opens offline only before the login expires", () => {
  expect(opensOffline(user("first", 2_000), 1_999_999)).toBe(true);
  expect(opensOffline(user("first", 2_000), 2_000_000)).toBe(false);
});
