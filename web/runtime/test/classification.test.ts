/** Response classification cases owned by the browser runtime. */

import { describe, expect, it } from "vitest";

import table from "./classification-cases.json" with { type: "json" };
import { classify, createTransport } from "../src/transport.js";
import type { JsonValue, Outcome, ResponseContract } from "../src/wire.js";

interface Expectation {
  readonly outcome: string;
  readonly value?: unknown;
  readonly code?: string | null;
  readonly detail?: unknown;
  readonly reason?: string;
}

interface Case {
  readonly name: string;
  readonly request_id: string | null;
  readonly status: number;
  readonly body: string;
  readonly expect: Expectation;
}

/** The outcome one expectation of the table states. */
function stated(expectation: Expectation): Outcome<JsonValue> {
  switch (expectation.outcome) {
    case "completed":
      return { status: "completed", value: expectation.value as JsonValue };
    case "refused":
      return {
        status: "refused",
        code: expectation.code ?? null,
        detail: (expectation.detail ?? null) as JsonValue,
      };
    case "uncertain":
      return { status: "uncertain", reason: expectation.reason ?? "", retryRefusal: null };
    default:
      throw new Error(`the table states an unknown outcome: ${expectation.outcome}`);
  }
}

describe("the shared classification cases", () => {
  const cases = table.cases as unknown as readonly Case[];

  for (const shared of cases) {
    it(shared.name, () => {
      const outcome = classify(table.contract, shared.request_id, {
        status: shared.status,
        body: shared.body,
      });
      expect(outcome).toEqual(stated(shared.expect));
    });
  }
});

describe("a refusal whose code the operation declares text for", () => {
  it("carries the declared text", () => {
    const contract: ResponseContract = {
      errors: [
        {
          literal: "purchase_order_not_open",
          required: [],
          sources: ["transaction_invariant"],
          text: "The purchase order is not open.",
        },
        { literal: "location_not_found", required: [], sources: ["transaction_invariant"], text: null },
      ],
    };
    const reply = (code: string) => ({
      status: 200,
      body: `[{"request_id":"r1","error":{"code":"${code}"}}]`,
    });
    const authored = classify(contract, "r1", reply("purchase_order_not_open"));
    {
      const observed = authored;
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "purchase_order_not_open");
      expect(observed).toHaveProperty(["detail"], null);
      expect(observed).toHaveProperty(["text"], contract.errors[0]!.text);
    }
    const plain = classify(contract, "r1", reply("location_not_found"));
    {
      const observed = plain;
      expect(observed).toHaveProperty(["status"], "refused");
      expect(observed).toHaveProperty(["code"], "location_not_found");
      expect(observed).toHaveProperty(["detail"], null);
    }
  });
});

describe("a transport failure", () => {
  const contract: ResponseContract = {
    errors: [],
  };

  const route = {
    operation: "platform-fixture:widget/get@1.0.0",
    method: "POST",
    template: "/widget/get",
    contract,
  };

  it.each(["read", "write"])("passes the abort signal to fetch for %s and returns uncertainty", async (call) => {
    const controller = new AbortController();
    let received: AbortSignal | null | undefined;
    const transport = createTransport({
      baseUrl: "https://example.test",
      fetch: (_url, init) => {
        received = init?.signal;
        return new Promise((_resolve, reject) => {
          received?.addEventListener("abort", () => reject(received?.reason), { once: true });
        });
      },
    });
    const request = {
      ...route,
      method: call === "read" ? "GET" : "POST",
      items: [{ request_id: "r1" }],
    };
    const pending = transport.invoke(request, { signal: controller.signal });
    expect(received).toBe(controller.signal);
    controller.abort();
    expect(await pending).toMatchObject({ status: "uncertain" });
  });

  it("is uncertain, because the request may have run", async () => {
    const transport = createTransport({
      baseUrl: "https://example.test",
      fetch: () => Promise.reject(new Error("connection reset")),
    });
    const outcome = await transport.invoke({
      ...route,
      items: [{ request_id: "r1" }],
    });
    expect(outcome.status).toBe("uncertain");
  });
});
