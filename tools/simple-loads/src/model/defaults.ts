import type {
  Construction,
  ConstructionCategory,
  DesignInputs,
  Diversity,
  Project,
  Schedule,
  ThermalTemplate,
  Zone,
} from "./types";
import { newId } from "./ids";
import { fromDisplay } from "./units";
import { defaultSurfaces } from "./geometry";

export const BUILDING_TYPES = [
  "Office",
  "Retail",
  "School",
  "Healthcare",
  "Hotel",
  "Multifamily",
  "Laboratory",
  "Warehouse",
  "Mixed use",
  "Other",
];

// Default inputs are authored in IP (the default display system) and stored in SI.
const ip = {
  wPerFt2: (v: number) => fromDisplay("powerDensity", v, "IP"),
  ft2PerPerson: (v: number) => fromDisplay("areaPerPerson", v, "IP"),
  btuhPerPerson: (v: number) => fromDisplay("heatPerPerson", v, "IP"),
  degF: (v: number) => fromDisplay("temperature", v, "IP"),
  cfmPerPerson: (v: number) => fromDisplay("flowPerPerson", v, "IP"),
  cfmPerFt2: (v: number) => fromDisplay("flowPerArea", v, "IP"),
  uIP: (v: number) => fromDisplay("uFactor", v, "IP"),
  ft2: (v: number) => fromDisplay("area", v, "IP"),
  ft: (v: number) => fromDisplay("length", v, "IP"),
};

export function defaultSchedules(): Schedule[] {
  return [
    {
      id: "sch-always-on",
      name: "Always On",
      def: { kind: "simple", startHour: 0, endHour: 24, saturday: true, sunday: true, onValue: 1, offValue: 0 },
    },
    {
      id: "sch-operating-hours",
      name: "Operating Hours",
      def: { kind: "simple", startHour: 8, endHour: 18, saturday: false, sunday: false, onValue: 1, offValue: 0 },
    },
    {
      id: "sch-lights-plugs",
      name: "Lights & Plugs",
      def: { kind: "simple", startHour: 7, endHour: 19, saturday: false, sunday: false, onValue: 0.9, offValue: 0.15 },
    },
    {
      id: "sch-hvac",
      name: "HVAC Operation",
      def: { kind: "simple", startHour: 6, endHour: 19, saturday: false, sunday: false, onValue: 1, offValue: 0 },
    },
    {
      id: "sch-office-occ-detailed",
      name: "Office Occupancy (detailed)",
      def: {
        kind: "custom",
        weekday: [0, 0, 0, 0, 0, 0, 0.1, 0.2, 0.95, 0.95, 0.95, 0.95, 0.5, 0.95, 0.95, 0.95, 0.95, 0.3, 0.1, 0.1, 0.1, 0.1, 0.05, 0.05],
        saturday: [0, 0, 0, 0, 0, 0, 0.1, 0.1, 0.3, 0.3, 0.3, 0.3, 0.1, 0.1, 0.1, 0.1, 0.1, 0.05, 0.05, 0, 0, 0, 0, 0],
        sunday: Array.from({ length: 24 }, () => 0),
      },
    },
  ];
}

interface TemplateSeed {
  name: string;
  lpd: number;
  plug: number;
  ft2PerPerson: number;
  oaPerPerson: number;
  oaPerArea: number;
}

function makeTemplate(seed: TemplateSeed): ThermalTemplate {
  return {
    id: newId(),
    name: seed.name,
    lightingDensity: ip.wPerFt2(seed.lpd),
    lightingSchedule: "sch-lights-plugs",
    plugDensity: ip.wPerFt2(seed.plug),
    plugSchedule: "sch-lights-plugs",
    processDensity: 0,
    processSchedule: "sch-always-on",
    areaPerPerson: seed.ft2PerPerson > 0 ? ip.ft2PerPerson(seed.ft2PerPerson) : 0,
    sensiblePerPerson: ip.btuhPerPerson(250),
    latentPerPerson: ip.btuhPerPerson(200),
    occupancySchedule: "sch-operating-hours",
    heatingSetpoint: ip.degF(70),
    coolingSetpoint: ip.degF(75),
    unoccHeatingSetpoint: ip.degF(60),
    unoccCoolingSetpoint: ip.degF(85),
    hvacSchedule: "sch-hvac",
    oaPerPerson: ip.cfmPerPerson(seed.oaPerPerson),
    oaPerArea: ip.cfmPerFt2(seed.oaPerArea),
    oaAch: 0,
    infiltrationMethod: "per_exterior_wall_area",
    infiltrationRate: ip.cfmPerFt2(0.06),
    infiltrationSchedule: "sch-always-on",
  };
}

export function defaultTemplates(): ThermalTemplate[] {
  return [
    makeTemplate({ name: "Office", lpd: 0.64, plug: 0.75, ft2PerPerson: 200, oaPerPerson: 5, oaPerArea: 0.06 }),
    makeTemplate({ name: "Conference", lpd: 0.97, plug: 0.5, ft2PerPerson: 20, oaPerPerson: 5, oaPerArea: 0.06 }),
    makeTemplate({ name: "Corridor / Lobby", lpd: 0.41, plug: 0.2, ft2PerPerson: 0, oaPerPerson: 0, oaPerArea: 0.06 }),
    makeTemplate({ name: "Retail Sales", lpd: 1.06, plug: 0.3, ft2PerPerson: 67, oaPerPerson: 7.5, oaPerArea: 0.12 }),
    makeTemplate({ name: "Classroom", lpd: 0.71, plug: 1.0, ft2PerPerson: 28.6, oaPerPerson: 10, oaPerArea: 0.12 }),
    makeTemplate({ name: "Storage", lpd: 0.38, plug: 0.1, ft2PerPerson: 0, oaPerPerson: 0, oaPerArea: 0.06 }),
  ];
}

export function defaultConstructions(): Construction[] {
  return [
    { id: "con-wall-steel", name: "Steel-framed wall U-0.064", category: "wall", uFactor: ip.uIP(0.064) },
    { id: "con-wall-mass", name: "Masonry wall U-0.090", category: "wall", uFactor: ip.uIP(0.09) },
    { id: "con-wall-uninsulated", name: "Uninsulated wall U-0.35", category: "wall", uFactor: ip.uIP(0.35) },
    { id: "con-roof-iad", name: "Insulation above deck U-0.032", category: "roof", uFactor: ip.uIP(0.032) },
    { id: "con-roof-uninsulated", name: "Uninsulated roof U-0.30", category: "roof", uFactor: ip.uIP(0.3) },
    { id: "con-floor-slab", name: "Slab-on-grade / concrete floor U-0.10", category: "floor", uFactor: ip.uIP(0.1) },
    { id: "con-floor-framed", name: "Insulated framed floor U-0.033", category: "floor", uFactor: ip.uIP(0.033) },
    { id: "con-win-double", name: "Double low-e U-0.36 SHGC-0.38", category: "window", uFactor: ip.uIP(0.36), shgc: 0.38 },
    { id: "con-win-triple", name: "Triple low-e U-0.25 SHGC-0.25", category: "window", uFactor: ip.uIP(0.25), shgc: 0.25 },
    { id: "con-win-single", name: "Single clear U-1.04 SHGC-0.82", category: "window", uFactor: ip.uIP(1.04), shgc: 0.82 },
  ];
}

export const DEFAULT_CONSTRUCTION_IDS: Record<ConstructionCategory, string> = {
  wall: "con-wall-steel",
  roof: "con-roof-iad",
  floor: "con-floor-slab",
  window: "con-win-double",
};

export function makeZone(name: string, templateId: string, floorAreaM2: number, heightM: number, aspectRatio = 1.5): Zone {
  const zone: Zone = {
    id: newId(),
    name,
    templateId,
    floorArea: floorAreaM2,
    ceilingHeight: heightM,
    aspectRatio,
    conditioned: true,
    constructions: {},
    surfaces: [],
  };
  zone.surfaces = defaultSurfaces(zone);
  return zone;
}

export function defaultProject(): Project {
  const templates = defaultTemplates();
  const zone = makeZone("Zone 1", templates[0].id, ip.ft2(2000), ip.ft(10));
  return {
    version: 1,
    info: {
      name: "New Project",
      buildingType: "Office",
      projectNumber: "",
      client: "",
      location: "",
      engineer: "",
      notes: "",
      northAngle: 0,
      weatherFile: "",
      units: "IP",
      groundTemps: "weather",
      customGroundTemps: Array(12).fill(DEFAULT_GROUND_TEMP_C),
      design: defaultDesignInputs(),
    },
    schedules: defaultSchedules(),
    templates,
    constructions: defaultConstructions(),
    defaultConstructions: { ...DEFAULT_CONSTRUCTION_IDS },
    zones: [zone],
    systems: [{ id: newId(), name: "AHU-1", zoneIds: [zone.id], plant: DEFAULT_PLANT, diversity: noDiversity() }],
  };
}

export const DEFAULT_PLANT = "Central Plant";
/** Starting value for custom monthly ground temperatures (EnergyPlus default) [°C]. */
export const DEFAULT_GROUND_TEMP_C = 18;

export function noDiversity(): Diversity {
  return { people: 1, lighting: 1, equipment: 1 };
}

/**
 * Starting design conditions: roughly New York (LaGuardia) ASHRAE 99.6 % heating
 * and 0.4 % cooling. They're placeholders the user is expected to replace.
 */
export function defaultDesignInputs(): DesignInputs {
  const coolingDb = ip.degF(92);
  const coolingMcwb = ip.degF(74);
  const dailyRange = 14 / 1.8;
  return {
    siteFrom: "manual",
    latitude: 40.78,
    longitude: -73.88,
    elevation: 3,
    timeZone: -5,
    heatingDb: ip.degF(14),
    coolingDb,
    coolingMcwb,
    dailyRange,
    coolingMonth: 7,
    monthly: "weather",
    customMonths: Array.from({ length: 12 }, () => ({ dryBulb: coolingDb, wetBulb: coolingMcwb, dailyRange })),
    roomRh: 50,
  };
}
