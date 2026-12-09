import { useEffect, useRef, useState, type ReactNode } from "react";
import { STAGES, stageOf, type Stage, type ViewId } from "../lib/navigation";

/** The three stage buttons in the header: Model, Run, Results. */
export function StageSwitch({ view, onSelectStage }: { view: ViewId; onSelectStage: (s: Stage) => void }) {
  const current = stageOf(view);
  return (
    <nav className="stage-switch" aria-label="Stage">
      {STAGES.map((s) => (
        <button
          key={s.key}
          className={`stage-btn stage-${s.key} ${current === s.key ? "active" : ""}`}
          onClick={() => onSelectStage(s.key)}
          title={s.title}
          aria-pressed={current === s.key}
        >
          {s.label}
        </button>
      ))}
    </nav>
  );
}

/** The current stage's pages, with an optional slot on the right. */
export function SubTabs({ view, onSelect, right }: { view: ViewId; onSelect: (v: ViewId) => void; right?: ReactNode }) {
  const stage = STAGES.find((s) => s.key === stageOf(view))!;
  return (
    <div className={`sub-tabs sub-tabs-${stage.key}`}>
      <nav className="sub-tab-list" aria-label={`${stage.label} pages`}>
        {stage.pages.map((p) => (
          <button
            key={p.id}
            className={`sub-tab ${view === p.id ? "active" : ""}`}
            onClick={() => onSelect(p.id)}
            title={p.title}
          >
            {p.label}
          </button>
        ))}
      </nav>
      {right && <div className="sub-tabs-right">{right}</div>}
    </div>
  );
}

interface OpenMenuItem {
  label: string;
  hint: string;
  onClick: () => void;
}

/** One "Open" button for project folders, models and results files. */
export function OpenMenu({ items }: { items: OpenMenuItem[] }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent | KeyboardEvent) => {
      if (e instanceof KeyboardEvent ? e.key === "Escape" : !ref.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("mousedown", close);
      document.removeEventListener("keydown", close);
    };
  }, [open]);

  return (
    <div className="open-menu" ref={ref}>
      <button className="btn-header" onClick={() => setOpen((o) => !o)} aria-haspopup="menu" aria-expanded={open}>
        Open ▾
      </button>
      {open && (
        <div className="open-menu-list" role="menu">
          {items.map((it) => (
            <button
              key={it.label}
              role="menuitem"
              className="open-menu-item"
              onClick={() => {
                setOpen(false);
                it.onClick();
              }}
            >
              <span>{it.label}</span>
              <span className="open-menu-hint">{it.hint}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
