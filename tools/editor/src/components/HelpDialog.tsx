import { useEffect, useRef } from "react";

interface HelpDialogProps {
  open: boolean;
  onClose: () => void;
}

export function HelpDialog({ open, onClose }: HelpDialogProps) {
  const dialogRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("keydown", handleKey);
    return () => document.removeEventListener("keydown", handleKey);
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div className="help-overlay" onClick={onClose}>
      <div
        className="help-dialog"
        ref={dialogRef}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="help-header">
          <h2>OpenBSE Workbench</h2>
          <span className="help-version">v0.1.0</span>
          <button className="btn-icon" onClick={onClose} title="Close">
            x
          </button>
        </div>
        <div className="help-body">
          <section className="help-section">
            <h3>Getting Started</h3>
            <p>
              OpenBSE Workbench edits building energy models, runs the
              OpenBSE engine and shows its results. The three buttons in the
              header are the three stages of that work:
              <strong> Model</strong>, <strong>Run</strong> and
              <strong> Results</strong>. Each stage has its own pages, shown as
              tabs under the header, and reopens on the page you left it on.
            </p>
            <ol>
              <li>
                <strong>Open › Project Folder</strong> loads a directory: the
                Workbench finds its YAML model and CSV result files.
              </li>
              <li>
                <strong>Open › Model</strong> and <strong>Open › Results</strong>
                load files one at a time.
              </li>
              <li>
                The run bar at the foot of every page picks the weather file
                and runs the model.
              </li>
            </ol>
            <p>
              The buttons at the top right switch units (SI or IP) and the theme:
              <strong> ◐</strong> follows the system, <strong>☀</strong> is light and
              <strong> ☾</strong> is dark. Both choices are remembered.
            </p>
          </section>

          <section className="help-section">
            <h3>Model</h3>
            <ul>
              <li>
                <strong>Inputs</strong>: every object class in the OpenBSE
                schema, listed on the left. Array classes (zones, surfaces,
                schedules) have add, duplicate, delete and reorder controls.
                The <strong>±</strong> button next to a number gives it a range
                for uncertainty analysis.
              </li>
              <li>
                <strong>Geometry</strong>: a 3D view of the surfaces that have
                vertices, coloured by type, zone or boundary condition. Drag to
                orbit, scroll to zoom, right-drag to pan; click a surface to see
                its details. <em>Move vertices</em>: click a corner, then drag
                its arrows or type its coordinates; every surface that meets
                there moves with it. <em>Push / pull faces</em>: click a wall,
                roof or floor, then drag its arrow or type a distance; the
                surfaces around it stretch and its windows move with it. Snap
                sets the drag step; Undo and Redo (⌘Z, ⇧⌘Z) step through the
                edits made on this page.
              </li>
              <li>
                <strong>HVAC Network</strong>: the air-side and water-side
                system topology. With results loaded, clicking a component
                lists its output variables; ticked variables carry over to
                Results › Time Series.
              </li>
            </ul>
          </section>

          <section className="help-section">
            <h3>Run</h3>
            <ul>
              <li>
                <strong>Simulation</strong>: the model file, weather file, run
                mode (annual or design loads) and the full engine log. The
                model is saved before every run. An annual run opens its
                results in Results when it finishes, whichever page is open.
              </li>
              <li>
                <strong>Parametric Runs</strong>: the parametric cases (explicit
                runs and sweeps) and the switch that turns them on. With cases
                on, Run Simulation runs them instead of the base model.
              </li>
              <li>
                <strong>Uncertainty</strong>: uncertain inputs, analysis mode
                and Run Analysis. The results open in Results › Uncertainty.
              </li>
            </ul>
          </section>

          <section className="help-section">
            <h3>Results</h3>
            <p>
              The loaded results file and selected-variable count are shown on
              the right of the Results tabs.
            </p>
            <ul>
              <li>
                <strong>Time Series</strong>: plots of any CSV variable, with
                axes grouped by unit, zoom and pan, Raw / Hourly / Daily /
                Monthly aggregation, a statistics table and the HTML summary
                report. Variables are grouped by zone or by component.
              </li>
              <li>
                <strong>Energy</strong>: monthly and annual energy by end use,
                and unmet hours.
              </li>
              <li>
                <strong>Comfort</strong>: the comfort grid in 3D and plan, by
                hour or as annual statistics.
              </li>
              <li>
                <strong>Parametric</strong>: summary, comparison and sweep
                charts across parametric runs.
              </li>
              <li>
                <strong>Uncertainty</strong>: input rankings, distribution
                charts, statistics and the table of runs from the last
                analysis, updated as each run finishes.
              </li>
            </ul>
          </section>

          <section className="help-section">
            <h3>Keyboard Shortcuts</h3>
            <table className="help-shortcuts">
              <tbody>
                <tr>
                  <td><kbd>Cmd+N</kbd></td>
                  <td>New model</td>
                </tr>
                <tr>
                  <td><kbd>Cmd+O</kbd></td>
                  <td>Open YAML model</td>
                </tr>
                <tr>
                  <td><kbd>Cmd+S</kbd></td>
                  <td>Save model</td>
                </tr>
                <tr>
                  <td><kbd>Cmd+Shift+S</kbd></td>
                  <td>Save model as</td>
                </tr>
                <tr>
                  <td><kbd>Esc</kbd></td>
                  <td>Close this help dialog</td>
                </tr>
              </tbody>
            </table>
          </section>

          <section className="help-section help-footer-section">
            <p className="help-links">
              OpenBSE is open source.
              Visit <strong>github.com/bbrannon4/OpenBSE</strong> for
              documentation, issues, and source code.
            </p>
          </section>
        </div>
      </div>
    </div>
  );
}
