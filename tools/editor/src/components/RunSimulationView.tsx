import type { Model } from "../lib/yaml-doc";
import { statusLabel, type SimulationRun } from "../lib/useSimulationRun";
import { SimulationLog, WeatherPicker } from "./SimulationPanel";

interface RunSimulationViewProps {
  model: Model;
  modelPath: string | null;
  sim: SimulationRun;
  updateModel: (key: string, value: unknown) => void;
  onOpenParametric: () => void;
}

type RunMode = "annual" | "design_loads";

const RUN_MODE_HELP: Record<RunMode, string> = {
  annual: "Runs the time-series simulation and opens its results in Results › Time Series.",
  design_loads:
    "Runs only the ASHRAE design-condition zone, system and plant loads and writes <model>_design_loads.json beside the model. The Workbench has no viewer for it yet.",
};

/** Run › Simulation: everything a plain run uses, with the full live log. */
export function RunSimulationView({ model, modelPath, sim, updateModel, onOpenParametric }: RunSimulationViewProps) {
  const simulation = (model.simulation as Record<string, unknown> | undefined) ?? {};
  const runMode: RunMode = simulation.run_mode === "design_loads" ? "design_loads" : "annual";
  const parametrics = model.parametrics as { runs?: unknown[]; sweeps?: unknown[] } | undefined;
  const nRuns = parametrics?.runs?.length ?? 0;
  const nSweeps = parametrics?.sweeps?.length ?? 0;
  const runsParametrics = nRuns + nSweeps > 0 && simulation.run_parametrics !== false;

  const setRunMode = (mode: RunMode) => {
    const next: Record<string, unknown> = { ...simulation };
    if (mode === "annual") delete next.run_mode;
    else next.run_mode = mode;
    updateModel("simulation", next);
  };

  const label = statusLabel(sim.status);
  const designLoadsPath = modelPath?.replace(/\.(yaml|yml)$/i, "_design_loads.json");

  return (
    <div className="run-view">
      <section className="run-section">
        <h3>Simulation</h3>
        <dl className="run-settings">
          <dt>Model</dt>
          <dd>
            {modelPath ? (
              <code title={modelPath}>{modelPath}</code>
            ) : (
              <span className="hint">Not saved yet. Save the model to run it.</span>
            )}
          </dd>
          <dt>Weather</dt>
          <dd className="run-inline">
            <WeatherPicker sim={sim} />
          </dd>
          <dt>Run mode</dt>
          <dd>
            <select className="field-select" value={runMode} onChange={(e) => setRunMode(e.target.value as RunMode)}>
              <option value="annual">Annual simulation</option>
              <option value="design_loads">Design loads only</option>
            </select>
            <p className="hint">{RUN_MODE_HELP[runMode]}</p>
          </dd>
          <dt>Parametric cases</dt>
          <dd>
            {nRuns + nSweeps === 0 ? (
              <span className="hint">None defined. </span>
            ) : (
              <span>
                {nRuns} run{nRuns === 1 ? "" : "s"}, {nSweeps} sweep{nSweeps === 1 ? "" : "s"}:{" "}
                {runsParametrics ? "Run Simulation runs these instead of the base model." : "turned off; only the base model runs."}{" "}
              </span>
            )}
            <button className="btn-link" onClick={onOpenParametric}>
              Parametric Runs
            </button>
          </dd>
        </dl>
        <div className="run-actions">
          <button
            className="btn-run"
            onClick={sim.run}
            disabled={!modelPath || sim.status === "running"}
            title={modelPath ? "Run simulation (saves first if needed)" : "Save the model first"}
          >
            {sim.status === "running" && sim.kind === "simulation" ? "Running..." : "Run Simulation"}
          </button>
          {sim.status === "running" && (
            <button className="btn-header" onClick={sim.stop} title="Stop the run">
              Stop
            </button>
          )}
          {label && (
            <span className={`sim-status sim-status-${sim.status}`}>
              {sim.kind === "uncertainty" ? `Uncertainty analysis: ${sim.status === "running" ? sim.progress : label}` : label}
            </span>
          )}
          {sim.status === "success" && sim.kind === "simulation" && runMode === "design_loads" && designLoadsPath && (
            <span className="hint">
              Design loads written to <code>{designLoadsPath.split(/[\\/]/).pop()}</code>
            </span>
          )}
        </div>
      </section>
      <section className="run-section run-log-section">
        <h3>Log</h3>
        {sim.lines.length > 0 ? (
          <SimulationLog
            lines={sim.lines}
            resultCsvPath={sim.status === "success" && sim.kind === "simulation" ? sim.resultCsvPath : null}
            className="simulation-output-full"
          />
        ) : (
          <p className="hint">The engine's output appears here while a simulation runs.</p>
        )}
      </section>
    </div>
  );
}
