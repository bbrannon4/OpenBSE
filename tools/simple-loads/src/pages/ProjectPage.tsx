import { useProject } from "../context";
import { CompassDial } from "../components/CompassDial";
import { Field, NumberField, SectionHeader, TextField, UnitLabel } from "../components/fields";
import { BUILDING_TYPES } from "../model/defaults";
import type { DesignInputs } from "../model/types";
import { MONTHS } from "../model/results";
import { errorText, isDesktop, pickWeatherFile } from "../platform";

export function ProjectPage() {
  const { project, update } = useProject();
  const info = project.info;
  const set = <K extends keyof typeof info>(key: K, value: (typeof info)[K]) =>
    update((d) => {
      d.info[key] = value;
    });

  return (
    <div className="page">
      <SectionHeader title="Project" />
      <div className="project-grid">
        <div className="card">
          <h3>General</h3>
          <Field label="Project name">
            <TextField value={info.name} onChange={(v) => set("name", v)} />
          </Field>
          <Field label="Building type">
            <select value={info.buildingType} onChange={(e) => set("buildingType", e.target.value)}>
              {BUILDING_TYPES.map((t) => (
                <option key={t}>{t}</option>
              ))}
            </select>
          </Field>
          <Field label="Project number">
            <TextField value={info.projectNumber} onChange={(v) => set("projectNumber", v)} />
          </Field>
          <Field label="Client">
            <TextField value={info.client} onChange={(v) => set("client", v)} />
          </Field>
          <Field label="Location">
            <TextField value={info.location} onChange={(v) => set("location", v)} placeholder="City, State" />
          </Field>
          <Field label="Engineer">
            <TextField value={info.engineer} onChange={(v) => set("engineer", v)} />
          </Field>
          <Field label="Notes">
            <textarea
              rows={4}
              defaultValue={info.notes}
              key={info.notes}
              onBlur={(e) => e.target.value !== info.notes && set("notes", e.target.value)}
            />
          </Field>
        </div>

        <div className="card">
          <h3>Site & simulation</h3>
          <Field
            label="Weather file (optional)"
            hint={
              "Design loads don't need one. If set, it can supply the site location, ground temperatures and the month-to-month cooling pattern. " +
              (isDesktop
                ? "Relative paths are relative to the saved project file."
                : "The path is written into the exported YAML, relative to the YAML file.")
            }
          >
            <div className="input-row">
              <TextField value={info.weatherFile} onChange={(v) => set("weatherFile", v)} placeholder="weather.epw" />
              {isDesktop && (
                <button
                  onClick={async () => {
                    try {
                      const path = await pickWeatherFile();
                      if (path) set("weatherFile", path);
                    } catch (e) {
                      alert(errorText(e));
                    }
                  }}
                >
                  Browse…
                </button>
              )}
            </div>
          </Field>
          <Field label="Display units">
            <div className="segmented">
              {(["IP", "SI"] as const).map((u) => (
                <button key={u} className={info.units === u ? "active" : ""} onClick={() => set("units", u)}>
                  {u}
                </button>
              ))}
            </div>
          </Field>
          <h3>Project north</h3>
          <div className="north-row">
            <CompassDial angle={info.northAngle} onChange={(v) => set("northAngle", v)} />
            <div>
              <Field label="Rotation" hint="Degrees clockwise from true north to project north. Drag the dial; hold Shift to snap to 15°.">
                <NumberField value={info.northAngle} min={0} max={359.99} onChange={(v) => set("northAngle", v)} />
                <span className="unit">°</span>
              </Field>
              <p className="muted small">
                Surface orientations in this tool are relative to project north. They are rotated to true north on
                export.
              </p>
            </div>
          </div>
          <GroundTemps />
        </div>
      </div>
      <DesignConditions />
    </div>
  );
}

const TIME_ZONE_HINT = "Hours from UTC, standard time (e.g. −5 US Eastern, −8 US Pacific, 0 UK).";

function DesignConditions() {
  const { project, update } = useProject();
  const d = project.info.design;
  const hasWeather = project.info.weatherFile.trim() !== "";
  const set = <K extends keyof DesignInputs>(key: K, value: DesignInputs[K]) =>
    update((p) => {
      p.info.design[key] = value;
    });
  const siteFromWeather = d.siteFrom === "weather" && hasWeather;

  return (
    <div className="card">
      <h3>Design conditions</h3>
      <p className="muted small">
        Enter ASHRAE design data for the site (Fundamentals climatic design conditions), e.g. 99.6 % heating dry-bulb
        and 0.4 % cooling dry-bulb with its mean coincident wet-bulb. The starting values are placeholders.
      </p>
      <div className="design-grid">
        <div>
          <h4 className="table-title">Heating</h4>
          <Field label="Design dry-bulb" hint="Steady state: no sun and no internal gains.">
            <NumberField value={d.heatingDb} quantity="temperature" onChange={(v) => set("heatingDb", v)} />
            <UnitLabel quantity="temperature" />
          </Field>
          <h4 className="table-title">Cooling</h4>
          <Field label="Design dry-bulb">
            <NumberField value={d.coolingDb} quantity="temperature" onChange={(v) => set("coolingDb", v)} />
            <UnitLabel quantity="temperature" />
          </Field>
          <Field label="Mean coincident wet-bulb">
            <NumberField value={d.coolingMcwb} quantity="temperature" onChange={(v) => set("coolingMcwb", v)} />
            <UnitLabel quantity="temperature" />
          </Field>
          <Field label="Daily range" hint="Mean daily dry-bulb range in the peak month; the day follows the ASHRAE hourly profile.">
            <NumberField value={d.dailyRange} quantity="temperatureDifference" min={0} onChange={(v) => set("dailyRange", v)} />
            <UnitLabel quantity="temperatureDifference" />
          </Field>
          <Field label="Peak month">
            <select value={d.coolingMonth} onChange={(e) => set("coolingMonth", Number(e.target.value))}>
              {MONTHS.map((m, i) => (
                <option key={m} value={i + 1}>
                  {m}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Room humidity" hint="Relative humidity held at the cooling setpoint, for latent loads.">
            <NumberField value={d.roomRh} min={0} max={100} onChange={(v) => set("roomRh", v)} />
            <span className="unit">% RH</span>
          </Field>
        </div>

        <div>
          <h4 className="table-title">Site</h4>
          <Field label="Location">
            <div className="segmented">
              <button className={!siteFromWeather ? "active" : ""} onClick={() => set("siteFrom", "manual")}>
                Enter
              </button>
              <button
                className={siteFromWeather ? "active" : ""}
                disabled={!hasWeather}
                title={hasWeather ? undefined : "Set a weather file first"}
                onClick={() => set("siteFrom", "weather")}
              >
                From weather file
              </button>
            </div>
          </Field>
          {!siteFromWeather && (
            <>
              <Field label="Latitude" hint="Degrees, north positive.">
                <NumberField value={d.latitude} min={-90} max={90} onChange={(v) => set("latitude", v)} />
                <span className="unit">°</span>
              </Field>
              <Field label="Longitude" hint="Degrees, east positive (west is negative).">
                <NumberField value={d.longitude} min={-180} max={180} onChange={(v) => set("longitude", v)} />
                <span className="unit">°</span>
              </Field>
              <Field label="Elevation">
                <NumberField value={d.elevation} quantity="length" onChange={(v) => set("elevation", v)} />
                <UnitLabel quantity="length" />
              </Field>
              <Field label="Time zone" hint={TIME_ZONE_HINT}>
                <NumberField value={d.timeZone} min={-12} max={14} onChange={(v) => set("timeZone", v)} />
                <span className="unit">h</span>
              </Field>
            </>
          )}
          <h4 className="table-title">Other months</h4>
          <Field
            label="Cooling design days"
            hint="Cooling is calculated for a design day in every month, since perimeter zones can peak outside summer."
          >
            <div className="segmented">
              {(
                [
                  ["weather", "Shift from weather file"],
                  ["custom", "Custom table"],
                  ["peak", "Peak month only"],
                ] as const
              ).map(([value, label]) => (
                <button key={value} className={d.monthly === value ? "active" : ""} onClick={() => set("monthly", value)}>
                  {label}
                </button>
              ))}
            </div>
          </Field>
          <p className="muted small">
            {d.monthly === "weather" &&
              (hasWeather
                ? "Each month's design day follows the weather file's monthly pattern, shifted so the peak month matches the conditions entered here (and never hotter than them)."
                : "No weather file is set, so only the peak month is calculated. Set a weather file, or enter a custom table.")}
            {d.monthly === "peak" && "Only the peak month is calculated."}
            {d.monthly === "custom" && "Each month uses the conditions in the table below (e.g. ASHRAE monthly design dry-bulb and wet-bulb)."}
          </p>
        </div>
      </div>
      {d.monthly === "custom" && <CustomMonths />}
    </div>
  );
}

function CustomMonths() {
  const { project, update } = useProject();
  const d = project.info.design;
  const rows = [
    ["dryBulb", "Dry-bulb", "temperature"],
    ["wetBulb", "MCWB", "temperature"],
    ["dailyRange", "Daily range", "temperatureDifference"],
  ] as const;
  return (
    <div className="table-scroll">
      <table className="grid compact month-table">
        <thead>
          <tr>
            <th>
              <button
                className="link-button"
                title="Set every month to the peak conditions above"
                onClick={() =>
                  update((p) => {
                    const x = p.info.design;
                    x.customMonths = x.customMonths.map(() => ({
                      dryBulb: x.coolingDb,
                      wetBulb: x.coolingMcwb,
                      dailyRange: x.dailyRange,
                    }));
                  })
                }
              >
                Fill from peak
              </button>
            </th>
            {MONTHS.map((m) => (
              <th key={m}>{m}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map(([key, label, q]) => (
            <tr key={key}>
              <td>
                {label} (<UnitLabel quantity={q} />)
              </td>
              {d.customMonths.map((m, i) => (
                <td key={i}>
                  <NumberField
                    value={m[key]}
                    quantity={q}
                    showUnit={false}
                    onChange={(v) =>
                      update((p) => {
                        p.info.design.customMonths[i][key] = v;
                      })
                    }
                  />
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function GroundTemps() {
  const { project, update } = useProject();
  const info = project.info;
  const groundSurfaces = project.zones.reduce(
    (n, z) => n + z.surfaces.filter((s) => s.boundary === "ground").length,
    0,
  );
  return (
    <>
      <h3>Ground temperatures</h3>
      <Field
        label="Source"
        hint="Temperature on the outside of surfaces with a Ground boundary. The weather file option uses the monthly ground temperatures in the EPW header (shallowest depth, usually 0.5 m); if the file has none, OpenBSE estimates them from the weather."
      >
        <div className="segmented">
          {(
            [
              ["weather", "Weather file"],
              ["custom", "Custom monthly"],
            ] as const
          ).map(([value, label]) => (
            <button
              key={value}
              className={info.groundTemps === value ? "active" : ""}
              onClick={() =>
                update((d) => {
                  d.info.groundTemps = value;
                })
              }
            >
              {label}
            </button>
          ))}
        </div>
      </Field>
      {info.groundTemps === "custom" && (
        <div className="month-temps">
          {MONTHS.map((m, i) => (
            <label key={m}>
              <span className="muted small">{m}</span>
              <NumberField
                value={info.customGroundTemps[i]}
                quantity="temperature"
                onChange={(v) =>
                  update((d) => {
                    d.info.customGroundTemps[i] = v;
                  })
                }
              />
            </label>
          ))}
          <UnitLabel quantity="temperature" />
        </div>
      )}
      <p className="muted small">
        {groundSurfaces === 0
          ? "No surfaces use a Ground boundary."
          : `${groundSurfaces} surface${groundSurfaces === 1 ? " uses" : "s use"} a Ground boundary.`}
      </p>
    </>
  );
}
