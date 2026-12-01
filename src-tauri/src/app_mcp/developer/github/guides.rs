use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{array, load_json, save_json, Context, DeveloperTool, Repository, PULLS};

static GUIDES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PROCESS: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);

#[derive(Default, Serialize, Deserialize)]
struct Record {
    guide: Option<Value>,
    run: Option<Run>,
}

#[derive(Serialize, Deserialize)]
struct Run {
    id: uuid::Uuid,
    process: uuid::Uuid,
    head: String,
    started_at: String,
    failure: Option<String>,
    failed_at: Option<String>,
}

impl Run {
    fn active(&self) -> bool {
        self.process == *PROCESS && self.failure.is_none()
    }

    fn status(&self) -> Value {
        if self.active() {
            json!({"_tag":"Running","headSha":self.head,"startedAt":self.started_at})
        } else {
            json!({"_tag":"Failed","headSha":self.head,"failedAt":self.failed_at.as_ref().unwrap_or(&self.started_at),
                "detail":self.failure.as_deref().unwrap_or("The application exited before the guide finished")})
        }
    }
}

pub(super) async fn call(
    tool: DeveloperTool,
    context: &Context<'_>,
    repo: &Repository,
    args: &Value,
) -> Result<Value, String> {
    if tool == DeveloperTool::PullRequestGuideRead {
        let number = repo.pull_number(context.cwd, args).await?;
        let head = current_head(context.cwd, repo, number).await?;
        let record: Record = load_json(&path(context, repo, number))?;
        let stale = record
            .guide
            .as_ref()
            .is_some_and(|guide| guide["headSha"] != head);
        return Ok(
            json!({"host":"github.com","repository":repo.slug,"number":number,"url":repo.url(PULLS,number),
            "guide":record.guide,"run":record.run.map(|run|run.status()),"currentHeadSha":head,"stale":stale}),
        );
    }

    let targets = args["pullRequests"]
        .as_array()
        .ok_or("Pass pullRequests to generate guides")?;
    use futures::StreamExt;
    let guides = futures::stream::iter(targets.iter().cloned())
        .map(|target: Value| async move {
            match start(context, repo, &target).await {
                Ok(result) => result,
                Err(error) => {
                    json!({"host":"github.com","repository":repo.slug,"number":target["number"],
                "url":target["url"],"outcome":"failed","detail":error})
                }
            }
        })
        .buffered(3)
        .collect::<Vec<_>>()
        .await;
    Ok(json!({"guides":guides}))
}

fn path(context: &Context<'_>, repo: &Repository, number: u64) -> PathBuf {
    let key = format!(
        "{:x}",
        Sha256::digest(format!(
            "{}\0{}\0{number}",
            context.conversation_id,
            repo.slug.to_ascii_lowercase()
        ))
    );
    context.state_dir.join("guides").join(format!("{key}.json"))
}

async fn current_head(cwd: &Path, repo: &Repository, number: u64) -> Result<String, String> {
    let pr = repo
        .api(cwd, "GET", &repo.path(&format!("pulls/{number}")), None)
        .await?;
    super::pull_request::head(&pr).map(str::to_owned)
}

async fn start(context: &Context<'_>, repo: &Repository, target: &Value) -> Result<Value, String> {
    repo.validate_scope(target, context.conversation_id, context.project_id)?;
    if target["url"].is_null() && target["number"].is_null() {
        return Err("Pass the URL or number of a pull request to generate a guide".into());
    }
    let number = repo.pull_number(context.cwd, target).await?;
    let head = current_head(context.cwd, repo, number).await?;
    let path = path(context, repo, number);
    let mut result = json!({"host":"github.com","repository":repo.slug,"number":number,"url":repo.url(PULLS,number),"outcome":"started","detail":null});
    let _edit = GUIDES.lock().await;
    let mut record: Record = load_json(&path)?;
    if record
        .run
        .as_ref()
        .is_some_and(|run| run.active() && run.head == head)
    {
        result["outcome"] = json!("running");
        return Ok(result);
    }
    if record
        .guide
        .as_ref()
        .is_some_and(|guide| guide["headSha"] == head)
        && record.run.is_none()
    {
        result["detail"] = json!("The guide is already available for this head");
        return Ok(result);
    }
    let id = uuid::Uuid::new_v4();
    record.run = Some(Run {
        id,
        process: *PROCESS,
        head: head.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        failure: None,
        failed_at: None,
    });
    save_json(&path, &record)?;
    drop(_edit);
    let cwd = context.cwd.to_owned();
    let repo = repo.clone();
    tauri::async_runtime::spawn(async move {
        let completed = async {
            let files = repo
                .api(
                    &cwd,
                    "GET",
                    &repo.path(&format!("pulls/{number}/files?per_page=100")),
                    None,
                )
                .await?;
            if current_head(&cwd, &repo, number).await? != head {
                return Err(
                    "The pull request head changed while the guide was being generated".to_owned(),
                );
            }
            guide(&head, &files)
        }
        .await;
        let _edit = GUIDES.lock().await;
        let Ok(mut record) = load_json::<Record>(&path) else {
            return;
        };
        let Some(run) = record.run.as_mut().filter(|run| run.id == id) else {
            return;
        };
        match completed {
            Ok(guide) => {
                record.guide = Some(guide);
                record.run = None;
            }
            Err(error) => {
                run.failure = Some(error);
                run.failed_at = Some(chrono::Utc::now().to_rfc3339());
            }
        }
        if let Err(error) = save_json(&path, &record) {
            eprintln!("Could not save GitHub review guide: {error}");
        }
    });
    Ok(result)
}

fn guide(head: &str, changed: &Value) -> Result<Value, String> {
    let mut groups: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for file in array(changed)? {
        let Some(path) = file["filename"].as_str() else {
            continue;
        };
        let name = path
            .split_once('/')
            .map(|(name, _)| name)
            .unwrap_or("Repository root");
        groups.entry(name).or_default().push(file);
    }
    let stops = groups.into_iter().map(|(group,files)| {
        let additions = files.iter().map(|file|file["additions"].as_u64().unwrap_or(0)).sum::<u64>();
        let deletions = files.iter().map(|file|file["deletions"].as_u64().unwrap_or(0)).sum::<u64>();
        let details = files.iter().map(|file|json!({"path":file["filename"],"note":format!("{} (+{} / -{})",
            file["status"].as_str().unwrap_or("changed"),file["additions"],file["deletions"])})).collect::<Vec<_>>();
        let excerpts = files.iter().filter_map(|file| {
            let patch = file["patch"].as_str()?;
            let (side,start,end) = first_hunk(patch)?;
            Some(json!({"path":file["filename"],"side":side,"start":start,"end":end,"caption":"First changed hunk"}))
        }).take(12).collect::<Vec<_>>();
        json!({"title":group,"summary":format!("{} changed files (+{additions} / -{deletions})",files.len()),
            "attention":null,"files":details,"excerpts":excerpts,"notes":[],"questions":[]})
    }).collect::<Vec<_>>();
    Ok(
        json!({"headSha":head,"generatedAt":chrono::Utc::now().to_rfc3339(),"generator":"GitHub diff",
        "truncated":array(changed)?.len() == 100,"stops":stops}),
    )
}

fn first_hunk(patch: &str) -> Option<(&'static str, u32, u32)> {
    let mut ranges = patch
        .lines()
        .find_map(|line| line.strip_prefix("@@ "))?
        .split_ascii_whitespace();
    let old = ranges.next()?.strip_prefix('-')?;
    let new = ranges.next()?.strip_prefix('+')?;
    for (side, range) in [("new", new), ("old", old)] {
        let (start, len) = range.split_once(',').unwrap_or((range, "1"));
        let (start, len) = (start.parse::<u32>().ok()?, len.parse::<u32>().ok()?);
        if start > 0 && len > 0 {
            return Some((side, start, start.saturating_add(len.min(12) - 1)));
        }
    }
    None
}
