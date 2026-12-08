import { useEffect, useState, type ReactNode } from "react";
import { useProject } from "../context";
import { formatNumber, fromDisplay, toDisplay, unitLabel, type Quantity } from "../model/units";

interface NumberFieldProps {
  value: number;
  onChange: (si: number) => void;
  quantity?: Quantity;
  min?: number;
  max?: number;
  /** Show the unit label after the input. */
  showUnit?: boolean;
  className?: string;
  title?: string;
  digits?: number;
}

/** Unit-aware numeric input. Holds raw text while editing and commits on blur or Enter. */
export function NumberField({
  value,
  onChange,
  quantity = "none",
  min,
  max,
  showUnit = false,
  className,
  title,
  digits = 4,
}: NumberFieldProps) {
  const { project } = useProject();
  const units = project.info.units;
  const display = formatNumber(toDisplay(quantity, value, units), digits);
  const [text, setText] = useState(display);
  const [editing, setEditing] = useState(false);

  useEffect(() => {
    if (!editing) setText(display);
  }, [display, editing]);

  const commit = () => {
    setEditing(false);
    const v = Number(text);
    if (text.trim() === "" || !Number.isFinite(v)) {
      setText(display);
      return;
    }
    let si = fromDisplay(quantity, v, units);
    if (min !== undefined) si = Math.max(min, si);
    if (max !== undefined) si = Math.min(max, si);
    if (si !== value) onChange(si);
    else setText(display);
  };

  return (
    <span className={`num-field ${className ?? ""}`}>
      <input
        type="text"
        inputMode="decimal"
        value={text}
        title={title}
        onFocus={(e) => {
          setEditing(true);
          e.currentTarget.select();
        }}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") e.currentTarget.blur();
          if (e.key === "Escape") {
            setText(display);
            setEditing(false);
            e.currentTarget.blur();
          }
        }}
      />
      {showUnit && quantity !== "none" && <span className="unit">{unitLabel(quantity, units)}</span>}
    </span>
  );
}

/** Text input that commits on blur so renames don't churn state on every keystroke. */
export function TextField({
  value,
  onChange,
  placeholder,
  className,
  list,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  className?: string;
  /** id of a <datalist> with suggestions. */
  list?: string;
}) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  return (
    <input
      type="text"
      className={className}
      list={list}
      value={text}
      placeholder={placeholder}
      onChange={(e) => setText(e.target.value)}
      onBlur={() => text !== value && onChange(text)}
      onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
    />
  );
}

export function Field({ label, children, hint }: { label: string; children: ReactNode; hint?: string }) {
  return (
    <label className="field">
      <span className="field-label">{label}</span>
      <span className="field-control">{children}</span>
      {hint && <span className="field-hint">{hint}</span>}
    </label>
  );
}

export function UnitLabel({ quantity }: { quantity: Quantity }) {
  const { project } = useProject();
  return <span className="unit">{unitLabel(quantity, project.info.units)}</span>;
}

export function ScheduleSelect({ value, onChange }: { value: string; onChange: (id: string) => void }) {
  const { project } = useProject();
  const missing = !project.schedules.some((s) => s.id === value);
  return (
    <select value={value} onChange={(e) => onChange(e.target.value)} className={missing ? "invalid" : ""}>
      {missing && <option value={value}>(missing schedule)</option>}
      {project.schedules.map((s) => (
        <option key={s.id} value={s.id}>
          {s.name}
        </option>
      ))}
    </select>
  );
}

export function SectionHeader({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="section-header">
      <h2>{title}</h2>
      <div className="section-actions">{children}</div>
    </div>
  );
}
