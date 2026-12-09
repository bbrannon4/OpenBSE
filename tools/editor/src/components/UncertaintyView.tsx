import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getRememberedWeather } from "../lib/weather-memory";
import type { Model } from "../lib/yaml-doc";
import {
  listUncertain,
  parseUncertaintyRuns,
  parseUncertaintySummary,
  rangeErrors,
  setAtPath,
  uncertaintyRunsPath,
  uncertaintySummaryPath,
  UNCERTAIN_KEY,
} from "../lib/uncertain";
import type {
  Distribution,
  UncertainEntry,
  UncertainSpec,
  UncertaintyRuns,
  UncertaintySummary,
} from "../lib/uncertain";
import { UncertaintyResults } from "./UncertaintyResults";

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
  dirty: boolean;
  onSave: () => Promise<void>;
  onModelChange: (model: Model) => void;
}

type RunStatus = "idle" | "running" | "success" | "error";

const MODE_HELP: Record<Mode, string> = {
  oat: "One-at-a-time: the base run, then each input at its min and at its max (2n+1 runs). Ranks inputs by swing.",
  factorial: "Full factorial: every combination of min / base / max (3^n runs). Ranks inputs by main effect.",
  lhs: "Latin hypercube sampling: N runs spread evenly over every input's range. Statistics and Spearman rankings.",
};

/** Mark uncertain inputs, run `openbse uncertainty` and read its summary. */
export function UncertaintyView({ model, modelPath, dirty, onSave, onModelChange }: UncertaintyViewProps) {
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
  const maxRuns = settings.max_runs ?? 500;

  const [status, setStatus] = useState<RunStatus>("idle");
  const [lastLine, setLastLine] = useState("");
  const [progress, setProgress] = useState("");
  const [results, setResults] = useState<Results>({ summary: null, runs: null });

  // Bumped as runs finish, to re-read the result files.
  const [summaryTick, setSummaryTick] = useState(0);

  useEffect(() => {
    let cancelled = false;
    readResults(modelPath).then((r) => {
      if (!cancelled) setResults(r);
    });
    return () => {
      cancelled = true;
    };
  }, [modelPath, summaryTick]);

  useEffect(() => {
    const unOut = listen<{ stream: string; line: string }>("simulation-output", (e) => {
      const line = e.payload.line;
      const m = /Uncertainty run (\d+\/\S+): (.*)$/.exec(line);
      if (m) {
        setProgress(`Run ${m[1]}: ${m[2]}`);
        // A run starting means the one before it has been written.
        setSummaryTick((t) => t + 1);
      }
      if (/ERROR|WARN|Error/.test(line) || m) setLastLine(line.replace(/^\[[^\]]*\]\s*/, ""));
    });
    const unDone = listen<{ success: boolean }>("simulation-done", (e) => {
      setStatus(e.payload.success ? "success" : "error");
      setSummaryTick((t) => t + 1);
    });
    return () => {
      unOut.then((f) => f());
      unDone.then((f) => f());
    };
  }, []);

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

  const run = useCallback(async () => {
    if (!modelPath) return;
    if (dirty) await onSave();
    setStatus("running");
    setProgress("Starting...");
    setLastLine("");
    try {
      await invoke("run_simulation", {
        modelPath,
        weatherPath: getRememberedWeather(modelPath),
        outputPath: modelPath.replace(/\.(yaml|yml)$/i, "_results.csv"),
        uncertaintyArgs: [],
      });
    } catch (e) {
      setStatus("error");
      setLastLine(String(e));
    }
  }, [modelPath, dirty, onSave]);

  const stop = useCallback(async () => {
    setProgress("Stopping after the current run...");
    await invoke("stop_simulation");
  }, []);

  const tooMany = mode === "factorial" && plannedRuns !== null && plannedRuns > maxRuns;
  const invalid = entries.some((e) => rangeErrors(e.spec).length > 0);

  return (
    <div className="uncertainty-view">
      <section className="uncertainty-section">
        <h3>Uncertain inputs ({n})</h3>
        {n === 0 ? (
          <p className="hint">
            No inputs are marked uncertain. In the Edit view, press <b>±</b> next to any number to give it a min and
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
          {tooMany && ` That is above max_runs (${maxRuns}): use Latin hypercube, or raise max_runs in the YAML.`}
        </p>
        <div className="uncertainty-run">
          <button
            className="btn-run"
            onClick={run}
            disabled={!modelPath || n === 0 || status === "running" || tooMany || invalid}
            title={!modelPath ? "Save the model first" : "Run openbse uncertainty (saves first if needed)"}
          >
            {status === "running" ? "Running..." : "Run Analysis"}
          </button>
          {status === "running" && (
            <button className="btn-header" onClick={stop} title="Stop after the current run; finished runs are kept">
              Stop
            </button>
          )}
          <span className={`sim-status sim-status-${status}`}>{status === "running" ? progress : status === "success" ? "Complete" : status === "error" ? "Failed" : ""}</span>
        </div>
        {lastLine && <pre className="uncertainty-log">{lastLine}</pre>}
      </section>

      <section className="uncertainty-section">
        <h3>Results</h3>
        <UncertaintyResults summary={results.summary} runs={results.runs} />
      </section>
    </div>
  );
}

interface Results {
  summary: UncertaintySummary | null;
  runs: UncertaintyRuns | null;
}

/** The model's analysis summary and run table; null for a file that isn't there yet. */
async function readResults(modelPath: string | null): Promise<Results> {
  if (!modelPath) return { summary: null, runs: null };
  // A file that doesn't start as the engine writes it is treated as missing.
  const read = (path: string, start: string) =>
    invoke<string>("read_yaml_file", { path })
      .then((t) => (t.startsWith(start) ? t : null))
      .catch(() => null);
  const [summaryText, runsText] = await Promise.all([
    read(uncertaintySummaryPath(modelPath), "Uncertainty Analysis Summary"),
    read(uncertaintyRunsPath(modelPath), "run,case,status"),
  ]);
  const summary = summaryText !== null ? parseUncertaintySummary(summaryText) : null;
  // Use the summary's input count when it describes the same analysis as the
  // run table; otherwise the inputs are the columns before the first kWh/h one.
  let runs: UncertaintyRuns | null = null;
  if (runsText !== null) {
    const labels = summary?.inputs?.rows.map((r) => r[0]);
    const byCount = labels && parseUncertaintyRuns(runsText, labels.length);
    const matches = labels && byCount && byCount.inputNames.join("\n") === labels.join("\n");
    runs = matches && byCount ? byCount : parseUncertaintyRuns(runsText);
  }
  return { summary, runs };
}
