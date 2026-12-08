import { describe, expect, it } from "vitest";
import { parseDesignLoads, peakTimeLabel, sumComponents, type Components } from "./designLoads";

const zeros = (): Components => ({
  people: 0,
  lighting: 0,
  equipment: 0,
  walls: 0,
  roofs: 0,
  floors: 0,
  ground: 0,
  interior: 0,
  windows_conduction: 0,
  windows_solar: 0,
  infiltration: 0,
  ventilation: 0,
  other: 0,
});

function sample(): Record<string, unknown> {
  return {
    version: 1,
    site: { latitude: 40, longitude: -105, elevation: 1600, time_zone: -7 },
    conditions: {
      heating_dry_bulb: -18,
      heating_month: 1,
      heating_wind_speed: 6.7,
      cooling_days: [{ month: 7, dry_bulb: 33, wet_bulb: 16, daily_range: 13, humidity_ratio: 0.008 }],
      monthly_source: "peak_month_only",
      room_relative_humidity: 50,
      pressure: 83500,
    },
    zones: [
      {
        name: "Zone 1",
        floor_area: 100,
        heating_setpoint: 21,
        cooling_setpoint: 24,
        ventilation_flow: 0.1,
        heating: { load: 2000, outdoor_dry_bulb: -18, components: { ...zeros(), walls: -1500, infiltration: -500 } },
        cooling: {
          sensible: 3000,
          latent: 200,
          total: 3200,
          month: 7,
          hour: 15,
          outdoor_dry_bulb: 33,
          outdoor_wet_bulb: 16,
          components: { ...zeros(), people: 1000, lighting: 1000, windows_solar: 1000 },
          latent_components: { people: 200, equipment: 0, infiltration: 0, ventilation: 0 },
          profile_sensible: Array(24).fill(0),
          profile_latent: Array(24).fill(0),
        },
      },
    ],
    systems: [],
  };
}

describe("parseDesignLoads", () => {
  it("reads engine results and fills optional lists", () => {
    const r = parseDesignLoads(JSON.stringify(sample()), "x_design_loads.json");
    expect(r.fileName).toBe("x_design_loads.json");
    expect(r.data.zones[0].cooling.total).toBe(3200);
    expect(r.data.plants).toEqual([]);
    expect(r.data.warnings).toEqual([]);
    expect(sumComponents(r.data.zones[0].cooling.components)).toBe(3000);
    expect(-sumComponents(r.data.zones[0].heating.components)).toBe(2000);
  });

  it("rejects other files", () => {
    expect(() => parseDesignLoads("time,a\n1,2", "x.csv")).toThrow(/JSON/);
    expect(() => parseDesignLoads("{}", "x.json")).toThrow(/design-loads/);
    expect(() => parseDesignLoads(JSON.stringify({ ...sample(), version: 2 }), "x.json")).toThrow(/version/);
  });

  it("labels peak times by hour ending", () => {
    expect(peakTimeLabel(7, 15)).toBe("Jul 15:00");
    expect(peakTimeLabel(1, 9)).toBe("Jan 09:00");
  });
});
