// Project data model. All physical values are stored in SI; the UI converts
// for display. IDs are stable internal keys so renames never break references.

export type UnitSystem = "IP" | "SI";

export type ConstructionCategory = "wall" | "roof" | "floor" | "window";
export type SurfaceType = "wall" | "roof" | "floor" | "ceiling";
export type Boundary = "outdoor" | "ground" | "adiabatic";

export interface ProjectInfo {
  name: string;
  buildingType: string;
  projectNumber: string;
  client: string;
  location: string;
  engineer: string;
  notes: string;
  /** Degrees clockwise from true north to project north. */
  northAngle: number;
  /** Optional weather file: site location, ground temperatures and the monthly cooling pattern. */
  weatherFile: string;
  units: UnitSystem;
  /** Ground temperatures for `ground` surfaces: weather file header, or custom monthly values. */
  groundTemps: "weather" | "custom";
  /** Custom monthly ground temperatures [°C], January–December. */
  customGroundTemps: number[];
  design: DesignInputs;
}

/** One month's cooling design condition (custom monthly table). */
export interface CoolingMonth {
  /** Peak dry-bulb [°C] */
  dryBulb: number;
  /** Mean coincident wet-bulb [°C] */
  wetBulb: number;
  /** Daily range [K] */
  dailyRange: number;
}

/** ASHRAE design conditions and site for the design-loads run. */
export interface DesignInputs {
  /** Location source: entered here, or the weather file header. */
  siteFrom: "manual" | "weather";
  /** [degrees, north positive] */
  latitude: number;
  /** [degrees, east positive] */
  longitude: number;
  /** [m] */
  elevation: number;
  /** Hours from UTC (e.g. −5 for US Eastern). */
  timeZone: number;
  /** Heating design dry-bulb, e.g. 99.6 % [°C]. */
  heatingDb: number;
  /** Cooling design dry-bulb, e.g. 0.4 % [°C]. */
  coolingDb: number;
  /** Mean coincident wet-bulb [°C]. */
  coolingMcwb: number;
  /** Daily range of dry-bulb [K]. */
  dailyRange: number;
  /** Month of the peak cooling condition (1–12). */
  coolingMonth: number;
  /** How the other months' cooling days are set. */
  monthly: "weather" | "custom" | "peak";
  /** Custom monthly conditions, January–December. */
  customMonths: CoolingMonth[];
  /** Room relative humidity at the cooling setpoint, for latent loads [%]. */
  roomRh: number;
}

/** Hourly fractions (24 values, index 0 = 00:00–01:00). */
export type DayProfile = number[];

export interface SimpleScheduleDef {
  kind: "simple";
  /** Hour the schedule turns on (0–23). */
  startHour: number;
  /** Hour the schedule turns off (1–24). */
  endHour: number;
  saturday: boolean;
  sunday: boolean;
  onValue: number;
  offValue: number;
}

export interface CustomScheduleDef {
  kind: "custom";
  weekday: DayProfile;
  saturday: DayProfile;
  sunday: DayProfile;
}

export interface Schedule {
  id: string;
  name: string;
  def: SimpleScheduleDef | CustomScheduleDef;
}

export type InfiltrationMethod = "ach" | "per_exterior_wall_area" | "per_floor_area";

export interface ThermalTemplate {
  id: string;
  name: string;
  /** W/m² */
  lightingDensity: number;
  lightingSchedule: string;
  /** W/m² */
  plugDensity: number;
  plugSchedule: string;
  /** W/m² */
  processDensity: number;
  processSchedule: string;
  /** m² per person; 0 means unoccupied. */
  areaPerPerson: number;
  /** W per person */
  sensiblePerPerson: number;
  /** W per person */
  latentPerPerson: number;
  occupancySchedule: string;
  /** °C */
  heatingSetpoint: number;
  coolingSetpoint: number;
  unoccHeatingSetpoint: number;
  unoccCoolingSetpoint: number;
  /** Schedule whose weekday "on" hours define occupied setpoints and ventilation hours. */
  hvacSchedule: string;
  /** m³/s per person */
  oaPerPerson: number;
  /** m³/s per m² */
  oaPerArea: number;
  /** Outdoor air changes per hour, on zone volume. Added to the per-person and per-area rates. */
  oaAch: number;
  infiltrationMethod: InfiltrationMethod;
  /** ACH, or m³/s per m² depending on method. */
  infiltrationRate: number;
  infiltrationSchedule: string;
}

export interface OpaqueConstruction {
  id: string;
  name: string;
  category: "wall" | "roof" | "floor";
  /** Assembly U-factor including air films (1 / total R), W/m²K. */
  uFactor: number;
}

export interface WindowConstruction {
  id: string;
  name: string;
  category: "window";
  /** NFRC assembly U-factor, W/m²K. */
  uFactor: number;
  shgc: number;
}

export type Construction = OpaqueConstruction | WindowConstruction;

export interface Window {
  id: string;
  name: string;
  /** m² */
  area: number;
  /** Construction override; empty string means inherit. */
  constructionId: string;
}

export interface Surface {
  id: string;
  name: string;
  type: SurfaceType;
  /** Degrees clockwise from project north (walls only). */
  azimuth: number;
  /** m² (gross, including windows). */
  area: number;
  boundary: Boundary;
  /** Construction override; empty string means inherit. */
  constructionId: string;
  /** True while the area is still derived from zone dimensions. */
  auto: boolean;
  windows: Window[];
}

export interface Zone {
  id: string;
  name: string;
  templateId: string;
  /** m² */
  floorArea: number;
  /** m */
  ceilingHeight: number;
  /** East–west length divided by north–south depth. */
  aspectRatio: number;
  conditioned: boolean;
  /** Zone-level construction overrides by category. */
  constructions: Partial<Record<ConstructionCategory, string>>;
  surfaces: Surface[];
}

/** A group of zones served by one air system, for system/plant load summaries. */
export interface HvacSystem {
  id: string;
  name: string;
  zoneIds: string[];
  /** Plant name; systems sharing a name roll up into one plant summary. */
  plant: string;
  /** Fractions of design internal gains used for system and plant loads. */
  diversity: Diversity;
}

export interface Diversity {
  people: number;
  lighting: number;
  equipment: number;
}

export interface Project {
  version: 1;
  info: ProjectInfo;
  schedules: Schedule[];
  templates: ThermalTemplate[];
  constructions: Construction[];
  /** Building-wide default construction per category. */
  defaultConstructions: Record<ConstructionCategory, string>;
  zones: Zone[];
  systems: HvacSystem[];
}
