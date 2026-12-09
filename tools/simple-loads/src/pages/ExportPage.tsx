import { useMemo } from "react";
import { useProject } from "../context";
import { SectionHeader } from "../components/fields";
import { exportYaml, yamlFileName } from "../model/export";
import { windowArea } from "../model/geometry";
import { projectFileName } from "../model/persistence";
import { formatNumber, toDisplay, unitLabel } from "../model/units";
import { validateProject } from "../model/validate";

export function ExportPage() {
  const { project, saveProject, saveModel } = useProject();
  const units = project.info.units;
  const issues = useMemo(() => validateProject(project), [project]);
  const errors = issues.filter((i) => i.level === "error");
  const yaml = useMemo(() => (errors.length === 0 ? exportYaml(project) : ""), [project, errors.length]);

  const stats = useMemo(() => {
    const floor = project.zones.reduce((s, z) => s + z.floorArea, 0);
    const surfaces = project.zones.reduce((s, z) => s + z.surfaces.length, 0);
    const glazing = project.zones.reduce((s, z) => s + windowArea(z), 0);
    return { floor, surfaces, glazing };
  }, [project]);

  const area = (v: number) => `${formatNumber(toDisplay("area", v, units), 5)} ${unitLabel("area", units)}`;

  return (
    <div className="page">
      <SectionHeader title="Model check & YAML" />
      <div className="export-grid">
        <div className="card">
          <h3>Summary</h3>
          <dl className="stats">
            <dt>Zones</dt>
            <dd>{project.zones.length}</dd>
            <dt>Floor area</dt>
            <dd>{area(stats.floor)}</dd>
            <dt>Surfaces</dt>
            <dd>{stats.surfaces}</dd>
            <dt>Glazing</dt>
            <dd>{area(stats.glazing)}</dd>
            <dt>Templates</dt>
            <dd>{project.templates.length}</dd>
            <dt>Schedules</dt>
            <dd>{project.schedules.length}</dd>
          </dl>
          <h3>Save</h3>
          <div className="stack">
            <button onClick={() => void saveProject()}>Save project ({projectFileName(project)})</button>
            <p className="muted small">Keeps templates, schedules and constructions so you can keep editing here.</p>
            <button className="primary" disabled={errors.length > 0} onClick={() => void saveModel()}>
              Export OpenBSE model ({yamlFileName(project)})
            </button>
            <p className="muted small">
              Open this YAML in the full OpenBSE editor to add HVAC systems, detailed geometry and more, or run it with{" "}
              <code>openbse {yamlFileName(project)}</code>.
            </p>
          </div>
        </div>

        <div className="card">
          <h3>
            Checks{" "}
            <span className="muted small">
              {errors.length} error(s), {issues.length - errors.length} warning(s)
            </span>
          </h3>
          {issues.length === 0 ? (
            <p className="ok">✓ No issues found.</p>
          ) : (
            <ul className="issues">
              {issues.map((i, n) => (
                <li key={n} className={i.level}>
                  <strong>{i.where}:</strong> {i.message}
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>

      <div className="card">
        <h3>YAML preview</h3>
        {errors.length > 0 ? (
          <p className="muted">Fix the errors above to preview the model.</p>
        ) : (
          <pre className="yaml-preview">{yaml}</pre>
        )}
      </div>
    </div>
  );
}
