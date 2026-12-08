import type { Surface, ThermalTemplate, UnitSystem, Zone } from "./types";
import { newId, uniqueName } from "./ids";
import { makeZone } from "./defaults";
import { fromDisplay } from "./units";

export interface ParsedZoneRow {
  name: string;
  floorArea: number;
  ceilingHeight: number;
  templateId: string;
  aspectRatio: number;
}

export interface ZoneTableParse {
  rows: ParsedZoneRow[];
  errors: string[];
}

/**
 * Parse zones pasted from a spreadsheet: one per line, tab- or comma-separated
 * columns `name, floor area, ceiling height, [template], [aspect ratio]` in
 * display units. A header row (non-numeric area) is skipped.
 */
export function parseZoneTable(
  text: string,
  units: UnitSystem,
  templates: ThermalTemplate[],
  fallbackTemplateId: string,
): ZoneTableParse {
  const rows: ParsedZoneRow[] = [];
  const errors: string[] = [];
  const byName = new Map(templates.map((t) => [t.name.trim().toLowerCase(), t.id]));
  const lines = text.split(/\r?\n/).filter((l) => l.trim() !== "");

  lines.forEach((line, i) => {
    const cols = (line.includes("\t") ? line.split("\t") : line.split(",")).map((c) => c.trim());
    const [name, areaText, heightText, templateName, aspectText] = cols;
    const area = Number(areaText?.replace(/,/g, ""));
    const height = Number(heightText);
    if (i === 0 && !Number.isFinite(area)) return;
    const where = `Line ${i + 1}`;
    if (!name) return void errors.push(`${where}: missing zone name.`);
    if (!Number.isFinite(area) || area <= 0) return void errors.push(`${where}: invalid floor area "${areaText ?? ""}".`);
    if (!Number.isFinite(height) || height <= 0) return void errors.push(`${where}: invalid ceiling height "${heightText ?? ""}".`);

    let templateId = fallbackTemplateId;
    if (templateName) {
      const id = byName.get(templateName.toLowerCase());
      if (id) templateId = id;
      else errors.push(`${where}: unknown template "${templateName}", using the default.`);
    }
    const aspect = aspectText ? Number(aspectText) : 1.5;
    rows.push({
      name,
      floorArea: fromDisplay("area", area, units),
      ceilingHeight: fromDisplay("length", height, units),
      templateId,
      aspectRatio: Number.isFinite(aspect) && aspect > 0 ? aspect : 1.5,
    });
  });
  return { rows, errors };
}

export function zonesFromRows(rows: ParsedZoneRow[], existingNames: string[]): Zone[] {
  const names = [...existingNames];
  return rows.map((r) => {
    const name = uniqueName(r.name, names);
    names.push(name);
    return makeZone(name, r.templateId, r.floorArea, r.ceilingHeight, r.aspectRatio);
  });
}

function cloneSurface(s: Surface): Surface {
  return { ...s, id: newId(), windows: s.windows.map((w) => ({ ...w, id: newId() })) };
}

export function duplicateZone(zone: Zone, existingNames: string[]): Zone {
  return {
    ...structuredClone(zone),
    id: newId(),
    name: uniqueName(`${zone.name} copy`, existingNames),
    surfaces: zone.surfaces.map(cloneSurface),
  };
}
