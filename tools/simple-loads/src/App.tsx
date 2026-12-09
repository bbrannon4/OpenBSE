import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ProjectContext, type RunState } from "./context";
import { defaultProject } from "./model/defaults";
import { APP_NAME, exportYaml, fileStem, yamlFileName } from "./model/export";
import {
  PROJECT_EXTENSION,
  loadAutosave,
  parseProject,
  projectFileName,
  saveAutosave,
  serializeProject,
} from "./model/persistence";
import { parseDesignLoads, type LoadedResults } from "./model/designLoads";
import type { Project } from "./model/types";
import { validateProject } from "./model/validate";
import { dirName, errorText, isDesktop, openText, runSimulation, saveText } from "./platform";
import { ConstructionsPage } from "./pages/ConstructionsPage";
import { ExportPage } from "./pages/ExportPage";
import { OutputsPage } from "./pages/OutputsPage";
import { ProjectPage } from "./pages/ProjectPage";
import { SchedulesPage } from "./pages/SchedulesPage";
import { SystemsPage } from "./pages/SystemsPage";
import { TemplatesPage } from "./pages/TemplatesPage";
import { ZonesPage } from "./pages/ZonesPage";
import { applyTheme, initialTheme, type Theme } from "./theme";

const NAV_PAGES = [
  { key: "project", label: "Project", icon: "🏢", Component: ProjectPage },
  { key: "templates", label: "Thermal templates", icon: "🌡️", Component: TemplatesPage },
  { key: "schedules", label: "Schedules", icon: "🕒", Component: SchedulesPage },
  { key: "constructions", label: "Constructions", icon: "🧱", Component: ConstructionsPage },
  { key: "zones", label: "Zones", icon: "▦", Component: ZonesPage },
  { key: "systems", label: "Systems", icon: "🌀", Component: SystemsPage },
  { key: "outputs", label: "Outputs", icon: "📊", Component: OutputsPage },
] as const;

/** Not in the main navigation: reached from the sidebar's Advanced link, or when errors block a run or export. */
const CHECKS_PAGE = { key: "checks", label: "Model check & YAML", icon: "✓", Component: ExportPage } as const;

const PAGES = [...NAV_PAGES, CHECKS_PAGE];

type PageKey = (typeof PAGES)[number]["key"];

const PROJECT_DIR_KEY = "openbse-simple-loads:projectDir";

export default function App() {
  const [project, setProject] = useState<Project>(() => loadAutosave() ?? defaultProject());
  const [results, setResults] = useState<LoadedResults | null>(null);
  const [projectDir, setProjectDir] = useState<string | null>(() => localStorage.getItem(PROJECT_DIR_KEY));
  const [run, setRun] = useState<RunState>({ status: "idle" });
  const [page, setPage] = useState<PageKey>("project");
  const [theme, setTheme] = useState<Theme>(initialTheme);
  // Bumped when a different project is loaded so pages drop stale local selection state.
  const [generation, setGeneration] = useState(0);
  const fileInput = useRef<HTMLInputElement>(null);
  const runToken = useRef(0);

  const update = useCallback((mutate: (draft: Project) => void) => {
    setProject((p) => {
      const draft = structuredClone(p);
      mutate(draft);
      return draft;
    });
  }, []);

  useEffect(() => {
    const t = setTimeout(() => saveAutosave(project), 400);
    return () => clearTimeout(t);
  }, [project]);

  useEffect(() => {
    document.title = `${project.info.name || "Untitled"} — ${APP_NAME}`;
  }, [project.info.name]);

  useEffect(() => {
    if (projectDir) localStorage.setItem(PROJECT_DIR_KEY, projectDir);
    else localStorage.removeItem(PROJECT_DIR_KEY);
  }, [projectDir]);

  const issues = useMemo(() => validateProject(project), [project]);
  const errorCount = issues.filter((i) => i.level === "error").length;

  const toggleTheme = () => {
    const next = theme === "dark" ? "light" : "dark";
    applyTheme(next);
    setTheme(next);
  };

  const replaceProject = (p: Project, dir: string | null) => {
    setProject(p);
    setResults(null);
    setRun({ status: "idle" });
    runToken.current++;
    setProjectDir(dir);
    setGeneration((g) => g + 1);
  };

  const newProject = () => {
    if (confirm("Start a new project? Unsaved changes in the current project will be lost.")) {
      replaceProject(defaultProject(), null);
      setPage("project");
    }
  };

  const openProjectText = (text: string, name: string, dir: string | null) => {
    try {
      replaceProject(parseProject(text), dir);
    } catch (e) {
      alert(`Couldn't open ${name}: ${errorText(e)}`);
    }
  };

  const openProject = async () => {
    if (!isDesktop) {
      fileInput.current?.click();
      return;
    }
    try {
      const f = await openText("project");
      if (f) openProjectText(f.contents, f.path, dirName(f.path));
    } catch (e) {
      alert(errorText(e));
    }
  };

  const saveProject = async () => {
    try {
      const path = await saveText("project", projectFileName(project), serializeProject(project), projectDir);
      if (path && isDesktop) setProjectDir(dirName(path));
    } catch (e) {
      alert(`Couldn't save: ${errorText(e)}`);
    }
  };

  const saveModel = async () => {
    try {
      await saveText("yaml", yamlFileName(project), exportYaml(project), projectDir);
    } catch (e) {
      alert(`Couldn't export: ${errorText(e)}`);
    }
  };

  const exportModel = () => {
    if (errorCount > 0) {
      setPage("checks");
      return;
    }
    void saveModel();
  };

  const startRun = async () => {
    if (run.status === "running") return;
    if (errorCount > 0) {
      setRun({
        status: "error",
        invalid: true,
        message: `The model has ${errorCount} error${errorCount === 1 ? "" : "s"} to fix first.`,
      });
      return;
    }
    const startedAt = Date.now();
    const token = ++runToken.current;
    setRun({ status: "running", startedAt });
    try {
      const out = await runSimulation({
        yaml: exportYaml(project),
        stem: fileStem(project),
        weather: project.info.weatherFile,
        baseDir: projectDir,
      });
      // A different project was opened while this one was running.
      if (token !== runToken.current) return;
      setResults(parseDesignLoads(out.json, out.jsonName));
      setRun({
        status: "done",
        seconds: (Date.now() - startedAt) / 1000,
        folder: out.folder,
        log: out.log,
        engine: out.engine,
      });
    } catch (e) {
      if (token === runToken.current) setRun({ status: "error", message: errorText(e) });
    }
  };

  const Current = PAGES.find((p) => p.key === page)!.Component;
  const showChecks = useCallback(() => setPage("checks"), []);

  return (
    <ProjectContext.Provider
      value={{ project, update, results, setResults, projectDir, saveProject, saveModel, run, startRun, showChecks }}
    >
      <div className="app">
        <header className="topbar">
          <div className="brand">
            <strong>{APP_NAME}</strong>
            <span className="muted">{project.info.name}</span>
          </div>
          <div className="topbar-actions">
            <button onClick={newProject}>New</button>
            <button onClick={() => void openProject()}>Open…</button>
            <input
              ref={fileInput}
              type="file"
              accept={`${PROJECT_EXTENSION},.json`}
              hidden
              onChange={async (e) => {
                const f = e.target.files?.[0];
                e.target.value = "";
                if (f) openProjectText(await f.text(), f.name, null);
              }}
            />
            <button onClick={() => void saveProject()}>Save project</button>
            <button
              className="primary"
              onClick={exportModel}
              title={errorCount ? "Fix errors before exporting" : "Write the OpenBSE model (.yaml) to run or open in the full editor"}
            >
              Export OpenBSE
            </button>
            <div className="segmented" title="Display units">
              {(["IP", "SI"] as const).map((u) => (
                <button
                  key={u}
                  className={project.info.units === u ? "active" : ""}
                  onClick={() =>
                    update((d) => {
                      d.info.units = u;
                    })
                  }
                >
                  {u}
                </button>
              ))}
            </div>
            <button
              className="theme-toggle"
              onClick={toggleTheme}
              title={theme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
              aria-label={theme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
            >
              {theme === "dark" ? "☀️" : "🌙"}
            </button>
          </div>
        </header>
        <nav className="sidebar">
          {NAV_PAGES.map((p) => (
            <button key={p.key} className={page === p.key ? "active" : ""} onClick={() => setPage(p.key)}>
              <span className="nav-icon">{p.icon}</span>
              <span>{p.label}</span>
            </button>
          ))}
          <div className="sidebar-foot">
            <div className="sidebar-heading muted small">Advanced</div>
            <button
              className={`advanced${page === CHECKS_PAGE.key ? " active" : ""}`}
              onClick={() => setPage(CHECKS_PAGE.key)}
              title="Validation checks, model summary and the YAML that's exported and run"
            >
              <span>{CHECKS_PAGE.label}</span>
              {errorCount > 0 && <span className="count error">{errorCount}</span>}
            </button>
            <div className="muted small autosave">{isDesktop ? "Autosaved" : "Autosaved in this browser"}</div>
          </div>
        </nav>
        <main className="content">
          <Current key={generation} />
        </main>
      </div>
    </ProjectContext.Provider>
  );
}
