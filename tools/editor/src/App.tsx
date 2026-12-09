import { useState, useEffect, useCallback, useRef, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { ClassBrowser } from "./components/ClassBrowser";
import { ClassEditor } from "./components/ClassEditor";
import { SimulationPanel } from "./components/SimulationPanel";
import { RunSimulationView } from "./components/RunSimulationView";
import { RunParametricView } from "./components/RunParametricView";
import { GeometryView } from "./components/GeometryView";
import { OpenMenu, StageSwitch, SubTabs } from "./components/AppNav";
import { ResultsView } from "./components/ResultsView";
import { NetworkView } from "./components/NetworkView";
import { ParametricView } from "./components/ParametricView";
import { EnergyView } from "./components/EnergyView";
import { ComfortView } from "./components/ComfortView";
import { UncertaintyView } from "./components/UncertaintyView";
import { UncertaintyResultsView } from "./components/UncertaintyResultsView";
import { HelpDialog } from "./components/HelpDialog";
import { parseSchema } from "./lib/schema";
import type { ClassInfo } from "./lib/schema";
import type { ParsedCsv } from "./lib/csv";
import { parseCsv } from "./lib/csv";
import { loadSettings, saveSettings, type UnitSystem } from "./lib/units";
import { parseModel, serializeModel, type Model } from "./lib/yaml-doc";
import { baseModel } from "./lib/uncertain";
import { FIRST_PAGE, stageOf, type Stage, type ViewId } from "./lib/navigation";
import { ThemeContext, useThemeSetting, type ThemeSetting } from "./lib/theme";
import { useSimulationRun, type RunKind } from "./lib/useSimulationRun";
import logoSvg from "./assets/logo.svg";
import logoLightSvg from "./assets/logo-light.svg";
import "./App.css";


function yieldToUI(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

export interface ResultCase {
  name: string;
  path: string;
  parsed: ParsedCsv | null;
}

const THEME_LABEL: Record<ThemeSetting, string> = { system: "System", light: "Light", dark: "Dark" };
const THEME_ICON: Record<ThemeSetting, string> = { system: "◐", light: "☀", dark: "☾" };
const NEXT_THEME: Record<ThemeSetting, ThemeSetting> = { system: "light", light: "dark", dark: "system" };

function App() {
  const [classes, setClasses] = useState<ClassInfo[]>([]);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [model, setModel] = useState<Model>({});
  // The file's text and the model it held when opened or last saved: a save
  // edits that text only where the model changed, keeping comments and format.
  const savedSource = useRef<string | null>(null);
  const savedModel = useRef<Model | null>(null);
  const loadText = useCallback((contents: string) => {
    const { source, model: parsed } = parseModel(contents);
    savedSource.current = source;
    savedModel.current = structuredClone(parsed);
    setModel(parsed);
  }, []);
  const writeModel = useCallback(
    async (path: string) => {
      const text = serializeModel(savedSource.current, savedModel.current, model);
      await invoke("write_yaml_file", { path, contents: text });
      savedSource.current = text;
      savedModel.current = structuredClone(model);
    },
    [model]
  );
  const [filePath, setFilePath] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const [view, setView] = useState<ViewId>("inputs");
  // Each stage reopens on the page it was left on.
  const [lastPage, setLastPage] = useState<Record<Stage, ViewId>>(FIRST_PAGE);
  const goTo = useCallback((next: ViewId) => {
    setView(next);
    setLastPage((prev) => ({ ...prev, [stageOf(next)]: next }));
  }, []);
  const goToStage = useCallback((stage: Stage) => setView(lastPage[stage]), [lastPage]);
  const [helpOpen, setHelpOpen] = useState(false);
  const [unitSystem, setUnitSystem] = useState<UnitSystem>(() => loadSettings().unitSystem);

  const toggleUnitSystem = useCallback(() => {
    setUnitSystem((prev) => {
      const next = prev === "SI" ? "IP" : "SI";
      saveSettings({ unitSystem: next });
      return next;
    });
  }, []);

  // ===== Shared results state =====
  const [resultsCases, setResultsCases] = useState<ResultCase[]>([]);
  const [resultsActiveIdx, setResultsActiveIdx] = useState(0);
  const [resultsLoading, setResultsLoading] = useState(false);

  // ===== Shared variable selection (global across Network + Charts) =====
  const [selectedVarIndices, setSelectedVarIndices] = useState<Set<number>>(
    new Set()
  );

  const toggleVariable = useCallback((idx: number) => {
    setSelectedVarIndices((prev) => {
      const next = new Set(prev);
      if (next.has(idx)) next.delete(idx);
      else next.add(idx);
      return next;
    });
  }, []);

  const setVariables = useCallback((indices: Set<number>) => {
    setSelectedVarIndices(indices);
  }, []);

  const clearAllVariables = useCallback(() => {
    setSelectedVarIndices(new Set());
  }, []);

  useEffect(() => {
    async function loadSchema() {
      try {
        const rawSchema = await invoke<Record<string, unknown>>("load_schema");
        const parsed = parseSchema(rawSchema);
        setClasses(parsed);
        setError(null);
      } catch (e) {
        setError(String(e));
      } finally {
        setLoading(false);
      }
    }
    loadSchema();
  }, []);

  const updateModel = useCallback(
    (key: string, value: unknown) => {
      setModel((prev) => ({ ...prev, [key]: value }));
      setDirty(true);
    },
    []
  );
  const replaceModel = useCallback((next: Model) => {
    setModel(next);
    setDirty(true);
  }, []);
  // Views that only read numbers see uncertain inputs at their base values.
  const modelAtBase = useMemo(() => baseModel(model), [model]);

  // ===== File I/O =====

  const handleNew = useCallback(() => {
    savedSource.current = null;
    savedModel.current = null;
    setModel({});
    setFilePath(null);
    setDirty(false);
  }, []);

  const handleOpen = useCallback(async () => {
    const selected = await open({
      title: "Open OpenBSE Model",
      multiple: false,
      directory: false,
      filters: [{ name: "YAML", extensions: ["yaml", "yml"] }],
    });
    if (!selected) return;
    try {
      const path = selected as string;
      const contents = await invoke<string>("read_yaml_file", { path });
      loadText(contents);
      setFilePath(path);
      setDirty(false);
    } catch (e) {
      setError(`Failed to open file: ${e}`);
    }
  }, [loadText]);

  const handleSave = useCallback(async () => {
    let path = filePath;
    if (!path) {
      const selected = await save({
        title: "Save OpenBSE Model",
        filters: [{ name: "YAML", extensions: ["yaml", "yml"] }],
        defaultPath: "model.yaml",
      });
      if (!selected) return;
      path = selected;
    }
    try {
      await writeModel(path);
      setFilePath(path);
      setDirty(false);
    } catch (e) {
      setError(`Failed to save: ${e}`);
    }
  }, [filePath, writeModel]);

  const handleSaveAs = useCallback(async () => {
    const selected = await save({
      title: "Save OpenBSE Model As",
      filters: [{ name: "YAML", extensions: ["yaml", "yml"] }],
      defaultPath: filePath || "model.yaml",
    });
    if (!selected) return;
    try {
      await writeModel(selected);
      setFilePath(selected);
      setDirty(false);
    } catch (e) {
      setError(`Failed to save: ${e}`);
    }
  }, [filePath, writeModel]);

  // ===== Instance Management =====

  const getInstances = useCallback(
    (key: string): unknown[] => {
      const val = model[key];
      return Array.isArray(val) ? val : [];
    },
    [model]
  );

  const instanceCounts: Record<string, number> = {};
  for (const cls of classes) {
    if (cls.isArray) {
      instanceCounts[cls.key] = getInstances(cls.key).length;
    }
  }

  const selectedClass = classes.find((c) => c.key === selectedKey) ?? null;

  // ===== Results loading (shared) =====
  const loadAndParseCsv = useCallback(
    async (path: string): Promise<ResultCase | null> => {
      try {
        const contents = await invoke<string>("read_yaml_file", { path });
        await yieldToUI();
        const parsed = parseCsv(contents);
        const name = path.split("/").pop() ?? path;
        return { name, path, parsed };
      } catch (e) {
        setError(`Failed to load ${path}: ${e}`);
        return null;
      }
    },
    []
  );

  // Lazy-load CSV when active case changes (works from any view)
  useEffect(() => {
    if (resultsCases.length === 0) return;
    const c = resultsCases[resultsActiveIdx];
    if (!c || c.parsed) return;
    let cancelled = false;
    (async () => {
      setResultsLoading(true);
      const result = await loadAndParseCsv(c.path);
      if (cancelled) return;
      if (result) {
        setResultsCases((prev) => {
          const updated = [...prev];
          updated[resultsActiveIdx] = result;
          return updated;
        });
      }
      setResultsLoading(false);
    })();
    return () => { cancelled = true; };
  }, [resultsActiveIdx, resultsCases, loadAndParseCsv]);

  const handleLoadResultsFile = useCallback(async () => {
    const selected = await open({
      title: "Open Results CSV",
      multiple: true,
      directory: false,
      filters: [
        { name: "CSV Results", extensions: ["csv"] },
        { name: "All Files", extensions: ["*"] },
      ],
    });
    if (!selected) return;
    setResultsLoading(true);
    const paths = Array.isArray(selected) ? selected : [selected];
    const newCases: ResultCase[] = [];
    for (const p of paths) {
      const result = await loadAndParseCsv(p as string);
      if (result) newCases.push(result);
    }
    if (newCases.length > 0) {
      setResultsCases((prev) => [...prev, ...newCases]);
      setResultsActiveIdx(resultsCases.length);
      setSelectedVarIndices(new Set());
    }
    setResultsLoading(false);
    if (stageOf(view) !== "results") goTo("charts");
  }, [loadAndParseCsv, resultsCases.length, view, goTo]);

  const handleOpenFolder = useCallback(async () => {
    const selected = await open({
      title: "Open Project Folder",
      multiple: false,
      directory: true,
    });
    if (!selected) return;
    try {
      const result = await invoke<{ yaml_files: string[]; csv_files: string[] }>(
        "scan_project_folder",
        { dir: selected as string }
      );
      if (result.yaml_files.length > 0) {
        const yamlPath = result.yaml_files[0];
        try {
          const contents = await invoke<string>("read_yaml_file", { path: yamlPath });
          loadText(contents);
          setFilePath(yamlPath);
          setDirty(false);
        } catch (e) {
          setError(`Failed to load model: ${e}`);
        }
      }
      if (result.csv_files.length > 0) {
        setResultsLoading(true);
        // Sort: prefer main *_results.csv, then others
        const sorted = [...result.csv_files].sort((a, b) => {
          const aName = a.split("/").pop() ?? a;
          const bName = b.split("/").pop() ?? b;
          // Main results file (ends with _results.csv but not zone_, surface_, hvac_, sizing, summary)
          const isMain = (n: string) => n.endsWith("_results.csv") && !n.includes("zone_") && !n.includes("surface_") && !n.includes("hvac_") && !n.includes("sizing") && !n.includes("summary");
          const aMain = isMain(aName);
          const bMain = isMain(bName);
          if (aMain && !bMain) return -1;
          if (!aMain && bMain) return 1;
          return aName.localeCompare(bName);
        });
        const lazyCases: ResultCase[] = sorted.map((f) => ({
          name: f.split("/").pop() ?? f,
          path: f,
          parsed: null,
        }));
        const firstResult = await loadAndParseCsv(sorted[0]);
        if (firstResult) {
          lazyCases[0] = firstResult;
        } else if (sorted.length > 1) {
          // First file failed (maybe too large), try the next
          const fallback = await loadAndParseCsv(sorted[1]);
          if (fallback) lazyCases[1] = fallback;
          setResultsActiveIdx(1);
        }
        setResultsCases(lazyCases);
        setResultsActiveIdx(0);
        setSelectedVarIndices(new Set());
        setResultsLoading(false);
      }
      if (result.yaml_files.length === 0 && result.csv_files.length === 0) {
        setError("No YAML or CSV files found in the selected folder.");
      }
    } catch (e) {
      setError(`Failed to scan folder: ${e}`);
    }
  }, [loadAndParseCsv, loadText]);

  // ===== Simulation results auto-load =====
  // Read at completion time, not when the run started
  const modelRef = useRef(model);
  useEffect(() => {
    modelRef.current = model;
  }, [model]);
  const handleSimulationComplete = useCallback(
    async (kind: RunKind, csvPath: string | null) => {
      if (kind === "uncertainty") {
        goTo("results-uncertainty");
        return;
      }
      const sim = (modelRef.current.simulation ?? {}) as Record<string, unknown>;
      // Design-loads runs write JSON, not a results CSV; stay on the Run page.
      if (!csvPath || sim.run_mode === "design_loads") return;
      const params = modelRef.current.parametrics as { runs?: unknown[]; sweeps?: unknown[] } | undefined;
      const parametric =
        sim.run_parametrics !== false && (params?.runs?.length ?? 0) + (params?.sweeps?.length ?? 0) > 0;
      const resultsPage: ViewId = parametric ? "results-parametric" : "charts";
      setResultsLoading(true);

      // Scan the output folder for all CSV files the engine produced
      const dir = csvPath.substring(0, csvPath.lastIndexOf("/"));
      try {
        const scanResult = await invoke<{ yaml_files: string[]; csv_files: string[] }>(
          "scan_project_folder",
          { dir }
        );
        if (scanResult.csv_files.length > 1) {
          // Multiple CSVs — sort with main results first, load the primary one
          const sorted = [...scanResult.csv_files].sort((a, b) => {
            const aName = a.split("/").pop() ?? a;
            const bName = b.split("/").pop() ?? b;
            const isMain = (n: string) => n.endsWith("_results.csv") && !n.includes("zone_") && !n.includes("surface_") && !n.includes("hvac_") && !n.includes("sizing") && !n.includes("summary");
            const aMain = isMain(aName);
            const bMain = isMain(bName);
            if (aMain && !bMain) return -1;
            if (!aMain && bMain) return 1;
            return aName.localeCompare(bName);
          });
          const lazyCases: ResultCase[] = sorted.map((f) => ({
            name: f.split("/").pop() ?? f,
            path: f,
            parsed: null,
          }));
          const firstResult = await loadAndParseCsv(sorted[0]);
          if (firstResult) lazyCases[0] = firstResult;
          setResultsCases(lazyCases);
          setResultsActiveIdx(0);
          setSelectedVarIndices(new Set());
          setResultsLoading(false);
          goTo(resultsPage);
          return;
        }
      } catch {
        // Folder scan failed — fall back to loading just the single CSV
      }

      // Fallback: load just the reported CSV
      const result = await loadAndParseCsv(csvPath);
      if (result) {
        setResultsCases([result]);
        setResultsActiveIdx(0);
        setSelectedVarIndices(new Set());
      }
      setResultsLoading(false);
      goTo(resultsPage);
    },
    [loadAndParseCsv, goTo]
  );

  const { setting: themeSetting, theme, cycle: cycleTheme } = useThemeSetting();
  const sim = useSimulationRun(filePath, dirty, handleSave, handleSimulationComplete);

  // ===== Menu events =====
  useEffect(() => {
    const unlisten = listen<string>("menu-action", (event) => {
      switch (event.payload) {
        case "file_new": handleNew(); break;
        case "file_open": handleOpen(); break;
        case "file_save": handleSave(); break;
        case "file_save_as": handleSaveAs(); break;
        case "help_usage": setHelpOpen(true); break;
      }
    });
    return () => { unlisten.then((f) => f()); };
  }, [handleOpen, handleSave, handleSaveAs, handleNew]);

  if (loading) {
    return <div className="app-loading"><p>Loading schema...</p></div>;
  }

  if (error) {
    return (
      <div className="app-error">
        <h2>Error</h2>
        <pre>{error}</pre>
        <button className="btn-secondary" onClick={() => setError(null)}>Dismiss</button>
      </div>
    );
  }

  const fileName = filePath ? filePath.split("/").pop() || "model.yaml" : "Untitled";
  const activeResult = resultsCases[resultsActiveIdx] ?? null;
  const resultsName = activeResult?.name ?? null;
  const activeParsed = activeResult?.parsed ?? null;

  const resultsStatus = (
    <>
      {resultsName ? (
        <span className="results-loaded-badge" title={activeResult?.path ?? ""}>
          {resultsName}
          {resultsCases.length > 1 && ` (+${resultsCases.length - 1})`}
        </span>
      ) : (
        <span className="results-none-badge">No results loaded</span>
      )}
      {selectedVarIndices.size > 0 && (
        <button className="btn-header btn-small" onClick={clearAllVariables} title="Clear all selected variables">
          Clear {selectedVarIndices.size} vars
        </button>
      )}
    </>
  );

  return (
    <ThemeContext.Provider value={theme}>
    <div className="app">
      <header className="app-header app-header-stages">
        <div className="header-side">
          <img src={theme === "light" ? logoLightSvg : logoSvg} alt="OpenBSE Workbench" className="header-logo" />
          <OpenMenu
            items={[
              { label: "Project Folder...", hint: "Model and results together", onClick: handleOpenFolder },
              { label: "Model (YAML)...", hint: "Cmd+O", onClick: handleOpen },
              { label: "Results (CSV)...", hint: "One or more results files", onClick: handleLoadResultsFile },
            ]}
          />
          <span className="header-filename" title={filePath ?? undefined}>
            {fileName}{dirty && " *"}
          </span>
        </div>
        <StageSwitch view={view} onSelectStage={goToStage} />
        <div className="header-side header-side-right">
          <button
            className={`btn-header btn-unit-toggle ${unitSystem === "IP" ? "active" : ""}`}
            onClick={toggleUnitSystem}
            title={`Units: ${unitSystem} (click to switch to ${unitSystem === "SI" ? "IP" : "SI"})`}
          >
            {unitSystem}
          </button>
          <button
            className="btn-header btn-theme-toggle"
            onClick={cycleTheme}
            title={`Theme: ${THEME_LABEL[themeSetting]} (click for ${THEME_LABEL[NEXT_THEME[themeSetting]]})`}
            aria-label={`Theme: ${THEME_LABEL[themeSetting]}`}
          >
            {THEME_ICON[themeSetting]}
          </button>
          <button className="btn-header btn-help" onClick={() => setHelpOpen(true)}
            title="Help &amp; usage guide">?</button>
        </div>
      </header>
      <SubTabs view={view} onSelect={goTo} right={stageOf(view) === "results" ? resultsStatus : undefined} />

      <HelpDialog open={helpOpen} onClose={() => setHelpOpen(false)} />

      <main className="app-main">{renderView()}</main>

      {/* Run › Simulation is the full-size version of this bar */}
      {view !== "run-simulation" && <SimulationPanel modelPath={filePath} sim={sim} />}
    </div>
    </ThemeContext.Provider>
  );

  function renderView() {
    switch (view) {
      case "inputs":
        return (
          <div className="app-body">
            <ClassBrowser
              classes={classes}
              selectedKey={selectedKey}
              onSelect={setSelectedKey}
              instanceCounts={instanceCounts}
            />
            <div className="editor-panel">
              {selectedClass ? (
                <ClassEditor classInfo={selectedClass} model={model} updateModel={updateModel} />
              ) : (
                <div className="empty-state">
                  <p>Select an object class from the left panel to begin editing.</p>
                  <p className="hint">Open an existing model with <kbd>Cmd+O</kbd> or start adding objects to a new model.</p>
                </div>
              )}
            </div>
          </div>
        );
      case "geometry":
        return <GeometryView model={model} modelAtBase={modelAtBase} onModelChange={replaceModel} units={unitSystem} />;
      case "network":
        return (
          <NetworkView
            model={modelAtBase}
            parsedCsv={activeParsed}
            selectedVarIndices={selectedVarIndices}
            onToggleVariable={toggleVariable}
            onSetVariables={setVariables}
            onClearVariables={clearAllVariables}
            resultsCases={resultsCases}
            activeCaseIdx={resultsActiveIdx}
            onCaseChange={(idx) => { setResultsActiveIdx(idx); setSelectedVarIndices(new Set()); }}
            resultsLoading={resultsLoading}
            unitSystem={unitSystem}
          />
        );
      case "run-simulation":
        return (
          <RunSimulationView
            model={model}
            modelPath={filePath}
            sim={sim}
            updateModel={updateModel}
            onOpenParametric={() => goTo("run-parametric")}
          />
        );
      case "run-parametric":
        return (
          <RunParametricView
            classInfo={classes.find((c) => c.key === "parametrics") ?? null}
            model={model}
            updateModel={updateModel}
            onOpenResults={() => goTo("results-parametric")}
          />
        );
      case "run-uncertainty":
        return (
          <UncertaintyView
            model={model}
            modelPath={filePath}
            sim={sim}
            onModelChange={replaceModel}
            onOpenResults={() => goTo("results-uncertainty")}
          />
        );
      case "results-uncertainty":
        return (
          <UncertaintyResultsView
            modelPath={filePath}
            reloadKey={sim.resultsTick}
            running={sim.status === "running" && sim.kind === "uncertainty"}
            onOpenSetup={() => goTo("run-uncertainty")}
          />
        );
      case "charts":
        return (
          <ResultsView
            cases={resultsCases}
            activeCaseIdx={resultsActiveIdx}
            setActiveCaseIdx={setResultsActiveIdx}
            loading={resultsLoading}
            selectedVarIndices={selectedVarIndices}
            onToggleVariable={toggleVariable}
            onClearVariables={clearAllVariables}
            unitSystem={unitSystem}
          />
        );
      case "energy":
        return (
          <EnergyView
            cases={resultsCases}
            activeCaseIdx={resultsActiveIdx}
            setActiveCaseIdx={setResultsActiveIdx}
            loading={resultsLoading}
            unitSystem={unitSystem}
          />
        );
      case "comfort":
        return <ComfortView modelPath={filePath} reloadKey={resultsCases} unitSystem={unitSystem} />;
      case "results-parametric":
        return (
          <ParametricView
            cases={resultsCases}
            model={model}
            unitSystem={unitSystem}
            loadAndParseCsv={loadAndParseCsv}
            setCases={setResultsCases}
          />
        );
    }
  }
}

export default App;
