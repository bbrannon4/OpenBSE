//! `openbse uncertainty` end to end, and the guarantee that `!uncertain`
//! ranges never change a plain run.

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn weather() -> PathBuf {
    workspace_root().join("140_tests/weather/725650TYCST.epw")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("openbse_ua_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The example model with every `!uncertain { value: v, ... }` replaced by `v`.
fn strip_tags(yaml: &str) -> String {
    let mut out = String::new();
    let mut rest = yaml;
    while let Some(start) = rest.find("!uncertain {") {
        out.push_str(&rest[..start]);
        let end = start + rest[start..].find('}').unwrap() + 1;
        let tag = &rest[start..end];
        let v = tag.split("value:").nth(1).unwrap();
        out.push_str(v.split(',').next().unwrap().trim());
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn run(args: &[&std::ffi::OsStr]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_openbse"))
        .args(args)
        .output()
        .unwrap()
}

fn plain_run(model: &Path, out: &Path) {
    let o = run(&[
        model.as_os_str(),
        "-w".as_ref(),
        weather().as_os_str(),
        "-o".as_ref(),
        out.as_os_str(),
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// A plain run of a model with uncertain inputs is the run of the same model
/// with plain numbers, to the byte.
#[test]
fn plain_run_uses_base_values_only() {
    let dir = temp_dir("base");
    let yaml = std::fs::read_to_string(workspace_root().join("examples/uncertainty_analysis.yaml"))
        .unwrap();
    assert!(yaml.contains("!uncertain"));
    let plain = strip_tags(&yaml);
    assert!(!plain.contains("!uncertain"));
    std::fs::write(dir.join("tagged.yaml"), &yaml).unwrap();
    std::fs::write(dir.join("plain.yaml"), &plain).unwrap();

    plain_run(&dir.join("tagged.yaml"), &dir.join("a/tagged_results.csv"));
    plain_run(&dir.join("plain.yaml"), &dir.join("b/plain_results.csv"));

    for (a, b) in [
        ("a/tagged_results.csv", "b/plain_results.csv"),
        ("a/tagged_summary.csv", "b/plain_summary.csv"),
    ] {
        let a = std::fs::read(dir.join(a)).unwrap();
        let b = std::fs::read(dir.join(b)).unwrap();
        assert!(a == b, "a plain run must ignore the uncertain ranges");
    }
    // No analysis files from a plain run.
    assert!(!dir.join("a/tagged_uncertainty_runs.csv").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// One-at-a-time: 2n+1 rows, and the base row matches the plain run's annual total.
#[test]
fn oat_analysis_writes_a_row_per_run() {
    let dir = temp_dir("oat");
    let model = workspace_root().join("examples/uncertainty_analysis.yaml");
    let out = dir.join("m_results.csv");
    let o = run(&[
        "uncertainty".as_ref(),
        model.as_os_str(),
        "-w".as_ref(),
        weather().as_os_str(),
        "-o".as_ref(),
        out.as_os_str(),
        "--mode".as_ref(),
        "oat".as_ref(),
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    let runs =
        std::fs::read_to_string(dir.join("uncertainty_analysis_uncertainty_runs.csv")).unwrap();
    let lines: Vec<&str> = runs.lines().collect();
    let n_inputs = 6;
    assert_eq!(lines.len(), 1 + 2 * n_inputs + 1, "{runs}");
    let header: Vec<&str> = lines[0].split(',').collect();
    let total_col = header
        .iter()
        .position(|h| *h == "Total Site Energy [kWh]")
        .unwrap();
    let base: Vec<&str> = lines[1].split(',').collect();
    assert_eq!(base[0], "run_0000");
    assert_eq!(base[2], "ok");
    let base_total: f64 = base[total_col].parse().unwrap();
    assert!(lines[1..].iter().all(|l| l.split(',').nth(2) == Some("ok")));
    // No hourly CSVs unless asked for.
    assert!(!dir.join("uncertainty_analysis_uncertainty").exists());

    let summary =
        std::fs::read_to_string(dir.join("uncertainty_analysis_uncertainty_summary.csv")).unwrap();
    assert!(summary.contains("Status,complete"), "{summary}");
    assert!(summary.contains("Input Ranking (one-at-a-time swing)"));

    // The base run equals a plain run of the model.
    plain_run(&model, &dir.join("plain/m_results.csv"));
    let plain_summary =
        std::fs::read_to_string(dir.join("plain/uncertainty_analysis_summary.csv")).unwrap();
    let total_line = plain_summary
        .lines()
        .find(|l| l.starts_with("Total,"))
        .unwrap();
    let plain_total: f64 = total_line.rsplit(',').next().unwrap().parse().unwrap();
    assert!(
        (base_total - plain_total).abs() < 0.05,
        "analysis base {base_total} vs plain {plain_total}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn factorial_above_max_runs_is_refused_before_simulating() {
    let dir = temp_dir("fact");
    let model = workspace_root().join("examples/uncertainty_analysis.yaml");
    let out = dir.join("m_results.csv");
    let o = run(&[
        "uncertainty".as_ref(),
        model.as_os_str(),
        "-o".as_ref(),
        out.as_os_str(),
        "--mode".as_ref(),
        "factorial".as_ref(),
        "--max-runs".as_ref(),
        "100".as_ref(),
    ]);
    assert!(!o.status.success());
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("3^6 = 729"), "{stderr}");
    assert!(!dir
        .join("uncertainty_analysis_uncertainty_runs.csv")
        .exists());
    std::fs::remove_dir_all(&dir).ok();
}
