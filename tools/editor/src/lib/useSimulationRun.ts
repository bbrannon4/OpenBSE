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

export function statusLabel(status: SimStatus): string {
  return status === "running" ? "Running..." : status === "success" ? "Complete" : status === "error" ? "Failed" : "";
}

export interface SimulationRun {
  weatherPath: string | null;
  pickWeather: () => Promise<void>;
  clearWeather: () => void;
  status: SimStatus;
  lines: SimulationOutput[];
  resultCsvPath: string | null;
  run: () => Promise<void>;
}

/**
 * Plain `openbse` runs, owned by the App so the run bar on every page shares
 * one weather choice, status and log, and a run that finishes while another
 * page is open still loads its results.
 */
export function useSimulationRun(
  modelPath: string | null,
  dirty: boolean,
  onSave: () => Promise<void>,
  onComplete: (csvPath: string | null) => void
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
  const [lines, setLines] = useState<SimulationOutput[]>([]);
  const [resultCsvPath, setResultCsvPath] = useState<string | null>(null);

  // The backend broadcasts every run's events; this hook reacts only to the
  // runs it started (the Uncertainty page starts its own).
  const ownRun = useRef(false);
  const completeRef = useRef(onComplete);
  useEffect(() => {
    completeRef.current = onComplete;
  }, [onComplete]);

  useEffect(() => {
    const unOut = listen<SimulationOutput>("simulation-output", (e) => {
      if (ownRun.current) setLines((prev) => [...prev, e.payload]);
    });
    const unDone = listen<SimulationDone>("simulation-done", (e) => {
      if (!ownRun.current) return;
      ownRun.current = false;
      setStatus(e.payload.success ? "success" : "error");
      const csv = e.payload.output_path ?? null;
      setResultCsvPath(csv);
      if (e.payload.success) completeRef.current(csv);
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

  const run = useCallback(async () => {
    if (!modelPath) return;
    try {
      if (dirty) await onSave();
    } catch (e) {
      // The file on disk may still be usable
      console.error("Save failed:", e);
    }
    if (weatherPath) rememberWeather(modelPath, weatherPath);

    setLines([]);
    setResultCsvPath(null);
    setStatus("running");
    ownRun.current = true;
    try {
      await invoke("run_simulation", {
        modelPath,
        weatherPath,
        outputPath: modelPath.replace(/\.(yaml|yml)$/i, "_results.csv"),
      });
    } catch (e) {
      // Spawn failures never send simulation-done; a failed run sends it first.
      if (ownRun.current) {
        ownRun.current = false;
        setStatus("error");
      }
      setLines((prev) => [...prev, { stream: "stderr", line: String(e) }]);
    }
  }, [modelPath, weatherPath, dirty, onSave]);

  return { weatherPath, pickWeather, clearWeather, status, lines, resultCsvPath, run };
}
