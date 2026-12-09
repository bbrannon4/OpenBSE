/**
 * Uncertain inputs: `!uncertain { value, min, max }` in the model YAML.
 *
 * The YAML layer (yaml-doc.ts) reads a tagged number as
 * `{ "!uncertain": { value, min, max, distribution?, name? } }` and writes it
 * back with its tag. `value` is the base assumption that a plain run uses;
 * `openbse uncertainty` varies the number between `min` and `max`.
 */

export const UNCERTAIN_KEY = "!uncertain";

export type Distribution = "uniform" | "triangular";

export interface UncertainSpec {
  value: number;
  min: number;
  max: number;
  distribution?: Distribution;
  name?: string;
  /** Round samples to whole numbers (for integer fields). */
  integer?: boolean;
}

export interface UncertainValue {
  [UNCERTAIN_KEY]: UncertainSpec;
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

export function isUncertain(v: unknown): v is UncertainValue {
  return isObj(v) && Object.keys(v).length === 1 && isObj(v[UNCERTAIN_KEY]);
}

/** The base value of a field: the number itself, or an uncertain value's `value`. */
export function baseValue(v: unknown): unknown {
  return isUncertain(v) ? v[UNCERTAIN_KEY].value : v;
}

/** Mark a number uncertain with a ±10 % range (±1 around zero) to edit. */
export function makeUncertain(v: number): UncertainValue {
  const d = v === 0 ? 1 : Math.abs(v) * 0.1;
  const round = (x: number) => Number(x.toPrecision(6));
  return { [UNCERTAIN_KEY]: { value: v, min: round(v - d), max: round(v + d) } };
}

/** Problems with a range, matching the engine's checks. */
export function rangeErrors(spec: UncertainSpec): string[] {
  const errs: string[] = [];
  const nums = [spec.value, spec.min, spec.max];
  if (nums.some((n) => typeof n !== "number" || !Number.isFinite(n))) {
    errs.push("value, min and max must all be numbers");
    return errs;
  }
  if (!(spec.min < spec.max)) errs.push("min must be less than max");
  if (spec.value < spec.min || spec.value > spec.max) errs.push("value must lie between min and max");
  return errs;
}

/** A model with every uncertain value replaced by its base value (for views that only read numbers). */
export function baseModel<T>(v: T): T {
  if (isUncertain(v)) return v[UNCERTAIN_KEY].value as unknown as T;
  if (Array.isArray(v)) {
    let changed = false;
    const out = v.map((x) => {
      const b = baseModel(x);
      if (b !== x) changed = true;
      return b;
    });
    return (changed ? out : v) as unknown as T;
  }
  if (isObj(v)) {
    let changed = false;
    const out: Record<string, unknown> = {};
    for (const [k, x] of Object.entries(v)) {
      const b = baseModel(x);
      if (b !== x) changed = true;
      out[k] = b;
    }
    return (changed ? out : v) as T;
  }
  return v;
}

/** One uncertain input found in the model. */
export interface UncertainEntry {
  /** Column name the engine uses: `name:` from the tag, else nearest named object + field. */
  label: string;
  /** Keys and indices from the model root to the field. */
  path: (string | number)[];
  spec: UncertainSpec;
}

function pathText(path: (string | number)[]): string {
  let s = "";
  for (const p of path) {
    if (typeof p === "number") s += `[${p}]`;
    else s += s ? `.${p}` : p;
  }
  return s;
}

const SETTINGS_SECTIONS = new Set(["parametrics", "uncertainty"]);

/** Every uncertain input in document order, labelled as the engine labels them. */
export function listUncertain(model: Record<string, unknown>): UncertainEntry[] {
  const out: UncertainEntry[] = [];
  const walk = (v: unknown, path: (string | number)[], anchor: { name: string; depth: number } | null) => {
    if (isUncertain(v)) {
      const spec = v[UNCERTAIN_KEY];
      const label = spec.name ?? (anchor ? `${anchor.name}.${pathText(path.slice(anchor.depth))}` : pathText(path));
      out.push({ label, path, spec });
      return;
    }
    if (Array.isArray(v)) {
      v.forEach((x, i) => walk(x, [...path, i], anchor));
    } else if (isObj(v)) {
      const here = typeof v.name === "string" ? { name: v.name, depth: path.length } : anchor;
      for (const [k, x] of Object.entries(v)) {
        if (path.length === 0 && SETTINGS_SECTIONS.has(k)) continue;
        walk(x, [...path, k], here);
      }
    }
  };
  walk(model, [], null);
  return out;
}

/** A copy of `model` with the value at `path` replaced. */
export function setAtPath<T>(model: T, path: (string | number)[], value: unknown): T {
  if (path.length === 0) return value as T;
  const [head, ...rest] = path;
  if (Array.isArray(model)) {
    const copy = [...model];
    copy[head as number] = setAtPath(copy[head as number], rest, value);
    return copy as unknown as T;
  }
  const obj = (isObj(model) ? model : {}) as Record<string, unknown>;
  return { ...obj, [head]: setAtPath(obj[head as string], rest, value) } as T;
}

// ─── Analysis results ────────────────────────────────────────────────────────

/** Split one CSV line, honouring double-quoted fields. */
export function splitQuotedCsv(line: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quoted) {
      if (c === '"' && line[i + 1] === '"') {
        cur += '"';
        i++;
      } else if (c === '"') {
        quoted = false;
      } else {
        cur += c;
      }
    } else if (c === '"') {
      quoted = true;
    } else if (c === ",") {
      out.push(cur);
      cur = "";
    } else {
      cur += c;
    }
  }
  out.push(cur);
  return out;
}

export interface CsvTable {
  title: string;
  header: string[];
  rows: string[][];
}

/** `<stem>_uncertainty_summary.csv`: key/value design lines, then titled tables. */
export interface UncertaintySummary {
  meta: [string, string][];
  inputs: CsvTable | null;
  statistics: CsvTable | null;
  ranking: CsvTable | null;
}

export function parseUncertaintySummary(text: string): UncertaintySummary {
  const blocks = text
    .replace(/\r/g, "")
    .split(/\n\s*\n/)
    .map((b) => b.split("\n").filter((l) => l.length > 0))
    .filter((b) => b.length > 0);
  const result: UncertaintySummary = { meta: [], inputs: null, statistics: null, ranking: null };
  blocks.forEach((lines, i) => {
    if (i === 0) {
      result.meta = lines.slice(1).map((l) => {
        const [k, ...rest] = splitQuotedCsv(l);
        return [k, rest.join(",")] as [string, string];
      });
      return;
    }
    const table: CsvTable = {
      title: lines[0],
      header: lines.length > 1 ? splitQuotedCsv(lines[1]) : [],
      rows: lines.slice(2).map(splitQuotedCsv),
    };
    if (table.title === "Inputs") result.inputs = table;
    else if (table.title === "Statistics") result.statistics = table;
    else if (table.title.startsWith("Input Ranking")) result.ranking = table;
  });
  return result;
}

/** Path of the analysis summary for a model file. */
export function uncertaintySummaryPath(modelPath: string): string {
  return modelPath.replace(/\.(yaml|yml)$/i, "") + "_uncertainty_summary.csv";
}

/** Path of the per-run results table for a model file. */
export function uncertaintyRunsPath(modelPath: string): string {
  return modelPath.replace(/\.(yaml|yml)$/i, "") + "_uncertainty_runs.csv";
}

/** Split CSV text into rows, honouring quoted fields (which may hold commas or newlines). */
export function parseCsv(text: string): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let cur = "";
  let quoted = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (c === '"' && text[i + 1] === '"') {
        cur += '"';
        i++;
      } else if (c === '"') {
        quoted = false;
      } else {
        cur += c;
      }
    } else if (c === '"') {
      quoted = true;
    } else if (c === ",") {
      row.push(cur);
      cur = "";
    } else if (c === "\n" || c === "\r") {
      if (c === "\r" && text[i + 1] === "\n") i++;
      row.push(cur);
      rows.push(row);
      row = [];
      cur = "";
    } else {
      cur += c;
    }
  }
  if (cur !== "" || row.length > 0) {
    row.push(cur);
    rows.push(row);
  }
  return rows.filter((r) => r.length > 1 || r[0] !== "");
}

export interface RunRow {
  run: string;
  case: string;
  /** "ok", or "failed: <reason>". */
  status: string;
  ok: boolean;
  isBase: boolean;
  inputs: number[];
  /** Empty for a failed run (it has no outputs). */
  outputs: number[];
}

/** `<stem>_uncertainty_runs.csv`: one row per finished run. */
export interface UncertaintyRuns {
  inputNames: string[];
  outputNames: string[];
  rows: RunRow[];
}

/** Every output column is an annual metric in kWh or hours. */
const OUTPUT_COLUMN = /\[(kWh|h)\]$/;

/**
 * Parse the runs table. `inputCount` comes from the summary's Inputs table;
 * without it the input columns are the ones before the first kWh/h column.
 */
export function parseUncertaintyRuns(text: string, inputCount?: number): UncertaintyRuns {
  const [header = [], ...body] = parseCsv(text);
  const rest = header.slice(3);
  const nIn = inputCount ?? Math.max(0, rest.findIndex((h) => OUTPUT_COLUMN.test(h)));
  const inputNames = rest.slice(0, nIn);
  const outputNames = rest.slice(nIn);
  const rows = body.map((r): RunRow => {
    const status = r[2] ?? "";
    const ok = status === "ok";
    return {
      run: r[0] ?? "",
      case: r[1] ?? "",
      status,
      ok,
      isBase: r[1] === "base",
      inputs: r.slice(3, 3 + nIn).map(Number),
      outputs: ok ? r.slice(3 + nIn, 3 + nIn + outputNames.length).map(Number) : [],
    };
  });
  return { inputNames, outputNames, rows };
}

/** Outputs that are non-zero in at least one finished run (the rest are unused end uses). */
export function liveOutputs(runs: UncertaintyRuns): number[] {
  return runs.outputNames
    .map((_, k) => k)
    .filter((k) => runs.rows.some((r) => r.ok && r.outputs[k] !== 0));
}

/**
 * The runs the statistics describe, as the engine computes them: finished runs,
 * without the base run in Latin hypercube mode.
 */
export function statisticRuns(runs: UncertaintyRuns, mode: string): RunRow[] {
  return runs.rows.filter((r) => r.ok && (mode !== "lhs" || !r.isBase));
}

/** Percentile, Hyndman & Fan type 7 (linear between order statistics), as the engine uses. */
export function percentile(values: number[], p: number): number {
  const s = [...values].sort((a, b) => a - b);
  if (s.length === 0) return NaN;
  const h = (s.length - 1) * (p / 100);
  const lo = Math.floor(h);
  const hi = Math.min(lo + 1, s.length - 1);
  return s[lo] + (h - lo) * (s[hi] - s[lo]);
}

export interface Bin {
  lo: number;
  hi: number;
  count: number;
}

/** Equal-width histogram with about sqrt(n) bins (5 to 30); a constant sample gets one bin. */
export function histogram(values: number[]): Bin[] {
  if (values.length === 0) return [];
  const min = Math.min(...values);
  const max = Math.max(...values);
  if (max === min) return [{ lo: min, hi: max, count: values.length }];
  const nBins = Math.min(30, Math.max(5, Math.ceil(Math.sqrt(values.length))));
  const width = (max - min) / nBins;
  const bins: Bin[] = Array.from({ length: nBins }, (_, i) => ({
    lo: min + i * width,
    hi: i === nBins - 1 ? max : min + (i + 1) * width,
    count: 0,
  }));
  for (const v of values) bins[Math.min(nBins - 1, Math.floor((v - min) / width))].count++;
  return bins;
}

/** Empirical cumulative distribution: sorted values with the fraction at or below each. */
export function ecdf(values: number[]): [number, number][] {
  const s = [...values].sort((a, b) => a - b);
  return s.map((v, i) => [v, (i + 1) / s.length]);
}

export interface TornadoBar {
  input: string;
  atMin: number;
  atMax: number;
}

/** Ranking rows of one output as tornado bars (one-at-a-time swing or factorial main effect). */
export function tornadoBars(ranking: CsvTable, output: string): TornadoBar[] {
  return ranking.rows
    .filter((r) => r[0] === output)
    .map((r) => ({ input: r[2], atMin: Number(r[3]), atMax: Number(r[4]) }));
}

/** Spearman ranking rows of one output. */
export function spearmanBars(ranking: CsvTable, output: string): { input: string; rho: number }[] {
  return ranking.rows.filter((r) => r[0] === output).map((r) => ({ input: r[2], rho: Number(r[3]) }));
}

/** The summary's `Status` line: "complete", "in progress" or "stopped early". */
export function summaryMeta(summary: UncertaintySummary, key: string): string | undefined {
  return summary.meta.find(([k]) => k === key)?.[1];
}
