import { useRef } from "react";

const SIZE = 180;
const C = SIZE / 2;
const R = 70;

/**
 * True north is up. The arrow shows project north, rotated clockwise by
 * `angle`. Drag anywhere on the dial to set it.
 */
export function CompassDial({ angle, onChange }: { angle: number; onChange: (deg: number) => void }) {
  const ref = useRef<SVGSVGElement>(null);
  const dragging = useRef(false);

  const setFromEvent = (e: React.PointerEvent) => {
    const svg = ref.current;
    if (!svg) return;
    const rect = svg.getBoundingClientRect();
    const dx = e.clientX - (rect.left + rect.width / 2);
    const dy = e.clientY - (rect.top + rect.height / 2);
    let deg = (Math.atan2(dx, -dy) * 180) / Math.PI;
    if (deg < 0) deg += 360;
    const snap = e.shiftKey ? 15 : 1;
    onChange((Math.round(deg / snap) * snap) % 360);
  };

  const ticks = Array.from({ length: 36 }, (_, i) => i * 10);

  return (
    <svg
      ref={ref}
      className="compass"
      width={SIZE}
      height={SIZE}
      viewBox={`0 0 ${SIZE} ${SIZE}`}
      onPointerDown={(e) => {
        dragging.current = true;
        e.currentTarget.setPointerCapture(e.pointerId);
        setFromEvent(e);
      }}
      onPointerMove={(e) => dragging.current && setFromEvent(e)}
      onPointerUp={() => (dragging.current = false)}
    >
      <circle cx={C} cy={C} r={R} className="compass-ring" />
      {ticks.map((t) => {
        const a = (t * Math.PI) / 180;
        const inner = t % 90 === 0 ? R - 10 : R - 5;
        return (
          <line
            key={t}
            x1={C + inner * Math.sin(a)}
            y1={C - inner * Math.cos(a)}
            x2={C + R * Math.sin(a)}
            y2={C - R * Math.cos(a)}
            className="compass-tick"
          />
        );
      })}
      {(["N", "E", "S", "W"] as const).map((l, i) => {
        const a = (i * Math.PI) / 2;
        return (
          <text key={l} x={C + (R + 12) * Math.sin(a)} y={C - (R + 12) * Math.cos(a) + 4} className="compass-label">
            {l}
          </text>
        );
      })}
      <g transform={`rotate(${angle} ${C} ${C})`}>
        <rect x={C - 26} y={C - 16} width={52} height={32} className="compass-building" />
        <line x1={C} y1={C} x2={C} y2={C - R + 14} className="compass-arrow" />
        <polygon points={`${C},${C - R + 6} ${C - 7},${C - R + 20} ${C + 7},${C - R + 20}`} className="compass-arrowhead" />
        <text x={C} y={C + 4} className="compass-pn">
          PN
        </text>
      </g>
    </svg>
  );
}
