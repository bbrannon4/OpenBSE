import type { UnitSystem } from "./types";

// Each quantity converts between the stored SI value and its IP display value.
export type Quantity =
  | "area"
  | "volume"
  | "length"
  | "powerDensity"
  | "areaPerPerson"
  | "temperature"
  | "temperatureDifference"
  | "uFactor"
  | "rValue"
  | "flowPerPerson"
  | "flowPerArea"
  | "airflow"
  | "heatPerPerson"
  | "power"
  | "loadDensity"
  | "energy"
  | "none";

interface QuantityDef {
  si: string;
  ip: string;
  toIP: (si: number) => number;
  toSI: (ip: number) => number;
  /** SI display value = stored value × siScale (e.g. m³/s shown as L/s). */
  siScale?: number;
}

const M2_TO_FT2 = 10.7639104;
const M_TO_FT = 3.2808399;
const M3S_TO_CFM = 2118.88;
const W_TO_BTUH = 3.41214163;
const U_SI_TO_IP = 1 / 5.678263;

function linear(factor: number, si: string, ip: string): QuantityDef {
  return { si, ip, toIP: (v) => v * factor, toSI: (v) => v / factor };
}

export const QUANTITIES: Record<Quantity, QuantityDef> = {
  area: linear(M2_TO_FT2, "m²", "ft²"),
  volume: linear(M_TO_FT ** 3, "m³", "ft³"),
  length: linear(M_TO_FT, "m", "ft"),
  powerDensity: linear(1 / M2_TO_FT2, "W/m²", "W/ft²"),
  areaPerPerson: linear(M2_TO_FT2, "m²/person", "ft²/person"),
  temperature: {
    si: "°C",
    ip: "°F",
    toIP: (c) => (c * 9) / 5 + 32,
    toSI: (f) => ((f - 32) * 5) / 9,
  },
  temperatureDifference: linear(9 / 5, "K", "°F"),
  uFactor: linear(U_SI_TO_IP, "W/m²·K", "Btu/h·ft²·°F"),
  rValue: linear(1 / U_SI_TO_IP, "m²·K/W", "h·ft²·°F/Btu"),
  flowPerPerson: { ...linear(M3S_TO_CFM, "L/s·person", "cfm/person"), siScale: 1000 },
  flowPerArea: { ...linear(M3S_TO_CFM / M2_TO_FT2, "L/s·m²", "cfm/ft²"), siScale: 1000 },
  airflow: { ...linear(M3S_TO_CFM, "L/s", "cfm"), siScale: 1000 },
  heatPerPerson: linear(W_TO_BTUH, "W/person", "Btu/h·person"),
  power: { ...linear(W_TO_BTUH / 1000, "kW", "MBH"), siScale: 0.001 },
  loadDensity: linear(W_TO_BTUH / M2_TO_FT2, "W/m²", "Btu/h·ft²"),
  energy: linear(W_TO_BTUH, "kWh", "kBtu"),
  none: linear(1, "", ""),
};

export function toDisplay(q: Quantity, si: number, units: UnitSystem): number {
  return units === "IP" ? QUANTITIES[q].toIP(si) : si * (QUANTITIES[q].siScale ?? 1);
}

export function fromDisplay(q: Quantity, value: number, units: UnitSystem): number {
  return units === "IP" ? QUANTITIES[q].toSI(value) : value / (QUANTITIES[q].siScale ?? 1);
}

export function unitLabel(q: Quantity, units: UnitSystem): string {
  return units === "IP" ? QUANTITIES[q].ip : QUANTITIES[q].si;
}

/** Format a number with a sensible number of significant digits for display. */
export function formatNumber(v: number, digits = 4): string {
  if (!Number.isFinite(v)) return "";
  if (v === 0) return "0";
  const abs = Math.abs(v);
  if (abs >= 1000) return v.toFixed(0);
  return String(Number(v.toPrecision(digits)));
}
