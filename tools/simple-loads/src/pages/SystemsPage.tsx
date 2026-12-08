import { useProject } from "../context";
import { NumberField, SectionHeader, TextField } from "../components/fields";
import { DEFAULT_PLANT, noDiversity } from "../model/defaults";
import { newId, uniqueName } from "../model/ids";
import { formatNumber, toDisplay, unitLabel } from "../model/units";
import type { Diversity, HvacSystem } from "../model/types";

const DIVERSITY: { key: keyof Diversity; label: string }[] = [
  { key: "people", label: "People" },
  { key: "lighting", label: "Lighting" },
  { key: "equipment", label: "Equipment" },
];

export function SystemsPage() {
  const { project, update } = useProject();
  const units = project.info.units;
  const plantNames = [...new Set(project.systems.map((s) => s.plant.trim()).filter(Boolean))];
  const systemOf = (zoneId: string) => project.systems.find((s) => s.zoneIds.includes(zoneId));
  const unassigned = project.zones.filter((z) => !systemOf(z.id));

  const add = () =>
    update((d) => {
      d.systems.push({
        id: newId(),
        name: uniqueName(`AHU-${d.systems.length + 1}`, d.systems.map((s) => s.name)),
        zoneIds: [],
        plant: d.systems[0]?.plant ?? DEFAULT_PLANT,
        diversity: noDiversity(),
      });
    });

  const edit = (id: string, mutate: (s: HvacSystem) => void) =>
    update((d) => {
      const s = d.systems.find((x) => x.id === id);
      if (s) mutate(s);
    });

  const remove = (s: HvacSystem) => {
    if (s.zoneIds.length > 0 && !confirm(`Delete system "${s.name}"? Its ${s.zoneIds.length} zone(s) become unassigned.`)) return;
    update((d) => {
      d.systems = d.systems.filter((x) => x.id !== s.id);
    });
  };

  /** Move zones into a system (or out of all systems when systemId is ""). */
  const assign = (zoneIds: string[], systemId: string) =>
    update((d) => {
      for (const s of d.systems) s.zoneIds = s.zoneIds.filter((id) => !zoneIds.includes(id));
      d.systems.find((s) => s.id === systemId)?.zoneIds.push(...zoneIds);
    });

  const area = (s: HvacSystem) =>
    s.zoneIds.reduce((sum, id) => sum + (project.zones.find((z) => z.id === id)?.floorArea ?? 0), 0);

  return (
    <div className="page">
      <SectionHeader title="Systems">
        <button onClick={add}>+ Add system</button>
      </SectionHeader>
      <p className="muted">
        Group zones into the air systems that will serve them, and systems into plants. Zone loads are calculated for
        each room on its own; system loads add the zones up at their coincident peak hour, add the outdoor air, and
        apply the diversity factors below to people, lighting and equipment. Plants add up their systems the same way.
        Systems are also exported as <code>zone_groups</code>, ready to hook up to air loops in the full editor.
      </p>

      <div className="card">
        <SectionHeader title="Systems and plants" />
        {project.systems.length === 0 ? (
          <p className="muted">No systems yet.</p>
        ) : (
          <table className="grid">
            <thead>
              <tr>
                <th>System</th>
                <th title="Systems with the same plant name roll up into one plant summary">Plant</th>
                <th>Zones</th>
                <th>Floor area ({unitLabel("area", units)})</th>
                {DIVERSITY.map((d) => (
                  <th key={d.key} title={`Fraction of the design ${d.label.toLowerCase()} gain used for system and plant loads`}>
                    {d.label} diversity
                  </th>
                ))}
                <th />
              </tr>
            </thead>
            <tbody>
              {project.systems.map((s) => (
                <tr key={s.id}>
                  <td>
                    <TextField value={s.name} onChange={(v) => edit(s.id, (x) => (x.name = v))} />
                  </td>
                  <td>
                    <TextField value={s.plant} placeholder="Plant name" onChange={(v) => edit(s.id, (x) => (x.plant = v))} list="plant-names" />
                  </td>
                  <td>{s.zoneIds.length}</td>
                  <td>{formatNumber(toDisplay("area", area(s), units))}</td>
                  {DIVERSITY.map((d) => (
                    <td key={d.key} className="diversity-input">
                      <NumberField
                        value={s.diversity[d.key] * 100}
                        min={0}
                        max={100}
                        onChange={(v) => edit(s.id, (x) => (x.diversity[d.key] = v / 100))}
                      />
                      <span className="unit">%</span>
                    </td>
                  ))}
                  <td className="row-actions">
                    <button className="link danger" onClick={() => remove(s)}>
                      Delete
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        <datalist id="plant-names">
          {plantNames.map((n) => (
            <option key={n} value={n} />
          ))}
        </datalist>
      </div>

      <div className="card">
        <SectionHeader title="Zone assignment">
          {unassigned.length > 0 && project.systems.length > 0 && (
            <select value="" onChange={(e) => e.target.value && assign(unassigned.map((z) => z.id), e.target.value)}>
              <option value="">Assign {unassigned.length} unassigned zone(s) to…</option>
              {project.systems.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.name}
                </option>
              ))}
            </select>
          )}
        </SectionHeader>
        <table className="grid">
          <thead>
            <tr>
              <th>Zone</th>
              <th>Thermal template</th>
              <th>Floor area ({unitLabel("area", units)})</th>
              <th>System</th>
            </tr>
          </thead>
          <tbody>
            {project.zones.map((z) => (
              <tr key={z.id}>
                <td>{z.name}</td>
                <td className="muted">{project.templates.find((t) => t.id === z.templateId)?.name ?? "—"}</td>
                <td>{formatNumber(toDisplay("area", z.floorArea, units))}</td>
                <td>
                  <select value={systemOf(z.id)?.id ?? ""} onChange={(e) => assign([z.id], e.target.value)}>
                    <option value="">— Unassigned —</option>
                    {project.systems.map((s) => (
                      <option key={s.id} value={s.id}>
                        {s.name}
                      </option>
                    ))}
                  </select>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
