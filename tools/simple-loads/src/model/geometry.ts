import type { Surface, Zone } from "./types";
import { newId } from "./ids";

export const CARDINAL_WALLS = [
  { label: "North", azimuth: 0 },
  { label: "East", azimuth: 90 },
  { label: "South", azimuth: 180 },
  { label: "West", azimuth: 270 },
] as const;

/** Plan dimensions of the rectangular box implied by area and aspect ratio. */
export function boxDimensions(zone: Pick<Zone, "floorArea" | "aspectRatio">) {
  const ar = zone.aspectRatio > 0 ? zone.aspectRatio : 1;
  const area = Math.max(zone.floorArea, 0);
  return { length: Math.sqrt(area * ar), depth: Math.sqrt(area / ar) };
}

/**
 * Area a surface would have on the default rectangular box. North/south walls
 * span the east–west length; east/west walls span the north–south depth.
 * Returns null for walls that don't face a cardinal direction.
 */
export function autoArea(zone: Zone, surface: Pick<Surface, "type" | "azimuth">): number | null {
  if (surface.type !== "wall") return zone.floorArea;
  const { length, depth } = boxDimensions(zone);
  const az = ((surface.azimuth % 360) + 360) % 360;
  if (az === 0 || az === 180) return length * zone.ceilingHeight;
  if (az === 90 || az === 270) return depth * zone.ceilingHeight;
  return null;
}

export function defaultSurfaces(zone: Zone): Surface[] {
  const walls: Surface[] = CARDINAL_WALLS.map((w) => ({
    id: newId(),
    name: `${w.label} Wall`,
    type: "wall",
    azimuth: w.azimuth,
    area: 0,
    boundary: "outdoor",
    constructionId: "",
    auto: true,
    windows: [],
  }));
  const roof: Surface = {
    id: newId(),
    name: "Roof",
    type: "roof",
    azimuth: 0,
    area: 0,
    boundary: "outdoor",
    constructionId: "",
    auto: true,
    windows: [],
  };
  const floor: Surface = {
    id: newId(),
    name: "Floor",
    type: "floor",
    azimuth: 0,
    area: 0,
    boundary: "ground",
    constructionId: "",
    auto: true,
    windows: [],
  };
  return refreshAutoAreas({ ...zone, surfaces: [...walls, roof, floor] }).surfaces;
}

/**
 * Recompute areas for surfaces still flagged as auto after zone dimensions
 * change. Hosted windows scale with their surface so the glazing ratio holds.
 */
export function refreshAutoAreas(zone: Zone): Zone {
  return {
    ...zone,
    surfaces: zone.surfaces.map((s) => {
      if (!s.auto) return s;
      const a = autoArea(zone, s);
      if (a === null) return { ...s, auto: false };
      if (a === s.area) return s;
      const scale = s.area > 0 ? a / s.area : 1;
      return { ...s, area: a, windows: s.windows.map((w) => ({ ...w, area: w.area * scale })) };
    }),
  };
}

export function exteriorWallArea(zone: Zone): number {
  return zone.surfaces
    .filter((s) => s.type === "wall" && s.boundary === "outdoor")
    .reduce((sum, s) => sum + s.area, 0);
}

export function windowArea(zone: Zone): number {
  return zone.surfaces.reduce(
    (sum, s) => sum + s.windows.reduce((ws, w) => ws + w.area, 0),
    0,
  );
}

/** Window-to-wall ratio over exterior walls only (skylights excluded). */
export function windowToWallRatio(zone: Zone): number {
  const walls = zone.surfaces.filter((s) => s.type === "wall" && s.boundary === "outdoor");
  const wallArea = walls.reduce((sum, s) => sum + s.area, 0);
  const glazing = walls.reduce((sum, s) => sum + s.windows.reduce((ws, w) => ws + w.area, 0), 0);
  return wallArea > 0 ? glazing / wallArea : 0;
}

/** Replace windows on every exterior wall with one window sized to the given WWR. */
export function applyWwr(zone: Zone, wwr: number): Zone {
  return {
    ...zone,
    surfaces: zone.surfaces.map((s) => {
      if (s.type !== "wall" || s.boundary !== "outdoor") return s;
      if (wwr <= 0) return { ...s, windows: [] };
      return {
        ...s,
        windows: [{ id: newId(), name: `${s.name} Window`, area: s.area * wwr, constructionId: "" }],
      };
    }),
  };
}
