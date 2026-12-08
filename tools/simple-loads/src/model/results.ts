// Reading the hourly zone-load CSV the CLI writes for the exported `outputs:` entry, and the
// zone / system / plant roll-ups the Outputs page shows.
import type { HvacSystem, Project } from "./types";

export const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
export const W_PER_TON = 3516.853;

export interface ZoneSeries {
  /** Hourly average heating / cooling delivered [W], one value per row. */
  heating: number[];
  cooling: number[];
}

export interface HourlyResults {
  fileName: string;
  month: number[];
  day: number[];
  /** Hour ending, 1–24. */
  hour: number[];
  /** Outdoor dry-bulb [°C], if the file has it. */
  outdoor: number[] | null;
  zones: Map<string, ZoneSeries>;
}

export interface Peak {
  /** [W]; 0 when there is no load at all. */
  value: number;
  /** Row index of the peak, or -1 when there is no load. */
  index: number;
}

export interface LoadStats {
  heatingPeak: Peak;
  coolingPeak: Peak;
  /** [kWh] per calendar month. */
  monthlyHeating: number[];
  monthlyCooling: number[];
  annualHeating: number;
  annualCooling: number;
}

const HEAT_SUFFIX = ":heating_rate [W]";
const COOL_SUFFIX = ":cooling_rate [W]";

export function parseHourlyCsv(text: string, fileName = ""): HourlyResults {
  const lines = text.split(/\r?\n/).filter((l) => l.trim() !== "");
  if (lines.length < 2) throw new Error("The file has no data rows.");
  const header = lines[0].split(",").map((h) => h.trim());
  const col = (name: string) => header.findIndex((h) => h.toLowerCase() === name.toLowerCase());
  const iMonth = col("Month");
  const iDay = col("Day");
  const iHour = col("Hour");
  if (iMonth < 0 || iDay < 0 || iHour < 0) {
    throw new Error("Expected Month, Day and Hour columns. Load the *_zone_loads_hourly.csv file written by OpenBSE.");
  }
  const iOutdoor = header.findIndex((h) => h.toLowerCase().startsWith("site:outdoor_temperature"));

  const zoneCols = new Map<string, { heat: number; cool: number }>();
  header.forEach((h, i) => {
    for (const [suffix, key] of [
      [HEAT_SUFFIX, "heat"],
      [COOL_SUFFIX, "cool"],
    ] as const) {
      if (h.endsWith(suffix)) {
        const zone = h.slice(0, -suffix.length);
        const entry = zoneCols.get(zone) ?? { heat: -1, cool: -1 };
        entry[key] = i;
        zoneCols.set(zone, entry);
      }
    }
  });
  if (zoneCols.size === 0) {
    throw new Error("No zone heating_rate / cooling_rate columns found. Re-export the YAML so it requests them.");
  }

  const rows = lines.slice(1).map((l) => l.split(",").map(Number));
  const column = (i: number) => (i < 0 ? rows.map(() => 0) : rows.map((r) => (Number.isFinite(r[i]) ? r[i] : 0)));
  const zones = new Map<string, ZoneSeries>();
  for (const [zone, c] of zoneCols) zones.set(zone, { heating: column(c.heat), cooling: column(c.cool) });

  return {
    fileName,
    month: column(iMonth),
    day: column(iDay),
    hour: column(iHour),
    outdoor: iOutdoor >= 0 ? column(iOutdoor) : null,
    zones,
  };
}

export function peakOf(series: number[]): Peak {
  let peak: Peak = { value: 0, index: -1 };
  series.forEach((v, i) => {
    if (v > peak.value) peak = { value: v, index: i };
  });
  return peak;
}

export function sumSeries(list: number[][], length: number): number[] {
  const out = new Array<number>(length).fill(0);
  for (const s of list) for (let i = 0; i < length; i++) out[i] += s[i] ?? 0;
  return out;
}

export function loadStats(r: HourlyResults, s: ZoneSeries): LoadStats {
  const monthlyHeating = new Array<number>(12).fill(0);
  const monthlyCooling = new Array<number>(12).fill(0);
  // Hourly averages in W integrate to Wh per row.
  r.month.forEach((m, i) => {
    if (m < 1 || m > 12) return;
    monthlyHeating[m - 1] += s.heating[i] / 1000;
    monthlyCooling[m - 1] += s.cooling[i] / 1000;
  });
  return {
    heatingPeak: peakOf(s.heating),
    coolingPeak: peakOf(s.cooling),
    monthlyHeating,
    monthlyCooling,
    annualHeating: monthlyHeating.reduce((a, b) => a + b, 0),
    annualCooling: monthlyCooling.reduce((a, b) => a + b, 0),
  };
}

/** e.g. "Feb 9 07:00–08:00" for the hour ending 08:00. */
export function timeLabel(r: HourlyResults, index: number): string {
  if (index < 0) return "—";
  const h = r.hour[index];
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${MONTHS[r.month[index] - 1] ?? "?"} ${r.day[index]} ${pad(h - 1)}:00–${pad(h)}:00`;
}

/** Sum of a set of zone series; zones missing from the results are skipped. */
export function combinedSeries(r: HourlyResults, zoneNames: string[]): ZoneSeries {
  const found = zoneNames.map((n) => r.zones.get(n)).filter((s): s is ZoneSeries => !!s);
  return {
    heating: sumSeries(
      found.map((s) => s.heating),
      r.month.length,
    ),
    cooling: sumSeries(
      found.map((s) => s.cooling),
      r.month.length,
    ),
  };
}

export interface GroupSummary {
  stats: LoadStats;
  /** Sum of the members' individual peaks [W] (non-coincident). */
  heatingSumOfPeaks: number;
  coolingSumOfPeaks: number;
}

/** Coincident (peak of the sum) and non-coincident (sum of peaks) loads for a group of members. */
export function groupSummary(r: HourlyResults, members: ZoneSeries[]): GroupSummary {
  const n = r.month.length;
  const total: ZoneSeries = {
    heating: sumSeries(
      members.map((m) => m.heating),
      n,
    ),
    cooling: sumSeries(
      members.map((m) => m.cooling),
      n,
    ),
  };
  return {
    stats: loadStats(r, total),
    heatingSumOfPeaks: members.reduce((a, m) => a + peakOf(m.heating).value, 0),
    coolingSumOfPeaks: members.reduce((a, m) => a + peakOf(m.cooling).value, 0),
  };
}

export const NO_PLANT = "(no plant)";

/** Plants in display order, each with its systems. */
export function plants(p: Project): { name: string; systems: HvacSystem[] }[] {
  const map = new Map<string, HvacSystem[]>();
  for (const s of p.systems) {
    const name = s.plant.trim() || NO_PLANT;
    map.set(name, [...(map.get(name) ?? []), s]);
  }
  return [...map.entries()].map(([name, systems]) => ({ name, systems }));
}

export function systemZoneNames(p: Project, s: HvacSystem): string[] {
  return s.zoneIds.map((id) => p.zones.find((z) => z.id === id)?.name.trim()).filter((n): n is string => !!n);
}

export function unassignedZoneNames(p: Project): string[] {
  const assigned = new Set(p.systems.flatMap((s) => s.zoneIds));
  return p.zones.filter((z) => !assigned.has(z.id)).map((z) => z.name.trim());
}
