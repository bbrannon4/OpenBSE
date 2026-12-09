import { useChartTheme } from "../lib/chart-theme";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Canvas, useThree, type ThreeEvent } from "@react-three/fiber";
import { OrbitControls, PerspectiveCamera, TransformControls } from "@react-three/drei";
import * as THREE from "three";
import { modelGeometry, polygonArea, triangulate, type ModelSurface, type SurfaceKind, type V3 } from "../lib/geometry";
import {
  PLANAR_TOLERANCE,
  applyToModel,
  applyToSurfaces,
  buildCorners,
  centroid,
  cornerKey,
  planCornerMove,
  planFaceMove,
  planarityError,
  unitNormal,
  type Corner,
  type VertexMoves,
} from "../lib/geometry-edit";
import type { Model } from "../lib/yaml-doc";
import type { UnitSystem } from "../lib/units";
import { CompassUpdater } from "./ComfortView";

type ColorBy = "type" | "zone" | "boundary";
/** View only, move corners, or push and pull whole surfaces. */
type EditMode = "view" | "vertex" | "face";

const KIND_GROUPS: { key: string; label: string; kinds: SurfaceKind[] }[] = [
  { key: "walls", label: "Walls", kinds: ["wall"] },
  { key: "roofs", label: "Roofs & ceilings", kinds: ["roof", "ceiling"] },
  { key: "floors", label: "Floors", kinds: ["floor"] },
  { key: "openings", label: "Windows & doors", kinds: ["window", "door"] },
  { key: "shading", label: "Shading", kinds: ["shading"] },
];

const KIND_COLORS: Record<SurfaceKind, string> = {
  wall: "#9aa5ce",
  roof: "#e0af68",
  ceiling: "#c9a46b",
  floor: "#6b739c",
  window: "#7dcfff",
  door: "#ff9e64",
  shading: "#bb9af7",
};

const BOUNDARY_COLORS: Record<string, string> = {
  outdoor: "#9aa5ce",
  ground: "#9ece6a",
  adiabatic: "#565f89",
  zone: "#bb9af7",
  shading: "#414868",
};

const ZONE_COLORS = ["#7aa2f7", "#9ece6a", "#f7768e", "#e0af68", "#7dcfff", "#bb9af7", "#ff9e64", "#73daca", "#c0caf5", "#2ac3de"];

const KIND_LABEL: Record<SurfaceKind, string> = {
  wall: "Wall",
  roof: "Roof",
  ceiling: "Ceiling",
  floor: "Floor",
  window: "Window",
  door: "Door",
  shading: "Shading surface",
};

/** Lengths are stored in metres and shown in the chosen unit system. */
const FT = 0.3048;
const IN = 0.0254;
const LENGTH = {
  SI: { unit: "m", perMetre: 1, area: "m²", areaPerM2: 1 },
  IP: { unit: "ft", perMetre: 1 / FT, area: "ft²", areaPerM2: 1 / (FT * FT) },
} as const;
/** Drag steps, in metres, with their labels; IP steps are whole inches and feet. */
const SNAP_STEPS: Record<UnitSystem, { m: number; label: string }[]> = {
  SI: [
    { m: 0, label: "Off" },
    { m: 0.01, label: "1 cm" },
    { m: 0.05, label: "5 cm" },
    { m: 0.1, label: "0.1 m" },
    { m: 0.5, label: "0.5 m" },
    { m: 1, label: "1 m" },
  ],
  IP: [
    { m: 0, label: "Off" },
    { m: IN, label: "1 in" },
    { m: 3 * IN, label: "3 in" },
    { m: 6 * IN, label: "6 in" },
    { m: FT, label: "1 ft" },
    { m: 5 * FT, label: "5 ft" },
  ],
};
const DEFAULT_SNAP: Record<UnitSystem, number> = { SI: 0.1, IP: FT };
const SELECTED = "#7aa2f7";

/** The parts of the model that geometry edits change, kept for undo. */
interface GeometrySnapshot {
  surfaces: unknown;
  shading_surfaces: unknown;
}

const surfaceKey = (s: ModelSurface) => `${s.source}:${s.index}`;
const snapTo = (v: number, step: number) => (step > 0 ? Math.round(v / step) * step : v);
const fmt = (v: number) => (Math.abs(v) < 5e-5 ? "0" : v.toFixed(3).replace(/\.?0+$/, ""));

interface GeometryViewProps {
  /** The model as edited: edits are written here. */
  model: Model;
  /** The same model with uncertain inputs at their base values, for drawing. */
  modelAtBase: Model;
  onModelChange: (model: Model) => void;
  units: UnitSystem;
}

/** Model › Geometry: a 3D view of the model's surfaces, with tools to move corners and push or pull surfaces. */
export function GeometryView({ model, modelAtBase, onModelChange, units }: GeometryViewProps) {
  const theme = useChartTheme();
  const geometry = useMemo(() => modelGeometry(modelAtBase), [modelAtBase]);
  const corners = useMemo(() => buildCorners(geometry.surfaces), [geometry]);
  const zones = useMemo(
    () => [...new Set(geometry.surfaces.map((s) => s.zone).filter((z): z is string => z !== null))],
    [geometry]
  );
  const [colorBy, setColorBy] = useState<ColorBy>("type");
  const [hidden, setHidden] = useState<Set<string>>(new Set());
  const [zoneFilter, setZoneFilter] = useState<string>("");
  const [mode, setMode] = useState<EditMode>("view");
  const [snapBy, setSnapBy] = useState(DEFAULT_SNAP);
  const snap = snapBy[units];
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [cornerSel, setCornerSel] = useState<string | null>(null);
  const [hoveredName, setHoveredName] = useState<string | null>(null);
  const [preview, setPreview] = useState<VertexMoves | null>(null);
  const [past, setPast] = useState<GeometrySnapshot[]>([]);
  const [future, setFuture] = useState<GeometrySnapshot[]>([]);
  const [fitKey, setFitKey] = useState(0);
  const dragEnded = useRef(0);
  const compass = useRef<HTMLDivElement>(null);
  const setBearing = useCallback((rad: number) => {
    if (compass.current) compass.current.style.transform = `rotate(${-rad}rad)`;
  }, []);

  const drawn = useMemo(() => (preview ? applyToSurfaces(geometry.surfaces, preview) : geometry.surfaces), [geometry, preview]);
  const hiddenKinds = useMemo(
    () => new Set(KIND_GROUPS.filter((g) => hidden.has(g.key)).flatMap((g) => g.kinds)),
    [hidden]
  );
  const isShown = useCallback(
    // Shading belongs to no zone and stays as context under a zone filter
    (s: ModelSurface) => !hiddenKinds.has(s.kind) && (!zoneFilter || s.zone === zoneFilter || s.kind === "shading"),
    [hiddenKinds, zoneFilter]
  );
  const shown = useMemo(() => drawn.filter(isShown), [drawn, isShown]);
  const selectedIndex = selectedKey ? geometry.surfaces.findIndex((s) => surfaceKey(s) === selectedKey) : -1;
  const selected = selectedIndex >= 0 ? drawn[selectedIndex] : null;
  const corner = cornerSel ? corners.get(cornerSel) ?? null : null;

  const modelRadius = useMemo(() => {
    const box = new THREE.Box3();
    for (const s of geometry.surfaces) for (const p of s.vertices) box.expandByPoint(new THREE.Vector3(...p));
    return box.isEmpty() ? 1 : Math.max(box.getSize(new THREE.Vector3()).length() / 2, 1);
  }, [geometry]);

  const warped = useMemo(
    () => geometry.surfaces.filter((s) => planarityError(s.vertices) > PLANAR_TOLERANCE),
    [geometry]
  );
  const fixedSizes = useMemo(() => fixedSizeNotes(model), [model]);

  // ----- Editing -----

  const snapshot = useCallback(
    (): GeometrySnapshot => ({ surfaces: model.surfaces, shading_surfaces: model.shading_surfaces }),
    [model]
  );
  const restore = useCallback(
    (snap: GeometrySnapshot) => {
      const next: Model = { ...model };
      for (const [k, v] of Object.entries(snap)) {
        if (v === undefined) delete next[k];
        else next[k] = v;
      }
      onModelChange(next);
    },
    [model, onModelChange]
  );
  const commit = useCallback(
    (moves: VertexMoves) => {
      setPreview(null);
      if (moves.size === 0) return;
      setPast((p) => [...p.slice(-99), snapshot()]);
      setFuture([]);
      onModelChange(applyToModel(model, geometry.surfaces, moves));
    },
    [geometry, model, onModelChange, snapshot]
  );
  const undo = useCallback(() => {
    if (past.length === 0) return;
    setFuture((f) => [snapshot(), ...f]);
    setPast((p) => p.slice(0, -1));
    restore(past[past.length - 1]);
    setCornerSel(null);
  }, [past, restore, snapshot]);
  const redo = useCallback(() => {
    if (future.length === 0) return;
    setPast((p) => [...p, snapshot()]);
    setFuture((f) => f.slice(1));
    restore(future[0]);
    setCornerSel(null);
  }, [future, restore, snapshot]);

  const moveCorner = useCallback(
    (c: Corner, to: V3) => {
      commit(planCornerMove(c, to));
      setCornerSel(cornerKey(to));
    },
    [commit]
  );
  const pushFace = useCallback(
    (index: number, offset: number) => commit(planFaceMove(geometry.surfaces, corners, index, offset)),
    [commit, corners, geometry]
  );

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      if (t && (t.tagName === "INPUT" || t.tagName === "SELECT" || t.tagName === "TEXTAREA" || t.isContentEditable)) return;
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === "z") {
        e.preventDefault();
        if (e.shiftKey) redo();
        else undo();
      } else if (mod && e.key.toLowerCase() === "y") {
        e.preventDefault();
        redo();
      } else if (e.key === "Escape") {
        setSelectedKey(null);
        setCornerSel(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [undo, redo]);

  const colorOf = useCallback(
    (s: ModelSurface): string => {
      if (colorBy === "type") return KIND_COLORS[s.kind];
      if (colorBy === "zone") return s.zone ? ZONE_COLORS[zones.indexOf(s.zone) % ZONE_COLORS.length] : BOUNDARY_COLORS.shading;
      if (!s.boundary) return BOUNDARY_COLORS.shading;
      return BOUNDARY_COLORS[s.boundary.startsWith("zone:") ? "zone" : s.boundary] ?? BOUNDARY_COLORS.outdoor;
    },
    [colorBy, zones]
  );

  const legend: [string, string][] =
    colorBy === "type"
      ? (Object.keys(KIND_COLORS) as SurfaceKind[])
          .filter((k) => geometry.surfaces.some((s) => s.kind === k))
          .map((k) => [KIND_LABEL[k], KIND_COLORS[k]])
      : colorBy === "zone"
        ? zones.map((z, i) => [z, ZONE_COLORS[i % ZONE_COLORS.length]])
        : [
            ["Outdoor", BOUNDARY_COLORS.outdoor],
            ["Ground", BOUNDARY_COLORS.ground],
            ["Adiabatic", BOUNDARY_COLORS.adiabatic],
            ["Another zone", BOUNDARY_COLORS.zone],
            ["Shading", BOUNDARY_COLORS.shading],
          ];

  if (geometry.surfaces.length === 0) {
    return (
      <div className="comfort-view comfort-empty">
        <h3>No geometry to draw</h3>
        <p>
          {geometry.undrawn.length > 0
            ? `This model's ${geometry.undrawn.length} surface(s) are given by area, azimuth and tilt, without vertices, so they have no shape to draw.`
            : "This model has no surfaces yet. Add them in Model › Inputs › Surfaces."}
        </p>
        <p className="comfort-note">The Geometry view reads and edits surface vertices; it does not create surfaces yet.</p>
      </div>
    );
  }

  // Corners worth a handle: those of the surfaces on screen
  const handleCorners =
    mode === "vertex"
      ? [...corners.values()].filter((c) => c.refs.some((r) => isShown(geometry.surfaces[r.surface])))
      : [];
  const faceEditable = selected && selected.kind !== "window" && selected.kind !== "door";
  const faceNormal = mode === "face" && selected && faceEditable ? unitNormal(geometry.surfaces[selectedIndex].vertices) : null;

  const onCanvasMiss = () => {
    // Releasing the move arrows also ends as a click on empty space; keep the selection then
    if (performance.now() - dragEnded.current < 300) return;
    setSelectedKey(null);
    setCornerSel(null);
  };

  return (
    <div className="comfort-view geometry-view">
      <div className="comfort-toolbar">
        <div className="agg-buttons" role="group" aria-label="Edit mode">
          {(
            [
              ["view", "View", "Look around; click a surface for its details"],
              ["vertex", "Move vertices", "Click a corner, then drag its arrows or type its coordinates"],
              ["face", "Push / pull faces", "Click a wall, roof or floor, then drag its arrow or type a distance"],
            ] as [EditMode, string, string][]
          ).map(([m, label, title]) => (
            <button
              key={m}
              className={`btn-agg ${mode === m ? "active" : ""}`}
              title={title}
              onClick={() => {
                setMode(m);
                setCornerSel(null);
              }}
            >
              {label}
            </button>
          ))}
        </div>
        {mode !== "view" && (
          <label title="Drag steps">
            Snap
            <select value={snap} onChange={(e) => setSnapBy({ ...snapBy, [units]: Number(e.target.value) })}>
              {SNAP_STEPS[units].map((s) => (
                <option key={s.m} value={s.m}>
                  {s.label}
                </option>
              ))}
            </select>
          </label>
        )}
        <button className="comfort-export" onClick={undo} disabled={past.length === 0} title="Undo the last geometry edit (⌘Z)">
          Undo
        </button>
        <button className="comfort-export" onClick={redo} disabled={future.length === 0} title="Redo (⇧⌘Z)">
          Redo
        </button>
        <span className="geometry-toolbar-sep" />
        <label>
          Colour by
          <select value={colorBy} onChange={(e) => setColorBy(e.target.value as ColorBy)}>
            <option value="type">Surface type</option>
            <option value="zone">Zone</option>
            <option value="boundary">Boundary condition</option>
          </select>
        </label>
        <label>
          Zone
          <select value={zoneFilter} onChange={(e) => setZoneFilter(e.target.value)}>
            <option value="">All zones</option>
            {zones.map((z) => (
              <option key={z} value={z}>
                {z}
              </option>
            ))}
          </select>
        </label>
        {KIND_GROUPS.filter((g) => geometry.surfaces.some((s) => g.kinds.includes(s.kind))).map((g) => (
          <label key={g.key} className="comfort-check">
            <input
              type="checkbox"
              checked={!hidden.has(g.key)}
              onChange={() =>
                setHidden((prev) => {
                  const next = new Set(prev);
                  if (next.has(g.key)) next.delete(g.key);
                  else next.add(g.key);
                  return next;
                })
              }
            />
            {g.label}
          </label>
        ))}
        <button className="comfort-export" onClick={() => setFitKey((k) => k + 1)} title="Frame the shown surfaces again">
          Reset View
        </button>
        <span className="comfort-note">
          {shown.length} of {geometry.surfaces.length} surfaces shown
          {geometry.undrawn.length > 0 && ` · ${geometry.undrawn.length} without vertices, not drawn`}
          {warped.length > 0 && (
            <span className="geometry-warning" title={warped.map((s) => s.name).join("\n")}>
              {" "}
              · {warped.length} not flat
            </span>
          )}
        </span>
      </div>

      <div className="comfort-stage">
        <Canvas onPointerMissed={onCanvasMiss}>
          <PerspectiveCamera makeDefault fov={40} near={0.1} far={5000} />
          <color attach="background" args={[theme.background]} />
          <ambientLight intensity={1.6} />
          <directionalLight position={[-40, 80, 60]} intensity={1.8} />
          <directionalLight position={[50, 30, -40]} intensity={0.6} />
          {/* The model is Z-up; three.js is Y-up. */}
          <group rotation={[-Math.PI / 2, 0, 0]}>
            {shown.map((s) => (
              <SurfaceMesh
                key={surfaceKey(s)}
                surface={s}
                color={colorOf(s)}
                highlight={selectedKey === surfaceKey(s) ? "selected" : hoveredName === s.name ? "hover" : null}
                // In vertex mode clicks go to the corner handles, even those behind a surface
                interactive={mode !== "vertex"}
                onHover={setHoveredName}
                onSelect={(sel) => {
                  setSelectedKey(surfaceKey(sel));
                  setCornerSel(null);
                }}
              />
            ))}
            <Edges surfaces={shown} />
            {handleCorners.map((c) => (
              <CornerHandle
                key={c.key}
                position={c.position}
                radius={modelRadius * 0.012}
                selected={c.key === cornerSel}
                onSelect={() => {
                  setCornerSel(c.key);
                  setSelectedKey(null);
                }}
              />
            ))}
          </group>
          {/* The move arrows sit outside the Z-up group: inside it they would be rotated twice */}
          {mode === "vertex" && corner && (
            <MoveGizmo
              key={`${corner.key}:${corner.position.join(",")}`}
              at={corner.position}
              normal={null}
              onDrag={(p) => {
                const d = p.map((v, i) => snapTo(v - corner.position[i], snap));
                setPreview(planCornerMove(corner, [corner.position[0] + d[0], corner.position[1] + d[1], corner.position[2] + d[2]]));
              }}
              onEnd={(p) => {
                dragEnded.current = performance.now();
                const d = p.map((v, i) => snapTo(v - corner.position[i], snap));
                if (d.every((v) => Math.abs(v) < 1e-9)) setPreview(null);
                else moveCorner(corner, [corner.position[0] + d[0], corner.position[1] + d[1], corner.position[2] + d[2]]);
              }}
            />
          )}
          {faceNormal && selectedIndex >= 0 && (
            <MoveGizmo
              key={`${selectedKey}:${geometry.surfaces[selectedIndex].vertices.flat().join(",")}`}
              at={centroid(geometry.surfaces[selectedIndex].vertices)}
              normal={faceNormal}
              onDrag={(p, start) => {
                const off = snapTo(dot3(sub3(p, start), faceNormal), snap);
                setPreview(planFaceMove(geometry.surfaces, corners, selectedIndex, off));
              }}
              onEnd={(p, start) => {
                dragEnded.current = performance.now();
                const off = snapTo(dot3(sub3(p, start), faceNormal), snap);
                if (Math.abs(off) < 1e-9) setPreview(null);
                else pushFace(selectedIndex, off);
              }}
            />
          )}
          <CameraFit key={`${fitKey}:${zoneFilter}`} surfaces={shown.length > 0 ? shown : geometry.surfaces} />
          <CompassUpdater onBearing={setBearing} />
        </Canvas>

        <div className="comfort-compass" ref={compass} title="North (+Y)">
          <svg viewBox="0 0 40 40" width="40" height="40" aria-label="North arrow">
            <polygon points="20,3 27,26 20,21 13,26" style={{ fill: "var(--text-primary)" }} />
            <text x="20" y="37" textAnchor="middle" fontSize="9" style={{ fill: "var(--text-primary)" }}>
              N
            </text>
          </svg>
        </div>

        <div className="geometry-legend">
          {legend.map(([label, color]) => (
            <div key={label} className="geometry-legend-row">
              <span className="geometry-swatch" style={{ background: color }} />
              {label}
            </div>
          ))}
        </div>

        {mode === "vertex" && corner ? (
          <CornerPanel
            corner={corner}
            surfaces={geometry.surfaces}
            snap={snap}
            units={units}
            fixedSizes={fixedSizes}
            onMove={(to) => moveCorner(corner, to)}
            onClose={() => setCornerSel(null)}
          />
        ) : selected ? (
          <SurfaceInfo
            surface={selected}
            mode={mode}
            editable={!!faceEditable}
            snap={snap}
            units={units}
            fixedSizes={fixedSizes}
            onPush={(offset) => pushFace(selectedIndex, offset)}
            onClose={() => setSelectedKey(null)}
          />
        ) : hoveredName ? (
          <div className="geometry-hover">{hoveredName}</div>
        ) : (
          mode !== "view" && (
            <div className="geometry-hover">
              {mode === "vertex"
                ? "Click a corner to move it. Every surface that meets there moves with it."
                : "Click a wall, roof or floor to push or pull it. The surfaces around it stretch to follow."}
            </div>
          )
        )}
      </div>
    </div>
  );
}

const sub3 = (a: V3, b: V3): V3 => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
const dot3 = (a: V3, b: V3) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

/** Zones and surfaces whose size is typed in, which an edit to the vertices does not update. */
function fixedSizeNotes(model: Model): string[] {
  const notes: string[] = [];
  const list = (k: string) => (Array.isArray(model[k]) ? (model[k] as Record<string, unknown>[]) : []);
  const fixedZones = list("zones").filter(
    (z) => (typeof z.volume === "number" && z.volume > 0) || (typeof z.floor_area === "number" && z.floor_area > 0)
  );
  if (fixedZones.length > 0) {
    notes.push(
      `${fixedZones.length} zone(s) have a typed-in volume or floor area, which stays as typed: ${fixedZones
        .map((z) => String(z.name))
        .join(", ")}. Set it to 0 to calculate it from the surfaces.`
    );
  }
  const fixedAreas = list("surfaces").filter((s) => typeof s.area === "number" && s.area > 0);
  if (fixedAreas.length > 0) {
    notes.push(`${fixedAreas.length} surface(s) have a typed-in area, which stays as typed. Set it to 0 to calculate it from the vertices.`);
  }
  return notes;
}

/** A length field: `value` and `onCommit` are in metres, the text is in the chosen units. */
function NumberField({
  label,
  value,
  step,
  units,
  onCommit,
}: {
  label: string;
  value: number;
  step: number;
  units: UnitSystem;
  onCommit: (v: number) => void;
}) {
  const { unit, perMetre } = LENGTH[units];
  const shown = fmt(value * perMetre);
  // Remounted (by key) when the value or units change, so the text starts from the new value
  const [text, setText] = useState(shown);
  const done = () => {
    const v = Number(text);
    if (text.trim() !== "" && Number.isFinite(v) && text.trim() !== shown) onCommit(v / perMetre);
    else setText(shown);
  };
  return (
    <label className="geometry-field">
      <span>{label}</span>
      <input
        type="number"
        step={(step || 0.01) * perMetre}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onBlur={done}
        onKeyDown={(e) => {
          if (e.key === "Enter") (e.target as HTMLInputElement).blur();
        }}
      />
      <span className="geometry-unit">{unit}</span>
    </label>
  );
}

function CornerPanel({
  corner,
  surfaces,
  snap,
  units,
  fixedSizes,
  onMove,
  onClose,
}: {
  corner: Corner;
  surfaces: ModelSurface[];
  snap: number;
  units: UnitSystem;
  fixedSizes: string[];
  onMove: (to: V3) => void;
  onClose: () => void;
}) {
  const names = [...new Set(corner.refs.map((r) => surfaces[r.surface].name))];
  const p = corner.position;
  return (
    <div className="geometry-info">
      <div className="geometry-info-header">
        <strong>Corner</strong>
        <button className="btn-icon" onClick={onClose} title="Close">
          ×
        </button>
      </div>
      <div className="geometry-fields">
        <NumberField key={`x${p[0]}${units}`} label="x (east)" value={p[0]} step={snap} units={units} onCommit={(v) => onMove([v, p[1], p[2]])} />
        <NumberField key={`y${p[1]}${units}`} label="y (north)" value={p[1]} step={snap} units={units} onCommit={(v) => onMove([p[0], v, p[2]])} />
        <NumberField key={`z${p[2]}${units}`} label="z (up)" value={p[2]} step={snap} units={units} onCommit={(v) => onMove([p[0], p[1], v])} />
      </div>
      <p className="geometry-info-hint">
        Shared by {names.length} surface{names.length === 1 ? "" : "s"}, which all move with it: {names.join(", ")}.
      </p>
      <FixedSizeNotes notes={fixedSizes} />
    </div>
  );
}

function SurfaceInfo({
  surface,
  mode,
  editable,
  snap,
  units,
  fixedSizes,
  onPush,
  onClose,
}: {
  surface: ModelSurface;
  mode: EditMode;
  editable: boolean;
  snap: number;
  units: UnitSystem;
  fixedSizes: string[];
  onPush: (offset: number) => void;
  onClose: () => void;
}) {
  const flatness = planarityError(surface.vertices);
  const rows: [string, string][] = [
    ["Type", KIND_LABEL[surface.kind]],
    ...(surface.zone ? ([["Zone", surface.zone]] as [string, string][]) : []),
    ...(surface.construction ? ([["Construction", surface.construction]] as [string, string][]) : []),
    ...(surface.boundary ? ([["Boundary", surface.boundary]] as [string, string][]) : []),
    ["Area", `${(polygonArea(surface.vertices) * LENGTH[units].areaPerM2).toFixed(2)} ${LENGTH[units].area}`],
    ["Vertices", String(surface.vertices.length)],
  ];
  return (
    <div className="geometry-info">
      <div className="geometry-info-header">
        <strong>{surface.name}</strong>
        <button className="btn-icon" onClick={onClose} title="Close">
          ×
        </button>
      </div>
      <dl>
        {rows.map(([k, v]) => (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
      {flatness > PLANAR_TOLERANCE && (
        <p className="geometry-warning-text">
          Not flat: a corner is {units === "IP" ? `${(flatness / IN).toFixed(1)} in` : `${(flatness * 100).toFixed(1)} cm`}{" "}
          off the surface's plane. The engine treats surfaces as flat, so
          move the corners back into one plane.
        </p>
      )}
      {mode === "face" &&
        (editable ? (
          <>
            <div className="geometry-fields">
              <PushField step={snap} units={units} onPush={onPush} />
            </div>
            <p className="geometry-info-hint">
              Positive moves the surface outwards, along the direction its outside faces. The surfaces it meets stretch
              to follow, and its windows and doors move with it.
            </p>
            <FixedSizeNotes notes={fixedSizes} />
          </>
        ) : (
          <p className="geometry-info-hint">Windows and doors move with their wall. Push or pull the wall, or move their corners.</p>
        ))}
      {mode === "view" && (
        <p className="geometry-info-hint">
          Edit its fields in Model › Inputs › {surface.source === "surfaces" ? "Surfaces" : "Shading Surfaces"}.
        </p>
      )}
    </div>
  );
}

/** The push distance is typed in the chosen units and passed on in metres. */
function PushField({ step, units, onPush }: { step: number; units: UnitSystem; onPush: (offset: number) => void }) {
  const { unit, perMetre } = LENGTH[units];
  const [text, setText] = useState("");
  const v = Number(text) / perMetre;
  const ok = text.trim() !== "" && Number.isFinite(v) && v !== 0;
  return (
    <div className="geometry-field">
      <span>Push / pull</span>
      <input
        type="number"
        step={(step || 0.01) * perMetre}
        placeholder="0"
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && ok) {
            onPush(v);
            setText("");
          }
        }}
      />
      <span className="geometry-unit">{unit}</span>
      <button
        className="comfort-export"
        disabled={!ok}
        onClick={() => {
          onPush(v);
          setText("");
        }}
      >
        Apply
      </button>
    </div>
  );
}

function FixedSizeNotes({ notes }: { notes: string[] }) {
  return (
    <>
      {notes.map((n) => (
        <p key={n} className="geometry-info-hint">
          {n}
        </p>
      ))}
    </>
  );
}

/** The model is Z-up (X east, Y north); the scene is three.js Y-up. */
const MODEL_TO_SCENE = new THREE.Quaternion().setFromEuler(new THREE.Euler(-Math.PI / 2, 0, 0));
const toScene = (p: V3) => new THREE.Vector3(p[0], p[2], -p[1]);
const toModel = (v: THREE.Vector3): V3 => [v.x, -v.z, v.y];

/**
 * Move arrows on a point. With a normal, only the arrow along it is shown, so
 * the drag pushes or pulls along that direction. Positions are in model coordinates.
 */
function MoveGizmo({
  at,
  normal,
  onDrag,
  onEnd,
}: {
  at: V3;
  normal: V3 | null;
  onDrag: (p: V3, start: V3) => void;
  onEnd: (p: V3, start: V3) => void;
}) {
  const [target, setTarget] = useState<THREE.Group | null>(null);
  useEffect(() => {
    if (!target) return;
    target.position.copy(toScene(at));
    // Local axes: model X (east), Y (north), Z (up); with a normal, local Z along it
    target.quaternion.copy(MODEL_TO_SCENE);
    if (normal) target.quaternion.multiply(new THREE.Quaternion().setFromUnitVectors(new THREE.Vector3(0, 0, 1), new THREE.Vector3(...normal)));
    target.updateMatrixWorld();
    // Placed once; the gizmo is remounted after each edit
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target]);
  const pos = (): V3 => (target ? toModel(target.position) : at);
  return (
    <>
      <group ref={setTarget} />
      {target && (
        <TransformControls
          object={target}
          mode="translate"
          space="local"
          showX={!normal}
          showY={!normal}
          size={0.9}
          onObjectChange={() => onDrag(pos(), at)}
          onMouseUp={() => onEnd(pos(), at)}
        />
      )}
    </>
  );
}

function CornerHandle({
  position,
  radius,
  selected,
  onSelect,
}: {
  position: V3;
  radius: number;
  selected: boolean;
  onSelect: () => void;
}) {
  const [hover, setHover] = useState(false);
  return (
    <mesh
      position={position}
      renderOrder={5}
      onPointerOver={(e: ThreeEvent<PointerEvent>) => {
        e.stopPropagation();
        setHover(true);
      }}
      onPointerOut={() => setHover(false)}
      onClick={(e: ThreeEvent<MouseEvent>) => {
        e.stopPropagation();
        onSelect();
      }}
    >
      <sphereGeometry args={[selected || hover ? radius * 1.4 : radius, 12, 8]} />
      <meshBasicMaterial color={selected ? SELECTED : hover ? "#ffffff" : "#e0af68"} depthTest={false} transparent opacity={0.95} />
    </mesh>
  );
}

function SurfaceMesh({
  surface,
  color,
  highlight,
  interactive,
  onHover,
  onSelect,
}: {
  surface: ModelSurface;
  color: string;
  highlight: "hover" | "selected" | null;
  interactive: boolean;
  onHover: (name: string | null) => void;
  onSelect: (s: ModelSurface) => void;
}) {
  const geom = useMemo(() => {
    const g = new THREE.BufferGeometry();
    g.setAttribute("position", new THREE.Float32BufferAttribute(triangulate(surface.vertices), 3));
    g.computeVertexNormals();
    return g;
  }, [surface]);
  useEffect(() => () => geom.dispose(), [geom]);
  const glass = surface.kind === "window";
  const shown = highlight === "selected" ? SELECTED : color;

  return (
    <mesh
      geometry={geom}
      renderOrder={glass ? 2 : 1}
      raycast={interactive ? THREE.Mesh.prototype.raycast : () => null}
      onPointerOver={(e: ThreeEvent<PointerEvent>) => {
        e.stopPropagation();
        onHover(surface.name);
      }}
      onPointerOut={() => onHover(null)}
      onClick={(e: ThreeEvent<MouseEvent>) => {
        e.stopPropagation();
        onSelect(surface);
      }}
    >
      <meshLambertMaterial
        color={shown}
        emissive={highlight === "hover" ? "#3d59a1" : "#000000"}
        transparent
        opacity={glass ? 0.45 : surface.kind === "shading" ? 0.6 : 0.88}
        side={THREE.DoubleSide}
        depthWrite={!glass}
        polygonOffset
        polygonOffsetFactor={glass || surface.kind === "door" ? -1 : 0}
      />
    </mesh>
  );
}

function Edges({ surfaces }: { surfaces: ModelSurface[] }) {
  const edge = useChartTheme().edge3d;
  const geom = useMemo(() => {
    const pts: number[] = [];
    for (const s of surfaces) {
      for (let i = 0; i < s.vertices.length; i++) pts.push(...s.vertices[i], ...s.vertices[(i + 1) % s.vertices.length]);
    }
    const g = new THREE.BufferGeometry();
    g.setAttribute("position", new THREE.Float32BufferAttribute(pts, 3));
    return g;
  }, [surfaces]);
  useEffect(() => () => geom.dispose(), [geom]);
  return (
    <lineSegments geometry={geom}>
      <lineBasicMaterial color={edge} transparent opacity={0.7} />
    </lineSegments>
  );
}

/** Frames the surfaces from the south-west, as the Comfort view does. */
function CameraFit({ surfaces }: { surfaces: ModelSurface[] }) {
  const get = useThree((s) => s.get);
  const cameraId = useThree((s) => s.camera.uuid);
  const controls = useRef<React.ComponentRef<typeof OrbitControls>>(null);

  useEffect(() => {
    const box = new THREE.Box3();
    for (const s of surfaces) for (const p of s.vertices) box.expandByPoint(new THREE.Vector3(p[0], p[2], -p[1]));
    if (box.isEmpty()) return;
    const { camera } = get();
    const center = box.getCenter(new THREE.Vector3());
    const radius = Math.max(box.getSize(new THREE.Vector3()).length() / 2, 1);
    const dir = new THREE.Vector3(-0.6, 0.8, 0.9).normalize();
    camera.position.copy(center.clone().add(dir.multiplyScalar(radius * 3)));
    camera.near = Math.max(0.05, radius / 200);
    camera.far = radius * 50;
    camera.updateProjectionMatrix();
    controls.current?.target.copy(center);
    controls.current?.update();
    // Refit on mount (Reset View and the zone filter remount it), not on every toggle
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [get, cameraId]);

  return <OrbitControls ref={controls} makeDefault enableDamping={false} screenSpacePanning />;
}
