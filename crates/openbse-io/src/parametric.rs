//! Parametric run support — apply scalar overrides and expand sweep definitions.
//!
//! An override key is `"Component.field"`. The component is the object whose
//! `name:` is `Component`, wherever it sits in the model (or a top-level
//! section such as `simulation`), and `field` is any numeric key of it. The
//! override edits the model's YAML tree before it is deserialized, so every
//! numeric field can be overridden, and a misspelt field fails the same
//! unknown-key check as a misspelt key in the file.

use serde_yaml::Value;
use std::collections::HashMap;

/// Errors from parametric override application.
#[derive(Debug, thiserror::Error)]
pub enum ParametricError {
    #[error("Component not found: '{0}'")]
    ComponentNotFound(String),
    #[error("Field '{field}' on component '{component}' is not a number")]
    FieldNotNumeric { component: String, field: String },
    #[error(
        "Component name '{component}' is used by more than one object ({}); \
         rename one so the override is unambiguous",
        matches.join(", ")
    )]
    AmbiguousComponent {
        component: String,
        matches: Vec<String>,
    },
    #[error("Invalid override key (expected 'ComponentName.field_name'): '{0}'")]
    InvalidKey(String),
    #[error("Sweep error: {0}")]
    SweepError(String),
}

/// Sections whose `name:` entries are run settings, not model objects.
const SETTINGS_SECTIONS: [&str; 2] = ["parametrics", "uncertainty"];

/// Field names the old hand-written setters accepted that are not the
/// model's own keys.
const LEGACY_FIELD_ALIASES: [(&str, &str); 2] = [
    ("power_per_area", "watts_per_area"),
    ("setpoint_temperature", "setpoint"),
];

/// Apply scalar overrides to a model's YAML tree (see the module docs for the
/// key format). Build the run's model from the tree with
/// [`crate::input::parse_model_value`], which rejects a misspelt field.
pub fn apply_overrides(
    root: &mut Value,
    overrides: &HashMap<String, f64>,
) -> Result<(), ParametricError> {
    let mut keys: Vec<&String> = overrides.keys().collect();
    keys.sort();
    for key in keys {
        let (comp_name, field_name) = parse_override_key(key)?;
        let target = find_component(root, comp_name, field_name)?;
        set_field(target, comp_name, field_name, overrides[key])?;
    }
    Ok(())
}

/// Parse "ComponentName.field_name" into (component, field).
fn parse_override_key(key: &str) -> Result<(&str, &str), ParametricError> {
    // Split at the last '.': component names may contain dots, field names never do.
    let dot_pos = key
        .rfind('.')
        .ok_or_else(|| ParametricError::InvalidKey(key.to_string()))?;
    let comp = &key[..dot_pos];
    let field = &key[dot_pos + 1..];
    if comp.is_empty() || field.is_empty() {
        return Err(ParametricError::InvalidKey(key.to_string()));
    }
    Ok((comp, field))
}

/// The mapping the override targets: the one object named `comp`, or the
/// top-level section `comp` when no object has that name.
///
/// When several objects share the name, the one that already has `field` is
/// chosen; if that doesn't settle it, the override is ambiguous.
fn find_component<'a>(
    root: &'a mut Value,
    comp: &str,
    field: &str,
) -> Result<&'a mut serde_yaml::Mapping, ParametricError> {
    let mut found: Vec<(String, bool)> = Vec::new();
    collect_named(root, comp, field, &mut String::new(), &mut found);
    let chosen = match found.len() {
        0 => None,
        1 => Some(found[0].0.clone()),
        _ => {
            let with_field: Vec<&(String, bool)> = found.iter().filter(|(_, has)| *has).collect();
            if with_field.len() == 1 {
                Some(with_field[0].0.clone())
            } else {
                return Err(ParametricError::AmbiguousComponent {
                    component: comp.to_string(),
                    matches: found.into_iter().map(|(p, _)| p).collect(),
                });
            }
        }
    };
    let node = match chosen {
        Some(path) => node_at(root, &path),
        None => root
            .as_mapping_mut()
            .and_then(|m| m.get_mut(comp))
            .filter(|v| v.is_mapping()),
    };
    node.and_then(|v| untag_mut(v).as_mapping_mut())
        .ok_or_else(|| ParametricError::ComponentNotFound(comp.to_string()))
}

fn untag_mut(mut v: &mut Value) -> &mut Value {
    while let Value::Tagged(t) = v {
        v = &mut t.value;
    }
    v
}

fn untag(mut v: &Value) -> &Value {
    while let Value::Tagged(t) = v {
        v = &t.value;
    }
    v
}

/// Record the path (`/`-separated keys and indices) of every mapping named `comp`.
fn collect_named(
    node: &Value,
    comp: &str,
    field: &str,
    path: &mut String,
    out: &mut Vec<(String, bool)>,
) {
    match untag(node) {
        Value::Mapping(map) => {
            if map.get("name").and_then(Value::as_str) == Some(comp) {
                let has = map.contains_key(field)
                    || LEGACY_FIELD_ALIASES
                        .iter()
                        .any(|(a, t)| *a == field && map.contains_key(*t));
                out.push((path.clone(), has));
            }
            for (k, v) in map {
                let Some(key) = k.as_str() else { continue };
                if path.is_empty() && SETTINGS_SECTIONS.contains(&key) {
                    continue;
                }
                let len = path.len();
                path.push('/');
                path.push_str(key);
                collect_named(v, comp, field, path, out);
                path.truncate(len);
            }
        }
        Value::Sequence(items) => {
            for (i, v) in items.iter().enumerate() {
                let len = path.len();
                path.push_str(&format!("/[{i}]"));
                collect_named(v, comp, field, path, out);
                path.truncate(len);
            }
        }
        _ => {}
    }
}

fn node_at<'a>(root: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    let mut node = root;
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        let cur = untag_mut(node);
        node = match seg.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            Some(i) => cur.as_sequence_mut()?.get_mut(i.parse::<usize>().ok()?)?,
            None => cur.as_mapping_mut()?.get_mut(seg)?,
        };
    }
    Some(node)
}

/// Set `field` on the component's mapping. A field the YAML doesn't write yet
/// is added; deserialization then rejects it if the component has no such field.
fn set_field(
    map: &mut serde_yaml::Mapping,
    comp: &str,
    field: &str,
    value: f64,
) -> Result<(), ParametricError> {
    let key = if map.contains_key(field) {
        field
    } else {
        LEGACY_FIELD_ALIASES
            .iter()
            .find(|(alias, _)| *alias == field)
            .map(|(_, target)| *target)
            .unwrap_or(field)
    };
    if let Some(existing) = map.get(key) {
        // A number, or a word such as `autosize` that a number may replace.
        if matches!(
            untag(existing),
            Value::Mapping(_) | Value::Sequence(_) | Value::Bool(_)
        ) {
            return Err(ParametricError::FieldNotNumeric {
                component: comp.to_string(),
                field: field.to_string(),
            });
        }
    }
    // A whole number is written as an integer so integer fields accept it too.
    let number = if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::Number((value as i64).into())
    } else {
        Value::Number(value.into())
    };
    map.insert(Value::String(key.to_string()), number);
    Ok(())
}

// ─── Sweep Expansion ─────────────────────────────────────────────────────────

use crate::input::{ParametricInput, ParametricRun};

/// Expand sweep definitions into explicit ParametricRun entries.
///
/// If `cross_product` is true, generates the Cartesian product of all sweeps.
/// If false (default), zips sweeps together (they must have the same length).
pub fn expand_sweeps(parametric: &mut ParametricInput) -> Result<(), ParametricError> {
    if parametric.sweeps.is_empty() {
        return Ok(());
    }

    // Resolve each sweep into (parameter, Vec<f64>)
    let mut resolved: Vec<(String, Vec<f64>)> = Vec::new();
    for sweep in &parametric.sweeps {
        let values = sweep.resolve_values()?;
        if values.is_empty() {
            return Err(ParametricError::SweepError(format!(
                "Sweep for '{}' produced no values",
                sweep.parameter
            )));
        }
        resolved.push((sweep.parameter.clone(), values));
    }

    let mut sweep_runs: Vec<ParametricRun> = if parametric.cross_product {
        // Cartesian product
        expand_cross_product(&resolved)
    } else {
        // Zip — all sweeps must have same length
        expand_zip(&resolved)?
    };

    // Append sweep runs after any explicit runs
    parametric.runs.append(&mut sweep_runs);
    Ok(())
}

/// Generate runs by zipping sweeps together (element-wise).
fn expand_zip(sweeps: &[(String, Vec<f64>)]) -> Result<Vec<ParametricRun>, ParametricError> {
    let len = sweeps[0].1.len();
    for (param, vals) in sweeps {
        if vals.len() != len {
            return Err(ParametricError::SweepError(format!(
                "Zip mode requires all sweeps to have the same number of values. \
                 '{}' has {} values but expected {}",
                param,
                vals.len(),
                len
            )));
        }
    }

    let mut runs = Vec::with_capacity(len);
    for i in 0..len {
        let mut overrides = HashMap::new();
        let mut name_parts = Vec::new();
        for (param, vals) in sweeps {
            overrides.insert(param.clone(), vals[i]);
            // Build a descriptive name fragment
            let short_param = param.rsplit('.').next().unwrap_or(param).replace(' ', "_");
            name_parts.push(format!("{}_{}", short_param, format_value(vals[i])));
        }
        runs.push(ParametricRun {
            name: format!("sweep_{}", name_parts.join("_")),
            weather_file: None,
            overrides,
            includes: Vec::new(),
        });
    }
    Ok(runs)
}

/// Generate runs by Cartesian product of all sweeps.
fn expand_cross_product(sweeps: &[(String, Vec<f64>)]) -> Vec<ParametricRun> {
    // Start with a single empty combination
    let mut combos: Vec<Vec<(String, f64)>> = vec![vec![]];

    for (param, vals) in sweeps {
        let mut new_combos = Vec::new();
        for combo in &combos {
            for &val in vals {
                let mut new = combo.clone();
                new.push((param.clone(), val));
                new_combos.push(new);
            }
        }
        combos = new_combos;
    }

    combos
        .into_iter()
        .map(|combo| {
            let mut overrides = HashMap::new();
            let mut name_parts = Vec::new();
            for (param, val) in &combo {
                overrides.insert(param.clone(), *val);
                let short_param = param.rsplit('.').next().unwrap_or(param).replace(' ', "_");
                name_parts.push(format!("{}_{}", short_param, format_value(*val)));
            }
            ParametricRun {
                name: format!("sweep_{}", name_parts.join("_")),
                weather_file: None,
                overrides,
                includes: Vec::new(),
            }
        })
        .collect()
}

/// Format a float for use in run names (avoid excessive decimals).
fn format_value(v: f64) -> String {
    if v == v.floor() {
        format!("{:.0}", v)
    } else {
        // Remove trailing zeros
        let s = format!("{:.4}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::SweepInput;

    use crate::input::{EquipmentInput, ModelInput, PlantEquipmentInput};

    const TEST_MODEL: &str = r#"
simulation:
  timesteps_per_hour: 1
  start_month: 1
  start_day: 1
  end_month: 1
  end_day: 31

weather_files:
  - "test.epw"

zones:
  - name: TestZone
    volume: 100.0
    floor_area: 40.0

thermostats:
  - name: TestTstat
    zones: [TestZone]
    heating_setpoint: 21.0
    cooling_setpoint: 24.0

plant_loops:
  - name: HHW Loop
    supply_equipment:
      - type: boiler
        name: Boiler-1
        capacity: 50000
        efficiency: 0.80
        design_outlet_temp: 82.0

air_loops:
  - name: Main AHU
    equipment:
      - type: fan
        name: Supply Fan
        design_flow_rate: 1.0
        pressure_rise: 600.0
        motor_efficiency: 0.9
        impeller_efficiency: 0.71
      - type: cooling_coil
        name: DX Coil
        source: dx
        capacity: 20000
        cop: 3.5
        shr: 0.8
    zone_terminals:
      - zone: TestZone
"#;

    /// The test model with `overrides` applied.
    fn overridden(pairs: &[(&str, f64)]) -> Result<ModelInput, String> {
        let (mut tree, _) = crate::input::parse_model_tree(TEST_MODEL).unwrap();
        let overrides: HashMap<String, f64> =
            pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        apply_overrides(&mut tree, &overrides).map_err(|e| e.to_string())?;
        crate::input::parse_model_value(tree).map_err(|e| e.to_string())
    }

    #[test]
    fn test_apply_overrides_boiler_efficiency() {
        let model = overridden(&[("Boiler-1.efficiency", 0.95)]).unwrap();
        let PlantEquipmentInput::Boiler(boiler) = &model.plant_loops[0].supply_equipment[0] else {
            panic!("expected boiler")
        };
        assert!((boiler.efficiency - 0.95).abs() < 1e-10);
    }

    #[test]
    fn test_apply_overrides_zone_and_thermostat() {
        let model = overridden(&[
            ("TestZone.volume", 200.0),
            ("TestTstat.heating_setpoint", 22.0),
        ])
        .unwrap();
        assert!((model.zones[0].volume - 200.0).abs() < 1e-10);
        assert!((model.thermostats[0].heating_setpoint - 22.0).abs() < 1e-10);
    }

    #[test]
    fn test_apply_overrides_fan_and_coil() {
        let model = overridden(&[
            ("Supply Fan.impeller_efficiency", 0.89),
            ("DX Coil.cop", 4.5),
        ])
        .unwrap();
        let EquipmentInput::Fan(fan) = &model.air_loops[0].equipment[0] else {
            panic!("expected fan")
        };
        assert!((fan.impeller_efficiency - 0.89).abs() < 1e-10);
        let EquipmentInput::CoolingCoil(coil) = &model.air_loops[0].equipment[1] else {
            panic!("expected cooling coil")
        };
        assert!((coil.cop - 4.5).abs() < 1e-10);
    }

    /// Fields the old hand-written setters never covered now work too.
    #[test]
    fn test_apply_overrides_any_numeric_field() {
        let model = overridden(&[
            ("Boiler-1.design_outlet_temp", 70.0),
            ("simulation.timesteps_per_hour", 4.0),
        ])
        .unwrap();
        let PlantEquipmentInput::Boiler(boiler) = &model.plant_loops[0].supply_equipment[0] else {
            panic!("expected boiler")
        };
        assert!((boiler.design_outlet_temp - 70.0).abs() < 1e-10);
        assert_eq!(model.simulation.timesteps_per_hour, 4);
    }

    #[test]
    fn test_apply_overrides_misspelt_field_is_an_error() {
        let e = overridden(&[("Boiler-1.efficency", 0.95)]).unwrap_err();
        assert!(e.contains("efficency"), "{e}");
    }

    #[test]
    fn test_apply_overrides_component_not_found() {
        let e = overridden(&[("NonExistent.efficiency", 0.95)]).unwrap_err();
        assert!(e.contains("Component not found"), "{e}");
    }

    #[test]
    fn test_apply_overrides_invalid_key() {
        assert!(overridden(&[("no_dot_in_key", 0.95)]).is_err());
    }

    #[test]
    fn test_apply_overrides_ambiguous_name() {
        let mut tree: Value =
            serde_yaml::from_str("a:\n  - name: X\n    p: 1\nb:\n  - name: X\n    p: 2\n").unwrap();
        let overrides = HashMap::from([("X.p".to_string(), 3.0)]);
        let e = apply_overrides(&mut tree, &overrides).unwrap_err();
        assert!(
            matches!(e, ParametricError::AmbiguousComponent { .. }),
            "{e}"
        );
        // The object that already has the field wins.
        let overrides = HashMap::from([("X.q".to_string(), 3.0)]);
        let mut tree: Value =
            serde_yaml::from_str("a:\n  - name: X\n    p: 1\nb:\n  - name: X\n    q: 2\n").unwrap();
        apply_overrides(&mut tree, &overrides).unwrap();
        assert_eq!(tree["b"][0]["q"].as_f64(), Some(3.0));
    }

    #[test]
    fn test_sweep_expand_zip() {
        let mut parametric = ParametricInput {
            runs: vec![],
            sweeps: vec![
                SweepInput {
                    parameter: "Boiler-1.efficiency".to_string(),
                    values: Some(vec![0.75, 0.80, 0.85]),
                    range: None,
                },
                SweepInput {
                    parameter: "DX Coil.cop".to_string(),
                    values: Some(vec![3.0, 3.5, 4.0]),
                    range: None,
                },
            ],
            cross_product: false,
        };

        expand_sweeps(&mut parametric).unwrap();

        assert_eq!(parametric.runs.len(), 3);
        assert!(
            (parametric.runs[0]
                .overrides
                .get("Boiler-1.efficiency")
                .copied()
                .unwrap()
                - 0.75)
                .abs()
                < 1e-10
        );
        assert!(
            (parametric.runs[0]
                .overrides
                .get("DX Coil.cop")
                .copied()
                .unwrap()
                - 3.0)
                .abs()
                < 1e-10
        );
        assert!(
            (parametric.runs[2]
                .overrides
                .get("Boiler-1.efficiency")
                .copied()
                .unwrap()
                - 0.85)
                .abs()
                < 1e-10
        );
    }

    #[test]
    fn test_sweep_expand_cross_product() {
        let mut parametric = ParametricInput {
            runs: vec![],
            sweeps: vec![
                SweepInput {
                    parameter: "Boiler-1.efficiency".to_string(),
                    values: Some(vec![0.80, 0.90]),
                    range: None,
                },
                SweepInput {
                    parameter: "DX Coil.cop".to_string(),
                    values: Some(vec![3.0, 4.0, 5.0]),
                    range: None,
                },
            ],
            cross_product: true,
        };

        expand_sweeps(&mut parametric).unwrap();

        // 2 × 3 = 6 combinations
        assert_eq!(parametric.runs.len(), 6);
    }

    #[test]
    fn test_sweep_range_expansion() {
        let sweep = SweepInput {
            parameter: "Boiler-1.efficiency".to_string(),
            values: None,
            range: Some(crate::input::SweepRange {
                min: 0.75,
                max: 0.95,
                step: 0.05,
            }),
        };

        let values = sweep.resolve_values().unwrap();
        assert_eq!(values.len(), 5); // 0.75, 0.80, 0.85, 0.90, 0.95
        assert!((values[0] - 0.75).abs() < 1e-10);
        assert!((values[4] - 0.95).abs() < 1e-10);
    }

    #[test]
    fn test_sweep_zip_mismatched_lengths() {
        let mut parametric = ParametricInput {
            runs: vec![],
            sweeps: vec![
                SweepInput {
                    parameter: "Boiler-1.efficiency".to_string(),
                    values: Some(vec![0.75, 0.80]),
                    range: None,
                },
                SweepInput {
                    parameter: "DX Coil.cop".to_string(),
                    values: Some(vec![3.0, 3.5, 4.0]),
                    range: None,
                },
            ],
            cross_product: false,
        };

        let result = expand_sweeps(&mut parametric);
        assert!(result.is_err());
    }

    #[test]
    fn test_explicit_runs_before_sweeps() {
        let mut parametric = ParametricInput {
            runs: vec![ParametricRun {
                name: "baseline".to_string(),
                weather_file: None,
                overrides: HashMap::new(),
                includes: Vec::new(),
            }],
            sweeps: vec![SweepInput {
                parameter: "Boiler-1.efficiency".to_string(),
                values: Some(vec![0.80, 0.90]),
                range: None,
            }],
            cross_product: false,
        };

        expand_sweeps(&mut parametric).unwrap();

        // 1 explicit + 2 sweep = 3
        assert_eq!(parametric.runs.len(), 3);
        assert_eq!(parametric.runs[0].name, "baseline");
        assert!(parametric.runs[1].name.starts_with("sweep_"));
    }

    #[test]
    fn test_sweep_values_and_range_combined() {
        let sweep = SweepInput {
            parameter: "Boiler-1.efficiency".to_string(),
            values: Some(vec![0.70, 0.72]),
            range: Some(crate::input::SweepRange {
                min: 0.80,
                max: 0.90,
                step: 0.05,
            }),
        };

        let values = sweep.resolve_values().unwrap();
        // 2 explicit + 3 from range = 5
        assert_eq!(values.len(), 5);
        assert!((values[0] - 0.70).abs() < 1e-10);
        assert!((values[1] - 0.72).abs() < 1e-10);
        assert!((values[2] - 0.80).abs() < 1e-10);
        assert!((values[4] - 0.90).abs() < 1e-10);
    }

    #[test]
    fn test_sweep_yaml_parsing_range_only() {
        // Verify that YAML with only `range:` doesn't accidentally populate `values:`
        let yaml = r#"
simulation:
  timesteps_per_hour: 1
weather_files:
  - "test.epw"
parametrics:
  sweeps:
    - parameter: "Thermostat.heating_setpoint"
      range: { min: 20.0, max: 22.0, step: 1.0 }
"#;
        let model = crate::input::parse_model_yaml(yaml).expect("should parse");
        let parametric = model.parametrics.expect("should have parametrics");
        assert_eq!(parametric.sweeps.len(), 1);
        assert!(parametric.sweeps[0].values.is_none());
        assert!(parametric.sweeps[0].range.is_some());

        let values = parametric.sweeps[0].resolve_values().unwrap();
        assert_eq!(values.len(), 3); // 20.0, 21.0, 22.0
    }

    #[test]
    fn test_sweep_yaml_parsing_both() {
        let yaml = r#"
simulation:
  timesteps_per_hour: 1
weather_files:
  - "test.epw"
parametrics:
  sweeps:
    - parameter: "Thermostat.heating_setpoint"
      values: [18.0, 19.0]
      range: { min: 20.0, max: 22.0, step: 1.0 }
"#;
        let model = crate::input::parse_model_yaml(yaml).expect("should parse");
        let parametric = model.parametrics.expect("should have parametrics");
        let values = parametric.sweeps[0].resolve_values().unwrap();
        // 2 explicit + 3 from range = 5
        assert_eq!(values.len(), 5);
        assert!((values[0] - 18.0).abs() < 1e-10);
        assert!((values[4] - 22.0).abs() < 1e-10);
    }
}
