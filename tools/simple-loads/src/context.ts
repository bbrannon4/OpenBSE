import { createContext, useContext } from "react";
import type { LoadedResults } from "./model/designLoads";
import type { Project } from "./model/types";

export interface ProjectContextValue {
  project: Project;
  /** Mutate a deep copy of the project; the copy becomes the new state. */
  update: (mutate: (draft: Project) => void) => void;
  /** Loaded simulation results; kept in memory only, not saved with the project. */
  results: LoadedResults | null;
  setResults: (r: LoadedResults | null) => void;
  /** Desktop: folder of the last opened/saved project file; relative weather paths resolve against it. */
  projectDir: string | null;
  saveProject: () => Promise<void>;
  /** Save the OpenBSE YAML (callers must check validation first). */
  saveModel: () => Promise<void>;
  /** Desktop: last engine run. */
  run: RunState;
  startRun: () => Promise<void>;
  /** Open the (advanced) model check page. */
  showChecks: () => void;
}

export type RunState =
  | { status: "idle" }
  | { status: "running"; startedAt: number }
  | { status: "done"; seconds: number; folder: string; log: string; engine: string }
  /** `invalid`: the model has validation errors, so it wasn't run. */
  | { status: "error"; message: string; invalid?: boolean };

export const ProjectContext = createContext<ProjectContextValue | null>(null);

export function useProject(): ProjectContextValue {
  const ctx = useContext(ProjectContext);
  if (!ctx) throw new Error("useProject must be used inside ProjectContext");
  return ctx;
}
