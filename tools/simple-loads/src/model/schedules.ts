import type { DayProfile, Schedule } from "./types";

export interface ExpandedSchedule {
  weekday: DayProfile;
  saturday: DayProfile;
  sunday: DayProfile;
}

export function constantDay(value: number): DayProfile {
  return Array.from({ length: 24 }, () => value);
}

function hoursDay(start: number, end: number, on: number, off: number): DayProfile {
  return Array.from({ length: 24 }, (_, h) => {
    const inRange = start <= end ? h >= start && h < end : h >= start || h < end;
    return inRange ? on : off;
  });
}

export function expandSchedule(s: Schedule): ExpandedSchedule {
  const d = s.def;
  if (d.kind === "custom") {
    return { weekday: [...d.weekday], saturday: [...d.saturday], sunday: [...d.sunday] };
  }
  const workday = hoursDay(d.startHour, d.endHour, d.onValue, d.offValue);
  const offDay = constantDay(d.offValue);
  return {
    weekday: workday,
    saturday: d.saturday ? [...workday] : offDay,
    sunday: d.sunday ? [...workday] : [...offDay],
  };
}

export type DayType = "weekday" | "saturday" | "sunday";
const DAY_TYPES: DayType[] = ["weekday", "saturday", "sunday"];

/** An "on" period in 1-based inclusive engine hours (hour h covers (h-1):00–h:00). */
export interface OnWindow {
  start: number;
  end: number;
  dayTypes: DayType[];
}

function onRuns(day: DayProfile): Array<[number, number]> {
  const runs: Array<[number, number]> = [];
  let start = -1;
  for (let h = 0; h <= 24; h++) {
    const on = h < 24 && day[h] > 0;
    if (on && start < 0) start = h;
    if (!on && start >= 0) {
      runs.push([start + 1, h]);
      start = -1;
    }
  }
  return runs;
}

/**
 * Hours a schedule is "on" (value > 0), as daily windows grouped by the day
 * types that share them. Each day is read on its own, so a run past midnight
 * becomes an evening window plus an early-morning window. Empty when never on.
 */
export function onWindows(s: Schedule): OnWindow[] {
  const e = expandSchedule(s);
  const byKey = new Map<string, OnWindow>();
  for (const dt of DAY_TYPES) {
    for (const [start, end] of onRuns(e[dt])) {
      const key = `${start}-${end}`;
      const w = byKey.get(key);
      if (w) w.dayTypes.push(dt);
      else byKey.set(key, { start, end, dayTypes: [dt] });
    }
  }
  return [...byKey.values()].sort((a, b) => a.start - b.start || a.end - b.end);
}

/** True when the schedule is on every hour of every day type. */
export function alwaysOn(windows: OnWindow[]): boolean {
  return windows.length === 1 && windows[0].start === 1 && windows[0].end === 24 && windows[0].dayTypes.length === 3;
}

/**
 * Engine `days` filter for a set of day types. Holidays follow the Sunday
 * profile (matching OpenBSE named schedules), so `holiday` rides with Sunday.
 * Returns undefined when the window applies to every day.
 */
export function engineDays(dayTypes: DayType[]): string[] | undefined {
  const has = (d: DayType) => dayTypes.includes(d);
  if (has("weekday") && has("saturday") && has("sunday")) return undefined;
  const out: string[] = [];
  if (has("weekday")) out.push("weekday");
  if (has("saturday") && has("sunday")) out.push("weekend");
  else if (has("saturday")) out.push("saturday");
  else if (has("sunday")) out.push("sunday");
  if (has("sunday")) out.push("holiday");
  return out;
}

export function describeSchedule(s: Schedule): string {
  const d = s.def;
  if (d.kind === "custom") return "Custom hourly profile";
  const days = ["Mon–Fri", d.saturday ? "Sat" : "", d.sunday ? "Sun" : ""].filter(Boolean).join(", ");
  if (d.startHour === 0 && d.endHour === 24) return `Always ${d.onValue}`;
  return `${pad(d.startHour)}:00–${pad(d.endHour)}:00 ${days}`;
}

const DAY_LABELS: Record<DayType, string> = { weekday: "Mon–Fri", saturday: "Sat", sunday: "Sun" };

/** Human-readable on-hours, e.g. "Mon–Fri 06:00–19:00". */
export function describeWindows(windows: OnWindow[]): string {
  if (windows.length === 0) return "never";
  if (alwaysOn(windows)) return "24/7";
  return windows
    .map((w) => {
      const days = w.dayTypes.length === 3 ? "Every day" : w.dayTypes.map((d) => DAY_LABELS[d]).join(", ");
      return `${days} ${pad(w.start - 1)}:00–${pad(w.end)}:00`;
    })
    .join("; ");
}

function pad(h: number): string {
  return String(h).padStart(2, "0");
}
