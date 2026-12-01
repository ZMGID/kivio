use std::{path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use super::{executable, links, load_json, save_json, Context, DeveloperTool, Repository, PULLS};
use crate::{
    app_mcp::developer::{emit_pull_requests_changed, state_directory},
    chat::{
        orchestration::{enqueue_workspace_event, workspace_source},
        orchestration_queue::OrchestrationQueue,
    },
    external_agents::workspace::resolve_loaded_cwd,
};

const WATCH_FILE: &str = "pull-request-watches.json";
const MAX_WATCHES: usize = 32;
const WATCH_INTERVAL: Duration = Duration::from_secs(60);
static WATCHES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const WATCH_QUERY: &str = r#"query($owner:String!,$repo:String!,$number:Int!){
  repository(owner:$owner,name:$repo){pullRequest(number:$number){
    number title url state isDraft headRefName baseRefName headRefOid mergeable
    comments(last:1){totalCount nodes{id}} reviews(last:1){totalCount nodes{id state}}
    commits(last:1){nodes{commit{statusCheckRollup{state}}}}
  }}
}"#;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Until {
    Checks,
    Merged,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Snapshot {
    state: String,
    head: String,
    checks: Option<String>,
    mergeable: String,
    comments: u64,
    last_comment: Option<String>,
    reviews: u64,
    last_review: Option<String>,
    last_review_state: Option<String>,
}

impl Snapshot {
    fn terminal(&self) -> bool {
        matches!(self.state.as_str(), "MERGED" | "CLOSED")
    }

    fn checks_finished(&self) -> bool {
        matches!(
            self.checks.as_deref(),
            Some("SUCCESS" | "FAILURE" | "ERROR")
        )
    }

    fn changes_from(&self, previous: &Self) -> Vec<&'static str> {
        if self.terminal() {
            return vec![if self.state == "MERGED" {
                "merged"
            } else {
                "closed"
            }];
        }
        let mut changes = Vec::new();
        if self.head != previous.head {
            changes.push("the head commit changed");
        }
        if self.checks_finished() && (self.checks != previous.checks || self.head != previous.head)
        {
            changes.push(if self.checks.as_deref() == Some("SUCCESS") {
                "checks passed"
            } else {
                "checks failed"
            });
        }
        if self.comments > previous.comments
            || (self.comments == previous.comments
                && self.last_comment != previous.last_comment
                && self.last_comment.is_some())
        {
            changes.push("a new comment arrived");
        }
        if self.reviews > previous.reviews
            || (self.reviews == previous.reviews
                && self.last_review.is_some()
                && (self.last_review != previous.last_review
                    || self.last_review_state != previous.last_review_state))
        {
            changes.push("a review changed");
        }
        if self.mergeable == "CONFLICTING" && previous.mergeable != "CONFLICTING" {
            changes.push("there are merge conflicts");
        }
        changes
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Watch {
    id: uuid::Uuid,
    revision: u64,
    conversation: String,
    grant: String,
    repository: String,
    number: u64,
    until: Until,
    previous: Snapshot,
}

async fn snapshot(cwd: &Path, repo: &Repository, number: u64) -> Result<(Snapshot, Value), String> {
    let (owner, name) = repo.slug.split_once('/').expect("qualified repository");
    let result = repo
        .graphql(
            cwd,
            WATCH_QUERY,
            json!({"owner":owner,"repo":name,"number":number}),
        )
        .await?;
    let pr = &result["repository"]["pullRequest"];
    let text = |field: &str| pr.pointer(field).and_then(Value::as_str).map(str::to_owned);
    let number = pr["number"]
        .as_u64()
        .ok_or("GitHub returned no pull request")?;
    let state = text("/state").ok_or("GitHub returned no pull request state")?;
    let head = text("/headRefOid").ok_or("GitHub returned no head commit")?;
    let status = Snapshot {
        state,
        head,
        checks: text("/commits/nodes/0/commit/statusCheckRollup/state"),
        mergeable: text("/mergeable").unwrap_or_default(),
        comments: pr["comments"]["totalCount"].as_u64().unwrap_or(0),
        last_comment: text("/comments/nodes/0/id"),
        reviews: pr["reviews"]["totalCount"].as_u64().unwrap_or(0),
        last_review: text("/reviews/nodes/0/id"),
        last_review_state: text("/reviews/nodes/0/state"),
    };
    let item = json!({"repository":repo.slug,"host":"github.com","number":number,"url":repo.url(PULLS,number),
        "title":pr["title"],"state":status.state.to_ascii_lowercase(),"isDraft":pr["isDraft"],
        "headBranch":pr["headRefName"],"baseBranch":pr["baseRefName"],"headSha":status.head,"source":"manual"});
    Ok((status, item))
}

pub(in crate::app_mcp::developer) async fn change(
    app: &AppHandle,
    tool: DeveloperTool,
    context: &Context<'_>,
    repo: &Repository,
    grant: Option<&str>,
    args: &Value,
) -> Result<Value, String> {
    if app
        .try_state::<OrchestrationQueue>()
        .and_then(|queue| queue.owner(context.conversation_id))
        .is_some()
    {
        return Err("A delegated conversation cannot start or stop a PR watch".into());
    }
    let grant = grant.ok_or("The current conversation has no watch authorization")?;
    let number = repo.pull_number(context.cwd, args).await?;
    let path = context.state_dir.join(WATCH_FILE);
    let start = tool == DeveloperTool::PullRequestWatch;
    let observation = if start {
        Some(snapshot(context.cwd, repo, number).await?)
    } else {
        None
    };
    let _edit = WATCHES.lock().await;
    let mut watches: Vec<Watch> = load_json(&path)?;
    let existing = watches.iter().position(|watch| {
        watch.conversation == context.conversation_id
            && watch.repository.eq_ignore_ascii_case(&repo.slug)
            && watch.number == number
    });
    let mut result = json!({"host":"github.com","repository":repo.slug,"number":number,"url":repo.url(PULLS,number),"wasWatching":existing.is_some(),"watching":false});
    if let Some((status, item)) = observation {
        links::record(context, repo, item).await?;
        if status.terminal() {
            if let Some(index) = existing {
                watches.remove(index);
            }
            result["state"] = json!(status.state.to_ascii_lowercase());
        } else {
            let waiting = match args["until"].as_str() {
                Some("merged") => Until::Merged,
                Some("checks") => Until::Checks,
                _ => existing
                    .map(|index| watches[index].until.clone())
                    .unwrap_or(Until::Checks),
            };
            let entry = Watch {
                id: uuid::Uuid::new_v4(),
                revision: 0,
                conversation: context.conversation_id.into(),
                grant: grant.into(),
                repository: repo.slug.clone(),
                number,
                until: waiting,
                previous: status.clone(),
            };
            if let Some(index) = existing {
                watches[index] = entry;
            } else {
                if watches.len() >= MAX_WATCHES {
                    return Err("This application has reached its pull request watch limit".into());
                }
                watches.push(entry);
            }
            result["watching"] = json!(true);
            result["checksState"] = json!(match status.checks.as_deref() {
                Some("SUCCESS") => Some("passing"),
                Some("FAILURE" | "ERROR") => Some("failing"),
                Some("PENDING" | "EXPECTED") => Some("pending"),
                _ => None,
            });
        }
    } else if let Some(index) = existing {
        watches.remove(index);
    }
    save_json(&path, &watches)?;
    Ok(result)
}

pub(super) fn numbers(
    state_dir: &Path,
    conversation: &str,
    repository: &str,
) -> Result<Vec<u64>, String> {
    let watches: Vec<Watch> = load_json(&state_dir.join(WATCH_FILE))?;
    Ok(watches
        .into_iter()
        .filter(|watch| {
            watch.conversation == conversation && watch.repository.eq_ignore_ascii_case(repository)
        })
        .map(|watch| watch.number)
        .collect())
}

pub(super) async fn stop(
    context: &Context<'_>,
    repo: &Repository,
    numbers: &[u64],
) -> Result<(), String> {
    let _edit = WATCHES.lock().await;
    let path = context.state_dir.join(WATCH_FILE);
    let mut watches: Vec<Watch> = load_json(&path)?;
    let before = watches.len();
    watches.retain(|watch| {
        watch.conversation != context.conversation_id
            || !watch.repository.eq_ignore_ascii_case(&repo.slug)
            || !numbers.contains(&watch.number)
    });
    if watches.len() != before {
        save_json(&path, &watches)?;
    }
    Ok(())
}

pub(crate) async fn remove_thread_watches(
    app: &AppHandle,
    thread_ids: &[String],
) -> Result<usize, String> {
    let _edit = WATCHES.lock().await;
    let removed = remove_watches_at(&state_directory(app)?.join(WATCH_FILE), thread_ids)?;
    if removed > 0 {
        for thread_id in thread_ids {
            emit_pull_requests_changed(app, thread_id);
        }
    }
    Ok(removed)
}

fn remove_watches_at(path: &Path, thread_ids: &[String]) -> Result<usize, String> {
    let mut watches: Vec<Watch> = load_json(path)?;
    let before = watches.len();
    watches.retain(|w| !thread_ids.contains(&w.conversation));
    if before != watches.len() {
        save_json(path, &watches)?;
    }
    Ok(before - watches.len())
}

pub(in crate::app_mcp) struct WatchWorker(tauri::async_runtime::JoinHandle<()>);

impl Drop for WatchWorker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(in crate::app_mcp) fn resume(app: &AppHandle) -> Result<Option<WatchWorker>, String> {
    let path = state_directory(app)?.join(WATCH_FILE);
    let watches: Vec<Watch> = load_json(&path)?;
    if watches.is_empty() {
        return Ok(None);
    }
    let app = app.clone();
    let job = tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(WATCH_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if executable("gh").is_none() {
                continue;
            }
            let watches: Vec<Watch> = match load_json(&path) {
                Ok(watches) => watches,
                Err(_) => continue,
            };
            use futures::StreamExt;
            futures::stream::iter(watches)
                .for_each_concurrent(3, |watch| {
                    let app = &app;
                    let path = &path;
                    async move {
                        let _ =
                            tokio::time::timeout(Duration::from_secs(45), poll(app, path, watch))
                                .await;
                    }
                })
                .await;
        }
    });
    Ok(Some(WatchWorker(job)))
}

async fn remove_watch(path: &Path, target: &Watch) -> Result<(), String> {
    let _edit = WATCHES.lock().await;
    let mut watches: Vec<Watch> = load_json(path)?;
    let before = watches.len();
    watches.retain(|watch| watch != target);
    if watches.len() != before {
        save_json(path, &watches)?;
    }
    Ok(())
}

async fn poll(app: &AppHandle, path: &Path, old: Watch) -> Result<(), String> {
    if app
        .state::<OrchestrationQueue>()
        .owner(&old.conversation)
        .is_some()
    {
        remove_thread_watches(app, std::slice::from_ref(&old.conversation)).await?;
        return Ok(());
    }
    let thread = match workspace_source(app, &old.conversation, Some(&old.grant), true) {
        Ok(thread) => thread,
        Err(error) => {
            let _ = remove_watch(path, &old).await;
            return Err(error);
        }
    };
    let cwd = match resolve_loaded_cwd(app, &thread) {
        Ok(cwd) => cwd,
        Err(error) => {
            let _ = remove_watch(path, &old).await;
            return Err(error);
        }
    };
    let repo = Repository::resolve(&cwd).await?;
    if !repo.slug.eq_ignore_ascii_case(&old.repository) {
        let _ = remove_watch(path, &old).await;
        return Err("The watch's GitHub origin changed".into());
    }
    let (current, item) = snapshot(&cwd, &repo, old.number).await?;
    if current == old.previous {
        return Ok(());
    }
    let changes = current.changes_from(&old.previous);
    let _edit = WATCHES.lock().await;
    let mut watches: Vec<Watch> = load_json(path)?;
    let Some(index) = watches.iter().position(|watch| watch == &old) else {
        return Ok(());
    };
    if !changes.is_empty() {
        let url = repo.url(PULLS, old.number);
        let text = format!("GitHub watch update for {url}. {}. Read the current pull request before deciding what to do.", changes.join(", "));
        let transition =
            serde_json::to_vec(&(&old.previous, &current)).map_err(|error| error.to_string())?;
        let request = format!(
            "pr-watch:{}:{}:{:x}",
            old.id,
            old.revision,
            Sha256::digest(transition)
        );
        enqueue_workspace_event(app, &old.conversation, &old.grant, &text, &request).await?;
    }
    let state_dir = path.parent().ok_or("Watch state has no directory")?;
    let context = Context {
        cwd: &cwd,
        state_dir,
        conversation_id: &old.conversation,
        project_id: thread.project_id.as_deref(),
    };
    links::record(&context, &repo, item).await?;
    let finished = current.terminal() || (old.until == Until::Checks && current.checks_finished());
    if finished {
        watches.remove(index);
    } else {
        watches[index].previous = current;
        watches[index].revision = old.revision.saturating_add(1);
    }
    save_json(path, &watches)?;
    emit_pull_requests_changed(app, &old.conversation);
    Ok(())
}

#[cfg(test)]
#[test]
fn initial_watch_state_persists_and_detects_new_failures_reviews_and_terminal_states() {
    let root = tempfile::tempdir().unwrap();
    let baseline = Snapshot {
        state: "OPEN".into(),
        head: "old".into(),
        checks: Some("PENDING".into()),
        mergeable: "MERGEABLE".into(),
        comments: 1,
        last_comment: Some("old-comment".into()),
        reviews: 0,
        last_review: None,
        last_review_state: None,
    };
    let watch = Watch {
        id: uuid::Uuid::new_v4(),
        revision: 0,
        conversation: "test".into(),
        grant: "test".into(),
        repository: "owner/repo".into(),
        number: 1,
        until: Until::Merged,
        previous: baseline.clone(),
    };
    let path = root.path().join(WATCH_FILE);
    save_json(&path, &vec![watch.clone()]).unwrap();
    let mut sibling = watch.clone();
    sibling.conversation = "separate".into();
    save_json(&path, &vec![watch.clone(), sibling]).unwrap();
    assert_eq!(remove_watches_at(&path, &["separate".into()]).unwrap(), 1);
    assert_eq!(remove_watches_at(&path, &["separate".into()]).unwrap(), 0);
    let restored: Vec<Watch> = load_json(&path).unwrap();
    assert_eq!(restored, vec![watch]);
    assert!(baseline.changes_from(&restored[0].previous).is_empty());
    let changed = Snapshot {
        checks: Some("FAILURE".into()),
        reviews: 1,
        last_review: Some("new-review".into()),
        ..baseline.clone()
    };
    assert_eq!(
        changed.changes_from(&restored[0].previous),
        ["checks failed", "a review changed"]
    );
    let merged = Snapshot {
        state: "MERGED".into(),
        ..changed.clone()
    };
    assert_eq!(merged.changes_from(&changed), ["merged"]);
}
