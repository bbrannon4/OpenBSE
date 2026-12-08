import { useState } from "react";
import { useProject } from "../context";
import { NumberField, SectionHeader, TextField } from "../components/fields";
import { newId, uniqueName } from "../model/ids";
import { categoryFor, surfaceToSurfaceU } from "../model/resolve";
import { unitLabel } from "../model/units";
import type { Construction, ConstructionCategory, OpaqueConstruction, Project, WindowConstruction } from "../model/types";

const CATEGORIES: { key: ConstructionCategory; title: string; blurb: string }[] = [
  { key: "wall", title: "Walls", blurb: "Exterior and interior walls." },
  { key: "roof", title: "Roofs", blurb: "Roofs and skylight host surfaces." },
  { key: "floor", title: "Floors / ceilings", blurb: "Slabs, exposed floors and interior ceilings." },
  { key: "window", title: "Windows / skylights", blurb: "NFRC assembly U-factor and SHGC." },
];

/** Count of explicit (non-default) references to a construction. */
function overrideCount(p: Project, id: string): number {
  let n = 0;
  for (const z of p.zones) {
    n += Object.values(z.constructions).filter((c) => c === id).length;
    for (const s of z.surfaces) {
      if (s.constructionId === id) n++;
      n += s.windows.filter((w) => w.constructionId === id).length;
    }
  }
  return n;
}

export function ConstructionsPage() {
  const { project, update } = useProject();
  const [applyFor, setApplyFor] = useState<Construction | null>(null);

  const add = (category: ConstructionCategory) =>
    update((d) => {
      const name = uniqueName(`New ${category}`, d.constructions.map((c) => c.name));
      const c: Construction =
        category === "window"
          ? { id: newId(), name, category, uFactor: 2.0, shgc: 0.38 }
          : { id: newId(), name, category, uFactor: 0.5 };
      d.constructions.push(c);
    });

  const duplicate = (c: Construction) =>
    update((d) => {
      d.constructions.push({ ...structuredClone(c), id: newId(), name: uniqueName(`${c.name} copy`, d.constructions.map((x) => x.name)) });
    });

  const remove = (c: Construction) => {
    if (project.defaultConstructions[c.category] === c.id) {
      alert("This is the building default. Choose a different default first.");
      return;
    }
    const n = overrideCount(project, c.id);
    if (n > 0 && !confirm(`"${c.name}" is assigned in ${n} place(s). Those will revert to the default. Delete?`)) return;
    update((d) => {
      d.constructions = d.constructions.filter((x) => x.id !== c.id);
      for (const z of d.zones) {
        for (const k of Object.keys(z.constructions) as ConstructionCategory[]) {
          if (z.constructions[k] === c.id) delete z.constructions[k];
        }
        for (const s of z.surfaces) {
          if (s.constructionId === c.id) s.constructionId = "";
          for (const w of s.windows) if (w.constructionId === c.id) w.constructionId = "";
        }
      }
    });
  };

  const setDefault = (c: Construction) =>
    update((d) => {
      d.defaultConstructions[c.category] = c.id;
    });

  const edit = (id: string, mutate: (c: Construction) => void) =>
    update((d) => {
      const c = d.constructions.find((x) => x.id === id);
      if (c) mutate(c);
    });

  const clearAllOverrides = () => {
    if (!confirm("Remove every zone, surface and window construction override so everything uses the building defaults?")) return;
    update((d) => {
      for (const z of d.zones) {
        z.constructions = {};
        for (const s of z.surfaces) {
          s.constructionId = "";
          for (const w of s.windows) w.constructionId = "";
        }
      }
    });
  };

  return (
    <div className="page">
      <SectionHeader title="Constructions">
        <button onClick={clearAllOverrides}>Reset all overrides</button>
      </SectionHeader>
      <p className="muted">
        The <span className="star on">★</span> construction in each category applies to the whole building. Use{" "}
        <em>Apply to zones…</em> to swap it for specific zones, or pick a construction on an individual surface in the
        Zones page.
      </p>
      {CATEGORIES.map((cat) => (
        <div className="card" key={cat.key}>
          <SectionHeader title={cat.title}>
            <span className="muted small">{cat.blurb}</span>
            <button onClick={() => add(cat.key)}>+ Add</button>
          </SectionHeader>
          <table className="grid">
            <thead>
              <tr>
                <th title="Building default">Default</th>
                <th>Name</th>
                <th title={cat.key === "window" ? "NFRC assembly U-factor" : "Assembly U-factor including air films"}>
                  U-factor ({unitLabel("uFactor", project.info.units)})
                </th>
                {cat.key === "window" ? (
                  <th>SHGC</th>
                ) : (
                  <th title="Total assembly R-value including air films (= 1 / U)">
                    R-value total ({unitLabel("rValue", project.info.units)})
                  </th>
                )}
                <th>Used</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {project.constructions
                .filter((c) => c.category === cat.key)
                .map((c) => {
                  const isDefault = project.defaultConstructions[c.category] === c.id;
                  const used = isDefault ? "default" : `${overrideCount(project, c.id)} override(s)`;
                  const actions = (
                    <td className="row-actions">
                      <button className="link" onClick={() => setApplyFor(c)}>
                        Apply to zones…
                      </button>
                      <button className="link" onClick={() => duplicate(c)}>
                        Duplicate
                      </button>
                      <button className="link danger" onClick={() => remove(c)}>
                        Delete
                      </button>
                    </td>
                  );
                  const star = (
                    <td>
                      <button
                        className={`star ${isDefault ? "on" : ""}`}
                        title={isDefault ? "Building default" : "Make building default"}
                        onClick={() => setDefault(c)}
                      >
                        ★
                      </button>
                    </td>
                  );
                  const name = (
                    <td>
                      <TextField value={c.name} onChange={(v) => edit(c.id, (x) => (x.name = v))} />
                    </td>
                  );
                  const u = (
                    <td>
                      <NumberField value={c.uFactor} quantity="uFactor" min={0.001} onChange={(v) => edit(c.id, (x) => (x.uFactor = v))} />
                      {c.category !== "window" && <FilmWarning c={c} />}
                    </td>
                  );
                  return (
                    <tr key={c.id}>
                      {star}
                      {name}
                      {u}
                      <td>
                        {c.category === "window" ? (
                          <NumberField value={c.shgc} min={0.01} max={0.99} onChange={(v) => edit(c.id, (x) => ((x as WindowConstruction).shgc = v))} />
                        ) : (
                          <NumberField value={1 / c.uFactor} quantity="rValue" min={0.01} onChange={(v) => edit(c.id, (x) => (x.uFactor = 1 / v))} />
                        )}
                      </td>
                      <td className="muted small">{used}</td>
                      {actions}
                    </tr>
                  );
                })}
            </tbody>
          </table>
        </div>
      ))}
      {applyFor && <ApplyDialog construction={applyFor} onClose={() => setApplyFor(null)} />}
    </div>
  );
}

function FilmWarning({ c }: { c: OpaqueConstruction }) {
  if (!surfaceToSurfaceU(c).clamped) return null;
  return (
    <span className="warn-icon" title="U-factor is about the same as air films alone; the exported layer is clamped to a minimal resistance.">
      {" "}
      ⚠
    </span>
  );
}

/** Pick zones that should use this construction instead of the building default. */
function ApplyDialog({ construction, onClose }: { construction: Construction; onClose: () => void }) {
  const { project, update } = useProject();
  const cat = construction.category;
  const [selected, setSelected] = useState<Set<string>>(
    () => new Set(project.zones.filter((z) => z.constructions[cat] === construction.id).map((z) => z.id)),
  );
  const [clearSurfaces, setClearSurfaces] = useState(true);
  const toggle = (id: string) =>
    setSelected((s) => {
      const n = new Set(s);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });

  const apply = () => {
    update((d) => {
      for (const z of d.zones) {
        if (selected.has(z.id)) {
          z.constructions[cat] = construction.id;
          if (clearSurfaces) {
            for (const s of z.surfaces) {
              if (cat === "window") for (const w of s.windows) w.constructionId = "";
              else if (categoryFor(s.type) === cat) s.constructionId = "";
            }
          }
        } else if (z.constructions[cat] === construction.id) {
          delete z.constructions[cat];
        }
      }
    });
    onClose();
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <h3>Apply “{construction.name}” to zones</h3>
        <div className="row-actions">
          <button className="link" onClick={() => setSelected(new Set(project.zones.map((z) => z.id)))}>
            Select all
          </button>
          <button className="link" onClick={() => setSelected(new Set())}>
            Select none
          </button>
        </div>
        <ul className="check-list">
          {project.zones.map((z) => (
            <li key={z.id}>
              <label className="check">
                <input type="checkbox" checked={selected.has(z.id)} onChange={() => toggle(z.id)} /> {z.name}
              </label>
            </li>
          ))}
        </ul>
        <label className="check">
          <input type="checkbox" checked={clearSurfaces} onChange={(e) => setClearSurfaces(e.target.checked)} /> Also clear
          surface-level {cat} overrides in the selected zones
        </label>
        <div className="modal-actions">
          <button onClick={onClose}>Cancel</button>
          <button className="primary" onClick={apply}>
            Apply
          </button>
        </div>
      </div>
    </div>
  );
}
