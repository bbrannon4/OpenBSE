import { useRef, useState } from "react";
import type { DayProfile } from "../model/types";

const STEP = 0.05;

/**
 * 24-hour bar editor. Click or drag across bars to paint values; the value
 * comes from the pointer height. Hold Shift to snap to 0 / 0.5 / 1.
 */
export function DayProfileEditor({
  label,
  profile,
  onChange,
}: {
  label: string;
  profile: DayProfile;
  onChange: (p: DayProfile) => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [draft, setDraft] = useState<DayProfile | null>(null);
  const [hover, setHover] = useState<number | null>(null);
  const shown = draft ?? profile;

  const valueAt = (e: React.PointerEvent): { hour: number; value: number } | null => {
    const el = ref.current;
    if (!el) return null;
    const rect = el.getBoundingClientRect();
    const hour = Math.floor(((e.clientX - rect.left) / rect.width) * 24);
    if (hour < 0 || hour > 23) return null;
    const raw = 1 - (e.clientY - rect.top) / rect.height;
    const step = e.shiftKey ? 0.5 : STEP;
    const value = Math.min(1, Math.max(0, Math.round(raw / step) * step));
    return { hour, value: Number(value.toFixed(2)) };
  };

  const paint = (e: React.PointerEvent, base: DayProfile) => {
    const hit = valueAt(e);
    if (!hit) return base;
    const next = [...base];
    next[hit.hour] = hit.value;
    setDraft(next);
    return next;
  };

  return (
    <div className="day-editor">
      <div className="day-editor-head">
        <strong>{label}</strong>
        <span className="muted">
          {hover !== null
            ? `${String(hover).padStart(2, "0")}:00–${String(hover + 1).padStart(2, "0")}:00 → ${shown[hover]}`
            : `Peak ${Math.max(...shown)}, average ${(shown.reduce((a, b) => a + b, 0) / 24).toFixed(2)}`}
        </span>
      </div>
      <div
        ref={ref}
        className="day-bars"
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          paint(e, profile);
        }}
        onPointerMove={(e) => {
          const hit = valueAt(e);
          setHover(hit ? hit.hour : null);
          if (draft) paint(e, draft);
        }}
        onPointerUp={() => {
          if (draft) onChange(draft);
          setDraft(null);
        }}
        onPointerLeave={() => setHover(null)}
      >
        {shown.map((v, h) => (
          <div key={h} className={`day-bar ${hover === h ? "hover" : ""}`}>
            <div className="day-bar-fill" style={{ height: `${v * 100}%` }} />
          </div>
        ))}
      </div>
      <div className="day-axis">
        {[0, 6, 12, 18, 24].map((h) => (
          <span key={h}>{h}</span>
        ))}
      </div>
    </div>
  );
}
