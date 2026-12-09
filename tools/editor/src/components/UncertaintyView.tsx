import { useMemo } from "react";
import type { Model } from "../lib/yaml-doc";
import { listUncertain, rangeErrors, setAtPath, UNCERTAIN_KEY } from "../lib/uncertain";
import type { Distribution, UncertainEntry, UncertainSpec } from "../lib/uncertain";
import type { SimulationRun } from "../lib/useSimulationRun";

type Mode = "oat" | "factorial" | "lhs";

interface Settings {
  mode?: Mode;
  samples?: number | "unlimited";
  seed?: number;
  max_runs?: number;
  block_size?: number;
  hourly_csv?: boolean;
}

interface UncertaintyViewProps {
  model: Model;
  modelPath: string | null;
  sim: SimulationRun;
  onModelChange: (model: Model) => void;
  onOpenResults: () => void;
}

const MODE_HELP: Record<Mode, string> = {
  oat: "One-at-a-time: the base run, then each input at its min and at its max (2n+1 runs). Ranks inputs by swing.",
  factorial: "Full factorial: every combination of min / base / max (3^n runs). Ranks inputs by main effect.",
  lhs: "Latin hypercube sampling: N runs spread evenly over every input's range. Statistics and Spearman rankings.",
};

/** The newest warning, error or progress line, without its log prefix. */
function lastNotableLine(lines: SimulationRun["lines"]): string {
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i].line;
    if (/ERROR|WARN|Error|Uncertainty run /.test(line) || lines[i].stream === "stderr") {
      return line.replace(/^\[[^\]]*\]\s*/, "");
    }
  }
  return "";
}

/** Run › Uncertainty: the uncertain inputs, the analysis settings and Run Analysis. Results › Uncertainty shows the results. */
export function UncertaintyView({ model, modelPath, sim, onModelChange, onOpenResults }: UncertaintyViewProps) {
  const entries = useMemo(() => listUncertain(model), [model]);
  const settings: Settings = (model.uncertainty as Settings | undefined) ?? {};
  const mode: Mode = settings.mode ?? "oat";
  const n = entries.length;
  const plannedRuns =
    mode === "oat"
      ? 2 * n + 1
      : mode === "factorial"
        ? 3 ** n
        : settings.samples === "unlimited"
          ? null
          : (settings.samples ?? Math.max(10 * n, 20)) + 1;
  const maxRuns = settings.max_runs;

  // The analysis runs in the App's run hook, so it carries on when this page closes.
  const running = sim.status === "running";
  const ours = sim.kind === "uncertainty";
  const status = ours ? sim.status : "idle";
  // The newest warning, error or progress line of the analysis
  const lastLine = useMemo(() => (ours ? lastNotableLine(sim.lines) : ""), [ours, sim.lines]);

  const setSettings = (patch: Partial<Settings>) => {
    const next: Record<string, unknown> = { ...settings, ...patch };
    for (const k of Object.keys(next)) if (next[k] === undefined) delete next[k];
    onModelChange({ ...model, uncertainty: Object.keys(next).length > 0 ? next : undefined });
  };

  const setSpec = (entry: UncertainEntry, patch: Partial<UncertainSpec>) => {
    const spec: Record<string, unknown> = { ...entry.spec, ...patch };
    for (const k of Object.keys(spec)) if (spec[k] === undefined) delete spec[k];
    onModelChange(setAtPath(model, entry.path, { [UNCERTAIN_KEY]: spec }));
  };

  const tooMany = mode === "factorial" && maxRuns !== undefined && plannedRuns !== null && plannedRuns > maxRuns;
  const invalid = entries.some((e) => rangeErrors(e.spec).length > 0);

  return (
    <div className="uncertainty-view">
      <section className="uncertainty-section">
        <h3>Uncertain inputs ({n})</h3>
        {n === 0 ? (
          <p className="hint">
            No inputs are marked uncertain. In Model › Inputs, press <b>±</b> next to any number to give it a min and
            max. The number you entered stays the base case.
          </p>
        ) : (
          <table className="uncertainty-table">
            <thead>
              <tr>
                <th>Input</th>
                <th>Base</th>
                <th>Min</th>
                <th>Max</th>
                <th>Distribution</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {entries.map((e) => {
                const errs = rangeErrors(e.spec);
                const numCell = (key: "value" | "min" | "max") => (
                  <td>
                    <input
                      type="number"
                      step="any"
                      className="field-number"
                      value={Number.isFinite(e.spec[key]) ? String(e.spec[key]) : ""}
                      onChange={(ev) =>
                        setSpec(e, { [key]: ev.target.value === "" ? NaN : parseFloat(ev.target.value) })
                      }
                    />
                  </td>
                );
                return (
                  <tr key={e.path.join("/")} className={errs.length > 0 ? "field-has-errors" : ""}>
                    <td title={e.path.join(".")}>
                      <code>{e.label}</code>
                      {errs.length > 0 && <div className="validation-msg validation-error">{errs.join("; ")}</div>}
                    </td>
                    {numCell("value")}
                    {numCell("min")}
                    {numCell("max")}
                    <td>
                      <select
                        className="field-select"
                        value={e.spec.distribution ?? "uniform"}
                        onChange={(ev) =>
                          setSpec(e, {
                            distribution: ev.target.value === "uniform" ? undefined : (ev.target.value as Distribution),
                          })
                        }
                      >
                        <option value="uniform">uniform</option>
                        <option value="triangular">triangular</option>
                      </select>
                    </td>
                    <td>
                      <button
                        className="btn-uncertain"
                        title="Remove the range and keep the base value"
                        onClick={() => onModelChange(setAtPath(model, e.path, e.spec.value))}
                      >
                        ×
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </section>

      <section className="uncertainty-section">
        <h3>Analysis</h3>
        <div className="uncertainty-settings">
          <label>
            Mode
            <select className="field-select" value={mode} onChange={(e) => setSettings({ mode: e.target.value as Mode })}>
              <option value="oat">One-at-a-time</option>
              <option value="factorial">Full factorial</option>
              <option value="lhs">Latin hypercube</option>
            </select>
          </label>
          {mode === "lhs" && (
            <>
              <label>
                Samples
                <input
                  type="number"
                  min={1}
                  className="field-number"
                  disabled={settings.samples === "unlimited"}
                  placeholder={String(Math.max(10 * n, 20))}
                  value={typeof settings.samples === "number" ? String(settings.samples) : ""}
                  onChange={(e) => setSettings({ samples: e.target.value === "" ? undefined : parseInt(e.target.value, 10) })}
                />
              </label>
              <label className="checkbox-label" title="Run Latin hypercube blocks until you press Stop">
                <input
                  type="checkbox"
                  checked={settings.samples === "unlimited"}
                  onChange={(e) => setSettings({ samples: e.target.checked ? "unlimited" : undefined })}
                />
                until stopped
              </label>
              <label>
                Seed
                <input
                  type="number"
                  className="field-number"
                  placeholder="1"
                  value={settings.seed !== undefined ? String(settings.seed) : ""}
                  onChange={(e) => setSettings({ seed: e.target.value === "" ? undefined : parseInt(e.target.value, 10) })}
                />
              </label>
            </>
          )}
          <label className="checkbox-label" title="Also write each run's hourly results CSV">
            <input
              type="checkbox"
              checked={settings.hourly_csv === true}
              onChange={(e) => setSettings({ hourly_csv: e.target.checked ? true : undefined })}
            />
            hourly CSV per run
          </label>
        </div>
        <p className="hint">
          {MODE_HELP[mode]} {plannedRuns === null ? "Runs until stopped." : `${plannedRuns} runs.`}
          {tooMany && ` That is above max_runs (${maxRuns}): use Latin hypercube, or raise or remove max_runs in Model › Inputs › Uncertainty.`}
        </p>
        <div className="uncertainty-run">
          <button
            className="btn-run"
            onClick={sim.runUncertainty}
            disabled={!modelPath || n === 0 || running || tooMany || invalid}
            title={
              !modelPath
                ? "Save the model first"
                : running && !ours
                  ? "A simulation is running"
                  : "Run openbse uncertainty (saves first if needed)"
            }
          >
            {status === "running" ? "Running..." : "Run Analysis"}
          </button>
          {status === "running" && (
            <button className="btn-header" onClick={sim.stop} title="Stop after the current run; finished runs are kept">
              Stop
            </button>
          )}
          <span className={`sim-status sim-status-${status}`}>{status === "running" ? sim.progress : status === "success" ? "Complete" : status === "error" ? "Failed" : ""}</span>
        </div>
        {lastLine && <pre className="uncertainty-log">{lastLine}</pre>}
      </section>

      <section className="uncertainty-section">
        <h3>Results</h3>
        <p className="hint">
          Charts, statistics and every run's inputs and outputs are in Results › Uncertainty, which opens when an
          analysis finishes and updates as each run is written.{" "}
          <button className="btn-link" onClick={onOpenResults}>
            View Results
          </button>
        </p>
      </section>
    </div>
  );
}
