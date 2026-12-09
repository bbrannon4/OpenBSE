# OpenBSE User Guide

OpenBSE (**Open Building Simulation Engine**) is a modern, open-source building energy simulation engine written in Rust. It replaces the complexity of legacy simulation tools with a clean YAML-based input format — no nodes, branches, branch lists, or connector lists. You describe your building and HVAC system; the engine builds the simulation graph automatically.

## Table of Contents

- [Installation](#installation)
- [Quick Start](#quick-start)
- [Input File Format](#input-file-format)
  - [Simulation Settings](#simulation-settings)
  - [Weather Files](#weather-files)
  - [Design Days](#design-days)
  - [Schedules](#schedules)
  - [Air Loops](#air-loops)
  - [Plant Loops](#plant-loops)
  - [DHW Systems](#dhw-systems)
  - [Zone Groups](#zone-groups)
  - [Controls](#controls)
  - [Materials](#materials)
  - [Constructions](#constructions)
  - [Simple Constructions](#simple-constructions)
  - [Window Constructions](#window-constructions)
  - [Zones](#zones)
  - [Surfaces](#surfaces)
  - [Parametric Runs](#parametric-runs)
  - [Uncertainty Analysis](#uncertainty-analysis)
- [Output](#output)
  - [Spatial Comfort Grid](#spatial-comfort-grid)
- [Diagnostics (`.err` file)](#diagnostics-err-file)
- [Autosizing](#autosizing)
- [Units Reference](#units-reference)
- [Example Models](#example-models)
- [Future Improvements](#future-improvements)

---

## Installation

### Prerequisites

- **Rust toolchain** (1.70 or later): install from [rustup.rs](https://rustup.rs/)
- **Git**

### Build from Source

```bash
git clone https://github.com/bbrannon4/OpenBSE.git
cd OpenBSE
cargo build --release
```

The compiled binary will be at `target/release/openbse` (once a CLI binary is added).

### Run Tests

```bash
cargo test --workspace
```

All 180 tests should pass with zero warnings.

### Use as a Library

Add OpenBSE crates to your `Cargo.toml`:

```toml
[dependencies]
openbse-io = { path = "crates/openbse-io" }
openbse-core = { path = "crates/openbse-core" }
openbse-envelope = { path = "crates/openbse-envelope" }
```

### Minimal Rust Example

```rust
use openbse_io::input::{parse_model_yaml, build_graph, build_controllers, build_envelope};
use openbse_weather::read_epw_file;
use std::path::Path;

fn main() {
    // 1. Parse the model
    let yaml = std::fs::read_to_string("examples/simple_heating.yaml").unwrap();
    let model = parse_model_yaml(&yaml).unwrap();

    // 2. Build simulation components
    let mut graph = build_graph(&model).unwrap();
    let controllers = build_controllers(&model);
    let config = model.simulation.to_config();

    // 3. Load weather
    let weather = read_epw_file(Path::new(&model.weather_files[0])).unwrap();
    let weather_hours = weather.hours;

    // 4. Build envelope (returns None for HVAC-only models)
    let mut envelope = build_envelope(&model, weather.location.latitude,
                                       weather.location.longitude,
                                       weather.location.time_zone);

    // 5. Run the timestep loop with these objects. The engine's own loop is
    //    `main` in crates/openbse-cli/src/main.rs; it isn't a library call yet.
}
```

---

## Quick Start

Create a file called `my_building.yaml`:

```yaml
simulation:
  timesteps_per_hour: 1
  start_month: 1
  start_day: 1
  end_month: 1
  end_day: 31

weather_files:
  - weather/Denver.epw

air_loops:
  - name: Main AHU
    controls:
      cooling_supply_temp: 13.0
      heating_supply_temp: 35.0
      cycling: proportional
      design_zone_flow: 0.5
    equipment:
      - type: heating_coil
        name: Main Coil
        source: electric
        capacity: 50000.0
      - type: fan
        name: Supply Fan
        source: constant_volume
        design_flow_rate: 2.0
    zone_terminals:
      - zone: Office

zone_groups:
  - name: All Zones
    zones: [Office]

thermostats:
  - name: Office Thermostat
    zones: [All Zones]
    heating_setpoint: 21.1
    cooling_setpoint: 23.9
```

This defines a single air handling unit with a heating coil and fan, serving one zone with thermostat control. The engine automatically builds the simulation graph, connects components in sequence, and runs the simulation loop.

---

## Input File Format

OpenBSE models are written in YAML. Every section except `simulation` and `weather_files` is optional — you only define what your model needs.

### Simulation Settings

```yaml
simulation:
  timesteps_per_hour: 1    # 1, 2, 4, 6, 10, 12, 15, 20, 30, or 60
  start_month: 1           # 1–12
  start_day: 1             # 1–31
  end_month: 12            # 1–12
  end_day: 31              # 1–31
```

| Field | Default | Description |
|-------|---------|-------------|
| `timesteps_per_hour` | 1 | Number of simulation timesteps per hour |
| `start_month` | 1 | Simulation start month |
| `start_day` | 1 | Simulation start day |
| `end_month` | 12 | Simulation end month |
| `end_day` | 31 | Simulation end day |
| `terrain` | `suburbs` | Site terrain: `country`, `suburbs`, `city`, `ocean` |
| `shading_calculation` | `basic` | `basic` (no shadows) or `detailed` (polygon clipping) |
| `infiltration_interaction` | `basic` | `basic` or `ashrae_combined` |
| `solar_distribution` | `full_exterior` | `full_exterior` or `full_interior_and_exterior` |
| `airflow_network` | *(none)* | Multizone pressure network config (see below) |

#### Airflow Network

When enabled, the airflow network replaces the Design Flow Rate infiltration model with a Newton-Raphson pressure-driven solver. The network is auto-generated from building geometry — every exterior surface gets a default crack, interzone surfaces get interzone cracks, and operable openings become large-opening nodes. Wind pressure coefficients are computed from Swami & Chandra (1988) correlations.

```yaml
simulation:
  airflow_network:
    enabled: true                    # default: false
    cp_model: swami_chandra          # or high_rise
    default_crack_exponent: 0.65
    wall_leakage_per_area: 0.00008   # kg/s/m2/Pa^n (tight construction)
    window_leakage_per_area: 0.00014
    convergence_tolerance: 0.1       # Pa
    max_iterations: 30
    damping: 0.75
```

All fields except `enabled` have defaults and can be omitted. Per-surface overrides are available via the `airflow` field on individual surfaces:

```yaml
surfaces:
  - name: front_door
    zone: living
    type: wall
    construction: Door
    vertices: [...]
    airflow:
      large_opening: true
      opening_fraction: 0.5
      discharge_coefficient: 0.65
```

### Weather Files

```yaml
weather_files:
  - "weather/USA_CO_Denver.Intl.AP.725650_TMY3.epw"
  - "weather/Denver_2020_AMY.epw"   # multi-year support
```

OpenBSE reads standard EnergyPlus Weather (EPW) files. Multiple weather files can be listed for multi-year simulation runs.

### Design Days

```yaml
design_days:
  - name: Denver Heating 99.6%
    design_temp: -17.8       # Max or min outdoor dry-bulb [°C]
    daily_range: 0.0         # Daily dry-bulb range [°C]
    humidity_type: wetbulb   # wetbulb, dewpoint, humidity_ratio, or enthalpy
    humidity_value: -17.8    # Value corresponding to humidity_type
    pressure: 83411.0        # Barometric pressure [Pa]
    wind_speed: 2.3          # [m/s]
    month: 1
    day: 21
    day_type: winter         # winter or summer
```

### Schedules

Schedules define time-varying fractional multipliers (0.0-1.0) that control when internal gains, exhaust fans, and other loads are active. Schedules are referenced by name from other objects.

```yaml
schedules:
  - name: Retail Occupancy
    weekday:  [0,0,0,0,0,0,0,0.1,0.5,0.9,1.0,1.0,0.8,1.0,1.0,1.0,1.0,1.0,0.8,0.5,0.2,0,0,0]
    weekend:  [0,0,0,0,0,0,0,0,0,0.3,0.5,0.7,0.7,0.7,0.7,0.5,0.3,0.1,0,0,0,0,0,0]
    holiday:  [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]
```

Each schedule has 24 hourly values (index 0 = midnight to 1am, index 23 = 11pm to midnight). Values are clamped to [0.0, 1.0].

| Field | Default | Description |
|-------|---------|-------------|
| `weekday` | all 1.0 | Hourly fractions for Monday-Friday |
| `weekend` | same as weekday | Hourly fractions for Saturday-Sunday |
| `saturday` | same as weekend | Override for Saturday only |
| `sunday` | same as weekend | Override for Sunday only |
| `monday`..`friday` | same as weekday | Override for a specific weekday |
| `holiday` | same as weekend | Hourly fractions for holidays |

#### Compact Schedule Format

As an alternative to listing 24 values, schedules support a compact string notation inspired by EnergyPlus `Schedule:Compact`. Use the `compact` field instead of explicit arrays:

```yaml
schedules:
  - name: Office Occupancy
    compact:
      weekday: "0 until 8:00, 1.0 until 18:00, 0.5 until 22:00, 0"
      weekend: "0 until 10:00, 0.5 until 14:00, 0"
      holiday: "0"
      monday: "0 until 7:00, 1.0 until 19:00, 0"
      friday: "0 until 8:00, 0.8 until 16:00, 0"
```

**Compact syntax rules:**

- Comma-separated list of `<value> [until HH:MM]` pairs
- The first value starts at hour 0 (midnight)
- `until HH:MM` means the preceding value applies from the previous boundary up to that hour
- A bare value without `until` sets the value for remaining hours (must be last)
- A single value (e.g., `"0"` or `"1"`) means constant all day

**Day type resolution order:**

1. Individual day overrides (`monday`, `tuesday`, ..., `friday`, `saturday`, `sunday`) take highest priority
2. Group defaults (`weekday` for Mon–Fri, `weekend` for Sat–Sun) apply when no individual override exists
3. `holiday` applies on holidays

Both formats can coexist in the same model — some schedules can use compact notation while others use explicit arrays. The `compact` field and explicit arrays cannot both be specified on the same schedule.

Internal gains can reference schedules by name using the `schedule` field:

```yaml
internal_gains:
  - type: people
    count: 10.0
    activity_level: 120.0
    schedule: Retail Occupancy
  - type: lights
    power: 1600.0
    schedule: Retail Occupancy
  - type: equipment
    power: 1100.0
    schedule: Retail Occupancy
```

Two built-in schedules are always available: `always_on` (1.0 at all times) and `always_off` (0.0 at all times). If no schedule is specified, the gain runs at 100% at all times.

Equipment draws electricity unless it states a `fuel`, which sets the meter its whole input power is booked to; the heat it gives the zone is the same for every fuel. EnergyPlus `GasEquipment` is `fuel: natural_gas`, `HotWaterEquipment` is `fuel: district_heating_water`, `SteamEquipment` is `fuel: district_heating_steam`, and `OtherEquipment` takes its fuel type, or `fuel: none` for an unmetered gain, the only kind whose power may be negative (a heat sink). Top-level `equipment` may give its level as `power`, `watts_per_area` or `watts_per_person`:

```yaml
equipment:
  - name: Kitchen Range
    zones: [Kitchen]
    fuel: natural_gas
    power: 15000.0
    radiant_fraction: 0.3
    latent_fraction: 0.2
    lost_fraction: 0.3
    schedule: Kitchen Hours
```

Baseboard heat whose capacity follows the outdoor temperature (EnergyPlus `ZoneBaseboard:OutdoorTemperatureControlled`) is an electric internal gain, not HVAC: `outdoor_controlled_baseboards` with `capacity_at_low_temperature`, `low_temperature`, `capacity_at_high_temperature`, `high_temperature` (off at and above it), `radiant_fraction` and an optional `schedule`.

### Air Loops

An air loop defines a series of supply-side equipment and the zone terminals it serves. Equipment is connected in the order listed — air flows through them sequentially. System behavior (PSZ-AC, DOAS, FCU, VAV, PTAC) is auto-detected from the equipment and controls configuration. Zone connections are listed under `zone_terminals:` (the legacy key `zones:` is accepted as an alias).

```yaml
air_loops:
  - name: Main AHU
    controls:
      cooling_supply_temp: 13.0       # Target supply air temp for cooling [°C]
      heating_supply_temp: 35.0       # Target supply air temp for heating [°C]
      cycling: proportional           # proportional or on_off
      deadband: 1.0                   # Deadband width [°C]
      design_zone_flow: 0.5           # Design air mass flow per zone [kg/s]
      minimum_damper_position: 0.20   # Minimum outdoor air fraction [0-1]
      economizer:
        economizer_type: differential_dry_bulb
    min_vav_fraction: 0.30            # Minimum VAV box flow fraction [0-1] (VAV only)
    equipment:
      - type: heating_coil
        name: Main Heating Coil
        source: electric              # electric, hot_water, or gas
        capacity: 50000.0             # [W] or autosize
        setpoint: 35.0                # Outlet air temperature [°C]
        efficiency: 1.0               # Coil efficiency
      - type: cooling_coil
        name: DX Cooling
        source: dx                    # dx or chilled_water
        capacity: 10500.0             # [W] or autosize
        cop: 3.5                      # Coefficient of Performance
        shr: 0.8                      # Sensible Heat Ratio [0-1]
        rated_airflow: 0.5            # [m³/s] or autosize
        setpoint: 13.0                # Outlet air temperature [°C]
      - type: fan
        name: Supply Fan
        source: constant_volume       # constant_volume, vav, or on_off
        design_flow_rate: 2.0         # [m³/s] or autosize
        pressure_rise: 600.0          # [Pa]
        motor_efficiency: 0.9
        impeller_efficiency: 0.78     # total_eff = motor_eff × impeller_eff
        motor_in_airstream_fraction: 1.0
      - type: heat_recovery
        name: Energy Recovery
        source: wheel                 # wheel or plate
        sensible_effectiveness: 0.76
        latent_effectiveness: 0.68
    zone_terminals:
      - zone: East Office
      - zone: West Office
```

#### Availability and night cycle

`availability_schedule` turns a loop off while the schedule is below 0.5. A
`night_cycle` (EnergyPlus `AvailabilityManager:NightCycle`) then runs it for a
fixed time whenever a zone drifts half the thermostat tolerance past its
heating or cooling setpoint:

```yaml
    availability_schedule: HVAC Operation
    night_cycle:
      control: cycle_on_any         # or cycle_on_control_zone
      thermostat_tolerance: 1.0     # [K]; cycles on at half of it past a setpoint
      cycling_run_time: 1800        # [s], whole timesteps
```

`high_temperature_turn_off: 7.2` turns a loop off while the outdoor air is
warmer than 7.2 °C (E+ `AvailabilityManager:HighTemperatureTurnOff`), e.g. an
entry heater locked out in mild weather.

#### Equipment Order (Supply Air Path)

The `equipment:` list defines the supply-side airflow path. Components are connected in series — air flows through them in the order listed. The ordering convention follows the physical path air takes from outdoor air intake to supply duct:

```yaml
equipment:
  # 1. Heat recovery (if present) — pre-conditions outdoor air using exhaust
  - type: heat_recovery
    name: Energy Recovery Wheel
    source: wheel
    sensible_effectiveness: 0.76
    latent_effectiveness: 0.68

  # 2. Outdoor air mixer — blends outdoor air with return air
  #    (automatic — controlled by minimum_damper_position and economizer settings)

  # 3. Heating coil — first-stage heating (preheat in VAV systems)
  - type: heating_coil
    name: Preheat Coil
    source: hot_water
    capacity: autosize

  # 4. Cooling coil — cools mixed air to supply temperature
  - type: cooling_coil
    name: DX Cooling Coil
    source: dx
    capacity: autosize
    cop: 3.5

  # 5. Supplemental heating coil (optional) — reheat after cooling for humidity control
  - type: heating_coil
    name: Reheat Coil
    source: electric
    capacity: autosize

  # 6. Humidifier (if present) — adds moisture to supply air
  - type: humidifier
    name: Steam Humidifier
    capacity: 5.0

  # 7. Fan — moves air through the system (last before supply duct)
  - type: fan
    name: Supply Fan
    source: vav
    design_flow_rate: autosize
```

This ordering matters because each component modifies the air state for downstream components. For example, placing the cooling coil before the heating coil ensures the cooling coil sees the mixed (not preheated) air temperature, matching typical AHU configurations.

#### System type auto-detection

The engine determines the air loop's control behavior from its equipment and controls. You can use either the short codes or descriptive aliases for `system_type`:

| Detected Behavior | Short Code | Descriptive Alias | Condition |
|-------|------------|-------------------|-------------|
| **PSZ-AC** | `psz_ac` | `packaged_single_zone` | Default — single-zone packaged unit with return-air mixing |
| **DOAS** | `doas` | `dedicated_outdoor_air` | `minimum_damper_position: 1.0` (100% outdoor air) |
| **FCU** | `fcu` | `fan_coil_unit` | Must be specified with `system_type: fcu` (no outdoor air mixing) |
| **VAV** | `vav` | `variable_air_volume` | Equipment includes a fan with `source: vav` |
| **PTAC** | `ptac` | `packaged_terminal` | Packaged terminal air conditioner / heat pump |

#### Air loop controls defaults

| Field | Default | Description |
|-------|---------|-------------|
| `cooling_supply_temp` | 13.0 °C | Target cooling supply air temperature |
| `heating_supply_temp` | 35.0 °C | Target heating supply air temperature |
| `cycling` | `proportional` | Capacity control method (`proportional` or `on_off`) |
| `deadband` | 1.0 °C | Thermostat deadband width |
| `design_zone_flow` | 0.5 kg/s | Design air mass flow per zone |
| `minimum_damper_position` | auto-calculated | Minimum outdoor air fraction [0-1] |
| `min_vav_fraction` | 0.30 | Minimum VAV box flow fraction [0-1] |

#### Fan defaults

| Field | Default |
|-------|---------|
| `source` | `constant_volume` |
| `design_flow_rate` | (required, or `autosize`) |
| `pressure_rise` | 600.0 Pa |
| `motor_efficiency` | 0.9 |
| `impeller_efficiency` | 0.78 |
| `motor_in_airstream_fraction` | 1.0 |

Fan `source` values: `constant_volume`, `vav`, `on_off`.

#### Heating coil defaults

| Field | Default |
|-------|---------|
| `source` | `electric` |
| `capacity` | (required, or `autosize`) |
| `setpoint` | 35.0 °C |
| `efficiency` | 1.0 |

Heating coil `source` values: `electric`, `hot_water`, `gas`. For gas coils, `efficiency` represents burner efficiency (e.g., 0.80 for 80%). For `hot_water` coils, `efficiency` is ignored because the boiler on the plant loop handles combustion efficiency:

```yaml
- type: heating_coil
  name: Furnace
  source: gas
  capacity: 15000.0       # [W] or autosize
  setpoint: 35.0          # [°C]
  efficiency: 0.80        # Burner efficiency for gas

- type: heating_coil
  name: HW Coil
  source: hot_water
  capacity: autosize       # Boiler handles efficiency
  setpoint: 35.0
```

#### Cooling coil defaults

| Field | Default |
|-------|---------|
| `source` | `dx` |
| `capacity` | (required, or `autosize`) |
| `cop` | 3.5 |
| `shr` | 0.8 |
| `rated_airflow` | `autosize` |
| `setpoint` | 13.0 °C |
| `cap_ft_curve` | none (linear fallback) |
| `eir_ft_curve` | none (linear fallback) |

Cooling coil `source` values: `dx`, `chilled_water`.

#### Multi-speed packaged units

A packaged single-zone loop with a `dx_multispeed` coil (E+
`Coil:Cooling:DX:MultiSpeed`) runs as E+'s multi-speed `UnitarySystem`: it
cycles speed 1 against off and runs between speeds part of the time at each.
The fan's `speeds` give its power at each flow (E+ `Fan:SystemModel`,
Discrete), and `no_load_flow_fraction` the flow it idles at while it keeps
running with the coils off:

```yaml
    controls:
      fan_operating_mode: continuous
      no_load_flow_fraction: 0.66
    equipment:
      - type: fan
        name: Supply Fan
        design_flow_rate: autosize
        pressure_rise: 622.5
        speeds:
          - {flow_fraction: 0.66, power_fraction: 0.4}
          - {flow_fraction: 1.0, power_fraction: 1.0}
      - type: heating_coil
        name: Furnace
        source: gas
        capacity: autosize
        efficiency: 0.81
        setpoint: 40.0
      - type: dx_multispeed
        name: Two-Speed DX
        cap_ft_curve: CapFT
        eir_ft_curve: EIRFT
        plf_curve: PLF
        speeds:
          - {rated_capacity: 16210.9, shr: 0.797, cop: 3.80, rated_airflow: 1.299, flow_fraction: 0.66}
          - {rated_capacity: 32421.9, shr: 0.797, cop: 3.80, rated_airflow: 1.949, flow_fraction: 1.0}
```

#### Heat recovery defaults

| Field | Default |
|-------|---------|
| `source` | `wheel` |
| `sensible_effectiveness` | 0.76 |
| `latent_effectiveness` | 0.0 |

Heat recovery `source` values: `wheel` (sensible + latent), `plate` (sensible only).

### Plant Loops

A plant loop defines supply-side equipment for hot water, chilled water, or condenser water distribution. Equipment types include boilers, chillers, pumps, cooling towers, and water-to-water heat exchangers.

Multiple loops can be connected: a chiller's `condenser_plant_loop` links a CHW loop to a condenser water loop, and a `heat_exchanger` links any two loops (e.g., primary/secondary, waterside economizer). The engine automatically determines simulation order via topological sort.

```yaml
plant_loops:
  - name: Hot Water Loop
    design_supply_temp: 82.0     # [°C]
    design_delta_t: 11.0         # [°C]
    supply_equipment:
      - type: boiler
        name: Main Boiler
        capacity: 100000.0       # [W] or autosize
        efficiency: 0.80
        design_outlet_temp: 82.0 # [°C]
        design_water_flow_rate: 0.001  # [m³/s] or autosize

  - name: Chilled Water Loop
    design_supply_temp: 7.0      # [°C]
    design_delta_t: 5.0          # [°C]
    supply_equipment:
      - type: chiller
        name: Water Cooled Chiller
        capacity: 50000.0        # [W] or autosize
        cop: 6.0                 # Rated COP at ARI conditions
        chw_setpoint: 7.0        # Chilled water supply temp [°C]
        condenser_type: water_cooled
        condenser_plant_loop: Condenser Water Loop  # Links to CW loop

  - name: Condenser Water Loop
    design_supply_temp: 29.4     # [°C]
    design_delta_t: 5.56         # [°C]
    supply_equipment:
      - type: pump
        name: CW Pump
        pump_type: constant_speed
        design_flow_rate: autosize
        design_head: 200000
        motor_efficiency: 0.9
      - type: cooling_tower
        name: CW Tower
        tower_type: variable_speed
        design_water_flow: autosize
        design_air_flow: 25.0    # [m³/s]
        design_fan_power: 15000  # [W]
```

#### Plant loop defaults

| Field | Default |
|-------|---------|
| `design_supply_temp` | 82.0 °C |
| `design_delta_t` | 11.0 °C |

#### Boiler defaults

| Field | Default |
|-------|---------|
| `capacity` | (required, or `autosize`) |
| `efficiency` | 0.80 |
| `design_outlet_temp` | 82.0 °C |
| `design_water_flow_rate` | `autosize` |

#### Chiller defaults

| Field | Default | Description |
|-------|---------|-------------|
| `capacity` | (required, or `autosize`) | Cooling capacity [W] |
| `cop` | 3.5 | Rated COP at ARI conditions |
| `chw_setpoint` | 7.0 °C | Chilled water supply temperature |
| `condenser_type` | `air_cooled` | `air_cooled` or `water_cooled` |
| `condenser_plant_loop` | (none) | Name of condenser water loop (required for `water_cooled`) |
| `design_chw_flow` | Auto-calculated | From capacity if 0 or not specified |
| `model` | `eir` | `eir` (E+ Chiller:Electric:EIR) or `reformulated_eir` (E+ Chiller:Electric:ReformulatedEIR: curves of the leaving condenser water temperature, water-cooled only, all three curves required) |
| `design_condenser_flow` | Sized as E+ | `reformulated_eir` only: condenser water flow [m³/s]; 0 sizes it from capacity × (1 + 1/COP) at the condenser loop's design ΔT (5.56 K without one) |
| `min_plr` | 0.25 | Minimum part-load ratio before cycling |
| `min_unloading_ratio` | `min_plr` | E+ minimum unloading ratio: between `min_plr` and this ratio the chiller false-loads (runs at this ratio, extra capacity rejected to the condenser) |
| `heat_recovery` | (none) | Condenser heat recovery to a heating plant loop (`eir`, water-cooled): `plant_loop`, `leaving_setpoint` [°C], optional `design_flow` [m³/s], `capacity_fraction` (1.0), `inlet_high_limit` [°C]. The recovered heat covers that loop's load before its boilers |
| `capft` | (none) | Capacity-f(T) biquadratic curve (x = leaving CHW, y = entering CW, or leaving CW for `reformulated_eir`) |
| `eirft` | (none) | EIR-f(T) biquadratic curve |
| `eirfplr` | EIRFPLR = PLR | EIR-f(PLR) quadratic curve. The default keeps the rated COP at every part load. For `reformulated_eir`: required, f(leaving CW, PLR), bicubic (10 coefficients) or biquadratic (6) |

#### Cooling Towers

Cooling towers reject heat from condenser water loops to the atmosphere. The tower is added to the condenser loop's `supply_equipment`.

```yaml
supply_equipment:
  - type: cooling_tower
    name: CW Tower
    tower_type: variable_speed       # single_speed, two_speed, or variable_speed
    design_water_flow: autosize      # [m³/s]
    design_air_flow: 25.0            # [m³/s]
    design_fan_power: 15000          # [W]
    design_inlet_water_temp: 35.0    # [°C]
    design_approach: 3.9             # [°C] T_water_out - T_wb
    design_range: 5.56               # [°C] T_water_in - T_water_out
    fan_power_curve: [0.0058, 0.0740, -0.2180, 0.8517, 0.2866]  # optional
```

| Field | Default | Description |
|-------|---------|-------------|
| `tower_type` | `variable_speed` | `single_speed`, `two_speed`, or `variable_speed` |
| `design_water_flow` | (required, or `autosize`) | Design water flow rate [m³/s] |
| `design_air_flow` | (required) | Design air flow rate [m³/s] |
| `design_fan_power` | (required) | Design fan power [W] |
| `design_inlet_water_temp` | 35.0 °C | Design inlet water temperature |
| `design_approach` | 3.9 °C | Design approach (T_water_out - T_wb) |
| `design_range` | 5.56 °C | Design range (T_water_in - T_water_out) |
| `fan_power_curve` | E+ default | 5-coefficient polynomial [C1..C5]: PLF = C1 + C2*PLR + C3*PLR^2 + C4*PLR^3 + C5*PLR^4 |

#### Heat Exchangers

Water-to-water heat exchangers connect two plant loops. Use `always_on` for general inter-loop connections (primary/secondary), or `economizer` for waterside economizer (activates only when source temperature enables free cooling).

The HX is placed on the **demand** loop's `supply_equipment` and references the **source** loop by name.

```yaml
plant_loops:
  # Primary CHW loop
  - name: Primary CHW Loop
    design_supply_temp: 6.67
    design_delta_t: 6.67
    supply_equipment:
      - type: chiller
        name: Chiller 1
        capacity: 500000
        cop: 6.0

  # Secondary CHW loop — connected via HX
  - name: Secondary CHW Loop
    design_supply_temp: 7.0
    design_delta_t: 5.0
    supply_equipment:
      - type: pump
        name: Secondary CHW Pump
        design_flow_rate: autosize
      - type: heat_exchanger
        name: Primary-Secondary HX
        source_loop: Primary CHW Loop   # HX draws from this loop
        effectiveness: 0.80
        control_mode: always_on
```

| Field | Default | Description |
|-------|---------|-------------|
| `source_loop` | (required) | Name of the source plant loop |
| `effectiveness` | 0.80 | Heat transfer effectiveness [0-1] |
| `design_flow_rate` | `autosize` | Design flow rate on demand side [m³/s] |
| `control_mode` | `always_on` | `always_on` or `economizer` |
| `economizer_threshold` | 2.0 °C | For economizer mode: activate when T_source < T_demand_in + threshold |

#### Pumps

Pumps circulate water through plant loops. They can be added alongside boilers, chillers, towers, and heat exchangers in the `supply_equipment` list.

```yaml
supply_equipment:
  - type: pump
    name: HW Pump
    pump_type: variable_speed         # constant_speed or variable_speed
    design_flow_rate: autosize        # [m³/s]
    design_head: 179352.0             # [Pa] (~60 ft H2O)
    motor_efficiency: 0.9
    impeller_efficiency: 0.667
    role: single                      # single, primary, secondary, or headered
    control_strategy: demand          # demand, continuous, or staged
```

| Field | Default | Description |
|-------|---------|-------------|
| `pump_type` | `variable_speed` | `constant_speed` or `variable_speed` |
| `design_flow_rate` | (required, or `autosize`) | Design water flow rate [m³/s] |
| `design_head` | 179352.0 Pa | Design pump head (~60 ft H2O) |
| `motor_efficiency` | 0.9 | Motor efficiency [0-1] |
| `impeller_efficiency` | 0.667 | Impeller efficiency [0-1]; total = motor * impeller |
| `role` | `single` | `single`, `primary`, `secondary`, or `headered` |
| `control_strategy` | `demand` | `demand` (follows load), `continuous` (constant speed), `staged` (plant-controlled) |
| `num_pumps` | 1 | Number of pumps in headered configuration |
| `power_curve` | [0,0,0,1] | Part-load curve [c1,c2,c3,c4]: power_frac = c1 + c2*PLR + c3*PLR^2 + c4*PLR^3 |

### DHW Systems

Domestic hot water systems are listed under `dhw_systems`. Each one has a water heater, one or more draw profiles, a cold-water mains temperature and an optional circulation pump.

```yaml
dhw_systems:
  - name: Office DHW
    mains_temperature: 10.0            # fixed °C, or a correlation (below)
    water_heater:
      name: Office Water Heater
      fuel_type: heat_pump             # gas (default), electric or heat_pump
      tank_volume: 200                 # L
      capacity: 1200                   # W input
      efficiency: 3.0                  # thermal efficiency, or rated COP for heat_pump
      setpoint: 60.0                   # °C
      ua_standby: 2.0                  # W/K tank loss coefficient
      ambient_zone: Mechanical Room    # zone the tank sits in
      backup_capacity: 4500            # W, heat pump only
    loads:
      - name: Sinks
        peak_flow_rate: 0.05           # L/s at the fixture
        schedule: DHW Draw Schedule
        use_temperature: 43.3          # °C at the fixture (default)
```

**Water heater fields**

| Field | Default | Description |
|-------|---------|-------------|
| `fuel_type` | `gas` | `gas`, `electric` or `heat_pump` |
| `tank_volume` | required | Tank volume [L] |
| `capacity` | required | Burner or element input [W]. For a heat pump, rated compressor input. |
| `efficiency` | 0.80 | Thermal efficiency. For a heat pump, the COP at the rating point: 19.7 °C dry-bulb / 13.5 °C wet-bulb air and 57.5 °C water. |
| `setpoint` | 60.0 | Tank setpoint [°C] |
| `deadband` | 5.0 | Thermostat deadband [°C] |
| `ua_standby` | 2.0 | Standby loss coefficient [W/K] |
| `parasitic_power` | 0.0 | Constant parasitic draw that doesn't heat the tank [W] |
| `control_type` | `on_off` | `on_off`, or `modulate` for tankless heaters |
| `ambient_zone` | none | The zone the tank sits in. Standby losses use its air temperature and heat it; a heat pump also draws its evaporator air from it. Without it the tank loses heat to a constant 20 °C. |
| `capacity_curve` | EnergyPlus example | Heat pump only: capacity modifier, a named performance curve of evaporator inlet wet-bulb and tank water temperature [°C], equal to 1.0 at the rating point |
| `cop_curve` | EnergyPlus example | Heat pump only: COP modifier, with the same inputs |
| `rated_shr` | 0.85 | Heat pump only: evaporator sensible heat ratio at the rating point |
| `min_inlet_air_temp` | 10.0 | Heat pump only: the compressor is off below this evaporator inlet temperature [°C] |
| `backup_capacity` | 0 | Heat pump only: backup resistance element [W], used while the compressor is off |

A heat pump's evaporator takes heat out of `ambient_zone` equal to the tank heat less the compressor power. The split between cooling and drying the air follows EnergyPlus's bypass-factor method, so dry air gives a dry coil.

**Mains temperature.** Give either a fixed value, or EnergyPlus's correlation from outdoor temperatures. Any other key is an error.

```yaml
mains_temperature:
  correlation:
    annual_avg_temp: 9.95       # annual average outdoor temperature [°C]
    max_monthly_delta: 23.7     # largest difference between monthly averages [°C]
    latitude: 39.83             # optional; defaults to the weather file's latitude
```

**Loads.** `peak_flow_rate` is the fixture flow [L/s] at a schedule fraction of 1. Hot and mains water mix at the fixture to reach `use_temperature`, so only part of the flow comes from the tank.

### Zone Groups

Zone groups are named collections of zones that can be referenced by name from thermostats, people, lights, equipment, infiltration, ventilation, outdoor air, and exhaust fan definitions. They reduce repetition when multiple zones share the same loads or setpoints. Define zone groups before people/lights/equipment in the YAML for clarity.

```yaml
zone_groups:
  - name: Office Zones
    zones:
      - East Office
      - West Office

# Zone groups can be referenced anywhere a zone list is expected:
people:
  - name: Office Occupants
    zones: [Office Zones]             # Applies to all zones in the group
    people_per_area: 0.0538
    activity_level: 120.0             # W/person; sensible heat follows zone temperature

lights:
  - name: Office Lighting
    zones: [Office Zones]
    watts_per_area: 10.76

# Daylighting dims a zone's lights by the daylight at reference points
# (EnergyPlus Daylighting:Controls, split flux). The zone's exterior windows
# and skylights need vertices; coordinates are the model's, in metres.
daylighting_controls:
  - name: Office Daylighting
    zone: Perimeter_South
    lighting_control: continuous_off  # continuous (default), continuous_off, stepped
    minimum_input_power_fraction: 0.3 # default 0.3
    minimum_light_output_fraction: 0.2 # default 0.2
    reference_points:
      - {x: 3.0, y: 2.0, z: 0.8, fraction_of_zone: 0.5, illuminance_setpoint: 500}

thermostats:
  - name: Office Thermostat
    zones: [Office Zones]             # References zone group name
    heating_setpoint: 21.1            # [°C] (70°F)
    cooling_setpoint: 23.9            # [°C] (75°F)
    unoccupied_heating_setpoint: 15.6 # [°C] (optional)
    unoccupied_cooling_setpoint: 29.4 # [°C] (optional)
```

| Field | Default | Description |
|-------|---------|-------------|
| `heating_setpoint` | 21.1 °C | Occupied heating setpoint |
| `cooling_setpoint` | 23.9 °C | Occupied cooling setpoint |
| `unoccupied_heating_setpoint` | 15.6 °C | Unoccupied heating setpoint |
| `unoccupied_cooling_setpoint` | 29.4 °C | Unoccupied cooling setpoint |
| `heating_setpoint_schedule` | — | Schedule of heating setpoints [°C] by hour and day type, in place of `heating_setpoint` (EnergyPlus `ThermostatSetpoint:DualSetpoint`) |
| `cooling_setpoint_schedule` | — | Schedule of cooling setpoints [°C], as above |
| `design_day_heating_setpoints` / `design_day_cooling_setpoints` | — | 24 hourly setpoints held on the heating / cooling design days |

A setpoint schedule is an ordinary named schedule whose values are temperatures:

```yaml
schedules:
  - name: Heating Setpoints
    weekday:  [15.6, 15.6, 15.6, 15.6, 15.6, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 15.6, 15.6, 15.6]
    sunday:   [15.6, 15.6, 15.6, 15.6, 15.6, 15.6, 15.6, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 15.6, 15.6, 15.6, 15.6, 15.6]
thermostats:
  - name: Office Thermostat
    zones: [Office Zones]
    heating_setpoint_schedule: Heating Setpoints
    cooling_setpoint: 23.9
```

The thermostat automatically determines the mode (heating, cooling, or deadband) and modulates supply air temperature and flow rate proportionally to the deviation from setpoint.

### Controls

Explicit setpoint overrides for components and plant loops.

```yaml
controls:
  # Fixed setpoint on an air-side component
  - type: setpoint
    name: Main Coil Setpoint
    component: Main Heating Coil    # Must match equipment name
    value: 35.0                     # [°C]

  # Fixed setpoint on a plant loop
  - type: plant_loop_setpoint
    name: HW Loop Setpoint
    loop_name: Hot Water Loop       # Must match plant loop name
    supply_temp: 82.0               # [°C]
```

### Materials

Define opaque material layers for wall, roof, and floor constructions.

```yaml
materials:
  - name: Concrete
    conductivity: 1.311          # Thermal conductivity [W/(m·K)]
    density: 2240.0              # [kg/m³]
    specific_heat: 836.8         # [J/(kg·K)]
    thickness: 0.2               # [m]
    solar_absorptance: 0.7       # [0–1]
    thermal_absorptance: 0.9     # [0–1] hemispherical emissivity for LW radiation
    visible_absorptance: 0.7     # [0–1]
    roughness: medium_rough      # See roughness values below
```

**Roughness values:** `very_rough`, `rough`, `medium_rough`, `medium_smooth`, `smooth`, `very_smooth`

For layered constructions, the outside material's `thermal_absorptance` is used for exterior longwave radiation and the inside material's value for interior longwave radiation. This matters for constructions with different emissivities on each face (e.g., low-e interior coatings).

| Field | Default |
|-------|---------|
| `thickness` | 0.1 m |
| `solar_absorptance` | 0.7 |
| `thermal_absorptance` | 0.9 |
| `visible_absorptance` | 0.7 |
| `roughness` | `medium_rough` |

### Constructions

Define multi-layer opaque constructions. Layers are listed from outside to inside.

```yaml
constructions:
  - name: Exterior Wall
    layers:
      - Concrete       # outermost layer
      - Insulation
      - Gypsum         # innermost layer
```

### Simple Constructions

Simple constructions define opaque assemblies using overall thermal properties instead of individual material layers. They suit early design and quick parametric studies. The engine builds a layer structure from the U-factor and heat capacity, so use layered constructions where the order and properties of the layers are known.

```yaml
simple_constructions:
  - name: Adiabatic Assembly
    u_factor: 0.001              # Overall U-factor [W/(m²·K)]
    thermal_capacity: 20000.0    # Per unit area [J/(m²·K)]
    solar_absorptance: 0.5       # Outside solar absorptance [0-1]
    thermal_absorptance: 0.9     # Thermal (LW) absorptance [0-1]
```

| Field | Default |
|-------|---------|
| `thickness` | 0.2 m |
| `thermal_capacity` | 50000.0 J/(m²·K) |
| `solar_absorptance` | 0.7 |
| `thermal_absorptance` | 0.9 |
| `roughness` | `medium_rough` |

Simple constructions are referenced by name in surface definitions, just like regular constructions.

### Window Constructions

A window construction is either a **simple glazing system**, given by its NFRC
U-factor and SHGC, or **layered glazing**, given by its glass layers and gas
gaps. Never both: a layered window's U-factor and SHGC follow from its layers.

```yaml
window_constructions:
  - name: Double Pane
    u_factor: 2.7               # NFRC U-factor [W/(m²·K)] including air films
    shgc: 0.39                  # solar heat gain coefficient at normal incidence
    visible_transmittance: 0.6  # optional; only reported
```

A simple glazing system is modelled as EnergyPlus's equivalent single glass
layer for its ratings (`WindowMaterial:SimpleGlazingSystem`).

For layered glazing, define each glass type once in `glazing_materials`
(after EnergyPlus `WindowMaterial:Glazing`, spectral average; "front" faces
outdoors), then list the layers from outside to inside, alternating glass and
gas. Up to four glass layers are allowed.

```yaml
glazing_materials:
  - name: Low-e 3mm
    thickness: 0.0032                # [m]
    conductivity: 1.0                # [W/(m·K)], default 0.9
    solar_transmittance: 0.452
    solar_reflectance_front: 0.359
    solar_reflectance_back: 0.397
    visible_transmittance: 0.714     # visible properties are optional
    visible_reflectance_front: 0.207
    visible_reflectance_back: 0.148
    emissivity_front: 0.84           # default 0.84
    emissivity_back: 0.047           # the low-e coating faces the gap
  - name: Clear 3mm
    thickness: 0.003
    conductivity: 1.0
    solar_transmittance: 0.834
    solar_reflectance_front: 0.075
    solar_reflectance_back: 0.075

window_constructions:
  - name: Triple Low-e
    layers:
      - glazing: Low-e 3mm
      - gas: argon                   # air, argon, krypton or xenon
        width: 0.0127                # [m]
      - glazing: Clear 3mm
      - gas_mixture:                 # mole fractions adding up to 1
          - {gas: argon, fraction: 0.9}
          - {gas: air, fraction: 0.1}
        width: 0.0127
      - glazing: Clear 3mm
```

| Glazing material field | Default |
|-------|---------|
| `conductivity` | 0.9 W/(m·K) |
| `visible_transmittance`, `visible_reflectance_front`, `visible_reflectance_back` | the solar values |
| `emissivity_front`, `emissivity_back` | 0.84 |
| `infrared_transmittance` | 0 (glass is modelled opaque to long-wave; other values are an error) |
| `dirt_correction_factor` | 1.0 (applied when the layer is the outermost) |

#### Dynamic Shading Control

An optional `shading_control` block deploys an interior blind/shade based on solar irradiance or zone temperature, with deployment hysteresis. When deployed, the window+blind assembly (`blind_shgc`, and `blind_u_factor` if given) is modelled as a simple glazing system of its own in place of the window's glazing. The control is evaluated once per timestep before solar gains, using the previous step's surface conditions (one-step lag, matching E+ `WindowShadingControl`).

```yaml
window_constructions:
  - name: South Glazing
    u_factor: 2.7
    shgc: 0.39
    shading_control:
      type: solar_threshold   # or: temperature
      threshold: 200          # deploy above 200 W/m² incident beam on glazing
      hysteresis: 50          # retract below (threshold − 50) W/m²
      blind_shgc: 0.05        # assembly SHGC when deployed (0.0 = blackout)
      blind_u_factor: 1.8     # optional; defaults to the base window U-factor
```

| Field | Meaning |
|-------|---------|
| `type` | `solar_threshold` (incident beam [W/m²]) or `temperature` (zone air temp [°C]) |
| `threshold` | Trigger level; for `temperature` you may use `setpoint` instead (default 26 °C; solar default 200 W/m²) |
| `hysteresis` | Dead-band width; blind retracts when the signal falls below `trigger − hysteresis` (default 0) |
| `blind_shgc` | Assembly SHGC when deployed (required unless `shade` is given). `0.0` is a valid blackout blind |
| `blind_u_factor` | Assembly U-factor [W/(m²·K)] when deployed; defaults to the window's U-factor (rated, or nominal for layered glazing) |

The per-window `surface:blind_deployed` output (1 = deployed, 0 = retracted) is emitted for any window with a `shading_control`.

##### Interior shade as a layer

`blind_shgc` treats the shade as a change in the window's rating, so the shade has no temperature of its own. To study a real shade, such as a roller shade that warms up in the sun and radiates to the room, give a `shade` block instead. While deployed, the shade is then modelled as its own layer on the room side of the glass:

```yaml
    shading_control:
      type: solar_threshold
      threshold: 200
      hysteresis: 50
      shade:
        solar_transmittance: 0.10   # total, including openness
        solar_reflectance: 0.60
        openness: 0.05              # share of beam passing straight through as beam
        emissivity: 0.9             # long-wave, both faces
        distance_to_glass: 0.05     # m
```

- **Solar.** Light transmitted by the glass meets the shade. The shade absorbs 1 − τ − ρ of it and reflects ρ back toward the glass, counting the bounces between glass and shade. What it transmits enters the room as diffuse light, except the openness share of the beam, which stays beam. So a lowered shade removes most of the floor sun patch and most of the direct sun on occupants.
- **Heat.** Glass, shade and the air in the gap between them are solved together:
  - long-wave exchange between glass and shade;
  - convection from both faces into the gap air, which room air ventilates by buoyancy (simplified ISO 15099 vented cavity);
  - convection and long-wave exchange between the shade and the room.
  - The window's share of radiant internal gains lands on the shade.
- **What the room sees.** While deployed, the room's radiant exchange and the comfort grid use the shade's temperature for that window. `surface:shade_temperature` reports it (NaN while retracted), and `surface:inside_temperature` stays the glass face, as in EnergyPlus.
- **Simplifications.** The fabric is thin and opaque to long-wave radiation, so its own conduction resistance is neglected. Solar properties are hemispherical.
- **Validation.** ASHRAE 140 case 600 with an always-down roller shade (τ 0.10, ρ 0.60, ε 0.9, 50 mm gap), against EnergyPlus 25.2 with `WindowMaterial:Shade` + `InteriorShade`:

  | | EnergyPlus | OpenBSE |
  |---|---|---|
  | Annual heating | 4,731 kWh | 4,699 kWh (−0.7%) |
  | Annual cooling | 2,676 kWh | 2,733 kWh (+2.1%) |
  | Solar transmitted through the shade | 550 kWh | 569 kWh |
  | Hourly shade temperature | | RMSE 0.49 K, bias −0.2 K |

  The gap's buoyancy discharge factor was calibrated in this comparison.

See `examples/roller_shade_office.yaml`.

### Zones

Define thermal zones with their volume, infiltration, internal gains, and advanced features. Volume and floor area default to 0, which triggers auto-calculation from surface vertices: volume is computed from the zone's enclosed floor polygon extruded to ceiling height, and floor area is the sum of floor-type surface areas. You only need to specify explicit values when the geometry is not modeled or when overriding the auto-calculation.

```yaml
zones:
  - name: East Office
    volume: 300.0                # [m³] (0 = auto-calculate from surfaces)
    floor_area: 100.0            # [m²] (0 = auto-calculate from floor surfaces)
    conditioned: true            # false = unconditioned (temperature floats freely)
    infiltration:
      design_flow_rate: 0.05     # [m³/s]
      # Alternative: air_changes_per_hour: 0.5
      constant_coefficient: 1.0            # A coefficient
      temperature_coefficient: 0.0         # B coefficient [1/°C]
      wind_coefficient: 0.0                # C coefficient [s/m]
      wind_squared_coefficient: 0.0        # D coefficient [s²/m²]
    outdoor_air:                 # ASHRAE 62.1 outdoor air specification
      per_person: 0.003539606    # [m³/s-person] (7.5 cfm/person)
      per_area: 0.000609599      # [m³/s-m²] (0.12 cfm/ft²)
    exhaust_fan:                 # Zone exhaust fan
      flow_rate: 0.10            # [m³/s]
      schedule: Exhaust Schedule # Optional schedule name (default: always on)
    solar_distribution:          # Interior solar distribution to surfaces
      floor_fraction: 0.642      # Fraction to floor [0-1]
      wall_fraction: 0.191       # Fraction to walls [0-1]
      ceiling_fraction: 0.167    # Fraction to ceiling [0-1]
    internal_gains:
      - type: people
        count: 10.0
        activity_level: 120.0       # [W/person]
        # Alternative: specify sensible/latent gains directly instead of activity_level
        # sensible_gain_per_person: 73.0   # [W/person]
        # latent_gain_per_person: 47.0     # [W/person]
        radiant_fraction: 0.3       # [0-1]
        schedule: Occupancy Schedule  # Optional schedule reference
      - type: lights
        power: 1600.0               # Total installed [W]
        radiant_fraction: 0.7
        return_air_fraction: 0.0
        schedule: Lighting Schedule
      - type: equipment
        power: 1100.0               # Total installed [W]
        radiant_fraction: 0.3
        lost_fraction: 0.0          # Fraction not entering zone [0-1] (e.g., 0.95 for elevator)
        latent_fraction: 0.0        # Fraction of zone heat that is moisture [0-1] (e.g., kitchen)
        schedule: Equipment Schedule
```

The infiltration model uses the EnergyPlus design flow rate equation:

```
Infiltration = Q_design * (A + B*|DT| + C*V_wind + D*V_wind^2)
```

You can specify infiltration as either `design_flow_rate` (m³/s) or `air_changes_per_hour`. If both are given, design_flow_rate takes precedence; if only ACH is given, it is converted using zone volume.

#### Zone defaults

| Field | Default | Description |
|-------|---------|-------------|
| `volume` | 0.0 (auto-calculate) | Zone air volume [m³] |
| `floor_area` | 0.0 (auto-calculate) | Zone floor area [m²] |
| `conditioned` | `true` | Whether zone has HVAC; `false` = free-floating |

#### Comfort configuration

An optional per-zone `comfort` block sets the occupant parameters used for the PMV/PPD and solar-MRT outputs. All fields are optional and default to ASHRAE 55 typical values.

```yaml
zones:
  - name: Living
    comfort:
      metabolic_rate: 1.2     # [met] 1 met = 58.15 W/m²
      clothing: 0.5           # [clo] 1 clo = 0.155 m²·K/W
      air_velocity: 0.1       # [m/s] relative air velocity
      solar_absorptivity: 0.67 # [–] short-wave absorptivity of clothing (SolarCal)
```

| Field | Default | Description |
|-------|---------|-------------|
| `metabolic_rate` | 1.2 | Metabolic rate [met] (seated, light work) |
| `clothing` | 0.5 | Clothing insulation [clo] (light summer) |
| `air_velocity` | 0.1 | Relative air velocity [m/s] (still room) |
| `solar_absorptivity` | 0.67 | Short-wave absorptivity of clothing for the solar MRT correction |

#### Infiltration defaults

| Field | Default |
|-------|---------|
| `constant_coefficient` | 1.0 |
| `temperature_coefficient` | 0.0 |
| `wind_coefficient` | 0.0 |
| `wind_squared_coefficient` | 0.0 |

#### Outdoor air (ASHRAE 62.1)

Calculates minimum outdoor air based on occupancy and floor area. The `oa_method` field controls how the per-person and per-area contributions are combined:

- **`sum`** (default): `Total OA = (per_person * people_count) + (per_area * floor_area)`
- **`maximum`**: `Total OA = max(per_person * people_count, per_area * floor_area)`

```yaml
outdoor_air:
  per_person: 0.003539606    # [m³/s-person] (7.5 cfm/person)
  per_area: 0.000609599      # [m³/s-m²] (0.12 cfm/ft²)
  oa_method: sum             # sum (default) or maximum
```

| Field | Default | Description |
|-------|---------|-------------|
| `per_person` | 0.0 | Outdoor air per person [m³/s-person] |
| `per_area` | 0.0 | Outdoor air per floor area [m³/s-m²] |
| `oa_method` | `sum` | Combining method: `sum` or `maximum` |

#### Exhaust fan

Models air being removed from the zone (e.g., restroom exhaust, kitchen hood). The exhausted air is replaced by infiltration or transfer air.

| Field | Default | Description |
|-------|---------|-------------|
| `flow_rate` | (required) | Exhaust flow rate [m³/s] |
| `schedule` | always on | Schedule name for time-varying operation |

#### Solar distribution

Controls how transmitted solar radiation through windows is distributed to interior surfaces. If not specified, all transmitted solar goes to zone air (simplified model).

| Field | Default | Description |
|-------|---------|-------------|
| `floor_fraction` | 0.642 | Fraction of transmitted solar to floor [0-1] |
| `wall_fraction` | 0.191 | Fraction to walls [0-1] |
| `ceiling_fraction` | 0.167 | Fraction to ceiling/roof [0-1] |

### Surfaces

Define building surfaces — walls, roofs, floors, ceilings, and windows.

```yaml
surfaces:
  - name: East Office South Wall
    zone: East Office              # Zone this surface belongs to
    type: wall                     # wall, floor, roof, ceiling, or window
    construction: Exterior Wall    # Construction or window construction name
    area: 30.0                     # Gross area [m²]
    azimuth: 180.0                 # Degrees from north, clockwise (180 = south)
    tilt: 90.0                     # Degrees from horizontal (90 = vertical)
    boundary: outdoor              # outdoor, ground, adiabatic, or zone
    parent_surface: null           # For windows: name of parent wall
```

| Field | Default | Description |
|-------|---------|-------------|
| `azimuth` | 0.0 | Degrees from north, clockwise |
| `tilt` | 90.0 | 0=face-up (floor), 90=vertical (wall), 180=face-down (ceiling) |
| `boundary` | `outdoor` | Boundary condition |
| `parent_surface` | null | Required for windows; references the parent wall |

**Boundary conditions:**
- `outdoor` — exposed to weather (solar, wind, outdoor temperature)
- `ground` — in contact with ground (simplified ground temperature model)
- `adiabatic` — no heat transfer (perfectly insulated boundary)
- `zone: Other Zone Name` — interzone partition (heat transfer to adjacent zone)

**Windows:** Windows must reference a `parent_surface`. The engine automatically subtracts the window area from the parent wall's net area.

### Parametric Runs

Run the same model with different parameters automatically. Each parametric run re-executes the full simulation (sizing, weather loading, envelope, HVAC) with the specified overrides applied, producing separate output files per run.

#### Explicit Runs

Define named runs with specific overrides:

```yaml
parametrics:
  runs:
    - name: baseline
    - name: high_efficiency_fan
      overrides:
        "Supply Fan.impeller_efficiency": 0.85
    - name: larger_coil
      overrides:
        "Main Heating Coil.capacity": 75000.0
    - name: denver_2020_actual
      weather_file: "weather/Denver_2020_AMY.epw"
```

Each run can optionally override:
- **Component parameters** using `"Component Name.field_name": value`. The component is the object whose `name:` is `Component Name`, wherever it sits in the model: a zone, material, construction, schedule, people or lights entry, any air- or plant-loop component, a terminal, a water heater and so on. A top-level section such as `simulation` can be named the same way (`"simulation.timesteps_per_hour": 4`).
- **Weather file** using `weather_file: "path/to/file.epw"` — replaces the weather data for this run only.

#### Override Targets

Any numeric field of a named object can be overridden, including fields the model's YAML leaves at their default. The override edits the model before it is read, so the same checks apply as to the file itself:

- A misspelt field (`"Boiler-1.efficency"`) stops the run with the unknown-key error a misspelt key in the file gives.
- A component name that matches nothing is an error.
- A name shared by two objects (say a zone and a thermostat both called `Office`) picks the object that already writes the field; if that doesn't settle it, the run stops and lists the matches.
- A field that holds a list or a map, not a number, is an error.

`power_per_area` (lights, equipment) and `setpoint_temperature` (water heater) are accepted for `watts_per_area` and `setpoint`.

#### Sweeps

Instead of manually writing out every run, use sweeps to automatically generate runs by varying one or more parameters:

```yaml
parametrics:
  sweeps:
    - parameter: "Boiler-1.efficiency"
      values: [0.75, 0.80, 0.85, 0.90, 0.95]
    - parameter: "DX Coil.cop"
      range: { min: 3.0, max: 5.0, step: 0.5 }
```

Each sweep specifies either:
- `values:` — an explicit list of values to try
- `range:` — a `min`, `max`, and `step` that auto-generates the list

By default, sweeps are **zipped** together (element-wise pairing, all sweeps must have the same number of values). Set `cross_product: true` to generate every combination:

```yaml
parametrics:
  cross_product: true    # 5 × 5 = 25 runs
  sweeps:
    - parameter: "Boiler-1.efficiency"
      values: [0.75, 0.80, 0.85, 0.90, 0.95]
    - parameter: "DX Coil.cop"
      values: [3.0, 3.5, 4.0, 4.5, 5.0]
```

You can combine explicit runs and sweeps — explicit runs execute first, then sweep-generated runs:

```yaml
parametrics:
  runs:
    - name: baseline
    - name: premium_option
      overrides:
        "Boiler-1.efficiency": 0.98
  sweeps:
    - parameter: "Boiler-1.efficiency"
      range: { min: 0.80, max: 0.95, step: 0.05 }
```

#### Output

Each parametric run produces a separate results CSV: `{model_name}_{run_name}_results.csv`. The CLI logs progress as:

```
Parametric run 1/5: baseline
Parametric run 2/5: high_efficiency_fan
...
```

Models without a `parametrics:` section run exactly once, as before.

#### Disabling Parametrics Without Removing Them

To temporarily skip parametric runs without deleting the `parametrics:` section, set `run_parametrics: false` in the simulation settings:

```yaml
simulation:
  run_parametrics: false   # run the base model only, ignore parametrics
```

When omitted or set to `true`, parametric runs execute normally. This is useful for quick base-model checks during development, or for the Workbench to toggle between single and batch modes.

### Uncertainty Analysis

Mark any number in the model as uncertain where it is written, with a range around it. The number entered (`value`) stays the base assumption:

```yaml
simple_constructions:
  - name: Heavy Wall
    u_factor: !uncertain { value: 0.5, min: 0.35, max: 0.8 }

infiltration:
  - name: Office Infiltration
    zones: [Office]
    design_flow_rate: !uncertain { value: 0.03, min: 0.01, max: 0.08, distribution: triangular }

thermostats:
  - name: Office Thermostat
    zones: [Office]
    heating_setpoint: !uncertain { value: 21.0, min: 20.0, max: 22.0, name: Heating setpoint }

uncertainty:            # optional settings; command-line flags override them
  mode: lhs             # oat (default) | factorial | lhs
  samples: 200          # lhs: sample count, or `unlimited` to run until Ctrl-C
  seed: 42              # lhs: the same seed gives the same runs (default 1)
```

A plain run ignores the ranges: `openbse model.yaml` runs the base case, exactly as the same file with plain numbers would. The analysis has its own command:

```bash
openbse uncertainty model.yaml
```

```bash
openbse uncertainty model.yaml --mode lhs --samples 100 --seed 7
```

```bash
openbse uncertainty model.yaml --mode lhs --samples unlimited
```

The analysis compares annual results, so it needs an annual simulation: a model with `run_mode: design_loads` is refused. Parametric runs of such a model write one `<stem>_<run>_design_loads.json` each.

| Tag key | Meaning |
|---|---|
| `value` | Base value: what a plain run uses. Required. |
| `min`, `max` | The range the analysis tries. Required; `min < max` and `min ≤ value ≤ max`. |
| `distribution` | `uniform` (default) between min and max, or `triangular`, peaking at `value`. Used by `lhs`. |
| `name` | Column name in the results. Default: the nearest named object and the field, e.g. `Heavy Wall.u_factor` or `Wall.layers[1].thickness`. |
| `integer` | `true` rounds samples to whole numbers, for fields that only take whole numbers. Required on such a field (for example `simulation.timesteps_per_hour`): without it the analysis is refused before the first run. |

Any number can be uncertain, including numbers inside lists (a construction layer's `thickness`, a schedule value) and `autosize`-able fields given a number. A tag inside `parametrics:` or `uncertainty:` is an error, and so is a tag with a key it doesn't know: an analysis never silently drops an input.

#### Run Modes

Every mode starts with the base case as run 0.

| Mode | Runs | What it gives |
|---|---|---|
| `oat` (default) | 2n + 1 | One-at-a-time screening: each input at its min and at its max, the others at base. Inputs are ranked by swing, `y(max) − y(min)`. |
| `factorial` | 3ⁿ | Every combination of min, base and max. Inputs are ranked by main effect: the mean result at max minus the mean at min. Each added input triples the run count; `lhs` covers many inputs in fewer runs. |
| `lhs` | N + 1 | Latin hypercube sampling: each input's range is cut into N equal-probability bins and each bin is sampled once. Statistics describe the spread of results; inputs are ranked by Spearman rank correlation. |

`--samples unlimited` runs Latin hypercube blocks (`block_size`, default 20) until you press Ctrl-C. Ctrl-C stops any analysis after the current run; press it again to stop at once. Every finished run is kept either way.

| Setting / flag | Default | |
|---|---|---|
| `mode` / `--mode` | `oat` | `oat`, `factorial` or `lhs` |
| `samples` / `--samples` | 10 per input, at least 20 | `lhs` sample count, or `unlimited` |
| `seed` / `--seed` | 1 | `lhs` random seed |
| `max_runs` / `--max-runs` | none | optional upper limit for `factorial`; a larger design is refused before anything runs |
| `block_size` / `--block-size` | 20 | samples per block with `unlimited` |
| `hourly_csv` / `--hourly` | false | also write each run's hourly CSV |

`-w` and `-o` work as for a plain run. An analysis ignores the `parametrics:` section.

#### Results

Beside the results CSV path (`-o`), as for a plain run:

- **`<stem>_uncertainty_runs.csv`**: one row per run, with its sampled inputs, every annual end use and fuel total [kWh], and unmet heating, cooling and total hours. A row is added as each run finishes. A run that fails is recorded with `failed: <reason>` and the analysis goes on, unless runs keep failing: the analysis stops early, with a `Stop reason` in the summary, once its first 10 runs have all failed, or, in `lhs` mode, after 30 failures in a row.
- **`<stem>_uncertainty_summary.csv`**: the design (mode, seed, inputs and ranges, runs finished, status), then for each output that is non-zero in some run its base value, min, max, mean, standard deviation and 5th / 25th / 50th / 75th / 95th percentiles, then the input rankings for each output. It is rewritten after every run.
- **`<stem>_uncertainty/run_NNNN.csv`**: each run's hourly results, only with `hourly_csv: true` or `--hourly`.

For `lhs` the statistics are over the samples, and the base case is listed separately. For `oat` and `factorial` they describe the design points, which are not probabilities. The Engineering Reference (Simulation framework, Uncertainty and sensitivity analysis) gives the formulas and limitations.

#### In the Workbench

The **±** button beside any number in Model › Inputs marks it uncertain. **Run › Uncertainty** lists the uncertain inputs, sets the mode, and runs or stops the analysis; the run bar at the foot of every page shows its progress. **Results › Uncertainty** opens when the analysis finishes. It reads the two result files as runs finish and charts the output chosen in its **Output** menu:

- **Input ranking.** For `oat`, a tornado: each input's output at its min and at its max, about the base value. For `factorial`, the same chart with the mean over every run at the input's min and at its max (the main effect). For `lhs`, the Spearman rank correlation of each input with the output, from −1 to +1.
- **Histogram** and **cumulative distribution** of the output (`lhs` and `factorial`), with the base value and the 5th, 50th and 95th percentiles marked. The percentiles are computed as the engine computes them, so they match the summary. One-at-a-time runs are not a sample, so they have no distribution.
- **Input against output**: a scatter of any input against the output, with the base run marked.
- **Statistics**, and a **Runs** table with every run's inputs and the outputs that are non-zero in some run. Click a column to sort by it. A failed run is flagged, with its reason on hover, and left out of the charts.

A stopped or unfinished analysis is shown with the runs that finished.

![One-at-a-time tornado](images/uncertainty-tornado-oat.png)

![Latin hypercube histogram](images/uncertainty-histogram-lhs.png)

### Performance Curves

Top-level reusable performance curves that HVAC equipment can reference by name. Curves modify rated equipment performance as a function of operating conditions.

```yaml
performance_curves:
  - name: DX Cool Cap fT
    curve_type: biquadratic
    coefficients: [0.942587793, 0.009543347, 0.000683770, -0.011042676, 0.000005249, -0.000009720]
    min_x: 12.78
    max_x: 23.89
    min_y: 18.33
    max_y: 46.11

  - name: DX Cool EIR fT
    curve_type: biquadratic
    coefficients: [0.342414409, 0.034885008, -0.000623700, 0.004977216, 0.000437951, -0.000728028]
    min_x: 12.78
    max_x: 23.89
    min_y: 18.33
    max_y: 46.11
```

Cooling coils reference curves by name:

```yaml
- type: cooling_coil
  name: DX Cooling
  source: dx
  capacity: autosize
  cop: 3.5
  cap_ft_curve: DX Cool Cap fT     # Optional: capacity modifier curve
  eir_ft_curve: DX Cool EIR fT     # Optional: EIR modifier curve
```

| Curve Type | Form | Coefficients |
|------------|------|-------------|
| `biquadratic` | f(x,y) = c1 + c2·x + c3·x² + c4·y + c5·y² + c6·x·y | 6 |
| `quadratic` | f(x) = c1 + c2·x + c3·x² | 3 |
| `cubic` | f(x) = c1 + c2·x + c3·x² + c4·x³ | 4 |
| `linear` | f(x) = c1 + c2·x | 2 |

When curves are absent, the engine falls back to simplified linear derating.

---

## Output

### CSV Format

Simulation results are written to CSV with one row per timestep:

```
Month,Day,Hour,SubHour,Main Heating Coil:outlet_temp,Main Heating Coil:mass_flow,Supply Fan:outlet_temp,...
1,1,1,1,35.0000,1.2000,35.2100,...
1,1,2,1,35.0000,1.2000,35.2100,...
```

### Custom Output Files

Define CSV output files with selectable variables and reporting frequencies:

```yaml
outputs:
  - file: "zone_results.csv"
    frequency: hourly        # timestep | hourly | daily | monthly | run_period
    variables:
      - zone:temperature
      - zone:temperature@max             # hourly peak instead of hourly mean
      - zone:heating_rate
      - zone:gain_solar
      - zone:mean_radiant_temperature
      - zone:temperature:living_unit1    # specific zone only
  - file: "surface_results.csv"
    frequency: hourly
    variables:
      - surface:transmitted_solar:Window*  # glob filter
      - surface:cond_inside
  - file: "component_results.csv"
    frequency: timestep
    variables:
      - component:sensible_load
      - component:cop_operating
      - component:electric_power:Supply Fan  # specific component
      - component:plr
  - file: "energy_monthly.csv"
    frequency: monthly
    variables:
      - building:total_electric          # meters are summed → Wh
      - zone:unmet_heating@sum           # flag summed → unmet hours
```

### Variable Naming Scheme

Variables use the format `category:variable` or `category:variable:name_filter`.

- **`category:variable`** — returns data for all entities (all zones, all surfaces, all components)
- **`category:variable:ZoneName`** — returns data for the named entity only
- **`category:variable:Window*`** — glob filter; `*` matches any characters
- **`...@mean` / `@sum` / `@min` / `@max`** — override how the variable is reduced to the reporting frequency

### Aggregation

Each variable has its own default reduction when timesteps are combined into a reporting period:

- **Energy** — `zone:heating_energy`, `zone:cooling_energy`, and all `building:*` and `submeter:*` meters — is **summed**. Meters are integrated over time and reported in **Wh**.
- **Everything else** (temperatures, rates, flows, ratios) is **time-averaged**.

Append `@mean`, `@sum`, `@min` or `@max` to a variable to override the default. Summing a rate integrates it over time, so W becomes Wh, kg/s becomes kg, m³/s becomes m³ and 0/1 flags become hours. When the reduction differs from the default, the column header shows the suffix, for example `Zone 1:temperature@max [°C]`.

The legacy file-wide `aggregation:` key is deprecated. If present, it still applies to non-energy variables without a suffix, and a warning is logged.

### Available Output Variables

**Site variables:**
| Variable | Unit | Description |
|----------|------|-------------|
| `site:outdoor_temperature` | °C | Outdoor dry-bulb temperature |
| `site:wind_speed` | m/s | Wind speed |
| `site:direct_normal_radiation` | W/m² | Direct normal solar radiation |
| `site:diffuse_horizontal_radiation` | W/m² | Diffuse horizontal solar radiation |
| `site:relative_humidity` | % | Outdoor relative humidity |
| `site:sky_temperature` | °C | Sky temperature applied to exterior long-wave exchange |

**Zone state variables:**
| Variable | Unit | Description |
|----------|------|-------------|
| `zone:temperature` | °C | Zone air dry-bulb temperature |
| `zone:humidity_ratio` | kg/kg | Zone air humidity ratio |
| `zone:heating_rate` | W | Zone heating load (positive = needs heating) |
| `zone:cooling_rate` | W | Zone cooling load (positive = needs cooling) |
| `zone:heating_energy` | J | Zone heating energy (rate × dt) |
| `zone:cooling_energy` | J | Zone cooling energy (rate × dt) |
| `zone:infiltration_mass_flow` | kg/s | Infiltration air mass flow rate |
| `zone:nat_vent_flow` | m³/s | Natural ventilation volume flow |
| `zone:nat_vent_mass_flow` | kg/s | Natural ventilation mass flow |
| `zone:nat_vent_active` | - | Natural ventilation active flag (0/1) |
| `zone:internal_gains_convective` | W | Total convective internal gains |
| `zone:internal_gains_radiative` | W | Total radiative internal gains |
| `zone:supply_air_temperature` | °C | HVAC supply air temperature |
| `zone:supply_air_mass_flow` | kg/s | HVAC supply air mass flow |

**Zone gain breakdown variables** (all W, positive = heat into zone):
| Variable | Description |
|----------|-------------|
| `zone:gain_people_sensible` | Occupant sensible heat |
| `zone:gain_people_latent` | Occupant latent heat |
| `zone:gain_lighting` | Lighting heat to zone (conv + rad, excl. return air) |
| `zone:gain_equipment_sensible` | Equipment sensible heat (excl. lost fraction) |
| `zone:gain_equipment_latent` | Equipment latent heat |
| `zone:gain_infiltration_sensible` | Infiltration sensible: mdot × cp × (T_out - T_zone) |
| `zone:gain_infiltration_latent` | Infiltration latent: mdot × h_fg × (W_out - W_zone) |
| `zone:gain_ventilation_sensible` | Mechanical ventilation sensible |
| `zone:gain_ventilation_latent` | Mechanical ventilation latent |
| `zone:gain_natural_ventilation_sensible` | Natural ventilation sensible |
| `zone:gain_natural_ventilation_latent` | Natural ventilation latent |
| `zone:gain_solar` | Total solar gain through windows |
| `zone:gain_hvac_sensible` | HVAC supply air sensible |
| `zone:gain_hvac_latent` | HVAC supply air latent |

**Zone comfort variables:**
| Variable | Unit | Description |
|----------|------|-------------|
| `zone:mean_radiant_temperature` | °C | Long-wave, area-weighted MRT from interior surface temps |
| `zone:effective_mrt` | °C | Long-wave MRT + solar correction; the MRT used for PMV and operative temperature |
| `zone:operative_temperature` | °C | Average of air temp and effective MRT (valid for still air ≤ 0.2 m/s) |
| `zone:pmv` | – | Predicted Mean Vote, Fanger ISO 7730 / ASHRAE 55 (−3 cold … 0 neutral … +3 hot) |
| `zone:ppd` | % | Predicted Percentage Dissatisfied |
| `zone:solar_mrt_correction` | K | Direct-beam solar MRT increment (ASHRAE 55-2023 Annex C) |

Comfort inputs are set per zone via an optional `comfort:` block (`metabolic_rate` [met], `clothing` [clo], `air_velocity` [m/s], `solar_absorptivity` [–]); defaults are 1.2 met, 0.5 clo, 0.1 m/s, 0.67.

**Zone unmet hours (time-series):**
| Variable | Description |
|----------|-------------|
| `zone:unmet_heating` | 1 if zone temp < heating setpoint - 0.2°C, else 0 |
| `zone:unmet_cooling` | 1 if zone temp > cooling setpoint + 0.2°C, else 0 |

**Surface variables:**
| Variable | Unit | Description |
|----------|------|-------------|
| `surface:inside_temperature` | °C | Inside face temperature |
| `surface:outside_temperature` | °C | Outside face temperature |
| `surface:inside_convection_coefficient` | W/(m²·K) | Inside convection coefficient |
| `surface:incident_solar` | W/m² | Incident solar radiation |
| `surface:transmitted_solar` | W | Solar transmitted through window |
| `surface:cond_inside` | W | Conduction heat flux on inside face |
| `surface:convection_inside` | W | Convective heat flux from surface to zone |
| `surface:radiation_inside` | W | Net longwave radiation on inside face (positive = into surface) |
| `surface:inside_radiation_coefficient` | W/(m²·K) | Inside linearized radiation coefficient |

**Component variables** (use `component:variable` or `component:variable:ComponentName`):

All HVAC components expose:
| Variable | Unit | Description |
|----------|------|-------------|
| `component:electric_power` | W | Electric power consumption |
| `component:fuel_power` | W | Fuel power consumption |
| `component:thermal_output` | W | Heating (+) or cooling (-) delivered |
| `component:inlet_temperature` | °C | Inlet air/water temperature |
| `component:outlet_temperature` | °C | Outlet air/water temperature |
| `component:inlet_humidity_ratio` | kg/kg | Inlet air humidity ratio |
| `component:outlet_humidity_ratio` | kg/kg | Outlet air humidity ratio |
| `component:mass_flow` | kg/s | Mass flow rate |
| `component:inlet_enthalpy` | J/kg | Inlet enthalpy |
| `component:outlet_enthalpy` | J/kg | Outlet enthalpy |

Additional component-specific variables:
| Component | Variable | Unit | Description |
|-----------|----------|------|-------------|
| Coils | `component:sensible_load` | W | Sensible heating/cooling |
| Coils | `component:latent_load` | W | Latent cooling |
| Coils | `component:total_load` | W | Total heating/cooling |
| DX Coil | `component:cop_operating` | - | Operating COP |
| DX Coil | `component:plr` | - | Part load ratio |
| DX Coil | `component:rtf` | - | Runtime fraction |
| DX Coil | `component:cycling_loss` | W | Cycling degradation loss |
| Boiler/Chiller | `component:plr` | - | Part load ratio |
| Boiler/Chiller | `component:efficiency_operating` | - | Operating efficiency/COP |
| Boiler/Chiller | `component:water_inlet_temperature` | °C | Water inlet temp |
| Boiler/Chiller | `component:water_outlet_temperature` | °C | Water outlet temp |
| Boiler/Chiller | `component:water_mass_flow` | kg/s | Water mass flow |
| Fan | `component:pressure_rise` | Pa | Design pressure rise |
| Fan | `component:total_efficiency` | - | Total fan efficiency |
| Pump | `component:water_mass_flow` | kg/s | Water mass flow |
| Pump | `component:pressure_rise` | Pa | Design head |
| Duct | `component:conduction_loss` | W | Conduction heat loss |
| Duct | `component:leakage_loss` | W | Leakage loss |

**Building energy meters** (summed over each reporting period, Wh):
| Variable | Unit | Description |
|----------|------|-------------|
| `building:fan_electric` | Wh | All fan electric energy |
| `building:cooling_electric` | Wh | DX/chiller electric energy |
| `building:heating_electric` | Wh | Heating electric energy |
| `building:heating_gas` | Wh | Heating gas/fuel energy |
| `building:pump_electric` | Wh | Pump electric energy |
| `building:heat_rejection` | Wh | Cooling tower electric energy |
| `building:humidification` | Wh | Humidifier electric energy |
| `building:heat_recovery` | Wh | Heat recovery electric energy |
| `building:dhw_electric` | Wh | DHW electric energy |
| `building:dhw_gas` | Wh | DHW gas/fuel energy |
| `building:lighting` | Wh | Interior lighting energy |
| `building:ext_lighting` | Wh | Exterior lighting energy |
| `building:equipment` | Wh | Interior electric equipment energy (baseboards included) |
| `building:equipment_gas` | Wh | Interior natural gas equipment energy |
| `building:equipment_district_heating_water` | Wh | Interior district heating water equipment energy |
| `building:equipment_district_heating_steam` | Wh | Interior district heating steam equipment energy |
| `building:equipment_other_fuel` | Wh | Interior equipment energy on other fuels |
| `building:ext_equipment` | Wh | Exterior equipment energy |
| `building:total_electric` | Wh | Total electric energy |
| `building:total_gas` | Wh | Total natural gas energy |
| `building:total_district_heating_water` | Wh | Total district heating water energy |
| `building:total_district_heating_steam` | Wh | Total district heating steam energy |
| `building:total_other_fuel` | Wh | Total energy on other fuels (propane, fuel oil, coal, ...) |

### Submeters

Every energy-consuming component supports an optional `submeter` tag for organized energy reporting. When omitted, it defaults to `"General"`.

```yaml
lights:
  - name: Task Lighting
    zones: [Office]
    power: 500
    submeter: Task       # custom submeter label

  - name: Decorative Lighting
    zones: [Lobby]
    power: 200
    submeter: Decorative

equipment:
  - name: Kitchen Equipment
    zones: [Kitchen]
    power: 2000
    submeter: Kitchen

air_loops:
  - name: RTU-1
    equipment:
      - type: fan
        name: Supply Fan
        submeter: HVAC-Zone1    # tag fan to a submeter
```

**Submeter output variables** are energy meters (summed over each reporting period, Wh) and use the format `submeter:end_use` (all meters) or `submeter:end_use:MeterName` (specific meter):

| Variable | Description |
|----------|-------------|
| `submeter:lighting` | All submeter lighting energy [Wh] |
| `submeter:lighting:Decorative` | Lighting energy for the "Decorative" submeter [Wh] |
| `submeter:equipment:Kitchen` | Equipment energy for the "Kitchen" submeter [Wh] |
| `submeter:fan_electric:HVAC-Zone1` | Fan energy for the "HVAC-Zone1" submeter [Wh] |
| `submeter:total_electric` | Sum of all electric end uses (per submeter) [Wh] |
| `submeter:total_gas` | Sum of all natural gas end uses (per submeter) [Wh] |
| `submeter:total_district_heating_water` | Sum of district heating water end uses (per submeter) [Wh] |
| `submeter:total_district_heating_steam` | Sum of district heating steam end uses (per submeter) [Wh] |
| `submeter:total_other_fuel` | Sum of end uses on other fuels (per submeter) [Wh] |
| `submeter:total` | Sum of all end uses (per submeter) [Wh] |

End-use categories: `fan_electric`, `cooling_electric`, `heating_electric`, `heating_gas`, `pump_electric`, `heat_rejection`, `humidification`, `heat_recovery`, `dhw_electric`, `dhw_gas`, `lighting`, `ext_lighting`, `equipment` (electric), `equipment_<fuel>` (e.g. `equipment_natural_gas`, `equipment_district_heating_water`), `ext_equipment`.

When any non-"General" submeters exist, the summary report includes a **Submeter Breakdown** section showing monthly energy by submeter and end-use category.

Parametric runs produce one CSV per run: `{model_name}_{run_name}_results.csv` alongside the input file.

### Summary Report

OpenBSE can generate a standard text summary report with monthly energy breakdown, peak loads, energy end-use summary, and unmet hours analysis (similar to EnergyPlus HTML output). Enable it in the model:

```yaml
summary_report: true     # default: true
```

When enabled, the engine produces text and HTML reports with:
- Annual and monthly heating/cooling energy [kWh]
- Peak heating and cooling loads with timestamps and coincident conditions (outdoor temp, zone temp, wind speed)
- Per-zone peak loads summary with W/m² and coincident outdoor temperature
- Energy end-use breakdown (14 categories × 12 months)
- Unmet heating/cooling hours with ASHRAE 90.1 compliance check

Set `summary_report: false` to suppress report generation.

---

### Spatial Comfort Grid

The optional `comfort_grid` block lays occupant points across each zone's floor and gives every point its own mean radiant temperature (MRT) and direct-sun exposure. Results go to `<stem>_comfort.json`, which the Workbench shows in Results › Comfort.

> **Physics limit.** Zone air is well mixed: there is one air node per zone, so air temperature and humidity are the same at every point. All variation across the room comes from the radiant field (warm or cold glass and walls, from their view factors) and from direct sun on the occupant. The grid is **not** a CFD air-temperature field and does not show stratification, drafts or jets.

```yaml
comfort_grid:
  spacing: 0.5        # m between points
  wall_offset: 0.5    # m kept clear of the floor edge
  occupant: seated    # seated | standing | sphere
  # height: 0.6       # m; default 0.6 seated/sphere, 1.1 standing
  # zones: [Perimeter Office]   # default: every zone with full geometry
  pmv_limit: 0.5      # |PMV| at or below this counts as comfortable
```

| Field | Default | Description |
|-------|---------|-------------|
| `spacing` | 0.5 | Distance between grid points [m] |
| `wall_offset` | 0.5 | Minimum distance from points to the floor edge [m] |
| `occupant` | `seated` | `seated`/`standing`: ISO 7726 person with plane radiant temperatures averaged over facing direction. `sphere`: uniform solid angle, as a globe thermometer sees the room |
| `height` | 0.6 / 1.1 | Point height above the floor [m] |
| `zones` | all eligible | Zones to grid |
| `pmv_limit` | 0.5 | Comfort threshold for the annual statistics |

Occupant parameters (met, clo, air velocity, solar absorptivity) come from each zone's `comfort:` block.

**Which zones can be gridded.** Every surface of the zone needs `vertices`; a zone with any area-only surface is skipped (listed under `skipped_zones` in the output). Zones narrower than twice the wall offset have no room for points. Internal mass is not part of the occupant's view because it has no geometry. When a zone's surfaces do not close the room (missing walls, gaps), the uncovered part of each point's view is treated as the average of the surfaces it does see, and a warning reports the lowest coverage.

**What is computed.** View factors from each point to each surface polygon are computed once. Each hour the run averages surface temperatures, zone air temperature and humidity, and each window's transmitted beam irradiance over the hour's timesteps. For every occupied hour (people schedule above zero) and point:

- MRT = (Σ F·T⁴)^¼ over the zone's surfaces;
- direct sun: a ray from the point toward the sun at mid-hour is tested against the zone's windows; a hit adds the ASHRAE 55 SolarCal direct-beam MRT increment, using the beam actually transmitted by that window (angular transmittance, sunlit fraction and blinds included). External shading dims the whole sun patch instead of moving its edge;
- operative temperature and the PMV class against `pmv_limit`.

**Output.** `<stem>_comfort.json` holds the grid points, view factors, hourly surface temperatures, hourly window beam irradiance, the hourly sun direction, hourly zone air temperature, RH and occupancy, and per-point annual statistics: comfortable, cold, hot and sunlit occupied hours, and mean and maximum operative temperature. A viewer recomputes any hour's MRT from the view factors and surface temperatures, so the file does not store every point for every hour. For the DOE large office (178,000 points) a full year is about 45 MB, and the grid adds well under 1% to the run time.

**Workbench.** Results › Comfort opens `<stem>_comfort.json` for the loaded model:

- **Hour mode:** pick a metric (operative temperature, MRT, sun on the occupant as an MRT increase, PMV or PPD), a day and an hour, or press Play to step through the day.
- **Annual mode:** shows the per-point statistics over the run period: comfortable, too cold, too warm and in-sun hours as a share of occupied hours, and mean and maximum operative temperature. The status bar gives the **spatial comfort autonomy**, the share of floor area comfortable for at least a chosen share of occupied hours (80% by default).
- **3D or Plan:** Plan is a north-up floor plan; a north arrow follows the camera in 3D.
- **Zones:** show any subset of zones. Pick a whole floor (level) in one click, or tick zones individually; a filter box helps in large models.
- **Export PNG** saves the view with its title, legend, north arrow and the well-mixed-air note.

Colour scales are fixed per metric so colours mean the same thing at every hour. In hour mode the page recomputes the chosen hour from the file with the same formulas as the engine; over a year it reproduces the engine's per-point statistics to within the file's rounding.

See `examples/comfort_perimeter_office.yaml`.

## Diagnostics (`.err` file)

Every run writes a `.err` file beside its results. With `--output path/to/results.csv`, every output goes to that folder: the summary, sizing reports, `.err` file and `.solar` cache. Without `--output`, they go beside the model. The `.err` file starts with counts of severe errors and warnings.

**Input checks stop the run before it starts:**
- an unknown or misspelt key;
- a surface that names an undefined construction, or the wrong kind (a window naming an opaque construction);
- an `autosize` field that nothing sizes, for example when the model has no `design_days`;
- a malformed, non-consecutive or too-short weather file;
- a construction whose conduction transfer function can't be computed;
- an `ambient_zone` that names no zone.

**Energy and sanity checks run every timestep and are summarised at the end:**

| Check | Severity | What it means |
|-------|----------|---------------|
| Zone air heat balance | Severe | A zone's air heat flows don't add up |
| Plant loop closure | Severe | A plant loop delivers more than its demand, or has demand no equipment sees |
| Unphysical outputs | Severe | A component reports NaN, a negative capacity or part-load ratio, or a COP ≤ 0 |
| Surface temperature held | Severe | A surface temperature passed ±200 °C and was held; the model is usually unstable |
| HVAC to zone delivery | Warning | The heat the coils supply differs from what the zones receive |
| Air-component enthalpy | Warning | An air-side component's energy doesn't match its air enthalpy change |
| Unmet plant demand | Warning | Plant equipment couldn't meet its load |
| HVAC non-convergence | Warning | The HVAC iteration hit its limit; the message counts how many timesteps it happened in |

A severe error means the results shouldn't be trusted. Each message names the zone, loop, surface or component, gives the size of the problem, and says when it first happened.

---

## Autosizing

Fans, coils and plant equipment support automatic sizing with the `autosize` keyword. When a capacity or flow rate is set to `autosize`, the engine calculates the value from the model's `design_days`.

Sizing runs only from design days. If a model uses `autosize` without them, or uses it on a field nothing sizes, the run stops with an error that names the component and field. The exception is a DHW circulation pump's `design_flow_rate`, which sizes from the draw rates without design days. Boilers, chillers, pumps, cooling towers and heat exchangers on a plant loop are sized from the loop's design-day coil peaks.

Supported autosize fields:

| Component | Field | Description |
|-----------|-------|-------------|
| Fan | `design_flow_rate: autosize` | Size from design day peak airflow |
| Heating Coil | `capacity: autosize` | Size from design day heating load |
| Cooling Coil | `capacity: autosize` | Size from design day cooling load |
| Cooling Coil | `rated_airflow: autosize` | Size from design day peak airflow |
| Boiler | `capacity: autosize` | Size from design day heating load |
| Boiler | `design_water_flow_rate: autosize` | Size from capacity and delta-T |
| Chiller | `capacity: autosize` | Size from design day cooling load |

Example:

```yaml
equipment:
  - type: fan
    name: Supply Fan
    source: constant_volume
    design_flow_rate: autosize
  - type: cooling_coil
    name: DX Coil
    source: dx
    capacity: autosize
    rated_airflow: autosize
  - type: heating_coil
    name: Gas Furnace
    source: gas
    capacity: autosize
    efficiency: 0.80
```

---

## Units Reference

All inputs and outputs use SI units:

| Quantity | Unit |
|----------|------|
| Temperature | °C |
| Pressure | Pa |
| Volume flow rate | m³/s |
| Mass flow rate | kg/s |
| Power / Energy rate | W |
| Thermal conductivity | W/(m·K) |
| Specific heat | J/(kg·K) |
| Density | kg/m³ |
| Thickness / Length | m |
| Area | m² |
| Volume | m³ |
| R-value | m²·K/W |
| U-factor | W/(m²·K) |
| Solar radiation | W/m² |
| Humidity ratio | kg_water/kg_dry_air |
| Relative humidity | 0.0–1.0 (fraction) |
| Wind speed | m/s |
| Angles | degrees |
| Time | seconds (internal), hours (weather) |

---

## Example Models

Example models in the `examples/` directory demonstrate different system types and complexity levels:

| File | Description |
|------|-------------|
| [`simple_heating.yaml`](../../examples/simple_heating.yaml) | Basic air loop with heating coil and constant-volume fan serving 3 zones. Includes full building envelope, materials, constructions, windows, infiltration, and internal gains. |
| [`retail_rtu.yaml`](../../examples/retail_rtu.yaml) | Retail rooftop unit (PSZ-AC) with both heating and cooling coils. Demonstrates a typical packaged single-zone system with economizer controls. |
| [`doas_fancoil.yaml`](../../examples/doas_fancoil.yaml) | Dedicated outdoor air system paired with fan coil units. DOAS auto-detected via `minimum_damper_position: 1.0`. FCU loops use `system_type: fcu`. |
| [`vav_reheat.yaml`](../../examples/vav_reheat.yaml) | Variable air volume system with central cooling and zone-level reheat. Auto-detected from VAV fan (`source: vav`) with `min_vav_fraction` control. |
| [`residential_unitary.yaml`](../../examples/residential_unitary.yaml) | Residential unitary system (furnace + DX cooling). Demonstrates gas heating coils and residential-scale equipment sizing. |
| [`doe_retail_standalone.yaml`](../../examples/doe_retail_standalone.yaml) | The DOE 90.1-2019 Retail Standalone prototype (Denver), transcribed from the E+ IDF by `prototype_tests/retail_standalone/retail_from_idf.py`: two-speed packaged units with night cycle, thermostat setpoint schedules, F-factor floors, a gas unit heater, a stand-alone water heater and exterior lights. Comparison with E+ in `prototype_tests/retail_standalone/COMPARISON_NOTES.md`. |
| [`multi_year_parametric.yaml`](../../examples/multi_year_parametric.yaml) | Multi-year parametric runs with weather file and parameter overrides. |
| [`parametric_sweep.yaml`](../../examples/parametric_sweep.yaml) | Parametric sweep analysis — explicit runs with overrides plus auto-generated sweep runs. |
| [`uncertainty_analysis.yaml`](../../examples/uncertainty_analysis.yaml) | Uncertainty and sensitivity analysis: six `!uncertain` inputs (envelope, infiltration, setpoint, fan, lighting) and an `uncertainty:` block. Run with `openbse uncertainty`. |
| [`1zone_uncontrolled.yaml`](../../examples/1zone_uncontrolled.yaml) | Single-zone free-floating model — no HVAC, just building envelope. |
| [`comfort_perimeter_office.yaml`](../../examples/comfort_perimeter_office.yaml) | Corner perimeter office with south and west glazing and a `comfort_grid` block: per-point MRT, sun patches and annual comfort statistics for the Workbench's Results › Comfort page. |

---

## Future Improvements

The following features are planned for future releases:

### Design Day Climate Database

Auto-populate design day conditions from ASHRAE Climatic Design Conditions by location name or weather station ID, rather than requiring manual entry of design temperatures, humidity, and pressure. Example of the envisioned syntax:

```yaml
design_days:
  - location: Boulder, CO
    heating: 99.6%     # Auto-lookup heating design conditions
    cooling: 0.4%      # Auto-lookup cooling design conditions
```

### YAML Includes

An `include:` directive for reusable material, schedule, and construction libraries. This would allow standard libraries to be maintained independently and shared across projects:

```yaml
includes:
  - standards/ashrae_90.1_2019_constructions.yaml
  - standards/doe_prototype_schedules.yaml
  - project/common_materials.yaml
```

Included files would be merged into the main model before parsing, with local definitions taking precedence over included ones for name conflicts.
