import { describe, expect, it } from "vitest";
import { nextSchedule } from "./schedule";
import { definition } from "./definition";

const next = (cron: string, from: string, zone = "UTC") => new Date(nextSchedule(cron, zone, Date.parse(from))).toISOString();

describe("automation cron", () => {
  it("handles names, ranges, steps, lists, Sundays and DOM/DOW union", () => {
    expect(next("0,20-55/10 9-17 * JAN-MAR MON-FRI", "2026-01-02T17:51Z")).toBe("2026-01-05T09:00:00.000Z");
    expect(next("*/15 * 31 * 7", "2026-01-03T23:58Z")).toBe("2026-01-04T00:00:00.000Z");
    expect(next("0 6 31 * 0", "2026-01-30T12:00Z")).toBe("2026-01-31T06:00:00.000Z");
    expect(next("0 0 29 FEB *", "2096-03-01T00:00Z")).toBe("2104-02-29T00:00:00.000Z");
  });

  it("skips gaps and fires once in a fold, including half-hour DST", () => {
    const zone = "America/New_York";
    expect(next("30 2 * * *", "2026-03-08T06:59Z", zone)).toBe("2026-03-09T06:30:00.000Z");
    expect(next("30 1 * * *", "2026-11-01T04:59Z", zone)).toBe("2026-11-01T05:30:00.000Z");
    expect(next("30 1 * * *", "2026-11-01T06:00Z", zone)).toBe("2026-11-02T06:30:00.000Z");
    expect(next("15 2 * * *", "2026-10-03T15:00Z", "Australia/Lord_Howe")).toBe("2026-10-04T15:15:00.000Z");
  });

  it("previews the earliest of multiple schedules", () => {
    const triggers = [15, 5].map(m => ({ type: "schedule", cron: m + " * * * *", timezone: "Asia/Kathmandu" }));
    const a = definition({ name: "Example", prompt: "Check", triggers }, Date.parse("2026-01-01T00:16Z"));
    expect(a.nextRunAt).toBe(Date.parse("2026-01-01T00:20Z"));
  });

  it.each(["", "* * * * * *", "60 * * * *", "0 24 * * *", "*/0 * * * *", "* * 30 FEB *", "* * * * FRI-MON", "* * * * 8"])(
    "rejects invalid or impossible cron %s", cron => expect(() => nextSchedule(cron, "UTC", 0)).toThrow()
  );
});
