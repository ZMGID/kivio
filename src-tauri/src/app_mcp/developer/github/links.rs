use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    issue_summary, load_json, parse_number, pull_request, repository_url, save_json, watch,
    Context, DeveloperTool, DeveloperTool::*, Repository, ISSUES, PULLS,
};

static LINKS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const PAGE_SIZE: usize = 30;
const MAX_LINKS: usize = 200;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LinkedPullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub watching: bool,
}

fn links_path(state_dir: &Path, conversation: &str, repository: &str) -> PathBuf {
    let key = format!(
        "{:x}",
        Sha256::digest(format!(
            "{conversation}\0{}",
            repository.to_ascii_lowercase()
        ))
    );
    state_dir.join(format!("links-{key}.json"))
}

fn load_links(
    state_dir: &Path,
    conversation: &str,
    repository: &str,
) -> Result<BTreeMap<String, Value>, String> {
    load_json(&links_path(state_dir, conversation, repository))
}

fn pull_request_entries(
    state_dir: &Path,
    conversation: &str,
    repository: &str,
) -> Result<Vec<(u64, Value)>, String> {
    let mut entries = load_links(state_dir, conversation, repository)?
        .into_values()
        .filter_map(|item| Some((item["number"].as_u64().filter(|number| *number > 0)?, item)))
        .collect::<Vec<_>>();
    entries.sort_by_key(|(number, _)| *number);
    Ok(entries)
}

pub(in crate::app_mcp::developer) fn pull_requests_for_dock(
    state_dir: &Path,
    conversation: &str,
    repository: &str,
) -> Result<Vec<LinkedPullRequest>, String> {
    let entries = pull_request_entries(state_dir, conversation, repository)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let watching = watch::numbers(state_dir, conversation, repository)?;
    Ok(entries
        .into_iter()
        .map(|(number, item)| LinkedPullRequest {
            number,
            title: item["title"].as_str().unwrap_or_default().to_owned(),
            url: repository_url(repository, PULLS, number),
            watching: watching.contains(&number),
        })
        .collect())
}

async fn edit<T>(
    ctx: &Context<'_>,
    repo: &Repository,
    change: impl FnOnce(&mut BTreeMap<String, Value>) -> T,
) -> Result<T, String> {
    let _guard = LINKS.lock().await;
    let path = links_path(ctx.state_dir, ctx.conversation_id, &repo.slug);
    let mut current = load_json(&path)?;
    let result = change(&mut current);
    if current.len() > MAX_LINKS {
        return Err("This conversation has reached its GitHub link limit".into());
    }
    save_json(&path, &current)?;
    Ok(result)
}

pub(super) async fn record(
    ctx: &Context<'_>,
    repo: &Repository,
    item: Value,
) -> Result<bool, String> {
    let url = item["url"]
        .as_str()
        .ok_or("GitHub returned no URL for the linked item")?
        .to_owned();
    edit(ctx, repo, |links| links.insert(url, item).is_some()).await
}

pub(super) async fn call(
    tool: DeveloperTool,
    ctx: &Context<'_>,
    repo: &Repository,
    args: &Value,
) -> Result<Value, String> {
    let cwd = ctx.cwd;
    match tool {
        IssueLink => {
            let number = repo.issue_number(args)?;
            let issue = repo
                .api(cwd, "GET", &repo.path(&format!("issues/{number}")), None)
                .await?;
            if issue.get("pull_request").is_some() {
                return Err("The GitHub number refers to a pull request".into());
            }
            let mut entry = issue_summary(ctx, repo, &issue);
            entry["source"] = json!("manual");
            let already = record(ctx, repo, entry.clone()).await?;
            entry["alreadyLinked"] = json!(already);
            Ok(entry)
        }
        IssueUnlink | PullRequestUnlink => {
            let (kind, number) = if tool == IssueUnlink {
                (ISSUES, repo.issue_number(args)?)
            } else {
                (PULLS, repo.pull_number(cwd, args).await?)
            };
            let url = repo.url(kind, number);
            if tool == PullRequestUnlink {
                watch::stop(ctx, repo, &[number]).await?;
            }
            let removed = edit(ctx, repo, |links| links.remove(&url).is_some()).await?;
            Ok(
                json!({"url":url,"number":number,"key":number.to_string(),"repository":repo.slug,"wasLinked":removed}),
            )
        }
        IssueLinks => {
            let links = load_links(ctx.state_dir, ctx.conversation_id, &repo.slug)?;
            let entries = links.values().filter(|item| item.get("key").is_some());
            Ok(json!({"issues":entries.collect::<Vec<_>>()}))
        }
        PullRequestLinks => {
            let entries = pull_request_entries(ctx.state_dir, ctx.conversation_id, &repo.slug)?;
            let watching = watch::numbers(ctx.state_dir, ctx.conversation_id, &repo.slug)?;
            let entries = entries
                .into_iter()
                .filter(|(_, entry)| in_state(entry, args))
                .map(|(number, mut entry)| {
                    entry["watching"] = json!(watching.contains(&number));
                    entry["stack"] = Value::Null;
                    entry
                })
                .collect::<Vec<_>>();
            let offset = args["cursor"]
                .as_str()
                .map(parse_number)
                .transpose()?
                .unwrap_or(0) as usize;
            let next = (offset.saturating_add(PAGE_SIZE) < entries.len())
                .then(|| (offset + PAGE_SIZE).to_string());
            Ok(
                json!({"pullRequests":entries.into_iter().skip(offset).take(PAGE_SIZE).collect::<Vec<_>>(),"chains":[],"nextCursor":next}),
            )
        }
        PullRequestLink => {
            let number = repo.pull_number(cwd, args).await?;
            let pr = repo
                .api(cwd, "GET", &repo.path(&format!("pulls/{number}")), None)
                .await?;
            let mut item = pull_request::summary(repo, &pr);
            item["source"] = json!("manual");
            item["alreadyLinked"] = json!(record(ctx, repo, item.clone()).await?);
            Ok(item)
        }
        PullRequestLinksAdd => {
            let urls = args["urls"]
                .as_array()
                .filter(|urls| !urls.is_empty())
                .ok_or("Pass at least one pull request URL")?;
            let mut entries = Vec::new();
            let mut invalid = Vec::new();
            for url in urls.iter().filter_map(Value::as_str) {
                match repo.number_from_url(url, PULLS) {
                    Ok(number) => {
                        let pr = repo
                            .api(cwd, "GET", &repo.path(&format!("pulls/{number}")), None)
                            .await?;
                        let mut entry = pull_request::summary(repo, &pr);
                        entry["source"] = json!("manual");
                        entries.push(entry);
                    }
                    Err(_) => invalid.push(url),
                }
            }
            let (mut linked, mut already) = (Vec::new(), Vec::new());
            edit(ctx, repo, |links| {
                for entry in &mut entries {
                    let number = entry["number"].as_u64().expect("canonical summary");
                    let url = entry["url"].as_str().expect("canonical summary").to_owned();
                    if links.insert(url, entry.clone()).is_some() {
                        already.push(number);
                    } else {
                        linked.push(number);
                    }
                }
            })
            .await?;
            let group = |numbers: &[u64]| {
                if numbers.is_empty() {
                    json!([])
                } else {
                    json!([{"host":"github.com","repository":repo.slug,"numbers":numbers}])
                }
            };
            Ok(
                json!({"linked":group(&linked),"alreadyLinked":group(&already),"linkedCount":linked.len(),"invalidUrls":invalid}),
            )
        }
        PullRequestLinksRemove => {
            if args["states"].as_array().is_none_or(Vec::is_empty) {
                return Err("Pass at least one pull request state".into());
            }
            let current = load_links(ctx.state_dir, ctx.conversation_id, &repo.slug)?;
            let numbers = current
                .values()
                .filter(|entry| in_state(entry, args))
                .filter_map(|entry| entry["number"].as_u64())
                .collect::<Vec<_>>();
            watch::stop(ctx, repo, &numbers).await?;
            let (removed, remaining) = edit(ctx, repo, |links| {
                let mut removed: BTreeMap<String, Vec<u64>> = BTreeMap::new();
                links.retain(|_, item| {
                    let remove = item["number"]
                        .as_u64()
                        .is_some_and(|number| numbers.contains(&number))
                        && in_state(item, args);
                    if remove {
                        let state = item["state"].as_str().expect("matched state").to_owned();
                        removed
                            .entry(state)
                            .or_default()
                            .push(item["number"].as_u64().expect("matched PR"));
                    }
                    !remove
                });
                (
                    removed,
                    links
                        .values()
                        .filter(|entry| entry.get("number").is_some())
                        .count(),
                )
            })
            .await?;
            let count = removed.values().map(Vec::len).sum::<usize>();
            let unlinked = removed.into_iter().map(|(state,numbers)|json!({"host":"github.com","repository":repo.slug,"state":state,"numbers":numbers})).collect::<Vec<_>>();
            Ok(json!({"unlinked":unlinked,"unlinkedCount":count,"remaining":remaining}))
        }
        _ => unreachable!(),
    }
}

fn in_state(item: &Value, args: &Value) -> bool {
    args["states"]
        .as_array()
        .is_none_or(|states| states.contains(&item["state"]))
}
