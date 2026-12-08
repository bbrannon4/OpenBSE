import { describe, expect, it } from "vitest";
import { defaultProject, makeZone } from "./defaults";
import { applyWwr, boxDimensions, refreshAutoAreas, windowToWallRatio } from "./geometry";
import { alwaysOn, describeSchedule, describeWindows, engineDays, expandSchedule, onWindows } from "./schedules";
import type { Schedule } from "./types";
import { fromDisplay, toDisplay } from "./units";
import { duplicateZone, parseZoneTable } from "./zones";

const simple = (startHour: number, endHour: number, extra: Partial<Schedule["def"]> = {}): Schedule => ({
  id: "s",
  name: "s",
  def: { kind: "simple", startHour, endHour, saturday: false, sunday: false, onValue: 1, offValue: 0, ...extra } as Schedule["def"],
});

describe("geometry", () => {
  it("sizes the default box from area and aspect ratio", () => {
    const z = makeZone("Z", "t", 100, 3, 4);
    const { length, depth } = boxDimensions(z);
    expect(length).toBeCloseTo(20);
    expect(depth).toBeCloseTo(5);
    const area = (name: string) => z.surfaces.find((s) => s.name === name)!.area;
    expect(area("North Wall")).toBeCloseTo(60);
    expect(area("East Wall")).toBeCloseTo(15);
    expect(area("Roof")).toBeCloseTo(100);
  });

  it("only refreshes surfaces still marked auto", () => {
    const z = makeZone("Z", "t", 100, 3, 1);
    z.surfaces[0].auto = false;
    z.surfaces[0].area = 5;
    z.floorArea = 400;
    const r = refreshAutoAreas(z);
    expect(r.surfaces[0].area).toBe(5);
    expect(r.surfaces[1].area).toBeCloseTo(60);
  });

  it("drops the auto flag for non-cardinal walls", () => {
    const z = makeZone("Z", "t", 100, 3, 1);
    z.surfaces[0].azimuth = 45;
    expect(refreshAutoAreas(z).surfaces[0].auto).toBe(false);
  });

  it("keeps the window-to-wall ratio when auto surfaces resize", () => {
    const z = applyWwr(makeZone("Z", "t", 100, 3, 1), 0.3);
    z.floorArea = 400;
    const r = refreshAutoAreas(z);
    expect(r.surfaces[0].area).toBeCloseTo(60);
    expect(r.surfaces[0].windows[0].area).toBeCloseTo(18);
  });

  it("applies a window-to-wall ratio to exterior walls only", () => {
    const z = makeZone("Z", "t", 100, 3, 1);
    z.surfaces[1].boundary = "adiabatic";
    const r = applyWwr(z, 0.4);
    expect(r.surfaces[1].windows).toHaveLength(0);
    expect(r.surfaces.find((s) => s.type === "roof")!.windows).toHaveLength(0);
    expect(windowToWallRatio(r)).toBeCloseTo(0.4);
  });
});

describe("schedules", () => {
  it("expands simple schedules with weekend options", () => {
    const e = expandSchedule(simple(8, 18, { saturday: true }));
    expect(e.weekday.slice(7, 10)).toEqual([0, 1, 1]);
    expect(e.weekday[17]).toBe(1);
    expect(e.weekday[18]).toBe(0);
    expect(e.saturday).toEqual(e.weekday);
    expect(e.sunday.every((v) => v === 0)).toBe(true);
  });

  it("converts operating hours to 1-based inclusive engine hours per day type", () => {
    expect(onWindows(simple(8, 18))).toEqual([{ start: 9, end: 18, dayTypes: ["weekday"] }]);
    expect(onWindows(simple(8, 18, { onValue: 0 }))).toEqual([]);
    const all = onWindows(simple(0, 24, { saturday: true, sunday: true }));
    expect(alwaysOn(all)).toBe(true);
    expect(alwaysOn(onWindows(simple(0, 24)))).toBe(false);
  });

  it("groups identical windows across day types", () => {
    const w = onWindows(simple(7, 19, { saturday: true }));
    expect(w).toEqual([{ start: 8, end: 19, dayTypes: ["weekday", "saturday"] }]);
    expect(describeWindows(w)).toBe("Mon–Fri, Sat 07:00–19:00");
  });

  it("splits overnight windows at midnight", () => {
    expect(onWindows(simple(22, 6))).toEqual([
      { start: 1, end: 6, dayTypes: ["weekday"] },
      { start: 23, end: 24, dayTypes: ["weekday"] },
    ]);
    expect(describeSchedule(simple(22, 6))).toContain("22:00");
  });

  it("maps day types to engine day filters with holidays following Sunday", () => {
    expect(engineDays(["weekday"])).toEqual(["weekday"]);
    expect(engineDays(["saturday", "sunday"])).toEqual(["weekend", "holiday"]);
    expect(engineDays(["weekday", "saturday"])).toEqual(["weekday", "saturday"]);
    expect(engineDays(["weekday", "saturday", "sunday"])).toBeUndefined();
  });
});

describe("units", () => {
  it("round-trips IP conversions", () => {
    for (const q of ["area", "powerDensity", "temperature", "uFactor", "flowPerPerson", "flowPerArea"] as const) {
      expect(toDisplay(q, fromDisplay(q, 12.5, "IP"), "IP")).toBeCloseTo(12.5, 9);
    }
    expect(toDisplay("temperature", 21, "IP")).toBeCloseTo(69.8);
    expect(toDisplay("flowPerPerson", fromDisplay("flowPerPerson", 5, "IP"), "SI")).toBeCloseTo(2.36, 2);
  });
});

describe("zones", () => {
  it("parses pasted spreadsheet rows in display units", () => {
    const p = defaultProject();
    const text = "Name\tArea\tHeight\tTemplate\nOpen Office\t1,000\t10\tconference\nBad\tx\t10\nStore\t200\t12\tNope\t2";
    const r = parseZoneTable(text, "IP", p.templates, p.templates[0].id);
    expect(r.rows).toHaveLength(2);
    expect(r.rows[0].floorArea).toBeCloseTo(fromDisplay("area", 1000, "IP"));
    expect(r.rows[0].templateId).toBe(p.templates.find((t) => t.name === "Conference")!.id);
    expect(r.rows[1]).toMatchObject({ templateId: p.templates[0].id, aspectRatio: 2 });
    expect(r.errors).toHaveLength(2);
  });

  it("duplicates zones with fresh ids", () => {
    const z = applyWwr(makeZone("A", "t", 100, 3), 0.3);
    const d = duplicateZone(z, ["A"]);
    expect(d.name).toBe("A copy");
    expect(d.id).not.toBe(z.id);
    expect(d.surfaces[0].id).not.toBe(z.surfaces[0].id);
    expect(d.surfaces[0].windows[0].id).not.toBe(z.surfaces[0].windows[0].id);
  });
});
