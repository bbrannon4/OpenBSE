//! Desktop shell for OpenBSE Simple Loads.
//!
//! The React UI does all the modelling; this side only does what a browser
//! can't: native open/save dialogs and running the bundled `openbse` engine.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;

/// Lines of engine output returned with a failed run.
const LOG_TAIL_LINES: usize = 40;

fn engine_file_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "openbse.exe"
    } else {
        "openbse"
    }
}

/// Locate the engine: bundled resource, next to the app, a repo `target/`
/// build (dev), then PATH.
fn find_openbse_binary(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let bin = engine_file_name();
    let mut candidates = Vec::new();
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(dir.join(bin));
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    if let Some(dir) = &exe_dir {
        candidates.push(dir.join(bin));
    }
    for start in [std::env::current_dir().ok(), exe_dir]
        .into_iter()
        .flatten()
    {
        for dir in start.ancestors() {
            for profile in ["release", "debug"] {
                candidates.push(dir.join("target").join(profile).join(bin));
            }
        }
    }
    if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
        return Ok(found);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        if let Some(found) = std::env::split_paths(&paths)
            .map(|d| d.join(bin))
            .find(|p| p.is_file())
        {
            return Ok(found);
        }
    }
    Err(format!(
        "Couldn't find the OpenBSE engine ({bin}). Reinstall Simple Loads, or build it with `cargo build --release -p openbse-cli`."
    ))
}

/// Run-folder names come from the project name; keep them to a safe file stem.
fn is_safe_stem(stem: &str) -> bool {
    !stem.is_empty()
        && !stem.starts_with('.')
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Resolve the optional weather file. Empty means "no weather file": design
/// loads then run from the entered design conditions alone.
fn resolve_weather(weather: &str, base_dir: Option<&str>) -> Result<Option<PathBuf>, String> {
    let weather = weather.trim();
    if weather.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(weather);
    let resolved = match (path.is_absolute(), base_dir) {
        (false, Some(base)) => Path::new(base).join(&path),
        _ => path,
    };
    if resolved.is_file() {
        Ok(Some(resolved))
    } else {
        Err(format!(
            "Weather file not found: {}. Use Browse… on the Project page to pick the EPW, or clear it.",
            resolved.display()
        ))
    }
}

fn log_tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunOutput {
    /// Contents of `<stem>_design_loads.json`
    json: String,
    json_name: String,
    log: String,
    folder: String,
    engine: String,
}

/// Write the model to `<app data>/runs/<stem>/` and run the engine on it.
#[tauri::command]
async fn run_simulation(
    app: tauri::AppHandle,
    yaml: String,
    stem: String,
    weather: String,
    base_dir: Option<String>,
) -> Result<RunOutput, String> {
    if !is_safe_stem(&stem) {
        return Err(format!("Invalid model name: {stem}"));
    }
    let engine = find_openbse_binary(&app)?;
    let weather = resolve_weather(&weather, base_dir.as_deref())?;
    let folder = app
        .path()
        .app_local_data_dir()
        .map_err(|e| e.to_string())?
        .join("runs")
        .join(&stem);
    tauri::async_runtime::spawn_blocking(move || {
        run_engine(&engine, &folder, &stem, &yaml, weather.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn run_engine(
    engine: &Path,
    folder: &Path,
    stem: &str,
    yaml: &str,
    weather: Option<&Path>,
) -> Result<RunOutput, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Couldn't create run folder: {e}"))?;
    let yaml_path = folder.join(format!("{stem}.yaml"));
    let json_name = format!("{stem}_design_loads.json");
    let json_path = folder.join(&json_name);
    std::fs::write(&yaml_path, yaml).map_err(|e| format!("Couldn't write the model: {e}"))?;
    // Stale results from an earlier run must never be mistaken for this run's.
    let _ = std::fs::remove_file(&json_path);

    let mut cmd = Command::new(engine);
    cmd.arg(&yaml_path).current_dir(folder);
    if let Some(weather) = weather {
        cmd.arg("-w").arg(weather);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("Couldn't start the engine ({}): {e}", engine.display()))?;

    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        return Err(format!(
            "The engine stopped with {}.\n\n{}",
            output.status,
            log_tail(&log)
        ));
    }
    let json = std::fs::read_to_string(&json_path).map_err(|e| {
        format!(
            "The run finished but {json_name} wasn't written ({e}).\n\n{}",
            log_tail(&log)
        )
    })?;
    Ok(RunOutput {
        json,
        json_name,
        log,
        folder: folder.display().to_string(),
        engine: engine.display().to_string(),
    })
}

#[tauri::command]
fn engine_path(app: tauri::AppHandle) -> Result<String, String> {
    find_openbse_binary(&app).map(|p| p.display().to_string())
}

/// Native save dialog; returns the chosen path, or `None` if cancelled.
#[tauri::command]
async fn save_text_file(
    app: tauri::AppHandle,
    file_name: String,
    contents: String,
    filter_name: String,
    extensions: Vec<String>,
    directory: Option<String>,
) -> Result<Option<String>, String> {
    let ext: Vec<&str> = extensions.iter().map(String::as_str).collect();
    let mut dialog = app
        .dialog()
        .file()
        .set_file_name(&file_name)
        .add_filter(&filter_name, &ext);
    if let Some(dir) = directory.filter(|d| Path::new(d).is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    let Some(path) = dialog.blocking_save_file() else {
        return Ok(None);
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, contents)
        .map_err(|e| format!("Couldn't save {}: {e}", path.display()))?;
    Ok(Some(path.display().to_string()))
}

#[derive(Serialize)]
struct OpenedFile {
    path: String,
    contents: String,
}

/// Native open dialog for a text file; returns `None` if cancelled.
#[tauri::command]
async fn open_text_file(
    app: tauri::AppHandle,
    filter_name: String,
    extensions: Vec<String>,
) -> Result<Option<OpenedFile>, String> {
    let ext: Vec<&str> = extensions.iter().map(String::as_str).collect();
    let Some(path) = app
        .dialog()
        .file()
        .add_filter(&filter_name, &ext)
        .blocking_pick_file()
    else {
        return Ok(None);
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    let contents = std::fs::read_to_string(&path)
        .map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    Ok(Some(OpenedFile {
        path: path.display().to_string(),
        contents,
    }))
}

/// Native file picker that only returns the path (e.g. the weather file).
#[tauri::command]
async fn pick_file(
    app: tauri::AppHandle,
    filter_name: String,
    extensions: Vec<String>,
) -> Result<Option<String>, String> {
    let ext: Vec<&str> = extensions.iter().map(String::as_str).collect();
    let picked = app
        .dialog()
        .file()
        .add_filter(&filter_name, &ext)
        .blocking_pick_file();
    picked
        .map(|p| p.into_path().map(|p| p.display().to_string()))
        .transpose()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    open::that(&path).map_err(|e| format!("Couldn't open {path}: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            run_simulation,
            engine_path,
            save_text_file,
            open_text_file,
            pick_file,
            open_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running OpenBSE Simple Loads");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_stems() {
        assert!(is_safe_stem("Office_Block-2.v1"));
        assert!(!is_safe_stem(""));
        assert!(!is_safe_stem(".."));
        assert!(!is_safe_stem("a/b"));
        assert!(!is_safe_stem("a\\b"));
    }

    #[test]
    fn weather_resolution() {
        let dir = std::env::temp_dir().join("sloads-weather-test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("w.epw"), "x").unwrap();
        let base = dir.display().to_string();
        assert!(resolve_weather("w.epw", Some(&base)).unwrap().is_some());
        assert!(resolve_weather("w.epw", None).is_err());
        assert_eq!(resolve_weather("  ", Some(&base)), Ok(None));
        let abs = dir.join("w.epw").display().to_string();
        assert!(resolve_weather(&abs, None).unwrap().is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tail_keeps_last_lines() {
        let log: String = (0..100).map(|i| format!("{i}\n")).collect();
        let tail = log_tail(&log);
        assert!(tail.starts_with("60"));
        assert!(tail.ends_with("99"));
    }

    /// End-to-end design-loads run against a real engine build. Run with e.g.
    /// `SLOADS_TEST_YAML=model.yaml [SLOADS_TEST_EPW=w.epw] cargo test -- --ignored`
    /// (needs `cargo build --release -p openbse-cli` at the repo root).
    #[test]
    #[ignore]
    fn runs_engine_end_to_end() {
        let yaml = std::fs::read_to_string(std::env::var("SLOADS_TEST_YAML").unwrap()).unwrap();
        let weather = std::env::var("SLOADS_TEST_EPW").ok().map(PathBuf::from);
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let engine = repo_root.join("target/release").join(engine_file_name());
        let folder = std::env::temp_dir().join("sloads-run-test");
        let out = run_engine(&engine, &folder, "e2e", &yaml, weather.as_deref()).unwrap();
        assert_eq!(out.json_name, "e2e_design_loads.json");
        let v: serde_json::Value = serde_json::from_str(&out.json).unwrap();
        assert!(!v["zones"].as_array().unwrap().is_empty());
        assert!(!v["conditions"]["cooling_days"]
            .as_array()
            .unwrap()
            .is_empty());

        let bad = run_engine(&engine, &folder, "e2e", "not: [valid", weather.as_deref());
        assert!(bad.is_err());
        std::fs::remove_dir_all(&folder).ok();
    }
}
