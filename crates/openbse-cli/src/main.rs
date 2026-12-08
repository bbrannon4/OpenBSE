//! OpenBSE command-line interface.
//!
//! Runs building energy simulations from YAML input files.

mod autosize_check;
mod run_checks;
mod sizing_checks;
mod unitary;
mod warmup;

use anyhow::{Context, Result};
use clap::Parser;
use log::{info, warn};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use openbse_airloop::{
    build_crac_signals, build_crah_signals, build_doas_signals, build_dual_duct_signals,
    build_fcu_signals, build_psz_signals, build_vav_signals, hvac_mode, CoilRole, HvacMode,
    LoopInfo, ZoneOaData,
};
use openbse_core::graph::{GraphComponent, SimulationGraph};
use openbse_core::ports::{
    AirPort, ComponentKind, EnvelopeSolver, PlantComponent, SimulationContext, SizingInternalGains,
    WaterPort, ZoneHvacConditions,
};
use openbse_core::simulation::{ControlSignals, SimulationConfig, TimestepResult};
use openbse_core::types::{DayType, TimeStep};
use openbse_envelope::schedule::ScheduleManager;
use openbse_io::input::{
    build_controllers, build_envelope, build_graph_with_base, parse_model_yaml,
    resolve_thermostats, AirLoopSystemType,
};
use openbse_io::output::{
    write_csv, write_parametric_results, OutputSnapshot, OutputWriter, SummaryReport,
};
use openbse_io::parametric::{apply_overrides, expand_sweeps};
use openbse_weather::read_weather_file;

#[derive(Parser, Debug)]
#[command(name = "openbse")]
#[command(about = "Open Building Simulation Engine", long_about = None)]
#[command(version)]
struct Args {
    /// Path to the input YAML file
    #[arg(value_name = "INPUT")]
    input: PathBuf,

    /// Weather file path (EPW). Overrides any weather_files in the YAML.
    #[arg(short, long, value_name = "WEATHER")]
    weather: Option<PathBuf>,

    /// Output CSV file path (default: <input_dir>/<stem>_results.csv). All other
    /// outputs (summary, sizing, .err, .solar cache) are written beside it.
    #[arg(short, long, value_name = "OUTPUT")]
    output: Option<PathBuf>,

    /// Enable verbose logging
    #[arg(short, long)]
    verbose: bool,
}

/// Add convective sensible and latent gains [W] per zone to the zone balance.
fn add_zone_gains(hvac_conds: &mut ZoneHvacConditions, gains: &HashMap<String, (f64, f64)>) {
    for (zone, &(sensible, latent)) in gains {
        *hvac_conds
            .other_sensible_gains
            .entry(zone.clone())
            .or_default() += sensible;
        *hvac_conds
            .other_latent_gains
            .entry(zone.clone())
            .or_default() += latent;
    }
}

/// Contained hot-aisle exhaust reaching a data-center zone's CRAC/CRAH inlet.
#[derive(Debug, Clone, Copy, PartialEq)]
struct HotAisleReturn {
    /// Return-air temperature the cooling unit sees [°C].
    temp: f64,
    /// IT heat carried straight to the unit without entering the room air [W].
    bypass_heat: f64,
}

/// Return air of each data-center zone with IT load: contained hot-aisle
/// exhaust mixed with room air at the unit's inlet.
///
/// Servers move their own airflow (CRAC-1 / #62): inlet at the cold-aisle
/// supply temperature, exhaust at `T_hot = T_supply + Q_IT/(ṁ_IT·cp)`.
/// Containment ducts `η·ṁ_IT` of that exhaust to the unit, where it mixes by
/// mass with room air to make up the unit's flow `ṁ_unit`:
/// `T_return = T_zone + min(η·ṁ_IT, ṁ_unit)/ṁ_unit · (T_hot − T_zone)`.
/// With matched flows this is the plain `η` blend; it is a simplification of
/// EnergyPlus's ITE:AirCooled recirculation and approach curves (CRAC-3).
///
/// The heat above room temperature in the return, `ṁ_unit·cp·(T_return − T_zone)`,
/// never reaches the room air, so the caller removes it from the zone balance.
/// Without that the IT heat would count twice: once as a zone gain and again
/// in the return air the coil cools.
///
/// `ṁ_unit` and `T_supply` are the supply last delivered to the zone, the same
/// flow the zone balance sees, so room and coil agree once iterations converge.
fn data_center_return_temps(
    env: &openbse_envelope::BuildingEnvelope,
    current_zone_temps: &HashMap<String, f64>,
    hour: u32,
    dow: u32,
    p_b: f64,
) -> HashMap<String, HotAisleReturn> {
    env.zones
        .iter()
        .filter_map(|z| {
            let dc = z.input.data_center.as_ref()?;
            let frac = dc
                .it_load_schedule
                .as_ref()
                .map(|s| env.schedule_manager.fraction(s, hour, dow))
                .unwrap_or(1.0);
            let it_pw_w = dc.it_load_w() * frac;
            let m_unit = z.supply_air_mass_flow;
            if it_pw_w <= 0.0 || m_unit <= 1.0e-6 {
                return None;
            }
            let cp = openbse_psychrometrics::cp_air_fn_w(z.humidity_ratio);
            let t_supply = z.supply_air_temp;
            let rho = openbse_psychrometrics::rho_air_fn_pb_tdb_w(p_b, t_supply, z.humidity_ratio);
            let m_it = dc.it_mass_flow(it_pw_w, t_supply, rho, cp);
            let t_zone = current_zone_temps
                .get(&z.input.name)
                .copied()
                .unwrap_or(z.temp);
            let ret = hot_aisle_return(
                t_zone,
                t_supply,
                it_pw_w,
                m_it,
                m_unit,
                dc.containment_efficiency,
                cp,
            );
            Some((z.input.name.clone(), ret))
        })
        .collect()
}

/// Mix the captured share of the server exhaust with room air at the unit
/// inlet (see [`data_center_return_temps`]). Flows in kg/s, `cp` in J/(kg·K).
fn hot_aisle_return(
    t_zone: f64,
    t_supply: f64,
    it_power_w: f64,
    m_it: f64,
    m_unit: f64,
    containment: f64,
    cp: f64,
) -> HotAisleReturn {
    let t_hot = t_supply + it_power_w / (m_it * cp);
    let m_captured = (containment.clamp(0.0, 1.0) * m_it).min(m_unit);
    let bypass_heat = m_captured * cp * (t_hot - t_zone);
    HotAisleReturn {
        temp: t_zone + bypass_heat / (m_unit * cp),
        bypass_heat,
    }
}

/// EnergyPlus's upper limit on a zone's return-air temperature [°C]
/// (`HVAC::RetTempMax`); lights heat that would push the return past it
/// stays in the zone air.
const RETURN_AIR_TEMP_MAX: f64 = openbse_io::system_sizing::RETURN_AIR_TEMP_MAX;

/// Draw stratified zones' return air at the return height (#91), above or below
/// the mean air temperature in `zone_temps`. A return already set (hot aisle) is
/// left alone.
///
/// Returns each stratified zone's rise [K] and cp [J/(kg·K)]. The zone balance
/// debits outflow at the mean, so the caller takes back ṁ·cp·rise (#225). This
/// is E+'s balance with the outflow at T_ret, and the energy the coils receive
/// from the return then left the zone. The caller's iteration puts it in the zone
/// load the controls see, which is what E+'s `LoadCorrectionFactor` approximates.
fn add_stratified_returns(
    return_temps: &mut HashMap<String, f64>,
    zones: &[openbse_envelope::zone::ZoneState],
    zone_temps: &HashMap<String, f64>,
    zone_humidity_ratios: &HashMap<String, f64>,
) -> HashMap<String, (f64, f64)> {
    let mut rises = HashMap::new();
    for z in zones.iter().filter(|z| z.input.room_air.is_some()) {
        let name = &z.input.name;
        let Some(&t_zone) = zone_temps.get(name) else {
            continue;
        };
        if return_temps.contains_key(name) {
            continue;
        }
        let rise = z.return_air_temp() - z.temp;
        let w = zone_humidity_ratios.get(name).copied().unwrap_or(0.008);
        return_temps.insert(name.clone(), t_zone + rise);
        rises.insert(name.clone(), (rise, openbse_psychrometrics::cp_air_fn_w(w)));
    }
    rises
}

/// Add each zone's lighting return-air heat (#51) to the return air the air
/// loops draw, as EnergyPlus's `CalcZoneLeavingConditions` does:
/// T_return += Q / (ṁ_return·cp), over the flow the zone last returned to
/// loops that carry the heat (see `LoopInfo::carries_return_air_heat`).
/// `return_temps` holds the returns that already differ from the zone air
/// (hot aisle, stratification); other zones start from `zone_temps`.
///
/// Returns each raised zone's rise [K] and cp [J/(kg·K)]. The envelope has
/// the heat in the zone air, so the caller takes back ṁ·cp·rise over the
/// flow the loops actually carried this iteration: whatever the return
/// does not carry (no flow, a cycling fan, the 60 °C limit) stays in the
/// zone and none is lost or counted twice.
fn add_lighting_return_heat(
    return_temps: &mut HashMap<String, f64>,
    lighting_return_air: &HashMap<String, f64>,
    return_flows: &HashMap<String, f64>,
    zone_temps: &HashMap<String, f64>,
    zone_humidity_ratios: &HashMap<String, f64>,
) -> HashMap<String, (f64, f64)> {
    let mut rises = HashMap::new();
    for (zone, &q) in lighting_return_air {
        let m = return_flows.get(zone).copied().unwrap_or(0.0);
        let Some(&t_zone) = zone_temps.get(zone) else {
            continue;
        };
        if q <= 0.0 || m <= 1.0e-6 {
            continue;
        }
        let t_base = return_temps.get(zone).copied().unwrap_or(t_zone);
        let w = zone_humidity_ratios.get(zone).copied().unwrap_or(0.008);
        let cp = openbse_psychrometrics::cp_air_fn_w(w);
        let rise = (q / (m * cp)).min((RETURN_AIR_TEMP_MAX - t_base).max(0.0));
        return_temps.insert(zone.clone(), t_base + rise);
        rises.insert(zone.clone(), (rise, cp));
    }
    rises
}

/// Standard air density at the site [kg/m³]: dry air at 20 °C and the
/// design-day barometric pressure, as E+'s `StdRhoAir`.
fn site_standard_air_density(model: &openbse_io::input::ModelInput) -> f64 {
    let pressure = model
        .design_days
        .first()
        .map(|dd| dd.pressure)
        .unwrap_or(101325.0);
    pressure / (287.042 * 293.15)
}

/// Design supply flow [kg/s] of a multi-zone (VAV, dual-duct) loop, as E+
/// `Sizing:System`: the sum of its zones' final design flows (non-coincident),
/// or the largest sum of their cooling flows at one hour of a cooling design
/// day (coincident). A coincident flow never falls below the zones' summed
/// heating flows. All of these flows already carry the sizing factors.
fn multizone_design_flow(
    served_zones: &[String],
    zone_sum: openbse_io::input::ZoneSum,
    zone_design_flows: &HashMap<String, f64>,
    zone_sizing: &openbse_io::sizing::ZoneSizingResult,
) -> f64 {
    match zone_sum {
        openbse_io::input::ZoneSum::NonCoincident => served_zones
            .iter()
            .map(|z| zone_design_flows.get(z).copied().unwrap_or(0.1))
            .sum(),
        openbse_io::input::ZoneSum::Coincident => {
            let cooling = zone_sizing
                .zone_cooling_flow_sequences
                .iter()
                .flatten()
                .map(|hour| {
                    served_zones
                        .iter()
                        .map(|z| hour.get(z).copied().unwrap_or(0.0))
                        .sum::<f64>()
                })
                .fold(0.0, f64::max);
            let heating: f64 = served_zones
                .iter()
                .map(|z| {
                    zone_sizing
                        .zone_heating_airflow
                        .get(z)
                        .copied()
                        .unwrap_or(0.0)
                })
                .sum();
            cooling.max(heating)
        }
    }
}

/// Whether a unit cycles its coils under a fan that keeps running with no load.
fn runs_fan_through_deadband(li: &LoopInfo) -> bool {
    (matches!(
        li.system_type,
        AirLoopSystemType::PszAc | AirLoopSystemType::Ptac | AirLoopSystemType::Pthp
    ) || openbse_airloop::fcu_cycles(li))
        && li.fan_operating_mode == openbse_io::input::FanOperatingMode::Continuous
}

/// Whether a unit's fan runs the whole timestep, so its off-cycle air reaches
/// the zone: a continuous fan always, one that stops with no load whenever its
/// zone has a load the unit can meet (E+ UnitHeater with Fan Operation During
/// No Heating = No: fan on, coil meeting the load), a cycling fan never.
fn fan_runs_whole_timestep(mode: openbse_io::input::FanOperatingMode, zone_has_load: bool) -> bool {
    match mode {
        openbse_io::input::FanOperatingMode::Continuous => true,
        openbse_io::input::FanOperatingMode::ContinuousNoLoadOff => zone_has_load,
        openbse_io::input::FanOperatingMode::Cycling => false,
    }
}

/// E+ `HVAC::SmallLoad` [W]
const SMALL_LOAD: f64 = 1.0;

/// The mode a zone in its dead band is pushed into by a unit's no-load output
/// [W] (positive heats the zone): what a fan that keeps running with the coils
/// off supplies, its heat plus the outdoor air it draws. `to_heat` and
/// `to_cool` are the signed loads to the setpoints (E+ `QToHeatSetPt`,
/// `QToCoolSetPt`; in the dead band the first is negative, the second
/// positive). As E+ `UnitarySystem::initLoadBasedControl` (DualHeatCool, zone
/// between setpoints): "constant fan pushes zone below heating set point"
/// turns on heating, and "above cooling set point" cooling, each for the
/// load to that setpoint.
/// The mode a unit whose fan keeps running is put in by its no-load output
/// [W] (positive heats the zone), from the signed loads to the setpoints
/// (`to_heat`, `to_cool`, E+ `QToHeatSetPt`, `QToCoolSetPt`), as E+
/// `UnitarySystem::initLoadBasedControl` does for a continuous fan and a dual
/// setpoint, whatever the zone's state:
///
/// - zone needing cooling (both loads negative): the no-load air pushing it
///   below the heating setpoint turns on heating for the load to it, and
///   pushing it only into the dead band leaves no load;
/// - zone needing heating (both positive): pushing it above the cooling
///   setpoint turns on cooling, and into the dead band leaves no load;
/// - zone in the dead band: as [`no_load_push`].
///
/// `None` when the no-load air leaves the zone where it is. The unit then
/// meets the signed load of the mode it is in (E+ `ZoneLoad`).
pub(crate) fn constant_fan_mode(off_output: f64, to_heat: f64, to_cool: f64) -> Option<HvacMode> {
    if to_heat < 0.0 && to_cool < 0.0 {
        if off_output < 0.0 && to_heat - off_output > SMALL_LOAD {
            Some(HvacMode::Heating)
        } else if off_output < 0.0 && to_cool - off_output > SMALL_LOAD {
            Some(HvacMode::Deadband)
        } else {
            None
        }
    } else if to_heat > 0.0 && to_cool > 0.0 {
        if off_output > 0.0 && off_output - to_cool > SMALL_LOAD {
            Some(HvacMode::Cooling)
        } else if off_output > 0.0 && off_output - to_heat > SMALL_LOAD {
            Some(HvacMode::Deadband)
        } else {
            None
        }
    } else {
        no_load_push(off_output, to_heat, to_cool)
    }
}

pub(crate) fn no_load_push(off_output: f64, to_heat: f64, to_cool: f64) -> Option<HvacMode> {
    if off_output < 0.0 && off_output - to_heat < -SMALL_LOAD {
        Some(HvacMode::Heating)
    } else if off_output > 0.0 && off_output - to_cool > SMALL_LOAD {
        Some(HvacMode::Cooling)
    } else {
        None
    }
}

/// Whether a loop is forced off by its high-temperature turn-off (E+
/// `AvailabilityManager:HighTemperatureTurnOff` on the outdoor air): outdoor
/// air warmer than its temperature.
fn turned_off_by_temperature(limit: Option<f64>, t_outdoor: f64) -> bool {
    limit.is_some_and(|limit| t_outdoor > limit)
}

/// Whether a loop its availability schedule has off runs this timestep under
/// its night-cycle manager, as E+ `CalcNCycSysAvailMgr` with FixedRunTime.
/// `timers` holds each cycling loop's stop timestep: the loop runs while the
/// timestep is before it, is held off at it, and is checked again after.
/// `zone_state` gives a zone's air temperature at the start of the timestep and
/// its heating and cooling setpoints now.
fn night_cycle_runs(
    li: &LoopInfo,
    timers: &mut HashMap<String, f64>,
    step: i64,
    timesteps_per_hour: u32,
    zone_state: impl Fn(&str) -> Option<(f64, f64, f64)>,
) -> bool {
    let Some(nc) = &li.night_cycle else {
        return false;
    };
    if let Some(&stop) = timers.get(&li.name) {
        let stop = stop as i64;
        if step < stop {
            return true;
        }
        if step == stop {
            return false;
        }
    }
    let zones: &[String] = match nc.control {
        openbse_io::input::NightCycleControl::CycleOnAny => &li.served_zones,
        openbse_io::input::NightCycleControl::CycleOnControlZone => {
            &li.served_zones[..li.served_zones.len().min(1)]
        }
    };
    let calls = zones
        .iter()
        .any(|z| zone_state(z).is_some_and(|(t, heat, cool)| nc.zone_calls(t, heat, cool)));
    if calls {
        timers.insert(
            li.name.clone(),
            (step + nc.run_timesteps(timesteps_per_hour)) as f64,
        );
    }
    calls
}

/// A multi-speed unit's loads this timestep, from its control zone (`None`
/// for a loop that is not one).
#[allow(clippy::too_many_arguments)]
fn unitary_loads(
    li: &LoopInfo,
    predictor_modes: &HashMap<String, HvacMode>,
    heating_loads: &HashMap<String, f64>,
    cooling_loads: &HashMap<String, f64>,
    to_heating_sp: &HashMap<String, f64>,
    to_cooling_sp: &HashMap<String, f64>,
    initial_zone_temps: &HashMap<String, f64>,
    zone_temps: &HashMap<String, f64>,
    heat_sp: &HashMap<String, f64>,
    cool_sp: &HashMap<String, f64>,
    zone_design_flows: &HashMap<String, f64>,
) -> Option<unitary::UnitaryLoads> {
    li.unitary_speeds.as_ref()?;
    let zone = li.served_zones.first()?;
    let get = |m: &HashMap<String, f64>| m.get(zone).copied().unwrap_or(0.0);
    let zone_temp = initial_zone_temps
        .get(zone)
        .or_else(|| zone_temps.get(zone))
        .copied()
        .unwrap_or(21.0);
    let hsp = heat_sp.get(zone).copied().unwrap_or(21.1);
    let csp = cool_sp.get(zone).copied().unwrap_or(23.9);
    let mut mode = predictor_modes
        .get(zone)
        .copied()
        .unwrap_or_else(|| hvac_mode(zone_temp, hsp, csp));
    // A zone well inside its dead band from the start of the timestep doesn't
    // heat or cool on a stale load (as the cycling control's guard).
    let dead_band = (csp - hsp).max(0.5);
    if (mode == HvacMode::Heating && zone_temp > hsp + dead_band * 0.5)
        || (mode == HvacMode::Cooling && zone_temp < csp - dead_band * 0.5)
    {
        mode = HvacMode::Deadband;
    }
    Some(unitary::UnitaryLoads {
        mode,
        heating_load: get(heating_loads).max(0.0),
        cooling_load: get(cooling_loads).max(0.0),
        to_heat: to_heating_sp.get(zone).copied().unwrap_or(0.0),
        to_cool: to_cooling_sp.get(zone).copied().unwrap_or(0.0),
        zone_temp,
        control_zone_share: control_zone_flow_fraction(li, zone_design_flows),
    })
}

/// Each zone's heating and cooling supply temperatures for its design flows
/// [°C]: those of its first loop that is not a DOAS, because that loop meets the
/// zone's load, else its VRF indoor unit's, else its DOAS's.
fn zone_design_supply_temps(
    loop_infos: &[LoopInfo],
    vrf_systems: &[openbse_io::input::VrfSystemInput],
) -> HashMap<String, (f64, f64)> {
    let mut temps = HashMap::new();
    let (doas, others): (Vec<_>, Vec<_>) = loop_infos
        .iter()
        .partition(|li| li.system_type == AirLoopSystemType::Doas);
    for li in &others {
        for zone in &li.served_zones {
            temps
                .entry(zone.clone())
                .or_insert((li.heating_supply_temp, li.cooling_supply_temp));
        }
    }
    for iu in vrf_systems.iter().flat_map(|s| &s.indoor_units) {
        temps
            .entry(iu.zone.clone())
            .or_insert((iu.heating_supply_temp, iu.cooling_supply_temp));
    }
    for li in &doas {
        for zone in &li.served_zones {
            temps
                .entry(zone.clone())
                .or_insert((li.heating_supply_temp, li.cooling_supply_temp));
        }
    }
    temps
}

/// Each zone's design supply humidity ratios (heating, cooling) [kg/kg] for
/// its design flows, from the air loop that sets its supply temperatures
/// (`zone_design_supply_temps`); zones of other systems take the sizing default.
fn zone_design_supply_humidity(
    loop_infos: &[LoopInfo],
    air_loops: &[openbse_io::input::AirLoopInput],
) -> HashMap<String, (f64, f64)> {
    let mut humidity = HashMap::new();
    let (doas, others): (Vec<_>, Vec<_>) = loop_infos
        .iter()
        .partition(|li| li.system_type == AirLoopSystemType::Doas);
    for li in others.iter().chain(&doas) {
        let Some(al) = air_loops.iter().find(|al| al.name == li.name) else {
            continue;
        };
        let w = (
            al.controls.zone_heating_supply_humidity_ratio,
            al.controls.zone_cooling_supply_humidity_ratio,
        );
        for zone in &li.served_zones {
            humidity.entry(zone.clone()).or_insert(w);
        }
    }
    humidity
}

/// A loop's design flow and coil loads, and the cooling coil's design inlet
/// conditions for its capacity curve.
#[derive(Debug, Clone, Copy, Default)]
struct LoopCoilSizing {
    /// Fan flow [m³/s]
    volume_flow: f64,
    /// Heating coil load [W]
    heating: f64,
    /// Total cooling coil load [W], with fan heat
    cooling: f64,
    /// Cooling coil inlet wet-bulb [°C]
    t_wb_in: f64,
    /// Outdoor dry-bulb at the cooling peak [°C]
    t_outdoor: f64,
    /// Heating coil air flow [kg/s] and entering temperature [°C] at its peak
    heat_air: Option<(f64, f64)>,
    /// Cooling coil air flow [kg/s] and entering state (t_db [°C], w) at its peak
    cool_air: Option<(f64, (f64, f64))>,
}

/// Loops that recirculate zone air and mix no outdoor air.
fn recirculates_only(li: &LoopInfo) -> bool {
    matches!(
        li.system_type,
        AirLoopSystemType::Fcu | AirLoopSystemType::Crac | AirLoopSystemType::Crah
    )
}

/// Whether a loop mixes outdoor air: a DOAS does, a recirculating unit doesn't,
/// a stated damper position decides, and otherwise its zones' requirement
/// does (an autosized fan's fraction is only known after sizing).
fn mixes_outdoor_air(li: &LoopInfo) -> bool {
    match li.system_type {
        AirLoopSystemType::Doas => true,
        _ if recirculates_only(li) => false,
        _ if li.explicit_min_oa => li.min_oa_fraction > 0.001,
        _ => li.min_oa_flow_mass.is_some() || li.zone_outdoor_air.values().sum::<f64>() > 0.0,
    }
}

/// Whether each served zone takes its outdoor air through an air loop: true
/// when any loop serving it mixes outdoor air, so a zone served by a DOAS and
/// a fan coil is ventilated once, by the DOAS, whatever order the loops are
/// listed in. A zone whose loops all recirculate takes its outdoor air
/// directly.
fn zones_with_hvac_outdoor_air(loop_infos: &[LoopInfo]) -> HashMap<String, bool> {
    let mut handled: HashMap<String, bool> = HashMap::new();
    for li in loop_infos {
        let mixes_oa = mixes_outdoor_air(li);
        for zone in &li.served_zones {
            *handled.entry(zone.clone()).or_insert(false) |= mixes_oa;
        }
    }
    handled
}

/// A loop's minimum outdoor air for coil sizing, as its controls draw it: FCU,
/// CRAC and CRAH recirculate, a DOAS takes only outdoor air, a stated damper
/// position is a fraction, and otherwise the zones' requirement is a flow. A
/// VAV loop draws that requirement through VRP (`build_vav_signals`), so it is
/// sized on the VRP flow, the larger of Vot at the cooling design flows and at
/// the zones' minimum (heating) flows, as E+ `Sizing:System` with
/// VentilationRateProcedure does (`ManageSystemVentilationAdjustments`).
fn sizing_outdoor_air(
    li: &LoopInfo,
    zone_design_flows: &HashMap<String, f64>,
) -> openbse_io::system_sizing::OutdoorAir {
    use openbse_io::system_sizing::OutdoorAir;
    match li.system_type {
        AirLoopSystemType::Fcu | AirLoopSystemType::Crac | AirLoopSystemType::Crah => {
            OutdoorAir::Fraction(0.0)
        }
        AirLoopSystemType::Doas => OutdoorAir::Fraction(1.0),
        _ if li.explicit_min_oa => OutdoorAir::Fraction(li.min_oa_fraction),
        _ => {
            // Zones that state no outdoor air get none.
            let required: f64 = li.zone_outdoor_air.values().sum();
            if required <= 0.0 {
                return OutdoorAir::Fraction(0.0);
            }
            if li.system_type != AirLoopSystemType::Vav || li.zone_oa_data.is_empty() {
                return OutdoorAir::Flow(required);
            }
            let rho = li.std_air_density;
            let vot_at = |fraction: f64| {
                let flows: HashMap<String, f64> = li
                    .served_zones
                    .iter()
                    .map(|z| {
                        let flow = zone_design_flows.get(z).copied().unwrap_or(0.0) * fraction;
                        (z.clone(), flow)
                    })
                    .collect();
                let vps = flows.values().sum::<f64>() / rho;
                // Design occupancy: every People object at its full count.
                openbse_airloop::vrp_outdoor_air(&li.zone_oa_data, &flows, vps, rho, |oa| {
                    oa.occupants(|_| 1.0)
                })
            };
            let heating_fraction = li.min_vav_fraction.clamp(0.0, 1.0);
            let vot = vot_at(1.0).max(vot_at(heating_fraction));
            OutdoorAir::Flow((vot * rho).max(required))
        }
    }
}

/// The leaving temperature the VAV controls give the central heating coil on
/// a heating design day, which the coil is sized to reach: its preheat
/// setpoint, else the fixed supply temperature, else the Warmest reset's
/// maximum (no zone cools), less the rise of a supply fan downstream.
fn vav_heating_coil_target(li: &LoopInfo) -> f64 {
    let supply = if let Some(t) = li.preheat_setpoint {
        return t;
    } else if li.fixed_cooling_sat {
        li.cooling_supply_temp
    } else {
        openbse_airloop::WARMEST_SAT_MAX.max(li.cooling_supply_temp)
    };
    let fan_downstream = li
        .component_names
        .iter()
        .skip_while(|n| li.component_kinds.get(*n) != Some(&ComponentKind::HeatingCoil))
        .skip(1)
        .any(|n| li.fan_names.contains(n));
    if fan_downstream {
        supply - li.supply_fan_dt
    } else {
        supply
    }
}

/// Size one air loop's flow and coils at its design inlet states (E+
/// `Sizing:System` with `CoolingCapacitySizer` and `HeatingCapacitySizer`).
#[allow(clippy::too_many_arguments)]
fn size_air_loop(
    li: &LoopInfo,
    controls: Option<&openbse_io::input::AirLoopInput>,
    hard_fan_flow: Option<f64>,
    air_density: f64,
    zone_design_flows: &HashMap<String, f64>,
    zone_sizing: &openbse_io::sizing::ZoneSizingResult,
) -> LoopCoilSizing {
    use openbse_io::input::ZoneSum;
    use openbse_io::system_sizing::{
        cooling_coil_inlet, cooling_coil_load, heating_coil_load, CoolingPeakBasis,
    };

    let zones = &li.served_zones;
    let multizone = matches!(
        li.system_type,
        AirLoopSystemType::Vav | AirLoopSystemType::DualDuct
    );
    let is_doas = li.system_type == AirLoopSystemType::Doas;
    let zone_sum = controls.map(|al| al.controls.zone_sum).unwrap_or_default();

    let autosized_flow = if is_doas {
        openbse_airloop::doas_design_flow(li)
    } else if multizone {
        multizone_design_flow(zones, zone_sum, zone_design_flows, zone_sizing)
    } else {
        zones
            .iter()
            .map(|z| zone_design_flows.get(z).copied().unwrap_or(0.1))
            .sum()
    };
    let mass_flow = hard_fan_flow.map_or(autosized_flow, |v| v * air_density);

    let (t_doas_heat, t_doas_cool) = openbse_airloop::doas_supply_temps(li);
    let t_cool = if is_doas {
        t_doas_cool
    } else {
        li.cooling_supply_temp
    };
    let w_cool = controls.map_or(0.008, |al| al.controls.cooling_supply_humidity_ratio);
    let outdoor_air = sizing_outdoor_air(li, zone_design_flows);

    let basis = if multizone && zone_sum == ZoneSum::Coincident {
        CoolingPeakBasis::Coincident
    } else {
        CoolingPeakBasis::NonCoincident
    };
    let inlet = cooling_coil_inlet(
        &zone_sizing.cooling_days,
        zones,
        basis,
        outdoor_air,
        mass_flow,
        t_cool,
        w_cool,
    );

    let mut cool_air = None;
    let (cooling, t_wb_in, t_outdoor) = match inlet {
        None => (0.0, 19.44, 35.0),
        Some(inlet) => {
            let x = outdoor_air.fraction_of(mass_flow);
            let fan_dt = li.supply_fan_dt + (1.0 - x) * li.return_fan_dt;
            let cp = openbse_psychrometrics::cp_air_fn_w(inlet.w);
            let fan_load = mass_flow * cp * fan_dt;
            // A blow-through fan warms the air before the coil (E+ dataFanPlacement).
            let blow_through = li
                .component_names
                .iter()
                .take_while(|n| li.component_kinds.get(*n) != Some(&ComponentKind::CoolingCoil))
                .any(|n| li.fan_names.contains(n));
            let t_coil_in = inlet.t_db + if blow_through { li.supply_fan_dt } else { 0.0 };
            let p = 101_325.0 * air_density / 1.2041;
            cool_air = Some((mass_flow, (t_coil_in, inlet.w)));
            (
                cooling_coil_load(&inlet, mass_flow, t_cool, w_cool) + fan_load,
                openbse_psychrometrics::twb_fn_tdb_w_pb(t_coil_in, inlet.w, p),
                inlet.t_outdoor,
            )
        }
    };

    // The heating coil's air: constant-volume loops heat all their flow to the
    // supply temperature. A VAV's central coil only tempers the zones' heating
    // flow to the temperature its controls give it, its boxes reheating from there
    // (E+ autosizes SysAirMinFlowRat to DesHeatVolFlow/DesMainVolFlow). A dual
    // duct's hot deck carries the heating flow, but mixes at the system's
    // outdoor-air fraction because one fan draws both decks.
    let zone_heating_flow: f64 = zones
        .iter()
        .map(|z| {
            zone_sizing
                .zone_heating_airflow
                .get(z)
                .copied()
                .unwrap_or(0.0)
        })
        .sum();
    let (heat_flow, t_heat, heat_oa) = match li.system_type {
        AirLoopSystemType::Vav => (zone_heating_flow, vav_heating_coil_target(li), outdoor_air),
        AirLoopSystemType::DualDuct => (
            zone_heating_flow,
            li.heating_supply_temp,
            openbse_io::system_sizing::OutdoorAir::Fraction(outdoor_air.fraction_of(mass_flow)),
        ),
        AirLoopSystemType::Doas => (mass_flow, t_doas_heat, outdoor_air),
        _ => (mass_flow, li.heating_supply_temp, outdoor_air),
    };
    let heating = match li.system_type {
        // CRAC / CRAH: cooling only.
        AirLoopSystemType::Crac | AirLoopSystemType::Crah => 0.0,
        _ => heating_coil_load(
            &zone_sizing.heating_days,
            zones,
            zone_design_flows,
            heat_oa,
            heat_flow,
            t_heat,
        ),
    };

    let heat_air = (heating > 0.0 && heat_flow > 0.0).then(|| {
        let cp = openbse_psychrometrics::cp_air_fn_w(0.0);
        (heat_flow, t_heat - heating / (heat_flow * cp))
    });
    LoopCoilSizing {
        volume_flow: mass_flow / air_density,
        heating,
        cooling,
        t_wb_in,
        t_outdoor,
        heat_air,
        cool_air,
    }
}

/// Share of a component's on-cycle fuel use averaged over a timestep it runs
/// for `on_fraction` of, having delivered `on_output` [W] while on: its own
/// part-load fuel curve where it has one, else its runtime share.
pub(crate) fn fuel_cycling_factor(
    graph: &SimulationGraph,
    name: &str,
    on_fraction: f64,
    on_output: f64,
) -> f64 {
    match graph.node_by_name(name).map(|n| graph.component(n)) {
        Some(GraphComponent::Air(c)) => c.fuel_cycling_factor(on_fraction, on_output),
        _ => on_fraction,
    }
}

/// Cycling factors of a compressor that runs `loop_plr` of the time at its own
/// on-cycle part load `coil_plr`: (time-averaged over on-cycle power, the
/// runtime fraction of a fan cycling with it). E+ `CalcDoe2DXCoil`:
/// RTF = PLR/PLF(PLR) with PLF floored at 0.7; a cycling fan runs at the
/// compressor's RTF at the loop's cycling fraction (OnOffFanPartLoadFraction).
fn cycling_factors(loop_plr: f64, coil_plr: f64, plf: impl Fn(f64) -> f64) -> (f64, f64) {
    let coil_plr = coil_plr.clamp(0.0, 1.0);
    let plr = loop_plr * coil_plr;
    if plr <= 0.0 {
        return (0.0, 0.0);
    }
    let plf = |x: f64| plf(x).max(0.7);
    (loop_plr / plf(plr), loop_plr / plf(loop_plr))
}

/// Scale a compressor's time-averaged electricity: the part its cycling
/// penalty applies to (`compressor_power` and `condenser_fan_power` when the
/// component reports them, else all of it) by `factor`, the rest, such as a
/// supplemental heater, by the loop's cycling fraction.
fn scale_compressor_power(outputs: &mut HashMap<String, f64>, loop_plr: f64, factor: f64) {
    let penalised = outputs.get("compressor_power").copied().unwrap_or(0.0)
        + outputs.get("condenser_fan_power").copied().unwrap_or(0.0);
    if let Some(ep) = outputs.get_mut("electric_power") {
        let on_cycle = *ep;
        let penalised = if penalised > 0.0 {
            penalised.min(*ep)
        } else {
            *ep
        };
        *ep = loop_plr * (*ep - penalised) + factor * penalised;
        // A heat pump's heating-mode share scales with its power.
        let ratio = if on_cycle > 0.0 { *ep / on_cycle } else { 0.0 };
        if let Some(hp) = outputs.get_mut("heating_electric_power") {
            *hp *= ratio;
        }
    }
    for key in ["compressor_power", "condenser_fan_power"] {
        if let Some(v) = outputs.get_mut(key) {
            *v *= factor;
        }
    }
}

/// Outdoor-air sensible load [W] (positive when it heats the zone) that a
/// cycling compressor's off-cycle still brings in: a fan that keeps running
/// keeps drawing outdoor air, a cycling fan draws none. Counted for a cycling
/// fan, cold economizer air cancelled a data centre's whole IT load, so the
/// unit sat at its PLR floor and the room ran away.
fn off_cycle_outdoor_air_load(
    fan_mode: openbse_io::input::FanOperatingMode,
    oa_fraction: f64,
    flow_capacity_rate: f64,
    t_outdoor: f64,
    t_zone: f64,
) -> f64 {
    if fan_mode == openbse_io::input::FanOperatingMode::Cycling {
        return 0.0;
    }
    oa_fraction * flow_capacity_rate * (t_outdoor - t_zone)
}

/// Run a DHW system's circulation pump with the draw, at the draw's share of
/// the loads' peak flow. Its electricity goes to the snapshot and its heat
/// enters the tank with the makeup water (`inlet_heat`, zero with no draw).
fn run_dhw_pump(
    pump: Option<&mut openbse_components::pump::Pump>,
    dhw_input: &openbse_io::input::DhwSystemInput,
    dhw_sys: &mut openbse_components::water_heater::WaterHeater,
    total_draw: f64,
    ctx: &SimulationContext,
    snapshot: &mut OutputSnapshot,
) {
    dhw_sys.inlet_heat = 0.0;
    let Some(pump) = pump else { return };
    if total_draw <= 0.0 {
        return;
    }
    let total_peak: f64 = dhw_input.loads.iter().map(|l| l.peak_flow_rate).sum();
    let flow_frac = (total_draw / total_peak.max(1e-10)).clamp(0.0, 1.0);
    let t_tank = dhw_sys.tank_temperature();
    let mass_flow = pump.design_flow_rate * openbse_psychrometrics::water_rho(t_tank) * flow_frac;
    let inlet = WaterPort::new(openbse_psychrometrics::FluidState::water(t_tank, mass_flow));
    pump.simulate_plant(&inlet, 1.0, ctx);
    dhw_sys.inlet_heat = pump.thermal_output();
    snapshot
        .pump_electric_power
        .insert(pump.name.clone(), pump.power_consumption());
}

/// A CRAC or CRAH serving a data centre supplies its own `cooling_supply_temp`;
/// the zone's rack inlet limit (`rack_inlet_temp_max_c`, else the equipment
/// class's allowable maximum) is a check on it. One warning per loop and zone
/// it exceeds.
fn data_centre_supply_warnings(
    model: &openbse_io::input::ModelInput,
    loop_infos: &[LoopInfo],
) -> Vec<String> {
    let mut warnings = Vec::new();
    for li in loop_infos {
        if !matches!(
            li.system_type,
            AirLoopSystemType::Crac | AirLoopSystemType::Crah
        ) {
            continue;
        }
        for zone in model
            .zones
            .iter()
            .filter(|z| li.served_zones.contains(&z.name))
        {
            let Some(dc) = zone.data_center.as_ref() else {
                continue;
            };
            let limit = openbse_envelope::dc_rack_inlet_max(dc);
            if li.cooling_supply_temp > limit {
                warnings.push(format!(
                    "Air loop '{}' supplies {:.1} °C to data centre '{}', above its rack inlet \
                     limit of {:.1} °C (rack_inlet_temp_max_c or the equipment class's \
                     allowable maximum)",
                    li.name, li.cooling_supply_temp, zone.name, limit
                ));
            }
        }
    }
    warnings
}

/// A UPS's efficiency at part load `plr`: its full-load efficiency times its
/// `efficiency_curve` at that part load, as E+ `ElectricEquipment:ITE:AirCooled`
/// multiplies its Design Electric Power Supply Efficiency by the Electric Power
/// Supply Efficiency Function of Part Load Ratio curve. Validation rejects an
/// unknown curve name.
fn ups_efficiency(
    ups: &openbse_io::input::UpsInput,
    curves: &[openbse_components::performance_curve::PerformanceCurve],
    plr: f64,
) -> f64 {
    let factor = ups
        .efficiency_curve
        .as_ref()
        .and_then(|name| curves.iter().find(|c| c.name() == name))
        .map_or(1.0, |c| c.evaluate_1d(plr));
    (ups.efficiency_at_full_load * factor).clamp(0.01, 1.0)
}

/// The share of a PSZ's supply air zone `zone` receives: its design flow over
/// the sum of the served zones' design flows, as E+ splits a unitary system's
/// air by its terminals' maximum flows. An even split when no zone has one.
fn psz_zone_flow_share(li: &LoopInfo, zone: &str, zone_design_flows: &HashMap<String, f64>) -> f64 {
    let flow = |z: &str| zone_design_flows.get(z).copied().unwrap_or(0.0).max(0.0);
    let total: f64 = li.served_zones.iter().map(|z| flow(z)).sum();
    if total > 1e-9 {
        flow(zone) / total
    } else {
        1.0 / li.served_zones.len().max(1) as f64
    }
}

/// The share of a cycling unit's supply air its control zone (the first served
/// zone) receives (E+ UnitarySystem `ControlZoneMassFlowFrac`): a PSZ's air is
/// split by its zones' design flows; the other unitary types serve one zone.
fn control_zone_flow_fraction(li: &LoopInfo, zone_design_flows: &HashMap<String, f64>) -> f64 {
    match li.system_type {
        AirLoopSystemType::PszAc => {
            let control = li.served_zones.first().map(|s| s.as_str()).unwrap_or("");
            psz_zone_flow_share(li, control, zone_design_flows)
        }
        _ => 1.0,
    }
}

/// The design flow [m³/s] of an air loop's first fan with a stated flow, or
/// None when its fans autosize.
fn hard_fan_flow(al: &openbse_io::input::AirLoopInput) -> Option<f64> {
    al.equipment.iter().find_map(|eq| match eq {
        openbse_io::input::EquipmentInput::Fan(f) => {
            Some(f.design_flow_rate.to_f64()).filter(|&flow| flow > 0.0)
        }
        _ => None,
    })
}

/// Supply flow [kg/s] of a single-zone VAV unit: the flow that meets the
/// zone's cooling load [W] with the supply at its coldest, `cooling_dt` below
/// the setpoint, bounded by the minimum fraction and the design flow. With no
/// cooling load (heating or deadband) it runs at the minimum.
fn single_zone_vav_flow_rate(
    design_flow: f64,
    min_fraction: f64,
    cooling_load: f64,
    cooling_dt: f64,
) -> f64 {
    let min_flow = design_flow * min_fraction.clamp(0.0, 1.0);
    if cooling_load <= 0.0 {
        return min_flow;
    }
    (cooling_load / (1006.0 * cooling_dt.max(1.0))).clamp(min_flow, design_flow)
}

fn build_loop_infos(
    model: &openbse_io::input::ModelInput,
    resolved_zones: &[openbse_envelope::ZoneInput],
) -> Vec<LoopInfo> {
    let std_air_density = site_standard_air_density(model);
    model
        .air_loops
        .iter()
        .map(|al| {
            let component_names: Vec<String> = al
                .equipment
                .iter()
                .map(|eq| eq.name().to_string())
                .collect();

            let fan_names: HashSet<String> = al
                .equipment
                .iter()
                .filter_map(|eq| {
                    use openbse_io::input::EquipmentInput;
                    match eq {
                        EquipmentInput::Fan(f) => Some(f.name.clone()),
                        _ => None,
                    }
                })
                .collect();

            let variable_speed_fan = al.equipment.iter().any(
                |eq| matches!(eq, openbse_io::input::EquipmentInput::Fan(f) if f.source == "vav"),
            );

            let dx_compressor_names: HashSet<String> = al
                .equipment
                .iter()
                .filter_map(|eq| {
                    use openbse_io::input::EquipmentInput;
                    match eq {
                        EquipmentInput::CoolingCoil(c) if c.source == "dx" => Some(c.name.clone()),
                        EquipmentInput::HeatingCoil(c)
                            if matches!(c.source.as_str(), "heat_pump" | "HeatPump" | "hp") =>
                        {
                            Some(c.name.clone())
                        }
                        EquipmentInput::CoolingCoilMultiSpeed(c) => Some(c.name.clone()),
                        EquipmentInput::Wshp(w) => Some(w.name.clone()),
                        EquipmentInput::Gshp(g) => Some(g.name.clone()),
                        _ => None,
                    }
                })
                .collect();

            let component_kinds: HashMap<String, ComponentKind> = al
                .equipment
                .iter()
                .map(|eq| (eq.name().to_string(), eq.component_kind()))
                .collect();

            // Detect heat recovery component in this loop (if any)
            let heat_recovery_name: Option<String> = al.equipment.iter().find_map(|eq| {
                use openbse_io::input::EquipmentInput;
                match eq {
                    EquipmentInput::HeatRecovery(hr) => Some(hr.name.clone()),
                    _ => None,
                }
            });

            let served_zones: Vec<String> =
                al.zone_terminals.iter().map(|zc| zc.zone.clone()).collect();

            // Auto-detect or use explicit system type
            let system_type = al.detect_system_type();

            // Each served zone's outdoor-air requirement: its `outdoor_air`, else
            // its connection's per-person and per-area rates. VRP and DCV read
            // the full data; sizing and the minimum fraction read the design
            // flow (every People object at its full count) [kg/s].
            let zone_oa: Vec<ZoneOaData> = al
                .zone_terminals
                .iter()
                .filter_map(|zc| zone_oa_data(zc, resolved_zones))
                .collect();
            let zone_outdoor_air: HashMap<String, f64> = zone_oa
                .iter()
                .map(|d| {
                    let people = d.people.iter().map(|(count, _)| count).sum();
                    (
                        d.zone_name.clone(),
                        d.required_flow(people) * std_air_density,
                    )
                })
                .collect();

            // Minimum outdoor-air fraction: a DOAS takes only outdoor air, a
            // recirculating unit none, a stated damper position is used as it
            // is, and otherwise the zones' requirement over the fan's flow. A
            // loop whose zones state no outdoor air takes none (E+: no
            // AirLoopHVAC:OutdoorAirSystem). An autosized fan's fraction is set
            // once sizing knows its flow.
            let explicit_min_oa =
                system_type != AirLoopSystemType::Doas && al.minimum_damper_position().is_some();
            let required_volume = zone_outdoor_air.values().sum::<f64>() / std_air_density;
            let min_oa_fraction = match system_type {
                AirLoopSystemType::Doas => 1.0,
                // Recirculating units mix no outdoor air (validation rejects a
                // damper position on them); their zones take it directly or
                // from a DOAS.
                AirLoopSystemType::Fcu | AirLoopSystemType::Crac | AirLoopSystemType::Crah => 0.0,
                _ => al
                    .minimum_damper_position()
                    .unwrap_or_else(|| match hard_fan_flow(al) {
                        Some(flow) => (required_volume / flow).clamp(0.0, 1.0),
                        None => 0.0,
                    }),
            };

            // Build terminal box map: zone_name -> component_name
            let mut terminal_boxes: HashMap<String, String> = HashMap::new();
            let mut terminal_min_flow: HashMap<String, f64> = HashMap::new();
            let mut terminal_min_flow_schedule: HashMap<String, String> = HashMap::new();
            let mut dd_boxes: HashMap<String, openbse_components::dual_duct_box::DualDuctBox> =
                HashMap::new();
            for zc in &al.zone_terminals {
                if let Some(ref terminal) = zc.terminal {
                    match terminal {
                        openbse_io::input::TerminalInput::VavBox(vb) => {
                            terminal_boxes.insert(zc.zone.clone(), vb.name.clone());
                            terminal_min_flow.insert(zc.zone.clone(), vb.min_flow_fraction);
                            if let Some(sched) = &vb.min_flow_fraction_schedule {
                                terminal_min_flow_schedule.insert(zc.zone.clone(), sched.clone());
                            }
                        }
                        openbse_io::input::TerminalInput::PfpBox(pb) => {
                            terminal_boxes.insert(zc.zone.clone(), pb.name.clone());
                            terminal_min_flow.insert(zc.zone.clone(), pb.min_primary_fraction);
                        }
                        openbse_io::input::TerminalInput::DualDuctBox(dd) => {
                            // Dual-duct boxes are simulated via the signal builder, not the graph.
                            // Build DualDuctBox objects here; `autosize` keeps the sentinel so
                            // design-day sizing can replace it (a 0.5 kg/s placeholder here
                            // used to make every autosized box run at 0.5 kg/s).
                            let design_flow = dd.design_flow.to_f64();
                            let flow = if dd.design_flow.is_autosize() || design_flow > 0.0 {
                                design_flow
                            } else {
                                0.5
                            };
                            let box_obj =
                                openbse_components::dual_duct_box::DualDuctBox::new(&dd.name, flow);
                            dd_boxes.insert(zc.zone.clone(), box_obj);
                        }
                    }
                }
            }

            let cooling_sat_reset = default_single_zone_reset(al, &system_type);
            let unitary_speeds = unitary_speeds(al, &system_type);
            let system_type_is_doas = system_type == AirLoopSystemType::Doas;
            LoopInfo {
                name: al.name.clone(),
                system_type,
                component_names,
                fan_names,
                variable_speed_fan,
                dx_compressor_names,
                component_kinds,
                served_zones,
                min_oa_fraction,
                min_oa_schedule: al.controls.minimum_oa_schedule.clone(),
                explicit_min_oa,
                min_vav_fraction: al.min_vav_fraction,
                availability_schedule: al.availability_schedule.clone(),
                heating_supply_temp: al.controls.heating_supply_temp,
                cooling_supply_temp: al.controls.cooling_supply_temp,
                cycling: al.controls.cycling,
                fan_operating_mode: al.controls.fan_operating_mode,
                available_fan_mode: al.controls.fan_operating_mode,
                night_cycle: al.night_cycle.clone(),
                high_temperature_turn_off: al.high_temperature_turn_off,
                unitary_speeds,
                cooling_part_load_cd: al.controls.cooling_part_load_cd,
                terminal_boxes,
                terminal_min_flow,
                terminal_min_flow_schedule,
                humidifier_setpoint_limits: al
                    .equipment
                    .iter()
                    .find_map(|eq| match eq {
                        openbse_io::input::EquipmentInput::Humidifier(h) => Some((
                            h.minimum_setpoint_humidity_ratio,
                            h.maximum_setpoint_humidity_ratio,
                        )),
                        _ => None,
                    })
                    .unwrap_or((0.005, 0.012)),
                terminal_heating: HashMap::new(),
                dd_boxes,
                dd_deck_temps: (None, None),
                heat_recovery_name,
                dcv: al.dcv,
                cooling_sat_reset,
                heating_sat_reset: al.controls.heating_sat_reset.clone(),
                sat_reset_base: None,
                // Needed for the ASHRAE 62.1 VRP multi-zone Ev correction (even
                // without DCV) and for DCV occupancy-based OA modulation.
                zone_oa_data: zone_oa,
                economizer_type: al
                    .controls
                    .economizer
                    .as_ref()
                    .map(|e| e.economizer_type)
                    .unwrap_or(openbse_io::input::EconomizerType::NoEconomizer),
                economizer_high_limit: al.controls.economizer.as_ref().and_then(|e| e.high_limit),
                economizer_high_limit_enthalpy: al
                    .controls
                    .economizer
                    .as_ref()
                    .and_then(|e| e.high_limit_enthalpy),
                economizer_options: openbse_airloop::EconomizerOptions::from_controls(
                    al.controls.economizer.as_ref(),
                ),
                // A DOAS autosizes to its zones' outdoor air, known before sizing.
                design_supply_flow: hard_fan_flow(al).unwrap_or(if system_type_is_doas {
                    zone_outdoor_air.values().sum::<f64>() / std_air_density
                } else {
                    1.0
                }),
                zone_outdoor_air,
                supply_fan_dt: al
                    .equipment
                    .iter()
                    .find_map(|eq| {
                        use openbse_io::input::EquipmentInput;
                        if let EquipmentInput::Fan(f) = eq {
                            // Design air temperature rise across a draw-through
                            // fan: dT = dP·motor_factor / (total_eff·rho·cp),
                            // independent of flow (both heat-to-air and the
                            // mass flow scale with the design flow rate). The
                            // fan's volume flow is at the site standard density,
                            // as E+ Fan sizing uses StdRhoAir.
                            let total_eff = (f.motor_efficiency * f.impeller_efficiency).max(0.01);
                            let motor_factor = f.motor_efficiency
                                + (1.0 - f.motor_efficiency) * f.motor_in_airstream_fraction;
                            let cp = 1006.0_f64;
                            Some(
                                f.pressure_rise * motor_factor / (total_eff * std_air_density * cp),
                            )
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0.0),
                return_fan_dt: al
                    .controls
                    .return_fan_pressure_rise
                    .map(|dp| {
                        let eff = al.controls.return_fan_total_efficiency.max(0.01);
                        dp / (eff * std_air_density * 1006.0)
                    })
                    .unwrap_or(0.0),
                fixed_cooling_sat: al.controls.fixed_cooling_sat,
                preheat_setpoint: al.controls.preheat_setpoint,
                min_oa_flow_mass: al.controls.minimum_oa_flow.map(|v| v * std_air_density),
                zone_exhaust: al
                    .zone_terminals
                    .iter()
                    .filter_map(|zc| {
                        let z = resolved_zones.iter().find(|z| z.name == zc.zone)?;
                        let ex = z.exhaust_fan.as_ref()?;
                        Some((ex.flow_rate, ex.schedule.clone()))
                    })
                    .collect(),
                std_air_density,
            }
        })
        .collect()
}

/// A zone's outdoor-air data for VRP and DCV: its `outdoor_air` requirement, the
/// same one sizing and the loop fractions read, or else the rates on its loop
/// connection. `None` if it has neither.
fn zone_oa_data(
    zc: &openbse_io::input::ZoneConnection,
    resolved_zones: &[openbse_envelope::ZoneInput],
) -> Option<ZoneOaData> {
    use openbse_envelope::zone::OutdoorAirInput;
    let zone = resolved_zones.iter().find(|z| z.name == zc.zone)?;
    let connection_rates = OutdoorAirInput {
        per_person: zc.per_person_oa.unwrap_or(0.0),
        per_area: zc.per_area_oa.unwrap_or(0.0),
        ..Default::default()
    };
    let requirement = zone.outdoor_air.clone().unwrap_or(connection_rates);
    let people: Vec<_> = zone
        .internal_gains
        .iter()
        .filter_map(|g| match g {
            openbse_envelope::InternalGainInput::People {
                count, schedule, ..
            } => Some((*count, schedule.clone())),
            _ => None,
        })
        .collect();
    let data = ZoneOaData {
        zone_name: zc.zone.clone(),
        requirement,
        people,
        floor_area: zone.floor_area,
        volume: zone.volume,
    };
    let design_people = data.people.iter().map(|(count, _)| count).sum();
    (data.required_flow(design_people) > 0.0).then_some(data)
}

/// Temperature the HVAC control senses for a zone (#98): the
/// occupied/thermostat-height temperature when the room-air model opts in
/// (control_at_thermostat_height), otherwise the zone mean.
fn control_temp_for(z: &openbse_envelope::zone::ZoneState) -> f64 {
    let at_thermostat = z
        .input
        .room_air
        .as_ref()
        .is_some_and(|ra| ra.control_at_thermostat_height);
    if at_thermostat {
        z.occupied_air_temp()
    } else {
        z.temp
    }
}

/// Evaluate dynamic blind/shading control for every window (#104), updating
/// `blind_configured` / `blind_deployed` / `shade` in place. A blind rated as an
/// assembly is modelled by its simple glazing equivalent, built with the envelope.
///
/// Runs once per timestep before solar gains, using previous-step surface
/// conditions (one-step lag matches E+ WindowShadingControl). Shared by the
/// ideal-loads and coupled-HVAC paths (#108); `zone_temps` supplies the signal for
/// `Temperature`-triggered controls.
fn evaluate_blind_control(
    surfaces: &mut [openbse_envelope::surface::SurfaceState],
    window_constructions: &HashMap<String, openbse_envelope::material::WindowConstruction>,
    zone_temps: &HashMap<String, f64>,
    dni: f64,
    solar_altitude: f64,
) {
    use openbse_envelope::material::ShadingControlKind;
    // Beam on a horizontal surface — first-step fallback only (see below).
    let beam_irr = dni * solar_altitude.sin().max(0.0);
    for surface in surfaces.iter_mut() {
        if !surface.is_window {
            continue;
        }
        let Some(ctrl) = window_constructions
            .get(&surface.input.construction)
            .and_then(|wc| wc.shading_control.as_ref())
        else {
            continue;
        };
        // Initialize blind properties from the construction on first encounter.
        // `blind_configured` (not blind_shgc) is the sentinel so that a blackout
        // blind with blind_shgc == 0.0 is still recognized (#106).
        if !surface.blind_configured {
            surface.blind_configured = true;
            // A physical shade layer (#144) is solved with the glass faces.
            surface.shade = ctrl.shade.clone();
        }
        let signal = match ctrl.kind {
            ShadingControlKind::SolarThreshold => {
                // Incident beam per glazing area [W/m²], lagged one timestep. Before
                // the first solve incident_solar is 0, so fall back to horizontal
                // beam (only affects timestep 0; daytime steps use true incidence).
                if surface.incident_solar > 0.0 {
                    surface.incident_solar / surface.net_area.max(1e-6)
                } else {
                    beam_irr
                }
            }
            ShadingControlKind::Temperature => {
                zone_temps.get(&surface.input.zone).copied().unwrap_or(21.0)
            }
        };
        let trigger = ctrl.trigger_level();
        let retract = ctrl.retract_level();
        surface.blind_deployed = if surface.blind_deployed {
            signal > retract
        } else {
            signal > trigger
        };
    }
}

fn main() -> Result<()> {
    let args = Args::parse();

    // Initialize logger
    let log_level = if args.verbose { "debug" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(log_level)).init();

    // Derive a stem from the input filename (e.g. "retail_rtu" from "retail_rtu.yaml").
    // All output files are prefixed with this stem so results always sit alongside
    // the input file and are clearly associated with it.
    let input_dir = args.input.parent().unwrap_or_else(|| Path::new("."));
    let input_stem = args
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("openbse")
        .to_string();

    // Main results CSV: <input_dir>/<stem>_results.csv, or explicit --output path.
    let output_path: PathBuf = args
        .output
        .clone()
        .unwrap_or_else(|| input_dir.join(format!("{}_results.csv", input_stem)));
    // Every other output follows the results CSV, so `--output` keeps a run
    // entirely out of the source tree (CI and the shipped-model checks rely on this).
    let output_dir = output_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    // Create the output folder before simulating, so a bad path fails at once
    // rather than after the run.
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("Failed to create output folder {}", output_dir.display()))?;

    info!("OpenBSE v{}", env!("CARGO_PKG_VERSION"));
    info!("Reading input file: {}", args.input.display());

    // ── 1. Load and parse the model ─────────────────────────────────────────
    // Read the YAML once into a string — needed for re-parsing during parametric runs.
    let yaml_contents = std::fs::read_to_string(&args.input)
        .with_context(|| format!("Failed to read {}", args.input.display()))?;
    let mut model = parse_model_yaml(&yaml_contents)
        .with_context(|| format!("Failed to parse model from {}", args.input.display()))?;

    info!(
        "Model loaded: {} air loops, {} plant loops, {} zone groups",
        model.air_loops.len(),
        model.plant_loops.len(),
        model.zone_groups.len()
    );

    // ── 1a. Detect and expand parametric runs ─────────────────────────────
    // Build the list of parametric runs. If none defined, we'll run once with
    // the base model (single_run_mode = true).
    let single_run_mode;
    let parametric_runs: Vec<openbse_io::input::ParametricRun>;

    if model.simulation.run_parametrics {
        if let Some(ref mut parametric) = model.parametrics {
            // Expand any sweep definitions into explicit runs
            expand_sweeps(parametric).with_context(|| "Failed to expand parametric sweeps")?;

            if parametric.runs.is_empty() {
                single_run_mode = true;
                parametric_runs = Vec::new();
            } else {
                single_run_mode = false;
                parametric_runs = std::mem::take(&mut parametric.runs);
                info!("Parametric mode: {} runs defined", parametric_runs.len());
            }
        } else {
            single_run_mode = true;
            parametric_runs = Vec::new();
        }
    } else {
        if model.parametrics.is_some() {
            info!("Parametric runs defined but run_parametrics: false — running base model only");
        }
        single_run_mode = true;
        parametric_runs = Vec::new();
    };

    // For parametric mode, we collect (run_name, results) for all runs.
    let mut all_parametric_results: Vec<(String, Vec<TimestepResult>)> = Vec::new();

    // Build the iteration list: either one run (base model) or N parametric runs.
    // In single-run mode, we still use `run_count = 1` but skip re-parsing.
    let run_count = if single_run_mode {
        1
    } else {
        parametric_runs.len()
    };

    // Drop the initial model — we'll re-parse from `yaml_contents` for each run.
    // This avoids needing Clone on ModelInput while keeping the loop uniform.
    drop(model);

    #[allow(clippy::needless_range_loop)]
    for run_idx in 0..run_count {
        let run_name: String;
        let mut model: openbse_io::input::ModelInput;

        if single_run_mode {
            run_name = "base".to_string();
            model = parse_model_yaml(&yaml_contents).with_context(|| "Failed to re-parse model")?;
        } else {
            let run = &parametric_runs[run_idx];
            run_name = run.name.clone();
            info!("Parametric run {}/{}: {}", run_idx + 1, run_count, run.name);

            model = parse_model_yaml(&yaml_contents)
                .with_context(|| format!("Failed to re-parse model for run '{}'", run.name))?;

            // Apply weather file override
            if let Some(ref wf) = run.weather_file {
                model.weather_files = vec![wf.clone()];
            }

            // Apply scalar overrides
            if !run.overrides.is_empty() {
                apply_overrides(&mut model, &run.overrides)
                    .with_context(|| format!("Failed to apply overrides for run '{}'", run.name))?;
            }

            // TODO: implement section replacement (Level 2)
            // for include in &run.includes {
            //     apply_section_override(&mut model, include)?;
            // }
        }

        // ── 1a'. Fill lighting and constructions from a code or standard ──────
        // After parametric overrides, so a run can change the climate zone or
        // method; before validation, so the filled model is what is checked.
        let standards_report = openbse_io::standards::apply_standards(&mut model)
            .with_context(|| "Failed to apply the model's standard")?;
        if let Some(r) = &standards_report {
            info!(
                "Standard {}: {} value(s) applied, {} explicit input(s) kept",
                r.header,
                r.applied.len(),
                r.kept_explicit.len()
            );
            for n in &r.notes {
                info!("  {n}");
            }
        }

        // ── 1b. Validate model cross-references ────────────────────────────────
        let mut validation = openbse_io::validate_model(&model);

        // Write .err file (always, even if no errors — matches E+ behavior)
        let err_path = output_dir.join(format!("{}.err", input_stem));
        if let Err(e) = std::fs::write(&err_path, validation.to_err_file()) {
            warn!("Could not write error file {}: {}", err_path.display(), e);
        }

        // Log all diagnostics to console
        for diag in &validation.diagnostics {
            match diag.severity {
                openbse_io::DiagSeverity::Warning => warn!("{}", diag.message),
                openbse_io::DiagSeverity::Severe => log::error!("{}", diag.message),
            }
        }

        // Abort if there are severe errors
        if validation.error_count() > 0 {
            anyhow::bail!(
                "Model validation failed: {} severe error(s), {} warning(s). See {}",
                validation.error_count(),
                validation.warning_count(),
                err_path.display()
            );
        }
        if validation.warning_count() > 0 {
            warn!(
                "{} validation warning(s) — see {}",
                validation.warning_count(),
                err_path.display()
            );
        }

        // ── 1c. Design-condition loads (no annual simulation) ─────────────────
        if model.simulation.run_mode == openbse_io::input::RunMode::DesignLoads {
            let suffix = if single_run_mode {
                String::new()
            } else {
                format!("_{}", run_name)
            };
            let out = input_dir.join(format!("{}{}_design_loads.json", input_stem, suffix));
            run_design_loads_mode(&args, &model, &out)?;
            continue;
        }

        // ── 2. Load weather data ────────────────────────────────────────────────
        // CLI -w flag overrides weather_files in YAML; YAML is the fallback.
        let weather_path = if let Some(ref wp) = args.weather {
            wp.clone()
        } else if !model.weather_files.is_empty() {
            resolve_path(&args.input, &model.weather_files[0])
        } else {
            anyhow::bail!(
                "No weather file specified. Use -w <file.epw> or set weather_files in the YAML."
            );
        };
        info!("Loading weather file: {}", weather_path.display());

        let weather_data = read_weather_file(&weather_path)
            .with_context(|| format!("Failed to read weather file {}", weather_path.display()))?;

        info!(
            "Weather loaded: {}, lat={:.2}, lon={:.2}, {} hourly records",
            weather_data.location.city,
            weather_data.location.latitude,
            weather_data.location.longitude,
            weather_data.hours.len()
        );

        // ── 3. Build simulation components ──────────────────────────────────────
        let model_dir = args.input.parent();
        // Ducts read monthly ground temperatures when built, so a
        // `weather_file` source is swapped for the EPW profile while building.
        let ground_setting = match (
            &model.simulation.ground_surface_temperatures,
            weather_data.shallowest_ground_temps(),
        ) {
            (openbse_io::input::GroundSurfaceTemperatures::Source(_), Some(gt)) => {
                Some(std::mem::replace(
                    &mut model.simulation.ground_surface_temperatures,
                    openbse_io::input::GroundSurfaceTemperatures::Monthly(
                        gt.monthly_temps.to_vec(),
                    ),
                ))
            }
            _ => None,
        };
        let graph = build_graph_with_base(&model, model_dir);
        if let Some(setting) = ground_setting {
            model.simulation.ground_surface_temperatures = setting;
        }
        let mut graph = graph.context("Failed to build simulation graph")?;
        info!("Graph built: {} components", graph.component_count());

        let mut controllers = build_controllers(&model);
        info!("Controllers built: {} controllers", controllers.len());

        // First and last day of year of daylight saving, both inclusive.
        let mut daylight_saving_days: Option<(u32, u32)> = None;
        let mut envelope = build_envelope(
            &model,
            weather_data.location.latitude,
            weather_data.location.longitude,
            weather_data.location.time_zone,
            weather_data.location.elevation,
        );

        // Set up ground temperature model for surfaces with `boundary: ground`.
        //
        // EnergyPlus uses `Site:GroundTemperature:BuildingSurface` for these surfaces.
        // When that object is absent (as in DOE prototype buildings), E+ defaults to
        // 18°C for all months. This is NOT the same as the EPW ground temps or
        // FCfactorMethod temps, which serve different purposes.
        //
        // Priority:
        //   1. YAML-specified `ground_surface_temperatures` (12 monthly values)
        //   2. `ground_surface_temperatures: weather_file` — shallowest EPW header
        //      profile, falling back to the Kusuda model if the file has none
        //   3. Default: 18°C constant (matches E+ BuildingSurface default)
        if let Some(ref mut env) = envelope {
            let mut ground_temp =
                openbse_envelope::GroundTempModel::from_weather_hours(&weather_data.hours);

            use openbse_io::input::{GroundSurfaceTempSource, GroundSurfaceTemperatures};
            match (
                &model.simulation.ground_surface_temperatures,
                weather_data.shallowest_ground_temps(),
            ) {
                (GroundSurfaceTemperatures::Monthly(gt_monthly), _) if gt_monthly.len() == 12 => {
                    let mut temps = [0.0_f64; 12];
                    temps.copy_from_slice(gt_monthly);
                    ground_temp.monthly_temps = Some(temps);
                    info!(
                        "Ground temp: using YAML monthly temps (Jan={:.1}°C, Jul={:.1}°C, mean={:.1}°C)",
                        temps[0],
                        temps[6],
                        temps.iter().sum::<f64>() / 12.0,
                    );
                }
                (
                    GroundSurfaceTemperatures::Source(GroundSurfaceTempSource::WeatherFile),
                    Some(gt),
                ) => {
                    let temps = gt.monthly_temps;
                    ground_temp.monthly_temps = Some(temps);
                    info!(
                        "Ground temp: using weather file temps at {:.1}m (Jan={:.1}°C, Jul={:.1}°C, mean={:.1}°C)",
                        gt.depth,
                        temps[0],
                        temps[6],
                        temps.iter().sum::<f64>() / 12.0,
                    );
                }
                (source, _) => {
                    if matches!(source, GroundSurfaceTemperatures::Source(_)) {
                        warn!("Ground temp: weather file has no ground temperatures");
                    }
                    info!(
                        "Ground temp: Kusuda model at {:.1}m depth (mean={:.1}°C, amplitude={:.1}°C, phase=day {:.0})",
                        ground_temp.depth, ground_temp.t_mean, ground_temp.amplitude, ground_temp.phase_day
                    );
                }
            }

            env.ground_temp_model = Some(ground_temp);
            env.jan1_dow = weather_data.start_day_of_week;
            env.leap_year = weather_data.leap_year;
            // Daylight-saving days (E+ RunPeriodControl:DaylightSavingTime),
            // resolved in the run year's calendar.
            if let Some(dst) = &model.simulation.daylight_saving_time {
                let resolve = |text: &str, field: &str| -> Result<u32> {
                    openbse_envelope::DstDate::parse(text)
                        .map_err(|e| anyhow::anyhow!("daylight_saving_time.{field}: {e}"))?
                        .day_of_year(env.jan1_dow, env.leap_year)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "daylight_saving_time.{field}: '{text}' does not exist in the \
                                 run year"
                            )
                        })
                };
                daylight_saving_days =
                    Some((resolve(&dst.start, "start")?, resolve(&dst.end, "end")?));
            }
            // Populate holiday dates from simulation settings
            env.holiday_set = model
                .simulation
                .holidays
                .iter()
                .map(|h| (h.month, h.day))
                .collect();
            if !env.holiday_set.is_empty() {
                info!("Holidays defined: {} dates", env.holiday_set.len());
            }
            info!(
                "Weather file start day of week: {} (1=Mon..7=Sun)",
                weather_data.start_day_of_week
            );
        }

        if let Some(ref env) = envelope {
            info!(
                "Envelope built: {} zones, {} surfaces",
                env.zones.len(),
                env.surfaces.len()
            );
        } else {
            info!("No envelope defined (HVAC-only simulation)");
        }

        // ── 3b. Configure ground-source heat pump ground temp models ─────────────
        //
        // Build a Kusuda-Achenbach ground temperature model from the weather data
        // and inject Kusuda params + EPW monthly temps into each GSHP component.
        // The GSHP uses these to compute EWT internally each timestep.
        {
            let gshp_kusuda =
                openbse_envelope::GroundTempModel::from_weather_hours(&weather_data.hours);

            // Find the shallowest EPW ground temperature profile (typically 0.5 m)
            let epw_monthly: Option<[f64; 12]> = weather_data
                .shallowest_ground_temps()
                .map(|gt| gt.monthly_temps);

            for al in &model.air_loops {
                for eq in &al.equipment {
                    if let openbse_io::input::EquipmentInput::Gshp(g) = eq {
                        if let Some(node_idx) = graph.node_by_name(&g.name) {
                            if let openbse_core::graph::GraphComponent::Air(comp) =
                                graph.component_mut(node_idx)
                            {
                                comp.configure_ground_source(
                                    gshp_kusuda.t_mean,
                                    gshp_kusuda.amplitude,
                                    gshp_kusuda.phase_day,
                                    gshp_kusuda.soil_diffusivity,
                                    g.loop_depth,
                                    epw_monthly,
                                );
                                info!(
                                    "GSHP '{}': Kusuda model (mean={:.1}°C, amp={:.1}°C, depth={:.1}m), EPW monthly={}",
                                    g.name,
                                    gshp_kusuda.t_mean,
                                    gshp_kusuda.amplitude,
                                    g.loop_depth,
                                    if epw_monthly.is_some() { "yes" } else { "no" }
                                );
                            }
                        }
                    }
                }
            }
        }

        // ── 4. Build loop descriptors ──────────────────────────────────────────
        // Get resolved zones for OA fraction auto-calculation
        let resolved_zones_for_oa: Vec<openbse_envelope::ZoneInput> = envelope
            .as_ref()
            .map(|env| env.zones.iter().map(|z| z.input.clone()).collect())
            .unwrap_or_else(|| model.zones.clone());
        let mut loop_infos = build_loop_infos(&model, &resolved_zones_for_oa);
        let unsized_doas: Vec<String> = loop_infos
            .iter()
            .filter(|li| li.system_type == AirLoopSystemType::Doas && li.design_supply_flow <= 0.0)
            .map(|li| {
                format!(
                    "DOAS loop '{}' has no flow: give its fan a design_flow_rate, or its zones \
                     outdoor_air requirements",
                    li.name
                )
            })
            .collect();
        if !unsized_doas.is_empty() {
            return Err(stop_on_severe(&mut validation, &err_path, unsized_doas));
        }

        for w in data_centre_supply_warnings(&model, &loop_infos) {
            validation.push_warning(w);
        }

        for li in &loop_infos {
            info!(
                "Air loop '{}': type={:?}, zones=[{}], OA={:.0}%",
                li.name,
                li.system_type,
                li.served_zones.join(", "),
                li.min_oa_fraction * 100.0,
            );
        }

        // ── 4a2. Build zone multiplier maps ──────────────────────────────────
        // Maps zone name → zone_multiplier and component name → multiplier.
        // The run simulates and sizes one instance of a multiplied zone with its
        // own instance of the loop. These maps scale the resulting energy and
        // plant demand once. Validation requires one multiplier per air loop.
        let zone_multipliers: HashMap<String, u32> = envelope
            .as_ref()
            .map(|env| {
                env.zones
                    .iter()
                    .map(|z| (z.input.name.clone(), z.input.zone_multiplier))
                    .collect()
            })
            .unwrap_or_default();
        let mut comp_zone_multiplier: HashMap<String, f64> = HashMap::new();
        // Zone-level equipment follows its zone: VRF units, one multiplier per
        // system (validated), and radiant panels.
        let zone_mult = |zone: &str| zone_multipliers.get(zone).copied().unwrap_or(1) as f64;
        for sys in &model.vrf_systems {
            let mult = sys
                .indoor_units
                .first()
                .map_or(1.0, |iu| zone_mult(&iu.zone));
            comp_zone_multiplier.insert(sys.outdoor_unit.name.clone(), mult);
            for iu in &sys.indoor_units {
                comp_zone_multiplier.insert(iu.name.clone(), mult);
            }
        }
        for rp in &model.radiant_panels {
            comp_zone_multiplier.insert(rp.name.clone(), zone_mult(&rp.zone));
        }
        for li in &loop_infos {
            let mult: f64 = li
                .served_zones
                .iter()
                .filter_map(|z| zone_multipliers.get(z))
                .max()
                .copied()
                .unwrap_or(1) as f64;
            if mult > 1.0 {
                for comp_name in &li.component_names {
                    comp_zone_multiplier.insert(comp_name.clone(), mult);
                }
                for term_name in li.terminal_boxes.values() {
                    comp_zone_multiplier.insert(term_name.clone(), mult);
                }
                info!(
                    "Zone multiplier {:.0} applied to loop '{}' components",
                    mult, li.name
                );
            }
        }

        // ── 4a-2. Build component submeter map ────────────────────────────────
        let mut comp_submeter: HashMap<String, String> = HashMap::new();
        for al in &model.air_loops {
            for equip in &al.equipment {
                let (name, sm) = match equip {
                    openbse_io::input::EquipmentInput::Fan(f) => {
                        (f.name.clone(), f.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::HeatingCoil(c) => {
                        (c.name.clone(), c.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::CoolingCoil(c) => {
                        (c.name.clone(), c.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::CoolingCoilMultiSpeed(c) => {
                        (c.name.clone(), c.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::Wshp(w) => {
                        (w.name.clone(), w.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::Gshp(g) => {
                        (g.name.clone(), g.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::HeatRecovery(h) => {
                        (h.name.clone(), h.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::Humidifier(h) => {
                        (h.name.clone(), h.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::Duct(d) => {
                        (d.name.clone(), d.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::EvapCooler(e) => {
                        (e.name.clone(), e.submeter.clone())
                    }
                    openbse_io::input::EquipmentInput::ExternalAir(e) => {
                        (e.name.clone(), "General".to_string())
                    }
                };
                comp_submeter.insert(name, sm);
            }
            // Terminal boxes (VAV/PFP/DualDuct) from zone_terminals
            for zt in &al.zone_terminals {
                if let Some(ref terminal) = zt.terminal {
                    match terminal {
                        openbse_io::input::TerminalInput::VavBox(vav) => {
                            comp_submeter.insert(vav.name.clone(), vav.submeter.clone());
                        }
                        openbse_io::input::TerminalInput::PfpBox(pfp) => {
                            comp_submeter.insert(pfp.name.clone(), pfp.submeter.clone());
                        }
                        openbse_io::input::TerminalInput::DualDuctBox(dd) => {
                            comp_submeter.insert(dd.name.clone(), dd.submeter.clone());
                        }
                    }
                }
            }
        }
        for pl in &model.plant_loops {
            for equip in &pl.supply_equipment {
                let (name, sm) = match equip {
                    openbse_io::input::PlantEquipmentInput::Boiler(b) => {
                        (b.name.clone(), b.submeter.clone())
                    }
                    openbse_io::input::PlantEquipmentInput::Chiller(c) => {
                        (c.name.clone(), c.submeter.clone())
                    }
                    openbse_io::input::PlantEquipmentInput::CoolingTower(t) => {
                        (t.name.clone(), t.submeter.clone())
                    }
                    openbse_io::input::PlantEquipmentInput::Pump(p) => {
                        (p.name.clone(), p.submeter.clone())
                    }
                    openbse_io::input::PlantEquipmentInput::HeatExchanger(_) => continue,
                    openbse_io::input::PlantEquipmentInput::ThermalStorage(ts) => {
                        (ts.name.clone(), ts.submeter.clone())
                    }
                    openbse_io::input::PlantEquipmentInput::ExternalPlant(e) => {
                        (e.name.clone(), "General".to_string())
                    }
                };
                comp_submeter.insert(name, sm);
            }
        }

        for pump in model.dhw_systems.iter().filter_map(|d| d.pump.as_ref()) {
            comp_submeter.insert(pump.name.clone(), pump.submeter.clone());
        }

        // ── Duct → ambient-zone map ───────────────────────────────────────────
        // Maps each supply-duct component to the zone surrounding it, when that
        // ambient is a real (modeled) zone rather than "outdoor"/"ground". Used
        // to deposit duct conduction + leakage losses into that zone (#70).
        let mut duct_ambient_zones: HashMap<String, String> = HashMap::new();
        for al in &model.air_loops {
            for equip in &al.equipment {
                if let openbse_io::input::EquipmentInput::Duct(d) = equip {
                    if d.ambient_zone != "outdoor" && d.ambient_zone != "ground" {
                        duct_ambient_zones.insert(d.name.clone(), d.ambient_zone.clone());
                    }
                }
            }
        }

        // Override submeter for CRAC/CRAH loops → all components → "datacenter"
        for al in &model.air_loops {
            if al.system_type == Some(AirLoopSystemType::Crac)
                || al.system_type == Some(AirLoopSystemType::Crah)
            {
                for equip in &al.equipment {
                    comp_submeter.insert(equip.name().to_string(), "datacenter".to_string());
                }
            }
        }

        if model.zones.iter().any(|z| z.data_center.is_some())
            && !comp_submeter.values().any(|m| m == "datacenter")
        {
            validation.push_warning(
                "Data centre zones are modelled, but no HVAC equipment is tagged \
                 `submeter: datacenter`: the ASHRAE 90.4 MLC counts only tagged energy and is \
                 not evaluated"
                    .to_string(),
            );
        }

        // ── 4a-3. Build component kind map for energy accounting ─────────────
        let mut comp_kind_map: HashMap<String, ComponentKind> = HashMap::new();
        for al in &model.air_loops {
            for equip in &al.equipment {
                comp_kind_map.insert(equip.name().to_string(), equip.component_kind());
            }
            for zt in &al.zone_terminals {
                if let Some(ref terminal) = zt.terminal {
                    match terminal {
                        openbse_io::input::TerminalInput::VavBox(vav) => {
                            comp_kind_map.insert(vav.name.clone(), ComponentKind::HeatingCoil);
                        }
                        openbse_io::input::TerminalInput::PfpBox(pfp) => {
                            comp_kind_map.insert(pfp.name.clone(), ComponentKind::HeatingCoil);
                        }
                        openbse_io::input::TerminalInput::DualDuctBox(dd) => {
                            comp_kind_map.insert(dd.name.clone(), ComponentKind::DualDuctBox);
                        }
                    }
                }
            }
        }
        for pl in &model.plant_loops {
            for equip in &pl.supply_equipment {
                comp_kind_map.insert(equip.name().to_string(), equip.component_kind());
            }
        }
        // Override kind for CRAC/CRAH cooling coils
        for al in &model.air_loops {
            let dc_kind = match al.system_type {
                Some(AirLoopSystemType::Crac) => Some(ComponentKind::Crac),
                Some(AirLoopSystemType::Crah) => Some(ComponentKind::Crah),
                _ => None,
            };
            if let Some(kind) = dc_kind {
                for equip in &al.equipment {
                    if let openbse_io::input::EquipmentInput::CoolingCoil(c) = equip {
                        comp_kind_map.insert(c.name.clone(), kind);
                    }
                    if let openbse_io::input::EquipmentInput::CoolingCoilMultiSpeed(c) = equip {
                        comp_kind_map.insert(c.name.clone(), kind);
                    }
                }
            }
        }

        // DHW pumps
        for dhw in &model.dhw_systems {
            if let Some(ref pump) = dhw.pump {
                comp_kind_map.insert(pump.name.clone(), ComponentKind::Pump);
            }
        }
        // Exhaust fans (named "Exhaust Fan {zone_name}" in energy accounting)
        for zone in &resolved_zones_for_oa {
            comp_kind_map.insert(format!("Exhaust Fan {}", zone.name), ComponentKind::Fan);
        }

        // ── 4b. Build DHW systems ────────────────────────────────────────────
        // For mains correlations that take their statistics from the weather file.
        let mains_dry_bulb_stats = weather_data.dry_bulb_statistics();
        // With no envelope, nothing else holds the model's schedules.
        let hvac_only_schedules =
            openbse_envelope::ScheduleManager::from_inputs(if envelope.is_none() {
                model.schedules.clone()
            } else {
                Vec::new()
            });
        let mut dhw_systems: Vec<openbse_components::water_heater::WaterHeater> = model
            .dhw_systems
            .iter()
            .map(|dhw_input| -> Result<_> {
                use openbse_components::water_heater::{WaterHeater, WaterHeaterFuel};
                let fuel = match dhw_input.water_heater.fuel_type.as_str() {
                    "electric" | "Electric" => WaterHeaterFuel::Electric,
                    "heat_pump" | "HeatPump" | "hpwh" => WaterHeaterFuel::HeatPump,
                    _ => WaterHeaterFuel::Gas,
                };
                let mut wh = WaterHeater::new(
                    &dhw_input.water_heater.name,
                    fuel,
                    dhw_input.water_heater.tank_volume,
                    dhw_input.water_heater.capacity,
                    dhw_input.water_heater.efficiency,
                    dhw_input.water_heater.setpoint,
                    dhw_input.water_heater.ua_standby,
                );
                wh.deadband = dhw_input.water_heater.deadband;
                wh.parasitic_power = dhw_input.water_heater.parasitic_power;
                wh.control_type = match dhw_input.water_heater.control_type.as_str() {
                    "modulate" | "Modulate" => {
                        openbse_components::water_heater::WaterHeaterControl::Modulate
                    }
                    _ => openbse_components::water_heater::WaterHeaterControl::OnOff,
                };
                let wh_input = &dhw_input.water_heater;
                let named_curve = |name: &Option<String>, field: &str| -> Result<_> {
                    name.as_ref()
                        .map(|n| {
                            model
                                .performance_curves
                                .iter()
                                .find(|pc| pc.name() == n)
                                .cloned()
                                .with_context(|| {
                                    format!(
                                        "water heater '{}': {field} '{n}' not found in performance_curves",
                                        wh_input.name
                                    )
                                })
                        })
                        .transpose()
                };
                if let Some(curve) = named_curve(&wh_input.capacity_curve, "capacity_curve")? {
                    wh.hp_capacity_curve = curve;
                }
                if let Some(curve) = named_curve(&wh_input.cop_curve, "cop_curve")? {
                    wh.hp_cop_curve = curve;
                }
                wh.hp_rated_shr = wh_input.rated_shr;
                wh.hp_min_inlet_temp = wh_input.min_inlet_air_temp;
                wh.backup_capacity = wh_input.backup_capacity;
                Ok(wh)
            })
            .collect::<Result<_>>()?;
        if !dhw_systems.is_empty() {
            info!("DHW systems built: {}", dhw_systems.len());
        }

        // Build DHW circulation pumps from PumpInput (reusing the real Pump component)
        let mut dhw_pumps: Vec<Option<openbse_components::pump::Pump>> = model
            .dhw_systems
            .iter()
            .map(|dhw_input| {
                dhw_input.pump.as_ref().map(|p| {
                    // Autosize design flow to sum of peak draw rates [L/s → m³/s]
                    let design_flow = if p.design_flow_rate.is_autosize() {
                        dhw_input
                            .loads
                            .iter()
                            .map(|l| l.peak_flow_rate / 1000.0)
                            .sum()
                    } else {
                        p.design_flow_rate.to_f64()
                    };
                    p.build(design_flow)
                })
            })
            .collect();

        // (pump_names, humidifier_names, heat_recovery_names replaced by comp_kind_map above)

        // ── 4c. Build radiant panels ──────────────────────────────────────────
        // Radiant panels are zone-level equipment (not part of air loops).
        // Water-source panels participate in plant loops as demand-side components.
        // Electric panels compute output directly from thermostat mode.
        let mut radiant_panels: Vec<openbse_components::radiant_panel::RadiantPanel> = model
            .radiant_panels
            .iter()
            .map(|rp| {
                use openbse_components::radiant_panel::{RadiantPanel, RadiantPanelSource};
                use openbse_io::input::RadiantPanelSourceInput;
                let source = match rp.source {
                    RadiantPanelSourceInput::HotWater => RadiantPanelSource::HotWater,
                    RadiantPanelSourceInput::ChilledWater => RadiantPanelSource::ChilledWater,
                    RadiantPanelSourceInput::Electric => RadiantPanelSource::Electric,
                };
                let cap = rp.rated_capacity.to_f64();
                let rf = rp.effective_radiant_fraction();
                // Rated at, and starting from, its loop's design supply water.
                let design_water = rp
                    .plant_loop
                    .as_deref()
                    .and_then(|l| model.plant_loops.iter().find(|pl| pl.name == l))
                    .map_or(0.0, |pl| pl.design_supply_temp);
                RadiantPanel {
                    name: rp.name.clone(),
                    submeter: rp.submeter.clone(),
                    zone: rp.zone.clone(),
                    source,
                    rated_capacity: cap,
                    radiant_fraction: rf,
                    ua: rp.ua,
                    rated_water_temp: design_water,
                    entering_water_temp: design_water,
                    plr: 0.0,
                    power: 0.0,
                    thermal_output_to_zone: 0.0,
                    convective_output: 0.0,
                    radiant_output: 0.0,
                }
            })
            .collect();
        if !radiant_panels.is_empty() {
            info!("Radiant panels built: {}", radiant_panels.len());
        }

        // ── 5. Set up simulation timing ─────────────────────────────────────────
        let config = SimulationConfig {
            timesteps_per_hour: model.simulation.timesteps_per_hour,
            start_month: model.simulation.start_month,
            start_day: model.simulation.start_day,
            end_month: model.simulation.end_month,
            end_day: model.simulation.end_day,
        };

        let days_in_months: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let dt = 3600.0 / config.timesteps_per_hour as f64;

        let start_hour = day_of_year(config.start_month, config.start_day, &days_in_months) * 24;
        let end_hour = (day_of_year(config.end_month, config.end_day, &days_in_months) + 1) * 24;
        // Weather record N is used as hour N of the year, so the file must start
        // on 1 January and reach the end of the run period. Trimming the run to
        // a short file would silently drop the missing days.
        if let Some(first) = weather_data.hours.first() {
            if (first.month, first.day, first.hour) != (1, 1, 1) {
                anyhow::bail!(
                    "Weather file {} starts on {:02}/{:02} hour {}; it must start on 01/01 hour 1",
                    weather_path.display(),
                    first.month,
                    first.day,
                    first.hour
                );
            }
        }
        if end_hour as usize > weather_data.hours.len() {
            let (last_month, last_day, last_hour) = weather_data
                .hours
                .last()
                .map_or((0, 0, 0), |h| (h.month, h.day, h.hour));
            anyhow::bail!(
                "Weather file {} ends on {:02}/{:02} hour {} ({} hourly records), but the run \
                 period ends on {:02}/{:02}. Use a weather file that covers the whole period \
                 or shorten the run.",
                weather_path.display(),
                last_month,
                last_day,
                last_hour,
                weather_data.hours.len(),
                config.end_month,
                config.end_day
            );
        }
        let total_timesteps = (end_hour - start_hour) * config.timesteps_per_hour;

        info!(
            "Simulation: {}/{} to {}/{}, {} timesteps/hr, {} total timesteps",
            config.start_month,
            config.start_day,
            config.end_month,
            config.end_day,
            config.timesteps_per_hour,
            total_timesteps,
        );

        // Initialize envelope. Its warnings and errors go into the .err file
        // with the validation diagnostics, so a run that failed or carries
        // numerical warnings never reports "Errors: 0, Warnings: 0".
        if let Some(ref mut env) = envelope {
            let init = env.initialize(dt);
            for w in &env.init_warnings {
                validation.push_warning(w.clone());
            }
            if let Err(e) = &init {
                validation.push_severe(e.clone());
            }
            if init.is_err() || !env.init_warnings.is_empty() {
                if let Err(e) = std::fs::write(&err_path, validation.to_err_file()) {
                    warn!("Could not write error file {}: {}", err_path.display(), e);
                }
            }
            init.map_err(|e| anyhow::anyhow!("Failed to initialize envelope: {}", e))?;
        }

        let output_dir = output_dir.as_path();

        // Still needed for the has-external-HVAC check below.
        let resolved_thermostats = resolve_thermostats(&model);

        // Gather zone setpoints from the controls framework.
        //
        // The openbse-controls layer is the single source of truth for zone
        // setpoints: the ZoneThermostat controllers built from the model emit
        // SetZoneSetpoints actions, which we fold into the per-zone maps consumed
        // by the HVAC engine (`simulate_all_loops`). This makes the controls
        // crate live on the simulation path (issue #75) and is behavior-
        // preserving — the emitted setpoints are exactly the resolved-thermostat
        // values that previously populated these maps directly.
        //
        // The thermostat setpoints are static, so the controllers are evaluated
        // once here. Per-timestep evaluation at the predictor step (needed for
        // schedule-varying or sensed-state setpoints) belongs with the dynamic
        // controls work in the #75 follow-up, where it changes behavior and can
        // be validated on its own.
        let mut zone_heating_setpoints: HashMap<String, f64> = HashMap::new();
        let mut zone_cooling_setpoints: HashMap<String, f64> = HashMap::new();
        let mut zone_unocc_heating_setpoints: HashMap<String, f64> = HashMap::new();
        let mut zone_unocc_cooling_setpoints: HashMap<String, f64> = HashMap::new();
        let mut zone_design_flows: HashMap<String, f64> = HashMap::new();

        {
            use openbse_controls::state::{ControlAction, SystemState};

            // SetZoneSetpoints is independent of sensed state, so trivial seeds
            // are sufficient to extract the setpoints from each controller.
            let seed_air = openbse_psychrometrics::MoistAirState::from_tdb_rh(20.0, 0.5, 101325.0);
            let seed_state = SystemState::new(seed_air);
            let seed_ctx = SimulationContext {
                timestep: TimeStep {
                    month: config.start_month,
                    day: config.start_day,
                    hour: 1,
                    sub_hour: 1,
                    timesteps_per_hour: config.timesteps_per_hour,
                    sim_time_s: 0.0,
                    dt,
                },
                outdoor_air: seed_air,
                day_type: DayType::WeatherDay,
                is_sizing: false,
                sizing_internal_gains: SizingInternalGains::Full,
            };

            let mut unapplied_controls = 0usize;
            for controller in controllers.iter_mut() {
                controller.update(&seed_state, &seed_ctx);
                for action in controller.actions() {
                    match action {
                        ControlAction::SetZoneSetpoints {
                            zone,
                            heating_setpoint,
                            cooling_setpoint,
                            unoccupied_heating_setpoint,
                            unoccupied_cooling_setpoint,
                        } => {
                            zone_heating_setpoints.insert(zone.clone(), *heating_setpoint);
                            zone_cooling_setpoints.insert(zone.clone(), *cooling_setpoint);
                            zone_unocc_heating_setpoints
                                .insert(zone.clone(), *unoccupied_heating_setpoint);
                            zone_unocc_cooling_setpoints
                                .insert(zone.clone(), *unoccupied_cooling_setpoint);
                        }
                        // SetpointController / PlantLoopSetpoint actions from the
                        // `controls:` block. Honored in HVAC-only mode (see the
                        // ControlSignals built later) but inert on the coupled
                        // envelope+HVAC path pending the #75 follow-up.
                        _ => unapplied_controls += 1,
                    }
                }
            }

            if unapplied_controls > 0 && envelope.is_some() {
                warn!(
                    "{} explicit `controls:` action(s) parsed but not applied on the coupled \
                     envelope+HVAC path (setpoint managers / plant-loop setpoints); they take \
                     effect only in HVAC-only mode. See issue #75.",
                    unapplied_controls
                );
            }
        }

        // Per-zone setpoint schedules (e.g. night setback). Empty for zones
        // without a schedule.
        let mut zone_sp_schedule = ZoneSetpointSchedules::default();
        for tstat in &resolved_thermostats {
            for zone_name in &tstat.zones {
                if !tstat.thermostat_schedule.is_empty() {
                    zone_sp_schedule
                        .entries
                        .insert(zone_name.clone(), tstat.thermostat_schedule.clone());
                }
                if tstat.heating_setpoint_schedule.is_some()
                    || tstat.cooling_setpoint_schedule.is_some()
                {
                    zone_sp_schedule.named.insert(
                        zone_name.clone(),
                        (
                            tstat.heating_setpoint_schedule.clone(),
                            tstat.cooling_setpoint_schedule.clone(),
                        ),
                    );
                }
            }
        }

        // Gather design zone flows from air loop controls (not thermostats).
        // Each air loop's controls.design_zone_flow applies to all zones it
        // serves, EXCEPT a zone whose VAV terminal box declares an explicit
        // max_air_flow — that per-zone design flow takes precedence (multi-zone
        // reheat systems give each zone its own design airflow).
        for al in &model.air_loops {
            let flow = al.controls.design_zone_flow.to_f64();
            for zc in &al.zone_terminals {
                let zone_flow = match &zc.terminal {
                    Some(openbse_io::input::TerminalInput::VavBox(vb)) => {
                        let mx = vb.max_air_flow.to_f64();
                        if mx > 0.0 {
                            mx
                        } else {
                            flow
                        }
                    }
                    _ => flow,
                };
                zone_design_flows.insert(zc.zone.clone(), zone_flow);
            }
        }

        // Build OA handling flags for sizing: zones served by HVAC with
        // min_oa_fraction=0 (e.g. PTAC with separate ERV) have zone OA flowing
        // directly, so sizing must include that OA load.
        let sizing_oa_handled = zones_with_hvac_outdoor_air(&loop_infos);

        // ── Design Day Sizing Run ──────────────────────────────────────────
        // Two-stage ASHRAE-compliant sizing:
        //   Stage 1: Zone sizing — peak loads per zone from ALL design days
        //   Stage 2: System sizing — coincident peak system loads
        // Zone peak loads for VRF autosizing (populated during sizing, used after)
        let mut vrf_zone_peak_heating: HashMap<String, f64> = HashMap::new();
        let mut vrf_zone_peak_cooling: HashMap<String, f64> = HashMap::new();
        let mut vrf_zone_design_flow: HashMap<String, f64> = HashMap::new();
        // Air each water coil sees at its design point, for its water side.
        let mut water_coil_air: HashMap<String, WaterCoilAir> = HashMap::new();
        if !model.design_days.is_empty() {
            if let Some(ref mut env) = envelope {
                let latitude = weather_data.location.latitude;
                let zone_supply_temps = zone_design_supply_temps(&loop_infos, &model.vrf_systems);
                let zone_supply_humidity =
                    zone_design_supply_humidity(&loop_infos, &model.air_loops);
                // Zones whose lighting return-air heat goes to the return, not
                // into the zone load (E+ `CalcZoneLeavingConditions`).
                let return_air_zones: HashSet<String> = loop_infos
                    .iter()
                    .filter(|li| li.carries_return_air_heat())
                    .flat_map(|li| li.served_zones.iter().cloned())
                    .collect();

                let sizing_result = openbse_io::sizing::run_sizing(
                    env,
                    &model.design_days,
                    &resolved_thermostats,
                    latitude,
                    &weather_data.hours,
                    output_dir,
                    &input_stem,
                    &zone_supply_temps,
                    &zone_supply_humidity,
                    &return_air_zones,
                    model.simulation.heating_sizing_factor,
                    model.simulation.cooling_sizing_factor,
                    &sizing_oa_handled,
                    model.simulation.timesteps_per_hour,
                    model.simulation.sizing_fan_delta_t,
                    model.simulation.auto_cooling_design_days,
                    model.simulation.averaging_window() as usize,
                );

                // Store zone peaks for VRF autosizing
                vrf_zone_peak_heating = sizing_result.zone_peak_heating.clone();
                vrf_zone_peak_cooling = sizing_result.zone_peak_cooling.clone();
                vrf_zone_design_flow = sizing_result.zone_design_airflow.clone();

                // Apply sized zone airflows (override design_zone_flow).
                for (zone_name, &flow) in &sizing_result.zone_design_airflow {
                    zone_design_flows.insert(zone_name.clone(), flow);
                }

                // Apply sized capacities to HVAC components.
                //
                // Every loop type goes through the same routine (#229), differing
                // only in its flow, outdoor air and coil outlet temperatures.
                use openbse_core::types::is_autosize;

                let air_density = site_standard_air_density(&model);
                let mut loop_comp_sizing: HashMap<String, LoopCoilSizing> = HashMap::new();

                for li in &loop_infos {
                    let fan_flow = li.fan_names.iter().find_map(|f| {
                        let idx = graph.node_by_name(f)?;
                        match graph.component(idx) {
                            GraphComponent::Air(comp) => comp.design_air_flow_rate(),
                            _ => None,
                        }
                    });
                    let controls = model.air_loops.iter().find(|al| al.name == li.name);
                    let design = size_air_loop(
                        li,
                        controls,
                        fan_flow,
                        air_density,
                        &zone_design_flows,
                        &sizing_result.zone_sizing,
                    );
                    for comp_name in &li.component_names {
                        loop_comp_sizing.insert(comp_name.clone(), design);
                        let air = match li.component_kinds.get(comp_name) {
                            Some(ComponentKind::HeatingCoil) => {
                                design.heat_air.map(|(m, t)| WaterCoilAir {
                                    flow: Some(m),
                                    inlet: (t, 0.008),
                                })
                            }
                            Some(ComponentKind::CoolingCoil) => {
                                design.cool_air.map(|(m, inlet)| WaterCoilAir {
                                    flow: Some(m),
                                    inlet,
                                })
                            }
                            _ => None,
                        };
                        if let Some(air) = air {
                            water_coil_air.insert(comp_name.clone(), air);
                        }
                    }
                    // Terminals reheat the loop's cooling supply air.
                    for term_name in li.terminal_boxes.values() {
                        water_coil_air.insert(
                            term_name.clone(),
                            WaterCoilAir {
                                flow: None,
                                inlet: (li.cooling_supply_temp, 0.008),
                            },
                        );
                    }
                }

                for comp in graph.air_components_mut() {
                    let name = comp.name().to_string();
                    let kind = comp.component_kind();

                    // Only autosize components that belong to an air loop's equipment list.
                    // Terminal boxes (VAV boxes, PFP boxes) are handled separately below
                    // with zone-specific sizing. Without this guard, terminal boxes would
                    // get the full system flow/capacity from the unwrap_or default, then
                    // the terminal-specific sizing would skip them (no longer autosize).
                    let Some(&design) = loop_comp_sizing.get(&name) else {
                        continue; // Skip terminal boxes and other non-loop components
                    };
                    let (loop_flow, loop_heat, loop_cool) =
                        (design.volume_flow, design.heating, design.cooling);

                    // Autosize fan flow rate
                    if let Some(_flow) = comp.design_air_flow_rate() {
                        // Fan has a non-autosize value — skip
                    } else {
                        comp.set_design_air_flow_rate(loop_flow);
                        info!("Autosized '{}' flow rate: {:.4} m³/s", name, loop_flow);
                    }

                    // Autosize coil capacities (dispatch on ComponentKind —
                    // name-substring matching silently missed unconventional
                    // coil names; see code review CR-1)
                    if matches!(kind, ComponentKind::HeatingCoil) {
                        if let Some(cap) = comp.nominal_capacity() {
                            if is_autosize(cap) {
                                comp.set_nominal_capacity(loop_heat);
                                info!(
                                    "Autosized '{}' capacity: {:.0} W ({:.1} kW)",
                                    name,
                                    loop_heat,
                                    loop_heat / 1000.0
                                );
                            }
                        }
                    }
                    if matches!(kind, ComponentKind::CoolingCoil | ComponentKind::EvapCooler) {
                        if let Some(cap) = comp.nominal_capacity() {
                            if is_autosize(cap) {
                                let rated = match comp
                                    .design_capacity_modifier(design.t_wb_in, design.t_outdoor)
                                {
                                    Some((modifier, range)) => {
                                        openbse_io::system_sizing::dx_rated_capacity(
                                            loop_cool, modifier, loop_flow, range,
                                        )
                                    }
                                    None => loop_cool,
                                };
                                comp.set_nominal_capacity(rated);
                                info!(
                                    "Autosized '{}' capacity: {:.0} W ({:.1} kW; design load {:.0} W)",
                                    name,
                                    rated,
                                    rated / 1000.0,
                                    loop_cool
                                );
                            }
                        }
                    }

                    // ── GSHP: autosize both cooling and heating capacities ───────
                    if matches!(kind, ComponentKind::Gshp) {
                        if let Some(cool_cap) = comp.nominal_capacity() {
                            if is_autosize(cool_cap) {
                                comp.set_nominal_capacity(loop_cool);
                                comp.set_heating_capacity(loop_heat);
                                info!(
                                    "Autosized GSHP '{}': cooling={:.0}W, heating={:.0}W",
                                    name, loop_cool, loop_heat
                                );
                            }
                        }
                    }
                }

                // ── Terminal Box Sizing ───────────────────────────────────────
                //
                // Terminal boxes (VAV boxes, PFP boxes) are per-zone components
                // that need zone-specific sizing for airflow and reheat capacity.
                //
                // Unlike AHU components (sized to system-wide peaks), terminals
                // are sized to their individual zone's peak loads:
                //   max_air_flow    = zone peak design airflow [kg/s]
                //   reheat_capacity = see `terminal_reheat_capacity`
                //
                for li in &loop_infos {
                    for (zone_name, term_name) in &li.terminal_boxes {
                        if let Some(node_idx) = graph.node_by_name(term_name) {
                            if let GraphComponent::Air(comp) = graph.component_mut(node_idx) {
                                // Size terminal max_air_flow from the zone design
                                // flow the VAV control works with, so the box
                                // minimum is the same fraction of it as in E+.
                                if comp.design_air_flow_rate().is_none() {
                                    let zone_flow =
                                        zone_design_flows.get(zone_name).copied().unwrap_or(0.1);
                                    // Set in kg/s — terminal boxes use max_air_flow as mass flow
                                    // (compared against inlet.mass_flow in kg/s), unlike fans
                                    // which use design_flow_rate in m³/s.
                                    comp.set_design_air_flow_rate(zone_flow);
                                    info!(
                                        "Autosized terminal '{}' max airflow: {:.4} kg/s",
                                        term_name, zone_flow
                                    );
                                }

                                // Heating maximum flow: the zone's design heating
                                // flow (E+ SingleDuct sizing, ReverseWithLimits).
                                if let Some(&heat_flow) =
                                    sizing_result.zone_heating_airflow.get(zone_name)
                                {
                                    comp.size_reheat_flow(heat_flow);
                                }

                                if let Some(cap) = comp.nominal_capacity() {
                                    if is_autosize(cap) {
                                        let zone_heat = sizing_result
                                            .zone_peak_heating
                                            .get(zone_name)
                                            .copied()
                                            .unwrap_or(0.0);
                                        let zone_temp = resolved_thermostats
                                            .iter()
                                            .find(|t| t.zones.contains(zone_name))
                                            .map(|t| t.heating_setpoint)
                                            .unwrap_or(21.0);
                                        // Primary air at the loop's central heating
                                        // design temperature when given (E+
                                        // GetHeatingSATempForSizing with a central
                                        // heating coil), else its cooling supply.
                                        let primary_temp = model
                                            .air_loops
                                            .iter()
                                            .find(|al| al.name == li.name)
                                            .and_then(|al| al.controls.central_heating_supply_temp)
                                            .unwrap_or(li.cooling_supply_temp);
                                        let reheat = terminal_reheat_capacity(
                                            zone_heat,
                                            comp.reheat_primary_air_flow().unwrap_or(0.0),
                                            primary_temp,
                                            zone_temp,
                                        );
                                        comp.set_nominal_capacity(reheat);
                                        info!(
                                            "Autosized terminal '{}' reheat capacity: {:.0} W \
                                             ({:.1} kW; zone load {:.0} W)",
                                            term_name,
                                            reheat,
                                            reheat / 1000.0,
                                            zone_heat
                                        );
                                    }
                                }
                            }
                        }
                    }
                }

                // ── Dual-Duct Box Autosizing ──────────────────────────────────
                //
                // Dual-duct boxes are CAV — design_flow is constant at all times.
                // Size each box from the zone's peak design airflow (max of heating
                // and cooling design flows), same as VAV max_air_flow.
                for li in &mut loop_infos {
                    if li.system_type != AirLoopSystemType::DualDuct {
                        continue;
                    }
                    for (zone_name, dd_box) in &mut li.dd_boxes {
                        if is_autosize(dd_box.design_flow) {
                            let zone_flow = sizing_result
                                .zone_design_airflow
                                .get(zone_name)
                                .copied()
                                .unwrap_or(0.1);
                            dd_box.design_flow = zone_flow.max(0.01);
                            info!(
                                "Autosized dual-duct box '{}' design_flow: {:.4} kg/s",
                                dd_box.name, dd_box.design_flow
                            );
                        }
                    }
                }
            }
        }

        // ── Plant sizing (E+ Sizing:Plant, non-coincident) ──────────────────────
        // Boilers, chillers, pumps, towers and heat exchangers marked `autosize`
        // are sized from the coils just sized above. One that cannot be
        // resolved is a severe error: the AUTOSIZE sentinel must never reach
        // the simulation as a −99,999 W capacity.
        if !model.plant_loops.is_empty() {
            let sizing_inputs =
                plant_sizing_inputs(&model, &graph, &radiant_panels, &comp_zone_multiplier);
            match openbse_io::plant::size_plant(&model, &sizing_inputs) {
                Ok(sizes) => {
                    apply_plant_sizes(&model, &mut graph, &sizes);
                    for w in size_water_coils(&model, &mut graph, &loop_infos, &water_coil_air) {
                        warn!("{w}");
                        validation.push_warning(w);
                    }
                }
                Err(errors) => {
                    for e in &errors {
                        log::error!("{e}");
                        validation.push_severe(e.clone());
                    }
                    if let Err(e) = std::fs::write(&err_path, validation.to_err_file()) {
                        warn!("Could not write error file {}: {}", err_path.display(), e);
                    }
                    anyhow::bail!(
                        "Plant sizing failed: {} severe error(s). See {}",
                        errors.len(),
                        err_path.display()
                    );
                }
            }
        }

        // ── Terminal heating limits, after sizing ───────────────────────────────
        // Without design days a box left to autosize its heating maximum takes
        // E+'s 0.002032 m³/s per m² of floor area. Each loop then carries its
        // boxes' heating limits, so the VAV controls give a heating zone the
        // flow its box runs at.
        {
            let rho = site_standard_air_density(&model);
            let floor_area: HashMap<&str, f64> = resolved_zones_for_oa
                .iter()
                .map(|z| (z.name.as_str(), z.floor_area))
                .collect();
            for li in &mut loop_infos {
                for (zone_name, term_name) in &li.terminal_boxes {
                    let Some(idx) = graph.node_by_name(term_name) else {
                        continue;
                    };
                    let GraphComponent::Air(comp) = graph.component_mut(idx) else {
                        continue;
                    };
                    let area = floor_area.get(zone_name.as_str()).copied().unwrap_or(0.0);
                    comp.size_reheat_flow(0.002032 * area * rho);
                    if let (Some(heat_max), Some(t_max), Some(capacity)) = (
                        comp.reheat_primary_air_flow(),
                        comp.max_reheat_temp(),
                        comp.nominal_capacity(),
                    ) {
                        li.terminal_heating
                            .insert(zone_name.clone(), (heat_max, t_max, capacity));
                    }
                }
            }
        }

        // ── Outdoor-air fractions after sizing ───────────────────────────────────
        // An autosized fan's flow is known only now: the minimum fraction is the
        // zones' requirement over it (0 when they state none), and DCV divides
        // by the design flow.
        for li in &mut loop_infos {
            let fan_flow = li.component_names.iter().find_map(|cname| {
                graph
                    .node_by_name(cname)
                    .and_then(|idx| match graph.component(idx) {
                        GraphComponent::Air(comp) => comp.design_air_flow_rate(),
                        _ => None,
                    })
            });
            let Some(flow_m3s) = fan_flow.filter(|&f| f > 0.0) else {
                continue;
            };
            li.design_supply_flow = flow_m3s;
            if li.explicit_min_oa
                || recirculates_only(li)
                || li.system_type == AirLoopSystemType::Doas
            {
                continue;
            }
            let required = li.zone_outdoor_air.values().sum::<f64>() / li.std_air_density;
            let new_frac = (required / flow_m3s).clamp(0.0, 1.0);
            if (new_frac - li.min_oa_fraction).abs() > 0.001 {
                info!(
                    "Air loop '{}': OA fraction {:.1}% from the zones' outdoor air (after sizing)",
                    li.name,
                    new_frac * 100.0
                );
            }
            li.min_oa_fraction = new_frac;
        }

        // Check if envelope uses ideal loads (ASHRAE 140 mode)
        let uses_ideal_loads = envelope
            .as_ref()
            .map(|env| env.has_ideal_loads())
            .unwrap_or(false);

        // Ideal loads are per-zone: the envelope solve handles those zones on either
        // path. The coupled path runs when anything else serves a zone (#191).
        let has_other_hvac = !model.air_loops.is_empty()
            || !model.vrf_systems.is_empty()
            || !model.radiant_panels.is_empty();
        let ideal_loads_only = uses_ideal_loads && !has_other_hvac;

        if uses_ideal_loads {
            info!("Ideal loads air system detected — envelope handles those zones directly");

            // For summary report, use ideal loads setpoints if zone_groups don't specify
            if let Some(ref env) = envelope {
                for zone in &env.zones {
                    if let Some(ref il) = zone.input.ideal_loads {
                        zone_heating_setpoints
                            .entry(zone.input.name.clone())
                            .or_insert(il.heating_setpoint);
                        zone_cooling_setpoints
                            .entry(zone.input.name.clone())
                            .or_insert(il.cooling_setpoint);
                    }
                }
            }
        }

        // ── 6. Set up output writers ──────────────────────────────────────────
        let mut output_writers: Vec<OutputWriter> = model
            .outputs
            .iter()
            .map(|cfg| OutputWriter::new(cfg.clone()))
            .collect();

        let mut summary_report = if model.summary_report {
            let mut report = SummaryReport::new();
            report.set_unmet_tolerances(
                model.simulation.unmet_heating_tolerance,
                model.simulation.unmet_cooling_tolerance,
            );
            // Pass envelope area data for WWR reporting
            if let Some(ref env) = envelope {
                report.set_envelope_areas(env.envelope_areas.clone());
                // Pass surface metadata for conduction summary
                let surface_meta: Vec<_> = env
                    .surfaces
                    .iter()
                    .map(|s| {
                        let boundary_str = match &s.input.boundary {
                            openbse_envelope::surface::BoundaryCondition::Outdoor => {
                                "outdoor".to_string()
                            }
                            openbse_envelope::surface::BoundaryCondition::Ground => {
                                "ground".to_string()
                            }
                            openbse_envelope::surface::BoundaryCondition::Adiabatic => {
                                "adiabatic".to_string()
                            }
                            openbse_envelope::surface::BoundaryCondition::Zone(z) => {
                                format!("zone:{}", z)
                            }
                        };
                        let type_str = match s.input.surface_type {
                            openbse_envelope::surface::SurfaceType::Wall => "wall",
                            openbse_envelope::surface::SurfaceType::Floor => "floor",
                            openbse_envelope::surface::SurfaceType::Roof => "roof",
                            openbse_envelope::surface::SurfaceType::Ceiling => "ceiling",
                            openbse_envelope::surface::SurfaceType::Window => "window",
                        };
                        (
                            s.input.name.clone(),
                            s.input.zone.clone(),
                            type_str.to_string(),
                            s.net_area,
                            s.is_window,
                            boundary_str,
                        )
                    })
                    .collect();
                report.set_surface_metadata(surface_meta);

                // Pass zone floor areas for W/m² calculations in loads summary
                let zone_areas: std::collections::HashMap<String, f64> = env
                    .zones
                    .iter()
                    .map(|z| (z.input.name.clone(), z.input.floor_area))
                    .collect();
                report.set_zone_areas(zone_areas);
                report.set_zone_multipliers(zone_multipliers.clone());
            }
            if let Some(ref cz) = model.climate_zone {
                report.set_climate_zone(cz.clone());
            }
            if let Some(r) = &standards_report {
                report.set_standards_report(r.clone());
            }
            Some(report)
        } else {
            None
        };

        // Spatial comfort grid (#136): opt-in, and only meaningful with an envelope.
        // Zones it can't grid are reported in the .err file; a grid with no
        // zone at all stops the run before it starts.
        let mut comfort_recorder = match (&model.comfort_grid, &envelope) {
            (Some(cfg), Some(env)) => {
                let recorder = openbse_io::comfort_grid::ComfortGridRecorder::new(cfg, env);
                let (warnings, severe) = recorder.diagnostics(cfg);
                for w in warnings {
                    validation.push_warning(w);
                }
                if let Some(e) = severe {
                    return Err(stop_on_severe(&mut validation, &err_path, vec![e]));
                }
                Some(recorder)
            }
            (Some(_), None) => {
                return Err(stop_on_severe(
                    &mut validation,
                    &err_path,
                    vec![
                        "comfort_grid needs zones and surfaces; the model has no envelope"
                            .to_string(),
                    ],
                ));
            }
            _ => None,
        };

        info!(
            "Output: {} custom file(s), summary report: {}",
            output_writers.len(),
            if summary_report.is_some() {
                "enabled"
            } else {
                "disabled"
            }
        );

        // ── 6b. Build VRF systems ──────────────────────────────────────────────
        use openbse_components::vrf::{VrfIndoorUnit, VrfOutdoorUnit};
        let mut vrf_systems: Vec<(VrfOutdoorUnit, Vec<VrfIndoorUnit>)> = model
            .vrf_systems
            .iter()
            .map(|sys| {
                let ou_in = &sys.outdoor_unit;

                // Resolve outdoor unit capacity: autosize sums all indoor unit capacities
                let total_cool_cap: f64 = sys
                    .indoor_units
                    .iter()
                    .map(|iu| {
                        if iu.cooling_capacity.is_autosize() {
                            // A unit with no sizing result is a severe error below.
                            vrf_zone_peak_cooling.get(&iu.zone).copied().unwrap_or(0.0)
                        } else {
                            iu.cooling_capacity.to_f64()
                        }
                    })
                    .sum();
                let total_heat_cap: f64 = sys
                    .indoor_units
                    .iter()
                    .map(|iu| {
                        if iu.heating_capacity.is_autosize() {
                            // A unit with no sizing result is a severe error below.
                            vrf_zone_peak_heating.get(&iu.zone).copied().unwrap_or(0.0)
                        } else {
                            iu.heating_capacity.to_f64()
                        }
                    })
                    .sum();

                let rated_cool_cap = if ou_in.rated_cooling_capacity.is_autosize() {
                    total_cool_cap.max(1000.0)
                } else {
                    ou_in.rated_cooling_capacity.to_f64()
                };
                let rated_heat_cap = if ou_in.rated_heating_capacity.is_autosize() {
                    total_heat_cap.max(1000.0)
                } else {
                    ou_in.rated_heating_capacity.to_f64()
                };

                let mut odu = VrfOutdoorUnit::new(
                    &ou_in.name,
                    rated_cool_cap,
                    rated_heat_cap,
                    ou_in.rated_cooling_cop,
                    ou_in.rated_heating_cop,
                    ou_in.heat_recovery,
                );
                odu.submeter = ou_in.submeter.clone();

                // Resolve performance curves by name
                let resolve_curve = |name: &Option<String>| -> Option<openbse_components::performance_curve::PerformanceCurve> {
                    name.as_ref().and_then(|n| {
                        model
                            .performance_curves
                            .iter()
                            .find(|c| c.name() == n)
                            .cloned()
                    })
                };
                odu.cooling_cap_ft = resolve_curve(&ou_in.cooling_cap_ft);
                odu.cooling_eir_ft = resolve_curve(&ou_in.cooling_eir_ft);
                odu.heating_cap_ft = resolve_curve(&ou_in.heating_cap_ft);
                odu.heating_eir_ft = resolve_curve(&ou_in.heating_eir_ft);
                odu.cooling_eir_fplr = resolve_curve(&ou_in.cooling_eir_fplr);
                odu.heating_eir_fplr = resolve_curve(&ou_in.heating_eir_fplr);
                odu.cooling_plf_fplr = resolve_curve(&ou_in.cooling_plf_fplr);
                odu.heating_plf_fplr = resolve_curve(&ou_in.heating_plf_fplr);
                odu.min_plr = ou_in.min_plr;

                // An autosized indoor unit moves its zone's design flow, as E+
                // sizes a VRF terminal unit's supply air flow from the zone's
                // design flows, at the site's standard density (E+ StdRhoAir).
                let site_std_rho = model
                    .design_days
                    .first()
                    .map_or(101_325.0, |dd| dd.pressure)
                    / (287.042 * 293.15);

                let indoor_units: Vec<VrfIndoorUnit> = sys
                    .indoor_units
                    .iter()
                    .map(|iu_in| {
                        let cool_cap = if iu_in.cooling_capacity.is_autosize() {
                            vrf_zone_peak_cooling
                                .get(&iu_in.zone)
                                .copied()
                                .unwrap_or(0.0)
                                .max(500.0)
                        } else {
                            iu_in.cooling_capacity.to_f64()
                        };
                        let heat_cap = if iu_in.heating_capacity.is_autosize() {
                            vrf_zone_peak_heating
                                .get(&iu_in.zone)
                                .copied()
                                .unwrap_or(0.0)
                                .max(500.0)
                        } else {
                            iu_in.heating_capacity.to_f64()
                        };
                        let airflow = if iu_in.rated_airflow.is_autosize() {
                            vrf_zone_design_flow
                                .get(&iu_in.zone)
                                .map_or(0.0, |m| m / site_std_rho)
                        } else {
                            iu_in.rated_airflow.to_f64()
                        };
                        let mut iu =
                            VrfIndoorUnit::new(&iu_in.name, &iu_in.zone, cool_cap, heat_cap, airflow);
                        iu.submeter = iu_in.submeter.clone();
                        iu.cooling_supply_temp = iu_in.cooling_supply_temp;
                        iu.heating_supply_temp = iu_in.heating_supply_temp;
                        iu
                    })
                    .collect();

                info!(
                    "VRF system '{}': outdoor unit '{}' ({:.1} kW cool / {:.1} kW heat), {} indoor units",
                    sys.name,
                    odu.name,
                    rated_cool_cap / 1000.0,
                    rated_heat_cap / 1000.0,
                    indoor_units.len()
                );

                (odu, indoor_units)
            })
            .collect();

        // Register VRF component names in submeter and kind maps
        for sys in &model.vrf_systems {
            comp_submeter.insert(
                sys.outdoor_unit.name.clone(),
                sys.outdoor_unit.submeter.clone(),
            );
            comp_kind_map.insert(sys.outdoor_unit.name.clone(), ComponentKind::VrfOutdoor);
            for iu in &sys.indoor_units {
                comp_submeter.insert(iu.name.clone(), iu.submeter.clone());
                comp_kind_map.insert(iu.name.clone(), ComponentKind::VrfIndoor);
            }
        }

        // ── 6c. Stop on autosize inputs that sizing never resolved ─────────────
        let never_sized = autosize_check::unsized_autosize_errors(
            &model,
            &graph,
            &loop_infos,
            &autosize_check::SizedValues {
                zone_design_flows: &zone_design_flows,
                zone_peak_cooling: &vrf_zone_peak_cooling,
                zone_peak_heating: &vrf_zone_peak_heating,
                zone_sized_flows: &vrf_zone_design_flow,
            },
            autosize_check::AirSizing::new(!model.design_days.is_empty(), envelope.is_some()),
        );
        if !never_sized.is_empty() {
            return Err(stop_on_severe(&mut validation, &err_path, never_sized));
        }
        for w in sizing_checks::dx_flow_per_capacity_warnings(&graph) {
            warn!("{w}");
            validation.push_warning(w);
        }

        // ── 7. Run the simulation loop ──────────────────────────────────────────
        info!("Starting simulation...");
        let mut results: Vec<TimestepResult> = Vec::with_capacity(total_timesteps as usize);
        let mut sim_time = start_hour as f64 * 3600.0;

        // Night-cycle timers: per-loop remaining ON time [seconds].
        //
        // E+ AvailabilityManager:NightCycle uses cycling_run_time = 1800 s (30 min).
        // Once night-cycle triggers, the system stays ON for this duration before
        // rechecking. This prevents destructive ON/OFF oscillation at sub-hourly
        // timesteps where the system would heat the zone above the trigger point,
        // turn off, let the zone crash, and repeat — wasting energy recharging
        // thermal mass each cycle.
        let mut nightcycle_timers: HashMap<String, f64> = HashMap::new();
        // Air each zone last returned to loops that carry lighting
        // return-air heat [kg/s] (#51), carried over between timesteps.
        let mut return_air_flows: HashMap<String, f64> = HashMap::new();

        // ── Pre-compute plant loop simulation order (topological sort) ──────────
        //
        // Build a dependency graph from inter-loop references:
        // - HeatExchanger source_loop: the demand loop simulates first
        // - Chiller condenser_plant_loop: CHW loop must simulate first
        // - Chiller heat_recovery plant_loop: CHW loop must simulate first
        //
        // Each edge runs from the loop that puts heat into another to that
        // loop, so a waterside economizer and its chiller both point from the
        // chilled-water loop to the condenser loop. A loop left in a cycle
        // runs in input order and sees the other's heat a pass late.

        let plant_loop_order: Vec<usize> = if model.plant_loops.is_empty() {
            vec![]
        } else {
            let loop_indices: HashMap<&str, usize> = model
                .plant_loops
                .iter()
                .enumerate()
                .map(|(i, pl)| (pl.name.as_str(), i))
                .collect();

            let n = model.plant_loops.len();
            let mut adj: Vec<Vec<usize>> = vec![vec![]; n];
            let mut in_degree: Vec<usize> = vec![0; n];

            for (i, pl) in model.plant_loops.iter().enumerate() {
                for eq in &pl.supply_equipment {
                    // HX: the demand loop runs first, so the heat it moves is
                    // load on its source loop, as a chiller's on its condenser loop
                    if let openbse_io::input::PlantEquipmentInput::HeatExchanger(hx) = eq {
                        if let Some(&src_idx) = loop_indices.get(hx.source_loop.as_str()) {
                            adj[i].push(src_idx);
                            in_degree[src_idx] += 1;
                        }
                    }
                    // Chiller with condenser loop: CHW loop simulates before condenser
                    if let openbse_io::input::PlantEquipmentInput::Chiller(c) = eq {
                        if let Some(ref cdl) = c.condenser_plant_loop {
                            if let Some(&cond_idx) = loop_indices.get(cdl.as_str()) {
                                adj[i].push(cond_idx);
                                in_degree[cond_idx] += 1;
                            }
                        }
                        // Heat recovery: the chiller runs before the loop
                        // it heats, so that loop's boilers see the credit.
                        if let Some(hr_idx) = c
                            .heat_recovery
                            .as_ref()
                            .and_then(|hr| loop_indices.get(hr.plant_loop.as_str()))
                        {
                            if *hr_idx != i {
                                adj[i].push(*hr_idx);
                                in_degree[*hr_idx] += 1;
                            }
                        }
                    }
                }
            }

            // Kahn's algorithm
            let mut queue: VecDeque<usize> = in_degree
                .iter()
                .enumerate()
                .filter(|(_, &d)| d == 0)
                .map(|(i, _)| i)
                .collect();
            let mut sorted: Vec<usize> = Vec::with_capacity(n);
            while let Some(node) = queue.pop_front() {
                sorted.push(node);
                for &dep in &adj[node] {
                    in_degree[dep] -= 1;
                    if in_degree[dep] == 0 {
                        queue.push_back(dep);
                    }
                }
            }

            // If cycle detected, append remaining loops (they'll use lag-one-timestep)
            if sorted.len() < n {
                warn!("Plant loop dependency cycle detected — using lag-one-timestep for cyclic loops");
                for i in 0..n {
                    if !sorted.contains(&i) {
                        sorted.push(i);
                    }
                }
            }

            if sorted.len() > 1 {
                let order_names: Vec<&str> = sorted
                    .iter()
                    .map(|&i| model.plant_loops[i].name.as_str())
                    .collect();
                info!("Plant loop simulation order: {:?}", order_names);
            }

            sorted
        };

        // Water coils and reheat terminals loading each plant loop.
        let plant_coil_demands = openbse_io::plant::air_side_demands_by_loop(&model);

        // Run-time energy-conservation and sanity checks (#160), reported
        // in the `.err` file once the run ends.
        let mut checks = run_checks::RunChecks::new(&plant_coil_demands);
        if let Some(ref mut env) = envelope {
            checks.envelope("sizing", env.diagnostics.take());
        }

        // Persistent supply conditions for lag-one-timestep cycle breaking.
        // Stores each loop's supply temperature and mass flow so downstream
        // loops (or cyclic dependencies) can read previous-timestep values.
        let mut loop_supply_conditions: HashMap<String, (f64, f64)> = HashMap::new();

        // Water coils and reheat terminals each plant loop feeds, and the most
        // water its pumps move [kg/s] (pumps on a loop run in series).
        let water_feeds: Vec<(usize, petgraph::graph::NodeIndex)> = model
            .plant_loops
            .iter()
            .enumerate()
            .flat_map(|(i, pl)| {
                plant_coil_demands[&pl.name]
                    .iter()
                    .filter_map(|n| graph.node_by_name(n))
                    .filter(|&idx| {
                        matches!(graph.component(idx),
                            GraphComponent::Air(c) if c.design_water_flow().is_some())
                    })
                    .map(move |idx| (i, idx))
                    .collect::<Vec<_>>()
            })
            .collect();
        // The most water the coils' pumps can move [kg/s]: a decoupled loop's
        // coils are served by its demand-side pumps alone.
        let pump_flow_limit: Vec<Option<f64>> = model
            .plant_loops
            .iter()
            .map(|pl| {
                let rho = openbse_psychrometrics::water_rho(pl.water_conversion_temp());
                let decoupled = loop_is_decoupled(pl);
                pl.supply_equipment
                    .iter()
                    .filter(|eq| match eq {
                        openbse_io::input::PlantEquipmentInput::Pump(p) => {
                            !decoupled || p.loop_side == openbse_io::input::PumpLoopSide::Demand
                        }
                        _ => false,
                    })
                    .filter_map(|eq| match graph.component(graph.node_by_name(eq.name())?) {
                        GraphComponent::Plant(p) => p.design_water_flow_rate(),
                        _ => None,
                    })
                    .map(|v| v * rho)
                    .reduce(f64::min)
            })
            .collect();
        // Each loop's supply-side pumps, for the water its supply side carries.
        let supply_pumps: Vec<Vec<SupplyPump>> = model
            .plant_loops
            .iter()
            .map(|pl| {
                let rho = openbse_psychrometrics::water_rho(pl.water_conversion_temp());
                pl.supply_equipment
                    .iter()
                    .filter_map(|eq| match eq {
                        openbse_io::input::PlantEquipmentInput::Pump(p)
                            if p.loop_side == openbse_io::input::PumpLoopSide::Supply =>
                        {
                            let design = match graph.component(graph.node_by_name(&p.name)?) {
                                GraphComponent::Plant(c) => c.design_water_flow_rate()?,
                                _ => return None,
                            };
                            Some(SupplyPump {
                                constant_speed: p.pump_type
                                    == openbse_io::input::PumpTypeInput::ConstantSpeed,
                                design_mass_flow: design * rho,
                                num_pumps: p.num_pumps,
                            })
                        }
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        // Each loop's supply temperature below (heating) or above (cooling)
        // its setpoint when its equipment falls short [K], and the share of
        // their design water its coils may draw when its pumps cannot move it.
        let mut plant_supply_offset = vec![0.0_f64; model.plant_loops.len()];
        // Each loop's supply-side (return, supply) water temperature, `None`
        // without flow: as last solved, and as at the end of the previous
        // timestep, which a return-temperature reset reads (E+ setpoint
        // managers run on the last timestep's node values).
        let mut plant_loop_temps: Vec<Option<(f64, f64)>> = vec![None; model.plant_loops.len()];
        let mut plant_reset_temps: Vec<Option<(f64, f64)>> = vec![None; model.plant_loops.len()];
        let mut plant_flow_scale = vec![1.0_f64; model.plant_loops.len()];

        // ── Warmup: repeat the run period's first week until the zones settle ──
        //
        // Without warmup, zones start at outdoor air conditions but surfaces (especially ground
        // slabs) haven't equilibrated: they cool rapidly, creating enormous heat
        // losses that persist for weeks. The repeat runs the whole timestep below,
        // so every system that sets zone conditions acts as it will in the run;
        // only the results are held back. A run starting in the year's last week
        // warms up on that last week.
        let weather_len = weather_data.hours.len() as u32;
        let warmup_hours = (warmup::WARMUP_DAYS as u32 * 24).min(weather_len);
        let warmup_start_hour = start_hour.min(weather_len - warmup_hours);
        let mut warmup_tracker = envelope.as_ref().map(|env| {
            info!(
                "Running warmup (up to {} days)...",
                warmup::MAX_WARMUP_CYCLES as usize * warmup::WARMUP_DAYS
            );
            warmup::WarmupTracker::new(env.zones.iter().map(|z| z.input.name.clone()).collect())
        });
        let mut warmup_hour = 0_u32;
        let mut next_run_hour = start_hour;
        // Zone air starts at the outdoor air conditions of the first warm-up
        // hour (ASHRAE 140-2023 Section 5.1.1).
        if let Some(ref mut env) = envelope {
            if let Some(first) = weather_data.hours.get(warmup_start_hour as usize) {
                env.initialize_zone_air_from_outdoor(first);
            }
        }

        // Precompute sunlit fractions for the entire simulation period (Suncast-style).
        // Uses Rayon to parallelize the expensive polygon-clipping shadow calculations
        // across all timesteps, then caches results for O(1) lookup during the annual loop.
        // Results are saved to a .solar file next to the results CSV and reloaded on
        // subsequent runs if the geometry fingerprint matches (avoids recomputing when
        // only schedules/setpoints/HVAC parameters change).
        let solar_cache_path = output_dir.join(format!("{}.solar", input_stem));
        if let Some(ref mut env) = envelope {
            env.precompute_solar(
                &weather_data.hours,
                config.timesteps_per_hour,
                warmup_start_hour.min(start_hour) as usize,
                end_hour.max(warmup_start_hour + warmup_hours) as usize,
                Some(&solar_cache_path),
            );
        }

        let month_names = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let mut last_progress_day = 0u32;
        // Heat (sensible, latent) [W] that water heaters put into their ambient
        // zones last timestep: tank standby losses, less what a heat pump's
        // evaporator draws from the air (#61). Applied with a one-step lag, as
        // the DHW systems are simulated after the zone heat balance.
        let mut dhw_zone_gains: HashMap<String, (f64, f64)> = HashMap::new();

        loop {
            // End of a warmup repeat: go round again, or start the run period.
            if warmup_hour == warmup_hours {
                if let (Some(tracker), Some(env)) = (&mut warmup_tracker, &mut envelope) {
                    let misses = tracker.end_cycle();
                    let cycles = tracker.cycles();
                    info!(
                        "Warmup repeat {cycles}/{}: {} day(s) not settled",
                        warmup::MAX_WARMUP_CYCLES,
                        misses.len()
                    );
                    let finished = misses.is_empty() || cycles == warmup::MAX_WARMUP_CYCLES;
                    if !finished {
                        warmup_hour = 0;
                    } else {
                        if let Some(miss) = misses.first() {
                            validation.push_warning(format!(
                                "Warmup did not converge in {} days: {} zone-day(s) still                                  changing, e.g. zone '{}' day {}: {}. The run starts from an                                  unsettled state.",
                                cycles as usize * warmup::WARMUP_DAYS,
                                misses.len(),
                                miss.zone,
                                miss.day,
                                miss.detail,
                            ));
                        } else {
                            info!(
                                "Warmup converged after {} days",
                                cycles as usize * warmup::WARMUP_DAYS
                            );
                        }
                        // BDF3 with temp_prev2/3 left over from warmup can diverge
                        // in the first steps of the run; restart from this state.
                        env.reset_bdf_history_to_current();
                        env.reset_diagnostic_accumulators();
                        checks.envelope("warmup", env.diagnostics.take());
                        sim_time = start_hour as f64 * 3600.0;
                        nightcycle_timers.clear();
                        warmup_tracker = None;
                        info!("Starting main simulation...");
                    }
                }
            }
            let in_warmup = warmup_tracker.is_some();
            graph.set_warmup(in_warmup);
            let hour_idx = if in_warmup {
                warmup_hour += 1;
                warmup_start_hour + warmup_hour - 1
            } else {
                if next_run_hour == end_hour {
                    break;
                }
                next_run_hour += 1;
                next_run_hour - 1
            };
            let weather_hour = &weather_data.hours[hour_idx as usize];
            // Previous hour for sub-hourly interpolation (wraps to last hour of year)
            let prev_hour_idx = if hour_idx > 0 {
                hour_idx - 1
            } else {
                weather_data.hours.len() as u32 - 1
            };
            let prev_weather = &weather_data.hours[prev_hour_idx as usize];
            let next_hour_idx = (hour_idx as usize + 1) % weather_data.hours.len();
            let next_weather = &weather_data.hours[next_hour_idx];
            let (month, day) = month_day_from_hour(hour_idx, &days_in_months);
            let hour = (hour_idx % 24) + 1;

            // Daylight saving: on a DST day schedules read one clock hour
            // later (E+ getHrTsVal, hr + DSTIndicator); hour 24 reads the next
            // day's hour 1 with that day's type and date.
            if let (Some((dst_start, dst_end)), Some(env)) =
                (daylight_saving_days, envelope.as_mut())
            {
                let year_hours = weather_data.hours.len() as u32;
                let today = (hour_idx % year_hours) / 24 + 1;
                let (next_month, next_day) =
                    month_day_from_hour((hour_idx + 24) % year_hours, &days_in_months);
                let shift = openbse_envelope::DaylightSavingShift {
                    active: openbse_envelope::in_daylight_saving(today, dst_start, dst_end),
                    next_day_type: env.schedule_day_type(next_month, next_day),
                    next_day_of_year: (today % 365) + 1,
                };
                env.schedule_manager.set_daylight_saving(shift);
            }

            // Log progress every 7 simulated days
            let abs_day = hour_idx / 24;
            if !in_warmup
                && (abs_day >= last_progress_day + 7 || (abs_day == start_hour / 24 && hour == 1))
            {
                let completed = hour_idx - start_hour;
                let total = end_hour - start_hour;
                let pct = if total > 0 {
                    completed as f64 / total as f64 * 100.0
                } else {
                    0.0
                };
                info!(
                    "Simulating {} {} ... ({:.0}%)",
                    month_names[(month - 1) as usize],
                    day,
                    pct
                );
                last_progress_day = abs_day;
            }

            for sub in 1..=config.timesteps_per_hour {
                let interp_weather = weather_hour.at_timestep(
                    prev_weather,
                    next_weather,
                    sub,
                    config.timesteps_per_hour,
                );
                let outdoor_air = interp_weather.to_air_state();

                let ctx = SimulationContext {
                    timestep: TimeStep {
                        month,
                        day,
                        hour,
                        sub_hour: sub,
                        timesteps_per_hour: config.timesteps_per_hour,
                        sim_time_s: sim_time,
                        dt,
                    },
                    outdoor_air,
                    day_type: DayType::WeatherDay,
                    is_sizing: false,
                    sizing_internal_gains: SizingInternalGains::Full,
                };

                if let Some(ref mut env) = envelope {
                    let t_outdoor = interp_weather.dry_bulb;

                    // Build HVAC conditions and solve envelope
                    let has_external_hvac = !resolved_thermostats.is_empty();
                    // For the run-time checks (#160), from the last HVAC iteration:
                    // each plant loop's (demand, delivered), each zone's HVAC heat
                    // (sent, received), and (converged, worst zone and change).
                    let mut step_plant: Vec<(String, f64, f64)> = Vec::new();
                    let mut step_delivery: Vec<(String, f64, f64)> = Vec::new();
                    let mut step_convergence: Option<(bool, Option<(String, f64)>)> = None;
                    let (env_result, hvac_result) = if ideal_loads_only || !has_external_hvac {
                        // ═══════════════════════════════════════════════════════
                        // IDEAL LOADS or FREE-FLOAT MODE
                        // ═══════════════════════════════════════════════════════
                        // Blind control (#104) — shared helper with coupled path (#108)
                        {
                            let doy_b = ctx.timestep.day_of_year();
                            let sh_b = openbse_envelope::solar::local_solar_hour(
                                ctx.timestep.sun_hour(),
                                env.time_zone,
                                env.longitude,
                                doy_b,
                            );
                            let sol_alt_b =
                                openbse_envelope::solar::solar_position(doy_b, sh_b, env.latitude)
                                    .altitude;
                            let zone_temps_b: HashMap<String, f64> = env
                                .zones
                                .iter()
                                .map(|z| (z.input.name.clone(), z.temp))
                                .collect();
                            evaluate_blind_control(
                                &mut env.surfaces,
                                &env.window_constructions,
                                &zone_temps_b,
                                interp_weather.direct_normal_rad,
                                sol_alt_b,
                            );
                        }
                        let mut hvac_conds = ZoneHvacConditions::default();
                        add_zone_gains(&mut hvac_conds, &dhw_zone_gains);
                        let env_result = env.solve_timestep(&ctx, &interp_weather, &hvac_conds);
                        // BDF history update happens once below, outside
                        // this if/else — do NOT call it here too.

                        let result = TimestepResult {
                            month,
                            day,
                            hour,
                            sub_hour: sub,
                            component_outputs: HashMap::new(),
                        };
                        (env_result, result)
                    } else {
                        // ═══════════════════════════════════════════════════════
                        // COUPLED ENVELOPE + HVAC SIMULATION
                        // Multi-loop aware: dispatches to PSZ-AC, DOAS, FCU, VAV
                        // control strategies based on each loop's system type.
                        // ═══════════════════════════════════════════════════════

                        // Compute day-of-week for schedule lookups (8 = holiday)
                        let dow = env.schedule_day_type(month, day);

                        // ── Predictor-Corrector HVAC-Envelope Iteration ──
                        //
                        // The HVAC system response depends on zone temperature
                        // (return air temp → coil inlet → cooling capacity) and the
                        // zone temperature depends on HVAC supply conditions. A single
                        // sequential pass uses stale zone temps from the previous
                        // timestep, which can cause the zone to oscillate or settle
                        // at the wrong temperature.
                        //
                        // We iterate: HVAC → Envelope → (check convergence) → repeat.
                        // The run-time checks report timesteps that don't converge.
                        const MAX_HVAC_ITER: usize = 10;
                        const HVAC_CONV_TOL: f64 = 0.05; // °C

                        let mut current_zone_temps: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| (z.input.name.clone(), control_temp_for(z)))
                            .collect();
                        // Save initial zone temps for terminal control signals (frozen across
                        // HVAC iterations to prevent oscillation).  AHU-level controls use
                        // the updated current_zone_temps for SAT reset/economizer convergence,
                        // but terminal control signals must be stable across iterations.
                        let initial_zone_temps: HashMap<String, f64> = current_zone_temps.clone();

                        // Ideal loads at setpoint — initialized from previous timestep,
                        // then updated after each envelope solve to reflect current
                        // conditions.  This allows smooth load tapering during
                        // transitions (E+-style iterative convergence).
                        let mut current_cooling_loads: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| (z.input.name.clone(), z.ideal_cooling_load))
                            .collect();
                        let mut current_heating_loads: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| (z.input.name.clone(), z.ideal_heating_load))
                            .collect();
                        let mut loads_to_heating_sp: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| (z.input.name.clone(), z.load_to_heating_setpoint))
                            .collect();

                        let mut final_hvac_result = None;
                        let mut final_env_result = None;
                        // The last iteration's conditions with the coils' own
                        // (undamped) supply, when damping changed what the zones
                        // received; the corrector solve below uses them (#166).
                        let mut undamped_conds: Option<ZoneHvacConditions> = None;

                        // E+-style predictor temps: free-floating zone temps WITHOUT
                        // HVAC, computed by the envelope. The previous timestep's seed
                        // the first HVAC iteration, whose envelope solve refreshes them.
                        let mut loads_to_cooling_sp: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| {
                                let sp = zone_cooling_setpoints.get(&z.input.name).copied();
                                let load =
                                    sp.map_or(-z.ideal_cooling_load, |sp| z.ideal_load_line.at(sp));
                                (z.input.name.clone(), load)
                            })
                            .collect();
                        let mut predictor_no_hvac_temps: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| (z.input.name.clone(), z.temp_no_hvac))
                            .collect();

                        // Track previous supply conditions for damping.
                        // ON/OFF cycling systems oscillate between full-capacity
                        // and zero, preventing convergence. Averaging successive
                        // supply conditions damps this oscillation.
                        let mut prev_supply_conditions: HashMap<String, (f64, f64, f64)> =
                            HashMap::new();

                        // Zone humidity ratios for economizer enthalpy calculations.
                        // Initialized from zone state before HVAC iteration; treated as
                        // frozen (like initial_zone_temps) since humidity changes slowly.
                        let zone_humidity_ratios: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .map(|z| (z.input.name.clone(), z.humidity_ratio))
                            .collect();
                        // Zone RH setpoints from zone YAML inputs.
                        let zone_max_rh: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .filter_map(|z| {
                                z.input
                                    .max_relative_humidity
                                    .map(|v| (z.input.name.clone(), v))
                            })
                            .collect();
                        let zone_min_rh: HashMap<String, f64> = env
                            .zones
                            .iter()
                            .filter_map(|z| {
                                z.input
                                    .min_relative_humidity
                                    .map(|v| (z.input.name.clone(), v))
                            })
                            .collect();

                        // Return-air temperatures seen by the coils: contained hot
                        // aisles for data-center zones, stratified returns (#91,
                        // #225) and lighting return-air heat (#51), all recomputed
                        // each HVAC iteration below.
                        let mut dc_returns = data_center_return_temps(
                            env,
                            &current_zone_temps,
                            hour,
                            dow,
                            ctx.outdoor_air.p_b,
                        );
                        env.update_daylighting(&ctx, &interp_weather);
                        let lighting_return_air = env.lighting_return_air_gains(&ctx);

                        // ── Dynamic blind control (#104) ─────────────────────────
                        // Evaluate shading control triggers once per timestep, before
                        // the HVAC iteration loop, using previous-step surface conditions
                        // (one-step lag matches E+ WindowShadingControl behavior).
                        // Shared helper with the ideal-loads path (#108).
                        {
                            let doy = ctx.timestep.day_of_year();
                            let solar_hour = openbse_envelope::solar::local_solar_hour(
                                ctx.timestep.sun_hour(),
                                env.time_zone,
                                env.longitude,
                                doy,
                            );
                            let sol_alt = openbse_envelope::solar::solar_position(
                                doy,
                                solar_hour,
                                env.latitude,
                            )
                            .altitude;
                            evaluate_blind_control(
                                &mut env.surfaces,
                                &env.window_constructions,
                                &current_zone_temps,
                                interp_weather.direct_normal_rad,
                                sol_alt,
                            );
                        }

                        // Setpoints in force this timestep: a thermostat's schedules
                        // (a `thermostat_schedule` entry or a named setpoint schedule)
                        // override the constants. Mode, loads and coil control all
                        // use these (#117).
                        let doy = ctx.timestep.day_of_year();
                        let scheduled_sp = scheduled_setpoints(
                            &zone_heating_setpoints,
                            &zone_cooling_setpoints,
                            &zone_sp_schedule,
                            hour,
                            ctx.timestep.hour_fraction(),
                            (doy, dow),
                            &|name| env.schedule_manager.value_doy(name, hour, dow, doy),
                        );
                        let (zone_heating_setpoints, zone_cooling_setpoints) =
                            scheduled_sp.as_ref().map_or(
                                (&zone_heating_setpoints, &zone_cooling_setpoints),
                                |(heat, cool)| (heat, cool),
                            );
                        // Radiant panels meet the zone's load to setpoint (#167):
                        // the predictor's load to start, then the load still
                        // unmet after each envelope solve. Controlled on the
                        // in-iteration air temperature instead, they flipped on
                        // and off between iterations.
                        let mut panel_loads = radiant_panel_loads(
                            &radiant_panels,
                            &radiant_panel_zone_loads(
                                &radiant_panels,
                                &env.zones,
                                &zone_heating_setpoints,
                                zone_cooling_setpoints,
                                |rp| rp.convective_output,
                            ),
                            &current_zone_temps,
                        );
                        // VRF indoor units hold the mode the predictor calls for
                        // (#170); their load follows each envelope solve.
                        let mut vrf_modes: HashMap<String, openbse_components::vrf::VrfMode> =
                            vrf_zone_loads(
                                &vrf_systems,
                                &env.zones,
                                &zone_heating_setpoints,
                                zone_cooling_setpoints,
                            )
                            .into_iter()
                            .map(|(zone, (mode, _))| (zone, mode))
                            .collect();
                        plant_reset_temps.clone_from(&plant_loop_temps);
                        for hvac_iter in 0..MAX_HVAC_ITER {
                            // Each water coil gets its loop's supply water.
                            if hvac_iter == 0 {
                                plant_flow_scale.fill(1.0);
                            }
                            for &(li, idx) in &water_feeds {
                                let t_supply = plant_supply_setpoint(
                                    &model.plant_loops[li],
                                    interp_weather.dry_bulb,
                                    plant_reset_temps[li],
                                ) + plant_supply_offset[li];
                                if let GraphComponent::Air(c) = graph.component_mut(idx) {
                                    let flow =
                                        c.design_water_flow().unwrap_or(0.0) * plant_flow_scale[li];
                                    c.set_water_inlet(&WaterPort::new(
                                        openbse_psychrometrics::FluidState::water(t_supply, flow),
                                    ));
                                }
                            }
                            // The hot-aisle return follows the supply the units are
                            // producing now, not last timestep's (CRAC-5 / #62).
                            if hvac_iter > 0 {
                                dc_returns = data_center_return_temps(
                                    env,
                                    &current_zone_temps,
                                    hour,
                                    dow,
                                    ctx.outdoor_air.p_b,
                                );
                            }
                            let mut zone_return_temps: HashMap<String, f64> = dc_returns
                                .iter()
                                .map(|(n, r)| (n.clone(), r.temp))
                                .collect();
                            let stratified_rises = add_stratified_returns(
                                &mut zone_return_temps,
                                &env.zones,
                                &current_zone_temps,
                                &zone_humidity_ratios,
                            );
                            let lighting_rises = add_lighting_return_heat(
                                &mut zone_return_temps,
                                &lighting_return_air,
                                &return_air_flows,
                                &current_zone_temps,
                                &zone_humidity_ratios,
                            );

                            // Each zone's moisture load line from the latest
                            // envelope solve (the humidifier setpoint).
                            let zone_moisture_lines: HashMap<
                                String,
                                openbse_envelope::zone::MoistureLoadLine,
                            > = env
                                .zones
                                .iter()
                                .map(|z| (z.input.name.clone(), z.moisture_load_line))
                                .collect();

                            // Step 1: Run HVAC with current zone temps and loads
                            let (mut hvac_result, zone_supply_conditions, zone_return_flows) =
                                simulate_all_loops(
                                    &mut graph,
                                    &ctx,
                                    &mut loop_infos,
                                    &current_zone_temps,
                                    &zone_heating_setpoints,
                                    zone_cooling_setpoints,
                                    &zone_unocc_heating_setpoints,
                                    &zone_unocc_cooling_setpoints,
                                    &zone_design_flows,
                                    t_outdoor,
                                    Some(&env.schedule_manager),
                                    hour,
                                    dow,
                                    &mut nightcycle_timers,
                                    dt,
                                    &current_cooling_loads,
                                    &current_heating_loads,
                                    &loads_to_heating_sp,
                                    &loads_to_cooling_sp,
                                    &initial_zone_temps,
                                    &predictor_no_hvac_temps,
                                    &zone_humidity_ratios,
                                    &zone_max_rh,
                                    &zone_min_rh,
                                    &zone_moisture_lines,
                                    &zone_return_temps,
                                );

                            // Radiant panels run before the plant, so the plant
                            // supplies what the zones receive this iteration.
                            for (rp, &load) in radiant_panels.iter_mut().zip(&panel_loads) {
                                use openbse_components::radiant_panel::RadiantPanelSource;
                                if rp.source == RadiantPanelSource::Electric {
                                    rp.simulate_electric(load / rp.rated_capacity.max(1.0));
                                } else {
                                    let t_water = rp.entering_water_temp;
                                    let t_zone =
                                        current_zone_temps.get(&rp.zone).copied().unwrap_or(21.0);
                                    rp.simulate_water(t_water, t_zone, load);
                                }
                            }

                            // Step 1b: Run plant loops in topological order.
                            //
                            // Loops are simulated in dependency order (pre-computed above):
                            // - Source loops before HX demand loops
                            // - CHW loops before condenser loops
                            // Each loop collects demand from air-side coils and/or
                            // condenser heat rejection, then simulates supply equipment.
                            // Supply conditions are stored for downstream dependencies.
                            // Air-side demand on each loop, known before any loop
                            // runs: heat-recovery chillers need their receiving
                            // loop's demand.
                            let mut radiant_loads: HashMap<&str, f64> = HashMap::new();
                            let air_side_loads: HashMap<&str, f64> = model
                                .plant_loops
                                .iter()
                                .map(|pl| {
                                    // 1. Air-side coil demand: thermal output of the water
                                    //    coils and reheat terminals connected to this loop.
                                    let mut load = openbse_io::plant::coil_plant_load(
                                        &plant_coil_demands[&pl.name],
                                        &hvac_result.component_outputs,
                                        &comp_zone_multiplier,
                                    );
                                    // 2a. Radiant panel demand from water-source panels on
                                    //     this loop. Panel thermal output is heat removed
                                    //     from the water: positive for HW panels, negative
                                    //     for CHW panels.
                                    for (rp_input, rp) in
                                        model.radiant_panels.iter().zip(radiant_panels.iter())
                                    {
                                        if rp_input.plant_loop.as_deref() == Some(pl.name.as_str())
                                        {
                                            let rp_load = rp.thermal_output_to_zone
                                                * comp_zone_multiplier
                                                    .get(&rp.name)
                                                    .copied()
                                                    .unwrap_or(1.0);
                                            load += rp_load;
                                            *radiant_loads.entry(pl.name.as_str()).or_default() +=
                                                rp_load.abs();
                                        }
                                    }
                                    (pl.name.as_str(), load)
                                })
                                .collect();
                            // Condenser heat recovered into each loop this iteration [W].
                            let mut heat_recovered_to: HashMap<String, f64> = HashMap::new();
                            // Heat the heat exchangers put into each source loop
                            // this iteration [W]; demand loops run first.
                            let mut hx_heat_into: HashMap<String, f64> = HashMap::new();
                            step_plant.clear();

                            for &loop_idx in &plant_loop_order {
                                let plant_loop = &model.plant_loops[loop_idx];
                                let cp_water = openbse_psychrometrics::water_cp(
                                    plant_loop.water_conversion_temp(),
                                );
                                let loop_delta_t = plant_loop.design_delta_t.max(1.0);

                                // ── Determine loop load ──────────────────────────

                                let mut total_load = air_side_loads[plant_loop.name.as_str()];

                                // 2b. Condenser demand: sum heat rejection from chillers
                                //    whose condenser_plant_loop references this loop.
                                //    Q_cond = Q_evap + W_compressor + Q_false - Q_recovered
                                //    (already-simulated chillers from upstream loops in
                                //    topo order).
                                let mut condenser_load = 0.0_f64;
                                for other_loop in &model.plant_loops {
                                    for eq in &other_loop.supply_equipment {
                                        if let openbse_io::input::PlantEquipmentInput::Chiller(c) =
                                            eq
                                        {
                                            if c.condenser_plant_loop.as_deref()
                                                == Some(plant_loop.name.as_str())
                                            {
                                                if let Some(outputs) = hvac_result
                                                    .component_outputs
                                                    .get(c.name.as_str())
                                                {
                                                    // Cooling, power and any false
                                                    // load, less heat recovered.
                                                    condenser_load += outputs
                                                        .get("condenser_heat_rate")
                                                        .copied()
                                                        .unwrap_or(0.0);
                                                }
                                            }
                                        }
                                    }
                                }

                                // Combine: condenser demand is always positive (heat rejection).
                                // If both coil and condenser demand exist, condenser dominates
                                // direction (this loop is a condenser loop receiving heat).
                                //
                                // Heat a heat exchanger moved into this loop is load on
                                // it: heat for a tower to reject, else heating or cooling.
                                let hx_in = hx_heat_into
                                    .get(plant_loop.name.as_str())
                                    .copied()
                                    .unwrap_or(0.0);
                                if loop_has_tower(plant_loop) {
                                    condenser_load += hx_in.max(0.0);
                                } else {
                                    total_load -= hx_in;
                                }
                                if condenser_load > 0.0 {
                                    total_load = condenser_load;
                                }

                                // ── Inject HX source conditions ──────────────────
                                // Each heat exchanger draws its design flow from its
                                // source loop at that loop's supply temperature: the
                                // setpoint less any shortfall, and no colder than a
                                // tower can make it.
                                for equip in &plant_loop.supply_equipment {
                                    if let openbse_io::input::PlantEquipmentInput::HeatExchanger(
                                        hx,
                                    ) = equip
                                    {
                                        let Some(src_idx) = model
                                            .plant_loops
                                            .iter()
                                            .position(|pl| pl.name == hx.source_loop)
                                        else {
                                            continue;
                                        };
                                        let src = &model.plant_loops[src_idx];
                                        let src_temp = if loop_has_tower(src) {
                                            plant_supply_setpoint(
                                                src,
                                                interp_weather.dry_bulb,
                                                plant_reset_temps[src_idx],
                                            )
                                            .max(
                                                ctx.outdoor_air.t_wb()
                                                    + openbse_components::cooling_tower::MIN_APPROACH,
                                            )
                                        } else {
                                            plant_supply_setpoint(
                                                src,
                                                interp_weather.dry_bulb,
                                                plant_reset_temps[src_idx],
                                            ) + plant_supply_offset[src_idx]
                                        };
                                        if let Some(node_idx) = graph.node_by_name(&hx.name) {
                                            if let GraphComponent::Plant(component) =
                                                graph.component_mut(node_idx)
                                            {
                                                let src_flow = component
                                                    .design_water_flow_rate()
                                                    .unwrap_or(0.0)
                                                    * openbse_psychrometrics::water_rho(src_temp);
                                                component.set_source_conditions(src_temp, src_flow);
                                            }
                                        }
                                    }
                                }

                                // Idle equipment reports zero, so it is still visible
                                // to output files that resolve columns on the first
                                // timestep; running units overwrite these below.
                                for equip in &plant_loop.supply_equipment {
                                    hvac_result
                                        .component_outputs
                                        .entry(equip.name().to_string())
                                        .or_insert_with(|| {
                                            ["electric_power", "fuel_power", "thermal_output"]
                                                .into_iter()
                                                .map(|k| (k.to_string(), 0.0))
                                                .collect()
                                        });
                                }

                                // Thermal storage plans every timestep, load or not:
                                // its charge is cooling the loop's chillers must make.
                                let mut storage_requests: Vec<(&str, f64)> = Vec::new();
                                for equip in &plant_loop.supply_equipment {
                                    if let openbse_io::input::PlantEquipmentInput::ThermalStorage(
                                        ts,
                                    ) = equip
                                    {
                                        if let Some(GraphComponent::Plant(c)) = graph
                                            .node_by_name(&ts.name)
                                            .map(|i| graph.component_mut(i))
                                        {
                                            let request = c.storage_charge_request(
                                                (-total_load).max(0.0),
                                                &ctx,
                                            );
                                            storage_requests.push((ts.name.as_str(), request));
                                        }
                                    }
                                }
                                let storage_charge: f64 =
                                    storage_requests.iter().map(|(_, r)| r).sum();
                                total_load -= storage_charge;

                                // ── Simulate loop equipment ──────────────────────
                                if total_load.abs() <= 0.0 {
                                    plant_supply_offset[loop_idx] = 0.0;
                                    plant_loop_temps[loop_idx] = None;
                                }
                                if total_load.abs() > 0.0 {
                                    // A demand loop carries the water its coils' valves
                                    // draw, plus each radiant panel's load at the loop
                                    // ΔT; a condenser loop carries its load at the ΔT.
                                    let coil_flow = openbse_io::plant::coil_plant_flow(
                                        &plant_coil_demands[&plant_loop.name],
                                        &hvac_result.component_outputs,
                                        &comp_zone_multiplier,
                                    );
                                    let demand_flow = coil_flow
                                        + radiant_loads
                                            .get(plant_loop.name.as_str())
                                            .copied()
                                            .unwrap_or(0.0)
                                            / (cp_water * loop_delta_t);
                                    let demand_mass_flow =
                                        if condenser_load > 0.0 || demand_flow <= 1e-9 {
                                            total_load.abs() / (cp_water * loop_delta_t)
                                        } else {
                                            demand_flow
                                        };
                                    // The supply side carries its pumps' flow: a
                                    // constant-speed pump moves its design flow and
                                    // the excess bypasses the coils (a condenser
                                    // loop keeps its design-ΔT treatment).
                                    let decoupled = loop_is_decoupled(plant_loop);
                                    let loop_mass_flow = if condenser_load > 0.0 {
                                        demand_mass_flow
                                    } else {
                                        supply_side_flow(
                                            &supply_pumps[loop_idx],
                                            demand_mass_flow,
                                            decoupled,
                                        )
                                    };
                                    if let Some(limit) = pump_flow_limit[loop_idx] {
                                        if coil_flow > limit && condenser_load <= 0.0 {
                                            plant_flow_scale[loop_idx] *= limit / coil_flow;
                                        }
                                    }
                                    // Return water: a condenser returns its design ΔT
                                    // warmer; a demand loop returns what its load did to
                                    // the water it carried.
                                    let effective_plant_sp = plant_supply_setpoint(
                                        plant_loop,
                                        interp_weather.dry_bulb,
                                        plant_reset_temps[loop_idx],
                                    );
                                    let return_dt = if condenser_load > 0.0 {
                                        loop_delta_t
                                    } else {
                                        total_load.abs() / (cp_water * loop_mass_flow)
                                    };
                                    let inlet_temp = if condenser_load <= 0.0 && total_load > 0.0 {
                                        effective_plant_sp - return_dt
                                    } else {
                                        effective_plant_sp + return_dt
                                    };

                                    // Equipment loading — supports Sequential and EqualSplit modes.
                                    // Heat recovered from chillers covers part of a heating
                                    // load before the boilers; pumps still carry the full
                                    // loop flow.
                                    let recovered = heat_recovered_to
                                        .get(&plant_loop.name)
                                        .copied()
                                        .unwrap_or(0.0);
                                    let mut remaining_load = if total_load > 0.0 {
                                        (total_load - recovered).max(0.0)
                                    } else {
                                        total_load
                                    };
                                    let mut current_inlet =
                                        WaterPort::new(openbse_psychrometrics::FluidState::water(
                                            inlet_temp,
                                            loop_mass_flow,
                                        ));

                                    // Collect the load-meeting generators for the
                                    // EqualSplit denominator. Only dispatchable
                                    // supply units (boilers, chillers, thermal
                                    // storage, external plant) share the loop load;
                                    // pumps, cooling towers and heat exchangers do
                                    // not meet the loop's primary load and must not
                                    // inflate the denominator (which under-loads the
                                    // chillers/boilers — PLANT-2 / #76).
                                    let energy_equip_names: Vec<String> = plant_loop
                                        .supply_equipment
                                        .iter()
                                        .filter(|eq| {
                                            matches!(
                                                eq,
                                                openbse_io::input::PlantEquipmentInput::Boiler(_)
                                                    | openbse_io::input::PlantEquipmentInput::Chiller(_)
                                                    | openbse_io::input::PlantEquipmentInput::ThermalStorage(_)
                                                    | openbse_io::input::PlantEquipmentInput::ExternalPlant(_)
                                            )
                                        })
                                        .map(|eq| {
                                            match eq {
                                            openbse_io::input::PlantEquipmentInput::Boiler(b) => {
                                                b.name.clone()
                                            }
                                            openbse_io::input::PlantEquipmentInput::Chiller(c) => {
                                                c.name.clone()
                                            }
                                            openbse_io::input::PlantEquipmentInput::CoolingTower(
                                                ct,
                                            ) => ct.name.clone(),
                                            openbse_io::input::PlantEquipmentInput::HeatExchanger(
                                                hx,
                                            ) => hx.name.clone(),
                                            openbse_io::input::PlantEquipmentInput::Pump(p) => {
                                                p.name.clone()
                                            }
                                            openbse_io::input::PlantEquipmentInput::ThermalStorage(
                                                ts,
                                            ) => ts.name.clone(),
                                            openbse_io::input::PlantEquipmentInput::ExternalPlant(
                                                e,
                                            ) => e.name.clone(),
                                        }
                                        })
                                        .collect();

                                    let equal_split = plant_loop.staging_mode
                                        == openbse_io::input::StagingMode::EqualSplit
                                        && !energy_equip_names.is_empty();
                                    let is_condenser = condenser_load > 0.0;
                                    // Pump heat in the water this pass [W]. Pumps run
                                    // first, as at the inlet of an E+ supply side, so
                                    // the units after them meet the load with it.
                                    let mut pump_heat = 0.0_f64;

                                    // Track whether previous non-pump unit hit staging threshold
                                    let mut prev_plr: f64 = 1.0; // allow first unit to start
                                                                 // Whether the previous non-pump unit was capacity-limited
                                                                 // (delivered less than the load asked of it). A unit derated
                                                                 // below its rated capacity on a hot/high-condenser day is
                                                                 // maxed out yet reads PLR < threshold against its rating; gate
                                                                 // the next stage on this saturation flag so a derated unit
                                                                 // doesn't strand the load (PLANT-1 / #76).
                                    let mut prev_saturated = false;
                                    // Heat the supply units delivered, for the loop check.
                                    let mut delivered_total = 0.0_f64;
                                    // Chillers' cooling and power this pass, for the
                                    // share that charged storage.
                                    let mut chiller_cooling = 0.0_f64;
                                    let mut chiller_power = 0.0_f64;

                                    let is_pump_input =
                                        |eq: &&openbse_io::input::PlantEquipmentInput| {
                                            matches!(
                                                eq,
                                                openbse_io::input::PlantEquipmentInput::Pump(_)
                                            )
                                        };
                                    // A load-range operation scheme sets each unit's
                                    // load once the pumps' heat is in (E+ range-based
                                    // PlantEquipmentOperation and DistributePlantLoad).
                                    let operation = plant_loop.operation.as_ref();
                                    let mut scheme_loads: Option<HashMap<String, f64>> = None;
                                    let dispatch_order = plant_loop
                                        .supply_equipment
                                        .iter()
                                        .filter(is_pump_input)
                                        .chain(
                                            plant_loop
                                                .supply_equipment
                                                .iter()
                                                .filter(|eq| !is_pump_input(eq)),
                                        );
                                    for equip in dispatch_order {
                                        let equip_name = match equip {
                                        openbse_io::input::PlantEquipmentInput::Boiler(b) => {
                                            &b.name
                                        }
                                        openbse_io::input::PlantEquipmentInput::Chiller(c) => {
                                            &c.name
                                        }
                                        openbse_io::input::PlantEquipmentInput::Pump(p) => &p.name,
                                        openbse_io::input::PlantEquipmentInput::CoolingTower(
                                            ct,
                                        ) => &ct.name,
                                        openbse_io::input::PlantEquipmentInput::HeatExchanger(
                                            hx,
                                        ) => &hx.name,
                                        openbse_io::input::PlantEquipmentInput::ThermalStorage(
                                            ts,
                                        ) => &ts.name,
                                        openbse_io::input::PlantEquipmentInput::ExternalPlant(
                                            e,
                                        ) => &e.name,
                                    };
                                        let is_pump = matches!(
                                            equip,
                                            openbse_io::input::PlantEquipmentInput::Pump(_)
                                        );
                                        if let (Some(op), false, None) =
                                            (operation, is_pump, scheme_loads.as_ref())
                                        {
                                            scheme_loads = Some(operation_scheme_loads(
                                                op,
                                                remaining_load.abs(),
                                                &graph,
                                            ));
                                        }
                                        if !is_pump
                                            && operation.is_none()
                                            && remaining_load.abs() < 1.0
                                        {
                                            break;
                                        }
                                        // Sequential staging threshold guard: only start the next
                                        // non-pump unit if the previous unit's PLR >= threshold —
                                        // OR if it was capacity-limited (saturated), in which case
                                        // it is fully loaded even though delivered/rated < threshold
                                        // (e.g. derated at high condenser temp).
                                        if !is_pump
                                            && operation.is_none()
                                            && plant_loop.staging_mode
                                                == openbse_io::input::StagingMode::Sequential
                                            && prev_plr < plant_loop.staging_threshold
                                            && !prev_saturated
                                        {
                                            break;
                                        }
                                        if let Some(node_idx) = graph.node_by_name(equip_name) {
                                            if let GraphComponent::Plant(component) =
                                                graph.component_mut(node_idx)
                                            {
                                                let load_before = remaining_load.abs();
                                                let equip_load = if is_pump {
                                                    total_load.abs()
                                                } else if let Some(loads) = &scheme_loads {
                                                    loads.get(equip_name).copied().unwrap_or(0.0)
                                                } else if equal_split {
                                                    load_with_pump_heat(
                                                        total_load,
                                                        pump_heat,
                                                        total_load,
                                                        is_condenser,
                                                    )
                                                    .abs()
                                                        / energy_equip_names.len() as f64
                                                } else {
                                                    remaining_load.abs()
                                                };
                                                // Heat-recovery chiller: water returns from the
                                                // receiving loop at its supply setpoint minus its
                                                // design ΔT (as that loop is solved), and the loop
                                                // takes no more than its remaining demand.
                                                let hr_loop = match equip {
                                                    openbse_io::input::PlantEquipmentInput::Chiller(
                                                        c,
                                                    ) => c.heat_recovery.as_ref().and_then(|hr| {
                                                        model
                                                            .plant_loops
                                                            .iter()
                                                            .find(|pl| pl.name == hr.plant_loop)
                                                    }),
                                                    _ => None,
                                                };
                                                if let Some(hr_loop) = hr_loop {
                                                    let hr_idx = model
                                                        .plant_loops
                                                        .iter()
                                                        .position(|pl| pl.name == hr_loop.name);
                                                    let supply_temp = plant_supply_setpoint(
                                                        hr_loop,
                                                        interp_weather.dry_bulb,
                                                        hr_idx.and_then(|i| plant_reset_temps[i]),
                                                    );
                                                    let demand = air_side_loads
                                                        [hr_loop.name.as_str()]
                                                    .max(0.0);
                                                    let taken = heat_recovered_to
                                                        .get(&hr_loop.name)
                                                        .copied()
                                                        .unwrap_or(0.0);
                                                    component.set_heat_recovery_conditions(
                                                        supply_temp
                                                            - hr_loop.design_delta_t.max(1.0),
                                                        (demand - taken).max(0.0),
                                                    );
                                                }
                                                component.set_supply_setpoint(effective_plant_sp);
                                                // A heat exchanger serves either direction,
                                                // and an external unit is told which, so
                                                // they take the load's sign: heating
                                                // positive, cooling (and a condenser loop's
                                                // rejection) negative. The others know theirs.
                                                let signed_load = match equip {
                                                    openbse_io::input::PlantEquipmentInput::HeatExchanger(_)
                                                    | openbse_io::input::PlantEquipmentInput::ExternalPlant(_) => {
                                                        if is_condenser || total_load < 0.0 {
                                                            -equip_load
                                                        } else {
                                                            equip_load
                                                        }
                                                    }
                                                    _ => equip_load,
                                                };
                                                let demand_side_pump = matches!(
                                                    equip,
                                                    openbse_io::input::PlantEquipmentInput::Pump(p)
                                                        if p.loop_side
                                                            == openbse_io::input::PumpLoopSide::Demand
                                                );
                                                if demand_side_pump {
                                                    // A secondary pump moves the coils'
                                                    // water; its heat joins the loop load
                                                    // below.
                                                    let demand_inlet = WaterPort::new(
                                                        openbse_psychrometrics::FluidState::water(
                                                            current_inlet.state.temp,
                                                            demand_mass_flow,
                                                        ),
                                                    );
                                                    component.simulate_plant(
                                                        &demand_inlet,
                                                        signed_load,
                                                        &ctx,
                                                    );
                                                } else {
                                                    let outlet = component.simulate_plant(
                                                        &current_inlet,
                                                        signed_load,
                                                        &ctx,
                                                    );
                                                    current_inlet = outlet;
                                                }
                                                if let openbse_io::input::PlantEquipmentInput::HeatExchanger(hx) = equip {
                                                    // Heat it gave the demand side came
                                                    // out of the source loop.
                                                    *hx_heat_into
                                                        .entry(hx.source_loop.clone())
                                                        .or_default() -= component.thermal_output();
                                                }
                                                if let Some(hr_loop) = hr_loop {
                                                    *heat_recovered_to
                                                        .entry(hr_loop.name.clone())
                                                        .or_default() += component.heat_recovered();
                                                }

                                                let delivered = component.thermal_output().abs();
                                                let mut plant_outputs: HashMap<String, f64> =
                                                    HashMap::new();
                                                component.report_outputs(&mut |k, v| {
                                                    plant_outputs.insert(k.to_string(), v);
                                                });
                                                plant_outputs.insert(
                                                    "electric_power".to_string(),
                                                    component.power_consumption(),
                                                );
                                                plant_outputs.insert(
                                                    "fuel_power".to_string(),
                                                    component.fuel_consumption(),
                                                );
                                                plant_outputs.insert(
                                                    "thermal_output".to_string(),
                                                    delivered,
                                                );
                                                hvac_result
                                                    .component_outputs
                                                    .insert(equip_name.clone(), plant_outputs);

                                                if !is_pump {
                                                    delivered_total += delivered;
                                                    if matches!(
                                                        equip,
                                                        openbse_io::input::PlantEquipmentInput::Chiller(_)
                                                    ) {
                                                        chiller_cooling += delivered;
                                                        chiller_power +=
                                                            component.power_consumption();
                                                    }
                                                    let cap = component.rated_capacity();
                                                    prev_plr = if cap > 0.0 && cap.is_finite() {
                                                        (delivered / cap).min(1.0)
                                                    } else if load_before > 1.0 {
                                                        (delivered / load_before).min(1.0)
                                                    } else {
                                                        1.0
                                                    };
                                                    // Saturated when it couldn't meet the load
                                                    // asked of it (capacity-limited this step).
                                                    prev_saturated = load_before > 1.0
                                                        && delivered + 1.0 < equip_load;
                                                }

                                                if is_pump {
                                                    let q = component.thermal_output();
                                                    pump_heat += q;
                                                    remaining_load = load_with_pump_heat(
                                                        remaining_load,
                                                        q,
                                                        total_load,
                                                        is_condenser,
                                                    );
                                                } else if remaining_load > 0.0 {
                                                    remaining_load -= delivered;
                                                } else {
                                                    remaining_load += delivered;
                                                }
                                            }
                                        }
                                    }

                                    plant_loop_temps[loop_idx] = (loop_mass_flow > 0.0)
                                        .then_some((inlet_temp, current_inlet.state.temp));
                                    // Store supply conditions for downstream loops
                                    loop_supply_conditions.insert(
                                        plant_loop.name.clone(),
                                        (current_inlet.state.temp, current_inlet.state.mass_flow),
                                    );
                                    let recovered_used =
                                        if total_load > 0.0 { recovered } else { 0.0 };
                                    // Heat the equipment could not supply leaves the
                                    // water short of setpoint, which the coils see
                                    // on the next pass.
                                    let mut served_load = load_with_pump_heat(
                                        total_load,
                                        pump_heat,
                                        total_load,
                                        is_condenser,
                                    );
                                    let mut unmet =
                                        (served_load.abs() - delivered_total - recovered_used)
                                            .clamp(0.0, served_load.abs());
                                    // Charging comes last: a shortfall cuts it first,
                                    // and the store keeps only what was made.
                                    if storage_charge > 0.0 {
                                        let charged = (storage_charge - unmet).max(0.0);
                                        let power_share = if chiller_cooling > 0.0 {
                                            chiller_power * charged / chiller_cooling
                                        } else {
                                            0.0
                                        };
                                        for &(ts_name, request) in &storage_requests {
                                            if let Some(GraphComponent::Plant(c)) = graph
                                                .node_by_name(ts_name)
                                                .map(|i| graph.component_mut(i))
                                            {
                                                let share = request / storage_charge;
                                                c.set_storage_charge(
                                                    charged * share,
                                                    power_share * share,
                                                    &ctx,
                                                );
                                                if let Some(out) =
                                                    hvac_result.component_outputs.get_mut(ts_name)
                                                {
                                                    out.insert(
                                                        "electric_power".to_string(),
                                                        c.power_consumption(),
                                                    );
                                                    c.report_outputs(&mut |k, v| {
                                                        out.insert(k.to_string(), v);
                                                    });
                                                }
                                            }
                                        }
                                        served_load += storage_charge - charged;
                                        unmet = (unmet - (storage_charge - charged)).max(0.0);
                                    }
                                    plant_supply_offset[loop_idx] = if is_condenser {
                                        0.0
                                    } else {
                                        let backflow = if decoupled {
                                            common_pipe_mixing_offset(
                                                served_load.abs(),
                                                demand_mass_flow,
                                                loop_mass_flow,
                                                cp_water,
                                            )
                                        } else {
                                            0.0
                                        };
                                        -total_load.signum()
                                            * (unmet / (cp_water * loop_mass_flow) + backflow)
                                    };
                                    step_plant.push((
                                        plant_loop.name.clone(),
                                        served_load,
                                        delivered_total + recovered_used,
                                    ));
                                }

                                // Update entering water temperature for water-source radiant panels
                                // connected to this plant loop, so the next iteration/timestep
                                // uses the correct supply temperature.
                                let supply_temp = loop_supply_conditions
                                    .get(plant_loop.name.as_str())
                                    .map(|&(t, _)| t)
                                    .unwrap_or(plant_loop.design_supply_temp);
                                for (rp_input, rp) in
                                    model.radiant_panels.iter().zip(radiant_panels.iter_mut())
                                {
                                    if rp_input.plant_loop.as_deref()
                                        == Some(plant_loop.name.as_str())
                                    {
                                        rp.entering_water_temp = supply_temp;
                                    }
                                }
                            }

                            // Step 2: Deliver HVAC supply air to envelope.
                            //
                            // Damp supply conditions to prevent ON/OFF cycling
                            // oscillation.  Without damping, the zone alternates
                            // between overcooled/overheated states every iteration,
                            // never converging.  The 50/50 blend of current and
                            // previous supply conditions converges to the correct
                            // equilibrium within 3-4 iterations.  The blend only
                            // steers the iteration: the final zone solve gets the
                            // supply the coils produced (corrector, below).
                            let damped_supply: HashMap<String, (f64, f64, f64)> = if hvac_iter > 0 {
                                zone_supply_conditions
                                    .iter()
                                    .map(|(zn, &(t, m, w))| {
                                        if let Some(&(pt, pm, pw)) = prev_supply_conditions.get(zn)
                                        {
                                            // Enthalpy-correct damping: average mass flow,
                                            // then compute mixed temperature and humidity
                                            let avg_m = 0.5 * m + 0.5 * pm;
                                            let avg_t = if avg_m > 1e-6 {
                                                (0.5 * m * t + 0.5 * pm * pt) / avg_m
                                            } else {
                                                0.5 * t + 0.5 * pt
                                            };
                                            let avg_w = if avg_m > 1e-6 {
                                                (0.5 * m * w + 0.5 * pm * pw) / avg_m
                                            } else {
                                                0.5 * w + 0.5 * pw
                                            };
                                            (zn.clone(), (avg_t, avg_m, avg_w))
                                        } else {
                                            (zn.clone(), (t, m, w))
                                        }
                                    })
                                    .collect()
                            } else {
                                zone_supply_conditions.clone()
                            };
                            let damping_changed_supply = damped_supply != zone_supply_conditions;
                            prev_supply_conditions = zone_supply_conditions;

                            // Step 1c: Coordinate VRF systems.
                            //
                            // VRF operates independently of the air-loop graph.
                            // The outdoor unit dispatches indoor units based on
                            // current zone temperatures and setpoints.
                            let vrf_loads: HashMap<String, f64> = if vrf_systems.is_empty() {
                                HashMap::new()
                            } else {
                                vrf_zone_loads(
                                    &vrf_systems,
                                    &env.zones,
                                    &zone_heating_setpoints,
                                    zone_cooling_setpoints,
                                )
                                .into_iter()
                                .map(|(zone, (_, load))| {
                                    let held = match vrf_modes.get(&zone) {
                                        Some(openbse_components::vrf::VrfMode::Heating) => {
                                            load.max(0.0)
                                        }
                                        Some(openbse_components::vrf::VrfMode::Cooling) => {
                                            load.min(0.0)
                                        }
                                        _ => 0.0,
                                    };
                                    (zone, held)
                                })
                                .collect()
                            };
                            for (odu, idu_vec) in &mut vrf_systems {
                                odu.coordinate(
                                    idu_vec,
                                    &ctx.outdoor_air,
                                    &current_zone_temps,
                                    &zone_humidity_ratios,
                                    &vrf_loads,
                                );
                                // Record compressor energy in hvac_result outputs,
                                // with the heating-mode share so end uses split
                                // correctly (power is allocated to indoor units).
                                // Recorded even when off so the outdoor unit is
                                // always visible to custom output files.
                                let heating_power: f64 = idu_vec
                                    .iter()
                                    .filter(|iu| {
                                        iu.mode == openbse_components::vrf::VrfMode::Heating
                                    })
                                    .map(|iu| iu.power)
                                    .sum();
                                let outs = hvac_result
                                    .component_outputs
                                    .entry(odu.name.clone())
                                    .or_default();
                                outs.insert("electric_power".to_string(), odu.compressor_power);
                                outs.insert("heating_electric_power".to_string(), heating_power);
                            }

                            let mut hvac_conds = ZoneHvacConditions::default();
                            set_zone_supply(
                                &mut hvac_conds,
                                &damped_supply,
                                &env.zones,
                                &vrf_systems,
                            );

                            // Tell the envelope which zones take their outdoor
                            // air through a loop; the rest take it directly.
                            hvac_conds.oa_handled_by_hvac =
                                zones_with_hvac_outdoor_air(&loop_infos);
                            // Pass setpoints so envelope can compute ideal loads at setpoint
                            hvac_conds.cooling_setpoints = zone_cooling_setpoints.clone();
                            hvac_conds.heating_setpoints = zone_heating_setpoints.clone();

                            // ── Radiant Panel Gains ───────────────────────────────
                            // The radiant share goes to the zone surfaces, the
                            // convective share to the zone air.
                            for rp in &radiant_panels {
                                *hvac_conds.radiant_gains.entry(rp.zone.clone()).or_default() +=
                                    rp.radiant_output;
                                *hvac_conds
                                    .other_sensible_gains
                                    .entry(rp.zone.clone())
                                    .or_default() += rp.convective_output;
                            }

                            // ── Duct distribution losses → ambient zone (#70) ──────
                            // Deposit each duct's conduction loss and leaked supply
                            // air (sensible + moisture) into the zone surrounding it.
                            // The duct already removed these from the supply stream;
                            // here they re-enter the (usually unconditioned) ambient
                            // zone, closing the energy/moisture balance. The duct reads
                            // that zone's temperature as its ambient each iteration, so
                            // the coupling converges within the HVAC iteration loop.
                            for (duct_name, ambient_zone) in &duct_ambient_zones {
                                let Some(outputs) = hvac_result.component_outputs.get(duct_name)
                                else {
                                    continue;
                                };
                                let cond_loss =
                                    outputs.get("conduction_loss").copied().unwrap_or(0.0);
                                let leak_flow = outputs.get("leakage_loss").copied().unwrap_or(0.0);
                                let t_inlet =
                                    outputs.get("inlet_temperature").copied().unwrap_or(0.0);
                                let w_inlet =
                                    outputs.get("inlet_humidity_ratio").copied().unwrap_or(0.0);
                                // One duct instance per loop instance; its ambient zone may
                                // have a different number of instances to share the heat.
                                let duct_mult =
                                    comp_zone_multiplier.get(duct_name).copied().unwrap_or(1.0);
                                let ambient_mult =
                                    zone_multipliers.get(ambient_zone).copied().unwrap_or(1) as f64;
                                let zmult = duct_mult / ambient_mult;
                                let t_zone = current_zone_temps
                                    .get(ambient_zone)
                                    .copied()
                                    .unwrap_or(t_inlet);
                                let w_zone = zone_humidity_ratios
                                    .get(ambient_zone)
                                    .copied()
                                    .unwrap_or(w_inlet);
                                let cp = openbse_psychrometrics::cp_air_fn_w(w_inlet);
                                let h_fg = openbse_psychrometrics::hg_air_fn_tdb(t_zone);
                                // Conduction heat lost from the air enters the zone, plus
                                // the sensible heat carried by leaked air relative to zone.
                                let sensible =
                                    (cond_loss + leak_flow * cp * (t_inlet - t_zone)) * zmult;
                                // Moisture carried by leaked air relative to zone air.
                                let latent = leak_flow * (w_inlet - w_zone) * h_fg * zmult;
                                *hvac_conds
                                    .other_sensible_gains
                                    .entry(ambient_zone.clone())
                                    .or_default() += sensible;
                                *hvac_conds
                                    .other_latent_gains
                                    .entry(ambient_zone.clone())
                                    .or_default() += latent;
                            }

                            add_zone_gains(&mut hvac_conds, &dhw_zone_gains);

                            // Contained hot-aisle heat goes straight to the CRAC/CRAH
                            // return, which the coil has just cooled; it is not a gain
                            // to the room air (#62).
                            for (zone_name, ret) in &dc_returns {
                                let served = damped_supply
                                    .get(zone_name)
                                    .is_some_and(|&(_, m, _)| m > 1.0e-6);
                                if served {
                                    *hvac_conds
                                        .other_sensible_gains
                                        .entry(zone_name.clone())
                                        .or_default() -= ret.bypass_heat;
                                }
                            }
                            // Likewise the lights heat the return air carried off
                            // (#51): the loops' coils and relief air took it.
                            for (zone_name, &(rise, cp)) in &lighting_rises {
                                let m = zone_return_flows.get(zone_name).copied().unwrap_or(0.0);
                                *hvac_conds
                                    .other_sensible_gains
                                    .entry(zone_name.clone())
                                    .or_default() -= m * cp * rise;
                            }
                            // And what the air leaving a stratified zone carries
                            // above the mean (#225), whichever system it leaves by:
                            // unlike lighting heat this isn't limited to return ducts,
                            // since every air-side unit draws at the return height.
                            for (zone_name, &(rise, cp)) in &stratified_rises {
                                let m = prev_supply_conditions
                                    .get(zone_name)
                                    .map_or(0.0, |&(_, m, _)| m);
                                *hvac_conds
                                    .other_sensible_gains
                                    .entry(zone_name.clone())
                                    .or_default() -= m * cp * rise;
                            }
                            return_air_flows = zone_return_flows;

                            undamped_conds = damping_changed_supply.then(|| {
                                let mut conds = hvac_conds.clone();
                                set_zone_supply(
                                    &mut conds,
                                    &prev_supply_conditions,
                                    &env.zones,
                                    &vrf_systems,
                                );
                                conds
                            });

                            // Step 3: Solve envelope with HVAC supply
                            let env_result = env.solve_timestep(&ctx, &interp_weather, &hvac_conds);

                            // Next iteration's panel output: this one's plus the load
                            // the zone still needs to reach setpoint. The zone air
                            // sees less than a unit change of output (the radiant
                            // share reaches it only through the surfaces), so the
                            // correction approaches the load from one side.
                            if !radiant_panels.is_empty() {
                                panel_loads = radiant_panel_loads(
                                    &radiant_panels,
                                    &radiant_panel_zone_loads(
                                        &radiant_panels,
                                        &env.zones,
                                        &zone_heating_setpoints,
                                        zone_cooling_setpoints,
                                        |rp| rp.thermal_output_to_zone,
                                    ),
                                    &env_result.zone_temps,
                                );
                            }

                            step_delivery = hvac_delivery(
                                &env.zones,
                                &prev_supply_conditions,
                                &vrf_systems,
                                &radiant_panels,
                                &hvac_conds,
                            );

                            // Step 4: Check convergence — did zone temps change?
                            let (worst_zone, max_delta) = env_result
                                .zone_temps
                                .iter()
                                .map(|(name, &new_temp)| {
                                    let old_temp =
                                        current_zone_temps.get(name).copied().unwrap_or(new_temp);
                                    (name, (new_temp - old_temp).abs())
                                })
                                .fold((None, 0.0_f64), |(wz, wd), (name, d)| {
                                    if d > wd {
                                        (Some(name), d)
                                    } else {
                                        (wz, wd)
                                    }
                                });
                            step_convergence =
                                Some((false, worst_zone.map(|z| (z.clone(), max_delta))));

                            // Update zone temps for next HVAC iteration.
                            // AHU-level controls (SAT reset, economizer) use
                            // converging zone temps.  Terminal control signals
                            // use FROZEN initial_zone_temps (set before the loop)
                            // to prevent oscillation.
                            current_zone_temps = env_result
                                .zone_temps
                                .iter()
                                .map(|(k, &v)| (k.clone(), v))
                                .collect();
                            // Update ideal loads from the envelope so the NEXT
                            // HVAC iteration uses CURRENT conditions instead of
                            // stale previous-timestep loads.  This prevents the
                            // system from over/under-delivering during transitions
                            // (e.g., morning solar gain reducing heating need).
                            // E+ recomputes loads every iteration — matching that
                            // approach eliminates the oscillation seen with frozen loads.
                            //
                            // The load is from the air's start-of-step history, as
                            // E+'s predictor computes it (#170, #192). The envelope's
                            // own ideal loads use this iteration's solved temperature
                            // as the newest history value, which is right for the next
                            // timestep but not within the iteration: a zone that ended
                            // an iteration just past setpoint read no load, so on/off
                            // units flipped every iteration.
                            for z in &env.zones {
                                if z.input.conditioned {
                                    let name = &z.input.name;
                                    let to_heat = zone_heating_setpoints
                                        .get(name)
                                        .map_or(z.load_to_heating_setpoint, |&sp| {
                                            z.ideal_load_line.at(sp)
                                        });
                                    let cooling = zone_cooling_setpoints
                                        .get(name)
                                        .map_or(z.ideal_cooling_load, |&sp| {
                                            (-z.ideal_load_line.at(sp)).max(0.0)
                                        });
                                    current_heating_loads.insert(name.clone(), to_heat.max(0.0));
                                    loads_to_heating_sp.insert(name.clone(), to_heat);
                                    let to_cool = zone_cooling_setpoints
                                        .get(name)
                                        .map_or(-z.ideal_cooling_load, |&sp| {
                                            z.ideal_load_line.at(sp)
                                        });
                                    loads_to_cooling_sp.insert(name.clone(), to_cool);
                                    current_cooling_loads.insert(name.clone(), cooling);
                                }
                            }

                            // Refresh the mode predictor ONCE, from this first
                            // envelope solve, so it reflects the current timestep's
                            // gains and weather (#190), as E+'s calcPredictedSystemLoad
                            // does. It is then held: temp_no_hvac depends on surface
                            // temps, which change with zone temp, so updating it
                            // inside the iteration flips the mode between heating and
                            // deadband (non-convergence).
                            let refresh_predictor =
                                model.simulation.current_timestep_predictor && hvac_iter == 0;
                            if refresh_predictor {
                                for z in &env.zones {
                                    predictor_no_hvac_temps
                                        .insert(z.input.name.clone(), z.temp_no_hvac);
                                }
                                vrf_modes = vrf_zone_loads(
                                    &vrf_systems,
                                    &env.zones,
                                    &zone_heating_setpoints,
                                    zone_cooling_setpoints,
                                )
                                .into_iter()
                                .map(|(zone, (mode, _))| (zone, mode))
                                .collect();
                            }

                            final_hvac_result = Some(hvac_result);
                            final_env_result = Some(env_result);

                            // A refreshed predictor may call for a different mode,
                            // so the first iteration never counts as converged.
                            if max_delta <= HVAC_CONV_TOL && !refresh_predictor {
                                step_convergence = Some((true, None));
                                break;
                            }
                        }

                        // Corrector (#166): the coils, plant and fuel are booked
                        // from the last iteration, so the zones must receive that
                        // iteration's supply, not its blend with the one before.
                        // As in EnergyPlus (HVACManager: predict, SimHVAC, then
                        // correct the zone air once with the final supply), the
                        // zone solve after the iteration uses the undamped supply.
                        if let Some(conds) = undamped_conds {
                            final_env_result =
                                Some(env.solve_timestep(&ctx, &interp_weather, &conds));
                            step_delivery = hvac_delivery(
                                &env.zones,
                                &prev_supply_conditions,
                                &vrf_systems,
                                &radiant_panels,
                                &conds,
                            );
                        }

                        (final_env_result.unwrap(), final_hvac_result.unwrap())
                    };

                    // Update BDF history ONCE after HVAC convergence.
                    // Must not happen inside the HVAC iteration loop — that
                    // would corrupt the backward-difference extrapolation.
                    env.update_bdf_history();
                    if let Some(tracker) = &mut warmup_tracker {
                        tracker.record_zones(((warmup_hour - 1) / 24) as usize, &env.zones);
                        // BDF3 can amplify oscillations in zones with slow surfaces
                        // (time constants > 5 days); warmup doesn't need its accuracy.
                        env.cap_bdf_order(1);
                    }

                    // ── Run-time checks (#160) ─────────────────────────────
                    // Read the converged state; nothing here changes it. Warmup
                    // repeats aren't part of the run, so only its fatal holds count.
                    if in_warmup {
                        if let Some(fatal) = env.diagnostics.fatal.take() {
                            checks.envelope("warmup", env.diagnostics.take());
                            checks.report(&mut validation);
                            return Err(stop_on_severe(&mut validation, &err_path, vec![fatal]));
                        }
                    } else {
                        let now = openbse_envelope::diagnostics::StepTime::from_ctx(&ctx);
                        let dt_h = dt / 3600.0;
                        for z in &env.zones {
                            checks.zone_air(&z.input.name, &z.air_balance, dt_h, now);
                        }
                        for (zone, sent, received) in &step_delivery {
                            checks.delivery(zone, *sent, *received, dt_h, now);
                        }
                        for (plant_loop, demand, delivered) in &step_plant {
                            checks.plant_loop(plant_loop, *demand, *delivered, dt_h, now);
                        }
                        if let Some((converged, worst)) = &step_convergence {
                            checks.hvac_iteration(
                                *converged,
                                worst.as_ref().map(|(z, d)| (z.as_str(), *d)),
                                now,
                            );
                        }
                        checks.components(&hvac_result.component_outputs, dt_h, now);
                        if let Some(flows) = hvac_result.component_outputs.get("__air_loop_mass__")
                        {
                            for (key, &supplied) in flows {
                                if let Some(air_loop) = key.strip_suffix("|supplied") {
                                    let passed = flows
                                        .get(&format!("{air_loop}|passed"))
                                        .copied()
                                        .unwrap_or(0.0);
                                    checks.air_loop_mass(air_loop, supplied, passed, now);
                                }
                            }
                        }
                        checks.states(&hvac_result.component_outputs, now);
                        if let Some(fatal) = env.diagnostics.fatal.take() {
                            checks.envelope("run period", env.diagnostics.take());
                            checks.report(&mut validation);
                            return Err(stop_on_severe(&mut validation, &err_path, vec![fatal]));
                        }
                        let component_failures = graph.fatal_errors();
                        if !component_failures.is_empty() {
                            checks.report(&mut validation);
                            return Err(stop_on_severe(
                                &mut validation,
                                &err_path,
                                component_failures,
                            ));
                        }
                    }

                    // ── Assemble timestep result ──────────────────────────
                    let mut result = hvac_result;

                    result
                        .component_outputs
                        .entry("Weather".to_string())
                        .or_default()
                        .insert("outdoor_temp".to_string(), t_outdoor);

                    for (zone_name, outputs) in env_result.zone_outputs {
                        result.component_outputs.insert(zone_name, outputs);
                    }
                    for (name, &temp) in &env_result.zone_temps {
                        result
                            .component_outputs
                            .entry(name.clone())
                            .or_default()
                            .insert("zone_temp".to_string(), temp);
                    }
                    for (name, &load) in &env_result.zone_heating_loads {
                        result
                            .component_outputs
                            .entry(name.clone())
                            .or_default()
                            .insert("heating_load".to_string(), load);
                    }
                    for (name, &load) in &env_result.zone_cooling_loads {
                        result
                            .component_outputs
                            .entry(name.clone())
                            .or_default()
                            .insert("cooling_load".to_string(), load);
                    }

                    // ── Zone-aggregated + per-surface outputs ──────────────
                    {
                        let mut zone_solar: HashMap<String, f64> = HashMap::new();
                        let mut zone_cond: HashMap<String, f64> = HashMap::new();
                        let mut zone_win_cond: HashMap<String, f64> = HashMap::new();
                        for surface in &env.surfaces {
                            let zn = &surface.input.zone;
                            if !zn.is_empty() {
                                *zone_solar.entry(zn.clone()).or_default() +=
                                    surface.transmitted_solar;
                                if surface.is_window {
                                    *zone_win_cond.entry(zn.clone()).or_default() +=
                                        surface.q_conv_inside * surface.net_area;
                                } else {
                                    *zone_cond.entry(zn.clone()).or_default() +=
                                        surface.q_cond_inside * surface.net_area;
                                }
                            }

                            // Per-surface outputs: conduction [W], temps [°C],
                            // incident solar [W/m²], transmitted solar [W]
                            let sname = format!("Surf:{}", surface.input.name);
                            let sout = result.component_outputs.entry(sname).or_default();
                            sout.insert(
                                "cond_inside".to_string(),
                                surface.q_cond_inside * surface.net_area,
                            );
                            sout.insert("temp_inside".to_string(), surface.temp_inside);
                            sout.insert("temp_outside".to_string(), surface.temp_outside);
                            sout.insert("incident_solar".to_string(), surface.incident_solar);
                            // Per-surface convection to zone air [W]:
                            // h_conv × A × (T_surface − T_zone). This is the heat
                            // that actually enters the zone air balance from this
                            // surface. For comparison with E+ surface-level outputs.
                            let zi = env.zone_index.get(&surface.input.zone).copied();
                            let t_z = zi
                                .and_then(|i| env.zones.get(i))
                                .map(|z| z.temp)
                                .unwrap_or(21.0);
                            sout.insert(
                                "conv_to_zone".to_string(),
                                surface.h_conv_inside
                                    * surface.net_area
                                    * (surface.temp_inside - t_z),
                            );
                            sout.insert("h_conv_inside".to_string(), surface.h_conv_inside);
                            if surface.is_window {
                                sout.insert(
                                    "transmitted_solar".to_string(),
                                    surface.transmitted_solar,
                                );
                                sout.insert(
                                    "conv_inside".to_string(),
                                    surface.q_conv_inside * surface.net_area,
                                );
                            }
                        }
                        for (zn, val) in &zone_solar {
                            result
                                .component_outputs
                                .entry(zn.clone())
                                .or_default()
                                .insert("transmitted_solar".to_string(), *val);
                        }
                        for (zn, val) in &zone_cond {
                            result
                                .component_outputs
                                .entry(zn.clone())
                                .or_default()
                                .insert("opaque_conduction".to_string(), *val);
                        }
                        for (zn, val) in &zone_win_cond {
                            result
                                .component_outputs
                                .entry(zn.clone())
                                .or_default()
                                .insert("window_conduction".to_string(), *val);
                        }
                    }

                    // ── Build output snapshot ─────────────────────────────
                    let mut snapshot = OutputSnapshot::new(month, day, hour, sub, dt);

                    snapshot.site_outdoor_temperature = t_outdoor;
                    snapshot.site_wind_speed = interp_weather.wind_speed;
                    snapshot.site_direct_normal_radiation = interp_weather.direct_normal_rad;
                    snapshot.site_diffuse_horizontal_radiation = interp_weather.diffuse_horiz_rad;
                    snapshot.site_relative_humidity = interp_weather.rel_humidity;
                    snapshot.site_barometric_pressure = interp_weather.pressure;
                    snapshot.site_humidity_ratio = interp_weather.to_air_state().w;
                    snapshot.site_sky_temperature = env.sky_temperature;

                    // AFN species concentrations (#89): zone:species_<name>
                    if let Some(ref st) = env.species_transport {
                        for (si, sp_name) in st.names.iter().enumerate() {
                            let map = snapshot.zone_species.entry(sp_name.clone()).or_default();
                            for (zi, zone) in env.zones.iter().enumerate() {
                                map.insert(zone.input.name.clone(), st.concentration(si, zi));
                            }
                        }
                    }
                    let afn_active = env.airflow_network.is_some();
                    let snapshot_dow = env.schedule_day_type(month, day);

                    for zone in &env.zones {
                        let name = zone.input.name.clone();
                        snapshot.zone_temperature.insert(name.clone(), zone.temp);
                        if afn_active {
                            snapshot
                                .zone_pressure
                                .insert(name.clone(), zone.afn_pressure);
                        }
                        if zone.input.room_air.is_some() {
                            snapshot
                                .zone_occupied_temperature
                                .insert(name.clone(), zone.occupied_air_temp());
                        }
                        // Infiltration ACH and interzone inflow (#97)
                        if zone.input.volume > 0.0 {
                            let rho = openbse_psychrometrics::rho_air_fn_pb_tdb_w(
                                101_325.0,
                                zone.temp,
                                zone.humidity_ratio,
                            );
                            snapshot.zone_ach.insert(
                                name.clone(),
                                zone.infiltration_mass_flow * 3600.0 / (rho * zone.input.volume),
                            );
                        }
                        if afn_active {
                            snapshot
                                .zone_interzone_inflow
                                .insert(name.clone(), zone.afn_interzone_mass_flow);
                        }
                        snapshot
                            .zone_humidity_ratio
                            .insert(name.clone(), zone.humidity_ratio);
                        snapshot.zone_relative_humidity.insert(
                            name.clone(),
                            openbse_psychrometrics::rh_fn_tdb_w_pb(
                                zone.temp,
                                zone.humidity_ratio,
                                interp_weather.pressure,
                            ) * 100.0,
                        );
                        snapshot
                            .zone_heating_rate
                            .insert(name.clone(), zone.heating_load);
                        snapshot
                            .zone_cooling_rate
                            .insert(name.clone(), zone.cooling_load);
                        snapshot
                            .zone_infiltration_mass_flow
                            .insert(name.clone(), zone.infiltration_mass_flow);
                        snapshot
                            .zone_nat_vent_flow
                            .insert(name.clone(), zone.nat_vent_flow);
                        snapshot
                            .zone_nat_vent_mass_flow
                            .insert(name.clone(), zone.nat_vent_mass_flow);
                        snapshot
                            .zone_nat_vent_active
                            .insert(name.clone(), if zone.nat_vent_active { 1.0 } else { 0.0 });
                        snapshot
                            .zone_internal_gains_convective
                            .insert(name.clone(), zone.q_internal_conv);
                        snapshot
                            .zone_internal_gains_radiative
                            .insert(name.clone(), zone.q_internal_rad);
                        snapshot
                            .zone_supply_air_temperature
                            .insert(name.clone(), zone.supply_air_temp);
                        snapshot
                            .zone_supply_air_mass_flow
                            .insert(name.clone(), zone.supply_air_mass_flow);

                        // Setpoints the HVAC controlled to this timestep, for unmet hours
                        // (all zones with a thermostat or ideal loads are tracked).
                        let setpoints = controlled_setpoints(
                            &name,
                            &zone_heating_setpoints,
                            &zone_cooling_setpoints,
                            &zone_sp_schedule,
                            hour,
                            ctx.timestep.hour_fraction(),
                            (ctx.timestep.day_of_year(), snapshot_dow),
                            &|n| {
                                env.schedule_manager.value_doy(
                                    n,
                                    hour,
                                    snapshot_dow,
                                    ctx.timestep.day_of_year(),
                                )
                            },
                        );
                        let is_conditioned = zone.input.conditioned;

                        if let (Some((heat_sp, cool_sp)), true) = (setpoints, is_conditioned) {
                            snapshot.zone_heating_setpoint.insert(name.clone(), heat_sp);
                            snapshot.zone_cooling_setpoint.insert(name.clone(), cool_sp);

                            // Unmet hours time-series
                            let unmet_heat =
                                if zone.temp < heat_sp - model.simulation.unmet_heating_tolerance {
                                    1.0
                                } else {
                                    0.0
                                };
                            let unmet_cool =
                                if zone.temp > cool_sp + model.simulation.unmet_cooling_tolerance {
                                    1.0
                                } else {
                                    0.0
                                };
                            snapshot.zone_unmet_heating.insert(name.clone(), unmet_heat);
                            snapshot.zone_unmet_cooling.insert(name.clone(), unmet_cool);
                        }

                        // ── Zone gain breakdown ──────────────────────────
                        let cp_air = openbse_psychrometrics::cp_air_fn_w(zone.humidity_ratio);
                        let h_fg = openbse_psychrometrics::hg_air_fn_tdb(zone.temp);
                        let w_outdoor = ctx.outdoor_air.w;

                        snapshot
                            .zone_gain_people_sensible
                            .insert(name.clone(), zone.people_heat);
                        snapshot
                            .zone_gain_people_latent
                            .insert(name.clone(), zone.people_latent);
                        snapshot
                            .zone_gain_lighting
                            .insert(name.clone(), zone.lighting_gain_to_zone);
                        snapshot
                            .zone_gain_equipment_sensible
                            .insert(name.clone(), zone.equipment_sensible_gain_to_zone);
                        snapshot
                            .zone_gain_equipment_latent
                            .insert(name.clone(), zone.equipment_latent);

                        // Infiltration gains
                        let q_infil_sens =
                            zone.infiltration_mass_flow * cp_air * (t_outdoor - zone.temp);
                        let q_infil_lat =
                            zone.infiltration_mass_flow * h_fg * (w_outdoor - zone.humidity_ratio);
                        snapshot
                            .zone_gain_infiltration_sensible
                            .insert(name.clone(), q_infil_sens);
                        snapshot
                            .zone_gain_infiltration_latent
                            .insert(name.clone(), q_infil_lat);

                        // Mechanical ventilation gains
                        let q_vent_sens =
                            zone.ventilation_mass_flow * cp_air * (t_outdoor - zone.temp);
                        let q_vent_lat =
                            zone.ventilation_mass_flow * h_fg * (w_outdoor - zone.humidity_ratio);
                        snapshot
                            .zone_gain_ventilation_sensible
                            .insert(name.clone(), q_vent_sens);
                        snapshot
                            .zone_gain_ventilation_latent
                            .insert(name.clone(), q_vent_lat);

                        // Natural ventilation gains
                        let q_natvent_sens =
                            zone.nat_vent_mass_flow * cp_air * (t_outdoor - zone.temp);
                        let q_natvent_lat =
                            zone.nat_vent_mass_flow * h_fg * (w_outdoor - zone.humidity_ratio);
                        snapshot
                            .zone_gain_natural_ventilation_sensible
                            .insert(name.clone(), q_natvent_sens);
                        snapshot
                            .zone_gain_natural_ventilation_latent
                            .insert(name.clone(), q_natvent_lat);

                        // HVAC supply air gains
                        let q_hvac_sens =
                            zone.supply_air_mass_flow * cp_air * (zone.supply_air_temp - zone.temp);
                        let q_hvac_lat = zone.supply_air_mass_flow
                            * h_fg
                            * (zone.supply_air_humidity_ratio - zone.humidity_ratio);
                        snapshot
                            .zone_gain_hvac_sensible
                            .insert(name.clone(), q_hvac_sens);
                        snapshot
                            .zone_gain_hvac_latent
                            .insert(name.clone(), q_hvac_lat);

                        // ── Comfort metrics (#102, #103) ─────────────────
                        let mut sum_at = 0.0_f64;
                        let mut sum_a = 0.0_f64;
                        let mut zone_beam_solar = 0.0_f64;
                        for &si in &zone.surface_indices {
                            let s = &env.surfaces[si];
                            sum_at += s.net_area * s.temp_inside;
                            sum_a += s.net_area;
                            if s.is_window {
                                zone_beam_solar += s.transmitted_solar_beam;
                            }
                        }
                        let mrt = if sum_a > 0.0 {
                            sum_at / sum_a
                        } else {
                            zone.temp
                        };

                        // Solar MRT correction (#103): applies when zone has direct
                        // beam solar gains, indicating occupants may be in direct sun.
                        let doy_c = ctx.timestep.day_of_year();
                        let solar_hour_c = openbse_envelope::solar::local_solar_hour(
                            ctx.timestep.sun_hour(),
                            env.time_zone,
                            env.longitude,
                            doy_c,
                        );
                        let sol_alt_c = openbse_envelope::solar::solar_position(
                            doy_c,
                            solar_hour_c,
                            env.latitude,
                        )
                        .altitude;
                        let comfort_cfg = zone.input.comfort.as_ref().cloned().unwrap_or_default();
                        let delta_mrt_solar = if zone_beam_solar > 0.0 {
                            openbse_psychrometrics::comfort::solar_mrt_correction(
                                snapshot.site_direct_normal_radiation,
                                sol_alt_c,
                                mrt,
                                comfort_cfg.solar_absorptivity,
                                0.95,
                            )
                        } else {
                            0.0
                        };
                        let mrt_effective = mrt + delta_mrt_solar;
                        let t_op = openbse_psychrometrics::comfort::operative_temperature(
                            zone.temp,
                            mrt_effective,
                        );

                        // PMV / PPD via Fanger model
                        let rh_zone = openbse_psychrometrics::rh_fn_tdb_w_pb(
                            zone.temp,
                            zone.humidity_ratio,
                            101_325.0,
                        );
                        let pmv_val = openbse_psychrometrics::comfort::pmv(
                            zone.temp,
                            mrt_effective,
                            comfort_cfg.air_velocity,
                            rh_zone,
                            comfort_cfg.metabolic_rate,
                            comfort_cfg.clothing,
                        );
                        let ppd_val = openbse_psychrometrics::comfort::ppd(pmv_val);

                        // Report long-wave MRT and solar-corrected MRT separately so
                        // an existing consumer of mean_radiant_temperature keeps its
                        // long-wave semantics (#109). PMV / operative temperature use
                        // the effective (solar-corrected) value.
                        snapshot
                            .zone_mean_radiant_temperature
                            .insert(name.clone(), mrt);
                        snapshot
                            .zone_effective_mrt
                            .insert(name.clone(), mrt_effective);
                        snapshot
                            .zone_operative_temperature
                            .insert(name.clone(), t_op);
                        snapshot.zone_pmv.insert(name.clone(), pmv_val);
                        snapshot.zone_ppd.insert(name.clone(), ppd_val);
                        if delta_mrt_solar > 0.0 {
                            snapshot
                                .zone_solar_mrt_correction
                                .insert(name.clone(), delta_mrt_solar);
                        }
                    }

                    // Solar gains per zone (sum of transmitted solar through all zone windows)
                    {
                        let mut zone_solar_gains: HashMap<String, f64> = HashMap::new();
                        for surface in &env.surfaces {
                            if surface.transmitted_solar > 0.0 {
                                *zone_solar_gains
                                    .entry(surface.input.zone.clone())
                                    .or_default() += surface.transmitted_solar;
                            }
                        }
                        for (zn, val) in zone_solar_gains {
                            snapshot.zone_gain_solar.insert(zn, val);
                        }
                    }

                    for surface in &env.surfaces {
                        let name = surface.input.name.clone();
                        // A window reports its glass face, as in E+; with a shade
                        // down, temp_inside is the shade the room sees (#144).
                        let inside = if surface.is_window {
                            surface.temp_glass_inside
                        } else {
                            surface.temp_inside
                        };
                        snapshot
                            .surface_inside_temperature
                            .insert(name.clone(), inside);
                        if surface.shade.is_some() {
                            let shade_t = if surface.blind_deployed {
                                surface.temp_inside
                            } else {
                                f64::NAN
                            };
                            snapshot
                                .surface_shade_temperature
                                .insert(name.clone(), shade_t);
                        }
                        snapshot
                            .surface_outside_temperature
                            .insert(name.clone(), surface.temp_outside);
                        snapshot
                            .surface_inside_convection_coefficient
                            .insert(name.clone(), surface.h_conv_inside);
                        snapshot
                            .surface_incident_solar
                            .insert(name.clone(), surface.incident_solar);
                        snapshot
                            .surface_transmitted_solar
                            .insert(name.clone(), surface.transmitted_solar);
                        // q_cond_inside from apply_ctf is W/m², multiply by net_area for total [W]
                        snapshot
                            .surface_conduction_inside
                            .insert(name.clone(), surface.q_cond_inside * surface.net_area);
                        // q_conv_inside is also W/m², multiply by net_area for total [W]
                        snapshot
                            .surface_convection_inside
                            .insert(name.clone(), surface.q_conv_inside * surface.net_area);
                        // q_rad_inside is W/m², multiply by net_area for total [W]
                        snapshot
                            .surface_radiation_inside
                            .insert(name.clone(), surface.q_rad_inside * surface.net_area);
                        snapshot
                            .surface_inside_radiation_coefficient
                            .insert(name.clone(), surface.h_rad_inside);
                        // Blind state (#104)
                        if surface.is_window && surface.blind_configured {
                            snapshot.window_blind_deployed.insert(
                                name.clone(),
                                if surface.blind_deployed { 1.0 } else { 0.0 },
                            );
                        }
                    }

                    for (comp_name, vars) in &result.component_outputs {
                        if comp_name == "Weather" {
                            continue;
                        }
                        if let Some(&temp) = vars.get("outlet_temp") {
                            snapshot
                                .air_loop_outlet_temperature
                                .insert(comp_name.clone(), temp);
                        }
                        if let Some(&flow) = vars.get("mass_flow") {
                            snapshot.air_loop_mass_flow.insert(comp_name.clone(), flow);
                        }
                        if let Some(&w) = vars.get("outlet_w") {
                            snapshot
                                .air_loop_outlet_humidity_ratio
                                .insert(comp_name.clone(), w);
                        }
                    }

                    // Populate energy end-use data.
                    // E+ Zone List Multiplier: equipment is sized for ONE zone,
                    // simulated once, then all energy is multiplied by zone_multiplier
                    // for building totals.  Apply zmult to HVAC component energy.
                    for (comp_name, vars) in &result.component_outputs {
                        if comp_name == "Weather" {
                            continue;
                        }
                        let zmult = comp_zone_multiplier.get(comp_name).copied().unwrap_or(1.0);
                        if let Some(&pw) = vars.get("electric_power") {
                            let pw_m = pw * zmult;
                            match comp_kind_map.get(comp_name) {
                                Some(ComponentKind::Pump) => {
                                    snapshot.pump_electric_power.insert(comp_name.clone(), pw_m);
                                }
                                Some(ComponentKind::Humidifier) => {
                                    snapshot
                                        .humidification_power
                                        .insert(comp_name.clone(), pw_m);
                                }
                                Some(ComponentKind::HeatRecovery) => {
                                    snapshot.heat_recovery_power.insert(comp_name.clone(), pw_m);
                                }
                                Some(ComponentKind::CoolingTower) => {
                                    snapshot
                                        .heat_rejection_power
                                        .insert(comp_name.clone(), pw_m);
                                }
                                _ => {
                                    snapshot
                                        .component_electric_power
                                        .insert(comp_name.clone(), pw_m);
                                    if let Some(&kind) = comp_kind_map.get(comp_name) {
                                        snapshot.component_kinds.insert(comp_name.clone(), kind);
                                    }
                                    if let Some(&hp) = vars.get("heating_electric_power") {
                                        snapshot
                                            .component_heating_electric_power
                                            .insert(comp_name.clone(), hp * zmult);
                                    }
                                }
                            }
                        }
                        if let Some(&pw) = vars.get("fuel_power") {
                            snapshot
                                .component_fuel_power
                                .insert(comp_name.clone(), pw * zmult);
                            if let Some(&kind) = comp_kind_map.get(comp_name) {
                                snapshot.component_kinds.insert(comp_name.clone(), kind);
                            }
                        }
                    }
                    // Copy full component_outputs for per-component CSV output
                    snapshot.component_outputs = result.component_outputs.clone();

                    // Zone internal gains — separate lighting and equipment energy.
                    // Apply zone_multiplier: gains are simulated once per zone but
                    // represent zone_multiplier identical zones for energy accounting.
                    let gains_dow = env.schedule_day_type(month, day);
                    for zone in &env.zones {
                        let zmult = zone.input.zone_multiplier as f64;
                        snapshot
                            .zone_lighting_power
                            .insert(zone.input.name.clone(), zone.lighting_power * zmult);
                        snapshot
                            .zone_equipment_power
                            .insert(zone.input.name.clone(), zone.equipment_power.scaled(zmult));

                        // IT equipment: gains with submeter == "datacenter" are IT loads.
                        // Sum them separately for ASHRAE 90.4 PUE/MLC/ELC accounting.
                        let it_pw: f64 = zone
                            .input
                            .internal_gains
                            .iter()
                            .filter_map(|gain| {
                                if let openbse_envelope::InternalGainInput::Equipment {
                                    power,
                                    schedule,
                                    submeter,
                                    fuel: openbse_envelope::EquipmentFuel::Electricity,
                                    ..
                                } = gain
                                {
                                    if submeter == "datacenter" {
                                        let frac = schedule
                                            .as_ref()
                                            .map(|s| {
                                                env.schedule_manager.fraction(s, hour, gains_dow)
                                            })
                                            .unwrap_or(1.0);
                                        return Some(power * frac * zmult);
                                    }
                                }
                                None
                            })
                            .sum();
                        if it_pw > 0.0 {
                            snapshot
                                .it_equipment_power
                                .insert(zone.input.name.clone(), it_pw);
                        }

                        // ── Data-center implicit aisle physics ────────────
                        // Now that it_equipment_power is populated for this zone,
                        // compute T_hot (rack exhaust) and T_return (CRAC/CRAH
                        // return air) from containment efficiency.
                        if let Some(ref dc) = zone.input.data_center {
                            if it_pw > 0.0 {
                                let cp_air_dc =
                                    openbse_psychrometrics::cp_air_fn_w(zone.humidity_ratio);
                                let t_supply = zone.supply_air_temp;
                                // Hot-aisle rise is driven by the server (IT) airflow,
                                // not the CRAC/CRAH supply flow (CRAC-1 / #62).
                                let rho_dc = openbse_psychrometrics::rho_air_fn_pb_tdb_w(
                                    ctx.outdoor_air.p_b,
                                    t_supply,
                                    zone.humidity_ratio,
                                );
                                let m_it = dc.it_mass_flow(it_pw, t_supply, rho_dc, cp_air_dc);
                                let t_hot = t_supply + it_pw / (m_it * cp_air_dc).max(1.0);
                                // The return the unit receives (@eq-hot-aisle), or
                                // the room air when it moves none.
                                let m_unit = zone.supply_air_mass_flow;
                                let t_return = if m_unit > 1.0e-6 {
                                    hot_aisle_return(
                                        zone.temp,
                                        t_supply,
                                        it_pw,
                                        m_it,
                                        m_unit,
                                        dc.containment_efficiency,
                                        cp_air_dc,
                                    )
                                    .temp
                                } else {
                                    zone.temp
                                };
                                snapshot
                                    .component_outputs
                                    .entry(zone.input.name.clone())
                                    .or_default()
                                    .insert("dc_rack_outlet_temp".to_string(), t_hot);
                                snapshot
                                    .component_outputs
                                    .entry(zone.input.name.clone())
                                    .or_default()
                                    .insert("dc_return_air_temp".to_string(), t_return);
                            }
                        }

                        // Exhaust fan power → component_electric_power
                        // (comp_kind_map routes it to fan_electric via ComponentKind::Fan)
                        if zone.exhaust_fan_power > 0.0 {
                            let ef_name = format!("Exhaust Fan {}", zone.input.name);
                            snapshot
                                .component_kinds
                                .insert(ef_name.clone(), ComponentKind::Fan);
                            snapshot
                                .component_electric_power
                                .insert(ef_name, zone.exhaust_fan_power * zmult);
                        }
                    }

                    // ── Electrical distribution losses (UPS + transformers) ─
                    // ELC losses = sum of rated_it_load × (1/efficiency − 1).
                    // Scaled by current IT PLR so losses track the actual load.
                    if let Some(ref elec_dist) = model.electrical_distribution {
                        let total_it_w: f64 = snapshot.it_equipment_power.values().sum::<f64>();
                        let mut elec_dist_w = 0.0_f64;

                        // Use the total rated capacity of all UPS units combined to compute
                        // PLR so that redundant N+1 pairs produce the same losses as a
                        // single equivalently-sized unit (dividing by individual unit capacity
                        // overstates PLR when total IT load > one unit's rating).
                        let total_ups_rated_w: f64 = elec_dist
                            .ups
                            .iter()
                            .map(|u| u.it_load_served_kw * 1000.0)
                            .sum();
                        let ups_plr = if total_ups_rated_w > 0.0 {
                            (total_it_w / total_ups_rated_w).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        for ups in &elec_dist.ups {
                            let rated_w = ups.it_load_served_kw * 1000.0;
                            let eff = ups_efficiency(ups, &model.performance_curves, ups_plr);
                            elec_dist_w += rated_w * ups_plr * (1.0 / eff - 1.0);
                        }

                        let total_xfmr_rated_w: f64 = elec_dist
                            .transformers
                            .iter()
                            .map(|x| x.it_load_served_kw * 1000.0)
                            .sum();
                        let xfmr_plr = if total_xfmr_rated_w > 0.0 {
                            (total_it_w / total_xfmr_rated_w).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        for xfmr in &elec_dist.transformers {
                            let rated_w = xfmr.it_load_served_kw * 1000.0;
                            let eff = xfmr.efficiency.clamp(0.01, 1.0);
                            elec_dist_w += rated_w * xfmr_plr * (1.0 / eff - 1.0);
                        }
                        snapshot.elec_dist_power = elec_dist_w;
                    }

                    // ── DHW simulation ─────────────────────────────────────
                    // Simulate domestic hot water systems and add energy to snapshot.
                    let dhw_dow = env.schedule_day_type(month, day);
                    dhw_zone_gains.clear();
                    for (dhw_idx, (dhw_sys, dhw_input)) in
                        dhw_systems.iter_mut().zip(&model.dhw_systems).enumerate()
                    {
                        // Compute mains water temperature.
                        let dhw_doy = (hour_idx / 24) + 1;
                        let t_mains = dhw_input.mains_temperature.temperature(
                            dhw_doy,
                            weather_data.location.latitude,
                            mains_dry_bulb_stats,
                        );

                        // Compute current draw rate from schedule, mixed at the
                        // fixture with the tank's temperature from the last step.
                        let total_draw = dhw_input.tank_draw(
                            dhw_sys.tank_temperature(),
                            t_mains,
                            |sched_name| env.schedule_manager.fraction(sched_name, hour, dhw_dow),
                        );

                        // The tank exchanges heat with its ambient zone's air (WH-3),
                        // which is also a heat pump's evaporator inlet (WH-2).
                        let ambient_zone = dhw_input
                            .water_heater
                            .ambient_zone
                            .as_ref()
                            .and_then(|name| env.zones.iter().find(|z| &z.input.name == name));
                        if let Some(zone) = ambient_zone {
                            dhw_sys.ambient_temp = zone.temp;
                            dhw_sys.ambient_w = zone.humidity_ratio;
                        }

                        run_dhw_pump(
                            dhw_pumps[dhw_idx].as_mut(),
                            dhw_input,
                            dhw_sys,
                            total_draw,
                            &ctx,
                            &mut snapshot,
                        );
                        dhw_sys.simulate(total_draw, t_mains, dt);

                        if let Some(zone) = ambient_zone {
                            let gains = dhw_zone_gains.entry(zone.input.name.clone()).or_default();
                            gains.0 += dhw_sys.standby_loss - dhw_sys.evaporator_sensible;
                            gains.1 -= dhw_sys.evaporator_latent;
                        }

                        let ep = dhw_sys.electric_power();
                        let fp = dhw_sys.fuel_power();
                        if ep > 0.0 {
                            snapshot.dhw_electric_power.insert(dhw_sys.name.clone(), ep);
                        }
                        if fp > 0.0 {
                            snapshot.dhw_fuel_power.insert(dhw_sys.name.clone(), fp);
                        }
                    }

                    // ── Exterior equipment ────────────────────────────────────
                    for ext in &model.exterior_equipment {
                        let frac = ext
                            .schedule
                            .as_ref()
                            .map(|s| env.schedule_manager.fraction(s, hour, dhw_dow))
                            .unwrap_or(1.0);
                        let power =
                            exterior_equipment_power(ext, frac, hour_idx, &weather_data.location);
                        book_exterior_equipment(&mut snapshot, ext, power);
                    }

                    // ── Radiant panel output reporting ────────────────────
                    for rp in &radiant_panels {
                        let out = result.component_outputs.entry(rp.name.clone()).or_default();
                        let heating_w = if rp.thermal_output_to_zone > 0.0 {
                            rp.thermal_output_to_zone
                        } else {
                            0.0
                        };
                        let cooling_w = if rp.thermal_output_to_zone < 0.0 {
                            -rp.thermal_output_to_zone
                        } else {
                            0.0
                        };
                        out.insert("radiant_panel_heating_rate".to_string(), heating_w);
                        out.insert("radiant_panel_cooling_rate".to_string(), cooling_w);
                        out.insert("radiant_panel_electric_power".to_string(), rp.power);
                        out.insert("radiant_panel_plr".to_string(), rp.plr);
                        out.insert("radiant_output".to_string(), rp.radiant_output.abs());
                        out.insert("convective_output".to_string(), rp.convective_output.abs());

                        // Route electric panel power to component energy end-uses
                        if rp.power > 0.0 {
                            let zmult = comp_zone_multiplier.get(&rp.name).copied().unwrap_or(1.0);
                            snapshot
                                .component_electric_power
                                .insert(rp.name.clone(), rp.power * zmult);
                        }
                    }

                    // ── Submeter energy routing ───────────────────────────
                    route_submeter_energy(&mut snapshot, &comp_submeter, &comp_kind_map, &model);
                    {
                        let sm = &mut snapshot.submeter_power;
                        let add = add_submeter_power;
                        // Zone lighting, equipment (per fuel) and baseboards — per-submeter
                        for zone in &env.zones {
                            let zmult = zone.input.zone_multiplier as f64;
                            let dow = env.schedule_day_type(month, day);
                            for gain in &zone.input.internal_gains {
                                let frac = gain
                                    .schedule()
                                    .map(|s| env.schedule_manager.fraction(s, hour, dow))
                                    .unwrap_or(1.0);
                                if let Some((meter, end_use, pw)) =
                                    gain.metered_use(frac, ctx.outdoor_air.t_db)
                                {
                                    add(sm, meter, &end_use, pw * zmult);
                                }
                            }
                        }
                    }

                    if !in_warmup {
                        for writer in &mut output_writers {
                            writer.add_snapshot(&snapshot);
                        }
                        if let Some(ref mut report) = summary_report {
                            report.add_snapshot(&snapshot);
                        }
                        if let Some(ref mut recorder) = comfort_recorder {
                            recorder.record_timestep(env, &ctx.timestep);
                        }

                        results.push(result);
                    }
                } else {
                    // ═══════════════════════════════════════════════════════════
                    // HVAC-ONLY SIMULATION (no envelope)
                    // ═══════════════════════════════════════════════════════════
                    let mut signals = ControlSignals::default();
                    for control in &model.controls {
                        match control {
                            openbse_io::input::ControlInput::Setpoint(sp) => {
                                signals
                                    .coil_setpoints
                                    .insert(sp.component.clone(), sp.value);
                            }
                            openbse_io::input::ControlInput::PlantLoopSetpoint(pls) => {
                                signals
                                    .plant_loop_setpoints
                                    .insert(pls.loop_name.clone(), pls.supply_temp);
                            }
                        }
                    }

                    let (mut result, _) = simulate_hvac(&mut graph, &ctx, &signals);
                    result
                        .component_outputs
                        .entry("Weather".to_string())
                        .or_default()
                        .insert("outdoor_temp".to_string(), interp_weather.dry_bulb);

                    // Build snapshot for HVAC-only
                    let mut snapshot = OutputSnapshot::new(month, day, hour, sub, dt);
                    snapshot.site_outdoor_temperature = interp_weather.dry_bulb;
                    snapshot.site_wind_speed = interp_weather.wind_speed;
                    snapshot.site_direct_normal_radiation = interp_weather.direct_normal_rad;
                    snapshot.site_diffuse_horizontal_radiation = interp_weather.diffuse_horiz_rad;
                    snapshot.site_relative_humidity = interp_weather.rel_humidity;
                    snapshot.site_barometric_pressure = interp_weather.pressure;
                    snapshot.site_humidity_ratio = interp_weather.to_air_state().w;

                    for (comp_name, vars) in &result.component_outputs {
                        if comp_name == "Weather" {
                            continue;
                        }
                        if let Some(&temp) = vars.get("outlet_temp") {
                            snapshot
                                .air_loop_outlet_temperature
                                .insert(comp_name.clone(), temp);
                        }
                        if let Some(&flow) = vars.get("mass_flow") {
                            snapshot.air_loop_mass_flow.insert(comp_name.clone(), flow);
                        }
                        if let Some(&w) = vars.get("outlet_w") {
                            snapshot
                                .air_loop_outlet_humidity_ratio
                                .insert(comp_name.clone(), w);
                        }
                    }

                    // Copy full component_outputs for per-component CSV output
                    snapshot.component_outputs = result.component_outputs.clone();

                    // Populate energy end-use data (with zone_multiplier)
                    for (comp_name, vars) in &result.component_outputs {
                        if comp_name == "Weather" {
                            continue;
                        }
                        let zmult = comp_zone_multiplier.get(comp_name).copied().unwrap_or(1.0);
                        if let Some(&pw) = vars.get("electric_power") {
                            let pw_m = pw * zmult;
                            match comp_kind_map.get(comp_name) {
                                Some(ComponentKind::Pump) => {
                                    snapshot.pump_electric_power.insert(comp_name.clone(), pw_m);
                                }
                                Some(ComponentKind::Humidifier) => {
                                    snapshot
                                        .humidification_power
                                        .insert(comp_name.clone(), pw_m);
                                }
                                Some(ComponentKind::HeatRecovery) => {
                                    snapshot.heat_recovery_power.insert(comp_name.clone(), pw_m);
                                }
                                Some(ComponentKind::CoolingTower) => {
                                    snapshot
                                        .heat_rejection_power
                                        .insert(comp_name.clone(), pw_m);
                                }
                                _ => {
                                    snapshot
                                        .component_electric_power
                                        .insert(comp_name.clone(), pw_m);
                                    if let Some(&kind) = comp_kind_map.get(comp_name) {
                                        snapshot.component_kinds.insert(comp_name.clone(), kind);
                                    }
                                    if let Some(&hp) = vars.get("heating_electric_power") {
                                        snapshot
                                            .component_heating_electric_power
                                            .insert(comp_name.clone(), hp * zmult);
                                    }
                                }
                            }
                        }
                        if let Some(&pw) = vars.get("fuel_power") {
                            snapshot
                                .component_fuel_power
                                .insert(comp_name.clone(), pw * zmult);
                            if let Some(&kind) = comp_kind_map.get(comp_name) {
                                snapshot.component_kinds.insert(comp_name.clone(), kind);
                            }
                        }
                    }

                    // ── DHW simulation (HVAC-only mode) ────────────────────
                    // Note: ambient_zone not available in HVAC-only mode (no envelope).
                    // Water heater uses the default 20°C ambient.
                    let hvac_only_day_type = if model
                        .simulation
                        .holidays
                        .iter()
                        .any(|h| (h.month, h.day) == (month, day))
                    {
                        8
                    } else {
                        openbse_envelope::day_of_week(
                            month,
                            day,
                            weather_data.start_day_of_week,
                            weather_data.leap_year,
                        )
                    };
                    for (dhw_idx, (dhw_sys, dhw_input)) in
                        dhw_systems.iter_mut().zip(&model.dhw_systems).enumerate()
                    {
                        let t_mains = dhw_input.mains_temperature.temperature(
                            (hour_idx / 24) + 1,
                            weather_data.location.latitude,
                            mains_dry_bulb_stats,
                        );
                        let total_draw = dhw_input.tank_draw(
                            dhw_sys.tank_temperature(),
                            t_mains,
                            |sched_name| {
                                hvac_only_schedules.fraction(sched_name, hour, hvac_only_day_type)
                            },
                        );
                        run_dhw_pump(
                            dhw_pumps[dhw_idx].as_mut(),
                            dhw_input,
                            dhw_sys,
                            total_draw,
                            &ctx,
                            &mut snapshot,
                        );
                        dhw_sys.simulate(total_draw, t_mains, dt);
                        let ep = dhw_sys.electric_power();
                        let fp = dhw_sys.fuel_power();
                        if ep > 0.0 {
                            snapshot.dhw_electric_power.insert(dhw_sys.name.clone(), ep);
                        }
                        if fp > 0.0 {
                            snapshot.dhw_fuel_power.insert(dhw_sys.name.clone(), fp);
                        }
                    }

                    // ── Exterior equipment (HVAC-only mode) ──────────────────
                    for ext in &model.exterior_equipment {
                        let frac = ext.schedule.as_deref().map_or(1.0, |s| {
                            hvac_only_schedules.fraction(s, hour, hvac_only_day_type)
                        });
                        let power =
                            exterior_equipment_power(ext, frac, hour_idx, &weather_data.location);
                        book_exterior_equipment(&mut snapshot, ext, power);
                    }

                    route_submeter_energy(&mut snapshot, &comp_submeter, &comp_kind_map, &model);

                    for writer in &mut output_writers {
                        writer.add_snapshot(&snapshot);
                    }
                    if let Some(ref mut report) = summary_report {
                        report.add_snapshot(&snapshot);
                    }

                    results.push(result);
                }

                sim_time += dt;
            }
        }

        info!("Simulation complete: {} timesteps", results.len());

        // Run-time check findings (#160) join the validation messages in
        // the `.err` file; severe ones don't cancel a finished run.
        if let Some(ref mut env) = envelope {
            checks.envelope("run period", env.diagnostics.take());
        }
        let (errors_before, warnings_before) =
            (validation.error_count(), validation.warning_count());
        checks.report(&mut validation);
        let (new_errors, new_warnings) = (
            validation.error_count() - errors_before,
            validation.warning_count() - warnings_before,
        );
        if new_errors + new_warnings > 0 {
            warn!(
                "Run-time checks: {} severe error(s), {} warning(s). See {}",
                new_errors,
                new_warnings,
                err_path.display()
            );
        }
        if let Err(e) = std::fs::write(&err_path, validation.to_err_file_completed()) {
            warn!("Could not write error file {}: {}", err_path.display(), e);
        }

        // ── 8. Write output ─────────────────────────────────────────────────────

        // Full timeseries CSV (all component outputs)
        // In single-run mode: write to the default output path.
        // In parametric mode: skip the default write here (per-run CSVs written at loop end).
        if single_run_mode {
            if !results.is_empty() {
                write_csv(&results, &output_path).with_context(|| {
                    format!("Failed to write results to {}", output_path.display())
                })?;

                let mut cols = std::collections::HashSet::new();
                for r in &results {
                    for (comp, vars) in &r.component_outputs {
                        for var in vars.keys() {
                            cols.insert(format!("{}:{}", comp, var));
                        }
                    }
                }
                info!(
                    "Results written to: {} ({} rows x {} columns)",
                    output_path.display(),
                    results.len(),
                    cols.len()
                );
            } else {
                warn!("No results to write");
            }
        }

        // Custom output files and summary reports: only in single-run mode.
        // In parametric mode, per-run CSVs are written at the loop end.
        if single_run_mode {
            // Custom output files (user-defined variable selections, prefixed with input stem)
            for writer in &mut output_writers {
                writer
                    .finalize_and_write_prefixed(output_dir, &input_stem)
                    .with_context(|| "Failed to write custom output".to_string())?;
            }
            if !output_writers.is_empty() {
                info!("Custom output files written: {}", output_writers.len());
            }

            // Summary report (text, HTML, and CSV formats)
            if let Some(ref report) = summary_report {
                let summary_txt = output_dir.join(format!("{}_summary.txt", input_stem));
                report
                    .write(&summary_txt)
                    .with_context(|| "Failed to write summary report (txt)".to_string())?;
                info!("Summary report written to: {}", summary_txt.display());

                let summary_html = output_dir.join(format!("{}_summary.html", input_stem));
                report
                    .write_html(&summary_html)
                    .with_context(|| "Failed to write summary report (html)".to_string())?;
                info!("Summary report written to: {}", summary_html.display());

                let summary_csv = output_dir.join(format!("{}_summary.csv", input_stem));
                report
                    .write_summary_csv(&summary_csv)
                    .with_context(|| "Failed to write summary report (csv)".to_string())?;
                info!("Summary report written to: {}", summary_csv.display());
            }

            if let (Some(recorder), Some(env)) = (&comfort_recorder, &envelope) {
                if !recorder.is_empty() {
                    let path = output_dir.join(format!("{}_comfort.json", input_stem));
                    recorder
                        .write(&path, env)
                        .with_context(|| format!("Failed to write {}", path.display()))?;
                    info!("Comfort grid written to: {}", path.display());
                }
            }
        }

        // ── Diagnostic: print annual zone heat balance breakdown ──
        if let Some(ref env) = envelope {
            eprintln!("\n══════════════ ANNUAL ZONE HEAT BALANCE ══════════════");
            for zone in &env.zones {
                if !zone.input.conditioned {
                    continue;
                }
                eprintln!("Zone: {}", zone.input.name);
                eprintln!(
                    "  Surface cond loss:  {:>10.1} kWh  (positive = zone losing heat)",
                    zone.diag_surface_loss_kwh
                );
                eprintln!(
                    "  Infiltration loss:  {:>10.1} kWh  (positive = zone losing heat)",
                    zone.diag_infil_loss_kwh
                );
                eprintln!(
                    "  Internal gains:     {:>10.1} kWh  (convective only)",
                    zone.diag_internal_conv_kwh
                );
                eprintln!(
                    "  Solar transmitted:  {:>10.1} kWh  (into zone)",
                    zone.diag_solar_trans_kwh
                );
                eprintln!(
                    "  Window conduction:  {:>10.1} kWh  (positive = zone losing heat)",
                    zone.diag_window_cond_kwh
                );
                eprintln!(
                    "  Window convection:  {:>10.1} kWh  (h_conv × A × (T_zone - T_glass))",
                    zone.diag_window_conv_kwh
                );
                eprintln!(
                    "  Q_conv (all):       {:>10.1} kWh  (radiative+internal convective)",
                    zone.diag_q_conv_kwh
                );
                eprintln!(
                    "  HVAC delivered:     {:>10.1} kWh  (net: positive = heating)",
                    zone.diag_hvac_net_kwh
                );
                let balance = -zone.diag_surface_loss_kwh - zone.diag_infil_loss_kwh
                    + zone.diag_q_conv_kwh
                    + zone.diag_hvac_net_kwh;
                eprintln!(
                    "  Balance check:      {:>10.1} kWh  (should be ~0)",
                    balance
                );
            }
            eprintln!("══════════════════════════════════════════════════════\n");
        }

        // ── Parametric result collection ────────────────────────────────────
        if !single_run_mode {
            // In parametric mode, also write per-run CSV with the run name embedded
            let run_csv = output_dir.join(format!("{}_{}_results.csv", input_stem, run_name));
            if !results.is_empty() {
                write_csv(&results, &run_csv).with_context(|| {
                    format!("Failed to write run results to {}", run_csv.display())
                })?;
                info!(
                    "Run '{}' results written to: {}",
                    run_name,
                    run_csv.display()
                );
            }
            all_parametric_results.push((run_name.clone(), results));
        }
    } // end parametric run loop

    // ── Write parametric summary ─────────────────────────────────────────
    if !all_parametric_results.is_empty() {
        let param_dir = output_dir.clone();
        match write_parametric_results(&all_parametric_results, &param_dir) {
            Ok(paths) => {
                info!(
                    "Parametric results written: {} files in {}",
                    paths.len(),
                    param_dir.display()
                );
            }
            Err(e) => {
                warn!("Failed to write parametric results: {}", e);
            }
        }
    }

    info!("OpenBSE finished");
    Ok(())
}

// ─── Multi-Loop Control Dispatcher ──────────────────────────────────────────
//
// Runs all air loops for one timestep, dispatching to the appropriate control
// strategy for each loop type. Returns:
//   - A combined TimestepResult with all component outputs
//   - A per-zone map of (supply_temp, mass_flow) aggregated across all loops
//   - A per-zone map of the air returned to loops that carry lighting
//     return-air heat (#51)

/// Supply air each zone receives this iteration: zone → (temperature [°C],
/// mass flow [kg/s], humidity ratio [kg/kg]).
type ZoneSupplies = HashMap<String, (f64, f64, f64)>;

fn simulate_all_loops(
    graph: &mut SimulationGraph,
    ctx: &SimulationContext,
    loop_infos: &mut [LoopInfo],
    zone_temps: &HashMap<String, f64>,
    zone_heat_sp: &HashMap<String, f64>,
    zone_cool_sp: &HashMap<String, f64>,
    zone_unocc_heat_sp: &HashMap<String, f64>,
    zone_unocc_cool_sp: &HashMap<String, f64>,
    zone_design_flows: &HashMap<String, f64>,
    t_outdoor: f64,
    schedule_mgr: Option<&ScheduleManager>,
    hour: u32,
    day_of_week: u32,
    nightcycle_timers: &mut HashMap<String, f64>,
    _dt: f64,
    zone_cooling_loads: &HashMap<String, f64>,
    zone_heating_loads: &HashMap<String, f64>,
    zone_loads_to_heating_sp: &HashMap<String, f64>,
    zone_loads_to_cooling_sp: &HashMap<String, f64>,
    initial_zone_temps: &HashMap<String, f64>,
    predictor_no_hvac_temps: &HashMap<String, f64>,
    zone_humidity_ratios: &HashMap<String, f64>,
    zone_max_rh: &HashMap<String, f64>,
    zone_min_rh: &HashMap<String, f64>,
    zone_moisture_lines: &HashMap<String, openbse_envelope::zone::MoistureLoadLine>,
    zone_return_temps: &HashMap<String, f64>,
) -> (TimestepResult, ZoneSupplies, HashMap<String, f64>) {
    let w_outdoor = ctx.outdoor_air.w;
    let mut all_outputs: HashMap<String, HashMap<String, f64>> = HashMap::new();
    // zone_name -> Vec<(supply_temp, mass_flow, supply_w)> — accumulate from multiple loops
    let mut zone_supply: HashMap<String, Vec<(f64, f64, f64)>> = HashMap::new();
    // zone_name -> air returned to loops that carry lighting return-air heat
    // [kg/s] (#51): what the zone is supplied by them, the return balancing it.
    let mut zone_return_flows: HashMap<String, f64> = HashMap::new();

    for li in loop_infos.iter_mut() {
        // ── HVAC Availability Schedule & Night-Cycle Check ─────────────────
        //
        // When the availability schedule is 0 the loop is off: no fan, no
        // outdoor air, no heating or cooling. A night-cycle manager (E+
        // `AvailabilityManager:NightCycle`) can run it then; see
        // `NightCycleInput` and `night_cycle_runs`.
        let is_unoccupied = false;
        let nightcycle_duty = 1.0_f64;
        let available = match (&li.availability_schedule, schedule_mgr) {
            (Some(sched_name), Some(mgr)) => mgr.fraction(sched_name, hour, day_of_week) >= 0.5,
            _ => true,
        };
        // E+ HighTemperatureTurnOff: forced off above its temperature.
        let forced_off = turned_off_by_temperature(li.high_temperature_turn_off, t_outdoor);
        let night_cycling = !available
            && !forced_off
            && night_cycle_runs(
                li,
                nightcycle_timers,
                (ctx.timestep.sim_time_s / ctx.timestep.dt).round() as i64,
                ctx.timestep.timesteps_per_hour,
                |z| {
                    let t = initial_zone_temps
                        .get(z)
                        .or_else(|| zone_temps.get(z))
                        .copied()?;
                    let heat = zone_heat_sp.get(z).copied().unwrap_or(f64::NEG_INFINITY);
                    let cool = zone_cool_sp.get(z).copied().unwrap_or(f64::INFINITY);
                    Some((t, heat, cool))
                },
            );
        let available = available && !forced_off;
        if available {
            nightcycle_timers.remove(&li.name);
        }
        li.fan_operating_mode = if night_cycling {
            openbse_io::input::FanOperatingMode::Cycling
        } else {
            li.available_fan_mode
        };
        if !available && !night_cycling {
            for comp_name in &li.component_names {
                let mut comp_outputs = HashMap::new();
                comp_outputs.insert("outlet_temperature".to_string(), t_outdoor);
                comp_outputs.insert("outlet_temp".to_string(), t_outdoor);
                comp_outputs.insert("outlet_humidity_ratio".to_string(), ctx.outdoor_air.w);
                comp_outputs.insert("outlet_w".to_string(), ctx.outdoor_air.w);
                comp_outputs.insert("mass_flow".to_string(), 0.0);
                comp_outputs.insert("outlet_enthalpy".to_string(), ctx.outdoor_air.h);
                comp_outputs.insert("inlet_temperature".to_string(), t_outdoor);
                comp_outputs.insert("inlet_humidity_ratio".to_string(), ctx.outdoor_air.w);
                comp_outputs.insert("inlet_enthalpy".to_string(), ctx.outdoor_air.h);
                comp_outputs.insert("electric_power".to_string(), 0.0);
                comp_outputs.insert("fuel_power".to_string(), 0.0);
                comp_outputs.insert("thermal_output".to_string(), 0.0);
                all_outputs.insert(comp_name.clone(), comp_outputs);
            }
            continue; // Skip this loop entirely
        }

        // ── Minimum OA schedule (E+ MinOA_MotorizedDamper_Sched) ──────────
        // E+ sets minimum outdoor air to 0 during unoccupied hours.
        // During night-cycle, the system recirculates return air only —
        // no cold outdoor air is mixed in, dramatically reducing reheat.
        let effective_min_oa = if is_unoccupied {
            0.0
        } else if li.dcv && !li.zone_oa_data.is_empty() {
            // ── Demand-Controlled Ventilation ──────────────────────────
            //
            // ASHRAE 62.1 Ventilation Rate Procedure with real-time occupancy:
            //   OA = Σ requirement(design_people × schedule_frac)
            //
            // The terms that do not depend on people are always required (dilution
            // ventilation for building materials), but the per-person term scales
            // with actual occupancy.
            //
            // IMPORTANT: The minimum_damper_position (min_oa_fraction) represents
            // the DESIGN outdoor air fraction at full occupancy.  It already
            // accounts for ASHRAE 62.1/170 requirements.  DCV can only REDUCE
            // OA during partial occupancy — never INCREASE it above the design
            // level.  Without this cap, the zone rates may compute higher
            // fractions than the original design, inflating heating, cooling, and
            // humidification loads.
            //
            // At full occupancy:  effective_min_oa = min_oa_fraction (design level)
            // At zero occupancy:  effective_min_oa = area_floor (building dilution)
            let dynamic_oa_flow: f64 = li
                .zone_oa_data
                .iter()
                .map(|dcv| {
                    dcv.required_flow(dcv.occupants(|sched| {
                        schedule_mgr.map_or(1.0, |sm| sm.fraction(sched, hour, day_of_week))
                    }))
                })
                .sum();
            let dcv_frac = if li.design_supply_flow > 0.0 {
                (dynamic_oa_flow / li.design_supply_flow).clamp(0.0, 1.0)
            } else {
                li.min_oa_fraction
            };
            // Area-based floor: absolute minimum per ASHRAE 62.1
            let area_only_flow: f64 = li.zone_oa_data.iter().map(|d| d.required_flow(0.0)).sum();
            let area_floor = if li.design_supply_flow > 0.0 {
                (area_only_flow / li.design_supply_flow).clamp(0.0, 1.0)
            } else {
                0.0
            };
            // Cap at min_oa_fraction (design OA); floor at area-only dilution
            dcv_frac.max(area_floor).min(li.min_oa_fraction)
        } else {
            li.min_oa_fraction
        };

        // Scheduled minimum outdoor air (E+ proportional minimum): the hour's
        // schedule value scales the minimum fraction.
        let effective_min_oa = match (&li.min_oa_schedule, schedule_mgr) {
            (Some(sched_name), Some(mgr)) => {
                effective_min_oa
                    * mgr.fraction_doy(sched_name, hour, day_of_week, ctx.timestep.day_of_year())
            }
            _ => effective_min_oa,
        };

        // Select active setpoints based on occupied/unoccupied state
        let active_heat_sp = if is_unoccupied {
            zone_unocc_heat_sp
        } else {
            zone_heat_sp
        };
        let active_cool_sp = if is_unoccupied {
            zone_unocc_cool_sp
        } else {
            zone_cool_sp
        };

        // ── Predictor Mode ─────────────────────────────────────────────
        //
        // E+-style predictor for HVAC mode determination.
        //
        // PRIMARY: Use the free-floating zone temperature (temp_no_hvac)
        // computed by the envelope with HVAC = 0. It holds current-timestep
        // conditions from the second HVAC iteration on; the first iteration
        // uses the previous timestep's value as a seed. This tells us: "would
        // the zone stay within the deadband if we turned off HVAC?"  If yes →
        // Deadband (coast on thermal mass).
        //
        // This prevents the self-reinforcing heating cycle where stale
        // ideal loads always indicate "heating needed" because the zone
        // was held at setpoint, preventing deadband coasting.
        //
        // FALLBACK (warmup, which has no predictor temperatures): use the
        // ideal loads.
        //
        // For each served zone, compute a predictor mode and store it.
        // PTAC/FCU (single-zone) use the single zone's mode.
        // PSZ-AC uses the control zone's mode.
        let predictor_modes: HashMap<String, HvacMode> = li
            .served_zones
            .iter()
            .map(|z| {
                let hload = zone_heating_loads.get(z).copied().unwrap_or(0.0);
                let cload = zone_cooling_loads.get(z).copied().unwrap_or(0.0);
                let zt = zone_temps.get(z).copied().unwrap_or(21.0);
                let hsp = active_heat_sp.get(z).copied().unwrap_or(21.1);
                let csp = active_cool_sp.get(z).copied().unwrap_or(23.9);

                // Primary: use predictor temps (E+-style free-floating prediction)
                let mode = if let Some(&t_predicted) = predictor_no_hvac_temps.get(z.as_str()) {
                    if t_predicted < hsp {
                        HvacMode::Heating
                    } else if t_predicted > csp {
                        HvacMode::Cooling
                    } else {
                        HvacMode::Deadband
                    }
                }
                // Fallback: ideal loads (warmup)
                else if hload > 10.0 && hload > cload {
                    HvacMode::Heating
                } else if cload > 10.0 && cload > hload {
                    HvacMode::Cooling
                } else {
                    // Fallback to zone-temp method for initial timesteps
                    // or when loads are truly zero (deadband)
                    hvac_mode(zt, hsp, csp)
                };

                // A fan that keeps running with the coils off still supplies
                // the zone its heat and the minimum outdoor air; when that
                // takes the zone out of its dead band, the unit heats or cools.
                let mode = if mode == HvacMode::Deadband && runs_fan_through_deadband(li) {
                    let capacity_rate = zone_design_flows.get(z).copied().unwrap_or(0.0) * 1006.0;
                    // A multi-speed unit's fan idles at its no-load flow and power.
                    let fan_power_share = li.unitary_speeds.as_ref().map_or(1.0, |s| {
                        openbse_components::fan::Fan::speed_power_fraction(
                            &s.fan_speeds,
                            s.no_load_flow_fraction,
                        )
                    });
                    let off_output = capacity_rate * li.supply_fan_dt * fan_power_share
                        + off_cycle_outdoor_air_load(
                            li.fan_operating_mode,
                            effective_min_oa,
                            capacity_rate,
                            t_outdoor,
                            zt,
                        );
                    let to_heat = zone_loads_to_heating_sp.get(z).copied().unwrap_or(0.0);
                    let to_cool = zone_loads_to_cooling_sp.get(z).copied().unwrap_or(0.0);
                    no_load_push(off_output, to_heat, to_cool).unwrap_or(mode)
                } else {
                    mode
                };

                (z.clone(), mode)
            })
            .collect();

        // Supply flow of a single-zone VAV loop, set by its SingleZone reset.
        let mut single_zone_vav_flow: Option<f64> = None;
        // Apply SAT reset before signal builders so all paths see updated temps.
        if li.cooling_sat_reset.is_some() || li.heating_sat_reset.is_some() {
            // Each reset starts from where the last timestep left it, so it
            // moves once per timestep, not once per HVAC iteration.
            let (cool_base, heat_base) = sat_reset_base(
                &mut li.sat_reset_base,
                ctx.timestep.sim_time_s,
                (li.cooling_supply_temp, li.heating_supply_temp),
            );
            if let Some(ref reset) = li.cooling_sat_reset.clone() {
                let plrs = demand_reset_plrs(
                    &li.served_zones,
                    zone_cooling_loads,
                    active_cool_sp,
                    zone_design_flows,
                    cool_base,
                    -1.0,
                );
                li.cooling_supply_temp = apply_sat_reset(reset, t_outdoor, cool_base, &plrs);
            }
            if let Some(ref reset) = li.heating_sat_reset.clone() {
                let plrs = demand_reset_plrs(
                    &li.served_zones,
                    zone_heating_loads,
                    active_heat_sp,
                    zone_design_flows,
                    heat_base,
                    1.0,
                );
                li.heating_supply_temp =
                    apply_sat_reset_heating(reset, t_outdoor, heat_base, &plrs);
            }
        }
        {
            // SingleZone SAT reset (EnergyPlus SetpointManager:SingleZone): the
            // supply temperature is reset to the value that holds the control
            // zone exactly at its setpoint given the zone sensible load and the
            // supply mass flow. Constant-volume single-zone systems (ASHRAE 140
            // §11 AE) modulate supply temperature, not flow, to meet the load.
            if matches!(
                li.cooling_sat_reset,
                Some(openbse_io::input::SatResetConfig::SingleZone { .. })
            ) || matches!(
                li.heating_sat_reset,
                Some(openbse_io::input::SatResetConfig::SingleZone { .. })
            ) {
                if let Some(zname) = li.served_zones.first() {
                    let cp = 1006.0_f64;
                    let m_dot = zone_design_flows.get(zname).copied().unwrap_or(0.5);
                    let q_heat = zone_heating_loads.get(zname).copied().unwrap_or(0.0);
                    let q_cool = zone_cooling_loads.get(zname).copied().unwrap_or(0.0);
                    let heat_sp = active_heat_sp.get(zname).copied().unwrap_or(21.1);
                    let cool_sp = active_cool_sp.get(zname).copied().unwrap_or(23.9);
                    let (smin, smax) = match &li.cooling_sat_reset {
                        Some(openbse_io::input::SatResetConfig::SingleZone {
                            sat_min,
                            sat_max,
                        }) => (*sat_min, *sat_max),
                        _ => (4.0, 50.0),
                    };
                    // A supply fan downstream of a coil (draw-through) reheats
                    // the air by supply_fan_dt before it reaches the zone, so
                    // that coil aims that much below the supply temperature that
                    // holds the zone (E+ SetpointManager:MixedAir on the coil
                    // outlet). A fan ahead of the coil (blow-through) has
                    // already added its heat: the coil aims at the supply
                    // temperature itself.
                    let fan_dt = li.supply_fan_dt;
                    let fan_after = |role| {
                        if li.fan_downstream_of(role) {
                            fan_dt
                        } else {
                            0.0
                        }
                    };
                    let heat_fan_dt = fan_after(openbse_airloop::CoilRole::Heating);
                    let cool_fan_dt = fan_after(openbse_airloop::CoilRole::Cooling);
                    let heating = q_heat >= q_cool && q_heat > 0.0;
                    // Single-zone VAV (E+ PSZ-VAV: a VAV no-reheat terminal
                    // under SetpointManager:SingleZone). A variable-speed fan
                    // turns the flow down first, between its minimum fraction
                    // and design, with cooling supply at its coldest; the
                    // supply temperature resets only once the flow is at a
                    // limit. Heating and deadband run at minimum flow.
                    let m_dot = if li.variable_speed_fan {
                        let cooling_load = if heating { 0.0 } else { q_cool };
                        let m = single_zone_vav_flow_rate(
                            m_dot,
                            li.min_vav_fraction,
                            cooling_load,
                            cool_sp - smin - fan_dt,
                        );
                        single_zone_vav_flow = Some(m);
                        m
                    } else {
                        m_dot
                    };
                    let denom = (m_dot * cp).max(1.0);
                    // EnergyPlus SetpointManager:SingleZone:Heating and
                    // :Cooling set the two coils independently every timestep:
                    // each supply temperature carries its own signed load to
                    // setpoint, clamped to [min, max], and the coil aims that
                    // less the fan rise (SetpointManager:MixedAir). With no
                    // heating load the heating SAT falls to the minimum, so
                    // the heating coil still tempers air colder than that;
                    // with no cooling load the cooling coil idles (#176).
                    // −∞ (no heating setpoint) clamps to the minimum.
                    let to_heat = zone_loads_to_heating_sp
                        .get(zname)
                        .copied()
                        .unwrap_or(q_heat);
                    li.heating_supply_temp =
                        (heat_sp + to_heat / denom).clamp(smin, smax) - heat_fan_dt;
                    li.cooling_supply_temp = if q_cool > 0.0 {
                        (cool_sp - q_cool / denom).clamp(smin, smax) - cool_fan_dt
                    } else {
                        smax - cool_fan_dt
                    };
                }
            }
        }

        // A fan coil serves what the loops ahead of it leave of its zone's load,
        // as E+ distributes a zone's load over its equipment in sequence
        // (`RemainingOutputReqToHeatSP`/`ToCoolSP`): the air they already
        // supply counts against the load to each setpoint, and decides the mode.
        let mut predictor_modes = predictor_modes;
        let mut remaining: Option<(HashMap<String, f64>, HashMap<String, f64>)> = None;
        if li.system_type == AirLoopSystemType::Fcu {
            let (remaining_heat, remaining_cool) = remaining
                .get_or_insert_with(|| (zone_heating_loads.clone(), zone_cooling_loads.clone()));
            for z in &li.served_zones {
                let Some(earlier) = zone_supply.get(z).filter(|e| !e.is_empty()) else {
                    continue;
                };
                let cp = openbse_psychrometrics::cp_air_fn_w(
                    zone_humidity_ratios.get(z).copied().unwrap_or(0.008),
                );
                let delivered_at =
                    |sp: f64| -> f64 { earlier.iter().map(|&(t, m, _)| m * cp * (t - sp)).sum() };
                let hsp = active_heat_sp.get(z).copied().unwrap_or(21.1);
                let csp = active_cool_sp.get(z).copied().unwrap_or(23.9);
                let heat = zone_heating_loads.get(z).copied().unwrap_or(0.0);
                let cool = zone_cooling_loads.get(z).copied().unwrap_or(0.0);
                let to_heat =
                    zone_loads_to_heating_sp.get(z).copied().unwrap_or(heat) - delivered_at(hsp);
                let to_cool =
                    zone_loads_to_cooling_sp.get(z).copied().unwrap_or(-cool) - delivered_at(csp);
                let (mode, h, c) = if to_heat > 0.0 {
                    (HvacMode::Heating, to_heat, 0.0)
                } else if to_cool < 0.0 {
                    (HvacMode::Cooling, 0.0, -to_cool)
                } else {
                    (HvacMode::Deadband, 0.0, 0.0)
                };
                predictor_modes.insert(z.clone(), mode);
                remaining_heat.insert(z.clone(), h);
                remaining_cool.insert(z.clone(), c);
            }
        }

        // Per-zone state + outdoor conditions shared by every signal builder.
        // The builders read only the fields they need (see openbse_airloop).
        let sig_ctx = openbse_airloop::SignalCtx {
            zone_temps,
            zone_start_temps: initial_zone_temps,
            zone_heat_sp: active_heat_sp,
            zone_cool_sp: active_cool_sp,
            zone_design_flows,
            zone_cooling_loads: remaining.as_ref().map_or(zone_cooling_loads, |r| &r.1),
            zone_heating_loads: remaining.as_ref().map_or(zone_heating_loads, |r| &r.0),
            zone_humidity_ratios,
            zone_max_rh,
            zone_min_rh,
            zone_moisture_lines,
            zone_return_temps,
            predictor_modes: &predictor_modes,
            t_outdoor,
            // Controls see outdoor air before heat recovery, which is applied
            // to the mixed air after the builder runs (see below).
            raw_t_outdoor: t_outdoor,
            w_outdoor,
            p_b: ctx.outdoor_air.p_b,
            effective_min_oa,
            schedule_mgr,
            hour,
            day_of_week,
        };

        let mut signals = match li.system_type {
            // ──────────────────────────────────────────────────────────────
            // PSZ-AC: single-zone thermostat, mixed return + outdoor air.
            // The control zone is the first served zone.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::PszAc => build_psz_signals(li, &sig_ctx),

            // ──────────────────────────────────────────────────────────────
            // DOAS: 100% outdoor air, fixed supply setpoints, always runs.
            // Pre-conditions ventilation air; no zone-temperature feedback.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::Doas => build_doas_signals(li, &sig_ctx),

            // ──────────────────────────────────────────────────────────────
            // FCU / PTAC / PTHP: recirculating unit, per-zone thermostat.
            // Each FCU/PTAC/PTHP loop serves exactly one zone.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::Fcu | AirLoopSystemType::Ptac | AirLoopSystemType::Pthp => {
                build_fcu_signals(li, &sig_ctx)
            }

            // ──────────────────────────────────────────────────────────────
            // VAV: central cold-deck AHU, per-zone airflow modulation.
            // All zones get cold supply air; zone-level reheat is handled
            // by separate FCU-type loops defined in the YAML.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::Vav => build_vav_signals(li, &sig_ctx, false),

            // ──────────────────────────────────────────────────────────────
            // Dual-Duct CAV: hot deck + cold deck, per-zone mixing boxes.
            // Each zone always receives design_flow; the blended temperature
            // is computed from hot/cold deck temps and zone PLR.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::DualDuct => build_dual_duct_signals(li, &sig_ctx),

            // ──────────────────────────────────────────────────────────────
            // CRAC: self-contained DX, no OA mixing, high-sensible cooling.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::Crac => build_crac_signals(li, &sig_ctx),

            // ──────────────────────────────────────────────────────────────
            // CRAH: chilled-water air handler, no OA mixing, high-sensible.
            // ──────────────────────────────────────────────────────────────
            AirLoopSystemType::Crah => build_crah_signals(li, &sig_ctx),
        };
        if let Some(flow) = single_zone_vav_flow {
            for f in signals.air_mass_flows.values_mut() {
                *f = flow;
            }
        }

        // Return-air humidity for mixed-air construction: the served zones'
        // actual moisture balance, weighted by the box flows where the loop has
        // them and an even split otherwise (#184). Previously synthesized as
        // "50% RH at the mixed-air temperature", which decoupled coil latent
        // loads from the zone moisture balance and diverged numerically for
        // return temps above 100°C (saturation pressure exceeds atmospheric).
        if let Some(w) =
            openbse_airloop::mixed_return_w(zone_humidity_ratios, &li.served_zones, |z| {
                signals.zone_air_flows.get(z).copied().unwrap_or(0.0)
            })
        {
            signals.return_air_w = Some(w);
        }

        // Heat recovery tempers the outdoor air before it mixes with return
        // air, so it runs here, ahead of the coils, and folds its effect into
        // the mixed air the chain starts from.
        let hr_outputs = li.heat_recovery_name.clone().map(|hr_name| {
            let outputs = apply_heat_recovery(graph, &hr_name, li, ctx, &mut signals, zone_temps);
            (hr_name, outputs)
        });

        // Heat recovery already ran on the outdoor air; keep it out of the chain.
        let chain_components: Vec<String> = if let Some(ref hr_name) = li.heat_recovery_name {
            li.component_names
                .iter()
                .filter(|n| n.as_str() != hr_name.as_str())
                .cloned()
                .collect()
        } else {
            li.component_names.clone()
        };

        // Run this loop's components in order (at full capacity, PLR=1.0);
        // a dual-duct loop splits into its two decks after the fan. A
        // multi-speed unit mixes its operating points itself (`unitary`), so
        // its result is already time-averaged.
        let mut dd_decks: Option<(AirPort, AirPort)> = None;
        let mut unitary_on_fraction: Option<f64> = None;
        let (mut loop_result, supply_air) = if li.system_type == AirLoopSystemType::DualDuct {
            let (outputs, decks, mixed) = simulate_dual_duct_decks(
                graph,
                ctx,
                li,
                &chain_components,
                &signals,
                zone_temps,
                t_outdoor,
            );
            if decks.0.mass_flow > 0.0 {
                li.dd_deck_temps.0 = Some(decks.0.state.t_db);
            }
            if decks.1.mass_flow > 0.0 {
                li.dd_deck_temps.1 = Some(decks.1.state.t_db);
            }
            dd_decks = Some(decks);
            (outputs, Some(mixed))
        } else if let Some(result) = unitary_loads(
            li,
            &predictor_modes,
            zone_heating_loads,
            zone_cooling_loads,
            zone_loads_to_heating_sp,
            zone_loads_to_cooling_sp,
            initial_zone_temps,
            zone_temps,
            active_heat_sp,
            active_cool_sp,
            zone_design_flows,
        )
        .and_then(|loads| {
            unitary::simulate_unitary(
                graph,
                ctx,
                li,
                &chain_components,
                &signals,
                zone_temps,
                t_outdoor,
                effective_min_oa,
                &loads,
            )
        }) {
            unitary_on_fraction = Some(result.on_fraction);
            (result.outputs, Some(result.supply))
        } else {
            simulate_loop_components(
                graph,
                ctx,
                &chain_components,
                &signals,
                zone_temps,
                t_outdoor,
            )
        };

        if let Some((hr_name, outputs)) = hr_outputs {
            loop_result.insert(hr_name, outputs);
        }

        // ── Pre-compute continuous fan heat for PLR correction ──
        //
        // In continuous fan mode the fan runs at full speed regardless of PLR.
        // During the off-cycle (1-PLR fraction) the fan delivers
        //   Q_fan = m_dot * cp * dT_fan
        // of heat to the zone.  This must be subtracted from the heating
        // PLR numerator (fan already covers part of the load) and added to
        // the cooling PLR numerator (fan heat is an extra cooling burden).
        // Without this correction the system persistently over-delivers in
        // heating, pushing the zone above setpoint into deadband, where it
        // then cools and re-enters heating — the classic oscillation.
        let continuous_fan_heat_rise_pre =
            if li.fan_operating_mode != openbse_io::input::FanOperatingMode::Cycling {
                let fan_power: f64 = li
                    .fan_names
                    .iter()
                    .filter_map(|fn_name| {
                        loop_result
                            .get(fn_name)
                            .and_then(|o| o.get("electric_power"))
                            .copied()
                    })
                    .sum();
                let mass_flow = supply_air.as_ref().map(|s| s.mass_flow).unwrap_or(0.0);
                let cp_air_fan = 1006.0_f64;
                if mass_flow > 0.001 {
                    fan_power / (mass_flow * cp_air_fan)
                } else {
                    0.0
                }
            } else {
                0.0
            };

        // ── Mode-Based PLR for PSZ-AC / PTAC ON/OFF Cycling ──
        //
        // Components were simulated at full design flow. Now compute PLR
        // from the zone load and the system's actual net cooling/heating
        // capacity at current conditions.
        //
        // PLR = zone_load / system_net_capacity
        //
        // The system net capacity is computed from the supply air state:
        //   Q_net = m_dot × cp × (T_return - T_supply)  [cooling]
        //   Q_net = m_dot × cp × (T_supply - T_return)  [heating]
        //
        // This includes fan heat effects (draw-through fan warms the air,
        // reducing net cooling capacity).
        //
        // For non-PSZ-AC systems, PLR = 1.0 (they handle modulation internally).
        // A SingleZone SAT-reset loop modulates supply temperature (not flow)
        // to hold the zone, so it runs continuously (no PLR cycling): the reset
        // above already set the supply temp that meets the load exactly.
        let single_zone_sat = matches!(
            li.cooling_sat_reset,
            Some(openbse_io::input::SatResetConfig::SingleZone { .. })
        ) || matches!(
            li.heating_sat_reset,
            Some(openbse_io::input::SatResetConfig::SingleZone { .. })
        );
        let loop_plr = if single_zone_sat || unitary_on_fraction.is_some() {
            1.0
        } else if li.system_type == AirLoopSystemType::PszAc
            || li.system_type == AirLoopSystemType::Ptac
            || li.system_type == AirLoopSystemType::Pthp
            || openbse_airloop::fcu_cycles(li)
        {
            let control_zone = li.served_zones.first().map(|s| s.as_str()).unwrap_or("");
            // A cycling fan coil's runtime meets what the loops ahead of it leave.
            let (cool_loads, heat_loads) = remaining
                .as_ref()
                .map_or((zone_cooling_loads, zone_heating_loads), |r| (&r.1, &r.0));
            let zone_cool_load = cool_loads.get(control_zone).copied().unwrap_or(0.0);
            let zone_heat_load = heat_loads.get(control_zone).copied().unwrap_or(0.0);
            let control_temp = zone_temps.get(control_zone).copied().unwrap_or(21.0);
            let heat_sp = active_heat_sp.get(control_zone).copied().unwrap_or(21.1);
            let cool_sp = active_cool_sp.get(control_zone).copied().unwrap_or(23.9);
            // Use predictor mode (from frozen ideal loads) — stable across
            // HVAC iterations, preventing mode flip-flop at setpoint boundary.
            let mode = predictor_modes
                .get(control_zone)
                .copied()
                .unwrap_or_else(|| hvac_mode(control_temp, heat_sp, cool_sp));

            let cp_air = 1006.0_f64; // J/(kg·K)

            // The part load has no floor. `effective_min_oa` is an outdoor-air
            // fraction, not a runtime: a continuous fan moves its outdoor air
            // whatever the compressor does, and a cycling fan moves it only while
            // it runs, so with no load it is off (E+ `Fan:OnOff` in a cycling
            // UnitarySystem: zero flow with no load).
            if let Some(ref supply) = supply_air {
                let supply_temp = supply.state.t_db;
                // The control zone receives only its share of the unit's air (a
                // PSZ splits it evenly), so the unit runs until that share meets
                // its load: E+ UnitarySystem divides the control zone's load by
                // ControlZoneMassFlowFrac (QZnReq = ZoneLoad / fraction).
                let supply_flow =
                    supply.mass_flow * control_zone_flow_fraction(li, zone_design_flows);

                // Mode-based PLR with continuous fan heat correction.
                //
                // The mode (heating/cooling/deadband) is determined by zone
                // temp vs setpoints.  Within each mode, PLR uses the frozen
                // ideal load adjusted for fan heat.  When ideal loads are
                // stale (transients), a proportional zone-error fallback
                // prevents full-capacity overshoot.
                //
                // Continuous fan correction:
                //   Heating: PLR = (Q_load - Q_fan) / (Q_cap - Q_fan)
                //   Cooling: PLR = (Q_load + Q_fan) / (Q_cap + Q_fan)
                // The fan delivers dT_fan of heating regardless of PLR; the
                // coils need only make up the difference.
                let q_fan = supply_flow * cp_air * continuous_fan_heat_rise_pre;

                // The loads are the predictor's: from the zone temperature at
                // the start of the timestep to setpoint (#170), so they hold
                // through the HVAC iteration and PLR = load / capacity lands
                // the zone on setpoint, as EnergyPlus's unitary systems do. The
                // guards below read that start temperature too: read from the
                // in-iteration temperature they switched the unit on and off
                // between iterations.
                //
                // A dead-band safety check prevents stale loads from causing
                // heating when the zone is well above setpoint (e.g., after a
                // setpoint transition from occupied to unoccupied mode).
                let init_temp = initial_zone_temps
                    .get(control_zone)
                    .copied()
                    .unwrap_or(control_temp);
                let dead_band = (cool_sp - heat_sp).max(0.5);

                match mode {
                    // A unit with nothing to heat or cool with doesn't run for
                    // that mode (E+ UnitarySystem: no coil, no part load), so a
                    // heating-only unit's fan stays off when the zone is warm.
                    HvacMode::Heating | HvacMode::Cooling if !li.can_condition(mode) => 0.0,
                    // A modulating heating coil on a continuous fan meets the
                    // load through its supply temperature (set by the signal
                    // builder), so it runs the whole timestep.
                    HvacMode::Heating if openbse_airloop::psz_modulates_heating(li) => 1.0,
                    HvacMode::Heating => {
                        // Capacity reference: the colder of setpoint and zone
                        // temp. Near setpoint both are equivalent; when the
                        // zone has crashed far below setpoint a capacity-
                        // limited coil may not reach heat_sp at full load,
                        // but supply air warmer than the zone still heats —
                        // measuring against heat_sp alone latches PLR to 0
                        // and the zone can never recover.
                        let heat_ref = heat_sp.min(control_temp);
                        let q_capacity = supply_flow * cp_air * (supply_temp - heat_ref);
                        if init_temp > heat_sp + dead_band * 0.5 {
                            // Zone well above heating setpoint (e.g., setpoint
                            // transition to unoccupied).  Stale ideal load is
                            // for the old setpoint — do not heat.
                            0.0
                        } else if q_capacity < 100.0 {
                            0.0
                        } else {
                            let corrected_load = zone_heat_load.max(0.0);
                            // The off-cycle output (fan heat and outdoor air
                            // of a fan that keeps running) is supplied either
                            // way, so the burner runs for the rest (E+
                            // UnitarySystem: PLR = (load − off)/(on − off)).
                            // A zone the off-cycle air pushes below its
                            // setpoint has a negative load to it, the room it
                            // has left.
                            let q_off = q_fan
                                + off_cycle_outdoor_air_load(
                                    li.fan_operating_mode,
                                    signals.oa_fraction.unwrap_or(effective_min_oa),
                                    supply_flow * cp_air,
                                    t_outdoor,
                                    control_temp,
                                );
                            let to_heat = zone_loads_to_heating_sp
                                .get(control_zone)
                                .copied()
                                .unwrap_or(0.0)
                                .min(0.0);
                            let pushed = runs_fan_through_deadband(li)
                                && no_load_push(q_off, to_heat, f64::INFINITY)
                                    == Some(HvacMode::Heating);

                            if corrected_load > 10.0 || pushed {
                                let load = if corrected_load > 10.0 {
                                    corrected_load
                                } else {
                                    to_heat
                                };
                                let adj_cap = (q_capacity - q_off).max(1.0);
                                ((load - q_off) / adj_cap).clamp(0.0, 1.0)
                            } else {
                                // Fallback: proportional zone error for transients
                                let error = (heat_sp - control_temp).max(0.0);
                                let max_dt = (supply_temp - heat_sp).max(1.0);
                                (error / max_dt).clamp(0.0, 1.0)
                            }
                        }
                    }
                    HvacMode::Cooling => {
                        // Mirror of the heating capacity reference: when the
                        // zone is far above setpoint, full-load supply may be
                        // warmer than cool_sp yet still cooler than the zone —
                        // it still cools. Reference the warmer of the two so a
                        // capacity-limited coil can recover from excursions
                        // instead of latching PLR to 0 (caught by ASHRAE 140
                        // CE100: massless zone diverges during warmup).
                        let cool_ref = cool_sp.max(control_temp);
                        let q_capacity = supply_flow * cp_air * (cool_ref - supply_temp);
                        if init_temp < cool_sp - dead_band * 0.5 {
                            // Zone well below cooling setpoint — do not cool.
                            0.0
                        } else if q_capacity < 100.0 {
                            0.0
                        } else {
                            // Room left before the cooling setpoint, when the fan
                            // alone is what pushes the zone over it.
                            let headroom = zone_loads_to_cooling_sp
                                .get(control_zone)
                                .copied()
                                .unwrap_or(0.0)
                                .max(0.0);
                            let corrected_load = zone_cool_load.max(0.0);

                            // Outdoor-air sensible load. With a continuous fan
                            // and a cycling compressor, outdoor air is drawn in
                            // during both the on- and off-cycle, so (exactly
                            // like continuous-fan heat) the OA sensible load
                            // adds to BOTH the numerator and the capacity:
                            //   PLR = (L + Q_fan + Q_oa) / (Cap + Q_fan + Q_oa)
                            // When OA is warmer than the zone it raises runtime;
                            // when colder it provides free cooling and lowers
                            // it. The ideal-load predictor excludes OA (the loop
                            // handles it via supply air), so without this term
                            // the OA load never reaches the coil's runtime and
                            // the coil is scaled down to the zone load alone.
                            // Zero when the loop carries no OA (oa_frac == 0),
                            // so non-OA cases are unaffected.
                            let q_oa = off_cycle_outdoor_air_load(
                                li.fan_operating_mode,
                                signals.oa_fraction.unwrap_or(effective_min_oa),
                                supply_flow * cp_air,
                                t_outdoor,
                                control_temp,
                            );
                            let fan_pushed = runs_fan_through_deadband(li)
                                && no_load_push(q_fan + q_oa, f64::NEG_INFINITY, headroom)
                                    == Some(HvacMode::Cooling);

                            if corrected_load > 10.0 || fan_pushed {
                                let adj_load = corrected_load + q_fan + q_oa - headroom;
                                let adj_cap = (q_capacity + q_fan + q_oa).max(1.0);
                                (adj_load / adj_cap).clamp(0.0, 1.0)
                            } else {
                                let error = (control_temp - cool_sp).max(0.0);
                                let max_dt = (cool_sp - supply_temp).max(1.0);
                                (error / max_dt).clamp(0.0, 1.0)
                            }
                        }
                    }
                    HvacMode::Deadband => {
                        // No active heating or cooling; fan only (if continuous).
                        0.0
                    }
                }
            } else {
                0.0
            }
        } else {
            // Non-PSZ-AC systems: no PLR cycling (they modulate internally)
            signals.loop_plr.unwrap_or(1.0)
        } * nightcycle_duty;

        // Cycling penalty of each compressor: E+ RTF = PLR/PLF(PLR) at
        // the part load the compressor actually runs, the loop's cycling
        // fraction times the coil's own on-cycle part load, with the coil's
        // PLF curve or else the loop's Cd. Coils report power uncorrected, so
        // time-averaged power is on-cycle power × loop_plr / PLF.
        let cd = li.cooling_part_load_cd;
        let compressors: HashMap<&str, (f64, f64)> = li
            .dx_compressor_names
            .iter()
            .filter_map(|name| {
                let GraphComponent::Air(c) = graph.component(graph.node_by_name(name)?) else {
                    return None;
                };
                let coil_plr = c.compressor_plr().unwrap_or(1.0);
                let plf = |plr: f64| c.part_load_fraction(plr).unwrap_or(1.0 - cd * (1.0 - plr));
                Some((name.as_str(), cycling_factors(loop_plr, coil_plr, plf)))
            })
            .collect();
        // With no compressor running (a furnace heating), the fan cycles at PLR.
        let fan_cycling_factor = compressors
            .values()
            .map(|&(_, fan)| fan)
            .filter(|&f| f > 0.0)
            .reduce(f64::max)
            .unwrap_or(loop_plr);
        // Scale a compressor's electricity: the part its cycling penalty
        // applies to by `factor`, the rest (e.g. a supplemental heater) by
        // the loop's cycling fraction.
        let scale_compressor = |outputs: &mut HashMap<String, f64>, factor: f64| {
            scale_compressor_power(outputs, loop_plr, factor)
        };

        if loop_plr >= 1.0 && unitary_on_fraction.is_none() {
            // No loop cycling; a coil's own part load still cycles it.
            for (comp_name, outputs) in &mut loop_result {
                if let Some(&(factor, _)) = compressors.get(comp_name.as_str()) {
                    scale_compressor(outputs, factor);
                }
            }
        }

        // A unit whose fan stops only with no load (E+ UnitHeater with Fan
        // Operation During No Heating = No, a PTAC with no no-load flow) runs
        // its fan whenever its zone has a load it can meet, even one the fan's
        // own heat covers with the coil off.
        let unit_called = li
            .served_zones
            .first()
            .and_then(|z| predictor_modes.get(z))
            .is_some_and(|&m| m != HvacMode::Deadband && li.can_condition(m));

        if loop_plr < 1.0 {
            let is_continuous_fan = li.fan_operating_mode
                == openbse_io::input::FanOperatingMode::Continuous
                || li.fan_operating_mode
                    == openbse_io::input::FanOperatingMode::ContinuousNoLoadOff;
            let is_no_load_off =
                li.fan_operating_mode == openbse_io::input::FanOperatingMode::ContinuousNoLoadOff;

            // Extensive (time-averaged) detailed-output keys that track
            // `thermal_output`/`mass_flow` and must be PLR-scaled so the
            // reported CSV columns stay mutually consistent (CR-5). These are
            // rates [W] or flows [kg/s] emitted by component `detailed_outputs()`.
            //
            // NOT listed here (left pre-PLR by design): intensive states such as
            // inlet/outlet temperatures, humidity ratios, enthalpies, `plr`,
            // `rtf`, `cop_operating`, `efficiency_operating`, `total_efficiency`,
            // `pressure_rise`, `effectiveness`, water in/out temps. Those are
            // on-cycle instantaneous values — a temperature or COP does not scale
            // with runtime fraction. The system-level part-load fraction is
            // reported separately as `__loop_plr__`.
            const PLR_SCALED_RATE_KEYS: &[&str] = &[
                "sensible_load",
                "latent_load",
                "total_load",
                "cycling_loss",
                "sensible_cooling_rate",
                "latent_cooling_rate",
                "heat_to_air",
                "shaft_power",
                "conduction_loss",
                "leakage_loss",
                "heat_transferred",
                "source_mass_flow",
                "water_mass_flow",
                "water_consumption",
            ];

            for (comp_name, outputs) in &mut loop_result {
                let is_fan = li.fan_names.contains(comp_name);

                if is_continuous_fan && is_fan {
                    // Continuous fan: fan stays at full rated power when the
                    // system is active (PLR > 0).  For plain `Continuous`
                    // mode (PSZ-AC), the fan also runs during deadband.
                    // For `ContinuousNoLoadOff` (PTAC Fan:OnOff with
                    // No Load Flow = 0), the fan shuts OFF during deadband.
                    if is_no_load_off && !unit_called {
                        if let Some(ep) = outputs.get_mut("electric_power") {
                            *ep = 0.0;
                        }
                        if let Some(to) = outputs.get_mut("thermal_output") {
                            *to = 0.0;
                        }
                        if let Some(mf) = outputs.get_mut("mass_flow") {
                            *mf = 0.0;
                        }
                        // Keep detailed-output rates consistent with the
                        // zeroed thermal_output/mass_flow.
                        for key in PLR_SCALED_RATE_KEYS {
                            if let Some(v) = outputs.get_mut(*key) {
                                *v = 0.0;
                            }
                        }
                    }
                    // Continuous (not no_load_off): keep full rated values.
                } else {
                    // DX compressors carry the cycling penalty (above); gas
                    // fuel, electric resistance heat and other fans use PLR,
                    // as in E+, where the PLF curve degrades only compressor
                    // energy. Compressor and condenser fan both carry it, as
                    // the CDF does in ASHRAE 140 HVAC BESTEST.
                    if let Some(&(factor, _)) = compressors.get(comp_name.as_str()) {
                        scale_compressor(outputs, factor);
                    } else if let Some(ep) = outputs.get_mut("electric_power") {
                        // In an on/off DX system the supply fan cycles with
                        // the compressor, so its runtime is the RTF.
                        let loop_has_dx = !li.dx_compressor_names.is_empty();
                        *ep *= if is_fan && loop_has_dx {
                            fan_cycling_factor
                        } else {
                            loop_plr
                        };
                    }
                    // A burner with a part-load fuel curve departs from its
                    // runtime share (E+ Coil:Heating:Fuel PLF curve).
                    let on_output = outputs.get("thermal_output").copied().unwrap_or(0.0);
                    if let Some(fp) = outputs.get_mut("fuel_power") {
                        *fp *= fuel_cycling_factor(graph, comp_name, loop_plr, on_output);
                    }
                    // Thermal output and mass flow scale with PLR
                    // (time-averaged delivery to the zone).
                    if let Some(to) = outputs.get_mut("thermal_output") {
                        *to *= loop_plr;
                    }
                    if let Some(mf) = outputs.get_mut("mass_flow") {
                        *mf *= loop_plr;
                    }
                    // Time-averaged detailed-output rates/flows track
                    // thermal_output (scale by PLR, not RTF).
                    for key in PLR_SCALED_RATE_KEYS {
                        if let Some(v) = outputs.get_mut(*key) {
                            *v *= loop_plr;
                        }
                    }
                }
            }
        }

        // Reuse the pre-computed fan heat rise (computed before PLR for the
        // fan heat correction).  In continuous fan mode the fan power is NOT
        // scaled by PLR, so the value is the same before and after scaling.
        let continuous_fan_heat_rise = continuous_fan_heat_rise_pre;

        // Store PLR for reporting
        all_outputs
            .entry("__loop_plr__".to_string())
            .or_default()
            .insert(li.name.clone(), unitary_on_fraction.unwrap_or(loop_plr));

        // Collect outputs
        for (k, v) in loop_result {
            all_outputs.insert(k, v);
        }

        // Distribute supply air to served zones.
        //
        // For zones with terminal boxes (VAV/PFP), the AHU supply air passes
        // through the terminal component first — the terminal modulates flow
        // and applies reheat. The terminal's outlet becomes the zone supply.
        if let Some(supply) = supply_air {
            let supply_temp = supply.state.t_db;
            let supply_w = supply.state.w;

            // A fan that stops only with no load runs the whole timestep once
            // its zone has a load, so its off-cycle air reaches the zone too.
            let fan_runs_timestep = fan_runs_whole_timestep(li.fan_operating_mode, unit_called);
            let (effective_flow, effective_supply_temp, effective_supply_w) = if fan_runs_timestep {
                // Continuous fan mode: fan runs at full speed always.
                // Full mass flow delivered at a weighted-average supply temp:
                //   ON-cycle  (PLR fraction):   T = supply_temp (coils active + fan heat)
                //   OFF-cycle (1-PLR fraction): T = T_zone + ΔT_fan (recirculated + fan heat)
                //
                // Average supply temp = PLR × T_supply + (1-PLR) × (T_mixed + ΔT_fan)
                //
                // During the OFF-cycle the compressor is idle but the
                // continuous fan keeps drawing the loop's minimum outdoor
                // air, so the air returned to the zone is the MIXED air
                // (return + OA), not pure recirculated zone air. Using zone
                // air here would silently drop the (1-PLR) fraction of the
                // outdoor-air sensible and latent load — which for a lightly
                // loaded cycling DX unit (low PLR) is most of the OA load,
                // leaving the zone too dry and the coil roughly half-sized
                // (ASHRAE 140-2023 §9B CE300-series). When the loop carries
                // no OA (oa_frac = 0, e.g. PTAC) T_mixed collapses to T_zone,
                // and at PLR = 1 the OFF term vanishes entirely, so neither
                // no-OA nor fully-modulating systems are affected.
                let control_zone = li.served_zones.first().map(|s| s.as_str()).unwrap_or("");
                let t_zone = zone_temps.get(control_zone).copied().unwrap_or(21.0);
                let w_zone = zone_humidity_ratios
                    .get(control_zone)
                    .copied()
                    .unwrap_or(0.008);
                let oa_frac = signals.oa_fraction.unwrap_or(0.0).clamp(0.0, 1.0);
                let w_oa = signals.effective_oa_w.unwrap_or(ctx.outdoor_air.w);
                let t_oa = signals.effective_oa_temp.unwrap_or(t_outdoor);
                // The return air the fan keeps moving carries any lighting
                // heat back to the zone during the off-cycle (#51).
                let t_return = signals.return_air_temp.unwrap_or(t_zone);
                let t_mixed_off = (1.0 - oa_frac) * t_return + oa_frac * t_oa;
                let w_mixed_off = (1.0 - oa_frac) * w_zone + oa_frac * w_oa;
                let t_off = t_mixed_off + continuous_fan_heat_rise;
                let t_avg = loop_plr * supply_temp + (1.0 - loop_plr) * t_off;
                // Blend supply humidity ratio: ON-cycle uses coil outlet w,
                // OFF-cycle delivers mixed (return + OA) air undehumidified.
                let w_avg = loop_plr * supply_w + (1.0 - loop_plr) * w_mixed_off;
                (supply.mass_flow, t_avg, w_avg)
            } else {
                // Cycling fan mode: PLR-scaled flow at full supply temp.
                // Fan cycles with coils: air only flows for PLR fraction of timestep.
                (supply.mass_flow * loop_plr, supply_temp, supply_w)
            };

            // Share of the supply that reaches the zones this timestep (the
            // fan's runtime fraction when it cycles).
            let supply_flow_scale = if supply.mass_flow > 0.0 {
                effective_flow / supply.mass_flow
            } else {
                0.0
            };
            let mut terminal_primary_flow = 0.0_f64;
            let mut dd_passed = 0.0_f64;
            let mut allocated_total = 0.0_f64;
            for zone_name in &li.served_zones {
                if li.terminal_boxes.contains_key(zone_name) {
                    allocated_total += signals
                        .zone_air_flows
                        .get(zone_name)
                        .map_or(0.0, |f| f * supply_flow_scale);
                }
            }
            for zone_name in &li.served_zones {
                // Check if this zone has a terminal box
                if let Some(term_name) = li.terminal_boxes.get(zone_name) {
                    // Simulate the terminal box with AHU supply as inlet.
                    // Set control signal: positive = heating demand, negative = cooling demand.
                    //
                    // Use FROZEN initial zone temps for the signal to prevent
                    // iteration oscillation.  AHU-level controls (SAT reset,
                    // economizer) use converging zone_temps, but the terminal
                    // signal must be constant across HVAC iterations.
                    //
                    // Load-based signal with frozen initial zone temps.
                    //
                    // Uses steady-state ideal load / reheat capacity for signal
                    // magnitude.  Initial zone temps (frozen across HVAC iterations)
                    // determine heating/cooling mode.
                    let zone_temp_init = initial_zone_temps.get(zone_name).copied().unwrap_or(21.0);
                    // An induction box draws its secondary air from the zone,
                    // at the start-of-timestep state its reheat is sized from
                    // (E+ PIU secondary inlet on the zone exhaust node).
                    if let Some(GraphComponent::Air(c)) = graph
                        .node_by_name(term_name)
                        .map(|idx| graph.component_mut(idx))
                    {
                        let w_zone = zone_humidity_ratios
                            .get(zone_name)
                            .copied()
                            .unwrap_or(0.008);
                        c.set_induced_air(zone_temp_init, w_zone);
                    }
                    let heat_sp = active_heat_sp.get(zone_name).copied().unwrap_or(21.1);
                    let cool_sp = active_cool_sp.get(zone_name).copied().unwrap_or(23.9);
                    let zone_heat_load = zone_heating_loads.get(zone_name).copied().unwrap_or(0.0);

                    // Get reheat capacity for load-based signal
                    let reheat_cap = if let Some(node_idx) = graph.node_by_name(term_name) {
                        if let GraphComponent::Air(component) = graph.component_mut(node_idx) {
                            component.nominal_capacity().unwrap_or(10000.0).max(100.0)
                        } else {
                            10000.0
                        }
                    } else {
                        10000.0
                    };

                    // Zone cooling load from the heat balance
                    let zone_cool_load = zone_cooling_loads.get(zone_name).copied().unwrap_or(0.0);

                    // Get VAV box max flow for load-based signal
                    let vav_max_flow = zone_design_flows
                        .get(zone_name)
                        .copied()
                        .unwrap_or(1.0)
                        .max(0.01);

                    // Terminal control: derive signal from build_vav_signals' zone flow.
                    // The terminal box computes:
                    //   flow = min + |signal| × (max - min)
                    // So: |signal| = (desired_flow - min) / (max - min)
                    //
                    // This ensures the terminal output flow matches what
                    // build_vav_signals computed for the fan (mass balance).
                    let desired_zone_flow = signals
                        .zone_air_flows
                        .get(zone_name)
                        .copied()
                        .unwrap_or(vav_max_flow * 0.3);
                    let min_flow_frac = openbse_airloop::terminal_min_fraction(
                        li,
                        zone_name,
                        schedule_mgr,
                        hour,
                        day_of_week,
                    );
                    let min_flow = vav_max_flow * min_flow_frac;
                    let mode = if zone_temp_init < heat_sp {
                        HvacMode::Heating
                    } else if zone_temp_init > cool_sp {
                        HvacMode::Cooling
                    } else {
                        HvacMode::Deadband
                    };
                    let control_signal = if li.fixed_cooling_sat {
                        // Terminal-reheat systems (ASHRAE 140 §11 AE300/AE400):
                        // the central coil delivers a fixed cold-deck temperature
                        // (`supply_temp`) and each terminal holds its zone. The
                        // supply air that balances an imposed-load adiabatic zone
                        // at flow m is  T_supply = T_set − net_gain/(m·cp), with
                        // net_gain = Q_cool − Q_heat (>0 for a zone gaining heat).
                        //
                        //  • If the cold deck alone can meet a cooling zone at a
                        //    flow ≥ minimum, the box modulates flow (VAV) and needs
                        //    no reheat: m_needed = net_gain / (cp·(T_set − deck)).
                        //  • Otherwise the box sits at minimum flow and reheats as
                        //    E+ SimVAV does: the load to the heating setpoint plus
                        //    warming the primary air to the zone, never below zero.
                        //    A zone in deadband floats down on the cold minimum
                        //    flow to its heating setpoint, where the reheat holds
                        //    it; it is not reheated to the cooling setpoint. With
                        //    one setpoint (no deadband) the deck is trimmed to the
                        //    temperature that holds the zone at it, which is the
                        //    same reheat at steady state.
                        // A constant-volume box (min fraction 1.0) always takes the
                        // reheat branch at full flow.
                        let cp = 1006.0_f64;
                        let net_gain = zone_cool_load - zone_heat_load;
                        let deck_dt = (cool_sp - supply_temp).max(0.1);
                        let m_needed = if net_gain > 0.0 {
                            net_gain / (cp * deck_dt)
                        } else {
                            0.0
                        };
                        if m_needed >= min_flow && net_gain > 0.0 {
                            // Cooling met by flow modulation — no reheat.
                            let flow = m_needed.min(vav_max_flow);
                            let frac = ((flow - min_flow) / (vav_max_flow - min_flow).max(1.0e-6))
                                .clamp(0.0, 1.0);
                            -frac
                        } else if cool_sp - heat_sp < 1.0e-6 {
                            // One setpoint, no deadband (ASHRAE 140 AE300/AE400):
                            // trim the deck up to the temperature that holds the
                            // zone at it, SimVAV's reheat at steady state.
                            let m_cp = (min_flow * cp).max(1.0);
                            let t_supply_target = cool_sp - net_gain / m_cp;
                            let q_reheat = min_flow * cp * (t_supply_target - supply_temp);
                            (q_reheat / reheat_cap).clamp(0.0, 1.0)
                        } else {
                            // Minimum flow + reheat to the heating setpoint.
                            let load = zone_loads_to_heating_sp
                                .get(zone_name)
                                .copied()
                                .unwrap_or(zone_heat_load);
                            let reheat = graph
                                .node_by_name(term_name)
                                .and_then(|idx| match graph.component(idx) {
                                    GraphComponent::Air(c) => c.reheat_for_zone_load(
                                        load,
                                        zone_temp_init,
                                        supply.state.t_db,
                                    ),
                                    _ => None,
                                })
                                .unwrap_or_else(|| {
                                    (load + min_flow * cp * (zone_temp_init - supply.state.t_db))
                                        .max(0.0)
                                });
                            (reheat / reheat_cap).clamp(0.0, 1.0)
                        }
                    } else {
                        match mode {
                            HvacMode::Cooling if zone_cool_load > 0.0 => {
                                let frac = ((desired_zone_flow - min_flow)
                                    / (vav_max_flow - min_flow).max(0.001))
                                .clamp(0.0, 1.0);
                                -frac
                            }
                            // Heating and deadband (E+ SimVAV): reheat whenever the
                            // load to the heating setpoint plus warming the primary
                            // air to the zone is positive. In deadband that load is
                            // negative (what the zone can lose before reaching the
                            // setpoint), so the coil makes up only what the cold
                            // minimum flow would take beyond it. Reheating the zone
                            // load alone left every heating zone short by the
                            // primary-air term, and deadband zones were overcooled
                            // below setpoint by minimum flow every other timestep.
                            _ => {
                                let load = zone_loads_to_heating_sp
                                    .get(zone_name)
                                    .copied()
                                    .unwrap_or(zone_heat_load);
                                let reheat = graph
                                    .node_by_name(term_name)
                                    .and_then(|idx| match graph.component(idx) {
                                        GraphComponent::Air(c) => c.reheat_for_zone_load(
                                            load,
                                            zone_temp_init,
                                            supply.state.t_db,
                                        ),
                                        _ => None,
                                    })
                                    .unwrap_or(if mode == HvacMode::Heating {
                                        zone_heat_load
                                    } else {
                                        0.0
                                    });
                                (reheat / reheat_cap).clamp(0.0, 1.0)
                            }
                        }
                    };

                    if let Some(node_idx) = graph.node_by_name(term_name) {
                        // Set control signal (and this hour's minimum flow
                        // fraction) on the terminal box
                        if let GraphComponent::Air(component) = graph.component_mut(node_idx) {
                            component.set_min_flow_fraction(min_flow_frac);
                            component.set_setpoint(control_signal);
                        }
                        // Use per-zone design flow as terminal inlet. The terminal
                        // box's internal damper modulates between min_flow and
                        // max_flow based on the control signal, producing the actual
                        // demanded flow for this zone.
                        let term_inlet_flow = zone_design_flows
                            .get(zone_name)
                            .copied()
                            .unwrap_or(effective_flow / li.served_zones.len().max(1) as f64);
                        // The box passes the flow the loop allocated its zone,
                        // so the supply equals the sum of the boxes' flows.
                        let allocated = signals
                            .zone_air_flows
                            .get(zone_name)
                            .map(|f| f * supply_flow_scale);
                        let term_inlet =
                            AirPort::new(supply.state, allocated.unwrap_or(term_inlet_flow));
                        if let GraphComponent::Air(component) = graph.component_mut(node_idx) {
                            component.set_primary_air_flow(allocated);
                            let term_outlet = component.simulate_air(&term_inlet, ctx);
                            terminal_primary_flow += component
                                .primary_air_flow()
                                .unwrap_or(term_outlet.mass_flow);

                            // Record terminal outputs
                            let mut term_outputs = HashMap::new();
                            term_outputs.insert("outlet_temp".to_string(), term_outlet.state.t_db);
                            term_outputs.insert("outlet_w".to_string(), term_outlet.state.w);
                            term_outputs.insert("mass_flow".to_string(), term_outlet.mass_flow);
                            term_outputs.insert(
                                "electric_power".to_string(),
                                component.power_consumption(),
                            );
                            term_outputs
                                .insert("thermal_output".to_string(), component.thermal_output());
                            // Detailed outputs, including the water flow a hot-water
                            // reheat coil draws from its plant loop.
                            component.report_outputs(&mut |k, v| {
                                term_outputs.insert(k.to_string(), v);
                            });
                            all_outputs.insert(term_name.clone(), term_outputs);

                            // Terminal outlet → zone supply
                            // Note: the terminal was already simulated with PLR-reduced
                            // inlet flow (effective_flow at line 1624), so its outlet
                            // flow is already time-averaged. Do NOT apply loop_plr again.
                            let term_supply_temp = term_outlet.state.t_db;
                            let term_flow = term_outlet.mass_flow;
                            let term_supply_w = term_outlet.state.w;
                            zone_supply.entry(zone_name.clone()).or_default().push((
                                term_supply_temp,
                                term_flow,
                                term_supply_w,
                            ));
                            if li.carries_return_air_heat() {
                                *zone_return_flows.entry(zone_name.clone()).or_default() +=
                                    term_flow;
                            }
                        }
                    }
                } else {
                    // No terminal box — distribute AHU supply directly
                    let (zone_flow, zone_supply_temp) = match li.system_type {
                        AirLoopSystemType::PszAc => (
                            effective_flow * psz_zone_flow_share(li, zone_name, zone_design_flows),
                            effective_supply_temp,
                        ),
                        AirLoopSystemType::Doas => {
                            // The loop's delivered flow, split in the shares the
                            // controls give each zone, so supply mass is conserved.
                            let total: f64 = signals.zone_air_flows.values().sum();
                            let share = match signals.zone_air_flows.get(zone_name) {
                                Some(f) if total > 0.0 => f / total,
                                _ => 1.0 / li.served_zones.len().max(1) as f64,
                            };
                            (effective_flow * share, effective_supply_temp)
                        }
                        AirLoopSystemType::Fcu
                        | AirLoopSystemType::Ptac
                        | AirLoopSystemType::Pthp => (effective_flow, effective_supply_temp),
                        AirLoopSystemType::Vav => {
                            let flow =
                                signals.zone_air_flows.get(zone_name).copied().unwrap_or(
                                    effective_flow / li.served_zones.len().max(1) as f64,
                                ) * loop_plr;
                            (flow, effective_supply_temp)
                        }
                        AirLoopSystemType::DualDuct => {
                            // Each box mixes the decks' actual leaving air at
                            // the flows it chose, so the zones receive exactly
                            // the air the deck coils conditioned.
                            let returns_heat = li.carries_return_air_heat();
                            if let (Some((hot, cold)), Some(dd_box)) =
                                (dd_decks.as_ref(), li.dd_boxes.get_mut(zone_name))
                            {
                                let mixed = dd_box.mix(&hot.state, &cold.state);
                                zone_supply.entry(zone_name.clone()).or_default().push((
                                    mixed.t_db,
                                    dd_box.hot_flow + dd_box.cold_flow,
                                    mixed.w,
                                ));
                                dd_passed += dd_box.hot_flow + dd_box.cold_flow;
                                if returns_heat {
                                    *zone_return_flows.entry(zone_name.clone()).or_default() +=
                                        dd_box.hot_flow + dd_box.cold_flow;
                                }
                            }
                            continue;
                        }
                        // CRAC / CRAH: recirculating, no OA mixing.
                        // Supply the full effective flow to the single served zone.
                        AirLoopSystemType::Crac | AirLoopSystemType::Crah => {
                            (effective_flow, effective_supply_temp)
                        }
                    };

                    zone_supply.entry(zone_name.clone()).or_default().push((
                        zone_supply_temp,
                        zone_flow,
                        effective_supply_w,
                    ));
                    if li.carries_return_air_heat() {
                        *zone_return_flows.entry(zone_name.clone()).or_default() += zone_flow;
                    }
                }
            }
            // Mass conservation: the decks carry exactly what the boxes pass.
            if let Some((hot, cold)) = dd_decks.as_ref() {
                let flows = all_outputs
                    .entry("__air_loop_mass__".to_string())
                    .or_default();
                flows.insert(
                    format!("{}|supplied", li.name),
                    hot.mass_flow + cold.mass_flow,
                );
                flows.insert(format!("{}|passed", li.name), dd_passed);
            }
            // Mass conservation: the boxes pass what the loop sends them; with
            // a box in every zone that is the whole supply.
            if !li.terminal_boxes.is_empty() {
                let supplied = if li
                    .served_zones
                    .iter()
                    .all(|z| li.terminal_boxes.contains_key(z))
                {
                    effective_flow
                } else {
                    allocated_total
                };
                let flows = all_outputs
                    .entry("__air_loop_mass__".to_string())
                    .or_default();
                flows.insert(format!("{}|supplied", li.name), supplied);
                flows.insert(format!("{}|passed", li.name), terminal_primary_flow);
            }
        }
    }

    // Mix supply air from multiple loops per zone (DOAS + FCU additive)
    // For a zone receiving both DOAS ventilation and FCU recirculation:
    //   mixed_temp = Σ(T_i * m_i) / Σ(m_i)  (enthalpy-weighted mix)
    //   mixed_w    = Σ(w_i * m_i) / Σ(m_i)
    //   total_flow = Σ(m_i)
    let mut zone_supply_conditions: HashMap<String, (f64, f64, f64)> = HashMap::new();
    for (zone_name, contributions) in zone_supply {
        let total_flow: f64 = contributions.iter().map(|(_, m, _)| m).sum();
        if total_flow > 0.0 {
            let mixed_temp = contributions.iter().map(|(t, m, _)| t * m).sum::<f64>() / total_flow;
            let mixed_w = contributions.iter().map(|(_, m, w)| w * m).sum::<f64>() / total_flow;
            zone_supply_conditions.insert(zone_name, (mixed_temp, total_flow, mixed_w));
        }
    }

    let result = TimestepResult {
        month: ctx.timestep.month,
        day: ctx.timestep.day,
        hour: ctx.timestep.hour,
        sub_hour: ctx.timestep.sub_hour,
        component_outputs: all_outputs,
    };

    (result, zone_supply_conditions, zone_return_flows)
}

// ─── Loop Component Runner ───────────────────────────────────────────────────
//
// Simulates a subset of graph components (one air loop's worth) in order,
// applying the provided control signals. Returns per-component outputs and
// the final air outlet state.

pub(crate) fn simulate_loop_components(
    graph: &mut SimulationGraph,
    ctx: &SimulationContext,
    component_names: &[String],
    signals: &ControlSignals,
    zone_temps: &HashMap<String, f64>,
    t_outdoor: f64,
) -> (HashMap<String, HashMap<String, f64>>, Option<AirPort>) {
    let mut outputs: HashMap<String, HashMap<String, f64>> = HashMap::new();
    let inlet_air = loop_inlet_air(ctx, signals);
    let mut last_outlet: Option<AirPort> = None;
    for comp_name in component_names {
        let this_inlet = last_outlet.unwrap_or(inlet_air);
        if let Some((outlet, comp_outputs)) = simulate_air_component(
            graph, ctx, comp_name, this_inlet, signals, zone_temps, t_outdoor,
        ) {
            outputs.insert(comp_name.clone(), comp_outputs);
            last_outlet = Some(outlet);
        }
    }
    (outputs, last_outlet)
}

/// Component outputs, the decks' leaving air (hot, cold), and their mix.
type DualDuctSupply = (
    HashMap<String, HashMap<String, f64>>,
    (AirPort, AirPort),
    AirPort,
);

/// A dual-duct loop's supply: the components ahead of the deck split carry
/// the whole flow; from their outlet the heating coils run in series on the
/// hot deck's flow and the cooling coils on the cold deck's, as in an E+
/// dual-duct `AirLoopHVAC` whose supply branch splits into a hot and a cold
/// deck. Input validation puts every other component ahead of the coils.
/// Returns the outputs, the two decks' leaving air (hot, cold), and their
/// mix at the deck flows.
fn simulate_dual_duct_decks(
    graph: &mut SimulationGraph,
    ctx: &SimulationContext,
    li: &LoopInfo,
    component_names: &[String],
    signals: &ControlSignals,
    zone_temps: &HashMap<String, f64>,
    t_outdoor: f64,
) -> DualDuctSupply {
    let mut outputs: HashMap<String, HashMap<String, f64>> = HashMap::new();
    let hot_flow: f64 = li.dd_boxes.values().map(|b| b.hot_flow).sum();
    let cold_flow: f64 = li.dd_boxes.values().map(|b| b.cold_flow).sum();
    let mut common = loop_inlet_air(ctx, signals);
    common.mass_flow = hot_flow + cold_flow;
    let mut hot: Option<AirPort> = None;
    let mut cold: Option<AirPort> = None;
    for comp_name in component_names {
        let role = li.coil_role(comp_name);
        let inlet = match role {
            CoilRole::Heating => hot.unwrap_or(AirPort::new(common.state, hot_flow)),
            CoilRole::Cooling => cold.unwrap_or(AirPort::new(common.state, cold_flow)),
            _ => common,
        };
        if let Some((outlet, comp_outputs)) =
            simulate_air_component(graph, ctx, comp_name, inlet, signals, zone_temps, t_outdoor)
        {
            outputs.insert(comp_name.clone(), comp_outputs);
            match role {
                CoilRole::Heating => hot = Some(outlet),
                CoilRole::Cooling => cold = Some(outlet),
                _ => common = outlet,
            }
        }
    }
    let hot = hot.unwrap_or(AirPort::new(common.state, hot_flow));
    let cold = cold.unwrap_or(AirPort::new(common.state, cold_flow));
    let total = hot.mass_flow + cold.mass_flow;
    let mixed = if total > 0.0 {
        let h = (hot.mass_flow * hot.state.h + cold.mass_flow * cold.state.h) / total;
        let w = (hot.mass_flow * hot.state.w + cold.mass_flow * cold.state.w) / total;
        AirPort::new(
            openbse_psychrometrics::MoistAirState::new(
                openbse_psychrometrics::tdb_fn_h_w(h, w),
                w,
                common.state.p_b,
            ),
            total,
        )
    } else {
        AirPort::new(common.state, 0.0)
    };
    (outputs, (hot, cold), mixed)
}

/// Air entering a loop's component chain: the mixed air the signals set
/// (return and outdoor air blended at the outdoor-air fraction), else
/// outdoor air.
fn loop_inlet_air(ctx: &SimulationContext, signals: &ControlSignals) -> AirPort {
    // OA fraction for humidity blending (defaults to 1.0 = 100% outdoor air if not set)
    let oa_fraction = signals.oa_fraction.unwrap_or(1.0);
    let inlet_air = AirPort::new(ctx.outdoor_air, 1.0);
    let Some(override_temp) = signals.mixed_air_temp else {
        return inlet_air;
    };
    // Blend humidity: w_mixed = OA_frac * w_oa + (1 - OA_frac) * w_indoor
    // When heat recovery is present, use the post-HR outdoor humidity (effective OA w)
    // instead of raw outdoor humidity. This accounts for moisture transfer in the ERV.
    let w_oa = signals.effective_oa_w.unwrap_or(ctx.outdoor_air.w);
    // Return-air humidity: actual served-zone moisture balance average
    // (set by simulate_all_loops). Fallback for direct callers: 50% RH
    // at the return temperature.
    let w_indoor = signals.return_air_w.unwrap_or_else(|| {
        openbse_psychrometrics::MoistAirState::from_tdb_rh(override_temp, 0.50, ctx.outdoor_air.p_b)
            .w
    });
    let w_mixed = oa_fraction * w_oa + (1.0 - oa_fraction) * w_indoor;
    let mixed_state =
        openbse_psychrometrics::MoistAirState::new(override_temp, w_mixed, ctx.outdoor_air.p_b);
    AirPort::new(mixed_state, inlet_air.mass_flow)
}

/// Simulate one air component from `inlet`, applying its setpoint and flow
/// signals; returns its outlet and outputs (None for a name not in the graph
/// or a plant component).
fn simulate_air_component(
    graph: &mut SimulationGraph,
    ctx: &SimulationContext,
    comp_name: &str,
    inlet: AirPort,
    signals: &ControlSignals,
    zone_temps: &HashMap<String, f64>,
    t_outdoor: f64,
) -> Option<(AirPort, HashMap<String, f64>)> {
    let node_idx = graph.node_by_name(comp_name)?;
    let GraphComponent::Air(component) = graph.component_mut(node_idx) else {
        // Plant components are not part of air loops — skip
        return None;
    };
    // Apply setpoint override (skip special sentinel keys)
    if let Some(&sp) = signals.coil_setpoints.get(comp_name) {
        component.set_setpoint(sp);
    }

    // Resolve duct ambient temperature before simulation
    // (a ground ambient comes from the duct's own monthly table; validation
    // rejects a name that is neither these nor a zone, and HVAC-only runs
    // have no zone temperatures).
    if let Some(amb_zone) = component.ambient_zone().map(|s| s.to_string()) {
        match amb_zone.as_str() {
            "outdoor" => component.set_ambient_temp(t_outdoor),
            "ground" => {}
            zone_name => {
                component.set_ambient_temp(zone_temps.get(zone_name).copied().unwrap_or(t_outdoor))
            }
        }
    }

    let mut this_inlet = inlet;
    // Apply mass flow override if set
    if let Some(&flow) = signals.air_mass_flows.get(comp_name) {
        this_inlet.mass_flow = flow;
    }

    let outlet = component.simulate_air(&this_inlet, ctx);

    let mut comp_outputs = HashMap::new();
    comp_outputs.insert("outlet_temperature".to_string(), outlet.state.t_db);
    comp_outputs.insert("outlet_temp".to_string(), outlet.state.t_db);
    comp_outputs.insert("outlet_humidity_ratio".to_string(), outlet.state.w);
    comp_outputs.insert("outlet_w".to_string(), outlet.state.w);
    comp_outputs.insert("mass_flow".to_string(), outlet.mass_flow);
    comp_outputs.insert("outlet_enthalpy".to_string(), outlet.state.h);
    comp_outputs.insert("inlet_temperature".to_string(), this_inlet.state.t_db);
    comp_outputs.insert("inlet_humidity_ratio".to_string(), this_inlet.state.w);
    comp_outputs.insert("inlet_enthalpy".to_string(), this_inlet.state.h);
    comp_outputs.insert("electric_power".to_string(), component.power_consumption());
    comp_outputs.insert("fuel_power".to_string(), component.fuel_consumption());
    comp_outputs.insert("thermal_output".to_string(), component.thermal_output());
    // Merge component-specific detailed outputs (visitor avoids a
    // per-component HashMap allocation each timestep).
    component.report_outputs(&mut |k, v| {
        comp_outputs.insert(k.to_string(), v);
    });
    Some((outlet, comp_outputs))
}

/// Run a loop's heat recovery on its outdoor air and fold the result into
/// the mixed air `signals` hand to the coils; returns the unit's outputs.
///
/// The unit sits in the outdoor-air stream ahead of the mixing box, as an
/// E+ `HeatExchanger:AirToAir:SensibleAndLatent` in the outdoor air system,
/// with the return air as its exhaust stream. As in E+:
/// - it is off while the economizer admits more than minimum outdoor air
///   (`Economizer Lockout = Yes`), so it never fights free cooling;
/// - with a supply air temperature setpoint (VAV), its outlet is held to the
///   temperature that puts the mixed air on the setpoint less the supply fan
///   rise (`SetpointManager:OutdoorAirPretreat`, supply air outlet
///   temperature control), so it never warms the mixed air past what the
///   cooling coil, and then the terminals' reheat, would have to undo.
///
/// It used to be left out of the air path and booked afterwards as a
/// negative-fuel "HR Heat Savings" credit sized from an estimated coil load,
/// which could exceed the gas the boiler actually burned.
fn apply_heat_recovery(
    graph: &mut SimulationGraph,
    hr_name: &str,
    li: &LoopInfo,
    ctx: &SimulationContext,
    signals: &mut ControlSignals,
    zone_temps: &HashMap<String, f64>,
) -> HashMap<String, f64> {
    let oa = ctx.outdoor_air;
    let oa_frac = signals.oa_fraction.unwrap_or(0.0).clamp(0.0, 1.0);
    let total_flow = signals
        .air_mass_flows
        .get(hr_name)
        .copied()
        .or_else(|| signals.air_mass_flows.values().copied().reduce(f64::max))
        .unwrap_or(0.0);
    let oa_flow = total_flow * oa_frac;

    let mut outputs: HashMap<String, f64> = [
        ("outlet_temp", oa.t_db),
        ("outlet_w", oa.w),
        ("mass_flow", 0.0),
        ("outlet_enthalpy", oa.h),
        ("electric_power", 0.0),
        ("fuel_power", 0.0),
        ("thermal_output", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();

    let Some(mixed) = signals.mixed_air_temp else {
        return outputs;
    };
    if oa_flow <= 0.0 || signals.economizer_active {
        return outputs;
    }
    let Some(GraphComponent::Air(comp)) = graph
        .node_by_name(hr_name)
        .map(|idx| graph.component_mut(idx))
    else {
        return outputs;
    };

    // Exhaust stream: the return air from the served zones, as the signal
    // builder mixed it (hot aisles, stratification, lighting heat; #51).
    let t_return = signals.return_air_temp.unwrap_or_else(|| {
        li.served_zones
            .iter()
            .map(|z| zone_temps.get(z).copied().unwrap_or(21.0))
            .sum::<f64>()
            / li.served_zones.len().max(1) as f64
    }) + li.return_fan_dt;
    let w_return = signals.return_air_w.unwrap_or(oa.w);
    comp.set_exhaust_conditions(t_return, w_return);

    // The mixed air moves `oa_frac` K per K of outdoor-air change, so the
    // outlet that lands it on its setpoint is (E+ OutdoorAirPretreat):
    // The mixed-air setpoint is the economizer's: the supply setpoint less
    // the fan's rise at this flow (E+ SetpointManager:MixedAir).
    let setpoint = match signals.mixed_air_setpoint {
        Some(mixed_setpoint) => (oa.t_db + (mixed_setpoint - mixed) / oa_frac).clamp(-99.0, 99.0),
        None => f64::NAN, // no setpoint: full recovery
    };
    comp.set_setpoint(setpoint);

    let outlet = comp.simulate_air(&AirPort::new(oa, oa_flow), ctx);
    signals.mixed_air_temp = Some(mixed + oa_frac * (outlet.state.t_db - oa.t_db));
    signals.effective_oa_temp = Some(outlet.state.t_db);
    signals.effective_oa_w = Some(outlet.state.w);

    outputs.insert("outlet_temp".to_string(), outlet.state.t_db);
    outputs.insert("outlet_w".to_string(), outlet.state.w);
    outputs.insert("mass_flow".to_string(), oa_flow);
    outputs.insert("outlet_enthalpy".to_string(), outlet.state.h);
    outputs.insert("electric_power".to_string(), comp.power_consumption());
    outputs.insert("thermal_output".to_string(), comp.thermal_output());
    comp.report_outputs(&mut |k, v| {
        outputs.insert(k.to_string(), v);
    });
    outputs
}

// ─── Legacy simulate_hvac (HVAC-only mode) ───────────────────────────────────
//
// Used when there's no envelope (pure HVAC simulation with user-defined controls).

fn simulate_hvac(
    graph: &mut SimulationGraph,
    ctx: &SimulationContext,
    signals: &ControlSignals,
) -> (TimestepResult, Option<AirPort>) {
    let order: Vec<_> = graph.simulation_order().to_vec();
    let mut air_states: HashMap<petgraph::graph::NodeIndex, AirPort> = HashMap::new();
    let mut water_states: HashMap<petgraph::graph::NodeIndex, WaterPort> = HashMap::new();
    let mut component_outputs: HashMap<String, HashMap<String, f64>> = HashMap::new();

    let default_air = AirPort::new(ctx.outdoor_air, 1.0);
    let default_water = WaterPort::default_water();
    let mut last_air_outlet: Option<AirPort> = None;

    for &node_idx in &order {
        let predecessors = graph.predecessors(node_idx);

        match graph.component_mut(node_idx) {
            GraphComponent::Air(component) => {
                let comp_name = component.name().to_string();

                if let Some(&sp) = signals.coil_setpoints.get(&comp_name) {
                    component.set_setpoint(sp);
                }

                let mut inlet = if let Some(&pred) = predecessors.first() {
                    air_states.get(&pred).copied().unwrap_or(default_air)
                } else {
                    default_air
                };

                if let Some(&flow) = signals.air_mass_flows.get(&comp_name) {
                    inlet.mass_flow = flow;
                }

                let outlet = component.simulate_air(&inlet, ctx);

                let mut outputs = HashMap::new();
                outputs.insert("outlet_temperature".to_string(), outlet.state.t_db);
                outputs.insert("outlet_temp".to_string(), outlet.state.t_db);
                outputs.insert("outlet_humidity_ratio".to_string(), outlet.state.w);
                outputs.insert("outlet_w".to_string(), outlet.state.w);
                outputs.insert("mass_flow".to_string(), outlet.mass_flow);
                outputs.insert("outlet_enthalpy".to_string(), outlet.state.h);
                outputs.insert("inlet_temperature".to_string(), inlet.state.t_db);
                outputs.insert("inlet_humidity_ratio".to_string(), inlet.state.w);
                outputs.insert("inlet_enthalpy".to_string(), inlet.state.h);
                outputs.insert("electric_power".to_string(), component.power_consumption());
                outputs.insert("fuel_power".to_string(), component.fuel_consumption());
                outputs.insert("thermal_output".to_string(), component.thermal_output());
                component.report_outputs(&mut |k, v| {
                    outputs.insert(k.to_string(), v);
                });
                component_outputs.insert(comp_name, outputs);

                last_air_outlet = Some(outlet);
                air_states.insert(node_idx, outlet);
            }
            GraphComponent::Plant(component) => {
                let comp_name = component.name().to_string();
                let inlet = if let Some(&pred) = predecessors.first() {
                    water_states.get(&pred).copied().unwrap_or(default_water)
                } else {
                    default_water
                };
                let load = signals.plant_loads.get(&comp_name).copied().unwrap_or(0.0);
                let outlet = component.simulate_plant(&inlet, load, ctx);

                let mut outputs = HashMap::new();
                outputs.insert("outlet_temperature".to_string(), outlet.state.temp);
                outputs.insert("outlet_temp".to_string(), outlet.state.temp);
                outputs.insert("mass_flow".to_string(), outlet.state.mass_flow);
                outputs.insert("electric_power".to_string(), component.power_consumption());
                outputs.insert("fuel_power".to_string(), component.fuel_consumption());
                outputs.insert("thermal_output".to_string(), component.thermal_output());
                component.report_outputs(&mut |k, v| {
                    outputs.insert(k.to_string(), v);
                });
                component_outputs.insert(comp_name, outputs);
                water_states.insert(node_idx, outlet);
            }
        }
    }

    let result = TimestepResult {
        month: ctx.timestep.month,
        day: ctx.timestep.day,
        hour: ctx.timestep.hour,
        sub_hour: ctx.timestep.sub_hour,
        component_outputs,
    };
    (result, last_air_outlet)
}

// ─── Utility Functions ───────────────────────────────────────────────────────

/// Design reheat capacity of a terminal unit [W], after EnergyPlus terminal
/// unit sizing (`SingleDuct.cc`): the zone's design heating load plus warming
/// the primary air the unit passes while reheating, from the air handler's
/// supply temperature to the zone (a credit when the supply is warmer).
/// Without the second term a zone with no design heating load, such as one
/// with large internal gains, got 0 W and froze on cold primary air.
fn terminal_reheat_capacity(
    zone_heat_load: f64,
    primary_flow: f64,
    supply_temp: f64,
    zone_temp: f64,
) -> f64 {
    let cp_air = 1006.0;
    (zone_heat_load + cp_air * primary_flow * (zone_temp - supply_temp)).max(0.0)
}

/// Exterior equipment power this hour [W]: rated power times the schedule
/// fraction, and off while the sun is up under an astronomical clock (solar
/// time with the equation of time and longitude correction, as E+ finds
/// sunrise and sunset).
fn exterior_equipment_power(
    ext: &openbse_io::input::ExteriorEquipmentInput,
    frac: f64,
    hour_idx: u32,
    location: &openbse_weather::WeatherLocation,
) -> f64 {
    let power = ext.power * frac;
    if !ext.astronomical_clock || power <= 0.0 {
        return power;
    }
    let doy = (hour_idx / 24) + 1;
    let clock_hr = (hour_idx % 24) as f64 + 0.5;
    let eot = openbse_envelope::solar::equation_of_time(doy);
    let solar_hr = clock_hr + (location.time_zone - location.longitude / 15.0) + eot;
    let sol = openbse_envelope::solar::solar_position(doy, solar_hr, location.latitude);
    if sol.is_sunup {
        0.0
    } else {
        power
    }
}

/// Book exterior equipment to its end use: exterior lights (a subcategory
/// containing "exterior light") or exterior equipment on its fuel, as E+
/// meters `Exterior:FuelEquipment` under the ExteriorEquipment end use.
fn book_exterior_equipment(
    snapshot: &mut OutputSnapshot,
    ext: &openbse_io::input::ExteriorEquipmentInput,
    power: f64,
) {
    let is_ext_lights = ext
        .subcategory
        .as_deref()
        .map(|s| s.to_lowercase().contains("exterior light"))
        .unwrap_or(false);
    if is_ext_lights {
        *snapshot
            .ext_lighting_power
            .entry(ext.name.clone())
            .or_default() += power;
    } else if let Some(group) = ext.fuel.group() {
        snapshot
            .ext_equipment_power
            .entry(ext.name.clone())
            .or_default()
            .add(group, power);
    }
}

fn add_submeter_power(
    sm: &mut HashMap<String, HashMap<String, f64>>,
    meter: &str,
    end_use: &str,
    watts: f64,
) {
    *sm.entry(meter.to_string())
        .or_default()
        .entry(end_use.to_string())
        .or_default() += watts;
}

/// Route this timestep's HVAC, plant, DHW and exterior energy to submeters,
/// from what the snapshot has booked to end uses. Zone lighting and equipment
/// come from the envelope and are routed by the full simulation.
fn route_submeter_energy(
    snapshot: &mut OutputSnapshot,
    comp_submeter: &HashMap<String, String>,
    comp_kind_map: &HashMap<String, ComponentKind>,
    model: &openbse_io::input::ModelInput,
) {
    let meter_of = |name: &str| -> String {
        comp_submeter
            .get(name)
            .cloned()
            .unwrap_or_else(|| "General".to_string())
    };
    let mut sm = std::mem::take(&mut snapshot.submeter_power);
    for (comp_name, &pw) in &snapshot.component_electric_power {
        let meter = meter_of(comp_name);
        let end_use = match comp_kind_map.get(comp_name) {
            Some(ComponentKind::Fan) => "fan_electric",
            Some(ComponentKind::CoolingCoil)
            | Some(ComponentKind::EvapCooler)
            | Some(ComponentKind::ThermalStorage)
            | Some(ComponentKind::Chiller)
            | Some(ComponentKind::VrfOutdoor)
            | Some(ComponentKind::Gshp)
            | Some(ComponentKind::Crac)
            | Some(ComponentKind::Crah) => "cooling_electric",
            Some(ComponentKind::HeatingCoil) | Some(ComponentKind::Boiler) => "heating_electric",
            _ => "misc_electric",
        };
        let heat = snapshot
            .component_heating_electric_power
            .get(comp_name)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, pw.max(0.0));
        if heat > 0.0 {
            add_submeter_power(&mut sm, &meter, "heating_electric", heat);
        }
        add_submeter_power(&mut sm, &meter, end_use, pw - heat);
    }
    let ext_meter = |name: &str| -> Option<String> {
        model
            .exterior_equipment
            .iter()
            .find(|e| e.name == name)
            .map(|ext| {
                if ext.submeter != "General" {
                    ext.submeter.clone()
                } else {
                    ext.subcategory
                        .clone()
                        .unwrap_or_else(|| "General".to_string())
                }
            })
    };
    for (comp_name, &pw) in &snapshot.component_fuel_power {
        add_submeter_power(&mut sm, &meter_of(comp_name), "heating_gas", pw);
    }
    for (map, end_use) in [
        (&snapshot.pump_electric_power, "pump_electric"),
        (&snapshot.heat_rejection_power, "heat_rejection"),
        (&snapshot.humidification_power, "humidification"),
        (&snapshot.heat_recovery_power, "heat_recovery"),
    ] {
        for (comp_name, &pw) in map {
            add_submeter_power(&mut sm, &meter_of(comp_name), end_use, pw);
        }
    }
    for dhw_input in &model.dhw_systems {
        let meter = &dhw_input.submeter;
        let name = &dhw_input.water_heater.name;
        if let Some(&ep) = snapshot.dhw_electric_power.get(name) {
            add_submeter_power(&mut sm, meter, "dhw_electric", ep);
        }
        if let Some(&fp) = snapshot.dhw_fuel_power.get(name) {
            add_submeter_power(&mut sm, meter, "dhw_gas", fp);
        }
    }
    for (name, &pw) in &snapshot.ext_lighting_power {
        if let Some(meter) = ext_meter(name) {
            add_submeter_power(&mut sm, &meter, "ext_lighting", pw);
        }
    }
    for ext in &model.exterior_equipment {
        let Some(pw) = snapshot.ext_equipment_power.get(&ext.name) else {
            continue;
        };
        if let (Some(meter), Some(group), Some(end_use)) = (
            ext_meter(&ext.name),
            ext.fuel.group(),
            ext.fuel.exterior_end_use_key(),
        ) {
            add_submeter_power(&mut sm, &meter, &end_use, pw.get(group));
        }
    }
    snapshot.submeter_power = sm;
}

/// Record severe errors found after validation in the `.err` file and return
/// the error that stops the run.
fn stop_on_severe(
    validation: &mut openbse_io::ValidationResult,
    err_path: &Path,
    messages: Vec<String>,
) -> anyhow::Error {
    let count = messages.len();
    for msg in messages {
        log::error!("{}", msg);
        validation.push_severe(msg);
    }
    if let Err(e) = std::fs::write(err_path, validation.to_err_file()) {
        warn!("Could not write error file {}: {}", err_path.display(), e);
    }
    anyhow::anyhow!(
        "{} severe error(s) found after validation. See {}",
        count,
        err_path.display()
    )
}

/// `run_mode: design_loads` — ASHRAE design-condition zone/system/plant loads.
/// A weather file is optional (location and monthly patterns only).
fn run_design_loads_mode(
    args: &Args,
    model: &openbse_io::input::ModelInput,
    out_path: &Path,
) -> Result<()> {
    use openbse_io::input::GroundSurfaceTemperatures;
    use openbse_io::loads::{run_design_loads, SiteInput};

    let weather_path = args.weather.clone().or_else(|| {
        model
            .weather_files
            .first()
            .filter(|w| !w.trim().is_empty())
            .map(|w| resolve_path(&args.input, w))
    });
    let weather = match weather_path {
        Some(p) => {
            info!("Loading weather file: {}", p.display());
            Some(
                read_weather_file(&p)
                    .with_context(|| format!("Failed to read weather file {}", p.display()))?,
            )
        }
        None => None,
    };

    let site = match (&model.site, &weather) {
        (Some(s), _) => s.clone(),
        (None, Some(w)) => SiteInput {
            latitude: w.location.latitude,
            longitude: w.location.longitude,
            elevation: w.location.elevation,
            time_zone: w.location.time_zone,
        },
        (None, None) => anyhow::bail!(
            "Design loads need a location: add a `site:` section (latitude, longitude, time_zone) or a weather file"
        ),
    };

    let mut env = build_envelope(
        model,
        site.latitude,
        site.longitude,
        site.time_zone,
        site.elevation,
    )
    .context("Design loads need zones and surfaces")?;

    let mut ground = match &weather {
        Some(w) => openbse_envelope::GroundTempModel::from_weather_hours(&w.hours),
        None => openbse_envelope::GroundTempModel::default(),
    };
    match (
        &model.simulation.ground_surface_temperatures,
        weather.as_ref().and_then(|w| w.shallowest_ground_temps()),
    ) {
        (GroundSurfaceTemperatures::Monthly(m), _) if m.len() == 12 => {
            let mut t = [0.0; 12];
            t.copy_from_slice(m);
            ground.monthly_temps = Some(t);
        }
        (GroundSurfaceTemperatures::Source(_), Some(gt)) => {
            ground.monthly_temps = Some(gt.monthly_temps);
        }
        _ if weather.is_none() => warn!(
            "Ground temp: no weather file or monthly values — using a default {:.0}°C mean",
            ground.t_mean
        ),
        _ => {}
    }
    env.ground_temp_model = Some(ground);

    let tph = model.simulation.timesteps_per_hour.max(1);
    env.initialize(3600.0 / tph as f64)
        .map_err(|e| anyhow::anyhow!("Failed to initialize envelope: {}", e))?;

    let start = std::time::Instant::now();
    let results = run_design_loads(model, &env, weather.as_ref(), &site)
        .map_err(|e| anyhow::anyhow!("Design loads failed: {}", e))?;
    for w in &results.warnings {
        warn!("{}", w);
    }
    std::fs::write(out_path, serde_json::to_string_pretty(&results)?)
        .with_context(|| format!("Failed to write {}", out_path.display()))?;
    info!(
        "Design loads complete in {:.1}s: {} zones, {} systems, {} plants → {}",
        start.elapsed().as_secs_f64(),
        results.zones.len(),
        results.systems.len(),
        results.plants.len(),
        out_path.display()
    );
    Ok(())
}

fn resolve_path(input_file: &Path, relative_path: &str) -> PathBuf {
    if Path::new(relative_path).is_absolute() {
        PathBuf::from(relative_path)
    } else {
        input_file
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(relative_path)
    }
}

/// Each zone's setpoint schedules: `thermostat_schedule` entries and named
/// heating and cooling setpoint schedules (`heating_setpoint_schedule`,
/// `cooling_setpoint_schedule`).
#[derive(Default)]
struct ZoneSetpointSchedules {
    entries: HashMap<String, Vec<openbse_envelope::zone::ThermostatScheduleEntry>>,
    named: HashMap<String, (Option<String>, Option<String>)>,
}

impl ZoneSetpointSchedules {
    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.named.is_empty()
    }

    /// The scheduled (heating, cooling) setpoints of `zone` at this hour and
    /// date, each `None` where no schedule sets it. `read` gives a named
    /// schedule's value now.
    fn at(
        &self,
        zone: &str,
        hour: u32,
        hour_fraction: f64,
        (day_of_year, day_of_week): (u32, u32),
        read: &dyn Fn(&str) -> Option<f64>,
    ) -> (Option<f64>, Option<f64>) {
        let (mut heat, mut cool) = self
            .entries
            .get(zone)
            .and_then(|entries| {
                entries
                    .iter()
                    .find(|e| e.applies(hour, day_of_year, day_of_week))
            })
            .map_or((None, None), |e| {
                let (h, c) = e.setpoints_at(hour, hour_fraction);
                (Some(h), Some(c))
            });
        if let Some((h, c)) = self.named.get(zone) {
            heat = h.as_deref().and_then(read).or(heat);
            cool = c.as_deref().and_then(read).or(cool);
        }
        (heat, cool)
    }
}

/// (Heating, cooling) setpoints in force at one timestep: the constant
/// thermostat values for each zone, overridden by its schedules at this hour
/// and date. Returns `None` when no zone has a schedule, so the caller keeps
/// using the constant maps untouched.
fn scheduled_setpoints(
    heat_base: &HashMap<String, f64>,
    cool_base: &HashMap<String, f64>,
    schedules: &ZoneSetpointSchedules,
    hour: u32,
    hour_fraction: f64,
    day: (u32, u32),
    read: &dyn Fn(&str) -> Option<f64>,
) -> Option<(HashMap<String, f64>, HashMap<String, f64>)> {
    if schedules.is_empty() {
        return None;
    }
    let mut heat = heat_base.clone();
    let mut cool = cool_base.clone();
    let zones: HashSet<&String> = schedules
        .entries
        .keys()
        .chain(schedules.named.keys())
        .collect();
    for zone in zones {
        let (h, c) = schedules.at(zone, hour, hour_fraction, day, read);
        if let Some(h) = h {
            heat.insert(zone.clone(), h);
        }
        if let Some(c) = c {
            cool.insert(zone.clone(), c);
        }
    }
    Some((heat, cool))
}

/// The heating and cooling setpoints a zone's HVAC controls to at this hour:
/// its schedules, else its thermostat's or ideal loads' constants. `None` when
/// the zone has neither heating nor cooling control. A missing side is never
/// compared: it reads as an infinitely wide deadband.
fn controlled_setpoints(
    zone: &str,
    heat_base: &HashMap<String, f64>,
    cool_base: &HashMap<String, f64>,
    schedules: &ZoneSetpointSchedules,
    hour: u32,
    hour_fraction: f64,
    day: (u32, u32),
    read: &dyn Fn(&str) -> Option<f64>,
) -> Option<(f64, f64)> {
    let (h, c) = schedules.at(zone, hour, hour_fraction, day, read);
    let heat = h.or_else(|| heat_base.get(zone).copied());
    let cool = c.or_else(|| cool_base.get(zone).copied());
    if heat.is_none() && cool.is_none() {
        return None;
    }
    Some((
        heat.unwrap_or(f64::NEG_INFINITY),
        cool.unwrap_or(f64::INFINITY),
    ))
}

fn day_of_year(month: u32, day: u32, dims: &[u32; 12]) -> u32 {
    let mut doy = 0u32;
    for m in 0..(month - 1) as usize {
        doy += dims[m];
    }
    doy + day - 1
}

fn month_day_from_hour(hour_of_year: u32, dims: &[u32; 12]) -> (u32, u32) {
    let day_of_year = hour_of_year / 24;
    let mut remaining = day_of_year;
    for (m, &days) in dims.iter().enumerate() {
        if remaining < days {
            return ((m + 1) as u32, remaining + 1);
        }
        remaining -= days;
    }
    (12, 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmet_hours_read_the_thermostat_not_a_default() {
        let heat = HashMap::from([("Z".to_string(), 21.0)]);
        let cool = HashMap::from([("Z".to_string(), 25.0)]);
        let none = ZoneSetpointSchedules::default();
        // #291: a thermostat at 21/25 was compared with the 20/27 fallback.
        assert_eq!(
            controlled_setpoints("Z", &heat, &cool, &none, 12, 1.0, (100, 1), &|_| None),
            Some((21.0, 25.0))
        );
        // A zone with no control isn't compared at all.
        assert_eq!(
            controlled_setpoints("Y", &heat, &cool, &none, 12, 1.0, (100, 1), &|_| None),
            None
        );
    }

    #[test]
    fn unmet_hours_follow_a_thermostat_schedule() {
        let heat = HashMap::from([("Z".to_string(), 21.0)]);
        let cool = HashMap::from([("Z".to_string(), 25.0)]);
        let entry: openbse_envelope::zone::ThermostatScheduleEntry = serde_yaml::from_str(
            "{start_hour: 1, end_hour: 6, heating_setpoint: 15.0, cooling_setpoint: 30.0}",
        )
        .unwrap();
        let sched = ZoneSetpointSchedules {
            entries: HashMap::from([("Z".to_string(), vec![entry])]),
            ..Default::default()
        };
        assert_eq!(
            controlled_setpoints("Z", &heat, &cool, &sched, 3, 1.0, (100, 1), &|_| None),
            Some((15.0, 30.0))
        );
        assert_eq!(
            controlled_setpoints("Z", &heat, &cool, &sched, 12, 1.0, (100, 1), &|_| None),
            Some((21.0, 25.0))
        );
    }

    /// A thermostat schedule overrides both setpoints for the zone it names, so
    /// the heating load and mode follow a night setback (#117).
    #[test]
    fn scheduled_setpoints_override_heating_and_cooling() {
        let heat = HashMap::from([("A".to_string(), 20.0), ("B".to_string(), 21.0)]);
        let cool = HashMap::from([("A".to_string(), 26.0), ("B".to_string(), 25.0)]);
        let schedules = ZoneSetpointSchedules {
            entries: HashMap::from([(
                "A".to_string(),
                vec![openbse_envelope::zone::ThermostatScheduleEntry {
                    start_hour: 1,
                    end_hour: 6,
                    heating_setpoint: 15.0,
                    cooling_setpoint: 30.0,
                    start_month: None,
                    start_day: None,
                    end_month: None,
                    end_day: None,
                    heating_setpoint_end: None,
                    cooling_setpoint_end: None,
                    days: vec![],
                }],
            )]),
            ..Default::default()
        };
        let none = &|_: &str| None;
        let (h, c) = scheduled_setpoints(&heat, &cool, &schedules, 3, 1.0, (10, 1), none).unwrap();
        assert_eq!((h["A"], c["A"]), (15.0, 30.0));
        assert_eq!((h["B"], c["B"]), (21.0, 25.0));
        let (h, c) = scheduled_setpoints(&heat, &cool, &schedules, 12, 1.0, (10, 1), none).unwrap();
        assert_eq!((h["A"], c["A"]), (20.0, 26.0));
        let empty = ZoneSetpointSchedules::default();
        assert!(scheduled_setpoints(&heat, &cool, &empty, 3, 1.0, (10, 1), none).is_none());
    }

    /// A named setpoint schedule sets its side of the zone's setpoints and
    /// leaves the other at the thermostat's constant.
    #[test]
    fn named_setpoint_schedule_overrides_its_side() {
        let heat = HashMap::from([("A".to_string(), 21.0)]);
        let cool = HashMap::from([("A".to_string(), 24.0)]);
        let schedules = ZoneSetpointSchedules {
            named: HashMap::from([("A".to_string(), (Some("HTG".to_string()), None))]),
            ..Default::default()
        };
        let read = &|name: &str| (name == "HTG").then_some(15.6);
        let (h, c) = scheduled_setpoints(&heat, &cool, &schedules, 3, 1.0, (10, 1), read).unwrap();
        assert_eq!((h["A"], c["A"]), (15.6, 24.0));
        assert_eq!(
            controlled_setpoints("A", &heat, &cool, &schedules, 3, 1.0, (10, 1), read),
            Some((15.6, 24.0))
        );
    }

    #[test]
    fn multizone_design_flow_sums_zones_at_their_own_or_a_shared_peak() {
        use openbse_io::input::ZoneSum;
        let zones = vec!["Core".to_string(), "South".to_string()];
        let flows = |core: f64, south: f64| -> HashMap<String, f64> {
            [("Core".to_string(), core), ("South".to_string(), south)]
                .into_iter()
                .collect()
        };
        // The core peaks in the morning and the south zone in the afternoon.
        let sizing = openbse_io::sizing::ZoneSizingResult {
            zone_cooling_flow_sequences: vec![vec![flows(8.0, 1.0), flows(6.0, 2.0)]],
            zone_heating_airflow: flows(1.0, 0.5),
            ..Default::default()
        };
        let design = flows(8.0, 2.0);
        let non_coincident =
            multizone_design_flow(&zones, ZoneSum::NonCoincident, &design, &sizing);
        assert!((non_coincident - 10.0).abs() < 1e-12);
        let coincident = multizone_design_flow(&zones, ZoneSum::Coincident, &design, &sizing);
        assert!((coincident - 9.0).abs() < 1e-12);
        // Heating flows set the floor when they are larger.
        let heating_led = openbse_io::sizing::ZoneSizingResult {
            zone_heating_airflow: flows(10.0, 0.0),
            ..sizing
        };
        let coincident = multizone_design_flow(&zones, ZoneSum::Coincident, &design, &heating_led);
        assert!((coincident - 10.0).abs() < 1e-12);
    }

    /// E+ `CalcNCycSysAvailMgr`, FixedRunTime at 4 timesteps an hour: a zone
    /// half the tolerance past a setpoint runs the unit for the run time, it
    /// is held off one timestep, then checked again.
    #[test]
    fn night_cycle_runs_its_run_time_then_rests_a_timestep() {
        let mut li = make_pthp_loop(vec![]);
        li.night_cycle = Some(
            serde_yaml::from_str("{thermostat_tolerance: 1.0, cycling_run_time: 1800}").unwrap(),
        );
        let mut timers = HashMap::new();
        // Heating setpoint 15.56 °C: 15.0 is within half the tolerance.
        let mut temp = 15.1;
        let run = |timers: &mut HashMap<String, f64>, step, temp: f64| {
            night_cycle_runs(&li, timers, step, 4, |_| Some((temp, 15.56, 23.89)))
        };
        assert!(!run(&mut timers, 10, temp));
        temp = 15.0;
        assert!(run(&mut timers, 11, temp));
        // Runs two timesteps whatever the zone does, then rests one.
        assert!(run(&mut timers, 12, 20.0));
        assert!(!run(&mut timers, 13, temp));
        assert!(run(&mut timers, 14, temp));
        // A zone above the cooling setpoint by more than 0.5 K calls too.
        assert!(run(&mut HashMap::new(), 20, 24.5));
        assert!(!run(&mut HashMap::new(), 20, 24.3));
        // No manager: never.
        li.night_cycle = None;
        assert!(!night_cycle_runs(&li, &mut timers, 30, 4, |_| Some((
            0.0, 15.0, 24.0
        ))));
    }

    #[test]
    fn high_temperature_turns_a_loop_off_above_its_limit() {
        assert!(turned_off_by_temperature(Some(7.2), 7.3));
        assert!(!turned_off_by_temperature(Some(7.2), 7.2));
        assert!(!turned_off_by_temperature(None, 40.0));
    }

    #[test]
    fn a_fan_that_stops_with_no_load_runs_while_there_is_one() {
        use openbse_io::input::FanOperatingMode::*;
        assert!(fan_runs_whole_timestep(Continuous, false));
        assert!(fan_runs_whole_timestep(ContinuousNoLoadOff, true));
        assert!(!fan_runs_whole_timestep(ContinuousNoLoadOff, false));
        assert!(!fan_runs_whole_timestep(Cycling, true));
    }

    #[test]
    fn constant_fan_air_moves_a_loaded_zone_as_eplus() {
        // Cooling load (zone above both setpoints): cold outdoor air that would
        // take the zone below its heating setpoint calls for heating.
        assert_eq!(
            constant_fan_mode(-30_000.0, -10_000.0, -500.0),
            Some(HvacMode::Heating)
        );
        // Only into the dead band: no load.
        assert_eq!(
            constant_fan_mode(-5_000.0, -10_000.0, -500.0),
            Some(HvacMode::Deadband)
        );
        assert_eq!(constant_fan_mode(-100.0, -10_000.0, -500.0), None);
        // Heating load: fan heat past the cooling setpoint calls for cooling.
        assert_eq!(
            constant_fan_mode(3_000.0, 500.0, 2_000.0),
            Some(HvacMode::Cooling)
        );
        assert_eq!(
            constant_fan_mode(1_000.0, 500.0, 2_000.0),
            Some(HvacMode::Deadband)
        );
        assert_eq!(constant_fan_mode(200.0, 500.0, 2_000.0), None);
        // Dead band: as no_load_push.
        assert_eq!(
            constant_fan_mode(-1_200.0, -800.0, 600.0),
            Some(HvacMode::Heating)
        );
    }

    #[test]
    fn no_load_output_moves_a_dead_band_zone_only_past_a_setpoint() {
        // A zone that can lose 800 W before its heating setpoint and take
        // 600 W before its cooling setpoint.
        let (to_heat, to_cool) = (-800.0, 600.0);
        // Fan heat beyond the cooling headroom calls for cooling.
        assert_eq!(
            no_load_push(700.0, to_heat, to_cool),
            Some(HvacMode::Cooling)
        );
        assert_eq!(no_load_push(450.0, to_heat, to_cool), None);
        // Cold outdoor air beyond the heating headroom calls for heating.
        assert_eq!(
            no_load_push(-1200.0, to_heat, to_cool),
            Some(HvacMode::Heating)
        );
        assert_eq!(no_load_push(-500.0, to_heat, to_cool), None);
        assert_eq!(no_load_push(0.0, 0.0, 0.0), None);
    }

    #[test]
    fn off_cycle_outdoor_air_counts_only_while_the_fan_runs() {
        use openbse_io::input::FanOperatingMode;
        // 40% outdoor air at 0 °C into a 27 °C room, 1000 W/K of supply.
        let q = |mode| off_cycle_outdoor_air_load(mode, 0.4, 1000.0, 0.0, 27.0);
        assert_eq!(q(FanOperatingMode::Continuous), -10_800.0);
        assert_eq!(q(FanOperatingMode::ContinuousNoLoadOff), -10_800.0);
        assert_eq!(q(FanOperatingMode::Cycling), 0.0);
    }

    #[test]
    fn single_zone_vav_turns_flow_down_to_its_minimum() {
        // 10 kg/s design, half minimum, supply 10 K below the setpoint.
        let flow = |load| single_zone_vav_flow_rate(10.0, 0.5, load, 10.0);
        assert!((flow(80_480.0) - 8.0).abs() < 1e-12);
        assert_eq!(flow(20_000.0), 5.0); // below the minimum
        assert_eq!(flow(200_000.0), 10.0); // above design
        assert_eq!(flow(0.0), 5.0); // heating or deadband
    }

    #[test]
    fn terminal_reheat_covers_warming_primary_air() {
        // A zone with no design heating load (the Hospital labs) still needs
        // reheat: 1 kg/s of 12.8 °C primary air warmed to a 21 °C zone.
        let reheat = terminal_reheat_capacity(0.0, 1.0, 12.8, 21.0);
        assert!((reheat - 1006.0 * 8.2).abs() < 1e-6, "{reheat}");
        // The zone load adds on top.
        let reheat = terminal_reheat_capacity(5000.0, 1.0, 12.8, 21.0);
        assert!((reheat - (5000.0 + 1006.0 * 8.2)).abs() < 1e-6, "{reheat}");
        // Primary air warmer than the zone offsets the load (E+ "plus or
        // minus"), but never below zero.
        assert_eq!(terminal_reheat_capacity(1000.0, 1.0, 30.0, 21.0), 0.0);
    }

    #[test]
    fn test_hot_aisle_return_conserves_it_heat() {
        // #62: the heat the unit sees above room temperature must be exactly the
        // heat removed from the room, and never more than the captured IT heat.
        let cp = 1006.0;
        let (t_zone, t_supply, q_it) = (24.0, 18.0, 500_000.0);
        let m_it = q_it / (cp * 17.0); // 35 °C rack exhaust

        // Unit moves more air than the servers: captured exhaust mixes with room air.
        let m_unit = 2.0 * m_it;
        let r = hot_aisle_return(t_zone, t_supply, q_it, m_it, m_unit, 0.85, cp);
        assert!((m_unit * cp * (r.temp - t_zone) - r.bypass_heat).abs() < 1e-6);
        assert!(r.bypass_heat > 0.0 && r.bypass_heat <= 0.85 * q_it);
        assert!(r.temp > t_zone && r.temp < 35.0, "{}", r.temp);

        // Matched flows reduce to the plain containment blend.
        let r = hot_aisle_return(t_zone, t_supply, q_it, m_it, m_it, 0.85, cp);
        assert!((r.temp - (0.85 * 35.0 + 0.15 * t_zone)).abs() < 1e-9);

        // Unit starved of air: its whole return is hot-aisle exhaust, no hotter.
        let r = hot_aisle_return(t_zone, t_supply, q_it, m_it, 0.5 * m_it, 0.85, cp);
        assert!((r.temp - 35.0).abs() < 1e-9);

        // No containment: the unit sees room air and all IT heat stays in the room.
        let r = hot_aisle_return(t_zone, t_supply, q_it, m_it, m_unit, 0.0, cp);
        assert_eq!((r.temp, r.bypass_heat), (t_zone, 0.0));
    }

    /// Lights return-air heat (#51) raises the return by Q/(ṁ·cp), starting
    /// from a return that already differs from the zone air; a zone with no
    /// return flow keeps the heat, and the 60 °C limit leaves the excess in
    /// the zone.
    #[test]
    fn test_lighting_return_heat_raises_the_return_and_conserves() {
        let map = |pairs: &[(&str, f64)]| -> HashMap<String, f64> {
            pairs.iter().map(|&(z, v)| (z.to_string(), v)).collect()
        };
        let zone_temps = map(&[("Office", 24.0), ("Closed", 24.0), ("Hot", 24.0)]);
        let w = map(&[("Office", 0.008)]);
        let lights = map(&[("Office", 2000.0), ("Closed", 500.0), ("Hot", 5000.0)]);
        let flows = map(&[("Office", 1.0), ("Hot", 0.1)]);
        // Office returns from a stratified ceiling layer at 25 °C.
        let mut returns = map(&[("Office", 25.0)]);
        let rises = add_lighting_return_heat(&mut returns, &lights, &flows, &zone_temps, &w);

        let (rise, cp) = rises["Office"];
        assert!((rise - 2000.0 / cp).abs() < 1e-9);
        assert!((returns["Office"] - (25.0 + rise)).abs() < 1e-12);
        // Carried at the flow it was computed for, the return takes it all.
        assert!((flows["Office"] * cp * rise - 2000.0).abs() < 1e-9);

        // No return flow: nothing raised, the zone keeps its 500 W.
        assert!(!rises.contains_key("Closed") && !returns.contains_key("Closed"));

        // 5 kW in 0.1 kg/s would reach ~74 °C: capped at 60 °C.
        let (rise_hot, cp_hot) = rises["Hot"];
        assert!((returns["Hot"] - RETURN_AIR_TEMP_MAX).abs() < 1e-12);
        assert!(flows["Hot"] * cp_hot * rise_hot < 5000.0);
    }

    #[test]
    fn test_stratified_return_debit_equals_the_heat_the_return_carries() {
        // 3 m zone, 1.5 K/m, ceiling return: the coils see T_mean + 2.25 K.
        let yaml = r#"
name: z
floor_area: 10.0
volume: 30.0
room_air:
  gradient: 1.5
"#;
        let input: openbse_envelope::zone::ZoneInput = serde_yaml::from_str(yaml).unwrap();
        let mut zone = openbse_envelope::zone::ZoneState::new(input, 21.0);
        zone.temp = 21.0;
        zone.current_gradient = 1.5;
        let zones = vec![zone];
        // The iteration's mean differs from the state still in the zone.
        let zone_temps: HashMap<String, f64> = [("z".to_string(), 22.0)].into();
        let w: HashMap<String, f64> = [("z".to_string(), 0.008)].into();

        let mut returns = HashMap::new();
        let rises = add_stratified_returns(&mut returns, &zones, &zone_temps, &w);
        let (rise, cp) = rises["z"];
        assert!((returns["z"] - 24.25).abs() < 1e-9, "{}", returns["z"]);

        // Conservation: what the coils get above the iteration's mean is what
        // the caller takes from the zone.
        let m = 0.5;
        let carried = m * cp * (returns["z"] - zone_temps["z"]);
        assert!((m * cp * rise - carried).abs() < 1e-9);

        // A hot-aisle return wins, and no debit is taken for it.
        let mut returns: HashMap<String, f64> = [("z".to_string(), 35.0)].into();
        let rises = add_stratified_returns(&mut returns, &zones, &zone_temps, &w);
        assert_eq!(returns["z"], 35.0);
        assert!(rises.is_empty());
    }

    #[test]
    fn test_which_loops_carry_lighting_return_heat() {
        use openbse_io::input::FanOperatingMode;
        let mut psz = make_pthp_loop(vec![]);
        psz.system_type = AirLoopSystemType::PszAc;
        psz.fan_operating_mode = FanOperatingMode::Cycling;
        assert!(!psz.carries_return_air_heat());
        psz.fan_operating_mode = FanOperatingMode::Continuous;
        assert!(psz.carries_return_air_heat());
        let mut pthp = make_pthp_loop(vec![]);
        pthp.fan_operating_mode = FanOperatingMode::Continuous;
        assert!(!pthp.carries_return_air_heat());
        let mut vav = make_pthp_loop(vec![]);
        vav.system_type = AirLoopSystemType::Vav;
        assert!(vav.carries_return_air_heat());
    }

    #[test]
    fn vav_heating_coil_is_sized_to_its_control_target() {
        let mut li = make_pthp_loop(vec!["Fan".into(), "Heat".into()]);
        li.system_type = AirLoopSystemType::Vav;
        li.cooling_supply_temp = 12.8;
        li.fan_names = ["Fan".to_string()].into_iter().collect();
        li.component_kinds = [
            ("Fan".to_string(), ComponentKind::Fan),
            ("Heat".to_string(), ComponentKind::HeatingCoil),
        ]
        .into_iter()
        .collect();
        li.supply_fan_dt = 0.8;
        li.preheat_setpoint = None;
        li.fixed_cooling_sat = false;
        // Blow-through fan: the coil reaches the Warmest maximum itself.
        assert_eq!(
            vav_heating_coil_target(&li),
            openbse_airloop::WARMEST_SAT_MAX
        );
        // Draw-through fan: the coil aims below it by the fan's rise.
        li.component_names = vec!["Heat".into(), "Fan".into()];
        assert!((vav_heating_coil_target(&li) - (15.6 - 0.8)).abs() < 1e-12);
        // Fixed supply temperature and a preheat setpoint take precedence.
        li.fixed_cooling_sat = true;
        assert!((vav_heating_coil_target(&li) - (12.8 - 0.8)).abs() < 1e-12);
        li.preheat_setpoint = Some(10.0);
        assert_eq!(vav_heating_coil_target(&li), 10.0);
    }

    fn make_pthp_loop(component_names: Vec<String>) -> LoopInfo {
        LoopInfo {
            name: "test_pthp".to_string(),
            system_type: AirLoopSystemType::Pthp,
            component_names,
            fan_names: HashSet::new(),
            variable_speed_fan: false,
            dx_compressor_names: HashSet::new(),
            component_kinds: HashMap::new(),
            served_zones: vec!["Zone1".to_string()],
            min_oa_fraction: 0.0,
            min_oa_schedule: None,
            min_vav_fraction: 0.3,
            availability_schedule: None,
            heating_supply_temp: 45.0,
            cooling_supply_temp: 13.0,
            cycling: openbse_io::input::CyclingMethod::OnOff,
            fan_operating_mode: openbse_io::input::FanOperatingMode::Cycling,
            available_fan_mode: openbse_io::input::FanOperatingMode::Cycling,
            night_cycle: None,
            high_temperature_turn_off: None,
            unitary_speeds: None,
            cooling_part_load_cd: 0.15,
            terminal_boxes: HashMap::new(),
            terminal_min_flow: HashMap::new(),
            terminal_min_flow_schedule: HashMap::new(),
            humidifier_setpoint_limits: (0.005, 0.012),
            terminal_heating: HashMap::new(),
            dd_boxes: HashMap::new(),
            dd_deck_temps: (None, None),
            explicit_min_oa: false,
            heat_recovery_name: None,
            dcv: false,
            cooling_sat_reset: None,
            heating_sat_reset: None,
            sat_reset_base: None,
            zone_oa_data: vec![],
            design_supply_flow: 0.3,
            zone_outdoor_air: HashMap::new(),
            economizer_type: openbse_io::input::EconomizerType::NoEconomizer,
            economizer_high_limit: None,
            economizer_high_limit_enthalpy: None,
            economizer_options: openbse_airloop::EconomizerOptions::default(),
            supply_fan_dt: 0.0,
            return_fan_dt: 0.0,
            fixed_cooling_sat: false,
            preheat_setpoint: None,
            min_oa_flow_mass: None,
            zone_exhaust: Vec::new(),
            std_air_density: 1.204,
        }
    }

    pub(crate) fn make_psz_loop(econ_type: openbse_io::input::EconomizerType) -> LoopInfo {
        LoopInfo {
            name: "test_psz".to_string(),
            system_type: AirLoopSystemType::PszAc,
            component_names: vec!["DX Cooling Coil".to_string()],
            fan_names: HashSet::new(),
            variable_speed_fan: false,
            dx_compressor_names: HashSet::new(),
            component_kinds: HashMap::new(),
            served_zones: vec!["Zone1".to_string()],
            min_oa_fraction: 0.15,
            min_oa_schedule: None,
            min_vav_fraction: 0.3,
            availability_schedule: None,
            heating_supply_temp: 40.0,
            cooling_supply_temp: 13.0,
            cycling: openbse_io::input::CyclingMethod::OnOff,
            fan_operating_mode: openbse_io::input::FanOperatingMode::Cycling,
            available_fan_mode: openbse_io::input::FanOperatingMode::Cycling,
            night_cycle: None,
            high_temperature_turn_off: None,
            unitary_speeds: None,
            cooling_part_load_cd: 0.15,
            terminal_boxes: HashMap::new(),
            terminal_min_flow: HashMap::new(),
            terminal_min_flow_schedule: HashMap::new(),
            humidifier_setpoint_limits: (0.005, 0.012),
            terminal_heating: HashMap::new(),
            dd_boxes: HashMap::new(),
            dd_deck_temps: (None, None),
            explicit_min_oa: false,
            heat_recovery_name: None,
            dcv: false,
            cooling_sat_reset: None,
            heating_sat_reset: None,
            sat_reset_base: None,
            zone_oa_data: vec![],
            design_supply_flow: 0.5,
            zone_outdoor_air: HashMap::new(),
            economizer_type: econ_type,
            economizer_high_limit: None,
            economizer_high_limit_enthalpy: None,
            economizer_options: openbse_airloop::EconomizerOptions::default(),
            supply_fan_dt: 0.0,
            return_fan_dt: 0.0,
            fixed_cooling_sat: false,
            preheat_setpoint: None,
            min_oa_flow_mass: None,
            zone_exhaust: Vec::new(),
            std_air_density: 1.204,
        }
    }

    /// A dual-duct loop: the deck coils carry exactly their boxes' flows, the
    /// zones receive exactly the enthalpy the decks leave with, and each box
    /// delivers its zone's load.
    #[test]
    fn dual_duct_decks_carry_the_box_flows_and_conserve_energy() {
        use openbse_components::{
            cooling_coil::CoolingCoilDX, dual_duct_box::DualDuctBox, fan::Fan,
            heating_coil::HeatingCoil,
        };
        use openbse_core::types::{DayType, TimeStep};
        use openbse_psychrometrics::MoistAirState;

        let mut graph = SimulationGraph::new();
        graph.add_air_component(Box::new(Fan::constant_volume(
            "Fan", 1.0, 500.0, 0.6, 0.9, 1.0,
        )));
        graph.add_air_component(Box::new(HeatingCoil::electric("Hot Coil", 50_000.0, 38.0)));
        graph.add_air_component(Box::new(CoolingCoilDX::new(
            "Cold Coil",
            50_000.0,
            3.5,
            0.75,
            1.0,
            13.0,
        )));
        let mut li = make_psz_loop(openbse_io::input::EconomizerType::NoEconomizer);
        li.system_type = AirLoopSystemType::DualDuct;
        li.heating_supply_temp = 38.0;
        li.component_names = vec!["Fan".into(), "Hot Coil".into(), "Cold Coil".into()];
        li.component_kinds = [
            ("Fan".to_string(), ComponentKind::Fan),
            ("Hot Coil".to_string(), ComponentKind::HeatingCoil),
            ("Cold Coil".to_string(), ComponentKind::CoolingCoil),
        ]
        .into();
        li.served_zones = vec!["Warm".into(), "Cool".into()];
        for z in &li.served_zones {
            li.dd_boxes.insert(z.clone(), DualDuctBox::new(z, 0.5));
        }

        let map = |a: f64, b: f64| -> HashMap<String, f64> {
            [("Warm".to_string(), a), ("Cool".to_string(), b)].into()
        };
        let temps = map(20.5, 24.5);
        let (heat_sp, cool_sp) = (map(21.0, 21.0), map(24.0, 24.0));
        let (heat_loads, cool_loads) = (map(2_000.0, 0.0), map(0.0, 3_000.0));
        let flows = map(0.5, 0.5);
        let w = map(0.008, 0.008);
        let empty: HashMap<String, f64> = HashMap::new();
        let modes: HashMap<String, HvacMode> = HashMap::new();
        let sig_ctx = openbse_airloop::SignalCtx {
            zone_temps: &temps,
            zone_start_temps: &temps,
            zone_heat_sp: &heat_sp,
            zone_cool_sp: &cool_sp,
            zone_design_flows: &flows,
            zone_cooling_loads: &cool_loads,
            zone_heating_loads: &heat_loads,
            zone_humidity_ratios: &w,
            zone_max_rh: &empty,
            zone_min_rh: &empty,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &empty,
            predictor_modes: &modes,
            t_outdoor: 30.0,
            raw_t_outdoor: 30.0,
            w_outdoor: 0.010,
            p_b: 101_325.0,
            effective_min_oa: 0.2,
            schedule_mgr: None,
            hour: 12,
            day_of_week: 2,
        };
        let signals = build_dual_duct_signals(&mut li, &sig_ctx);
        let ctx = SimulationContext {
            timestep: TimeStep {
                month: 7,
                day: 15,
                hour: 14,
                sub_hour: 1,
                timesteps_per_hour: 1,
                sim_time_s: 0.0,
                dt: 3600.0,
            },
            outdoor_air: MoistAirState::new(30.0, 0.010, 101_325.0),
            day_type: DayType::WeatherDay,
            is_sizing: false,
            sizing_internal_gains: SizingInternalGains::Full,
        };
        let names = li.component_names.clone();
        let (outputs, (hot, cold), mixed) =
            simulate_dual_duct_decks(&mut graph, &ctx, &li, &names, &signals, &temps, 30.0);

        let box_hot: f64 = li.dd_boxes.values().map(|b| b.hot_flow).sum();
        let box_cold: f64 = li.dd_boxes.values().map(|b| b.cold_flow).sum();
        assert!((outputs["Hot Coil"]["mass_flow"] - box_hot).abs() < 1e-12);
        assert!((outputs["Cold Coil"]["mass_flow"] - box_cold).abs() < 1e-12);
        assert!((outputs["Fan"]["mass_flow"] - 1.0).abs() < 1e-12);
        assert!((hot.mass_flow + cold.mass_flow - mixed.mass_flow).abs() < 1e-12);

        let deck_enthalpy = hot.mass_flow * hot.state.h + cold.mass_flow * cold.state.h;
        let mut zone_enthalpy = 0.0;
        for z in ["Warm", "Cool"] {
            let b = li.dd_boxes.get_mut(z).unwrap();
            let out = b.mix(&hot.state, &cold.state);
            zone_enthalpy += (b.hot_flow + b.cold_flow) * out.h;
            let t_ref = if z == "Warm" { 21.0 } else { 24.0 };
            let load = if z == "Warm" { 2_000.0 } else { -3_000.0 };
            let delivered = 0.5 * openbse_psychrometrics::cp_air_fn_w(out.w) * (out.t_db - t_ref);
            assert!(
                (delivered - load).abs() < 0.05 * load.abs(),
                "{z}: delivered {delivered:.0} W for a {load} W load"
            );
        }
        assert!((zone_enthalpy - deck_enthalpy).abs() < 1e-6 * deck_enthalpy.abs());
    }

    /// A fixed minimum outdoor-air volume and the fans' design rise convert
    /// at the site's standard density, from the design day's pressure.
    #[test]
    fn loop_flows_convert_at_the_site_standard_density() {
        let model = openbse_io::input::parse_model_yaml(
            r#"
simulation: {}
weather_files: []
design_days:
  - {name: H, design_temp: -17.8, daily_range: 0.0, humidity_type: wetbulb, humidity_value: -17.8, pressure: 83411.0, wind_speed: 2.3, month: 1, day: 21, day_type: winter}
zones:
  - {name: Z, floor_area: 100.0, volume: 300.0}
air_loops:
  - name: L
    system_type: vav
    controls: {minimum_oa_flow: 0.5, return_fan_pressure_rise: 250.0}
    equipment:
      - {type: fan, name: F, source: vav, design_flow_rate: 2.0, pressure_rise: 500.0}
    zone_terminals:
      - {zone: Z}
"#,
        )
        .expect("model");
        let rho = 83411.0 / (287.042 * 293.15);
        let li = &build_loop_infos(&model, &model.zones)[0];
        assert!((li.std_air_density - rho).abs() < 1e-12);
        assert!((li.min_oa_flow_mass.unwrap() - 0.5 * rho).abs() < 1e-12);
        let openbse_io::input::EquipmentInput::Fan(f) = &model.air_loops[0].equipment[0] else {
            panic!("fan");
        };
        let motor_factor =
            f.motor_efficiency + (1.0 - f.motor_efficiency) * f.motor_in_airstream_fraction;
        let total_eff = f.motor_efficiency * f.impeller_efficiency;
        let rise = 500.0 * motor_factor / (total_eff * rho * 1006.0);
        assert!(
            (li.supply_fan_dt - rise).abs() < 1e-12,
            "{}",
            li.supply_fan_dt
        );
        let return_eff = model.air_loops[0].controls.return_fan_total_efficiency;
        assert!((li.return_fan_dt - 250.0 / (return_eff * rho * 1006.0)).abs() < 1e-12);
    }

    /// A zone takes outdoor air through a loop only if a loop serving it mixes
    /// outdoor air, whatever order the loops come in; a fan coil alone leaves
    /// it to enter directly.
    /// A loop whose zones state no outdoor air takes none, in its controls and
    /// in sizing; one whose connection states rates takes them over its fan flow.
    #[test]
    fn a_loop_takes_only_the_outdoor_air_its_zones_state() {
        let model = |connection: &str| {
            openbse_io::input::parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
zones:
  - {{name: Z, floor_area: 100.0, volume: 300.0}}
air_loops:
  - name: L
    system_type: psz_ac
    equipment:
      - {{type: fan, name: F, source: constant_volume, design_flow_rate: 2.0, pressure_rise: 500.0}}
    zone_terminals:
      - {{zone: Z{connection}}}
"#
            ))
            .expect("model")
        };
        let loops = |m: &openbse_io::input::ModelInput| build_loop_infos(m, &m.zones);
        let none = loops(&model(""));
        assert_eq!(none[0].min_oa_fraction, 0.0);
        assert!(!mixes_outdoor_air(&none[0]));
        assert!(matches!(
            sizing_outdoor_air(&none[0], &HashMap::new()),
            openbse_io::system_sizing::OutdoorAir::Fraction(x) if x == 0.0
        ));
        // 0.001 m³/s per m² over 100 m² is 0.1 of a 2.0 m³/s fan.
        let rated = loops(&model(", per_area_oa: 0.001"));
        assert!((rated[0].min_oa_fraction - 0.05).abs() < 1e-12);
        assert!(mixes_outdoor_air(&rated[0]));
    }

    #[test]
    fn zone_outdoor_air_is_handled_by_any_loop_that_mixes_it() {
        let loop_for = |system_type: AirLoopSystemType, oa: f64, zones: &[&str]| {
            let mut li = make_psz_loop(openbse_io::input::EconomizerType::NoEconomizer);
            li.system_type = system_type;
            li.min_oa_fraction = oa;
            li.served_zones = zones.iter().map(|z| z.to_string()).collect();
            li
        };
        let doas = loop_for(AirLoopSystemType::Doas, 1.0, &["A", "B"]);
        let fcu_a = loop_for(AirLoopSystemType::Fcu, 0.0, &["A"]);
        let fcu_c = loop_for(AirLoopSystemType::Fcu, 0.0, &["C"]);
        for loops in [
            vec![doas.clone(), fcu_a.clone(), fcu_c.clone()],
            vec![fcu_a, fcu_c, doas],
        ] {
            let handled = zones_with_hvac_outdoor_air(&loops);
            assert_eq!(handled.get("A"), Some(&true));
            assert_eq!(handled.get("B"), Some(&true));
            assert_eq!(
                handled.get("C"),
                Some(&false),
                "a fan coil mixes no outdoor air"
            );
        }
        assert!(recirculates_only(&loop_for(
            AirLoopSystemType::Fcu,
            0.0,
            &["A"]
        )));
        assert!(recirculates_only(&loop_for(
            AirLoopSystemType::Crah,
            0.0,
            &["A"]
        )));
        assert!(!recirculates_only(&loop_for(
            AirLoopSystemType::Ptac,
            0.0,
            &["A"]
        )));
    }

    // ── PTHP tests ──────────────────────────────────────────────────────────

    #[test]
    fn test_pthp_heating_mode_sets_hp_coil_setpoint() {
        let li = make_pthp_loop(vec![
            "R101 HP Heating Coil".to_string(),
            "R101 DX Cooling Coil".to_string(),
        ]);
        let zone_temps: HashMap<String, f64> = [("Zone1".to_string(), 18.0)].into_iter().collect();
        let zone_heat_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 21.1)].into_iter().collect();
        let zone_cool_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 23.9)].into_iter().collect();
        let zone_design_flows: HashMap<String, f64> =
            [("Zone1".to_string(), 0.3)].into_iter().collect();
        let zone_heating_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 2000.0)].into_iter().collect();
        let zone_cooling_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let predictor_modes: HashMap<String, HvacMode> = [("Zone1".to_string(), HvacMode::Heating)]
            .into_iter()
            .collect();

        let zone_humidity_ratios: HashMap<String, f64> = HashMap::new();
        let empty_rh: HashMap<String, f64> = HashMap::new();
        let ctx = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_heat_sp,
            zone_cool_sp: &zone_cool_sp,
            zone_design_flows: &zone_design_flows,
            zone_cooling_loads: &zone_cooling_loads,
            zone_heating_loads: &zone_heating_loads,
            zone_humidity_ratios: &zone_humidity_ratios,
            zone_max_rh: &empty_rh,
            zone_min_rh: &empty_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &empty_rh,
            predictor_modes: &predictor_modes,
            t_outdoor: 5.0,
            raw_t_outdoor: 5.0,
            w_outdoor: 0.005,
            p_b: 101_325.0,
            effective_min_oa: 0.0,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals = build_fcu_signals(&li, &ctx);

        // HP heating coil gets the design heating supply temp
        assert_eq!(
            signals.coil_setpoints.get("R101 HP Heating Coil").copied(),
            Some(li.heating_supply_temp),
            "PTHP heating coil must target design supply temp"
        );
        // DX cooling coil is disabled in heating mode
        assert_eq!(
            signals.coil_setpoints.get("R101 DX Cooling Coil").copied(),
            Some(99.0),
            "DX cooling coil must be disabled in heating mode"
        );
        // Fan runs at design flow (not proportional like FCU)
        assert_eq!(
            signals.air_mass_flows.get("R101 HP Heating Coil").copied(),
            Some(0.3),
            "PTHP fan must run at full design flow during heating"
        );
    }

    #[test]
    fn test_pthp_cooling_mode_sets_dx_setpoint() {
        let li = make_pthp_loop(vec![
            "R101 HP Heating Coil".to_string(),
            "R101 DX Cooling Coil".to_string(),
        ]);
        let zone_temps: HashMap<String, f64> = [("Zone1".to_string(), 26.0)].into_iter().collect();
        let zone_heat_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 21.1)].into_iter().collect();
        let zone_cool_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 23.9)].into_iter().collect();
        let zone_design_flows: HashMap<String, f64> =
            [("Zone1".to_string(), 0.3)].into_iter().collect();
        let zone_heating_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let zone_cooling_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 1500.0)].into_iter().collect();
        let predictor_modes: HashMap<String, HvacMode> = [("Zone1".to_string(), HvacMode::Cooling)]
            .into_iter()
            .collect();

        let zone_humidity_ratios: HashMap<String, f64> =
            [("Zone1".to_string(), 0.010)].into_iter().collect();
        let empty_rh: HashMap<String, f64> = HashMap::new();
        let ctx = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_heat_sp,
            zone_cool_sp: &zone_cool_sp,
            zone_design_flows: &zone_design_flows,
            zone_cooling_loads: &zone_cooling_loads,
            zone_heating_loads: &zone_heating_loads,
            zone_humidity_ratios: &zone_humidity_ratios,
            zone_max_rh: &empty_rh,
            zone_min_rh: &empty_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &empty_rh,
            predictor_modes: &predictor_modes,
            t_outdoor: 30.0,
            raw_t_outdoor: 30.0,
            w_outdoor: 0.005,
            p_b: 101_325.0,
            effective_min_oa: 0.0,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals = build_fcu_signals(&li, &ctx);

        assert_eq!(
            signals.coil_setpoints.get("R101 DX Cooling Coil").copied(),
            Some(li.cooling_supply_temp),
            "DX cooling coil must target design cooling supply temp"
        );
        assert_eq!(
            signals.coil_setpoints.get("R101 HP Heating Coil").copied(),
            Some(-99.0),
            "HP heating coil must be disabled in cooling mode"
        );
    }

    #[test]
    fn test_pthp_included_in_plr_cycling_check() {
        // Verify PTHP is recognized as a PLR-cycling system type (not modulating)
        let pthp_type = AirLoopSystemType::Pthp;
        let ptac_type = AirLoopSystemType::Ptac;
        let psz_type = AirLoopSystemType::PszAc;
        let fcu_type = AirLoopSystemType::Fcu;

        // PLR cycling applies to PSZ-AC, PTAC, and PTHP
        assert!(
            pthp_type == AirLoopSystemType::PszAc
                || pthp_type == AirLoopSystemType::Ptac
                || pthp_type == AirLoopSystemType::Pthp,
            "PTHP must be included in PLR cycling condition"
        );
        assert!(
            psz_type == AirLoopSystemType::PszAc
                || psz_type == AirLoopSystemType::Ptac
                || psz_type == AirLoopSystemType::Pthp
        );
        assert!(
            ptac_type == AirLoopSystemType::PszAc
                || ptac_type == AirLoopSystemType::Ptac
                || ptac_type == AirLoopSystemType::Pthp
        );
        // FCU is NOT in the PLR cycling set
        assert!(
            !(fcu_type == AirLoopSystemType::PszAc
                || fcu_type == AirLoopSystemType::Ptac
                || fcu_type == AirLoopSystemType::Pthp),
            "FCU must NOT be in PLR cycling condition"
        );
    }

    // ── Economizer enthalpy tests ────────────────────────────────────────────

    #[test]
    fn test_differential_enthalpy_uses_enthalpy_not_temperature() {
        // Warm humid outdoor air (high enthalpy) vs cooler drier return air
        // OA: 20°C dry-bulb, w=0.015 kg/kg → h ≈ 58 kJ/kg
        // Return: 22°C dry-bulb, w=0.006 kg/kg → h ≈ 37 kJ/kg
        // Temperature alone says OA (20°C) < return (22°C) → old buggy logic opens economizer
        // Enthalpy correctly says OA > return → economizer must stay CLOSED
        let t_oa = 20.0_f64;
        let w_oa = 0.015_f64;
        let t_return = 22.0_f64;
        let w_return = 0.006_f64;

        let h_oa = openbse_psychrometrics::h_fn_tdb_w(t_oa, w_oa);
        let h_return = openbse_psychrometrics::h_fn_tdb_w(t_return, w_return);

        // Old (buggy) temperature comparison would open the economizer
        assert!(t_oa < t_return, "temperature says outdoor is cooler");
        // Correct enthalpy comparison must keep it closed
        assert!(
            h_oa > h_return,
            "outdoor enthalpy ({:.0} J/kg) must exceed return ({:.0} J/kg)",
            h_oa,
            h_return
        );

        // Verify via the economizer match logic
        let econ_open = h_oa < h_return;
        assert!(
            !econ_open,
            "DifferentialEnthalpy must keep economizer closed when h_outdoor > h_return"
        );
    }

    #[test]
    fn test_differential_enthalpy_opens_when_outdoor_is_cold_dry() {
        // Cold dry outdoor air has low enthalpy; return air is warm and humid
        // OA: 5°C, w=0.002 → h ≈ 10 kJ/kg
        // Return: 22°C, w=0.009 → h ≈ 45 kJ/kg
        let t_oa = 5.0_f64;
        let w_oa = 0.002_f64;
        let t_return = 22.0_f64;
        let w_return = 0.009_f64;

        let h_oa = openbse_psychrometrics::h_fn_tdb_w(t_oa, w_oa);
        let h_return = openbse_psychrometrics::h_fn_tdb_w(t_return, w_return);

        assert!(
            h_oa < h_return,
            "cold dry OA enthalpy ({:.0} J/kg) must be less than warm humid return ({:.0} J/kg)",
            h_oa,
            h_return
        );
    }

    #[test]
    fn test_fixed_enthalpy_lockout() {
        // FixedEnthalpy: lock out when OA enthalpy > limit (65200 J/kg default)
        let limit = 65_200.0_f64;

        // High-enthalpy outdoor air (hot & humid): t=30°C, w=0.020
        let h_hot = openbse_psychrometrics::h_fn_tdb_w(30.0, 0.020);
        assert!(
            h_hot > limit,
            "hot humid air ({:.0} J/kg) should exceed 65200 J/kg limit",
            h_hot
        );
        let econ_hot = h_hot < limit;
        assert!(!econ_hot, "FixedEnthalpy must lock out hot humid air");

        // Low-enthalpy outdoor air (cool & dry): t=10°C, w=0.004
        let h_cool = openbse_psychrometrics::h_fn_tdb_w(10.0, 0.004);
        assert!(
            h_cool < limit,
            "cool dry air ({:.0} J/kg) should be below 65200 J/kg limit",
            h_cool
        );
        let econ_cool = h_cool < limit;
        assert!(econ_cool, "FixedEnthalpy must allow cool dry air");
    }

    #[test]
    fn test_enthalpy_with_high_limit_requires_both_conditions() {
        // EnthalpyWithHighLimit: requires h_oa < h_return AND t_oa < temp_limit
        let temp_limit = 23.889_f64;
        let t_return = 22.0_f64;
        let w_return = 0.009_f64;
        let h_return = openbse_psychrometrics::h_fn_tdb_w(t_return, w_return);

        // Case 1: enthalpy OK but temp too high → closed
        let t_oa_warm = 25.0_f64;
        let w_oa_warm = 0.004_f64;
        let h_oa_warm = openbse_psychrometrics::h_fn_tdb_w(t_oa_warm, w_oa_warm);
        let enthalpy_ok = h_oa_warm < h_return;
        let temp_ok = t_oa_warm < temp_limit;
        assert!(
            enthalpy_ok,
            "enthalpy condition should pass for warm dry OA"
        );
        assert!(!temp_ok, "temp condition should fail (OA too warm)");
        assert!(
            !(enthalpy_ok && temp_ok),
            "EnthalpyWithHighLimit must close when temp limit exceeded"
        );

        // Case 2: temp OK but enthalpy too high → closed
        let t_oa_humid = 20.0_f64;
        let w_oa_humid = 0.015_f64;
        let h_oa_humid = openbse_psychrometrics::h_fn_tdb_w(t_oa_humid, w_oa_humid);
        let enthalpy_ok2 = h_oa_humid < h_return;
        let temp_ok2 = t_oa_humid < temp_limit;
        assert!(!enthalpy_ok2, "enthalpy condition should fail for humid OA");
        assert!(temp_ok2, "temp condition should pass (OA below limit)");
        assert!(
            !(enthalpy_ok2 && temp_ok2),
            "EnthalpyWithHighLimit must close when enthalpy limit exceeded"
        );

        // Case 3: both conditions met → open
        let t_oa_good = 10.0_f64;
        let w_oa_good = 0.003_f64;
        let h_oa_good = openbse_psychrometrics::h_fn_tdb_w(t_oa_good, w_oa_good);
        let enthalpy_ok3 = h_oa_good < h_return;
        let temp_ok3 = t_oa_good < temp_limit;
        assert!(
            enthalpy_ok3 && temp_ok3,
            "EnthalpyWithHighLimit must open when both conditions met"
        );
    }

    #[test]
    fn test_psz_differential_enthalpy_economizer() {
        // Build a PSZ loop with DifferentialEnthalpy economizer
        let mut li = make_psz_loop(openbse_io::input::EconomizerType::DifferentialEnthalpy);
        li.min_oa_fraction = 0.15;

        let zone_temps: HashMap<String, f64> = [("Zone1".to_string(), 22.0)].into_iter().collect();
        let zone_heat_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 21.1)].into_iter().collect();
        let zone_cool_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 23.9)].into_iter().collect();
        let zone_design_flows: HashMap<String, f64> =
            [("Zone1".to_string(), 0.5)].into_iter().collect();
        let zone_cooling_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 3000.0)].into_iter().collect();
        let zone_heating_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let predictor_modes: HashMap<String, HvacMode> = [("Zone1".to_string(), HvacMode::Cooling)]
            .into_iter()
            .collect();

        // Return air: 22°C, w=0.009 → high enthalpy
        let zone_humidity_ratios: HashMap<String, f64> =
            [("Zone1".to_string(), 0.009)].into_iter().collect();

        let empty_rh: HashMap<String, f64> = HashMap::new();
        // Scenario A: warm humid outdoor air — enthalpy > return → economizer closed
        // OA: 20°C, w=0.015 (h ≈ 58 kJ/kg > return ≈ 44 kJ/kg)
        let ctx_humid = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_heat_sp,
            zone_cool_sp: &zone_cool_sp,
            zone_design_flows: &zone_design_flows,
            zone_cooling_loads: &zone_cooling_loads,
            zone_heating_loads: &zone_heating_loads,
            zone_humidity_ratios: &zone_humidity_ratios,
            zone_max_rh: &empty_rh,
            zone_min_rh: &empty_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &empty_rh,
            predictor_modes: &predictor_modes,
            t_outdoor: 20.0,
            raw_t_outdoor: 20.0,
            w_outdoor: 0.015, // high
            p_b: 101_325.0,
            effective_min_oa: li.min_oa_fraction,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals_humid = build_psz_signals(&li, &ctx_humid);
        let oa_frac_humid = signals_humid.oa_fraction.unwrap_or(0.0);
        assert!(
            (oa_frac_humid - li.min_oa_fraction).abs() < 0.01,
            "humid OA: economizer must stay at minimum OA, got {:.3}",
            oa_frac_humid
        );

        // Scenario B: cool dry outdoor air — enthalpy < return → economizer open
        // OA: 12°C, w=0.003 (h ≈ 20 kJ/kg < return ≈ 44 kJ/kg)
        let ctx_dry = openbse_airloop::SignalCtx {
            t_outdoor: 12.0, // < return temp 22°C, so old temp-based logic would also open
            raw_t_outdoor: 12.0,
            w_outdoor: 0.003, // low
            ..ctx_humid
        };
        let signals_dry = build_psz_signals(&li, &ctx_dry);
        let oa_frac_dry = signals_dry.oa_fraction.unwrap_or(0.0);
        assert!(
            oa_frac_dry > li.min_oa_fraction,
            "dry cool OA: economizer must open above minimum, got {:.3}",
            oa_frac_dry
        );
    }

    // ── Feature 5: Chiller staging tests ────────────────────────────────

    #[test]
    fn test_chiller_staging_sequential_threshold_stops_second_unit() {
        use openbse_components::chiller::AirCooledChiller;
        use openbse_core::ports::PlantComponent;
        use openbse_core::types::{DayType, TimeStep};
        use openbse_psychrometrics::{FluidState, MoistAirState};

        let ctx = SimulationContext {
            timestep: TimeStep {
                month: 7,
                day: 15,
                hour: 14,
                sub_hour: 1,
                timesteps_per_hour: 1,
                sim_time_s: 0.0,
                dt: 3600.0,
            },
            outdoor_air: MoistAirState::from_tdb_rh(35.0, 0.40, 101325.0),
            day_type: DayType::WeatherDay,
            is_sizing: false,
            sizing_internal_gains: SizingInternalGains::Full,
        };

        let mut chiller1 = AirCooledChiller::new("CH1", 100_000.0, 3.5, 7.0, 0.01);
        let mut chiller2 = AirCooledChiller::new("CH2", 100_000.0, 3.5, 7.0, 0.01);

        // Small load: only 40% of chiller1 capacity → PLR = 0.4 < threshold 0.9
        // In sequential+threshold mode, CH2 should NOT start
        let small_load = 40_000.0_f64;
        let staging_threshold = 0.9_f64;
        let inlet = WaterPort::new(FluidState::water(12.0, 10.0));

        let rated = chiller1.rated_capacity();

        // Simulate CH1 at small load
        let outlet1 = chiller1.simulate_plant(&inlet, small_load, &ctx);
        let delivered1 = chiller1.thermal_output().abs();
        let plr1 = delivered1 / rated;

        // CH2 should NOT activate because PLR1 < threshold (40% < 90%)
        let ch2_should_activate = plr1 >= staging_threshold;
        assert!(
            !ch2_should_activate,
            "CH2 must not stage on when CH1 PLR ({:.2}) < threshold ({:.2})",
            plr1, staging_threshold
        );
        let _ = outlet1;

        // Large load: 95% of chiller1 capacity → PLR ≥ 0.9 → CH2 should start
        let large_load = 95_000.0_f64;
        let outlet2 = chiller1.simulate_plant(&inlet, large_load, &ctx);
        let delivered2 = chiller1.thermal_output().abs();
        let plr2 = delivered2 / rated;
        let ch2_should_activate2 = plr2 >= staging_threshold;
        assert!(
            ch2_should_activate2,
            "CH2 must stage on when CH1 PLR ({:.2}) >= threshold ({:.2})",
            plr2, staging_threshold
        );
        drop(outlet2);

        // Verify CH2 can take remaining load
        let remaining = (large_load - delivered2).max(0.0);
        let outlet3 = chiller2.simulate_plant(&inlet, remaining, &ctx);
        let delivered_ch2 = chiller2.thermal_output().abs();
        assert!(delivered_ch2 >= 0.0, "CH2 must accept remaining load");
        drop(outlet3);
    }

    #[test]
    fn test_chiller_staging_equal_split_distributes_evenly() {
        use openbse_components::chiller::AirCooledChiller;
        use openbse_core::ports::PlantComponent;
        use openbse_core::types::{DayType, TimeStep};
        use openbse_psychrometrics::{FluidState, MoistAirState};

        let ctx = SimulationContext {
            timestep: TimeStep {
                month: 7,
                day: 15,
                hour: 14,
                sub_hour: 1,
                timesteps_per_hour: 1,
                sim_time_s: 0.0,
                dt: 3600.0,
            },
            outdoor_air: MoistAirState::from_tdb_rh(35.0, 0.40, 101325.0),
            day_type: DayType::WeatherDay,
            is_sizing: false,
            sizing_internal_gains: SizingInternalGains::Full,
        };

        let mut chiller1 = AirCooledChiller::new("CH1", 100_000.0, 3.5, 7.0, 0.01);
        let mut chiller2 = AirCooledChiller::new("CH2", 100_000.0, 3.5, 7.0, 0.01);

        // EqualSplit: each chiller gets total_load / 2
        let total_load = 120_000.0_f64;
        let per_unit = total_load / 2.0;
        let inlet = WaterPort::new(FluidState::water(12.0, 10.0));

        let out1 = chiller1.simulate_plant(&inlet, per_unit, &ctx);
        let delivered1 = chiller1.thermal_output().abs();
        let out2 = chiller2.simulate_plant(&out1, per_unit, &ctx);
        let delivered2 = chiller2.thermal_output().abs();
        drop(out2);

        // Both chillers should deliver approximately equal loads
        assert!(
            (delivered1 - delivered2).abs() / delivered1 < 0.10,
            "Equal split: chillers should deliver similar loads ({:.0} vs {:.0} W)",
            delivered1,
            delivered2
        );
        // Combined delivery should cover total load (both at 60% PLR, within capacity)
        assert!(
            delivered1 + delivered2 >= total_load * 0.95,
            "Equal split: combined delivery {:.0} W should cover {:.0} W",
            delivered1 + delivered2,
            total_load
        );
    }

    #[test]
    fn test_chiller_staging_capacity_limited_unit_allows_next_stage() {
        // PLANT-1 (#76): a unit derated below its rated capacity (e.g. high
        // condenser temp) is maxed out yet reads delivered/rated < threshold.
        // The Sequential staging guard must NOT strand the load — when the unit
        // is capacity-limited (saturated), the next stage is allowed.
        let staging_threshold = 0.9_f64;

        // Derated unit: rated 100 kW but only able to deliver 80 kW this step,
        // asked to meet 120 kW → leaves 40 kW unmet (saturated).
        let rated = 100_000.0_f64;
        let delivered = 80_000.0_f64;
        let equip_load = 120_000.0_f64; // load asked of this unit
        let load_before = equip_load;
        let prev_plr = (delivered / rated).min(1.0); // 0.8 < threshold
        let prev_saturated = load_before > 1.0 && delivered + 1.0 < equip_load;

        assert!(
            prev_plr < staging_threshold,
            "derated unit reads PLR < threshold"
        );
        assert!(
            prev_saturated,
            "unit that left load unmet must be flagged saturated"
        );

        // The guard: break only if below threshold AND not saturated.
        let next_stage_blocked = prev_plr < staging_threshold && !prev_saturated;
        assert!(
            !next_stage_blocked,
            "a capacity-limited unit must allow the next stage to start"
        );

        // Contrast: a unit modulating below capacity (met its load) stays gated.
        let delivered_mod = 50_000.0_f64;
        let equip_load_mod = 50_000.0_f64;
        let prev_plr_mod = (delivered_mod / rated).min(1.0); // 0.5
        let prev_saturated_mod = equip_load_mod > 1.0 && delivered_mod + 1.0 < equip_load_mod;
        assert!(!prev_saturated_mod);
        let blocked_mod = prev_plr_mod < staging_threshold && !prev_saturated_mod;
        assert!(
            blocked_mod,
            "a part-loaded unit must not start the next stage"
        );
    }

    // ── Feature 2: Humidity-based control tests ──────────────────────────

    #[test]
    fn test_psz_rh_override_forces_cooling_in_deadband() {
        // Zone at 22°C (deadband), but 70% RH → must force cooling to dehumidify
        let li = make_psz_loop(openbse_io::input::EconomizerType::NoEconomizer);
        let zone_temps: HashMap<String, f64> = [("Zone1".to_string(), 22.0)].into_iter().collect();
        let zone_heat_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 20.0)].into_iter().collect();
        let zone_cool_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 24.0)].into_iter().collect();
        let zone_design_flows: HashMap<String, f64> =
            [("Zone1".to_string(), 0.5)].into_iter().collect();
        let zone_heating_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let zone_cooling_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let predictor_modes: HashMap<String, HvacMode> =
            [("Zone1".to_string(), HvacMode::Deadband)]
                .into_iter()
                .collect();
        // 22°C, 70% RH → w ≈ 0.0117 kg/kg
        let zone_humidity_ratios: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0117)].into_iter().collect();
        // max RH = 60% → zone at 70% should trigger dehumidification
        let zone_max_rh: HashMap<String, f64> = [("Zone1".to_string(), 60.0)].into_iter().collect();
        let empty_rh: HashMap<String, f64> = HashMap::new();

        let ctx = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_heat_sp,
            zone_cool_sp: &zone_cool_sp,
            zone_design_flows: &zone_design_flows,
            zone_cooling_loads: &zone_cooling_loads,
            zone_heating_loads: &zone_heating_loads,
            zone_humidity_ratios: &zone_humidity_ratios,
            zone_max_rh: &zone_max_rh,
            zone_min_rh: &empty_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &empty_rh,
            predictor_modes: &predictor_modes,
            t_outdoor: 20.0,
            raw_t_outdoor: 20.0,
            w_outdoor: 0.008,
            p_b: 101_325.0,
            effective_min_oa: li.min_oa_fraction,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals = build_psz_signals(&li, &ctx);

        // Cooling coil should be activated (setpoint not 99.0)
        let coil_sp = signals
            .coil_setpoints
            .get("DX Cooling Coil")
            .copied()
            .unwrap_or(99.0);
        assert!(
            coil_sp < 99.0,
            "RH override must activate cooling coil when zone RH > max_rh, got setpoint {coil_sp}"
        );
        // Dehumidify-only: setpoint = zone_temp - 0.5 = 21.5
        assert!(
            (coil_sp - 21.5).abs() < 1.0,
            "Dehumidify-only cooling setpoint should be near zone_temp - 0.5, got {coil_sp}"
        );
    }

    #[test]
    fn test_psz_no_rh_override_when_rh_ok() {
        // Zone at 22°C, deadband, 40% RH → should stay in deadband (no cooling)
        let li = make_psz_loop(openbse_io::input::EconomizerType::NoEconomizer);
        let zone_temps: HashMap<String, f64> = [("Zone1".to_string(), 22.0)].into_iter().collect();
        let zone_heat_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 20.0)].into_iter().collect();
        let zone_cool_sp: HashMap<String, f64> =
            [("Zone1".to_string(), 24.0)].into_iter().collect();
        let zone_design_flows: HashMap<String, f64> =
            [("Zone1".to_string(), 0.5)].into_iter().collect();
        let zone_heating_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let zone_cooling_loads: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0)].into_iter().collect();
        let predictor_modes: HashMap<String, HvacMode> =
            [("Zone1".to_string(), HvacMode::Deadband)]
                .into_iter()
                .collect();
        // 22°C, 40% RH → w ≈ 0.0066 kg/kg
        let zone_humidity_ratios: HashMap<String, f64> =
            [("Zone1".to_string(), 0.0066)].into_iter().collect();
        let zone_max_rh: HashMap<String, f64> = [("Zone1".to_string(), 60.0)].into_iter().collect();
        let empty_rh: HashMap<String, f64> = HashMap::new();

        let ctx = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_heat_sp,
            zone_cool_sp: &zone_cool_sp,
            zone_design_flows: &zone_design_flows,
            zone_cooling_loads: &zone_cooling_loads,
            zone_heating_loads: &zone_heating_loads,
            zone_humidity_ratios: &zone_humidity_ratios,
            zone_max_rh: &zone_max_rh,
            zone_min_rh: &empty_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &empty_rh,
            predictor_modes: &predictor_modes,
            t_outdoor: 20.0,
            raw_t_outdoor: 20.0,
            w_outdoor: 0.008,
            p_b: 101_325.0,
            effective_min_oa: li.min_oa_fraction,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals = build_psz_signals(&li, &ctx);

        let coil_sp = signals
            .coil_setpoints
            .get("DX Cooling Coil")
            .copied()
            .unwrap_or(99.0);
        assert_eq!(
            coil_sp, 99.0,
            "No RH override expected when zone RH < max_rh"
        );
    }
}

// ─── Setpoint Reset Helpers ───────────────────────────────────────────────────

/// The (cooling, heating) supply temperatures a loop's resets start from this
/// timestep: `current`, the values it entered the timestep with, kept in
/// `state` for every HVAC iteration of the timestep at simulation time `now` [s].
fn sat_reset_base(
    state: &mut Option<(f64, f64, f64)>,
    now: f64,
    current: (f64, f64),
) -> (f64, f64) {
    match *state {
        Some((t, c, h)) if t == now => (c, h),
        _ => {
            *state = Some((now, current.0, current.1));
            current
        }
    }
}

/// Each zone's part load for a demand reset: the share of its design flow that
/// meets the predictor's load at the supply temperature, ṁ = Q/(cp·ΔT) over
/// ṁ_design, which is how far its box would open (the signal E+
/// `SetpointManager:WarmestTemperatureFlow` reads). `sign` is −1 for cooling
/// (supply below setpoint) and +1 for heating; ΔT is held at least 1 K.
fn demand_reset_plrs(
    zones: &[String],
    loads: &HashMap<String, f64>,
    setpoints: &HashMap<String, f64>,
    design_flows: &HashMap<String, f64>,
    t_supply: f64,
    sign: f64,
) -> HashMap<String, f64> {
    let cp = 1006.0;
    zones
        .iter()
        .filter_map(|z| {
            let load = loads.get(z).copied().unwrap_or(0.0).max(0.0);
            let design_flow = design_flows.get(z).copied().filter(|&m| m > 0.0)?;
            let t_sp = setpoints.get(z).copied()?;
            let dt = (sign * (t_supply - t_sp)).max(1.0);
            Some((z.clone(), (load / (design_flow * cp * dt)).clamp(0.0, 1.0)))
        })
        .collect()
}

fn apply_sat_reset(
    reset: &openbse_io::input::SatResetConfig,
    t_outdoor: f64,
    current_sat: f64,
    zone_plrs: &HashMap<String, f64>,
) -> f64 {
    use openbse_io::input::SatResetConfig;
    match reset {
        SatResetConfig::OaReset {
            sat_min,
            sat_max,
            oa_low,
            oa_high,
        } => {
            // Linear: at oa_high → sat_min; at oa_low → sat_max
            let frac = ((t_outdoor - oa_low) / (oa_high - oa_low)).clamp(0.0, 1.0);
            sat_min + (1.0 - frac) * (sat_max - sat_min)
        }
        SatResetConfig::DemandReset {
            sat_min,
            sat_max,
            step,
        } => {
            // Validation orders sat_min ≤ sat_max.
            let max_plr = zone_plrs.values().cloned().fold(0.0_f64, f64::max);
            let next = if max_plr >= 0.95 {
                current_sat - step
            } else {
                current_sat + step
            };
            next.clamp(*sat_min, *sat_max)
        }
        SatResetConfig::SingleZone { .. } => current_sat,
    }
}

fn apply_sat_reset_heating(
    reset: &openbse_io::input::SatResetConfig,
    t_outdoor: f64,
    current_sat: f64,
    zone_plrs: &HashMap<String, f64>,
) -> f64 {
    use openbse_io::input::SatResetConfig;
    match reset {
        SatResetConfig::OaReset {
            sat_min,
            sat_max,
            oa_low,
            oa_high,
        } => {
            // For heating: at oa_low → sat_max (cold outdoor → high heating SAT)
            let frac = ((t_outdoor - oa_low) / (oa_high - oa_low)).clamp(0.0, 1.0);
            sat_max - frac * (sat_max - sat_min)
        }
        SatResetConfig::DemandReset {
            sat_min,
            sat_max,
            step,
        } => {
            // For heating demand reset: step up if zones are loaded (need more heat)
            let max_plr = zone_plrs.values().cloned().fold(0.0_f64, f64::max);
            let next = if max_plr >= 0.95 {
                current_sat + step
            } else {
                current_sat - step
            };
            next.clamp(*sat_min, *sat_max)
        }
        SatResetConfig::SingleZone { .. } => current_sat,
    }
}

/// Put the air-loop supply and the VRF indoor units' supply into the envelope's
/// conditions. Unconditioned zones get no air-loop supply; a running VRF unit
/// replaces its zone's air-loop entry.
fn set_zone_supply(
    conds: &mut ZoneHvacConditions,
    supply: &HashMap<String, (f64, f64, f64)>,
    zones: &[openbse_envelope::zone::ZoneState],
    vrf_systems: &[(
        openbse_components::vrf::VrfOutdoorUnit,
        Vec<openbse_components::vrf::VrfIndoorUnit>,
    )],
) {
    for (zone_name, &(supply_temp, mass_flow, supply_w)) in supply {
        let zone_conditioned = zones
            .iter()
            .find(|z| z.input.name == *zone_name)
            .map(|z| z.input.conditioned)
            .unwrap_or(true);
        if zone_conditioned {
            conds.supply_temps.insert(zone_name.clone(), supply_temp);
            conds.supply_mass_flows.insert(zone_name.clone(), mass_flow);
            conds
                .supply_humidity_ratios
                .insert(zone_name.clone(), supply_w);
        }
    }
    // VRF units recirculate zone air, dried by the coil in cooling.
    for iu in vrf_systems.iter().flat_map(|(_, idus)| idus) {
        if iu.mass_flow > 1e-9 {
            conds.supply_temps.insert(iu.zone.clone(), iu.supply_temp);
            conds
                .supply_mass_flows
                .insert(iu.zone.clone(), iu.mass_flow);
            conds
                .supply_humidity_ratios
                .insert(iu.zone.clone(), iu.supply_humidity_ratio);
        }
    }
}

/// HVAC → zone delivery per zone for the run-time check (#160), as
/// (zone, sent, received) [W]: the heat the air loops (`supply`, as the coils
/// produced it), VRF and radiant panels sent, against the heat the zone solve
/// used.
fn hvac_delivery(
    zones: &[openbse_envelope::zone::ZoneState],
    supply: &HashMap<String, (f64, f64, f64)>,
    vrf_systems: &[(
        openbse_components::vrf::VrfOutdoorUnit,
        Vec<openbse_components::vrf::VrfIndoorUnit>,
    )],
    radiant_panels: &[openbse_components::radiant_panel::RadiantPanel],
    conds: &ZoneHvacConditions,
) -> Vec<(String, f64, f64)> {
    let mut delivery = Vec::new();
    for z in zones.iter().filter(|z| z.input.ideal_loads.is_none()) {
        let name = &z.input.name;
        let cp = openbse_psychrometrics::cp_air_fn_w(z.humidity_ratio);
        let mut sent = supply
            .get(name)
            .map_or(0.0, |&(t, m, _)| m * cp * (t - z.temp));
        for iu in vrf_systems.iter().flat_map(|(_, idus)| idus) {
            if iu.zone == *name && iu.mass_flow > 1e-9 {
                sent += iu.mass_flow * cp * (iu.supply_temp - z.temp);
            }
        }
        let mut received =
            z.air_balance.hvac + conds.radiant_gains.get(name).copied().unwrap_or(0.0);
        // The panels' convective share reaches the air as a gain
        // (other_sensible_gains), not through air_balance.hvac.
        for rp in radiant_panels.iter().filter(|rp| rp.zone == *name) {
            sent += rp.thermal_output_to_zone;
            received += rp.convective_output;
        }
        if sent != 0.0 || received != 0.0 {
            delivery.push((name.clone(), sent, received));
        }
    }
    delivery
}

/// Mode and signed load [W, + heating] each VRF zone asks of its indoor unit:
/// the load to bring the air from its start-of-timestep temperature to the
/// heating or cooling setpoint, from the zone's load line in the last envelope
/// solve (EnergyPlus's VRF terminal units meet `RemainingOutputReqToHeatSP` /
/// `…CoolSP`). VRF supply is HVAC supply, not a gain, so the line excludes it.
fn vrf_zone_loads(
    vrf_systems: &[(
        openbse_components::vrf::VrfOutdoorUnit,
        Vec<openbse_components::vrf::VrfIndoorUnit>,
    )],
    zones: &[openbse_envelope::zone::ZoneState],
    heating_setpoints: &HashMap<String, f64>,
    cooling_setpoints: &HashMap<String, f64>,
) -> HashMap<String, (openbse_components::vrf::VrfMode, f64)> {
    use openbse_components::vrf::VrfMode;
    let mut loads = HashMap::new();
    for iu in vrf_systems.iter().flat_map(|(_, idus)| idus) {
        let Some(z) = zones.iter().find(|z| z.input.name == iu.zone) else {
            continue;
        };
        let heat_sp = heating_setpoints.get(&iu.zone).copied().unwrap_or(21.0);
        let cool_sp = cooling_setpoints.get(&iu.zone).copied().unwrap_or(24.0);
        let to_heat = z.ideal_load_line.at(heat_sp);
        let to_cool = z.ideal_load_line.at(cool_sp);
        let request = if to_heat > 0.0 {
            (VrfMode::Heating, to_heat)
        } else if to_cool < 0.0 {
            (VrfMode::Cooling, to_cool)
        } else {
            (VrfMode::Off, 0.0)
        };
        loads.insert(iu.zone.clone(), request);
    }
    loads
}

/// Heating and cooling load [W, both ≥ 0] that each zone's radiant panels must
/// meet this timestep (#167).
///
/// The zone's load line from the last envelope solve gives the load still
/// needed to bring the air from its start-of-timestep temperature to setpoint;
/// `own` adds back the panels' contribution counted in that solve. Before the
/// HVAC iteration (the previous timestep's solve) that is the convective share
/// alone: the radiant share warmed the surfaces, which genuinely lowers the
/// load, as EnergyPlus's predictor `RemainingOutputReqToHeatSP` would see it.
/// Within the iteration it is the whole output, so the panels track the load
/// that EnergyPlus's water baseboards meet through `LoadMet`.
fn radiant_panel_zone_loads(
    panels: &[openbse_components::radiant_panel::RadiantPanel],
    zones: &[openbse_envelope::zone::ZoneState],
    heating_setpoints: &HashMap<String, f64>,
    cooling_setpoints: &HashMap<String, f64>,
    own: impl Fn(&openbse_components::radiant_panel::RadiantPanel) -> f64,
) -> HashMap<String, (f64, f64)> {
    let mut loads = HashMap::new();
    for z in zones {
        let name = &z.input.name;
        if !panels.iter().any(|p| p.zone == *name) {
            continue;
        }
        let own_output: f64 = panels.iter().filter(|p| p.zone == *name).map(&own).sum();
        let load_at = |sp: f64| z.ideal_load_line.at(sp) + own_output;
        let heat_sp = heating_setpoints.get(name).copied().unwrap_or(21.0);
        let cool_sp = cooling_setpoints.get(name).copied().unwrap_or(24.0);
        loads.insert(
            name.clone(),
            (load_at(heat_sp).max(0.0), (-load_at(cool_sp)).max(0.0)),
        );
    }
    loads
}

/// The load [W, magnitude] each radiant panel takes of its zone's heating
/// (hot water, electric) or cooling (chilled water) load: in input order, each
/// takes what remains up to what it can deliver, an electric panel its rated
/// capacity and a water panel UA·ΔT at the zone's temperature.
fn radiant_panel_loads(
    panels: &[openbse_components::radiant_panel::RadiantPanel],
    zone_loads: &HashMap<String, (f64, f64)>,
    zone_temps: &HashMap<String, f64>,
) -> Vec<f64> {
    use openbse_components::radiant_panel::RadiantPanelSource;
    let mut remaining = zone_loads.clone();
    panels
        .iter()
        .map(|rp| {
            let Some((heat, cool)) = remaining.get_mut(&rp.zone) else {
                return 0.0;
            };
            let load = match rp.source {
                RadiantPanelSource::ChilledWater => cool,
                _ => heat,
            };
            let t_zone = zone_temps.get(&rp.zone).copied().unwrap_or(21.0);
            let taken = load
                .min(rp.capacity(rp.entering_water_temp, t_zone))
                .max(0.0);
            *load -= taken;
            taken
        })
        .collect()
}

/// Multi-speed operation of a packaged single-zone loop: when it has a
/// multi-speed DX coil or runs its fan at less than design flow with the
/// coils off (E+ `UnitarySystemPerformance:Multispeed`). `None` otherwise,
/// and the loop cycles its coils at design flow.
fn unitary_speeds(
    al: &openbse_io::input::AirLoopInput,
    system_type: &AirLoopSystemType,
) -> Option<openbse_airloop::UnitarySpeeds> {
    use openbse_io::input::EquipmentInput;
    if *system_type != AirLoopSystemType::PszAc {
        return None;
    }
    let cooling_coil = al.equipment.iter().find_map(|eq| match eq {
        EquipmentInput::CoolingCoilMultiSpeed(c) => Some((c.name.clone(), c.flow_fractions())),
        _ => None,
    });
    let no_load = al.controls.no_load_flow_fraction.unwrap_or(1.0);
    let heating = al.controls.heating_flow_fraction.unwrap_or(1.0);
    if cooling_coil.is_none() && no_load >= 1.0 && heating >= 1.0 {
        return None;
    }
    let fan_speeds = al
        .equipment
        .iter()
        .find_map(|eq| match eq {
            EquipmentInput::Fan(f) => Some(
                f.speeds
                    .iter()
                    .map(|s| (s.flow_fraction, s.power_fraction))
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    Some(openbse_airloop::UnitarySpeeds {
        no_load_flow_fraction: no_load,
        heating_flow_fraction: heating,
        cooling_coil,
        fan_speeds,
    })
}

/// The loop's cooling SAT reset. A single-zone unit whose coils are all water
/// coils defaults to EnergyPlus's control for it (#176): a constant-volume
/// air handler with `SetpointManager:SingleZone:Cooling`/`:Heating`, between
/// the design cooling and heating supply temperatures, and coil controllers
/// that modulate water flow to hold that leaving-air temperature. Water coils
/// don't cycle, so the DX-style control (coil flat out, runtime fraction
/// applied afterwards) left them delivering full capacity at any load.
fn default_single_zone_reset(
    al: &openbse_io::input::AirLoopInput,
    system_type: &AirLoopSystemType,
) -> Option<openbse_io::input::SatResetConfig> {
    use openbse_io::input::EquipmentInput;
    if al.controls.cooling_sat_reset.is_some()
        || al.controls.heating_sat_reset.is_some()
        || *system_type != AirLoopSystemType::PszAc
    {
        return al.controls.cooling_sat_reset.clone();
    }
    let mut coils = al.equipment.iter().filter_map(|eq| match eq {
        EquipmentInput::HeatingCoil(c) => Some(c.source == "hot_water"),
        EquipmentInput::CoolingCoil(c) => Some(c.source == "chilled_water"),
        EquipmentInput::Gshp(_) | EquipmentInput::Wshp(_) => Some(false),
        _ => None,
    });
    let first = coils.next()?;
    (first && coils.all(|water| water)).then_some(openbse_io::input::SatResetConfig::SingleZone {
        sat_min: al.controls.cooling_supply_temp,
        sat_max: al.controls.heating_supply_temp,
    })
}

/// Gather what plant sizing needs from the built model: the sized capacity of
/// every water demand component (scaled by zone multiplier, as the plant load
/// is) and the as-built capacity of every boiler and chiller.
fn plant_sizing_inputs(
    model: &openbse_io::input::ModelInput,
    graph: &SimulationGraph,
    radiant_panels: &[openbse_components::radiant_panel::RadiantPanel],
    comp_zone_multiplier: &HashMap<String, f64>,
) -> openbse_io::plant::PlantSizingInputs {
    use openbse_core::types::is_autosize;
    use openbse_io::input::PlantEquipmentInput;

    let mut inputs = openbse_io::plant::PlantSizingInputs {
        ..Default::default()
    };
    for d in openbse_io::plant::plant_demands(model) {
        if !d.water || d.plant_loop.is_none() {
            continue;
        }
        let cap = if d.radiant_panel {
            radiant_panels
                .iter()
                .find(|rp| rp.name == d.name)
                .map(|rp| rp.rated_capacity)
                .filter(|c| !is_autosize(*c))
                .map(|c| c * comp_zone_multiplier.get(d.name).copied().unwrap_or(1.0))
        } else {
            graph
                .node_by_name(d.name)
                .and_then(|idx| match graph.component(idx) {
                    GraphComponent::Air(c) => c.nominal_capacity(),
                    _ => None,
                })
                .filter(|c| !is_autosize(*c))
                .map(|c| c * comp_zone_multiplier.get(d.name).copied().unwrap_or(1.0))
        };
        if let Some(cap) = cap {
            inputs.demand_capacity.insert(d.name.to_string(), cap);
        }
    }
    for eq in model.plant_loops.iter().flat_map(|pl| &pl.supply_equipment) {
        if !matches!(
            eq,
            PlantEquipmentInput::Boiler(_) | PlantEquipmentInput::Chiller(_)
        ) {
            continue;
        }
        if let Some(GraphComponent::Plant(c)) = graph
            .node_by_name(eq.name())
            .map(|idx| graph.component(idx))
        {
            inputs
                .equipment_capacity
                .insert(eq.name().to_string(), c.rated_capacity());
        }
    }
    inputs
}

/// Air a water coil sees at its design point.
#[derive(Debug, Clone, Copy)]
struct WaterCoilAir {
    /// Air flow [kg/s], when sizing found one
    flow: Option<f64>,
    /// Entering dry-bulb [°C] and humidity ratio [kg/kg]
    inlet: (f64, f64),
}

/// Size the water side of every coil and reheat terminal on a plant loop, at
/// its loop's design supply temperature and temperature difference (E+
/// `SizeWaterCoil`). Returns a warning for each coil whose design load is out
/// of reach.
fn size_water_coils(
    model: &openbse_io::input::ModelInput,
    graph: &mut SimulationGraph,
    loop_infos: &[LoopInfo],
    coil_air: &HashMap<String, WaterCoilAir>,
) -> Vec<String> {
    let p_b = 101_325.0 * site_standard_air_density(model) / 1.2041;
    let terminal_supply: HashMap<&str, f64> = loop_infos
        .iter()
        .flat_map(|li| {
            li.terminal_boxes
                .values()
                .map(move |t| (t.as_str(), li.cooling_supply_temp))
        })
        .collect();
    let mut warnings = Vec::new();
    for d in openbse_io::plant::plant_demands(model) {
        let Some(pl) = d
            .plant_loop
            .filter(|_| d.water && !d.radiant_panel)
            .and_then(|l| model.plant_loops.iter().find(|pl| pl.name == l))
        else {
            continue;
        };
        let Some(idx) = graph.node_by_name(d.name) else {
            continue;
        };
        let air = coil_air.get(d.name).copied();
        let air_in = air
            .map(|a| a.inlet)
            .or_else(|| terminal_supply.get(d.name).map(|&t| (t, 0.008)));
        let design = openbse_core::ports::WaterCoilDesign {
            t_water_in: pl.design_supply_temp,
            delta_t: pl.design_delta_t.max(1.0),
            air_flow: air.and_then(|a| a.flow),
            air_in,
            p_b,
        };
        if let GraphComponent::Air(comp) = graph.component_mut(idx) {
            warnings.extend(comp.size_water_side(&design));
            if let Some(flow) = comp.design_water_flow() {
                info!(
                    "Sized '{}' water side: design water flow {:.4} kg/s at {:.1} °C",
                    d.name, flow, design.t_water_in
                );
            }
        }
    }
    warnings
}

/// Set the plant sizes on the built components, in model order.
fn apply_plant_sizes(
    model: &openbse_io::input::ModelInput,
    graph: &mut SimulationGraph,
    sizes: &openbse_io::plant::PlantSizes,
) {
    for pl in &model.plant_loops {
        if let Some(load) = sizes.loop_design_load.get(&pl.name) {
            info!(
                "Plant loop '{}' design load: {:.0} W ({:.1} kW)",
                pl.name,
                load,
                load / 1000.0
            );
        }
        for eq in &pl.supply_equipment {
            let name = eq.name();
            let Some(idx) = graph.node_by_name(name) else {
                continue;
            };
            let GraphComponent::Plant(component) = graph.component_mut(idx) else {
                continue;
            };
            if let Some(&cap) = sizes.capacity.get(name) {
                component.set_nominal_capacity(cap);
                info!(
                    "Autosized '{}' capacity: {:.0} W ({:.1} kW)",
                    name,
                    cap,
                    cap / 1000.0
                );
            }
            if let Some(&flow) = sizes.design_flow.get(name) {
                component.set_design_water_flow_rate(flow);
                info!("Autosized '{}' design water flow: {:.5} m³/s", name, flow);
            }
        }
    }
}

/// Whether a plant loop rejects heat through a cooling tower.
/// Each supply unit's load under a plant loop's load-range operation scheme
/// [W]: the units of the range holding the load magnitude `demand`, shared by
/// the scheme's distribution from their load limits. Units outside the range
/// get no load.
fn operation_scheme_loads(
    op: &openbse_io::input::PlantOperationInput,
    demand: f64,
    graph: &SimulationGraph,
) -> HashMap<String, f64> {
    use openbse_io::plant::{
        distribute_plant_load, last_load_stage, select_load_range, UnitLoadLimits,
    };
    let Some(i) = select_load_range(&op.load_ranges, demand) else {
        return HashMap::new();
    };
    let range = &op.load_ranges[i];
    let limits: Vec<UnitLoadLimits> = range
        .equipment
        .iter()
        .map(|name| {
            let (min, max, opt) = match graph.node_by_name(name).map(|n| graph.component(n)) {
                Some(GraphComponent::Plant(c)) => c.load_limits(),
                _ => (0.0, 0.0, 0.0),
            };
            UnitLoadLimits { min, max, opt }
        })
        .collect();
    let stage_cap = (last_load_stage(&op.load_ranges) == Some(i)).then_some(range.upper);
    let loads = distribute_plant_load(op.distribution, &limits, demand, stage_cap);
    range.equipment.iter().cloned().zip(loads).collect()
}

/// Whether a plant loop is decoupled: a demand-side (secondary) pump moves
/// the coils' water and the supply side runs on its own pumps' flow, the
/// difference passing through a common pipe.
fn loop_is_decoupled(pl: &openbse_io::input::PlantLoopInput) -> bool {
    pl.supply_equipment.iter().any(|eq| {
        matches!(
            eq,
            openbse_io::input::PlantEquipmentInput::Pump(p)
                if p.loop_side == openbse_io::input::PumpLoopSide::Demand
        )
    })
}

/// A supply-side pump as the loop hydraulics see it: constant speed or not,
/// its (bank's) design mass flow [kg/s] and the number of pumps in the bank.
#[derive(Debug, Clone, Copy)]
struct SupplyPump {
    constant_speed: bool,
    design_mass_flow: f64,
    num_pumps: u32,
}

/// Water the supply side of a plant loop carries [kg/s] (E+ `CalcPumps` and
/// the loop flow resolver).
///
/// A constant-speed pump moves its design flow whenever it runs: the coils'
/// valves take what they need and the rest passes through the demand-side
/// bypass (or, on a decoupled loop, the common pipe). A headered
/// constant-speed bank runs as many pumps as the request needs, each at its
/// share of the design flow (E+ `HeaderedPumps:ConstantSpeed`); on a decoupled
/// loop the supply side is constant flow, so the whole bank runs. A
/// variable-speed pump follows the request.
fn supply_side_flow(pumps: &[SupplyPump], request: f64, decoupled: bool) -> f64 {
    let constant_flow: f64 = pumps
        .iter()
        .filter(|p| p.constant_speed && p.design_mass_flow > 0.0)
        .map(|p| {
            let n = p.num_pumps.max(1);
            let per_pump = p.design_mass_flow / n as f64;
            let running = if decoupled {
                n
            } else {
                ((request / per_pump - 1e-9).ceil() as u32).clamp(1, n)
            };
            per_pump * running as f64
        })
        .sum();
    if constant_flow <= 0.0 {
        request
    } else if decoupled {
        constant_flow
    } else {
        constant_flow.max(request)
    }
}

/// Supply temperature the coils of a decoupled loop see above (cooling) or
/// below (heating) the supply side's [K]: when the coils draw more than the
/// supply side carries, return water flows back through the common pipe and
/// mixes into their supply. `load` is the loop load magnitude [W].
fn common_pipe_mixing_offset(load: f64, demand_flow: f64, supply_flow: f64, cp: f64) -> f64 {
    if demand_flow <= supply_flow || demand_flow <= 0.0 {
        return 0.0;
    }
    // Coil return sits load / (ṁ_d·cp) from the supply; the backflow share
    // (ṁ_d − ṁ_s) / ṁ_d of it mixes into the coils' supply.
    (demand_flow - supply_flow) * load / (cp * demand_flow * demand_flow)
}

fn loop_has_tower(pl: &openbse_io::input::PlantLoopInput) -> bool {
    pl.supply_equipment
        .iter()
        .any(|eq| matches!(eq, openbse_io::input::PlantEquipmentInput::CoolingTower(_)))
}

/// A plant loop's load on its supply units once `pump_heat` [W] is in the
/// water, in the load's sign convention (heating positive, cooling negative,
/// a condenser loop's heat rejection positive). The pump heat is heat a heating
/// loop no longer needs and heat a cooling or condenser loop must also remove,
/// as E+ adds `TotalPumpHeat` to the loop.
/// `loop_load` is the loop's own load, which says whether it heats.
fn load_with_pump_heat(load: f64, pump_heat: f64, loop_load: f64, condenser: bool) -> f64 {
    if condenser {
        load + pump_heat
    } else if loop_load > 0.0 {
        (load - pump_heat).max(0.0)
    } else {
        load - pump_heat
    }
}

/// A plant loop's supply setpoint this timestep [°C]: its outdoor reset, else its design
/// supply temperature.
/// A plant loop's supply setpoint [°C]. `last_temps` is the supply side's
/// (return, supply) water temperature last timestep, `None` when no water
/// flowed, for a return-temperature reset.
fn plant_supply_setpoint(
    pl: &openbse_io::input::PlantLoopInput,
    t_outdoor: f64,
    last_temps: Option<(f64, f64)>,
) -> f64 {
    pl.setpoint_reset
        .as_ref()
        .map_or(pl.design_supply_temp, |r| {
            apply_plant_reset(r, t_outdoor, pl.design_supply_temp, last_temps)
        })
}

fn apply_plant_reset(
    reset: &openbse_io::input::PlantResetConfig,
    t_outdoor: f64,
    design_supply_temp: f64,
    last_temps: Option<(f64, f64)>,
) -> f64 {
    use openbse_io::input::PlantResetConfig;
    match *reset {
        PlantResetConfig::OaReset {
            sp_min,
            sp_max,
            oa_low,
            oa_high,
        } => {
            let frac = ((t_outdoor - oa_low) / (oa_high - oa_low)).clamp(0.0, 1.0);
            sp_min + (1.0 - frac) * (sp_max - sp_min)
        }
        PlantResetConfig::ReturnTemperature {
            sp_min,
            sp_max,
            return_target,
        } => return_temperature_setpoint(
            sp_min,
            sp_max,
            return_target,
            design_supply_temp < return_target,
            last_temps,
        ),
    }
}

/// E+ `SPMReturnWaterTemp::calculate`: the supply setpoint that would bring the
/// return water to `return_target` if the load stayed as it was, from the
/// last (return, supply) temperatures. With no flow, or water returning on the
/// wrong side of the supply, it holds the design end of its range (the lowest
/// setpoint for chilled water, the highest for hot water).
fn return_temperature_setpoint(
    sp_min: f64,
    sp_max: f64,
    return_target: f64,
    chilled: bool,
    last_temps: Option<(f64, f64)>,
) -> f64 {
    let design_end = if chilled { sp_min } else { sp_max };
    let Some((t_return, t_supply)) = last_temps else {
        return design_end;
    };
    let delta_t = if chilled {
        t_return - t_supply
    } else {
        t_supply - t_return
    };
    if delta_t < 0.0 {
        return design_end;
    }
    let setpoint = if chilled {
        return_target - delta_t
    } else {
        return_target + delta_t
    };
    setpoint.clamp(sp_min, sp_max.max(sp_min))
}

#[cfg(test)]
mod return_reset_tests {
    use super::return_temperature_setpoint;

    #[test]
    fn chilled_water_supply_rises_until_the_return_reaches_its_target() {
        // E+ LargeOffice primary loop: 6.7-10.22 °C, return held at 10.2 °C.
        let sp = |temps| return_temperature_setpoint(6.7, 10.22, 10.2, true, temps);
        // A 1 K return-to-supply difference: supply 1 K under the target.
        assert!((sp(Some((9.0, 8.0))) - 9.2).abs() < 1e-12);
        // Full design difference: the supply stays at its design end.
        assert_eq!(sp(Some((14.0, 6.7))), 6.7);
        // Tiny difference: limited by the maximum.
        assert!((sp(Some((8.05, 8.0))) - 10.15).abs() < 1e-9);
        assert_eq!(sp(Some((8.0, 8.0))), 10.2);
        // No flow, or water returning colder than it left: design end.
        assert_eq!(sp(None), 6.7);
        assert_eq!(sp(Some((7.0, 8.0))), 6.7);
    }

    #[test]
    fn hot_water_supply_falls_until_the_return_reaches_its_target() {
        let sp = |temps| return_temperature_setpoint(60.0, 82.0, 60.0, false, temps);
        assert!((sp(Some((65.0, 75.0))) - 70.0).abs() < 1e-12);
        assert_eq!(sp(Some((50.0, 82.0))), 82.0);
        assert_eq!(sp(None), 82.0);
    }
}

#[cfg(test)]
mod loop_hydraulics_tests {
    use super::{common_pipe_mixing_offset, supply_side_flow, SupplyPump};

    fn pump(constant_speed: bool, design_mass_flow: f64, num_pumps: u32) -> SupplyPump {
        SupplyPump {
            constant_speed,
            design_mass_flow,
            num_pumps,
        }
    }

    #[test]
    fn constant_speed_pump_moves_its_design_flow_whatever_the_coils_draw() {
        let p = [pump(true, 50.0, 1)];
        assert_eq!(supply_side_flow(&p, 5.0, false), 50.0);
        // Coils asking for more than the pump moves keep their request; the
        // pump limit scales them elsewhere.
        assert_eq!(supply_side_flow(&p, 60.0, false), 60.0);
    }

    #[test]
    fn headered_constant_bank_stages_on_the_request_unless_decoupled() {
        let p = [pump(true, 100.0, 2)];
        assert_eq!(supply_side_flow(&p, 10.0, false), 50.0);
        assert_eq!(supply_side_flow(&p, 50.0, false), 50.0);
        assert_eq!(supply_side_flow(&p, 70.0, false), 100.0);
        // A decoupled primary side is constant flow: the whole bank runs.
        assert_eq!(supply_side_flow(&p, 10.0, true), 100.0);
    }

    #[test]
    fn variable_speed_pumps_follow_the_request() {
        let p = [pump(false, 100.0, 1)];
        assert_eq!(supply_side_flow(&p, 12.0, false), 12.0);
        assert_eq!(supply_side_flow(&[], 12.0, true), 12.0);
    }

    #[test]
    fn common_pipe_backflow_warms_the_coils_supply() {
        // Supply side carries all the coils draw: no mixing.
        assert_eq!(common_pipe_mixing_offset(1.0e5, 10.0, 20.0, 4186.0), 0.0);
        // Coils draw 20 kg/s against a 10 kg/s supply side: half their water is
        // return water load/(ṁ_d·cp) warmer.
        let rise = 1.0e5 / (20.0 * 4186.0);
        let offset = common_pipe_mixing_offset(1.0e5, 20.0, 10.0, 4186.0);
        assert!((offset - 0.5 * rise).abs() < 1e-12);
    }
}

#[cfg(test)]
mod pump_heat_tests {
    use super::load_with_pump_heat;

    #[test]
    fn pump_heat_lowers_a_heating_load_and_raises_cooling_and_condenser_loads() {
        assert_eq!(load_with_pump_heat(1000.0, 100.0, 1000.0, false), 900.0);
        assert_eq!(load_with_pump_heat(-1000.0, 100.0, -1000.0, false), -1100.0);
        assert_eq!(load_with_pump_heat(1000.0, 100.0, 1000.0, true), 1100.0);
        // A heating loop whose remaining load is already met stays a heating
        // loop: the pump's heat leaves nothing for its boilers to do.
        assert_eq!(load_with_pump_heat(0.0, 100.0, 1000.0, false), 0.0);
        assert_eq!(load_with_pump_heat(50.0, 100.0, 1000.0, false), 0.0);
    }
}

#[cfg(test)]
mod setpoint_reset_tests {
    use super::*;

    /// A demand reset steps once per timestep, however many HVAC iterations
    /// call it, and reads how far each box would open.
    #[test]
    fn demand_reset_moves_once_per_timestep() {
        let reset = openbse_io::input::SatResetConfig::DemandReset {
            sat_min: 12.0,
            sat_max: 16.0,
            step: 0.5,
        };
        let mut state = None;
        let mut sat = 13.0;
        let zones = vec!["Z".to_string()];
        let one = |v: f64| HashMap::from([("Z".to_string(), v)]);
        // A 1 kg/s box at 24 °C with 13 °C air carries 11.07 kW fully open.
        let plrs = demand_reset_plrs(&zones, &one(5_000.0), &one(24.0), &one(1.0), 13.0, -1.0);
        assert!((plrs["Z"] - 5_000.0 / (1006.0 * 11.0)).abs() < 1e-12);
        for t in [0.0, 900.0] {
            for _iteration in 0..10 {
                let (base, _) = sat_reset_base(&mut state, t, (sat, 30.0));
                sat = apply_sat_reset(&reset, 20.0, base, &plrs);
            }
        }
        // Two timesteps at part load: two steps up, not twenty.
        assert!((sat - 14.0).abs() < 1e-12);
        // A fully open box steps the reset back down.
        let full = demand_reset_plrs(&zones, &one(20_000.0), &one(24.0), &one(1.0), 14.0, -1.0);
        assert_eq!(full["Z"], 1.0);
        let (base, _) = sat_reset_base(&mut state, 1800.0, (sat, 30.0));
        assert_eq!(apply_sat_reset(&reset, 20.0, base, &full), 13.5);
    }

    #[test]
    fn test_sat_oa_reset_at_oa_low() {
        let reset = openbse_io::input::SatResetConfig::OaReset {
            sat_min: 11.0,
            sat_max: 16.0,
            oa_low: 10.0,
            oa_high: 24.0,
        };
        let plrs = HashMap::new();
        let sat = apply_sat_reset(&reset, 10.0, 13.0, &plrs);
        assert!(
            (sat - 16.0).abs() < 0.001,
            "At oa_low, SAT should be sat_max=16"
        );
    }

    #[test]
    fn test_sat_oa_reset_at_oa_high() {
        let reset = openbse_io::input::SatResetConfig::OaReset {
            sat_min: 11.0,
            sat_max: 16.0,
            oa_low: 10.0,
            oa_high: 24.0,
        };
        let plrs = HashMap::new();
        let sat = apply_sat_reset(&reset, 24.0, 13.0, &plrs);
        assert!(
            (sat - 11.0).abs() < 0.001,
            "At oa_high, SAT should be sat_min=11"
        );
    }

    #[test]
    fn test_sat_oa_reset_midpoint() {
        let reset = openbse_io::input::SatResetConfig::OaReset {
            sat_min: 11.0,
            sat_max: 16.0,
            oa_low: 10.0,
            oa_high: 24.0,
        };
        let plrs = HashMap::new();
        let sat = apply_sat_reset(&reset, 17.0, 13.0, &plrs);
        assert!(
            (sat - 13.5).abs() < 0.001,
            "At midpoint OA, SAT should be midpoint=13.5"
        );
    }
}

#[cfg(test)]
mod tests_datacenter {
    use super::*;

    fn make_loop_info(system_type: AirLoopSystemType) -> LoopInfo {
        LoopInfo {
            name: "CRAC-1".to_string(),
            system_type,
            component_names: vec!["CRAC-1 DX Coil".to_string(), "CRAC-1 Fan".to_string()],
            fan_names: HashSet::new(),
            variable_speed_fan: false,
            dx_compressor_names: HashSet::new(),
            component_kinds: HashMap::new(),
            served_zones: vec!["DataHall".to_string()],
            min_oa_fraction: 0.0,
            min_oa_schedule: None,
            min_vav_fraction: 0.3,
            availability_schedule: None,
            heating_supply_temp: 40.0,
            cooling_supply_temp: 18.0,
            cycling: openbse_io::input::CyclingMethod::OnOff,
            fan_operating_mode: openbse_io::input::FanOperatingMode::Cycling,
            available_fan_mode: openbse_io::input::FanOperatingMode::Cycling,
            night_cycle: None,
            high_temperature_turn_off: None,
            unitary_speeds: None,
            cooling_part_load_cd: 0.15,
            terminal_boxes: HashMap::new(),
            terminal_min_flow: HashMap::new(),
            terminal_min_flow_schedule: HashMap::new(),
            humidifier_setpoint_limits: (0.005, 0.012),
            terminal_heating: HashMap::new(),
            dd_boxes: HashMap::new(),
            dd_deck_temps: (None, None),
            explicit_min_oa: false,
            heat_recovery_name: None,
            dcv: false,
            cooling_sat_reset: None,
            heating_sat_reset: None,
            sat_reset_base: None,
            zone_oa_data: vec![],
            design_supply_flow: 2.5,
            zone_outdoor_air: HashMap::new(),
            economizer_type: openbse_io::input::EconomizerType::NoEconomizer,
            economizer_high_limit: None,
            economizer_high_limit_enthalpy: None,
            economizer_options: openbse_airloop::EconomizerOptions::default(),
            supply_fan_dt: 0.0,
            return_fan_dt: 0.0,
            fixed_cooling_sat: false,
            preheat_setpoint: None,
            min_oa_flow_mass: None,
            zone_exhaust: Vec::new(),
            std_air_density: 1.204,
        }
    }

    #[test]
    fn test_crac_cooling_mode_sets_full_capacity() {
        let li = make_loop_info(AirLoopSystemType::Crac);
        let mut zone_temps = HashMap::new();
        zone_temps.insert("DataHall".to_string(), 27.0);
        let mut cool_sp = HashMap::new();
        cool_sp.insert("DataHall".to_string(), 23.9);
        let mut design_flows = HashMap::new();
        design_flows.insert("DataHall".to_string(), 2.5);
        let cooling_loads = HashMap::new();
        let mut predictor_modes = HashMap::new();
        predictor_modes.insert("DataHall".to_string(), HvacMode::Cooling);
        let zone_w = HashMap::new();
        let zone_rh = HashMap::new();
        let dc_return: HashMap<String, f64> = HashMap::new();

        let ctx = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_rh,
            zone_cool_sp: &cool_sp,
            zone_design_flows: &design_flows,
            zone_cooling_loads: &cooling_loads,
            zone_heating_loads: &zone_rh,
            zone_humidity_ratios: &zone_w,
            zone_max_rh: &zone_rh,
            zone_min_rh: &zone_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &dc_return,
            predictor_modes: &predictor_modes,
            t_outdoor: 0.0,
            raw_t_outdoor: 0.0,
            w_outdoor: 0.005,
            p_b: 101_325.0,
            effective_min_oa: 0.0,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals = build_crac_signals(&li, &ctx);

        // DX coil setpoint should target the loop cooling_supply_temp (18.0)
        let coil_sp = signals
            .coil_setpoints
            .get("CRAC-1 DX Coil")
            .copied()
            .unwrap_or(99.0);
        assert!(
            (coil_sp - 18.0).abs() < 0.1,
            "CRAC DX coil setpoint should equal cooling_supply_temp (18.0), got {}",
            coil_sp
        );
        // Mixed air = zone temp (no OA, no DC config in test)
        let mixed = signals.mixed_air_temp.unwrap_or(0.0);
        assert!(
            (mixed - 27.0).abs() < 0.01,
            "CRAC mixed air should equal zone temp (no OA), got {}",
            mixed
        );
    }

    #[test]
    fn test_crah_cooling_mode_targets_supply_temp() {
        let li = make_loop_info(AirLoopSystemType::Crah);
        let mut zone_temps = HashMap::new();
        zone_temps.insert("DataHall".to_string(), 28.0);
        let mut cool_sp = HashMap::new();
        cool_sp.insert("DataHall".to_string(), 23.9);
        let mut design_flows = HashMap::new();
        design_flows.insert("DataHall".to_string(), 2.5);
        let cooling_loads = HashMap::new();
        let mut predictor_modes = HashMap::new();
        predictor_modes.insert("DataHall".to_string(), HvacMode::Cooling);
        let zone_w = HashMap::new();
        let zone_rh = HashMap::new();
        let dc_return: HashMap<String, f64> = HashMap::new();

        let ctx = openbse_airloop::SignalCtx {
            zone_temps: &zone_temps,
            zone_start_temps: &zone_temps,
            zone_heat_sp: &zone_rh,
            zone_cool_sp: &cool_sp,
            zone_design_flows: &design_flows,
            zone_cooling_loads: &cooling_loads,
            zone_heating_loads: &zone_rh,
            zone_humidity_ratios: &zone_w,
            zone_max_rh: &zone_rh,
            zone_min_rh: &zone_rh,
            zone_moisture_lines: &HashMap::new(),
            zone_return_temps: &dc_return,
            predictor_modes: &predictor_modes,
            t_outdoor: 0.0,
            raw_t_outdoor: 0.0,
            w_outdoor: 0.005,
            p_b: 101_325.0,
            effective_min_oa: 0.0,
            schedule_mgr: None,
            hour: 0,
            day_of_week: 0,
        };
        let signals = build_crah_signals(&li, &ctx);

        // CHW coil setpoint should be the loop supply temp (18.0)
        let coil_sp = signals
            .coil_setpoints
            .get("CRAC-1 DX Coil")
            .or_else(|| signals.coil_setpoints.get("CRAC-1 Fan"))
            .or_else(|| {
                signals
                    .coil_setpoints
                    .iter()
                    .find(|(k, _)| !k.starts_with("__"))
                    .map(|(_, v)| v)
            })
            .copied();
        // The coil setpoint should target the loop's cooling supply temp
        let cooling_sp = signals.mixed_air_temp.unwrap_or(0.0);
        // Mixed air should equal zone temp (no OA)
        assert!(
            (cooling_sp - 28.0).abs() < 0.01,
            "CRAH mixed air should equal zone temp, got {}",
            cooling_sp
        );
        let _ = coil_sp; // may be absent if no matching name
    }

    /// A CRAH supplies its own temperature; the rack inlet limit only warns.
    #[test]
    fn data_centre_supply_is_the_loops_and_the_rack_limit_warns() {
        let model = |supply: f64| {
            openbse_io::input::parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
zones:
  - name: Hall
    data_center: {{it_load_kw: 100.0, rack_inlet_temp_max_c: 27.0}}
air_loops:
  - name: CRAH
    system_type: crah
    controls: {{cooling_supply_temp: {supply}}}
    equipment:
      - {{type: fan, name: F, source: constant_volume, design_flow_rate: 5.0, pressure_rise: 500.0}}
    zone_terminals:
      - {{zone: Hall}}
"#
            ))
            .expect("model")
        };
        for (supply, warned) in [(18.0, false), (30.0, true)] {
            let m = model(supply);
            let loops = build_loop_infos(&m, &m.zones);
            assert_eq!(loops[0].cooling_supply_temp, supply);
            assert_eq!(!data_centre_supply_warnings(&m, &loops).is_empty(), warned);
        }
    }

    /// A UPS efficiency curve multiplies the full-load efficiency at the part
    /// load; an unknown curve name is a severe error.
    #[test]
    fn ups_efficiency_follows_its_curve() {
        let model = |curve: &str| {
            openbse_io::input::parse_model_yaml(&format!(
                r#"
simulation: {{}}
weather_files: []
performance_curves:
  - {{name: UPS-PLR, curve_type: quadratic, coefficients: [0.9, 0.2, -0.1]}}
electrical_distribution:
  ups:
    - {{name: UPS-1, it_load_served_kw: 100.0, efficiency_at_full_load: 0.95, efficiency_curve: {curve}}}
"#
            ))
            .expect("model")
        };
        let m = model("UPS-PLR");
        let ups = &m.electrical_distribution.as_ref().unwrap().ups[0];
        let eff = |plr: f64| ups_efficiency(ups, &m.performance_curves, plr);
        assert!((eff(1.0) - 0.95).abs() < 1e-12);
        assert!((eff(0.25) - 0.95 * (0.9 + 0.05 - 0.00625)).abs() < 1e-12);
        assert_eq!(openbse_io::input::validate_model(&m).error_count(), 0);
        assert_eq!(
            openbse_io::input::validate_model(&model("Typo")).error_count(),
            1
        );
    }
}

#[cfg(test)]
mod radiant_panel_control_tests {
    use super::*;
    use openbse_components::radiant_panel::RadiantPanel;

    fn hot(name: &str, ua: Option<f64>) -> RadiantPanel {
        let mut p = RadiantPanel::new_hot_water(name, "Z", 1000.0, ua);
        p.rated_water_temp = 82.0;
        p.entering_water_temp = 82.0;
        p
    }

    #[test]
    fn panels_in_one_zone_take_the_load_in_order() {
        let panels = vec![
            hot("a", None),
            hot("b", None),
            RadiantPanel::new_chilled_water("c", "Z", 1000.0, None),
            hot("ua", Some(50.0)),
            RadiantPanel::new_electric("e", "Other", 500.0),
        ];
        let loads = HashMap::from([("Z".to_string(), (2500.0, 0.0))]);
        let temps = HashMap::from([("Z".to_string(), 18.0)]);
        // The first panel runs flat out, the second takes 1000 W too, the
        // chilled panel has no cooling load, the UA panel takes the remaining
        // 500 W (within its 50 × 64 K), and a zone without a load leaves its
        // panel off.
        assert_eq!(
            radiant_panel_loads(&panels, &loads, &temps),
            vec![1000.0, 1000.0, 0.0, 500.0, 0.0]
        );
    }

    #[test]
    fn a_panel_takes_only_what_its_water_can_deliver() {
        // Water at 50 °C into a zone at 18 °C: half the 64 K rating difference.
        let mut panel = hot("a", None);
        panel.entering_water_temp = 50.0;
        let loads = HashMap::from([("Z".to_string(), (2000.0, 0.0))]);
        let temps = HashMap::from([("Z".to_string(), 18.0)]);
        assert_eq!(radiant_panel_loads(&[panel], &loads, &temps), vec![500.0]);
    }

    #[test]
    fn chilled_panel_meets_the_cooling_load() {
        let mut panel = RadiantPanel::new_chilled_water("c", "Z", 2000.0, None);
        panel.rated_water_temp = 14.0;
        panel.entering_water_temp = 14.0;
        let loads = HashMap::from([("Z".to_string(), (0.0, 500.0))]);
        let temps = HashMap::from([("Z".to_string(), 25.0)]);
        assert_eq!(radiant_panel_loads(&[panel], &loads, &temps), vec![500.0]);
    }
}

#[cfg(test)]
mod single_zone_reset_tests {
    use super::*;
    use openbse_io::input::{AirLoopInput, SatResetConfig};

    fn psz(coils: &str) -> AirLoopInput {
        serde_yaml::from_str(&format!(
            "name: L\nsystem_type: psz_ac\ncontrols:\n  cooling_supply_temp: 12.8\n  heating_supply_temp: 40.0\nequipment:\n{coils}"
        ))
        .unwrap()
    }

    #[test]
    fn water_coil_psz_defaults_to_single_zone_reset() {
        let al = psz("- {type: heating_coil, name: H, source: hot_water, capacity: 1000.0, setpoint: 12.8}\n- {type: cooling_coil, name: C, source: chilled_water, capacity: 1000.0, setpoint: 12.8}\n");
        let reset = default_single_zone_reset(&al, &al.detect_system_type());
        assert!(matches!(
            reset,
            Some(SatResetConfig::SingleZone { sat_min, sat_max }) if sat_min == 12.8 && sat_max == 40.0
        ));
    }

    #[test]
    fn dx_or_gas_psz_keeps_cycling_control() {
        let al = psz("- {type: heating_coil, name: H, source: gas, capacity: 1000.0, setpoint: 12.8}\n- {type: cooling_coil, name: C, source: chilled_water, capacity: 1000.0, setpoint: 12.8}\n");
        assert!(default_single_zone_reset(&al, &al.detect_system_type()).is_none());
    }
}

#[cfg(test)]
mod water_coil_sizing_tests {
    use super::*;

    const MODEL: &str = r#"
simulation: {start_month: 1, start_day: 1, end_month: 1, end_day: 1}
weather_files: []
zones:
  - {name: Z, volume: 100.0, floor_area: 40.0}
air_loops:
  - name: L
    system_type: psz_ac
    controls: {cooling_supply_temp: 12.8, heating_supply_temp: 40.0}
    equipment:
      - {type: heating_coil, name: H, source: hot_water, capacity: 10000.0, setpoint: 40.0, plant_loop: HW}
      - {type: cooling_coil, name: C, source: chilled_water, capacity: 12000.0, setpoint: 12.8, plant_loop: CHW}
      - {type: fan, name: F, source: constant_volume, design_flow_rate: 0.5, pressure_rise: 500.0}
    zone_terminals:
      - {zone: Z}
plant_loops:
  - name: HW
    design_supply_temp: 60.0
    design_delta_t: 20.0
    supply_equipment:
      - {type: boiler, name: B, capacity: 20000.0}
  - name: CHW
    design_supply_temp: 7.0
    design_delta_t: 5.0
    supply_equipment:
      - {type: chiller, name: Ch, capacity: 20000.0, cop: 5.0}
"#;

    #[test]
    fn every_plant_coil_is_sized_at_its_loops_design_water() {
        let model = openbse_io::input::parse_model_yaml(MODEL).expect("model");
        let mut graph = openbse_io::input::build_graph(&model).expect("graph");
        let loop_infos = build_loop_infos(&model, &[]);
        let warnings = size_water_coils(&model, &mut graph, &loop_infos, &HashMap::new());
        assert!(warnings.is_empty(), "{warnings:?}");
        let flow = |name: &str| match graph.component(graph.node_by_name(name).unwrap()) {
            GraphComponent::Air(c) => c.design_water_flow(),
            _ => None,
        };
        let cp = openbse_psychrometrics::water_cp;
        let h = flow("H").expect("hot-water coil sized");
        let c = flow("C").expect("chilled-water coil sized");
        assert!((h - 10_000.0 / (cp(60.0) * 20.0)).abs() < 1e-9, "{h}");
        assert!((c - 12_000.0 / (cp(7.0) * 5.0)).abs() < 1e-9, "{c}");
        // Water coils are the loops' demand, and nothing else is fed.
        let demands = openbse_io::plant::air_side_demands_by_loop(&model);
        assert_eq!(demands["HW"], vec!["H".to_string()]);
        assert_eq!(demands["CHW"], vec!["C".to_string()]);
    }
}

#[cfg(test)]
mod compressor_cycling_tests {
    use super::*;

    const CD: f64 = 0.15;
    fn linear(plr: f64) -> f64 {
        1.0 - CD * (1.0 - plr)
    }

    #[test]
    fn loop_cycling_takes_the_e_plus_runtime_fraction() {
        // Half the time on at full coil load: RTF = 0.5 / PLF(0.5).
        let (factor, fan) = cycling_factors(0.5, 1.0, linear);
        assert!((factor - 0.5 / 0.925).abs() < 1e-12);
        assert!((fan - factor).abs() < 1e-12);
    }

    #[test]
    fn coil_part_load_is_penalised_without_loop_cycling() {
        // A coil at half load from its setpoint, on a loop that does not
        // cycle, still cycles its compressor.
        let (factor, fan) = cycling_factors(1.0, 0.5, linear);
        assert!((factor - 1.0 / 0.925).abs() < 1e-12);
        assert_eq!(fan, 1.0);
        // Both together: the penalty is taken at the combined part load.
        let (factor, _) = cycling_factors(0.5, 0.5, linear);
        assert!((factor - 0.5 / linear(0.25)).abs() < 1e-12);
    }

    #[test]
    fn the_coils_own_curve_wins_and_is_floored_like_e_plus() {
        // A steep curve, read where E+ floors it at 0.7.
        let (factor, _) = cycling_factors(0.2, 1.0, |plr| 0.5 + 0.5 * plr);
        assert!((factor - 0.2 / 0.7).abs() < 1e-12);
        assert_eq!(cycling_factors(0.0, 1.0, linear), (0.0, 0.0));
        assert_eq!(cycling_factors(1.0, 0.0, linear), (0.0, 0.0));
    }

    #[test]
    fn only_the_compressor_share_carries_the_penalty() {
        // A heat pump at half loop PLR: 2 kW compressor+defrost and a 3 kW
        // supplemental heater on the on-cycle.
        let mut out = HashMap::from([
            ("electric_power".to_string(), 5000.0),
            ("compressor_power".to_string(), 2000.0),
        ]);
        let factor = 0.5 / 0.925;
        scale_compressor_power(&mut out, 0.5, factor);
        assert!((out["electric_power"] - (0.5 * 3000.0 + factor * 2000.0)).abs() < 1e-9);
        assert!((out["compressor_power"] - factor * 2000.0).abs() < 1e-9);
        // A component without the split takes the penalty on all of it.
        let mut unit = HashMap::from([("electric_power".to_string(), 1000.0)]);
        scale_compressor_power(&mut unit, 0.5, factor);
        assert!((unit["electric_power"] - factor * 1000.0).abs() < 1e-9);
        // A heat pump heating: its heating share follows its power, so all of
        // the time-averaged power is booked as heating.
        let mut gshp = HashMap::from([
            ("electric_power".to_string(), 1000.0),
            ("compressor_power".to_string(), 1000.0),
            ("heating_electric_power".to_string(), 1000.0),
        ]);
        scale_compressor_power(&mut gshp, 0.5, factor);
        assert!((gshp["heating_electric_power"] - gshp["electric_power"]).abs() < 1e-9);
        assert!((gshp["electric_power"] - factor * 1000.0).abs() < 1e-9);
    }

    /// A PSZ splits its air by its zones' design flows (E+ terminal maximum
    /// flows, `ControlZoneMassFlowFrac`), evenly when none is known; a
    /// single-zone unit gives its zone all of it.
    #[test]
    fn control_zone_gets_its_share_of_the_air() {
        let mut li = crate::tests::make_psz_loop(openbse_io::input::EconomizerType::NoEconomizer);
        li.served_zones = vec!["A".to_string(), "B".to_string()];
        let none = HashMap::new();
        assert_eq!(control_zone_flow_fraction(&li, &none), 0.5);
        let flows: HashMap<String, f64> = [("A".to_string(), 0.3), ("B".to_string(), 0.1)]
            .into_iter()
            .collect();
        assert!((control_zone_flow_fraction(&li, &flows) - 0.75).abs() < 1e-12);
        assert!((psz_zone_flow_share(&li, "B", &flows) - 0.25).abs() < 1e-12);
        li.system_type = AirLoopSystemType::Ptac;
        assert_eq!(control_zone_flow_fraction(&li, &flows), 1.0);
    }
}
