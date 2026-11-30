import type { SessionTimes } from "./session.js";

/** The last signed-in user and their session times. */
export type SavedUser = SessionTimes;

/** Whether the saved user can open the app offline at `now` (milliseconds). */
export function opensOffline(user: SavedUser, now: number): boolean {
  return user.loginExpiresAt * 1000 > now;
}

/** The last signed-in user, per application mount on this origin. */
export function savedUser(mount: string) {
  const key = `wamn-user:${mount}`;
  return {
    load(): SavedUser | undefined {
      try {
        const text = localStorage.getItem(key);
        if (text === null) return undefined;
        const user = JSON.parse(text) as Partial<SavedUser>;
        return typeof user.userId === "string" &&
          typeof user.expiresAt === "number" &&
          typeof user.loginExpiresAt === "number"
          ? (user as SavedUser)
          : undefined;
      } catch {
        return undefined;
      }
    },
    save(user: SavedUser): void {
      try {
        localStorage.setItem(key, JSON.stringify(user));
      } catch {
        // Local rows still work for this page when storage is unavailable.
      }
    },
    clear(): void {
      try {
        localStorage.removeItem(key);
      } catch {
        // Nothing was saved when storage is unavailable.
      }
    },
  };
}
