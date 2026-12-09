import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  parseUncertaintyRuns,
  parseUncertaintySummary,
  uncertaintyRunsPath,
  uncertaintySummaryPath,
} from "../lib/uncertain";
import type { UncertaintyRuns, UncertaintySummary } from "../lib/uncertain";
import { UncertaintyResults } from "./UncertaintyResults";

interface UncertaintyResultsViewProps {
  modelPath: string | null;
  /** Changes as an analysis writes its result files, to read them again. */
  reloadKey: unknown;
  running: boolean;
  onOpenSetup: () => void;
}

/** Results › Uncertainty: the charts, statistics and run table of the model's last analysis. */
export function UncertaintyResultsView({ modelPath, reloadKey, running, onOpenSetup }: UncertaintyResultsViewProps) {
  const [results, setResults] = useState<Results>({ summary: null, runs: null });

  useEffect(() => {
    let cancelled = false;
    readResults(modelPath).then((r) => {
      if (!cancelled) setResults(r);
    });
    return () => {
      cancelled = true;
    };
  }, [modelPath, reloadKey]);

  const empty = !results.summary && !results.runs;
  return (
    <div className="uncertainty-view">
      <section className="uncertainty-section">
        <h3>
          Uncertainty analysis results{" "}
          <button className="btn-header" onClick={onOpenSetup} title="Inputs, mode and Run Analysis">
            Set Up Analysis
          </button>
        </h3>
        {running && <p className="hint">An analysis is running: results update as each run finishes.</p>}
        {empty && !running ? (
          <p className="hint">
            {modelPath
              ? "No analysis results for this model yet. Set up and run one in Run › Uncertainty."
              : "Open or save a model to see its uncertainty analysis results."}
          </p>
        ) : (
          <UncertaintyResults summary={results.summary} runs={results.runs} />
        )}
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
