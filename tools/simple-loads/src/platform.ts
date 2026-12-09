/**
 * Desktop/browser bridge. In the desktop app (Tauri) files go through native
 * dialogs and the bundled OpenBSE engine can be run; in a browser we fall back
 * to downloads and file inputs, and running isn't available.
 */
import { invoke } from "@tauri-apps/api/core";
import { downloadText } from "./model/persistence";

export const isDesktop = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export type FileKind = "project" | "yaml";

const FILTERS: Record<FileKind, { name: string; extensions: string[]; mime: string }> = {
  project: { name: "Simple Loads project", extensions: ["sload.json", "json"], mime: "application/json" },
  yaml: { name: "OpenBSE model", extensions: ["yaml", "yml"], mime: "application/x-yaml" },
};

/** Save text; returns the saved path (desktop), the file name (browser), or null if cancelled. */
export async function saveText(
  kind: FileKind,
  fileName: string,
  contents: string,
  directory?: string | null,
): Promise<string | null> {
  const f = FILTERS[kind];
  if (!isDesktop) {
    downloadText(fileName, contents, f.mime);
    return fileName;
  }
  return invoke<string | null>("save_text_file", {
    fileName,
    contents,
    filterName: f.name,
    extensions: f.extensions,
    directory: directory ?? null,
  });
}

export interface OpenedFile {
  path: string;
  contents: string;
}

/** Desktop only: native open dialog. */
export function openText(kind: FileKind): Promise<OpenedFile | null> {
  const f = FILTERS[kind];
  return invoke<OpenedFile | null>("open_text_file", { filterName: f.name, extensions: f.extensions });
}

/** Desktop only: pick an EPW and return its absolute path. */
export function pickWeatherFile(): Promise<string | null> {
  return invoke<string | null>("pick_file", { filterName: "EnergyPlus weather", extensions: ["epw"] });
}

export interface RunOutput {
  /** Contents of `<stem>_design_loads.json`. */
  json: string;
  jsonName: string;
  log: string;
  folder: string;
  engine: string;
}

/** Desktop only: run the bundled engine on the exported YAML (design loads). An empty weather path runs without one. */
export function runSimulation(args: {
  yaml: string;
  stem: string;
  weather: string;
  baseDir: string | null;
}): Promise<RunOutput> {
  return invoke<RunOutput>("run_simulation", args);
}

export function engineLocation(): Promise<string> {
  return invoke<string>("engine_path");
}

export function openFolder(path: string): Promise<void> {
  return invoke<void>("open_folder", { path });
}

/** Folder containing a file path (either separator). */
export function dirName(path: string): string {
  const i = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return i > 0 ? path.slice(0, i) : path;
}

export function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
