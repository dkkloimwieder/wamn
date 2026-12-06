import { cleanup, fireEvent, render } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, expect, it, vi } from "vitest";
import { DateFields, IssueDate, type Dates } from "../src/fields";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("T7 preserves the instant entered in New York and names each viewer's zone", () => {
  const resolve = Intl.DateTimeFormat.prototype.resolvedOptions;
  vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockImplementation(function (this: Intl.DateTimeFormat) {
    return { ...resolve.call(this), timeZone: "America/New_York" };
  });

  const saved = "2026-12-15T13:00:00.000456Z";
  const onChange = vi.fn();
  const view = render(() => {
    const [dates, setDates] = createSignal<Dates>({ scheduled_end_at: saved });
    return (
      <>
        <DateFields
          values={dates()}
          set={(field, value) => {
            onChange(field, value);
            setDates((before) => ({ ...before, [field]: value }));
          }}
        />
        <IssueDate value={dates().scheduled_end_at} timeZone="America/New_York" />
        <IssueDate value={dates().scheduled_end_at} timeZone="UTC" />
      </>
    );
  });
  const input = view.getByRole<HTMLInputElement>("textbox", { name: "Scheduled end" });
  expect(input.value).toBe("2026-12-15 08:00");
  expect(onChange).not.toHaveBeenCalled();
  fireEvent.input(input, { target: { value: "2026-12-15 09:00" } });
  flush();

  const times = [...view.container.querySelectorAll("time")];
  expect(times.map((time) => time.dateTime)).toEqual(["2026-12-15T14:00:00.000Z", "2026-12-15T14:00:00.000Z"]);
  for (const [element, timeZone, localTime] of [
    [times[0], "America/New_York", "09:00"],
    [times[1], "UTC", "14:00"],
  ] as const) {
    const zone = new Intl.DateTimeFormat(undefined, { timeZone, timeZoneName: "short" })
      .formatToParts(new Date("2026-12-15T14:00:00Z"))
      .find((part) => part.type === "timeZoneName");
    expect(element?.textContent).toContain(zone?.value);
    expect(element?.textContent).toContain(localTime);
  }
});
