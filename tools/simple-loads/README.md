# OpenBSE Simple Loads

A small, intentionally limited app for mechanical engineers to build a quick loads model without drawing geometry. It runs ASHRAE design-condition heating and cooling loads with the OpenBSE engine and shows zone, system and plant load summaries. It also exports an OpenBSE YAML file that you can open in the full desktop editor (`tools/editor`) to add detail.

It ships as a **desktop app** (Tauri, with the `openbse` engine bundled), so the *Run* button works. The same UI also runs in a browser for editing and viewing; there, running is unavailable and results have to be loaded from a CLI run.

## What it does

| Page | Purpose |
| --- | --- |
| **Project** | Name, building type, optional text fields, units (IP/SI), project north, an optional weather file (*Browse…* in the desktop app), ground temperatures (weather file or custom monthly), and the **design conditions**: heating dry-bulb, cooling dry-bulb with mean-coincident wet-bulb and daily range, peak month, room RH, site location, and how the other months are found. |
| **Thermal templates** | Occupied and setback setpoints; lighting, plug and process loads; occupancy; outdoor air (per person, per area and/or air changes per hour, added together); infiltration. Each load references a schedule. |
| **Schedules** | Simple operating-hours schedules (on/off values, optional Saturday/Sunday), or custom hourly profiles drawn on a bar chart. |
| **Constructions** | Wall, roof and floor options defined by U-factor or total R-value, and windows by U-factor and SHGC. The ★ option in each category is the building default. Swap a construction for selected zones with *Apply to zones…*, or override individual surfaces. |
| **Zones** | Add zones one by one or paste them from a spreadsheet. Each zone gets a default box (four cardinal walls, roof, floor) sized from floor area, height and aspect ratio. Surfaces can be edited, deleted or added, and windows or skylights hosted on walls and roofs. |
| **Systems** | Group zones into air systems, and systems into plants by plant name. Each system has optional diversity factors on people, lighting and equipment. Used for the system and plant loads. |
| **Outputs** | **▶ Run design loads** (desktop app), or **Load results…** from an earlier run. Flip through zones, systems and plants: peak heating and cooling, load density, peak time, a breakdown of the components at the peak (people, lighting, walls, glazing solar, infiltration, outdoor air…) with a sensible/latent toggle, and the 24-hour cooling profile on the peak day. In the breakdown, bars to the left of the line are negative, for example ground contact that removes heat. Systems and plants also show the sum of peaks against the coincident peak. |

The project is autosaved. **Save project** writes a `.sload.json` file, which keeps templates and is the file to reopen here. **Export OpenBSE** writes the OpenBSE model (`.yaml`) to run or to open in the full editor. **Model check & YAML** (under *Advanced* at the bottom of the sidebar) lists errors and warnings and previews the YAML; ▶ Run and Export link to it when there are errors. The 🌙/☀️ button switches between dark and light mode.

**Example:** open [`examples/Example Office.sload.json`](examples/Example%20Office.sload.json) with **Open…**. It is a two-storey office with 7 zones, two air systems (AHU-1 for level 1, AHU-2 for level 2) and one central plant. Its site and design conditions are approximate Chicago values, for demonstration only.

## Running

```bash
cd tools/simple-loads
npm ci
npm run desktop        # desktop app with hot reload (needs Rust; finds the engine in ../../target)
npm run desktop:build  # builds the engine, bundles it, and writes installers to src-tauri/target/release/bundle/
npm run dev            # browser only, http://localhost:5173 (no Run)
npm run build          # static site in dist/
npm test               # model and export unit tests
```

The desktop app looks for the engine in the app's resources, next to the app, in a repo `target/release` or `target/debug` folder, then on `PATH`. For a dev run, build it first with `cargo build --release -p openbse-cli`.

## How the export maps to OpenBSE

- **Units.** Everything is stored in SI and the display converts.
- **Zones** export with `floor_area` and `volume`. Surfaces have no vertices, only `area`, `azimuth` and `tilt`.
- **Surface names** become `"<zone> - <surface>"` so they are unique model-wide. Windows reference their host through `parent_surface`.
- **Project north.** Wall facings are entered relative to project north. The north angle is added to wall azimuths on export.
- **Ground temperatures.** Surfaces with a *Ground* boundary see `simulation.ground_surface_temperatures`.
  - The default is `weather_file`: the monthly ground temperatures in the EPW header, at the shallowest depth (usually 0.5 m). If the weather file has none, OpenBSE estimates them from the air temperatures with the Kusuda model.
  - *Custom monthly* on the Project page exports 12 values instead.
- **Constructions** export as `simple_constructions` and `window_constructions`.
  - U-factors (or R = 1/U) are assembly values including air films. Standard ASHRAE 90.1 film resistances are removed before export, because OpenBSE adds its own films.
  - Thickness, heat capacity and solar absorptance (0.7) use fixed representative values per category. Window visible transmittance uses the engine default.
- **Templates** become one `lights`, `equipment` (plug and process submeters), `people` and `infiltration` object each, listing the zones that use the template.
- **Conditioning.** Conditioned zones get `ideal_loads`.
  - The unoccupied setpoints are the base setpoints.
  - The occupied setpoints are a `thermostat_schedule` with one entry per on-window of the HVAC schedule. Entries carry a `days` filter (for example `[weekday]`), so the default weekday-only schedules give a weekend and holiday setback.
  - Outdoor air is a `ventilation` object (per person + per area, summed) for each of the same windows.
- **Systems** export as `zone_groups`, and as `design_loads.systems` with their plant and diversity factors. Only conditioned zones are included.
- **Design loads.** The YAML sets `simulation.run_mode: design_loads` and has a `design_loads:` section with the design conditions, and a `site:` section unless the site comes from the weather file. A weather file is optional. Change `run_mode` to `annual` (with a weather file) for an annual simulation; the YAML also requests an hourly CSV of zone loads (`outputs:`) for that case.

## How the design loads are calculated

1. **Zone (room) loads.** Each conditioned zone is held at its occupied setpoints by an ideal air system, with no outdoor air (that is added at system level).
   - *Heating*: steady state at the heating design dry-bulb, with no sun and no internal gains.
   - *Cooling*: one clear-sky design day per month (a weekday, so internal gains follow their weekday schedules). The dry-bulb follows the ASHRAE Fundamentals 2017 Ch. 14 Table 6 daily profile from the design dry-bulb and daily range; the humidity is constant at the mean-coincident wet-bulb. Each day is repeated until the loads repeat, so heat stored in the fabric is accounted for. The zone peak is the highest hour of any month.
2. **System loads.** The zones' hourly loads are summed coincidentally, re-run with the system's diversity factors on internal gains, and the outdoor-air load is added.
3. **Plant loads.** Systems are summed coincidentally by plant.

Every peak has a breakdown of what makes it up at that hour. Cooling components are gains (negative = heat lost); heating components are shown as losses.

**Other months.** The peak month uses the entered conditions. For the other months, choose:

- *Shift from weather file*: the entered conditions are shifted by each month's difference from the peak month in the weather file (needs a weather file);
- *Custom table*: enter a dry-bulb, wet-bulb and daily range for each month;
- *Peak month only*.

Checking other months matters for south glazing, where a low winter sun can give a higher cooling load than July.

## Getting results

**Desktop app:** press **▶ Run design loads** on the Outputs page. The model is written to a run folder in the app's local data (`runs/<model>/`; *Open run folder* shows it) and run with the bundled engine. The results (`<model>_design_loads.json`) load automatically. A relative weather path resolves against the folder of the saved project file.

**Without the desktop app:**

1. **Export OpenBSE** to write the YAML.
2. Run it: `openbse <model>.yaml` (add `-w <weather>.epw` if the project uses a weather file).
3. On the **Outputs** page, load `<model>_design_loads.json` (or drop it on the page).

*Load results…* also works in the desktop app, for example to view an earlier run. Loaded results are not saved with the project.

When you move to the full editor to add real HVAC systems, replace `ideal_loads` and `ventilation` with thermostats, `outdoor_air` and air loops.

## Deliberate limits

These are left to the full editor:

- detailed geometry;
- interzone surfaces (use *Adiabatic* for interior partitions);
- real HVAC systems (systems here are zone groupings for load summaries);
- per-zone "unlinking" from templates.
