import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { getRememberedWeather, rememberWeather } from "./weather-memory";

export interface SimulationOutput {
  stream: "stdout" | "stderr";
  line: string;
}

interface SimulationDone {
  success: boolean;
  code: number | null;
  output_path: string | null;
}

export type SimStatus = "idle" | "running" | "success" | "error";

/** A plain run (`openbse`, including parametric cases) or `openbse uncertainty`. */
export type RunKind = "simulation" | "uncertainty";

export function statusLabel(status: SimStatus): string {
  return status === "running" ? "Running..." : status === "success" ? "Complete" : status === "error" ? "Failed" : "";
}

export interface SimulationRun {
  weatherPath: string | null;
  pickWeather: () => Promise<void>;
  clearWeather: () => void;
  status: SimStatus;
  /** Kind of the current or last run; null before the first. */
  kind: RunKind | null;
  lines: SimulationOutput[];
  resultCsvPath: string | null;
  /** Uncertainty progress, e.g. "Run 3/13: Heating setpoint at max". */
  progress: string;
  /** Bumped whenever an uncertainty run's result files may have changed. */
  resultsTick: number;
  run: () => Promise<void>;
  runUncertainty: () => Promise<void>;
  stop: () => Promise<void>;
}

const UNCERTAINTY_RUN = /Uncertainty run (\d+\/\S+): (.*)$/;

/**
 * Every engine run the Workbench starts. It lives in the App, so the run bar
 * on every page shares one weather choice, status and log, only one run goes
 * at a time, and a run that finishes while another page is open still opens
 * its results.
 */
export function useSimulationRun(
  modelPath: string | null,
  dirty: boolean,
  onSave: () => Promise<void>,
  onComplete: (kind: RunKind, csvPath: string | null) => void
): SimulationRun {
  const [weatherPath, setWeatherPath] = useState<string | null>(() => getRememberedWeather(modelPath));
  const [trackedModelPath, setTrackedModelPath] = useState(modelPath);
  if (modelPath !== trackedModelPath) {
    setTrackedModelPath(modelPath);
    const saved = getRememberedWeather(modelPath);
    // Keep a selection made on a not-yet-saved model once it gets a path
    if (saved || trackedModelPath !== null) setWeatherPath(saved);
  }
  const [status, setStatus] = useState<SimStatus>("idle");
  const [kind, setKind] = useState<RunKind | null>(null);
  const [lines, setLines] = useState<SimulationOutput[]>([]);
  const [resultCsvPath, setResultCsvPath] = useState<string | null>(null);
  const [progress, setProgress] = useState("");
  const [resultsTick, setResultsTick] = useState(0);

  // The run this hook started, if any: the backend broadcasts every run's events.
  const active = useRef<RunKind | null>(null);
  const completeRef = useRef(onComplete);
  useEffect(() => {
    completeRef.current = onComplete;
  }, [onComplete]);

  useEffect(() => {
    const unOut = listen<SimulationOutput>("simulation-output", (e) => {
      if (!active.current) return;
      setLines((prev) => [...prev, e.payload]);
      const m = active.current === "uncertainty" ? UNCERTAINTY_RUN.exec(e.payload.line) : null;
      if (m) {
        setProgress(`Run ${m[1]}: ${m[2]}`);
        // A run starting means the one before it has been written.
        setResultsTick((t) => t + 1);
      }
    });
    const unDone = listen<SimulationDone>("simulation-done", (e) => {
      const finished = active.current;
      if (!finished) return;
      active.current = null;
      setStatus(e.payload.success ? "success" : "error");
      const csv = e.payload.output_path ?? null;
      setResultCsvPath(csv);
      if (finished === "uncertainty") setResultsTick((t) => t + 1);
      if (e.payload.success) completeRef.current(finished, csv);
    });
    return () => {
      unOut.then((f) => f());
      unDone.then((f) => f());
    };
  }, []);

  const pickWeather = useCallback(async () => {
    const selected = await openDialog({
      title: "Select Weather File",
      multiple: false,
      directory: false,
      filters: [
        { name: "EPW Weather", extensions: ["epw"] },
        { name: "All Files", extensions: ["*"] },
      ],
    });
    if (!selected) return;
    setWeatherPath(selected as string);
    if (modelPath) rememberWeather(modelPath, selected as string);
  }, [modelPath]);

  const clearWeather = useCallback(() => {
    setWeatherPath(null);
    if (modelPath) rememberWeather(modelPath, null);
  }, [modelPath]);

  const start = useCallback(
    async (runKind: RunKind) => {
      if (!modelPath || active.current) return;
      try {
        if (dirty) await onSave();
      } catch (e) {
        // The file on disk may still be usable
        console.error("Save failed:", e);
      }
      if (weatherPath) rememberWeather(modelPath, weatherPath);

      setLines([]);
      setResultCsvPath(null);
      setProgress(runKind === "uncertainty" ? "Starting..." : "");
      setKind(runKind);
      setStatus("running");
      active.current = runKind;
      try {
        await invoke("run_simulation", {
          modelPath,
          weatherPath,
          outputPath: modelPath.replace(/\.(yaml|yml)$/i, "_results.csv"),
          ...(runKind === "uncertainty" ? { uncertaintyArgs: [] } : {}),
        });
      } catch (e) {
        // Spawn failures never send simulation-done; a failed run sends it first.
        if (active.current) {
          active.current = null;
          setStatus("error");
        }
        setLines((prev) => [...prev, { stream: "stderr", line: String(e) }]);
      }
    },
    [modelPath, weatherPath, dirty, onSave]
  );

  const run = useCallback(() => start("simulation"), [start]);
  const runUncertainty = useCallback(() => start("uncertainty"), [start]);

  const stop = useCallback(async () => {
    if (!active.current) return;
    if (active.current === "uncertainty") setProgress("Stopping after the current run...");
    await invoke("stop_simulation");
  }, []);

  return {
    weatherPath,
    pickWeather,
    clearWeather,
    status,
    kind,
    lines,
    resultCsvPath,
    progress,
    resultsTick,
    run,
    runUncertainty,
    stop,
  };
}
