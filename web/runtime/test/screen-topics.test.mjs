import { expect, it } from "vitest";
import { screenTopics } from "../../scripts/screen-topics.mjs";

it("a screen topic has a reference without a request route", () => {
  const operations = screenTopics({
    "reading.live": { operation: { type: "screen_topic", operation: "shop-ui:reading/live@1.0.0" } },
    "reading.load": { operation: { type: "projection", operation: "shop-ui:reading/load@1.0.0" } },
  });
  expect(operations).toStrictEqual({ "reading.live": { reference: "shop-ui:reading/live" } });
});
