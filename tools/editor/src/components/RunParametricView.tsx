import type { ClassInfo } from "../lib/schema";
import type { Model } from "../lib/yaml-doc";
import { ClassEditor } from "./ClassEditor";

interface RunParametricViewProps {
  classInfo: ClassInfo | null;
  model: Model;
  updateModel: (key: string, value: unknown) => void;
  onOpenResults: () => void;
}

/** Run › Parametric Runs: the `parametrics` definitions and their on/off switch; the run bar runs them. */
export function RunParametricView({ classInfo, model, updateModel, onOpenResults }: RunParametricViewProps) {
  const simulation = (model.simulation as Record<string, unknown> | undefined) ?? {};
  const enabled = simulation.run_parametrics !== false;

  const setEnabled = (on: boolean) => {
    const next: Record<string, unknown> = { ...simulation };
    // true is the default, so it is only written when turned off
    if (on) delete next.run_parametrics;
    else next.run_parametrics = false;
    updateModel("simulation", next);
  };

  return (
    <div className="run-parametric-view">
      <div className="run-parametric-header">
        <label className="checkbox-label" title="simulation.run_parametrics">
          <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
          Run these cases (when off, Run Simulation runs only the base model)
        </label>
        <span className="sp" />
        <button className="btn-header" onClick={onOpenResults} title="Compare finished runs in Results › Parametric">
          View Results
        </button>
      </div>
      <div className="editor-panel">
        {classInfo ? (
          <ClassEditor classInfo={classInfo} model={model} updateModel={updateModel} />
        ) : (
          <div className="empty-state">
            <p>This schema has no parametrics section.</p>
          </div>
        )}
      </div>
    </div>
  );
}
