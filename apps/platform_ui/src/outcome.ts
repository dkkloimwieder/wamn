import type { Outcome } from "@wamn/web-runtime";
import { outcomeMessage } from "./host-client";

export function value<T>(outcome: Outcome<T>): T {
  if (outcome.status === "completed") return outcome.value;
  throw new Error(outcomeMessage(outcome));
}

export function schemaErrorPointer(outcome: Outcome<unknown>): string | undefined {
  if (outcome.status !== "refused" || outcome.code !== "schema-invalid") return;
  const envelope = outcome.detail;
  if (!envelope || typeof envelope !== "object" || !("data" in envelope)) return;
  const { data } = envelope;
  if (data && typeof data === "object" && "pointer" in data && typeof data.pointer === "string") {
    return data.pointer;
  }
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
