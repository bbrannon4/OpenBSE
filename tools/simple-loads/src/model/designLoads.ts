// Results of an OpenBSE design-loads run (`<stem>_design_loads.json`).
// Field names mirror the engine's JSON (crates/openbse-io/src/loads.rs).
// All values are SI: W, m², m³/s, °C.

export interface Components {
  people: number;
  lighting: number;
  equipment: number;
  walls: number;
  roofs: number;
  floors: number;
  ground: number;
  interior: number;
  windows_conduction: number;
  windows_solar: number;
  infiltration: number;
  ventilation: number;
  other: number;
}

export interface LatentComponents {
  people: number;
  equipment: number;
  infiltration: number;
  ventilation: number;
}

export interface HeatingPeak {
  /** Heating load [W], positive. */
  load: number;
  outdoor_dry_bulb: number;
  /** Positive = heat gain to the space, so heat losses are negative. */
  components: Components;
}

export interface CoolingPeak {
  sensible: number;
  latent: number;
  total: number;
  month: number;
  /** Hour ending, 1–24. */
  hour: number;
  outdoor_dry_bulb: number;
  outdoor_wet_bulb: number;
  components: Components;
  latent_components: LatentComponents;
  profile_sensible: number[];
  profile_latent: number[];
}

export interface Diversity {
  people: number;
  lighting: number;
  equipment: number;
}

export interface ZoneLoads {
  name: string;
  floor_area: number;
  heating_setpoint: number;
  cooling_setpoint: number;
  ventilation_flow: number;
  heating: HeatingPeak;
  cooling: CoolingPeak;
}

export interface SystemLoads {
  name: string;
  plant: string;
  zones: string[];
  diversity: Diversity;
  floor_area: number;
  ventilation_flow: number;
  heating: HeatingPeak;
  cooling: CoolingPeak;
  /** Σ of the zones' own sensible cooling peaks (excludes ventilation) [W]. */
  zone_cooling_sum_of_peaks: number;
  zones_at_peak: { zone: string; sensible: number }[];
}

export interface PlantLoads {
  name: string;
  systems: string[];
  floor_area: number;
  heating: HeatingPeak;
  cooling: CoolingPeak;
  /** Σ of the systems' own total cooling peaks [W]. */
  system_cooling_sum_of_peaks: number;
}

export interface CoolingDay {
  month: number;
  dry_bulb: number;
  wet_bulb: number;
  daily_range: number;
  humidity_ratio: number;
}

export interface DesignLoadsResults {
  version: number;
  site: { latitude: number; longitude: number; elevation: number; time_zone: number };
  conditions: {
    heating_dry_bulb: number;
    heating_month: number;
    heating_wind_speed: number;
    cooling_days: CoolingDay[];
    monthly_source: "weather_file" | "custom" | "peak_month_only" | string;
    room_relative_humidity: number;
    pressure: number;
  };
  zones: ZoneLoads[];
  systems: SystemLoads[];
  plants: PlantLoads[];
  warnings: string[];
}

/** Loaded results plus where they came from. */
export interface LoadedResults {
  fileName: string;
  data: DesignLoadsResults;
}

export const SENSIBLE_ROWS: { key: keyof Components; label: string; group: "internal" | "envelope" | "air" | "other" }[] = [
  { key: "people", label: "People", group: "internal" },
  { key: "lighting", label: "Lighting", group: "internal" },
  { key: "equipment", label: "Equipment", group: "internal" },
  { key: "walls", label: "Walls", group: "envelope" },
  { key: "roofs", label: "Roofs", group: "envelope" },
  { key: "floors", label: "Exposed floors", group: "envelope" },
  { key: "ground", label: "Ground contact", group: "envelope" },
  { key: "interior", label: "Interior surfaces", group: "envelope" },
  { key: "windows_conduction", label: "Window conduction", group: "envelope" },
  { key: "windows_solar", label: "Window solar", group: "envelope" },
  { key: "infiltration", label: "Infiltration", group: "air" },
  { key: "ventilation", label: "Ventilation (outdoor air)", group: "air" },
  { key: "other", label: "Other (storage, radiant exchange)", group: "other" },
];

export const LATENT_ROWS: { key: keyof LatentComponents; label: string }[] = [
  { key: "people", label: "People" },
  { key: "equipment", label: "Equipment" },
  { key: "infiltration", label: "Infiltration" },
  { key: "ventilation", label: "Ventilation (outdoor air)" },
];

export const MONTH_NAMES = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

export function monthName(m: number): string {
  return MONTH_NAMES[m - 1] ?? `Month ${m}`;
}

/** "Jul 15:00" for hour-ending 15 (the hour 14:00–15:00). */
export function peakTimeLabel(month: number, hourEnding: number): string {
  return `${monthName(month)} ${String(hourEnding).padStart(2, "0")}:00`;
}

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/** Parse and sanity-check a design-loads JSON file. */
export function parseDesignLoads(text: string, fileName: string): LoadedResults {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    throw new Error("Not a JSON file.");
  }
  if (!isObj(raw) || !Array.isArray(raw.zones) || !isObj(raw.conditions) || !Array.isArray(raw.systems)) {
    throw new Error("Not an OpenBSE design-loads results file (expected *_design_loads.json).");
  }
  if (raw.version !== 1) throw new Error(`Unsupported results version ${String(raw.version)}.`);
  const data = raw as unknown as DesignLoadsResults;
  data.plants ??= [];
  data.warnings ??= [];
  for (const z of data.zones) {
    if (typeof z.name !== "string" || !isObj(z.heating) || !isObj(z.cooling)) {
      throw new Error("A zone entry is missing its heating or cooling results.");
    }
  }
  return { fileName, data };
}

/** Sum of the component values. */
export function sumComponents<T extends object>(c: T): number {
  return Object.values(c).reduce((a: number, v) => a + (typeof v === "number" ? v : 0), 0);
}
