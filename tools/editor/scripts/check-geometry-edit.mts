// Checks of the geometry editing rules (src/lib/geometry-edit.ts). Run: npm run check:geometry

import assert from "node:assert/strict";
import { buildCorners, planCornerMove, planFaceMove, applyToSurfaces, applyToModel, planarityError, cornerKey, unitNormal } from "../src/lib/geometry-edit.ts";

// A 10 x 5 x 3 m box: south wall (y=0) with a window, east wall, roof; plus an uncertain coordinate.
const v = (x, y, z) => ({ x, y, z });
const model = {
  surfaces: [
    { name: "South", type: "wall", vertices: [v(0,0,3), v(0,0,0), v(10,0,0), v(10,0,3)] },
    { name: "East", type: "wall", vertices: [v(10,0,3), v(10,0,0), v(10,5,0), v(10,5,3)] },
    { name: "Roof", type: "roof", vertices: [v(0,0,3), v(10,0,3), v(10,5,3), v({ "!uncertain": { value: 0, min: -1, max: 1 } }.x ?? 0, 5, 3)] },
    { name: "Win", type: "window", parent_surface: "South", vertices: [v(2,0,2), v(2,0,1), v(4,0,1), v(4,0,2)] },
  ],
  zones: [{ name: "Z" }],
};
model.surfaces[2].vertices[3].x = { "!uncertain": { value: 0, min: -1, max: 1 } };
const surf = model.surfaces.map((s, index) => ({
  name: s.name, kind: s.type, zone: "Z", construction: null, boundary: "outdoor", source: "surfaces", index,
  parent: s.parent_surface ?? null,
  vertices: s.vertices.map((p) => [typeof p.x === "number" ? p.x : p.x["!uncertain"].value, p.y, p.z]),
}));
const corners = buildCorners(surf);
// Corner (10,0,3) is shared by South, East and Roof
assert.equal(corners.get(cornerKey([10, 0, 3])).refs.length, 3);
// South wall normal points -Y (outward)
assert.deepEqual(unitNormal(surf[0].vertices).map((x) => Math.round(x)), [0, -1, 0]);

// Push the south wall out 1 m: its corners, the shared corners in East and Roof, and the window move to y = -1
const face = planFaceMove(surf, corners, 0, 1);
const after = applyToSurfaces(surf, face);
assert.ok(after[0].vertices.every((p) => Math.abs(p[1] + 1) < 1e-9), "south wall at y=-1");
assert.deepEqual(after[1].vertices[0], [10, -1, 3], "east wall stretched");
assert.deepEqual(after[1].vertices[2], [10, 5, 0], "east wall far edge unchanged");
assert.ok(after[3].vertices.every((p) => Math.abs(p[1] + 1) < 1e-9), "window moved with its wall");
assert.equal(planarityError(after[1].vertices), 0, "east wall still flat");

// Move one corner up 0.5 m: every copy moves; the East wall is no longer flat
const lift = planCornerMove(corners.get(cornerKey([10, 0, 3])), [10, 0, 3.5]);
assert.equal(lift.size, 3);
const lifted = applyToSurfaces(surf, lift);
assert.ok(planarityError(lifted[1].vertices) === 0, "a quad with one corner raised in its own plane stays flat");
assert.ok(planarityError(lifted[2].vertices) > 0.01, "roof is warped");

// Write back: only edited vertices change; the uncertain coordinate keeps its wrapper; values are rounded
const m2 = applyToModel(model, surf, planCornerMove(corners.get(cornerKey([0, 5, 3])), [0.123456789, 5, 3]));
assert.deepEqual(m2.surfaces[2].vertices[3].x, { "!uncertain": { value: 0.1235, min: -1, max: 1 } });
assert.equal(m2.surfaces[0], model.surfaces[0], "untouched surfaces are the same objects");
assert.equal(m2.zones, model.zones);
assert.equal(model.surfaces[2].vertices[3].x["!uncertain"].value, 0, "the input model is not mutated");
console.log("all geometry-edit checks passed");

// Two zones side by side under flat roofs, with an interzone wall and its twin
{
  const S = (name, kind, verts, extra = {}) => ({ name, kind, zone: "Z", construction: null, boundary: "outdoor", source: "surfaces", index: 0, parent: null, vertices: verts, ...extra });
  const surfs = [
    S("RoofA", "roof", [[0,0,3],[5,0,3],[5,5,3],[0,5,3]]),
    S("RoofB", "roof", [[5,0,3],[10,0,3],[10,5,3],[5,5,3]]),
    S("WallAB", "wall", [[5,0,3],[5,0,0],[5,5,0],[5,5,3]]),
    S("WallBA", "wall", [[5,5,3],[5,5,0],[5,0,0],[5,0,3]]),
    S("SouthA", "wall", [[0,0,3],[0,0,0],[5,0,0],[5,0,3]]),
  ].map((s, i) => ({ ...s, index: i }));
  const c = buildCorners(surfs);
  const up = applyToSurfaces(surfs, planFaceMove(surfs, c, 0, 1));
  assert.ok(up[0].vertices.every((p) => p[2] === 4), "roof A raised");
  assert.deepEqual(up[1].vertices, surfs[1].vertices, "coplanar roof B stays");
  assert.deepEqual(up[2].vertices[0], [5, 0, 4], "interzone wall gets taller");
  assert.deepEqual(up[3].vertices[3], [5, 0, 4], "its twin too");
  assert.deepEqual(up[4].vertices[3], [5, 0, 4], "south wall of A taller");
  // Pushing the interzone wall moves its twin with it
  const east = applyToSurfaces(surfs, planFaceMove(surfs, c, 2, 1));
  assert.ok(east[3].vertices.every((p) => p[0] === 6), "twin moved with the interzone wall");
  assert.ok(east[0].vertices.some((p) => p[0] === 6), "roof A stretched");
  console.log("coplanar and twin checks passed");
}
