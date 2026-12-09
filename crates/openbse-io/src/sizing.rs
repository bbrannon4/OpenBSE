//! Autosizing module — two-stage ASHRAE-compliant sizing from design day loads.
//!
//! ## Stage 1: Zone Sizing
//! For each design day (ALL provided, not just the first):
//!   1. Generate synthetic weather for 24 hours
//!   2. Run envelope simulation for warmup days to reach quasi-steady-state
//!   3. Record peak heating/cooling loads per zone per timestep
//!   4. Take maximum across all design days of the same type
//!
//! Results: peak zone heating/cooling loads, zone design airflows.
//! These are used to size zone-level equipment (VAV boxes, fan coils, etc.).
//!
//! ## Stage 2: System Sizing
//! From the same design-day runs, sum the zone loads at each timestep; the
//! largest sum over all hours and design days is the coincident peak.
//!
//! Results: coincident peak heating/cooling loads, system airflow.
//!
//! Reference: ASHRAE Handbook — Fundamentals, Chapter 18 (Nonresidential
//! Cooling and Heating Load Calculations).

use crate::input::{DesignDayHumidityType, DesignDayKind};
use openbse_core::ports::{EnvelopeSolver, SimulationContext, ZoneHvacConditions};
use openbse_core::types::{DayType, TimeStep};
use openbse_envelope::BuildingEnvelope;
use openbse_psychrometrics as psych;
use openbse_weather::WeatherHour;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::input::DesignDayInput;
use crate::system_sizing::{SizingDay, SizingHour, ZoneHour};
use openbse_envelope::ThermostatInput;

/// Zone-level sizing results from Stage 1.
#[derive(Debug, Clone, Default)]
pub struct ZoneSizingResult {
    /// Design heating load per zone [W]: peak load × heating sizing factor
    pub zone_peak_heating: HashMap<String, f64>,
    /// Design cooling load per zone [W]: peak load × cooling sizing factor
    pub zone_peak_cooling: HashMap<String, f64>,
    /// Design day name where heating peak occurred per zone
    pub zone_heating_dd: HashMap<String, String>,
    /// Design day name where cooling peak occurred per zone
    pub zone_cooling_dd: HashMap<String, String>,
    /// Hour when heating peak occurred per zone
    pub zone_heating_peak_hour: HashMap<String, u32>,
    /// Hour when cooling peak occurred per zone
    pub zone_cooling_peak_hour: HashMap<String, u32>,
    /// Design heating airflow per zone [kg/s]
    pub zone_heating_airflow: HashMap<String, f64>,
    /// Design cooling airflow per zone [kg/s]
    pub zone_cooling_airflow: HashMap<String, f64>,
    /// Design airflow per zone (max of heating and cooling) [kg/s]
    pub zone_design_airflow: HashMap<String, f64>,
    /// Zone cooling airflow [kg/s] at each hour of each cooling design day
    /// (E+ CoolFlowSeq), for coincident system sizing.
    pub zone_cooling_flow_sequences: Vec<Vec<HashMap<String, f64>>>,
    /// Outdoor and zone states of each cooling design day, for coil sizing
    pub cooling_days: Vec<SizingDay>,
    /// Outdoor and zone states of each heating design day, for coil sizing
    pub heating_days: Vec<SizingDay>,
}

/// System-level sizing results from Stage 2.
#[derive(Debug, Clone)]
pub struct SystemSizingResult {
    /// Coincident peak heating load [W] (sum of zone loads at same timestep)
    pub coincident_peak_heating: f64,
    /// Coincident peak cooling load [W]
    pub coincident_peak_cooling: f64,
    /// Design day where system heating peak occurred
    pub heating_peak_dd: String,
    /// Design day where system cooling peak occurred
    pub cooling_peak_dd: String,
    /// Hour when system heating peak occurred
    pub heating_peak_hour: u32,
    /// Hour when system cooling peak occurred
    pub cooling_peak_hour: u32,
}

/// Combined sizing results from both stages.
#[derive(Debug, Clone)]
pub struct SizingResult {
    /// Zone-level sizing (Stage 1)
    pub zone_sizing: ZoneSizingResult,
    /// System-level sizing (Stage 2)
    pub system_sizing: SystemSizingResult,

    /// Design heating load per zone [W], sizing factor included (convenience alias)
    pub zone_peak_heating: HashMap<String, f64>,
    /// Design cooling load per zone [W], sizing factor included (convenience alias)
    pub zone_peak_cooling: HashMap<String, f64>,
    /// Design heating airflow per zone [kg/s]
    pub zone_heating_airflow: HashMap<String, f64>,
    /// Design cooling airflow per zone [kg/s]
    pub zone_cooling_airflow: HashMap<String, f64>,
    /// Design airflow per zone (max of heating and cooling) [kg/s]
    pub zone_design_airflow: HashMap<String, f64>,
    /// Total system heating capacity [W] (with sizing factor)
    pub system_heating_capacity: f64,
    /// Total system cooling capacity [W] (with sizing factor)
    pub system_cooling_capacity: f64,
    /// Total system airflow [kg/s]
    pub system_airflow: f64,
    /// Total system volume flow [m³/s]
    pub system_volume_flow: f64,
}

/// ASHRAE fraction of the daily range below the maximum for hours 1–24
/// (*Fundamentals* 2009 Ch. 14 Table 6), E+ `DefaultTempRangeMult`.
const DAILY_RANGE_FRACTION: [f64; 24] = [
    0.88, 0.92, 0.95, 0.98, 1.00, 0.98, 0.91, 0.74, 0.55, 0.38, 0.23, 0.13, 0.05, 0.00, 0.00, 0.06,
    0.14, 0.24, 0.39, 0.50, 0.59, 0.68, 0.75, 0.82,
];

/// The design day's dry-bulb at the end of hour `h` (1–24).
fn design_dry_bulb(dd: &DesignDayInput, h: u32) -> f64 {
    dd.design_temp - dd.daily_range * DAILY_RANGE_FRACTION[(h as usize - 1) % 24]
}

/// Set the moisture fields of a design-day record from its dry-bulb, following
/// E+ `SetUpDesignDay`: every humidity type but relative humidity fixes one
/// humidity ratio for the day from the maximum dry-bulb, and the air saturates
/// if it cools below that ratio's dew point.
fn set_design_humidity(wh: &mut WeatherHour, dd: &DesignDayInput) {
    let p = dd.pressure;
    let w = match dd.humidity_type {
        DesignDayHumidityType::Wetbulb => {
            psych::w_fn_tdb_twb_pb(dd.design_temp, dd.humidity_value.min(dd.design_temp), p)
        }
        DesignDayHumidityType::Dewpoint => psych::w_fn_tdp_pb(dd.humidity_value, p),
        DesignDayHumidityType::HumidityRatio => dd.humidity_value,
        DesignDayHumidityType::Enthalpy => psych::w_fn_tdb_h(dd.design_temp, dd.humidity_value),
        DesignDayHumidityType::RelativeHumidity => {
            psych::w_fn_tdb_rh_pb(wh.dry_bulb, dd.humidity_value / 100.0, p)
        }
    };
    let w = w.min(psych::w_fn_tdb_rh_pb(wh.dry_bulb, 1.0, p));
    wh.rel_humidity = 100.0 * psych::rh_fn_tdb_w_pb(wh.dry_bulb, w, p);
    wh.dew_point = psych::tdp_fn_w_pb(w, p).min(wh.dry_bulb);
}

/// The weather for one sizing timestep: E+ interpolates a design day's hourly
/// dry-bulb profile within the hour, and recomputes humidity from the result.
/// The day repeats, so hour 1 follows hour 24.
fn design_step_weather(
    dd: &DesignDayInput,
    weather_hours: &[WeatherHour],
    hour_index: usize,
    sub: u32,
    steps: u32,
) -> WeatherHour {
    let n = weather_hours.len();
    let prev = &weather_hours[(hour_index + n - 1) % n];
    let next = &weather_hours[(hour_index + 1) % n];
    let mut wh = weather_hours[hour_index].at_timestep(prev, next, sub, steps);
    set_design_humidity(&mut wh, dd);
    wh
}

/// Opaque sky cover of every design day [tenths]: clear, as E+
/// `SetUpDesignDay` sets it for a day without rain. With no horizontal
/// infrared given, the sky temperature then comes from the clear-sky
/// emissivity alone, the long-wave loss a cold clear night imposes.
const DESIGN_DAY_SKY_COVER: f64 = 0.0;

/// Generate 24 synthetic WeatherHour entries for a heating design day.
///
/// Heating design days have no solar radiation, a clear sky and the specified
/// wind speed.
fn generate_heating_design_weather(dd: &DesignDayInput) -> Vec<WeatherHour> {
    let mut hours = Vec::with_capacity(24);
    for h in 1..=24u32 {
        let mut wh = WeatherHour {
            year: 2024,
            month: dd.month,
            day: dd.day,
            hour: h,
            dry_bulb: design_dry_bulb(dd, h),
            dew_point: 0.0,
            rel_humidity: 0.0,
            pressure: dd.pressure,
            global_horiz_rad: 0.0, // no solar for heating design
            direct_normal_rad: 0.0,
            diffuse_horiz_rad: 0.0,
            wind_speed: dd.wind_speed,
            wind_direction: 0.0,
            opaque_sky_cover: DESIGN_DAY_SKY_COVER,
            horiz_ir_rad: 0.0, // missing: the sky comes from the emissivity model
        };
        set_design_humidity(&mut wh, dd);
        hours.push(wh);
    }
    hours
}

/// Generate 24 synthetic WeatherHour entries for a cooling design day.
///
/// Cooling design days use the ASHRAE daily-range profile below the design
/// temperature. Solar is estimated from a clear-sky model.
fn generate_cooling_design_weather(dd: &DesignDayInput, latitude: f64) -> Vec<WeatherHour> {
    let mut hours = Vec::with_capacity(24);

    for h in 1..=24u32 {
        // Simple clear-sky solar estimate
        let doy = {
            let days_in_months = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
            days_in_months[dd.month.min(12).saturating_sub(1) as usize] + dd.day
        };

        let declination = 23.45_f64.to_radians()
            * (2.0 * std::f64::consts::PI * (284 + doy) as f64 / 365.0).sin();
        let lat_rad = latitude.to_radians();
        let hour_angle_solar = (h as f64 - 12.5) * 15.0_f64.to_radians();
        let sin_altitude = lat_rad.sin() * declination.sin()
            + lat_rad.cos() * declination.cos() * hour_angle_solar.cos();
        let altitude = sin_altitude.max(0.0).asin();

        let (direct, diffuse) = if altitude > 0.01 {
            // Simple ASHRAE clear-sky model
            let air_mass = 1.0 / sin_altitude.max(0.05);
            let direct = 1080.0 * (-0.174 * air_mass).exp();
            let diffuse = 120.0 * altitude.sin();
            (direct, diffuse)
        } else {
            (0.0, 0.0)
        };

        let mut wh = WeatherHour {
            year: 2024,
            month: dd.month,
            day: dd.day,
            hour: h,
            dry_bulb: design_dry_bulb(dd, h),
            dew_point: 0.0,
            rel_humidity: 0.0,
            pressure: dd.pressure,
            global_horiz_rad: (direct * sin_altitude + diffuse).max(0.0),
            direct_normal_rad: direct.max(0.0),
            diffuse_horiz_rad: diffuse.max(0.0),
            wind_speed: dd.wind_speed,
            wind_direction: 0.0,
            opaque_sky_cover: DESIGN_DAY_SKY_COVER,
            horiz_ir_rad: 0.0, // missing: the sky comes from the emissivity model
        };
        set_design_humidity(&mut wh, dd);
        hours.push(wh);
    }
    hours
}

/// Whether a design day sizes heating. Validation refuses a `day_type` that is
/// neither heating nor cooling, or both.
pub fn is_heating_design_day(dd: &DesignDayInput) -> bool {
    dd.kind() == Some(DesignDayKind::Heating)
}

/// Whether a design day sizes cooling.
pub fn is_cooling_design_day(dd: &DesignDayInput) -> bool {
    dd.kind() == Some(DesignDayKind::Cooling)
}

/// Heating and cooling supply temperatures of a zone with no air loop [°C].
const DEFAULT_SUPPLY_TEMPS: (f64, f64) = (35.0, 13.0);

/// Heating and cooling design supply humidity ratios of a zone with no air
/// loop [kg/kg], E+ prototypes' usual `Sizing:Zone` values.
const DEFAULT_SUPPLY_HUMIDITY: (f64, f64) = (0.008, 0.008);
/// Smallest supply-to-zone temperature difference a design flow is
/// computed with [K], so a supply barely warmer (cooler) than the zone does
/// not size an unbounded flow.
const MIN_HEATING_SUPPLY_DT: f64 = 5.0;
const MIN_COOLING_SUPPLY_DT: f64 = 3.0;

/// How a zone's sizing loads on one side become supply-air flows.
#[derive(Debug, Clone, Copy)]
struct FlowBasis {
    heating: bool,
    /// Design supply temperature [°C]
    t_supply: f64,
    /// Specific heat at the design supply humidity [J/(kg·K)]
    cp: f64,
    /// Smallest supply-to-zone temperature difference [K]
    min_dt: f64,
}

impl FlowBasis {
    /// Supply flow [kg/s] that delivers `load` [W] to a zone at `t_zone`.
    fn flow(&self, load: f64, t_zone: f64) -> f64 {
        if load <= 0.0 {
            return 0.0;
        }
        let dt = if self.heating {
            self.t_supply - t_zone
        } else {
            t_zone - self.t_supply
        };
        load / (self.cp * dt.max(self.min_dt))
    }
}

/// A zone's design load [W] and flow [kg/s] on one side of one design day,
/// before the sizing factor, and the timestep and hour they come from.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DesignPeak {
    load: f64,
    flow: f64,
    hour: u32,
}

/// One zone's loads and flows on one side of a design day, each averaged
/// over the preceding `window` timesteps, wrapping round the day.
fn averaged_loads_and_flows(
    run: &DesignDayRun,
    zone: &str,
    basis: FlowBasis,
    window: usize,
) -> (Vec<f64>, Vec<f64>) {
    let (loads, flows): (Vec<f64>, Vec<f64>) = run
        .steps
        .iter()
        .zip(&run.step_temps)
        .map(|((_, step), temps)| {
            let (hl, cl) = step.get(zone).copied().unwrap_or((0.0, 0.0));
            let q = if basis.heating { hl } else { cl };
            let t = temps.get(zone).copied().unwrap_or(basis.t_supply);
            (q, basis.flow(q, t))
        })
        .unzip();
    (
        moving_average(&loads, window),
        moving_average(&flows, window),
    )
}

/// `values` averaged over the preceding `window` entries, wrapping round, as
/// E+ `General::MovingAvg`.
fn moving_average(values: &[f64], window: usize) -> Vec<f64> {
    let n = values.len();
    let window = window.clamp(1, n.max(1));
    (0..n)
        .map(|k| (0..window).map(|j| values[(k + n - j) % n]).sum::<f64>() / window as f64)
        .collect()
}

/// A zone's design load and flow from one design day: the largest averaged
/// load (its first timestep) and the averaged flow there.
fn design_day_peak(run: &DesignDayRun, zone: &str, basis: FlowBasis, window: usize) -> DesignPeak {
    let (loads, flows) = averaged_loads_and_flows(run, zone, basis, window);
    let mut peak = DesignPeak {
        load: 0.0,
        flow: 0.0,
        hour: 0,
    };
    for (k, (&load, &flow)) in loads.iter().zip(&flows).enumerate() {
        if load > peak.load {
            peak = DesignPeak {
                load,
                flow,
                hour: run.steps[k].0,
            };
        }
    }
    peak
}

/// A zone's design load and flow over the design days of one kind, with the
/// day they come from: the day needing the most flow, else (no day needs any)
/// the one with the largest load, as E+ chooses its final zone sizing day.
fn design_peak(
    runs: &[(String, DesignDayRun)],
    zone: &str,
    basis: FlowBasis,
    window: usize,
) -> Option<(String, DesignPeak)> {
    let mut best: Option<(String, DesignPeak)> = None;
    for (name, run) in runs {
        let peak = design_day_peak(run, zone, basis, window);
        let better = match &best {
            None => peak.load > 0.0,
            Some((_, b)) => peak.flow > b.flow || (peak.flow == b.flow && peak.load > b.load),
        };
        if better {
            best = Some((name.clone(), peak));
        }
    }
    best
}

/// A zone's flow at each hour of a design day: the averaged flow at the
/// timestep with the hour's largest averaged load, in the order of
/// `run.loads`.
fn hourly_flows(run: &DesignDayRun, zone: &str, basis: FlowBasis, window: usize) -> Vec<f64> {
    let (loads, flows) = averaged_loads_and_flows(run, zone, basis, window);
    let mut hourly: Vec<(u32, f64, f64)> = Vec::new();
    for (k, (hour, _)) in run.steps.iter().enumerate() {
        match hourly.last_mut() {
            Some((h, load, flow)) if h == hour => {
                if loads[k] > *load {
                    *load = loads[k];
                    *flow = flows[k];
                }
            }
            _ => hourly.push((*hour, loads[k], flows[k])),
        }
    }
    hourly.into_iter().map(|(_, _, flow)| flow).collect()
}

/// Zone setpoints held during sizing, from the thermostats.
#[derive(Debug, Default)]
struct SizingSetpoints {
    heating: HashMap<String, f64>,
    cooling: HashMap<String, f64>,
    /// Hourly design-day schedules, for the thermostats that give them.
    dd_heating: HashMap<String, Vec<f64>>,
    dd_cooling: HashMap<String, Vec<f64>>,
}

/// How each design day is stepped through.
#[derive(Debug, Clone, Copy)]
struct SizingSteps {
    /// Fewest repetitions of a design day; loads come from the last repetition.
    min_warmup_days: usize,
    /// Repetitions after which an unconverged design day is used anyway.
    max_warmup_days: usize,
    per_hour: u32,
    /// Timesteps the loads are averaged over before their peak is taken.
    averaging_window: usize,
}

/// Where zone heat leaves through the return instead of the room during
/// sizing: return-air lighting on these loops' zones, and each data-centre
/// zone's hot-aisle bypass at its cooling supply temperature.
#[derive(Clone, Copy)]
struct ReturnHeatPaths<'a> {
    lighting_zones: &'a HashSet<String>,
    supply_temps: &'a HashMap<String, (f64, f64)>,
}

/// The (heating, cooling) setpoints a zone is held between on a design day:
/// the design day's own setpoint `sp` on its side, and the thermostat's other
/// setpoint `off` beyond it (no wider than `sp` itself), else `sp` on both.
fn design_day_dual_setpoints(is_heating_dd: bool, sp: f64, off: Option<f64>) -> (f64, f64) {
    if is_heating_dd {
        (sp, off.map_or(sp, |c| c.max(sp)))
    } else {
        (off.map_or(sp, |h| h.min(sp)), sp)
    }
}

/// Run a single design day through the envelope with ideal HVAC holding
/// zones at their setpoint temperature, returning per-zone loads at each hour.
///
/// Returns: Vec of (hour, HashMap<zone_name, (heating_load, cooling_load)>)
fn run_single_design_day(
    env: &mut BuildingEnvelope,
    dd: &DesignDayInput,
    weather_hours: &[WeatherHour],
    zone_setpoints: &HashMap<String, f64>, // setpoint to hold zone at
    off_setpoints: &HashMap<String, f64>,  // the other side's setpoint
    zone_hourly_setpoints: &HashMap<String, Vec<f64>>, // per-zone hourly override
    oa_handled_by_hvac: &HashMap<String, bool>,
    return_paths: ReturnHeatPaths,
    steps: SizingSteps,
) -> DesignDayRun {
    let is_heating_dd = is_heating_design_day(dd);

    // Internal gains mode: use the design day's explicit setting, or default
    // based on day_type (heating → Off, cooling → Full).
    //
    // Full mode: all schedules at 1.0 (constant).  With constant gains and
    // thermal mass, the zone reaches steady state where cooling load = total
    // gains.  This is conservative for cooling sizing.
    //
    // E+ uses SummerDesignDay schedule profiles (typically constant 1.0 for
    // lights/equipment, low for occupancy).  For OpenBSE, Full mode is the
    // closest match since we don't have design-day-specific schedule values.
    use openbse_core::ports::SizingInternalGains;
    let gains_mode = dd.internal_gains.unwrap_or({
        if is_heating_dd {
            SizingInternalGains::Off
        } else {
            SizingInternalGains::Full
        }
    });

    // ── Enable ideal loads on all conditioned zones during sizing ─────────
    //
    // The ideal loads approach computes the exact Q_HVAC needed to hold each
    // zone at its setpoint, matching E+'s sizing methodology. The previous
    // approach (massive supply flow at zone setpoint temperature) only captured
    // ~88% of the true load because:
    //   T_zone = (numerator + MCPSYS × T_sp) / (denom + MCPSYS)
    // With finite MCPSYS, T_zone ≠ T_sp exactly, and calc_zone_loads reports
    // Q = MCPSYS × (T_zone − T_sp), which is less than the true ideal load.
    //
    // Save the original ideal_loads state so we can restore it after sizing.
    use openbse_envelope::zone::IdealLoadsAirSystem;

    let original_ideal_loads: Vec<Option<IdealLoadsAirSystem>> = env
        .zones
        .iter()
        .map(|z| z.input.ideal_loads.clone())
        .collect();
    // A thermostat's setpoint schedules hold the run's setpoints; a design day
    // holds its own (`design_day_*_setpoints`), as E+ reads the schedules'
    // design-day day types, so they are set aside while sizing.
    let original_setpoint_schedules: Vec<(Option<String>, Option<String>)> = env
        .zones
        .iter_mut()
        .map(|z| std::mem::take(&mut z.input.setpoint_schedules))
        .collect();

    // The zone floats between its heating and cooling setpoints, as E+ zone
    // sizing holds the thermostat's dual setpoints: the design day sets its
    // own side, the thermostat's setpoint the other.
    for zone in &mut env.zones {
        if zone.input.conditioned && zone.input.ideal_loads.is_none() {
            let sp = zone_setpoints
                .get(&zone.input.name)
                .copied()
                .unwrap_or(21.0);
            let off = off_setpoints.get(&zone.input.name).copied();
            let (heating_setpoint, cooling_setpoint) =
                design_day_dual_setpoints(is_heating_dd, sp, off);
            zone.input.ideal_loads = Some(IdealLoadsAirSystem {
                heating_capacity: 1_000_000.0,
                cooling_capacity: 1_000_000.0,
                heating_setpoint,
                cooling_setpoint,
            });
        }
    }

    // Reset zone temperatures, humidity, and BDF state to setpoint
    for zone in &mut env.zones {
        let sp = zone_setpoints
            .get(&zone.input.name)
            .copied()
            .unwrap_or(21.0);
        zone.temp = sp;
        zone.temp_prev = sp;
        zone.temp_prev2 = sp;
        zone.temp_prev3 = sp;
        zone.temp_order = 0;
        // Reset humidity BDF state to initial value
        zone.humidity_ratio = 0.008;
        zone.w_prev = 0.008;
        zone.w_prev2 = 0.008;
        zone.w_prev3 = 0.008;
        zone.w_order = 0;
    }

    // The last day's loads at every timestep, for the moving average.
    let mut last_day_steps: StepLoads = Vec::new();
    let mut last_day_temps: Vec<HashMap<String, f64>> = Vec::new();
    let mut last_day_hours: Vec<SizingHour> = Vec::new();
    let tph = steps.per_hour.max(1);
    let dt = 3600.0 / tph as f64;

    let mut previous_day: Option<HashMap<String, DayExtremes>> = None;
    let mut days_run = 0;
    let mut converged = false;
    while !converged && days_run < steps.max_warmup_days {
        let day_num = days_run;
        days_run += 1;
        last_day_steps.clear();
        last_day_temps.clear();
        last_day_hours.clear();
        let mut this_day: HashMap<String, DayExtremes> = HashMap::new();

        for i in 0..weather_hours.len() {
            let hour = (i + 1) as u32;

            // ── Update zone setpoints from design-day hourly schedule ─────
            //
            // E+ DOE prototypes use SummerDesignDay setpoint schedules that
            // raise the cooling setpoint during unoccupied hours (thermostat
            // setup), then recover at occupancy start.  The pulldown spike
            // when recovering from 27°C → 24°C drives equipment sizing.
            //
            // If the design day has a cooling_setpoint_schedule, update each
            // zone's ideal loads setpoint for this hour.  Otherwise the
            // constant thermostat setpoint is used (set once above).
            if let Some(ref sched) = dd.cooling_setpoint_schedule {
                if sched.len() == 24 {
                    let sp_hour = sched[(hour as usize - 1).min(23)];
                    for zone in &mut env.zones {
                        if let Some(ref mut il) = zone.input.ideal_loads {
                            il.cooling_setpoint = sp_hour;
                            // For cooling DD: heating setpoint stays low so we
                            // only size cooling, not inadvertent heating.
                            il.heating_setpoint = sp_hour.min(il.heating_setpoint);
                        }
                    }
                }
            }
            // A thermostat's own design-day schedule (E+ Summer/WinterDesignDay
            // setpoints) holds its zones at that hour's setpoint instead.
            for zone in &mut env.zones {
                let Some(sched) = zone_hourly_setpoints.get(&zone.input.name) else {
                    continue;
                };
                let sp_hour = sched[(hour as usize - 1).min(sched.len() - 1)];
                if let Some(ref mut il) = zone.input.ideal_loads {
                    if is_heating_dd {
                        il.heating_setpoint = sp_hour;
                        il.cooling_setpoint = il.cooling_setpoint.max(sp_hour);
                    } else {
                        il.cooling_setpoint = sp_hour;
                        il.heating_setpoint = il.heating_setpoint.min(sp_hour);
                    }
                }
            }

            // Run sub-hourly timesteps within each hour
            // (matches the simulation timestep so CTF coefficients are correct)
            for sub in 0..tph {
                let wh = &design_step_weather(dd, weather_hours, i, sub + 1, tph);
                let ctx = SimulationContext {
                    timestep: TimeStep {
                        month: dd.month,
                        day: dd.day,
                        hour,
                        sub_hour: sub + 1,
                        timesteps_per_hour: tph,
                        sim_time_s: (day_num * 86400 + i * 3600) as f64 + sub as f64 * dt,
                        dt,
                    },
                    outdoor_air: wh.to_air_state(),
                    day_type: DayType::SizingDay,
                    is_sizing: true,
                    sizing_internal_gains: gains_mode,
                };

                // No supply air — ideal loads handles HVAC directly. The envelope
                // puts lighting return-air heat in the zone air when no return
                // carries it; on loops whose return would, take it back out.
                env.update_daylighting(&ctx, wh);
                let mut return_heat: HashMap<String, f64> = env
                    .lighting_return_air_gains(&ctx)
                    .into_iter()
                    .filter(|(zone, _)| return_paths.lighting_zones.contains(zone))
                    .collect();
                for (zone, q) in hot_aisle_bypass(env, &ctx, return_paths.supply_temps) {
                    *return_heat.entry(zone).or_default() += q;
                }
                let hvac = ZoneHvacConditions {
                    oa_handled_by_hvac: oa_handled_by_hvac.clone(),
                    other_sensible_gains: return_heat
                        .iter()
                        .map(|(zone, q)| (zone.clone(), -q))
                        .collect(),
                    ..Default::default()
                };

                let result = env.solve_timestep(&ctx, wh, &hvac);
                env.update_bdf_history();

                let step_loads = env
                    .zones
                    .iter()
                    .map(|zone| {
                        let name = &zone.input.name;
                        let hl = result.zone_heating_loads.get(name).copied().unwrap_or(0.0);
                        let cl = result.zone_cooling_loads.get(name).copied().unwrap_or(0.0);
                        this_day
                            .entry(name.clone())
                            .or_insert_with(DayExtremes::new)
                            .record(zone.temp, hl, cl);
                        (name.clone(), (hl, cl))
                    })
                    .collect();
                last_day_steps.push((hour, step_loads));
                last_day_temps.push(
                    env.zones
                        .iter()
                        .map(|z| (z.input.name.clone(), z.temp))
                        .collect(),
                );
                if sub + 1 == tph {
                    last_day_hours.push(sizing_hour(
                        env,
                        hour,
                        wh,
                        oa_handled_by_hvac,
                        &return_heat,
                    ));
                }
            }
        }
        converged = days_run >= steps.min_warmup_days
            && previous_day
                .as_ref()
                .is_some_and(|prev| day_converged(&this_day, prev));
        previous_day = Some(this_day);
    }
    if !converged {
        log::warn!(
            "Design day '{}' did not converge in {} days; sizing uses the last day",
            dd.name,
            days_run
        );
    }

    // ── Restore original ideal_loads state ────────────────────────────────
    for (zone, orig) in env.zones.iter_mut().zip(original_ideal_loads.into_iter()) {
        zone.input.ideal_loads = orig;
    }
    for (zone, orig) in env
        .zones
        .iter_mut()
        .zip(original_setpoint_schedules.into_iter())
    {
        zone.input.setpoint_schedules = orig;
    }

    DesignDayRun {
        loads: hourly_peaks_of_averaged_loads(&last_day_steps, steps.averaging_window),
        steps: last_day_steps,
        step_temps: last_day_temps,
        hours: last_day_hours,
    }
}

/// Server exhaust each data-centre zone sends straight to its unit [W].
///
/// At run time the captured share of the hot aisle bypasses the room
/// (`hot_aisle_return` in the driver): it is no room load and heats the unit's
/// return. Sizing takes it the same way, at the zone's cooling supply
/// temperature and its current air temperature, with the unit taking at least
/// the captured flow, so the unit's design flow carries only the room's own
/// load and its coil is sized on the hot return it sees in operation.
fn hot_aisle_bypass(
    env: &BuildingEnvelope,
    ctx: &SimulationContext,
    zone_supply_temps: &HashMap<String, (f64, f64)>,
) -> Vec<(String, f64)> {
    use openbse_core::ports::SizingInternalGains;
    let (hour, dow) = (
        ctx.timestep.hour,
        env.schedule_day_type(ctx.timestep.month, ctx.timestep.day),
    );
    env.zones
        .iter()
        .filter_map(|z| {
            let dc = z.input.data_center.as_ref()?;
            let fraction = dc
                .it_load_schedule
                .as_ref()
                .map_or(1.0, |s| env.schedule_manager.fraction(s, hour, dow));
            // The IT gain as the design day's internal-gains mode sets it.
            let level = match ctx.sizing_internal_gains {
                SizingInternalGains::Off => 0.0,
                SizingInternalGains::Full => 1.0,
                SizingInternalGains::Scheduled => fraction,
                SizingInternalGains::FullWhenOccupied => (fraction > 0.0) as u8 as f64,
            };
            let t_supply = zone_supply_temps.get(&z.input.name)?.1;
            let q = design_bypass_heat(
                dc,
                dc.it_load_w() * level,
                t_supply,
                z.temp,
                z.humidity_ratio,
            );
            (q > 0.0).then(|| (z.input.name.clone(), q))
        })
        .collect()
}

/// The captured hot-aisle exhaust's heat above the room [W], for a unit that
/// takes at least the captured flow (the driver's `hot_aisle_return`).
fn design_bypass_heat(
    dc: &openbse_envelope::zone::DataCenterConfig,
    p_it: f64,
    t_supply: f64,
    t_zone: f64,
    w: f64,
) -> f64 {
    if p_it <= 0.0 {
        return 0.0;
    }
    let cp = psych::cp_air_fn_w(w);
    let rho = psych::rho_air_fn_pb_tdb_w(101_325.0, t_supply, w);
    let m_it = dc.it_mass_flow(p_it, t_supply, rho, cp);
    let t_hot = t_supply + p_it / (m_it * cp);
    dc.containment_efficiency.clamp(0.0, 1.0) * m_it * cp * (t_hot - t_zone)
}

/// Outdoor state and zone states at the end of a design-day hour. Coil sizing
/// fills in the zone flows, which depend on the sized loads.
fn sizing_hour(
    env: &BuildingEnvelope,
    hour: u32,
    wh: &WeatherHour,
    oa_handled_by_hvac: &HashMap<String, bool>,
    return_heat: &HashMap<String, f64>,
) -> SizingHour {
    let zones = env
        .zones
        .iter()
        .map(|z| {
            let direct_oa = !oa_handled_by_hvac
                .get(&z.input.name)
                .copied()
                .unwrap_or(false);
            let state = ZoneHour {
                flow: 0.0,
                temp: z.temp,
                outdoor_inflow: z.infiltration_mass_flow
                    + z.ventilation_mass_flow
                    + if direct_oa {
                        z.outdoor_air_mass_flow
                    } else {
                        0.0
                    },
                latent: z.people_latent + z.equipment_latent,
                return_heat: return_heat.get(&z.input.name).copied().unwrap_or(0.0),
            };
            (z.input.name.clone(), state)
        })
        .collect();
    SizingHour {
        hour,
        t_out: wh.dry_bulb,
        w_out: psych::w_fn_tdp_pb(wh.dew_point, wh.pressure),
        zones,
    }
}

/// What one design day's sizing run yields.
struct DesignDayRun {
    /// Each hour's peak averaged loads.
    loads: StepLoads,
    /// The last day's loads at every timestep, before averaging.
    steps: StepLoads,
    /// Each zone's air temperature at the end of every timestep [°C].
    step_temps: Vec<HashMap<String, f64>>,
    hours: Vec<SizingHour>,
}

/// A zone's temperature range and peak loads over one day.
#[derive(Debug, Clone, Copy)]
struct DayExtremes {
    t_min: f64,
    t_max: f64,
    heating: f64,
    cooling: f64,
}

impl DayExtremes {
    fn new() -> Self {
        Self {
            t_min: f64::INFINITY,
            t_max: f64::NEG_INFINITY,
            heating: 0.0,
            cooling: 0.0,
        }
    }

    fn record(&mut self, temp: f64, heating: f64, cooling: f64) {
        self.t_min = self.t_min.min(temp);
        self.t_max = self.t_max.max(temp);
        self.heating = self.heating.max(heating);
        self.cooling = self.cooling.max(cooling);
    }
}

/// Whether a design day repeats itself, by the E+ warmup test
/// (`HeatBalanceManager::CheckWarmupConvergence`, `Building` defaults): every
/// zone's daily temperature extremes within 0.4 K of the day before, and its peak
/// loads within 4%, with loads below 100 W counted as 100 W.
fn day_converged(
    today: &HashMap<String, DayExtremes>,
    yesterday: &HashMap<String, DayExtremes>,
) -> bool {
    const TEMP_TOL: f64 = 0.4;
    const LOAD_TOL: f64 = 0.04;
    const MIN_LOAD: f64 = 100.0;
    let load_close = |a: f64, b: f64| {
        let (a, b) = (a.max(MIN_LOAD), b.max(MIN_LOAD));
        (a - b).abs() / b <= LOAD_TOL
    };
    today.iter().all(|(zone, d)| {
        yesterday.get(zone).is_some_and(|y| {
            (d.t_min - y.t_min).abs() <= TEMP_TOL
                && (d.t_max - y.t_max).abs() <= TEMP_TOL
                && load_close(d.heating, y.heating)
                && load_close(d.cooling, y.cooling)
        })
    })
}

/// Zone (heating, cooling) loads per timestep, tagged with their hour.
type StepLoads = Vec<(u32, HashMap<String, (f64, f64)>)>;

/// Each hour's peak over its timesteps of the loads averaged over the
/// preceding `window` timesteps, wrapping round the day, as E+ averages its
/// zone sizing loads (General::MovingAvg) before taking the peak.
fn hourly_peaks_of_averaged_loads(steps: &StepLoads, window: usize) -> StepLoads {
    let n_steps = steps.len();
    let window = window.clamp(1, n_steps.max(1));
    let mut hourly: StepLoads = Vec::new();
    for (k, (hour, step_loads)) in steps.iter().enumerate() {
        let averaged: HashMap<String, (f64, f64)> = step_loads
            .keys()
            .map(|name| {
                let (mut h, mut c) = (0.0, 0.0);
                for back in 0..window {
                    let (_, loads) = &steps[(k + n_steps - back) % n_steps];
                    let (hl, cl) = loads.get(name).copied().unwrap_or((0.0, 0.0));
                    h += hl;
                    c += cl;
                }
                (name.clone(), (h / window as f64, c / window as f64))
            })
            .collect();
        match hourly.last_mut() {
            Some((h, loads)) if h == hour => {
                for (name, (hl, cl)) in averaged {
                    let entry = loads.entry(name).or_insert((0.0, 0.0));
                    entry.0 = entry.0.max(hl);
                    entry.1 = entry.1.max(cl);
                }
            }
            _ => hourly.push((*hour, averaged)),
        }
    }
    hourly
}

/// Stage 1: Zone Sizing — run ALL design days and find peak zone loads.
///
/// Runs each heating design day and records peak heating loads per zone.
/// Runs each cooling design day and records peak cooling loads per zone.
/// Takes the maximum across all design days of each type.
fn run_zone_sizing(
    env: &mut BuildingEnvelope,
    design_days: &[DesignDayInput],
    setpoints: &SizingSetpoints,
    zone_supply_temps: &HashMap<String, (f64, f64)>,
    zone_supply_humidity: &HashMap<String, (f64, f64)>,
    latitude: f64,
    heating_sizing_factor: f64,
    cooling_sizing_factor: f64,
    oa_handled_by_hvac: &HashMap<String, bool>,
    return_air_zones: &HashSet<String>,
    steps: SizingSteps,
    sizing_fan_delta_t: f64,
) -> (ZoneSizingResult, SystemSizingResult) {
    let mut zone_peak_heating: HashMap<String, f64> = HashMap::new();
    let mut zone_peak_cooling: HashMap<String, f64> = HashMap::new();
    let mut zone_heating_dd: HashMap<String, String> = HashMap::new();
    let mut zone_cooling_dd: HashMap<String, String> = HashMap::new();
    let mut zone_heating_peak_hour: HashMap<String, u32> = HashMap::new();
    let mut zone_cooling_peak_hour: HashMap<String, u32> = HashMap::new();

    // Initialize
    for zone in &env.zones {
        let name = zone.input.name.clone();
        zone_peak_heating.insert(name.clone(), 0.0);
        zone_peak_cooling.insert(name.clone(), 0.0);
        zone_heating_dd.insert(name.clone(), String::new());
        zone_cooling_dd.insert(name.clone(), String::new());
        zone_heating_peak_hour.insert(name.clone(), 0);
        zone_cooling_peak_hour.insert(name, 0);
    }

    // ── Run ALL heating design days (in parallel) ─────────────────────────
    use rayon::prelude::*;

    let heating_dds: Vec<_> = design_days
        .iter()
        .filter(|dd| is_heating_design_day(dd))
        .collect();

    log::info!(
        "Zone sizing: running {} heating DDs in parallel",
        heating_dds.len()
    );
    let heating_results: Vec<_> = heating_dds
        .par_iter()
        .map(|dd| {
            let weather_hours = generate_heating_design_weather(dd);
            let mut env_copy = env.clone();
            let loads = run_single_design_day(
                &mut env_copy,
                dd,
                &weather_hours,
                &setpoints.heating,
                &setpoints.cooling,
                &setpoints.dd_heating,
                oa_handled_by_hvac,
                ReturnHeatPaths {
                    lighting_zones: return_air_zones,
                    supply_temps: zone_supply_temps,
                },
                steps,
            );
            (dd.name.clone(), loads)
        })
        .collect();

    // ── Run ALL cooling design days (in parallel) ────────────────────────
    let cooling_dds: Vec<_> = design_days
        .iter()
        .filter(|dd| is_cooling_design_day(dd))
        .collect();

    log::info!(
        "Zone sizing: running {} cooling DDs in parallel",
        cooling_dds.len()
    );
    let cooling_results: Vec<_> = cooling_dds
        .par_iter()
        .map(|dd| {
            let weather_hours = generate_cooling_design_weather(dd, latitude);
            let mut env_copy = env.clone();
            let loads = run_single_design_day(
                &mut env_copy,
                dd,
                &weather_hours,
                &setpoints.cooling,
                &setpoints.heating,
                &setpoints.dd_cooling,
                oa_handled_by_hvac,
                ReturnHeatPaths {
                    lighting_zones: return_air_zones,
                    supply_temps: zone_supply_temps,
                },
                steps,
            );
            (dd.name.clone(), loads)
        })
        .collect();

    // ── Design loads and flows, per zone and design day ─────────────────
    //
    // As E+ (`sizeZoneSpaceEquipmentPart1`, `updateZoneSizingEndDay`): each
    // timestep's load becomes a flow with that timestep's zone temperature and
    // the specific heat at the design supply humidity; loads and flows are
    // averaged over the window; the design load is the largest averaged load
    // and the design flow the averaged flow at that timestep. Of several design
    // days, the one needing the most flow sets both (`updateZoneSizingEndZoneSizingCalc`).
    let site_p = design_days.first().map(|d| d.pressure).unwrap_or(101325.0);
    let rho_site = site_p / (287.042 * 293.15);
    let window = steps.averaging_window;
    let mut zone_heating_airflow: HashMap<String, f64> = HashMap::new();
    let mut zone_cooling_airflow: HashMap<String, f64> = HashMap::new();
    let mut zone_design_airflow: HashMap<String, f64> = HashMap::new();
    // Per zone: cooling flow basis and flow floor (outdoor air, minimum design
    // cooling flow) [kg/s], to turn its design-day loads into the hourly flows
    // of coincident sizing.
    let mut cool_flow_basis: HashMap<String, (FlowBasis, f64)> = HashMap::new();

    for zone in &env.zones {
        let name = &zone.input.name;
        let (heating_supply_temp, cooling_supply_temp) = zone_supply_temps
            .get(name)
            .copied()
            .unwrap_or(DEFAULT_SUPPLY_TEMPS);
        let (w_heat, w_cool) = zone_supply_humidity
            .get(name)
            .copied()
            .unwrap_or(DEFAULT_SUPPLY_HUMIDITY);
        let heat_basis = FlowBasis {
            heating: true,
            t_supply: heating_supply_temp,
            cp: psych::cp_air_fn_w(w_heat),
            min_dt: MIN_HEATING_SUPPLY_DT,
        };
        // sizing_fan_delta_t adds the fan's temperature rise to the cooling
        // supply temperature during sizing only.
        let cool_basis = FlowBasis {
            heating: false,
            t_supply: cooling_supply_temp + sizing_fan_delta_t,
            cp: psych::cp_air_fn_w(w_cool),
            min_dt: MIN_COOLING_SUPPLY_DT,
        };

        let heat = design_peak(&heating_results, name, heat_basis, window);
        let cool = design_peak(&cooling_results, name, cool_basis, window);
        if let Some((dd, peak)) = &heat {
            zone_peak_heating.insert(name.clone(), peak.load);
            zone_heating_dd.insert(name.clone(), dd.clone());
            zone_heating_peak_hour.insert(name.clone(), peak.hour);
        }
        if let Some((dd, peak)) = &cool {
            zone_peak_cooling.insert(name.clone(), peak.load);
            zone_cooling_dd.insert(name.clone(), dd.clone());
            zone_cooling_peak_hour.insert(name.clone(), peak.hour);
        }

        // The zone's minimum outdoor-air flow is a floor on both design
        // flows, as in E+ (UpdateZoneSizing). The OA load itself is not part
        // of the zone load: the central coil meets it at the mixed-air state.
        let m_oa = zone
            .input
            .design_outdoor_air_flow()
            .map_or(0.0, |v_oa| v_oa * rho_site);
        // The zone's minimum design cooling flow (air-change limits) is a
        // floor on the cooling flow like the outdoor air, at the same standard
        // density, as E+ DesignDayWithLimit raises DesCoolVolFlow and every
        // CoolFlowSeq step to max(DesCoolMinAirFlow, DesCoolMinAirFlow2, MinOA).
        let m_cool_floor = m_oa.max(zone.input.minimum_design_cooling_flow() * rho_site);
        let m_heat = (heating_sizing_factor * heat.as_ref().map_or(0.0, |(_, p)| p.flow)).max(m_oa);
        let m_cool =
            (cooling_sizing_factor * cool.as_ref().map_or(0.0, |(_, p)| p.flow)).max(m_cool_floor);
        let m_design = m_heat.max(m_cool).max(0.01); // minimum 0.01 kg/s

        zone_heating_airflow.insert(name.clone(), m_heat);
        zone_cooling_airflow.insert(name.clone(), m_cool);
        zone_design_airflow.insert(name.clone(), m_design);
        cool_flow_basis.insert(name.clone(), (cool_basis, m_cool_floor));
    }

    // Everything here is for one instance of a multiplied zone, because that is
    // what the run simulates; main.rs multiplies the energy once.

    // The sizing factors make these the zones' design loads, as E+ scales the
    // zone's final design load, flow and flow sequence
    // (updateZoneSizingEndZoneSizingCalc7). Everything sized from them inherits
    // the margin once, so nothing downstream applies a factor again.
    zone_peak_heating
        .values_mut()
        .for_each(|q| *q *= heating_sizing_factor);
    zone_peak_cooling
        .values_mut()
        .for_each(|q| *q *= cooling_sizing_factor);

    // Each cooling design day's zone cooling flows, hour by hour (the
    // averaged flow at the timestep of the hour's peak averaged load), with
    // the same floor (E+ CoolFlowSeq).
    let hourly_cooling_flows = |run: &DesignDayRun| -> Vec<HashMap<String, f64>> {
        let per_zone: Vec<(String, Vec<f64>, f64)> = cool_flow_basis
            .iter()
            .map(|(name, &(basis, floor))| {
                (name.clone(), hourly_flows(run, name, basis, window), floor)
            })
            .collect();
        (0..run.loads.len())
            .map(|h| {
                per_zone
                    .iter()
                    .map(|(name, flows, floor)| {
                        let flow = cooling_sizing_factor * flows.get(h).copied().unwrap_or(0.0);
                        (name.clone(), flow.max(*floor))
                    })
                    .collect()
            })
            .collect()
    };
    let zone_cooling_flow_sequences: Vec<_> = cooling_results
        .iter()
        .map(|(_, run)| hourly_cooling_flows(run))
        .collect();

    let cooling_days = cooling_results
        .iter()
        .zip(&zone_cooling_flow_sequences)
        .map(|((name, run), flows)| {
            let mut hours = run.hours.clone();
            for (hour, flow) in hours.iter_mut().zip(flows) {
                for (zone, state) in &mut hour.zones {
                    state.flow = flow.get(zone).copied().unwrap_or(0.0);
                }
            }
            SizingDay {
                name: name.clone(),
                hours,
            }
        })
        .collect();
    let heating_days = heating_results
        .iter()
        .map(|(name, run)| SizingDay {
            name: name.clone(),
            hours: run.hours.clone(),
        })
        .collect();

    let system = coincident_peaks(env, &heating_results, &cooling_results);
    let zone = ZoneSizingResult {
        zone_peak_heating,
        zone_peak_cooling,
        zone_heating_dd,
        zone_cooling_dd,
        zone_heating_peak_hour,
        zone_cooling_peak_hour,
        zone_heating_airflow,
        zone_cooling_airflow,
        zone_design_airflow,
        zone_cooling_flow_sequences,
        cooling_days,
        heating_days,
    };
    (zone, system)
}

/// Stage 2: System Sizing — the coincident peak system loads.
///
/// At each timestep of each design day, sum the zone loads of the zone-sizing
/// runs (every zone instance, since plant pumps size from it); the largest sum
/// is the load the system meets at once (E+ `Sizing:System` coincident loads).
fn coincident_peaks(
    env: &BuildingEnvelope,
    heating_results: &[(String, DesignDayRun)],
    cooling_results: &[(String, DesignDayRun)],
) -> SystemSizingResult {
    let peak = |results: &[(String, DesignDayRun)], heating: bool| {
        let mut best = (0.0_f64, String::new(), 0_u32);
        for (dd_name, run) in results {
            for (hour, zone_loads) in &run.loads {
                let total: f64 = env
                    .zones
                    .iter()
                    .filter_map(|z| {
                        let &(hl, cl) = zone_loads.get(&z.input.name)?;
                        let q = if heating { hl } else { cl };
                        Some(q * z.input.zone_multiplier as f64)
                    })
                    .sum();
                if total > best.0 {
                    best = (total, dd_name.clone(), *hour);
                }
            }
        }
        best
    };
    let (coincident_peak_heating, heating_peak_dd, heating_peak_hour) = peak(heating_results, true);
    let (coincident_peak_cooling, cooling_peak_dd, cooling_peak_hour) =
        peak(cooling_results, false);
    SystemSizingResult {
        coincident_peak_heating,
        coincident_peak_cooling,
        heating_peak_dd,
        cooling_peak_dd,
        heating_peak_hour,
        cooling_peak_hour,
    }
}

/// Each month's 99.6th percentile dry-bulb from weather data, 12 values.
///
/// These are percentiles of each month's own samples, used only as differences
/// between months. They are not the annual 0.4% design condition.
fn monthly_peak_dry_bulb(weather_hours: &[WeatherHour]) -> [f64; 12] {
    let mut by_month: [Vec<f64>; 12] = Default::default();
    for wh in weather_hours {
        let m = (wh.month.saturating_sub(1)).min(11) as usize;
        by_month[m].push(wh.dry_bulb);
    }
    std::array::from_fn(|i| {
        let v = &mut by_month[i];
        if v.is_empty() {
            return 0.0;
        }
        v.sort_by(|a, b| a.total_cmp(b));
        let idx = ((v.len() as f64 * 0.996) as usize).min(v.len() - 1);
        v[idx]
    })
}

/// Typical representative day of each month (used for solar position in generated DDs).
const MONTH_REPRESENTATIVE_DAYS: [u32; 12] = [17, 15, 16, 15, 15, 11, 17, 16, 15, 15, 14, 10];

/// Auto-generate monthly cooling design days from the user's anchor cooling DD.
///
/// The user defines one (or more) cooling design days (e.g. "Boulder Cooling 0.4%"
/// for July). We automatically generate a cooling DD for every other month by:
///
/// 1. Taking the anchor month's 99.6th percentile temperature from the weather file.
/// 2. For each other month, scaling the anchor DD's design temp by the difference
///    in the monthly 99.6th percentile temperatures.
/// 3. Keeping all other DD properties (humidity, pressure, wind, daily range)
///    from the anchor DD.
/// 4. Setting the correct month/day so the solar calculation uses the right sun
///    position for that month.
///
/// This matches the approach used by tools like IES-VE: one user-defined peak DD,
/// with shoulder-season DDs auto-generated so the sizing can catch cases where
/// lower sun angles cause higher solar gains despite cooler outdoor temperatures.
fn generate_monthly_cooling_dds(
    user_cooling_dds: &[&DesignDayInput],
    weather_hours: &[WeatherHour],
) -> Vec<DesignDayInput> {
    if user_cooling_dds.is_empty() || weather_hours.is_empty() {
        return Vec::new();
    }

    // Find the single anchor DD: the one with the highest design temp (peak summer)
    let anchor = user_cooling_dds
        .iter()
        .max_by(|a, b| a.design_temp.total_cmp(&b.design_temp))
        .unwrap();

    let anchor_month_idx = (anchor.month.saturating_sub(1)).min(11) as usize;

    // Compute monthly 99.6th percentile temperatures from actual weather
    let monthly_peak = monthly_peak_dry_bulb(weather_hours);
    let anchor_peak = monthly_peak[anchor_month_idx];

    if anchor_peak <= 0.0 {
        log::warn!("Auto monthly DDs: anchor month has zero peak temp, skipping generation");
        return Vec::new();
    }

    // Months already covered by user-defined cooling DDs
    let user_months: std::collections::HashSet<u32> =
        user_cooling_dds.iter().map(|dd| dd.month).collect();

    let mut generated = Vec::new();

    for month in 1u32..=12 {
        if user_months.contains(&month) {
            continue; // User already defined a DD for this month
        }

        let m_idx = (month - 1) as usize;
        let month_peak = monthly_peak[m_idx];

        if month_peak <= 0.0 {
            continue; // No data for this month
        }

        // Scale anchor design temp by the difference in monthly peaks
        let delta = month_peak - anchor_peak;
        let scaled_temp = anchor.design_temp + delta;

        // Only generate for months where it could matter (temp within 20°C of anchor)
        // This naturally skips winter months for a cooling DD
        if scaled_temp < anchor.design_temp - 20.0 {
            continue;
        }

        let month_name = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ][m_idx];
        let day = MONTH_REPRESENTATIVE_DAYS[m_idx];

        generated.push(DesignDayInput {
            name: format!("{} (auto-{})", anchor.name, month_name),
            design_temp: scaled_temp,
            daily_range: anchor.daily_range,
            humidity_type: anchor.humidity_type,
            humidity_value: match anchor.humidity_type {
                // Partial humid scaling; the other types carry no temperature.
                DesignDayHumidityType::Wetbulb | DesignDayHumidityType::Dewpoint => {
                    anchor.humidity_value + delta * 0.5
                }
                _ => anchor.humidity_value,
            },
            pressure: anchor.pressure,
            wind_speed: anchor.wind_speed,
            month,
            day,
            day_type: anchor.day_type.clone(),
            internal_gains: anchor.internal_gains,
            taub: anchor.taub,
            taud: anchor.taud,
            cooling_setpoint_schedule: anchor.cooling_setpoint_schedule.clone(),
        });

        log::info!(
            "  Auto-generated cooling DD for {}: {:.1}°C (anchor {:.1}°C, Δ{:+.1}°C from weather peak diff)",
            month_name, scaled_temp, anchor.design_temp, delta
        );
    }

    generated
}

/// Run the full two-stage design day sizing.
///
/// # Arguments
/// * `env` — Mutable reference to the BuildingEnvelope
/// * `design_days` — All design day definitions from YAML input
/// * `thermostats` — Thermostat definitions with heating/cooling setpoints
/// * `latitude` — Site latitude [degrees]
/// * `weather_hours` — Full year weather data for monthly mean computation
/// * `output_dir` — Directory to write sizing result files
///
/// # Returns
/// `SizingResult` with zone-level and system-level sizing data.
pub fn run_sizing(
    env: &mut BuildingEnvelope,
    design_days: &[DesignDayInput],
    thermostats: &[ThermostatInput],
    latitude: f64,
    weather_hours: &[WeatherHour],
    output_dir: &Path,
    input_stem: &str,
    zone_supply_temps: &HashMap<String, (f64, f64)>,
    zone_supply_humidity: &HashMap<String, (f64, f64)>,
    return_air_zones: &HashSet<String>,
    heating_sizing_factor: f64,
    cooling_sizing_factor: f64,
    oa_handled_by_hvac: &HashMap<String, bool>,
    timesteps_per_hour: u32,
    sizing_fan_delta_t: f64,
    auto_cooling_design_days: bool,
    averaging_window: usize,
) -> SizingResult {
    // Compute standard air density at site altitude using the design-day
    // barometric pressure.  E+ uses this same approach (ρ = P / (R·T) at 20 °C).
    // Without this, high-altitude sites like Denver (1612 m, ~83 kPa) would
    // undersize airflow by ~20%.
    let site_pressure = design_days
        .first()
        .map(|dd| dd.pressure)
        .unwrap_or(101325.0);
    let rho_air = site_pressure / (287.042 * 293.15); // ideal gas at 20°C

    log::info!(
        "Sizing factors: heating={:.2}, cooling={:.2}",
        heating_sizing_factor,
        cooling_sizing_factor
    );

    // ── Gather setpoints from resolved thermostats ───────────────────────
    let mut setpoints = SizingSetpoints::default();
    let steps = SizingSteps {
        min_warmup_days: 5,
        max_warmup_days: 25,
        per_hour: timesteps_per_hour,
        averaging_window,
    };

    for tstat in thermostats {
        for zone_name in &tstat.zones {
            setpoints
                .heating
                .insert(zone_name.clone(), tstat.heating_setpoint);
            setpoints
                .cooling
                .insert(zone_name.clone(), tstat.cooling_setpoint);
            if let Some(ref sched) = tstat.design_day_heating_setpoints {
                setpoints
                    .dd_heating
                    .insert(zone_name.clone(), sched.clone());
            }
            if let Some(ref sched) = tstat.design_day_cooling_setpoints {
                setpoints
                    .dd_cooling
                    .insert(zone_name.clone(), sched.clone());
            }
        }
    }

    // For zones not in any zone group, use defaults
    for zone in &env.zones {
        setpoints
            .heating
            .entry(zone.input.name.clone())
            .or_insert(21.0);
        setpoints
            .cooling
            .entry(zone.input.name.clone())
            .or_insert(24.0);
    }

    // ── Auto-generate monthly cooling design days ─────────────────────────
    // The user defines one anchor cooling DD (e.g. July 0.4%). We auto-generate
    // DDs for the remaining months so shoulder-season solar peaks are captured.
    let user_cooling_dds: Vec<&DesignDayInput> = design_days
        .iter()
        .filter(|dd| is_cooling_design_day(dd))
        .collect();

    let auto_cooling_dds =
        if auto_cooling_design_days && !user_cooling_dds.is_empty() && !weather_hours.is_empty() {
            log::info!(
                "Auto-generating monthly cooling DDs from anchor '{}'...",
                user_cooling_dds
                    .iter()
                    .max_by(|a, b| a.design_temp.total_cmp(&b.design_temp))
                    .map(|dd| dd.name.as_str())
                    .unwrap_or("?")
            );
            generate_monthly_cooling_dds(&user_cooling_dds, weather_hours)
        } else {
            Vec::new()
        };

    // Combine user DDs + auto-generated DDs into one complete list
    let all_design_days: Vec<DesignDayInput> = design_days
        .iter()
        .cloned()
        .chain(auto_cooling_dds)
        .collect();

    if all_design_days.len() > design_days.len() {
        log::info!(
            "Total design days: {} user-defined + {} auto-generated = {}",
            design_days.len(),
            all_design_days.len() - design_days.len(),
            all_design_days.len()
        );
    }

    log::info!("══════════════════════════════════════════════════════════");
    log::info!("  STAGE 1: Zone Sizing");
    log::info!("══════════════════════════════════════════════════════════");

    // ── Stage 1: Zone Sizing ─────────────────────────────────────────────
    let (zone_sizing, system_sizing) = run_zone_sizing(
        env,
        &all_design_days,
        &setpoints,
        zone_supply_temps,
        zone_supply_humidity,
        latitude,
        heating_sizing_factor,
        cooling_sizing_factor,
        oa_handled_by_hvac,
        return_air_zones,
        steps,
        sizing_fan_delta_t,
    );

    // Log zone sizing results
    log::info!("── Zone Sizing Results ─────────────────────────────────");
    for zone in &env.zones {
        let name = &zone.input.name;
        let ph = zone_sizing.zone_peak_heating.get(name).unwrap_or(&0.0);
        let pc = zone_sizing.zone_peak_cooling.get(name).unwrap_or(&0.0);
        let mf = zone_sizing.zone_design_airflow.get(name).unwrap_or(&0.0);
        let hdd = zone_sizing
            .zone_heating_dd
            .get(name)
            .map(|s| s.as_str())
            .unwrap_or("-");
        let hhr = zone_sizing.zone_heating_peak_hour.get(name).unwrap_or(&0);
        let cdd = zone_sizing
            .zone_cooling_dd
            .get(name)
            .map(|s| s.as_str())
            .unwrap_or("-");
        let chr = zone_sizing.zone_cooling_peak_hour.get(name).unwrap_or(&0);
        log::info!(
            "  Zone '{}': htg={:.0}W (DD: {}, hr {}), clg={:.0}W (DD: {}, hr {}), flow={:.3} kg/s",
            name,
            ph,
            hdd,
            hhr,
            pc,
            cdd,
            chr,
            mf
        );
    }

    // System capacities with sizing factors
    let system_heating_capacity = system_sizing.coincident_peak_heating * heating_sizing_factor;
    let system_cooling_capacity = system_sizing.coincident_peak_cooling * cooling_sizing_factor;
    // Summed in model zone order: a HashMap's order changes from run to run,
    // and float addition is not associative.
    let system_airflow: f64 = zone_row_order(&env.zones, &zone_sizing.zone_design_airflow)
        .iter()
        .map(|name| zone_sizing.zone_design_airflow[name])
        .sum();
    let system_volume_flow = system_airflow / rho_air;

    log::info!("── System Sizing Results ───────────────────────────────");
    log::info!(
        "  Coincident peak heating: {:.0} W ({:.1} kW) on DD '{}' at hour {}",
        system_sizing.coincident_peak_heating,
        system_sizing.coincident_peak_heating / 1000.0,
        system_sizing.heating_peak_dd,
        system_sizing.heating_peak_hour
    );
    log::info!(
        "  Coincident peak cooling: {:.0} W ({:.1} kW) on DD '{}' at hour {}",
        system_sizing.coincident_peak_cooling,
        system_sizing.coincident_peak_cooling / 1000.0,
        system_sizing.cooling_peak_dd,
        system_sizing.cooling_peak_hour
    );
    log::info!(
        "  System heating capacity (×{:.0}%): {:.0} W ({:.1} kW)",
        heating_sizing_factor * 100.0,
        system_heating_capacity,
        system_heating_capacity / 1000.0
    );
    log::info!(
        "  System cooling capacity (×{:.0}%): {:.0} W ({:.1} kW)",
        cooling_sizing_factor * 100.0,
        system_cooling_capacity,
        system_cooling_capacity / 1000.0
    );
    log::info!(
        "  System airflow: {:.3} kg/s ({:.4} m³/s, {:.0} CFM)",
        system_airflow,
        system_volume_flow,
        system_volume_flow * 2118.88
    );
    log::info!("══════════════════════════════════════════════════════════");

    // ── Write sizing output files ────────────────────────────────────────
    write_zone_sizing_csv(&zone_sizing, &env.zones, output_dir, input_stem, rho_air);
    write_system_sizing_csv(
        &zone_sizing,
        &env.zones,
        &system_sizing,
        system_heating_capacity,
        system_cooling_capacity,
        system_airflow,
        system_volume_flow,
        heating_sizing_factor,
        cooling_sizing_factor,
        output_dir,
        input_stem,
    );

    // Reset zone temperatures for the real simulation
    for zone in &mut env.zones {
        let sp = setpoints
            .heating
            .get(&zone.input.name)
            .copied()
            .unwrap_or(21.0);
        zone.temp = sp;
        zone.temp_prev = sp;
    }

    SizingResult {
        zone_sizing: zone_sizing.clone(),
        system_sizing,
        zone_peak_heating: zone_sizing.zone_peak_heating,
        zone_peak_cooling: zone_sizing.zone_peak_cooling,
        zone_heating_airflow: zone_sizing.zone_heating_airflow,
        zone_cooling_airflow: zone_sizing.zone_cooling_airflow,
        zone_design_airflow: zone_sizing.zone_design_airflow,
        system_heating_capacity,
        system_cooling_capacity,
        system_airflow,
        system_volume_flow,
    }
}

// ─── Sizing Output Files ─────────────────────────────────────────────────────

/// Write zone sizing results to a CSV file.
fn write_zone_sizing_csv(
    zone_sizing: &ZoneSizingResult,
    zones: &[openbse_envelope::zone::ZoneState],
    output_dir: &Path,
    input_stem: &str,
    rho_air: f64,
) {
    let path = output_dir.join(format!("{}_zone_sizing.csv", input_stem));
    let mut lines = Vec::new();

    lines.push(
        "Zone,Design Heating Load [W],Heating DD,Heating Peak Hour,\
         Design Cooling Load [W],Cooling DD,Cooling Peak Hour,\
         Heating Airflow [kg/s],Cooling Airflow [kg/s],Design Airflow [kg/s],Design Airflow [m3/s],Design Airflow [CFM]"
            .to_string()
    );

    for zone in zones {
        let name = &zone.input.name;
        let ph = zone_sizing.zone_peak_heating.get(name).unwrap_or(&0.0);
        let hdd = zone_sizing
            .zone_heating_dd
            .get(name)
            .map(|s| s.as_str())
            .unwrap_or("");
        let hhr = zone_sizing.zone_heating_peak_hour.get(name).unwrap_or(&0);
        let pc = zone_sizing.zone_peak_cooling.get(name).unwrap_or(&0.0);
        let cdd = zone_sizing
            .zone_cooling_dd
            .get(name)
            .map(|s| s.as_str())
            .unwrap_or("");
        let chr = zone_sizing.zone_cooling_peak_hour.get(name).unwrap_or(&0);
        let mh = zone_sizing.zone_heating_airflow.get(name).unwrap_or(&0.0);
        let mc = zone_sizing.zone_cooling_airflow.get(name).unwrap_or(&0.0);
        let md = zone_sizing.zone_design_airflow.get(name).unwrap_or(&0.0);
        let vol_flow = md / rho_air; // kg/s to m³/s
        let cfm = vol_flow * 2118.88;

        lines.push(format!(
            "{},{:.1},{},{},{:.1},{},{},{:.4},{:.4},{:.4},{:.4},{:.0}",
            name, ph, hdd, hhr, pc, cdd, chr, mh, mc, md, vol_flow, cfm
        ));
    }

    match std::fs::write(&path, lines.join("\n") + "\n") {
        Ok(()) => log::info!("Zone sizing results written to: {}", path.display()),
        Err(e) => log::warn!("Failed to write zone sizing CSV: {}", e),
    }
}

/// The keys of `values` in a stable order: the model's zone order, then any
/// key not among the model's zones sorted by name. A HashMap's own order
/// changes from run to run, so output written in it is not reproducible.
fn zone_row_order<V>(
    zones: &[openbse_envelope::zone::ZoneState],
    values: &HashMap<String, V>,
) -> Vec<String> {
    ordered_keys(zones.iter().map(|z| z.input.name.as_str()), values)
}

fn ordered_keys<'a, V>(
    model_order: impl Iterator<Item = &'a str>,
    values: &HashMap<String, V>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names: Vec<String> = model_order
        .filter(|name| values.contains_key(*name) && seen.insert(*name))
        .map(str::to_string)
        .collect();
    let mut rest: Vec<String> = values
        .keys()
        .filter(|name| !seen.contains(name.as_str()))
        .cloned()
        .collect();
    rest.sort();
    names.extend(rest);
    names
}

/// Write system sizing results to a CSV file.
fn write_system_sizing_csv(
    zone_sizing: &ZoneSizingResult,
    zones: &[openbse_envelope::zone::ZoneState],
    system_sizing: &SystemSizingResult,
    system_heating_cap: f64,
    system_cooling_cap: f64,
    system_airflow: f64,
    system_volume_flow: f64,
    heating_sizing_factor: f64,
    cooling_sizing_factor: f64,
    output_dir: &Path,
    input_stem: &str,
) {
    let path = output_dir.join(format!("{}_system_sizing.csv", input_stem));
    let mut lines = Vec::new();

    lines.push("Parameter,Value,Unit,Notes".to_string());
    lines.push(format!(
        "Heating Sizing Factor,{:.2},,",
        heating_sizing_factor
    ));
    lines.push(format!(
        "Cooling Sizing Factor,{:.2},,",
        cooling_sizing_factor
    ));
    lines.push(String::new());

    // Zone summary
    lines.push("--- Zone Sizing Summary ---,,,".to_string());
    lines.push("Zone,Peak Heating [W],Peak Cooling [W],Design Airflow [kg/s]".to_string());

    let mut total_zone_heating = 0.0_f64;
    let mut total_zone_cooling = 0.0_f64;
    for name in zone_row_order(zones, &zone_sizing.zone_peak_heating) {
        let ph = zone_sizing.zone_peak_heating[&name];
        let pc = zone_sizing.zone_peak_cooling.get(&name).unwrap_or(&0.0);
        let md = zone_sizing.zone_design_airflow.get(&name).unwrap_or(&0.0);
        total_zone_heating += ph;
        total_zone_cooling += pc;
        lines.push(format!("{},{:.1},{:.1},{:.4}", name, ph, pc, md));
    }
    lines.push(format!(
        "Total (non-coincident),{:.1},{:.1},",
        total_zone_heating, total_zone_cooling
    ));
    lines.push(String::new());

    // System sizing
    lines.push("--- System Sizing (Coincident Peaks) ---,,,".to_string());
    lines.push(format!(
        "Coincident Peak Heating,{:.1},W,DD: {} at hour {}",
        system_sizing.coincident_peak_heating,
        system_sizing.heating_peak_dd,
        system_sizing.heating_peak_hour
    ));
    lines.push(format!(
        "Coincident Peak Cooling,{:.1},W,DD: {} at hour {}",
        system_sizing.coincident_peak_cooling,
        system_sizing.cooling_peak_dd,
        system_sizing.cooling_peak_hour
    ));
    lines.push(String::new());

    lines.push("--- Sized System Capacities ---,,,".to_string());
    lines.push(format!(
        "System Heating Capacity,{:.1},W,(coincident peak x {:.0}%)",
        system_heating_cap,
        heating_sizing_factor * 100.0
    ));
    lines.push(format!(
        "System Heating Capacity,{:.2},kW,",
        system_heating_cap / 1000.0
    ));
    lines.push(format!(
        "System Cooling Capacity,{:.1},W,(coincident peak x {:.0}%)",
        system_cooling_cap,
        cooling_sizing_factor * 100.0
    ));
    lines.push(format!(
        "System Cooling Capacity,{:.2},kW,",
        system_cooling_cap / 1000.0
    ));
    lines.push(format!(
        "System Cooling Capacity,{:.2},tons,",
        system_cooling_cap / 3517.0
    ));
    lines.push(format!(
        "System Airflow,{:.4},kg/s,(sum of zone design airflows)",
        system_airflow
    ));
    lines.push(format!("System Airflow,{:.4},m3/s,", system_volume_flow));
    lines.push(format!(
        "System Airflow,{:.0},CFM,",
        system_volume_flow * 2118.88
    ));

    match std::fs::write(&path, lines.join("\n") + "\n") {
        Ok(()) => log::info!("System sizing results written to: {}", path.display()),
        Err(e) => log::warn!("Failed to write system sizing CSV: {}", e),
    }
}

#[cfg(test)]
mod tests {
    /// Zone rows follow the model's zone order, with zones not in the model
    /// sorted after them, whatever the HashMap's iteration order.
    #[test]
    fn zone_rows_follow_model_order() {
        let values: std::collections::HashMap<String, f64> =
            ["Core", "South", "Extra B", "North", "Extra A"]
                .iter()
                .map(|n| (n.to_string(), 1.0))
                .collect();
        let order = super::ordered_keys(["South", "Missing", "Core", "North"].into_iter(), &values);
        assert_eq!(order, ["South", "Core", "North", "Extra A", "Extra B"]);
    }

    /// On a cooling design day a heating-only zone (cooling setpoint 100 °C)
    /// floats between its heating setpoint and 100 °C instead of being held
    /// at 100 °C from below; a zone without a thermostat holds the one
    /// setpoint.
    #[test]
    fn design_day_holds_a_dual_setpoint() {
        assert_eq!(
            design_day_dual_setpoints(false, 100.0, Some(16.0)),
            (16.0, 100.0)
        );
        assert_eq!(
            design_day_dual_setpoints(false, 23.89, Some(21.11)),
            (21.11, 23.89)
        );
        assert_eq!(
            design_day_dual_setpoints(true, 21.11, Some(23.89)),
            (21.11, 23.89)
        );
        // An off-side setpoint on the wrong side never crosses the design one.
        assert_eq!(
            design_day_dual_setpoints(true, 21.0, Some(18.0)),
            (21.0, 21.0)
        );
        assert_eq!(design_day_dual_setpoints(false, 24.0, None), (24.0, 24.0));
    }

    #[test]
    fn design_bypass_is_the_captured_exhaust_above_the_room() {
        let dc: openbse_envelope::zone::DataCenterConfig =
            serde_yaml::from_str("it_load_kw: 100.0\nrack_outlet_temp_c: 35.0").unwrap();
        let w = 0.008;
        let cp = psych::cp_air_fn_w(w);
        // Server air: 100 kW over 35 − 18 = 17 K; the default 85% is captured
        // and arrives 35 − 24 = 11 K above the room.
        let q = design_bypass_heat(&dc, 100_000.0, 18.0, 24.0, w);
        let m_it = 100_000.0 / (cp * 17.0);
        assert!((q - 0.85 * m_it * cp * 11.0).abs() < 1e-6, "{q}");
        assert_eq!(design_bypass_heat(&dc, 0.0, 18.0, 24.0, w), 0.0);
    }

    use super::*;

    #[test]
    fn design_day_converges_on_temperatures_and_loads() {
        let day = |t: f64, heating: f64, cooling: f64| {
            let mut d = DayExtremes::new();
            d.record(t, heating, cooling);
            HashMap::from([("Z".to_string(), d)])
        };
        let base = day(21.0, 10_000.0, 0.0);
        assert!(day_converged(&day(21.3, 10_300.0, 0.0), &base));
        assert!(!day_converged(&day(21.5, 10_000.0, 0.0), &base));
        assert!(!day_converged(&day(21.0, 10_500.0, 0.0), &base));
        // A load this small does not hold the run back.
        assert!(day_converged(&day(21.0, 0.0, 90.0), &day(21.0, 0.0, 10.0)));
    }

    #[test]
    fn a_design_day_is_heating_or_cooling_never_both_or_neither() {
        let kind = |day_type: &str| {
            let mut dd = design_day(DesignDayHumidityType::Wetbulb, 20.0);
            dd.day_type = day_type.to_string();
            dd.kind()
        };
        for t in ["winter", "winter_design", "heating", "WinterDesignDay"] {
            assert_eq!(kind(t), Some(DesignDayKind::Heating), "{t}");
        }
        for t in ["summer", "summer_design", "cooling", "SummerDesignDay"] {
            assert_eq!(kind(t), Some(DesignDayKind::Cooling), "{t}");
        }
        for t in ["shoulder", "heating_and_cooling", ""] {
            assert_eq!(kind(t), None, "{t}");
        }
    }

    fn design_day(humidity_type: DesignDayHumidityType, humidity_value: f64) -> DesignDayInput {
        DesignDayInput {
            name: "DD".to_string(),
            design_temp: 35.0,
            daily_range: 10.0,
            humidity_type,
            humidity_value,
            pressure: 101_325.0,
            wind_speed: 3.0,
            month: 7,
            day: 21,
            day_type: "summer".to_string(),
            internal_gains: None,
            taub: None,
            taud: None,
            cooling_setpoint_schedule: None,
        }
    }

    /// A one-zone design-day run "z" with these (hour, cooling load [W],
    /// zone temperature [°C]) timesteps.
    fn cooling_run(steps: &[(u32, f64, f64)]) -> DesignDayRun {
        DesignDayRun {
            loads: Vec::new(),
            steps: steps
                .iter()
                .map(|&(h, q, _)| (h, HashMap::from([("z".to_string(), (0.0, q))])))
                .collect(),
            step_temps: steps
                .iter()
                .map(|&(_, _, t)| HashMap::from([("z".to_string(), t)]))
                .collect(),
            hours: Vec::new(),
        }
    }

    const COOL: FlowBasis = FlowBasis {
        heating: false,
        t_supply: 12.8,
        cp: 1017.85,
        min_dt: 3.0,
    };

    #[test]
    fn each_step_flow_uses_its_own_zone_temperature() {
        // A recovery step met at 26.67 °C needs less flow per watt than a
        // step at the occupied 23.89 °C; the window averages flows, not loads.
        let run = cooling_run(&[(1, 0.0, 29.0), (2, 13_870.0, 26.67), (3, 11_090.0, 23.89)]);
        let peak = design_day_peak(&run, "z", COOL, 2);
        let f2 = 13_870.0 / (1017.85 * (26.67 - 12.8));
        let f3 = 11_090.0 / (1017.85 * (23.89 - 12.8));
        assert!((peak.load - (13_870.0 + 11_090.0) / 2.0).abs() < 1e-9);
        assert!((peak.flow - (f2 + f3) / 2.0).abs() < 1e-12);
        assert_eq!(peak.hour, 3);
    }

    #[test]
    fn design_flow_is_the_averaged_flow_at_the_peak_load() {
        // The peak averaged load (step 2) sets the flow, even though a later
        // step at a higher zone temperature needs less flow for its load.
        let run = cooling_run(&[(1, 5_000.0, 23.89), (2, 9_000.0, 23.89), (3, 8_000.0, 30.0)]);
        let peak = design_day_peak(&run, "z", COOL, 1);
        assert_eq!(peak.hour, 2);
        assert!((peak.flow - 9_000.0 / (1017.85 * (23.89 - 12.8))).abs() < 1e-12);
    }

    #[test]
    fn the_design_day_needing_most_flow_sets_load_and_flow() {
        // Day A has the larger load but at a warmer zone, so less flow.
        let a = cooling_run(&[(1, 10_000.0, 30.0)]);
        let b = cooling_run(&[(1, 9_000.0, 23.89)]);
        let runs = vec![("A".to_string(), a), ("B".to_string(), b)];
        let (day, peak) = design_peak(&runs, "z", COOL, 1).unwrap();
        assert_eq!(day, "B");
        assert_eq!(peak.load, 9_000.0);
        assert!(design_peak(&runs, "other", COOL, 1).is_none());
    }

    #[test]
    fn moving_average_matches_eplus_wrapping() {
        assert_eq!(moving_average(&[0.0, 0.0, 9.0], 2), vec![4.5, 0.0, 4.5]);
        assert_eq!(moving_average(&[1.0, 3.0], 1), vec![1.0, 3.0]);
    }

    #[test]
    fn hourly_flow_is_taken_at_the_hours_peak_load() {
        let run = cooling_run(&[(1, 1_000.0, 23.89), (1, 2_000.0, 30.0), (2, 500.0, 23.89)]);
        let flows = hourly_flows(&run, "z", COOL, 1);
        assert_eq!(flows.len(), 2);
        assert!((flows[0] - 2_000.0 / (1017.85 * (30.0 - 12.8))).abs() < 1e-12);
    }

    #[test]
    fn design_days_have_a_clear_sky() {
        let heating = design_day(DesignDayHumidityType::Wetbulb, -17.9);
        assert!(generate_heating_design_weather(&heating)
            .iter()
            .all(|wh| wh.opaque_sky_cover == 0.0 && wh.horiz_ir_rad == 0.0));
        let mut cooling = heating.clone();
        cooling.day_type = "summer".into();
        assert!(generate_cooling_design_weather(&cooling, 39.7)
            .iter()
            .all(|wh| wh.opaque_sky_cover == 0.0 && wh.horiz_ir_rad == 0.0));
    }

    #[test]
    fn dry_bulb_follows_the_ashrae_profile() {
        let dd = design_day(DesignDayHumidityType::Wetbulb, 24.0);
        let hours = generate_cooling_design_weather(&dd, 40.0);
        // Peak in hours 14–15, minimum in hour 5, E+ DefaultTempRangeMult.
        assert_eq!(hours[13].dry_bulb, 35.0);
        assert_eq!(hours[14].dry_bulb, 35.0);
        assert_eq!(hours[4].dry_bulb, 25.0);
        assert!((hours[0].dry_bulb - (35.0 - 8.8)).abs() < 1e-12);
    }

    #[test]
    fn step_weather_interpolates_within_the_hour() {
        let dd = design_day(DesignDayHumidityType::Wetbulb, 15.0);
        let hours = generate_cooling_design_weather(&dd, 40.0);
        // The first hour starts from the last: fractions 0.82 then 0.88.
        let t = design_step_weather(&dd, &hours, 0, 2, 4).dry_bulb;
        assert!((t - (35.0 - 8.5)).abs() < 1e-12);
        assert_eq!(
            design_step_weather(&dd, &hours, 7, 4, 4).dry_bulb,
            hours[7].dry_bulb
        );
    }

    #[test]
    fn humidity_type_sets_the_outdoor_humidity_ratio() {
        use DesignDayHumidityType::*;
        let p = 101_325.0;
        let w_of = |dd: &DesignDayInput| {
            generate_cooling_design_weather(dd, 40.0)[14]
                .to_air_state()
                .w
        };
        // The issue's case: 35 °C / 24 °C wet-bulb is about 0.0144 kg/kg, not
        // the 0.0107 kg/kg of the old fixed 30% RH.
        let w_wb = w_of(&design_day(Wetbulb, 24.0));
        assert!((w_wb - psych::w_fn_tdb_twb_pb(35.0, 24.0, p)).abs() < 1e-6);
        assert!((w_wb - 0.0144).abs() < 0.0005, "{w_wb}");

        let w_dp = w_of(&design_day(Dewpoint, 18.0));
        assert!((w_dp - psych::w_fn_tdp_pb(18.0, p)).abs() < 1e-6);

        assert!((w_of(&design_day(HumidityRatio, 0.012)) - 0.012).abs() < 1e-6);

        let h = psych::h_fn_tdb_w(35.0, 0.012);
        assert!((w_of(&design_day(Enthalpy, h)) - 0.012).abs() < 1e-5);

        let w_rh = w_of(&design_day(RelativeHumidity, 40.0));
        assert!((w_rh - psych::w_fn_tdb_rh_pb(35.0, 0.4, p)).abs() < 1e-6);
    }

    #[test]
    fn humidity_ratio_stays_constant_until_the_air_saturates() {
        let dd = design_day(DesignDayHumidityType::Wetbulb, 24.0);
        let hours = generate_cooling_design_weather(&dd, 40.0);
        let (peak, night) = (hours[14].to_air_state().w, hours[4].to_air_state().w);
        let w_sat_night = psych::w_fn_tdb_rh_pb(25.0, 1.0, dd.pressure);
        assert!(peak < w_sat_night);
        assert!((peak - night).abs() < 1e-6);
        // Humid enough to saturate at night: capped at saturation, as E+ caps RH.
        let dd = DesignDayInput {
            daily_range: 20.0,
            ..design_day(DesignDayHumidityType::Wetbulb, 28.0)
        };
        let hours = generate_cooling_design_weather(&dd, 40.0);
        assert!((hours[4].rel_humidity - 100.0).abs() < 1e-6);
        assert!((hours[4].dew_point - hours[4].dry_bulb).abs() < 1e-3);
    }

    #[test]
    fn unknown_humidity_type_is_rejected() {
        assert!(serde_yaml::from_str::<DesignDayHumidityType>("wetbulb").is_ok());
        assert!(serde_yaml::from_str::<DesignDayHumidityType>("wet_bulb").is_ok());
        assert!(serde_yaml::from_str::<DesignDayHumidityType>("enthalpy").is_ok());
        assert!(serde_yaml::from_str::<DesignDayHumidityType>("wetbulbb").is_err());
    }

    fn steps(loads: &[(u32, f64)]) -> StepLoads {
        loads
            .iter()
            .map(|&(hour, heat)| (hour, HashMap::from([("Z".to_string(), (heat, 0.0))])))
            .collect()
    }

    #[test]
    fn averaging_window_of_one_keeps_the_peak_timestep() {
        let hourly =
            hourly_peaks_of_averaged_loads(&steps(&[(1, 2.0), (1, 6.0), (2, 1.0), (2, 3.0)]), 1);
        assert_eq!(hourly.len(), 2);
        assert_eq!(hourly[0].1["Z"].0, 6.0);
        assert_eq!(hourly[1].1["Z"].0, 3.0);
    }

    #[test]
    fn averaging_window_smooths_a_one_timestep_spike() {
        // A spike of 12 in an otherwise flat day, averaged over 3 steps,
        // reads 4 in the step it occurs and the two after (into hour 2).
        let hourly = hourly_peaks_of_averaged_loads(
            &steps(&[(1, 0.0), (1, 12.0), (2, 0.0), (2, 0.0), (3, 0.0), (3, 0.0)]),
            3,
        );
        assert_eq!(hourly[0].1["Z"].0, 4.0);
        assert_eq!(hourly[1].1["Z"].0, 4.0);
        assert_eq!(hourly[2].1["Z"].0, 0.0);
    }

    #[test]
    fn averaging_window_wraps_round_the_day() {
        // The first step averages in the last step of the (periodic) day.
        let hourly = hourly_peaks_of_averaged_loads(&steps(&[(1, 0.0), (2, 0.0), (3, 9.0)]), 2);
        assert_eq!(hourly[0].1["Z"].0, 4.5);
    }
}
