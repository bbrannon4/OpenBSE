import { useMemo, useState } from "react";
import { useProject } from "../context";
import { NumberField, SectionHeader, TextField } from "../components/fields";
import { makeZone } from "../model/defaults";
import {
  CARDINAL_WALLS,
  applyWwr,
  autoArea,
  boxDimensions,
  defaultSurfaces,
  refreshAutoAreas,
  windowToWallRatio,
} from "../model/geometry";
import { newId, uniqueName } from "../model/ids";
import { categoryFor, findConstruction } from "../model/resolve";
import { formatNumber, toDisplay, unitLabel } from "../model/units";
import { duplicateZone, parseZoneTable, zonesFromRows } from "../model/zones";
import type { Boundary, ConstructionCategory, Surface, SurfaceType, Zone } from "../model/types";

type ZoneEdit = (mutate: (z: Zone) => void) => void;

export function ZonesPage() {
  const { project, update } = useProject();
  const [selectedId, setSelectedId] = useState(project.zones[0]?.id ?? "");
  const [pasting, setPasting] = useState(false);
  const selected = project.zones.find((z) => z.id === selectedId);
  const units = project.info.units;

  /** Mutate a zone and keep auto-sized surfaces in step with its dimensions. */
  const editZone = (id: string): ZoneEdit => (mutate) =>
    update((d) => {
      const i = d.zones.findIndex((z) => z.id === id);
      if (i < 0) return;
      mutate(d.zones[i]);
      d.zones[i] = refreshAutoAreas(d.zones[i]);
    });

  const addZone = () => {
    const template = selected?.templateId ?? project.templates[0]?.id ?? "";
    const area = selected?.floorArea ?? 185.8;
    const height = selected?.ceilingHeight ?? 3.05;
    const z = makeZone(uniqueName(`Zone ${project.zones.length + 1}`, project.zones.map((x) => x.name)), template, area, height);
    update((d) => {
      d.zones.push(z);
    });
    setSelectedId(z.id);
  };

  const duplicate = (z: Zone) => {
    const copy = duplicateZone(z, project.zones.map((x) => x.name));
    update((d) => {
      d.zones.splice(d.zones.findIndex((x) => x.id === z.id) + 1, 0, copy);
      // A duplicated zone joins the same system as its source.
      for (const s of d.systems) if (s.zoneIds.includes(z.id)) s.zoneIds.push(copy.id);
    });
    setSelectedId(copy.id);
  };

  const remove = (z: Zone) => {
    if (!confirm(`Delete zone "${z.name}"?`)) return;
    update((d) => {
      d.zones = d.zones.filter((x) => x.id !== z.id);
      for (const s of d.systems) s.zoneIds = s.zoneIds.filter((id) => id !== z.id);
    });
    if (selectedId === z.id) setSelectedId("");
  };

  const totals = useMemo(() => {
    const area = project.zones.reduce((s, z) => s + z.floorArea, 0);
    const conditioned = project.zones.filter((z) => z.conditioned).reduce((s, z) => s + z.floorArea, 0);
    return { area, conditioned };
  }, [project.zones]);

  return (
    <div className="page">
      <SectionHeader title="Zones">
        <span className="muted small">
          {project.zones.length} zone(s) · {formatNumber(toDisplay("area", totals.area, units), 5)} {unitLabel("area", units)} total ·{" "}
          {formatNumber(toDisplay("area", totals.conditioned, units), 5)} conditioned
        </span>
        <button onClick={() => setPasting(true)}>Paste from spreadsheet…</button>
        <button className="primary" onClick={addZone}>
          + Add zone
        </button>
      </SectionHeader>

      <div className="card table-scroll">
        <table className="grid zones-table">
          <thead>
            <tr>
              <th>Name</th>
              <th>Thermal template</th>
              <th>Floor area ({unitLabel("area", units)})</th>
              <th>Ceiling height ({unitLabel("length", units)})</th>
              <th title="East–west length ÷ north–south depth of the default box">Aspect ratio</th>
              <th>Conditioned</th>
              <th>Volume ({unitLabel("volume", units)})</th>
              <th>WWR</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {project.zones.map((z) => {
              const edit = editZone(z.id);
              return (
                <tr key={z.id} className={z.id === selectedId ? "selected" : ""} onClick={() => setSelectedId(z.id)}>
                  <td>
                    <TextField value={z.name} onChange={(v) => edit((x) => (x.name = v))} />
                  </td>
                  <td>
                    <select value={z.templateId} onChange={(e) => edit((x) => (x.templateId = e.target.value))}>
                      {!project.templates.some((t) => t.id === z.templateId) && <option value={z.templateId}>(missing)</option>}
                      {project.templates.map((t) => (
                        <option key={t.id} value={t.id}>
                          {t.name}
                        </option>
                      ))}
                    </select>
                  </td>
                  <td>
                    <NumberField value={z.floorArea} quantity="area" min={0.01} onChange={(v) => edit((x) => (x.floorArea = v))} />
                  </td>
                  <td>
                    <NumberField value={z.ceilingHeight} quantity="length" min={0.1} onChange={(v) => edit((x) => (x.ceilingHeight = v))} />
                  </td>
                  <td>
                    <NumberField value={z.aspectRatio} min={0.05} max={20} onChange={(v) => edit((x) => (x.aspectRatio = v))} />
                  </td>
                  <td className="center">
                    <input type="checkbox" checked={z.conditioned} onChange={(e) => edit((x) => (x.conditioned = e.target.checked))} />
                  </td>
                  <td className="muted">{formatNumber(toDisplay("volume", z.floorArea * z.ceilingHeight, units), 5)}</td>
                  <td className="muted">{Math.round(windowToWallRatio(z) * 100)}%</td>
                  <td className="row-actions" onClick={(e) => e.stopPropagation()}>
                    <button className="link" onClick={() => duplicate(z)}>
                      Duplicate
                    </button>
                    <button className="link danger" onClick={() => remove(z)}>
                      Delete
                    </button>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
        {project.zones.length === 0 && <p className="muted">No zones yet. Add one or paste a table from a spreadsheet.</p>}
      </div>

      {selected && <ZoneDetail zone={selected} edit={editZone(selected.id)} />}
      {pasting && <PasteDialog onClose={() => setPasting(false)} />}
    </div>
  );
}

const SURFACE_TYPES: SurfaceType[] = ["wall", "roof", "floor", "ceiling"];
const BOUNDARIES: { value: Boundary; label: string }[] = [
  { value: "outdoor", label: "Outdoors" },
  { value: "ground", label: "Ground" },
  { value: "adiabatic", label: "Adiabatic (interior)" },
];

function orientationLabel(az: number): string {
  const names = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
  return names[Math.round((((az % 360) + 360) % 360) / 45) % 8];
}

function ZoneDetail({ zone, edit }: { zone: Zone; edit: ZoneEdit }) {
  const { project } = useProject();
  const units = project.info.units;
  const { length, depth } = boxDimensions(zone);
  const [wwrText, setWwrText] = useState("30");

  const editSurface = (id: string, mutate: (s: Surface) => void) =>
    edit((z) => {
      const s = z.surfaces.find((x) => x.id === id);
      if (s) mutate(s);
    });

  const addSurface = (type: SurfaceType) =>
    edit((z) => {
      const base = type === "wall" ? "Wall" : type[0].toUpperCase() + type.slice(1);
      const s: Surface = {
        id: newId(),
        name: uniqueName(base, z.surfaces.map((x) => x.name)),
        type,
        azimuth: 0,
        area: 0,
        boundary: type === "floor" ? "ground" : type === "ceiling" ? "adiabatic" : "outdoor",
        constructionId: "",
        auto: false,
        windows: [],
      };
      s.area = autoArea(z, s) ?? 0;
      z.surfaces.push(s);
    });

  const regenerate = () => {
    if (!confirm("Replace all surfaces and windows in this zone with the default box (4 walls, roof, floor)?")) return;
    edit((z) => {
      z.surfaces = defaultSurfaces(z);
    });
  };

  const applyWwrToZone = () => {
    const pct = Number(wwrText);
    if (!Number.isFinite(pct) || pct < 0 || pct >= 100) return alert("Enter a window-to-wall ratio between 0 and 99%.");
    edit((z) => {
      z.surfaces = applyWwr(z, pct / 100).surfaces;
    });
  };

  return (
    <div className="card zone-detail">
      <SectionHeader title={`${zone.name} — surfaces`}>
        <span className="muted small">
          Default box {formatNumber(toDisplay("length", length, units), 3)} × {formatNumber(toDisplay("length", depth, units), 3)}{" "}
          {unitLabel("length", units)}
        </span>
      </SectionHeader>

      <div className="toolbar-row">
        <span>Add:</span>
        {SURFACE_TYPES.map((t) => (
          <button key={t} onClick={() => addSurface(t)}>
            + {t}
          </button>
        ))}
        <button onClick={regenerate}>Reset to default box</button>
        <span className="spacer" />
        <span>Window-to-wall ratio</span>
        <input className="narrow" value={wwrText} onChange={(e) => setWwrText(e.target.value)} />
        <span className="unit">%</span>
        <button onClick={applyWwrToZone} title="Replace windows on every exterior wall with one window at this WWR">
          Apply to exterior walls
        </button>
      </div>

      <table className="grid surfaces-table">
        <thead>
          <tr>
            <th>Surface</th>
            <th>Type</th>
            <th title="Degrees clockwise from project north">Facing</th>
            <th>Gross area ({unitLabel("area", units)})</th>
            <th>Boundary</th>
            <th>Construction</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {zone.surfaces.map((s) => (
            <SurfaceRows key={s.id} zone={zone} surface={s} edit={edit} editSurface={editSurface} />
          ))}
        </tbody>
      </table>

      <ZoneConstructionOverrides zone={zone} edit={edit} />
    </div>
  );
}

function SurfaceRows({
  zone,
  surface: s,
  edit,
  editSurface,
}: {
  zone: Zone;
  surface: Surface;
  edit: ZoneEdit;
  editSurface: (id: string, mutate: (s: Surface) => void) => void;
}) {
  const { project } = useProject();
  const set = (mutate: (s: Surface) => void) => editSurface(s.id, mutate);
  const canHostWindows = (s.type === "wall" || s.type === "roof") && s.boundary === "outdoor";
  const canAuto = autoArea(zone, s) !== null;
  const glazed = s.windows.reduce((a, w) => a + w.area, 0);

  const addWindow = () =>
    set((x) => {
      x.windows.push({
        id: newId(),
        name: uniqueName(x.type === "roof" ? `${x.name} Skylight` : `${x.name} Window`, x.windows.map((w) => w.name)),
        area: Math.max(0, Math.min(x.area * 0.3, x.area - glazed)),
        constructionId: "",
      });
    });

  return (
    <>
      <tr>
        <td>
          <TextField value={s.name} onChange={(v) => set((x) => (x.name = v))} />
        </td>
        <td>
          <select
            value={s.type}
            onChange={(e) =>
              set((x) => {
                x.type = e.target.value as SurfaceType;
                x.constructionId = "";
                if (x.type !== "wall" && x.type !== "roof") x.windows = [];
              })
            }
          >
            {SURFACE_TYPES.map((t) => (
              <option key={t}>{t}</option>
            ))}
          </select>
        </td>
        <td>
          {s.type === "wall" ? (
            <span className="facing">
              <select
                value={CARDINAL_WALLS.some((w) => w.azimuth === s.azimuth) ? s.azimuth : "custom"}
                onChange={(e) => e.target.value !== "custom" && set((x) => (x.azimuth = Number(e.target.value)))}
              >
                {CARDINAL_WALLS.map((w) => (
                  <option key={w.azimuth} value={w.azimuth}>
                    {w.label}
                  </option>
                ))}
                <option value="custom">Other…</option>
              </select>
              <NumberField value={s.azimuth} min={0} max={359.99} className="narrow" onChange={(v) => set((x) => (x.azimuth = v))} />
              <span className="unit">° {orientationLabel(s.azimuth)}</span>
            </span>
          ) : (
            <span className="muted">{s.type === "roof" ? "Up" : s.type === "ceiling" ? "Up (interior)" : "Down"}</span>
          )}
        </td>
        <td>
          <span className="area-cell">
            <NumberField
              value={s.area}
              quantity="area"
              min={0}
              onChange={(v) =>
                set((x) => {
                  x.area = v;
                  x.auto = false;
                })
              }
            />
            {s.auto ? (
              <span className="badge" title="Sized from zone floor area, height and aspect ratio">
                auto
              </span>
            ) : (
              canAuto && (
                <button className="link small" title="Size from zone dimensions again" onClick={() => set((x) => (x.auto = true))}>
                  reset
                </button>
              )
            )}
          </span>
        </td>
        <td>
          <select value={s.boundary} onChange={(e) => set((x) => (x.boundary = e.target.value as Boundary))}>
            {BOUNDARIES.map((b) => (
              <option key={b.value} value={b.value}>
                {b.label}
              </option>
            ))}
          </select>
        </td>
        <td>
          <ConstructionSelect
            category={categoryFor(s.type)}
            value={s.constructionId}
            inheritId={zone.constructions[categoryFor(s.type)] ?? project.defaultConstructions[categoryFor(s.type)]}
            inheritLabel={zone.constructions[categoryFor(s.type)] ? "zone" : "building"}
            onChange={(id) => set((x) => (x.constructionId = id))}
          />
        </td>
        <td className="row-actions">
          {canHostWindows && (
            <button className="link" onClick={addWindow}>
              + {s.type === "roof" ? "skylight" : "window"}
            </button>
          )}
          <button
            className="link danger"
            onClick={() =>
              edit((z) => {
                z.surfaces = z.surfaces.filter((x) => x.id !== s.id);
              })
            }
          >
            Delete
          </button>
        </td>
      </tr>
      {s.windows.map((w) => (
        <tr key={w.id} className="window-row">
          <td>
            <span className="indent">↳</span>
            <TextField
              value={w.name}
              onChange={(v) =>
                set((x) => {
                  const y = x.windows.find((q) => q.id === w.id);
                  if (y) y.name = v;
                })
              }
            />
          </td>
          <td className="muted">{s.type === "roof" ? "skylight" : "window"}</td>
          <td className="muted small">{s.area > 0 ? `${Math.round((w.area / s.area) * 100)}% of host` : ""}</td>
          <td>
            <NumberField
              value={w.area}
              quantity="area"
              min={0}
              onChange={(v) =>
                set((x) => {
                  const y = x.windows.find((q) => q.id === w.id);
                  if (y) y.area = v;
                })
              }
            />
          </td>
          <td />
          <td>
            <ConstructionSelect
              category="window"
              value={w.constructionId}
              inheritId={zone.constructions.window ?? project.defaultConstructions.window}
              inheritLabel={zone.constructions.window ? "zone" : "building"}
              onChange={(id) =>
                set((x) => {
                  const y = x.windows.find((q) => q.id === w.id);
                  if (y) y.constructionId = id;
                })
              }
            />
          </td>
          <td className="row-actions">
            <button
              className="link danger"
              onClick={() =>
                set((x) => {
                  x.windows = x.windows.filter((q) => q.id !== w.id);
                })
              }
            >
              Delete
            </button>
          </td>
        </tr>
      ))}
    </>
  );
}

function ConstructionSelect({
  category,
  value,
  inheritId,
  inheritLabel,
  onChange,
}: {
  category: ConstructionCategory;
  value: string;
  inheritId: string | undefined;
  inheritLabel: string;
  onChange: (id: string) => void;
}) {
  const { project } = useProject();
  const inherited = inheritId ? findConstruction(project, inheritId) : undefined;
  return (
    <select value={value} onChange={(e) => onChange(e.target.value)} className={value ? "override" : ""}>
      <option value="">
        {inheritLabel === "zone" ? "Zone" : "Default"}: {inherited?.name ?? "(none)"}
      </option>
      {project.constructions
        .filter((c) => c.category === category)
        .map((c) => (
          <option key={c.id} value={c.id}>
            {c.name}
          </option>
        ))}
    </select>
  );
}

function ZoneConstructionOverrides({ zone, edit }: { zone: Zone; edit: ZoneEdit }) {
  const { project } = useProject();
  const cats: { key: ConstructionCategory; label: string }[] = [
    { key: "wall", label: "Walls" },
    { key: "roof", label: "Roofs" },
    { key: "floor", label: "Floors / ceilings" },
    { key: "window", label: "Windows" },
  ];
  return (
    <div className="zone-overrides">
      <h3>Zone construction defaults</h3>
      <p className="muted small">Override the building defaults for every surface in this zone that doesn't pick its own.</p>
      <div className="inline-fields">
        {cats.map((c) => (
          <label className="field" key={c.key}>
            <span className="field-label">{c.label}</span>
            <ConstructionSelect
              category={c.key}
              value={zone.constructions[c.key] ?? ""}
              inheritId={project.defaultConstructions[c.key]}
              inheritLabel="building"
              onChange={(id) =>
                edit((z) => {
                  if (id) z.constructions[c.key] = id;
                  else delete z.constructions[c.key];
                })
              }
            />
          </label>
        ))}
      </div>
    </div>
  );
}

function PasteDialog({ onClose }: { onClose: () => void }) {
  const { project, update } = useProject();
  const [text, setText] = useState("");
  const [templateId, setTemplateId] = useState(project.templates[0]?.id ?? "");
  const units = project.info.units;
  const parsed = parseZoneTable(text, units, project.templates, templateId);

  const add = () => {
    const zones = zonesFromRows(parsed.rows, project.zones.map((z) => z.name));
    update((d) => {
      d.zones.push(...zones);
    });
    onClose();
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal wide" onClick={(e) => e.stopPropagation()}>
        <h3>Paste zones from a spreadsheet</h3>
        <p className="muted small">
          One zone per line. Columns (tab- or comma-separated): <strong>name</strong>, <strong>floor area</strong> (
          {unitLabel("area", units)}), <strong>ceiling height</strong> ({unitLabel("length", units)}), optional{" "}
          <strong>template name</strong>, optional <strong>aspect ratio</strong>. A header row is ignored.
        </p>
        <textarea
          rows={10}
          className="mono"
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder={"Open Office 1\t2500\t9\tOffice\nConf 101\t400\t9\tConference"}
          autoFocus
        />
        <label className="field">
          <span className="field-label">Template when none given</span>
          <select value={templateId} onChange={(e) => setTemplateId(e.target.value)}>
            {project.templates.map((t) => (
              <option key={t.id} value={t.id}>
                {t.name}
              </option>
            ))}
          </select>
        </label>
        {parsed.errors.length > 0 && (
          <ul className="issues">
            {parsed.errors.map((e, i) => (
              <li key={i} className="warning">
                {e}
              </li>
            ))}
          </ul>
        )}
        <div className="modal-actions">
          <span className="muted">{parsed.rows.length} zone(s) ready</span>
          <button onClick={onClose}>Cancel</button>
          <button className="primary" disabled={parsed.rows.length === 0} onClick={add}>
            Add zones
          </button>
        </div>
      </div>
    </div>
  );
}
