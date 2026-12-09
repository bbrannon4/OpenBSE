import { useEffect, useRef, useState } from "react";
import { statusLabel, type SimulationRun, type SimulationOutput } from "../lib/useSimulationRun";

interface SimulationPanelProps {
  modelPath: string | null;
  sim: SimulationRun;
}

/** The run bar at the foot of every page: weather file, status and Run. */
export function SimulationPanel({ modelPath, sim }: SimulationPanelProps) {
  const [expanded, setExpanded] = useState(false);
  const [lastStatus, setLastStatus] = useState(sim.status);
  if (sim.status !== lastStatus) {
    setLastStatus(sim.status);
    // Open the log when a run starts, as the bar always has.
    if (sim.status === "running") setExpanded(true);
  }
  const label = statusLabel(sim.status);
  const running = sim.status === "running";

  return (
    <div className="simulation-bar">
      <div className="simulation-toolbar">
        <div className="sim-toolbar-left">
          {label && (
            <span className={`sim-status sim-status-${sim.status}`}>
              {sim.kind === "uncertainty" ? `Uncertainty analysis: ${running ? sim.progress : label}` : label}
            </span>
          )}
          {running && (
            <button className="btn-header" onClick={sim.stop} title="Stop the run (an uncertainty analysis keeps its finished runs)">
              Stop
            </button>
          )}
          {sim.lines.length > 0 && (
            <button
              className="btn-header"
              onClick={() => setExpanded(!expanded)}
              title={expanded ? "Collapse output" : "Expand output"}
            >
              {expanded ? "Hide Output" : "Show Output"}
            </button>
          )}
        </div>
        <div className="sim-toolbar-right">
          <WeatherPicker sim={sim} />
          <button
            className="btn-run"
            onClick={sim.run}
            disabled={!modelPath || running}
            title={modelPath ? "Run simulation (saves first if needed)" : "Save the model first"}
          >
            {running && sim.kind === "simulation" ? "Running..." : "Run Simulation"}
          </button>
        </div>
      </div>
      {expanded && sim.lines.length > 0 && (
        <SimulationLog lines={sim.lines} resultCsvPath={sim.status === "success" && sim.kind === "simulation" ? sim.resultCsvPath : null} />
      )}
    </div>
  );
}

export function WeatherPicker({ sim }: { sim: SimulationRun }) {
  const name = sim.weatherPath?.split(/[\\/]/).pop() ?? null;
  return (
    <>
      <button className="btn-header" onClick={sim.pickWeather} title="Select EPW weather file">
        Weather
      </button>
      {name ? (
        <>
          <span className="sim-weather-name" title={sim.weatherPath ?? undefined}>
            {name}
          </span>
          <button
            className="btn-header"
            onClick={sim.clearWeather}
            title="Clear selection and use weather_files from the model"
          >
            ×
          </button>
        </>
      ) : (
        <span className="sim-weather-name sim-weather-default" title="No file picked: the run uses weather_files from the model">
          from model
        </span>
      )}
    </>
  );
}

export function SimulationLog({
  lines,
  resultCsvPath,
  className = "",
}: {
  lines: SimulationOutput[];
  resultCsvPath: string | null;
  className?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (ref.current) ref.current.scrollTop = ref.current.scrollHeight;
  }, [lines]);
  return (
    <div className={`simulation-output ${className}`} ref={ref}>
      {lines.map((line, i) => (
        <LogLine key={i} output={line} />
      ))}
      {resultCsvPath && <div className="sim-line sim-result">Results saved to: {resultCsvPath}</div>}
    </div>
  );
}

type LogLevel = "error" | "warn" | "info" | "debug";

// The engine logs through env_logger: `[2026-12-09T03:40:29Z INFO  openbse] message`.
const LOG_LINE = /^\[(\S+)\s+(ERROR|WARN|INFO|DEBUG|TRACE)\s+([^\]]+)\]\s?(.*)$/;

/** The level of a line without a log prefix: a panic or a plain error message is an error. */
function plainLevel(text: string): LogLevel {
  if (/panicked|^error\b|\berror:|fatal/i.test(text)) return "error";
  if (/^warn(ing)?\b/i.test(text)) return "warn";
  return "info";
}

/**
 * One log line, coloured by its log level. The engine writes all of its log to
 * stderr, INFO included, so the stream says nothing about whether a line is a problem.
 */
function LogLine({ output }: { output: SimulationOutput }) {
  const m = LOG_LINE.exec(output.line);
  if (!m) {
    return <div className={`sim-line sim-line-${plainLevel(output.line)}`}>{output.line}</div>;
  }
  const [, time, rawLevel, module, message] = m;
  const level: LogLevel =
    rawLevel === "ERROR" ? "error" : rawLevel === "WARN" ? "warn" : rawLevel === "INFO" ? "info" : "debug";
  return (
    <div className={`sim-line sim-line-${level}`}>
      <span className="sim-line-meta">[{time} </span>
      <span className={`sim-line-level sim-level-${level}`}>{rawLevel.padEnd(5)}</span>
      <span className="sim-line-meta"> {module}]</span> {message}
    </div>
  );
}
