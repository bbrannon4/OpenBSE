import type { Project } from "./types";
import { resolveSurfaceConstruction, resolveWindowConstruction, surfaceToSurfaceU } from "./resolve";
import { onWindows } from "./schedules";

/** Engine surface names must be unique across the whole model. */
export function surfaceExportName(zoneName: string, surfaceName: string): string {
  return `${zoneName.trim()} - ${surfaceName.trim()}`;
}

export interface Issue {
  level: "error" | "warning";
  where: string;
  message: string;
}

function duplicates(names: string[]): string[] {
  const seen = new Set<string>();
  const dup = new Set<string>();
  for (const n of names.map((x) => x.trim())) {
    if (seen.has(n)) dup.add(n);
    seen.add(n);
  }
  return [...dup];
}

export function validateProject(p: Project): Issue[] {
  const issues: Issue[] = [];
  const err = (where: string, message: string) => issues.push({ level: "error", where, message });
  const warn = (where: string, message: string) => issues.push({ level: "warning", where, message });

  validateDesign(p, err, warn);

  for (const d of duplicates(p.zones.map((z) => z.name))) err("Zones", `Duplicate zone name "${d}".`);
  for (const d of duplicates(p.templates.map((t) => t.name))) err("Templates", `Duplicate template name "${d}".`);
  for (const d of duplicates(p.schedules.map((s) => s.name))) err("Schedules", `Duplicate schedule name "${d}".`);
  for (const d of duplicates(p.constructions.map((c) => c.name))) err("Constructions", `Duplicate construction name "${d}".`);

  for (const [label, list] of [
    ["Zone", p.zones],
    ["Template", p.templates],
    ["Schedule", p.schedules],
    ["Construction", p.constructions],
  ] as const) {
    for (const item of list) if (!item.name.trim()) err(`${label}s`, `A ${label.toLowerCase()} has no name.`);
  }

  for (const s of p.schedules) {
    if (s.def.kind === "simple" && s.def.startHour >= s.def.endHour && !(s.def.startHour === 0 && s.def.endHour === 24)) {
      warn(`Schedule "${s.name}"`, "Start hour is not before end hour; the schedule wraps past midnight.");
    }
  }

  for (const c of p.constructions) {
    if (!(c.uFactor > 0)) err(`Construction "${c.name}"`, "U-factor must be greater than zero.");
    else if (c.category !== "window" && surfaceToSurfaceU(c).clamped) {
      warn(`Construction "${c.name}"`, "U-factor is higher than the air films alone allow; it is capped on export.");
    }
    if (c.category === "window" && (c.shgc < 0 || c.shgc > 1)) err(`Construction "${c.name}"`, "SHGC must be between 0 and 1.");
  }

  const scheduleIds = new Set(p.schedules.map((s) => s.id));
  for (const t of p.templates) {
    const refs = [t.lightingSchedule, t.plugSchedule, t.processSchedule, t.occupancySchedule, t.hvacSchedule, t.infiltrationSchedule];
    if (refs.some((r) => !scheduleIds.has(r))) err(`Template "${t.name}"`, "References a schedule that no longer exists.");
    if (t.heatingSetpoint > t.coolingSetpoint) err(`Template "${t.name}"`, "Occupied heating setpoint is above the cooling setpoint.");
    if (t.unoccHeatingSetpoint > t.unoccCoolingSetpoint) err(`Template "${t.name}"`, "Unoccupied heating setpoint is above the cooling setpoint.");
    const hvac = p.schedules.find((s) => s.id === t.hvacSchedule);
    if (hvac && onWindows(hvac).length === 0) {
      warn(`Template "${t.name}"`, "HVAC schedule is never on; zones use unoccupied setpoints and get no ventilation.");
    }
  }

  if (p.zones.length === 0) err("Zones", "Add at least one zone.");

  const templateIds = new Set(p.templates.map((t) => t.id));
  for (const z of p.zones) {
    const where = `Zone "${z.name}"`;
    if (!templateIds.has(z.templateId)) err(where, "No thermal template assigned.");
    if (!(z.floorArea > 0)) err(where, "Floor area must be greater than zero.");
    if (!(z.ceilingHeight > 0)) err(where, "Ceiling height must be greater than zero.");
    if (z.surfaces.length === 0) warn(where, "Has no surfaces; it only sees internal gains, infiltration and ventilation.");
    for (const s of z.surfaces) {
      if (!(s.area > 0)) err(where, `Surface "${s.name}" has no area.`);
      if (!resolveSurfaceConstruction(p, z, s).construction) err(where, `Surface "${s.name}" has no construction.`);
      const glazing = s.windows.reduce((sum, w) => sum + w.area, 0);
      if (s.windows.length > 0 && s.boundary !== "outdoor") err(where, `Surface "${s.name}" has windows but is not exposed to outdoors.`);
      if (s.windows.length > 0 && s.type !== "wall" && s.type !== "roof") err(where, `Windows are only allowed on walls and roofs ("${s.name}").`);
      if (glazing >= s.area && s.area > 0) err(where, `Windows on "${s.name}" fill or exceed the surface area.`);
      for (const w of s.windows) {
        if (!(w.area > 0)) err(where, `Window "${w.name}" has no area.`);
        if (!resolveWindowConstruction(p, z, w.constructionId).construction) err(where, `Window "${w.name}" has no construction.`);
      }
    }
    const names = z.surfaces.flatMap((s) => [s.name, ...s.windows.map((w) => w.name)]);
    for (const d of duplicates(names)) {
      err(where, `The name "${d}" is used by more than one surface or window in this zone.`);
    }
  }

  // Within-zone collisions are reported above; only flag ones that arise across zones.
  const dupZones = new Set(duplicates(p.zones.map((z) => z.name)));
  const exported = p.zones
    .filter((z) => !dupZones.has(z.name.trim()))
    .flatMap((z) => [
    ...new Set(
      z.surfaces.flatMap((s) => [surfaceExportName(z.name, s.name), ...s.windows.map((w) => surfaceExportName(z.name, w.name))]),
    ),
  ]);
  for (const d of duplicates(exported)) {
    err("Zones", `Exported surface name "${d}" is not unique; rename the zone or surface.`);
  }

  for (const d of duplicates(p.systems.map((s) => s.name))) err("Systems", `Duplicate system name "${d}".`);
  const zoneNames = new Set(p.zones.map((z) => z.name.trim()));
  const assigned = new Map<string, string>();
  for (const s of p.systems) {
    const where = `System "${s.name}"`;
    if (!s.name.trim()) err("Systems", "A system has no name.");
    // The engine expands zone-group names wherever zone names are accepted.
    if (zoneNames.has(s.name.trim())) err(where, "Has the same name as a zone; rename one of them.");
    if (s.zoneIds.length === 0) warn(where, "Has no zones and is skipped.");
    for (const id of s.zoneIds) {
      const other = assigned.get(id);
      const zone = p.zones.find((z) => z.id === id);
      if (other && zone) err(where, `Zone "${zone.name}" is also in system "${other}".`);
      assigned.set(id, s.name);
    }
  }
  if (p.systems.some((s) => s.zoneIds.length > 0)) {
    const loose = p.zones.filter((z) => z.conditioned && !assigned.has(z.id));
    if (loose.length > 0) {
      warn(
        "Systems",
        `${loose.length} conditioned zone(s) aren't in a system and are left out of system and plant loads: ${loose
          .map((z) => z.name)
          .join(", ")}.`,
      );
    }
  }

  return issues;
}

type Report = (where: string, message: string) => void;

function validateDesign(p: Project, err: Report, warn: Report): void {
  const d = p.info.design;
  const hasWeather = p.info.weatherFile.trim() !== "";
  const where = "Design conditions";
  if (!(d.latitude >= -90 && d.latitude <= 90)) err(where, "Latitude must be between −90° and 90°.");
  if (!(d.longitude >= -180 && d.longitude <= 180)) err(where, "Longitude must be between −180° and 180°.");
  if (d.coolingMcwb > d.coolingDb) err(where, "The cooling wet-bulb is higher than the dry-bulb.");
  if (d.heatingDb >= d.coolingDb) warn(where, "The heating design temperature isn't below the cooling design temperature.");
  if (d.monthly === "weather" && !hasWeather) {
    warn(where, "No weather file to shift the other months from, so only the peak cooling month is calculated.");
  }
  if (d.monthly === "custom") {
    d.customMonths.forEach((m, i) => {
      if (m.wetBulb > m.dryBulb) err(where, `Custom month ${i + 1}: wet-bulb is higher than dry-bulb.`);
    });
  }
  const groundSurfaces = p.zones.some((z) => z.surfaces.some((s) => s.boundary === "ground"));
  if (groundSurfaces && p.info.groundTemps === "weather" && !hasWeather) {
    warn(
      "Project",
      "Ground-contact surfaces use weather-file ground temperatures, but no weather file is set; the engine falls back to a generic ground model. Enter custom monthly ground temperatures instead.",
    );
  }
}
