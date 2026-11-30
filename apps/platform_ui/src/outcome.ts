import type { Outcome } from "@wamn/web-runtime";
import { outcomeMessage } from "./host-client";

export function value<T>(outcome: Outcome<T>): T {
  if (outcome.status === "completed") return outcome.value;
  throw new Error(outcomeMessage(outcome));
}

export function invalidInputField(outcome: Outcome<unknown>): string | undefined {
  if (outcome.status !== "refused" || outcome.code !== "invalid_input") return;
  const envelope = outcome.detail;
  if (!envelope || typeof envelope !== "object" || !("detail" in envelope)) return;
  const { detail } = envelope;
  if (detail && typeof detail === "object" && "field" in detail && typeof detail.field === "string") {
    return detail.field;
  }
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
