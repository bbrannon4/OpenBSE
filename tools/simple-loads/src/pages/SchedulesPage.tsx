import { useState } from "react";
import { useProject } from "../context";
import { DayProfileEditor } from "../components/DayProfileEditor";
import { Field, NumberField, SectionHeader, TextField } from "../components/fields";
import { describeSchedule, expandSchedule } from "../model/schedules";
import { newId, uniqueName } from "../model/ids";
import type { CustomScheduleDef, Project, Schedule } from "../model/types";

function scheduleUsage(p: Project, id: string): string[] {
  const uses: string[] = [];
  for (const t of p.templates) {
    const fields: [string, string][] = [
      ["lighting", t.lightingSchedule],
      ["plug loads", t.plugSchedule],
      ["process", t.processSchedule],
      ["occupancy", t.occupancySchedule],
      ["HVAC", t.hvacSchedule],
      ["infiltration", t.infiltrationSchedule],
    ];
    for (const [label, ref] of fields) if (ref === id) uses.push(`${t.name} (${label})`);
  }
  return uses;
}

export function SchedulesPage() {
  const { project, update } = useProject();
  const [selectedId, setSelectedId] = useState(project.schedules[0]?.id ?? "");
  const selected = project.schedules.find((s) => s.id === selectedId) ?? project.schedules[0];

  const edit = (mutate: (s: Schedule) => void) =>
    update((d) => {
      const s = d.schedules.find((x) => x.id === selected?.id);
      if (s) mutate(s);
    });

  const add = (kind: "simple" | "custom") => {
    const id = newId();
    const name = uniqueName(kind === "simple" ? "New Schedule" : "Custom Schedule", project.schedules.map((s) => s.name));
    update((d) => {
      d.schedules.push(
        kind === "simple"
          ? { id, name, def: { kind: "simple", startHour: 8, endHour: 18, saturday: false, sunday: false, onValue: 1, offValue: 0 } }
          : { id, name, def: { kind: "custom", ...expandSchedule(d.schedules.find((s) => s.id === "sch-operating-hours") ?? d.schedules[0]) } },
      );
    });
    setSelectedId(id);
  };

  const duplicate = () => {
    if (!selected) return;
    const id = newId();
    update((d) => {
      d.schedules.push({ ...structuredClone(selected), id, name: uniqueName(`${selected.name} copy`, d.schedules.map((s) => s.name)) });
    });
    setSelectedId(id);
  };

  const remove = () => {
    if (!selected) return;
    const uses = scheduleUsage(project, selected.id);
    if (uses.length > 0) {
      alert(`"${selected.name}" is used by:\n\n${uses.join("\n")}\n\nAssign a different schedule first.`);
      return;
    }
    update((d) => {
      d.schedules = d.schedules.filter((s) => s.id !== selected.id);
    });
    setSelectedId(project.schedules.find((s) => s.id !== selected.id)?.id ?? "");
  };

  const convertToCustom = () =>
    edit((s) => {
      s.def = { kind: "custom", ...expandSchedule(s) };
    });

  return (
    <div className="page split">
      <aside className="list-pane">
        <SectionHeader title="Schedules">
          <button onClick={() => add("simple")}>+ Hours</button>
          <button onClick={() => add("custom")}>+ Custom</button>
        </SectionHeader>
        <ul className="item-list">
          {project.schedules.map((s) => (
            <li key={s.id} className={s.id === selected?.id ? "selected" : ""} onClick={() => setSelectedId(s.id)}>
              <div>{s.name}</div>
              <div className="muted small">{describeSchedule(s)}</div>
            </li>
          ))}
        </ul>
      </aside>

      {selected && (
        <section className="detail-pane">
          <SectionHeader title={selected.name}>
            <button onClick={duplicate}>Duplicate</button>
            <button className="danger" onClick={remove}>
              Delete
            </button>
          </SectionHeader>
          <div className="card">
            <Field label="Name">
              <TextField value={selected.name} onChange={(v) => edit((s) => (s.name = v))} />
            </Field>
            {selected.def.kind === "simple" ? (
              <SimpleEditor schedule={selected} edit={edit} onConvert={convertToCustom} />
            ) : (
              <CustomEditor def={selected.def} edit={edit} />
            )}
            <p className="muted small">Used by: {scheduleUsage(project, selected.id).join(", ") || "nothing yet"}</p>
          </div>
        </section>
      )}
    </div>
  );
}

function HourSelect({ value, onChange, from, to }: { value: number; onChange: (h: number) => void; from: number; to: number }) {
  return (
    <select value={value} onChange={(e) => onChange(Number(e.target.value))}>
      {Array.from({ length: to - from + 1 }, (_, i) => from + i).map((h) => (
        <option key={h} value={h}>
          {String(h).padStart(2, "0")}:00
        </option>
      ))}
    </select>
  );
}

function SimpleEditor({
  schedule,
  edit,
  onConvert,
}: {
  schedule: Schedule;
  edit: (m: (s: Schedule) => void) => void;
  onConvert: () => void;
}) {
  const def = schedule.def;
  if (def.kind !== "simple") return null;
  const setDef = <K extends keyof typeof def>(k: K, v: (typeof def)[K]) =>
    edit((s) => {
      if (s.def.kind === "simple") s.def[k] = v;
    });
  const preview = expandSchedule(schedule);

  return (
    <>
      <p className="muted small">On during operating hours, off otherwise. Weekdays are Monday–Friday.</p>
      <div className="inline-fields">
        <Field label="On from">
          <HourSelect value={def.startHour} from={0} to={23} onChange={(h) => setDef("startHour", h)} />
        </Field>
        <Field label="Off at">
          <HourSelect value={def.endHour} from={1} to={24} onChange={(h) => setDef("endHour", h)} />
        </Field>
        <Field label="On value">
          <NumberField value={def.onValue} min={0} max={1} onChange={(v) => setDef("onValue", v)} />
        </Field>
        <Field label="Off value">
          <NumberField value={def.offValue} min={0} max={1} onChange={(v) => setDef("offValue", v)} />
        </Field>
      </div>
      <div className="inline-fields">
        <label className="check">
          <input type="checkbox" checked={def.saturday} onChange={(e) => setDef("saturday", e.target.checked)} /> Also on Saturday
        </label>
        <label className="check">
          <input type="checkbox" checked={def.sunday} onChange={(e) => setDef("sunday", e.target.checked)} /> Also on Sunday
        </label>
      </div>
      <div className="profile-preview">
        <MiniProfile label="Weekday" profile={preview.weekday} />
        <MiniProfile label="Saturday" profile={preview.saturday} />
        <MiniProfile label="Sunday" profile={preview.sunday} />
      </div>
      <button onClick={onConvert}>Convert to custom hourly schedule…</button>
    </>
  );
}

function MiniProfile({ label, profile }: { label: string; profile: number[] }) {
  return (
    <div className="mini-profile">
      <span className="muted small">{label}</span>
      <div className="mini-bars">
        {profile.map((v, h) => (
          <div key={h} className="mini-bar" style={{ height: `${v * 100}%` }} title={`${h}:00 → ${v}`} />
        ))}
      </div>
    </div>
  );
}

function CustomEditor({ def, edit }: { def: CustomScheduleDef; edit: (m: (s: Schedule) => void) => void }) {
  const setDay = (day: "weekday" | "saturday" | "sunday", profile: number[]) =>
    edit((s) => {
      if (s.def.kind === "custom") s.def[day] = profile;
    });
  const copyWeekday = (day: "saturday" | "sunday") => setDay(day, [...def.weekday]);
  return (
    <>
      <p className="muted small">Click or drag on the bars to set hourly values (0–1). Hold Shift to snap to 0, 0.5 or 1.</p>
      <DayProfileEditor label="Weekday (Mon–Fri)" profile={def.weekday} onChange={(p) => setDay("weekday", p)} />
      <DayProfileEditor label="Saturday" profile={def.saturday} onChange={(p) => setDay("saturday", p)} />
      <button className="link" onClick={() => copyWeekday("saturday")}>
        Copy weekday → Saturday
      </button>
      <DayProfileEditor label="Sunday / holiday" profile={def.sunday} onChange={(p) => setDay("sunday", p)} />
      <button className="link" onClick={() => copyWeekday("sunday")}>
        Copy weekday → Sunday
      </button>
    </>
  );
}
