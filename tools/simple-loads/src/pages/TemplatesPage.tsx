import { useState, type ReactNode } from "react";
import { useProject } from "../context";
import { Field, NumberField, ScheduleSelect, SectionHeader, TextField, UnitLabel } from "../components/fields";
import { newId, uniqueName } from "../model/ids";
import { defaultTemplates } from "../model/defaults";
import { describeWindows, onWindows } from "../model/schedules";
import type { InfiltrationMethod, ThermalTemplate } from "../model/types";
import type { Quantity } from "../model/units";

type NumericKey = {
  [K in keyof ThermalTemplate]: ThermalTemplate[K] extends number ? K : never;
}[keyof ThermalTemplate];
type ScheduleKey =
  | "lightingSchedule"
  | "plugSchedule"
  | "processSchedule"
  | "occupancySchedule"
  | "hvacSchedule"
  | "infiltrationSchedule";

export function TemplatesPage() {
  const { project, update } = useProject();
  const [selectedId, setSelectedId] = useState(project.templates[0]?.id ?? "");
  const t = project.templates.find((x) => x.id === selectedId) ?? project.templates[0];

  const edit = (mutate: (t: ThermalTemplate) => void) =>
    update((d) => {
      const x = d.templates.find((y) => y.id === t?.id);
      if (x) mutate(x);
    });

  const add = () => {
    const id = newId();
    const base = defaultTemplates()[0];
    update((d) => {
      d.templates.push({ ...base, id, name: uniqueName("New Template", d.templates.map((x) => x.name)) });
    });
    setSelectedId(id);
  };

  const duplicate = () => {
    if (!t) return;
    const id = newId();
    update((d) => {
      d.templates.push({ ...structuredClone(t), id, name: uniqueName(`${t.name} copy`, d.templates.map((x) => x.name)) });
    });
    setSelectedId(id);
  };

  const remove = () => {
    if (!t) return;
    const users = project.zones.filter((z) => z.templateId === t.id);
    if (users.length > 0) {
      alert(`"${t.name}" is assigned to ${users.length} zone(s). Reassign them first.`);
      return;
    }
    update((d) => {
      d.templates = d.templates.filter((x) => x.id !== t.id);
    });
    setSelectedId(project.templates.find((x) => x.id !== t.id)?.id ?? "");
  };

  const zoneCount = (id: string) => project.zones.filter((z) => z.templateId === id).length;

  return (
    <div className="page split">
      <aside className="list-pane">
        <SectionHeader title="Thermal templates">
          <button onClick={add}>+ Add</button>
        </SectionHeader>
        <ul className="item-list">
          {project.templates.map((x) => (
            <li key={x.id} className={x.id === t?.id ? "selected" : ""} onClick={() => setSelectedId(x.id)}>
              <div>{x.name}</div>
              <div className="muted small">{zoneCount(x.id)} zone(s)</div>
            </li>
          ))}
        </ul>
      </aside>
      {t && <TemplateForm t={t} edit={edit} onDuplicate={duplicate} onDelete={remove} />}
    </div>
  );
}

function TemplateForm({
  t,
  edit,
  onDuplicate,
  onDelete,
}: {
  t: ThermalTemplate;
  edit: (m: (t: ThermalTemplate) => void) => void;
  onDuplicate: () => void;
  onDelete: () => void;
}) {
  const { project } = useProject();
  const num = (key: NumericKey, quantity: Quantity, label: string, min = 0) => (
    <Field label={label}>
      <NumberField value={t[key]} quantity={quantity} min={min} onChange={(v) => edit((x) => (x[key] = v))} />
      {quantity !== "none" && <UnitLabel quantity={quantity} />}
    </Field>
  );
  const temp = (key: NumericKey, label: string) => (
    <Field label={label}>
      <NumberField value={t[key]} quantity="temperature" onChange={(v) => edit((x) => (x[key] = v))} />
      <UnitLabel quantity="temperature" />
    </Field>
  );
  const sched = (key: ScheduleKey, label = "Schedule") => (
    <Field label={label}>
      <ScheduleSelect value={t[key]} onChange={(id) => edit((x) => (x[key] = id))} />
    </Field>
  );

  const hvac = project.schedules.find((s) => s.id === t.hvacSchedule);
  const windows = hvac ? onWindows(hvac) : [];
  const windowText = windows.length === 0 ? "never (unoccupied setpoints all the time)" : describeWindows(windows);

  const infilQuantity: Quantity = t.infiltrationMethod === "ach" ? "none" : "flowPerArea";

  return (
    <section className="detail-pane">
      <SectionHeader title={t.name}>
        <button onClick={onDuplicate}>Duplicate</button>
        <button className="danger" onClick={onDelete}>
          Delete
        </button>
      </SectionHeader>
      <div className="card">
        <Field label="Template name">
          <TextField value={t.name} onChange={(v) => edit((x) => (x.name = v))} />
        </Field>
      </div>
      <div className="template-grid">
        <Group title="Setpoints" wide>
          <div className="four-col">
            {temp("heatingSetpoint", "Occupied heating")}
            {temp("coolingSetpoint", "Occupied cooling")}
            {temp("unoccHeatingSetpoint", "Setback heating")}
            {temp("unoccCoolingSetpoint", "Setback cooling")}
          </div>
          {sched("hvacSchedule", "HVAC schedule")}
          <p className="muted small">
            Occupied setpoints and ventilation apply {windowText}. All other hours, including weekends and holidays
            when the schedule is off, use the setback setpoints.
          </p>
        </Group>
        <Group title="Lighting">
          {num("lightingDensity", "powerDensity", "Power density")}
          {sched("lightingSchedule")}
        </Group>
        <Group title="Plug loads">
          {num("plugDensity", "powerDensity", "Power density")}
          {sched("plugSchedule")}
        </Group>
        <Group title="Process equipment">
          {num("processDensity", "powerDensity", "Power density")}
          {sched("processSchedule")}
        </Group>
        <Group title="Occupancy">
          <Field label="Density" hint="0 = unoccupied">
            <NumberField
              value={t.areaPerPerson}
              quantity="areaPerPerson"
              min={0}
              onChange={(v) => edit((x) => (x.areaPerPerson = v))}
            />
            <UnitLabel quantity="areaPerPerson" />
          </Field>
          {num("sensiblePerPerson", "heatPerPerson", "Sensible heat")}
          {num("latentPerPerson", "heatPerPerson", "Latent heat")}
          {sched("occupancySchedule")}
        </Group>
        <Group title="Ventilation (outdoor air)">
          {num("oaPerPerson", "flowPerPerson", "Per person (Rp)")}
          {num("oaPerArea", "flowPerArea", "Per area (Ra)")}
          <Field label="Air changes">
            <NumberField value={t.oaAch} quantity="none" min={0} onChange={(v) => edit((x) => (x.oaAch = v))} />
            <span className="unit">ACH</span>
          </Field>
          <p className="muted small">
            The rates are added together and supplied during HVAC hours. For ASHRAE 62.1, use Rp + Ra. For an
            air-change requirement such as ASHRAE 170, set Rp and Ra to 0.
          </p>
        </Group>
        <Group title="Infiltration">
          <Field label="Method">
            <select
              value={t.infiltrationMethod}
              onChange={(e) =>
                edit((x) => {
                  x.infiltrationMethod = e.target.value as InfiltrationMethod;
                })
              }
            >
              <option value="per_exterior_wall_area">Per exterior wall area</option>
              <option value="per_floor_area">Per floor area</option>
              <option value="ach">Air changes per hour</option>
            </select>
          </Field>
          <Field label="Rate">
            <NumberField
              value={t.infiltrationRate}
              quantity={infilQuantity}
              min={0}
              onChange={(v) => edit((x) => (x.infiltrationRate = v))}
            />
            {t.infiltrationMethod === "ach" ? <span className="unit">ACH</span> : <UnitLabel quantity="flowPerArea" />}
          </Field>
          {sched("infiltrationSchedule")}
        </Group>
      </div>
    </section>
  );
}

function Group({ title, wide, children }: { title: string; wide?: boolean; children: ReactNode }) {
  return (
    <div className={wide ? "card wide" : "card"}>
      <h3>{title}</h3>
      {children}
    </div>
  );
}
