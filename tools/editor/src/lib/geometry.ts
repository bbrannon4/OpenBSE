import * as THREE from "three";
import { newellNormal } from "./comfort";
import type { Model } from "./yaml-doc";

export type V3 = [number, number, number];

export type SurfaceKind = "wall" | "floor" | "roof" | "ceiling" | "window" | "door" | "shading";

export interface ModelSurface {
  name: string;
  kind: SurfaceKind;
  zone: string | null;
  construction: string | null;
  /** "outdoor", "ground", "adiabatic" or "zone: <name>"; null for shading. */
  boundary: string | null;
  vertices: V3[];
  /** The model list the surface is in. */
  source: "surfaces" | "shading_surfaces";
  /** Its index in that list, for writing edits back. */
  index: number;
  /** The surface a window or door sits in. */
  parent: string | null;
}

export interface ModelGeometry {
  surfaces: ModelSurface[];
  /** Surfaces given by area, azimuth and tilt only: they have no shape to draw. */
  undrawn: string[];
}

function toV3(p: unknown): V3 | null {
  if (!p || typeof p !== "object") return null;
  const { x, y, z } = p as Record<string, unknown>;
  return typeof x === "number" && typeof y === "number" && typeof z === "number" ? [x, y, z] : null;
}

function vertices(raw: unknown): V3[] | null {
  if (!Array.isArray(raw) || raw.length < 3) return null;
  const out = raw.map(toV3);
  return out.every((v): v is V3 => v !== null) ? out : null;
}

function boundaryText(b: unknown): string {
  if (b && typeof b === "object" && typeof (b as { zone?: unknown }).zone === "string") {
    return `zone: ${(b as { zone: string }).zone}`;
  }
  return typeof b === "string" ? b : "outdoor";
}

/** The model's drawable surfaces, read from the YAML (coordinates are absolute: X east, Y north, Z up). */
export function modelGeometry(model: Model): ModelGeometry {
  const surfaces: ModelSurface[] = [];
  const undrawn: string[] = [];
  const list = (key: string) => (Array.isArray(model[key]) ? (model[key] as Record<string, unknown>[]) : []);

  list("surfaces").forEach((s, index) => {
    const name = typeof s.name === "string" ? s.name : "(unnamed)";
    const verts = vertices(s.vertices);
    if (!verts) {
      undrawn.push(name);
      return;
    }
    const type = typeof s.type === "string" ? s.type : "wall";
    // A wall with a parent surface is a door
    const kind = (type === "wall" && typeof s.parent_surface === "string" ? "door" : type) as SurfaceKind;
    surfaces.push({
      name,
      kind,
      zone: typeof s.zone === "string" ? s.zone : null,
      construction: typeof s.construction === "string" ? s.construction : null,
      boundary: boundaryText(s.boundary),
      vertices: verts,
      source: "surfaces",
      index,
      parent: typeof s.parent_surface === "string" ? s.parent_surface : null,
    });
  });
  list("shading_surfaces").forEach((s, index) => {
    const name = typeof s.name === "string" ? s.name : "(unnamed)";
    const verts = vertices(s.vertices);
    if (!verts) {
      undrawn.push(name);
      return;
    }
    surfaces.push({
      name,
      kind: "shading",
      zone: null,
      construction: null,
      boundary: null,
      vertices: verts,
      source: "shading_surfaces",
      index,
      parent: null,
    });
  });
  return { surfaces, undrawn };
}

/** Triangles of a planar polygon, as flat xyz triples. */
export function triangulate(verts: V3[]): number[] {
  const n = new THREE.Vector3(...newellNormal(verts)).normalize();
  const origin = new THREE.Vector3(...verts[0]);
  const u = new THREE.Vector3(...verts[1]).sub(origin).normalize();
  const v = new THREE.Vector3().crossVectors(n, u).normalize();
  const contour = verts.map((p) => {
    const d = new THREE.Vector3(...p).sub(origin);
    return new THREE.Vector2(d.dot(u), d.dot(v));
  });
  const out: number[] = [];
  for (const [a, b, c] of THREE.ShapeUtils.triangulateShape(contour, [])) {
    out.push(...verts[a], ...verts[b], ...verts[c]);
  }
  return out;
}

/** Polygon area from its Newell normal [m²]. */
export function polygonArea(verts: V3[]): number {
  const [x, y, z] = newellNormal(verts);
  return Math.hypot(x, y, z) / 2;
}
