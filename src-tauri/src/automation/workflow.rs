use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use super::{
    history, runner, storage,
    types::{Automation, AutomationRun, AutomationRunNode, NodeOutput, SCHEMA_VERSION},
    validate,
};
use crate::{chat::storage::atomic_write_bytes, state::AppState};

pub(crate) const NAME: &str = "kivio_workflow";
const MAX_RUNS: usize = 64;
const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const DEFINITION_PREFIX: &str = "workflow/";
static MUTATION: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, Serialize)]
struct Workflows {
    entries: BTreeMap<String, Value>,
    runs: Vec<Run>,
    buffered: Vec<BufferedSignal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    graph: Automation,
    wait: Option<Wait>,
    tag: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    name: String,
    channel: Option<String>,
    question: Option<Question>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Question {
    kind: String,
    prompt: String,
    choices: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Run {
    id: String,
    workflow: String,
    idempotency_key: String,
    created_at: String,
    graph: Automation,
    input: Value,
    wait: Option<Wait>,
    tag: Option<String>,
    subject: Option<String>,
    signal: Option<Signal>,
    phase: Phase,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Phase {
    Waiting,
    Ready {
        attempt: String,
        error: Option<String>,
        #[serde(default)]
        resume_from: Option<String>,
    },
    Cancelled {
        reason: Option<String>,
        attempt: Option<String>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
struct Signal {
    id: String,
    value: Value,
}

#[derive(Deserialize, Serialize)]
struct BufferedSignal {
    workflow: String,
    channel: String,
    signal: Signal,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Start {
        workflow: String,
        idempotency_key: String,
        #[serde(default)]
        input: Value,
        subject: Option<String>,
    },
    List {
        status: Option<String>,
        tag: Option<String>,
        subject: Option<String>,
    },
    Read {
        run_id: String,
    },
    Questions {
        kind: Option<String>,
    },
    Store {
        key: Option<String>,
    },
    StoreSet {
        key: String,
        value: Value,
    },
    StoreDelete {
        key: String,
    },
    Signal {
        run_id: Option<String>,
        wait: Option<String>,
        workflow: Option<String>,
        channel: Option<String>,
        signal_id: Option<String>,
        value: Value,
    },
    Withdraw {
        run_id: String,
        wait: String,
        reason: Option<String>,
    },
    Resume {
        run_id: String,
    },
    Cancel {
        run_id: String,
        reason: Option<String>,
    },
}

pub(crate) fn definition() -> Value {
    let name = json!({"type":"string","minLength":1,"maxLength":128,"pattern":"\\S"});
    json!({
        "name": NAME,
        "description": "Manage durable workflows in this conversation. Store a named workflow with store_set, key workflow/<name>, value {graph, wait?, tag?}. graph uses trigger.manual, action.set, logic.if, logic.switch and logic.delay. wait has name, optional channel and optional question {kind,prompt,choices}. Start with workflow and idempotency_key. List/read runs, questions, or store entries by key prefix. Signal by run_id and wait or by workflow and channel. Use value {choice,reason?} for a question. Withdraw continues with no answer. Resume retries the first unfinished graph step. Graph templates receive json.input.request and json.input.signal. hooks lists live trigger grants. hook_create and hook_revoke use workflow. Creation returns a loopback POST URL after one-time approval.",
        "inputSchema": {
            "type":"object",
            "required":["action"],
            "additionalProperties":false,
            "properties":{
                "action":{"type":"string","enum":["start","list","read","questions","store","store_set","store_delete","signal","withdraw","resume","cancel","hooks","hook_create","hook_revoke"]},
                "workflow":name, "idempotency_key":name, "input":{}, "status":name,
                "tag":name, "subject":name, "kind":name,
                "run_id":name, "wait":name, "channel":name, "signal_id":name,
                "key":{"type":"string","maxLength":128}, "value":{},
                "reason":{"type":"string","maxLength":2000}
            }
        },
        "annotations":{"readOnlyHint":false,"destructiveHint":true}
    })
}

pub(crate) fn writes(arguments: &Value) -> bool {
    !matches!(
        arguments["action"].as_str(),
        Some("list" | "read" | "questions" | "store")
    )
}

fn path_for(dir: &Path, source: &str) -> PathBuf {
    let name = format!("{:x}.json", Sha256::digest(source.as_bytes()));
    dir.join(name)
}

fn load(path: &Path) -> Result<Workflows, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Workflows::default())
        }
        Err(error) => return Err(format!("Could not read workflow state: {error}")),
    };
    if bytes.len() > MAX_BYTES {
        return Err("Workflow state exceeds the storage limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("Invalid workflow state: {error}"))
}

fn save(path: &Path, workflows: &Workflows) -> Result<(), String> {
    let bytes = serde_json::to_vec(workflows).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("Workflow storage is full".into());
    }
    atomic_write_bytes(path, &bytes, "workflow state")
}

pub(crate) fn dispatch(app: &AppHandle, source: &str, arguments: Value) -> Result<Value, String> {
    let changed = writes(&arguments);
    let result = dispatch_at(app, &workflow_path(app, source)?, arguments)?;
    if changed {
        let _ = app.emit("thread-workflows-changed", source);
    }
    Ok(result)
}

fn workflow_path(app: &AppHandle, source: &str) -> Result<PathBuf, String> {
    Ok(path_for(
        &storage::automations_dir(app)?.join("workflows"),
        source,
    ))
}

fn definition_revision(workflows: &Workflows, workflow: &str) -> Result<String, String> {
    let value = workflows
        .entries
        .get(&format!("{DEFINITION_PREFIX}{workflow}"))
        .ok_or("Unknown workflow name")?;
    Ok(format!("{:x}", Sha256::digest(value.to_string())))
}

pub(crate) fn hook_revision(
    app: &AppHandle,
    source: &str,
    workflow: &str,
) -> Result<String, String> {
    definition_revision(&load(&workflow_path(app, source)?)?, workflow)
}

pub(crate) fn start_from_hook(
    app: &AppHandle,
    source: &str,
    workflow: &str,
    revision: &str,
    idempotency_key: &str,
    input: Value,
) -> Result<Value, String> {
    check_name(idempotency_key)?;
    let result = dispatch_checked(
        app,
        &workflow_path(app, source)?,
        json!({
            "action":"start","workflow":workflow,"idempotency_key":idempotency_key,"input":input,
        }),
        Some((workflow, revision)),
    )?;
    let _ = app.emit("thread-workflows-changed", source);
    Ok(result)
}

trait WorkflowExecution {
    fn enqueue(
        &self,
        graph: Automation,
        attempt: String,
        input: NodeOutput,
        completed: Vec<AutomationRunNode>,
    ) -> Result<(), String>;
    fn result(&self, id: &str, attempt: &str) -> Option<AutomationRun>;
    fn is_running(&self, id: &str, attempt: &str) -> bool;
    fn cancel(&self, id: &str) -> Result<(), String>;
}

impl WorkflowExecution for AppHandle {
    fn enqueue(
        &self,
        graph: Automation,
        attempt: String,
        input: NodeOutput,
        completed: Vec<AutomationRunNode>,
    ) -> Result<(), String> {
        runner::enqueue_workflow(self.clone(), graph, attempt, input, completed).map(|_| ())
    }

    fn result(&self, id: &str, attempt: &str) -> Option<AutomationRun> {
        history::get(self, id, attempt).ok()
    }

    fn is_running(&self, id: &str, attempt: &str) -> bool {
        self.state::<AppState>()
            .automation_runs
            .is_active(id, attempt)
    }

    fn cancel(&self, id: &str) -> Result<(), String> {
        runner::cancel(self, id)
    }
}

fn dispatch_at(
    app: &impl WorkflowExecution,
    path: &Path,
    arguments: Value,
) -> Result<Value, String> {
    dispatch_checked(app, path, arguments, None)
}

fn dispatch_checked(
    app: &impl WorkflowExecution,
    path: &Path,
    arguments: Value,
    required_revision: Option<(&str, &str)>,
) -> Result<Value, String> {
    let action: Action = serde_json::from_value(arguments)
        .map_err(|error| format!("Invalid workflow arguments: {error}"))?;
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let mut workflows = load(path)?;
    if let Some((workflow, expected)) = required_revision {
        if definition_revision(&workflows, workflow)?.as_str() != expected {
            return Err("The workflow definition changed after hook approval".into());
        }
    }

    match action {
        Action::Start {
            workflow,
            idempotency_key,
            input,
            subject,
        } => {
            if let Some(run) = workflows
                .runs
                .iter()
                .find(|run| run.workflow == workflow && run.idempotency_key == idempotency_key)
            {
                return Ok(read_run(app, run));
            }
            check_value_size(&input)?;
            if workflows.runs.len() >= MAX_RUNS {
                return Err("This conversation has reached its workflow run limit".into());
            }
            let mut definition = parse_definition(
                workflows
                    .entries
                    .get(&format!("{DEFINITION_PREFIX}{workflow}"))
                    .ok_or("Unknown workflow name")?,
            )?;
            let id = format!("workflow-{}", Uuid::new_v4());
            definition.graph.id = id.clone();
            let mut run = Run {
                id,
                workflow,
                idempotency_key,
                created_at: chrono::Utc::now().to_rfc3339(),
                graph: definition.graph,
                input,
                wait: definition.wait,
                tag: definition.tag,
                subject,
                signal: None,
                phase: Phase::Waiting,
            };
            if let Some(index) = workflows.buffered.iter().position(|pending| {
                pending.workflow == run.workflow
                    && run.wait.as_ref().is_some_and(|wait| {
                        wait.channel.as_deref() == Some(pending.channel.as_str())
                            && check_question_answer(wait, &pending.signal.value).is_ok()
                    })
            }) {
                run.deliver(workflows.buffered[index].signal.clone())?;
                workflows.buffered.remove(index);
            } else if run.wait.is_none() {
                run.ready(None);
            }
            let index = workflows.runs.len();
            workflows.runs.push(run);
            commit_and_launch(app, path, &mut workflows, index)
        }
        Action::List {
            status,
            tag,
            subject,
        } => {
            let runs = workflows
                .runs
                .iter()
                .rev()
                .filter(|run| tag.as_ref().is_none_or(|tag| run.tag.as_ref() == Some(tag)))
                .filter(|run| {
                    subject
                        .as_ref()
                        .is_none_or(|subject| run.subject.as_ref() == Some(subject))
                })
                .map(|run| run_summary(run, &attempt_snapshot(app, run)))
                .filter(|run| {
                    status
                        .as_deref()
                        .is_none_or(|status| run["status"] == status)
                })
                .collect::<Vec<_>>();
            Ok(json!({"runs": runs}))
        }
        Action::Read { run_id } => Ok(read_run(app, workflows.get(&run_id)?)),
        Action::Questions { kind } => {
            let questions = workflows
                .runs
                .iter()
                .filter_map(|run| {
                    if !matches!(run.phase, Phase::Waiting) {
                        return None;
                    }
                    let wait = run.wait.as_ref()?;
                    let question = wait.question.as_ref()?;
                    kind.as_deref().is_none_or(|kind| kind == question.kind).then(|| json!({
                    "run_id":run.id, "workflow":run.workflow, "wait":wait.name,
                    "kind":question.kind, "prompt":question.prompt, "choices":question.choices,
                }))
                })
                .collect::<Vec<_>>();
            Ok(json!({"questions": questions}))
        }
        Action::Store { key } => Ok(workflows.entries(key.as_deref().unwrap_or_default())),
        Action::StoreSet { key, value } => {
            check_key(&key)?;
            check_value_size(&value)?;
            if let Some(name) = key.strip_prefix(DEFINITION_PREFIX) {
                check_name(name)?;
                parse_definition(&value)?;
            }
            if workflows.entries.len() >= MAX_ENTRIES && !workflows.entries.contains_key(&key) {
                return Err("This conversation has reached its workflow store limit".into());
            }
            workflows.entries.insert(key.clone(), value);
            save(path, &workflows)?;
            Ok(workflows.entries(&key))
        }
        Action::StoreDelete { key } => {
            check_key(&key)?;
            workflows.entries.remove(&key);
            if let Some(workflow) = key.strip_prefix(DEFINITION_PREFIX) {
                workflows
                    .buffered
                    .retain(|pending| pending.workflow != workflow);
            }
            save(path, &workflows)?;
            Ok(workflows.entries(&key))
        }
        Action::Signal {
            run_id,
            wait,
            workflow,
            channel,
            signal_id,
            value,
        } => {
            check_value_size(&value)?;
            let signal = Signal {
                id: signal_id.unwrap_or_else(|| Uuid::new_v4().to_string()),
                value,
            };
            let index = match (run_id, wait, workflow, channel) {
                (Some(id), Some(wait), None, None) => {
                    let index = workflows.index(&id)?;
                    let run = &workflows.runs[index];
                    if run
                        .wait
                        .as_ref()
                        .is_none_or(|expected| expected.name != wait)
                    {
                        return Err("Unknown wait for this run".into());
                    }
                    index
                }
                (None, None, Some(workflow), Some(channel)) => {
                    let matches = |run: &Run| {
                        run.workflow == workflow
                            && run.wait.as_ref().and_then(|wait| wait.channel.as_deref())
                                == Some(channel.as_str())
                    };
                    if workflows.runs.iter().any(|run| {
                        matches(run)
                            && run
                                .signal
                                .as_ref()
                                .is_some_and(|current| current.id == signal.id)
                    }) {
                        return Ok(json!({"delivery":"delivered"}));
                    }
                    match workflows
                        .runs
                        .iter()
                        .position(|run| matches(run) && matches!(run.phase, Phase::Waiting))
                    {
                        Some(index) => index,
                        None => {
                            let key = format!("{DEFINITION_PREFIX}{workflow}");
                            let definition = parse_definition(
                                workflows.entries.get(&key).ok_or("Unknown workflow name")?,
                            )?;
                            let target = definition
                                .wait
                                .as_ref()
                                .filter(|wait| wait.channel.as_deref() == Some(channel.as_str()))
                                .ok_or("Unknown channel for this workflow")?;
                            check_question_answer(target, &signal.value)?;
                            if workflows.buffered.iter().any(|pending| {
                                pending.workflow == workflow
                                    && pending.channel == channel
                                    && pending.signal.id == signal.id
                            }) {
                                return Ok(json!({"delivery":"buffered"}));
                            }
                            if workflows.buffered.len() >= MAX_ENTRIES {
                                return Err(
                                    "This conversation has reached its buffered signal limit"
                                        .into(),
                                );
                            }
                            workflows.buffered.push(BufferedSignal {
                                workflow,
                                channel,
                                signal,
                            });
                            save(path, &workflows)?;
                            return Ok(json!({"delivery":"buffered"}));
                        }
                    }
                }
                _ => {
                    return Err(
                        "Address a signal by run_id and wait, or workflow and channel".into(),
                    )
                }
            };
            if workflows.runs[index]
                .signal
                .as_ref()
                .is_some_and(|current| current.id == signal.id)
            {
                return Ok(json!({"delivery":"delivered"}));
            }
            workflows.runs[index].deliver(signal)?;
            let mut result = commit_and_launch(app, path, &mut workflows, index)?;
            result["delivery"] = json!("delivered");
            Ok(result)
        }
        Action::Withdraw {
            run_id,
            wait,
            reason,
        } => {
            let index = workflows.index(&run_id)?;
            let run = &mut workflows.runs[index];
            if !matches!(run.phase, Phase::Waiting)
                || run
                    .wait
                    .as_ref()
                    .is_none_or(|target| target.name != wait || target.question.is_none())
            {
                let mut result = read_run(app, run);
                result["withdrawal"] = json!("not_open");
                return Ok(result);
            }
            run.signal = Some(Signal {
                id: Uuid::new_v4().to_string(),
                value: json!({"choice":null,"withdrawn":true,"reason":reason}),
            });
            run.ready(None);
            let mut result = commit_and_launch(app, path, &mut workflows, index)?;
            result["withdrawal"] = json!("withdrawn");
            Ok(result)
        }
        Action::Resume { run_id } => {
            let index = workflows.index(&run_id)?;
            let run = &mut workflows.runs[index];
            let attempt = attempt_snapshot(app, run);
            if status(run, &attempt) != "paused" {
                return Err("Only a paused workflow can resume".into());
            }
            let previous = if let Phase::Ready { resume_from, .. } = &run.phase {
                resume_from.clone()
            } else {
                None
            };
            run.ready(attempt.result.map(|previous| previous.id).or(previous));
            commit_and_launch(app, path, &mut workflows, index)
        }
        Action::Cancel { run_id, reason } => {
            let index = workflows.index(&run_id)?;
            let run = &mut workflows.runs[index];
            if matches!(
                status(run, &attempt_snapshot(app, run)),
                "succeeded" | "cancelled"
            ) {
                return Ok(read_run(app, run));
            }
            run.phase = Phase::Cancelled {
                reason,
                attempt: run.attempt().map(str::to_owned),
            };
            save(path, &workflows)?;
            let run = &workflows.runs[index];
            app.cancel(&run.id)?;
            Ok(read_run(app, run))
        }
    }
}

impl Workflows {
    fn index(&self, id: &str) -> Result<usize, String> {
        self.runs
            .iter()
            .position(|run| run.id == id)
            .ok_or_else(|| "Unknown workflow run".into())
    }

    fn get(&self, id: &str) -> Result<&Run, String> {
        Ok(&self.runs[self.index(id)?])
    }

    fn entries(&self, prefix: &str) -> Value {
        let entries = self
            .entries
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, value)| json!({"key":key,"value":value}))
            .collect::<Vec<_>>();
        json!({"entries":entries})
    }
}

impl Run {
    fn attempt(&self) -> Option<&str> {
        match &self.phase {
            Phase::Ready { attempt, .. } => Some(attempt),
            Phase::Cancelled { attempt, .. } => attempt.as_deref(),
            Phase::Waiting => None,
        }
    }

    fn ready(&mut self, resume_from: Option<String>) {
        self.phase = Phase::Ready {
            attempt: Uuid::new_v4().to_string(),
            error: None,
            resume_from,
        };
    }

    fn deliver(&mut self, signal: Signal) -> Result<(), String> {
        if !matches!(self.phase, Phase::Waiting) {
            return Err("This workflow wait has already ended".into());
        }
        check_question_answer(
            self.wait.as_ref().ok_or("This workflow has no wait")?,
            &signal.value,
        )?;
        self.signal = Some(signal);
        self.ready(None);
        Ok(())
    }
}

fn check_question_answer(wait: &Wait, value: &Value) -> Result<(), String> {
    if let Some(question) = &wait.question {
        if !value["choice"]
            .as_str()
            .is_some_and(|choice| question.choices.iter().any(|item| item == choice))
        {
            return Err("Use one of the question choices in value.choice".into());
        }
    }
    Ok(())
}

fn parse_definition(value: &Value) -> Result<Definition, String> {
    let mut definition: Definition = serde_json::from_value(value.clone())
        .map_err(|error| format!("Invalid workflow definition: {error}"))?;
    definition.graph.schema_version = SCHEMA_VERSION;
    validate::prepare_for_upsert(&mut definition.graph);
    if definition.graph.nodes.len() > 64 || definition.graph.edges.len() > 128 {
        return Err("Workflow graphs support up to 64 nodes and 128 edges".into());
    }
    for node in &definition.graph.nodes {
        storage::validate_id(&node.id)?;
        if !matches!(
            node.node_type.as_str(),
            "trigger.manual" | "action.set" | "logic.if" | "logic.switch" | "logic.delay"
        ) {
            return Err(format!(
                "This conversation cannot dispatch workflow node {}",
                node.node_type
            ));
        }
    }
    validate::ensure_runnable(&definition.graph)?;
    if let Some(wait) = &definition.wait {
        check_name(&wait.name)?;
        if let Some(channel) = &wait.channel {
            check_name(channel)?;
        }
        if let Some(question) = &wait.question {
            check_name(&question.kind)?;
            if question.prompt.trim().is_empty()
                || question.prompt.len() > 4000
                || !(2..=12).contains(&question.choices.len())
            {
                return Err("A question needs a prompt and 2 to 12 choices".into());
            }
            for choice in &question.choices {
                check_name(choice)?;
            }
        }
    }
    Ok(definition)
}

fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 128 {
        return Err("Workflow names must have 1 to 128 bytes".into());
    }
    Ok(())
}

fn check_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("A workflow store key is required".into());
    }
    Ok(())
}

fn check_value_size(value: &Value) -> Result<(), String> {
    if serde_json::to_vec(value)
        .map_err(|error| error.to_string())?
        .len()
        > MAX_VALUE_BYTES
    {
        return Err("Workflow values are limited to 64 KiB".into());
    }
    Ok(())
}

fn commit_and_launch(
    app: &impl WorkflowExecution,
    path: &Path,
    workflows: &mut Workflows,
    index: usize,
) -> Result<Value, String> {
    save(path, workflows)?;
    let run = &workflows.runs[index];
    if let Phase::Ready {
        attempt,
        resume_from,
        ..
    } = &run.phase
    {
        let payload =
            json!({"request":run.input,"signal":run.signal.as_ref().map(|signal| &signal.value)});
        let input =
            NodeOutput::with_json(run.input.as_str().unwrap_or_default().to_string(), payload);
        let completed = match resume_from {
            Some(previous) => app
                .result(&run.id, previous)
                .ok_or_else(|| "The prior workflow attempt has no stored checkpoint".to_owned())
                .map(|record| {
                    record
                        .nodes
                        .into_iter()
                        .take_while(|node| matches!(node.status.as_str(), "success" | "skipped"))
                        .collect()
                }),
            None => Ok(Vec::new()),
        };
        let launch = completed.and_then(|completed| {
            app.enqueue(run.graph.clone(), attempt.clone(), input, completed)
        });
        if let Err(error) = launch {
            if let Phase::Ready { error: current, .. } = &mut workflows.runs[index].phase {
                *current = Some(error);
            }
            save(path, workflows)?;
        }
    }
    Ok(read_run(app, &workflows.runs[index]))
}

#[derive(Default)]
struct AttemptSnapshot {
    active: bool,
    result: Option<AutomationRun>,
}

fn attempt_snapshot(app: &impl WorkflowExecution, run: &Run) -> AttemptSnapshot {
    let Some(attempt) = run.attempt() else {
        return AttemptSnapshot::default();
    };
    // The runner writes the terminal record before releasing its active slot.
    let active = app.is_running(&run.id, attempt);
    let result = app.result(&run.id, attempt);
    AttemptSnapshot { active, result }
}

fn status(run: &Run, attempt: &AttemptSnapshot) -> &'static str {
    match &run.phase {
        Phase::Waiting => "waiting",
        Phase::Cancelled { .. } => "cancelled",
        Phase::Ready { .. } => match attempt.result.as_ref().map(|result| result.status.as_str()) {
            Some("success") => "succeeded",
            Some("cancelled") => "cancelled",
            _ if attempt.active => "running",
            _ => "paused",
        },
    }
}

fn run_summary(run: &Run, attempt: &AttemptSnapshot) -> Value {
    let status = status(run, attempt);
    let result = attempt.result.as_ref();
    let error = match &run.phase {
        Phase::Cancelled { reason, .. } => reason.as_deref(),
        Phase::Ready { error, .. } => result
            .and_then(|result| result.error.as_deref())
            .or(error.as_deref())
            .or((status == "paused").then_some("The workflow attempt was interrupted")),
        Phase::Waiting => None,
    };
    json!({
        "id":run.id,"workflow":run.workflow,"status":status,"tag":run.tag,"subject":run.subject,
        "wait": if status == "waiting" {run.wait.as_ref()} else {None}, "error":error,
        "created_at":run.created_at,
        "started_at":result.map(|result| &result.started_at),
        "finished_at":result.and_then(|result| result.finished_at.as_ref()),
    })
}

fn read_run(app: &impl WorkflowExecution, run: &Run) -> Value {
    let attempt = attempt_snapshot(app, run);
    let steps = attempt.result.as_ref().map(|result| result.nodes.iter().map(|node| json!({
        "node_id":node.node_id,"type":node.node_type,"status":node.status,"output":node.output,"error":node.error
    })).collect::<Vec<_>>()).unwrap_or_default();
    json!({"run":run_summary(run, &attempt),"steps":steps})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition() -> Value {
        json!({
            "graph": {
                "name":"Decision",
                "nodes":[
                    {"id":"start","type":"trigger.manual"},
                    {"id":"record","type":"action.set","data":{"set":{"fields":[
                        {"key":"decision","value":"{{json.input.signal.choice}}"}
                    ]}}}
                ],
                "edges":[{"id":"edge","source":"start","target":"record"}]
            },
            "wait":{
                "name":"approval","channel":"review",
                "question":{"kind":"review","prompt":"Continue?","choices":["yes","no"]}
            }
        })
    }

    #[derive(Default)]
    struct TestExecution {
        launches: std::cell::RefCell<Vec<(String, String, Value)>>,
        cancellations: std::cell::RefCell<Vec<String>>,
        histories: std::cell::RefCell<BTreeMap<String, AutomationRun>>,
        checkpoints: std::cell::RefCell<Vec<Vec<AutomationRunNode>>>,
    }

    impl WorkflowExecution for TestExecution {
        fn enqueue(
            &self,
            graph: Automation,
            attempt: String,
            input: NodeOutput,
            completed: Vec<AutomationRunNode>,
        ) -> Result<(), String> {
            self.launches
                .borrow_mut()
                .push((graph.id, attempt, input.json));
            self.checkpoints.borrow_mut().push(completed);
            Ok(())
        }
        fn result(&self, _: &str, attempt: &str) -> Option<AutomationRun> {
            self.histories.borrow().get(attempt).cloned()
        }
        fn is_running(&self, id: &str, attempt: &str) -> bool {
            !self.histories.borrow().contains_key(attempt)
                && self
                    .launches
                    .borrow()
                    .iter()
                    .any(|(run, current, _)| run == id && current == attempt)
        }
        fn cancel(&self, id: &str) -> Result<(), String> {
            self.cancellations.borrow_mut().push(id.into());
            Ok(())
        }
    }

    #[test]
    fn workflow_keeps_its_wait_and_request_across_reopen_without_exposing_them_to_other_threads() {
        let temp = tempfile::tempdir().unwrap();
        let first = path_for(temp.path(), "caller");
        let other = path_for(temp.path(), "other");
        let runtime = TestExecution::default();
        let call = |args| dispatch_at(&runtime, &first, args);
        assert_eq!(
            call(json!({"action":"store_set","key":"workflow/decision","value":definition()}))
                .unwrap()["entries"][0]["key"],
            "workflow/decision"
        );
        let start = json!({
            "action":"start","workflow":"decision","idempotency_key":"same","input":{"draft":"alpha"}
        });
        let run = call(start.clone()).unwrap();
        let id = run["run"]["id"].as_str().unwrap();
        assert_eq!(run["run"]["status"], "waiting");
        assert_eq!(call(start).unwrap()["run"]["id"], id);
        assert_eq!(
            call(json!({"action":"questions","kind":"review"})).unwrap()["questions"][0]["run_id"],
            id
        );
        assert_eq!(
            dispatch_at(&runtime, &other, json!({"action":"store"})).unwrap()["entries"],
            json!([])
        );
        assert!(dispatch_at(&runtime, &other, json!({"action":"read","run_id":id})).is_err());

        let mut signal = json!({
            "action":"signal","run_id":id,"wait":"approval","signal_id":"answer","value":{"choice":"maybe"}
        });
        assert!(call(signal.clone()).is_err());
        assert!(runtime.launches.borrow().is_empty());
        signal["value"]["choice"] = json!("yes");
        assert_eq!(call(signal.clone()).unwrap()["delivery"], "delivered");
        assert_eq!(call(signal).unwrap()["delivery"], "delivered");
        assert_eq!(runtime.launches.borrow().len(), 1);
        assert_eq!(
            runtime.launches.borrow()[0].2,
            json!({"request":{"draft":"alpha"},"signal":{"choice":"yes"}})
        );

        let reopened = TestExecution::default();
        let call = |args| dispatch_at(&reopened, &first, args);
        assert_eq!(
            call(json!({"action":"read","run_id":id})).unwrap()["run"]["status"],
            "paused"
        );
        assert_eq!(
            call(json!({"action":"resume","run_id":id})).unwrap()["run"]["status"],
            "running"
        );
        assert_ne!(
            reopened.launches.borrow()[0].1,
            runtime.launches.borrow()[0].1
        );
        assert_eq!(
            reopened.launches.borrow()[0].2,
            runtime.launches.borrow()[0].2
        );
        assert_eq!(
            call(json!({"action":"cancel","run_id":id})).unwrap()["run"]["status"],
            "cancelled"
        );
        assert_eq!(reopened.cancellations.borrow().as_slice(), [id]);
        assert!(call(json!({"action":"resume","run_id":id})).is_err());
    }

    #[test]
    fn workflow_channel_signals_buffer_once_and_withdrawal_wakes_only_the_open_question() {
        let temp = tempfile::tempdir().unwrap();
        let path = path_for(temp.path(), "caller");
        let runtime = TestExecution::default();
        let call = |args| dispatch_at(&runtime, &path, args).unwrap();
        call(json!({"action":"store_set","key":"workflow/decision","value":definition()}));
        let signal = json!({
            "action":"signal","workflow":"decision","channel":"review",
            "signal_id":"later","value":{"choice":"yes"}
        });
        assert_eq!(call(signal.clone())["delivery"], "buffered");
        assert_eq!(call(signal.clone())["delivery"], "buffered");
        let start = |key| json!({"action":"start","workflow":"decision","idempotency_key":key});
        assert_eq!(call(start("first"))["run"]["status"], "running");
        assert_eq!(call(signal)["delivery"], "delivered");
        let second = call(start("second"));
        let id = second["run"]["id"].as_str().unwrap();
        assert_eq!(second["run"]["status"], "waiting");
        let withdraw =
            json!({"action":"withdraw","run_id":id,"wait":"approval","reason":"No reply"});
        assert_eq!(call(withdraw.clone())["withdrawal"], "withdrawn");
        assert_eq!(call(withdraw)["withdrawal"], "not_open");
        assert_eq!(
            runtime.launches.borrow()[1].2["signal"],
            json!({"choice":null,"withdrawn":true,"reason":"No reply"})
        );
    }

    #[test]
    fn workflow_cannot_resume_an_attempt_that_just_finished() {
        struct FinishingExecution(std::cell::Cell<bool>);

        impl WorkflowExecution for FinishingExecution {
            fn enqueue(
                &self,
                _: Automation,
                _: String,
                _: NodeOutput,
                _: Vec<AutomationRunNode>,
            ) -> Result<(), String> {
                Ok(())
            }

            fn result(&self, id: &str, attempt: &str) -> Option<AutomationRun> {
                Some(AutomationRun {
                    id: attempt.into(),
                    automation_id: id.into(),
                    origin: "agent".into(),
                    status: if self.0.get() { "success" } else { "running" }.into(),
                    started_at: "t0".into(),
                    finished_at: self.0.get().then(|| "t1".into()),
                    error: None,
                    nodes: Vec::new(),
                })
            }

            fn is_running(&self, _: &str, _: &str) -> bool {
                self.0.set(true);
                false
            }

            fn cancel(&self, _: &str) -> Result<(), String> {
                panic!("finished execution was cancelled");
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let path = path_for(temp.path(), "caller");
        let runtime = FinishingExecution(std::cell::Cell::new(false));
        let call = |args| dispatch_at(&runtime, &path, args);
        let mut definition = definition();
        definition.as_object_mut().unwrap().remove("wait");
        call(json!({"action":"store_set","key":"workflow/decision","value":definition})).unwrap();
        let result =
            call(json!({"action":"start","workflow":"decision","idempotency_key":"once"})).unwrap();
        let id = result["run"]["id"].as_str().unwrap();
        assert_eq!(result["run"]["status"], "succeeded");
        runtime.0.set(false);
        assert!(call(json!({"action":"resume","run_id":id})).is_err());
    }

    #[test]
    fn workflow_resume_restores_only_the_committed_prefix_before_a_failed_step() {
        let temp = tempfile::tempdir().unwrap();
        let path = path_for(temp.path(), "caller");
        let runtime = TestExecution::default();
        let call = |args| dispatch_at(&runtime, &path, args).unwrap();
        let mut graph = definition();
        graph.as_object_mut().unwrap().remove("wait");
        call(json!({"action":"store_set","key":"workflow/decision","value":graph}));
        let run = call(json!({"action":"start","workflow":"decision","idempotency_key":"failure"}));
        let id = run["run"]["id"].as_str().unwrap();
        let attempt = runtime.launches.borrow()[0].1.clone();
        let original = NodeOutput::with_json("prior output", json!({"verified":true}));
        let committed = AutomationRunNode {
            node_id: "start".into(),
            node_type: "trigger.manual".into(),
            status: "success".into(),
            input: None,
            result: Some(original.clone()),
            output: Some("prior output".into()),
            handoff: None,
            error: None,
        };
        let failed = AutomationRunNode {
            node_id: "record".into(),
            node_type: "action.set".into(),
            status: "error".into(),
            input: Some(original),
            result: None,
            output: None,
            handoff: None,
            error: Some("previous failure".into()),
        };
        runtime.histories.borrow_mut().insert(
            attempt.clone(),
            AutomationRun {
                id: attempt,
                automation_id: id.into(),
                origin: "agent".into(),
                status: "error".into(),
                started_at: "t0".into(),
                finished_at: Some("t1".into()),
                error: Some("previous failure".into()),
                nodes: vec![committed, failed],
            },
        );
        assert_eq!(
            call(json!({"action":"read","run_id":id}))["run"]["status"],
            "paused"
        );
        call(json!({"action":"resume","run_id":id}));
        let checkpoints = runtime.checkpoints.borrow();
        assert_eq!(checkpoints[1].len(), 1);
        assert_eq!(checkpoints[1][0].node_id, "start");
        assert_eq!(
            checkpoints[1][0].result.as_ref().unwrap().json["verified"],
            true
        );
    }

    #[test]
    fn workflow_graph_cannot_run_background_tools_under_a_conversation_grant() {
        for node_type in [
            "action.agent",
            "action.command",
            "action.file",
            "action.http",
            "trigger.hotkey",
        ] {
            let mut graph = definition();
            graph["graph"]["nodes"][1]["type"] = json!(node_type);
            assert_eq!(
                parse_definition(&graph).err().unwrap(),
                format!("This conversation cannot dispatch workflow node {node_type}")
            );
        }
    }
}
