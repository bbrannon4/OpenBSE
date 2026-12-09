/// <reference types="node" />
import { writeFileSync } from "node:fs";
import yaml from "js-yaml";
import { describe, expect, it } from "vitest";
import { defaultProject, makeZone, noDiversity } from "./defaults";
import { buildModel, exportYaml } from "./export";
import { applyWwr } from "./geometry";
import { parseProject, serializeProject } from "./persistence";
import { surfaceToSurfaceU } from "./resolve";
import { onWindows } from "./schedules";
import type { OpaqueConstruction, Project } from "./types";
import { fromDisplay } from "./units";
import { validateProject } from "./validate";

type Obj = Record<string, unknown>;
const list = (m: Obj, key: string) => (m[key] ?? []) as Obj[];

function sampleProject(): Project {
  const p = defaultProject();
  p.info.name = "Sample";
  p.info.weatherFile = "weather.epw";
  p.info.northAngle = 30;
  const conf = p.templates.find((t) => t.name === "Conference")!;
  const conference = makeZone("Conf 1", conf.id, fromDisplay("area", 400, "IP"), fromDisplay("length", 9, "IP"));
  p.zones.push(conference);
  p.systems.push({ id: "sys-2", name: "AHU-2", zoneIds: [conference.id], plant: p.systems[0].plant, diversity: noDiversity() });
  p.zones = p.zones.map((z) => applyWwr(z, 0.3));
  return p;
}

describe("buildModel", () => {
  it("produces a valid project with no validation errors", () => {
    expect(validateProject(sampleProject()).filter((i) => i.level === "error")).toEqual([]);
  });

  it("rotates wall azimuths by project north and keeps horizontal surfaces at 0", () => {
    const m = buildModel(sampleProject());
    const surfaces = list(m, "surfaces");
    const south = surfaces.find((s) => s.name === "Zone 1 - South Wall")!;
    const west = surfaces.find((s) => s.name === "Zone 1 - West Wall")!;
    const roof = surfaces.find((s) => s.name === "Zone 1 - Roof")!;
    expect(south.azimuth).toBe(210);
    expect(west.azimuth).toBe(300);
    expect(roof.azimuth).toBe(0);
    expect(roof.tilt).toBe(0);
    expect(surfaces.find((s) => s.name === "Zone 1 - Floor")!.tilt).toBe(180);
  });

  it("gives windows globally unique names and a parent surface", () => {
    const surfaces = list(buildModel(sampleProject()), "surfaces");
    const windows = surfaces.filter((s) => s.type === "window");
    expect(windows).toHaveLength(8);
    expect(new Set(surfaces.map((s) => s.name)).size).toBe(surfaces.length);
    const w = windows.find((s) => s.parent_surface === "Conf 1 - North Wall")!;
    expect(w.azimuth).toBe(30);
  });

  it("writes weekday occupied hours with a weekend setback by default", () => {
    const p = sampleProject();
    const m = buildModel(p);
    const office = p.templates[0];
    const il = list(m, "ideal_loads").find((x) => x.name === `${office.name} Ideal Loads`)!;
    const hvac = p.schedules.find((s) => s.id === office.hvacSchedule)!;
    const [w] = onWindows(hvac);
    expect(il.heating_setpoint).toBeCloseTo(office.unoccHeatingSetpoint, 3);
    expect(il.thermostat_schedule).toEqual([
      expect.objectContaining({ start_hour: w.start, end_hour: w.end, days: ["weekday"] }),
    ]);
    const vent = list(m, "ventilation").find((x) => x.name === `${office.name} Outdoor Air`)!;
    expect(vent).toMatchObject({ start_hour: w.start, end_hour: w.end, days: ["weekday"], combining_method: "sum" });
  });

  it("writes outdoor-air ACH as its own ventilation entry", () => {
    const p = sampleProject();
    const office = p.templates[0];
    office.oaAch = 2;
    let vent = list(buildModel(p), "ventilation").filter((v) => String(v.name).startsWith(`${office.name} Outdoor Air`));
    expect(vent.map((v) => v.name)).toEqual([`${office.name} Outdoor Air`, `${office.name} Outdoor Air ACH`]);
    expect(vent[1]).toMatchObject({ ach_rate: 2, days: ["weekday"] });
    expect(vent[1].per_person).toBeUndefined();

    office.oaPerPerson = 0;
    office.oaPerArea = 0;
    vent = list(buildModel(p), "ventilation").filter((v) => String(v.name).startsWith(`${office.name} Outdoor Air`));
    expect(vent.map((v) => v.name)).toEqual([`${office.name} Outdoor Air ACH`]);
  });

  it("defaults outdoor-air ACH to 0 when opening older project files", () => {
    const raw = JSON.parse(serializeProject(sampleProject()));
    for (const t of raw.templates) delete t.oaAch;
    expect(parseProject(JSON.stringify(raw)).templates.every((t) => t.oaAch === 0)).toBe(true);
  });

  it("writes one entry per distinct window when weekends differ", () => {
    const p = sampleProject();
    const office = p.templates[0];
    const hvac = p.schedules.find((s) => s.id === office.hvacSchedule)!;
    hvac.def = {
      kind: "custom",
      weekday: Array.from({ length: 24 }, (_, h) => (h >= 6 && h < 19 ? 1 : 0)),
      saturday: Array.from({ length: 24 }, (_, h) => (h >= 8 && h < 13 ? 1 : 0)),
      sunday: Array.from({ length: 24 }, () => 0),
    };
    const m = buildModel(p);
    const il = list(m, "ideal_loads").find((x) => x.name === `${office.name} Ideal Loads`)!;
    expect(il.thermostat_schedule).toEqual([
      expect.objectContaining({ start_hour: 7, end_hour: 19, days: ["weekday"] }),
      expect.objectContaining({ start_hour: 9, end_hour: 13, days: ["saturday"] }),
    ]);
    expect(list(m, "ventilation").filter((v) => String(v.name).startsWith(office.name))).toHaveLength(2);
  });

  it("uses occupied setpoints as the base for 24/7 HVAC", () => {
    const p = sampleProject();
    const office = p.templates[0];
    const hvac = p.schedules.find((s) => s.id === office.hvacSchedule)!;
    hvac.def = { kind: "custom", weekday: Array(24).fill(1), saturday: Array(24).fill(1), sunday: Array(24).fill(1) };
    const il = list(buildModel(p), "ideal_loads").find((x) => x.name === `${office.name} Ideal Loads`)!;
    expect(il.heating_setpoint).toBeCloseTo(office.heatingSetpoint, 3);
    expect(il.thermostat_schedule).toBeUndefined();
  });

  it("only exports constructions and schedules that are used", () => {
    const m = buildModel(sampleProject());
    const opaque = list(m, "simple_constructions").map((c) => c.name);
    expect(opaque).toHaveLength(3);
    expect(list(m, "window_constructions")).toHaveLength(1);
    const schedules = list(m, "schedules").map((s) => s.name);
    expect(schedules).not.toContain("Office Occupancy (detailed)");
  });

  it("skips ideal loads and ventilation for unconditioned zones", () => {
    const p = sampleProject();
    p.zones.forEach((z) => (z.conditioned = false));
    const m = buildModel(p);
    expect(m.ideal_loads).toBeUndefined();
    expect(m.ventilation).toBeUndefined();
    expect(list(m, "lights").length).toBeGreaterThan(0);
  });

  it("round-trips through YAML", () => {
    const p = sampleProject();
    const text = exportYaml(p);
    expect(text.startsWith("# Sample")).toBe(true);
    expect(yaml.load(text)).toEqual(JSON.parse(JSON.stringify(buildModel(p))));
    if (process.env.SLOADS_SAMPLE_OUT) writeFileSync(process.env.SLOADS_SAMPLE_OUT, text);
  });
});

describe("surfaceToSurfaceU", () => {
  it("removes standard air films from the assembly U", () => {
    const c: OpaqueConstruction = {
      id: "x",
      name: "x",
      category: "wall",
      uFactor: fromDisplay("uFactor", 0.064, "IP"),
    };
    const rIp = 1 / 0.064 - 0.85;
    expect(surfaceToSurfaceU(c).u).toBeCloseTo(fromDisplay("uFactor", 1 / rIp, "IP"), 6);
  });

  it("clamps assemblies that are mostly air film", () => {
    const c: OpaqueConstruction = { id: "x", name: "x", category: "wall", uFactor: 10 };
    expect(surfaceToSurfaceU(c).clamped).toBe(true);
  });
});

describe("systems", () => {
  it("exports systems as zone_groups and requests the hourly zone-load CSV", () => {
    const m = buildModel(sampleProject());
    expect(list(m, "zone_groups")).toEqual([
      { name: "AHU-1", zones: ["Zone 1"] },
      { name: "AHU-2", zones: ["Conf 1"] },
    ]);
    const out = list(m, "outputs")[0];
    expect(out.file).toBe("zone_loads_hourly.csv");
    expect(out.variables).toContain("zone:cooling_rate");
  });

  it("skips empty systems", () => {
    const p = sampleProject();
    p.systems.push({ id: "empty", name: "AHU-3", zoneIds: [], plant: "", diversity: noDiversity() });
    expect(list(buildModel(p), "zone_groups")).toHaveLength(2);
    expect(validateProject(p).some((i) => i.level === "warning" && i.where === 'System "AHU-3"')).toBe(true);
  });

  it("rejects a zone in two systems and a system named like a zone", () => {
    const p = sampleProject();
    p.systems[1].zoneIds.push(p.zones[0].id);
    p.systems[0].name = "Conf 1";
    const errors = validateProject(p).filter((i) => i.level === "error").map((i) => i.message);
    expect(errors).toContain('Zone "Zone 1" is also in system "Conf 1".');
    expect(errors).toContain("Has the same name as a zone; rename one of them.");
  });

  it("drops deleted zones from systems when opening a project file", () => {
    const p = sampleProject();
    p.systems[0].zoneIds.push("gone");
    const reopened = parseProject(serializeProject(p));
    expect(reopened.systems[0].zoneIds).toEqual([p.zones[0].id]);
  });

  it("opens older files without systems or simplified constructions", () => {
    const p = sampleProject() as Partial<Project>;
    delete p.systems;
    const raw = JSON.parse(serializeProject(p as Project));
    raw.constructions[0].mass = "heavy";
    const reopened = parseProject(JSON.stringify(raw));
    expect(reopened.systems).toEqual([]);
    expect(reopened.constructions[0]).not.toHaveProperty("mass");
  });
});

describe("design loads", () => {
  const dl = (p: Project) => buildModel(p).design_loads as Obj;

  it("runs design loads with the entered conditions and site", () => {
    const p = sampleProject();
    const m = buildModel(p);
    expect((m.simulation as Obj).run_mode).toBe("design_loads");
    expect(m.site).toEqual({ latitude: 40.78, longitude: -73.88, elevation: 3, time_zone: -5 });
    const d = dl(p);
    expect((d.heating as Obj).dry_bulb).toBeCloseTo(-10, 3);
    expect(d.cooling).toMatchObject({ month: 7, monthly_from_weather: true });
    expect((d.cooling as Obj).wet_bulb).toBeCloseTo(23.333, 2);
    expect((d.cooling as Obj).daily_range).toBeCloseTo(7.778, 2);
    expect((d.cooling as Obj).months).toBeUndefined();
    expect(d.room_relative_humidity).toBe(50);
  });

  it("exports systems with plant and diversity, conditioned zones only", () => {
    const p = sampleProject();
    p.systems[0].diversity = { people: 0.9, lighting: 0.8, equipment: 0.75 };
    p.zones[1].conditioned = false;
    expect(dl(p).systems).toEqual([
      { name: "AHU-1", zones: ["Zone 1"], plant: p.systems[0].plant, diversity: { people: 0.9, lighting: 0.8, equipment: 0.75 } },
    ]);
  });

  it("writes custom months and omits the weather file when none is set", () => {
    const p = sampleProject();
    p.info.weatherFile = "";
    p.info.design.monthly = "custom";
    p.info.design.customMonths[0] = { dryBulb: 10, wetBulb: 5, dailyRange: 8 };
    const m = buildModel(p);
    expect(m.weather_files).toBeUndefined();
    const months = (m.design_loads as Obj & { cooling: { months: Obj[] } }).cooling.months;
    expect(months).toHaveLength(12);
    expect(months[0]).toEqual({ month: 1, dry_bulb: 10, wet_bulb: 5, daily_range: 8 });
    expect((dl(p).cooling as Obj).monthly_from_weather).toBe(false);
  });

  it("takes the site from the weather file only when asked and a file is set", () => {
    const p = sampleProject();
    p.info.design.siteFrom = "weather";
    expect(buildModel(p).site).toBeUndefined();
    p.info.weatherFile = "";
    expect(buildModel(p).site).toBeDefined();
  });

  it("flags impossible conditions", () => {
    const p = sampleProject();
    p.info.design.coolingMcwb = p.info.design.coolingDb + 1;
    expect(validateProject(p).some((i) => i.level === "error" && i.where === "Design conditions")).toBe(true);
  });

  it("fills design inputs and diversity when opening older files", () => {
    const raw = JSON.parse(serializeProject(sampleProject()));
    delete raw.info.design;
    delete raw.systems[0].diversity;
    const reopened = parseProject(JSON.stringify(raw));
    expect(reopened.info.design.customMonths).toHaveLength(12);
    expect(reopened.systems[0].diversity).toEqual(noDiversity());
  });
});

describe("ground temperatures", () => {
  const sim = (p: Project) => buildModel(p).simulation as Record<string, unknown>;

  it("uses the weather file by default", () => {
    expect(sim(defaultProject()).ground_surface_temperatures).toBe("weather_file");
  });

  it("exports custom monthly values in °C", () => {
    const p = defaultProject();
    p.info.groundTemps = "custom";
    p.info.customGroundTemps = [5, 5, 6, 8, 11, 14, 16, 17, 15, 12, 9, 6];
    expect(sim(p).ground_surface_temperatures).toEqual([5, 5, 6, 8, 11, 14, 16, 17, 15, 12, 9, 6]);
  });

  it("fills ground settings when opening older files", () => {
    const raw = JSON.parse(serializeProject(defaultProject()));
    delete raw.info.groundTemps;
    delete raw.info.customGroundTemps;
    const reopened = parseProject(JSON.stringify(raw));
    expect(reopened.info.groundTemps).toBe("weather");
    expect(reopened.info.customGroundTemps).toHaveLength(12);
  });
});
