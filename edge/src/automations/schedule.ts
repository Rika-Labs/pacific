// Five-field cron. Search calendar days first so sparse schedules (e.g.
// leap days) don't require walking millions of minutes in the worker.
const DAY = 86_400_000;
const MINUTE = 60_000;

function field(expression: string, min: number, max: number, names: string[] = []): number[] {
  const values = new Set<number>();
  const number = (s: string): number => {
    const value = /^\d+$/.test(s) ? Number(s) : names.indexOf(s.toUpperCase());
    if (value < min || value > max) throw new Error("Invalid cron field");
    return value;
  };
  for (const part of expression.split(",")) {
    const match = /^(\*|[a-zA-Z0-9]+)(?:-([a-zA-Z0-9]+))?(?:\/(\d+))?$/.exec(part);
    if (!match) throw new Error("Invalid cron syntax");
    const [, start, end, stride] = match;
    const first = start === "*" ? min : number(start);
    const last = end ? number(end) : start === "*" || stride ? max : first;
    const step = Number(stride ?? 1);
    if (first > last || (start === "*" && end) || step < 1 || !Number.isSafeInteger(step)) {
      throw new Error("Invalid cron range");
    }
    for (let i = first; i <= last; i += step) values.add(i);
  }
  return [...values].sort((a, b) => a - b);
}

export function nextSchedule(cron: string, timezone: string, after: number): number {
  const parts = cron.trim().split(/\s+/);
  if (parts.length !== 5) throw new Error("Expected five cron fields");
  const [m, h, dom, mon, dow] = parts;
  const minutes = field(m, 0, 59);
  const hours = field(h, 0, 23);
  const days = field(dom, 1, 31);
  const months = field(mon, 1, 12, " JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC".split(" "));
  const weekdays = field(dow, 0, 7, "SUN MON TUE WED THU FRI SAT".split(" ")).map(n => n % 7);
  const format = new Intl.DateTimeFormat("en-US", {
    timeZone: timezone, hourCycle: "h23", year: "numeric", month: "numeric",
    day: "numeric", hour: "numeric", minute: "numeric"
  });
  // Represent wall-clock tuples as UTC numbers solely for calendar arithmetic.
  const wall = (ms: number) => {
    const f = Object.fromEntries(format.formatToParts(ms).map(p => [p.type, Number(p.value)]));
    return Date.UTC(f.year, f.month - 1, f.day, f.hour, f.minute);
  };
  const local = wall(after);
  const today = Math.floor(local / DAY) * DAY;
  for (let day = today; day <= today + 366 * 8 * DAY; day += DAY) {
    const date = new Date(day);
    if (!months.includes(date.getUTCMonth() + 1)) continue;
    const dateMatches = days.includes(date.getUTCDate());
    const weekMatches = weekdays.includes(date.getUTCDay());
    const either = !dom.startsWith("*") && !dow.startsWith("*");
    if (either ? !(dateMatches || weekMatches) : !(dateMatches && weekMatches)) continue;
    // Sample both sides of any timezone transition. Skip nonexistent times
    // and choose only the first occurrence of a repeated wall minute.
    const offsets = [...new Set([day - DAY, day, day + DAY, day + 2 * DAY].map(t => wall(t) - t))].sort((a, b) => b - a);
    for (const hour of hours) {
      for (const minute of minutes) {
        const candidate = day + (hour * 60 + minute) * MINUTE;
        if (candidate <= local) continue;
        for (const offset of offsets) {
          const instant = candidate - offset;
          if (wall(instant) !== candidate) continue;
          if (instant > after) return instant;
          break;
        }
      }
    }
  }
  throw new Error("No matching calendar day");
}
