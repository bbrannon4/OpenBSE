import type {
  Construction,
  ConstructionCategory,
  OpaqueConstruction,
  Project,
  Surface,
  SurfaceType,
  WindowConstruction,
  Zone,
} from "./types";

/** Interior ceilings share the floor/ceiling assembly list. */
export function categoryFor(type: SurfaceType): Exclude<ConstructionCategory, "window"> {
  if (type === "ceiling") return "floor";
  return type;
}

export function findConstruction(p: Project, id: string): Construction | undefined {
  return p.constructions.find((c) => c.id === id);
}

export type ConstructionSource = "surface" | "zone" | "building";

export function resolveSurfaceConstruction(
  p: Project,
  zone: Zone,
  surface: Surface,
): { construction: OpaqueConstruction | undefined; source: ConstructionSource } {
  const cat = categoryFor(surface.type);
  const pick = (id: string | undefined) => {
    const c = id ? findConstruction(p, id) : undefined;
    return c && c.category !== "window" ? c : undefined;
  };
  const fromSurface = pick(surface.constructionId);
  if (fromSurface) return { construction: fromSurface, source: "surface" };
  const fromZone = pick(zone.constructions[cat]);
  if (fromZone) return { construction: fromZone, source: "zone" };
  return { construction: pick(p.defaultConstructions[cat]), source: "building" };
}

export function resolveWindowConstruction(
  p: Project,
  zone: Zone,
  constructionId: string,
): { construction: WindowConstruction | undefined; source: ConstructionSource } {
  const pick = (id: string | undefined) => {
    const c = id ? findConstruction(p, id) : undefined;
    return c && c.category === "window" ? c : undefined;
  };
  const fromWindow = pick(constructionId);
  if (fromWindow) return { construction: fromWindow, source: "surface" };
  const fromZone = pick(zone.constructions.window);
  if (fromZone) return { construction: fromZone, source: "zone" };
  return { construction: pick(p.defaultConstructions.window), source: "building" };
}

// Standard air-film resistances (ASHRAE 90.1 Appendix A), h·ft²·°F/Btu.
const FILM_R_IP: Record<OpaqueConstruction["category"], number> = {
  wall: 0.17 + 0.68,
  roof: 0.17 + 0.61,
  floor: 0.17 + 0.92,
};
const R_IP_TO_SI = 1 / 5.678263;
const MIN_LAYER_R_SI = 0.01;

/**
 * OpenBSE simple constructions take a surface-to-surface U-factor and add
 * air films itself, so the films included in the assembly U are removed.
 */
export function surfaceToSurfaceU(c: OpaqueConstruction): { u: number; clamped: boolean } {
  const rAssembly = 1 / c.uFactor;
  const rFilms = FILM_R_IP[c.category] * R_IP_TO_SI;
  const rLayer = rAssembly - rFilms;
  if (rLayer < MIN_LAYER_R_SI) return { u: 1 / MIN_LAYER_R_SI, clamped: true };
  return { u: 1 / rLayer, clamped: false };
}

export const MASS_PROPERTIES: Record<OpaqueConstruction["category"], { capacity: number }> = {
  // Representative thermal mass per category, since Simple Loads only asks for U.
  wall: { capacity: 80_000 },
  roof: { capacity: 10_000 },
  floor: { capacity: 250_000 },
};
export const SOLAR_ABSORPTANCE = 0.7;
