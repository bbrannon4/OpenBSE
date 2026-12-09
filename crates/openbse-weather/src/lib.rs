//! Weather file reader and design day processing.
//!
//! Reads weather files in EPW (EnergyPlus Weather) and TMY3 CSV formats,
//! providing hourly weather data for simulation. Supports multiple weather
//! files for multi-year runs.

use openbse_psychrometrics::{self as psych, MoistAirState};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

// ─── EPW Data Structures ────────────────────────────────────────────────────

/// Location metadata from EPW header.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeatherLocation {
    pub city: String,
    pub state_province: String,
    pub country: String,
    pub source: String,
    pub wmo: String,
    pub latitude: f64,
    pub longitude: f64,
    pub time_zone: f64,
    pub elevation: f64,
}

/// One hour of weather data from an EPW file.
#[derive(Debug, Clone, Copy)]
pub struct WeatherHour {
    pub year: u32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    /// Dry-bulb temperature [°C]
    pub dry_bulb: f64,
    /// Dew-point temperature [°C]
    pub dew_point: f64,
    /// Relative humidity [%]
    pub rel_humidity: f64,
    /// Atmospheric pressure [Pa]
    pub pressure: f64,
    /// Global horizontal radiation [Wh/m²]
    pub global_horiz_rad: f64,
    /// Direct normal radiation [Wh/m²]
    pub direct_normal_rad: f64,
    /// Diffuse horizontal radiation [Wh/m²]
    pub diffuse_horiz_rad: f64,
    /// Wind speed [m/s]
    pub wind_speed: f64,
    /// Wind direction [degrees]
    pub wind_direction: f64,
    /// Horizontal infrared radiation [Wh/m²]
    pub horiz_ir_rad: f64,
    /// Opaque sky cover [tenths]
    pub opaque_sky_cover: f64,
}

impl WeatherHour {
    /// Convert to a MoistAirState for the simulation engine.
    pub fn to_air_state(&self) -> MoistAirState {
        MoistAirState::new(self.dry_bulb, self.humidity_ratio(), self.pressure)
    }

    /// Outdoor humidity ratio [kg/kg], from the dew point and pressure as E+
    /// does (`PsyWFnTdpPb(OutDewPointTemp, OutBaroPress)`).
    ///
    /// Weather files store relative humidity as whole percent but the dew
    /// point to 0.1 °C, so the dew point is the more precise moisture input;
    /// ASHRAE 140-2023 Section 11 also gives the dew point as the exact value.
    /// A dew point above the dry-bulb is capped at the dry-bulb (saturated).
    /// Relative humidity is the fallback only when the dew point is unusable.
    pub fn humidity_ratio(&self) -> f64 {
        if self.dew_point.is_finite() && self.dew_point > -90.0 {
            psych::w_fn_tdp_pb(self.dew_point.min(self.dry_bulb), self.pressure)
        } else {
            psych::w_fn_tdb_rh_pb(self.dry_bulb, self.rel_humidity / 100.0, self.pressure)
        }
    }

    /// The weather for timestep `sub` (1-based) of `steps` in this hour, as E+
    /// `SetupInterpolationValues` and its use in `ReadWeatherForDay`.
    ///
    /// An EPW record covers the hour ending at its time stamp, and its state
    /// values are read as being at that time, so they interpolate linearly from
    /// the previous record with weight `sub / steps`. Its irradiance is the
    /// hour's mean, read as being at the half hour, so it interpolates through
    /// the previous, current and next records with `solar_hour_weights`. Those
    /// weights keep the total irradiance of a run of hours.
    pub fn at_timestep(
        &self,
        prev: &WeatherHour,
        next: &WeatherHour,
        sub: u32,
        steps: u32,
    ) -> WeatherHour {
        let f = (sub as f64 / steps as f64).clamp(0.0, 1.0);
        let lerp = |a: f64, b: f64| (1.0 - f) * a + f * b;
        let (w_prev, w_now, w_next) = solar_hour_weights(sub, steps);
        let solar = |p: f64, n: f64, x: f64| w_prev * p + w_now * n + w_next * x;
        WeatherHour {
            year: self.year,
            month: self.month,
            day: self.day,
            hour: self.hour,
            dry_bulb: lerp(prev.dry_bulb, self.dry_bulb),
            dew_point: lerp(prev.dew_point, self.dew_point),
            rel_humidity: lerp(prev.rel_humidity, self.rel_humidity),
            pressure: lerp(prev.pressure, self.pressure),
            global_horiz_rad: solar(
                prev.global_horiz_rad,
                self.global_horiz_rad,
                next.global_horiz_rad,
            ),
            direct_normal_rad: solar(
                prev.direct_normal_rad,
                self.direct_normal_rad,
                next.direct_normal_rad,
            ),
            diffuse_horiz_rad: solar(
                prev.diffuse_horiz_rad,
                self.diffuse_horiz_rad,
                next.diffuse_horiz_rad,
            ),
            wind_speed: lerp(prev.wind_speed, self.wind_speed),
            wind_direction: interpolate_wind_direction(prev.wind_direction, self.wind_direction, f),
            // A missing infrared record (zero) stays missing rather than reading
            // as a very cold sky.
            horiz_ir_rad: if prev.horiz_ir_rad > 0.0 && self.horiz_ir_rad > 0.0 {
                lerp(prev.horiz_ir_rad, self.horiz_ir_rad)
            } else {
                0.0
            },
            opaque_sky_cover: lerp(prev.opaque_sky_cover, self.opaque_sky_cover),
        }
    }
}

/// Weights of the previous, current and next hour's irradiance for timestep
/// `sub` (1-based) of `steps`, E+ `SolarInterpolation` with its previous- and
/// next-hour shares. One timestep per hour takes the hour's value.
pub fn solar_hour_weights(sub: u32, steps: u32) -> (f64, f64, f64) {
    if steps <= 1 {
        return (0.0, 1.0, 0.0);
    }
    let n = steps as f64;
    let k = sub as i64;
    let half = (steps / 2) as i64;
    let now = if steps.is_multiple_of(2) {
        1.0 - (k - half).abs() as f64 / n
    } else if steps == 3 {
        [5.0 / 6.0, 5.0 / 6.0, 0.5][(sub as usize - 1).min(2)]
    } else {
        // Odd: the half hour falls between steps `half` and `half + 1`.
        let from_centre = if k <= half { half - k } else { k - half - 1 };
        1.0 - 0.5 / n - from_centre as f64 / n
    };
    if now == 1.0 {
        (0.0, 1.0, 0.0)
    } else if (sub as f64 / n) < 0.5 {
        (1.0 - now, now, 0.0)
    } else {
        (0.0, now, 1.0 - now)
    }
}

/// Interpolate a wind direction [degrees] the short way round, E+
/// `interpolateWindDirection`.
fn interpolate_wind_direction(prev: f64, current: f64, weight: f64) -> f64 {
    let (mut a, mut b) = (prev, current);
    if (b - a).abs() > 180.0 {
        if b > a {
            a += 360.0;
        } else {
            b += 360.0;
        }
    }
    (a + (b - a) * weight) % 360.0
}

/// Ground temperatures at a specific depth, parsed from EPW header.
///
/// EPW files contain undisturbed ground temperatures at up to 3 depths
/// (typically 0.5 m, 2.0 m, and 4.0 m), computed by the weather converter
/// from annual air temperature patterns.
///
/// For F-factor slab-on-grade floors, EnergyPlus uses the 0.5 m depth
/// temperatures as the default for `Site:GroundTemperature:FCfactorMethod`.
#[derive(Debug, Clone)]
pub struct EpwGroundTemps {
    /// Depth below surface [m]
    pub depth: f64,
    /// Monthly temperatures [°C], January through December (12 values)
    pub monthly_temps: [f64; 12],
}

/// Complete weather data for a simulation.
#[derive(Debug)]
pub struct WeatherData {
    pub location: WeatherLocation,
    pub hours: Vec<WeatherHour>,
    /// Day of week for January 1 in the weather data.
    /// 1=Monday, 2=Tuesday, ..., 6=Saturday, 7=Sunday.
    /// Parsed from the EPW DATA PERIODS header line. Defaults to 1 (Monday).
    pub start_day_of_week: u32,
    /// The file contains 29 February. Those records are dropped, but dates after
    /// them keep their true day of week.
    pub leap_year: bool,
    /// Ground temperatures at various depths, parsed from EPW header.
    /// Typically contains 3 depth profiles (0.5 m, 2.0 m, 4.0 m).
    pub ground_temperatures: Vec<EpwGroundTemps>,
}

impl WeatherData {
    /// Annual mean dry-bulb and the largest difference between monthly mean
    /// dry-bulbs [°C], as E+ `CalcAnnualAndMonthlyDryBulbTemp`.
    pub fn dry_bulb_statistics(&self) -> (f64, f64) {
        let mut months = [(0.0, 0u32); 12];
        for h in &self.hours {
            if let Some(m) = months.get_mut(h.month.wrapping_sub(1) as usize) {
                m.0 += h.dry_bulb;
                m.1 += 1;
            }
        }
        let count: u32 = months.iter().map(|m| m.1).sum();
        if count == 0 {
            return (0.0, 0.0);
        }
        let annual = months.iter().map(|m| m.0).sum::<f64>() / count as f64;
        let means = months.iter().filter(|m| m.1 > 0).map(|m| m.0 / m.1 as f64);
        let (lo, hi) = means.fold((f64::MAX, f64::MIN), |(l, h), m| (l.min(m), h.max(m)));
        (annual, hi - lo)
    }

    /// Monthly temperatures of the shallowest ground profile in the weather
    /// file header (typically 0.5 m), or `None` if the file has none.
    pub fn shallowest_ground_temps(&self) -> Option<&EpwGroundTemps> {
        self.ground_temperatures.iter().min_by(|a, b| {
            a.depth
                .partial_cmp(&b.depth)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }
}

// ─── EPW Parser ──────────────────────────────────────────────────────────────

/// Parse an EPW weather file from a reader.
pub fn read_epw<R: Read>(reader: R) -> Result<WeatherData, WeatherError> {
    let buf = BufReader::new(reader);
    let mut lines = buf.lines();

    // Parse header (8 header lines)
    let location = parse_location_header(&mut lines)?;

    // The seven header lines after LOCATION (DESIGN CONDITIONS, TYPICAL/EXTREME
    // PERIODS, GROUND TEMPERATURES, HOLIDAYS/DAYLIGHT SAVINGS, COMMENTS 1,
    // COMMENTS 2, DATA PERIODS) are recognised by keyword rather than position,
    // so a reordered header still parses. Only GROUND TEMPERATURES and DATA
    // PERIODS carry values the engine uses.
    let mut start_day_of_week = 1u32; // Default: Monday
    let mut ground_temperatures: Vec<EpwGroundTemps> = Vec::new();
    for i in 0..7 {
        let line = match lines.next() {
            Some(line) => line.map_err(|e| WeatherError::IoError(e.to_string()))?,
            None => {
                return Err(WeatherError::InvalidFormat(format!(
                    "EPW header ends after {} lines; an EPW file has 8 header lines",
                    i + 1
                )))
            }
        };
        // A data record where a header line belongs would otherwise be consumed
        // as header and every later hour would shift by one.
        if line.trim_start().starts_with(|c: char| c.is_ascii_digit()) {
            return Err(WeatherError::InvalidFormat(format!(
                "line {}: expected an EPW header line but found a data record \
                 (an EPW file has 8 header lines)",
                i + 2
            )));
        }
        // GROUND TEMPERATURES
        // Format: GROUND TEMPERATURES,N_depths,depth1,soil_cond,soil_dens,soil_cp,
        //         Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec[,depth2,...]
        // Each depth profile has 16 fields: depth, conductivity, density, specific_heat,
        // then 12 monthly temperatures.
        if line.starts_with("GROUND TEMPERATURES") {
            let fields: Vec<&str> = line.split(',').collect();
            if fields.len() >= 2 {
                // A malformed count, depth or temperature must not become 0:
                // ground temperatures drive ground-contact surfaces all year.
                let ground_number = |raw: &str, name: &str| -> Result<f64, WeatherError> {
                    raw.trim().parse().map_err(|_| {
                        WeatherError::InvalidFormat(format!(
                            "GROUND TEMPERATURES header: invalid {name} '{}'",
                            raw.trim()
                        ))
                    })
                };
                let n_depths: usize = fields[1].trim().parse().map_err(|_| {
                    WeatherError::InvalidFormat(format!(
                        "GROUND TEMPERATURES header: invalid number of depths '{}'",
                        fields[1].trim()
                    ))
                })?;
                // Each depth has 16 fields after the header (depth + 3 soil props + 12 temps)
                let mut offset = 2; // Start after "GROUND TEMPERATURES,N"
                for _ in 0..n_depths {
                    if offset + 16 <= fields.len() {
                        let depth = ground_number(fields[offset], "depth")?;
                        // Soil conductivity, density and specific heat are
                        // often blank and are not used.
                        let temp_start = offset + 4; // 12 monthly temps
                        let mut monthly_temps = [0.0f64; 12];
                        for (m, t) in monthly_temps.iter_mut().enumerate() {
                            *t = ground_number(fields[temp_start + m], "monthly temperature")?;
                        }
                        ground_temperatures.push(EpwGroundTemps {
                            depth,
                            monthly_temps,
                        });
                        offset += 16;
                    } else {
                        break;
                    }
                }
            }
        }

        // Format: DATA PERIODS,N,timesteps,Name,StartDayOfWeek,StartDate,EndDate
        if line.starts_with("DATA PERIODS") {
            let fields: Vec<&str> = line.split(',').collect();
            if fields.len() >= 5 {
                start_day_of_week = match fields[4].trim().to_lowercase().as_str() {
                    "monday" => 1,
                    "tuesday" => 2,
                    "wednesday" => 3,
                    "thursday" => 4,
                    "friday" => 5,
                    "saturday" => 6,
                    "sunday" => 7,
                    _ => 1, // Default to Monday
                };
            }
        }
    }

    // Parse hourly data. A malformed record is an error, not skipped: skipping
    // it would shift every later hour onto the wrong date.
    let mut records = Vec::with_capacity(8760);
    for (idx, line_result) in lines.enumerate() {
        let line_no = idx + 9; // after the 8 header lines, 1-based
        let line = line_result.map_err(|e| WeatherError::IoError(e.to_string()))?;
        if line.trim().is_empty() {
            continue;
        }
        let hour = parse_data_line(&line).map_err(|e| at_line(line_no, e))?;
        records.push((line_no, hour));
    }
    let leap_year = records.iter().any(|(_, h)| h.month == 2 && h.day == 29);
    let hours = finish_hourly_records(records)?;

    Ok(WeatherData {
        location,
        hours,
        start_day_of_week,
        leap_year,
        ground_temperatures,
    })
}

/// Read an EPW file from a path.
pub fn read_epw_file(path: &Path) -> Result<WeatherData, WeatherError> {
    let file = std::fs::File::open(path)
        .map_err(|e| WeatherError::IoError(format!("{}: {}", path.display(), e)))?;
    read_epw(file)
}

fn parse_location_header(
    lines: &mut impl Iterator<Item = Result<String, std::io::Error>>,
) -> Result<WeatherLocation, WeatherError> {
    let line = lines
        .next()
        .ok_or(WeatherError::InvalidFormat(
            "Missing location header".into(),
        ))?
        .map_err(|e| WeatherError::IoError(e.to_string()))?;

    let fields: Vec<&str> = line.split(',').collect();
    if fields.len() < 10 {
        return Err(WeatherError::InvalidFormat(
            "Location header has too few fields".into(),
        ));
    }

    Ok(WeatherLocation {
        city: fields[1].to_string(),
        state_province: fields[2].to_string(),
        country: fields[3].to_string(),
        source: fields[4].to_string(),
        wmo: fields[5].to_string(),
        latitude: location_number(fields[6], "latitude")?,
        longitude: location_number(fields[7], "longitude")?,
        time_zone: location_number(fields[8], "time zone")?,
        elevation: location_number(fields[9], "elevation")?,
    })
}

fn parse_data_line(line: &str) -> Result<WeatherHour, WeatherError> {
    let fields: Vec<&str> = line.split(',').collect();
    // A standard EPW data record has 35 fields, but the trailing columns
    // (precipitation, albedo, optical depths, …) are optional and older or
    // artificial files often omit them (BLAST-derived files carry 32). This
    // parser only reads through opaque sky cover (index 23), so require just
    // that many; EnergyPlus is likewise tolerant of short records.
    if fields.len() < 24 {
        return Err(WeatherError::InvalidFormat(
            "Data line has too few fields".into(),
        ));
    }

    // Every field read here lies among the EPW fields EnergyPlus reads as one
    // numeric list (dry-bulb through ceiling height). A blank or malformed
    // value there is a fatal error in EnergyPlus (`InterpretWeatherDataLine`);
    // missing data is written as the numeric sentinels handled below, never
    // as blank text. Reading it as 0 would feed a plausible value to the run.
    let parse_f64 = |idx: usize, name: &str| -> Result<f64, WeatherError> {
        fields[idx].trim().parse().map_err(|_| {
            WeatherError::InvalidFormat(format!(
                "invalid {name} '{}' (field {})",
                fields[idx].trim(),
                idx + 1
            ))
        })
    };
    let parse_u32 = |idx: usize, name: &str| -> Result<u32, WeatherError> {
        fields[idx].trim().parse().map_err(|_| {
            WeatherError::InvalidFormat(format!("invalid {name} '{}'", fields[idx].trim()))
        })
    };

    // EPW missing-value sentinels (EnergyPlus AuxiliaryPrograms, "EPW CSV
    // Format"). A literal sentinel must NOT be fed to the simulation as data —
    // E+ WeatherManager substitutes derived/standard values. We do the same
    // statelessly (WX-1 / #67). `missing(value, sentinel)` treats values at or
    // beyond the sentinel as absent (sentinels sit far outside physical ranges).
    let missing = |v: f64, sentinel: f64| -> bool { v >= sentinel - 1.0e-6 };

    // Pressure: 999999 Pa sentinel → standard sea-level pressure.
    let mut pressure = parse_f64(9, "atmospheric pressure")?;
    if missing(pressure, 999_999.0) || pressure <= 0.0 {
        pressure = 101_325.0;
    }

    // Dry-bulb & dew-point: 99.9 °C sentinel. A missing dry-bulb is rare and
    // severe; fall back to the dew point (saturated) when available, else 0 °C.
    let mut dry_bulb = parse_f64(6, "dry-bulb temperature")?;
    let mut dew_point = parse_f64(7, "dew-point temperature")?;
    let db_missing = missing(dry_bulb, 99.9);
    let dp_missing = missing(dew_point, 99.9);
    if db_missing {
        dry_bulb = if dp_missing { 0.0 } else { dew_point };
    }
    if dp_missing {
        dew_point = dry_bulb; // saturated fallback (Tdp ≤ Tdb)
    }

    // Relative humidity: 999 % sentinel → derive from dry-bulb + dew point.
    let mut rel_humidity = parse_f64(8, "relative humidity")?;
    if missing(rel_humidity, 999.0) || rel_humidity <= 0.0 {
        // At the dew point the air is saturated, so its humidity ratio is the
        // actual ratio; recover RH at the dry-bulb from it.
        let w = psych::w_fn_tdb_rh_pb(dew_point, 1.0, pressure);
        let rh = psych::rh_fn_tdb_w_pb(dry_bulb, w, pressure);
        rel_humidity = (rh * 100.0).clamp(1.0, 100.0);
    }

    // Solar/IR: 9999 W/m² sentinel → 0 (treat as no measured flux).
    let parse_rad = |idx: usize, name: &str| -> Result<f64, WeatherError> {
        let v = parse_f64(idx, name)?;
        Ok(if missing(v, 9999.0) { 0.0 } else { v })
    };

    // Wind speed: 999 m/s sentinel → calm (0). Wind direction: 999° → north.
    let mut wind_speed = parse_f64(21, "wind speed")?;
    if missing(wind_speed, 999.0) {
        wind_speed = 0.0;
    }
    let mut wind_direction = parse_f64(20, "wind direction")?;
    if missing(wind_direction, 999.0) {
        wind_direction = 0.0;
    }

    // Opaque sky cover: 99 (tenths) sentinel → mid-range default.
    let mut opaque_sky_cover = parse_f64(23, "opaque sky cover")?;
    if missing(opaque_sky_cover, 99.0) {
        opaque_sky_cover = 5.0;
    }

    Ok(WeatherHour {
        year: parse_u32(0, "year")?,
        month: parse_u32(1, "month")?,
        day: parse_u32(2, "day")?,
        hour: parse_u32(3, "hour")?,
        // Field 4 = minute, Field 5 = data source flags
        dry_bulb,
        dew_point,
        rel_humidity,
        pressure,
        // Field 10 = extraterrestrial horiz rad
        // Field 11 = extraterrestrial direct normal rad
        horiz_ir_rad: parse_rad(12, "horizontal infrared radiation")?,
        global_horiz_rad: parse_rad(13, "global horizontal radiation")?,
        direct_normal_rad: parse_rad(14, "direct normal radiation")?,
        diffuse_horiz_rad: parse_rad(15, "diffuse horizontal radiation")?,
        // Fields 16-19 = illuminance data
        wind_direction,
        wind_speed,
        // Field 22 = total sky cover
        opaque_sky_cover,
        // Fields 24+ = visibility, ceiling, weather codes, etc.
    })
}

// ─── TMY3 CSV Parser ────────────────────────────────────────────────────────

/// Parse a TMY3 CSV weather file from a reader.
///
/// TMY3 CSV format (used by ASHRAE Standard 140):
///   Line 1: WMO,"City",State,TimeZone,Latitude,Longitude,Elevation
///   Line 2: Column headers with source/uncertainty triplets
///   Lines 3+: Data rows
///
/// Key columns (0-indexed, skipping source/uncertainty fields):
///   0: Date (MM/DD/YYYY)
///   1: Time (HH:MM)
///   4: GHI (W/m²)
///   7: DNI (W/m²)
///   10: DHI (W/m²)
///   25: TotCld (tenths)
///   28: OpqCld (tenths)
///   31: Dry-bulb (°C)
///   34: Dew-point (°C)
///   37: RHum (%)
///   40: Pressure (mbar)
///   43: Wdir (degrees)
///   46: Wspd (m/s)
pub fn read_tmy3<R: Read>(reader: R) -> Result<WeatherData, WeatherError> {
    let buf = BufReader::new(reader);
    let mut lines = buf.lines();

    // Line 1: Location header
    // Format: 725650,"DENVER INTL AP",CO,-7.0,39.833,-104.650,1650
    let loc_line = lines
        .next()
        .ok_or(WeatherError::InvalidFormat(
            "Missing TMY3 location header".into(),
        ))?
        .map_err(|e| WeatherError::IoError(e.to_string()))?;

    let location = parse_tmy3_location(&loc_line)?;

    // Line 2: Column headers (skip)
    lines.next();

    // Parse hourly data (malformed records are errors; see read_epw).
    let mut records = Vec::with_capacity(8760);
    for (idx, line_result) in lines.enumerate() {
        let line_no = idx + 3; // after the 2 header lines, 1-based
        let line = line_result.map_err(|e| WeatherError::IoError(e.to_string()))?;
        if line.trim().is_empty() {
            continue;
        }
        let hour = parse_tmy3_data_line(&line).map_err(|e| at_line(line_no, e))?;
        records.push((line_no, hour));
    }
    let leap_year = records.iter().any(|(_, h)| h.month == 2 && h.day == 29);
    let hours = finish_hourly_records(records)?;

    Ok(WeatherData {
        location,
        hours,
        start_day_of_week: 1, // TMY3 doesn't specify; default Monday
        leap_year,
        ground_temperatures: Vec::new(), // TMY3 doesn't include ground temps
    })
}

/// Read a TMY3 CSV file from a path.
pub fn read_tmy3_file(path: &Path) -> Result<WeatherData, WeatherError> {
    let file = std::fs::File::open(path)
        .map_err(|e| WeatherError::IoError(format!("{}: {}", path.display(), e)))?;
    read_tmy3(file)
}

fn parse_tmy3_location(line: &str) -> Result<WeatherLocation, WeatherError> {
    // Parse fields, handling quoted strings (city name may be quoted)
    let fields = parse_csv_fields(line);
    if fields.len() < 7 {
        return Err(WeatherError::InvalidFormat(
            "TMY3 location header has too few fields".into(),
        ));
    }

    let wmo = fields[0].clone();
    let city = fields[1].trim_matches('"').to_string();
    let state = fields[2].clone();
    let time_zone = location_number(&fields[3], "time zone")?;
    let latitude = location_number(&fields[4], "latitude")?;
    let longitude = location_number(&fields[5], "longitude")?;
    let elevation = location_number(&fields[6], "elevation")?;

    Ok(WeatherLocation {
        city,
        state_province: state,
        country: "USA".to_string(),
        source: "TMY3".to_string(),
        wmo,
        latitude,
        longitude,
        time_zone,
        elevation,
    })
}

/// Parse CSV fields, handling quoted strings.
fn parse_csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in line.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == ',' && !in_quotes {
            fields.push(current.trim().to_string());
            current = String::new();
        } else {
            current.push(ch);
        }
    }
    fields.push(current.trim().to_string());
    fields
}

fn parse_tmy3_data_line(line: &str) -> Result<WeatherHour, WeatherError> {
    let fields: Vec<&str> = line.split(',').collect();
    // TMY3 CSV has many columns with source/uncertainty triplets.
    // Minimum expected: ~60+ fields
    if fields.len() < 50 {
        return Err(WeatherError::InvalidFormat(
            "TMY3 data line has too few fields".into(),
        ));
    }

    // A blank or malformed value must not become 0 (a 0 °C dry-bulb or
    // 0 mbar pressure is plausible-looking and silently wrong).
    let parse_f64 = |idx: usize, name: &str| -> Result<f64, WeatherError> {
        fields[idx].trim().parse().map_err(|_| {
            WeatherError::InvalidFormat(format!(
                "invalid {name} '{}' (column {})",
                fields[idx].trim(),
                idx + 1
            ))
        })
    };

    // Parse date: MM/DD/YYYY
    let date_str = fields[0].trim();
    let bad_date = || WeatherError::InvalidFormat(format!("invalid date '{date_str}'"));
    let date_parts: Vec<&str> = date_str.split('/').collect();
    if date_parts.len() != 3 {
        return Err(bad_date());
    }
    let month: u32 = date_parts[0].parse().map_err(|_| bad_date())?;
    let day: u32 = date_parts[1].parse().map_err(|_| bad_date())?;
    let year: u32 = date_parts[2].parse().map_err(|_| bad_date())?;

    if !(1..=12).contains(&month) {
        return Err(bad_date());
    }

    // Parse time: HH:MM — TMY3 uses 01:00-24:00 convention
    let time_str = fields[1].trim();
    let hour: u32 = time_str
        .split(':')
        .next()
        .and_then(|h| h.parse().ok())
        .ok_or_else(|| WeatherError::InvalidFormat(format!("invalid time '{time_str}'")))?;
    // Some exports write the hour ending at midnight as 00:00 of the next day
    // rather than 24:00 of the same day; normalise to the 01–24 convention.
    let (month, day, year, hour) = if hour == 0 {
        let (m, d, y) = previous_day(month, day, year);
        (m, d, y, 24)
    } else {
        (month, day, year, hour)
    };

    // TMY3 CSV column indices (0-indexed):
    // Each "real" field is followed by source flag and uncertainty, so:
    //   Col 0: Date
    //   Col 1: Time
    //   Col 2: ETR
    //   Col 3: ETRN
    //   Col 4: GHI        Col 5: GHI source    Col 6: GHI uncert
    //   Col 7: DNI        Col 8: DNI source    Col 9: DNI uncert
    //   Col 10: DHI       Col 11: DHI source   Col 12: DHI uncert
    //   Col 13-24: illuminance (skip)
    //   Col 25: TotCld    Col 26: TotCld src   Col 27: TotCld uncert
    //   Col 28: OpqCld    Col 29: OpqCld src   Col 30: OpqCld uncert
    //   Col 31: Dry-bulb  Col 32: src          Col 33: uncert
    //   Col 34: Dew-point  Col 35: src         Col 36: uncert
    //   Col 37: RHum      Col 38: src          Col 39: uncert
    //   Col 40: Pressure  Col 41: src          Col 42: uncert
    //   Col 43: Wdir      Col 44: src          Col 45: uncert
    //   Col 46: Wspd      Col 47: src          Col 48: uncert

    let ghi = parse_f64(4, "GHI")?;
    let dni = parse_f64(7, "DNI")?;
    let dhi = parse_f64(10, "DHI")?;
    let opaque_sky_cover = parse_f64(28, "opaque sky cover")?;
    let dry_bulb = parse_f64(31, "dry-bulb temperature")?;
    let dew_point = parse_f64(34, "dew-point temperature")?;
    let rel_humidity = parse_f64(37, "relative humidity")?;
    // TMY3 pressure is in mbar; convert to Pa (1 mbar = 100 Pa)
    let pressure_mbar = parse_f64(40, "pressure")?;
    let pressure = pressure_mbar * 100.0;
    let wind_direction = parse_f64(43, "wind direction")?;
    let wind_speed = parse_f64(46, "wind speed")?;

    // TMY3 doesn't include horizontal IR radiation directly; it stays 0 and the
    // heat balance derives sky radiation from the Clark & Allen sky model.
    let horiz_ir_rad = 0.0;

    Ok(WeatherHour {
        year,
        month,
        day,
        hour,
        dry_bulb,
        dew_point,
        rel_humidity,
        pressure,
        global_horiz_rad: ghi,
        direct_normal_rad: dni,
        diffuse_horiz_rad: dhi,
        wind_speed,
        wind_direction,
        horiz_ir_rad,
        opaque_sky_cover,
    })
}

// ─── Record validation ──────────────────────────────────────────────────────

/// Days per month in the simulation calendar, which has no leap day.
const DAYS_IN_MONTH: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

/// Parse a numeric LOCATION field. A bad latitude, longitude or time zone must
/// not quietly become 0 (the equator, Greenwich, UTC).
fn location_number(raw: &str, name: &str) -> Result<f64, WeatherError> {
    raw.trim().parse().map_err(|_| {
        WeatherError::InvalidFormat(format!("location header: invalid {name} '{}'", raw.trim()))
    })
}

/// Prefix a record parse error with the file line it came from.
fn at_line(line_no: usize, err: WeatherError) -> WeatherError {
    match err {
        WeatherError::InvalidFormat(msg) => {
            WeatherError::InvalidFormat(format!("line {line_no}: {msg}"))
        }
        other => other,
    }
}

/// The calendar day before (month, day) in `year`, honouring leap years so a
/// leap year's "03/01 00:00" maps to 29 February (which is then dropped).
fn previous_day(month: u32, day: u32, year: u32) -> (u32, u32, u32) {
    if day > 1 {
        return (month, day - 1, year);
    }
    if month == 1 {
        return (12, 31, year.saturating_sub(1));
    }
    let prev = month - 1;
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let days = if prev == 2 && leap {
        29
    } else {
        DAYS_IN_MONTH[(prev - 1) as usize]
    };
    (prev, days, year)
}

/// The hour that follows (month, day, hour) in the no-leap-day calendar.
fn next_hour(month: u32, day: u32, hour: u32) -> (u32, u32, u32) {
    if hour < 24 {
        (month, day, hour + 1)
    } else if day < DAYS_IN_MONTH[(month - 1) as usize] {
        (month, day + 1, 1)
    } else {
        (month % 12 + 1, 1, 1)
    }
}

/// Drop 29 February and require consecutive hourly records.
///
/// The engine treats record N as hour N of a non-leap year, so a leap day, a
/// gap, a duplicate or sub-hourly data would shift every later hour onto the
/// wrong date. Leap days are dropped (as EnergyPlus does for a run period
/// without one); anything else is an error naming the offending line.
fn finish_hourly_records(
    records: Vec<(usize, WeatherHour)>,
) -> Result<Vec<WeatherHour>, WeatherError> {
    let total = records.len();
    let records: Vec<(usize, WeatherHour)> = records
        .into_iter()
        .filter(|(_, h)| !(h.month == 2 && h.day == 29))
        .collect();
    let dropped = total - records.len();
    if dropped > 0 {
        log::warn!(
            "Weather file contains 29 February: its {dropped} hourly records were dropped \
             because the simulation calendar has no leap day"
        );
    }
    if records.is_empty() {
        return Err(WeatherError::NoData);
    }

    for (line_no, h) in &records {
        let valid = (1..=12).contains(&h.month)
            && h.day >= 1
            && h.day <= DAYS_IN_MONTH[(h.month - 1) as usize]
            && (1..=24).contains(&h.hour);
        if !valid {
            return Err(WeatherError::InvalidFormat(format!(
                "line {line_no}: invalid date {:02}/{:02} hour {}",
                h.month, h.day, h.hour
            )));
        }
    }
    for pair in records.windows(2) {
        let (_, prev) = &pair[0];
        let (line_no, cur) = &pair[1];
        let expected = next_hour(prev.month, prev.day, prev.hour);
        if (cur.month, cur.day, cur.hour) != expected {
            return Err(WeatherError::InvalidFormat(format!(
                "line {line_no}: expected {:02}/{:02} hour {} after {:02}/{:02} hour {}, \
                 found {:02}/{:02} hour {} (records must be consecutive hours; \
                 sub-hourly weather data is not supported)",
                expected.0,
                expected.1,
                expected.2,
                prev.month,
                prev.day,
                prev.hour,
                cur.month,
                cur.day,
                cur.hour
            )));
        }
    }
    Ok(records.into_iter().map(|(_, h)| h).collect())
}

// ─── Auto-Detect Weather File Format ────────────────────────────────────────

/// Read a weather file, auto-detecting format from the file extension.
///
/// Supported formats:
///   - `.epw` — EnergyPlus Weather format
///   - `.csv` — TMY3 CSV format (ASHRAE Standard 140)
///
/// Returns `WeatherError` if the format is not recognized or parsing fails.
pub fn read_weather_file(path: &Path) -> Result<WeatherData, WeatherError> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("epw") => read_epw_file(path),
        Some("csv") | Some("CSV") => read_tmy3_file(path),
        Some(ext) => Err(WeatherError::InvalidFormat(format!(
            "Unsupported weather file extension '.{}'; expected .epw or .csv",
            ext
        ))),
        None => Err(WeatherError::InvalidFormat(
            "Weather file has no extension; expected .epw or .csv".into(),
        )),
    }
}

// ─── Multi-Weather File Support ──────────────────────────────────────────────

/// Load multiple weather files for multi-year simulation.
pub fn read_multiple_epw_files(paths: &[&Path]) -> Result<Vec<WeatherData>, WeatherError> {
    paths.iter().map(|p| read_epw_file(p)).collect()
}

#[derive(Debug, thiserror::Error)]
pub enum WeatherError {
    #[error("IO error: {0}")]
    IoError(String),
    #[error("Invalid EPW format: {0}")]
    InvalidFormat(String),
    #[error("No weather data found in file")]
    NoData,
}

#[cfg(test)]
mod tests {
    fn hour(t: f64, solar: f64) -> WeatherHour {
        WeatherHour {
            year: 2024,
            month: 1,
            day: 1,
            hour: 1,
            dry_bulb: t,
            dew_point: t - 5.0,
            rel_humidity: 50.0,
            pressure: 101_325.0,
            global_horiz_rad: solar,
            direct_normal_rad: solar,
            diffuse_horiz_rad: solar,
            wind_speed: 3.0,
            wind_direction: 90.0,
            horiz_ir_rad: 300.0,
            opaque_sky_cover: 5.0,
        }
    }

    #[test]
    fn humidity_ratio_comes_from_dew_point() {
        // ASHRAE 140 AE103 conditions: 15.5 °C dry-bulb, -3.0 °C dew point,
        // stored with a whole-percent RH of 28 %.
        let mut h = hour(15.5, 0.0);
        h.dew_point = -3.0;
        h.rel_humidity = 28.0;
        let w = h.humidity_ratio();
        assert!((w - psych::w_fn_tdp_pb(-3.0, 101_325.0)).abs() < 1e-12);
        let w_rh = psych::w_fn_tdb_rh_pb(15.5, 0.28, 101_325.0);
        assert!((w - w_rh).abs() > 1e-5, "RH rounding should be visible");
        assert!((h.to_air_state().w - w).abs() < 1e-15);
        // A dew point above the dry-bulb is read as saturated air.
        h.dew_point = 17.0;
        assert!((h.humidity_ratio() - psych::w_fn_tdp_pb(15.5, 101_325.0)).abs() < 1e-12);
        // An unusable dew point falls back to relative humidity.
        h.dew_point = f64::NAN;
        assert!((h.humidity_ratio() - w_rh).abs() < 1e-12);
    }

    #[test]
    fn solar_weights_match_eplus_and_sum_to_one() {
        // Four steps: 0.75, 1, 0.75, 0.5 of the current hour.
        let w4: Vec<_> = (1..=4).map(|k| solar_hour_weights(k, 4)).collect();
        assert_eq!(
            w4,
            [
                (0.25, 0.75, 0.0),
                (0.0, 1.0, 0.0),
                (0.0, 0.75, 0.25),
                (0.0, 0.5, 0.5)
            ]
        );
        // Three steps, E+'s fixed table.
        assert!((solar_hour_weights(1, 3).0 - 1.0 / 6.0).abs() < 1e-12);
        assert!((solar_hour_weights(2, 3).2 - 1.0 / 6.0).abs() < 1e-12);
        assert_eq!(solar_hour_weights(3, 3), (0.0, 0.5, 0.5));
        // Five steps: tweight1 = 0.9 on the two middle steps.
        let now5: Vec<_> = (1..=5).map(|k| solar_hour_weights(k, 5).1).collect();
        for (a, b) in now5.iter().zip([0.7, 0.9, 0.9, 0.7, 0.5]) {
            assert!((a - b).abs() < 1e-12, "{now5:?}");
        }
        assert_eq!(solar_hour_weights(1, 1), (0.0, 1.0, 0.0));
        for n in 1..=60 {
            for k in 1..=n {
                let (p, c, x) = solar_hour_weights(k, n);
                assert!((p + c + x - 1.0).abs() < 1e-12, "{n} {k}");
                assert!(p >= 0.0 && c > 0.0 && x >= 0.0);
            }
        }
    }

    #[test]
    fn solar_interpolation_keeps_the_hourly_total() {
        // Over a run of hours, the steps add back each record's hourly energy.
        let records = [0.0, 100.0, 400.0, 500.0, 300.0, 0.0];
        for n in [1u32, 2, 3, 4, 5, 6, 10, 12, 60] {
            let mut total = 0.0;
            for h in 0..records.len() {
                let at = |i: usize| hour(10.0, records[i % records.len()]);
                let prev = at(h + records.len() - 1);
                let next = at(h + 1);
                for k in 1..=n {
                    total += at(h).at_timestep(&prev, &next, k, n).direct_normal_rad / n as f64;
                }
            }
            let expected: f64 = records.iter().sum();
            assert!((total - expected).abs() < 1e-9, "N={n}: {total}");
        }
    }

    #[test]
    fn state_values_reach_the_record_at_the_end_of_the_hour() {
        let (prev, now) = (hour(10.0, 0.0), hour(14.0, 0.0));
        let half = now.at_timestep(&prev, &now, 2, 4);
        assert_eq!(half.dry_bulb, 12.0);
        assert_eq!(now.at_timestep(&prev, &now, 4, 4).dry_bulb, 14.0);
        assert_eq!(now.at_timestep(&prev, &now, 1, 1).dry_bulb, 14.0);
    }

    #[test]
    fn wind_direction_goes_the_short_way_round() {
        assert_eq!(interpolate_wind_direction(350.0, 10.0, 0.5), 0.0);
        assert_eq!(interpolate_wind_direction(10.0, 350.0, 0.25), 5.0);
        assert_eq!(interpolate_wind_direction(90.0, 180.0, 0.5), 135.0);
        assert_eq!(interpolate_wind_direction(350.0, 10.0, 1.0), 10.0);
    }

    #[test]
    fn missing_infrared_stays_missing() {
        let (prev, mut now) = (hour(10.0, 0.0), hour(14.0, 0.0));
        now.horiz_ir_rad = 0.0;
        assert_eq!(now.at_timestep(&prev, &now, 1, 4).horiz_ir_rad, 0.0);
    }

    use super::*;

    #[test]
    fn test_parse_epw_ground_temperatures() {
        let epw_content = "LOCATION,Denver,CO,USA,TMY3,725650,39.74,-104.98,-7.0,1614.0\n\
            DESIGN CONDITIONS,0\n\
            TYPICAL/EXTREME PERIODS,0\n\
            GROUND TEMPERATURES,2,2,,,,1,2,3,4,5,6,7,8,9,10,11,12,.5,,,,-1,0,3,8,13,18,21,20,16,11,5,1\n\
            HOLIDAYS/DAYLIGHT SAVINGS,No,0,0,0\n\
            COMMENTS 1,test\n\
            COMMENTS 2,test\n\
            DATA PERIODS,1,1,Data,Sunday,1/1,12/31\n\
            1984,1,1,1,60,A7A7A7A7*0?9?9?9?9?9?9?9*0?9?9?9?9?9?9*,-5.0,-11.0,63,83200,0,0,280,0,0,0,0,0,0,0,320,4.1,10,9,16.1,77777,9,999999999,0,0.039,0,88,0.000,0.0,0\n";

        let data = read_epw(epw_content.as_bytes()).unwrap();
        assert_eq!(data.ground_temperatures.len(), 2);
        let shallow = data.shallowest_ground_temps().expect("ground temps");
        assert!((shallow.depth - 0.5).abs() < 1e-9);
        assert!((shallow.monthly_temps[0] - (-1.0)).abs() < 1e-9);
        assert!((shallow.monthly_temps[6] - 21.0).abs() < 1e-9);
    }

    #[test]
    fn test_parse_epw_location() {
        let epw_content = "LOCATION,Denver,CO,USA,TMY3,725650,39.74,-104.98,-7.0,1614.0\n\
            DESIGN CONDITIONS,0\n\
            TYPICAL/EXTREME PERIODS,0\n\
            GROUND TEMPERATURES,0\n\
            HOLIDAYS/DAYLIGHT SAVINGS,No,0,0,0\n\
            COMMENTS 1,test\n\
            COMMENTS 2,test\n\
            DATA PERIODS,1,1,Data,Sunday,1/1,12/31\n\
            1984,1,1,1,60,A7A7A7A7*0?9?9?9?9?9?9?9*0?9?9?9?9?9?9*,-5.0,-11.0,63,83200,0,0,280,0,0,0,0,0,0,0,320,4.1,10,9,16.1,77777,9,999999999,0,0.039,0,88,0.000,0.0,0\n";

        let data = read_epw(epw_content.as_bytes()).unwrap();
        assert_eq!(data.location.city, "Denver");
        assert_eq!(data.location.state_province, "CO");
        assert!((data.location.latitude - 39.74).abs() < 0.01);
        assert!((data.location.elevation - 1614.0).abs() < 1.0);
        assert_eq!(data.hours.len(), 1);
        assert!((data.hours[0].dry_bulb - (-5.0)).abs() < 0.01);
    }

    #[test]
    fn test_epw_missing_value_sentinels_substituted() {
        // EPW missing-value sentinels must be replaced, not fed as data (#67).
        // Tdb=99.9, RH=999, pressure=999999, GHI/DNI/DHI=9999, wind=999,
        // opaque=99 are all missing; Tdp=10.0 is valid.
        let header = "LOCATION,Denver,CO,USA,TMY3,725650,39.74,-104.98,-7.0,1614.0\n\
            DESIGN CONDITIONS,0\n\
            TYPICAL/EXTREME PERIODS,0\n\
            GROUND TEMPERATURES,0\n\
            HOLIDAYS/DAYLIGHT SAVINGS,No,0,0,0\n\
            COMMENTS 1,test\n\
            COMMENTS 2,test\n\
            DATA PERIODS,1,1,Data,Sunday,1/1,12/31\n";
        let data_line = "1984,1,1,1,60,flags,99.9,10.0,999,999999,0,0,9999,9999,9999,9999,\
            0,0,0,0,999,999,99,99,16.1,77777,9,999999999,0,0.039,0,88,0.000,0.0,0\n";
        let epw = format!("{header}{data_line}");

        let data = read_epw(epw.as_bytes()).unwrap();
        let h = &data.hours[0];

        // Pressure → standard.
        assert!(
            (h.pressure - 101_325.0).abs() < 1.0,
            "pressure={}",
            h.pressure
        );
        // Missing dry-bulb falls back to the valid dew point.
        assert!((h.dry_bulb - 10.0).abs() < 0.01, "dry_bulb={}", h.dry_bulb);
        // RH derived: Tdb == Tdp ⇒ saturated ⇒ ~100%.
        assert!(h.rel_humidity > 95.0, "rel_humidity={}", h.rel_humidity);
        assert!(h.rel_humidity <= 100.0);
        // Solar sentinels → 0.
        assert_eq!(h.global_horiz_rad, 0.0);
        assert_eq!(h.direct_normal_rad, 0.0);
        assert_eq!(h.diffuse_horiz_rad, 0.0);
        // Wind sentinel → calm.
        assert_eq!(h.wind_speed, 0.0);
        // Opaque sky cover sentinel → mid-range, not 99.
        assert!(h.opaque_sky_cover < 11.0);
    }

    #[test]
    fn test_epw_rh_derived_from_dewpoint_when_missing() {
        // Valid Tdb=20, Tdp=10, RH=999 missing → RH derived (~52%).
        let header = "LOCATION,Denver,CO,USA,TMY3,725650,39.74,-104.98,-7.0,1614.0\n\
            DESIGN CONDITIONS,0\n\
            TYPICAL/EXTREME PERIODS,0\n\
            GROUND TEMPERATURES,0\n\
            HOLIDAYS/DAYLIGHT SAVINGS,No,0,0,0\n\
            COMMENTS 1,test\n\
            COMMENTS 2,test\n\
            DATA PERIODS,1,1,Data,Sunday,1/1,12/31\n";
        let data_line = "1984,1,1,1,60,flags,20.0,10.0,999,101325,0,0,300,0,0,0,\
            0,0,0,0,180,3.0,5,5,16.1,77777,9,999999999,0,0.039,0,88,0.000,0.0,0\n";
        let epw = format!("{header}{data_line}");

        let h = &read_epw(epw.as_bytes()).unwrap().hours[0];
        assert!((h.dry_bulb - 20.0).abs() < 0.01);
        // Tdp 10 °C at 20 °C dry-bulb ≈ 52% RH.
        assert!(
            (45.0..60.0).contains(&h.rel_humidity),
            "rel_humidity={}",
            h.rel_humidity
        );
    }

    #[test]
    fn test_parse_tmy3_location() {
        let tmy3_content = "725650,\"DENVER INTL AP\",CO,-7.0,39.833,-104.650,1650\n\
            Date,Time,ETR,ETRN,GHI,src,unc,DNI,src,unc,DHI,src,unc,GHi,src,unc,DNi,src,unc,DHi,src,unc,Zen,src,unc,Tot,src,unc,Opq,src,unc,Tdb,src,unc,Tdp,src,unc,RH,src,unc,P,src,unc,Wd,src,unc,Ws,src,unc,Hv,src,unc,CH,src,unc\n\
            01/01/1995,01:00,0,0,0,1,0,0,1,0,0,1,0,0,1,0,0,1,0,0,1,0,0,1,0,2,E,9,2,E,9,-18.0,E,9,-19.7,E,9,85,A,7,837,E,9,0,E,9,0.0,E,9,-9900,?,0,20306,E,9\n";

        let data = read_tmy3(tmy3_content.as_bytes()).unwrap();
        assert_eq!(data.location.city, "DENVER INTL AP");
        assert_eq!(data.location.state_province, "CO");
        assert_eq!(data.location.wmo, "725650");
        assert!((data.location.latitude - 39.833).abs() < 0.01);
        assert!((data.location.longitude - (-104.650)).abs() < 0.01);
        assert!((data.location.time_zone - (-7.0)).abs() < 0.01);
        assert!((data.location.elevation - 1650.0).abs() < 1.0);

        assert_eq!(data.hours.len(), 1);
        let h = &data.hours[0];
        assert_eq!(h.month, 1);
        assert_eq!(h.day, 1);
        assert_eq!(h.hour, 1);
        assert!((h.dry_bulb - (-18.0)).abs() < 0.01);
        assert!((h.dew_point - (-19.7)).abs() < 0.01);
        assert!((h.rel_humidity - 85.0).abs() < 0.1);
        assert!((h.pressure - 83700.0).abs() < 100.0); // 837 mbar * 100
        assert!((h.wind_speed - 0.0).abs() < 0.01);
        assert!((h.opaque_sky_cover - 2.0).abs() < 0.1);
    }

    #[test]
    fn test_parse_tmy3_solar_data() {
        // Test that solar radiation fields are correctly parsed
        let tmy3_content = "725650,\"DENVER\",CO,-7.0,39.833,-104.650,1650\n\
            Date,Time,headers...\n\
            01/01/1995,10:00,433,1415,266,1,17,494,1,21,115,1,17,27534,1,17,43873,1,21,14050,1,17,2191,1,32,8,E,9,4,E,9,-2.2,E,9,-7.0,E,9,66,A,7,827,E,9,200,E,9,1.7,E,9,-9900,?,0,11251,E,9\n";

        let data = read_tmy3(tmy3_content.as_bytes()).unwrap();
        let h = &data.hours[0];
        assert_eq!(h.hour, 10);
        assert!(
            (h.global_horiz_rad - 266.0).abs() < 0.1,
            "GHI should be 266, got {}",
            h.global_horiz_rad
        );
        assert!(
            (h.direct_normal_rad - 494.0).abs() < 0.1,
            "DNI should be 494, got {}",
            h.direct_normal_rad
        );
        assert!(
            (h.diffuse_horiz_rad - 115.0).abs() < 0.1,
            "DHI should be 115, got {}",
            h.diffuse_horiz_rad
        );
        assert!((h.dry_bulb - (-2.2)).abs() < 0.01);
        assert!((h.wind_speed - 1.7).abs() < 0.01);
    }

    const EPW_HEADER: &str = "LOCATION,Denver,CO,USA,TMY3,725650,39.74,-104.98,-7.0,1614.0\n\
        DESIGN CONDITIONS,0\n\
        TYPICAL/EXTREME PERIODS,0\n\
        GROUND TEMPERATURES,0\n\
        HOLIDAYS/DAYLIGHT SAVINGS,No,0,0,0\n\
        COMMENTS 1,test\n\
        COMMENTS 2,test\n\
        DATA PERIODS,1,1,Data,Sunday,1/1,12/31\n";

    fn epw_record(month: u32, day: u32, hour: u32) -> String {
        format!(
            "1984,{month},{day},{hour},60,flags,-5.0,-11.0,63,83200,0,0,280,0,0,0,\
             0,0,0,0,320,4.1,10,9,16.1,77777,9,999999999,0,0.039,0,88,0.000,0.0,0\n"
        )
    }

    fn epw_with(header: &str, stamps: &[(u32, u32, u32)]) -> String {
        let mut s = header.to_string();
        for &(m, d, h) in stamps {
            s.push_str(&epw_record(m, d, h));
        }
        s
    }

    fn invalid_message(result: Result<WeatherData, WeatherError>) -> String {
        match result {
            Err(WeatherError::InvalidFormat(msg)) => msg,
            other => panic!("expected InvalidFormat, got {other:?}"),
        }
    }

    #[test]
    fn test_epw_consecutive_hours_across_day_and_month() {
        let epw = epw_with(EPW_HEADER, &[(1, 31, 23), (1, 31, 24), (2, 1, 1)]);
        assert_eq!(read_epw(epw.as_bytes()).unwrap().hours.len(), 3);
    }

    #[test]
    fn test_epw_gap_in_hours_is_an_error() {
        // Skipping 01/01 hour 2 would shift every later hour by one (#67).
        let epw = epw_with(EPW_HEADER, &[(1, 1, 1), (1, 1, 3)]);
        let msg = invalid_message(read_epw(epw.as_bytes()));
        assert!(msg.contains("line 10"), "{msg}");
        assert!(msg.contains("expected 01/01 hour 2"), "{msg}");
    }

    #[test]
    fn test_epw_duplicate_hour_is_an_error() {
        let epw = epw_with(EPW_HEADER, &[(1, 1, 1), (1, 1, 1)]);
        assert!(invalid_message(read_epw(epw.as_bytes())).contains("consecutive"));
    }

    #[test]
    fn test_epw_malformed_record_is_an_error_not_skipped() {
        let mut epw = epw_with(EPW_HEADER, &[(1, 1, 1)]);
        epw.push_str("1984,1,1,2,60,truncated\n");
        epw.push_str(&epw_record(1, 1, 3));
        let msg = invalid_message(read_epw(epw.as_bytes()));
        assert!(msg.contains("line 10"), "{msg}");
    }

    /// Replace field `idx` (0-based) of an EPW data record.
    fn epw_record_with_field(idx: usize, value: &str) -> String {
        let rec = epw_record(1, 1, 1);
        let mut fields: Vec<&str> = rec.trim_end().split(',').collect();
        fields[idx] = value;
        format!("{}\n", fields.join(","))
    }

    #[test]
    fn test_epw_malformed_numeric_field_is_an_error_not_zero() {
        // Every numeric field the engine reads, blank or non-numeric: an
        // error naming the line and field, never a silent 0 (#375).
        let consumed = [6, 7, 8, 9, 12, 13, 14, 15, 20, 21, 23];
        for idx in consumed {
            for bad in ["", "2O.5", "n/a"] {
                let epw = format!("{EPW_HEADER}{}", epw_record_with_field(idx, bad));
                let msg = invalid_message(read_epw(epw.as_bytes()));
                assert!(msg.contains("line 9"), "field {idx} '{bad}': {msg}");
                assert!(
                    msg.contains(&format!("field {}", idx + 1)),
                    "field {idx} '{bad}': {msg}"
                );
            }
        }
    }

    #[test]
    fn test_epw_unused_blank_fields_and_sentinels_still_parse() {
        // Illuminance (16-19) and total sky cover (22) are not read: blank is fine.
        let mut rec = epw_record(1, 1, 1);
        for idx in [16, 17, 18, 19, 22] {
            let mut f: Vec<String> = rec.trim_end().split(',').map(String::from).collect();
            f[idx] = String::new();
            rec = format!("{}\n", f.join(","));
        }
        let data = read_epw(format!("{EPW_HEADER}{rec}").as_bytes()).unwrap();
        assert!((data.hours[0].dry_bulb + 5.0).abs() < 1e-9);
        // A numeric sentinel is missing data, not malformed text.
        let epw = format!("{EPW_HEADER}{}", epw_record_with_field(6, "99.9"));
        let data = read_epw(epw.as_bytes()).unwrap();
        assert!(
            (data.hours[0].dry_bulb + 11.0).abs() < 1e-9,
            "dry-bulb from dew point"
        );
    }

    #[test]
    fn test_epw_malformed_ground_temperature_is_an_error() {
        let base = "GROUND TEMPERATURES,1,.5,,,,1,2,3,4,5,6,7,8,9,10,11,12";
        for bad in [
            "GROUND TEMPERATURES,1,.5,,,,1,2,3,4,5,,7,8,9,10,11,12",
            "GROUND TEMPERATURES,1,x,,,,1,2,3,4,5,6,7,8,9,10,11,12",
            "GROUND TEMPERATURES,one,.5,,,,1,2,3,4,5,6,7,8,9,10,11,12",
        ] {
            let header = EPW_HEADER.replace("GROUND TEMPERATURES,0", bad);
            let msg = invalid_message(read_epw(epw_with(&header, &[(1, 1, 1)]).as_bytes()));
            assert!(msg.contains("GROUND TEMPERATURES"), "{bad}: {msg}");
        }
        let header = EPW_HEADER.replace("GROUND TEMPERATURES,0", base);
        let data = read_epw(epw_with(&header, &[(1, 1, 1)]).as_bytes()).unwrap();
        assert_eq!(data.ground_temperatures[0].monthly_temps[5], 6.0);
    }

    #[test]
    fn test_tmy3_malformed_numeric_field_is_an_error_not_zero() {
        let row = "01/01/1995,10:00,433,1415,266,1,17,494,1,21,115,1,17,27534,1,17,43873,1,21,14050,1,17,2191,1,32,8,E,9,4,E,9,-2.2,E,9,-7.0,E,9,66,A,7,827,E,9,200,E,9,1.7,E,9,-9900,?,0,11251,E,9";
        let consumed = [4, 7, 10, 28, 31, 34, 37, 40, 43, 46];
        for idx in consumed {
            for bad in ["", "2O.5", "n/a"] {
                let mut f: Vec<&str> = row.split(',').collect();
                f[idx] = bad;
                let tmy3 = format!(
                    "725650,\"DENVER\",CO,-7.0,39.833,-104.650,1650\nDate,Time,headers...\n{}\n",
                    f.join(",")
                );
                let msg = invalid_message(read_tmy3(tmy3.as_bytes()));
                assert!(msg.contains("line 3"), "column {idx} '{bad}': {msg}");
                assert!(
                    msg.contains(&format!("column {}", idx + 1)),
                    "column {idx} '{bad}': {msg}"
                );
            }
        }
    }

    #[test]
    fn test_epw_leap_day_records_are_dropped() {
        let mut stamps = vec![(2, 28, 24)];
        stamps.extend((1..=24).map(|h| (2, 29, h)));
        stamps.push((3, 1, 1));
        let data = read_epw(epw_with(EPW_HEADER, &stamps).as_bytes()).unwrap();
        assert_eq!(data.hours.len(), 2);
        assert_eq!((data.hours[1].month, data.hours[1].day), (3, 1));
    }

    #[test]
    fn test_epw_invalid_latitude_is_an_error() {
        let header = EPW_HEADER.replace("39.74", "north");
        let epw = epw_with(&header, &[(1, 1, 1)]);
        assert!(invalid_message(read_epw(epw.as_bytes())).contains("latitude"));
    }

    #[test]
    fn test_epw_missing_header_line_is_an_error() {
        let header = EPW_HEADER.replace("COMMENTS 2,test\n", "");
        let epw = epw_with(&header, &[(1, 1, 1), (1, 1, 2)]);
        assert!(invalid_message(read_epw(epw.as_bytes())).contains("8 header lines"));
    }

    #[test]
    fn test_epw_header_lines_found_by_keyword() {
        // DATA PERIODS before GROUND TEMPERATURES: both still parsed.
        let header = "LOCATION,Denver,CO,USA,TMY3,725650,39.74,-104.98,-7.0,1614.0\n\
            DESIGN CONDITIONS,0\n\
            TYPICAL/EXTREME PERIODS,0\n\
            DATA PERIODS,1,1,Data,Wednesday,1/1,12/31\n\
            HOLIDAYS/DAYLIGHT SAVINGS,No,0,0,0\n\
            COMMENTS 1,test\n\
            COMMENTS 2,test\n\
            GROUND TEMPERATURES,1,.5,,,,1,2,3,4,5,6,7,8,9,10,11,12\n";
        let data = read_epw(epw_with(header, &[(1, 1, 1)]).as_bytes()).unwrap();
        assert_eq!(data.start_day_of_week, 3);
        assert_eq!(data.ground_temperatures.len(), 1);
        assert_eq!(data.ground_temperatures[0].monthly_temps[11], 12.0);
    }

    #[test]
    fn test_tmy3_invalid_date_is_an_error() {
        let tmy3 = "725650,\"DENVER\",CO,-7.0,39.833,-104.650,1650\n\
            Date,Time,headers...\n\
            13/40/1995,10:00,433,1415,266,1,17,494,1,21,115,1,17,27534,1,17,43873,1,21,14050,1,17,2191,1,32,8,E,9,4,E,9,-2.2,E,9,-7.0,E,9,66,A,7,827,E,9,200,E,9,1.7,E,9,-9900,?,0,11251,E,9\n";
        let msg = invalid_message(read_tmy3(tmy3.as_bytes()));
        assert!(msg.contains("line 3"), "{msg}");
    }

    #[test]
    fn test_tmy3_midnight_as_next_day_zero_hour() {
        // "01/02 00:00" is the hour ending at midnight on 01/01 → 01/01 hour 24,
        // and a leap year's "03/01 00:00" is 29 February (then dropped).
        let row = |date: &str, time: &str| {
            format!(
                "{date},{time},0,0,0,1,0,0,1,0,0,1,0,0,1,0,0,1,0,0,1,0,0,1,0,2,E,9,2,E,9,\
                 -18.0,E,9,-19.7,E,9,85,A,7,837,E,9,0,E,9,0.0,E,9,-9900,?,0,20306,E,9\n"
            )
        };
        let head = "725650,\"DENVER\",CO,-7.0,39.833,-104.650,1650\nDate,Time,headers\n";
        let tmy3 = format!(
            "{head}{}{}{}",
            row("01/01/1995", "23:00"),
            row("01/02/1995", "00:00"),
            row("01/02/1995", "01:00")
        );
        let data = read_tmy3(tmy3.as_bytes()).unwrap();
        let stamps: Vec<_> = data
            .hours
            .iter()
            .map(|h| (h.month, h.day, h.hour))
            .collect();
        assert_eq!(stamps, vec![(1, 1, 23), (1, 1, 24), (1, 2, 1)]);

        assert_eq!(previous_day(3, 1, 1996), (2, 29, 1996));
        assert_eq!(previous_day(3, 1, 1995), (2, 28, 1995));
        assert_eq!(previous_day(1, 1, 1996), (12, 31, 1995));
    }

    #[test]
    fn test_csv_fields_with_quotes() {
        let line = r#"725650,"DENVER INTL AP",CO,-7.0,39.833"#;
        let fields = parse_csv_fields(line);
        assert_eq!(fields[0], "725650");
        assert_eq!(fields[1], "DENVER INTL AP");
        assert_eq!(fields[2], "CO");
    }
}
