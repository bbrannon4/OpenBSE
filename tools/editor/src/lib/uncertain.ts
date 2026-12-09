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
