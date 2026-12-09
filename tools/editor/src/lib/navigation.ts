// The Workbench is organised by stage of work: build the model, run it, read
// the results. Each stage has its own pages, shown as sub-tabs.

export type Stage = "model" | "run" | "results";

export type ViewId =
  | "inputs"
  | "geometry"
  | "network"
  | "run-simulation"
  | "run-parametric"
  | "run-uncertainty"
  | "charts"
  | "energy"
  | "comfort"
  | "results-parametric"
  | "results-uncertainty";

export interface PageInfo {
  id: ViewId;
  label: string;
  title: string;
}

export interface StageInfo {
  key: Stage;
  label: string;
  title: string;
  pages: PageInfo[];
}

export const STAGES: StageInfo[] = [
  {
    key: "model",
    label: "Model",
    title: "Build and inspect the model",
    pages: [
      { id: "inputs", label: "Inputs", title: "Edit the model's objects and fields" },
      { id: "geometry", label: "Geometry", title: "3D view of the model's surfaces: move corners and push or pull surfaces" },
      { id: "network", label: "HVAC Network", title: "Air-side and water-side system diagram" },
    ],
  },
  {
    key: "run",
    label: "Run",
    title: "Set up and start simulations",
    pages: [
      { id: "run-simulation", label: "Simulation", title: "Weather, run mode and the live log" },
      { id: "run-parametric", label: "Parametric Runs", title: "Define and run parametric cases" },
      { id: "run-uncertainty", label: "Uncertainty", title: "Uncertain inputs and uncertainty / sensitivity analysis" },
    ],
  },
  {
    key: "results",
    label: "Results",
    title: "Read simulation results",
    pages: [
      { id: "charts", label: "Time Series", title: "Plot any result variable over time" },
      { id: "energy", label: "Energy", title: "Monthly and annual energy by end use, unmet hours" },
      { id: "comfort", label: "Comfort", title: "Comfort grid in 3D and plan" },
      { id: "results-parametric", label: "Parametric", title: "Compare parametric runs" },
      { id: "results-uncertainty", label: "Uncertainty", title: "Uncertainty statistics and input rankings" },
    ],
  },
];

export function stageOf(view: ViewId): Stage {
  return STAGES.find((s) => s.pages.some((p) => p.id === view))!.key;
}

export const FIRST_PAGE: Record<Stage, ViewId> = {
  model: "inputs",
  run: "run-simulation",
  results: "charts",
};
