//! ASHRAE design-condition loads (`simulation.run_mode: design_loads`).
//!
//! A loads-only run, independent of the annual simulation and of the
//! HVAC-equipment autosizing in [`crate::sizing`]:
//!
//! 1. **Zone loads** — every conditioned zone is held at its design setpoint
//!    by an ideal (unlimited) air system.
//!    - *Heating*: steady state at the heating design dry-bulb, no sun, no
//!      internal gains (ASHRAE Fundamentals Ch. 18).
//!    - *Cooling*: one clear-sky design day per month. Dry-bulb follows the
//!      ASHRAE Fundamentals 2017 Ch. 14 Table 6 daily profile; humidity is
//!      constant at the mean-coincident wet-bulb. Internal gains follow their
//!      weekday schedules. Each day is repeated until the zone loads are
//!      periodic, so stored heat in the fabric is fully accounted for.
//! 2. **System loads** — zones grouped into systems. Hourly zone loads are
//!    summed coincidentally (optionally re-run with diversity factors on
//!    internal gains) and the ventilation (outdoor air) load is added.
//! 3. **Plant loads** — systems grouped into plants, summed coincidentally.
//!
//! Each peak carries a breakdown of what makes up the load at that hour.

use std::collections::HashMap;

use openbse_core::ports::{
    EnvelopeSolver, SimulationContext, SizingInternalGains, ZoneHvacConditions,
};
use openbse_core::types::{DayType, TimeStep};
use openbse_envelope::solar::{local_solar_hour, solar_position};
use openbse_envelope::{
    day_of_week, BoundaryCondition, BuildingEnvelope, IdealLoadsAirSystem, InternalGainInput,
    SurfaceType, ThermostatInput, ZoneInput,
};
use openbse_psychrometrics as psy;
use openbse_weather::{WeatherData, WeatherHour};
use serde::{Deserialize, Serialize};

use crate::input::ModelInput;

// ─── Input ──────────────────────────────────────────────────────────────────

/// Site location (overrides the weather-file header).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteInput {
    /// Latitude [degrees, north positive]
    pub latitude: f64,
    /// Longitude [degrees, east positive]
    pub longitude: f64,
    /// Elevation above sea level [m]
    #[serde(default)]
    pub elevation: f64,
    /// Time zone [hours from UTC, e.g. −5 for US Eastern]
    pub time_zone: f64,
}

/// `design_loads:` section.
///
/// ```yaml
/// design_loads:
///   heating: {dry_bulb: -12.0}
///   cooling: {dry_bulb: 33.0, wet_bulb: 23.5, daily_range: 10.0}
///   systems:
///     - {name: AHU-1, zones: [Office 1, Office 2], plant: Central,
///        diversity: {people: 0.9, lighting: 0.9, equipment: 0.8}}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignLoadsInput {
    pub heating: HeatingDesignInput,
    pub cooling: CoolingDesignInput,
    /// Room relative humidity at the cooling setpoint [%] (latent loads).
    #[serde(default = "default_room_rh")]
    pub room_relative_humidity: f64,
    /// Systems (zone groupings) for coincident system/plant loads. When empty,
    /// all conditioned zones form a single "Building" system.
    #[serde(default)]
    pub systems: Vec<LoadsSystemInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeatingDesignInput {
    /// Heating design dry-bulb [°C] (e.g. ASHRAE 99.6 %)
    pub dry_bulb: f64,
    /// Design wind speed [m/s]
    #[serde(default = "default_heating_wind")]
    pub wind_speed: f64,
    /// Month used for ground temperatures (default January, July south of the equator)
    #[serde(default)]
    pub month: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoolingDesignInput {
    /// Peak cooling design dry-bulb [°C] (e.g. ASHRAE 0.4 %)
    pub dry_bulb: f64,
    /// Mean coincident wet-bulb [°C]
    pub wet_bulb: f64,
    /// Daily range of dry-bulb [K]
    #[serde(default = "default_daily_range")]
    pub daily_range: f64,
    /// Month of the peak design condition (default July, January south of the equator)
    #[serde(default)]
    pub month: Option<u32>,
    /// Design wind speed [m/s]
    #[serde(default = "default_cooling_wind")]
    pub wind_speed: f64,
    /// Derive the other months from the weather file by shifting its monthly
    /// pattern to match the entered peak (default true).
    #[serde(default = "default_true")]
    pub monthly_from_weather: bool,
    /// Explicit monthly conditions. When present these are used as-is.
    #[serde(default)]
    pub months: Vec<CoolingMonthInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoolingMonthInput {
    pub month: u32,
    pub dry_bulb: f64,
    pub wet_bulb: f64,
    #[serde(default)]
    pub daily_range: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadsSystemInput {
    pub name: String,
    /// Zone names served by this system
    pub zones: Vec<String>,
    /// Plant name — systems with the same plant are summed coincidentally
    #[serde(default)]
    pub plant: Option<String>,
    #[serde(default)]
    pub diversity: Diversity,
}

/// Fractions applied to design internal gains for system/plant loads.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Diversity {
    #[serde(default = "one")]
    pub people: f64,
    #[serde(default = "one")]
    pub lighting: f64,
    #[serde(default = "one")]
    pub equipment: f64,
}

impl Default for Diversity {
    fn default() -> Self {
        Self {
            people: 1.0,
            lighting: 1.0,
            equipment: 1.0,
        }
    }
}

impl Diversity {
    fn is_unity(&self) -> bool {
        [self.people, self.lighting, self.equipment]
            .iter()
            .all(|v| (v - 1.0).abs() < 1e-9)
    }
}

fn one() -> f64 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_room_rh() -> f64 {
    50.0
}
fn default_heating_wind() -> f64 {
    6.7
}
fn default_cooling_wind() -> f64 {
    3.4
}
fn default_daily_range() -> f64 {
    10.0
}

// ─── Results ────────────────────────────────────────────────────────────────

macro_rules! component_struct {
    ($(#[$m:meta])* $name:ident { $($f:ident),* $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
        pub struct $name { $(pub $f: f64,)* }

        impl $name {
            pub fn total(&self) -> f64 {
                0.0 $(+ self.$f)*
            }
            fn add(&mut self, o: &Self) {
                $(self.$f += o.$f;)*
            }
            fn scale(&mut self, k: f64) {
                $(self.$f *= k;)*
            }
        }
    };
}

component_struct!(
    /// Sensible load components [W]; positive = heat gain to the space.
    ///
    /// Surface terms are the conduction arriving at the inside face, so they
    /// include the fabric's thermal-storage response. `other` is the
    /// remainder (radiant exchange with windows, interior mass, air storage).
    Components {
        people,
        lighting,
        equipment,
        walls,
        roofs,
        floors,
        ground,
        interior,
        windows_conduction,
        windows_solar,
        infiltration,
        ventilation,
        other,
    }
);

component_struct!(
    /// Latent load components [W]; positive = moisture gain to the space.
    LatentComponents {
        people,
        equipment,
        infiltration,
        ventilation,
    }
);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignLoadsResults {
    pub version: u32,
    pub site: SiteInput,
    pub conditions: DesignConditions,
    pub zones: Vec<ZoneLoads>,
    pub systems: Vec<SystemLoads>,
    pub plants: Vec<PlantLoads>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignConditions {
    pub heating_dry_bulb: f64,
    pub heating_month: u32,
    pub heating_wind_speed: f64,
    pub cooling_days: Vec<CoolingDay>,
    /// `weather_file`, `custom` or `peak_month_only`
    pub monthly_source: String,
    pub room_relative_humidity: f64,
    pub pressure: f64,
}

/// Conditions of one monthly cooling design day.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoolingDay {
    pub month: u32,
    pub dry_bulb: f64,
    pub wet_bulb: f64,
    pub daily_range: f64,
    pub humidity_ratio: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HeatingPeak {
    /// Heating load [W] (positive)
    pub load: f64,
    pub outdoor_dry_bulb: f64,
    pub components: Components,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CoolingPeak {
    /// Sensible cooling load [W]
    pub sensible: f64,
    /// Latent cooling load [W]
    pub latent: f64,
    pub total: f64,
    pub month: u32,
    /// Hour ending (1–24)
    pub hour: u32,
    pub outdoor_dry_bulb: f64,
    pub outdoor_wet_bulb: f64,
    pub components: Components,
    pub latent_components: LatentComponents,
    /// Hourly sensible load on the peak day [W] (negative = heating needed)
    pub profile_sensible: Vec<f64>,
    /// Hourly latent load on the peak day [W]
    pub profile_latent: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneLoads {
    pub name: String,
    pub floor_area: f64,
    pub heating_setpoint: f64,
    pub cooling_setpoint: f64,
    /// Design outdoor-air flow [m³/s] (largest scheduled hour)
    pub ventilation_flow: f64,
    pub heating: HeatingPeak,
    pub cooling: CoolingPeak,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneShare {
    pub zone: String,
    pub sensible: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemLoads {
    pub name: String,
    pub plant: String,
    pub zones: Vec<String>,
    pub diversity: Diversity,
    pub floor_area: f64,
    pub ventilation_flow: f64,
    pub heating: HeatingPeak,
    pub cooling: CoolingPeak,
    /// Σ of the individual zone sensible cooling peaks (non-coincident) [W]
    pub zone_cooling_sum_of_peaks: f64,
    /// Zone sensible loads at the system cooling peak hour [W]
    pub zones_at_peak: Vec<ZoneShare>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlantLoads {
    pub name: String,
    pub systems: Vec<String>,
    pub floor_area: f64,
    pub heating: HeatingPeak,
    pub cooling: CoolingPeak,
    /// Σ of the individual system total cooling peaks [W]
    pub system_cooling_sum_of_peaks: f64,
}

// ─── Constants ──────────────────────────────────────────────────────────────

/// ASHRAE Fundamentals 2017 Ch. 14 Table 6 — fraction of daily range below
/// the peak for hours 1–24.
pub const DAILY_RANGE_FRACTION: [f64; 24] = [
    0.88, 0.92, 0.95, 0.98, 1.00, 0.98, 0.91, 0.74, 0.55, 0.38, 0.23, 0.13, 0.05, 0.00, 0.00, 0.06,
    0.14, 0.24, 0.39, 0.50, 0.59, 0.68, 0.75, 0.82,
];

/// ASHRAE clear-sky model (Fundamentals 1997 Ch. 29 Table 7, 21st of each
/// month): I_DN = A·exp(−B / sin β), I_d,horiz = C·I_DN.
const CLEAR_SKY_A: [f64; 12] = [
    1202.0, 1187.0, 1164.0, 1130.0, 1106.0, 1092.0, 1093.0, 1107.0, 1136.0, 1166.0, 1190.0, 1204.0,
];
const CLEAR_SKY_B: [f64; 12] = [
    0.141, 0.142, 0.149, 0.164, 0.177, 0.185, 0.186, 0.182, 0.165, 0.152, 0.144, 0.141,
];
const CLEAR_SKY_C: [f64; 12] = [
    0.103, 0.104, 0.109, 0.120, 0.130, 0.137, 0.138, 0.134, 0.121, 0.111, 0.106, 0.103,
];

const DESIGN_DAY: u32 = 21;
/// Design days are weekdays so weekday schedules apply.
const DESIGN_DOW: u32 = 3;
const H_FG: f64 = 2.454e6;
const MIN_DAYS: usize = 3;
const MAX_DAYS: usize = 40;

// ─── Internal records ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
struct HourRecord {
    /// Net sensible load [W]: cooling positive, heating negative
    net: f64,
    comps: Components,
    latent: LatentComponents,
}

/// [zone][hour 0..24]
type DayRecords = Vec<Vec<HourRecord>>;

#[derive(Debug, Clone)]
struct ZoneSetup {
    env_index: usize,
    name: String,
    floor_area: f64,
    heat_sp: f64,
    cool_sp: f64,
    w_room: f64,
    input: ZoneInput,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DayKind {
    Heating,
    Cooling,
}

#[derive(Debug, Clone)]
struct DaySpec {
    kind: DayKind,
    month: u32,
    dry_bulb: [f64; 24],
    w: f64,
    wind: f64,
}

/// One coincident hour of a system or plant.
#[derive(Debug, Clone, Copy, Default)]
struct SumHour {
    sensible: f64,
    comps: Components,
    latent: LatentComponents,
}

// ─── Entry point ────────────────────────────────────────────────────────────

/// Run the design-condition loads for a model.
///
/// `env` must be built and initialized (CTFs, ground temperatures) by the
/// caller; it is cloned for every design day and left untouched.
pub fn run_design_loads(
    model: &ModelInput,
    env: &BuildingEnvelope,
    weather: Option<&WeatherData>,
    site: &SiteInput,
) -> Result<DesignLoadsResults, String> {
    let cfg = model
        .design_loads
        .as_ref()
        .ok_or("run_mode: design_loads requires a `design_loads:` section")?;
    let mut warnings = Vec::new();

    let p = pressure_from_elevation(site.elevation);
    let south = site.latitude < 0.0;
    let heating_month = cfg
        .heating
        .month
        .unwrap_or(if south { 7 } else { 1 })
        .clamp(1, 12);
    let peak_month = cfg
        .cooling
        .month
        .unwrap_or(if south { 1 } else { 7 })
        .clamp(1, 12);
    let rh_room = (cfg.room_relative_humidity / 100.0).clamp(0.0, 1.0);
    let tph = model.simulation.timesteps_per_hour.max(1);

    let thermostats = crate::input::resolve_thermostats(model);
    let zones = zone_setups(env, &thermostats, rh_room, p);
    if zones.is_empty() {
        return Err("No conditioned zones to calculate loads for".into());
    }
    for z in &zones {
        if z.input.outdoor_air.is_some() {
            warnings.push(format!(
                "Zone '{}': `outdoor_air` objects are not included in design loads; use `ventilation`",
                z.name
            ));
        }
    }

    let (cooling_days, monthly_source) =
        cooling_days(&cfg.cooling, peak_month, weather, p, &mut warnings);

    let heating_spec = DaySpec {
        kind: DayKind::Heating,
        month: heating_month,
        dry_bulb: [cfg.heating.dry_bulb; 24],
        w: psy::w_fn_tdb_rh_pb(cfg.heating.dry_bulb, 0.5, p),
        wind: cfg.heating.wind_speed,
    };
    let cooling_specs: Vec<DaySpec> = cooling_days
        .iter()
        .map(|d| DaySpec {
            kind: DayKind::Cooling,
            month: d.month,
            dry_bulb: std::array::from_fn(|h| d.dry_bulb - DAILY_RANGE_FRACTION[h] * d.daily_range),
            w: d.humidity_ratio,
            wind: cfg.cooling.wind_speed,
        })
        .collect();

    // ── Zone stage ───────────────────────────────────────────────────────
    log::info!(
        "Design loads: {} zones, heating {:.1}°C, {} cooling day(s)",
        zones.len(),
        cfg.heating.dry_bulb,
        cooling_specs.len()
    );
    let heating = simulate_day(env, &zones, &heating_spec, tph, p, &mut warnings);
    let cooling: Vec<DayRecords> = cooling_specs
        .iter()
        .map(|s| simulate_day(env, &zones, s, tph, p, &mut warnings))
        .collect();

    let zone_results: Vec<ZoneLoads> = zones
        .iter()
        .enumerate()
        .map(|(k, z)| {
            zone_result(
                k,
                z,
                &heating,
                &cooling,
                &cooling_specs,
                cfg.heating.dry_bulb,
                p,
            )
        })
        .collect();

    // ── System stage ─────────────────────────────────────────────────────
    let systems = system_inputs(cfg, &zones, &mut warnings);
    let mut diversified: Vec<(Diversity, Vec<DayRecords>)> = Vec::new();
    let mut system_results = Vec::new();
    let mut system_series: Vec<Vec<[SumHour; 24]>> = Vec::new();
    for sys in &systems {
        let members: Vec<usize> = sys
            .zones
            .iter()
            .filter_map(|n| zones.iter().position(|z| &z.name == n))
            .collect();
        let records: &[DayRecords] = if sys.diversity.is_unity() {
            &cooling
        } else {
            let idx = match diversified.iter().position(|(d, _)| *d == sys.diversity) {
                Some(i) => i,
                None => {
                    log::info!(
                        "Design loads: re-running cooling days with diversity {:?}",
                        sys.diversity
                    );
                    let env_d = diversified_envelope(env, &sys.diversity);
                    let recs = cooling_specs
                        .iter()
                        .map(|s| simulate_day(&env_d, &zones, s, tph, p, &mut warnings))
                        .collect();
                    diversified.push((sys.diversity, recs));
                    diversified.len() - 1
                }
            };
            &diversified[idx].1
        };
        let (result, series) = system_result(
            sys,
            &members,
            &zones,
            &zone_results,
            &heating,
            records,
            &cooling_specs,
            &heating_spec,
            p,
        );
        system_results.push(result);
        system_series.push(series);
    }

    let plants = plant_results(&system_results, &system_series, &cooling_specs, p);

    Ok(DesignLoadsResults {
        version: 1,
        site: site.clone(),
        conditions: DesignConditions {
            heating_dry_bulb: cfg.heating.dry_bulb,
            heating_month,
            heating_wind_speed: cfg.heating.wind_speed,
            cooling_days,
            monthly_source,
            room_relative_humidity: cfg.room_relative_humidity,
            pressure: p,
        },
        zones: zone_results,
        systems: system_results,
        plants,
        warnings,
    })
}

// ─── Setup ──────────────────────────────────────────────────────────────────

/// Standard atmosphere pressure at elevation [Pa].
pub fn pressure_from_elevation(z: f64) -> f64 {
    101_325.0 * (1.0 - 2.25577e-5 * z).powf(5.2559)
}

/// Occupied design setpoints: the warmest heating and coolest cooling
/// setpoint the zone's thermostats ever ask for.
fn design_setpoints(z: &ZoneInput, thermostats: &[ThermostatInput]) -> (f64, f64) {
    let mut pairs: Vec<(f64, f64)> = Vec::new();
    if let Some(il) = &z.ideal_loads {
        pairs.push((il.heating_setpoint, il.cooling_setpoint));
    }
    pairs.extend(
        z.thermostat_schedule
            .iter()
            .map(|e| (e.heating_setpoint, e.cooling_setpoint)),
    );
    for t in thermostats.iter().filter(|t| t.zones.contains(&z.name)) {
        pairs.push((t.heating_setpoint, t.cooling_setpoint));
        pairs.extend(
            t.thermostat_schedule
                .iter()
                .map(|e| (e.heating_setpoint, e.cooling_setpoint)),
        );
    }
    let heat = pairs.iter().map(|p| p.0).fold(f64::NAN, f64::max);
    let cool = pairs.iter().map(|p| p.1).fold(f64::NAN, f64::min);
    (
        if heat.is_nan() { 21.0 } else { heat },
        if cool.is_nan() { 24.0 } else { cool },
    )
}

fn zone_setups(
    env: &BuildingEnvelope,
    thermostats: &[ThermostatInput],
    rh_room: f64,
    p: f64,
) -> Vec<ZoneSetup> {
    env.zones
        .iter()
        .enumerate()
        .filter(|(_, z)| z.input.conditioned)
        .map(|(i, z)| {
            let (heat_sp, cool_sp) = design_setpoints(&z.input, thermostats);
            ZoneSetup {
                env_index: i,
                name: z.input.name.clone(),
                floor_area: z.input.floor_area,
                heat_sp,
                cool_sp,
                w_room: psy::w_fn_tdb_rh_pb(cool_sp, rh_room, p),
                input: z.input.clone(),
            }
        })
        .collect()
}

fn system_inputs(
    cfg: &DesignLoadsInput,
    zones: &[ZoneSetup],
    warnings: &mut Vec<String>,
) -> Vec<LoadsSystemInput> {
    let mut systems: Vec<LoadsSystemInput> = Vec::new();
    for s in &cfg.systems {
        let mut kept = Vec::new();
        for n in &s.zones {
            if zones.iter().any(|z| &z.name == n) {
                kept.push(n.clone());
            } else {
                warnings.push(format!(
                    "System '{}': zone '{}' is not a conditioned zone — ignored",
                    s.name, n
                ));
            }
        }
        if kept.is_empty() {
            warnings.push(format!("System '{}' has no conditioned zones", s.name));
            continue;
        }
        systems.push(LoadsSystemInput {
            zones: kept,
            ..s.clone()
        });
    }
    if cfg.systems.is_empty() {
        systems.push(LoadsSystemInput {
            name: "Building".into(),
            zones: zones.iter().map(|z| z.name.clone()).collect(),
            plant: None,
            diversity: Diversity::default(),
        });
    }
    systems
}

fn diversified_envelope(env: &BuildingEnvelope, d: &Diversity) -> BuildingEnvelope {
    let mut e = env.clone();
    for z in &mut e.zones {
        for g in &mut z.input.internal_gains {
            match g {
                InternalGainInput::People { count, .. } => *count *= d.people,
                InternalGainInput::Lights { power, .. } => *power *= d.lighting,
                InternalGainInput::Equipment { power, .. } => *power *= d.equipment,
                InternalGainInput::OutdoorControlledBaseboard { .. } => {}
            }
        }
    }
    e
}

// ─── Monthly cooling conditions ─────────────────────────────────────────────

struct MonthStats {
    /// 99.6th-percentile dry-bulb [°C]
    p996: f64,
    /// Mean wet-bulb coincident with the hottest 2 % of hours [°C]
    mcwb: f64,
    /// Mean daily range [K]
    mdr: f64,
}

fn month_stats(weather: &WeatherData, p_site: f64) -> Vec<Option<MonthStats>> {
    (1..=12u32)
        .map(|m| {
            let hours: Vec<&WeatherHour> = weather.hours.iter().filter(|h| h.month == m).collect();
            if hours.len() < 24 {
                return None;
            }
            let mut dbs: Vec<f64> = hours.iter().map(|h| h.dry_bulb).collect();
            dbs.sort_by(|a, b| b.total_cmp(a));
            let p996 = dbs[((dbs.len() as f64) * 0.004) as usize];
            let p98 = dbs[((dbs.len() as f64) * 0.02) as usize];
            let wbs: Vec<f64> = hours
                .iter()
                .filter(|h| h.dry_bulb >= p98)
                .map(|h| {
                    let pb = if h.pressure > 50_000.0 {
                        h.pressure
                    } else {
                        p_site
                    };
                    let w = psy::w_fn_tdp_pb(h.dew_point.min(h.dry_bulb), pb);
                    psy::twb_fn_tdb_w_pb(h.dry_bulb, w, pb)
                })
                .collect();
            let mcwb = wbs.iter().sum::<f64>() / wbs.len().max(1) as f64;
            let mut by_day: HashMap<u32, (f64, f64)> = HashMap::new();
            for h in &hours {
                let e = by_day.entry(h.day).or_insert((f64::MAX, f64::MIN));
                e.0 = e.0.min(h.dry_bulb);
                e.1 = e.1.max(h.dry_bulb);
            }
            let mdr = by_day.values().map(|(lo, hi)| hi - lo).sum::<f64>() / by_day.len() as f64;
            Some(MonthStats { p996, mcwb, mdr })
        })
        .collect()
}

fn cooling_days(
    c: &CoolingDesignInput,
    peak_month: u32,
    weather: Option<&WeatherData>,
    p: f64,
    warnings: &mut Vec<String>,
) -> (Vec<CoolingDay>, String) {
    let day = |month: u32, db: f64, wb: f64, dr: f64| {
        let wb = wb.min(db);
        CoolingDay {
            month,
            dry_bulb: db,
            wet_bulb: wb,
            daily_range: dr.max(0.0),
            humidity_ratio: psy::w_fn_tdb_twb_pb(db, wb, p),
        }
    };

    if !c.months.is_empty() {
        let mut days: Vec<CoolingDay> = c
            .months
            .iter()
            .filter(|m| (1..=12).contains(&m.month))
            .map(|m| {
                day(
                    m.month,
                    m.dry_bulb,
                    m.wet_bulb,
                    m.daily_range.unwrap_or(c.daily_range),
                )
            })
            .collect();
        days.sort_by_key(|d| d.month);
        days.dedup_by_key(|d| d.month);
        return (days, "custom".into());
    }

    let peak_only = || vec![day(peak_month, c.dry_bulb, c.wet_bulb, c.daily_range)];

    if !c.monthly_from_weather {
        return (peak_only(), "peak_month_only".into());
    }
    let Some(weather) = weather else {
        warnings.push(
            "No weather file: cooling loads use the peak month only. Add a weather file or \
             monthly conditions to check other months (e.g. low winter sun on south glazing)."
                .into(),
        );
        return (peak_only(), "peak_month_only".into());
    };

    let stats = month_stats(weather, p);
    let Some(reference) = stats[(peak_month - 1) as usize].as_ref() else {
        warnings.push(format!(
            "Weather file has no data for month {peak_month}: using the peak month only"
        ));
        return (peak_only(), "peak_month_only".into());
    };
    let days = (1..=12u32)
        .filter_map(|m| {
            let s = stats[(m - 1) as usize].as_ref()?;
            if m == peak_month {
                return Some(day(m, c.dry_bulb, c.wet_bulb, c.daily_range));
            }
            let db = (c.dry_bulb + s.p996 - reference.p996).min(c.dry_bulb);
            let wb = c.wet_bulb + s.mcwb - reference.mcwb;
            let ratio = if reference.mdr > 0.1 {
                (s.mdr / reference.mdr).clamp(0.5, 1.5)
            } else {
                1.0
            };
            Some(day(m, db, wb, c.daily_range * ratio))
        })
        .collect();
    (days, "weather_file".into())
}

// ─── Design-day simulation ──────────────────────────────────────────────────

/// January 1 day-of-week that makes the design day a weekday.
fn jan1_for_design_day(month: u32) -> u32 {
    let target = DESIGN_DOW;
    (1..=7)
        .find(|&j| day_of_week(month, DESIGN_DAY, j, false) == target)
        .unwrap_or(1)
}

fn weather_for(spec: &DaySpec, ts: &TimeStep, env: &BuildingEnvelope, p: f64) -> WeatherHour {
    let t = spec.dry_bulb[(ts.hour as usize - 1).min(23)];
    let w = spec.w.min(psy::w_fn_tdb_rh_pb(t, 1.0, p));
    let (dni, dhi, ghi) = if spec.kind == DayKind::Cooling {
        let doy = ts.day_of_year();
        // Middle of the timestep.
        let mid_hour =
            ts.hour as f64 - 1.0 + (ts.sub_hour as f64 - 0.5) / ts.timesteps_per_hour.max(1) as f64;
        let solar_hour = local_solar_hour(mid_hour, env.time_zone, env.longitude, doy);
        let sin_b = solar_position(doy, solar_hour, env.latitude).altitude.sin();
        if sin_b > 0.0 {
            let m = (spec.month - 1) as usize;
            let dni = CLEAR_SKY_A[m] * (-CLEAR_SKY_B[m] / sin_b).exp();
            let dhi = CLEAR_SKY_C[m] * dni;
            (dni, dhi, dni * sin_b + dhi)
        } else {
            (0.0, 0.0, 0.0)
        }
    } else {
        (0.0, 0.0, 0.0)
    };
    WeatherHour {
        year: 2025,
        month: ts.month,
        day: ts.day,
        hour: ts.hour,
        dry_bulb: t,
        dew_point: psy::tdp_fn_w_pb(w, p).min(t),
        rel_humidity: psy::rh_fn_tdb_w_pb(t, w, p) * 100.0,
        pressure: p,
        global_horiz_rad: ghi,
        direct_normal_rad: dni,
        diffuse_horiz_rad: dhi,
        wind_speed: spec.wind,
        wind_direction: 0.0,
        horiz_ir_rad: 0.0,
        opaque_sky_cover: if spec.kind == DayKind::Cooling {
            0.0
        } else {
            10.0
        },
    }
}

/// Absorbed glass solar that flows inward [W]: the SHGC gain less the
/// transmitted part, bounded by what the glass layers actually absorbed.
fn window_absorbed_inward(s: &openbse_envelope::surface::SurfaceState) -> f64 {
    let absorbed: f64 = s.window_layer_solar.iter().sum();
    let shgc_gain = s.shgc * s.incident_solar * s.net_area;
    (shgc_gain - s.transmitted_solar).clamp(0.0, absorbed.max(0.0))
}

/// Load breakdown of one zone at the end of a timestep.
fn sample_zone(env: &BuildingEnvelope, zs: &ZoneSetup, t_out: f64, w_out: f64) -> HourRecord {
    let z = &env.zones[zs.env_index];
    let tz = z.temp;
    let mut c = Components {
        people: z.people_heat,
        lighting: z.lighting_gain_to_zone,
        equipment: z.equipment_sensible_gain_to_zone,
        infiltration: z.q_infiltration_sensible,
        ..Default::default()
    };
    for &si in &z.surface_indices {
        let s = &env.surfaces[si];
        if s.is_window {
            c.windows_conduction += s.u_factor * s.net_area * (t_out - tz);
            c.windows_solar += s.transmitted_solar + window_absorbed_inward(s);
            continue;
        }
        let q = s.q_cond_inside * s.net_area;
        match (&s.input.boundary, s.input.surface_type) {
            (BoundaryCondition::Outdoor, SurfaceType::Wall) => c.walls += q,
            (BoundaryCondition::Outdoor, SurfaceType::Roof | SurfaceType::Ceiling) => c.roofs += q,
            (BoundaryCondition::Outdoor, _) => c.floors += q,
            (BoundaryCondition::Ground, _) => c.ground += q,
            _ => c.interior += q,
        }
    }
    let net = z.cooling_load - z.heating_load;
    c.other = net - c.total();
    HourRecord {
        net,
        comps: c,
        latent: LatentComponents {
            people: z.people_latent,
            equipment: z.equipment_latent,
            infiltration: z.infiltration_mass_flow * H_FG * (w_out - zs.w_room),
            ventilation: 0.0,
        },
    }
}

/// Repeat one design day until the zone loads are periodic; return the
/// hourly-averaged records of the final day.
fn simulate_day(
    base: &BuildingEnvelope,
    zones: &[ZoneSetup],
    spec: &DaySpec,
    tph: u32,
    p: f64,
    warnings: &mut Vec<String>,
) -> DayRecords {
    let mut env = base.clone();
    env.jan1_dow = jan1_for_design_day(spec.month);
    env.holiday_set.clear();
    let heating = spec.kind == DayKind::Heating;
    for zs in zones {
        let z = &mut env.zones[zs.env_index];
        // Ventilation is a system load; the design setpoint is held all day.
        z.input.ventilation_schedule.clear();
        z.input.thermostat_schedule.clear();
        let (h, c, start) = if heating {
            (zs.heat_sp, 99.0, zs.heat_sp)
        } else {
            (-99.0, zs.cool_sp, zs.cool_sp)
        };
        z.input.ideal_loads = Some(IdealLoadsAirSystem {
            heating_capacity: 1.0e9,
            cooling_capacity: 1.0e9,
            heating_setpoint: h,
            cooling_setpoint: c,
        });
        z.temp = start;
        z.temp_prev = start;
        z.temp_prev2 = start;
        z.temp_prev3 = start;
        z.temp_order = 0;
    }

    let hvac = ZoneHvacConditions {
        oa_handled_by_hvac: env
            .zones
            .iter()
            .map(|z| (z.input.name.clone(), true))
            .collect(),
        ..Default::default()
    };
    let gains = if heating {
        SizingInternalGains::Off
    } else {
        SizingInternalGains::Scheduled
    };
    let dt = 3600.0 / tph as f64;

    let mut prev: Option<DayRecords> = None;
    for day in 0..MAX_DAYS {
        let mut records: DayRecords = vec![vec![HourRecord::default(); 24]; zones.len()];
        for hour in 1..=24u32 {
            let t_out = spec.dry_bulb[hour as usize - 1];
            for sub in 1..=tph {
                let ts = TimeStep {
                    month: spec.month,
                    day: DESIGN_DAY,
                    hour,
                    sub_hour: sub,
                    timesteps_per_hour: tph,
                    sim_time_s: (day * 86_400) as f64
                        + (hour - 1) as f64 * 3600.0
                        + sub as f64 * dt,
                    dt,
                };
                let wh = weather_for(spec, &ts, &env, p);
                let w_out = psy::w_fn_tdb_rh_pb(t_out, wh.rel_humidity / 100.0, p);
                let ctx = SimulationContext {
                    timestep: ts,
                    outdoor_air: psy::MoistAirState::new(t_out, w_out, p),
                    day_type: DayType::SizingDay,
                    is_sizing: true,
                    sizing_internal_gains: gains,
                };
                env.solve_timestep(&ctx, &wh, &hvac);
                env.update_bdf_history();
                for (k, zs) in zones.iter().enumerate() {
                    let s = sample_zone(&env, zs, t_out, w_out);
                    let r = &mut records[k][hour as usize - 1];
                    r.net += s.net;
                    r.comps.add(&s.comps);
                    r.latent.add(&s.latent);
                }
            }
        }
        let k = 1.0 / tph as f64;
        for r in records.iter_mut().flatten() {
            r.net *= k;
            r.comps.scale(k);
            r.latent.scale(k);
        }
        if day + 1 >= MIN_DAYS && prev.as_ref().is_some_and(|p| converged(p, &records)) {
            return records;
        }
        prev = Some(records);
    }
    warnings.push(format!(
        "{} design day (month {}) did not fully converge in {} days",
        if heating { "Heating" } else { "Cooling" },
        spec.month,
        MAX_DAYS
    ));
    prev.unwrap_or_default()
}

fn converged(prev: &DayRecords, cur: &DayRecords) -> bool {
    prev.iter().zip(cur).all(|(a, b)| {
        let peak = b.iter().map(|r| r.net.abs()).fold(0.0, f64::max);
        let tol = (0.005 * peak).max(1.0);
        a.iter().zip(b).all(|(x, y)| (x.net - y.net).abs() <= tol)
    })
}

// ─── Ventilation (outdoor air) ──────────────────────────────────────────────

/// Outdoor-air volume flow of a zone in a design-day hour [m³/s].
fn vent_flow(zs: &ZoneSetup, hour: u32, t_zone: f64, t_out: f64) -> f64 {
    zs.input
        .scheduled_ventilation_flow(hour, DESIGN_DOW, zs.input.volume, t_zone, t_out)
}

fn design_vent_flow(zs: &ZoneSetup, t_out: f64) -> f64 {
    (1..=24)
        .map(|h| vent_flow(zs, h, zs.heat_sp, t_out))
        .fold(0.0, f64::max)
}

/// Sensible and latent outdoor-air load at the cooling setpoint [W].
fn vent_cooling(zs: &ZoneSetup, hour: u32, t_out: f64, w_out: f64, p: f64) -> (f64, f64) {
    let m = vent_flow(zs, hour, zs.cool_sp, t_out) * psy::rho_air_fn_pb_tdb_w(p, t_out, w_out);
    (
        m * psy::cp_air_fn_w(w_out) * (t_out - zs.cool_sp),
        m * H_FG * (w_out - zs.w_room),
    )
}

// ─── Results assembly ───────────────────────────────────────────────────────

fn wet_bulb(spec: &DaySpec, hour: u32, p: f64) -> f64 {
    let t = spec.dry_bulb[(hour as usize - 1).min(23)];
    psy::twb_fn_tdb_w_pb(t, spec.w.min(psy::w_fn_tdb_rh_pb(t, 1.0, p)), p)
}

fn day_w(spec: &DaySpec, hour: u32, p: f64) -> f64 {
    let t = spec.dry_bulb[(hour as usize - 1).min(23)];
    spec.w.min(psy::w_fn_tdb_rh_pb(t, 1.0, p))
}

fn heating_peak(net: f64, comps: Components, t_out: f64) -> HeatingPeak {
    HeatingPeak {
        load: (-net).max(0.0),
        outdoor_dry_bulb: t_out,
        components: comps,
    }
}

fn zone_result(
    k: usize,
    zs: &ZoneSetup,
    heating: &DayRecords,
    cooling: &[DayRecords],
    specs: &[DaySpec],
    t_heat: f64,
    p: f64,
) -> ZoneLoads {
    let h = heating[k]
        .iter()
        .min_by(|a, b| a.net.total_cmp(&b.net))
        .copied()
        .unwrap_or_default();

    let mut best: Option<(usize, usize)> = None;
    for (d, day) in cooling.iter().enumerate() {
        for (hr, r) in day[k].iter().enumerate() {
            if best.is_none_or(|(bd, bh)| r.net > cooling[bd][k][bh].net) {
                best = Some((d, hr));
            }
        }
    }
    let cooling_peak = best
        .map(|(d, hr)| {
            let r = cooling[d][k][hr];
            let spec = &specs[d];
            let latent = r.latent.total();
            let sensible = r.net.max(0.0);
            CoolingPeak {
                sensible,
                latent,
                total: sensible + latent,
                month: spec.month,
                hour: hr as u32 + 1,
                outdoor_dry_bulb: spec.dry_bulb[hr],
                outdoor_wet_bulb: wet_bulb(spec, hr as u32 + 1, p),
                components: r.comps,
                latent_components: r.latent,
                profile_sensible: cooling[d][k].iter().map(|r| r.net).collect(),
                profile_latent: cooling[d][k].iter().map(|r| r.latent.total()).collect(),
            }
        })
        .unwrap_or_default();

    ZoneLoads {
        name: zs.name.clone(),
        floor_area: zs.floor_area,
        heating_setpoint: zs.heat_sp,
        cooling_setpoint: zs.cool_sp,
        ventilation_flow: (1..=24)
            .map(|hr| vent_flow(zs, hr, zs.cool_sp, 20.0))
            .fold(0.0, f64::max),
        heating: heating_peak(h.net, h.comps, t_heat),
        cooling: cooling_peak,
    }
}

/// Peak of a coincident series, chosen by total (sensible + latent) load.
fn cooling_peak_of(series: &[[SumHour; 24]], specs: &[DaySpec], p: f64) -> CoolingPeak {
    let mut best: Option<(usize, usize)> = None;
    let tot = |s: &SumHour| s.sensible + s.latent.total();
    for (d, day) in series.iter().enumerate() {
        for (hr, s) in day.iter().enumerate() {
            if best.is_none_or(|(bd, bh)| tot(s) > tot(&series[bd][bh])) {
                best = Some((d, hr));
            }
        }
    }
    let Some((d, hr)) = best else {
        return CoolingPeak::default();
    };
    let s = series[d][hr];
    let spec = &specs[d];
    let sensible = s.sensible.max(0.0);
    let latent = s.latent.total();
    CoolingPeak {
        sensible,
        latent,
        total: sensible + latent,
        month: spec.month,
        hour: hr as u32 + 1,
        outdoor_dry_bulb: spec.dry_bulb[hr],
        outdoor_wet_bulb: wet_bulb(spec, hr as u32 + 1, p),
        components: s.comps,
        latent_components: s.latent,
        profile_sensible: series[d].iter().map(|s| s.sensible).collect(),
        profile_latent: series[d].iter().map(|s| s.latent.total()).collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn system_result(
    sys: &LoadsSystemInput,
    members: &[usize],
    zones: &[ZoneSetup],
    zone_results: &[ZoneLoads],
    heating: &DayRecords,
    cooling: &[DayRecords],
    specs: &[DaySpec],
    heating_spec: &DaySpec,
    p: f64,
) -> (SystemLoads, Vec<[SumHour; 24]>) {
    // Cooling: coincident hourly sum of zone loads plus outdoor air.
    let series: Vec<[SumHour; 24]> = cooling
        .iter()
        .zip(specs)
        .map(|(day, spec)| {
            std::array::from_fn(|hr| {
                let hour = hr as u32 + 1;
                let t_out = spec.dry_bulb[hr];
                let w_out = day_w(spec, hour, p);
                let mut s = SumHour::default();
                for &k in members {
                    let r = day[k][hr];
                    s.sensible += r.net;
                    s.comps.add(&r.comps);
                    s.latent.add(&r.latent);
                    let (vs, vl) = vent_cooling(&zones[k], hour, t_out, w_out, p);
                    s.sensible += vs;
                    s.comps.ventilation += vs;
                    s.latent.ventilation += vl;
                }
                s
            })
        })
        .collect();
    let mut cooling_peak = cooling_peak_of(&series, specs, p);
    let (pd, ph) = (
        specs
            .iter()
            .position(|s| s.month == cooling_peak.month)
            .unwrap_or(0),
        (cooling_peak.hour.max(1) - 1) as usize,
    );
    let zones_at_peak = members
        .iter()
        .map(|&k| ZoneShare {
            zone: zones[k].name.clone(),
            sensible: cooling.get(pd).map_or(0.0, |day| day[k][ph].net),
        })
        .collect();
    if series.is_empty() {
        cooling_peak = CoolingPeak::default();
    }

    // Heating: zones are steady state without gains, so peaks are coincident.
    let t_heat = heating_spec.dry_bulb[0];
    let mut h_net = 0.0;
    let mut h_comps = Components::default();
    let mut vent_flow_total = 0.0;
    for &k in members {
        let r = heating[k]
            .iter()
            .min_by(|a, b| a.net.total_cmp(&b.net))
            .copied()
            .unwrap_or_default();
        h_net += r.net;
        h_comps.add(&r.comps);
        let zs = &zones[k];
        let flow = design_vent_flow(zs, t_heat);
        vent_flow_total += flow;
        let w = heating_spec.w;
        let q = flow
            * psy::rho_air_fn_pb_tdb_w(p, t_heat, w)
            * psy::cp_air_fn_w(w)
            * (t_heat - zs.heat_sp);
        h_net += q;
        h_comps.ventilation += q;
    }

    let result = SystemLoads {
        name: sys.name.clone(),
        plant: plant_name(sys),
        zones: members.iter().map(|&k| zones[k].name.clone()).collect(),
        diversity: sys.diversity,
        floor_area: members.iter().map(|&k| zones[k].floor_area).sum(),
        ventilation_flow: vent_flow_total,
        heating: heating_peak(h_net, h_comps, t_heat),
        cooling: cooling_peak,
        zone_cooling_sum_of_peaks: members
            .iter()
            .map(|&k| zone_results[k].cooling.sensible)
            .sum(),
        zones_at_peak,
    };
    (result, series)
}

fn plant_name(sys: &LoadsSystemInput) -> String {
    match sys.plant.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => "Central plant".to_string(),
    }
}

fn plant_results(
    systems: &[SystemLoads],
    series: &[Vec<[SumHour; 24]>],
    specs: &[DaySpec],
    p: f64,
) -> Vec<PlantLoads> {
    let mut names: Vec<String> = Vec::new();
    for s in systems {
        if !names.contains(&s.plant) {
            names.push(s.plant.clone());
        }
    }
    names
        .into_iter()
        .map(|name| {
            let idx: Vec<usize> = (0..systems.len())
                .filter(|&i| systems[i].plant == name)
                .collect();
            let sum: Vec<[SumHour; 24]> = (0..specs.len())
                .map(|d| {
                    std::array::from_fn(|hr| {
                        let mut s = SumHour::default();
                        for &i in &idx {
                            let x = series[i][d][hr];
                            s.sensible += x.sensible;
                            s.comps.add(&x.comps);
                            s.latent.add(&x.latent);
                        }
                        s
                    })
                })
                .collect();
            let mut heating = HeatingPeak::default();
            for &i in &idx {
                heating.load += systems[i].heating.load;
                heating.components.add(&systems[i].heating.components);
                heating.outdoor_dry_bulb = systems[i].heating.outdoor_dry_bulb;
            }
            PlantLoads {
                systems: idx.iter().map(|&i| systems[i].name.clone()).collect(),
                floor_area: idx.iter().map(|&i| systems[i].floor_area).sum(),
                heating,
                cooling: cooling_peak_of(&sum, specs, p),
                system_cooling_sum_of_peaks: idx.iter().map(|&i| systems[i].cooling.total).sum(),
                name,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{build_envelope, parse_model_yaml};

    const MODEL: &str = r#"
simulation: {timesteps_per_hour: 4, run_mode: design_loads, ground_surface_temperatures: [10,10,10,10,10,10,10,10,10,10,10,10]}
site: {latitude: 40.0, longitude: -105.0, elevation: 0, time_zone: -7}
design_loads:
  heating: {dry_bulb: -10.0}
  cooling: {dry_bulb: 32.0, wet_bulb: 22.0, daily_range: 10.0}
  systems:
    - {name: AHU, zones: [Office], plant: P1, diversity: {people: 0.5, lighting: 0.5, equipment: 0.5}}
simple_constructions:
  - {name: Wall, u_factor: 0.5, thermal_capacity: 100000, solar_absorptance: 0.7, thermal_absorptance: 0.9}
window_constructions:
  - {name: Glz, u_factor: 2.0, shgc: 0.4}
zones:
  - {name: Office, floor_area: 100, volume: 300, conditioned: true}
surfaces:
  - {name: S, zone: Office, type: wall, construction: Wall, area: 30, azimuth: 180, tilt: 90, boundary: outdoor}
  - {name: SW, zone: Office, type: window, construction: Glz, area: 10, azimuth: 180, tilt: 90, boundary: outdoor, parent_surface: S}
  - {name: R, zone: Office, type: roof, construction: Wall, area: 100, azimuth: 0, tilt: 0, boundary: outdoor}
  - {name: F, zone: Office, type: floor, construction: Wall, area: 100, azimuth: 0, tilt: 180, boundary: adiabatic}
lights:
  - {name: L, zones: [Office], watts_per_area: 10}
infiltration:
  - {name: I, zones: [Office], air_changes_per_hour: 0.5}
ventilation:
  - {name: OA, zones: [Office], start_hour: 1, end_hour: 24, flow_rate: 0.1}
ideal_loads:
  - {name: IL, zones: [Office], heating_setpoint: 21, cooling_setpoint: 24}
"#;

    fn run(yaml: &str) -> DesignLoadsResults {
        let model = parse_model_yaml(yaml).unwrap();
        let site = model.site.clone().unwrap();
        let mut env =
            build_envelope(&model, site.latitude, site.longitude, site.time_zone, 0.0).unwrap();
        env.ground_temp_model = Some(openbse_envelope::GroundTempModel::default());
        env.initialize(900.0).unwrap();
        run_design_loads(&model, &env, None, &site).unwrap()
    }

    #[test]
    fn daily_range_profile_peaks_mid_afternoon() {
        assert_eq!(DAILY_RANGE_FRACTION[13], 0.0); // 2 pm
        assert_eq!(DAILY_RANGE_FRACTION[14], 0.0); // 3 pm
        assert_eq!(DAILY_RANGE_FRACTION[4], 1.0); // 5 am
    }

    #[test]
    fn design_day_is_a_weekday() {
        for m in 1..=12 {
            assert_eq!(
                day_of_week(m, DESIGN_DAY, jan1_for_design_day(m), false),
                DESIGN_DOW
            );
        }
    }

    #[test]
    fn standard_pressure() {
        assert!((pressure_from_elevation(0.0) - 101_325.0).abs() < 1e-6);
        assert!((pressure_from_elevation(1600.0) - 83_500.0).abs() < 300.0);
    }

    #[test]
    fn design_loads_end_to_end() {
        let r = run(MODEL);
        assert_eq!(r.conditions.monthly_source, "peak_month_only");
        let z = &r.zones[0];

        // Heating is steady state: conduction + infiltration, no gains.
        let h = &z.heating;
        assert!(h.load > 0.0);
        assert_eq!(h.components.lighting, 0.0);
        let rho_cp = 1.34 * 1006.0; // outdoor air at -10 °C
        let inf = 0.5 * 300.0 / 3600.0 * rho_cp * 31.0;
        assert!(
            (h.components.infiltration + inf).abs() < 0.1 * inf,
            "{:?} vs {inf}",
            h.components
        );
        let net = -h.load;
        assert!((h.components.total() - net).abs() < 1.0);
        assert!(h.components.other.abs() < 0.1 * h.load);

        // Cooling peaks in the afternoon with solar and lighting gains.
        let c = &z.cooling;
        assert!(c.sensible > 0.0);
        assert!((12..=19).contains(&c.hour), "peak hour {}", c.hour);
        assert!((c.components.lighting - 1000.0).abs() < 1.0);
        assert!(c.components.windows_solar > 0.0);
        assert!(c.latent > 0.0, "humid outdoor air adds latent load");
        assert_eq!(c.profile_sensible.len(), 24);

        // System adds outdoor air; diversity halves lighting.
        let s = &r.systems[0];
        assert_eq!(s.plant, "P1");
        assert!((s.cooling.components.lighting - 500.0).abs() < 1.0);
        assert!(s.cooling.components.ventilation > 0.0);
        let oa_heat = 0.1 * rho_cp * 31.0;
        assert!((s.heating.load - h.load - oa_heat).abs() < 0.1 * oa_heat);

        let p = &r.plants[0];
        assert_eq!(p.systems, vec!["AHU".to_string()]);
        assert!((p.cooling.total - s.cooling.total).abs() < 1e-6);
    }

    #[test]
    fn custom_months_are_used() {
        let yaml = MODEL.replace(
            "daily_range: 10.0}",
            "daily_range: 10.0, months: [{month: 1, dry_bulb: 20, wet_bulb: 12}, {month: 7, dry_bulb: 32, wet_bulb: 22}]}",
        );
        let r = run(&yaml);
        assert_eq!(r.conditions.monthly_source, "custom");
        assert_eq!(r.conditions.cooling_days.len(), 2);
    }
}
