import yaml from "js-yaml";
import type { Project, Schedule, Surface, ThermalTemplate, Zone } from "./types";
import { alwaysOn, engineDays, expandSchedule, onWindows, type OnWindow } from "./schedules";
import {
  MASS_PROPERTIES,
  SOLAR_ABSORPTANCE,
  resolveSurfaceConstruction,
  resolveWindowConstruction,
  surfaceToSurfaceU,
} from "./resolve";
import { surfaceExportName } from "./validate";

type Obj = Record<string, unknown>;

export const APP_NAME = "OpenBSE Simple Loads";

function round(v: number, digits = 6): number {
  return Number(v.toPrecision(digits));
}

function normalizeAngle(deg: number): number {
  return round((((deg % 360) + 360) % 360), 6);
}

function tiltFor(type: Surface["type"]): number {
  if (type === "wall") return 90;
  if (type === "floor") return 180;
  return 0;
}

function engineAzimuth(p: Project, s: Surface): number {
  // Horizontal surfaces have no meaningful facing; keep them at 0.
  if (s.type !== "wall") return 0;
  return normalizeAngle(s.azimuth + p.info.northAngle);
}

function scheduleObject(s: Schedule): Obj {
  const e = expandSchedule(s);
  return { name: s.name.trim(), weekday: e.weekday, saturday: e.saturday, sunday: e.sunday };
}

function zonesUsing(p: Project, t: ThermalTemplate, conditionedOnly = false): Zone[] {
  return p.zones.filter((z) => z.templateId === t.id && (!conditionedOnly || z.conditioned));
}

/** Build the OpenBSE model object (SI units, engine field names). */
export function buildModel(p: Project): Obj {
  const scheduleById = new Map(p.schedules.map((s) => [s.id, s]));
  const usedSchedules = new Set<string>();
  const schedName = (id: string) => {
    const s = scheduleById.get(id);
    if (!s) return undefined;
    usedSchedules.add(id);
    return s.name.trim();
  };

  const usedOpaque = new Set<string>();
  const usedWindows = new Set<string>();

  const zones: Obj[] = p.zones.map((z) => ({
    name: z.name.trim(),
    floor_area: round(z.floorArea),
    volume: round(z.floorArea * z.ceilingHeight),
    conditioned: z.conditioned,
  }));

  const surfaces: Obj[] = [];
  for (const z of p.zones) {
    for (const s of z.surfaces) {
      const { construction } = resolveSurfaceConstruction(p, z, s);
      if (construction) usedOpaque.add(construction.id);
      const name = surfaceExportName(z.name, s.name);
      surfaces.push({
        name,
        zone: z.name.trim(),
        type: s.type,
        construction: construction?.name.trim() ?? "",
        area: round(s.area),
        azimuth: engineAzimuth(p, s),
        tilt: tiltFor(s.type),
        boundary: s.boundary,
      });
      for (const w of s.windows) {
        const wc = resolveWindowConstruction(p, z, w.constructionId).construction;
        if (wc) usedWindows.add(wc.id);
        surfaces.push({
          name: surfaceExportName(z.name, w.name),
          zone: z.name.trim(),
          type: "window",
          construction: wc?.name.trim() ?? "",
          area: round(w.area),
          azimuth: engineAzimuth(p, s),
          tilt: tiltFor(s.type),
          boundary: "outdoor",
          parent_surface: name,
        });
      }
    }
  }

  const simple_constructions: Obj[] = [];
  const window_constructions: Obj[] = [];
  for (const c of p.constructions) {
    if (c.category === "window") {
      if (!usedWindows.has(c.id)) continue;
      window_constructions.push({
        name: c.name.trim(),
        u_factor: round(c.uFactor),
        shgc: c.shgc,
      });
    } else {
      if (!usedOpaque.has(c.id)) continue;
      const mass = MASS_PROPERTIES[c.category];
      simple_constructions.push({
        name: c.name.trim(),
        u_factor: round(surfaceToSurfaceU(c).u),
        thermal_capacity: mass.capacity,
        solar_absorptance: SOLAR_ABSORPTANCE,
        thermal_absorptance: 0.9,
      });
    }
  }

  const lights: Obj[] = [];
  const equipment: Obj[] = [];
  const people: Obj[] = [];
  const infiltration: Obj[] = [];
  const ventilation: Obj[] = [];
  const ideal_loads: Obj[] = [];

  for (const t of p.templates) {
    const all = zonesUsing(p, t).map((z) => z.name.trim());
    if (all.length === 0) continue;
    const conditioned = zonesUsing(p, t, true).map((z) => z.name.trim());
    const tName = t.name.trim();

    if (t.lightingDensity > 0) {
      lights.push({ name: `${tName} Lighting`, zones: all, watts_per_area: round(t.lightingDensity), schedule: schedName(t.lightingSchedule) });
    }
    if (t.plugDensity > 0) {
      equipment.push({ name: `${tName} Plug Loads`, zones: all, watts_per_area: round(t.plugDensity), schedule: schedName(t.plugSchedule), submeter: "Plug Loads" });
    }
    if (t.processDensity > 0) {
      equipment.push({ name: `${tName} Process`, zones: all, watts_per_area: round(t.processDensity), schedule: schedName(t.processSchedule), submeter: "Process" });
    }
    if (t.areaPerPerson > 0) {
      people.push({
        name: `${tName} Occupants`,
        zones: all,
        area_per_person: round(t.areaPerPerson),
        // The engine requires a total; the explicit sensible/latent values below override its split.
        activity_level: round(t.sensiblePerPerson + t.latentPerPerson),
        sensible_gain_per_person: round(t.sensiblePerPerson),
        latent_gain_per_person: round(t.latentPerPerson),
        schedule: schedName(t.occupancySchedule),
      });
    }
    if (t.infiltrationRate > 0) {
      const rateField =
        t.infiltrationMethod === "ach"
          ? "air_changes_per_hour"
          : t.infiltrationMethod === "per_floor_area"
            ? "flow_per_floor_area"
            : "flow_per_exterior_wall_area";
      infiltration.push({ name: `${tName} Infiltration`, zones: all, [rateField]: round(t.infiltrationRate), schedule: schedName(t.infiltrationSchedule) });
    }

    if (conditioned.length === 0) continue;
    const hvac = scheduleById.get(t.hvacSchedule);
    const windows = hvac ? onWindows(hvac) : [];
    const fullTime = alwaysOn(windows);
    const withDays = (o: Obj, w: OnWindow): Obj => {
      const days = engineDays(w.dayTypes);
      return days ? { ...o, days } : o;
    };

    if (t.oaPerPerson > 0 || t.oaPerArea > 0 || t.oaAch > 0) {
      windows.forEach((w, i) => {
        const base = windows.length > 1 ? `${tName} Outdoor Air ${i + 1}` : `${tName} Outdoor Air`;
        const span = { zones: conditioned, start_hour: w.start, end_hour: w.end };
        if (t.oaPerPerson > 0 || t.oaPerArea > 0) {
          ventilation.push(
            withDays(
              {
                name: base,
                ...span,
                per_person: round(t.oaPerPerson),
                per_area: round(t.oaPerArea),
                combining_method: "sum",
              },
              w,
            ),
          );
        }
        // Separate entry: the engine ignores ach_rate when an entry also has a flow.
        if (t.oaAch > 0) {
          ventilation.push(withDays({ name: `${base} ACH`, ...span, ach_rate: round(t.oaAch) }, w));
        }
      });
    }

    // Base setpoints are the setback; occupied setpoints apply in the HVAC
    // schedule's on-hours, so weekends and nights fall back to the setback.
    const il: Obj = {
      name: `${tName} Ideal Loads`,
      zones: conditioned,
      heating_setpoint: round(fullTime ? t.heatingSetpoint : t.unoccHeatingSetpoint, 5),
      cooling_setpoint: round(fullTime ? t.coolingSetpoint : t.unoccCoolingSetpoint, 5),
    };
    if (windows.length > 0 && !fullTime) {
      il.thermostat_schedule = windows.map((w) =>
        withDays(
          {
            start_hour: w.start,
            end_hour: w.end,
            heating_setpoint: round(t.heatingSetpoint, 5),
            cooling_setpoint: round(t.coolingSetpoint, 5),
          },
          w,
        ),
      );
    }
    ideal_loads.push(il);
  }

  const zone_groups = p.systems
    .map((s) => ({
      name: s.name.trim(),
      zones: s.zoneIds.map((id) => p.zones.find((z) => z.id === id)?.name.trim()).filter((n): n is string => !!n),
    }))
    .filter((g) => g.name && g.zones.length > 0);

  const weather = p.info.weatherFile.trim();
  const model: Obj = {
    simulation: {
      run_mode: "design_loads",
      timesteps_per_hour: 4,
      start_month: 1,
      start_day: 1,
      end_month: 12,
      end_day: 31,
      ground_surface_temperatures: p.info.groundTemps === "custom" ? [...p.info.customGroundTemps] : "weather_file",
    },
    weather_files: weather ? [weather] : [],
    site: siteSection(p),
    design_loads: designLoadsSection(p),
    summary_report: true,
    outputs: [
      {
        file: "zone_loads_hourly.csv",
        frequency: "hourly",
        variables: ["site:outdoor_temperature", "zone:heating_rate", "zone:cooling_rate"],
      },
    ],
    schedules: p.schedules.filter((s) => usedSchedules.has(s.id)).map(scheduleObject),
    simple_constructions,
    window_constructions,
    zones,
    zone_groups,
    surfaces,
    people,
    lights,
    equipment,
    infiltration,
    ventilation,
    ideal_loads,
  };

  // Drop empty sections so the file stays tidy in the full editor.
  for (const [k, v] of Object.entries(model)) {
    if (Array.isArray(v) && v.length === 0) delete model[k];
  }
  return model;
}

function siteSection(p: Project): Obj | undefined {
  const d = p.info.design;
  if (d.siteFrom === "weather" && p.info.weatherFile.trim()) return undefined;
  return {
    latitude: round(d.latitude, 6),
    longitude: round(d.longitude, 6),
    elevation: round(d.elevation, 5),
    time_zone: round(d.timeZone, 4),
  };
}

function designLoadsSection(p: Project): Obj {
  const d = p.info.design;
  const t = (c: number) => round(c, 5);
  const cooling: Obj = {
    dry_bulb: t(d.coolingDb),
    wet_bulb: t(d.coolingMcwb),
    daily_range: t(d.dailyRange),
    month: d.coolingMonth,
    monthly_from_weather: d.monthly === "weather",
  };
  if (d.monthly === "custom") {
    cooling.months = d.customMonths.map((m, i) => ({
      month: i + 1,
      dry_bulb: t(m.dryBulb),
      wet_bulb: t(m.wetBulb),
      daily_range: t(m.dailyRange),
    }));
  }
  const conditioned = new Map(p.zones.filter((z) => z.conditioned).map((z) => [z.id, z.name.trim()]));
  const systems = p.systems
    .map((s) => ({
      name: s.name.trim(),
      zones: s.zoneIds.map((id) => conditioned.get(id)).filter((n): n is string => !!n),
      plant: s.plant.trim() || undefined,
      diversity: {
        people: round(s.diversity.people, 4),
        lighting: round(s.diversity.lighting, 4),
        equipment: round(s.diversity.equipment, 4),
      },
    }))
    .filter((s) => s.name && s.zones.length > 0);
  return {
    heating: { dry_bulb: t(d.heatingDb) },
    cooling,
    room_relative_humidity: round(d.roomRh, 4),
    systems,
  };
}

function headerComment(p: Project): string {
  const i = p.info;
  const opt = (label: string, value: string) => (value.trim() ? [`${label}: ${value.trim()}`] : []);
  const lines = [
    `${i.name || "Untitled project"}`,
    `Generated by ${APP_NAME} on ${new Date().toISOString().slice(0, 10)}`,
    "",
    `Building type: ${i.buildingType}`,
    ...opt("Project number", i.projectNumber),
    ...opt("Client", i.client),
    ...opt("Location", i.location),
    ...opt("Engineer", i.engineer),
    `Project north: ${i.northAngle}° clockwise from true north (already applied to wall azimuths)`,
    `Ground temperatures: ${i.groundTemps === "custom" ? "custom monthly values" : "from the weather file header"}`,
    `Design conditions: heating ${round(i.design.heatingDb, 3)} °C; cooling ${round(i.design.coolingDb, 3)} °C DB / ${round(i.design.coolingMcwb, 3)} °C MCWB`,
    ...(i.notes.trim() ? ["", ...i.notes.trim().split(/\r?\n/).map((l) => `Notes: ${l}`)] : []),
    "",
    "run_mode: design_loads runs ASHRAE heating and monthly cooling design days and",
    "writes <name>_design_loads.json. Set run_mode: annual (with a weather file) for",
    "an annual simulation instead.",
    "",
    "Loads model: zones are conditioned by ideal_loads. Outdoor air is modelled with",
    "`ventilation` objects during HVAC hours. When adding real HVAC systems in the",
    "full editor, replace ideal_loads/ventilation with thermostats, outdoor_air and air loops.",
    "Construction U-factors are surface-to-surface (air films removed); OpenBSE adds films.",
  ];
  return lines.map((l) => (l ? `# ${l}` : "#")).join("\n");
}

function stripUndefined(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(stripUndefined);
  if (v && typeof v === "object") {
    return Object.fromEntries(
      Object.entries(v as Obj)
        .filter(([, x]) => x !== undefined)
        .map(([k, x]) => [k, stripUndefined(x)]),
    );
  }
  return v;
}

export function exportYaml(p: Project): string {
  const body = yaml.dump(stripUndefined(buildModel(p)), { lineWidth: 120, noRefs: true, flowLevel: 3 });
  return `${headerComment(p)}\n\n${body}`;
}

export function fileStem(p: Project): string {
  return (p.info.name || "project").trim().replace(/[^\w.-]+/g, "_");
}

export function yamlFileName(p: Project): string {
  return `${fileStem(p)}.yaml`;
}

/** Hourly zone-load CSV the CLI writes for the YAML `outputs:` entry in an annual run (it prefixes the YAML stem). */
export function hourlyLoadsFileName(p: Project): string {
  return `${fileStem(p)}_zone_loads_hourly.csv`;
}

/** Results file the CLI writes next to the YAML for `run_mode: design_loads`. */
export function designLoadsFileName(p: Project): string {
  return `${fileStem(p)}_design_loads.json`;
}
