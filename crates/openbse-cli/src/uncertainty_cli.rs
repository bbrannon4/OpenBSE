//! `openbse uncertainty`: run an analysis design over the model's `!uncertain`
//! inputs and write its results table and summary.

use crate::{simulate_model, RunContext, UncertaintyArgs};
use anyhow::{Context, Result};
use log::{info, warn};
use openbse_io::input::{parse_model_tree, parse_model_value};
use openbse_io::output::{write_csv, SummaryReport};
use openbse_io::uncertainty::{
    self, rank_inputs, stats, AnalysisFiles, Design, Mode, RunCase, UncertaintySettings,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Outputs echoed to the console at the end; every output is in the files.
const CONSOLE_OUTPUTS: [&str; 4] = [
    "Total Site Energy [kWh]",
    "Total Electric [kWh]",
    "Total Gas [kWh]",
    "Unmet Hours [h]",
];

/// Number of `!uncertain` inputs in the model text (0 if it can't be parsed).
pub(crate) fn count_uncertain(yaml: &str) -> usize {
    if !uncertainty::mentions_tag(yaml) {
        return 0;
    }
    parse_model_tree(yaml).map(|(_, i)| i.len()).unwrap_or(0)
}

/// Command-line flags override the model's `uncertainty:` settings.
fn merge_flags(mut s: UncertaintySettings, a: &UncertaintyArgs) -> UncertaintySettings {
    if let Some(m) = a.mode {
        s.mode = m;
    }
    if a.samples.is_some() {
        s.samples = a.samples;
    }
    if a.seed.is_some() {
        s.seed = a.seed;
    }
    if a.max_runs.is_some() {
        s.max_runs = a.max_runs;
    }
    if a.block_size.is_some() {
        s.block_size = a.block_size;
    }
    s.hourly_csv |= a.hourly;
    s
}

/// First Ctrl-C: stop after the current run. Second: exit at once. Finished
/// runs are on disk either way.
fn install_ctrlc() -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let installed = ctrlc::set_handler(move || {
        if flag.swap(true, Ordering::SeqCst) {
            eprintln!("\nStopped. Every finished run is in the results table.");
            std::process::exit(130);
        }
        eprintln!("\nStopping after the current run (press Ctrl-C again to stop now)...");
    });
    if let Err(e) = installed {
        warn!("Ctrl-C will stop at once instead of after the current run: {e}");
    }
    cancel
}

pub(crate) fn run(
    ctx: &RunContext,
    yaml: &str,
    settings: UncertaintySettings,
    args: &UncertaintyArgs,
) -> Result<()> {
    let settings = merge_flags(settings, args);
    let (base_tree, inputs) = parse_model_tree(yaml)
        .with_context(|| format!("Failed to parse model from {}", ctx.input.display()))?;
    let design = Design::new(inputs, &settings)?;
    uncertainty::check_integer_fields(&base_tree, &design.inputs)?;

    info!(
        "Uncertainty analysis: mode {}, {} uncertain input(s), {}",
        design.mode,
        design.inputs.len(),
        match design.total_runs() {
            Some(t) => format!("{t} runs"),
            None => format!(
                "Latin hypercube blocks of {} until Ctrl-C",
                design.block_size
            ),
        }
    );
    if design.mode == Mode::Lhs {
        info!("  seed {}", design.seed);
    }
    for i in &design.inputs {
        info!(
            "  {:<40} base {} in [{}, {}] ({})",
            i.label, i.base, i.min, i.max, i.distribution
        );
    }

    let names = SummaryReport::annual_metric_names();
    let mut files = AnalysisFiles::create(ctx.output_dir, ctx.input_stem, &design, &names)
        .with_context(|| format!("Failed to create results in {}", ctx.output_dir.display()))?;
    let hourly_dir = ctx
        .output_dir
        .join(format!("{}_uncertainty", ctx.input_stem));
    if design.hourly_csv {
        std::fs::create_dir_all(&hourly_dir)
            .with_context(|| format!("Failed to create {}", hourly_dir.display()))?;
    }
    let cancel = install_ctrlc();
    let total = design
        .total_runs()
        .map(|t| t.to_string())
        .unwrap_or_else(|| "∞".into());

    let outcome = uncertainty::run_analysis(&design, &names, &cancel, Some(&mut files), |run| {
        info!(
            "Uncertainty run {}/{}: {}",
            run.index + 1,
            total,
            run.describe(&design.inputs)
        );
        let simulate = || -> Result<Vec<f64>> {
            let mut tree = base_tree.clone();
            design.apply(&mut tree, &run.values)?;
            let mut model = parse_model_value(tree)?;
            // The annual end uses come from the summary report; it changes no physics.
            model.summary_report = true;
            model.parametrics = None;
            let out = simulate_model(ctx, Some(&run.name()), model)?;
            if design.hourly_csv {
                let path = hourly_dir.join(format!("{}.csv", run.name()));
                write_csv(&out.results, &path)
                    .with_context(|| format!("Failed to write {}", path.display()))?;
            }
            let summary = out.summary.context("the run produced no summary report")?;
            Ok(summary.annual_metrics())
        };
        simulate().map_err(|e| {
            warn!("Run {} failed: {e:#}", run.name());
            format!("{e:#}")
        })
    })?;

    if let Some(reason) = &outcome.stop_reason {
        warn!("Stopped early: {reason}");
    }
    report(&design, &names, &outcome);
    info!("Results table: {}", files.runs_path.display());
    info!("Summary: {}", files.summary_path.display());
    info!("OpenBSE finished");
    Ok(())
}

/// A short console summary of the headline outputs and the top-ranked inputs.
fn report(design: &Design, names: &[String], outcome: &uncertainty::AnalysisOutcome) {
    let ok: Vec<_> = outcome
        .records
        .iter()
        .filter_map(|r| r.outputs.as_ref().ok().map(|o| (&r.run, o)))
        .collect();
    let failed = outcome.records.len() - ok.len();
    info!(
        "{} run(s) finished{}{}",
        ok.len(),
        if failed > 0 {
            format!(", {failed} failed")
        } else {
            String::new()
        },
        if outcome.stopped_early {
            " (stopped early)"
        } else {
            ""
        }
    );
    for label in CONSOLE_OUTPUTS {
        let Some(k) = names.iter().position(|n| n == label) else {
            continue;
        };
        let ys: Vec<f64> = ok
            .iter()
            .filter(|(run, _)| design.mode != Mode::Lhs || run.case != RunCase::Base)
            .map(|(_, o)| o[k])
            .collect();
        let Some(st) = stats(&ys) else { continue };
        if st.max == 0.0 && st.min == 0.0 {
            continue;
        }
        let base = ok
            .iter()
            .find(|(run, _)| run.case == RunCase::Base)
            .map(|(_, o)| format!("{:.1}", o[k]))
            .unwrap_or_else(|| "-".into());
        info!(
            "  {label:<26} base {base}  min {:.1}  P5 {:.1}  P50 {:.1}  P95 {:.1}  max {:.1}",
            st.min, st.p5, st.p50, st.p95, st.max
        );
        if label == CONSOLE_OUTPUTS[0] {
            for (rank, r) in rank_inputs(design, &outcome.records, k)
                .iter()
                .take(3)
                .enumerate()
            {
                info!(
                    "    #{} {} ({} {:.3})",
                    rank + 1,
                    design.inputs[r.input].label,
                    if design.mode == Mode::Lhs {
                        "Spearman rho"
                    } else {
                        "effect, kWh"
                    },
                    r.effect
                );
            }
        }
    }
}
