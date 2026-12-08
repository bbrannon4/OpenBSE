import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useProject } from "../context";
import { SectionHeader } from "../components/fields";
import { designLoadsFileName, yamlFileName } from "../model/export";
import {
  LATENT_ROWS,
  SENSIBLE_ROWS,
  monthName,
  parseDesignLoads,
  peakTimeLabel,
  type CoolingPeak,
  type DesignLoadsResults,
  type Diversity,
  type HeatingPeak,
  type LoadedResults,
} from "../model/designLoads";
import { W_PER_TON } from "../model/results";
import type { UnitSystem } from "../model/types";
import { formatNumber, toDisplay, unitLabel, type Quantity } from "../model/units";
import { errorText, isDesktop, openFolder } from "../platform";

type View = "zones" | "systems" | "plants";
type GainKind = "sensible" | "latent";

/** Sensible/latent choice for the load breakdowns, shared so it sticks while flipping between items. */
const GainKindContext = createContext<[GainKind, (k: GainKind) => void]>(["sensible", () => {}]);

export function OutputsPage() {
  const { results, setResults, run, startRun } = useProject();
  const [view, setView] = useState<View>("zones");
  const gainKind = useState<GainKind>("sensible");
  const fileInput = useRef<HTMLInputElement>(null);
  const running = run.status === "running";

  const load = async (file: File) => {
    try {
      setResults(parseDesignLoads(await file.text(), file.name));
    } catch (e) {
      alert(`Couldn't read ${file.name}: ${errorText(e)}`);
    }
  };

  return (
    <div
      className="page"
      onDragOver={(e) => e.preventDefault()}
      onDrop={(e) => {
        e.preventDefault();
        const f = e.dataTransfer.files[0];
        if (f) void load(f);
      }}
    >
      <SectionHeader title="Design loads">
        {results && <span className="muted small">{results.fileName}</span>}
        <button
          className="primary"
          disabled={!isDesktop || running}
          onClick={() => void startRun()}
          title={
            isDesktop
              ? "Calculate ASHRAE heating and cooling design loads with OpenBSE"
              : "Running needs the Simple Loads desktop app"
          }
        >
          {running ? "Running…" : "▶ Run design loads"}
        </button>
        <button disabled={running} onClick={() => fileInput.current?.click()}>
          Load results…
        </button>
        <input
          ref={fileInput}
          type="file"
          accept=".json"
          hidden
          onChange={(e) => {
            const f = e.target.files?.[0];
            if (f) void load(f);
            e.target.value = "";
          }}
        />
        {results && (
          <div className="segmented">
            {(["zones", "systems", "plants"] as const).map((v) => (
              <button key={v} className={view === v ? "active" : ""} onClick={() => setView(v)}>
                {v[0].toUpperCase() + v.slice(1)}
              </button>
            ))}
          </div>
        )}
      </SectionHeader>
      <RunStatus />
      {!results ? (
        running ? null : <HowTo />
      ) : (
        <GainKindContext.Provider value={gainKind}>
          <Conditions data={results.data} />
          <NameMismatch results={results} />
          {view === "zones" && <ZonesView data={results.data} />}
          {view === "systems" && <SystemsView data={results.data} />}
          {view === "plants" && <PlantsView data={results.data} />}
        </GainKindContext.Provider>
      )}
    </div>
  );
}

function RunStatus() {
  const { run, showChecks } = useProject();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (run.status !== "running") return;
    const t = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(t);
  }, [run.status]);

  const folderLink = (folder: string) => (
    <button className="link-button" onClick={() => openFolder(folder).catch((e) => alert(errorText(e)))}>
      Open run folder
    </button>
  );

  switch (run.status) {
    case "idle":
      return null;
    case "running":
      return (
        <div className="card">
          Calculating design loads… {Math.max(0, Math.round((now - run.startedAt) / 1000))} s
        </div>
      );
    case "error":
      return (
        <div className="card run-error">
          <strong>{run.invalid ? "Can't run yet." : "Run failed."}</strong>
          {run.invalid ? (
            <p>
              {run.message}{" "}
              <button className="link" onClick={showChecks}>
                Show the problems
              </button>
            </p>
          ) : (
            <pre className="mono">{run.message}</pre>
          )}
        </div>
      );
    case "done":
      return (
        <details className="run-log muted small">
          <summary>
            Ran with OpenBSE in {formatNumber(run.seconds, 2)} s · {folderLink(run.folder)}
          </summary>
          <div>Engine: {run.engine}</div>
          <pre className="mono">{run.log.trim() || "(no output)"}</pre>
        </details>
      );
  }
}

function HowTo() {
  const { project } = useProject();
  const weather = project.info.weatherFile.trim();
  const steps = (
    <>
      <li>Enter the design conditions on the Project page.</li>
      <li>
        Group zones into systems and plants on the Systems page, with diversity factors if needed. Without systems,
        all zones are summed as one "Building" system.
      </li>
    </>
  );
  const method = (
    <p className="muted small">
      Zone loads: steady-state heating at the heating design dry-bulb (no sun or internal gains), and a clear-sky
      cooling design day for each month with ASHRAE daily temperature and solar profiles. System loads add outdoor air
      and apply diversity, summing zones at the coincident peak hour.
    </p>
  );
  if (isDesktop) {
    return (
      <div className="card">
        <h3>Getting results</h3>
        <ol className="steps">
          {steps}
          <li>
            Press <em>▶ Run design loads</em>. It takes a few seconds.
          </li>
          <li>
            Or use <em>Load results…</em> to view <code>{designLoadsFileName(project)}</code> from an earlier run.
          </li>
        </ol>
        {method}
        <p className="muted small">Results aren't saved with the project; run again after reopening it.</p>
      </div>
    );
  }
  return (
    <div className="card">
      <h3>Getting results</h3>
      <p className="muted small">
        Running needs the Simple Loads desktop app. In the browser, run the engine yourself and load the results.
      </p>
      <ol className="steps">
        {steps}
        <li>
          Use <b>Export OpenBSE</b> (<code>{yamlFileName(project)}</code>) and run it:
          <pre className="mono">
            openbse {yamlFileName(project)}
            {weather ? ` -w ${weather}` : ""}
          </pre>
        </li>
        <li>
          Load <code>{designLoadsFileName(project)}</code> from the same folder with <em>Load results…</em>, or drop it
          on this page.
        </li>
      </ol>
      {method}
      <p className="muted small">Results stay in this browser tab and aren't saved with the project.</p>
    </div>
  );
}

function NameMismatch({ results }: { results: LoadedResults }) {
  const { project } = useProject();
  const names = project.zones.filter((z) => z.conditioned).map((z) => z.name.trim());
  const got = results.data.zones.map((z) => z.name);
  const missing = names.filter((n) => !got.includes(n));
  const extra = got.filter((n) => !names.includes(n));
  if (missing.length === 0 && extra.length === 0) return null;
  return (
    <div className="card notice">
      These results don't match the current zones. Run again after renaming or adding zones.
      {missing.length > 0 && <div className="small">No results for: {missing.join(", ")}</div>}
      {extra.length > 0 && <div className="small">Not in the project: {extra.join(", ")}</div>}
    </div>
  );
}

// ── Formatting ──────────────────────────────────────────────────────────────

function useFmt() {
  const { project } = useProject();
  const u: UnitSystem = project.info.units;
  const num = (q: Quantity, si: number, digits = 3) => formatNumber(toDisplay(q, si, u), digits);
  return {
    units: u,
    num,
    powerUnit: unitLabel("power", u),
    power: (w: number) => `${num("power", w)} ${unitLabel("power", u)}`,
    tons: (w: number) => `${formatNumber(w / W_PER_TON, 3)} tons`,
    density: (w: number, area: number) =>
      area > 0 ? `${num("loadDensity", w / area)} ${unitLabel("loadDensity", u)}` : "—",
    perTon: (w: number, area: number) =>
      w > 0 ? `${formatNumber(toDisplay("area", area, u) / (w / W_PER_TON), 3)} ft²/ton` : "—",
    temp: (c: number) => `${num("temperature", c)} ${unitLabel("temperature", u)}`,
    area: (m2: number) => `${formatNumber(toDisplay("area", m2, u))} ${unitLabel("area", u)}`,
    flow: (m3s: number) => `${num("airflow", m3s)} ${unitLabel("airflow", u)}`,
  };
}

function pct(v: number): string {
  return `${formatNumber(v * 100, 3)}%`;
}

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

// ── Conditions ──────────────────────────────────────────────────────────────

const SOURCE_LABEL: Record<string, string> = {
  weather_file: "other months shifted from the weather file's monthly pattern",
  custom: "custom monthly conditions",
  peak_month_only: "peak month only",
};

function Conditions({ data }: { data: DesignLoadsResults }) {
  const f = useFmt();
  const c = data.conditions;
  const peak = c.cooling_days.reduce((a, d) => (d.dry_bulb > a.dry_bulb ? d : a), c.cooling_days[0]);
  return (
    <>
      {data.warnings.length > 0 && (
        <div className="card notice">
          <strong>Engine warnings</strong>
          <ul className="small">
            {data.warnings.map((w, i) => (
              <li key={i}>{w}</li>
            ))}
          </ul>
        </div>
      )}
      <details className="card conditions">
        <summary>
          <strong>Design conditions</strong>{" "}
          <span className="muted small">
            Heating {f.temp(c.heating_dry_bulb)} · Cooling{" "}
            {peak ? `${f.temp(peak.dry_bulb)} DB / ${f.temp(peak.wet_bulb)} MCWB (${monthName(peak.month)})` : "—"} ·{" "}
            {SOURCE_LABEL[c.monthly_source] ?? c.monthly_source}
          </span>
        </summary>
        <dl className="stats">
          <dt>Site</dt>
          <dd>
            {formatNumber(data.site.latitude, 5)}°, {formatNumber(data.site.longitude, 5)}° · elevation{" "}
            {f.num("length", data.site.elevation)} {unitLabel("length", f.units)} · UTC
            {data.site.time_zone >= 0 ? "+" : ""}
            {data.site.time_zone}
          </dd>
          <dt>Heating</dt>
          <dd>
            {f.temp(c.heating_dry_bulb)}, steady state, no sun or internal gains (ground temperatures for{" "}
            {monthName(c.heating_month)})
          </dd>
          <dt>Room humidity</dt>
          <dd>{formatNumber(c.room_relative_humidity, 3)}% RH at the cooling setpoint (latent loads)</dd>
        </dl>
        <div className="table-scroll">
          <table className="grid compact">
            <thead>
              <tr>
                <th>Cooling day</th>
                {c.cooling_days.map((d) => (
                  <th key={d.month}>{monthName(d.month)}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Dry-bulb ({unitLabel("temperature", f.units)})</td>
                {c.cooling_days.map((d) => (
                  <td key={d.month}>{f.num("temperature", d.dry_bulb)}</td>
                ))}
              </tr>
              <tr>
                <td>Wet-bulb ({unitLabel("temperature", f.units)})</td>
                {c.cooling_days.map((d) => (
                  <td key={d.month}>{f.num("temperature", d.wet_bulb)}</td>
                ))}
              </tr>
              <tr>
                <td>Daily range ({unitLabel("temperatureDifference", f.units)})</td>
                {c.cooling_days.map((d) => (
                  <td key={d.month}>{f.num("temperatureDifference", d.daily_range)}</td>
                ))}
              </tr>
            </tbody>
          </table>
        </div>
      </details>
    </>
  );
}

// ── Shared pieces ───────────────────────────────────────────────────────────

function Carousel({
  names,
  index,
  onChange,
  children,
}: {
  names: string[];
  index: number;
  onChange: (i: number) => void;
  children?: ReactNode;
}) {
  const n = names.length;
  return (
    <div className="carousel">
      <button onClick={() => onChange((index - 1 + n) % n)} disabled={n < 2} title="Previous">
        ◀
      </button>
      <select value={index} onChange={(e) => onChange(Number(e.target.value))}>
        {names.map((name, i) => (
          <option key={i} value={i}>
            {name}
          </option>
        ))}
      </select>
      <button onClick={() => onChange((index + 1) % n)} disabled={n < 2} title="Next">
        ▶
      </button>
      <span className="muted small">
        {index + 1} of {n}
      </span>
      {children}
    </div>
  );
}

function CoolingCard({ peak, area }: { peak: CoolingPeak; area: number }) {
  const f = useFmt();
  return (
    <div className="peak-card cool">
      <h4>Cooling peak</h4>
      {peak.total <= 0 ? (
        <div className="muted">No cooling load</div>
      ) : (
        <>
          <div className="big">{f.power(peak.total)}</div>
          <dl className="stats">
            <dt>Sensible / latent</dt>
            <dd>
              {f.power(peak.sensible)} / {f.power(peak.latent)}
            </dd>
            {f.units === "IP" && (
              <>
                <dt>Tons</dt>
                <dd>
                  {f.tons(peak.total)} · {f.perTon(peak.total, area)}
                </dd>
              </>
            )}
            <dt>Load density</dt>
            <dd>{f.density(peak.total, area)}</dd>
            <dt>When</dt>
            <dd>{peakTimeLabel(peak.month, peak.hour)} (hour ending)</dd>
            <dt>Outdoor air</dt>
            <dd>
              {f.temp(peak.outdoor_dry_bulb)} DB / {f.temp(peak.outdoor_wet_bulb)} WB
            </dd>
          </dl>
        </>
      )}
    </div>
  );
}

function HeatingCard({ peak, area }: { peak: HeatingPeak; area: number }) {
  const f = useFmt();
  return (
    <div className="peak-card heat">
      <h4>Heating peak</h4>
      {peak.load <= 0 ? (
        <div className="muted">No heating load</div>
      ) : (
        <>
          <div className="big">{f.power(peak.load)}</div>
          <dl className="stats">
            <dt>Load density</dt>
            <dd>{f.density(peak.load, area)}</dd>
            <dt>Condition</dt>
            <dd>Steady state, no sun or internal gains</dd>
            <dt>Outdoor air</dt>
            <dd>{f.temp(peak.outdoor_dry_bulb)}</dd>
          </dl>
        </>
      )}
    </div>
  );
}

interface BreakdownRow {
  key: string;
  label: string;
  cooling: number;
  /** Undefined for latent rows: heating is sensible only. */
  heating?: number;
}

/**
 * What makes up each peak. Cooling values are gains to the space (negative =
 * loss); heating values are losses from the space (negative = gain), so each
 * column adds up to its peak load.
 */
function Breakdown({ cooling, heating, note }: { cooling: CoolingPeak; heating: HeatingPeak; note?: string }) {
  const f = useFmt();
  const [kind, setKind] = useContext(GainKindContext);
  const latent = kind === "latent";

  const all: BreakdownRow[] = latent
    ? LATENT_ROWS.map((r) => ({ key: r.key, label: r.label, cooling: cooling.latent_components[r.key] }))
    : SENSIBLE_ROWS.map((r) => ({
        key: r.key,
        label: r.label,
        cooling: cooling.components[r.key],
        heating: -heating.components[r.key],
      }));
  const rows = all.filter((r) => Math.abs(r.cooling) >= 0.5 || Math.abs(r.heating ?? 0) >= 0.5);
  const values = rows.flatMap((r) => (r.heating === undefined ? [r.cooling] : [r.cooling, r.heating]));
  const axis = barAxis(values);
  // Sub-watt residuals (e.g. adiabatic interior surfaces) would print as "-0.0000562".
  const val = (v: number) => (Math.abs(v) < 0.5 ? "0" : formatNumber(toDisplay("power", v, f.units), 3));
  const cols = latent ? 3 : 5;

  return (
    <div className="breakdown">
      <div className="breakdown-head">
        <h4 className="table-title">
          Load components at the peak ({f.powerUnit})
          {note && <span className="muted small"> · {note}</span>}
        </h4>
        <div className="segmented small" title="Which part of the load to break down">
          {(["sensible", "latent"] as const).map((k) => (
            <button key={k} className={kind === k ? "active" : ""} onClick={() => setKind(k)}>
              {k === "sensible" ? "Sensible" : "Latent"}
            </button>
          ))}
        </div>
      </div>
      <div className="table-scroll">
        <table className="grid compact breakdown-table">
          <thead>
            <tr>
              <th>Component</th>
              <th title="Heat gain to the space at the cooling peak hour">Cooling</th>
              <th className="bar-cell" />
              {!latent && (
                <>
                  <th title="Heat loss from the space at heating design conditions">Heating</th>
                  <th className="bar-cell" />
                </>
              )}
            </tr>
          </thead>
          <tbody>
            {rows.length === 0 && (
              <tr>
                <td colSpan={cols} className="muted">
                  No {kind} load.
                </td>
              </tr>
            )}
            {rows.map((r) => (
              <tr key={r.key}>
                <td>{r.label}</td>
                <td>{val(r.cooling)}</td>
                <td className="bar-cell">
                  <DivergingBar value={r.cooling} axis={axis} kind={latent ? "latent" : "cool"} />
                </td>
                {r.heating !== undefined && (
                  <>
                    <td>{val(r.heating)}</td>
                    <td className="bar-cell">
                      <DivergingBar value={r.heating} axis={axis} kind="heat" />
                    </td>
                  </>
                )}
              </tr>
            ))}
            <tr className="subtotal">
              <td>{latent ? "Latent total" : "Sensible total"}</td>
              <td>{val(latent ? cooling.latent : cooling.sensible)}</td>
              <td />
              {!latent && (
                <>
                  <td>{val(heating.load)}</td>
                  <td />
                </>
              )}
            </tr>
          </tbody>
        </table>
      </div>
      <p className="muted small">
        {latent ? (
          <>
            Moisture gains at the cooling peak, at the design room humidity. Heating is sensible only (no
            humidification load). Negative = moisture removed from the space.
          </>
        ) : (
          <>
            Cooling: positive = heat gain to the space. Heating: positive = heat loss. Bars left of the line are negative.
            Surface terms are the heat reaching the inside face, so they include the fabric's thermal storage; "Other"
            is the remainder (stored heat in air and furnishings, radiant exchange).
          </>
        )}
      </p>
    </div>
  );
}

/** Shared scale for a set of bars: where zero sits (0–1 across the cell) and the total span. */
interface BarAxis {
  zero: number;
  span: number;
}

function barAxis(values: number[]): BarAxis {
  const pos = Math.max(0, ...values);
  const neg = Math.max(0, ...values.map((v) => -v));
  const span = Math.max(1e-9, pos + neg);
  return { zero: neg / span, span };
}

function DivergingBar({ value, axis, kind }: { value: number; axis: BarAxis; kind: "cool" | "heat" | "latent" }) {
  const width = Math.abs(value) / axis.span;
  const left = value >= 0 ? axis.zero : axis.zero - width;
  return (
    <span className="hbar-track">
      {axis.zero > 0 && <span className="hbar-zero" style={{ left: `${axis.zero * 100}%` }} />}
      <span
        className={`hbar ${kind}${value < 0 ? " negative" : ""}`}
        style={{ left: `${left * 100}%`, width: `${width * 100}%` }}
      />
    </span>
  );
}

function Profile({ peak }: { peak: CoolingPeak }) {
  const f = useFmt();
  const s = peak.profile_sensible;
  const l = peak.profile_latent;
  if (s.length !== 24) return null;
  const max = Math.max(1e-9, ...s.map((v, i) => Math.max(0, v) + Math.max(0, l[i] ?? 0)));
  const hours = s.map((_, i) => i + 1);
  return (
    <div className="profile">
      <h4 className="table-title">
        Cooling on the peak day ({monthName(peak.month)}) <span className="swatch cool" /> sensible{" "}
        <span className="swatch latent" /> latent
      </h4>
      <div className="profile-chart">
        <div className="profile-y muted small">
          <span>{f.power(max)}</span>
          <span>0</span>
        </div>
        <div className="profile-plot">
          {s.map((v, i) => {
            const lat = Math.max(0, l[i] ?? 0);
            const sen = Math.max(0, v);
            return (
              <div
                key={i}
                className={`profile-col${i + 1 === peak.hour ? " peak" : ""}`}
                title={`Hour ending ${i + 1}: sensible ${f.power(v)}, latent ${f.power(l[i] ?? 0)}`}
              >
                <div className="bar cool" style={{ height: `${(sen / max) * 100}%` }} />
                <div className="bar latent" style={{ height: `${(lat / max) * 100}%` }} />
              </div>
            );
          })}
        </div>
        <div />
        <div className="profile-axis muted small">
          {hours.map((h) => (
            <span key={h}>{h % 3 === 0 ? h : ""}</span>
          ))}
        </div>
      </div>
      <p className="muted small">Hour ending (local standard time). Peak hour highlighted.</p>
    </div>
  );
}

function LoadDetail({
  cooling,
  heating,
  area,
  note,
  children,
}: {
  cooling: CoolingPeak;
  heating: HeatingPeak;
  area: number;
  note?: string;
  children?: ReactNode;
}) {
  return (
    <>
      <div className="peak-grid">
        <CoolingCard peak={cooling} area={area} />
        <HeatingCard peak={heating} area={area} />
      </div>
      {children}
      <Breakdown cooling={cooling} heating={heating} note={note} />
      <Profile peak={cooling} />
    </>
  );
}

function SummaryTable<T extends { name: string; floor_area: number; cooling: CoolingPeak; heating: HeatingPeak }>({
  title,
  label,
  items,
  index,
  onSelect,
  extra,
}: {
  title: string;
  label: string;
  items: T[];
  index: number;
  onSelect: (i: number) => void;
  extra?: { header: string; title?: string; cell: (item: T) => ReactNode }[];
}) {
  const f = useFmt();
  return (
    <div className="card">
      <h3>{title}</h3>
      <div className="table-scroll">
        <table className="grid">
          <thead>
            <tr>
              <th>{label}</th>
              {extra?.map((e) => (
                <th key={e.header} title={e.title}>
                  {e.header}
                </th>
              ))}
              <th>Area</th>
              <th>Cooling total</th>
              <th>Sensible</th>
              <th>Density</th>
              {f.units === "IP" && <th>ft²/ton</th>}
              <th>Peak time</th>
              <th>Heating</th>
              <th>Density</th>
            </tr>
          </thead>
          <tbody>
            {items.map((it, k) => (
              <tr key={it.name} className={`clickable${k === index ? " selected" : ""}`} onClick={() => onSelect(k)}>
                <td>{it.name}</td>
                {extra?.map((e) => (
                  <td key={e.header}>{e.cell(it)}</td>
                ))}
                <td>{f.area(it.floor_area)}</td>
                <td>{f.power(it.cooling.total)}</td>
                <td>{f.power(it.cooling.sensible)}</td>
                <td>{f.density(it.cooling.total, it.floor_area)}</td>
                {f.units === "IP" && <td>{f.perTon(it.cooling.total, it.floor_area)}</td>}
                <td className="muted">
                  {it.cooling.total > 0 ? peakTimeLabel(it.cooling.month, it.cooling.hour) : "—"}
                </td>
                <td>{f.power(it.heating.load)}</td>
                <td>{f.density(it.heating.load, it.floor_area)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

// ── Zones ───────────────────────────────────────────────────────────────────

function ZonesView({ data }: { data: DesignLoadsResults }) {
  const { project } = useProject();
  const f = useFmt();
  const [index, setIndex] = useState(0);
  const zones = data.zones;
  if (zones.length === 0) return <p className="muted">No conditioned zones in these results.</p>;
  const i = Math.min(index, zones.length - 1);
  const z = zones[i];
  const pz = project.zones.find((x) => x.name.trim() === z.name);
  const template = pz ? project.templates.find((t) => t.id === pz.templateId)?.name : undefined;
  const system = data.systems.find((s) => s.zones.includes(z.name))?.name;

  return (
    <>
      <div className="card">
        <Carousel names={zones.map((x) => x.name)} index={i} onChange={setIndex} />
        <p className="muted">
          {f.area(z.floor_area)}
          {template && ` · ${template}`} · {system ?? "No system"} · setpoints {f.temp(z.heating_setpoint)} heating /{" "}
          {f.temp(z.cooling_setpoint)} cooling · design outdoor air {f.flow(z.ventilation_flow)}
        </p>
        <LoadDetail
          cooling={z.cooling}
          heating={z.heating}
          area={z.floor_area}
          note="room loads; outdoor air is added at system level"
        />
      </div>
      <SummaryTable
        title="All zones"
        label="Zone"
        items={zones}
        index={i}
        onSelect={setIndex}
        extra={[
          {
            header: "System",
            cell: (x) => <span className="muted">{data.systems.find((s) => s.zones.includes(x.name))?.name ?? "—"}</span>,
          },
        ]}
      />
    </>
  );
}

// ── Systems ─────────────────────────────────────────────────────────────────

function diversityText(d: Diversity): string {
  if (d.people === 1 && d.lighting === 1 && d.equipment === 1) return "none";
  return `people ${pct(d.people)}, lighting ${pct(d.lighting)}, equipment ${pct(d.equipment)}`;
}

function SystemsView({ data }: { data: DesignLoadsResults }) {
  const f = useFmt();
  const [index, setIndex] = useState(0);
  const systems = data.systems;
  const unassigned = useMemo(
    () => data.zones.filter((z) => !systems.some((s) => s.zones.includes(z.name))).map((z) => z.name),
    [data, systems],
  );
  if (systems.length === 0) return <p className="muted">No systems in these results.</p>;
  const i = Math.min(index, systems.length - 1);
  const s = systems[i];
  // Zone-only coincident sensible (without outdoor air), comparable with the Σ of zone peaks.
  const roomCoincident = s.cooling.sensible - s.cooling.components.ventilation;
  const zoneArea = (name: string) => data.zones.find((z) => z.name === name)?.floor_area ?? 0;
  const zonePeak = (name: string) => data.zones.find((z) => z.name === name)?.cooling.sensible ?? 0;

  return (
    <>
      {unassigned.length > 0 && (
        <p className="muted small">Not in any system (excluded from system and plant loads): {unassigned.join(", ")}</p>
      )}
      <div className="card">
        <Carousel names={systems.map((x) => x.name)} index={i} onChange={setIndex} />
        <p className="muted">
          {s.plant} · {plural(s.zones.length, "zone")} · {f.area(s.floor_area)} · design outdoor air{" "}
          {f.flow(s.ventilation_flow)} · diversity: {diversityText(s.diversity)}
        </p>
        <LoadDetail cooling={s.cooling} heating={s.heating} area={s.floor_area} note="zones at the coincident peak plus outdoor air">
          <div className="card-inset">
            <dl className="stats">
              <dt title="Each zone's own sensible cooling peak, added up regardless of when it occurs">
                Σ zone sensible peaks
              </dt>
              <dd>{f.power(s.zone_cooling_sum_of_peaks)}</dd>
              <dt title="Zone sensible loads at the system peak hour, before outdoor air, with diversity applied">
                Coincident zone sensible
              </dt>
              <dd>
                {f.power(roomCoincident)}
                {s.zone_cooling_sum_of_peaks > 0 && (
                  <span className="muted"> · {pct(roomCoincident / s.zone_cooling_sum_of_peaks)} of Σ peaks</span>
                )}
              </dd>
              <dt>Outdoor air at peak</dt>
              <dd>
                {f.power(s.cooling.components.ventilation)} sensible / {f.power(s.cooling.latent_components.ventilation)}{" "}
                latent
              </dd>
            </dl>
          </div>
        </LoadDetail>
        <h4 className="table-title">Zones at the system cooling peak ({peakTimeLabel(s.cooling.month, s.cooling.hour)})</h4>
        <div className="table-scroll">
          <table className="grid compact">
            <thead>
              <tr>
                <th>Zone</th>
                <th>Area</th>
                <th>Sensible at system peak</th>
                <th>Zone's own sensible peak</th>
                <th>Ratio</th>
              </tr>
            </thead>
            <tbody>
              {s.zones_at_peak.map((m) => {
                const own = zonePeak(m.zone);
                return (
                  <tr key={m.zone}>
                    <td>{m.zone}</td>
                    <td>{f.area(zoneArea(m.zone))}</td>
                    <td>{f.power(m.sensible)}</td>
                    <td>{f.power(own)}</td>
                    <td className="muted">{own > 0 ? pct(m.sensible / own) : "—"}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
      <SummaryTable
        title="All systems"
        label="System"
        items={systems}
        index={i}
        onSelect={setIndex}
        extra={[
          { header: "Plant", cell: (x) => <span className="muted">{x.plant}</span> },
          { header: "Outdoor air", cell: (x) => f.flow(x.ventilation_flow) },
        ]}
      />
    </>
  );
}

// ── Plants ──────────────────────────────────────────────────────────────────

function PlantsView({ data }: { data: DesignLoadsResults }) {
  const f = useFmt();
  const [index, setIndex] = useState(0);
  const plants = data.plants;
  if (plants.length === 0) return <p className="muted">No plants in these results.</p>;
  const i = Math.min(index, plants.length - 1);
  const p = plants[i];
  const sys = (name: string) => data.systems.find((s) => s.name === name);

  return (
    <>
      <div className="card">
        <Carousel names={plants.map((x) => x.name)} index={i} onChange={setIndex} />
        <p className="muted">
          {plural(p.systems.length, "system")} · {f.area(p.floor_area)}
        </p>
        <LoadDetail cooling={p.cooling} heating={p.heating} area={p.floor_area} note="systems at the coincident peak">
          <div className="card-inset">
            <dl className="stats">
              <dt title="Each system's own total cooling peak, added up regardless of when it occurs">
                Σ system cooling peaks
              </dt>
              <dd>{f.power(p.system_cooling_sum_of_peaks)}</dd>
              <dt>Coincident plant peak</dt>
              <dd>
                {f.power(p.cooling.total)}
                {p.system_cooling_sum_of_peaks > 0 && (
                  <span className="muted"> · {pct(p.cooling.total / p.system_cooling_sum_of_peaks)} of Σ peaks</span>
                )}
              </dd>
            </dl>
          </div>
        </LoadDetail>
        <h4 className="table-title">Systems on this plant</h4>
        <div className="table-scroll">
          <table className="grid compact">
            <thead>
              <tr>
                <th>System</th>
                <th>Cooling total</th>
                <th>Peak time</th>
                <th>Heating</th>
              </tr>
            </thead>
            <tbody>
              {p.systems.map((name) => {
                const s = sys(name);
                return (
                  <tr key={name}>
                    <td>{name}</td>
                    <td>{s ? f.power(s.cooling.total) : "—"}</td>
                    <td className="muted">{s ? peakTimeLabel(s.cooling.month, s.cooling.hour) : "—"}</td>
                    <td>{s ? f.power(s.heating.load) : "—"}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
      <SummaryTable
        title="All plants"
        label="Plant"
        items={plants}
        index={i}
        onSelect={setIndex}
        extra={[{ header: "Systems", cell: (x) => x.systems.length }]}
      />
    </>
  );
}
