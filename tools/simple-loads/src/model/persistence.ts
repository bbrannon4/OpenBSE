import type { Construction, DesignInputs, Project } from "./types";
import { defaultProject, noDiversity } from "./defaults";

export const PROJECT_EXTENSION = ".sload.json";
const STORAGE_KEY = "openbse-simple-loads:project";

export function serializeProject(p: Project): string {
  return JSON.stringify({ format: "openbse-simple-loads", ...p }, null, 2);
}

/** Keep only the fields Simple Loads still uses (older files carried mass/absorptance/VT). */
function cleanConstruction(c: Construction): Construction {
  if (c.category === "window") return { id: c.id, name: c.name, category: c.category, uFactor: c.uFactor, shgc: c.shgc };
  return { id: c.id, name: c.name, category: c.category, uFactor: c.uFactor };
}

/** Parse a native project file, filling any missing top-level sections from defaults. */
export function parseProject(text: string): Project {
  const raw = JSON.parse(text) as Partial<Project> & { format?: string };
  if (raw.format !== "openbse-simple-loads" || raw.version !== 1) {
    throw new Error("Not an OpenBSE Simple Loads project file (version 1).");
  }
  const base = defaultProject();
  const zones = raw.zones ?? [];
  const zoneIds = new Set(zones.map((z) => z.id));
  const info = { ...base.info, ...raw.info };
  if (!Array.isArray(info.customGroundTemps) || info.customGroundTemps.length !== 12) {
    info.customGroundTemps = base.info.customGroundTemps;
  }
  info.design = { ...base.info.design, ...(raw.info?.design as Partial<DesignInputs> | undefined) };
  if (!Array.isArray(info.design.customMonths) || info.design.customMonths.length !== 12) {
    info.design.customMonths = base.info.design.customMonths;
  }
  return {
    version: 1,
    info,
    schedules: raw.schedules ?? base.schedules,
    templates: (raw.templates ?? base.templates).map((t) => ({ ...t, oaAch: t.oaAch ?? 0 })),
    constructions: (raw.constructions ?? base.constructions).map(cleanConstruction),
    defaultConstructions: { ...base.defaultConstructions, ...raw.defaultConstructions },
    zones,
    systems: (raw.systems ?? []).map((s) => ({
      ...s,
      zoneIds: s.zoneIds.filter((id) => zoneIds.has(id)),
      diversity: { ...noDiversity(), ...s.diversity },
    })),
  };
}

export function loadAutosave(): Project | null {
  try {
    const text = localStorage.getItem(STORAGE_KEY);
    return text ? parseProject(text) : null;
  } catch {
    return null;
  }
}

export function saveAutosave(p: Project): void {
  try {
    localStorage.setItem(STORAGE_KEY, serializeProject(p));
  } catch {
    // Storage full or unavailable; autosave is best-effort.
  }
}

export function downloadText(fileName: string, text: string, mime: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: mime }));
  const a = document.createElement("a");
  a.href = url;
  a.download = fileName;
  a.click();
  URL.revokeObjectURL(url);
}

export function projectFileName(p: Project): string {
  const base = (p.info.name || "project").trim().replace(/[^\w.-]+/g, "_");
  return `${base}${PROJECT_EXTENSION}`;
}
