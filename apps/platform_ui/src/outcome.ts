import type { Outcome } from "@wamn/web-runtime";
import { outcomeMessage } from "./host-client";

export function value<T>(outcome: Outcome<T>): T {
  if (outcome.status === "completed") return outcome.value;
  throw new Error(outcomeMessage(outcome));
}
