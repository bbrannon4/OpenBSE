//! YAML input parser for OpenBSE models.
//!
//! The user writes a YAML file describing the building and HVAC system.
//! The engine parses it and builds the simulation graph automatically.
//! No nodes, branches, branch lists, or connector lists — just components
//! and what connects to what.

use openbse_components::boiler::Boiler;
use openbse_components::chiller::{AirCooledChiller, ChillerHeatRecovery, ChillerModel};
use openbse_components::chiller_a205::ChillerA205;
use openbse_components::chw_cooling_coil::CoolingCoilCHW;
use openbse_components::cooling_coil::CoolingCoilDX;
use openbse_components::fan::{Fan, FanType};
use openbse_components::heat_pump_coil::HeatPumpHeatingCoil;
use openbse_components::heat_recovery::HeatRecovery;
use openbse_components::heating_coil::{HeatingCoil, HotWaterRating, PartLoadFuelCurve};
use openbse_components::pfp_box::PFPBox;
use openbse_components::vav_box::{ReheatType, VAVBox};
use openbse_controls::setpoint::{PlantLoopSetpoint, SetpointController};
use openbse_controls::thermostat::{ZoneGroup, ZoneThermostat};
use openbse_controls::Controller;
use openbse_core::graph::SimulationGraph;
use openbse_core::ports::ComponentKind;
use openbse_core::simulation::SimulationConfig;
use openbse_core::types::AutosizeValue;
use serde::{Deserialize, Serialize};
use std::path::Path;

// Re-export SolarDistributionMethod from the envelope crate.
pub use openbse_envelope::SolarDistributionMethod;

/// Top-level model definition.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInput {
    /// Simulation settings
    pub simulation: SimulationSettings,
    /// Weather file paths (supports multiple for multi-year runs).
    /// Optional for `run_mode: design_loads` when `site` is given.
    #[serde(default)]
    pub weather_files: Vec<String>,
    /// Site location — overrides the weather file header. Required for
    /// `run_mode: design_loads` when no weather file is supplied.
    #[serde(default)]
    pub site: Option<crate::loads::SiteInput>,
    /// ASHRAE design-condition loads (used when `simulation.run_mode: design_loads`).
    #[serde(default)]
    pub design_loads: Option<crate::loads::DesignLoadsInput>,
    /// Design days for autosizing
    #[serde(default)]
    pub design_days: Vec<DesignDayInput>,
    /// Air loop definitions
    #[serde(default)]
    pub air_loops: Vec<AirLoopInput>,
    /// Plant loop definitions
    #[serde(default)]
    pub plant_loops: Vec<PlantLoopInput>,
    /// Zone groups — named lists of zones for referencing in thermostats and loads
    #[serde(default)]
    pub zone_groups: Vec<ZoneGroupInput>,
    /// Thermostat definitions — setpoints assignable to zones or zone groups
    #[serde(default)]
    pub thermostats: Vec<openbse_envelope::ThermostatInput>,
    /// Controls definitions
    #[serde(default)]
    pub controls: Vec<ControlInput>,
    /// Parametric run definitions
    #[serde(default)]
    pub parametrics: Option<ParametricInput>,
    /// Uncertainty analysis settings for `openbse uncertainty`. The inputs
    /// themselves are marked `!uncertain` where they are written.
    #[serde(default)]
    pub uncertainty: Option<crate::uncertainty::UncertaintySettings>,
    /// Reusable performance curves for equipment
    #[serde(default)]
    pub performance_curves: Vec<openbse_components::performance_curve::PerformanceCurve>,

    // ─── Schedules ───────────────────────────────────────────────────────────
    /// Named schedule definitions for time-varying inputs
    #[serde(default)]
    pub schedules: Vec<openbse_envelope::ScheduleInput>,

    // ─── Envelope (Phase 2) ──────────────────────────────────────────────────
    /// Material definitions
    #[serde(default)]
    pub materials: Vec<openbse_envelope::Material>,
    /// Opaque construction definitions (layers: outside to inside)
    #[serde(default)]
    pub constructions: Vec<openbse_envelope::Construction>,
    /// Glass layer definitions for layer-by-layer window constructions
    #[serde(default)]
    pub glazing_materials: Vec<openbse_envelope::GlazingMaterial>,
    /// Window construction definitions: simple glazing (U-factor and SHGC)
    /// or glass layers and gas gaps
    #[serde(default)]
    pub window_constructions: Vec<openbse_envelope::WindowConstruction>,
    /// Simple construction definitions (U-factor + thermal capacity based)
    #[serde(default)]
    pub simple_constructions: Vec<openbse_envelope::SimpleConstruction>,
    /// F-factor ground floor construction definitions.
    ///
    /// Models ground-contact floor heat loss using perimeter-based F-factor method:
    ///     Q = F × P × (T_zone - T_ground)
    /// Matches EnergyPlus `Construction:FfactorGroundFloor`.
    /// Surfaces using these constructions must specify `exposed_perimeter`.
    #[serde(default)]
    pub f_factor_constructions: Vec<openbse_envelope::FFactorConstruction>,
    /// Zone definitions (envelope thermal zones)
    #[serde(default)]
    pub zones: Vec<openbse_envelope::ZoneInput>,
    /// Surface definitions (walls, floors, roofs, windows)
    #[serde(default)]
    pub surfaces: Vec<openbse_envelope::SurfaceInput>,
    /// External shading surface definitions (overhangs, fins, neighboring buildings, etc.)
    /// These surfaces only cast shadows — they have no thermal mass.
    #[serde(default)]
    pub shading_surfaces: Vec<openbse_envelope::ShadingSurfaceInput>,

    // ─── Top-Level Zone Loads ────────────────────────────────────────────────
    // These objects define loads assignable to one or more zones by name.
    // They replace the old approach of embedding loads inside each zone.
    /// People definitions (assignable to zones)
    #[serde(default)]
    pub people: Vec<openbse_envelope::PeopleInput>,
    /// Lights definitions (assignable to zones)
    #[serde(default)]
    pub lights: Vec<openbse_envelope::LightsInput>,
    /// Daylighting controls that dim a zone's lights (E+
    /// `Daylighting:Controls`, split-flux method)
    #[serde(default)]
    pub daylighting_controls: Vec<openbse_envelope::DaylightingControlInput>,
    /// Equipment gain definitions (assignable to zones), of any fuel
    #[serde(default)]
    pub equipment: Vec<openbse_envelope::EquipmentGainInput>,
    /// Outdoor-temperature-controlled baseboard heat (assignable to zones)
    #[serde(default)]
    pub outdoor_controlled_baseboards: Vec<openbse_envelope::OutdoorControlledBaseboardInput>,
    /// Infiltration definitions (assignable to zones)
    #[serde(default)]
    pub infiltration: Vec<openbse_envelope::InfiltrationTopLevel>,
    /// Ventilation definitions (assignable to zones)
    #[serde(default)]
    pub ventilation: Vec<openbse_envelope::VentilationTopLevel>,
    /// Exhaust fan definitions (assignable to zones)
    #[serde(default)]
    pub exhaust_fans: Vec<openbse_envelope::ExhaustFanTopLevel>,
    /// Outdoor air definitions (assignable to zones)
    #[serde(default)]
    pub outdoor_air: Vec<openbse_envelope::OutdoorAirTopLevel>,
    /// Ideal loads definitions (assignable to zones)
    #[serde(default)]
    pub ideal_loads: Vec<openbse_envelope::IdealLoadsTopLevel>,

    // ─── Domestic Hot Water ──────────────────────────────────────────────────
    /// Domestic hot water system definitions
    #[serde(default)]
    pub dhw_systems: Vec<DhwSystemInput>,

    // ─── VRF Systems ────────────────────────────────────────────────────────
    /// VRF systems (outdoor unit + per-zone indoor units)
    #[serde(default)]
    pub vrf_systems: Vec<VrfSystemInput>,

    // ─── Radiant Panels ─────────────────────────────────────────────────────
    /// Zone-level radiant panel definitions (fin-tube radiators, chilled ceilings, electric)
    #[serde(default)]
    pub radiant_panels: Vec<RadiantPanelInput>,

    // ─── Exterior Equipment ─────────────────────────────────────────────────
    /// Exterior equipment (facility-level loads not in any zone)
    #[serde(default)]
    pub exterior_equipment: Vec<ExteriorEquipmentInput>,

    // ─── IT Equipment ───────────────────────────────────────────────────────
    /// IT server loads — tracked separately from general equipment for ASHRAE 90.4
    /// PUE/MLC/ELC reporting.  Processed identically to `equipment` in the zone
    /// heat balance but routed to the `ItEquipment` ComponentKind end-use category.
    /// If `submeter` is omitted, auto-assigned to "datacenter".
    #[serde(default)]
    pub equipment_it: Vec<openbse_envelope::EquipmentGainInput>,

    // ─── Electrical Distribution ─────────────────────────────────────────────
    /// UPS and transformer losses for ASHRAE 90.4 ELC calculation.
    #[serde(default)]
    pub electrical_distribution: Option<ElecDistributionInput>,

    // ─── Site ────────────────────────────────────────────────────────────────
    /// ASHRAE climate zone string (e.g. "5A") — used for 90.4 PUE/MLC/ELC
    /// compliance limits in the summary report. Optional; limits show "Unknown"
    /// if omitted but computations still run.
    #[serde(default)]
    pub climate_zone: Option<String>,

    // ─── Code / standard ────────────────────────────────────────────────────
    /// Fill lighting and constructions from a code or standard's tables at
    /// load (see [`crate::standards`]). Explicit inputs always win.
    #[serde(default)]
    pub standard: Option<crate::standards::StandardSelection>,

    // ─── Outputs ────────────────────────────────────────────────────────────
    /// Custom output file definitions
    #[serde(default)]
    pub outputs: Vec<crate::output::OutputFileConfig>,
    /// Whether to generate the standard summary report (default: true)
    #[serde(default = "default_summary_report")]
    pub summary_report: bool,
    /// Spatial thermal comfort grid (opt-in). Writes `<stem>_comfort.json`.
    #[serde(default)]
    pub comfort_grid: Option<ComfortGridInput>,
}

fn default_summary_report() -> bool {
    true
}

/// Spatial thermal comfort grid settings (#136).
///
/// Occupant points are laid on each zone's floor and given their own mean
/// radiant temperature and direct-sun exposure. Zone air is well mixed, so
/// air temperature and humidity are uniform within a zone; the grid shows
/// radiant and solar variation only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComfortGridInput {
    /// Distance between grid points [m].
    #[serde(default = "default_comfort_spacing")]
    pub spacing: f64,
    /// Minimum distance from points to the floor edge [m].
    #[serde(default = "default_comfort_wall_offset")]
    pub wall_offset: f64,
    /// Point height above the floor [m]. Defaults to 0.6 seated or sphere,
    /// 1.1 standing.
    #[serde(default)]
    pub height: Option<f64>,
    /// How points weight the surfaces they see: `seated`, `standing` or
    /// `sphere`.
    #[serde(default)]
    pub occupant: openbse_envelope::comfort_grid::OccupantModel,
    /// Zones to grid. Empty means every zone whose surfaces all have vertices.
    #[serde(default)]
    pub zones: Vec<String>,
    /// |PMV| at or below this counts as comfortable.
    #[serde(default = "default_comfort_pmv_limit")]
    pub pmv_limit: f64,
}

fn default_comfort_spacing() -> f64 {
    0.5
}

fn default_comfort_wall_offset() -> f64 {
    0.5
}

fn default_comfort_pmv_limit() -> f64 {
    0.5
}

fn default_submeter() -> String {
    "General".to_string()
}

/// A daylight-saving period: E+ date strings (`2nd Sunday in March`,
/// `Last Sunday in October`, `3/10`, `March 10`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaylightSavingInput {
    pub start: String,
    pub end: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationSettings {
    #[serde(default = "default_timesteps_per_hour")]
    pub timesteps_per_hour: u32,
    #[serde(default = "default_start_month")]
    pub start_month: u32,
    #[serde(default = "default_start_day")]
    pub start_day: u32,
    #[serde(default = "default_end_month")]
    pub end_month: u32,
    #[serde(default = "default_end_day")]
    pub end_day: u32,
    /// Solar shading calculation method.
    ///
    /// - `basic` (default): No geometric shadow calculations. All surfaces
    ///   receive full unobstructed solar radiation.
    /// - `detailed`: Full Sutherland-Hodgman polygon clipping. Computes sunlit
    ///   fractions per surface per timestep using explicit shading surfaces,
    ///   window overhangs/fins, and building self-shading.
    #[serde(default)]
    pub shading_calculation: openbse_envelope::ShadingCalculation,
    /// Site terrain classification for wind profile calculations.
    ///
    /// Determines how wind speed varies with height above ground, affecting
    /// exterior convection coefficients.
    ///
    /// - `suburbs` (default): Residential areas, light suburban development.
    /// - `country`: Open terrain, flat unobstructed areas (ASHRAE 140).
    /// - `city`: Urban areas with tall buildings.
    /// - `ocean`: Unobstructed ocean or large lake exposure.
    #[serde(default)]
    pub terrain: openbse_envelope::convection::Terrain,

    /// Outside face convection model, E+ `SurfaceConvectionAlgorithm:Outside`.
    ///
    /// - `doe2` (default, as E+): TARP natural convection combined with
    ///   MoWiTT forced convection, scaled by roughness.
    /// - `tarp`: TARP natural convection plus Sparrow's finite-plate forced
    ///   convection, which falls with the size of the face.
    #[serde(default)]
    pub outside_convection_algorithm: openbse_envelope::convection::OutsideConvectionAlgorithm,

    /// Controls how infiltration interacts with exhaust fans and HVAC airflows.
    ///
    /// - `basic` (default): Fixed infiltration rate, independent of exhaust/HVAC.
    ///   Matches E+ ZoneInfiltration:DesignFlowRate (no AirflowNetwork).
    /// - `ashrae_combined`: Q_combined = sqrt(Q_infil² + Q_unbalanced_exhaust²).
    ///   More physically correct but differs from E+ without AFN.
    #[serde(default)]
    pub infiltration_interaction: openbse_envelope::InfiltrationInteraction,

    /// Ground surface temperatures [°C] for surfaces with `boundary: ground`.
    ///
    /// Either 12 monthly values, January through December (matches EnergyPlus
    /// `Site:GroundTemperature:BuildingSurface`), or `weather_file` to use the
    /// shallowest monthly ground temperature profile in the EPW header.
    /// Default: 18°C all months (E+ default when no BuildingSurface object is
    /// present).
    ///
    /// ```yaml
    /// ground_surface_temperatures: [18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18]
    /// ground_surface_temperatures: weather_file
    /// ```
    #[serde(default = "default_ground_surface_temps")]
    pub ground_surface_temperatures: GroundSurfaceTemperatures,

    /// Evaluate the HVAC mode predictor with the CURRENT timestep's gains and
    /// weather (default true, as E+'s `calcPredictedSystemLoad` does).
    ///
    /// The air-loop control decides heating / cooling / deadband from the
    /// free-floating zone temperature. It is refreshed once per timestep, after
    /// the first HVAC iteration has re-solved the envelope with current
    /// conditions, and then held for the remaining iterations. Set false to use
    /// the previous timestep's prediction throughout: when a load switches on
    /// in an idle lightweight zone, the system then sits out one timestep and
    /// the zone overshoots before being pulled back.
    #[serde(default = "default_current_timestep_predictor")]
    pub current_timestep_predictor: bool,

    /// Heating sizing factor applied to zone design loads and airflows.
    ///
    /// Applied as EnergyPlus `Sizing:Parameters` → `Heating Sizing Factor`.
    /// A value of 1.25 means 25% safety margin.  Default: 1.25, the ASHRAE
    /// 90.1 Appendix G ratio; the EnergyPlus default is 1.0.
    #[serde(default = "default_heating_sizing_factor")]
    pub heating_sizing_factor: f64,

    /// Cooling sizing factor applied to zone design loads and airflows.
    ///
    /// Applied as EnergyPlus `Sizing:Parameters` → `Cooling Sizing Factor`.
    /// A value of 1.15 means 15% safety margin.  Default: 1.15, the ASHRAE
    /// 90.1 Appendix G ratio; the EnergyPlus default is 1.0.
    #[serde(default = "default_cooling_sizing_factor")]
    pub cooling_sizing_factor: f64,

    /// How far below its heating setpoint a conditioned zone must be to count
    /// as unmet [K] (E+ `OutputControl:ReportingTolerances` Tolerance for Time
    /// Heating Setpoint Not Met; default 0.2, E+'s default).
    #[serde(default = "default_unmet_tolerance")]
    pub unmet_heating_tolerance: f64,

    /// How far above its cooling setpoint a conditioned zone must be to count
    /// as unmet [K] (E+ `OutputControl:ReportingTolerances` Tolerance for Time
    /// Cooling Setpoint Not Met; default 0.2, E+'s default).
    #[serde(default = "default_unmet_tolerance")]
    pub unmet_cooling_tolerance: f64,

    /// Solar distribution method for interior beam solar radiation.
    ///
    /// Matches EnergyPlus `Building` → `Solar Distribution` field.
    ///
    /// - `full_exterior` (default): All beam solar is assumed to fall on
    ///   the floor, where it is absorbed and slowly released from the
    ///   thermal mass.  Matches E+ "FullExterior" behavior.
    /// - `full_interior_and_exterior`: Beam solar is geometrically projected
    ///   through windows onto interior surfaces (walls, floor, ceiling) using
    ///   ray-tracing.  More physically accurate but requires convex zones
    ///   with complete vertex data.  Matches E+ "FullInteriorAndExterior".
    #[serde(default)]
    pub solar_distribution: SolarDistributionMethod,

    /// Multizone pressure network airflow configuration.
    ///
    /// When `enabled: true`, auto-generates a pressure network from building
    /// geometry and solves for pressure-driven infiltration using Newton-Raphson.
    /// Replaces the Design Flow Rate infiltration model.
    ///
    /// ```yaml
    /// simulation:
    ///   airflow_network:
    ///     enabled: true
    /// ```
    #[serde(default)]
    pub airflow_network: Option<openbse_envelope::AirflowNetworkConfig>,

    /// Fan heat temperature rise for sizing [°C].
    ///
    /// Added to the cooling design supply air temperature when computing
    /// zone cooling airflows.  Accounts for the supply fan adding heat
    /// to the airstream: ΔT_fan = ΔP / (η × ρ × Cp).
    ///
    /// Default 0.0 (no correction).  For VAV office systems with
    /// ΔP ≈ 1337 Pa and η ≈ 0.614, set to ~2.2.
    ///
    /// ```yaml
    /// simulation:
    ///   sizing_fan_delta_t: 2.2
    /// ```
    #[serde(default)]
    pub sizing_fan_delta_t: f64,

    /// Generate a cooling design day for each other month from the warmest
    /// given one, so a low-sun shoulder-season peak is caught (default true).
    /// `false` sizes on the given design days only, as EnergyPlus does.
    #[serde(default = "default_auto_cooling_design_days")]
    pub auto_cooling_design_days: bool,

    /// Timesteps over which design-day zone loads are averaged before their
    /// peak is taken (E+ `Sizing:Parameters` Timesteps in Averaging Window).
    /// Default: one hour of timesteps, as E+, which keeps a setpoint step
    /// (morning warm-up or pull-down) from sizing on a one-timestep spike.
    /// Read through [`SimulationSettings::averaging_window`].
    #[serde(default)]
    pub sizing_averaging_window: Option<u32>,

    /// Holiday dates.  On these days every schedule uses its `holiday`
    /// profile (falling back to `sunday` → `weekend` → `weekday`).
    ///
    /// Matches EnergyPlus `RunPeriodControl:SpecialDays` with type `Holiday`.
    ///
    /// ```yaml
    /// simulation:
    ///   holidays:
    ///     - {month: 1, day: 1}       # New Year's Day
    ///     - {month: 7, day: 4}       # Independence Day
    ///     - {month: 12, day: 25}     # Christmas
    /// ```
    #[serde(default)]
    pub holidays: Vec<HolidayDate>,

    /// Daylight-saving period (E+ `RunPeriodControl:DaylightSavingTime`):
    /// on every day from `start` to `end`, both inclusive, schedules are read
    /// one clock hour later. Absent: no daylight saving. Design days are
    /// never shifted.
    ///
    /// ```yaml
    /// daylight_saving_time: {start: 2nd Sunday in March, end: 1st Sunday in November}
    /// ```
    #[serde(default)]
    pub daylight_saving_time: Option<DaylightSavingInput>,

    /// Whether to execute parametric runs defined in the `parametrics:` section.
    ///
    /// - `true` (default): If `parametrics:` has runs or sweeps, execute them all.
    /// - `false`: Ignore the `parametrics:` section entirely and run the base model once.
    ///
    /// This is useful for quick base-model checks without deleting the parametric
    /// definitions, or for the Workbench to toggle between single and batch runs.
    ///
    /// ```yaml
    /// simulation:
    ///   run_parametrics: false   # skip parametrics, just run the base model
    /// ```
    #[serde(default = "default_run_parametrics")]
    pub run_parametrics: bool,

    /// What the run computes.
    ///
    /// - `annual` (default): full annual (run-period) simulation.
    /// - `design_loads`: ASHRAE design-condition heating and cooling loads
    ///   only (see the top-level `design_loads:` section). No weather file
    ///   is needed when `site:` is given.
    #[serde(default)]
    pub run_mode: RunMode,
}

/// Simulation run mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    #[default]
    Annual,
    DesignLoads,
}

fn default_run_parametrics() -> bool {
    true
}

fn default_auto_cooling_design_days() -> bool {
    true
}

/// A fixed-date holiday.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HolidayDate {
    pub month: u32,
    pub day: u32,
}

/// Ground surface temperatures: explicit monthly values or a named source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GroundSurfaceTemperatures {
    Monthly(Vec<f64>),
    Source(GroundSurfaceTempSource),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroundSurfaceTempSource {
    /// Shallowest monthly profile from the EPW `GROUND TEMPERATURES` header.
    WeatherFile,
}

fn default_ground_surface_temps() -> GroundSurfaceTemperatures {
    GroundSurfaceTemperatures::Monthly(vec![18.0; 12])
}
fn default_current_timestep_predictor() -> bool {
    true
}

fn default_heating_sizing_factor() -> f64 {
    1.25
}
fn default_cooling_sizing_factor() -> f64 {
    1.15
}
fn default_unmet_tolerance() -> f64 {
    0.2
}
fn default_timesteps_per_hour() -> u32 {
    1
}
fn default_start_month() -> u32 {
    1
}
fn default_start_day() -> u32 {
    1
}
fn default_end_month() -> u32 {
    12
}
fn default_end_day() -> u32 {
    31
}

impl SimulationSettings {
    /// The sizing averaging window [timesteps]: the input, or one hour.
    pub fn averaging_window(&self) -> u32 {
        self.sizing_averaging_window
            .unwrap_or(self.timesteps_per_hour)
    }

    pub fn to_config(&self) -> SimulationConfig {
        SimulationConfig {
            timesteps_per_hour: self.timesteps_per_hour,
            start_month: self.start_month,
            start_day: self.start_day,
            end_month: self.end_month,
            end_day: self.end_day,
        }
    }
}

/// Air loop system type — controls how the loop is simulated.
///
/// - `psz_ac`  (default): Packaged single-zone AC. One thermostat in the served zone
///             drives heating/cooling mode. Return air is mixed with outdoor air.
///             Suitable for residential unitary, rooftop units, etc.
/// - `doas`:   Dedicated outdoor air system. Handles 100% outdoor air only,
///             pre-conditions ventilation to a fixed supply temperature.
///             Does NOT modulate based on zone temperature — always runs.
/// - `fcu`:    Fan coil unit (recirculating). Per-zone thermostat. Recirculates
///             zone air (no OA mixing). Independent of DOAS ventilation.
/// - `vav`:    Variable air volume AHU. Central cold-deck at fixed cooling setpoint.
///             Per-zone airflow modulation via VAV boxes. Zone reheat coils
///             (if present in the zone terminal) fire when zone needs heat.
/// Air loop system type — determines airflow control behavior, OA handling,
/// and zone connection topology.
///
/// - `psz_ac` / `packaged_single_zone`: Single-zone packaged AC/RTU — one thermostat drives mode
/// - `vav` / `variable_air_volume`: Central VAV AHU — per-zone airflow modulation via VAV boxes
/// - `doas` / `dedicated_outdoor_air`: 100% outdoor air system — fixed supply temp, no zone recirculation
/// - `ptac` / `packaged_terminal`: Packaged terminal AC — one unit per zone
/// - `pthp` / `packaged_terminal_heat_pump`: Packaged terminal heat pump — HP heating + DX cooling, ON/OFF cycling
/// - `fcu` / `fan_coil_unit`: Per-zone recirculating fan coil (no OA mixing)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum AirLoopSystemType {
    #[serde(alias = "packaged_single_zone")]
    #[default]
    PszAc,
    #[serde(alias = "dedicated_outdoor_air")]
    Doas,
    #[serde(alias = "fan_coil_unit")]
    Fcu,
    #[serde(alias = "packaged_terminal")]
    Ptac,
    /// Packaged terminal heat pump (heat pump heating + DX cooling, ON/OFF cycling)
    #[serde(alias = "packaged_terminal_heat_pump")]
    Pthp,
    #[serde(alias = "variable_air_volume")]
    Vav,
    /// Dual-duct constant air volume — hot deck + cold deck blend at each zone mixing box
    #[serde(alias = "dual_duct_cav")]
    DualDuct,
    /// Computer-room air conditioner — self-contained DX, no OA mixing, high sensible
    Crac,
    /// Computer-room air handler — chilled-water coil, no OA mixing, high sensible
    Crah,
}

// ─── Air Loop Controls ───────────────────────────────────────────────────────

/// Controls section for an air loop — defines how the system responds to loads.
///
/// Supply temperatures, cycling method, deadband, economizer, and minimum
/// damper position all belong here (not on the thermostat, which only has
/// temperature goals).
///
/// ```yaml
/// air_loops:
///   - name: RTU-1
///     controls:
///       cooling_supply_temp: 13.0
///       heating_supply_temp: 35.0
///       cycling: modulating
///       deadband: 1.0
///       design_zone_flow: 0.5
///       minimum_damper_position: 0.15
///       economizer:
///         economizer_type: differential_dry_bulb
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AirLoopControls {
    /// Target supply air temperature for heating [°C] (default 35.0)
    #[serde(default = "default_controls_heating_supply")]
    pub heating_supply_temp: f64,
    /// Target supply air temperature for cooling [°C] (default 13.0)
    #[serde(default = "default_controls_cooling_supply")]
    pub cooling_supply_temp: f64,
    /// Humidity ratio of the air leaving the cooling coil at the design peak
    /// [kg/kg], for sizing its total capacity (E+ `Sizing:System` Central Cooling
    /// Design Supply Air Humidity Ratio; default 0.008).
    #[serde(default = "default_controls_cooling_supply_w")]
    pub cooling_supply_humidity_ratio: f64,
    /// Humidity ratio of the supply air the served zones' design heating and
    /// cooling flows are computed with [kg/kg]: its specific heat turns each
    /// design-day load into a flow (E+ `Sizing:Zone` Zone Heating / Cooling
    /// Design Supply Air Humidity Ratio; default 0.008 each).
    #[serde(default = "default_controls_cooling_supply_w")]
    pub zone_heating_supply_humidity_ratio: f64,
    #[serde(default = "default_controls_cooling_supply_w")]
    pub zone_cooling_supply_humidity_ratio: f64,
    /// Capacity control method: modulating (default), on_off or proportional
    #[serde(default)]
    pub cycling: CyclingMethod,
    /// Deadband width [°C] around setpoints (default 1.0)
    #[serde(default = "default_controls_deadband")]
    pub deadband: f64,
    /// Design air flow per zone [kg/s] (default 0.5)
    #[serde(default = "default_controls_zone_flow")]
    pub design_zone_flow: AutosizeValue,
    /// Minimum outdoor air damper position [0-1].
    /// If omitted, the served zones' outdoor-air requirement over the fan
    /// flow, or 0 when no served zone states one.
    #[serde(default)]
    pub minimum_damper_position: Option<f64>,
    /// Economizer settings (optional — absent = no economizer)
    #[serde(default)]
    pub economizer: Option<EconomizerControls>,
    /// Fan operating mode: cycling (default) or continuous.
    /// Cycling: fan cycles with coils (off during deadband).
    /// Continuous: fan runs at full speed always, coils cycle.
    #[serde(default)]
    pub fan_operating_mode: FanOperatingMode,
    /// Supply flow with the coils off, as a fraction of design, for a fan that
    /// keeps running (E+ `UnitarySystemPerformance:Multispeed` No Load Supply
    /// Air Flow Rate Ratio). Default 1. Below 1 the unit runs as a multi-speed
    /// unitary system (see `heating_flow_fraction`).
    #[serde(default)]
    pub no_load_flow_fraction: Option<f64>,
    /// Supply flow while heating, as a fraction of design (E+ Heating Speed
    /// Supply Air Flow Ratio). Default 1.
    #[serde(default)]
    pub heating_flow_fraction: Option<f64>,
    /// Cooling supply air temperature reset (optional — absent = fixed SAT)
    #[serde(default)]
    pub cooling_sat_reset: Option<SatResetConfig>,
    /// Heating supply air temperature reset (optional — absent = fixed SAT)
    #[serde(default)]
    pub heating_sat_reset: Option<SatResetConfig>,
    /// Explicit outdoor air fraction [0-1] for CRAC/CRAH systems (default 0.0).
    /// Overrides minimum_damper_position when set.
    #[serde(default)]
    pub outdoor_air_fraction: Option<f64>,
    /// Cycling degradation coefficient Cd for the part-load fraction
    /// PLF = 1 − Cd·(1−PLR) of each DX compressor on the loop without its own
    /// `plf_curve`, taken at its combined part load (the loop's cycling
    /// fraction times the coil's own part load) and applied to compressor and
    /// condenser-fan energy. Default 0.15 (EnergyPlus default); ASHRAE 140
    /// HVAC BESTEST specifies 0.229.
    #[serde(default = "default_cooling_part_load_cd")]
    pub cooling_part_load_cd: f64,
    /// Return-fan design pressure rise [Pa] (optional — absent = no return fan).
    /// A return fan on the return-air path heats the return air before it mixes
    /// with outdoor air, raising the mixed-air (coil entering) temperature. Used
    /// by the SingleZone air handler (ASHRAE 140 §11 AE); the air temperature
    /// rise is dP / (efficiency · ρ · cp), independent of flow.
    #[serde(default)]
    pub return_fan_pressure_rise: Option<f64>,
    /// Return-fan total efficiency [0-1] (default 0.7). Only used when
    /// `return_fan_pressure_rise` is set.
    #[serde(default = "default_return_fan_efficiency")]
    pub return_fan_total_efficiency: f64,
    /// Hold the central cooling coil at a FIXED leaving-air temperature
    /// (`cooling_supply_temp`) instead of the SetpointManager:Warmest reset.
    /// Used by the ASHRAE 140 §11 constant-volume / VAV terminal-reheat systems
    /// (AE300/AE400), whose central chilled-water coil holds a scheduled SAT
    /// while per-zone reheat coils trim the supply to hold each zone.
    #[serde(default)]
    pub fixed_cooling_sat: bool,
    /// Central preheat-coil leaving-air setpoint [°C] (optional). When set, the
    /// AHU heating coil holds this fixed temperature (e.g. 7.22 °C) to temper the
    /// mixed air, rather than the default frost-protection-only behavior.
    #[serde(default)]
    pub preheat_setpoint: Option<f64>,
    /// Central heating design supply air temperature [°C] (E+ `Sizing:System`
    /// Central Heating Design Supply Air Temperature), distinct from the zone
    /// heating supply temperature in `heating_supply_temp`. When set, terminal
    /// reheat coils are sized for primary air at this temperature, as E+ sizes
    /// them on a loop with a central heating coil (`GetHeatingSATempForSizing`).
    /// Default: the loop's `cooling_supply_temp`.
    #[serde(default)]
    pub central_heating_supply_temp: Option<f64>,
    /// Fixed minimum outdoor-air flow [m³/s] (optional). Models an OA controller
    /// that holds a constant outdoor-air VOLUME regardless of supply flow, so the
    /// OA fraction rises as a VAV system throttles down (E+ Controller:OutdoorAir
    /// FixedMinimum). When set it overrides `minimum_damper_position` as the OA
    /// floor. Used by the ASHRAE 140 §11 AE400 VAV reheat cases.
    #[serde(default)]
    pub minimum_oa_flow: Option<f64>,
    /// Schedule scaling the minimum outdoor-air fraction (optional). The hour's
    /// schedule value multiplies `minimum_damper_position` (or the auto-computed
    /// minimum), so the minimum OA can follow a daily and seasonal profile —
    /// E+ Controller:OutdoorAir "Minimum Outdoor Air Schedule" with a
    /// proportional minimum. Seasonal (`seasons:`) schedules are honored.
    #[serde(default)]
    pub minimum_oa_schedule: Option<String>,
    /// How a multi-zone (VAV, dual-duct) loop's design supply flow sums its
    /// zones' flows (E+ `Sizing:System` Type of Zone Sum to Use).
    #[serde(default)]
    pub zone_sum: ZoneSum,
}

/// How a multi-zone loop's design supply flow sums its zones' flows.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ZoneSum {
    /// Each zone's design flow, at its own peak (E+ NonCoincident).
    #[default]
    NonCoincident,
    /// The largest sum of the zones' cooling flows at one hour of a cooling
    /// design day (E+ Coincident).
    Coincident,
}

fn default_cooling_part_load_cd() -> f64 {
    0.15
}

fn default_return_fan_efficiency() -> f64 {
    0.7
}

impl Default for AirLoopControls {
    fn default() -> Self {
        Self {
            heating_supply_temp: 35.0,
            cooling_supply_temp: 13.0,
            cooling_supply_humidity_ratio: default_controls_cooling_supply_w(),
            zone_heating_supply_humidity_ratio: default_controls_cooling_supply_w(),
            zone_cooling_supply_humidity_ratio: default_controls_cooling_supply_w(),
            cycling: CyclingMethod::default(),
            deadband: 1.0,
            design_zone_flow: AutosizeValue::Value(0.5),
            minimum_damper_position: None,
            economizer: None,
            fan_operating_mode: FanOperatingMode::default(),
            no_load_flow_fraction: None,
            heating_flow_fraction: None,
            cooling_sat_reset: None,
            heating_sat_reset: None,
            outdoor_air_fraction: None,
            cooling_part_load_cd: 0.15,
            return_fan_pressure_rise: None,
            return_fan_total_efficiency: 0.7,
            fixed_cooling_sat: false,
            preheat_setpoint: None,
            central_heating_supply_temp: None,
            minimum_oa_flow: None,
            minimum_oa_schedule: None,
            zone_sum: ZoneSum::default(),
        }
    }
}

fn default_controls_heating_supply() -> f64 {
    35.0
}
fn default_controls_cooling_supply_w() -> f64 {
    0.008
}
fn default_controls_cooling_supply() -> f64 {
    13.0
}
fn default_controls_deadband() -> f64 {
    1.0
}
/// Terminal reheat capacity when not given: autosized, as E+ water and
/// electric reheat coils are.
fn default_reheat_capacity() -> AutosizeValue {
    AutosizeValue::Autosize
}

fn default_controls_zone_flow() -> AutosizeValue {
    AutosizeValue::Value(0.5)
}
fn default_sat_step() -> f64 {
    0.5
}

/// Supply air temperature reset configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SatResetConfig {
    /// Reset SAT linearly with outdoor air temperature (ASHRAE 90.1 G3.1.3.12).
    /// Cooling SAT rises from sat_min (at hot OA) to sat_max (at cool OA).
    OaReset {
        /// Minimum SAT [°C] — at hot outdoor conditions (oa_high)
        sat_min: f64,
        /// Maximum SAT [°C] — at cool outdoor conditions (oa_low)
        sat_max: f64,
        /// Outdoor temp at which SAT = sat_max [°C]
        oa_low: f64,
        /// Outdoor temp at which SAT = sat_min [°C]
        oa_high: f64,
    },
    /// Reset SAT upward until the most-loaded VAV box reaches 100% open.
    DemandReset {
        /// Never go below this SAT [°C]
        sat_min: f64,
        /// Never go above this SAT [°C]
        sat_max: f64,
        /// Step size per timestep [°C] (default 0.5)
        #[serde(default = "default_sat_step")]
        step: f64,
    },
    /// Reset SAT each timestep to the temperature that holds the control zone
    /// exactly at its setpoint, given the zone's sensible load and the supply
    /// mass flow (EnergyPlus SetpointManager:SingleZone). Used by constant-
    /// volume single-zone systems (ASHRAE 140 Section 11 AE cases), where the
    /// supply temperature — not the flow — modulates to meet the load.
    SingleZone {
        /// Minimum SAT [°C]
        sat_min: f64,
        /// Maximum SAT [°C]
        sat_max: f64,
    },
}

/// Plant loop setpoint reset configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PlantResetConfig {
    /// Reset linearly with outdoor air temperature.
    OaReset {
        /// Setpoint at oa_high [°C] (CHW: coldest; HHW: warmest)
        sp_min: f64,
        /// Setpoint at oa_low [°C] (CHW: warmest; HHW: coldest)
        sp_max: f64,
        /// Outdoor temp threshold for sp_max [°C]
        oa_low: f64,
        /// Outdoor temp threshold for sp_min [°C]
        oa_high: f64,
    },
    /// Reset to hold a return-water temperature (E+
    /// `SetpointManager:ReturnTemperature:ChilledWater` and `:HotWater`).
    /// Each timestep the supply setpoint is the return target less (chilled
    /// water) or plus (hot water) the supply side's last return-to-supply
    /// temperature difference, within the limits. A loop whose design supply
    /// temperature is below the return target is chilled water.
    ReturnTemperature {
        /// Lowest supply setpoint [°C] (chilled water: the design supply)
        sp_min: f64,
        /// Highest supply setpoint [°C] (hot water: the design supply)
        sp_max: f64,
        /// Return water temperature to hold [°C]
        return_target: f64,
    },
}

/// Capacity control method for an air loop.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum CyclingMethod {
    /// E+ load-based unitary control (default): the unit meets the zone's
    /// load each timestep. A cycling fan, or a compressor heating coil,
    /// runs at full output for a runtime fraction; with a continuous fan a
    /// gas, electric or water heating coil instead modulates the supply
    /// temperature to the one that meets the load.
    #[default]
    Modulating,
    /// On/off cycling: full output for a runtime fraction that meets the load.
    OnOff,
    /// Proportional supply-temperature control: the heating supply
    /// temperature ramps from the setpoint to `heating_supply_temp` over a
    /// 5 K zone error, so the zone settles below setpoint (droop).
    Proportional,
}

/// Fan operating mode for unitary systems (PTAC, PSZ-AC).
///
/// In E+, the PTAC field "Supply Air Fan Operating Mode Schedule Name"
/// controls whether the fan cycles with the compressor or runs continuously:
///   - Schedule value = 0 → cycling fan (fan cycles with coils)
///   - Schedule value ≠ 0 → continuous fan (fan runs at full speed always)
///
/// Fan operating mode — controls how fan power varies with system load.
///
/// Matches EnergyPlus Fan:OnOff / Fan:ConstantVolume behavior combined
/// with the PTAC "No Load Supply Air Flow Rate" setting.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum FanOperatingMode {
    /// Fan cycles ON/OFF with coils. During deadband, fan is OFF.
    /// Average fan power = rated × PLR (time-averaged over timestep).
    #[default]
    Cycling,
    /// Fan runs at full speed continuously, including during deadband.
    /// Fan power = rated (always). Fan heat always delivered to zone.
    /// Use for PSZ-AC systems with Fan:ConstantVolume.
    Continuous,
    /// Fan runs at full speed for the whole timestep whenever its zone has a
    /// heating or cooling load the unit can meet, its coils cycling, and stops
    /// with no load. Matches E+ ZoneHVAC:UnitHeater with Fan Operation During
    /// No Heating = No, and a PTAC with No Load Supply Air Flow Rate = 0.
    ContinuousNoLoadOff,
}

/// Economizer controls for outdoor air mixing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EconomizerControls {
    /// Economizer type (default: differential_dry_bulb)
    #[serde(default)]
    pub economizer_type: EconomizerType,
    /// High limit shutoff temperature [°C].
    /// Economizer disabled when outdoor temp exceeds this (for fixed_dry_bulb / enthalpy_with_high_limit).
    #[serde(default)]
    pub high_limit: Option<f64>,
    /// High limit shutoff enthalpy [J/kg].
    /// Economizer disabled when outdoor enthalpy exceeds this (for fixed_enthalpy / enthalpy_with_high_limit).
    /// Default: 65,200 J/kg (≈ 28 BTU/lb, ASHRAE 90.1 baseline).
    #[serde(default)]
    pub high_limit_enthalpy: Option<f64>,
    /// Additional fixed outdoor dry-bulb limit [°C], AND-ed with whichever
    /// `economizer_type` test applies: the economizer is disabled when the
    /// outdoor temperature exceeds it. E.g. differential dry-bulb plus a
    /// 20 °C cap (E+ Controller:OutdoorAir "Economizer Maximum Limit Dry-Bulb").
    #[serde(default)]
    pub max_outdoor_temp: Option<f64>,
    /// Additional fixed outdoor enthalpy limit [J/kg], AND-ed with the
    /// `economizer_type` test in the same way.
    #[serde(default)]
    pub max_outdoor_enthalpy: Option<f64>,
    /// Reset the economizer's mixed-air target to the supply temperature that
    /// just meets the zone cooling load (optional). Without it the economizer
    /// targets the fixed `cooling_supply_temp`, which over-cools the zone
    /// whenever free cooling exceeds the load.
    #[serde(default)]
    pub load_reset: Option<EconomizerLoadReset>,
    /// Non-integrated economizer: the compressor and the economizer never run
    /// together. When outdoor air alone can meet the load the compressor is
    /// locked out; when it cannot, the damper returns to minimum and the
    /// compressor carries the load. Default false (integrated).
    #[serde(default)]
    pub compressor_lockout: bool,
}

/// Bounds on the load-reset supply-air temperature (E+ SetpointManager:Warmest
/// feeding SetpointManager:MixedAir).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EconomizerLoadReset {
    /// Lowest supply-air temperature the reset may ask for [°C]
    pub min_supply_temp: f64,
    /// Highest supply-air temperature the reset may ask for [°C]
    pub max_supply_temp: f64,
}

/// Economizer control strategy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum EconomizerType {
    /// OA used when OA temp < return air temp
    #[default]
    DifferentialDryBulb,
    /// OA used when OA temp < fixed high limit
    FixedDryBulb,
    /// OA used when OA enthalpy < return air enthalpy
    DifferentialEnthalpy,
    /// OA used when OA enthalpy < fixed high limit enthalpy
    FixedEnthalpy,
    /// OA used when OA enthalpy < return air enthalpy AND OA temp < high limit
    EnthalpyWithHighLimit,
    /// No economizer — always use minimum damper position
    NoEconomizer,
}

// ─── Condenser Type ──────────────────────────────────────────────────────────

/// Condenser type for CRAC systems.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum CondenserType {
    /// Air-cooled condenser — condenser entering temp = outdoor dry-bulb
    #[default]
    AirCooled,
    /// Water-cooled condenser — condenser entering temp = condenser loop supply temp
    WaterCooled,
}

// ─── Air Loop Input ──────────────────────────────────────────────────────────

/// Air loop input definition — the user-facing topology.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AirLoopInput {
    pub name: String,
    /// System type hint — if omitted, auto-detected from components and controls.
    /// Auto-detection rules:
    ///   - Has VAV fan → vav
    ///   - minimum_damper_position = 1.0 → doas
    ///   - Default → psz_ac
    /// Explicit values: psz_ac, doas, fcu, vav.
    #[serde(default)]
    pub system_type: Option<AirLoopSystemType>,
    /// Controls section — supply temps, cycling, deadband, economizer, damper position.
    #[serde(default)]
    pub controls: AirLoopControls,
    /// Condenser type for CRAC systems (default: air_cooled).
    /// For water-cooled, the `condenser_loop` field on the cooling coil provides the plant connection.
    #[serde(default)]
    pub condenser_type: CondenserType,
    /// For VAV systems: minimum flow fraction at each zone box [0-1].
    /// Zone receives at least (min_vav_fraction * design_flow) at all times.
    /// Default: 0.30.
    #[serde(default = "default_min_vav_fraction")]
    pub min_vav_fraction: f64,
    /// HVAC availability schedule name. When 0, the system is OFF (fan off,
    /// no outdoor air, no heating/cooling). When absent or always-on, system
    /// runs every hour. Default: None (always available).
    #[serde(default)]
    pub availability_schedule: Option<String>,
    /// Night-cycle availability manager (E+ `AvailabilityManager:NightCycle`
    /// with FixedRunTime): while `availability_schedule` has the unit off, it
    /// runs the unit for `cycling_run_time` whenever a zone drifts past its
    /// heating or cooling setpoint by half the `thermostat_tolerance`.
    #[serde(default)]
    pub night_cycle: Option<NightCycleInput>,
    /// Outdoor dry-bulb [°C] above which the loop is off (E+
    /// `AvailabilityManager:HighTemperatureTurnOff` sensing outdoor air), e.g.
    /// an entry heater locked out in mild weather. Overrides the
    /// availability schedule and any night cycle.
    #[serde(default)]
    pub high_temperature_turn_off: Option<f64>,
    /// Demand-controlled ventilation: modulates outdoor air based on real-time
    /// occupancy.  When `true`, the minimum OA fraction is recalculated each
    /// timestep from each zone's current occupancy schedule value × per-person
    /// OA rate + per-area OA rate (ASHRAE 62.1 Ventilation Rate Procedure).
    /// Default: false (fixed minimum OA fraction from sizing).
    #[serde(default)]
    pub dcv: bool,
    /// Supply-side equipment in order (air flows through them sequentially)
    pub equipment: Vec<EquipmentInput>,
    /// Zone terminal connections — links zones to this air loop,
    /// optionally with terminal boxes (VAV, PFP).
    #[serde(default, alias = "zones")]
    pub zone_terminals: Vec<ZoneConnection>,
}

impl AirLoopInput {
    /// Get the minimum damper position from the controls section.
    pub fn minimum_damper_position(&self) -> Option<f64> {
        self.controls.minimum_damper_position
    }

    /// Detect the system behavior from components + controls, or use explicit hint.
    ///
    /// Auto-detection rules:
    ///   1. Explicit `system_type` → use it directly
    ///   2. Has a VAV fan → VAV
    ///   3. `minimum_damper_position: 1.0` → DOAS
    ///   4. Default → PSZ-AC
    pub fn detect_system_type(&self) -> AirLoopSystemType {
        if let Some(ref explicit) = self.system_type {
            return explicit.clone();
        }

        // Check for VAV fan
        for eq in &self.equipment {
            if let EquipmentInput::Fan(f) = eq {
                if matches!(f.fan_type(), Ok(FanType::VAV)) {
                    return AirLoopSystemType::Vav;
                }
            }
        }

        // Check for DOAS (100% outdoor air)
        if let Some(pos) = self.minimum_damper_position() {
            if (pos - 1.0).abs() < 0.01 {
                return AirLoopSystemType::Doas;
            }
        }

        // Dual-duct: detected by dual_duct_box terminal
        if self
            .zone_terminals
            .iter()
            .any(|zt| matches!(zt.terminal, Some(TerminalInput::DualDuctBox(_))))
        {
            return AirLoopSystemType::DualDuct;
        }

        // Default: PSZ-AC
        AirLoopSystemType::PszAc
    }
}

fn default_min_vav_fraction() -> f64 {
    0.30
}

/// Night-cycle availability manager, as EnergyPlus `AvailabilityManager:NightCycle`
/// with Cycling Run Time Control Type `FixedRunTime`.
///
/// While the air loop's `availability_schedule` is off, the unit is cycled on
/// when a zone's air (at the start of the timestep) is below its heating
/// setpoint, or above its cooling setpoint, by more than half the thermostat
/// tolerance. It then runs for the cycling run time (whole timesteps), is held
/// off for one timestep, and is checked again. While cycled on the fan cycles
/// with the coils, as E+ runs a unit whose fan operating-mode schedule is its
/// availability schedule (how the DOE prototypes set it), and outdoor air
/// follows `minimum_oa_schedule`.
///
/// ```yaml
/// night_cycle:
///   control: cycle_on_any
///   thermostat_tolerance: 1.0
///   cycling_run_time: 1800
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NightCycleInput {
    /// Which zones can cycle the unit on (E+ Control Type): `cycle_on_any`
    /// (default) for any zone the loop serves, `cycle_on_control_zone` for its
    /// control zone (the first served zone).
    #[serde(default)]
    pub control: NightCycleControl,
    /// Thermostat tolerance [K] (E+ default 1.0). The unit cycles on when a
    /// zone is half of it beyond a setpoint.
    #[serde(default = "default_night_cycle_tolerance")]
    pub thermostat_tolerance: f64,
    /// Cycling run time [s] (E+ default 3600), rounded to whole timesteps.
    #[serde(default = "default_night_cycle_run_time")]
    pub cycling_run_time: f64,
}

/// Zones a night-cycle manager watches (E+ `AvailabilityManager:NightCycle`
/// Control Type).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NightCycleControl {
    /// Any zone the loop serves (E+ CycleOnAny).
    #[default]
    CycleOnAny,
    /// The loop's control zone, its first served zone (E+ CycleOnControlZone).
    CycleOnControlZone,
}

fn default_night_cycle_tolerance() -> f64 {
    1.0
}

fn default_night_cycle_run_time() -> f64 {
    3600.0
}

impl NightCycleInput {
    /// Timesteps a cycle runs (E+ `CyclingTimeSteps`: the run time in
    /// timesteps, rounded).
    pub fn run_timesteps(&self, timesteps_per_hour: u32) -> i64 {
        ((self.cycling_run_time / 3600.0) * timesteps_per_hour as f64).round() as i64
    }

    /// Whether a zone at `temp` is far enough past its setpoints to cycle the
    /// unit on: E+ uses half the tolerance under FixedRunTime.
    pub fn zone_calls(&self, temp: f64, heat_sp: f64, cool_sp: f64) -> bool {
        let tol = 0.5 * self.thermostat_tolerance;
        temp < heat_sp - tol || temp > cool_sp + tol
    }
}

/// Individual equipment specification.
/// Uses `type` to select the component category and `source` for the specific variant.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(tag = "type")]
pub enum EquipmentInput {
    #[serde(rename = "fan")]
    Fan(FanInput),
    #[serde(rename = "heating_coil")]
    HeatingCoil(HeatingCoilInput),
    #[serde(rename = "cooling_coil")]
    CoolingCoil(CoolingCoilInput),
    #[serde(rename = "dx_multispeed")]
    CoolingCoilMultiSpeed(CoolingCoilDXMultiSpeedInput),
    #[serde(rename = "wshp")]
    Wshp(WshpInput),
    #[serde(rename = "gshp")]
    Gshp(GshpInput),
    #[serde(rename = "heat_recovery")]
    HeatRecovery(HeatRecoveryInput),
    #[serde(rename = "humidifier")]
    Humidifier(HumidifierInput),
    #[serde(rename = "duct")]
    Duct(DuctInput),
    #[serde(rename = "evap_cooler")]
    EvapCooler(EvapCoolerInput),
    #[serde(rename = "external_air")]
    ExternalAir(ExternalAirInput),
}

impl EquipmentInput {
    /// Component name as written in the YAML.
    pub fn name(&self) -> &str {
        match self {
            EquipmentInput::Fan(f) => &f.name,
            EquipmentInput::HeatingCoil(c) => &c.name,
            EquipmentInput::CoolingCoil(c) => &c.name,
            EquipmentInput::CoolingCoilMultiSpeed(c) => &c.name,
            EquipmentInput::Wshp(w) => &w.name,
            EquipmentInput::Gshp(g) => &g.name,
            EquipmentInput::HeatRecovery(h) => &h.name,
            EquipmentInput::Humidifier(h) => &h.name,
            EquipmentInput::Duct(d) => &d.name,
            EquipmentInput::EvapCooler(e) => &e.name,
            EquipmentInput::ExternalAir(e) => &e.name,
        }
    }

    /// Energy-accounting [`ComponentKind`] for this equipment. This is the
    /// single source of truth for the `EquipmentInput → ComponentKind` mapping
    /// used by the CLI's end-use submetering (code review CR-7); it is the
    /// *accounting* kind, which intentionally differs from a component's
    /// physical `component_kind()` in a few cases (e.g. a WSHP cooling coil is
    /// metered as `CoolingCoil`). CRAC/CRAH, terminal, exhaust-fan, DHW and VRF
    /// overrides are applied by the caller on top of this base mapping.
    pub fn component_kind(&self) -> ComponentKind {
        match self {
            EquipmentInput::Fan(_) => ComponentKind::Fan,
            EquipmentInput::HeatingCoil(_) => ComponentKind::HeatingCoil,
            EquipmentInput::CoolingCoil(_) => ComponentKind::CoolingCoil,
            EquipmentInput::CoolingCoilMultiSpeed(_) => ComponentKind::CoolingCoil,
            EquipmentInput::Wshp(_) => ComponentKind::CoolingCoil,
            EquipmentInput::Gshp(_) => ComponentKind::Gshp,
            EquipmentInput::HeatRecovery(_) => ComponentKind::HeatRecovery,
            EquipmentInput::Humidifier(_) => ComponentKind::Humidifier,
            EquipmentInput::Duct(_) => ComponentKind::Duct,
            EquipmentInput::EvapCooler(_) => ComponentKind::EvapCooler,
            EquipmentInput::ExternalAir(_) => ComponentKind::Other,
        }
    }
}

/// Air-side co-simulation proxy.
///
/// Delegates each timestep to an external process via stdin/stdout JSON.
///
/// ```yaml
/// - type: external_air
///   name: Python AHU
///   command: ["python", "ahu_model.py"]
///   inputs:  [inlet_temp_c, inlet_humidity_ratio, inlet_mass_flow_kg_s, outdoor_temp_c, sim_time_s]
///   outputs: [outlet_temp_c, outlet_humidity_ratio, power_w]
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalAirInput {
    pub name: String,
    /// Shell command to launch the co-simulation process.
    pub command: Vec<String>,
    /// Input variable names sent to the process each timestep.
    /// See [`openbse_cosim::ExternalAirComponent`] for available names.
    pub inputs: Vec<String>,
    /// Output variable names expected from the process each timestep.
    /// See [`openbse_cosim::ExternalAirComponent`] for available names.
    pub outputs: Vec<String>,
    /// Longest wait for one response before the run stops [s] (default 60).
    #[serde(default = "default_cosim_timeout")]
    pub timeout_s: f64,
}

/// Electric steam humidifier.
///
/// ```yaml
/// - type: humidifier
///   name: DC Humidifier
///   rated_power: 100000
///   min_rh_setpoint: 0.30
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumidifierInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Maximum electric power [W] (e.g., 100000). Use `autosize` for autosizing.
    #[serde(default = "default_humidifier_power")]
    pub rated_power: f64,
    /// Minimum relative humidity setpoint [0-1] (e.g., 0.30 for 30% RH)
    #[serde(default = "default_min_rh")]
    pub min_rh_setpoint: f64,
    /// Zone cooling setpoint temperature [°C] used as reference for RH→w conversion.
    /// Should match the cooling thermostat setpoint of the zone served (default 24.0).
    #[serde(default = "default_zone_cooling_sp")]
    pub zone_cooling_setpoint: f64,
    /// Electric power drawn by the controls whenever the unit is available,
    /// whether or not it is humidifying [W] (default 0).
    #[serde(default)]
    pub standby_power: f64,
    /// Rated steam output [m³/s of water] (E+ `Humidifier:Steam:Electric`
    /// Rated Capacity, water at 5.05 °C). When given, power follows
    /// `rated_power` per kg of this capacity, as E+ does with both inputs;
    /// when omitted, the capacity is what `rated_power` makes from 20 °C water.
    #[serde(default)]
    pub rated_capacity: Option<f64>,
    /// Lowest supply humidity ratio the humidifier holds [kg/kg], whether or
    /// not a zone needs moisture (E+ SetpointManager:MultiZone:Humidity:Minimum
    /// Minimum Setpoint Humidity Ratio, default 0.005).
    #[serde(default = "default_humidifier_min_setpoint")]
    pub minimum_setpoint_humidity_ratio: f64,
    /// Highest supply humidity ratio it humidifies to [kg/kg] (E+ Maximum
    /// Setpoint Humidity Ratio, default 0.012).
    #[serde(default = "default_humidifier_max_setpoint")]
    pub maximum_setpoint_humidity_ratio: f64,
}
fn default_humidifier_min_setpoint() -> f64 {
    0.005
}
fn default_humidifier_max_setpoint() -> f64 {
    0.012
}
fn default_humidifier_power() -> f64 {
    100_000.0
}
fn default_min_rh() -> f64 {
    0.30
}
fn default_zone_cooling_sp() -> f64 {
    24.0
}

/// Air duct with conduction losses and leakage.
///
/// ```yaml
/// - type: duct
///   name: Supply Duct
///   length: 15.0
///   diameter: 0.3
///   u_value: 0.71
///   leakage_fraction: 0.04
///   ambient_zone: basement
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuctInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Duct length [m]
    pub length: f64,
    /// Duct hydraulic diameter [m]
    #[serde(default = "default_duct_diameter")]
    pub diameter: f64,
    /// Overall U-value [W/(m²·K)] (default 0.71 = R-8 insulation)
    #[serde(default = "default_duct_u_value")]
    pub u_value: f64,
    /// Fraction of air lost through leaks [0-1] (default 0.04)
    #[serde(default = "default_duct_leakage")]
    pub leakage_fraction: f64,
    /// Zone surrounding the duct: "outdoor", "ground", or a zone name
    #[serde(default = "default_duct_ambient")]
    pub ambient_zone: String,
}
fn default_duct_diameter() -> f64 {
    0.3
}
fn default_duct_u_value() -> f64 {
    0.71
}
fn default_duct_leakage() -> f64 {
    0.04
}
fn default_duct_ambient() -> String {
    "outdoor".to_string()
}

// Re-export EvapCoolerMode from the components crate so YAML deserializes it here.
pub use openbse_components::evap_cooler::EvapCoolerMode;

fn default_evap_sat_effectiveness() -> f64 {
    0.80
}
fn default_evap_hx_effectiveness() -> f64 {
    0.70
}

/// Evaporative cooler input (direct, indirect, or two-stage).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvapCoolerInput {
    pub name: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    #[serde(default)]
    pub mode: EvapCoolerMode,
    /// Saturation effectiveness [0-1] for direct stage (default 0.80)
    #[serde(default = "default_evap_sat_effectiveness")]
    pub effectiveness: f64,
    /// Heat exchanger effectiveness [0-1] for indirect stage (default 0.70)
    #[serde(default = "default_evap_hx_effectiveness")]
    pub hx_effectiveness: f64,
    /// Recirculating water pump power while the cooler operates [W] (default 100).
    #[serde(default = "default_evap_pump_power")]
    pub pump_power: f64,
    /// Secondary air fan power while an indirect stage operates [W] (default 0).
    #[serde(default)]
    pub secondary_fan_power: f64,
    /// Secondary to primary air mass flow ratio for the indirect stage (default 1.0).
    #[serde(default = "default_evap_secondary_flow_ratio")]
    pub secondary_air_flow_ratio: f64,
}

fn default_evap_pump_power() -> f64 {
    100.0
}

fn default_evap_secondary_flow_ratio() -> f64 {
    1.0
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Fan source: "constant_volume", "vav", "on_off"
    #[serde(default = "default_fan_source")]
    pub source: String,
    /// Free-form tag for output classification (e.g., "supply", "return",
    /// "exhaust", "transfer", "relief"). Used for end-use subcategory reporting.
    #[serde(default)]
    pub tag: Option<String>,
    /// Design flow rate [m³/s]. Use `autosize` to let the engine calculate.
    /// May be omitted when `a205_file` is set — the file's nominal flow is used.
    #[serde(default)]
    pub design_flow_rate: AutosizeValue,
    #[serde(default = "default_pressure_rise")]
    pub pressure_rise: f64,
    /// Path to an ASHRAE Standard 205 RS0003 fan performance file
    /// (`.a205` CBOR binary or `.a205.json` JSON).  Relative paths resolve
    /// against the model YAML directory; absolute paths also supported.
    /// When set, the analytical `total_efficiency` / `motor_efficiency`
    /// fields and VAV coefficients are ignored.  `pressure_rise` is still
    /// used as the static-pressure query into the map.
    #[serde(default)]
    pub a205_file: Option<String>,
    /// Optional standalone ASHRAE 205 RS0005 motor file. Replaces the motor
    /// embedded in `a205_file`. Only used when `a205_file` is set.
    #[serde(default)]
    pub motor_a205_file: Option<String>,
    /// Optional standalone RS0007 mechanical (belt) drive file. Replaces the
    /// drive embedded in `a205_file`. Only used when `a205_file` is set.
    #[serde(default)]
    pub drive_a205_file: Option<String>,
    /// Optional standalone RS0006 electronic motor drive (VFD) file. Replaces
    /// the VFD nested in the motor. Only used when `a205_file` is set.
    #[serde(default)]
    pub vfd_a205_file: Option<String>,
    /// Motor efficiency [0-1] (default 0.9)
    #[serde(default = "default_motor_efficiency")]
    pub motor_efficiency: f64,
    /// Impeller efficiency [0-1] (default 0.71)
    #[serde(default = "default_impeller_efficiency")]
    pub impeller_efficiency: f64,
    #[serde(default = "default_motor_in_airstream")]
    pub motor_in_airstream_fraction: f64,
    /// Fixed air density [kg/m³] for the fan power calculation (optional).
    /// Default: the actual fan-inlet density. Set the standard density
    /// (≈1.204 at sea level) to rate the fan at standard air as EnergyPlus
    /// does, so power depends only on mass flow.
    #[serde(default)]
    pub air_density: Option<f64>,
    /// VAV fan power curve coefficients [C1..C5].
    /// Power = C1 + C2*PLR + C3*PLR^2 + C4*PLR^3 + C5*PLR^4
    /// Default matches typical ASHRAE forward-curved centrifugal fan.
    #[serde(default)]
    pub vav_coefficients: Option<[f64; 5]>,
    /// Discrete speeds of a `constant_volume` or `on_off` fan, ascending
    /// (E+ `Fan:SystemModel` with Speed Control Method Discrete): each speed's
    /// flow and electric power as fractions of design. A unitary system runs
    /// the fan at the flow its mode calls for (`controls.no_load_flow_fraction`,
    /// `controls.heating_flow_fraction`, a two-speed coil's speed flow
    /// fractions) and the power follows these points. Absent: power in
    /// proportion to flow.
    #[serde(default)]
    pub speeds: Vec<FanSpeedInput>,
}

/// One discrete fan speed (E+ `Fan:SystemModel` Speed N Flow Fraction and
/// Speed N Electric Power Fraction).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanSpeedInput {
    /// Flow as a fraction of the design flow [0-1]
    pub flow_fraction: f64,
    /// Electric power as a fraction of the design power [0-1]
    pub power_fraction: f64,
}

fn default_fan_source() -> String {
    "constant_volume".to_string()
}

impl FanInput {
    /// Parse `source` strictly; an unrecognized value is an error rather than
    /// silently falling back to constant volume.
    pub fn fan_type(&self) -> Result<FanType, InputError> {
        match self.source.to_ascii_lowercase().as_str() {
            "constant_volume" | "constantvolume" => Ok(FanType::ConstantVolume),
            "vav" => Ok(FanType::VAV),
            "on_off" | "onoff" => Ok(FanType::OnOff),
            other => Err(InputError::ValidationError(format!(
                "fan '{}': unknown source '{}' (expected constant_volume, vav, or on_off)",
                self.name, other
            ))),
        }
    }
}
fn default_pressure_rise() -> f64 {
    600.0
}
fn default_motor_efficiency() -> f64 {
    0.9
}
fn default_impeller_efficiency() -> f64 {
    0.71
}
fn default_motor_in_airstream() -> f64 {
    1.0
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeatingCoilInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Heating coil source: "electric", "gas", "hot_water", "heat_pump"
    #[serde(default = "default_heating_source")]
    pub source: String,
    /// Nominal heating capacity [W]. Use `autosize` to let the engine calculate.
    pub capacity: AutosizeValue,
    #[serde(default = "default_setpoint")]
    pub setpoint: f64,
    /// Burner/conversion efficiency [0-1] (default 1.0).
    /// Applies to `gas` coils (burner efficiency, e.g. 0.80) and `electric` (1.0).
    /// Ignored for `hot_water` coils — boiler efficiency is set on the boiler.
    /// Ignored for `heat_pump` coils — use `cop` instead.
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    /// On-cycle parasitic electric load [W] for `gas` coils (default 0.0), e.g.
    /// a draft / inducer fan. Runs with the burner and adds no heat to the
    /// supply air (E+ Coil:Heating:Fuel "On Cycle Parasitic Electric Load").
    #[serde(default)]
    pub parasitic_electric_load: f64,
    /// Part-load fraction curve PLF(PLR) for `gas` coils, by name: fuel =
    /// full-load fuel × PLR / PLF (E+ Coil:Heating:Fuel "Part Load Fraction
    /// Correlation Curve"). PLF is floored at 0.7. Give this or `hir_curve`.
    #[serde(default)]
    pub plf_curve: Option<String>,
    /// Heat input ratio curve HIR(PLR) for `gas` coils, by name: fuel =
    /// full-load fuel × HIR, the form ASHRAE 140 Section 10 specifies.
    #[serde(default)]
    pub hir_curve: Option<String>,

    // ─── Heat pump fields (only used when source: heat_pump) ────────
    /// Rated COP for heat pump (default 3.0)
    #[serde(default = "default_hp_cop")]
    pub cop: f64,
    /// Rated airflow [m³/s] for heat pump
    #[serde(default)]
    pub rated_airflow: f64,
    /// Supplemental electric resistance capacity [W] (0 = none)
    #[serde(default)]
    pub supplemental_capacity: f64,
    /// Compressor lockout temperature [°C] (default: -17.78 / 0°F)
    #[serde(default)]
    pub lockout_temp: Option<f64>,
    /// Performance curve name for capacity f(T_outdoor)
    #[serde(default)]
    pub cap_ft_curve: Option<String>,
    /// Performance curve name for EIR f(T_outdoor)
    #[serde(default)]
    pub eir_ft_curve: Option<String>,

    // ─── Hot water fields (only used when source: hot_water) ─────────
    /// Plant loop name this coil connects to (for hot_water source)
    #[serde(default)]
    pub plant_loop: Option<String>,

    /// Not read: a hot-water coil on a plant loop always uses the
    /// UA (ε-NTU) model. Setting it gives a warning.
    #[serde(default)]
    pub ua_model: Option<bool>,
    /// Rated water inlet temperature [°C] of a hot-water coil
    /// (default: the plant loop's design supply temperature)
    #[serde(default)]
    pub rated_water_inlet_temp: Option<f64>,
    /// Rated water outlet temperature [°C] (default: inlet minus the loop's
    /// design temperature difference)
    #[serde(default)]
    pub rated_water_outlet_temp: Option<f64>,
    /// Rated air inlet temperature [°C] (default: the coil's design entering
    /// air from sizing, else 16.6)
    #[serde(default)]
    pub rated_air_inlet_temp: Option<f64>,
    /// Rated air outlet temperature [°C] (default: from the capacity and the
    /// design air flow from sizing, else 32.2)
    #[serde(default)]
    pub rated_air_outlet_temp: Option<f64>,
}

fn default_heating_source() -> String {
    "electric".to_string()
}
fn default_setpoint() -> f64 {
    35.0
}
fn default_efficiency() -> f64 {
    1.0
}
fn default_hp_cop() -> f64 {
    3.0
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoolingCoilInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Cooling coil source: "dx", "chilled_water"
    #[serde(default = "default_cooling_source")]
    pub source: String,
    /// Rated total cooling capacity [W]. Use `autosize` to let the engine calculate.
    /// Ignored (and may be omitted) when `a205_file` is set — the Standard 205
    /// performance map is authoritative.
    #[serde(default)]
    pub capacity: AutosizeValue,
    /// Rated COP (coefficient of performance) — used for DX source only.
    /// Ignored when `a205_file` is set.
    #[serde(default = "default_cop")]
    pub cop: f64,
    /// Rated sensible heat ratio [0-1]
    #[serde(default = "default_shr")]
    pub shr: f64,
    /// Rated air flow rate [m³/s]. Use `autosize` to let the engine calculate.
    #[serde(default)]
    pub rated_airflow: AutosizeValue,
    /// Path to an ASHRAE Standard 205 RS0004 performance file (`.a205`
    /// CBOR binary or `.a205.json` JSON).  Relative paths resolve against
    /// the model YAML directory; absolute paths are also supported.
    /// When set, polynomial/table curves on this coil are ignored and the
    /// file is authoritative.  DX `source` only.
    #[serde(default)]
    pub a205_file: Option<String>,
    /// Outlet temperature setpoint [°C]
    #[serde(default = "default_dx_coil_setpoint")]
    pub setpoint: f64,
    /// Rated outdoor (condenser) fan power [W] — DX source only. Runs with the
    /// compressor; energy is reported under cooling electricity. Default 0.
    #[serde(default)]
    pub condenser_fan_power: f64,
    /// Reference to a top-level performance curve name for capacity f(T)
    #[serde(default)]
    pub cap_ft_curve: Option<String>,
    /// Reference to a top-level performance curve name for EIR f(T)
    #[serde(default)]
    pub eir_ft_curve: Option<String>,
    /// Reference to a top-level performance curve name for PLF f(PLR)
    #[serde(default)]
    pub plf_curve: Option<String>,
    /// Reference to a top-level performance curve name for capacity f(flow fraction)
    #[serde(default)]
    pub cap_fflow_curve: Option<String>,
    /// Reference to a top-level performance curve name for EIR f(flow fraction)
    #[serde(default)]
    pub eir_fflow_curve: Option<String>,
    /// When true, compute SHR each timestep using the apparatus dew point /
    /// bypass factor method (E+ style). When false, use constant rated SHR.
    #[serde(default = "default_autocalculate_shr")]
    pub autocalculate_shr: bool,
    /// Dry-coil capacity by wet-bulb iteration (default true). When the DX
    /// coil runs dry, find the entering wet-bulb at which it would just be
    /// dry and evaluate the capacity and EIR curves there, as EnergyPlus
    /// does, instead of at the actual (lower) wet-bulb. `false` scales the
    /// capacity at the actual wet-bulb by its sensible fraction instead. Only
    /// used with `autocalculate_shr`.
    #[serde(default = "default_true")]
    pub dry_coil_wet_bulb_iteration: bool,

    // ─── Chilled water fields (only used when source: chilled_water) ──
    /// Design (maximum) chilled water flow rate [m³/s] (default: capacity
    /// over the design temperature rise)
    #[serde(default)]
    pub design_water_flow_rate: f64,
    /// Design CHW supply temperature [°C] (default: the plant loop's design
    /// supply temperature)
    #[serde(default)]
    pub design_water_inlet_temp: Option<f64>,
    /// Design CHW return temperature [°C] (default: supply plus the plant
    /// loop's design temperature difference)
    #[serde(default)]
    pub design_water_outlet_temp: Option<f64>,
    /// Plant loop name this coil connects to
    #[serde(default)]
    pub plant_loop: Option<String>,
}

fn default_true() -> bool {
    true
}
fn default_autocalculate_shr() -> bool {
    true
}
fn default_cooling_source() -> String {
    "dx".to_string()
}
fn default_cop() -> f64 {
    3.5
}
fn default_shr() -> f64 {
    0.8
}
fn default_dx_coil_setpoint() -> f64 {
    13.0
}

/// One speed of a multi-speed DX cooling coil (E+ `Coil:Cooling:DX:MultiSpeed`
/// Speed N fields).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DXSpeedInput {
    /// Gross total cooling capacity at rated conditions [W]
    pub rated_capacity: f64,
    /// Gross COP at rated conditions
    #[serde(default = "default_cop")]
    pub cop: f64,
    /// Gross sensible heat ratio at rated conditions [0-1]
    #[serde(default = "default_shr")]
    pub shr: f64,
    /// Rated air flow rate [m³/s]
    pub rated_airflow: f64,
    /// Supply flow at this speed as a fraction of the unit's design flow
    /// (E+ `UnitarySystemPerformance:Multispeed` Cooling Speed N Supply Air
    /// Flow Ratio). Default: this speed's rated airflow over the highest
    /// speed's.
    #[serde(default)]
    pub flow_fraction: Option<f64>,
    /// This speed's curves, where they differ from the coil's.
    #[serde(default)]
    pub cap_ft_curve: Option<String>,
    #[serde(default)]
    pub cap_fflow_curve: Option<String>,
    #[serde(default)]
    pub eir_ft_curve: Option<String>,
    #[serde(default)]
    pub eir_fflow_curve: Option<String>,
    #[serde(default)]
    pub plf_curve: Option<String>,
}

/// Multi-speed DX cooling coil input (E+ `Coil:Cooling:DX:MultiSpeed`).
///
/// In a packaged single-zone loop the coil runs speed by speed under the
/// unit's load control (E+ `UnitarySystem`): it cycles the lowest speed with
/// that speed's PLF, and between speeds runs part of the time at each, with
/// the supply flow at each speed's `flow_fraction`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoolingCoilDXMultiSpeedInput {
    pub name: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Speed stages ordered from lowest to highest capacity.
    pub speeds: Vec<DXSpeedInput>,
    /// Outlet temperature setpoint [°C]
    #[serde(default = "default_dx_coil_setpoint")]
    pub setpoint: f64,
    /// Curves every speed uses unless it names its own: capacity and EIR as
    /// functions of entering wet-bulb and outdoor dry-bulb (biquadratic) and
    /// of the flow fraction of rated, and the part-load fraction (cycling
    /// penalty) of the lowest speed.
    #[serde(default)]
    pub cap_ft_curve: Option<String>,
    #[serde(default)]
    pub cap_fflow_curve: Option<String>,
    #[serde(default)]
    pub eir_ft_curve: Option<String>,
    #[serde(default)]
    pub eir_fflow_curve: Option<String>,
    #[serde(default)]
    pub plf_curve: Option<String>,
    /// Sensible heat ratio by the apparatus dew point / bypass factor method
    /// each timestep (default true), as the single-speed coil.
    #[serde(default = "default_autocalculate_shr")]
    pub autocalculate_shr: bool,
}

impl CoolingCoilDXMultiSpeedInput {
    /// Each speed's supply flow fraction of design: its `flow_fraction`, else
    /// its rated airflow over the highest speed's.
    pub fn flow_fractions(&self) -> Vec<f64> {
        let top = self
            .speeds
            .last()
            .map(|s| s.rated_airflow)
            .filter(|&f| f > 0.0)
            .unwrap_or(1.0);
        self.speeds
            .iter()
            .map(|s| s.flow_fraction.unwrap_or(s.rated_airflow / top))
            .collect()
    }
}

fn default_wshp_cop_cooling() -> f64 {
    4.5
}
fn default_wshp_cop_heating() -> f64 {
    4.0
}

/// Water-source heat pump input.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WshpInput {
    pub name: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Rated cooling capacity [W]
    pub rated_cooling_capacity: f64,
    /// Rated heating capacity [W]
    pub rated_heating_capacity: f64,
    /// COP in cooling mode
    #[serde(default = "default_wshp_cop_cooling")]
    pub cop_cooling: f64,
    /// COP in heating mode
    #[serde(default = "default_wshp_cop_heating")]
    pub cop_heating: f64,
    /// Outlet temperature setpoint [°C]
    #[serde(default = "default_dx_coil_setpoint")]
    pub setpoint: f64,
}

// ─── Ground-source heat pump ─────────────────────────────────────────────────

/// Selects how the GSHP determines entering water temperature from the ground.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum GroundTempSource {
    /// Kusuda-Achenbach sinusoidal model derived from weather-file annual stats.
    #[default]
    Auto,
    /// EPW header monthly ground temps; falls back to Auto if unavailable.
    EpwMonthly,
    /// User-specified monthly temperatures [°C], January through December.
    Monthly([f64; 12]),
}

fn default_gshp_cop_cooling() -> f64 {
    4.5
}
fn default_gshp_cop_heating() -> f64 {
    4.0
}
fn default_loop_depth() -> f64 {
    1.5
}

/// Ground-source heat pump input.
///
/// ```yaml
/// - type: gshp
///   name: GSHP-1
///   rated_cooling_capacity: autosize
///   rated_heating_capacity: autosize
///   cop_cooling: 4.5
///   cop_heating: 4.0
///   outlet_temp_setpoint: 13.0
///   rated_airflow: autosize
///   ground_temp_source: epw_monthly
///   loop_depth: 1.5
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GshpInput {
    pub name: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Rated cooling capacity [W] or `autosize`
    pub rated_cooling_capacity: AutosizeValue,
    /// Rated heating capacity [W] or `autosize`
    pub rated_heating_capacity: AutosizeValue,
    /// COP in cooling mode
    #[serde(default = "default_gshp_cop_cooling")]
    pub cop_cooling: f64,
    /// COP in heating mode
    #[serde(default = "default_gshp_cop_heating")]
    pub cop_heating: f64,
    /// Supply air temperature setpoint [°C] before the controls run; on an air
    /// loop the controls set it each timestep (heating or cooling target).
    pub outlet_temp_setpoint: f64,
    /// Rated volumetric airflow [m³/s] or `autosize`
    pub rated_airflow: AutosizeValue,
    /// Ground temperature source
    #[serde(default)]
    pub ground_temp_source: GroundTempSource,
    /// Ground loop burial depth [m]
    #[serde(default = "default_loop_depth")]
    pub loop_depth: f64,
    /// Optional cooling capacity f(EWT, indoor DBT) curve name
    #[serde(default)]
    pub cooling_cap_ft: Option<String>,
    /// Optional cooling EIR f(EWT, indoor DBT) curve name
    #[serde(default)]
    pub cooling_eir_ft: Option<String>,
    /// Optional heating capacity f(EWT, indoor DBT) curve name
    #[serde(default)]
    pub heating_cap_ft: Option<String>,
    /// Optional heating EIR f(EWT, indoor DBT) curve name
    #[serde(default)]
    pub heating_eir_ft: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeatRecoveryInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Heat recovery source: "wheel" (sensible and latent), "plate" or
    /// "runaround_coil" (sensible only); anything else is a severe error
    #[serde(default = "default_hr_source")]
    pub source: String,
    /// Sensible effectiveness at design conditions [0-1]; with
    /// `cooling_sensible_effectiveness` set, the heating-season value
    #[serde(default = "default_sensible_effectiveness")]
    pub sensible_effectiveness: f64,
    /// Sensible effectiveness when the unit cools the outdoor air [0-1]
    /// (E+ "Sensible Effectiveness at 100% Cooling Air Flow"). Default: the
    /// `sensible_effectiveness` value.
    #[serde(default)]
    pub cooling_sensible_effectiveness: Option<f64>,
    /// Latent effectiveness at design conditions [0-1] (0.0 for sensible-only)
    #[serde(default)]
    pub latent_effectiveness: f64,
    /// Parasitic electric power [W] (wheel motor, controls). Default 0.0.
    #[serde(default)]
    pub parasitic_power: f64,
    /// Exhaust-to-supply mass flow ratio [0-1] (default 1.0 = balanced).
    /// The exhaust stream limits recovery when it carries less flow than
    /// the supply (typical with building pressurization).
    #[serde(default = "default_exhaust_flow_ratio")]
    pub exhaust_flow_ratio: f64,
}

fn default_exhaust_flow_ratio() -> f64 {
    1.0
}

fn default_hr_source() -> String {
    "wheel".to_string()
}
fn default_sensible_effectiveness() -> f64 {
    0.76
}

/// Zone connection — links a zone to an air loop, optionally with a terminal box.
///
/// ```yaml
/// zones:
///   - zone: South Perimeter
///     terminal:
///       type: vav_box
///       name: VAV Box South
///       max_air_flow: autosize
///       min_flow_fraction: 0.30
///       reheat_type: hot_water
///       reheat_capacity: autosize
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneConnection {
    pub zone: String,
    /// Terminal box for this zone (VAV box, PFP box, or omitted for direct connection)
    #[serde(default)]
    pub terminal: Option<TerminalInput>,
    /// Outdoor air per person [m³/s-person] (ASHRAE 62.1 Rp component) for VRP and
    /// DCV, used only when the zone has no `outdoor_air`.
    #[serde(default)]
    pub per_person_oa: Option<f64>,
    /// Outdoor air per floor area [m³/s-m²] (ASHRAE 62.1 Ra component) for VRP and
    /// DCV, used only when the zone has no `outdoor_air`.
    #[serde(default)]
    pub per_area_oa: Option<f64>,
}

/// Terminal box types for zone connections.
///
/// Terminal boxes sit between the AHU supply duct and the zone.
/// They modulate airflow, provide reheat, and optionally add
/// secondary fan power (PFP boxes).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(tag = "type")]
pub enum TerminalInput {
    /// Variable Air Volume box with optional reheat
    #[serde(rename = "vav_box")]
    VavBox(VavBoxInput),
    /// Parallel Fan-Powered box with electric reheat
    #[serde(rename = "pfp_box")]
    PfpBox(PfpBoxInput),
    /// Dual-duct CAV mixing box — blends hot and cold deck supply air
    #[serde(rename = "dual_duct_box")]
    DualDuctBox(DualDuctBoxInput),
}

/// VAV box input — variable air volume terminal with optional reheat coil.
///
/// ```yaml
/// terminal:
///   type: vav_box
///   name: VAV Box South
///   max_air_flow: autosize
///   min_flow_fraction: 0.30
///   reheat_type: hot_water       # "none", "electric", "hot_water"
///   reheat_capacity: autosize
///   max_reheat_temp: 35.0
///   plant_loop: HHW Loop         # required for hot_water reheat
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VavBoxInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Maximum primary air flow [kg/s]. Use `autosize` to let the engine calculate.
    pub max_air_flow: AutosizeValue,
    /// Minimum flow fraction [0-1] (default 0.30). With
    /// `min_flow_fraction_schedule` it is the design value sizing uses.
    #[serde(default = "default_min_flow_fraction")]
    pub min_flow_fraction: f64,
    /// Schedule of the minimum flow fraction [0-1] during the run (E+ Zone
    /// Minimum Air Flow Input Method Scheduled), e.g. operating rooms at full
    /// air changes in surgery hours and a setback minimum otherwise. Sizing
    /// keeps `min_flow_fraction`; E+ sizes on the mean of the schedule's
    /// lowest and highest values when it has no constant fraction.
    #[serde(default)]
    pub min_flow_fraction_schedule: Option<String>,
    /// Reheat coil type: "none", "electric", "hot_water" (default: "none")
    #[serde(default = "default_reheat_type")]
    pub reheat_type: String,
    /// Reheat coil capacity [W]; `autosize` (the default, as E+
    /// `Coil:Heating:Water` defaults to autosize) lets the engine calculate.
    /// Ignored when `reheat_type` is `none`.
    #[serde(default = "default_reheat_capacity")]
    pub reheat_capacity: AutosizeValue,
    /// Maximum reheat discharge air temperature [°C] (default 40.0; E+ has no
    /// default and recommends 35 °C when unknown)
    #[serde(default)]
    pub max_reheat_temp: Option<f64>,
    /// Maximum flow fraction during reheat [0-1] (E+ "Maximum Flow Fraction
    /// During Reheat" with ReverseWithLimits). The heating-mode damper opens
    /// from the minimum toward this fraction of maximum flow. Set equal to
    /// `min_flow_fraction` to hold minimum flow during reheat. Default: the
    /// zone's design heating flow over the box's maximum, as E+ autosizes it
    /// (0.002032 m³/s per m² of floor area without design days).
    #[serde(default)]
    pub max_reheat_fraction: Option<f64>,
    /// Plant loop name for hot water reheat
    #[serde(default)]
    pub plant_loop: Option<String>,
}

/// Parallel fan-powered box input — secondary fan + electric reheat.
///
/// ```yaml
/// terminal:
///   type: pfp_box
///   name: PFP Box Core
///   max_primary_flow: autosize
///   min_primary_fraction: 0.30
///   secondary_fan_flow: 0.5
///   reheat_capacity: 5000
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PfpBoxInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Maximum primary air flow [kg/s]. Use `autosize` to let the engine calculate.
    pub max_primary_flow: AutosizeValue,
    /// Minimum primary flow fraction [0-1] (default 0.30)
    #[serde(default = "default_min_flow_fraction")]
    pub min_primary_fraction: f64,
    /// Secondary fan flow rate [kg/s]. Use `autosize` to let the engine calculate.
    pub secondary_fan_flow: AutosizeValue,
    /// Electric reheat coil capacity [W]; `autosize` (the default) lets the
    /// engine calculate.
    #[serde(default = "default_reheat_capacity")]
    pub reheat_capacity: AutosizeValue,
    /// Primary flow fraction at or below which the secondary fan runs while
    /// cooling (E+ "Fan On Flow Fraction"; default: `min_primary_fraction`)
    #[serde(default)]
    pub fan_on_flow_fraction: Option<f64>,
}

/// Dual-duct CAV mixing box input.
///
/// ```yaml
/// terminal:
///   type: dual_duct_box
///   name: DD-Box-Perimeter
///   design_flow: autosize
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DualDuctBoxInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Design total supply flow [kg/s]. Use `autosize` to let the engine calculate.
    pub design_flow: AutosizeValue,
}

fn default_min_flow_fraction() -> f64 {
    0.30
}
fn default_reheat_type() -> String {
    "none".to_string()
}

/// Equipment staging strategy for plant loops with multiple chillers or boilers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub enum StagingMode {
    /// Load each unit in sequence until it is fully loaded, then start the next.
    #[default]
    Sequential,
    /// Split load equally across all available units.
    EqualSplit,
}

fn default_staging_threshold() -> f64 {
    0.9
}

/// Plant loop input definition.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlantLoopInput {
    pub name: String,
    pub supply_equipment: Vec<PlantEquipmentInput>,
    #[serde(default = "default_supply_temp")]
    pub design_supply_temp: f64,
    #[serde(default = "default_delta_t")]
    pub design_delta_t: f64,
    /// Equipment staging strategy (default: Sequential).
    #[serde(default)]
    pub staging_mode: StagingMode,
    /// PLR threshold above which the next unit stages on in Sequential mode [0-1].
    /// Default 0.9 — next chiller/boiler starts when the current one reaches 90% PLR.
    #[serde(default = "default_staging_threshold")]
    pub staging_threshold: f64,
    /// Setpoint reset strategy (optional — absent = fixed design_supply_temp)
    #[serde(default)]
    pub setpoint_reset: Option<PlantResetConfig>,
    /// Load-range operation scheme (E+ `PlantEquipmentOperation:CoolingLoad`
    /// / `:HeatingLoad` with the loop's Load Distribution Scheme). When given,
    /// it decides which units run and their loads, in place of
    /// `staging_mode` and `staging_threshold`.
    #[serde(default)]
    pub operation: Option<PlantOperationInput>,
}

/// Load-range operation of a plant loop's supply units.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlantOperationInput {
    /// How the running units share the load (default `sequential`, E+'s
    /// default `SequentialLoad`).
    #[serde(default)]
    pub distribution: LoadDistribution,
    /// Ranges of the loop load magnitude [W], each with the units that run
    /// in it, in priority order. The first range holding the load is used;
    /// above every range, the one with the highest upper limit.
    pub load_ranges: Vec<LoadRangeInput>,
}

/// One load range: the units that run while the loop load magnitude is
/// within [lower, upper] W.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadRangeInput {
    /// Lower limit of the loop load magnitude [W]
    pub lower: f64,
    /// Upper limit of the loop load magnitude [W]
    pub upper: f64,
    /// Supply units (boilers, chillers, thermal storage, external plant)
    /// that run in this range, in loading order
    pub equipment: Vec<String>,
}

/// E+ plant Load Distribution Scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadDistribution {
    /// Each unit to its optimum part load in order, the rest shared equally
    /// up to their maximum, then any remainder in order (`Optimal`).
    Optimal,
    /// Each unit to its maximum in order (`SequentialLoad`).
    #[default]
    Sequential,
    /// An equal share each, up to its maximum, the remainder in order
    /// (`UniformLoad`).
    Uniform,
    /// All running units at one part load ratio, dropping the last units
    /// while the load is under their minimum part load (`UniformPLR`).
    UniformPlr,
    /// As few units as cover the load, in order, at one part load ratio
    /// (`SequentialUniformPLR`).
    SequentialUniformPlr,
}

impl PlantLoopInput {
    /// Temperature at which E+ converts this loop's design volume flows to mass
    /// and sizes its flows from loads [°C]: `HWInitConvTemp` for a hot-water loop,
    /// `CWInitConvTemp` for a chilled- or condenser-water loop. A condenser loop's
    /// default `design_supply_temp` says nothing, so its equipment decides.
    pub fn water_conversion_temp(&self) -> f64 {
        let cold_equipment = self.supply_equipment.iter().any(|eq| {
            matches!(
                eq,
                PlantEquipmentInput::Chiller(_) | PlantEquipmentInput::CoolingTower(_)
            )
        });
        if !cold_equipment && self.design_supply_temp > 40.0 {
            openbse_psychrometrics::HOT_WATER_CONVERSION_TEMP
        } else {
            openbse_psychrometrics::COLD_WATER_CONVERSION_TEMP
        }
    }
}

fn default_supply_temp() -> f64 {
    82.0
}
fn default_delta_t() -> f64 {
    11.0
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(tag = "type")]
pub enum PlantEquipmentInput {
    #[serde(rename = "boiler")]
    Boiler(BoilerInput),
    #[serde(rename = "chiller")]
    Chiller(ChillerInput),
    #[serde(rename = "pump")]
    Pump(PumpInput),
    #[serde(rename = "cooling_tower")]
    CoolingTower(CoolingTowerInput),
    #[serde(rename = "heat_exchanger")]
    HeatExchanger(HeatExchangerInput),
    #[serde(rename = "thermal_storage")]
    ThermalStorage(ThermalStorageInput),
    #[serde(rename = "external_plant")]
    ExternalPlant(ExternalPlantInput),
}

impl PlantEquipmentInput {
    /// Component name as written in the YAML.
    pub fn name(&self) -> &str {
        match self {
            PlantEquipmentInput::Boiler(b) => &b.name,
            PlantEquipmentInput::Chiller(c) => &c.name,
            PlantEquipmentInput::Pump(p) => &p.name,
            PlantEquipmentInput::CoolingTower(t) => &t.name,
            PlantEquipmentInput::HeatExchanger(h) => &h.name,
            PlantEquipmentInput::ThermalStorage(ts) => &ts.name,
            PlantEquipmentInput::ExternalPlant(e) => &e.name,
        }
    }

    /// Energy-accounting [`ComponentKind`] for this plant equipment. Single
    /// source of truth for the `PlantEquipmentInput → ComponentKind` mapping
    /// (code review CR-7).
    pub fn component_kind(&self) -> ComponentKind {
        match self {
            PlantEquipmentInput::Boiler(_) => ComponentKind::Boiler,
            PlantEquipmentInput::Chiller(_) => ComponentKind::Chiller,
            PlantEquipmentInput::Pump(_) => ComponentKind::Pump,
            PlantEquipmentInput::CoolingTower(_) => ComponentKind::CoolingTower,
            PlantEquipmentInput::HeatExchanger(_) => ComponentKind::HeatExchanger,
            PlantEquipmentInput::ThermalStorage(_) => ComponentKind::ThermalStorage,
            PlantEquipmentInput::ExternalPlant(_) => ComponentKind::Other,
        }
    }
}

/// Plant-side co-simulation proxy.
///
/// Delegates each timestep to an external process via stdin/stdout JSON.
///
/// ```yaml
/// - type: external_plant
///   name: Python Chiller
///   command: ["python", "chiller.py"]
///   inputs:  [return_temp_c, return_flow_kg_s, load_request_w, outdoor_temp_c, sim_time_s]
///   outputs: [supply_temp_c, power_w, thermal_output_w]
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalPlantInput {
    pub name: String,
    /// Shell command to launch the co-simulation process.
    pub command: Vec<String>,
    /// Input variable names sent to the process each timestep.
    /// See [`openbse_cosim::ExternalPlantComponent`] for available names.
    pub inputs: Vec<String>,
    /// Output variable names expected from the process each timestep.
    /// See [`openbse_cosim::ExternalPlantComponent`] for available names.
    pub outputs: Vec<String>,
    /// Longest wait for one response before the run stops [s] (default 60).
    #[serde(default = "default_cosim_timeout")]
    pub timeout_s: f64,
}

fn default_cosim_timeout() -> f64 {
    openbse_cosim::subprocess::DEFAULT_TIMEOUT_S
}

/// Pump type.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PumpTypeInput {
    /// Full design power whenever the loop has a load (E+ `Pump:ConstantSpeed`).
    ConstantSpeed,
    /// Power follows the part-load curve of the flow (E+ `Pump:VariableSpeed`).
    #[default]
    VariableSpeed,
}

/// Pump definition for plant water loops.
///
/// Design power = Q × H / (motor_efficiency × impeller_efficiency). The
/// impeller efficiency default 0.78 is E+'s design shaft power per unit flow
/// per unit head, 1.282051282 W/((m³/s)·Pa).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PumpInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Pump type (default: variable_speed).
    #[serde(default)]
    pub pump_type: PumpTypeInput,
    /// Design water flow rate [m³/s]. Use `autosize` to let the engine calculate.
    pub design_flow_rate: AutosizeValue,
    /// Design pump head [Pa] (default: 179352 Pa ≈ 60 ft H2O)
    #[serde(default = "default_pump_head")]
    pub design_head: f64,
    /// Motor efficiency [0-1] (default: 0.9).
    #[serde(default = "default_pump_motor_eff")]
    pub motor_efficiency: f64,
    /// Impeller/hydraulic efficiency [0-1] (default: 0.78, as E+).
    /// Combined with motor efficiency gives total pump efficiency.
    /// Design power = Q × H / (motor_eff × impeller_eff).
    #[serde(default = "default_impeller_eff")]
    pub impeller_efficiency: f64,
    /// Number of pumps in headered configuration (default: 1).
    /// For HeaderedPumps: pumps stage on/off to match demand.
    /// Each individual pump's design flow = total design flow / num_pumps.
    #[serde(default = "default_num_pumps")]
    pub num_pumps: u32,
    /// Fraction of the motor losses added to the fluid stream [0-1] (default:
    /// 0, as E+'s "Fraction of Motor Inefficiencies to Fluid Stream"). The
    /// shaft work always heats the fluid.
    #[serde(default)]
    pub motor_heat_to_fluid_fraction: f64,
    /// Part-load power curve coefficients [c1, c2, c3, c4] for a variable
    /// speed pump: power_frac = c1 + c2*PLR + c3*PLR² + c4*PLR³.
    /// Default: [0, 1, 0, 0], E+'s `Pump:VariableSpeed` default.
    #[serde(default)]
    pub power_curve: Option<[f64; 4]>,
    /// Which side of the loop the pump is on (default: `supply`). A
    /// `demand` pump is a secondary pump: it moves the water the coils'
    /// valves draw, and the loop's supply side is decoupled from it by a
    /// common pipe (E+ primary/secondary loop with a demand-side pump).
    #[serde(default)]
    pub loop_side: PumpLoopSide,
}

/// Side of a plant loop a pump is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PumpLoopSide {
    /// Supply (primary) side, with the chillers and boilers.
    #[default]
    Supply,
    /// Demand (secondary) side, with the coils; the supply side runs at its
    /// own pumps' flow and the difference passes through the common pipe.
    Demand,
}

impl PumpInput {
    /// The pump component at the given design flow [m³/s].
    pub fn build(&self, design_flow: f64) -> openbse_components::pump::Pump {
        use openbse_components::pump::{Pump, PumpType};
        let pump_type = match self.pump_type {
            PumpTypeInput::ConstantSpeed => PumpType::ConstantSpeed,
            PumpTypeInput::VariableSpeed => PumpType::VariableSpeed,
        };
        let mut pump = Pump::new_headered(
            &self.name,
            pump_type,
            design_flow,
            self.design_head,
            self.motor_efficiency,
            self.impeller_efficiency,
            self.num_pumps,
            self.power_curve,
        );
        pump.motor_heat_to_fluid_fraction = self.motor_heat_to_fluid_fraction;
        pump
    }
}

fn default_num_pumps() -> u32 {
    1
}
fn default_impeller_eff() -> f64 {
    openbse_components::pump::DEFAULT_IMPELLER_EFFICIENCY
}

fn default_pump_head() -> f64 {
    179_352.0
}
fn default_pump_motor_eff() -> f64 {
    0.9
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoilerInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Nominal capacity [W]. Use `autosize` to let the engine calculate.
    pub capacity: AutosizeValue,
    #[serde(default = "default_boiler_efficiency")]
    pub efficiency: f64,
    #[serde(default = "default_boiler_outlet_temp")]
    pub design_outlet_temp: f64,
    /// Design water flow rate [m³/s]. Use `autosize` to let the engine calculate.
    #[serde(default)]
    pub design_water_flow_rate: AutosizeValue,
    /// Optional reference to a top-level performance curve name for efficiency f(PLR)
    #[serde(default)]
    pub efficiency_curve: Option<String>,
    /// Water flow mode: `not_modulated` (default) or `leaving_setpoint_modulated`.
    #[serde(default)]
    pub flow_mode: BoilerFlowModeInput,
}

/// YAML-friendly boiler flow mode enum.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum BoilerFlowModeInput {
    #[default]
    NotModulated,
    LeavingSetpointModulated,
}

impl BoilerFlowModeInput {
    /// Convert to the component-level enum.
    pub fn to_component(self) -> openbse_components::boiler::BoilerFlowMode {
        match self {
            Self::NotModulated => openbse_components::boiler::BoilerFlowMode::NotModulated,
            Self::LeavingSetpointModulated => {
                openbse_components::boiler::BoilerFlowMode::LeavingSetpointModulated
            }
        }
    }
}

fn default_boiler_efficiency() -> f64 {
    0.80
}
fn default_boiler_outlet_temp() -> f64 {
    82.0
}

/// Performance curve coefficients for YAML input.
///
/// Supports biquadratic (6 coefficients) and quadratic (3 coefficients).
/// The curve type is inferred from the number of coefficients:
///   - 3 coefficients → quadratic: f(x) = c1 + c2*x + c3*x²
///   - 6 coefficients → biquadratic: f(x,y) = c1 + c2*x + c3*x² + c4*y + c5*y² + c6*x*y
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurveInput {
    pub coefficients: Vec<f64>,
    #[serde(default = "default_curve_min")]
    pub min_x: f64,
    #[serde(default = "default_curve_max")]
    pub max_x: f64,
    #[serde(default = "default_curve_min")]
    pub min_y: f64,
    #[serde(default = "default_curve_max")]
    pub max_y: f64,
}

fn default_curve_min() -> f64 {
    -100.0
}
fn default_curve_max() -> f64 {
    100.0
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChillerInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Rated cooling capacity [W]. Use `autosize` to let the engine calculate.
    /// Ignored (and may be omitted) when `a205_file` is set — the Standard 205
    /// performance map is authoritative.
    #[serde(default)]
    pub capacity: AutosizeValue,
    /// Rated COP at ARI conditions (typical 2.5-4.5 for air-cooled)
    #[serde(default = "default_chiller_cop")]
    pub cop: f64,
    /// Chilled water supply setpoint [C]. The chiller leaves at its loop's
    /// supply setpoint (its reset included), so this may be omitted; if given,
    /// it must equal the loop's `design_supply_temp`.
    #[serde(default)]
    pub chw_setpoint: Option<f64>,
    /// Design CHW flow rate [m3/s]. Calculated from capacity if not specified.
    #[serde(default)]
    pub design_chw_flow: f64,
    /// Condenser type: "air_cooled" (default) or "water_cooled"
    #[serde(default = "default_condenser_type")]
    pub condenser_type: String,
    /// For water-cooled: fixed condenser entering water temperature [°C].
    /// Matches E+ SetpointManager:Scheduled on the condenser loop.
    /// If not set, falls back to outdoor wet-bulb + tower_approach.
    #[serde(default)]
    pub condenser_entering_temp: Option<f64>,
    /// For water-cooled (fallback): approach offset from outdoor wet-bulb to
    /// condenser entering water temperature [°C]. Default 5.56°C (10°F).
    /// Only used when condenser_entering_temp is not set.
    #[serde(default = "default_tower_approach")]
    pub tower_approach: f64,
    /// Curve formulation: `eir` (E+ Chiller:Electric:EIR, default) or
    /// `reformulated_eir` (E+ Chiller:Electric:ReformulatedEIR, water-cooled
    /// only): capft and eirft take the leaving condenser water temperature,
    /// and eirfplr is f(leaving condenser temperature, PLR).
    #[serde(default)]
    pub model: ChillerModel,
    /// `reformulated_eir` only: design condenser water flow [m3/s], constant
    /// while the chiller runs. 0 (default) sizes it as E+ does, from capacity
    /// and COP at the condenser loop's design_delta_t (5.56 K without one).
    #[serde(default)]
    pub design_condenser_flow: f64,
    /// Minimum part load ratio (default 0.25, matching E+ typical value).
    /// An `a205_file` chiller's minimum is its map's first stage instead.
    #[serde(default = "default_chiller_min_plr")]
    pub min_plr: f64,
    /// E+ Minimum Unloading Ratio, at least min_plr. Between min_plr and this
    /// ratio the chiller false-loads: it runs at this ratio and rejects the
    /// extra capacity to the condenser. Default: min_plr.
    #[serde(default)]
    pub min_unloading_ratio: Option<f64>,
    /// Condenser heat recovery to a heating plant loop (model eir,
    /// water-cooled), following E+ Chiller:Electric:EIR heat recovery.
    #[serde(default)]
    pub heat_recovery: Option<ChillerHeatRecoveryInput>,
    /// CAPFT: Capacity as function of temperature (biquadratic).
    /// x = leaving CHW temp [°C], y = entering condenser fluid temp [°C].
    #[serde(default)]
    pub capft: Option<CurveInput>,
    /// EIRFT: EIR as function of temperature (biquadratic).
    /// x = leaving CHW temp [°C], y = entering condenser fluid temp [°C].
    #[serde(default)]
    pub eirft: Option<CurveInput>,
    /// EIRFPLR: EIR as function of part load ratio (quadratic).
    /// x = PLR [0-1].
    #[serde(default)]
    pub eirfplr: Option<CurveInput>,
    /// Name of the condenser water plant loop (for water-cooled chillers).
    /// When set, the chiller's condenser heat rejection drives demand on this loop.
    #[serde(default)]
    pub condenser_plant_loop: Option<String>,

    /// Path to an ASHRAE Standard 205 (RS0001) chiller performance file.
    /// May be relative to the model YAML directory, or absolute.
    /// Supported formats: `.a205` (CBOR binary, production) and `.a205.json`
    /// (JSON text, development).  When set, `cop`, `capacity`, and the
    /// polynomial / table curve fields are ignored — the file is authoritative.
    #[serde(default)]
    pub a205_file: Option<String>,

    /// Named reference to a curve in the model's `performance_curves` section,
    /// used as CAPFT (capacity vs. temperatures).  Alternative to inline
    /// polynomial coefficients in `capft`.  Ignored when `a205_file` is set.
    #[serde(default)]
    pub capft_curve: Option<String>,
    /// Named reference for EIRFT (EIR vs. temperatures).  See `capft_curve`.
    #[serde(default)]
    pub eirft_curve: Option<String>,
    /// Named reference for EIRFPLR (EIR vs. part-load ratio).  See `capft_curve`.
    #[serde(default)]
    pub eirfplr_curve: Option<String>,
}

/// Chiller condenser heat recovery: E+ Chiller:Electric:EIR with a heat
/// recovery leaving temperature setpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChillerHeatRecoveryInput {
    /// Heating plant loop that receives the recovered heat, which reduces
    /// the load left for that loop's boilers.
    pub plant_loop: String,
    /// Leaving heat-recovery water temperature setpoint [C].
    pub leaving_setpoint: f64,
    /// Heat-recovery water flow [m3/s]. 0 (default) sizes it as E+ does: the
    /// design condenser flow x capacity_fraction.
    #[serde(default)]
    pub design_flow: f64,
    /// Share of full-load condenser heat that can be recovered (E+
    /// Condenser Heat Recovery Relative Capacity Fraction). Default 1.
    #[serde(default = "default_heat_recovery_capacity_fraction")]
    pub capacity_fraction: f64,
    /// Heat recovery stops while the entering water is above this [C].
    #[serde(default)]
    pub inlet_high_limit: Option<f64>,
    /// Run the chiller for the heat: it cools only as much as rejects the
    /// heat the receiving loop can take (its remaining demand, the water's
    /// rise to `leaving_setpoint`, `capacity_fraction`), and the chillers
    /// after it meet the rest of the cooling load. Default false: it meets
    /// its share of the cooling load and recovers what it can.
    #[serde(default)]
    pub heating_led: bool,
}

fn default_heat_recovery_capacity_fraction() -> f64 {
    1.0
}

fn default_chiller_cop() -> f64 {
    3.5
}
fn default_condenser_type() -> String {
    "air_cooled".to_string()
}
fn default_tower_approach() -> f64 {
    5.56
}
fn default_chiller_min_plr() -> f64 {
    0.25
}

/// Cooling tower input for condenser water loops.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoolingTowerInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Tower type: `single_speed`, `two_speed` or `variable_speed` (default).
    #[serde(default)]
    pub tower_type: openbse_components::cooling_tower::CoolingTowerType,
    /// Design water flow rate [m³/s]. Use `autosize` to size from condenser demand.
    #[serde(default)]
    pub design_water_flow: AutosizeValue,
    /// Design air flow rate [m³/s]. Not used by the tower model, which has no
    /// air-side effectiveness; a warning says so.
    #[serde(default)]
    pub design_air_flow: Option<f64>,
    /// Design fan power [W]
    pub design_fan_power: f64,
    /// Design inlet water temperature [°C]. Not used by the tower model; a
    /// warning says so.
    #[serde(default)]
    pub design_inlet_water_temp: Option<f64>,
    /// Design approach temperature [°C], T_water_out - T_wb. Not used by the
    /// tower model, whose outlet stays 2 K above the wet-bulb; a warning says so.
    #[serde(default)]
    pub design_approach: Option<f64>,
    /// Design range [°C] — T_water_in - T_water_out (default 5.56)
    #[serde(default = "default_ct_range")]
    pub design_range: f64,
    /// Variable-speed fan power ratio curve coefficients [C1, C2, C3, C4, C5]:
    /// PLF = C1 + C2*x + C3*x^2 + C4*x^3 + C5*x^4 of the air-flow ratio x.
    /// Default: x³, E+'s `CoolingTower:VariableSpeed` without a curve.
    #[serde(default)]
    pub fan_power_curve: Option<[f64; 5]>,
}

fn default_ct_range() -> f64 {
    5.56
}

/// Water-to-water heat exchanger input for inter-loop connections.
///
/// Connects two plant loops via a plate-and-frame (or similar) heat exchanger.
/// Installed on the demand loop; draws heat from/rejects heat to the source loop.
/// Can operate in always-on mode (general inter-loop HX) or economizer mode
/// (activates only when source conditions enable free cooling).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeatExchangerInput {
    pub name: String,
    /// Name of the source plant loop this HX draws from/rejects to
    pub source_loop: String,
    /// Heat transfer effectiveness [0-1] (default 0.80)
    #[serde(default = "default_hx_effectiveness")]
    pub effectiveness: f64,
    /// Design flow rate on the demand side [m³/s]. Use `autosize`.
    #[serde(default)]
    pub design_flow_rate: AutosizeValue,
    /// Control mode: `always_on` (default) or `economizer`.
    #[serde(default)]
    pub control_mode: openbse_components::heat_exchanger::HXControlMode,
    /// For economizer mode: activate when T_source < demand_inlet - threshold [°C] (default 2.0)
    #[serde(default = "default_hx_threshold")]
    pub economizer_threshold: f64,
}

fn default_hx_effectiveness() -> f64 {
    0.80
}
fn default_hx_threshold() -> f64 {
    2.0
}

// Re-export TES types from the components crate so YAML deserializes them here.
pub use openbse_components::thermal_storage::{TesControlStrategy, TesType};

fn default_tes_loss_ua() -> f64 {
    5.0
}
fn default_ice_charge_cop_factor() -> f64 {
    0.85
}

/// Thermal energy storage plant component input.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThermalStorageInput {
    pub name: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    pub tes_type: TesType,
    /// Storage capacity [Wh]
    pub capacity_wh: f64,
    /// Maximum charge rate [W]
    pub max_charge_rate: f64,
    /// Maximum discharge rate [W]
    pub max_discharge_rate: f64,
    /// Standby loss UA [W/K] (default 5.0)
    #[serde(default = "default_tes_loss_ua")]
    pub loss_ua: f64,
    /// Chiller COP while making ice over its COP chilling water (default
    /// 0.85): ice charging costs the chillers 1/factor times the power.
    #[serde(default = "default_ice_charge_cop_factor")]
    pub ice_charge_cop_factor: f64,
    /// Control strategy
    pub control_strategy: TesControlStrategy,
    /// Peak hours (1-24) when charging is suppressed
    #[serde(default)]
    pub peak_hours: Vec<u32>,
}

/// Design day input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignDayInput {
    pub name: String,
    pub design_temp: f64,
    pub daily_range: f64,
    /// What `humidity_value` means.
    pub humidity_type: DesignDayHumidityType,
    /// Coincident humidity, in the units of `humidity_type`.
    pub humidity_value: f64,
    pub pressure: f64,
    pub wind_speed: f64,
    pub month: u32,
    pub day: u32,
    pub day_type: String,
    /// How internal gains are handled during this design day.
    ///
    /// - `off`: No internal gains (0%). Best for heating design days.
    /// - `full`: Full design-level gains at all hours (100%). Best for cooling design days.
    /// - `scheduled`: Follow normal schedules hour-by-hour.
    /// - `full_when_occupied`: each gain at its design level in hours its own
    ///   schedule is above zero, else off.
    ///
    /// If omitted, defaults based on `day_type`: heating → `off`, cooling → `full`.
    #[serde(default)]
    pub internal_gains: Option<openbse_core::ports::SizingInternalGains>,
    /// ASHRAE Tau solar model beam optical depth (for cooling DDs).
    #[serde(default)]
    pub taub: Option<f64>,
    /// ASHRAE Tau solar model diffuse optical depth (for cooling DDs).
    #[serde(default)]
    pub taud: Option<f64>,
    /// Hourly cooling setpoint schedule for this design day [°C].
    ///
    /// 24 values, one per hour (hour 1 through hour 24).  If provided,
    /// the sizing routine uses these setpoints instead of the thermostat's
    /// constant cooling setpoint.  This allows modeling thermostat setup
    /// (e.g., raising cooling setpoint during unoccupied hours and
    /// recovering at occupancy start), which creates a pulldown load that
    /// drives equipment sizing.
    ///
    /// Example (E+ DOE Apartment prototype — 24→27.1→24°C):
    /// ```yaml
    /// cooling_setpoint_schedule:
    ///   [24, 24, 24, 24, 24, 24, 24, 24, 24, 27.1, 27.1, 27.1,
    ///    27.1, 27.1, 27.1, 27.1, 27.1, 27.1, 24, 24, 24, 24, 24, 24]
    /// ```
    #[serde(default)]
    pub cooling_setpoint_schedule: Option<Vec<f64>>,
}

/// What a design day sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignDayKind {
    Heating,
    Cooling,
}

impl DesignDayInput {
    /// What this design day sizes, from its `day_type`: "heat" or "winter" for
    /// heating, "cool" or "summer" for cooling. `None` if it says neither or both,
    /// which validation refuses so that no design day is skipped or run twice.
    pub fn kind(&self) -> Option<DesignDayKind> {
        let dt = self.day_type.to_lowercase();
        let heating = dt.contains("winter") || dt.contains("heat");
        let cooling = dt.contains("summer") || dt.contains("cool");
        match (heating, cooling) {
            (true, false) => Some(DesignDayKind::Heating),
            (false, true) => Some(DesignDayKind::Cooling),
            _ => None,
        }
    }
}

/// How a design day's `humidity_value` is expressed (E+ `SizingPeriod:DesignDay`
/// "Humidity Condition Type"). An unknown name fails at parse time.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignDayHumidityType {
    /// Coincident wet-bulb at the maximum dry-bulb [°C].
    #[serde(alias = "wet_bulb")]
    Wetbulb,
    /// Dew point [°C].
    #[serde(alias = "dew_point")]
    Dewpoint,
    /// Humidity ratio [kg/kg].
    HumidityRatio,
    /// Enthalpy at the maximum dry-bulb [J/kg].
    Enthalpy,
    /// Relative humidity, constant through the day [%].
    RelativeHumidity,
}

// ─── Zone Group Input ─────────────────────────────────────────────────────────

/// Zone group definition — a named list of zones for referencing in thermostats
/// and zone load definitions.
///
/// Zone groups are purely organizational — they don't carry any control settings.
/// Setpoints belong on thermostats; supply temperatures and flow rates belong on
/// air loop controls.
///
/// ```yaml
/// zone_groups:
///   - name: Office Zones
///     zones: [East Office, West Office, North Office]
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneGroupInput {
    pub name: String,
    pub zones: Vec<String>,
}

// ─── Control Input ───────────────────────────────────────────────────────────

/// Control definition — sets setpoints on components and loops.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(tag = "type")]
pub enum ControlInput {
    /// Fixed setpoint on a coil or component
    #[serde(rename = "setpoint")]
    Setpoint(SetpointInput),
    /// Fixed setpoint on a plant loop
    #[serde(rename = "plant_loop_setpoint")]
    PlantLoopSetpoint(PlantLoopSetpointInput),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetpointInput {
    pub name: String,
    /// Target component name
    pub component: String,
    /// Setpoint value [°C]
    pub value: f64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlantLoopSetpointInput {
    pub name: String,
    /// Target plant loop name
    pub loop_name: String,
    /// Supply temperature setpoint [°C]
    pub supply_temp: f64,
}

/// Parametric run configuration.
///
/// Allows varying parameters across multiple simulation runs — this is
/// the automation-first approach for batch analysis workflows.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParametricInput {
    /// Named parameter sets. Each key is a run name, values override model parameters.
    #[serde(default)]
    pub runs: Vec<ParametricRun>,
    /// Sweep definitions — auto-generate runs by varying parameters.
    #[serde(default)]
    pub sweeps: Vec<SweepInput>,
    /// If true, sweeps generate a Cartesian product of all values.
    /// If false (default), sweeps are zipped together (must have same length).
    #[serde(default)]
    pub cross_product: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParametricRun {
    pub name: String,
    /// Optional override weather file for this run
    #[serde(default)]
    pub weather_file: Option<String>,
    /// Parameter overrides (component_name.parameter_name -> value)
    #[serde(default)]
    pub overrides: std::collections::HashMap<String, f64>,
    /// Section replacements from external YAML files (Level 2 — not yet implemented).
    #[serde(default, alias = "include")]
    pub includes: Vec<SectionOverride>,
}

/// Section replacement from an external YAML file (Level 2 scaffolding).
///
/// When implemented, this will load a partial YAML file and replace the
/// specified top-level sections in the model. Not yet wired into the run loop.
///
/// ```yaml
/// include:
///   - file: "templates/vav_chw.yaml"
///     replaces: [air_loops, plant_loops, thermostats]
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionOverride {
    /// Path to partial YAML file
    pub file: String,
    /// Top-level sections to replace, e.g. ["air_loops", "plant_loops"]
    pub replaces: Vec<String>,
}

/// Sweep definition — auto-generate runs by varying a parameter.
///
/// ```yaml
/// sweeps:
///   - parameter: "Boiler-1.efficiency"
///     values: [0.75, 0.80, 0.85, 0.90, 0.95]
///   - parameter: "DX Coil.cop"
///     range: { min: 3.0, max: 5.0, step: 0.5 }
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepInput {
    /// Override key in "ComponentName.field_name" format
    pub parameter: String,
    /// Explicit list of values to sweep through
    #[serde(default)]
    pub values: Option<Vec<f64>>,
    /// Range specification — can be combined with `values` (values come first, then range)
    #[serde(default)]
    pub range: Option<SweepRange>,
}

impl SweepInput {
    /// Resolve this sweep into a concrete list of values.
    ///
    /// If both `values` and `range` are present, the explicit values come first
    /// followed by the range-generated values.
    pub fn resolve_values(&self) -> Result<Vec<f64>, crate::parametric::ParametricError> {
        match (&self.values, &self.range) {
            (Some(vals), None) => Ok(vals.clone()),
            (None, Some(range)) => range.expand(),
            (Some(vals), Some(range)) => {
                let mut combined = vals.clone();
                combined.extend(range.expand()?);
                Ok(combined)
            }
            (None, None) => Err(crate::parametric::ParametricError::SweepError(format!(
                "Sweep '{}' has neither 'values' nor 'range'",
                self.parameter
            ))),
        }
    }
}

/// Range specification for sweep generation.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepRange {
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

impl SweepRange {
    /// Expand this range into a list of values.
    pub fn expand(&self) -> Result<Vec<f64>, crate::parametric::ParametricError> {
        if self.step <= 0.0 {
            return Err(crate::parametric::ParametricError::SweepError(
                "Sweep range step must be positive".to_string(),
            ));
        }
        if self.min > self.max {
            return Err(crate::parametric::ParametricError::SweepError(
                "Sweep range min must be <= max".to_string(),
            ));
        }
        let mut values = Vec::new();
        let mut v = self.min;
        while v <= self.max + self.step * 1e-9 {
            values.push(v);
            v += self.step;
        }
        Ok(values)
    }
}

// ─── Domestic Hot Water ──────────────────────────────────────────────────────

/// Mains water temperature specification.
///
/// Can be a fixed constant or the correlation of E+
/// `Site:WaterMainsTemperature` (Hendron et al. 2004, developed by Burch and
/// Christensen), see [`mains_water_temperature`].
// Untagged enums buffer their input before trying each variant, so neither
// `serde_ignored` nor the inner struct's `deny_unknown_fields` sees a stray key
// beside `correlation:`. Denying unknown fields on the enum itself closes that gap.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "a fixed temperature in °C, or `correlation:` with optional annual_avg_temp, \
                 max_monthly_delta and latitude (no other keys)"
)]
pub enum MainsTemperature {
    /// Fixed constant temperature [°C].
    Fixed(f64),
    /// Seasonal correlation using ASHRAE method.
    Correlation { correlation: MainsCorrelation },
}

impl Default for MainsTemperature {
    fn default() -> Self {
        MainsTemperature::Fixed(10.0)
    }
}

impl MainsTemperature {
    /// Compute the mains water temperature for a given day of year.
    ///
    /// * `day_of_year` — 1-based day of year (1 = Jan 1, 365 = Dec 31)
    /// * `weather_latitude` — latitude from the weather file [degrees], used
    ///   when the correlation does not specify its own.
    /// * `weather_dry_bulb_stats` — the weather file's (annual mean, largest
    ///   difference between monthly means) [°C], used when the correlation does
    ///   not specify its own.
    pub fn temperature(
        &self,
        day_of_year: u32,
        weather_latitude: f64,
        weather_dry_bulb_stats: (f64, f64),
    ) -> f64 {
        match self {
            MainsTemperature::Fixed(t) => *t,
            MainsTemperature::Correlation { correlation } => {
                correlation.temperature(day_of_year, weather_latitude, weather_dry_bulb_stats)
            }
        }
    }
}

/// Parameters for the mains water temperature correlation. With no statistics,
/// they come from the weather file, as E+'s `CorrelationFromWeatherFile`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MainsCorrelation {
    /// Annual average outdoor air dry-bulb temperature [°C]. Give it together
    /// with `max_monthly_delta`, or omit both to use the weather file.
    #[serde(default)]
    pub annual_avg_temp: Option<f64>,
    /// Maximum difference in monthly average outdoor temperatures [°C].
    #[serde(default)]
    pub max_monthly_delta: Option<f64>,
    /// Site latitude [degrees]; only its hemisphere matters. If omitted, falls
    /// back to the weather file latitude.
    #[serde(default)]
    pub latitude: Option<f64>,
}

impl MainsCorrelation {
    /// Compute mains water temperature for a given day of year.
    pub fn temperature(
        &self,
        day_of_year: u32,
        weather_latitude: f64,
        weather_dry_bulb_stats: (f64, f64),
    ) -> f64 {
        mains_water_temperature(
            day_of_year,
            self.annual_avg_temp.unwrap_or(weather_dry_bulb_stats.0),
            self.max_monthly_delta.unwrap_or(weather_dry_bulb_stats.1),
            self.latitude.unwrap_or(weather_latitude),
        )
    }
}

/// Compute mains water temperature, E+ `WaterMainsTempFromCorrelation`.
///
/// The correlation is fitted in °F (Hendron et al. 2004):
///
/// ```text
/// ratio = 0.4 + 0.01 (T_avg - 44)
/// lag   = 35 - (T_avg - 44)
/// T     = T_avg + 6 ± ratio (T_diff / 2) sin(0.986° (day - 15 - lag) - 90°),  at least 32 °F
/// ```
///
/// with the sign negative in the southern hemisphere.
///
/// # Arguments
/// * `day_of_year` — 1-based day of year (1 = Jan 1)
/// * `annual_avg_temp` — annual average outdoor dry-bulb temperature [°C]
/// * `max_monthly_delta` — maximum difference in monthly average outdoor temps [°C]
/// * `latitude` — site latitude [degrees, positive north]
///
/// # Returns
/// Mains water temperature [°C]
pub fn mains_water_temperature(
    day_of_year: u32,
    annual_avg_temp: f64,
    max_monthly_delta: f64,
    latitude: f64,
) -> f64 {
    let t_avg_f = annual_avg_temp * 9.0 / 5.0 + 32.0;
    let t_diff_f = max_monthly_delta * 9.0 / 5.0;
    let ratio = 0.4 + 0.01 * (t_avg_f - 44.0);
    let lag = 35.0 - (t_avg_f - 44.0);
    let hemisphere = if latitude >= 0.0 { 1.0 } else { -1.0 };
    let angle = (0.986 * (day_of_year as f64 - 15.0 - lag) - 90.0).to_radians();
    let t_f = t_avg_f + 6.0 + ratio * (t_diff_f / 2.0) * hemisphere * angle.sin();
    (t_f.max(32.0) - 32.0) * 5.0 / 9.0
}

/// Domestic hot water system definition.
///
/// A DHW system consists of a water heater, one or more draw profiles (loads),
/// and a cold water inlet (mains) temperature. The water heater maintains a
/// storage tank at a setpoint temperature; loads draw hot water and replace it
/// with cold mains water.
///
/// ```yaml
/// dhw_systems:
///   - name: Residential DHW
///     mains_temperature: 10.0
///     water_heater:
///       name: Gas Water Heater
///       fuel_type: gas
///       tank_volume: 189
///       capacity: 11720
///       efficiency: 0.80
///       setpoint: 60.0
///       ua_standby: 2.0
///     loads:
///       - name: Domestic Hot Water
///         peak_flow_rate: 0.0003
///         schedule: DHW Schedule
///         use_temperature: 43.3
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhwSystemInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General")
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Water heater equipment
    pub water_heater: WaterHeaterInput,
    /// Hot water draw profiles
    #[serde(default)]
    pub loads: Vec<DhwLoadInput>,
    /// Cold water mains temperature [°C].
    ///
    /// Accepts either a fixed value or the E+ correlation:
    /// ```yaml
    /// mains_temperature: 10.0          # fixed constant
    /// # OR
    /// mains_temperature:
    ///   correlation:
    ///     annual_avg_temp: 9.95         # annual average outdoor temp [°C]
    ///     max_monthly_delta: 23.7       # max difference in monthly avg temps [°C]
    ///     latitude: 39.83              # site latitude [degrees] (optional)
    /// # OR, with the statistics taken from the weather file
    /// mains_temperature:
    ///   correlation: {}
    /// ```
    #[serde(default = "default_mains_temp")]
    pub mains_temperature: MainsTemperature,
    /// Optional circulation pump for the SWH loop.
    /// Runs whenever there is a DHW draw (flow > 0).
    #[serde(default)]
    pub pump: Option<PumpInput>,
}

impl DhwSystemInput {
    /// Hot water drawn from the tank this step [L/s].
    ///
    /// Each fixture mixes tank and mains water to its use temperature, as E+
    /// `CalcEquipmentFlowRates`: the hot share is
    /// `(T_use - T_mains) / (T_tank - T_mains)` at the tank's actual temperature,
    /// so a depleted tank supplies more water, up to the whole fixture flow.
    pub fn tank_draw(
        &self,
        tank_temp: f64,
        t_mains: f64,
        schedule_fraction: impl Fn(&str) -> f64,
    ) -> f64 {
        self.loads
            .iter()
            .map(|load| {
                let frac = load
                    .schedule
                    .as_deref()
                    .map(&schedule_fraction)
                    .unwrap_or(1.0);
                let hot_frac = if tank_temp > t_mains {
                    ((load.use_temperature - t_mains) / (tank_temp - t_mains)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                load.peak_flow_rate * frac * hot_frac
            })
            .sum()
    }
}

/// Water heater equipment input.
///
/// Models a storage tank water heater with deadband thermostat control.
/// Fuel types: gas (burner), electric (resistance element), or heat_pump (HPWH).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaterHeaterInput {
    pub name: String,
    /// Fuel type: "gas", "electric", "heat_pump" (default: "gas")
    #[serde(default = "default_dhw_fuel")]
    pub fuel_type: String,
    /// Tank storage volume [liters]
    pub tank_volume: f64,
    /// Burner/element input capacity [W]
    pub capacity: f64,
    /// Thermal efficiency [0-1] for gas/electric, COP for heat_pump (default 0.80)
    #[serde(default = "default_wh_efficiency")]
    pub efficiency: f64,
    /// Tank setpoint temperature [°C] (default 60.0)
    #[serde(default = "default_wh_setpoint")]
    pub setpoint: f64,
    /// Standby loss coefficient [W/K] (default 2.0)
    #[serde(default = "default_wh_ua")]
    pub ua_standby: f64,
    /// Thermostat deadband [°C] (default 5.0)
    #[serde(default = "default_wh_deadband")]
    pub deadband: f64,
    /// Constant parasitic fuel consumption [W] (default 0.0).
    ///
    /// Represents continuous fuel draw that does NOT heat the tank
    /// (pilot light, jacket heaters, controls). Added to fuel consumption
    /// regardless of burner state. Matches E+ Off/On Cycle Parasitic fields.
    #[serde(default)]
    pub parasitic_power: f64,
    /// Heater control type: "on_off" (default) or "modulate".
    /// Modulate matches E+ tankless heaters where burner output tracks load.
    #[serde(default = "default_wh_control")]
    pub control_type: String,
    /// Optional ambient temperature zone name.
    /// If set, the water heater uses the zone's air temperature for standby
    /// loss calculation instead of the default constant 20 °C, and its
    /// standby losses (and a heat pump's evaporator cooling and drying) go
    /// into that zone. Matches E+ WaterHeater:Mixed "Ambient Temperature
    /// Zone Name".
    #[serde(default)]
    pub ambient_zone: Option<String>,
    /// Heat pump only: heating-capacity modifier curve name, f(evaporator
    /// inlet wet-bulb [°C], tank water [°C]), 1.0 at the rating point
    /// (19.7 °C / 13.5 °C wet-bulb air, 57.5 °C water). Default: the
    /// EnergyPlus example HPWH curve.
    #[serde(default)]
    pub capacity_curve: Option<String>,
    /// Heat pump only: COP modifier curve name, same inputs as `capacity_curve`.
    #[serde(default)]
    pub cop_curve: Option<String>,
    /// Heat pump only: evaporator sensible heat ratio at the rating point (default 0.85).
    #[serde(default = "default_wh_rated_shr")]
    pub rated_shr: f64,
    /// Heat pump only: compressor locked out below this inlet air dry-bulb [°C]
    /// (default 10, E+ "Minimum Inlet Air Temperature for Compressor Operation").
    #[serde(default = "default_wh_min_inlet_air_temp")]
    pub min_inlet_air_temp: f64,
    /// Heat pump only: backup resistance element capacity [W], used while the
    /// compressor is locked out (default 0).
    #[serde(default)]
    pub backup_capacity: f64,
}

/// DHW draw profile (load).
///
/// Each load represents a hot water end use (showers, sinks, laundry, etc.)
/// with a peak flow rate and a schedule that modulates it over time.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhwLoadInput {
    pub name: String,
    /// Peak hot water draw rate [L/s]
    pub peak_flow_rate: f64,
    /// Schedule name (fraction 0-1 of peak flow). If absent, always at peak.
    #[serde(default)]
    pub schedule: Option<String>,
    /// Target use temperature at the fixture [°C] (default 43.3 / 110°F)
    #[serde(default = "default_use_temp")]
    pub use_temperature: f64,
}

fn default_mains_temp() -> MainsTemperature {
    MainsTemperature::Fixed(10.0)
}
fn default_dhw_fuel() -> String {
    "gas".to_string()
}
fn default_wh_efficiency() -> f64 {
    0.80
}
fn default_wh_setpoint() -> f64 {
    60.0
}
fn default_wh_ua() -> f64 {
    2.0
}
fn default_wh_deadband() -> f64 {
    5.0
}
fn default_wh_rated_shr() -> f64 {
    0.85
}
fn default_wh_min_inlet_air_temp() -> f64 {
    10.0
}
fn default_wh_control() -> String {
    "on_off".to_string()
}
fn default_use_temp() -> f64 {
    43.3
}

// ─── Radiant Panels ─────────────────────────────────────────────────────────

/// Heat source type for a radiant panel, parsed from YAML.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub enum RadiantPanelSourceInput {
    HotWater,
    ChilledWater,
    Electric,
}

fn default_radiant_panel_source() -> RadiantPanelSourceInput {
    RadiantPanelSourceInput::HotWater
}

/// Zone-level radiant panel input (fin-tube radiator, chilled ceiling, electric heater).
///
/// ```yaml
/// radiant_panels:
///   - name: Room-RadPanel-1
///     zone: Room-1
///     source: hot_water
///     rated_capacity: 2000.0
///     radiant_fraction: 0.50
///     plant_loop: HW-Loop
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadiantPanelInput {
    pub name: String,
    /// Zone this panel serves.
    pub zone: String,
    /// Submeter label for energy accounting (default: "General").
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Heat source type (default: hot_water).
    #[serde(default = "default_radiant_panel_source")]
    pub source: RadiantPanelSourceInput,
    /// Rated capacity [W]. Use `autosize` to let the engine calculate.
    pub rated_capacity: AutosizeValue,
    /// Fraction of output that is radiant [0-1].
    /// Default: 0.50 for hot_water/electric, 0.70 for chilled_water.
    #[serde(default)]
    pub radiant_fraction: Option<f64>,
    /// Plant loop name (required for hot_water and chilled_water panels).
    #[serde(default)]
    pub plant_loop: Option<String>,
    /// Water-to-zone conductance [W/K]. The panel meets its zone's load up to
    /// ua × (T_water − T_zone) and its rated capacity. Default: the rated
    /// capacity over the loop's design supply temperature less 18 °C (heating)
    /// or 24 °C less it (cooling).
    #[serde(default)]
    pub ua: Option<f64>,
}

impl RadiantPanelInput {
    /// Resolve the effective radiant fraction (using source-type defaults).
    pub fn effective_radiant_fraction(&self) -> f64 {
        self.radiant_fraction.unwrap_or_else(|| {
            if self.source == RadiantPanelSourceInput::ChilledWater {
                0.70
            } else {
                0.50
            }
        })
    }
}

// ─── Exterior Equipment ─────────────────────────────────────────────────────

/// Exterior equipment definition — facility-level loads not assigned to any zone.
///
/// Examples: parking lot lighting, signage, exterior landscape lighting.
/// The power draw is metered on its fuel under the exterior equipment end use
/// (exterior lighting for an "exterior light" subcategory), as E+
/// `Exterior:FuelEquipment`, without contributing to any zone's internal gains.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExteriorEquipmentInput {
    pub name: String,
    /// Submeter label for end-use reporting (default: "General").
    /// Takes precedence over `subcategory` when present.
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Design power [W]
    pub power: f64,
    /// Schedule name (fraction 0-1). If absent, always at full power.
    #[serde(default)]
    pub schedule: Option<String>,
    /// Fuel the equipment draws (E+ `Exterior:FuelEquipment` fuel use type);
    /// sets the meter its power is booked to. `none` is not allowed.
    #[serde(default)]
    pub fuel: openbse_envelope::EquipmentFuel,
    /// Subcategory label for end-use reporting (legacy; use `submeter` instead)
    #[serde(default)]
    pub subcategory: Option<String>,
    /// When true, power is only applied during nighttime (solar altitude ≤ 0).
    /// Matches E+ Exterior:Lights AstronomicalClock control option.
    #[serde(default)]
    pub astronomical_clock: bool,
}

// ─── Electrical Distribution Inputs ──────────────────────────────────────────

/// Top-level electrical distribution system — UPS and transformers.
/// Losses are computed each timestep and reported as the ASHRAE 90.4 ELC.
#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ElecDistributionInput {
    #[serde(default)]
    pub ups: Vec<UpsInput>,
    #[serde(default)]
    pub transformers: Vec<TransformerInput>,
}

fn default_ups_efficiency() -> f64 {
    0.95
}
fn default_transformer_efficiency() -> f64 {
    0.985
}

/// Uninterruptible power supply input.
///
/// ```yaml
/// electrical_distribution:
///   ups:
///     - name: UPS-1
///       it_load_served_kw: 500.0
///       efficiency_at_full_load: 0.95
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsInput {
    pub name: String,
    /// IT load capacity served by this UPS [kW]
    pub it_load_served_kw: f64,
    /// Efficiency at full load [0-1] (default 0.95)
    #[serde(default = "default_ups_efficiency")]
    pub efficiency_at_full_load: f64,
    /// Optional curve of part-load ratio (IT load over the UPS rating) that
    /// multiplies `efficiency_at_full_load`, as E+'s ITE power supply curve;
    /// without it the efficiency is constant.
    #[serde(default)]
    pub efficiency_curve: Option<String>,
}

/// Step-down or isolation transformer input.
///
/// ```yaml
/// electrical_distribution:
///   transformers:
///     - name: XFMR-1
///       it_load_served_kw: 500.0
///       efficiency: 0.985
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransformerInput {
    pub name: String,
    /// IT load capacity served by this transformer [kW]
    pub it_load_served_kw: f64,
    /// Transformer efficiency [0-1] (default 0.985)
    #[serde(default = "default_transformer_efficiency")]
    pub efficiency: f64,
}

// ─── VRF System Inputs ────────────────────────────────────────────────────────

fn default_vrf_cooling_cop() -> f64 {
    3.5
}
fn default_vrf_heating_cop() -> f64 {
    4.0
}
fn default_vrf_cooling_supply_temp() -> f64 {
    13.0
}
fn default_vrf_heating_supply_temp() -> f64 {
    40.0
}

/// A complete VRF system: one outdoor unit with multiple indoor units.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VrfSystemInput {
    pub name: String,
    pub outdoor_unit: VrfOutdoorUnitInput,
    pub indoor_units: Vec<VrfIndoorUnitInput>,
}

/// VRF outdoor unit (compressor).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VrfOutdoorUnitInput {
    pub name: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Rated total cooling capacity [W] (or "autosize")
    pub rated_cooling_capacity: AutosizeValue,
    /// Rated total heating capacity [W] (or "autosize")
    pub rated_heating_capacity: AutosizeValue,
    /// Rated cooling COP (default 3.5)
    #[serde(default = "default_vrf_cooling_cop")]
    pub rated_cooling_cop: f64,
    /// Rated heating COP (default 4.0)
    #[serde(default = "default_vrf_heating_cop")]
    pub rated_heating_cop: f64,
    /// Enable heat recovery mode (default false)
    #[serde(default)]
    pub heat_recovery: bool,
    /// Optional cooling capacity curve name f(indoor wet-bulb, outdoor dry-bulb)
    #[serde(default)]
    pub cooling_cap_ft: Option<String>,
    /// Optional cooling EIR curve name f(indoor wet-bulb, outdoor dry-bulb)
    #[serde(default)]
    pub cooling_eir_ft: Option<String>,
    /// Optional cooling EIR curve name f(part-load ratio); default: power
    /// proportional to part-load ratio
    #[serde(default)]
    pub cooling_eir_fplr: Option<String>,
    /// Optional heating capacity curve name f(indoor dry-bulb, outdoor wet-bulb)
    #[serde(default)]
    pub heating_cap_ft: Option<String>,
    /// Optional heating EIR curve name f(indoor dry-bulb, outdoor wet-bulb)
    #[serde(default)]
    pub heating_eir_ft: Option<String>,
    /// Optional heating EIR curve name f(part-load ratio); default: power
    /// proportional to part-load ratio
    #[serde(default)]
    pub heating_eir_fplr: Option<String>,
    /// Part-load ratio below which the compressor cycles (default 0.15, E+)
    #[serde(default = "default_vrf_min_plr")]
    pub min_plr: f64,
    /// Optional cooling part-load fraction curve name f(cycling ratio)
    #[serde(default)]
    pub cooling_plf_fplr: Option<String>,
    /// Optional heating part-load fraction curve name f(cycling ratio)
    #[serde(default)]
    pub heating_plf_fplr: Option<String>,
}

fn default_vrf_min_plr() -> f64 {
    0.15
}

/// VRF indoor unit (fan-coil) serving a single zone.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VrfIndoorUnitInput {
    pub name: String,
    /// Zone this unit serves
    pub zone: String,
    #[serde(default = "default_submeter")]
    pub submeter: String,
    /// Rated cooling capacity [W] (or "autosize")
    pub cooling_capacity: AutosizeValue,
    /// Rated heating capacity [W] (or "autosize")
    pub heating_capacity: AutosizeValue,
    /// Rated supply airflow [m³/s] (or "autosize")
    pub rated_airflow: AutosizeValue,
    /// Supply air temperature in cooling mode [°C] (default 13.0)
    #[serde(default = "default_vrf_cooling_supply_temp")]
    pub cooling_supply_temp: f64,
    /// Supply air temperature in heating mode [°C] (default 40.0)
    #[serde(default = "default_vrf_heating_supply_temp")]
    pub heating_supply_temp: f64,
}

// ─── Model Builder ───────────────────────────────────────────────────────────

/// Parse a YAML model file and build the simulation graph.
pub fn load_model(path: &Path) -> Result<ModelInput, InputError> {
    let contents = std::fs::read_to_string(path)
        .map_err(|e| InputError::IoError(format!("{}: {}", path.display(), e)))?;
    parse_model_yaml(&contents)
}

/// Parse YAML string into a model.
///
/// A key the input structs don't recognise is an error listing every such key
/// with its path. Serde would otherwise drop it and apply the field's default,
/// so a misspelt key (`efficency:`) silently changes the model.
///
/// Keys nested inside untagged enums are not checked: serde buffers that
/// content before choosing a variant, so it never reaches the ignored-key hook.
///
/// `!uncertain { value, min, max }` numbers read as their `value`, so a model
/// with uncertain inputs runs exactly as its base case.
pub fn parse_model_yaml(yaml: &str) -> Result<ModelInput, InputError> {
    if crate::uncertainty::mentions_tag(yaml) {
        let (tree, _) = parse_model_tree(yaml)?;
        return parse_model_value(tree);
    }
    deserialize_checked(serde_yaml::Deserializer::from_str(yaml))
}

/// Parse YAML into a tree with every `!uncertain` number replaced by its base
/// `value`, and return the uncertain inputs found. Parametric and uncertainty
/// runs edit this tree and build each run's model with [`parse_model_value`].
pub fn parse_model_tree(
    yaml: &str,
) -> Result<(serde_yaml::Value, Vec<crate::uncertainty::UncertainInput>), InputError> {
    let mut tree: serde_yaml::Value =
        serde_yaml::from_str(yaml).map_err(|e| InputError::ParseError(e.to_string()))?;
    let inputs = crate::uncertainty::extract_uncertain(&mut tree)
        .map_err(|e| InputError::ParseError(e.to_string()))?;
    Ok((tree, inputs))
}

/// Build a model from a YAML tree, with the same unknown-key check as
/// [`parse_model_yaml`].
pub fn parse_model_value(tree: serde_yaml::Value) -> Result<ModelInput, InputError> {
    deserialize_checked(tree)
}

fn deserialize_checked<'de, D: serde::Deserializer<'de>>(de: D) -> Result<ModelInput, InputError>
where
    D::Error: std::fmt::Display,
{
    let mut unknown: Vec<String> = Vec::new();
    let model: ModelInput = serde_ignored::deserialize(de, |path| unknown.push(path.to_string()))
        .map_err(|e| InputError::ParseError(e.to_string()))?;
    if !unknown.is_empty() {
        return Err(InputError::ParseError(format!(
            "unknown key{} (misspelt, or not supported by this version of OpenBSE): {}",
            if unknown.len() == 1 { "" } else { "s" },
            unknown.join(", ")
        )));
    }
    Ok(model)
}

/// Build a simulation graph from parsed model input.
///
/// `model_dir` is used to resolve relative file paths (e.g. ASHRAE 205
/// `a205_file` references) against the directory containing the model YAML.
/// When `None`, only absolute paths can be resolved.
pub fn build_graph_with_base(
    model: &ModelInput,
    model_dir: Option<&Path>,
) -> Result<SimulationGraph, InputError> {
    build_graph_impl(model, model_dir)
}

/// Build a simulation graph from parsed model input.
///
/// External file references (like `a205_file`) must be absolute paths;
/// use [`build_graph_with_base`] when relative paths should resolve
/// against the model YAML directory.
pub fn build_graph(model: &ModelInput) -> Result<SimulationGraph, InputError> {
    build_graph_impl(model, None)
}

fn resolve_input_path(model_dir: Option<&Path>, p: &str) -> std::path::PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = model_dir {
        base.join(path)
    } else {
        path.to_path_buf()
    }
}

fn build_graph_impl(
    model: &ModelInput,
    model_dir: Option<&Path>,
) -> Result<SimulationGraph, InputError> {
    let mut graph = SimulationGraph::new();

    // Build air loops
    for air_loop in &model.air_loops {
        let mut prev_node = None;

        for equipment in &air_loop.equipment {
            let node = match equipment {
                EquipmentInput::Fan(f) => {
                    let fan_type = f.fan_type()?;
                    // ── Mode 1: ASHRAE Standard 205 RS0003 file ─────────────
                    if let Some(path_str) = f.a205_file.as_ref() {
                        use openbse_components::fan_a205::FanA205;
                        let path = resolve_input_path(model_dir, path_str);
                        let rs0003 = openbse_a205::rs0003::Rs0003::load(&path).map_err(|e| {
                            InputError::ParseError(format!(
                                "fan '{}': failed to load a205_file {}: {}",
                                f.name,
                                path.display(),
                                e
                            ))
                        })?;
                        let design_flow = f.design_flow_rate.to_f64();
                        let load_sub = |field: &str, file: &Option<String>| {
                            file.as_ref().map(|p| {
                                let path = resolve_input_path(model_dir, p);
                                (field.to_string(), path)
                            })
                        };
                        let sub_err = |field: String, path: &Path, e: openbse_a205::A205Error| {
                            InputError::ParseError(format!(
                                "fan '{}': failed to load {} {}: {}",
                                f.name,
                                field,
                                path.display(),
                                e
                            ))
                        };
                        let motor = load_sub("motor_a205_file", &f.motor_a205_file)
                            .map(|(field, path)| {
                                openbse_a205::rs0005::Rs0005::load(&path)
                                    .map_err(|e| sub_err(field, &path, e))
                            })
                            .transpose()?;
                        let drive = load_sub("drive_a205_file", &f.drive_a205_file)
                            .map(|(field, path)| {
                                openbse_a205::rs0007::Rs0007::load(&path)
                                    .map_err(|e| sub_err(field, &path, e))
                            })
                            .transpose()?;
                        let vfd = load_sub("vfd_a205_file", &f.vfd_a205_file)
                            .map(|(field, path)| {
                                openbse_a205::rs0006::Rs0006::load(&path)
                                    .map_err(|e| sub_err(field, &path, e))
                            })
                            .transpose()?;
                        let mut fan = FanA205::from_rs0003_with_overrides(
                            &f.name,
                            rs0003,
                            f.pressure_rise,
                            design_flow.max(0.0),
                            f.motor_efficiency,
                            motor,
                            drive,
                            vfd,
                        )
                        .map_err(|e| {
                            InputError::ParseError(format!(
                                "fan '{}': failed to initialize from a205 data: {}",
                                f.name, e
                            ))
                        })?;
                        fan.submeter = f.submeter.clone();
                        if let Some(ref tag) = f.tag {
                            fan.tag = tag.clone();
                        }
                        graph.add_air_component(Box::new(fan))
                    } else {
                        let flow = f.design_flow_rate.to_f64();
                        let total_efficiency = f.motor_efficiency * f.impeller_efficiency;
                        let mut fan = match fan_type {
                            FanType::VAV => Fan::vav(
                                &f.name,
                                flow,
                                f.pressure_rise,
                                total_efficiency,
                                f.motor_efficiency,
                                f.motor_in_airstream_fraction,
                            ),
                            _ => Fan::constant_volume(
                                &f.name,
                                flow,
                                f.pressure_rise,
                                total_efficiency,
                                f.motor_efficiency,
                                f.motor_in_airstream_fraction,
                            ),
                        };
                        fan.fan_type = fan_type;
                        fan.air_density = f.air_density;
                        fan.submeter = f.submeter.clone();
                        if let Some(ref tag) = f.tag {
                            fan.tag = tag.clone();
                        }
                        if let Some(coeffs) = f.vav_coefficients {
                            fan.vav_coefficients = coeffs;
                        }
                        fan.speeds = f
                            .speeds
                            .iter()
                            .map(|s| (s.flow_fraction, s.power_fraction))
                            .collect();
                        graph.add_air_component(Box::new(fan))
                    }
                }
                EquipmentInput::HeatingCoil(c) => {
                    let cap = c.capacity.to_f64();
                    match c.source.as_str() {
                        "heat_pump" | "HeatPump" | "hp" => {
                            // Air-source heat pump DX heating coil
                            let rated_airflow = if c.rated_airflow > 0.0 {
                                c.rated_airflow
                            } else {
                                // Default: derive from capacity (500 CFM/ton ≈ 0.0568 m³/s per 3517W)
                                cap / 3517.0 * 0.0568
                            };
                            let mut coil = HeatPumpHeatingCoil::new(
                                &c.name,
                                cap,
                                c.cop,
                                rated_airflow,
                                c.setpoint,
                            );
                            if c.supplemental_capacity > 0.0 {
                                coil = coil.with_supplemental(c.supplemental_capacity);
                            }
                            if let Some(lockout) = c.lockout_temp {
                                coil = coil.with_lockout_temp(lockout);
                            }
                            // Look up optional performance curves by name
                            let cap_curve = c.cap_ft_curve.as_ref().and_then(|name| {
                                model
                                    .performance_curves
                                    .iter()
                                    .find(|pc| pc.name() == name)
                                    .cloned()
                            });
                            let eir_curve = c.eir_ft_curve.as_ref().and_then(|name| {
                                model
                                    .performance_curves
                                    .iter()
                                    .find(|pc| pc.name() == name)
                                    .cloned()
                            });
                            coil = coil.with_curves(cap_curve, eir_curve);
                            coil.submeter = c.submeter.clone();
                            graph.add_air_component(Box::new(coil))
                        }
                        "hot_water" | "HotWater" => {
                            let mut coil = HeatingCoil::hot_water(&c.name, cap, c.setpoint);
                            coil.rating = HotWaterRating {
                                water_inlet_temp: c.rated_water_inlet_temp,
                                water_outlet_temp: c.rated_water_outlet_temp,
                                air_inlet_temp: c.rated_air_inlet_temp,
                                air_outlet_temp: c.rated_air_outlet_temp,
                            };
                            coil.submeter = c.submeter.clone();
                            graph.add_air_component(Box::new(coil))
                        }
                        "gas" | "Gas" | "furnace" | "Furnace" => {
                            let mut coil = HeatingCoil::gas(&c.name, cap, c.setpoint, c.efficiency);
                            coil.submeter = c.submeter.clone();
                            coil.parasitic_electric_load = c.parasitic_electric_load;
                            let find = |name: &Option<String>| {
                                name.as_ref().and_then(|n| {
                                    model
                                        .performance_curves
                                        .iter()
                                        .find(|pc| pc.name() == n)
                                        .cloned()
                                })
                            };
                            coil.part_load_fuel = find(&c.hir_curve)
                                .map(PartLoadFuelCurve::HeatInputRatio)
                                .or_else(|| {
                                    find(&c.plf_curve).map(PartLoadFuelCurve::PartLoadFraction)
                                });
                            graph.add_air_component(Box::new(coil))
                        }
                        _ => {
                            let mut coil = HeatingCoil::electric(&c.name, cap, c.setpoint);
                            coil.efficiency = c.efficiency;
                            coil.submeter = c.submeter.clone();
                            graph.add_air_component(Box::new(coil))
                        }
                    }
                }
                EquipmentInput::CoolingCoil(c) => {
                    match c.source.as_str() {
                        "chilled_water" | "ChilledWater" | "chw" => {
                            // Chilled water cooling coil; its water side is sized
                            // with its plant loop after autosizing.
                            let mut coil =
                                CoolingCoilCHW::new(&c.name, c.capacity.to_f64(), c.setpoint);
                            coil.design_water_flow_rate = c.design_water_flow_rate;
                            coil.design_water_inlet_temp = c.design_water_inlet_temp;
                            coil.design_water_outlet_temp = c.design_water_outlet_temp;
                            coil.rated_air_flow = c.rated_airflow.to_f64().max(0.0);
                            coil.submeter = c.submeter.clone();
                            graph.add_air_component(Box::new(coil))
                        }
                        _ => {
                            // DX cooling coil (default).
                            //
                            // ── Mode 1: ASHRAE Standard 205 file (RS0004 or RS0002) ───────────
                            if let Some(path_str) = c.a205_file.as_ref() {
                                use openbse_components::cooling_coil_a205::CoolingCoilDXA205;
                                let path = resolve_input_path(model_dir, path_str);
                                // Accept either a raw RS0004 file or an RS0002
                                // unitary wrapper.  Peek at metadata.schema
                                // to choose the right loader.
                                let schema_id = openbse_a205::peek_schema(&path).map_err(|e| {
                                    InputError::ParseError(format!(
                                        "cooling coil '{}': failed to read a205_file {}: {}",
                                        c.name,
                                        path.display(),
                                        e
                                    ))
                                })?;
                                let rs0004 = match schema_id.as_str() {
                                    "RS0004" => openbse_a205::rs0004::Rs0004::load(&path)
                                        .map_err(|e| {
                                            InputError::ParseError(format!(
                                                "cooling coil '{}': failed to load a205_file {}: {}",
                                                c.name,
                                                path.display(),
                                                e
                                            ))
                                        })?,
                                    "RS0002" => openbse_a205::rs0002::Rs0002::load(&path)
                                        .map_err(|e| {
                                            InputError::ParseError(format!(
                                                "cooling coil '{}': failed to load a205_file (RS0002 wrapper) {}: {}",
                                                c.name,
                                                path.display(),
                                                e
                                            ))
                                        })?
                                        .into_dx_system(),
                                    other => {
                                        return Err(InputError::ParseError(format!(
                                            "cooling coil '{}': a205_file {} has unsupported schema '{}' (expected RS0004 or RS0002)",
                                            c.name,
                                            path.display(),
                                            other
                                        )));
                                    }
                                };
                                let mut coil =
                                    CoolingCoilDXA205::from_rs0004(&c.name, rs0004, c.setpoint)
                                        .map_err(|e| {
                                            InputError::ParseError(format!(
                                            "cooling coil '{}': failed to initialize from a205 data: {}",
                                            c.name, e
                                        ))
                                        })?;
                                coil.submeter = c.submeter.clone();
                                graph.add_air_component(Box::new(coil))
                            } else {
                                // ── Mode 2/3: polynomial / table-curve DX ─────────
                                let cap_curve = c.cap_ft_curve.as_ref().and_then(|name| {
                                    model
                                        .performance_curves
                                        .iter()
                                        .find(|pc| pc.name() == name)
                                        .cloned()
                                });
                                let eir_curve = c.eir_ft_curve.as_ref().and_then(|name| {
                                    model
                                        .performance_curves
                                        .iter()
                                        .find(|pc| pc.name() == name)
                                        .cloned()
                                });
                                let cap_fflow = c.cap_fflow_curve.as_ref().and_then(|name| {
                                    model
                                        .performance_curves
                                        .iter()
                                        .find(|pc| pc.name() == name)
                                        .cloned()
                                });
                                let eir_fflow = c.eir_fflow_curve.as_ref().and_then(|name| {
                                    model
                                        .performance_curves
                                        .iter()
                                        .find(|pc| pc.name() == name)
                                        .cloned()
                                });
                                let mut coil = CoolingCoilDX::new(
                                    &c.name,
                                    c.capacity.to_f64(),
                                    c.cop,
                                    c.shr,
                                    c.rated_airflow.to_f64(),
                                    c.setpoint,
                                )
                                .with_curves(cap_curve, eir_curve)
                                .with_fflow_curves(cap_fflow, eir_fflow)
                                .with_condenser_fan_power(c.condenser_fan_power)
                                .with_autocalculate_shr(c.autocalculate_shr);
                                coil.dry_coil_wet_bulb_iteration = c.dry_coil_wet_bulb_iteration;
                                if let Some(plf) = c.plf_curve.as_ref().and_then(|name| {
                                    model
                                        .performance_curves
                                        .iter()
                                        .find(|pc| pc.name() == name)
                                        .cloned()
                                }) {
                                    coil = coil.with_plf_curve(plf);
                                }
                                coil.submeter = c.submeter.clone();
                                graph.add_air_component(Box::new(coil))
                            }
                        }
                    }
                }
                EquipmentInput::CoolingCoilMultiSpeed(c) => {
                    use openbse_components::cooling_coil::{
                        CoolingCoilDX, CoolingCoilDXMultiSpeed,
                    };
                    let curve = |own: &Option<String>, coil: &Option<String>| {
                        own.as_ref().or(coil.as_ref()).and_then(|name| {
                            model
                                .performance_curves
                                .iter()
                                .find(|pc| pc.name() == name)
                                .cloned()
                        })
                    };
                    let stages = c
                        .speeds
                        .iter()
                        .enumerate()
                        .map(|(i, s)| {
                            let mut stage = CoolingCoilDX::new(
                                &format!("{} speed {}", c.name, i + 1),
                                s.rated_capacity,
                                s.cop,
                                s.shr,
                                s.rated_airflow,
                                c.setpoint,
                            )
                            .with_curves(
                                curve(&s.cap_ft_curve, &c.cap_ft_curve),
                                curve(&s.eir_ft_curve, &c.eir_ft_curve),
                            )
                            .with_fflow_curves(
                                curve(&s.cap_fflow_curve, &c.cap_fflow_curve),
                                curve(&s.eir_fflow_curve, &c.eir_fflow_curve),
                            )
                            .with_autocalculate_shr(c.autocalculate_shr);
                            stage.dry_coil_wet_bulb_iteration = true;
                            if let Some(plf) = curve(&s.plf_curve, &c.plf_curve) {
                                stage = stage.with_plf_curve(plf);
                            }
                            stage
                        })
                        .collect();
                    let mut coil =
                        CoolingCoilDXMultiSpeed::from_stages(&c.name, stages, c.setpoint);
                    coil.submeter = c.submeter.clone();
                    graph.add_air_component(Box::new(coil))
                }
                EquipmentInput::Wshp(w) => {
                    use openbse_components::wshp::WaterSourceHeatPump;
                    let mut wshp = WaterSourceHeatPump::new(
                        &w.name,
                        w.rated_cooling_capacity,
                        w.rated_heating_capacity,
                        w.cop_cooling,
                        w.cop_heating,
                        w.setpoint,
                    );
                    wshp.submeter = w.submeter.clone();
                    graph.add_air_component(Box::new(wshp))
                }
                EquipmentInput::Gshp(g) => {
                    use openbse_components::gshp::GroundSourceHeatPump;
                    let mut gshp = GroundSourceHeatPump::new(
                        &g.name,
                        g.rated_cooling_capacity.to_f64(),
                        g.rated_heating_capacity.to_f64(),
                        g.cop_cooling,
                        g.cop_heating,
                        g.outlet_temp_setpoint,
                        g.rated_airflow.to_f64(),
                    );
                    gshp.submeter = g.submeter.clone();
                    gshp.loop_depth = g.loop_depth;
                    gshp.ground_temp_source = match &g.ground_temp_source {
                        GroundTempSource::Auto => openbse_components::gshp::GroundTempSource::Auto,
                        GroundTempSource::EpwMonthly => {
                            openbse_components::gshp::GroundTempSource::EpwMonthly
                        }
                        GroundTempSource::Monthly(t) => {
                            openbse_components::gshp::GroundTempSource::Monthly(*t)
                        }
                    };
                    // Resolve optional performance curves
                    let resolve_curve = |name: &Option<String>| {
                        name.as_ref().and_then(|n| {
                            model
                                .performance_curves
                                .iter()
                                .find(|pc| pc.name() == n)
                                .cloned()
                        })
                    };
                    gshp.cooling_cap_ft = resolve_curve(&g.cooling_cap_ft);
                    gshp.cooling_eir_ft = resolve_curve(&g.cooling_eir_ft);
                    gshp.heating_cap_ft = resolve_curve(&g.heating_cap_ft);
                    gshp.heating_eir_ft = resolve_curve(&g.heating_eir_ft);
                    graph.add_air_component(Box::new(gshp))
                }
                EquipmentInput::HeatRecovery(hr) => {
                    // `validate_heat_recovery` rejects any other source.
                    let erv = match hr.source.as_str() {
                        // A runaround coil loop passes heat through a
                        // glycol loop and transfers no moisture.
                        "plate" | "plate_hx" | "runaround_coil" => HeatRecovery::plate_hx(
                            &hr.name,
                            hr.sensible_effectiveness,
                            hr.parasitic_power,
                        ),
                        _ => HeatRecovery::enthalpy_wheel(
                            &hr.name,
                            hr.sensible_effectiveness,
                            hr.latent_effectiveness,
                            hr.parasitic_power,
                        ),
                    };
                    let mut erv = erv;
                    erv.submeter = hr.submeter.clone();
                    erv.exhaust_flow_ratio = hr.exhaust_flow_ratio;
                    erv.cooling_sensible_effectiveness = hr.cooling_sensible_effectiveness;
                    graph.add_air_component(Box::new(erv))
                }
                EquipmentInput::Humidifier(h) => {
                    let mut hum = openbse_components::humidifier::Humidifier::new(
                        &h.name,
                        h.rated_power,
                        h.min_rh_setpoint,
                        h.zone_cooling_setpoint,
                    );
                    hum.submeter = h.submeter.clone();
                    hum.standby_power = h.standby_power;
                    if let Some(cap) = h.rated_capacity {
                        hum.rated_capacity =
                            openbse_components::humidifier::capacity_from_volume(cap);
                    }
                    // Served (control) zone → driver feeds back the live zone temp
                    // for the RH→w conversion (#60).
                    hum.served_zone = air_loop.zone_terminals.first().map(|zc| zc.zone.clone());
                    graph.add_air_component(Box::new(hum))
                }
                EquipmentInput::Duct(d) => {
                    let mut duct = openbse_components::duct::Duct::new(
                        &d.name,
                        d.length,
                        d.diameter,
                        d.u_value,
                        d.leakage_fraction,
                        &d.ambient_zone,
                    );
                    if let GroundSurfaceTemperatures::Monthly(m) =
                        &model.simulation.ground_surface_temperatures
                    {
                        duct.ground_temperatures = m.clone();
                    }
                    duct.submeter = d.submeter.clone();
                    graph.add_air_component(Box::new(duct))
                }
                EquipmentInput::EvapCooler(e) => {
                    let mut ec = openbse_components::evap_cooler::EvapCooler::new(&e.name, e.mode);
                    ec.submeter = e.submeter.clone();
                    ec.effectiveness = e.effectiveness;
                    ec.hx_effectiveness = e.hx_effectiveness;
                    ec.pump_power = e.pump_power;
                    ec.secondary_fan_power = e.secondary_fan_power;
                    ec.secondary_air_flow_ratio = e.secondary_air_flow_ratio;
                    graph.add_air_component(Box::new(ec))
                }
                EquipmentInput::ExternalAir(e) => {
                    let component = openbse_cosim::ExternalAirComponent::new(
                        &e.name,
                        e.command.clone(),
                        e.inputs.clone(),
                        e.outputs.clone(),
                    )
                    .with_working_dir(model_dir)
                    .with_timeout(e.timeout_s);
                    graph.add_air_component(Box::new(component))
                }
            };

            // Connect to previous component in sequence
            if let Some(prev) = prev_node {
                graph.connect_air(prev, node);
            }
            prev_node = Some(node);
        }

        // Build terminal boxes from zone connections.
        // Terminal boxes are air components that sit between the AHU supply duct
        // and each zone. They are connected after the last supply-side component.
        //
        // DualDuctBox is NOT added to the graph — blending is handled by the
        // signal builder (build_dual_duct_signals) using DualDuctBox objects
        // stored in LoopInfo.dd_boxes. No graph node is needed.
        for zc in &air_loop.zone_terminals {
            if let Some(ref terminal) = zc.terminal {
                // Skip dual-duct boxes — not graph components
                if matches!(terminal, TerminalInput::DualDuctBox(_)) {
                    continue;
                }
                let terminal_node = match terminal {
                    TerminalInput::VavBox(vb) => {
                        let reheat = match vb.reheat_type.as_str() {
                            "electric" | "Electric" => ReheatType::Electric,
                            "hot_water" | "HotWater" | "hw" => ReheatType::HotWater,
                            _ => ReheatType::None,
                        };
                        // A box without a reheat coil has no capacity to size.
                        let reheat_capacity = if matches!(reheat, ReheatType::None) {
                            0.0
                        } else {
                            vb.reheat_capacity.to_f64()
                        };
                        let mut box_component = VAVBox::new(
                            &vb.name,
                            &zc.zone,
                            vb.max_air_flow.to_f64(),
                            vb.min_flow_fraction,
                            reheat,
                            reheat_capacity,
                        );
                        box_component.submeter = vb.submeter.clone();
                        if let Some(t) = vb.max_reheat_temp {
                            box_component.max_reheat_temp = t;
                        }
                        match vb.max_reheat_fraction {
                            Some(f) => box_component.max_reheat_fraction = f,
                            None => box_component.max_reheat_fraction_autosize = true,
                        }
                        graph.add_air_component(Box::new(box_component))
                    }
                    TerminalInput::PfpBox(pb) => {
                        let mut box_component = PFPBox::new(
                            &pb.name,
                            &zc.zone,
                            pb.max_primary_flow.to_f64(),
                            pb.min_primary_fraction,
                            pb.secondary_fan_flow.to_f64(),
                            pb.reheat_capacity.to_f64(),
                        );
                        box_component.submeter = pb.submeter.clone();
                        if let Some(f) = pb.fan_on_flow_fraction {
                            box_component.fan_on_flow_fraction = f.clamp(0.0, 1.0);
                        }
                        graph.add_air_component(Box::new(box_component))
                    }
                    // DualDuctBox handled above via `continue` — unreachable here
                    TerminalInput::DualDuctBox(_) => unreachable!(),
                };

                // Connect terminal to the last supply-side component
                if let Some(prev) = prev_node {
                    graph.connect_air(prev, terminal_node);
                }
            }
        }
    }

    // Build plant loops
    for plant_loop in &model.plant_loops {
        let mut prev_node = None;

        for equipment in &plant_loop.supply_equipment {
            let node = match equipment {
                PlantEquipmentInput::Boiler(b) => {
                    let eff_curve = b.efficiency_curve.as_ref().and_then(|name| {
                        model
                            .performance_curves
                            .iter()
                            .find(|pc| pc.name() == name)
                            .cloned()
                    });
                    let mut boiler = Boiler::new(
                        &b.name,
                        b.capacity.to_f64(),
                        b.efficiency,
                        b.design_outlet_temp,
                        b.design_water_flow_rate.to_f64(),
                    )
                    .with_efficiency_curve(eff_curve)
                    .with_flow_mode(b.flow_mode.to_component(), None);
                    boiler.submeter = b.submeter.clone();
                    graph.add_plant_component(Box::new(boiler))
                }
                PlantEquipmentInput::Chiller(ci) => {
                    // ── Mode 1: ASHRAE Standard 205 binary/JSON file ─────────────
                    if let Some(path_str) = ci.a205_file.as_ref() {
                        let path = resolve_input_path(model_dir, path_str);
                        let rs0001 = openbse_a205::rs0001::Rs0001::load(&path).map_err(|e| {
                            InputError::ParseError(format!(
                                "chiller '{}': failed to load a205_file {}: {}",
                                ci.name,
                                path.display(),
                                e
                            ))
                        })?;
                        let chw_flow = if ci.design_chw_flow > 0.0 {
                            ci.design_chw_flow
                        } else {
                            0.0
                        };
                        let mut chiller = ChillerA205::from_rs0001(
                            &ci.name,
                            rs0001,
                            plant_loop.design_supply_temp,
                            chw_flow,
                        )
                        .map_err(|e| {
                            InputError::ParseError(format!(
                                "chiller '{}': failed to initialize from a205 data: {}",
                                ci.name, e
                            ))
                        })?;
                        chiller.submeter = ci.submeter.clone();
                        chiller.condenser_entering_temp = ci.condenser_entering_temp;
                        chiller.tower_approach = ci.tower_approach;
                        graph.add_plant_component(Box::new(chiller))
                    } else {
                        // ── Mode 2/3: polynomial coefficients or named curves ───────
                        let capacity = ci.capacity.to_f64();
                        let chw_flow = if ci.design_chw_flow <= 0.0 {
                            if capacity > 0.0 {
                                let t = openbse_psychrometrics::COLD_WATER_CONVERSION_TEMP;
                                capacity
                                    / (openbse_psychrometrics::water_cp(t)
                                        * 5.0
                                        * openbse_psychrometrics::water_rho(t))
                            } else {
                                0.005
                            }
                        } else {
                            ci.design_chw_flow
                        };
                        let is_water_cooled = ci.condenser_type == "water_cooled";
                        let mut chiller = AirCooledChiller::new(
                            &ci.name,
                            capacity,
                            ci.cop,
                            plant_loop.design_supply_temp,
                            chw_flow,
                        );
                        chiller.min_plr = ci.min_plr;
                        chiller.water_cooled = is_water_cooled;
                        chiller.condenser_entering_temp = ci.condenser_entering_temp;
                        chiller.tower_approach = ci.tower_approach;
                        chiller.model = ci.model;
                        chiller.design_condenser_flow = ci.design_condenser_flow;
                        chiller.min_unloading_ratio = ci.min_unloading_ratio;
                        chiller.heat_recovery =
                            ci.heat_recovery.as_ref().map(|hr| ChillerHeatRecovery {
                                leaving_setpoint: hr.leaving_setpoint,
                                design_flow: hr.design_flow,
                                capacity_fraction: hr.capacity_fraction,
                                inlet_high_limit: hr.inlet_high_limit,
                                heating_led: hr.heating_led,
                            });
                        if let Some(condenser_loop) = ci
                            .condenser_plant_loop
                            .as_deref()
                            .and_then(|n| model.plant_loops.iter().find(|pl| pl.name == n))
                        {
                            chiller.condenser_design_delta_t = condenser_loop.design_delta_t;
                        }

                        use openbse_components::performance_curve::{CurveType, PerformanceCurve};

                        // Helper: look up a named curve from the model's performance_curves section.
                        let named_curve = |name: &str| -> Option<PerformanceCurve> {
                            model
                                .performance_curves
                                .iter()
                                .find(|pc| pc.name() == name)
                                .cloned()
                        };

                        // CAPFT: prefer named reference, fall back to inline polynomial.
                        if let Some(name) = ci.capft_curve.as_ref() {
                            chiller.capft_curve = named_curve(name);
                            if chiller.capft_curve.is_none() {
                                return Err(InputError::ParseError(format!(
                                    "chiller '{}': capft_curve '{}' not found in performance_curves",
                                    ci.name, name
                                )));
                            }
                        } else if let Some(ref c) = ci.capft {
                            let ct = if c.coefficients.len() >= 6 {
                                CurveType::Biquadratic
                            } else {
                                CurveType::Quadratic
                            };
                            chiller.capft_curve = Some(PerformanceCurve::Polynomial {
                                name: format!("{}_capft", ci.name),
                                curve_type: ct,
                                coefficients: c.coefficients.clone(),
                                min_x: c.min_x,
                                max_x: c.max_x,
                                min_y: c.min_y,
                                max_y: c.max_y,
                                min_output: None,
                                max_output: None,
                            });
                        }

                        // EIRFT
                        if let Some(name) = ci.eirft_curve.as_ref() {
                            chiller.eirft_curve = named_curve(name);
                            if chiller.eirft_curve.is_none() {
                                return Err(InputError::ParseError(format!(
                                    "chiller '{}': eirft_curve '{}' not found in performance_curves",
                                    ci.name, name
                                )));
                            }
                        } else if let Some(ref c) = ci.eirft {
                            let ct = if c.coefficients.len() >= 6 {
                                CurveType::Biquadratic
                            } else {
                                CurveType::Quadratic
                            };
                            chiller.eirft_curve = Some(PerformanceCurve::Polynomial {
                                name: format!("{}_eirft", ci.name),
                                curve_type: ct,
                                coefficients: c.coefficients.clone(),
                                min_x: c.min_x,
                                max_x: c.max_x,
                                min_y: c.min_y,
                                max_y: c.max_y,
                                min_output: None,
                                max_output: None,
                            });
                        }

                        // EIRFPLR
                        if let Some(name) = ci.eirfplr_curve.as_ref() {
                            chiller.eirfplr_curve = named_curve(name);
                            if chiller.eirfplr_curve.is_none() {
                                return Err(InputError::ParseError(format!(
                                    "chiller '{}': eirfplr_curve '{}' not found in performance_curves",
                                    ci.name, name
                                )));
                            }
                        } else if let Some(ref c) = ci.eirfplr {
                            // Reformulated EIR: x = leaving condenser temp, y = PLR.
                            let ct = match (ci.model, c.coefficients.len()) {
                                (ChillerModel::ReformulatedEir, 10) => CurveType::Bicubic,
                                (ChillerModel::ReformulatedEir, 6) => CurveType::Biquadratic,
                                _ => CurveType::Quadratic,
                            };
                            let (min_y, max_y) = if ct == CurveType::Quadratic {
                                (0.0, 0.0)
                            } else {
                                (c.min_y, c.max_y)
                            };
                            chiller.eirfplr_curve = Some(PerformanceCurve::Polynomial {
                                name: format!("{}_eirfplr", ci.name),
                                curve_type: ct,
                                coefficients: c.coefficients.clone(),
                                min_x: c.min_x,
                                max_x: c.max_x,
                                min_y,
                                max_y,
                                min_output: None,
                                max_output: None,
                            });
                        }

                        chiller.submeter = ci.submeter.clone();
                        graph.add_plant_component(Box::new(chiller))
                    }
                }
                PlantEquipmentInput::Pump(p) => {
                    let mut pump = p.build(p.design_flow_rate.to_f64());
                    pump.submeter = p.submeter.clone();
                    graph.add_plant_component(Box::new(pump))
                }
                PlantEquipmentInput::CoolingTower(ct) => {
                    use openbse_components::cooling_tower::CoolingTower;
                    let mut tower = CoolingTower::new(
                        &ct.name,
                        ct.tower_type,
                        ct.design_water_flow.to_f64(),
                        ct.design_air_flow.unwrap_or(0.0),
                        ct.design_fan_power,
                        ct.design_inlet_water_temp.unwrap_or(35.0),
                        ct.design_approach.unwrap_or(3.9),
                        ct.design_range,
                    );
                    if let Some(curve) = ct.fan_power_curve {
                        tower.fan_power_curve = curve;
                    }
                    tower.submeter = ct.submeter.clone();
                    graph.add_plant_component(Box::new(tower))
                }
                PlantEquipmentInput::HeatExchanger(hx) => {
                    use openbse_components::heat_exchanger::WaterToWaterHX;
                    let hx_component = WaterToWaterHX::new(
                        &hx.name,
                        hx.effectiveness,
                        hx.design_flow_rate.to_f64(),
                        hx.control_mode,
                        hx.economizer_threshold,
                        &hx.source_loop,
                    );
                    graph.add_plant_component(Box::new(hx_component))
                }
                PlantEquipmentInput::ThermalStorage(ts) => {
                    let mut tes = openbse_components::thermal_storage::ThermalStorage::new(
                        &ts.name,
                        ts.tes_type,
                        ts.capacity_wh,
                        ts.max_charge_rate,
                        ts.max_discharge_rate,
                        ts.control_strategy,
                    );
                    tes.submeter = ts.submeter.clone();
                    tes.loss_ua = ts.loss_ua;
                    tes.ice_charge_cop_factor = ts.ice_charge_cop_factor;
                    tes.peak_hours = ts.peak_hours.clone();
                    graph.add_plant_component(Box::new(tes))
                }
                PlantEquipmentInput::ExternalPlant(e) => {
                    let component = openbse_cosim::ExternalPlantComponent::new(
                        &e.name,
                        e.command.clone(),
                        e.inputs.clone(),
                        e.outputs.clone(),
                    )
                    .with_working_dir(model_dir)
                    .with_timeout(e.timeout_s);
                    graph.add_plant_component(Box::new(component))
                }
            };

            if let Some(prev) = prev_node {
                graph.connect_water(prev, node);
            }
            prev_node = Some(node);
        }
    }

    // Compute simulation order
    graph
        .compute_simulation_order()
        .map_err(|e| InputError::GraphError(e.to_string()))?;

    Ok(graph)
}

/// Build controllers from parsed model input.
///
/// Returns a list of boxed Controller trait objects ready to use in the simulation.
pub fn build_controllers(model: &ModelInput) -> Vec<Box<dyn Controller>> {
    let mut controllers: Vec<Box<dyn Controller>> = Vec::new();

    // Resolve thermostats, expanding zone group references to individual zones.
    let resolved_thermostats = resolve_thermostats(model);

    // Each thermostat becomes a setpoint authority for its zones. It emits the
    // occupied + unoccupied heating/cooling setpoints; the HVAC engine computes
    // the supply response. Supply temps and design flows are NOT a thermostat
    // concern — they come from air-loop controls in the live engine.
    for tstat in &resolved_thermostats {
        let group = ZoneGroup {
            name: tstat.name.clone(),
            zones: tstat.zones.clone(),
            heating_setpoint: tstat.heating_setpoint,
            cooling_setpoint: tstat.cooling_setpoint,
            unoccupied_heating_setpoint: Some(tstat.unoccupied_heating_setpoint),
            unoccupied_cooling_setpoint: Some(tstat.unoccupied_cooling_setpoint),
            deadband: None,
        };

        let thermostat =
            ZoneThermostat::from_groups(&format!("{} Thermostat", tstat.name), vec![group]);
        controllers.push(Box::new(thermostat));
    }

    // Build explicit controls
    for control in &model.controls {
        match control {
            ControlInput::Setpoint(sp) => {
                let ctrl = SetpointController::air_setpoint(&sp.name, &sp.component, sp.value);
                controllers.push(Box::new(ctrl));
            }
            ControlInput::PlantLoopSetpoint(pls) => {
                let ctrl = PlantLoopSetpoint::new(&pls.name, &pls.loop_name, pls.supply_temp);
                controllers.push(Box::new(ctrl));
            }
        }
    }

    controllers
}

/// Build a building envelope from parsed model input.
///
/// Returns `None` if no zones or surfaces are defined (HVAC-only models).
pub fn build_envelope(
    model: &ModelInput,
    latitude: f64,
    longitude: f64,
    time_zone: f64,
    elevation: f64,
) -> Option<openbse_envelope::BuildingEnvelope> {
    if model.zones.is_empty() || model.surfaces.is_empty() {
        return None;
    }

    // Resolve top-level zone load objects into per-zone ZoneInput fields.
    // This bridges the new top-level input format with the existing runtime code
    // which reads zone.input.infiltration, zone.input.internal_gains, etc.
    let zones = resolve_zone_loads(model);

    let glazing_materials: std::collections::HashMap<String, openbse_envelope::GlazingMaterial> =
        model
            .glazing_materials
            .iter()
            .map(|m| (m.name.clone(), m.clone()))
            .collect();
    let mut window_constructions = model.window_constructions.clone();
    for w in &mut window_constructions {
        w.resolve_layers(&glazing_materials);
    }

    let mut env = openbse_envelope::BuildingEnvelope::from_input_full(
        model.materials.clone(),
        model.constructions.clone(),
        window_constructions,
        model.simple_constructions.clone(),
        model.f_factor_constructions.clone(),
        zones,
        model.surfaces.clone(),
        latitude,
        longitude,
        time_zone,
        elevation,
        model.simulation.solar_distribution,
    );

    // Set up schedule manager from model schedules
    env.schedule_manager = openbse_envelope::ScheduleManager::from_inputs(model.schedules.clone());

    env.set_daylighting(&model.daylighting_controls);

    // Set shading calculation mode from simulation settings
    env.shading_calculation = model.simulation.shading_calculation;

    // Set site terrain for wind profile calculations
    env.terrain = model.simulation.terrain;
    env.outside_convection = model.simulation.outside_convection_algorithm;
    log::info!(
        "Site terrain: {:?} (wind exp={:.2}, BL height={:.0}m)",
        env.terrain,
        env.terrain.wind_exp(),
        env.terrain.wind_bl_height()
    );

    // Set infiltration interaction mode
    env.infiltration_interaction = model.simulation.infiltration_interaction;
    if env.infiltration_interaction != openbse_envelope::InfiltrationInteraction::Basic {
        log::info!(
            "Infiltration interaction: {:?}",
            env.infiltration_interaction
        );
    }

    // Resolve shading surfaces and register them with the envelope
    // (always resolve geometry so it's ready if mode is switched at runtime)
    env.resolve_shading(&model.surfaces, &model.shading_surfaces);

    if env.shading_calculation == openbse_envelope::ShadingCalculation::Detailed {
        log::info!("Shading calculation: DETAILED (geometric shadow calculations enabled)");
        // Compute diffuse sky shading ratios using hemisphere sampling
        env.compute_diffuse_shading_ratios();
    } else {
        log::info!("Shading calculation: BASIC (all surfaces fully sunlit)");
    }

    // Build airflow network if configured
    if let Some(ref afn_config) = model.simulation.airflow_network {
        env.build_airflow_network(afn_config);
    }

    Some(env)
}

/// Each zone's floor area [m²]: the stated `floor_area`, or else the area of
/// its floor surfaces' vertices (the rule `BuildingEnvelope` applies), or 0.
fn zone_floor_areas(model: &ModelInput) -> std::collections::HashMap<String, f64> {
    model
        .zones
        .iter()
        .map(|zone| {
            if zone.floor_area > 0.0 {
                return (zone.name.clone(), zone.floor_area);
            }
            let floors: Vec<&[openbse_envelope::Point3D]> = model
                .surfaces
                .iter()
                .filter(|s| s.zone == zone.name)
                .filter(|s| s.surface_type == openbse_envelope::SurfaceType::Floor)
                .filter_map(|s| s.vertices.as_deref())
                .collect();
            let area = if floors.is_empty() {
                0.0
            } else {
                openbse_envelope::geometry::zone_floor_area(&floors).max(0.0)
            };
            (zone.name.clone(), area)
        })
        .collect()
}

/// A zone's design number of people: the count of every people gain already
/// resolved into it (E+ `TotOccupants`).
fn zone_design_occupants(zone: &openbse_envelope::ZoneInput) -> f64 {
    zone.internal_gains
        .iter()
        .map(|g| match g {
            openbse_envelope::InternalGainInput::People { count, .. } => *count,
            _ => 0.0,
        })
        .sum()
}

/// An equipment object's design level in one zone [W]: per floor area, per
/// person, or the stated power (E+ `setDesignLevel`).
fn equipment_design_level(
    equip: &openbse_envelope::EquipmentGainInput,
    zone: &openbse_envelope::ZoneInput,
) -> f64 {
    if let Some(wpa) = equip.watts_per_area {
        wpa * zone.floor_area
    } else if let Some(wpp) = equip.watts_per_person {
        wpp * zone_design_occupants(zone)
    } else {
        equip.power
    }
}

/// Resolve top-level zone load objects into per-zone `ZoneInput` fields.
///
/// For each top-level object (people, lights, equipment, infiltration,
/// ventilation, exhaust_fans, outdoor_air, ideal_loads), expand to the
/// zones listed in its `zones` field. The resolved data is merged into
/// the zone's existing fields (supporting both old embedded format and
/// new top-level format simultaneously).
fn resolve_zone_loads(model: &ModelInput) -> Vec<openbse_envelope::ZoneInput> {
    use openbse_envelope::zone::{
        ExhaustFanInput, IdealLoadsAirSystem, OutdoorAirInput, VentilationScheduleEntry,
    };
    use openbse_envelope::{InfiltrationInput, InternalGainInput};

    let mut zones = model.zones.clone();

    // Per-area loads resolve against each zone's floor area, which a zone
    // that states none takes from its floor surfaces.
    let floor_areas = zone_floor_areas(model);
    for zone in &mut zones {
        zone.floor_area = floor_areas.get(&zone.name).copied().unwrap_or(0.0);
    }

    // Build zone name → zone group names mapping for expansion
    let zone_group_map: std::collections::HashMap<String, Vec<String>> = model
        .zone_groups
        .iter()
        .map(|zg| (zg.name.clone(), zg.zones.clone()))
        .collect();

    // Helper: expand a zone list (which may contain zone group names) to individual zone names
    let expand_zones = |zone_refs: &[String]| -> Vec<String> {
        let mut result = Vec::new();
        for name in zone_refs {
            if let Some(group_zones) = zone_group_map.get(name) {
                result.extend(group_zones.clone());
            } else {
                result.push(name.clone());
            }
        }
        result
    };

    // Resolve top-level people → internal_gains (People variant)
    // Supports: count (absolute), people_per_area [people/m²], area_per_person [m²/person]
    for people in &model.people {
        let target_zones = expand_zones(&people.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                let count = if let Some(ppa) = people.people_per_area {
                    // people_per_area × floor_area = number of people
                    ppa * zone.floor_area
                } else if let Some(app) = people.area_per_person {
                    // floor_area / area_per_person = number of people
                    if app > 0.0 {
                        zone.floor_area / app
                    } else {
                        0.0
                    }
                } else {
                    people.count
                };
                zone.internal_gains.push(InternalGainInput::People {
                    count,
                    activity_level: people.activity_level,
                    sensible_fraction: people.sensible_fraction,
                    radiant_fraction: people.radiant_fraction,
                    schedule: people.schedule.clone(),
                    sensible_gain_per_person: people.sensible_gain_per_person,
                    latent_gain_per_person: people.latent_gain_per_person,
                });
            }
        }
    }

    // Resolve top-level lights → internal_gains (Lights variant)
    for lights in &model.lights {
        let target_zones = expand_zones(&lights.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                // If watts_per_area is specified, multiply by zone floor area
                let power = if let Some(wpf) = lights.watts_per_area {
                    wpf * zone.floor_area
                } else {
                    lights.power
                };
                zone.internal_gains.push(InternalGainInput::Lights {
                    power,
                    radiant_fraction: lights.radiant_fraction,
                    return_air_fraction: lights.return_air_fraction,
                    schedule: lights.schedule.clone(),
                    submeter: lights.submeter.clone(),
                });
            }
        }
    }

    // Resolve top-level equipment → internal_gains (Equipment variant). People
    // are resolved first, so a per-person level sees the zone's occupants.
    for equip in &model.equipment {
        let target_zones = expand_zones(&equip.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                zone.internal_gains.push(InternalGainInput::Equipment {
                    power: equipment_design_level(equip, zone),
                    radiant_fraction: equip.radiant_fraction,
                    lost_fraction: equip.lost_fraction,
                    latent_fraction: equip.latent_fraction,
                    schedule: equip.schedule.clone(),
                    submeter: equip.submeter.clone(),
                    fuel: equip.fuel,
                });
            }
        }
    }

    // Resolve top-level outdoor-controlled baseboards → internal_gains
    for bb in &model.outdoor_controlled_baseboards {
        for zone_name in &expand_zones(&bb.zones) {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                zone.internal_gains
                    .push(InternalGainInput::OutdoorControlledBaseboard {
                        capacity_at_low_temperature: bb.capacity_at_low_temperature,
                        low_temperature: bb.low_temperature,
                        capacity_at_high_temperature: bb.capacity_at_high_temperature,
                        high_temperature: bb.high_temperature,
                        radiant_fraction: bb.radiant_fraction,
                        schedule: bb.schedule.clone(),
                        submeter: bb.submeter.clone(),
                    });
            }
        }
    }

    // Resolve top-level IT equipment → internal_gains (identical to equipment for heat balance)
    // Auto-assign "datacenter" submeter if none specified.
    for equip in &model.equipment_it {
        let target_zones = expand_zones(&equip.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                let submeter = if equip.submeter == "General" {
                    "datacenter".to_string()
                } else {
                    equip.submeter.clone()
                };
                zone.internal_gains.push(InternalGainInput::Equipment {
                    power: equipment_design_level(equip, zone),
                    radiant_fraction: equip.radiant_fraction,
                    lost_fraction: equip.lost_fraction,
                    latent_fraction: equip.latent_fraction,
                    schedule: equip.schedule.clone(),
                    submeter,
                    fuel: equip.fuel,
                });
            }
        }
    }

    // Resolve DataCenterConfig IT loads → internal_gains (auto-generated IT equipment)
    for zone in zones.iter_mut() {
        if let Some(ref dc) = zone.data_center.clone() {
            let it_load_w: f64 = dc.it_load_w();
            if it_load_w > 0.0 {
                zone.internal_gains.push(InternalGainInput::Equipment {
                    power: it_load_w,
                    radiant_fraction: 0.0, // server exhaust is convective hot-air, not radiant
                    lost_fraction: 0.0,    // all heat stays in zone
                    latent_fraction: 0.0,  // servers produce sensible heat only
                    schedule: dc.it_load_schedule.clone(),
                    submeter: "datacenter".to_string(),
                    fuel: openbse_envelope::EquipmentFuel::Electricity,
                });
            }

            // DC lighting — default 5 W/m² per DataCenterConfig
            if let Some(lw_per_m2) = dc.lighting_w_per_m2 {
                let lighting_w = lw_per_m2 * zone.floor_area;
                if lighting_w > 0.0 {
                    zone.internal_gains.push(InternalGainInput::Lights {
                        power: lighting_w,
                        radiant_fraction: 0.32,
                        return_air_fraction: 0.0,
                        schedule: None,
                        submeter: "datacenter".to_string(),
                    });
                }
            }
        }
    }

    // Pre-compute exterior wall area per zone (needed for flow_per_exterior_wall_area)
    // Exterior wall area = sum of gross areas of all wall surfaces with outdoor boundary
    let exterior_wall_area: std::collections::HashMap<String, f64> = {
        let mut map: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        for surf in &model.surfaces {
            if surf.surface_type == openbse_envelope::SurfaceType::Wall
                && surf.boundary == openbse_envelope::BoundaryCondition::Outdoor
            {
                // Compute surface area from vertices if available, otherwise use area field
                let area = if let Some(ref verts) = surf.vertices {
                    if verts.len() >= 3 {
                        openbse_envelope::geometry::polygon_area(verts)
                    } else {
                        surf.area
                    }
                } else {
                    surf.area
                };
                *map.entry(surf.zone.clone()).or_insert(0.0) += area;
            }
        }
        map
    };

    // Resolve top-level infiltration
    // Supports: design_flow_rate, air_changes_per_hour, flow_per_floor_area, flow_per_exterior_wall_area
    for infil in &model.infiltration {
        let target_zones = expand_zones(&infil.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                // Resolve the specification method to design_flow_rate and/or air_changes_per_hour
                let (resolved_flow, resolved_ach) = if let Some(fpfa) = infil.flow_per_floor_area {
                    // flow_per_floor_area × floor_area = design_flow_rate [m³/s]
                    (fpfa * zone.floor_area, 0.0)
                } else if let Some(fpewa) = infil.flow_per_exterior_wall_area {
                    // flow_per_exterior_wall_area × ext_wall_area = design_flow_rate [m³/s]
                    let ext_area = exterior_wall_area.get(zone_name).copied().unwrap_or(0.0);
                    (fpewa * ext_area, 0.0)
                } else {
                    // Use explicit design_flow_rate or air_changes_per_hour
                    (infil.design_flow_rate, infil.air_changes_per_hour)
                };
                zone.infiltration.push(InfiltrationInput {
                    design_flow_rate: resolved_flow,
                    air_changes_per_hour: resolved_ach,
                    constant_coefficient: infil.constant_coefficient,
                    temperature_coefficient: infil.temperature_coefficient,
                    wind_coefficient: infil.wind_coefficient,
                    wind_squared_coefficient: infil.wind_squared_coefficient,
                    schedule: infil.schedule.clone(),
                    density_basis: infil.density_basis,
                });
            }
        }
    }

    // Resolve top-level ventilation
    // Supports: flow_rate, ach_rate, per_person, per_area, with combining_method (sum or max)
    for vent in &model.ventilation {
        let target_zones = expand_zones(&vent.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                // Resolve per_person and per_area into flow_rate using zone data
                let mut resolved_flow = vent.flow_rate;
                let resolved_ach = vent.ach_rate;

                // Compute per_person and per_area flow components
                let pp_flow = if let Some(pp) = vent.per_person {
                    pp * zone_design_occupants(zone)
                } else {
                    0.0
                };

                let pa_flow = if let Some(pa) = vent.per_area {
                    pa * zone.floor_area
                } else {
                    0.0
                };

                // Apply combining method
                if pp_flow > 0.0 || pa_flow > 0.0 {
                    let occupancy_based = match vent.combining_method {
                        openbse_envelope::VentilationCombiningMethod::Sum => pp_flow + pa_flow,
                        openbse_envelope::VentilationCombiningMethod::Maximum => {
                            pp_flow.max(pa_flow)
                        }
                    };
                    resolved_flow += occupancy_based;
                }

                zone.ventilation_schedule.push(VentilationScheduleEntry {
                    start_hour: vent.start_hour,
                    end_hour: vent.end_hour,
                    flow_rate: resolved_flow,
                    ach_rate: resolved_ach,
                    min_indoor_temp: vent.min_indoor_temp,
                    outdoor_temp_must_be_lower: vent.outdoor_temp_must_be_lower,
                    days: vent.days.clone(),
                });
            }
        }
    }

    // Resolve top-level exhaust fans
    for exhaust in &model.exhaust_fans {
        let target_zones = expand_zones(&exhaust.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                zone.exhaust_fan = Some(ExhaustFanInput {
                    tag: exhaust.tag.clone(),
                    flow_rate: exhaust.flow_rate,
                    pressure_rise: exhaust.pressure_rise,
                    total_efficiency: exhaust.total_efficiency,
                    motor_efficiency: exhaust.motor_efficiency,
                    motor_in_airstream_fraction: exhaust.motor_in_airstream_fraction,
                    schedule: exhaust.schedule.clone(),
                });
            }
        }
    }

    // Resolve top-level outdoor air
    for oa in &model.outdoor_air {
        let target_zones = expand_zones(&oa.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                zone.outdoor_air = Some(OutdoorAirInput {
                    per_person: oa.per_person,
                    per_area: oa.per_area,
                    absolute: oa.absolute,
                    ach: oa.ach,
                    oa_method: oa.oa_method.clone(),
                    exhaust_per_person: oa.exhaust_per_person,
                    exhaust_per_area: oa.exhaust_per_area,
                    exhaust_absolute: oa.exhaust_absolute,
                    exhaust_ach: oa.exhaust_ach,
                    exhaust_method: oa.exhaust_method.clone(),
                });
            }
        }
    }

    // Resolve top-level ideal loads
    for il in &model.ideal_loads {
        let target_zones = expand_zones(&il.zones);
        for zone_name in &target_zones {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == *zone_name) {
                zone.ideal_loads = Some(IdealLoadsAirSystem {
                    heating_setpoint: il.heating_setpoint,
                    cooling_setpoint: il.cooling_setpoint,
                    heating_capacity: il.heating_capacity,
                    cooling_capacity: il.cooling_capacity,
                });
                // Copy thermostat schedule (e.g., Case 640 nighttime setback)
                if !il.thermostat_schedule.is_empty() {
                    zone.thermostat_schedule = il.thermostat_schedule.clone();
                }
            }
        }
    }

    // Copy thermostat setback schedules onto their zones so the ideal-load
    // predictor sees the same hourly setpoints as the HVAC control (used by
    // real-HVAC cases such as ASHRAE 140 Section 10 HE220/HE230).
    let resolved_tstats = resolve_thermostats(model);
    for tstat in &resolved_tstats {
        for zone_name in expand_zones(&tstat.zones) {
            if let Some(zone) = zones.iter_mut().find(|z| z.name == zone_name) {
                if !tstat.thermostat_schedule.is_empty() {
                    zone.thermostat_schedule = tstat.thermostat_schedule.clone();
                }
                zone.setpoint_schedules = (
                    tstat.heating_setpoint_schedule.clone(),
                    tstat.cooling_setpoint_schedule.clone(),
                );
            }
        }
    }

    zones
}

/// Resolve thermostat definitions, expanding zone group references to
/// individual zone names.
///
/// Returns a flat list of resolved thermostat definitions with individual zone names.
pub fn resolve_thermostats(model: &ModelInput) -> Vec<openbse_envelope::ThermostatInput> {
    // Build zone group name → zone names mapping
    let zone_group_map: std::collections::HashMap<String, Vec<String>> = model
        .zone_groups
        .iter()
        .map(|zg| (zg.name.clone(), zg.zones.clone()))
        .collect();

    // Expand zone references (which may include zone group names)
    let expand_zones = |zone_refs: &[String]| -> Vec<String> {
        let mut result = Vec::new();
        for name in zone_refs {
            if let Some(group_zones) = zone_group_map.get(name) {
                result.extend(group_zones.clone());
            } else {
                result.push(name.clone());
            }
        }
        result
    };

    model
        .thermostats
        .iter()
        .map(|t| {
            let mut resolved = t.clone();
            resolved.zones = expand_zones(&t.zones);
            resolved
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("IO error: {0}")]
    IoError(String),
    #[error("YAML parse error: {0}")]
    ParseError(String),
    #[error("Graph construction error: {0}")]
    GraphError(String),
    #[error("Validation error: {0}")]
    ValidationError(String),
}

// ─── Model Validation ─────────────────────────────────────────────────────────
//
// Validates all cross-references in a parsed model: zone names, schedule names,
// construction names, etc.  Returns a list of diagnostics (warnings and errors)
// that should be written to an .err file.

/// Severity level for a diagnostic message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiagSeverity {
    /// Non-fatal issue (simulation continues but results may be wrong)
    Warning,
    /// Fatal issue (simulation should not proceed)
    Severe,
}

/// A single diagnostic message from model validation.
#[derive(Debug, Clone)]
pub struct DiagMessage {
    pub severity: DiagSeverity,
    pub message: String,
}

impl std::fmt::Display for DiagMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.severity {
            DiagSeverity::Warning => write!(f, "** Warning ** {}", self.message),
            DiagSeverity::Severe => write!(f, "** Severe  ** {}", self.message),
        }
    }
}

/// Result of model validation.
pub struct ValidationResult {
    pub diagnostics: Vec<DiagMessage>,
}

impl Default for ValidationResult {
    fn default() -> Self {
        Self::new()
    }
}

impl ValidationResult {
    pub fn new() -> Self {
        Self {
            diagnostics: Vec::new(),
        }
    }

    fn warn(&mut self, msg: String) {
        self.diagnostics.push(DiagMessage {
            severity: DiagSeverity::Warning,
            message: msg,
        });
    }

    fn severe(&mut self, msg: String) {
        self.diagnostics.push(DiagMessage {
            severity: DiagSeverity::Severe,
            message: msg,
        });
    }

    /// Add a warning found after validation (e.g. while initializing the
    /// envelope), so it is written to and counted in the `.err` file.
    pub fn push_warning(&mut self, msg: String) {
        self.warn(msg);
    }

    /// Add a severe error found after validation; see [`Self::push_warning`].
    pub fn push_severe(&mut self, msg: String) {
        self.severe(msg);
    }

    /// Number of severe errors.
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == DiagSeverity::Severe)
            .count()
    }

    /// Number of warnings.
    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == DiagSeverity::Warning)
            .count()
    }

    /// Format the full error file content (E+-style).
    pub fn to_err_file(&self) -> String {
        let mut lines = self.err_file_body();
        if self.error_count() > 0 {
            lines.push(format!(
                "**  Fatal  ** Simulation cancelled: {} severe error(s) found",
                self.error_count()
            ));
        } else {
            lines.push("** Summary ** Simulation can proceed".to_string());
        }
        lines.push(String::new());
        lines.join("\n")
    }

    /// The error file once the run has finished, with the run-time checks'
    /// findings (#160): severe errors found during the run do not cancel it,
    /// as in EnergyPlus, so the footer reports completion.
    pub fn to_err_file_completed(&self) -> String {
        let mut lines = self.err_file_body();
        lines.push(format!(
            "** Summary ** Simulation completed: {} warning(s), {} severe error(s)",
            self.warning_count(),
            self.error_count()
        ));
        lines.push(String::new());
        lines.join("\n")
    }

    fn err_file_body(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push("OpenBSE Error File".to_string());
        lines.push(format!(
            "Errors: {}, Warnings: {}",
            self.error_count(),
            self.warning_count()
        ));
        lines.push(String::new());
        for diag in &self.diagnostics {
            lines.push(diag.to_string());
        }
        lines
    }
}

/// Heat-recovery sources: a wheel moves heat and moisture; a plate exchanger
/// and a runaround coil loop move heat only, so a latent effectiveness on
/// them would be ignored.
fn validate_heat_recovery(model: &ModelInput, result: &mut ValidationResult) {
    let units = model
        .air_loops
        .iter()
        .flat_map(|al| al.equipment.iter().map(move |eq| (al, eq)));
    for (al, eq) in units {
        let EquipmentInput::HeatRecovery(hr) = eq else {
            continue;
        };
        let sensible_only = match hr.source.as_str() {
            "wheel" => false,
            "plate" | "plate_hx" | "runaround_coil" => true,
            other => {
                result.severe(format!(
                    "Heat recovery '{}' in air loop '{}': unknown source '{other}' \
                     (use wheel, plate or runaround_coil)",
                    hr.name, al.name
                ));
                continue;
            }
        };
        if sensible_only && hr.latent_effectiveness > 0.0 {
            result.severe(format!(
                "Heat recovery '{}' in air loop '{}': a {} transfers no moisture, \
                 so latent_effectiveness {} would be ignored; remove it or use \
                 source: wheel",
                hr.name, al.name, hr.source, hr.latent_effectiveness
            ));
        }
    }
}

/// A dual-duct loop splits into its two decks after the components that
/// carry the whole flow: heating coils run on the hot deck and cooling coils
/// on the cold deck, so nothing else may follow a coil. Its boxes control
/// temperature only.
fn validate_dual_duct_loops(model: &ModelInput, result: &mut ValidationResult) {
    for air_loop in &model.air_loops {
        if air_loop.detect_system_type() != AirLoopSystemType::DualDuct {
            continue;
        }
        let mut coil_seen = false;
        for eq in &air_loop.equipment {
            match eq {
                EquipmentInput::HeatingCoil(_)
                | EquipmentInput::CoolingCoil(_)
                | EquipmentInput::CoolingCoilMultiSpeed(_)
                | EquipmentInput::EvapCooler(_) => coil_seen = true,
                EquipmentInput::Wshp(_) | EquipmentInput::Gshp(_) => result.severe(format!(
                    "Heat pump '{}' in dual-duct loop '{}': each deck needs its own \
                     heating or cooling coil",
                    eq.name(),
                    air_loop.name
                )),
                // Runs on the outdoor air ahead of the mixing box.
                EquipmentInput::HeatRecovery(_) => {}
                _ if coil_seen => result.severe(format!(
                    "'{}' follows a deck coil in dual-duct loop '{}': list the fan and \
                     other shared components before the coils, where the loop splits \
                     into its hot and cold decks",
                    eq.name(),
                    air_loop.name
                )),
                _ => {}
            }
        }
        for zt in &air_loop.zone_terminals {
            let has_max_rh = model
                .zones
                .iter()
                .any(|z| z.name == zt.zone && z.max_relative_humidity.is_some());
            if has_max_rh {
                result.warn(format!(
                    "Zone '{}' sets max_relative_humidity but is served by dual-duct loop \
                     '{}': the mixing box controls temperature only, and the cold deck \
                     sets the supply humidity",
                    zt.zone, air_loop.name
                ));
            }
        }
    }
}

/// A water-source heat pump has no water side yet: its source temperature
/// would be a stand-in, not its loop's, so it is refused.
fn validate_no_wshp(model: &ModelInput, result: &mut ValidationResult) {
    for air_loop in &model.air_loops {
        for eq in &air_loop.equipment {
            if let EquipmentInput::Wshp(w) = eq {
                result.severe(format!(
                    "Water-source heat pump '{}' in air loop '{}': OpenBSE does not connect a \
                     WSHP to a water loop yet (#361), so it has no source temperature; use a \
                     gshp or a DX unit",
                    w.name, air_loop.name
                ));
            }
        }
    }
}

/// Fan coils, CRAC and CRAH units recirculate zone air: they have no
/// outdoor-air path, so a damper position on one would be ignored. Their
/// zones take outdoor air directly or from a DOAS.
fn validate_recirculating_loops(model: &ModelInput, result: &mut ValidationResult) {
    for air_loop in &model.air_loops {
        let system_type = air_loop.detect_system_type();
        let recirculates = matches!(
            system_type,
            AirLoopSystemType::Fcu | AirLoopSystemType::Crac | AirLoopSystemType::Crah
        );
        if recirculates && air_loop.minimum_damper_position().is_some_and(|p| p > 0.0) {
            result.severe(format!(
                "Air loop '{}' ({:?}) sets minimum_damper_position, but this unit \
                 recirculates zone air and mixes no outdoor air: give its zones \
                 outdoor_air (entering directly) or serve them with a DOAS",
                air_loop.name, system_type
            ));
        }
    }
}

/// Supply-temperature limits that the controls clamp between, or divide by the
/// span of, must be ordered: a minimum above its maximum would panic in
/// `f64::clamp`, and equal reset outdoor temperatures would divide by zero.
fn validate_supply_temp_limits(model: &ModelInput, result: &mut ValidationResult) {
    for al in &model.air_loops {
        let resets = [
            ("cooling_sat_reset", al.controls.cooling_sat_reset.as_ref()),
            ("heating_sat_reset", al.controls.heating_sat_reset.as_ref()),
        ];
        for (field, reset) in resets {
            let Some(reset) = reset else { continue };
            let (sat_min, sat_max) = match *reset {
                SatResetConfig::OaReset {
                    sat_min,
                    sat_max,
                    oa_low,
                    oa_high,
                } => {
                    if oa_low >= oa_high {
                        result.severe(format!(
                            "Air loop '{}': {field} oa_low ({oa_low}) must be below oa_high \
                             ({oa_high})",
                            al.name
                        ));
                    }
                    (sat_min, sat_max)
                }
                SatResetConfig::DemandReset {
                    sat_min, sat_max, ..
                }
                | SatResetConfig::SingleZone { sat_min, sat_max } => (sat_min, sat_max),
            };
            if sat_min > sat_max {
                result.severe(format!(
                    "Air loop '{}': {field} sat_min ({sat_min}) is above sat_max ({sat_max})",
                    al.name
                ));
            }
        }
        if let Some(r) = al.controls.economizer.as_ref().and_then(|e| e.load_reset) {
            if r.min_supply_temp > r.max_supply_temp {
                result.severe(format!(
                    "Air loop '{}': economizer load_reset min_supply_temp ({}) is above \
                     max_supply_temp ({})",
                    al.name, r.min_supply_temp, r.max_supply_temp
                ));
            }
        }
    }
}

/// Every named curve reference must name a curve in `performance_curves`:
/// a misspelt name would otherwise leave the component on its default curve
/// or constant efficiency.
fn validate_curve_names(model: &ModelInput, result: &mut ValidationResult) {
    let mut check = |owner: &str, name: &str, field: &str, curve: &Option<String>| {
        if let Some(c) = curve {
            if !model.performance_curves.iter().any(|pc| pc.name() == c) {
                result.severe(format!(
                    "{owner} '{name}': {field} '{c}' not found in performance_curves"
                ));
            }
        }
    };
    for al in &model.air_loops {
        for eq in &al.equipment {
            match eq {
                EquipmentInput::HeatingCoil(c) => {
                    check("Heating coil", &c.name, "cap_ft_curve", &c.cap_ft_curve);
                    check("Heating coil", &c.name, "eir_ft_curve", &c.eir_ft_curve);
                    check("Heating coil", &c.name, "plf_curve", &c.plf_curve);
                    check("Heating coil", &c.name, "hir_curve", &c.hir_curve);
                }
                EquipmentInput::CoolingCoil(c) => {
                    check("Cooling coil", &c.name, "cap_ft_curve", &c.cap_ft_curve);
                    check("Cooling coil", &c.name, "eir_ft_curve", &c.eir_ft_curve);
                    check("Cooling coil", &c.name, "plf_curve", &c.plf_curve);
                    check(
                        "Cooling coil",
                        &c.name,
                        "cap_fflow_curve",
                        &c.cap_fflow_curve,
                    );
                    check(
                        "Cooling coil",
                        &c.name,
                        "eir_fflow_curve",
                        &c.eir_fflow_curve,
                    );
                }
                EquipmentInput::CoolingCoilMultiSpeed(c) => {
                    let mut sets = vec![[
                        &c.cap_ft_curve,
                        &c.cap_fflow_curve,
                        &c.eir_ft_curve,
                        &c.eir_fflow_curve,
                        &c.plf_curve,
                    ]];
                    sets.extend(c.speeds.iter().map(|s| {
                        [
                            &s.cap_ft_curve,
                            &s.cap_fflow_curve,
                            &s.eir_ft_curve,
                            &s.eir_fflow_curve,
                            &s.plf_curve,
                        ]
                    }));
                    let fields = [
                        "cap_ft_curve",
                        "cap_fflow_curve",
                        "eir_ft_curve",
                        "eir_fflow_curve",
                        "plf_curve",
                    ];
                    for set in sets {
                        for (field, curve) in fields.iter().zip(set) {
                            check("Cooling coil", &c.name, field, curve);
                        }
                    }
                }
                EquipmentInput::Gshp(g) => {
                    check("GSHP", &g.name, "cooling_cap_ft", &g.cooling_cap_ft);
                    check("GSHP", &g.name, "cooling_eir_ft", &g.cooling_eir_ft);
                    check("GSHP", &g.name, "heating_cap_ft", &g.heating_cap_ft);
                    check("GSHP", &g.name, "heating_eir_ft", &g.heating_eir_ft);
                }
                _ => {}
            }
        }
    }
    for pl in &model.plant_loops {
        for eq in &pl.supply_equipment {
            match eq {
                PlantEquipmentInput::Boiler(b) => {
                    check("Boiler", &b.name, "efficiency_curve", &b.efficiency_curve);
                }
                PlantEquipmentInput::Chiller(c) => {
                    check("Chiller", &c.name, "capft_curve", &c.capft_curve);
                    check("Chiller", &c.name, "eirft_curve", &c.eirft_curve);
                    check("Chiller", &c.name, "eirfplr_curve", &c.eirfplr_curve);
                }
                _ => {}
            }
        }
    }
    for vrf in &model.vrf_systems {
        let ou = &vrf.outdoor_unit;
        for (field, curve) in [
            ("cooling_cap_ft", &ou.cooling_cap_ft),
            ("cooling_eir_ft", &ou.cooling_eir_ft),
            ("cooling_eir_fplr", &ou.cooling_eir_fplr),
            ("heating_cap_ft", &ou.heating_cap_ft),
            ("heating_eir_ft", &ou.heating_eir_ft),
            ("heating_eir_fplr", &ou.heating_eir_fplr),
            ("cooling_plf_fplr", &ou.cooling_plf_fplr),
            ("heating_plf_fplr", &ou.heating_plf_fplr),
        ] {
            check("VRF outdoor unit", &ou.name, field, curve);
        }
    }
    for dhw in &model.dhw_systems {
        let wh = &dhw.water_heater;
        check(
            "Water heater",
            &wh.name,
            "capacity_curve",
            &wh.capacity_curve,
        );
        check("Water heater", &wh.name, "cop_curve", &wh.cop_curve);
    }
    // A gas coil takes one part-load fuel form, not both.
    for al in &model.air_loops {
        for eq in &al.equipment {
            if let EquipmentInput::HeatingCoil(c) = eq {
                if c.plf_curve.is_some() && c.hir_curve.is_some() {
                    result.severe(format!(
                        "Heating coil '{}': give plf_curve or hir_curve, not both",
                        c.name
                    ));
                }
            }
        }
    }
}

/// A UPS efficiency curve must name a curve in `performance_curves`.
fn validate_ups_curves(model: &ModelInput, result: &mut ValidationResult) {
    let Some(dist) = model.electrical_distribution.as_ref() else {
        return;
    };
    for ups in &dist.ups {
        if let Some(name) = &ups.efficiency_curve {
            if !model.performance_curves.iter().any(|c| c.name() == name) {
                result.severe(format!(
                    "UPS '{}': efficiency_curve '{name}' not found in performance_curves",
                    ups.name
                ));
            }
        }
    }
}

/// A water panel without a stated `ua` is rated at its loop's design supply
/// temperature against E+'s rating air temperatures (18 °C for heating, 24 °C
/// for cooling); a loop on the wrong side of that delivers nothing.
fn validate_radiant_panel_rating(model: &ModelInput, result: &mut ValidationResult) {
    for rp in model.radiant_panels.iter().filter(|rp| rp.ua.is_none()) {
        let Some(pl) = rp
            .plant_loop
            .as_deref()
            .and_then(|l| model.plant_loops.iter().find(|pl| pl.name == l))
        else {
            continue;
        };
        let t = pl.design_supply_temp;
        let unusable = match rp.source {
            RadiantPanelSourceInput::HotWater => t <= 18.0,
            RadiantPanelSourceInput::ChilledWater => t >= 24.0,
            RadiantPanelSourceInput::Electric => false,
        };
        if unusable {
            result.severe(format!(
                "Radiant panel '{}' has no ua, so its capacity is rated at plant loop '{}''s \
                 design supply temperature ({t} °C) against 18 °C air for heating or 24 °C \
                 for cooling, where it delivers nothing: give it a ua",
                rp.name, pl.name
            ));
        }
    }
}

/// Validate all cross-references in a parsed model.
///
/// Checks that every zone name, zone group name, and schedule name referenced
/// by people, lights, equipment, infiltration, ventilation, exhaust fans,
/// outdoor air, ideal loads, thermostats, and air loop zone_terminals actually
/// exists in the model definitions, and that every surface and internal mass
/// names a defined construction of the right kind.
///
/// Returns a `ValidationResult` containing all warnings and errors found.
/// One air loop must serve zones of one multiplier. The run simulates one
/// instance of a multiplied zone with one instance of its loop, then multiplies
/// the energy, which can't represent a loop shared unevenly.
/// Daylighting controls: an existing zone, one control per zone, reference
/// points sharing at most the whole zone, and fractions in E+'s ranges.
fn validate_daylighting(model: &ModelInput, result: &mut ValidationResult) {
    let mut seen = std::collections::HashSet::new();
    for c in &model.daylighting_controls {
        let ctx = format!("Daylighting control '{}'", c.name);
        if !model.zones.iter().any(|z| z.name == c.zone) {
            result.severe(format!("{ctx}: zone '{}' does not exist", c.zone));
        }
        if !seen.insert(c.zone.as_str()) {
            result.severe(format!(
                "{ctx}: zone '{}' already has daylighting controls; give each zone one control \
                 with all its reference points",
                c.zone
            ));
        }
        if c.reference_points.is_empty() {
            result.severe(format!("{ctx}: it needs at least one reference point"));
        }
        let share: f64 = c.reference_points.iter().map(|p| p.fraction_of_zone).sum();
        if share > 1.0 + 1e-6 {
            result.severe(format!(
                "{ctx}: the reference points' fraction_of_zone add up to {share:.3}, more than 1"
            ));
        }
        for p in &c.reference_points {
            if !(p.fraction_of_zone > 0.0 && p.fraction_of_zone <= 1.0) {
                result.severe(format!(
                    "{ctx}: fraction_of_zone {} is outside (0, 1]",
                    p.fraction_of_zone
                ));
            }
            if p.illuminance_setpoint <= 0.0 {
                result.severe(format!(
                    "{ctx}: illuminance_setpoint {} lux must be above zero",
                    p.illuminance_setpoint
                ));
            }
        }
        for (field, v) in [
            (
                "minimum_input_power_fraction",
                c.minimum_input_power_fraction,
            ),
            (
                "minimum_light_output_fraction",
                c.minimum_light_output_fraction,
            ),
        ] {
            if !(0.0..=0.6).contains(&v) {
                result.severe(format!("{ctx}: {field} {v} is outside [0, 0.6]"));
            }
        }
        if c.stepped_control_steps == 0 {
            result.severe(format!("{ctx}: stepped_control_steps must be at least 1"));
        }
    }
}

/// Constant combined surface coefficients: positive, and an outside one only
/// on a face that sees the outdoors.
fn validate_combined_coefficients(model: &ModelInput, result: &mut ValidationResult) {
    for s in &model.surfaces {
        for (side, h) in [
            ("inside", s.inside_combined_coefficient),
            ("outside", s.outside_combined_coefficient),
        ] {
            if let Some(h) = h {
                if !(h.is_finite() && h > 0.0) {
                    result.severe(format!(
                        "Surface '{}': {side}_combined_coefficient must be positive, got {h}",
                        s.name
                    ));
                }
            }
        }
        if s.outside_combined_coefficient.is_some()
            && !matches!(s.boundary, openbse_envelope::BoundaryCondition::Outdoor)
        {
            result.severe(format!(
                "Surface '{}': outside_combined_coefficient applies only to an outdoor surface",
                s.name
            ));
        }
    }
}

fn validate_zone_multipliers(model: &ModelInput, result: &mut ValidationResult) {
    let multiplier = |name: &str| {
        model
            .zones
            .iter()
            .find(|z| z.name == name)
            .map_or(1, |z| z.zone_multiplier)
    };
    for air_loop in &model.air_loops {
        let mut multipliers: Vec<u32> = air_loop
            .zone_terminals
            .iter()
            .map(|t| multiplier(&t.zone))
            .collect();
        multipliers.sort_unstable();
        multipliers.dedup();
        if multipliers.len() > 1 {
            result.severe(format!(
                "Air loop '{}' serves zones with different zone_multiplier values {:?}: \
                 give each multiplier its own loop",
                air_loop.name, multipliers
            ));
        }
    }
    for system in &model.vrf_systems {
        let mut multipliers: Vec<u32> = system
            .indoor_units
            .iter()
            .map(|iu| multiplier(&iu.zone))
            .collect();
        multipliers.sort_unstable();
        multipliers.dedup();
        if multipliers.len() > 1 {
            result.severe(format!(
                "VRF system '{}' serves zones with different zone_multiplier values {:?}: \
                 give each multiplier its own system",
                system.outdoor_unit.name, multipliers
            ));
        }
    }
}

/// Every string under a key ending in `schedule`, with its path in the model.
/// Walking the serialized model covers every reference, including objects added
/// later: a hand-kept list had drifted to only five object types.
fn collect_schedule_refs(value: &serde_yaml::Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            let owner = map.get("name").and_then(|n| n.as_str());
            for (key, child) in map {
                let key = key.as_str().unwrap_or("");
                let child_path = match owner {
                    Some(name) => format!("{path} '{name}'.{key}"),
                    None => format!("{path}.{key}"),
                };
                match child.as_str() {
                    Some(name) if key.ends_with("schedule") => {
                        out.push((name.to_string(), child_path));
                    }
                    _ => collect_schedule_refs(child, &child_path, out),
                }
            }
        }
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                collect_schedule_refs(item, path, out);
            }
        }
        serde_yaml::Value::Tagged(tagged) => collect_schedule_refs(&tagged.value, path, out),
        _ => {}
    }
}

/// Reject references to undefined schedules and compact strings that don't
/// parse, and warn about values the [0, 1] clamp in `ScheduleInput::fraction`
/// would change. Schedules here are fractional multipliers by design (#66), so
/// out-of-range values aren't an error, but the clamp shouldn't be silent.
/// Thermostat setpoint schedules hold temperatures and are read unclamped.
fn validate_schedules(
    model: &ModelInput,
    schedule_names: &std::collections::HashSet<&str>,
    builtin_schedules: &std::collections::HashSet<&str>,
    result: &mut ValidationResult,
) {
    match serde_yaml::to_value(model) {
        Ok(value) => {
            let mut refs = Vec::new();
            collect_schedule_refs(&value, "", &mut refs);
            for (name, referrer) in refs {
                if !schedule_names.contains(name.as_str())
                    && !builtin_schedules.contains(name.as_str())
                {
                    result.severe(format!(
                        "Schedule '{name}' referenced by {referrer} not found in schedules"
                    ));
                }
            }
        }
        Err(e) => result.severe(format!("Could not check schedule references: {e}")),
    }

    // Thermostat setpoint schedules hold temperatures, read unclamped.
    let mut setpoint_schedules = std::collections::HashSet::new();
    for t in &model.thermostats {
        let named = [&t.heating_setpoint_schedule, &t.cooling_setpoint_schedule];
        if named.iter().any(|n| n.is_some()) && !t.thermostat_schedule.is_empty() {
            result.severe(format!(
                "Thermostat '{}': give either thermostat_schedule or setpoint schedules \
                 (heating_setpoint_schedule, cooling_setpoint_schedule), not both",
                t.name
            ));
        }
        setpoint_schedules.extend(named.into_iter().flatten().map(String::as_str));
    }

    for input in &model.schedules {
        let mut schedule = input.clone();
        if let Err(e) = schedule.resolve_compact() {
            result.severe(e);
            continue;
        }
        if setpoint_schedules.contains(schedule.name.as_str()) {
            continue;
        }
        let (min, max) = schedule
            .day_profiles()
            .flatten()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| {
                (lo.min(v), hi.max(v))
            });
        if min < 0.0 || max > 1.0 {
            result.warn(format!(
                "Schedule '{}' has values from {} to {}: schedules are fractions, so values \
                 are clamped to the range 0 to 1",
                schedule.name, min, max
            ));
        }
    }
}

/// Check material properties and construction layers. E+ requires conductivity,
/// density and specific heat on every massed material and rejects an unknown
/// layer name; a default or a dropped layer would change U and thermal mass with
/// no message.
fn validate_materials(model: &ModelInput, result: &mut ValidationResult) {
    let materials: std::collections::HashSet<&str> =
        model.materials.iter().map(|m| m.name.as_str()).collect();

    for m in &model.materials {
        for p in absorptance_problems(
            m.solar_absorptance,
            m.thermal_absorptance,
            Some(m.visible_absorptance),
        ) {
            result.severe(format!("Material '{}': {p}", m.name));
        }
        match m.thermal_resistance {
            Some(r) if r <= 0.0 => result.severe(format!(
                "Material '{}': thermal_resistance must be positive (got {})",
                m.name, r
            )),
            Some(_) => {}
            None => {
                for (field, value) in [
                    ("conductivity", m.conductivity),
                    ("density", m.density),
                    ("specific_heat", m.specific_heat),
                ] {
                    if value <= 0.0 {
                        result.severe(format!(
                            "Material '{}': {} is required and must be positive \
                             (or give thermal_resistance for a no-mass material)",
                            m.name, field
                        ));
                    }
                }
            }
        }
    }

    for c in &model.constructions {
        if c.layers.is_empty() {
            result.severe(format!("Construction '{}' has no layers", c.name));
        }
        for layer in &c.layers {
            if !materials.contains(layer.material.as_str()) {
                result.severe(format!(
                    "Material '{}' referenced by construction '{}' not found in materials",
                    layer.material, c.name
                ));
            }
            // A zero thickness would also zero a no-mass layer's R, which is
            // derived from thickness / (thickness / R) with a fallback at 0.
            if layer.thickness <= 0.0 {
                result.severe(format!(
                    "Construction '{}': layer '{}' needs a positive thickness (got {})",
                    c.name, layer.material, layer.thickness
                ));
            }
        }
    }

    let with_hamt_data: Vec<&str> = model
        .materials
        .iter()
        .filter(|m| {
            m.vapor_resistance_factor.is_some()
                || m.sorption_isotherm.is_some()
                || m.liquid_transport_coeff.is_some()
        })
        .map(|m| m.name.as_str())
        .collect();
    if !with_hamt_data.is_empty() {
        result.warn(format!(
            "Moisture (HAMT) inputs have no effect: the HAMT solver is not part of the \
             simulation and every surface uses CTF conduction (#64). Materials: {}",
            with_hamt_data.join(", ")
        ));
    }
}

/// Out-of-range surface absorptances, as E+ `Material` limits them: solar and
/// visible in [0, 1], thermal (long-wave) above 0 and at most 1. (E+ caps the
/// thermal absorptance at 0.99999; 1 is accepted here as a black surface.)
fn absorptance_problems(solar: f64, thermal: f64, visible: Option<f64>) -> Vec<String> {
    let mut problems = Vec::new();
    if !(0.0..=1.0).contains(&solar) {
        problems.push(format!("solar_absorptance {solar} must lie in [0, 1]"));
    }
    if !(thermal > 0.0 && thermal <= 1.0) {
        problems.push(format!("thermal_absorptance {thermal} must lie in (0, 1]"));
    }
    if let Some(v) = visible.filter(|v| !(0.0..=1.0).contains(v)) {
        problems.push(format!("visible_absorptance {v} must lie in [0, 1]"));
    }
    problems
}

/// A simple construction's U-factor is its conductance, so it must be
/// positive: zero or a negative value would make the wall an infinite
/// insulator or a heat pump. E+ `Material:NoMass` likewise needs a resistance
/// of at least 0.001 m²·K/W.
fn validate_simple_constructions(model: &ModelInput, result: &mut ValidationResult) {
    for c in &model.simple_constructions {
        let at = format!("Simple construction '{}'", c.name);
        if !(c.u_factor > 0.0 && c.u_factor.is_finite()) {
            result.severe(format!(
                "{at}: u_factor {} must be positive [W/(m²·K)]",
                c.u_factor
            ));
        }
        if !(c.thermal_capacity >= 0.0 && c.thermal_capacity.is_finite()) {
            result.severe(format!(
                "{at}: thermal_capacity {} must not be negative [J/(m²·K)]",
                c.thermal_capacity
            ));
        }
        for p in absorptance_problems(c.solar_absorptance, c.thermal_absorptance, None) {
            result.severe(format!("{at}: {p}"));
        }
        for (field, value) in [
            ("mass_conductivity", c.mass_conductivity),
            ("mass_density", c.mass_density),
        ] {
            if let Some(v) = value.filter(|v| v.is_nan() || *v <= 0.0) {
                result.severe(format!("{at}: {field} {v} must be positive"));
            }
        }
    }
}

/// EnergyPlus stops a run when a zone's heating setpoint is above its cooling
/// setpoint (`DualSetPointWithDeadBand`, ZoneTempPredictorCorrector); equal
/// setpoints, with no deadband, are allowed. Constant setpoints are checked
/// here; setpoints from named schedules are checked as the run reads them.
fn validate_setpoint_order(model: &ModelInput, result: &mut ValidationResult) {
    fn pair(result: &mut ValidationResult, at: &str, heat: f64, cool: f64) {
        if heat > cool {
            result.severe(format!(
                "{at}: heating setpoint {heat} °C is above the cooling setpoint {cool} °C"
            ));
        }
    }
    fn entries(
        result: &mut ValidationResult,
        at: &str,
        entries: &[openbse_envelope::zone::ThermostatScheduleEntry],
    ) {
        for (i, e) in entries.iter().enumerate() {
            let at = format!(
                "{at}: thermostat_schedule entry {} (hours {}-{})",
                i + 1,
                e.start_hour,
                e.end_hour
            );
            pair(result, &at, e.heating_setpoint, e.cooling_setpoint);
            // A ramp between two valid ends stays valid, so the ends suffice.
            if e.heating_setpoint_end.is_some() || e.cooling_setpoint_end.is_some() {
                pair(
                    result,
                    &format!("{at}, at its end"),
                    e.heating_setpoint_end.unwrap_or(e.heating_setpoint),
                    e.cooling_setpoint_end.unwrap_or(e.cooling_setpoint),
                );
            }
        }
    }

    for t in &model.thermostats {
        let at = format!("Thermostat '{}'", t.name);
        // A setpoint schedule replaces its constant, so the pair is checked
        // only when neither side is scheduled.
        if t.heating_setpoint_schedule.is_none() && t.cooling_setpoint_schedule.is_none() {
            pair(result, &at, t.heating_setpoint, t.cooling_setpoint);
        }
        pair(
            result,
            &format!("{at} (unoccupied)"),
            t.unoccupied_heating_setpoint,
            t.unoccupied_cooling_setpoint,
        );
        entries(result, &at, &t.thermostat_schedule);
        if t.design_day_heating_setpoints.is_some() || t.design_day_cooling_setpoints.is_some() {
            let hourly = |v: &Option<Vec<f64>>, i: usize, base: f64| {
                v.as_ref().and_then(|v| v.get(i).copied()).unwrap_or(base)
            };
            for i in 0..24 {
                let heat = hourly(&t.design_day_heating_setpoints, i, t.heating_setpoint);
                let cool = hourly(&t.design_day_cooling_setpoints, i, t.cooling_setpoint);
                if heat > cool {
                    pair(
                        result,
                        &format!("{at} design day, hour {}", i + 1),
                        heat,
                        cool,
                    );
                    break;
                }
            }
        }
    }
    for il in &model.ideal_loads {
        let at = format!("Ideal loads '{}'", il.name);
        pair(result, &at, il.heating_setpoint, il.cooling_setpoint);
        entries(result, &at, &il.thermostat_schedule);
    }
    for z in &model.zones {
        let at = format!("Zone '{}'", z.name);
        if let Some(il) = &z.ideal_loads {
            pair(
                result,
                &format!("{at} ideal loads"),
                il.heating_setpoint,
                il.cooling_setpoint,
            );
        }
        entries(result, &at, &z.thermostat_schedule);
        if let Some(r) = z
            .natural_ventilation
            .as_ref()
            .and_then(|nv| nv.setpoint_reset.as_ref())
        {
            pair(
                result,
                &format!("{at} natural ventilation setpoint_reset"),
                r.heating_setpoint,
                r.cooling_setpoint,
            );
        }
    }
}

/// Window constructions are simple glazing (U-factor and SHGC) or layered
/// glazing (`layers`), never both (#214). Layers alternate glass and gas
/// from outside to inside, with one to four glass layers, and name glazing
/// materials that exist. The retired pane fields are errors that point to
/// `layers`.
fn validate_window_constructions(model: &ModelInput, result: &mut ValidationResult) {
    let mut names = std::collections::HashSet::new();
    for m in &model.glazing_materials {
        if !names.insert(m.name.as_str()) {
            result.severe(format!("Glazing material '{}' is defined twice", m.name));
        }
        for p in m.problems() {
            result.severe(format!("Glazing material '{}': {p}", m.name));
        }
    }
    for w in &model.window_constructions {
        let name = &w.name;
        if w.has_retired_pane_fields() {
            result.severe(format!(
                "Window construction '{name}': the pane fields (pane_solar_transmittance, \
                 pane_solar_reflectance, num_panes, gap_width, pane_conductivity, \
                 pane_thickness, glass_emissivity) are replaced by `layers`: define each pane \
                 as a glazing material and list the panes and gas gaps from outside to inside"
            ));
            continue;
        }
        if w.layers.is_empty() {
            match (w.u_factor, w.shgc) {
                (Some(u), Some(shgc)) => {
                    if !(u > 0.0 && u <= 7.0) {
                        result.severe(format!(
                            "Window construction '{name}': u_factor {u} must lie in (0, 7] W/(m²·K)"
                        ));
                    }
                    if !(0.0..1.0).contains(&shgc) {
                        result.severe(format!(
                            "Window construction '{name}': shgc {shgc} must lie in [0, 1)"
                        ));
                    }
                    if let Some(vt) = w.visible_transmittance.filter(|v| !(0.0..=1.0).contains(v)) {
                        result.severe(format!(
                            "Window construction '{name}': visible_transmittance {vt} must lie \
                             in [0, 1]"
                        ));
                    }
                }
                _ => result.severe(format!(
                    "Window construction '{name}' needs u_factor and shgc, or layers"
                )),
            }
            continue;
        }
        if w.u_factor.is_some() || w.shgc.is_some() || w.visible_transmittance.is_some() {
            result.severe(format!(
                "Window construction '{name}' has layers and u_factor, shgc or \
                 visible_transmittance: a layered window's ratings follow from its layers, so \
                 give one or the other"
            ));
        }
        let n = w.layers.len();
        if n % 2 == 0 {
            result.severe(format!(
                "Window construction '{name}': layers must alternate glass and gas, starting \
                 and ending with glass"
            ));
        }
        if n.div_ceil(2) > openbse_envelope::glazing::MAX_LAYERS {
            result.severe(format!(
                "Window construction '{name}' has {} glass layers; at most {} are supported",
                n.div_ceil(2),
                openbse_envelope::glazing::MAX_LAYERS
            ));
        }
        for (i, l) in w.layers.iter().enumerate() {
            let at = format!("Window construction '{name}' layer {}", i + 1);
            if i % 2 == 0 {
                match &l.glazing {
                    Some(g) if l.gas.is_none() && l.gas_mixture.is_none() && l.width.is_none() => {
                        if !names.contains(g.as_str()) {
                            result.severe(format!(
                                "{at}: glazing material '{g}' not found in glazing_materials"
                            ));
                        }
                    }
                    _ => result.severe(format!(
                        "{at} must be a glass layer (`glazing` with a glazing material name only)"
                    )),
                }
                continue;
            }
            if l.glazing.is_some() || l.gas.is_some() == l.gas_mixture.is_some() {
                result.severe(format!(
                    "{at} must be a gas gap: `gas` or `gas_mixture`, with `width`"
                ));
                continue;
            }
            if !l.width.is_some_and(|w| w > 0.0) {
                result.severe(format!("{at}: gas gap width must be positive"));
            }
            if let Some(mix) = &l.gas_mixture {
                let total: f64 = mix.iter().map(|f| f.fraction).sum();
                if mix.is_empty() || mix.iter().any(|f| f.fraction <= 0.0) {
                    result.severe(format!("{at}: gas_mixture fractions must be positive"));
                } else if (total - 1.0).abs() > 1.0e-3 {
                    result.severe(format!(
                        "{at}: gas_mixture fractions add up to {total:.4}, not 1"
                    ));
                }
            }
        }
    }
}

/// A duct's ambient is "outdoor", "ground" or a zone (#235). A misspelt zone used
/// to run as an outdoor duct, with the heat lost to it dropped.
fn validate_duct_ambients(model: &ModelInput, result: &mut ValidationResult) {
    for al in &model.air_loops {
        for eq in &al.equipment {
            if let EquipmentInput::Duct(d) = eq {
                let z = d.ambient_zone.as_str();
                if z != "outdoor" && z != "ground" && !model.zones.iter().any(|m| m.name == z) {
                    result.severe(format!(
                        "Duct '{}': ambient_zone '{z}' is not 'outdoor', 'ground' or a zone",
                        d.name
                    ));
                }
            }
        }
    }
}

/// Co-simulation variable names must be ones the engine knows, and the
/// required outputs must be declared: an unknown input would be sent as
/// nothing useful and an unknown output would be ignored.
fn validate_cosim(model: &ModelInput, result: &mut ValidationResult) {
    use openbse_cosim::external_air::{AIR_INPUTS, AIR_OUTPUTS, AIR_REQUIRED_OUTPUTS};
    use openbse_cosim::external_plant::{PLANT_INPUTS, PLANT_OUTPUTS, PLANT_REQUIRED_OUTPUTS};
    use openbse_cosim::subprocess::unknown_names;
    let mut check = |kind: &str,
                     name: &str,
                     io: (&[String], &[String]),
                     known: (&[&str], &[&str]),
                     required: &[&str],
                     timeout_s: f64| {
        let (inputs, outputs) = io;
        for v in unknown_names(inputs, known.0) {
            result.severe(format!(
                "{kind} '{name}': unknown input '{v}' (known: {})",
                known.0.join(", ")
            ));
        }
        for v in unknown_names(outputs, known.1) {
            result.severe(format!(
                "{kind} '{name}': unknown output '{v}' (known: {})",
                known.1.join(", ")
            ));
        }
        for r in required.iter().filter(|r| !outputs.iter().any(|o| o == *r)) {
            result.severe(format!("{kind} '{name}': outputs must include '{r}'"));
        }
        if !(timeout_s > 0.0 && timeout_s.is_finite()) {
            result.severe(format!(
                "{kind} '{name}': timeout_s must be positive, got {timeout_s}"
            ));
        }
    };
    for al in &model.air_loops {
        for eq in &al.equipment {
            if let EquipmentInput::ExternalAir(e) = eq {
                check(
                    "external_air",
                    &e.name,
                    (&e.inputs, &e.outputs),
                    (AIR_INPUTS, AIR_OUTPUTS),
                    AIR_REQUIRED_OUTPUTS,
                    e.timeout_s,
                );
            }
        }
    }
    for pl in &model.plant_loops {
        for eq in &pl.supply_equipment {
            if let PlantEquipmentInput::ExternalPlant(e) = eq {
                check(
                    "external_plant",
                    &e.name,
                    (&e.inputs, &e.outputs),
                    (PLANT_INPUTS, PLANT_OUTPUTS),
                    PLANT_REQUIRED_OUTPUTS,
                    e.timeout_s,
                );
            }
        }
    }
}

/// A scheduled ventilation entry takes one flow, not two (#219). The ACH used to
/// be silently dropped when both were given.
fn validate_scheduled_ventilation(model: &ModelInput, result: &mut ValidationResult) {
    for z in &model.zones {
        for v in z
            .ventilation_schedule
            .iter()
            .filter(|v| v.flow_rate > 0.0 && v.ach_rate > 0.0)
        {
            result.severe(format!(
                "Zone '{}': a ventilation entry sets both flow_rate and ach_rate ({} to {} h); \
                 give one",
                z.name, v.start_hour, v.end_hour
            ));
        }
    }
}

/// Equipment and baseboard inputs E+ rejects (`GetInternalHeatGainsInput`,
/// `setDesignLevel`), plus one way to give the design level, and per-person
/// equipment on a zone with people (E+ only warns and uses 0 W; OpenBSE stops,
/// as it does for a per-area load on a zone without floor area).
fn validate_equipment_levels(model: &ModelInput, result: &mut ValidationResult) {
    use openbse_envelope::EquipmentFuel;
    let occupants: std::collections::HashMap<String, f64> = resolve_zone_loads(model)
        .iter()
        .map(|z| (z.name.clone(), zone_design_occupants(z)))
        .collect();
    let groups: std::collections::HashMap<&str, &[String]> = model
        .zone_groups
        .iter()
        .map(|g| (g.name.as_str(), g.zones.as_slice()))
        .collect();
    let members = |r: &String| -> Vec<String> {
        groups
            .get(r.as_str())
            .map_or_else(|| vec![r.clone()], |g| g.to_vec())
    };
    let equipment = model.equipment.iter().map(|e| ("Equipment", e));
    let it = model.equipment_it.iter().map(|e| ("IT equipment", e));
    for (kind, e) in equipment.chain(it) {
        let name = &e.name;
        let ways = [
            e.power != 0.0,
            e.watts_per_area.is_some(),
            e.watts_per_person.is_some(),
        ];
        if ways.iter().filter(|w| **w).count() > 1 {
            result.severe(format!(
                "{kind} '{name}': give one of power, watts_per_area and watts_per_person"
            ));
        }
        if e.fuel != EquipmentFuel::None && e.power < 0.0 {
            result.severe(format!(
                "{kind} '{name}': power {} W is negative; only fuel: none (unmetered) \
                 equipment may remove heat",
                e.power
            ));
        }
        if e.watts_per_area.is_some_and(|w| w < 0.0) {
            result.severe(format!("{kind} '{name}': watts_per_area is negative"));
        }
        if let Some(wpp) = e.watts_per_person {
            if wpp <= 0.0 {
                result.severe(format!(
                    "{kind} '{name}': watts_per_person must be positive"
                ));
            }
            for z in e.zones.iter().flat_map(members) {
                if occupants.get(&z).is_some_and(|n| *n <= 0.0) {
                    result.severe(format!(
                        "{kind} '{name}' is given per person, but zone '{z}' has no people"
                    ));
                }
            }
        }
        if kind == "IT equipment" && e.fuel != EquipmentFuel::Electricity {
            result.severe(format!(
                "IT equipment '{name}': fuel is {}; IT equipment is electric",
                e.fuel.key()
            ));
        }
    }
    for x in &model.exterior_equipment {
        if x.fuel == EquipmentFuel::None {
            result.severe(format!(
                "Exterior equipment '{}': fuel none meters nothing; give the fuel it draws",
                x.name
            ));
        }
        if x.power < 0.0 {
            result.severe(format!(
                "Exterior equipment '{}': power {} W is negative",
                x.name, x.power
            ));
        }
    }
    for b in &model.outdoor_controlled_baseboards {
        let name = &b.name;
        if b.capacity_at_low_temperature <= 0.0 || b.capacity_at_high_temperature < 0.0 {
            result.severe(format!(
                "Outdoor-controlled baseboard '{name}': capacity_at_low_temperature must be \
                 positive and capacity_at_high_temperature not negative"
            ));
        }
        if b.high_temperature <= b.low_temperature {
            result.severe(format!(
                "Outdoor-controlled baseboard '{name}': high_temperature ({} °C) must be above \
                 low_temperature ({} °C)",
                b.high_temperature, b.low_temperature
            ));
        }
        if !(0.0..=1.0).contains(&b.radiant_fraction) {
            result.severe(format!(
                "Outdoor-controlled baseboard '{name}': radiant_fraction must be within [0, 1]"
            ));
        }
    }
}

/// A gain's fractions are of its total (#186), so they can't add up to more.
fn check_gain_fractions(kind: &str, name: &str, sum: f64, result: &mut ValidationResult) {
    if sum > 1.0 + 1e-6 {
        result.severe(format!(
            "{kind} '{name}': radiant, lost, latent and return-air fractions are fractions of \
             the total and add up to {sum:.3}, more than 1"
        ));
    }
}

/// An explicit `shading_calculation: basic` makes the model's shading geometry
/// do nothing, which must not pass silently (#216).
fn warn_shading_geometry_ignored(model: &ModelInput, result: &mut ValidationResult) {
    let basic = model.simulation.shading_calculation == openbse_envelope::ShadingCalculation::Basic;
    let n_devices = model
        .surfaces
        .iter()
        .filter(|s| s.shading.is_some())
        .count();
    if basic && (n_devices > 0 || !model.shading_surfaces.is_empty()) {
        result.warn(format!(
            "simulation.shading_calculation is basic, so {} shading surface(s) and {n_devices} \
             window overhang/fin definition(s) have no effect",
            model.shading_surfaces.len()
        ));
    }
}

/// Interzone surfaces must pair one-to-one (#207). Also warns, as E+ does
/// (`SurfaceGeometry.cc`), when the two faces' layers aren't mirror images:
/// the wall is then a different element seen from each side.
/// A load given per floor area (people, lights, equipment, infiltration or
/// ventilation) needs a zone with a floor area, stated or from its floor
/// surfaces; on a zone with none it would silently be zero.
fn validate_per_area_loads(model: &ModelInput, result: &mut ValidationResult) {
    let areas = zone_floor_areas(model);
    let groups: std::collections::HashMap<&str, &[String]> = model
        .zone_groups
        .iter()
        .map(|g| (g.name.as_str(), g.zones.as_slice()))
        .collect();
    let mut check = |kind: &str, name: &str, zones: &[String], per_area: bool| {
        if !per_area {
            return;
        }
        for r in zones {
            let members = groups
                .get(r.as_str())
                .copied()
                .unwrap_or(std::slice::from_ref(r));
            for z in members {
                if areas.get(z).is_some_and(|a| *a <= 0.0) {
                    result.severe(format!(
                        "{kind} '{name}' is given per floor area, but zone '{z}' has no \
                         floor area: give the zone a floor_area or floor surfaces with vertices"
                    ));
                }
            }
        }
    };
    for p in &model.people {
        let per_area = p.people_per_area.is_some() || p.area_per_person.is_some();
        check("People", &p.name, &p.zones, per_area);
    }
    for l in &model.lights {
        check("Lights", &l.name, &l.zones, l.watts_per_area.is_some());
    }
    for e in model.equipment.iter().chain(&model.equipment_it) {
        check("Equipment", &e.name, &e.zones, e.watts_per_area.is_some());
    }
    for i in &model.infiltration {
        check(
            "Infiltration",
            &i.name,
            &i.zones,
            i.flow_per_floor_area.is_some(),
        );
    }
    for v in &model.ventilation {
        check("Ventilation", &v.name, &v.zones, v.per_area.is_some());
    }
}

fn validate_interzone_surfaces(model: &ModelInput, result: &mut ValidationResult) {
    let pairing = openbse_envelope::surface::pair_interzone_surfaces(&model.surfaces);
    for msg in pairing.errors {
        result.severe(msg);
    }
    let layers = |name: &str| {
        model
            .constructions
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.layers.as_slice())
    };
    for (i, pair) in pairing.pairs.iter().enumerate() {
        let Some(j) = *pair else { continue };
        if i > j {
            continue;
        }
        let (a, b) = (&model.surfaces[i], &model.surfaces[j]);
        let mirrored = match (layers(&a.construction), layers(&b.construction)) {
            (Some(x), Some(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .zip(y.iter().rev())
                        .all(|(p, q)| p.material == q.material)
            }
            _ => a.construction == b.construction,
        };
        if !mirrored {
            result.warn(format!(
                "Interzone surfaces '{}' and '{}': constructions '{}' and '{}' are not mirror \
                 images, so the two faces describe different walls",
                a.name, b.name, a.construction, b.construction
            ));
        }
    }
}

pub fn validate_model(model: &ModelInput) -> ValidationResult {
    let mut result = ValidationResult::new();

    // EnergyPlus `Timestep` (IDD: 1 to 60, "Must be evenly divisible into 60";
    // SimulationManager.cc GetProjectData). E+ snaps a bad value to 4 or to the
    // nearest divisor with a warning; we refuse it instead of running a model
    // other than the one written. 0 would give dt = 3600/0 and a run of no steps.
    let tph = model.simulation.timesteps_per_hour;
    if tph == 0 || 60 % tph != 0 {
        result.severe(format!(
            "simulation.timesteps_per_hour = {tph}: must divide evenly into 60 \
             (1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30 or 60), as EnergyPlus Timestep requires"
        ));
    }

    if let Some(dst) = &model.simulation.daylight_saving_time {
        for (field, text) in [("start", &dst.start), ("end", &dst.end)] {
            if let Err(e) = openbse_envelope::DstDate::parse(text) {
                result.severe(format!("simulation.daylight_saving_time.{field}: {e}"));
            }
        }
    }

    // ── Build lookup sets ──────────────────────────────────────────────────

    let zone_names: std::collections::HashSet<&str> =
        model.zones.iter().map(|z| z.name.as_str()).collect();

    let zone_group_map: std::collections::HashMap<&str, &[String]> = model
        .zone_groups
        .iter()
        .map(|zg| (zg.name.as_str(), zg.zones.as_slice()))
        .collect();

    let schedule_names: std::collections::HashSet<&str> =
        model.schedules.iter().map(|s| s.name.as_str()).collect();

    // Built-in schedules that are always available
    let builtin_schedules: std::collections::HashSet<&str> =
        ["always_on", "always_off"].iter().copied().collect();

    // ── Helper: validate a list of zone/zone-group references ──────────────

    let check_zone_refs = |refs: &[String],
                           obj_type: &str,
                           obj_name: &str,
                           result: &mut ValidationResult| {
        for name in refs {
            if zone_names.contains(name.as_str()) {
                continue; // valid zone
            }
            if let Some(group_zones) = zone_group_map.get(name.as_str()) {
                // Valid zone group — check that all zones in the group exist
                for gz in *group_zones {
                    if !zone_names.contains(gz.as_str()) {
                        result.severe(format!(
                            "Zone '{}' in zone_group '{}' (referenced by {} '{}') not found in zones list",
                            gz, name, obj_type, obj_name
                        ));
                    }
                }
            } else {
                result.severe(format!(
                    "Zone '{}' referenced by {} '{}' not found in zones list (and not a zone_group)",
                    name, obj_type, obj_name
                ));
            }
        }
    };

    validate_schedules(model, &schedule_names, &builtin_schedules, &mut result);
    validate_interzone_surfaces(model, &mut result);
    validate_daylighting(model, &mut result);
    validate_per_area_loads(model, &mut result);
    warn_shading_geometry_ignored(model, &mut result);
    validate_scheduled_ventilation(model, &mut result);
    validate_duct_ambients(model, &mut result);
    validate_window_constructions(model, &mut result);
    validate_simple_constructions(model, &mut result);
    validate_setpoint_order(model, &mut result);
    validate_cosim(model, &mut result);
    validate_curve_names(model, &mut result);

    // ── Validate people ────────────────────────────────────────────────────

    for p in &model.people {
        check_zone_refs(&p.zones, "People", &p.name, &mut result);
    }

    // ── Validate design days ───────────────────────────────────────────────

    for dd in &model.design_days {
        if dd.kind().is_none() {
            result.severe(format!(
                "Design day '{}': day_type '{}' must say either heating ('heat', 'winter') or \
                 cooling ('cool', 'summer')",
                dd.name, dd.day_type
            ));
        }
    }

    // ── Validate lights ────────────────────────────────────────────────────

    for l in &model.lights {
        check_zone_refs(&l.zones, "Lights", &l.name, &mut result);
        check_gain_fractions(
            "Lights",
            &l.name,
            l.radiant_fraction + l.return_air_fraction,
            &mut result,
        );
    }

    // ── Validate equipment ─────────────────────────────────────────────────

    for e in &model.equipment {
        check_zone_refs(&e.zones, "Equipment", &e.name, &mut result);
        check_gain_fractions(
            "Equipment",
            &e.name,
            e.radiant_fraction + e.lost_fraction + e.latent_fraction,
            &mut result,
        );
    }
    for b in &model.outdoor_controlled_baseboards {
        check_zone_refs(
            &b.zones,
            "Outdoor-controlled baseboard",
            &b.name,
            &mut result,
        );
    }
    validate_equipment_levels(model, &mut result);

    // ── Validate ground surface temperatures ───────────────────────────────

    if let GroundSurfaceTemperatures::Monthly(m) = &model.simulation.ground_surface_temperatures {
        let ground_temps = m.len();
        if ground_temps != 12 {
            result.severe(format!(
                "simulation.ground_surface_temperatures needs 12 monthly values, got {ground_temps}"
            ));
        }
    }

    // ── Validate water heater ambient zones ────────────────────────────────

    for dhw in &model.dhw_systems {
        let wh = &dhw.water_heater;
        if let Some(zone) = &wh.ambient_zone {
            if !zone_names.contains(zone.as_str()) {
                result.severe(format!(
                    "Zone '{}' referenced as ambient_zone by water heater '{}' not found in zones list",
                    zone, wh.name
                ));
            }
        }
        if let MainsTemperature::Correlation { correlation } = &dhw.mains_temperature {
            if correlation.annual_avg_temp.is_some() != correlation.max_monthly_delta.is_some() {
                result.severe(format!(
                    "DHW system '{}': mains correlation needs both annual_avg_temp and \
                     max_monthly_delta, or neither to use the weather file",
                    dhw.name
                ));
            }
        }
    }

    // ── Validate data-center server airflow ────────────────────────────────
    //
    // Server airflow sets the hot-aisle temperature the CRAC/CRAH sees. Real
    // servers move about 0.05–0.15 m³/s per kW (a 5–15 K rise); a value off
    // by a unit factor gives a rise of hundreds of kelvin (#62).
    for z in &model.zones {
        let Some(flow_per_kw) = z
            .data_center
            .as_ref()
            .and_then(|dc| dc.airflow_m3_per_s_per_kw)
        else {
            continue;
        };
        if flow_per_kw > 0.0 {
            let rise_k = 1000.0 / (flow_per_kw * 1.2 * 1006.0);
            if rise_k > 30.0 {
                result.warn(format!(
                    "Zone '{}': data_center airflow_m3_per_s_per_kw = {} gives a {:.0} K \
                     server air temperature rise; servers typically move 0.05-0.15 m3/s per kW",
                    z.name, flow_per_kw, rise_k
                ));
            }
        }
    }

    // ── Validate infiltration ──────────────────────────────────────────────

    for inf in &model.infiltration {
        check_zone_refs(&inf.zones, "Infiltration", &inf.name, &mut result);
    }

    // ── Validate ventilation ───────────────────────────────────────────────

    for v in &model.ventilation {
        check_zone_refs(&v.zones, "Ventilation", &v.name, &mut result);
    }

    // ── Validate exhaust fans ──────────────────────────────────────────────

    for ef in &model.exhaust_fans {
        check_zone_refs(&ef.zones, "ExhaustFan", &ef.name, &mut result);
    }

    // ── Validate outdoor air ───────────────────────────────────────────────

    for oa in &model.outdoor_air {
        check_zone_refs(&oa.zones, "OutdoorAir", &oa.name, &mut result);
    }

    // ── Validate ideal loads ───────────────────────────────────────────────

    for il in &model.ideal_loads {
        check_zone_refs(&il.zones, "IdealLoads", &il.name, &mut result);
    }

    // A zone takes one kind of HVAC: ideal loads would meet the whole load and
    // leave the other system idle, with its energy missing from the results.
    let mut ideal_zones: std::collections::HashSet<&str> = model
        .zones
        .iter()
        .filter(|z| z.ideal_loads.is_some())
        .map(|z| z.name.as_str())
        .collect();
    for il in &model.ideal_loads {
        for name in &il.zones {
            match zone_group_map.get(name.as_str()) {
                Some(group_zones) => ideal_zones.extend(group_zones.iter().map(String::as_str)),
                None => {
                    ideal_zones.insert(name.as_str());
                }
            }
        }
    }
    let other_hvac = model
        .air_loops
        .iter()
        .flat_map(|al| {
            al.zone_terminals
                .iter()
                .map(move |zc| (zc.zone.as_str(), "air loop", al.name.as_str()))
        })
        .chain(model.vrf_systems.iter().flat_map(|vrf| {
            vrf.indoor_units
                .iter()
                .map(move |iu| (iu.zone.as_str(), "VRF system", vrf.name.as_str()))
        }))
        .chain(
            model
                .radiant_panels
                .iter()
                .map(|rp| (rp.zone.as_str(), "radiant panel", rp.name.as_str())),
        );
    for (zone, kind, name) in other_hvac {
        if ideal_zones.contains(zone) {
            result.severe(format!(
                "Zone '{zone}' has ideal loads and is also served by {kind} '{name}'; \
                 a zone takes one or the other"
            ));
        }
    }

    // ── Validate thermostats ───────────────────────────────────────────────

    for t in &model.thermostats {
        check_zone_refs(&t.zones, "Thermostat", &t.name, &mut result);
        for (field, sched) in [
            (
                "design_day_heating_setpoints",
                &t.design_day_heating_setpoints,
            ),
            (
                "design_day_cooling_setpoints",
                &t.design_day_cooling_setpoints,
            ),
        ] {
            if let Some(values) = sched.as_ref().filter(|v| v.len() != 24) {
                result.severe(format!(
                    "Thermostat '{}' {} has {} values; it needs one per hour (24)",
                    t.name,
                    field,
                    values.len()
                ));
            }
        }
    }
    if model.simulation.sizing_averaging_window == Some(0) {
        result.severe("simulation sizing_averaging_window must be at least 1 timestep".to_string());
    }

    // ── Validate air loop zone_terminals ────────────────────────────────────

    for al in &model.air_loops {
        for zt in &al.zone_terminals {
            if !zone_names.contains(zt.zone.as_str()) {
                result.severe(format!(
                    "Zone '{}' in AirLoop '{}' zone_terminal not found in zones list",
                    zt.zone, al.name
                ));
            }
        }
    }

    // ── Validate air loop heating supply temperature ───────────────────────
    //
    // Single-zone, packaged terminal and dual-duct systems heat a zone only
    // with their supply air, held at `heating_supply_temp` (or ramped up to
    // it). At or below the zone's heating setpoint that air cannot heat the
    // zone: it goes under-heated and is even cooled when it calls for heat.
    // VAV and DOAS air is reheated or heated elsewhere, and fan coils set
    // their own heating target, so a low value is normal there. A supply air
    // reset moves the temperature at run time, so those loops are skipped.

    let thermostats = resolve_thermostats(model);
    let peak_heating_setpoint = |zone: &str| -> Option<f64> {
        thermostats
            .iter()
            .filter(|t| t.zones.iter().any(|z| z == zone))
            .flat_map(|t| {
                std::iter::once(t.heating_setpoint)
                    .chain(t.thermostat_schedule.iter().map(|e| e.heating_setpoint))
            })
            .reduce(f64::max)
    };
    for al in &model.air_loops {
        let heats_with_supply_air = matches!(
            al.detect_system_type(),
            AirLoopSystemType::PszAc
                | AirLoopSystemType::Ptac
                | AirLoopSystemType::Pthp
                | AirLoopSystemType::DualDuct
        );
        let has_heating = al.equipment.iter().any(|eq| {
            matches!(
                eq,
                EquipmentInput::HeatingCoil(_) | EquipmentInput::Gshp(_) | EquipmentInput::Wshp(_)
            )
        });
        let reset = al.controls.heating_sat_reset.is_some()
            || matches!(
                al.controls.cooling_sat_reset,
                Some(SatResetConfig::SingleZone { .. })
            );
        if !heats_with_supply_air || !has_heating || reset {
            continue;
        }
        let supply = al.controls.heating_supply_temp;
        let unheatable: Vec<String> = al
            .zone_terminals
            .iter()
            .filter_map(|zt| {
                let setpoint = peak_heating_setpoint(&zt.zone)?;
                (supply <= setpoint).then(|| format!("'{}' ({:.1} °C)", zt.zone, setpoint))
            })
            .collect();
        if !unheatable.is_empty() {
            let (zones, those) = if unheatable.len() == 1 {
                ("zone", "that zone")
            } else {
                ("zones", "those zones")
            };
            result.warn(format!(
                "AirLoop '{}' heating_supply_temp ({:.1} °C) is not above the heating setpoint \
                 of {zones} {}, so its supply air cannot heat {those}. Raise \
                 heating_supply_temp above the setpoint, or heat the zone another way",
                al.name,
                supply,
                unheatable.join(", ")
            ));
        }
    }

    // ── Validate plant loop connections ────────────────────────────────────

    crate::plant::validate_plant_connections(model, &mut result);
    crate::plant::validate_chiller_models(model, &mut result);
    crate::plant::validate_pumps(model, &mut result);
    crate::plant::validate_plant_operation(model, &mut result);
    crate::plant::validate_thermal_storage(model, &mut result);
    crate::plant::validate_cooling_towers(model, &mut result);

    // ── Validate construction references ───────────────────────────────────
    //
    // The envelope looks a surface's construction up by name and, when none
    // matches, falls back to a placeholder (U = 5.0 opaque, U = 3.0 and
    // SHGC = 0.7 glazed), so a misspelt name used to run with made-up physics.
    // Windows are looked up only among window constructions and other
    // surfaces only among the opaque kinds, so the wrong kind is just as lost.

    let window_construction_names: std::collections::HashSet<&str> = model
        .window_constructions
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let opaque_construction_names: std::collections::HashSet<&str> = model
        .constructions
        .iter()
        .map(|c| c.name.as_str())
        .chain(model.simple_constructions.iter().map(|c| c.name.as_str()))
        .chain(model.f_factor_constructions.iter().map(|c| c.name.as_str()))
        .collect();

    let check_construction =
        |name: &str, is_window: bool, referrer: &str, result: &mut ValidationResult| {
            let (wanted, other, wanted_kind) = if is_window {
                (
                    &window_construction_names,
                    &opaque_construction_names,
                    "window_constructions",
                )
            } else {
                (
                    &opaque_construction_names,
                    &window_construction_names,
                    "constructions, simple_constructions or f_factor_constructions",
                )
            };
            if wanted.contains(name) {
                return;
            }
            if name.is_empty() {
                result.severe(format!(
                    "{} has no construction: give one, or add a `standard:` block with \
                     `envelope:` to build it from a standard's tables",
                    referrer
                ));
                return;
            }
            if other.contains(name) {
                result.severe(format!(
                    "Construction '{}' referenced by {} is the wrong kind: it must be \
                     defined in {}",
                    name, referrer, wanted_kind
                ));
            } else {
                result.severe(format!(
                    "Construction '{}' referenced by {} not found in {}",
                    name, referrer, wanted_kind
                ));
            }
        };

    for s in &model.surfaces {
        let is_window = s.surface_type == openbse_envelope::SurfaceType::Window;
        let referrer = format!("surface '{}'", s.name);
        check_construction(&s.construction, is_window, &referrer, &mut result);
    }
    for z in &model.zones {
        for im in &z.internal_mass {
            let referrer = format!("internal_mass of zone '{}'", z.name);
            check_construction(&im.construction, false, &referrer, &mut result);
        }
    }

    validate_materials(model, &mut result);
    validate_zone_multipliers(model, &mut result);
    validate_combined_coefficients(model, &mut result);
    validate_dual_duct_loops(model, &mut result);
    validate_heat_recovery(model, &mut result);
    validate_recirculating_loops(model, &mut result);
    validate_ups_curves(model, &mut result);
    validate_supply_temp_limits(model, &mut result);
    validate_no_wshp(model, &mut result);
    validate_radiant_panel_rating(model, &mut result);

    // ── Validate window shading controls ───────────────────────────────────

    for wc in &model.window_constructions {
        let Some(ctrl) = &wc.shading_control else {
            continue;
        };
        match &ctrl.shade {
            Some(shade) => {
                for problem in shade.problems() {
                    result.severe(format!(
                        "Window construction '{}' shading_control shade: {problem}",
                        wc.name
                    ));
                }
            }
            None if ctrl.blind_shgc.is_none() => result.severe(format!(
                "Window construction '{}' shading_control needs blind_shgc or a shade block",
                wc.name
            )),
            None => {}
        }
    }

    // ── Validate surface winding ───────────────────────────────────────────
    //
    // The engine reverses these surfaces itself; reporting them here puts the
    // warning in the .err file, where input problems are read.
    let mut surfaces = model.surfaces.clone();
    for (name, fix) in openbse_envelope::surface::orient_surfaces(&mut surfaces) {
        result.warn(fix.message(&name));
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_terminal_reheat_capacity_is_autosized() {
        // E+ water and electric reheat coils default to autosize; an omitted
        // capacity must not become a 0 W coil that never reheats.
        let vav: TerminalInput = serde_yaml::from_str(
            "{type: vav_box, name: B, max_air_flow: autosize, reheat_type: hot_water}",
        )
        .unwrap();
        let pfp: TerminalInput = serde_yaml::from_str(
            "{type: pfp_box, name: P, max_primary_flow: autosize, secondary_fan_flow: 0.2}",
        )
        .unwrap();
        match (vav, pfp) {
            (TerminalInput::VavBox(v), TerminalInput::PfpBox(p)) => {
                assert!(v.reheat_capacity.is_autosize());
                assert!(p.reheat_capacity.is_autosize());
            }
            _ => panic!("wrong terminal types"),
        }
    }

    #[test]
    fn validation_reports_reversed_window() {
        // The window's vertices run west to east seen from the north, so it
        // faces south while its wall faces north.
        let yaml = r#"
simulation: {}
weather_files: []
simple_constructions:
  - {name: C, u_factor: 0.5}
window_constructions:
  - {name: G, u_factor: 2.0, shgc: 0.4}
zones:
  - name: Room
surfaces:
  - {name: Floor, zone: Room, type: floor, construction: C, vertices: [{x: 0, y: 0, z: 0}, {x: 0, y: 5, z: 0}, {x: 6, y: 5, z: 0}, {x: 6, y: 0, z: 0}]}
  - {name: Roof, zone: Room, type: roof, construction: C, vertices: [{x: 0, y: 0, z: 3}, {x: 6, y: 0, z: 3}, {x: 6, y: 5, z: 3}, {x: 0, y: 5, z: 3}]}
  - {name: North Wall, zone: Room, type: wall, construction: C, vertices: [{x: 6, y: 5, z: 0}, {x: 0, y: 5, z: 0}, {x: 0, y: 5, z: 3}, {x: 6, y: 5, z: 3}]}
  - {name: North Window, zone: Room, type: window, construction: G, parent_surface: North Wall, vertices: [{x: 1, y: 5, z: 1}, {x: 5, y: 5, z: 1}, {x: 5, y: 5, z: 2}, {x: 1, y: 5, z: 2}]}
"#;
        let model = parse_model_yaml(yaml).unwrap();
        let validation = validate_model(&model);
        assert_eq!(validation.error_count(), 0, "{}", validation.to_err_file());
        let report = validation.to_err_file();
        assert!(report.contains("'North Window'"), "{report}");
        assert!(!report.contains("'North Wall':"), "{report}");
    }

    /// A model with one wall, one window and one internal mass, whose
    /// construction names are supplied by the caller.
    fn construction_ref_model(wall: &str, window: &str, mass: &str) -> ModelInput {
        parse_model_yaml(&format!(
            r#"
simulation: {{}}
weather_files: []
materials:
  - {{name: M, conductivity: 1.0, density: 2000, specific_heat: 900}}
constructions:
  - {{name: Layered, layers: [{{material: M, thickness: 0.1}}]}}
simple_constructions:
  - {{name: Simple, u_factor: 0.5}}
f_factor_constructions:
  - {{name: Slab, f_factor: 0.7}}
window_constructions:
  - {{name: Glass, u_factor: 2.0, shgc: 0.4}}
zones:
  - name: Room
    internal_mass:
      - {{construction: {mass}, area: 10}}
surfaces:
  - {{name: Wall, zone: Room, type: wall, construction: {wall}, area: 10, azimuth: 180}}
  - {{name: Window, zone: Room, type: window, construction: {window}, parent_surface: Wall, area: 2, azimuth: 180}}
"#
        ))
        .unwrap()
    }

    #[test]
    fn validation_accepts_every_construction_kind() {
        for opaque in ["Layered", "Simple", "Slab"] {
            let validation = validate_model(&construction_ref_model(opaque, "Glass", opaque));
            assert_eq!(
                validation.error_count(),
                0,
                "{opaque}: {}",
                validation.to_err_file()
            );
        }
    }

    #[test]
    fn validation_rejects_undefined_construction() {
        // Each of these used to run with a placeholder U-factor.
        let validation = validate_model(&construction_ref_model("Missing", "NoGlass", "NoMass"));
        assert_eq!(validation.error_count(), 3, "{}", validation.to_err_file());
        let report = validation.to_err_file();
        assert!(
            report.contains("Construction 'Missing' referenced by surface 'Wall' not found"),
            "{report}"
        );
        assert!(
            report.contains("Construction 'NoGlass' referenced by surface 'Window' not found"),
            "{report}"
        );
        assert!(
            report.contains("Construction 'NoMass' referenced by internal_mass of zone 'Room'"),
            "{report}"
        );
    }

    /// An air loop serving one zone held at 21 °C in heating.
    fn heating_supply_model(system: &str, heating_supply_temp: f64) -> ModelInput {
        parse_model_yaml(&format!(
            r#"
simulation: {{}}
weather_files: []
zones:
  - name: Kitchen
thermostats:
  - {{name: Stat, zones: [Kitchen], heating_setpoint: 21.0, cooling_setpoint: 24.0}}
air_loops:
  - name: CAV_KITCHEN
    system_type: {system}
    controls:
      heating_supply_temp: {heating_supply_temp}
    equipment:
      - {{type: heating_coil, name: Coil, source: electric, capacity: 10000, setpoint: 35.0}}
      - {{type: fan, name: Fan, source: constant_volume, design_flow_rate: 1.0, pressure_rise: 500.0}}
    zone_terminals:
      - zone: Kitchen
"#
        ))
        .unwrap()
    }

    fn material_diagnostics(materials_and_constructions: &str) -> ValidationResult {
        let model = parse_model_yaml(&format!(
            "simulation: {{}}\nweather_files: []\n{materials_and_constructions}"
        ))
        .unwrap();
        let mut result = ValidationResult::new();
        validate_materials(&model, &mut result);
        result
    }

    #[test]
    fn material_requires_all_three_thermal_properties() {
        let result = material_diagnostics(
            "materials:\n- {name: m, conductivity: 1.0, specific_heat: 900}\n",
        );
        assert_eq!(result.error_count(), 1);
        assert!(result.diagnostics[0].message.contains("density"));
        // A no-mass material needs only its resistance.
        let result = material_diagnostics("materials:\n- {name: m, thermal_resistance: 2.0}\n");
        assert_eq!(result.error_count(), 0);
        let result = material_diagnostics("materials:\n- {name: m, thermal_resistance: 0.0}\n");
        assert_eq!(result.error_count(), 1);
    }

    #[test]
    fn material_absorptances_must_lie_in_range() {
        let base = "materials:\n- {name: m, conductivity: 1.0, density: 2000, specific_heat: 900";
        let errors =
            |extra: &str| material_diagnostics(&format!("{base}{extra}}}\n")).error_count();
        assert_eq!(errors(""), 0);
        assert_eq!(errors(", solar_absorptance: 1.2"), 1);
        assert_eq!(errors(", thermal_absorptance: 0.0"), 1);
        assert_eq!(errors(", visible_absorptance: -0.1"), 1);
    }

    fn simple_construction_errors(fields: &str) -> Vec<String> {
        let model = parse_model_yaml(&format!(
            "simulation: {{}}\nweather_files: []\nsimple_constructions:\n- {{name: w{fields}}}\n"
        ))
        .unwrap();
        let mut result = ValidationResult::new();
        validate_simple_constructions(&model, &mut result);
        result.diagnostics.into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn simple_construction_needs_positive_u_factor() {
        assert!(simple_construction_errors(", u_factor: 0.5, thermal_capacity: 1000").is_empty());
        for u in ["-0.5", "0.0", ".nan", ".inf"] {
            let errors = simple_construction_errors(&format!(", u_factor: {u}"));
            assert_eq!(errors.len(), 1, "u_factor {u}: {errors:?}");
            assert!(errors[0].contains("u_factor"));
        }
        let errors = simple_construction_errors(
            ", u_factor: 0.5, thermal_capacity: -1, solar_absorptance: 1.5, mass_density: 0",
        );
        assert_eq!(errors.len(), 3, "{errors:?}");
    }

    fn setpoint_errors(yaml: &str) -> Vec<String> {
        let model =
            parse_model_yaml(&format!("simulation: {{}}\nweather_files: []\n{yaml}")).unwrap();
        let mut result = ValidationResult::new();
        validate_setpoint_order(&model, &mut result);
        result.diagnostics.into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn heating_setpoint_above_cooling_is_an_error() {
        let tstat = |fields: &str| {
            setpoint_errors(&format!(
                "thermostats:\n- {{name: t, zones: [z]{fields}}}\n"
            ))
        };
        assert!(tstat("").is_empty());
        // Equal setpoints (no deadband) are allowed, as in EnergyPlus.
        assert!(tstat(", heating_setpoint: 22, cooling_setpoint: 22").is_empty());
        let errors = tstat(", heating_setpoint: 25, cooling_setpoint: 24");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("Thermostat 't'") && errors[0].contains("above"));
        assert_eq!(tstat(", unoccupied_heating_setpoint: 30").len(), 1);
        // A scheduled side replaces the constant, so the constants aren't compared.
        assert!(tstat(
            ", heating_setpoint: 25, cooling_setpoint: 24, heating_setpoint_schedule: s"
        )
        .is_empty());
        let errors = tstat(
            ", thermostat_schedule: [{start_hour: 1, end_hour: 6, heating_setpoint: 15, \
             cooling_setpoint: 30, heating_setpoint_end: 31}]",
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("at its end"));
        let mut dd = vec!["21"; 24];
        dd[7] = "26";
        let errors = tstat(&format!(
            ", design_day_heating_setpoints: [{}]",
            dd.join(", ")
        ));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("hour 8"));

        let errors = setpoint_errors(
            "ideal_loads:\n- {name: il, zones: [z], heating_setpoint: 28, cooling_setpoint: 27}\n",
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    fn schedule_diagnostics(extra: &str) -> ValidationResult {
        validate_model(
            &parse_model_yaml(&format!("simulation: {{}}\nweather_files: []\n{extra}")).unwrap(),
        )
    }

    fn window_errors(yaml: &str) -> usize {
        let model: ModelInput =
            serde_yaml::from_str(&format!("simulation: {{}}\nweather_files: []\n{yaml}")).unwrap();
        let mut r = ValidationResult::new();
        validate_window_constructions(&model, &mut r);
        r.error_count()
    }

    const CLEAR: &str = "glazing_materials:\n  - {name: C, thickness: 0.003, solar_transmittance: \
                         0.834, solar_reflectance_front: 0.075, solar_reflectance_back: 0.075}\n";

    #[test]
    fn window_constructions_are_simple_or_layered() {
        let w = |fields: &str| {
            window_errors(&format!(
                "{CLEAR}window_constructions:\n  - {{name: W{fields}}}\n"
            ))
        };
        assert_eq!(w(", u_factor: 2.0, shgc: 0.4"), 0, "simple");
        assert_eq!(w(", u_factor: 2.0"), 1, "simple needs both");
        assert_eq!(w(""), 1, "nothing");
        assert_eq!(w(", layers: [{glazing: C}]"), 0, "one pane");
        let double = ", layers: [{glazing: C}, {gas: argon, width: 0.012}, {glazing: C}]";
        assert_eq!(w(double), 0);
        assert_eq!(w(&format!("{double}, u_factor: 2.0")), 1, "both");
        assert_eq!(
            w(", layers: [{glazing: C}, {gas: air, width: 0.012}]"),
            1,
            "ends in gas"
        );
        assert_eq!(w(", layers: [{glazing: X}]"), 1, "unknown glazing");
        assert_eq!(
            w(", layers: [{glazing: C}, {gas: air}, {glazing: C}]"),
            1,
            "no width"
        );
        assert_eq!(
            w(
                ", layers: [{glazing: C}, {gas_mixture: [{gas: argon, fraction: 0.9}, \
               {gas: air, fraction: 0.05}], width: 0.01}, {glazing: C}]"
            ),
            1,
            "fractions"
        );
        let five = ", layers: [{glazing: C}, {gas: air, width: 0.01}, {glazing: C}, {gas: air, \
                    width: 0.01}, {glazing: C}, {gas: air, width: 0.01}, {glazing: C}, {gas: air, \
                    width: 0.01}, {glazing: C}]";
        assert_eq!(w(five), 1, "five panes");
        assert_eq!(
            w(", u_factor: 2.0, shgc: 0.4, num_panes: 2"),
            1,
            "retired pane field"
        );
    }

    #[test]
    fn glazing_materials_are_checked() {
        let bad = "glazing_materials:\n  - {name: G, thickness: 0.003, solar_transmittance: 0.8, \
                   solar_reflectance_front: 0.3, solar_reflectance_back: 0.1, \
                   infrared_transmittance: 0.1}\n";
        // τ + ρ_front > 1, and long-wave transmittance not modelled.
        assert_eq!(window_errors(bad), 2);
        assert_eq!(window_errors(CLEAR), 0);
    }

    #[test]
    fn gain_fractions_over_one_are_severe() {
        let mut result = ValidationResult::new();
        check_gain_fractions("Equipment", "ok", 1.0, &mut result);
        assert_eq!(result.error_count(), 0);
        check_gain_fractions("Equipment", "bad", 1.2, &mut result);
        assert_eq!(result.error_count(), 1);
    }

    #[test]
    fn shading_defaults_to_detailed_and_basic_warns_about_ignored_geometry() {
        let mut model: ModelInput =
            serde_yaml::from_str("simulation: {}\nweather_files: []\n").unwrap();
        assert_eq!(
            model.simulation.shading_calculation,
            openbse_envelope::ShadingCalculation::Detailed
        );
        model
            .shading_surfaces
            .push(openbse_envelope::ShadingSurfaceInput {
                name: "tree".into(),
                vertices: vec![],
                solar_transmittance: 0.0,
            });
        let mut result = ValidationResult::new();
        warn_shading_geometry_ignored(&model, &mut result);
        assert_eq!(result.warning_count(), 0);
        model.simulation.shading_calculation = openbse_envelope::ShadingCalculation::Basic;
        warn_shading_geometry_ignored(&model, &mut result);
        assert_eq!(result.warning_count(), 1);
    }

    /// A 6 × 5 m zone that states no floor area, with per-area people, lights,
    /// equipment and infiltration.
    fn per_area_model(floor: &str) -> ModelInput {
        parse_model_yaml(&format!(
            "simulation: {{}}\nweather_files: []\n\
             zones:\n- {{name: Room}}\n\
             surfaces:\n{floor}\
             people:\n- {{name: P, zones: [Room], area_per_person: 6.0, activity_level: 120.0}}\n\
             lights:\n- {{name: L, zones: [Room], watts_per_area: 10.0}}\n\
             equipment:\n- {{name: E, zones: [Room], watts_per_area: 5.0}}\n\
             infiltration:\n- {{name: I, zones: [Room], flow_per_floor_area: 0.001}}\n"
        ))
        .unwrap()
    }

    /// A constant combined coefficient is positive, and an outside one needs
    /// an outdoor face.
    #[test]
    fn combined_coefficients_are_validated() {
        let ok = per_area_model(
            "- {name: F, zone: Room, type: floor, construction: C, boundary: outdoor, \
             inside_combined_coefficient: 3.7, outside_combined_coefficient: 5.2, \
             vertices: [{x: 0, y: 0, z: 0}, {x: 0, y: 5, z: 0}, {x: 6, y: 5, z: 0}, {x: 6, y: 0, z: 0}]}\n",
        );
        let text = validate_model(&ok).to_err_file();
        assert!(!text.contains("combined_coefficient"), "{text}");
        let bad = per_area_model(
            "- {name: F, zone: Room, type: floor, construction: C, boundary: adiabatic, \
             inside_combined_coefficient: -1.0, outside_combined_coefficient: 5.2, \
             vertices: [{x: 0, y: 0, z: 0}, {x: 0, y: 5, z: 0}, {x: 6, y: 5, z: 0}, {x: 6, y: 0, z: 0}]}\n",
        );
        let errors = validate_model(&bad).to_err_file();
        for expected in [
            "inside_combined_coefficient must be positive",
            "outside_combined_coefficient applies only to an outdoor surface",
        ] {
            assert!(errors.contains(expected), "{expected}: {errors}");
        }
    }

    /// Daylighting controls need an existing zone, reference points that
    /// share at most the whole zone, and fractions within E+'s ranges.
    #[test]
    fn daylighting_controls_are_validated() {
        let floor = "- {name: F, zone: Room, type: floor, construction: C, vertices: \
                     [{x: 0, y: 0, z: 0}, {x: 0, y: 5, z: 0}, {x: 6, y: 5, z: 0}, {x: 6, y: 0, z: 0}]}\n";
        let mut model = per_area_model(floor);
        let control = |yaml: &str| -> openbse_envelope::DaylightingControlInput {
            serde_yaml::from_str(yaml).unwrap()
        };
        model.daylighting_controls = vec![control(
            "{name: D, zone: Room, reference_points: [{x: 1, y: 1, z: 0.8, fraction_of_zone: 0.5}]}",
        )];
        let ok = validate_model(&model).to_err_file();
        assert!(!ok.contains("Daylighting control"), "{ok}");
        model.daylighting_controls = vec![
            control(
                "{name: D, zone: Nowhere, minimum_input_power_fraction: 0.8, \
                 reference_points: [{x: 1, y: 1, z: 0.8, fraction_of_zone: 0.7}, \
                 {x: 2, y: 1, z: 0.8, fraction_of_zone: 0.7}]}",
            ),
            control("{name: E, zone: Nowhere, reference_points: []}"),
        ];
        let errors = validate_model(&model).to_err_file();
        for expected in [
            "zone 'Nowhere' does not exist",
            "add up to 1.400",
            "minimum_input_power_fraction 0.8 is outside [0, 0.6]",
            "already has daylighting controls",
            "needs at least one reference point",
        ] {
            assert!(errors.contains(expected), "{expected}: {errors}");
        }
    }

    /// A 30 m² room with 4 people and the given extra YAML.
    fn equipment_model(extra: &str) -> ModelInput {
        parse_model_yaml(&format!(
            "simulation: {{}}\nweather_files: []\n\
             zones:\n- {{name: Room, floor_area: 30.0}}\n- {{name: Empty, floor_area: 30.0}}\n\
             people:\n- {{name: P, zones: [Room], count: 4.0, activity_level: 120.0}}\n{extra}"
        ))
        .unwrap()
    }

    #[test]
    fn equipment_keeps_its_fuel_and_takes_a_level_per_person() {
        use openbse_envelope::{EquipmentFuel, InternalGainInput};
        let model = equipment_model(
            "equipment:\n\
             - {name: Range, zones: [Room], fuel: natural_gas, watts_per_person: 150.0}\n\
             - {name: Steam, zones: [Room], fuel: district_heating_steam, power: 900.0}\n\
             outdoor_controlled_baseboards:\n\
             - {name: BB, zones: [Room], capacity_at_low_temperature: 1000.0, low_temperature: -10.0, \
                capacity_at_high_temperature: 200.0, high_temperature: 15.0}\n",
        );
        let zone = &resolve_zone_loads(&model)[0];
        let mut equipment = vec![];
        let mut baseboards = 0;
        for g in &zone.internal_gains {
            match g {
                InternalGainInput::Equipment { power, fuel, .. } => equipment.push((*fuel, *power)),
                InternalGainInput::OutdoorControlledBaseboard { .. } => baseboards += 1,
                _ => {}
            }
        }
        // 150 W/person × 4 people (E+ Watts/Person × TotOccupants).
        assert_eq!(
            equipment,
            vec![
                (EquipmentFuel::NaturalGas, 600.0),
                (EquipmentFuel::DistrictHeatingSteam, 900.0)
            ]
        );
        assert_eq!(baseboards, 1);
        assert_eq!(
            validate_model(&model).error_count(),
            0,
            "{}",
            validate_model(&model).to_err_file()
        );
    }

    #[test]
    fn invalid_equipment_and_baseboards_are_severe() {
        let errors = |extra: &str| validate_model(&equipment_model(extra)).to_err_file();
        // Only unmetered equipment may remove heat (E+ OtherEquipment, fuel None).
        assert!(
            errors("equipment:\n- {name: E, zones: [Room], power: -100.0}\n")
                .contains("only fuel: none")
        );
        assert!(
            !errors("equipment:\n- {name: E, zones: [Room], fuel: none, power: -100.0}\n")
                .contains("severe")
        );
        assert!(errors(
            "equipment:\n- {name: E, zones: [Room], power: 10.0, watts_per_area: 1.0}\n"
        )
        .contains("give one of power"));
        assert!(
            errors("equipment:\n- {name: E, zones: [Empty], watts_per_person: 10.0}\n")
                .contains("zone 'Empty' has no people")
        );
        assert!(
            errors("equipment:\n- {name: E, zones: [Room], watts_per_person: 0.0}\n")
                .contains("watts_per_person must be positive")
        );
        assert!(errors(
            "equipment_it:\n- {name: S, zones: [Room], power: 10.0, fuel: natural_gas}\n"
        )
        .contains("IT equipment is electric"));
        let bb = |lo: f64, hi: f64, r: f64| {
            errors(&format!(
                "outdoor_controlled_baseboards:\n- {{name: B, zones: [Room], \
                 capacity_at_low_temperature: 1000.0, low_temperature: {lo}, \
                 capacity_at_high_temperature: 0.0, high_temperature: {hi}, radiant_fraction: {r}}}\n"
            ))
        };
        assert!(bb(10.0, 10.0, 0.0).contains("must be above"));
        assert!(bb(-10.0, 10.0, 1.5).contains("radiant_fraction"));
        assert!(!bb(-10.0, 10.0, 0.5).contains("severe"));
    }

    #[test]
    fn per_area_loads_use_the_floor_area_from_geometry() {
        let floor = "- {name: F, zone: Room, type: floor, construction: C, vertices: \
                     [{x: 0, y: 0, z: 0}, {x: 0, y: 5, z: 0}, {x: 6, y: 5, z: 0}, {x: 6, y: 0, z: 0}]}\n";
        let model = per_area_model(floor);
        use openbse_envelope::InternalGainInput;
        let zone = &resolve_zone_loads(&model)[0];
        assert!((zone.floor_area - 30.0).abs() < 1e-9, "{}", zone.floor_area);
        let mut seen = 0;
        for g in &zone.internal_gains {
            match g {
                InternalGainInput::People { count, .. } => {
                    assert!((count - 5.0).abs() < 1e-9, "{count} people");
                    seen += 1;
                }
                InternalGainInput::Lights { power, .. } => {
                    assert!((power - 300.0).abs() < 1e-9, "{power} W lights");
                    seen += 1;
                }
                InternalGainInput::Equipment { power, .. } => {
                    assert!((power - 150.0).abs() < 1e-9, "{power} W equipment");
                    seen += 1;
                }
                _ => {}
            }
        }
        assert_eq!(seen, 3);
        assert!((zone.infiltration[0].design_flow_rate - 0.03).abs() < 1e-12);
        assert!(!validate_model(&model)
            .to_err_file()
            .contains("no floor area"));
    }

    #[test]
    fn per_area_loads_on_a_zone_without_floor_area_are_severe() {
        let result = validate_model(&per_area_model(""));
        assert_eq!(result.error_count(), 4, "{}", result.to_err_file());
        assert!(result.to_err_file().contains("no floor area"));
    }

    #[test]
    fn unknown_schedule_reference_is_severe_wherever_it_appears() {
        let result = schedule_diagnostics(
            "people:\n- {name: P, zones: [Z], count: 1, activity_level: 120, schedule: typo_people}\n",
        );
        assert!(result.to_err_file().contains("typo_people"));
        assert!(result.error_count() >= 1, "{}", result.to_err_file());

        // A hand-kept list of object types missed air loops; this one must not.
        let result = schedule_diagnostics(
            "air_loops:\n- {name: L, equipment: [], availability_schedule: typo_avail}\n",
        );
        assert!(
            result.to_err_file().contains("typo_avail"),
            "{}",
            result.to_err_file()
        );
    }

    #[test]
    fn builtin_and_defined_schedules_are_accepted() {
        let result = schedule_diagnostics(
            "schedules:\n- {name: S, compact: {weekday: '1'}}\n\
             people:\n- {name: P, zones: [Z], count: 1, activity_level: 120, schedule: S}\n\
             - {name: Q, zones: [Z], count: 1, activity_level: 120, schedule: always_on}\n",
        );
        assert!(!result.to_err_file().contains("not found in schedules"));
    }

    #[test]
    fn bad_compact_schedule_is_severe_not_always_on() {
        // The manager used to log the failure and drop the schedule, leaving
        // every reference to it at 1.0.
        let result =
            schedule_diagnostics("schedules:\n- {name: S, compact: {weekday: '1 until 8:00'}}\n");
        assert_eq!(result.error_count(), 1, "{}", result.to_err_file());
    }

    #[test]
    fn out_of_range_schedule_values_warn() {
        let result = schedule_diagnostics(&format!(
            "schedules:\n- {{name: S, weekday: {:?}}}\n",
            [[0.5; 23].as_slice(), &[1.5]].concat()
        ));
        assert_eq!(result.error_count(), 0, "{}", result.to_err_file());
        assert!(result.to_err_file().contains("clamped"));
        let result = schedule_diagnostics("schedules:\n- {name: S, compact: {weekday: '0.5'}}\n");
        assert!(!result.to_err_file().contains("clamped"));
    }

    #[test]
    fn oa_fraction_honours_every_term_and_the_maximum_method() {
        let model = |oa_method: &str| {
            parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
zones:
  - {{name: Z, floor_area: 100, volume: 300}}
outdoor_air:
  - {{name: OA, zones: [Z], per_area: 0.001, absolute: 0.05, ach: 1.2, oa_method: {oa_method}}}
air_loops:
  - name: L
    equipment:
      - {{type: fan, name: F, design_flow_rate: 1.0, pressure_rise: 500}}
    zones:
      - {{zone: Z}}
"#
            ))
            .unwrap()
        };
        let flow = |m: &ModelInput| resolve_zone_loads(m)[0].design_outdoor_air_flow().unwrap();
        // Area 0.1 + absolute 0.05 + ACH 1.2 × 300 / 3600 = 0.1 m³/s
        assert!((flow(&model("sum")) - 0.25).abs() < 1e-12);
        assert!((flow(&model("maximum")) - 0.1).abs() < 1e-12);
    }

    #[test]
    fn inside_absorptance_comes_from_the_inside_layer() {
        let model = parse_model_yaml(
            r#"
simulation: {}
weather_files: []
materials:
  - {name: Out, conductivity: 1, density: 2000, specific_heat: 900, thermal_absorptance: 0.8}
  - {name: In, conductivity: 1, density: 2000, specific_heat: 900, thermal_absorptance: 0.9, thermal_absorptance_inside: 0.1}
constructions:
  - {name: C, layers: [{material: Out, thickness: 0.1}, {material: In, thickness: 0.1}]}
zones:
  - name: Room
surfaces:
  - {name: Floor, zone: Room, type: floor, construction: C, vertices: [{x: 0, y: 0, z: 0}, {x: 0, y: 5, z: 0}, {x: 6, y: 5, z: 0}, {x: 6, y: 0, z: 0}]}
"#,
        )
        .unwrap();
        let env = build_envelope(&model, 40.0, -105.0, -7.0, 1600.0).unwrap();
        assert_eq!(env.surfaces[0].thermal_absorptance_inside, 0.1);
        assert_eq!(env.surfaces[0].thermal_absorptance_outside, 0.8);
    }

    #[test]
    fn construction_with_unknown_material_or_no_layers_is_severe() {
        let good = "materials:\n- {name: m, conductivity: 1, density: 1000, specific_heat: 900}\n";
        let result = material_diagnostics(&format!(
            "{good}constructions:\n- name: c\n  layers:\n  - {{material: typo, thickness: 0.1}}\n"
        ));
        assert_eq!(result.error_count(), 1);
        assert!(result.diagnostics[0].message.contains("typo"));
        let result = material_diagnostics(&format!(
            "{good}constructions:\n- name: c\n  layers:\n  - {{material: m, thickness: 0}}\n"
        ));
        assert_eq!(result.error_count(), 1);
        let result = material_diagnostics(&format!(
            "{good}constructions:\n- {{name: c, layers: []}}\n"
        ));
        assert_eq!(result.error_count(), 1);
    }

    #[test]
    fn hamt_inputs_warn_that_they_have_no_effect() {
        let result = material_diagnostics(
            "materials:\n- {name: m, conductivity: 1, density: 1000, specific_heat: 900, \
             vapor_resistance_factor: 10}\n",
        );
        assert_eq!(result.error_count(), 0);
        assert_eq!(result.warning_count(), 1);
    }

    #[test]
    fn inverted_supply_temperature_limits_are_severe() {
        let model = |controls: &str| {
            parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
zones:
  - name: Office
air_loops:
  - name: AHU
    system_type: vav
    controls:
      {controls}
    equipment:
      - {{type: fan, name: Fan, source: variable_volume, design_flow_rate: 1.0, pressure_rise: 500.0}}
    zone_terminals:
      - zone: Office
"#
            ))
            .unwrap()
        };
        let severe = |controls: &str| validate_model(&model(controls)).error_count();
        let ok = "{type: demand_reset, sat_min: 12.0, sat_max: 16.0}";
        assert_eq!(severe(&format!("cooling_sat_reset: {ok}")), 0);
        assert_eq!(
            severe("cooling_sat_reset: {type: demand_reset, sat_min: 16.0, sat_max: 12.0}"),
            1
        );
        assert_eq!(
            severe(
                "heating_sat_reset: {type: oa_reset, sat_min: 20.0, sat_max: 30.0, \
                 oa_low: 10.0, oa_high: 10.0}"
            ),
            1
        );
        assert_eq!(
            severe(
                "economizer: {economizer_type: differential_dry_bulb, \
                 load_reset: {min_supply_temp: 18.0, max_supply_temp: 13.0}}"
            ),
            1
        );
    }

    /// #435: a runaround coil is built sensible-only, an unknown source is
    /// severe rather than a silent wheel, and a latent effectiveness on a
    /// sensible-only device is severe rather than ignored.
    #[test]
    fn heat_recovery_sources_are_built_as_named() {
        use openbse_core::graph::GraphComponent;
        use openbse_core::ports::{AirPort, SimulationContext, SizingInternalGains};
        use openbse_core::types::{DayType, TimeStep};
        use openbse_psychrometrics::MoistAirState;
        let model = |source: &str, latent: f64| {
            parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
zones:
  - name: Office
air_loops:
  - name: AHU
    system_type: psz_ac
    equipment:
      - {{type: heat_recovery, name: HR, source: {source}, sensible_effectiveness: 0.7, latent_effectiveness: {latent}}}
      - {{type: fan, name: Fan, source: constant_volume, design_flow_rate: 1.0, pressure_rise: 500.0}}
    zone_terminals:
      - zone: Office
"#
            ))
            .unwrap()
        };
        let report = |m: &ModelInput| validate_model(m).to_err_file();
        assert!(report(&model("rotary", 0.0)).contains("unknown source 'rotary'"));
        assert!(report(&model("runaround_coil", 0.6)).contains("transfers no moisture"));
        assert!(report(&model("plate", 0.6)).contains("transfers no moisture"));
        assert_eq!(
            validate_model(&model("runaround_coil", 0.0)).error_count(),
            0
        );
        assert_eq!(validate_model(&model("wheel", 0.6)).error_count(), 0);

        // Humid exhaust, dry outdoor air: heat moves either way, moisture
        // only through the wheel.
        let ctx = SimulationContext {
            timestep: TimeStep {
                month: 1,
                day: 15,
                hour: 12,
                sub_hour: 1,
                timesteps_per_hour: 1,
                sim_time_s: 0.0,
                dt: 3600.0,
            },
            outdoor_air: MoistAirState::new(0.0, 0.002, 101325.0),
            day_type: DayType::WeatherDay,
            is_sizing: false,
            sizing_internal_gains: SizingInternalGains::Full,
        };
        let outlet = |source: &str| {
            let mut graph =
                build_graph(&model(source, if source == "wheel" { 0.6 } else { 0.0 })).unwrap();
            let idx = graph.node_by_name("HR").unwrap();
            let GraphComponent::Air(c) = graph.component_mut(idx) else {
                panic!("heat recovery is an air component");
            };
            c.set_exhaust_conditions(22.0, 0.012);
            let inlet = AirPort::new(MoistAirState::new(0.0, 0.002, 101325.0), 1.0);
            c.simulate_air(&inlet, &ctx).state
        };
        let runaround = outlet("runaround_coil");
        assert!(runaround.t_db > 10.0, "heat recovered: {}", runaround.t_db);
        assert!(
            (runaround.w - 0.002).abs() < 1e-12,
            "no moisture: {}",
            runaround.w
        );
        assert!(outlet("wheel").w > 0.005);
    }

    #[test]
    fn a_damper_position_on_a_recirculating_unit_is_severe() {
        let model = |system: &str, damper: f64| {
            parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
zones:
  - name: Office
air_loops:
  - name: Unit
    system_type: {system}
    controls:
      minimum_damper_position: {damper}
    equipment:
      - {{type: fan, name: Fan, source: constant_volume, design_flow_rate: 1.0, pressure_rise: 500.0}}
    zone_terminals:
      - zone: Office
"#
            ))
            .unwrap()
        };
        for system in ["fcu", "crac", "crah"] {
            let report = validate_model(&model(system, 0.2)).to_err_file();
            assert!(
                report.contains("mixes no outdoor air"),
                "{system}: {report}"
            );
            let report = validate_model(&model(system, 0.0)).to_err_file();
            assert!(
                !report.contains("mixes no outdoor air"),
                "{system}: {report}"
            );
        }
        let report = validate_model(&model("ptac", 0.2)).to_err_file();
        assert!(!report.contains("mixes no outdoor air"), "{report}");
    }

    #[test]
    fn validation_warns_when_supply_air_cannot_heat_the_zone() {
        let validation = validate_model(&heating_supply_model("psz_ac", 12.8));
        let report = validation.to_err_file();
        assert_eq!(validation.error_count(), 0, "{report}");
        assert_eq!(validation.warning_count(), 1, "{report}");
        assert!(
            report.contains(
                "** Warning ** AirLoop 'CAV_KITCHEN' heating_supply_temp (12.8 °C) is not above \
                 the heating setpoint of zone 'Kitchen' (21.0 °C), so its supply air cannot \
                 heat that zone"
            ),
            "{report}"
        );

        let validation = validate_model(&heating_supply_model("psz_ac", 35.0));
        assert_eq!(
            validation.warning_count(),
            0,
            "{}",
            validation.to_err_file()
        );
        // A VAV air handler's low heating supply temperature is normal: its
        // zones are heated by their terminals' reheat.
        let validation = validate_model(&heating_supply_model("vav", 12.8));
        assert_eq!(
            validation.warning_count(),
            0,
            "{}",
            validation.to_err_file()
        );
        // A single-zone reset sets the supply temperature at run time.
        let mut reset = heating_supply_model("psz_ac", 12.8);
        reset.air_loops[0].controls.cooling_sat_reset = Some(SatResetConfig::SingleZone {
            sat_min: 12.8,
            sat_max: 40.0,
        });
        let validation = validate_model(&reset);
        assert_eq!(
            validation.warning_count(),
            0,
            "{}",
            validation.to_err_file()
        );
    }

    #[test]
    fn timesteps_per_hour_must_divide_60() {
        for (tph, ok) in [(0, false), (7, false), (61, false), (120, false), (1, true)] {
            let yaml =
                format!("weather_files: [w.epw]\nsimulation:\n  timesteps_per_hour: {tph}\n");
            let errors = validate_model(&parse_model_yaml(&yaml).unwrap()).to_err_file();
            assert_eq!(
                !errors.contains("timesteps_per_hour"),
                ok,
                "{tph}: {errors}"
            );
        }
        for tph in [1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60] {
            let yaml =
                format!("weather_files: [w.epw]\nsimulation:\n  timesteps_per_hour: {tph}\n");
            let errors = validate_model(&parse_model_yaml(&yaml).unwrap()).to_err_file();
            assert!(!errors.contains("timesteps_per_hour"), "{tph}: {errors}");
        }
    }

    #[test]
    fn test_ground_surface_temperatures_forms() {
        let base = "weather_files: [w.epw]\nsimulation:\n  timesteps_per_hour: 1\n";
        let model = parse_model_yaml(base).unwrap();
        assert_eq!(
            model.simulation.ground_surface_temperatures,
            GroundSurfaceTemperatures::Monthly(vec![18.0; 12])
        );

        let model = parse_model_yaml(&format!(
            "{base}  ground_surface_temperatures: weather_file\n"
        ))
        .unwrap();
        assert_eq!(
            model.simulation.ground_surface_temperatures,
            GroundSurfaceTemperatures::Source(GroundSurfaceTempSource::WeatherFile)
        );

        let model = parse_model_yaml(&format!(
            "{base}  ground_surface_temperatures: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]\n"
        ))
        .unwrap();
        assert_eq!(
            model.simulation.ground_surface_temperatures,
            GroundSurfaceTemperatures::Monthly((1..=12).map(f64::from).collect())
        );
    }

    #[test]
    fn validation_rejects_construction_of_the_wrong_kind() {
        // A window naming an opaque construction (or a wall naming glazing)
        // misses the lookup the envelope does for its surface type.
        let validation = validate_model(&construction_ref_model("Glass", "Layered", "Glass"));
        assert_eq!(validation.error_count(), 3, "{}", validation.to_err_file());
        let report = validation.to_err_file();
        assert!(
            report.contains(
                "Construction 'Layered' referenced by surface 'Window' is the wrong kind: \
                 it must be defined in window_constructions"
            ),
            "{report}"
        );
        assert!(
            report.contains("Construction 'Glass' referenced by surface 'Wall' is the wrong kind"),
            "{report}"
        );
    }

    /// A thermostat takes setpoint schedules or a `thermostat_schedule`, not
    /// both; temperatures in a setpoint schedule draw no clamp warning.
    #[test]
    fn validation_of_setpoint_schedules() {
        let yaml = |extra: &str| {
            format!(
                "simulation: {{}}\nweather_files: []\nzones:\n  - name: Hall\nschedules:\n  - name: HTG\n    weekday: [15.6, 15.6, 15.6, 15.6, 15.6, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 21.1, 15.6, 15.6, 15.6]\nthermostats:\n  - name: Stat\n    zones: [Hall]\n    heating_setpoint_schedule: HTG\n{extra}"
            )
        };
        let report = validate_model(&parse_model_yaml(&yaml("")).unwrap()).to_err_file();
        assert!(!report.contains("clamped"), "{report}");
        assert!(!report.contains("not both"), "{report}");
        let both = yaml("    thermostat_schedule:\n      - {start_hour: 1, end_hour: 6, heating_setpoint: 15.0, cooling_setpoint: 30.0}\n");
        let report = validate_model(&parse_model_yaml(&both).unwrap()).to_err_file();
        assert!(
            report.contains("Thermostat 'Stat': give either thermostat_schedule"),
            "{report}"
        );
    }

    #[test]
    fn validation_rejects_design_day_setpoints_not_24_hours() {
        let model_with = |heating: &str| {
            parse_model_yaml(&format!(
                "simulation: {{}}\nweather_files: []\nzones:\n  - name: Hall\nthermostats:\n  - name: Stat\n    zones: [Hall]\n    design_day_heating_setpoints: {heating}\n"
            ))
            .unwrap()
        };
        let report = validate_model(&model_with("[15.6, 21.0]")).to_err_file();
        assert!(
            report.contains("Thermostat 'Stat' design_day_heating_setpoints has 2 values"),
            "{report}"
        );
        let full_day = format!("[{}]", vec!["21.0"; 24].join(", "));
        let validation = validate_model(&model_with(&full_day));
        assert_eq!(validation.error_count(), 0, "{}", validation.to_err_file());
    }

    #[test]
    fn validation_warns_on_implausible_server_airflow() {
        let model_with = |flow: f64| {
            parse_model_yaml(&format!(
                "simulation: {{}}\nweather_files: []\nzones:\n  - name: Hall\n    data_center:\n      it_load_kw: 100\n      airflow_m3_per_s_per_kw: {flow}\n"
            ))
            .unwrap()
        };
        // 0.0015 m³/s per kW (the old example value) means a ~550 K rise.
        let report = validate_model(&model_with(0.0015)).to_err_file();
        assert!(
            report.contains("'Hall'") && report.contains("airflow"),
            "{report}"
        );
        let report = validate_model(&model_with(0.1)).to_err_file();
        assert!(!report.contains("airflow"), "{report}");
    }

    #[test]
    fn test_parse_example_yaml_with_envelope() {
        let yaml = include_str!("../../../examples/simple_heating.yaml");
        let model = parse_model_yaml(yaml).expect("Failed to parse example YAML");

        // HVAC still works
        assert_eq!(model.air_loops.len(), 1);
        assert_eq!(model.air_loops[0].name, "Main AHU");
        assert_eq!(model.zone_groups.len(), 2);
        assert_eq!(model.controls.len(), 1);

        // Thermostat definitions parsed (new top-level section)
        assert_eq!(model.thermostats.len(), 2);
        assert_eq!(model.thermostats[0].name, "Office Thermostat");
        assert_eq!(model.thermostats[0].zones, vec!["Office Zones"]);
        assert!((model.thermostats[0].heating_setpoint - 21.1).abs() < 0.01);
        assert!((model.thermostats[0].cooling_setpoint - 23.9).abs() < 0.01);

        // Thermostat resolution expands zone group references
        let resolved = resolve_thermostats(&model);
        assert_eq!(resolved.len(), 2);
        // "Office Zones" zone group should expand to individual zone names
        assert_eq!(resolved[0].zones, vec!["East Office", "West Office"]);
        assert!((resolved[0].heating_setpoint - 21.1).abs() < 0.01);
        // "Conference Rooms" zone group should expand
        assert_eq!(resolved[1].zones, vec!["Conference Room"]);
        assert!((resolved[1].heating_setpoint - 20.0).abs() < 0.01);

        // Envelope sections parsed
        assert_eq!(model.materials.len(), 3);
        assert_eq!(model.constructions.len(), 3);
        assert_eq!(model.window_constructions.len(), 1);
        assert_eq!(model.zones.len(), 3);
        assert_eq!(model.surfaces.len(), 11);

        // Zones are now geometry-only (loads are in top-level sections)
        let east = &model.zones[0];
        assert_eq!(east.name, "East Office");
        assert!(east.internal_gains.is_empty(), "Gains moved to top-level");
        assert!(
            east.infiltration.is_empty(),
            "Infiltration moved to top-level"
        );

        // Verify top-level zone load sections parsed correctly
        assert_eq!(model.people.len(), 2); // Office + Conference
        assert_eq!(model.lights.len(), 2); // Office + Conference
        assert_eq!(model.equipment.len(), 1); // Office only
        assert_eq!(model.infiltration.len(), 2); // Office + Conference

        // Verify people assigned to correct zones
        let office_people = &model.people[0];
        assert_eq!(office_people.zones, vec!["East Office", "West Office"]);
        assert!((office_people.count - 5.0).abs() < 0.01);

        // Verify build_envelope correctly resolves top-level loads to zones
        let envelope = build_envelope(&model, 39.74, -104.99, -7.0, 0.0);
        assert!(envelope.is_some());
        let env = envelope.unwrap();

        // After resolution, zones should have gains populated
        let east_zone = &env.zones[0];
        assert_eq!(east_zone.input.name, "East Office");
        assert_eq!(
            east_zone.input.internal_gains.len(),
            3,
            "East Office should have 3 resolved gains (people + lights + equipment)"
        );
        assert!(
            !east_zone.input.infiltration.is_empty(),
            "East Office should have resolved infiltration"
        );
        assert!(east_zone.input.infiltration[0].design_flow_rate > 0.0);
    }

    #[test]
    fn test_fan_source_parsing_rejects_unknown() {
        let fan = |source: &str| -> FanInput {
            serde_yaml::from_str(&format!("name: F\nsource: {source}\n")).unwrap()
        };
        assert!(matches!(fan("vav").fan_type(), Ok(FanType::VAV)));
        assert!(matches!(fan("VAV").fan_type(), Ok(FanType::VAV)));
        assert!(matches!(fan("on_off").fan_type(), Ok(FanType::OnOff)));
        assert!(matches!(
            fan("constant_volume").fan_type(),
            Ok(FanType::ConstantVolume)
        ));
        let err = fan("variable_volume").fan_type().unwrap_err().to_string();
        assert!(
            err.contains("variable_volume") && err.contains("'F'"),
            "{err}"
        );
    }

    /// The mode predictor defaults to the current timestep, as in E+ (#190).
    #[test]
    fn test_current_timestep_predictor_defaults_on() {
        let sim: SimulationSettings = serde_yaml::from_str("{}").unwrap();
        assert!(sim.current_timestep_predictor);
        let sim: SimulationSettings =
            serde_yaml::from_str("current_timestep_predictor: false").unwrap();
        assert!(!sim.current_timestep_predictor);
    }

    #[test]
    fn test_parse_hvac_only_yaml_no_envelope() {
        let yaml = r#"
simulation:
  timesteps_per_hour: 1
weather_files:
  - test.epw
air_loops:
  - name: AHU1
    equipment:
      - type: fan
        name: Fan1
        design_flow_rate: 1.0
"#;
        let model = parse_model_yaml(yaml).expect("Failed to parse HVAC-only YAML");
        assert_eq!(model.air_loops.len(), 1);
        assert!(model.zones.is_empty());
        assert!(model.surfaces.is_empty());

        // build_envelope should return None for HVAC-only models
        let envelope = build_envelope(&model, 40.0, -105.0, -7.0, 0.0);
        assert!(envelope.is_none());
    }

    #[test]
    fn test_parse_ashrae140_case600() {
        let yaml = r#"
simulation:
  timesteps_per_hour: 4
  start_month: 1
  start_day: 1
  end_month: 12
  end_day: 31
weather_files:
  - "weather/725650TY.csv"
simple_constructions:
  - name: Case600 Wall
    u_factor: 0.559
    thermal_capacity: 14000.0
    solar_absorptance: 0.6
    thermal_absorptance: 0.9
  - name: Case600 Roof
    u_factor: 0.334
    thermal_capacity: 15000.0
    solar_absorptance: 0.6
    thermal_absorptance: 0.9
  - name: Case600 Floor
    u_factor: 0.040
    thermal_capacity: 5000.0
    solar_absorptance: 0.6
    thermal_absorptance: 0.9
window_constructions:
  - name: Case600 Window
    u_factor: 3.0
    shgc: 0.789
outputs:
  - file: "zone_results.csv"
    frequency: hourly
    variables:
      - zone_temperature
      - zone_heating_rate
      - zone_cooling_rate
      - site_outdoor_temperature
summary_report: true
zones:
  - name: Case600 Zone
    solar_distribution:
      floor_fraction: 0.642
      wall_fraction: 0.191
      ceiling_fraction: 0.167
equipment:
  - name: Internal Gains
    zones: [Case600 Zone]
    power: 200.0
    radiant_fraction: 0.6
infiltration:
  - name: Zone Infiltration
    zones: [Case600 Zone]
    air_changes_per_hour: 0.5
ideal_loads:
  - name: Zone Ideal Loads
    zones: [Case600 Zone]
    heating_setpoint: 20.0
    cooling_setpoint: 27.0
    heating_capacity: 1000000.0
    cooling_capacity: 1000000.0
surfaces:
  - name: South Wall
    zone: Case600 Zone
    type: wall
    construction: Case600 Wall
    boundary: outdoor
    vertices:
      - {x: 0.0, y: 0.0, z: 0.0}
      - {x: 8.0, y: 0.0, z: 0.0}
      - {x: 8.0, y: 0.0, z: 2.7}
      - {x: 0.0, y: 0.0, z: 2.7}
  - name: South Window 1
    zone: Case600 Zone
    type: window
    construction: Case600 Window
    boundary: outdoor
    parent_surface: South Wall
    vertices:
      - {x: 0.5, y: 0.0, z: 0.2}
      - {x: 3.5, y: 0.0, z: 0.2}
      - {x: 3.5, y: 0.0, z: 2.2}
      - {x: 0.5, y: 0.0, z: 2.2}
  - name: South Window 2
    zone: Case600 Zone
    type: window
    construction: Case600 Window
    boundary: outdoor
    parent_surface: South Wall
    vertices:
      - {x: 4.5, y: 0.0, z: 0.2}
      - {x: 7.5, y: 0.0, z: 0.2}
      - {x: 7.5, y: 0.0, z: 2.2}
      - {x: 4.5, y: 0.0, z: 2.2}
  - name: North Wall
    zone: Case600 Zone
    type: wall
    construction: Case600 Wall
    boundary: outdoor
    vertices:
      - {x: 8.0, y: 6.0, z: 0.0}
      - {x: 0.0, y: 6.0, z: 0.0}
      - {x: 0.0, y: 6.0, z: 2.7}
      - {x: 8.0, y: 6.0, z: 2.7}
  - name: East Wall
    zone: Case600 Zone
    type: wall
    construction: Case600 Wall
    boundary: outdoor
    vertices:
      - {x: 8.0, y: 0.0, z: 0.0}
      - {x: 8.0, y: 6.0, z: 0.0}
      - {x: 8.0, y: 6.0, z: 2.7}
      - {x: 8.0, y: 0.0, z: 2.7}
  - name: West Wall
    zone: Case600 Zone
    type: wall
    construction: Case600 Wall
    boundary: outdoor
    vertices:
      - {x: 0.0, y: 6.0, z: 0.0}
      - {x: 0.0, y: 0.0, z: 0.0}
      - {x: 0.0, y: 0.0, z: 2.7}
      - {x: 0.0, y: 6.0, z: 2.7}
  - name: Roof
    zone: Case600 Zone
    type: roof
    construction: Case600 Roof
    boundary: outdoor
    vertices:
      - {x: 0.0, y: 0.0, z: 2.7}
      - {x: 8.0, y: 0.0, z: 2.7}
      - {x: 8.0, y: 6.0, z: 2.7}
      - {x: 0.0, y: 6.0, z: 2.7}
  - name: Floor
    zone: Case600 Zone
    type: floor
    construction: Case600 Floor
    boundary: outdoor
    vertices:
      - {x: 0.0, y: 6.0, z: 0.0}
      - {x: 8.0, y: 6.0, z: 0.0}
      - {x: 8.0, y: 0.0, z: 0.0}
      - {x: 0.0, y: 0.0, z: 0.0}
"#;
        let model = parse_model_yaml(yaml).expect("Failed to parse ASHRAE 140 Case 600 YAML");

        // Verify parsing
        assert_eq!(model.simple_constructions.len(), 3);
        assert_eq!(model.window_constructions.len(), 1);
        assert_eq!(model.zones.len(), 1);
        assert_eq!(model.surfaces.len(), 8); // 4 walls + roof + floor + 2 windows
        assert_eq!(model.air_loops.len(), 0); // No air loops — uses ideal_loads

        // Zone should have auto-calculate volume (0 in YAML)
        assert_eq!(model.zones[0].volume, 0.0);

        // Top-level ideal loads should be parsed
        assert_eq!(model.ideal_loads.len(), 1);
        assert!((model.ideal_loads[0].heating_setpoint - 20.0).abs() < 0.01);
        assert!((model.ideal_loads[0].cooling_setpoint - 27.0).abs() < 0.01);

        // Top-level infiltration should be parsed
        assert_eq!(model.infiltration.len(), 1);
        assert!((model.infiltration[0].air_changes_per_hour - 0.5).abs() < 0.01);

        // Top-level equipment should be parsed
        assert_eq!(model.equipment.len(), 1);

        // Zone should have solar distribution (stays on zone)
        assert!(
            model.zones[0].solar_distribution.is_some(),
            "Zone should have solar_distribution"
        );
        let sd = model.zones[0].solar_distribution.as_ref().unwrap();
        assert!((sd.floor_fraction - 0.642).abs() < 0.01);

        // Surfaces should have vertices
        for surf in &model.surfaces {
            assert!(
                surf.vertices.is_some(),
                "Surface '{}' missing vertices",
                surf.name
            );
        }

        // Build envelope and verify auto-calculations
        let envelope = build_envelope(&model, 39.74, -105.18, -7.0, 0.0);
        assert!(envelope.is_some());
        let env = envelope.unwrap();

        // Envelope should detect ideal loads
        assert!(env.has_ideal_loads(), "Envelope should have ideal loads");

        // Zone volume should be auto-calculated: 8 x 6 x 2.7 = 129.6 m3
        let zone = &env.zones[0];
        assert!(
            (zone.input.volume - 129.6).abs() < 1.0,
            "Zone volume should be ~129.6, got {}",
            zone.input.volume
        );

        // Floor area should be auto-calculated: 8 x 6 = 48.0 m2
        assert!(
            (zone.input.floor_area - 48.0).abs() < 0.5,
            "Floor area should be ~48.0, got {}",
            zone.input.floor_area
        );

        // South wall should be 21.6 m2 (8 x 2.7) with azimuth 180, tilt 90
        let south_wall = env
            .surfaces
            .iter()
            .find(|s| s.input.name == "South Wall")
            .expect("South Wall not found");
        assert!(
            (south_wall.input.area - 21.6).abs() < 0.1,
            "South Wall area should be 21.6, got {}",
            south_wall.input.area
        );
        assert!(
            (south_wall.input.azimuth - 180.0).abs() < 1.0,
            "South Wall azimuth should be 180, got {}",
            south_wall.input.azimuth
        );
        assert!(
            (south_wall.input.tilt - 90.0).abs() < 1.0,
            "South Wall tilt should be 90, got {}",
            south_wall.input.tilt
        );

        // Each window should be 6.0 m2 (3 x 2)
        let win1 = env
            .surfaces
            .iter()
            .find(|s| s.input.name == "South Window 1")
            .expect("South Window 1 not found");
        assert!(
            (win1.input.area - 6.0).abs() < 0.1,
            "Window area should be 6.0, got {}",
            win1.input.area
        );

        // South wall net area = 21.6 - 2*6.0 = 9.6 m2
        assert!(
            (south_wall.net_area - 9.6).abs() < 0.1,
            "South Wall net area should be 9.6, got {}",
            south_wall.net_area
        );
    }

    // ── Mains water temperature tests ────────────────────────────────

    #[test]
    fn test_mains_water_temperature_correlation() {
        // Boulder: E+ WaterMainsTempFromCorrelation, worked in °F.
        // T_avg = 49.91 °F, T_diff = 42.66 °F, ratio 0.4591, lag 29.09 d,
        // amplitude 9.79 °F (5.44 K) about 55.91 °F (13.28 °C).
        let t = |d| mains_water_temperature(d, 9.95, 23.7, 39.83);
        let avg: f64 = (1..=365).map(t).sum::<f64>() / 365.0;
        assert!((avg - 13.28).abs() < 0.02, "annual mean {avg:.2}");

        let (peak_day, peak) =
            (1..=365)
                .map(|d| (d, t(d)))
                .fold((0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
        assert!((peak_day as i32 - 227).abs() <= 1, "peak day {peak_day}");
        assert!((peak - 18.72).abs() < 0.02, "peak {peak:.2}");

        let (min_day, min) =
            (1..=365)
                .map(|d| (d, t(d)))
                .fold((0, f64::MAX), |a, b| if b.1 < a.1 { b } else { a });
        assert!((min_day as i32 - 44).abs() <= 1, "minimum day {min_day}");
        assert!((min - 7.84).abs() < 0.02, "minimum {min:.2}");
    }

    #[test]
    fn test_mains_correlation_floor_and_hemisphere() {
        // Never below 0 °C (E+ floors at 32 °F).
        for d in 1..=365 {
            assert!(mains_water_temperature(d, -25.0, 40.0, 65.0) >= 0.0);
        }
        // The southern hemisphere has the opposite season.
        let north = mains_water_temperature(227, 9.95, 23.7, 39.83);
        let south = mains_water_temperature(227, 9.95, 23.7, -39.83);
        assert!((north - 13.28 - (13.28 - south)).abs() < 0.02);
        assert!(south < 13.28);
    }

    #[test]
    fn test_mains_correlation_uses_weather_statistics_when_omitted() {
        let mt: MainsTemperature = serde_yaml::from_str("correlation: {}").unwrap();
        let t = mt.temperature(100, 39.83, (9.95, 23.7));
        assert!((t - mains_water_temperature(100, 9.95, 23.7, 39.83)).abs() < 1e-12);
    }

    #[test]
    fn test_tank_draw_uses_actual_tank_temperature() {
        let yaml = r#"
name: Test DHW
water_heater:
  name: Test Heater
  tank_volume: 100
  capacity: 5000
loads:
  - name: Sinks
    peak_flow_rate: 1.0
    schedule: half
    use_temperature: 40.0
"#;
        let dhw: DhwSystemInput = serde_yaml::from_str(yaml).unwrap();
        let half = |_: &str| 0.5;
        // At setpoint 60 °C: (40 - 10) / (60 - 10) of the scheduled flow.
        assert!((dhw.tank_draw(60.0, 10.0, half) - 0.5 * 0.6).abs() < 1e-12);
        // A depleted tank supplies more water, and the same heat.
        assert!((dhw.tank_draw(50.0, 10.0, half) - 0.5 * 0.75).abs() < 1e-12);
        // Below the use temperature it supplies the whole fixture flow.
        assert!((dhw.tank_draw(35.0, 10.0, half) - 0.5).abs() < 1e-12);
        // Colder than the mains: no division across zero.
        assert!((dhw.tank_draw(5.0, 10.0, half) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn test_mains_temperature_fixed_variant() {
        let mt = MainsTemperature::Fixed(13.3);
        assert!((mt.temperature(1, 40.0, (0.0, 0.0)) - 13.3).abs() < 1e-10);
        assert!((mt.temperature(182, 40.0, (0.0, 0.0)) - 13.3).abs() < 1e-10);
    }

    #[test]
    fn test_mains_temperature_correlation_variant() {
        let mt = MainsTemperature::Correlation {
            correlation: MainsCorrelation {
                annual_avg_temp: Some(9.95),
                max_monthly_delta: Some(23.7),
                latitude: Some(39.83),
            },
        };
        let t1 = mt.temperature(1, 0.0, (0.0, 0.0)); // weather values ignored
        let t2 = mains_water_temperature(1, 9.95, 23.7, 39.83);
        assert!((t1 - t2).abs() < 1e-10);
    }

    #[test]
    fn test_mains_temperature_correlation_uses_weather_latitude() {
        let mt = MainsTemperature::Correlation {
            correlation: MainsCorrelation {
                annual_avg_temp: Some(9.95),
                max_monthly_delta: Some(23.7),
                latitude: None, // should fall back to weather latitude
            },
        };
        let t1 = mt.temperature(100, 39.83, (0.0, 0.0));
        let t2 = mains_water_temperature(100, 9.95, 23.7, 39.83);
        assert!((t1 - t2).abs() < 1e-10);
    }

    #[test]
    fn test_mains_temperature_yaml_fixed() {
        let yaml = r#"
name: Test DHW
mains_temperature: 13.3
water_heater:
  name: Test Heater
  tank_volume: 100
  capacity: 5000
"#;
        let dhw: DhwSystemInput = serde_yaml::from_str(yaml).expect("parse fixed");
        match dhw.mains_temperature {
            MainsTemperature::Fixed(v) => assert!((v - 13.3).abs() < 1e-10),
            _ => panic!("Expected Fixed variant"),
        }
    }

    #[test]
    fn test_mains_temperature_yaml_correlation() {
        let yaml = r#"
name: Test DHW
mains_temperature:
  correlation:
    annual_avg_temp: 9.95
    max_monthly_delta: 23.7
    latitude: 39.83
water_heater:
  name: Test Heater
  tank_volume: 100
  capacity: 5000
"#;
        let dhw: DhwSystemInput = serde_yaml::from_str(yaml).expect("parse correlation");
        match &dhw.mains_temperature {
            MainsTemperature::Correlation { correlation } => {
                assert_eq!(correlation.annual_avg_temp, Some(9.95));
                assert_eq!(correlation.max_monthly_delta, Some(23.7));
                assert!((correlation.latitude.unwrap() - 39.83).abs() < 1e-10);
            }
            _ => panic!("Expected Correlation variant"),
        }
    }

    #[test]
    fn test_mains_temperature_rejects_unknown_keys() {
        let dhw_with = |mains: &str| {
            serde_yaml::from_str::<DhwSystemInput>(&format!(
                "name: Test DHW\nmains_temperature:\n{mains}\nwater_heater:\n  name: H\n  tank_volume: 100\n  capacity: 5000\n"
            ))
        };
        // A stray key beside `correlation:` used to be dropped silently.
        let err = dhw_with(
            "  correlation:\n    annual_avg_temp: 9.95\n    max_monthly_delta: 23.7\n  latitude: 39.8",
        )
        .expect_err("sibling key must be rejected");
        assert!(err.to_string().contains("correlation"), "{err}");
        // A misspelt key inside the correlation is rejected too.
        dhw_with("  correlation:\n    annual_avg_tmp: 9.95\n    max_monthly_delta: 23.7")
            .expect_err("misspelt inner key must be rejected");
        // The valid form still parses.
        dhw_with("  correlation:\n    annual_avg_temp: 9.95\n    max_monthly_delta: 23.7")
            .expect("valid correlation");
    }
}
