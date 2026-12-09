import { useChartTheme } from "../lib/chart-theme";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Canvas, useThree, type ThreeEvent } from "@react-three/fiber";
import { OrbitControls, PerspectiveCamera } from "@react-three/drei";
import * as THREE from "three";
import { modelGeometry, polygonArea, triangulate, type ModelSurface, type SurfaceKind } from "../lib/geometry";
import type { Model } from "../lib/yaml-doc";
import { CompassUpdater } from "./ComfortView";


type ColorBy = "type" | "zone" | "boundary";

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

/** Model › Geometry: a read-only 3D view of the surfaces in the model. */
export function GeometryView({ model }: { model: Model }) {
  const theme = useChartTheme();
  const geometry = useMemo(() => modelGeometry(model), [model]);
  const zones = useMemo(
    () => [...new Set(geometry.surfaces.map((s) => s.zone).filter((z): z is string => z !== null))],
    [geometry]
  );
  const [colorBy, setColorBy] = useState<ColorBy>("type");
  const [hidden, setHidden] = useState<Set<string>>(new Set());
  const [zoneFilter, setZoneFilter] = useState<string>("");
  const [selected, setSelected] = useState<ModelSurface | null>(null);
  const [hoveredName, setHoveredName] = useState<string | null>(null);
  const [fitKey, setFitKey] = useState(0);
  const compass = useRef<HTMLDivElement>(null);
  const setBearing = useCallback((rad: number) => {
    if (compass.current) compass.current.style.transform = `rotate(${-rad}rad)`;
  }, []);

  const hiddenKinds = useMemo(
    () => new Set(KIND_GROUPS.filter((g) => hidden.has(g.key)).flatMap((g) => g.kinds)),
    [hidden]
  );
  const shown = useMemo(
    () =>
      geometry.surfaces.filter(
        // Shading belongs to no zone and stays as context under a zone filter
        (s) => !hiddenKinds.has(s.kind) && (!zoneFilter || s.zone === zoneFilter || s.kind === "shading")
      ),
    [geometry, hiddenKinds, zoneFilter]
  );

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
        <p className="comfort-note">The Geometry view reads surface vertices from the model. Editing geometry here is planned.</p>
      </div>
    );
  }

  return (
    <div className="comfort-view geometry-view">
      <div className="comfort-toolbar">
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
          {geometry.undrawn.length > 0 && ` · ${geometry.undrawn.length} without vertices, not drawn`} · read-only
        </span>
      </div>

      <div className="comfort-stage">
        <Canvas onPointerMissed={() => setSelected(null)}>
          <PerspectiveCamera makeDefault fov={40} near={0.1} far={5000} />
          <color attach="background" args={[theme.background]} />
          <ambientLight intensity={1.6} />
          <directionalLight position={[-40, 80, 60]} intensity={1.8} />
          <directionalLight position={[50, 30, -40]} intensity={0.6} />
          {/* The model is Z-up; three.js is Y-up. */}
          <group rotation={[-Math.PI / 2, 0, 0]}>
            {shown.map((s) => (
              <SurfaceMesh
                key={`${s.source}:${s.name}`}
                surface={s}
                color={colorOf(s)}
                highlight={selected === s ? "selected" : hoveredName === s.name ? "hover" : null}
                onHover={setHoveredName}
                onSelect={setSelected}
              />
            ))}
            <Edges surfaces={shown} />
          </group>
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

        {selected ? (
          <SurfaceInfo surface={selected} onClose={() => setSelected(null)} />
        ) : (
          hoveredName && <div className="geometry-hover">{hoveredName}</div>
        )}
      </div>
    </div>
  );
}

function SurfaceInfo({ surface, onClose }: { surface: ModelSurface; onClose: () => void }) {
  const rows: [string, string][] = [
    ["Type", KIND_LABEL[surface.kind]],
    ...(surface.zone ? ([["Zone", surface.zone]] as [string, string][]) : []),
    ...(surface.construction ? ([["Construction", surface.construction]] as [string, string][]) : []),
    ...(surface.boundary ? ([["Boundary", surface.boundary]] as [string, string][]) : []),
    ["Area", `${polygonArea(surface.vertices).toFixed(2)} m²`],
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
      <p className="geometry-info-hint">Edit this surface in Model › Inputs › {surface.source === "surfaces" ? "Surfaces" : "Shading Surfaces"}.</p>
    </div>
  );
}

function SurfaceMesh({
  surface,
  color,
  highlight,
  onHover,
  onSelect,
}: {
  surface: ModelSurface;
  color: string;
  highlight: "hover" | "selected" | null;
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
  const shown = highlight === "selected" ? "#7aa2f7" : color;

  return (
    <mesh
      geometry={geom}
      renderOrder={glass ? 2 : 1}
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
