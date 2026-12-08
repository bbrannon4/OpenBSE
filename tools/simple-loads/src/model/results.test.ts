import { describe, expect, it } from "vitest";
import { defaultProject, makeZone, noDiversity } from "./defaults";
import { combinedSeries, groupSummary, loadStats, parseHourlyCsv, plants, timeLabel, unassignedZoneNames } from "./results";

// Same layout as the CLI's custom output CSV (header + Month/Day/Hour + one column per variable/zone).
const CSV = [
  "Month,Day,Hour,Site:outdoor_temperature [°C],Office:heating_rate [W],Conf A:heating_rate [W],Office:cooling_rate [W],Conf A:cooling_rate [W]",
  "1,1,7,-10.0,5000.0,1000.0,0.0,0.0",
  "1,1,8,-8.0,3000.0,2500.0,0.0,0.0",
  "7,15,15,33.0,0.0,0.0,4000.0,1000.0",
  "7,15,16,34.0,0.0,0.0,3000.0,3000.0",
].join("\r\n");

describe("parseHourlyCsv", () => {
  it("reads time columns, outdoor temperature and per-zone series", () => {
    const r = parseHourlyCsv(CSV, "x.csv");
    expect(r.month).toEqual([1, 1, 7, 7]);
    expect(r.outdoor).toEqual([-10, -8, 33, 34]);
    expect([...r.zones.keys()]).toEqual(["Office", "Conf A"]);
    expect(r.zones.get("Conf A")!.cooling).toEqual([0, 0, 1000, 3000]);
  });

  it("rejects files without zone load columns", () => {
    expect(() => parseHourlyCsv("Month,Day,Hour,Foo\n1,1,1,2")).toThrow(/heating_rate/);
    expect(() => parseHourlyCsv("a,b\n1,2")).toThrow(/Month/);
  });
});

describe("load roll-ups", () => {
  const r = parseHourlyCsv(CSV);

  it("finds zone peaks, their time and monthly energy", () => {
    const s = loadStats(r, r.zones.get("Office")!);
    expect(s.heatingPeak).toEqual({ value: 5000, index: 0 });
    expect(timeLabel(r, s.heatingPeak.index)).toBe("Jan 1 06:00–07:00");
    expect(s.monthlyHeating[0]).toBeCloseTo(8);
    expect(s.monthlyCooling[6]).toBeCloseTo(7);
    expect(s.annualCooling).toBeCloseTo(7);
  });

  it("separates coincident and non-coincident peaks", () => {
    const members = ["Office", "Conf A"].map((n) => r.zones.get(n)!);
    const g = groupSummary(r, members);
    expect(g.stats.coolingPeak).toEqual({ value: 6000, index: 3 });
    expect(g.coolingSumOfPeaks).toBe(7000);
    expect(g.stats.heatingPeak.value).toBe(6000);
    expect(g.heatingSumOfPeaks).toBe(7500);
  });

  it("sums only zones that are in the results", () => {
    expect(combinedSeries(r, ["Office", "Missing"]).heating).toEqual([5000, 3000, 0, 0]);
  });
});

describe("plants", () => {
  it("groups systems by plant name and lists unassigned zones", () => {
    const p = defaultProject();
    const extra = makeZone("Lobby", p.templates[0].id, 50, 3);
    p.zones.push(extra);
    p.systems.push({ id: "b", name: "AHU-2", zoneIds: [], plant: " ", diversity: noDiversity() });
    p.systems.push({ id: "c", name: "AHU-3", zoneIds: [], plant: p.systems[0].plant, diversity: noDiversity() });
    expect(plants(p).map((x) => [x.name, x.systems.map((s) => s.name)])).toEqual([
      [p.systems[0].plant, ["AHU-1", "AHU-3"]],
      ["(no plant)", ["AHU-2"]],
    ]);
    expect(unassignedZoneNames(p)).toEqual(["Lobby"]);
  });
});
