//! Uncertainty and sensitivity analysis.
//!
//! Any number in a model can be marked uncertain where it is written:
//!
//! ```yaml
//! efficiency: !uncertain { value: 0.85, min: 0.80, max: 0.92 }
//! ```
//!
//! `value` is the base assumption. A plain run strips the tag and uses `value`,
//! so the base model is the same with or without the tags. `openbse
//! uncertainty` runs one of three designs over the tagged inputs:
//!
//! - **one-at-a-time** (`oat`, 2n+1 runs): the base run, then each input at its
//!   min and at its max with the others at base; ranks inputs by swing.
//! - **full factorial** (`factorial`, 3ⁿ runs): every combination of
//!   min / base / max; ranks inputs by main effect.
//! - **Latin hypercube** (`lhs`, N runs or until cancelled; McKay, Beckman &
//!   Conover 1979): each input's range is cut into N equal-probability bins,
//!   each bin is sampled once, and inputs are paired by random permutation;
//!   ranks inputs by Spearman rank correlation.
//!
//! Results stream to a CSV row by row, and the summary is rewritten after every
//! run, so a cancelled or killed analysis keeps every finished run.

use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The YAML tag that marks an uncertain number (written `!uncertain`).
pub const TAG: &str = "uncertain";

/// Top-level sections whose numbers are run settings, not model inputs.
const SETTINGS_SECTIONS: [&str; 2] = ["parametrics", "uncertainty"];

/// Seed used when the model and the command line give none.
pub const DEFAULT_SEED: u64 = 1;
/// Runs per Latin hypercube block when sampling until cancelled.
pub const DEFAULT_BLOCK_SIZE: usize = 20;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UncertaintyError(pub String);

fn err<T>(msg: impl Into<String>) -> Result<T, UncertaintyError> {
    Err(UncertaintyError(msg.into()))
}

// ─── Settings ────────────────────────────────────────────────────────────────

/// The optional `uncertainty:` section: run settings only. Command-line flags
/// override each of them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UncertaintySettings {
    /// Run design: `oat` (default), `factorial` or `lhs`.
    #[serde(default)]
    pub mode: Mode,
    /// Latin hypercube sample count, or `unlimited` to run until cancelled.
    /// Default: 10 per uncertain input, at least 20.
    #[serde(default)]
    pub samples: Option<Samples>,
    /// Random seed for `lhs`. Default 1. The same seed gives the same runs.
    #[serde(default)]
    pub seed: Option<u64>,
    /// If set, a full-factorial design with more runs than this is refused.
    /// No limit by default.
    #[serde(default)]
    pub max_runs: Option<usize>,
    /// Runs per Latin hypercube block when `samples: unlimited`. Default 20.
    #[serde(default)]
    pub block_size: Option<usize>,
    /// Also write each run's hourly results CSV. Default false.
    #[serde(default)]
    pub hourly_csv: bool,
}

/// Run design.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// One-at-a-time screening: 2n+1 runs.
    #[default]
    Oat,
    /// Full factorial over min / base / max: 3ⁿ runs.
    Factorial,
    /// Latin hypercube sampling.
    Lhs,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Oat => "oat",
            Mode::Factorial => "factorial",
            Mode::Lhs => "lhs",
        })
    }
}

impl std::str::FromStr for Mode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "oat" => Ok(Mode::Oat),
            "factorial" => Ok(Mode::Factorial),
            "lhs" => Ok(Mode::Lhs),
            _ => Err(format!(
                "unknown mode '{s}' (expected oat, factorial or lhs)"
            )),
        }
    }
}

/// Latin hypercube sample count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Samples {
    Count(usize),
    /// Run Latin hypercube blocks until cancelled.
    Unlimited,
}

impl std::str::FromStr for Samples {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "unlimited" {
            return Ok(Samples::Unlimited);
        }
        match s.parse::<usize>() {
            Ok(n) if n > 0 => Ok(Samples::Count(n)),
            _ => Err(format!(
                "samples must be a positive whole number or 'unlimited', not '{s}'"
            )),
        }
    }
}

impl Serialize for Samples {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Samples::Count(n) => s.serialize_u64(*n as u64),
            Samples::Unlimited => s.serialize_str("unlimited"),
        }
    }
}

impl<'de> Deserialize<'de> for Samples {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Count(u64),
            Word(String),
        }
        let parsed = match Raw::deserialize(d)? {
            Raw::Count(n) => format!("{n}").parse(),
            Raw::Word(w) => w.parse(),
        };
        parsed.map_err(serde::de::Error::custom)
    }
}

// ─── Uncertain inputs ────────────────────────────────────────────────────────

/// Sampling distribution between `min` and `max`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Distribution {
    #[default]
    Uniform,
    /// Triangular, peaking at the base value.
    Triangular,
}

impl fmt::Display for Distribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Distribution::Uniform => "uniform",
            Distribution::Triangular => "triangular",
        })
    }
}

/// One step of a path into the YAML tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSeg {
    Key(String),
    Index(usize),
}

fn path_text(path: &[PathSeg]) -> String {
    let mut s = String::new();
    for seg in path {
        match seg {
            PathSeg::Key(k) => {
                if !s.is_empty() {
                    s.push('.');
                }
                s.push_str(k);
            }
            PathSeg::Index(i) => s.push_str(&format!("[{i}]")),
        }
    }
    s
}

/// An input marked `!uncertain`.
#[derive(Debug, Clone, PartialEq)]
pub struct UncertainInput {
    /// Column name: the nearest named object and the field, e.g.
    /// `HHW Boiler.efficiency`, unless the tag gives `name:`.
    pub label: String,
    /// Where the number sits in the YAML tree.
    pub path: Vec<PathSeg>,
    pub base: f64,
    pub min: f64,
    pub max: f64,
    pub distribution: Distribution,
    /// `integer: true` in the tag: samples are rounded to whole numbers, for
    /// fields that only take whole numbers.
    pub integer: bool,
}

impl UncertainInput {
    pub fn path_text(&self) -> String {
        path_text(&self.path)
    }

    /// The value at cumulative probability `u` in [0, 1).
    fn quantile(&self, u: f64) -> f64 {
        let (a, b, c) = (self.min, self.max, self.base);
        let v = match self.distribution {
            Distribution::Uniform => a + u * (b - a),
            Distribution::Triangular => {
                let fc = (c - a) / (b - a);
                if u < fc {
                    a + (u * (b - a) * (c - a)).sqrt()
                } else {
                    b - ((1.0 - u) * (b - a) * (b - c)).sqrt()
                }
            }
        };
        self.round(v)
    }

    fn round(&self, v: f64) -> f64 {
        if self.integer {
            v.round()
        } else {
            v
        }
    }
}

/// Whether `yaml` may hold an `!uncertain` tag (a cheap text check).
pub fn mentions_tag(yaml: &str) -> bool {
    yaml.contains("!uncertain")
}

/// Replace every `!uncertain { value, min, max }` in `root` with its `value`
/// and return the inputs found, in document order.
pub fn extract_uncertain(root: &mut Value) -> Result<Vec<UncertainInput>, UncertaintyError> {
    let mut out = Vec::new();
    let mut path = Vec::new();
    walk(root, &mut path, None, &mut out)?;
    let mut seen = std::collections::HashSet::new();
    for input in &out {
        if !seen.insert(input.label.as_str()) {
            return err(format!(
                "two uncertain inputs are both named '{}'; give one a `name:` inside its tag",
                input.label
            ));
        }
    }
    Ok(out)
}

/// The nearest ancestor mapping with a `name:`: its name and path depth.
type Anchor = Option<(String, usize)>;

fn walk(
    node: &mut Value,
    path: &mut Vec<PathSeg>,
    anchor: Anchor,
    out: &mut Vec<UncertainInput>,
) -> Result<(), UncertaintyError> {
    match node {
        Value::Tagged(tagged) if tagged.tag == TAG => {
            if let Some(PathSeg::Key(top)) = path.first() {
                if SETTINGS_SECTIONS.contains(&top.as_str()) {
                    return err(format!(
                        "`!uncertain` at {} is inside the `{top}:` settings; mark model inputs only",
                        path_text(path)
                    ));
                }
            }
            let input = parse_tag(&tagged.value, path, &anchor)?;
            // The base is the `value` node exactly as written, so the base tree
            // is the tree of the same file with plain numbers.
            let written = tagged.value.get("value").cloned();
            *node = written.unwrap_or_else(|| number_value(input.base, input.integer));
            out.push(input);
        }
        Value::Tagged(tagged) => walk(&mut tagged.value, path, anchor, out)?,
        Value::Mapping(map) => {
            let anchor = match map.get("name").and_then(Value::as_str) {
                Some(name) => Some((name.to_string(), path.len())),
                None => anchor,
            };
            for (k, v) in map.iter_mut() {
                let key = match k {
                    Value::String(s) => s.clone(),
                    other => serde_yaml::to_string(other)
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                };
                path.push(PathSeg::Key(key));
                walk(v, path, anchor.clone(), out)?;
                path.pop();
            }
        }
        Value::Sequence(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                path.push(PathSeg::Index(i));
                walk(v, path, anchor.clone(), out)?;
                path.pop();
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_tag(
    spec: &Value,
    path: &[PathSeg],
    anchor: &Anchor,
) -> Result<UncertainInput, UncertaintyError> {
    let at = path_text(path);
    let Value::Mapping(map) = spec else {
        return err(format!(
            "`!uncertain` at {at} must be a map: {{ value: …, min: …, max: … }}"
        ));
    };
    let mut base = None;
    let mut min = None;
    let mut max = None;
    let mut distribution = Distribution::Uniform;
    let mut name = None;
    let mut integer = false;
    for (k, v) in map {
        let key = k.as_str().unwrap_or_default();
        let number = |slot: &mut Option<f64>| match v {
            Value::Number(n) => {
                *slot = n.as_f64();
                Ok(())
            }
            _ => err(format!("`!uncertain` at {at}: `{key}` must be a number")),
        };
        match key {
            "value" => number(&mut base)?,
            "min" => number(&mut min)?,
            "max" => number(&mut max)?,
            "integer" => match v {
                Value::Bool(b) => integer = *b,
                _ => {
                    return err(format!(
                        "`!uncertain` at {at}: `integer` must be true or false"
                    ))
                }
            },
            "distribution" => {
                distribution = serde_yaml::from_value(v.clone()).map_err(|_| {
                    UncertaintyError(format!(
                        "`!uncertain` at {at}: distribution must be uniform or triangular"
                    ))
                })?
            }
            "name" => match v.as_str() {
                Some(s) if !s.trim().is_empty() => name = Some(s.to_string()),
                _ => return err(format!("`!uncertain` at {at}: `name` must be text")),
            },
            other => {
                return err(format!(
                    "`!uncertain` at {at}: unknown key `{other}` (expected value, min, max, \
                     distribution, name, integer)"
                ))
            }
        }
    }
    let (Some(base), Some(min), Some(max)) = (base, min, max) else {
        return err(format!(
            "`!uncertain` at {at} needs all of `value`, `min` and `max`"
        ));
    };
    // Written so that a NaN anywhere fails the check.
    let ordered = min < max && (min..=max).contains(&base);
    if !ordered {
        return err(format!(
            "`!uncertain` at {at}: need min < max and min ≤ value ≤ max \
             (got value {base}, min {min}, max {max})"
        ));
    }
    let label = match (name, anchor) {
        (Some(n), _) => n,
        (None, Some((anchor_name, depth))) => {
            format!("{anchor_name}.{}", path_text(&path[*depth..]))
        }
        (None, None) => at,
    };
    Ok(UncertainInput {
        label,
        path: path.to_vec(),
        base,
        min,
        max,
        distribution,
        integer,
    })
}

/// A YAML number for `v`. A whole number is written as an integer, so integer
/// fields accept their min, base and max as well as float fields do.
fn number_value(v: f64, integer: bool) -> Value {
    let v = if integer { v.round() } else { v };
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        Value::Number((v as i64).into())
    } else {
        Value::Number(v.into())
    }
}

/// Set the number at `path` in `root`.
pub fn set_at_path(root: &mut Value, path: &[PathSeg], v: f64, integer: bool) -> bool {
    let mut node = root;
    for seg in path {
        while let Value::Tagged(t) = node {
            node = &mut t.value;
        }
        let next = match (seg, node) {
            (PathSeg::Key(k), Value::Mapping(m)) => m.get_mut(k.as_str()),
            (PathSeg::Index(i), Value::Sequence(s)) => s.get_mut(*i),
            _ => None,
        };
        match next {
            Some(n) => node = n,
            None => return false,
        }
    }
    *node = number_value(v, integer);
    true
}

/// A value strictly inside (`min`, `max`) that is not a whole number.
fn non_integer_probe(min: f64, max: f64) -> Option<f64> {
    let mid = 0.5 * (min + max);
    [mid, mid.floor() + 0.5, mid + 0.5 * (max - mid)]
        .into_iter()
        .find(|p| *p > min && *p < max && p.fract() != 0.0)
}

/// Refuse a fractional range on a field that takes whole numbers.
///
/// Each input without `integer: true` is set, alone, to a fractional value in
/// its range and the model is rebuilt; if the model accepts its base values but
/// not that one, the field takes whole numbers (a u32 count, say) and every
/// fractional sample would fail. Asking the model itself covers every field,
/// whatever its type or wherever it sits, with no list or schema to drift.
/// When the base model itself does not build there is nothing to compare with,
/// and the runs report that error.
pub fn check_integer_fields(
    base: &Value,
    inputs: &[UncertainInput],
) -> Result<(), UncertaintyError> {
    if crate::input::parse_model_value(base.clone()).is_err() {
        return Ok(());
    }
    for input in inputs.iter().filter(|i| !i.integer) {
        let Some(probe) = non_integer_probe(input.min, input.max) else {
            continue;
        };
        let mut tree = base.clone();
        if !set_at_path(&mut tree, &input.path, probe, false) {
            return err(format!("cannot find {} in the model", input.path_text()));
        }
        if let Err(e) = crate::input::parse_model_value(tree) {
            let at = input.path_text();
            let named = if input.label == at {
                String::new()
            } else {
                format!(" ({})", input.label)
            };
            return err(format!(
                "`!uncertain` at {at}{named}: the field takes whole numbers, so fractional \
                 samples would fail; add `integer: true` to the tag to round them \
                 (the model refused {probe}: {e})"
            ));
        }
    }
    Ok(())
}

// ─── Run designs ─────────────────────────────────────────────────────────────

/// Level of an input in a one-at-a-time or factorial run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Base,
    Min,
    Max,
}

/// What a run is.
#[derive(Debug, Clone, PartialEq)]
pub enum RunCase {
    Base,
    /// One input at its min or max, the rest at base.
    Oat {
        input: usize,
        level: Level,
    },
    /// One corner of the min / base / max grid.
    Factorial {
        levels: Vec<Level>,
    },
    /// A Latin hypercube sample, from block `block` (1-based).
    Sample {
        block: usize,
    },
}

/// One run of a design.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedRun {
    /// 0 is always the base run.
    pub index: usize,
    pub case: RunCase,
    /// One value per uncertain input.
    pub values: Vec<f64>,
}

impl PlannedRun {
    /// Run name for file names and the results table: `run_0000` is the base.
    pub fn name(&self) -> String {
        format!("run_{:04}", self.index)
    }

    pub fn describe(&self, inputs: &[UncertainInput]) -> String {
        match &self.case {
            RunCase::Base => "base".to_string(),
            RunCase::Oat { input, level } => {
                let l = if *level == Level::Min { "min" } else { "max" };
                format!("{} at {l}", inputs[*input].label)
            }
            RunCase::Factorial { .. } => "factorial".to_string(),
            RunCase::Sample { block } => format!("lhs block {block}"),
        }
    }
}

/// A resolved analysis plan: inputs, mode and the settings that fix its runs.
#[derive(Debug, Clone)]
pub struct Design {
    pub inputs: Vec<UncertainInput>,
    pub mode: Mode,
    pub seed: u64,
    pub samples: Samples,
    pub block_size: usize,
    pub hourly_csv: bool,
}

impl Design {
    /// Resolve the settings against the inputs. Refuses a full factorial above
    /// `max_runs` when one is set.
    pub fn new(
        inputs: Vec<UncertainInput>,
        settings: &UncertaintySettings,
    ) -> Result<Self, UncertaintyError> {
        if inputs.is_empty() {
            return err("the model has no uncertain inputs; mark one with \
                 `!uncertain { value: …, min: …, max: … }`");
        }
        let n = inputs.len();
        if let (Mode::Factorial, Some(max_runs)) = (settings.mode, settings.max_runs) {
            let runs = 3f64.powi(n as i32);
            if runs > max_runs as f64 {
                return err(format!(
                    "a full factorial over {n} uncertain inputs is 3^{n} = {runs} runs, more than \
                     max_runs = {max_runs}; use mode lhs, or raise or remove max_runs"
                ));
            }
        }
        let block_size = settings.block_size.unwrap_or(DEFAULT_BLOCK_SIZE);
        if block_size == 0 {
            return err("block_size must be at least 1");
        }
        Ok(Design {
            mode: settings.mode,
            seed: settings.seed.unwrap_or(DEFAULT_SEED),
            samples: settings.samples.unwrap_or(Samples::Count((10 * n).max(20))),
            block_size,
            hourly_csv: settings.hourly_csv,
            inputs,
        })
    }

    /// Total runs, base included; `None` when sampling until cancelled.
    pub fn total_runs(&self) -> Option<usize> {
        let n = self.inputs.len();
        match self.mode {
            Mode::Oat => Some(2 * n + 1),
            Mode::Factorial => Some(3usize.pow(n as u32)),
            Mode::Lhs => match self.samples {
                Samples::Count(c) => Some(c + 1),
                Samples::Unlimited => None,
            },
        }
    }

    /// The runs, base first.
    pub fn runs(&self) -> RunPlan<'_> {
        RunPlan {
            design: self,
            next: 0,
            rng: SplitMix64::new(self.seed),
            block: Vec::new(),
            blocks_made: 0,
        }
    }

    /// Write `values` into a copy of the base YAML tree.
    pub fn apply(&self, root: &mut Value, values: &[f64]) -> Result<(), UncertaintyError> {
        for (input, &v) in self.inputs.iter().zip(values) {
            if !set_at_path(root, &input.path, v, input.integer) {
                return err(format!("cannot find {} in the model", input.path_text()));
            }
        }
        Ok(())
    }

    fn base_values(&self) -> Vec<f64> {
        self.inputs.iter().map(|i| i.base).collect()
    }

    fn level_value(&self, input: usize, level: Level) -> f64 {
        let i = &self.inputs[input];
        match level {
            Level::Base => i.base,
            Level::Min => i.min,
            Level::Max => i.max,
        }
    }
}

/// Iterator over a design's runs. Latin hypercube blocks are drawn lazily, so
/// an unlimited design never ends on its own.
pub struct RunPlan<'a> {
    design: &'a Design,
    next: usize,
    rng: SplitMix64,
    /// Samples of the current block not yet run, last first.
    block: Vec<Vec<f64>>,
    blocks_made: usize,
}

impl RunPlan<'_> {
    /// Draw one Latin hypercube of `size` samples: for each input, a random
    /// permutation of the `size` equal-probability bins and a uniform point
    /// inside each bin (McKay, Beckman & Conover 1979).
    fn draw_block(&mut self, size: usize) {
        let inputs = &self.design.inputs;
        let mut samples = vec![vec![0.0; inputs.len()]; size];
        for (j, input) in inputs.iter().enumerate() {
            let mut bins: Vec<usize> = (0..size).collect();
            self.rng.shuffle(&mut bins);
            for (i, bin) in bins.into_iter().enumerate() {
                let u = (bin as f64 + self.rng.next_f64()) / size as f64;
                samples[i][j] = input.quantile(u);
            }
        }
        samples.reverse();
        self.block = samples;
        self.blocks_made += 1;
    }
}

impl Iterator for RunPlan<'_> {
    type Item = PlannedRun;

    fn next(&mut self) -> Option<PlannedRun> {
        let d = self.design;
        let index = self.next;
        if let Some(total) = d.total_runs() {
            if index >= total {
                return None;
            }
        }
        self.next += 1;
        if index == 0 {
            return Some(PlannedRun {
                index,
                case: RunCase::Base,
                values: d.base_values(),
            });
        }
        let run = match d.mode {
            Mode::Oat => {
                let input = (index - 1) / 2;
                let level = if (index - 1).is_multiple_of(2) {
                    Level::Min
                } else {
                    Level::Max
                };
                let mut values = d.base_values();
                values[input] = d.level_value(input, level);
                PlannedRun {
                    index,
                    case: RunCase::Oat { input, level },
                    values,
                }
            }
            Mode::Factorial => {
                // Index digits in base 3: 0 = base, 1 = min, 2 = max. Index 0
                // (all base) is the base run above.
                let mut k = index;
                let levels: Vec<Level> = (0..d.inputs.len())
                    .map(|_| {
                        let l = [Level::Base, Level::Min, Level::Max][k % 3];
                        k /= 3;
                        l
                    })
                    .collect();
                let values = levels
                    .iter()
                    .enumerate()
                    .map(|(i, &l)| d.level_value(i, l))
                    .collect();
                PlannedRun {
                    index,
                    case: RunCase::Factorial { levels },
                    values,
                }
            }
            Mode::Lhs => {
                if self.block.is_empty() {
                    let size = match d.samples {
                        Samples::Count(c) => c,
                        Samples::Unlimited => d.block_size,
                    };
                    self.draw_block(size);
                }
                PlannedRun {
                    index,
                    case: RunCase::Sample {
                        block: self.blocks_made,
                    },
                    values: self.block.pop().expect("block drawn above"),
                }
            }
        };
        Some(run)
    }
}

/// SplitMix64 (Steele, Lea & Flood 2014). Kept in-house so a seed gives the
/// same runs on every version of OpenBSE, whatever its dependencies do.
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        SplitMix64(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1) with 53 random bits.
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Uniform in 0..n (multiply-shift; bias below 2⁻⁶⁰ for any design size).
    fn below(&mut self, n: usize) -> usize {
        ((self.next_u64() as u128 * n as u128) >> 64) as usize
    }

    /// Fisher–Yates shuffle.
    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i + 1);
            items.swap(i, j);
        }
    }
}

// ─── Statistics ──────────────────────────────────────────────────────────────

/// A finished run: its inputs and either its outputs or why it failed.
#[derive(Debug, Clone)]
pub struct RunRecord {
    pub run: PlannedRun,
    pub outputs: Result<Vec<f64>, String>,
}

/// Descriptive statistics of one output over the runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    /// Sample standard deviation (n − 1); 0 for a single run.
    pub std_dev: f64,
    pub p5: f64,
    pub p25: f64,
    pub p50: f64,
    pub p75: f64,
    pub p95: f64,
}

/// Percentile of sorted data by linear interpolation between order statistics
/// (Hyndman & Fan 1996 type 7, as Excel `PERCENTILE.INC` and numpy).
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let h = (sorted.len() - 1) as f64 * p / 100.0;
    let lo = h.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    sorted[lo] + (h - lo as f64) * (sorted[hi] - sorted[lo])
}

pub fn stats(values: &[f64]) -> Option<Stats> {
    if values.is_empty() {
        return None;
    }
    let mut s = values.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len() as f64;
    let mean = s.iter().sum::<f64>() / n;
    let var = if s.len() > 1 {
        s.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0)
    } else {
        0.0
    };
    Some(Stats {
        min: s[0],
        max: s[s.len() - 1],
        mean,
        std_dev: var.sqrt(),
        p5: percentile(&s, 5.0),
        p25: percentile(&s, 25.0),
        p50: percentile(&s, 50.0),
        p75: percentile(&s, 75.0),
        p95: percentile(&s, 95.0),
    })
}

/// Ranks 1..n, ties sharing their average rank.
fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut r = vec![0.0; values.len()];
    let mut i = 0;
    while i < order.len() {
        let mut j = i;
        while j + 1 < order.len() && values[order[j + 1]] == values[order[i]] {
            j += 1;
        }
        let avg = (i + j) as f64 / 2.0 + 1.0;
        for &k in &order[i..=j] {
            r[k] = avg;
        }
        i = j + 1;
    }
    r
}

/// Spearman rank correlation: Pearson correlation of the ranks. `None` when
/// either variable is constant.
pub fn spearman(x: &[f64], y: &[f64]) -> Option<f64> {
    if x.len() != y.len() || x.len() < 3 {
        return None;
    }
    let (rx, ry) = (ranks(x), ranks(y));
    let n = rx.len() as f64;
    let (mx, my) = (rx.iter().sum::<f64>() / n, ry.iter().sum::<f64>() / n);
    let mut sxy = 0.0;
    let mut sxx = 0.0;
    let mut syy = 0.0;
    for (a, b) in rx.iter().zip(&ry) {
        sxy += (a - mx) * (b - my);
        sxx += (a - mx).powi(2);
        syy += (b - my).powi(2);
    }
    if sxx <= 0.0 || syy <= 0.0 {
        return None;
    }
    Some(sxy / (sxx * syy).sqrt())
}

/// One input's effect on one output.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranking {
    pub input: usize,
    /// Output at the input's min and max (`oat`), or the means over runs at
    /// min and at max (`factorial`). NaN for `lhs`.
    pub at_min: f64,
    pub at_max: f64,
    /// `at_max − at_min` (`oat`, `factorial`) or Spearman ρ (`lhs`).
    pub effect: f64,
}

/// Rankings of the inputs for output `k`, largest |effect| first.
pub fn rank_inputs(design: &Design, records: &[RunRecord], k: usize) -> Vec<Ranking> {
    let ok: Vec<(&PlannedRun, f64)> = records
        .iter()
        .filter_map(|r| r.outputs.as_ref().ok().map(|o| (&r.run, o[k])))
        .collect();
    let mut out = Vec::new();
    for input in 0..design.inputs.len() {
        let ranking = match design.mode {
            Mode::Oat => {
                let at = |level: Level| {
                    ok.iter()
                        .find(|(run, _)| run.case == RunCase::Oat { input, level })
                        .map(|(_, y)| *y)
                };
                match (at(Level::Min), at(Level::Max)) {
                    (Some(lo), Some(hi)) => Some(Ranking {
                        input,
                        at_min: lo,
                        at_max: hi,
                        effect: hi - lo,
                    }),
                    _ => None,
                }
            }
            Mode::Factorial => {
                let mean_at = |level: Level| {
                    let ys: Vec<f64> = ok
                        .iter()
                        .filter(|(run, _)| match &run.case {
                            RunCase::Factorial { levels } => levels[input] == level,
                            _ => false,
                        })
                        .map(|(_, y)| *y)
                        .collect();
                    (!ys.is_empty()).then(|| ys.iter().sum::<f64>() / ys.len() as f64)
                };
                match (mean_at(Level::Min), mean_at(Level::Max)) {
                    (Some(lo), Some(hi)) => Some(Ranking {
                        input,
                        at_min: lo,
                        at_max: hi,
                        effect: hi - lo,
                    }),
                    _ => None,
                }
            }
            Mode::Lhs => {
                let samples: Vec<&(&PlannedRun, f64)> = ok
                    .iter()
                    .filter(|(run, _)| run.case != RunCase::Base)
                    .collect();
                let x: Vec<f64> = samples.iter().map(|(r, _)| r.values[input]).collect();
                let y: Vec<f64> = samples.iter().map(|(_, y)| *y).collect();
                spearman(&x, &y).map(|rho| Ranking {
                    input,
                    at_min: f64::NAN,
                    at_max: f64::NAN,
                    effect: rho,
                })
            }
        };
        out.extend(ranking);
    }
    out.sort_by(|a, b| b.effect.abs().total_cmp(&a.effect.abs()));
    out
}

// ─── Output files ────────────────────────────────────────────────────────────

/// Quote a CSV field when it holds a comma, quote or newline.
fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn num(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    } else {
        String::new()
    }
}

/// The analysis on disk: `<stem>_uncertainty_runs.csv`, appended one row per
/// finished run, and `<stem>_uncertainty_summary.csv`, rewritten after each run.
pub struct AnalysisFiles {
    pub runs_path: PathBuf,
    pub summary_path: PathBuf,
    runs: std::fs::File,
    model_name: String,
}

impl AnalysisFiles {
    pub fn create(
        dir: &Path,
        stem: &str,
        design: &Design,
        output_names: &[String],
    ) -> std::io::Result<Self> {
        let runs_path = dir.join(format!("{stem}_uncertainty_runs.csv"));
        let summary_path = dir.join(format!("{stem}_uncertainty_summary.csv"));
        let mut runs = std::fs::File::create(&runs_path)?;
        let mut header = vec!["run".to_string(), "case".into(), "status".into()];
        header.extend(design.inputs.iter().map(|i| csv_field(&i.label)));
        header.extend(output_names.iter().map(|n| csv_field(n)));
        runs.write_all(format!("{}\n", header.join(",")).as_bytes())?;
        runs.flush()?;
        Ok(AnalysisFiles {
            runs_path,
            summary_path,
            runs,
            model_name: stem.to_string(),
        })
    }

    /// Append one run's row in a single write, so a kill can't leave half a row.
    pub fn append(&mut self, design: &Design, record: &RunRecord) -> std::io::Result<()> {
        let mut row = vec![
            record.run.name(),
            csv_field(&record.run.describe(&design.inputs)),
        ];
        match &record.outputs {
            Ok(_) => row.push("ok".into()),
            Err(e) => row.push(csv_field(&format!("failed: {e}"))),
        }
        row.extend(record.run.values.iter().map(|v| num(*v)));
        if let Ok(outputs) = &record.outputs {
            row.extend(outputs.iter().map(|v| num(*v)));
        }
        self.runs
            .write_all(format!("{}\n", row.join(",")).as_bytes())?;
        self.runs.flush()
    }

    /// Rewrite the summary through a temporary file and a rename, so it is
    /// never seen half-written.
    pub fn write_summary(
        &self,
        design: &Design,
        output_names: &[String],
        records: &[RunRecord],
        status: &str,
        stop_reason: Option<&str>,
    ) -> std::io::Result<()> {
        let text = summary_text(
            &self.model_name,
            design,
            output_names,
            records,
            status,
            stop_reason,
        );
        let tmp = self.summary_path.with_extension("csv.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.summary_path)
    }
}

/// The summary CSV: design, inputs, statistics per output and input rankings.
/// Outputs that are zero in every run are left out. `status` is `in
/// progress`, `complete` or `stopped early`; `stop_reason` says why it stopped.
pub fn summary_text(
    model_name: &str,
    design: &Design,
    output_names: &[String],
    records: &[RunRecord],
    status: &str,
    stop_reason: Option<&str>,
) -> String {
    let mut s = String::new();
    let ok: Vec<&RunRecord> = records.iter().filter(|r| r.outputs.is_ok()).collect();
    let failed = records.len() - ok.len();
    s.push_str("Uncertainty Analysis Summary\n");
    s.push_str(&format!("Model,{}\n", csv_field(model_name)));
    s.push_str(&format!("Mode,{}\n", design.mode));
    if design.mode == Mode::Lhs {
        s.push_str(&format!("Seed,{}\n", design.seed));
        match design.samples {
            Samples::Count(c) => s.push_str(&format!("Samples,{c}\n")),
            Samples::Unlimited => s.push_str(&format!(
                "Samples,unlimited (blocks of {})\n",
                design.block_size
            )),
        }
    }
    match design.total_runs() {
        Some(t) => s.push_str(&format!("Runs planned,{t}\n")),
        None => s.push_str("Runs planned,until cancelled\n"),
    }
    s.push_str(&format!("Runs finished,{}\n", ok.len()));
    s.push_str(&format!("Runs failed,{failed}\n"));
    s.push_str(&format!("Status,{status}\n"));
    if let Some(reason) = stop_reason {
        s.push_str(&format!("Stop reason,{}\n", csv_field(reason)));
    }
    if design.mode == Mode::Factorial {
        s.push_str(
            "Note,Factorial percentiles describe the min/base/max grid points; \
             they are not probabilities\n",
        );
    }
    if design.mode == Mode::Lhs {
        s.push_str("Note,Statistics are over the samples; the base run is reported separately\n");
    }
    s.push('\n');

    s.push_str("Inputs\nInput,Base,Min,Max,Distribution,Path\n");
    for i in &design.inputs {
        s.push_str(&format!(
            "{},{},{},{},{},{}\n",
            csv_field(&i.label),
            num(i.base),
            num(i.min),
            num(i.max),
            i.distribution,
            csv_field(&i.path_text())
        ));
    }
    s.push('\n');

    let base = records
        .iter()
        .find(|r| r.run.case == RunCase::Base)
        .and_then(|r| r.outputs.as_ref().ok());
    let in_stats = |r: &&&RunRecord| design.mode != Mode::Lhs || r.run.case != RunCase::Base;
    let live: Vec<usize> = (0..output_names.len())
        .filter(|&k| ok.iter().any(|r| r.outputs.as_ref().unwrap()[k] != 0.0))
        .collect();

    s.push_str("Statistics\nOutput,Base,Min,Max,Mean,Std Dev,P5,P25,P50,P75,P95\n");
    for &k in &live {
        let ys: Vec<f64> = ok
            .iter()
            .filter(in_stats)
            .map(|r| r.outputs.as_ref().unwrap()[k])
            .collect();
        let Some(st) = stats(&ys) else { continue };
        s.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{}\n",
            csv_field(&output_names[k]),
            base.map(|b| num(b[k])).unwrap_or_default(),
            num(st.min),
            num(st.max),
            num(st.mean),
            num(st.std_dev),
            num(st.p5),
            num(st.p25),
            num(st.p50),
            num(st.p75),
            num(st.p95)
        ));
    }
    s.push('\n');

    match design.mode {
        Mode::Oat => s.push_str(
            "Input Ranking (one-at-a-time swing)\n\
             Output,Rank,Input,At Min,At Max,Swing,Swing [% of base]\n",
        ),
        Mode::Factorial => s.push_str(
            "Input Ranking (factorial main effect: mean at max - mean at min)\n\
             Output,Rank,Input,Mean At Min,Mean At Max,Main Effect,Main Effect [% of base]\n",
        ),
        Mode::Lhs => s.push_str(
            "Input Ranking (Spearman rank correlation)\nOutput,Rank,Input,Spearman rho\n",
        ),
    }
    for &k in &live {
        for (rank, r) in rank_inputs(design, records, k).iter().enumerate() {
            let label = csv_field(&design.inputs[r.input].label);
            let out = csv_field(&output_names[k]);
            if design.mode == Mode::Lhs {
                s.push_str(&format!("{out},{},{label},{:.4}\n", rank + 1, r.effect));
            } else {
                let pct = base
                    .map(|b| b[k])
                    .filter(|b| *b != 0.0)
                    .map(|b| num(100.0 * r.effect / b))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "{out},{},{label},{},{},{},{pct}\n",
                    rank + 1,
                    num(r.at_min),
                    num(r.at_max),
                    num(r.effect)
                ));
            }
        }
    }
    s
}

// ─── Runner ──────────────────────────────────────────────────────────────────

/// An analysis stops once its first this-many runs have all failed. Run 0 is
/// always the base model, so this only trips when the model as written (or
/// every value tried so far) fails: if a fraction f of the input space fails
/// at random, a design is stopped wrongly with probability f^10, 0.1 % at
/// f = 50 %. It costs at most 10 wasted runs.
pub const FIRST_RUNS_ALL_FAILED: usize = 10;

/// A Latin hypercube analysis stops after this many failures in a row at any
/// point (sample order is random, so a long streak means something systematic,
/// such as a full disk). A design with a fraction f of failing runs sees about
/// L(1-f)f^30 such streaks in L runs: 5e-5 in 100 000 runs at f = 50 %.
/// One-at-a-time and factorial runs follow the grid order, where a failing
/// region of the inputs can be a long unbroken streak, so they use only
/// [`FIRST_RUNS_ALL_FAILED`]; they end on their own anyway.
pub const MAX_CONSECUTIVE_FAILURES: usize = 30;

/// How an analysis ended.
#[derive(Debug)]
pub struct AnalysisOutcome {
    pub records: Vec<RunRecord>,
    /// `cancel` was set, or runs kept failing, before the design finished.
    pub stopped_early: bool,
    /// Why it stopped early.
    pub stop_reason: Option<String>,
}

/// Why runs that keep failing should stop the analysis, if they should.
fn failure_stop(mode: Mode, records: &[RunRecord]) -> Option<String> {
    let streak = records
        .iter()
        .rev()
        .take_while(|r| r.outputs.is_err())
        .count();
    if streak == records.len() && streak >= FIRST_RUNS_ALL_FAILED {
        return Some(format!(
            "the first {streak} runs all failed; fix the model or its uncertain inputs \
             (the status column of the results table gives each error)"
        ));
    }
    if mode == Mode::Lhs && streak >= MAX_CONSECUTIVE_FAILURES {
        return Some(format!(
            "{streak} runs in a row failed; the status column of the results table gives \
             each error"
        ));
    }
    None
}

/// Run `design`, calling `simulate` for each run and recording what it returns.
///
/// `cancel` is checked before each run: once set, the analysis stops and keeps
/// the runs finished so far. A failed run is recorded and the analysis goes on,
/// unless runs keep failing (see [`FIRST_RUNS_ALL_FAILED`] and
/// [`MAX_CONSECUTIVE_FAILURES`]), which stops it early.
/// `files`, when given, receives each row as it finishes and a fresh summary.
pub fn run_analysis<F>(
    design: &Design,
    output_names: &[String],
    cancel: &AtomicBool,
    mut files: Option<&mut AnalysisFiles>,
    mut simulate: F,
) -> std::io::Result<AnalysisOutcome>
where
    F: FnMut(&PlannedRun) -> Result<Vec<f64>, String>,
{
    let mut records = Vec::new();
    let mut stop_reason = None;
    for run in design.runs() {
        if cancel.load(Ordering::SeqCst) {
            stop_reason = Some("cancelled".to_string());
            break;
        }
        let outputs = simulate(&run).and_then(|o| {
            if o.len() == output_names.len() {
                Ok(o)
            } else {
                Err(format!(
                    "run returned {} outputs, expected {}",
                    o.len(),
                    output_names.len()
                ))
            }
        });
        let record = RunRecord { run, outputs };
        if let Some(f) = files.as_deref_mut() {
            f.append(design, &record)?;
        }
        records.push(record);
        stop_reason = failure_stop(design.mode, &records);
        if stop_reason.is_some() {
            break;
        }
        if let Some(f) = files.as_deref_mut() {
            f.write_summary(design, output_names, &records, "in progress", None)?;
        }
    }
    let stopped_early = stop_reason.is_some();
    if let Some(f) = files {
        let status = if stopped_early {
            "stopped early"
        } else {
            "complete"
        };
        f.write_summary(
            design,
            output_names,
            &records,
            status,
            stop_reason.as_deref(),
        )?;
    }
    Ok(AnalysisOutcome {
        records,
        stopped_early,
        stop_reason,
    })
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn input(label: &str, base: f64, min: f64, max: f64) -> UncertainInput {
        UncertainInput {
            label: label.into(),
            path: vec![PathSeg::Key(label.into())],
            base,
            min,
            max,
            distribution: Distribution::Uniform,
            integer: false,
        }
    }

    fn design(n: usize, mode: Mode, samples: Option<Samples>) -> Design {
        let inputs = (0..n)
            .map(|i| input(&format!("x{i}"), 0.5, 0.0, 1.0))
            .collect();
        Design::new(
            inputs,
            &UncertaintySettings {
                mode,
                samples,
                seed: Some(7),
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn extract_replaces_tags_with_base_and_labels_by_name() {
        let yaml = r#"
plant_loops:
  - name: HW Loop
    supply_equipment:
      - type: boiler
        name: HHW Boiler
        efficiency: !uncertain { value: 0.85, min: 0.80, max: 0.92 }
constructions:
  - name: Wall
    layers:
      - { material: Brick, thickness: 0.1 }
      - material: Insulation
        thickness: !uncertain { value: 0.05, min: 0.03, max: 0.08, distribution: triangular }
simulation:
  timesteps_per_hour: !uncertain { value: 4, min: 2, max: 6, name: steps, integer: true }
"#;
        let mut v: Value = serde_yaml::from_str(yaml).unwrap();
        let inputs = extract_uncertain(&mut v).unwrap();
        let labels: Vec<&str> = inputs.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            ["HHW Boiler.efficiency", "Wall.layers[1].thickness", "steps"]
        );
        assert_eq!(inputs[1].distribution, Distribution::Triangular);
        assert!(inputs[2].integer && !inputs[0].integer);
        let plain: Value = serde_yaml::from_str(
            &yaml
                .replace("!uncertain { value: 0.85, min: 0.80, max: 0.92 }", "0.85")
                .replace(
                    "!uncertain { value: 0.05, min: 0.03, max: 0.08, distribution: triangular }",
                    "0.05",
                )
                .replace(
                    "!uncertain { value: 4, min: 2, max: 6, name: steps, integer: true }",
                    "4",
                ),
        )
        .unwrap();
        assert_eq!(v, plain, "tags must reduce to exactly the base values");
    }

    #[test]
    fn extract_rejects_bad_tags() {
        for (yaml, needle) in [
            ("a: !uncertain { value: 1.0, min: 2.0, max: 3.0 }", "min ≤ value"),
            ("a: !uncertain { value: 1.0, min: 1.0, max: 1.0 }", "min < max"),
            ("a: !uncertain { value: 1.0, max: 3.0 }", "needs all"),
            ("a: !uncertain { value: 1.0, min: 0.0, max: 3.0, mx: 1 }", "unknown key"),
            ("a: !uncertain 1.0", "must be a map"),
            (
                "parametrics:\n  x: !uncertain { value: 1.0, min: 0.0, max: 2.0 }",
                "settings",
            ),
            (
                "- name: A\n  b: !uncertain { value: 1.0, min: 0.0, max: 2.0 }\n- name: A\n  b: !uncertain { value: 1.0, min: 0.0, max: 2.0 }",
                "both named",
            ),
        ] {
            let mut v: Value = serde_yaml::from_str(yaml).unwrap();
            let e = extract_uncertain(&mut v).unwrap_err().0;
            assert!(e.contains(needle), "{yaml}: {e}");
        }
    }

    #[test]
    fn set_at_path_writes_through_sequences() {
        let mut v: Value = serde_yaml::from_str("a:\n  - b: 1.0\n  - b: 2.0\n").unwrap();
        let path = [
            PathSeg::Key("a".into()),
            PathSeg::Index(1),
            PathSeg::Key("b".into()),
        ];
        assert!(set_at_path(&mut v, &path, 5.5, false));
        assert_eq!(v["a"][1]["b"].as_f64(), Some(5.5));
        assert!(!set_at_path(
            &mut v,
            &[PathSeg::Key("z".into())],
            1.0,
            false
        ));
    }

    #[test]
    fn factorial_has_3_pow_n_distinct_runs_with_base_first() {
        let d = design(3, Mode::Factorial, None);
        let runs: Vec<PlannedRun> = d.runs().collect();
        assert_eq!(runs.len(), 27);
        assert_eq!(d.total_runs(), Some(27));
        assert_eq!(runs[0].case, RunCase::Base);
        assert_eq!(runs[0].values, vec![0.5; 3]);
        let mut seen: Vec<Vec<u64>> = runs
            .iter()
            .map(|r| r.values.iter().map(|v| v.to_bits()).collect())
            .collect();
        seen.sort();
        seen.dedup();
        assert_eq!(
            seen.len(),
            27,
            "every min/base/max combination exactly once"
        );
    }

    #[test]
    fn factorial_above_max_runs_is_refused() {
        let inputs = (0..7)
            .map(|i| input(&format!("x{i}"), 0.5, 0.0, 1.0))
            .collect();
        let e = Design::new(
            inputs,
            &UncertaintySettings {
                mode: Mode::Factorial,
                max_runs: Some(500),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(e.0.contains("2187"), "{e}");
    }

    #[test]
    fn factorial_has_no_run_limit_by_default() {
        let inputs = (0..7)
            .map(|i| input(&format!("x{i}"), 0.5, 0.0, 1.0))
            .collect();
        let d = Design::new(
            inputs,
            &UncertaintySettings {
                mode: Mode::Factorial,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(d.runs().count(), 2187);
    }

    #[test]
    fn oat_moves_one_input_at_a_time() {
        let d = design(2, Mode::Oat, None);
        let runs: Vec<Vec<f64>> = d.runs().map(|r| r.values).collect();
        assert_eq!(
            runs,
            vec![
                vec![0.5, 0.5],
                vec![0.0, 0.5],
                vec![1.0, 0.5],
                vec![0.5, 0.0],
                vec![0.5, 1.0]
            ]
        );
    }

    #[test]
    fn lhs_puts_one_sample_in_every_bin_of_every_input() {
        let n = 50;
        let d = design(3, Mode::Lhs, Some(Samples::Count(n)));
        let runs: Vec<PlannedRun> = d.runs().collect();
        assert_eq!(runs.len(), n + 1);
        for j in 0..3 {
            let mut bins: Vec<usize> = runs[1..]
                .iter()
                .map(|r| (r.values[j] * n as f64).floor() as usize)
                .collect();
            bins.sort();
            assert_eq!(bins, (0..n).collect::<Vec<_>>(), "input {j}");
        }
    }

    #[test]
    fn lhs_is_reproducible_from_its_seed() {
        let a: Vec<_> = design(2, Mode::Lhs, Some(Samples::Count(10)))
            .runs()
            .collect();
        let b: Vec<_> = design(2, Mode::Lhs, Some(Samples::Count(10)))
            .runs()
            .collect();
        assert_eq!(a, b);
        let mut other = design(2, Mode::Lhs, Some(Samples::Count(10)));
        other.seed = 8;
        assert_ne!(a, other.runs().collect::<Vec<_>>());
    }

    #[test]
    fn unlimited_lhs_keeps_each_block_a_latin_hypercube() {
        let mut d = design(2, Mode::Lhs, Some(Samples::Unlimited));
        d.block_size = 10;
        assert_eq!(d.total_runs(), None);
        let runs: Vec<PlannedRun> = d.runs().take(1 + 30).collect();
        for block in 0..3 {
            let mut bins: Vec<usize> = runs[1 + 10 * block..1 + 10 * (block + 1)]
                .iter()
                .map(|r| (r.values[0] * 10.0).floor() as usize)
                .collect();
            bins.sort();
            assert_eq!(bins, (0..10).collect::<Vec<_>>(), "block {block}");
        }
    }

    #[test]
    fn triangular_quantile_peaks_at_base() {
        let mut i = input("x", 2.0, 0.0, 10.0);
        i.distribution = Distribution::Triangular;
        assert!((i.quantile(0.0) - 0.0).abs() < 1e-12);
        assert!(
            (i.quantile(0.2) - 2.0).abs() < 1e-12,
            "F(mode) = (c-a)/(b-a)"
        );
        assert!((i.quantile(1.0) - 10.0).abs() < 1e-12);
    }

    #[test]
    fn percentiles_match_excel_percentile_inc() {
        let s = [1.0, 2.0, 3.0, 4.0];
        assert!((percentile(&s, 25.0) - 1.75).abs() < 1e-12);
        assert!((percentile(&s, 50.0) - 2.5).abs() < 1e-12);
        assert!((percentile(&s, 95.0) - 3.85).abs() < 1e-12);
        let st = stats(&s).unwrap();
        assert!((st.std_dev - 1.2909944487358056).abs() < 1e-12);
    }

    #[test]
    fn spearman_handles_monotone_and_ties() {
        assert_eq!(spearman(&[1.0, 2.0, 3.0], &[10.0, 40.0, 90.0]), Some(1.0));
        assert_eq!(spearman(&[1.0, 2.0, 3.0], &[3.0, 2.0, 1.0]), Some(-1.0));
        assert_eq!(spearman(&[1.0, 2.0, 3.0], &[5.0, 5.0, 5.0]), None);
        assert_eq!(ranks(&[2.0, 1.0, 2.0]), vec![2.5, 1.0, 2.5]);
    }

    /// y = 10·x0 + 1·x1: every design must rank x0 first.
    #[test]
    fn every_mode_ranks_the_dominant_input_first() {
        let names = vec!["y".to_string()];
        for mode in [Mode::Oat, Mode::Factorial, Mode::Lhs] {
            let d = design(2, mode, Some(Samples::Count(30)));
            let out = run_analysis(&d, &names, &AtomicBool::new(false), None, |r| {
                Ok(vec![10.0 * r.values[0] + r.values[1]])
            })
            .unwrap();
            let ranking = rank_inputs(&d, &out.records, 0);
            assert_eq!(ranking[0].input, 0, "{mode}");
            if mode != Mode::Lhs {
                assert!((ranking[0].effect - 10.0).abs() < 1e-9, "{mode}");
                assert!((ranking[1].effect - 1.0).abs() < 1e-9, "{mode}");
            }
        }
    }

    #[test]
    fn cancel_keeps_every_finished_run_on_disk() {
        let dir = std::env::temp_dir().join(format!("openbse-ua-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = design(2, Mode::Lhs, Some(Samples::Unlimited));
        let names = vec!["Total [kWh]".to_string()];
        let mut files = AnalysisFiles::create(&dir, "m", &d, &names).unwrap();
        let cancel = AtomicBool::new(false);
        let out = run_analysis(&d, &names, &cancel, Some(&mut files), |r| {
            if r.index == 4 {
                cancel.store(true, Ordering::SeqCst); // Ctrl-C during run 4
            }
            Ok(vec![r.values[0]])
        })
        .unwrap();
        assert!(out.stopped_early);
        assert_eq!(out.records.len(), 5, "runs 0-4 finished, nothing after");
        let rows = std::fs::read_to_string(&files.runs_path).unwrap();
        assert_eq!(rows.lines().count(), 1 + 5);
        let summary = std::fs::read_to_string(&files.summary_path).unwrap();
        assert!(summary.contains("Runs finished,5"), "{summary}");
        assert!(summary.contains("Status,stopped early"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_run_is_recorded_and_the_analysis_goes_on() {
        let d = design(1, Mode::Oat, None);
        let names = vec!["y".to_string()];
        let out = run_analysis(&d, &names, &AtomicBool::new(false), None, |r| {
            if r.index == 1 {
                Err("diverged".into())
            } else {
                Ok(vec![r.values[0]])
            }
        })
        .unwrap();
        assert_eq!(out.records.len(), 3);
        assert!(out.records[1].outputs.is_err());
        let text = summary_text("m", &d, &names, &out.records, "complete", None);
        assert!(text.contains("Runs failed,1"), "{text}");
    }

    #[test]
    fn unlimited_lhs_stops_when_every_run_fails() {
        let dir = std::env::temp_dir().join(format!("openbse-ua-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = design(2, Mode::Lhs, Some(Samples::Unlimited));
        let names = vec!["y".to_string()];
        let mut files = AnalysisFiles::create(&dir, "m", &d, &names).unwrap();
        let out = run_analysis(
            &d,
            &names,
            &AtomicBool::new(false),
            Some(&mut files),
            |_| Err("invalid type: floating point".into()),
        )
        .unwrap();
        assert!(out.stopped_early);
        assert_eq!(out.records.len(), FIRST_RUNS_ALL_FAILED);
        assert!(out
            .stop_reason
            .unwrap()
            .contains("first 10 runs all failed"));
        let summary = std::fs::read_to_string(&files.summary_path).unwrap();
        assert!(summary.contains("Status,stopped early"), "{summary}");
        assert!(summary.contains("Stop reason,"), "{summary}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lhs_stops_after_a_streak_of_failures_only() {
        // Runs succeed until run 40, then everything fails (a full disk, say).
        let d = design(2, Mode::Lhs, Some(Samples::Unlimited));
        let names = vec!["y".to_string()];
        let out = run_analysis(&d, &names, &AtomicBool::new(false), None, |r| {
            if r.index < 40 {
                Ok(vec![r.values[0]])
            } else {
                Err("disk full".into())
            }
        })
        .unwrap();
        assert!(out.stopped_early);
        assert_eq!(out.records.len(), 40 + MAX_CONSECUTIVE_FAILURES);
        assert!(out.stop_reason.unwrap().contains("in a row"));

        // Scattered failures never stop a bounded design.
        let d = design(2, Mode::Lhs, Some(Samples::Count(200)));
        let out = run_analysis(&d, &names, &AtomicBool::new(false), None, |r| {
            if r.index % 2 == 1 {
                Err("diverged".into())
            } else {
                Ok(vec![r.values[0]])
            }
        })
        .unwrap();
        assert!(!out.stopped_early);
        assert_eq!(out.records.len(), 201);
    }

    #[test]
    fn factorial_streaks_after_a_good_base_do_not_stop_it() {
        // 3^4 = 81 runs; every run after the base fails, which would be a long
        // streak, but the grid finishes because the base run worked.
        let d = design(4, Mode::Factorial, None);
        let names = vec!["y".to_string()];
        let out = run_analysis(&d, &names, &AtomicBool::new(false), None, |r| {
            if r.index == 0 {
                Ok(vec![0.0])
            } else {
                Err("diverged".into())
            }
        })
        .unwrap();
        assert!(!out.stopped_early);
        assert_eq!(out.records.len(), 81);
    }

    const PROBE_MODEL: &str = "weather_files: [w.epw]\nsimulation:\n  timesteps_per_hour: TPH\n  \
        ground_surface_temperatures: [18, GST, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18]\n";

    fn probe(tph: &str, gst: &str) -> Result<(), UncertaintyError> {
        let yaml = PROBE_MODEL.replace("TPH", tph).replace("GST", gst);
        let (tree, inputs) = crate::input::parse_model_tree(&yaml).unwrap();
        check_integer_fields(&tree, &inputs)
    }

    #[test]
    fn fractional_range_on_an_integer_field_is_refused_up_front() {
        let e = probe("!uncertain { value: 4, min: 1, max: 6 }", "18")
            .unwrap_err()
            .0;
        assert!(e.contains("simulation.timesteps_per_hour"), "{e}");
        assert!(e.contains("integer: true"), "{e}");
        probe(
            "!uncertain { value: 4, min: 1, max: 6, integer: true }",
            "18",
        )
        .unwrap();
        // A float field, inside a sequence, takes fractional samples.
        probe("4", "!uncertain { value: 18, min: 16, max: 20 }").unwrap();
        probe("4", "!uncertain { value: 18, min: 17, max: 19 }").unwrap();
    }

    #[test]
    fn non_integer_probe_lies_strictly_inside_the_range() {
        for (a, b) in [(1.0, 3.0), (-2.0, 2.0), (0.0, 1.0), (4.9, 5.1), (2.0, 2.2)] {
            let p = non_integer_probe(a, b).unwrap();
            assert!(p > a && p < b && p.fract() != 0.0, "[{a}, {b}] -> {p}");
        }
    }

    #[test]
    fn settings_parse_from_yaml() {
        let s: UncertaintySettings =
            serde_yaml::from_str("mode: lhs\nsamples: unlimited\nseed: 42\nhourly_csv: true")
                .unwrap();
        assert_eq!(s.mode, Mode::Lhs);
        assert_eq!(s.samples, Some(Samples::Unlimited));
        assert_eq!(s.seed, Some(42));
        let s: UncertaintySettings = serde_yaml::from_str("samples: 200").unwrap();
        assert_eq!(s.samples, Some(Samples::Count(200)));
        assert!(serde_yaml::from_str::<UncertaintySettings>("samples: 0").is_err());
        assert!(serde_yaml::from_str::<UncertaintySettings>("smaples: 5").is_err());
    }
}
