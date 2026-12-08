import EXAMPLE_PROJECT_TEXT from "../../examples/Example Office.sload.json?raw";
import { describe, expect, it } from "vitest";
import { buildModel } from "./export";
import { parseProject } from "./persistence";
import { validateProject } from "./validate";

describe("example project", () => {
  const p = parseProject(EXAMPLE_PROJECT_TEXT);

  it("has no validation issues", () => {
    expect(validateProject(p)).toEqual([]);
  });

  it("has several zones, two systems and one plant", () => {
    expect(p.zones.length).toBeGreaterThanOrEqual(4);
    expect(p.systems.length).toBeGreaterThanOrEqual(2);
    expect(new Set(p.systems.map((s) => s.plant)).size).toBe(1);
    const assigned = new Set(p.systems.flatMap((s) => s.zoneIds));
    expect(p.zones.every((z) => assigned.has(z.id))).toBe(true);
  });

  it("exports a design-loads model", () => {
    const m = buildModel(p) as { simulation: { run_mode: string }; design_loads: { systems: unknown[] } };
    expect(m.simulation.run_mode).toBe("design_loads");
    expect(m.design_loads.systems).toHaveLength(p.systems.length);
  });
});
