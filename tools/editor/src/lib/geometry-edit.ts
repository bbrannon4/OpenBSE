/**
 * Editing surface geometry: moving vertices and pushing or pulling faces.
 *
 * Surfaces in the model each list their own vertices, so a corner shared by a
 * wall, the roof and the next wall is written three times. An edit moves every
 * copy of a corner together, which keeps the surfaces joined: dragging a wall
 * outwards stretches the roof, floor and side walls with it, and an interzone
 * wall's mirrored twin moves with it. Windows and doors move with their parent
 * surface when it is pushed or pulled.
 *
 * Pure functions with type-only imports, so they can be checked without a browser.
 */
import type { Model } from "./yaml-doc";
import type { ModelSurface, V3 } from "./geometry";

/** Vertices closer than this are the same corner [m]. */
export const WELD_TOLERANCE = 0.001;
/** Coordinates are written rounded to this [m], so the YAML has no float noise. */
const WRITE_STEP = 0.0001;
/** A surface whose vertices are further than this from its plane is not flat [m]. */
export const PLANAR_TOLERANCE = 0.01;

/** One vertex of one surface: its place in the model and in the drawn list. */
export interface VertexRef {
  /** Index into the drawn surfaces list. */
  surface: number;
  /** Index into that surface's vertices. */
  vertex: number;
}

/** A corner: one position, and every surface vertex at it. */
export interface Corner {
  key: string;
  position: V3;
  refs: VertexRef[];
}

/** A planned edit: each listed vertex goes to a new position. */
export type VertexMoves = Map<string, V3>;

/** The map key of one surface vertex in a `VertexMoves`. */
export function refKey(r: VertexRef): string {
  return `${r.surface}:${r.vertex}`;
}

/** The corner a position belongs to, rounded to the weld tolerance. */
export function cornerKey(p: V3): string {
  const q = (v: number) => Math.round(v / WELD_TOLERANCE);
  return `${q(p[0])},${q(p[1])},${q(p[2])}`;
}

/** Group every surface vertex into corners. */
export function buildCorners(surfaces: ModelSurface[]): Map<string, Corner> {
  const corners = new Map<string, Corner>();
  surfaces.forEach((s, si) =>
    s.vertices.forEach((p, vi) => {
      const key = cornerKey(p);
      let c = corners.get(key);
      if (!c) {
        c = { key, position: p, refs: [] };
        corners.set(key, c);
      }
      c.refs.push({ surface: si, vertex: vi });
    })
  );
  return corners;
}

const add = (a: V3, b: V3): V3 => [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
const sub = (a: V3, b: V3): V3 => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
const scale = (a: V3, k: number): V3 => [a[0] * k, a[1] * k, a[2] * k];
const dot = (a: V3, b: V3): number => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

/** Newell's method: the polygon normal, its length twice the area. */
export function newell(verts: V3[]): V3 {
  let x = 0;
  let y = 0;
  let z = 0;
  for (let i = 0; i < verts.length; i++) {
    const a = verts[i];
    const b = verts[(i + 1) % verts.length];
    x += (a[1] - b[1]) * (a[2] + b[2]);
    y += (a[2] - b[2]) * (a[0] + b[0]);
    z += (a[0] - b[0]) * (a[1] + b[1]);
  }
  return [x, y, z];
}

/** The unit outward normal (counter-clockwise seen from outside), or null for a degenerate polygon. */
export function unitNormal(verts: V3[]): V3 | null {
  const n = newell(verts);
  const len = Math.hypot(...n);
  return len > 1e-12 ? scale(n, 1 / len) : null;
}

export function centroid(verts: V3[]): V3 {
  return scale(verts.reduce(add, [0, 0, 0] as V3), 1 / verts.length);
}

/** The largest distance of a vertex from the surface's best-fit plane [m]. */
export function planarityError(verts: V3[]): number {
  const n = unitNormal(verts);
  if (!n || verts.length <= 3) return 0;
  const c = centroid(verts);
  return Math.max(...verts.map((p) => Math.abs(dot(sub(p, c), n))));
}

/** Move one corner, and every surface vertex at it, to `to`. */
export function planCornerMove(corner: Corner, to: V3): VertexMoves {
  const moves: VertexMoves = new Map();
  for (const r of corner.refs) moves.set(refKey(r), to);
  return moves;
}

/** Normals this close to parallel (|cos|) count as parallel. */
const PARALLEL = 0.999;

/**
 * Push or pull a surface by `offset` metres along its outward normal, as push/pull
 * tools in CAD do. Its corners move, and so do the surfaces that meet it at an
 * angle, which stretch to follow: push a wall out and the roof, floor and side
 * walls grow. Neighbours in the same plane stay where they are (raising one
 * zone's roof leaves the next zone's roof alone and makes the wall between them
 * taller), except the mirrored twin of an interzone surface, which is the same
 * wall and moves with it. Windows and doors on the surface move with it.
 */
export function planFaceMove(surfaces: ModelSurface[], corners: Map<string, Corner>, index: number, offset: number): VertexMoves {
  const face = surfaces[index];
  const n = unitNormal(face.vertices);
  const moves: VertexMoves = new Map();
  if (!n || offset === 0) return moves;
  const d = scale(n, offset);
  const faceCorners = new Set(face.vertices.map(cornerKey));
  const follows = new Map<number, boolean>();
  const doesFollow = (si: number): boolean => {
    let f = follows.get(si);
    if (f === undefined) {
      const other = surfaces[si];
      const n2 = unitNormal(other.vertices);
      const parallel = !!n2 && Math.abs(dot(n, n2)) > PARALLEL;
      const twin = other.vertices.every((p) => faceCorners.has(cornerKey(p)));
      f = si === index || !parallel || twin;
      follows.set(si, f);
    }
    return f;
  };
  for (const p of face.vertices) {
    const corner = corners.get(cornerKey(p));
    if (!corner) continue;
    for (const r of corner.refs) {
      if (doesFollow(r.surface)) moves.set(refKey(r), add(surfaces[r.surface].vertices[r.vertex], d));
    }
  }
  surfaces.forEach((s, si) => {
    if (s.parent !== face.name || s.source !== face.source) return;
    s.vertices.forEach((p, vi) => moves.set(refKey({ surface: si, vertex: vi }), add(p, d)));
  });
  return moves;
}

/** The drawn surfaces with the moves applied, for previewing an edit while dragging. */
export function applyToSurfaces(surfaces: ModelSurface[], moves: VertexMoves): ModelSurface[] {
  if (moves.size === 0) return surfaces;
  return surfaces.map((s, si) => {
    let changed = false;
    const vertices = s.vertices.map((p, vi) => {
      const to = moves.get(refKey({ surface: si, vertex: vi }));
      if (!to) return p;
      changed = true;
      return to;
    });
    return changed ? { ...s, vertices } : s;
  });
}

const UNCERTAIN = "!uncertain";

/** A coordinate written back: a plain number, or an uncertain value with a new base value. */
function writeCoordinate(old: unknown, value: number): unknown {
  const v = Math.round(value / WRITE_STEP) * WRITE_STEP;
  const clean = Number(v.toFixed(4));
  if (old && typeof old === "object" && UNCERTAIN in (old as Record<string, unknown>)) {
    const spec = (old as Record<string, Record<string, unknown>>)[UNCERTAIN];
    return { [UNCERTAIN]: { ...spec, value: clean } };
  }
  return clean;
}

/**
 * The model with the moves written into `surfaces` and `shading_surfaces`. Only
 * the edited vertices change; every other field and surface is left as it was.
 */
export function applyToModel(model: Model, surfaces: ModelSurface[], moves: VertexMoves): Model {
  const lists: Record<string, Record<string, unknown>[] | null> = { surfaces: null, shading_surfaces: null };
  moves.forEach((to, key) => {
    const [si, vi] = key.split(":").map(Number);
    const s = surfaces[si];
    let list = lists[s.source];
    if (!list) {
      list = [...((model[s.source] as Record<string, unknown>[]) ?? [])];
      lists[s.source] = list;
    }
    const raw = { ...list[s.index] };
    const verts = [...(raw.vertices as Record<string, unknown>[])];
    const old = verts[vi] ?? {};
    verts[vi] = { ...old, x: writeCoordinate(old.x, to[0]), y: writeCoordinate(old.y, to[1]), z: writeCoordinate(old.z, to[2]) };
    raw.vertices = verts;
    list[s.index] = raw;
  });
  const next: Model = { ...model };
  for (const [key, list] of Object.entries(lists)) if (list) next[key] = list;
  return next;
}
