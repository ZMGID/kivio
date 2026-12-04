use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use super::types::{ActiveAutomationRun, AutomationRun};

const DEFAULT_MAX_CONCURRENT_RUNS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BeginRunError {
    AlreadyRunning,
    AtCapacity { max: usize },
}

impl fmt::Display for BeginRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => formatter.write_str("automation is already running"),
            Self::AtCapacity { max } => {
                write!(
                    formatter,
                    "too many automations running concurrently (max {max})"
                )
            }
        }
    }
}

#[derive(Debug)]
struct ActiveRun {
    id: String,
    history_fallback: Option<Arc<ActiveAutomationRun>>,
    agent_nodes: Vec<String>,
    cancelled: bool,
}

/// One slot owns one invocation, including the agent workspaces it may cancel.
#[derive(Debug)]
pub(crate) struct AutomationRunState {
    max_concurrent: usize,
    active: Mutex<HashMap<String, ActiveRun>>,
}

impl Default for AutomationRunState {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONCURRENT_RUNS)
    }
}

impl AutomationRunState {
    #[cfg(test)]
    fn with_capacity(max_concurrent: usize) -> Self {
        Self::new(max_concurrent)
    }

    fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            active: Mutex::default(),
        }
    }

    fn active(&self) -> MutexGuard<'_, HashMap<String, ActiveRun>> {
        self.active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn begin(
        &self,
        automation_id: &str,
        run_id: &str,
        agent_nodes: Vec<String>,
    ) -> Result<(), BeginRunError> {
        let mut active = self.active();
        if active.contains_key(automation_id) {
            return Err(BeginRunError::AlreadyRunning);
        }
        if active.len() >= self.max_concurrent {
            return Err(BeginRunError::AtCapacity {
                max: self.max_concurrent,
            });
        }
        active.insert(
            automation_id.to_owned(),
            ActiveRun {
                id: run_id.to_owned(),
                history_fallback: None,
                agent_nodes,
                cancelled: false,
            },
        );
        Ok(())
    }

    pub(super) fn active_run(
        &self,
        automation_id: &str,
    ) -> Option<(String, Option<Arc<ActiveAutomationRun>>)> {
        let slots = self.active();
        let active = slots.get(automation_id)?;
        Some((active.id.clone(), active.history_fallback.clone()))
    }

    pub(super) fn update_history_fallback(&self, record: &AutomationRun, error: Option<&str>) {
        let fallback = error.map(|detail| {
            Arc::new(ActiveAutomationRun {
                record: record.clone(),
                history_error: Some(detail.to_owned()),
            })
        });
        if let Some(active) = self.active().get_mut(&record.automation_id) {
            if active.id == record.id {
                active.history_fallback = fallback;
            }
        }
    }

    pub(crate) fn is_active(&self, automation_id: &str, run_id: &str) -> bool {
        self.active()
            .get(automation_id)
            .is_some_and(|run| run.id == run_id)
    }

    pub(super) fn has_unfinished_run(&self, automation_id: &str, run_id: &str) -> bool {
        self.active().get(automation_id).is_some_and(|active| {
            active.id == run_id
                && active
                    .history_fallback
                    .as_ref()
                    .is_none_or(|fallback| fallback.record.status == "running")
        })
    }

    pub(crate) fn active_automation_ids(&self) -> Vec<String> {
        self.active().keys().cloned().collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.active().is_empty()
    }

    pub(crate) fn cancel(
        &self,
        automation_id: &str,
        expected_run: Option<&str>,
        stop_agents: impl FnOnce(&[String]),
    ) {
        let mut active = self.active();
        let Some(run) = active.get_mut(automation_id) else {
            return;
        };
        if expected_run.is_some_and(|id| id != run.id) {
            return;
        }
        run.cancelled = true;
        // Signal the admitted graph's workspaces before a successor can acquire its slot.
        stop_agents(&run.agent_nodes);
    }

    pub(crate) fn is_cancelled(&self, run_id: &str) -> bool {
        self.active()
            .values()
            .any(|run| run.id == run_id && run.cancelled)
    }

    pub(crate) fn finish(&self, automation_id: &str, run_id: &str) {
        let mut active = self.active();
        if active
            .get(automation_id)
            .is_some_and(|run| run.id == run_id)
        {
            active.remove(automation_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_rejects_duplicates_and_capacity_atomically() {
        let runs = AutomationRunState::with_capacity(2);
        assert!(runs.begin("a", "run-a", vec![]).is_ok());
        assert_eq!(
            runs.begin("a", "run-a-duplicate", vec![]),
            Err(BeginRunError::AlreadyRunning)
        );
        assert!(runs.begin("b", "run-b", vec![]).is_ok());
        assert_eq!(
            runs.begin("c", "run-c", vec![]),
            Err(BeginRunError::AtCapacity { max: 2 })
        );
        assert_eq!(
            runs.active_run("a").map(|(id, _)| id).as_deref(),
            Some("run-a")
        );
        assert!(runs.is_active("b", "run-b"));
        assert_eq!(runs.active_automation_ids().len(), 2);
    }

    #[test]
    fn cancellation_belongs_to_the_admitted_run_and_its_graph() {
        let runs = AutomationRunState::with_capacity(1);
        runs.begin("a", "run-a", vec!["agent".into()]).unwrap();

        runs.cancel("a", Some("stale"), |_| {
            panic!("stale owner cancelled a successor")
        });
        assert!(!runs.is_cancelled("run-a"));
        runs.cancel("a", Some("run-a"), |nodes| assert_eq!(nodes, ["agent"]));
        assert!(runs.is_cancelled("run-a"));

        runs.finish("a", "run-a");
        assert!(runs.active_run("a").is_none());
        assert!(!runs.is_cancelled("run-a"));
        assert!(runs.is_empty());
    }

    #[test]
    fn active_run_preserves_unsaved_results_until_history_recovers_or_the_run_finishes() {
        let runs = AutomationRunState::default();
        let record: AutomationRun = serde_json::from_value(serde_json::json!({
            "id": "current",
            "automationId": "automation",
            "origin": "manual",
            "status": "running",
            "startedAt": "0001",
            "nodes": [{"nodeId": "set", "nodeType": "action.set", "status": "success", "output": "result"}]
        }))
        .unwrap();
        runs.begin(&record.automation_id, &record.id, vec![])
            .unwrap();
        let (_, fallback) = runs.active_run(&record.automation_id).unwrap();
        assert!(fallback.is_none());

        runs.update_history_fallback(&record, Some("disk full"));
        let (_, fallback) = runs.active_run(&record.automation_id).unwrap();
        let snapshot = serde_json::to_value(&*fallback.unwrap()).unwrap();
        assert_eq!(snapshot["historyError"], "disk full");
        assert_eq!(snapshot["status"], "running");
        assert_eq!(snapshot["nodes"][0]["output"], "result");

        let mut old = record.clone();
        old.id = "old".into();
        runs.update_history_fallback(&old, None);
        let (_, fallback) = runs.active_run(&record.automation_id).unwrap();
        assert_eq!(fallback.unwrap().record.id, "current");

        runs.update_history_fallback(&record, None);
        let (_, fallback) = runs.active_run(&record.automation_id).unwrap();
        assert!(fallback.is_none());
        runs.update_history_fallback(&record, Some("disk full"));
        runs.finish(&record.automation_id, &record.id);
        assert!(runs.active_run(&record.automation_id).is_none());
    }

    #[test]
    fn stale_finish_does_not_remove_a_different_active_run() {
        let runs = AutomationRunState::with_capacity(1);
        runs.begin("a", "current", vec![]).unwrap();

        runs.finish("a", "stale");

        assert_eq!(
            runs.active_run("a").map(|(id, _)| id).as_deref(),
            Some("current")
        );
    }
}
