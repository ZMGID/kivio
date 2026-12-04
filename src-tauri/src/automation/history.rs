use std::fs;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};

use crate::atomic_file::atomic_write;

use super::state::AutomationRunState;
use super::storage::{automations_dir, validate_id};
use super::types::{AutomationRun, AutomationRunSummary};

const MAX_RUNS_PER_AUTOMATION: usize = 50;

pub(crate) fn delete_all(app: &AppHandle, automation_id: &str) -> Result<(), String> {
    validate_id(automation_id)?;
    let dir = automations_dir(app)?.join("runs").join(automation_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|err| format!("delete run history failed: {err}"))?;
    }
    Ok(())
}

fn runs_dir(app: &AppHandle, automation_id: &str) -> Result<PathBuf, String> {
    validate_id(automation_id)?;
    let dir = automations_dir(app)?.join("runs").join(automation_id);
    fs::create_dir_all(&dir).map_err(|err| format!("create runs dir failed: {err}"))?;
    Ok(dir)
}

fn run_path(app: &AppHandle, automation_id: &str, run_id: &str) -> Result<PathBuf, String> {
    validate_id(run_id)?;
    Ok(runs_dir(app, automation_id)?.join(format!("{run_id}.json")))
}

pub(crate) fn write_run(app: &AppHandle, run: &AutomationRun) -> Result<(), String> {
    write_run_in(&runs_dir(app, &run.automation_id)?, run)
}

pub(super) fn write_run_in(dir: &Path, run: &AutomationRun) -> Result<(), String> {
    validate_id(&run.id)?;
    let path = dir.join(format!("{}.json", run.id));
    let new_run = !path.exists();
    let json = serde_json::to_string_pretty(run).map_err(|err| err.to_string())?;
    atomic_write(&path, &json, "automation run")?;
    if new_run {
        prune(dir)?;
    }
    Ok(())
}

fn prune(dir: &Path) -> Result<(), String> {
    let mut summaries = list_in(dir, |_, run| run)?;
    if summaries.len() <= MAX_RUNS_PER_AUTOMATION {
        return Ok(());
    }
    summaries.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let extra = summaries.len() - MAX_RUNS_PER_AUTOMATION;
    for summary in summaries.into_iter().take(extra) {
        validate_id(&summary.id)?;
        let path = dir.join(format!("{}.json", summary.id));
        let _ = fs::remove_file(path);
    }
    Ok(())
}

pub(crate) fn list(
    app: &AppHandle,
    automation_id: &str,
) -> Result<Vec<AutomationRunSummary>, String> {
    let dir = runs_dir(app, automation_id)?;
    let state = app.state::<crate::state::AppState>();
    list_for_display(&dir, automation_id, &state.automation_runs)
}

/// Read-only peek at the newest run summary without creating an empty `runs/<id>` directory.
pub(crate) fn latest_summary(app: &AppHandle, automation_id: &str) -> Option<AutomationRunSummary> {
    if validate_id(automation_id).is_err() {
        return None;
    }
    let dir = automations_dir(app).ok()?.join("runs").join(automation_id);
    if !dir.is_dir() {
        return None;
    }
    let state = app.state::<crate::state::AppState>();
    list_for_display(&dir, automation_id, &state.automation_runs)
        .ok()?
        .into_iter()
        .next()
}

fn list_for_display(
    dir: &Path,
    automation_id: &str,
    runs: &AutomationRunState,
) -> Result<Vec<AutomationRunSummary>, String> {
    list_in(dir, |path, run| for_display(path, run, automation_id, runs))
}

fn list_in(
    dir: &Path,
    project: impl Fn(&Path, AutomationRun) -> AutomationRun,
) -> Result<Vec<AutomationRunSummary>, String> {
    let mut items = Vec::new();
    let entries = fs::read_dir(&dir).map_err(|err| format!("list runs failed: {err}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match read_run_file(&path) {
            Ok(run) => {
                let run = project(&path, run);
                items.push(AutomationRunSummary {
                    id: run.id,
                    origin: run.origin,
                    status: run.status,
                    started_at: run.started_at,
                    finished_at: run.finished_at,
                    error: run.error,
                });
            }
            Err(err) => eprintln!("skip automation run {}: {err}", path.display()),
        }
    }
    items.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(items)
}

pub(crate) fn get(
    app: &AppHandle,
    automation_id: &str,
    run_id: &str,
) -> Result<AutomationRun, String> {
    read_run_file(&run_path(app, automation_id, run_id)?)
}

pub(crate) fn get_for_display(
    app: &AppHandle,
    automation_id: &str,
    run_id: &str,
) -> Result<AutomationRun, String> {
    let path = run_path(app, automation_id, run_id)?;
    let run = read_run_file(&path)?;
    let state = app.state::<crate::state::AppState>();
    Ok(for_display(
        &path,
        run,
        automation_id,
        &state.automation_runs,
    ))
}

fn for_display(
    path: &Path,
    run: AutomationRun,
    automation_id: &str,
    runs: &AutomationRunState,
) -> AutomationRun {
    if run.status != "running" || runs.has_unfinished_run(automation_id, &run.id) {
        return run;
    }

    // The runner can persist a terminal snapshot and release its slot after our first read.
    let mut latest = read_run_file(path).unwrap_or(run);
    if latest.status == "running" {
        latest.status = "incomplete".into();
        for node in &mut latest.nodes {
            if node.status == "running" {
                node.status = "incomplete".into();
            }
        }
    }
    latest
}

pub(super) fn read_run_file(path: &Path) -> Result<AutomationRun, String> {
    let raw = fs::read_to_string(path).map_err(|err| format!("read run failed: {err}"))?;
    serde_json::from_str(&raw).map_err(|err| format!("parse run failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_run_replacement_leaves_no_uncommitted_files() {
        let dir = tempfile::tempdir().unwrap();
        let run = AutomationRun {
            id: "run".into(),
            automation_id: "automation".into(),
            origin: "manual".into(),
            status: "running".into(),
            started_at: "0000".into(),
            finished_at: None,
            error: None,
            nodes: vec![],
        };
        let blocked = dir.path().join("run.json");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("keep"), "existing data").unwrap();

        assert!(write_run_in(dir.path(), &run).is_err());
        assert_eq!(
            fs::read_to_string(blocked.join("keep")).unwrap(),
            "existing data"
        );
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries, [blocked]);
    }

    #[test]
    fn history_displays_lost_checkpoints_without_claiming_the_run_failed() {
        let dir = tempfile::tempdir().unwrap();
        let runs = AutomationRunState::default();
        let mut old = AutomationRun {
            id: "old".into(),
            automation_id: "automation".into(),
            origin: "manual".into(),
            status: "running".into(),
            started_at: "0001".into(),
            finished_at: None,
            error: None,
            nodes: vec![super::super::types::AutomationRunNode {
                node_id: "step".into(),
                node_type: "action.set".into(),
                status: "running".into(),
                input: None,
                result: None,
                output: None,
                error: None,
            }],
        };
        write_run_in(dir.path(), &old).unwrap();
        let mut active = old.clone();
        active.id = "new".into();
        active.started_at = "0002".into();
        runs.begin(&active.automation_id, &active.id, vec![])
            .unwrap();
        write_run_in(dir.path(), &active).unwrap();

        let displayed = list_for_display(dir.path(), &active.automation_id, &runs).unwrap();
        assert_eq!(displayed[0].status, "running");
        assert_eq!(displayed[1].status, "incomplete");
        assert_eq!(displayed[1].finished_at, None);
        assert_eq!(displayed[1].error, None);

        active.status = "success".into();
        active.finished_at = Some("0003".into());
        runs.update_history_fallback(&active, Some("disk full"));
        let displayed = list_for_display(dir.path(), &active.automation_id, &runs).unwrap();
        assert_eq!(displayed[0].status, "incomplete");
        assert_eq!(displayed[0].finished_at, None);
        assert!(runs.is_active(&active.automation_id, &active.id));
        assert_eq!(
            read_run_file(&dir.path().join("new.json")).unwrap().status,
            "running"
        );

        let path = dir.path().join("old.json");
        let stored = read_run_file(&path).unwrap();
        let detail = for_display(&path, stored, &old.automation_id, &runs);
        assert_eq!(detail.status, "incomplete");
        assert_eq!(detail.nodes[0].status, "incomplete");
        let stored = read_run_file(&path).unwrap();
        assert_eq!(stored.status, "running");
        assert_eq!(stored.nodes[0].status, "running");

        // A terminal record that lands between the history read and the active-slot
        // check is still shown with its actual result.
        old.status = "success".into();
        old.finished_at = Some("0003".into());
        write_run_in(dir.path(), &old).unwrap();
        let detail = for_display(&path, stored, &old.automation_id, &runs);
        assert_eq!(detail.status, "success");
        assert_eq!(detail.finished_at.as_deref(), Some("0003"));
    }

    #[test]
    fn checkpoints_do_not_prune_and_new_runs_keep_the_retention_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = Vec::new();
        for i in 0..=MAX_RUNS_PER_AUTOMATION {
            let run = AutomationRun {
                id: uuid::Uuid::new_v4().to_string(),
                automation_id: uuid::Uuid::new_v4().to_string(),
                origin: "manual".into(),
                status: "success".into(),
                started_at: format!("{i:04}"),
                finished_at: None,
                error: None,
                nodes: vec![],
            };
            fs::write(
                dir.path().join(format!("{}.json", run.id)),
                serde_json::to_vec(&run).unwrap(),
            )
            .unwrap();
            records.push(run);
        }
        let current = records.last().unwrap();
        write_run_in(dir.path(), current).unwrap();
        assert_eq!(
            list_in(dir.path(), |_, run| run).unwrap().len(),
            MAX_RUNS_PER_AUTOMATION + 1,
            "a node checkpoint must not scan and prune unrelated run history"
        );
        let mut next = current.clone();
        next.id = uuid::Uuid::new_v4().to_string();
        next.started_at = "9999".into();
        write_run_in(dir.path(), &next).unwrap();
        let retained = list_in(dir.path(), |_, run| run).unwrap();
        assert_eq!(retained.len(), MAX_RUNS_PER_AUTOMATION);
        assert_eq!(retained[0].id, next.id);
        assert!(!dir.path().join(format!("{}.json", records[0].id)).exists());
        assert_eq!(
            read_run_file(&dir.path().join(format!("{}.json", current.id)))
                .unwrap()
                .id,
            current.id
        );
    }
}
