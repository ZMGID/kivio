use std::{collections::HashSet, path::Path};

use serde_json::{json, Value};

use super::{
    array, links, parse_number, query_string, search, Context, DeveloperTool, DeveloperTool::*,
    Repository, PULLS,
};

const MAX_LOG_BYTES: usize = 12 * 1024 * 1024;
const REVIEW_THREADS: &str = r#"query($owner:String!,$repo:String!,$number:Int!,$cursor:String){
  repository(owner:$owner,name:$repo){pullRequest(number:$number){
    reviewThreads(first:25,after:$cursor){pageInfo{hasNextPage endCursor} nodes{
      id path line isResolved isOutdated comments(first:20){totalCount nodes{id databaseId body createdAt author{login}}}
    }}
  }}
}"#;
const REVIEW_THREAD: &str = r#"query($id:ID!){
  node(id:$id){... on PullRequestReviewThread{
    pullRequest{number repository{nameWithOwner}} comments(first:1){nodes{databaseId}}
  }}
}"#;
const LIST_PULL_REQUESTS: &str = r#"query($query:String!,$limit:Int!,$cursor:String){
  search(query:$query,type:ISSUE,first:$limit,after:$cursor) {
    pageInfo {hasNextPage endCursor} nodes {... on PullRequest {
      number title url state isDraft author{login} headRefName baseRefName headRefOid updatedAt
      reviewDecision commits(last:1){nodes{commit{statusCheckRollup{state}}}}
    }}
  }
}"#;

pub(super) async fn call(
    tool: DeveloperTool,
    context: &Context<'_>,
    repo: &Repository,
    args: &Value,
) -> Result<Value, String> {
    let cwd = context.cwd;
    if tool == PullRequests {
        return list(cwd, repo, args).await;
    }
    if tool == PullRequestCreate {
        let result = create(cwd, repo, args).await?;
        let mut linked = result.clone();
        linked["source"] = json!("manual");
        if let Err(error) = links::record(context, repo, linked).await {
            return Err(format!(
                "The pull request exists at {}, but its conversation link failed: {error}",
                result["url"]
            ));
        }
        return Ok(result);
    }
    let number = repo.pull_number(cwd, args).await?;
    let endpoint = repo.path(&format!("pulls/{number}"));
    let pr = repo.api(cwd, "GET", &endpoint, None).await?;
    let mut result = summary(repo, &pr);
    match tool {
        PullRequest => read(cwd, repo, args, number, &pr, result).await,
        PullRequestUpdate => update(cwd, repo, args, number, &endpoint, result).await,
        PullRequestRespond => respond(cwd, repo, args, number, &endpoint, result).await,
        PullRequestReview => {
            let head = head(&pr)?;
            let event = match args["verdict"].as_str() {
                Some("approve") => "APPROVE",
                Some("request-changes") => "REQUEST_CHANGES",
                _ => "COMMENT",
            };
            check_head(args, head, event == "APPROVE")?;
            let mut body = json!({"commit_id":head,"event":event});
            if let Some(text) = args.get("body") {
                body["body"] = text.clone();
            }
            if let Some(comments) = args["comments"].as_array() {
                body["comments"] = json!(comments.iter().map(review_comment).collect::<Vec<_>>());
            }
            repo.api(cwd, "POST", &format!("{endpoint}/reviews"), Some(body))
                .await?;
            Ok(result)
        }
        PullRequestMerge => {
            if args["stack"] == true {
                return Err("GitHub does not have an atomic stack merge for this operation".into());
            }
            let head = head(&pr)?;
            check_head(args, head, true)?;
            let method = args["method"].as_str().unwrap_or("merge");
            if method == "fast-forward" {
                return Err("GitHub does not support fast-forward pull request merges".into());
            }
            if args["auto"] == true {
                repo.gh(
                    cwd,
                    &[
                        "pr",
                        "merge",
                        &number.to_string(),
                        "--repo",
                        &repo.slug,
                        &format!("--{method}"),
                        "--auto",
                        "--match-head-commit",
                        head,
                    ],
                    64 * 1024,
                )
                .await?;
            } else {
                let merged = repo
                    .api(
                        cwd,
                        "PUT",
                        &format!("{endpoint}/merge"),
                        Some(json!({"sha":head,"merge_method":method})),
                    )
                    .await?;
                if merged["merged"] != true {
                    return Err(merged["message"]
                        .as_str()
                        .unwrap_or("GitHub refused to merge")
                        .into());
                }
            }
            let latest = repo.api(cwd, "GET", &endpoint, None).await?;
            Ok(summary(repo, &latest))
        }
        CiLogs | CiRerun => {
            result["checks"] = ci(cwd, repo, args, head(&pr)?, tool == CiRerun).await?;
            Ok(result)
        }
        _ => unreachable!(),
    }
}

async fn create(cwd: &Path, repo: &Repository, args: &Value) -> Result<Value, String> {
    if args["private"] == true {
        return Err("GitHub does not offer a private pull request within a repository".into());
    }
    let branch = repo
        .branch
        .as_deref()
        .ok_or("A current branch is required")?;
    let head = repo
        .head
        .as_deref()
        .ok_or("Commit the current branch before opening a pull request")?;
    if let Some(number) = repo.branch_pull(cwd).await? {
        let pr = repo
            .api(cwd, "GET", &repo.path(&format!("pulls/{number}")), None)
            .await?;
        let mut result = summary(repo, &pr);
        result["created"] = json!(false);
        return Ok(result);
    }
    let mut base = args["base"].as_str().map(str::to_owned);
    if base.is_none() {
        let details = repo
            .api(cwd, "GET", &format!("repos/{}", repo.slug), None)
            .await?;
        base = details["default_branch"].as_str().map(str::to_owned);
    }
    let base = base.ok_or("GitHub did not return a default branch")?;
    if branch == base {
        return Err("The head and base must be different branches".into());
    }
    repo.push_branch(cwd, branch, head).await?;
    let body = json!({"head":branch,"base":base,"title":args["title"],"body":args["body"],"draft":args["draft"].as_bool().unwrap_or(false)});
    let pr = repo.api(cwd, "POST", &repo.path("pulls"), Some(body)).await;
    let (pr, created) = match pr {
        Ok(pr) => (pr, true),
        Err(error) => {
            let Some(number) = repo.branch_pull(cwd).await.ok().flatten() else {
                return Err(error);
            };
            let pr = repo
                .api(cwd, "GET", &repo.path(&format!("pulls/{number}")), None)
                .await?;
            (pr, false)
        }
    };
    let mut result = summary(repo, &pr);
    result["created"] = json!(created);
    Ok(result)
}

pub(super) fn summary(repo: &Repository, pr: &Value) -> Value {
    let number = pr["number"].as_u64().unwrap_or(0);
    let state = if pr["merged"] == true
        || !pr["merged_at"].is_null()
        || !pr["pull_request"]["merged_at"].is_null()
    {
        "merged"
    } else {
        pr["state"].as_str().unwrap_or("unknown")
    };
    json!({"repository":repo.slug,"host":"github.com","number":number,"url":repo.url(PULLS,number),
        "title":pr["title"],"state":state,"isDraft":pr["draft"].as_bool().unwrap_or(false),
        "author":pr["user"]["login"],"headBranch":pr["head"]["ref"],"baseBranch":pr["base"]["ref"],
        "headSha":pr["head"]["sha"],"updatedAt":pr["updated_at"]})
}

async fn list(cwd: &Path, repo: &Repository, args: &Value) -> Result<Value, String> {
    let mut query = search(repo, args, "pr");
    if args["state"] == "closed" {
        query.push_str(" is:unmerged");
    }
    query.push_str(" sort:updated-desc");
    let limit = args["limit"].as_u64().unwrap_or(30);
    let data = repo
        .graphql(
            cwd,
            LIST_PULL_REQUESTS,
            json!({"query":query,"limit":limit,"cursor":args["cursor"]}),
        )
        .await?;
    let search = &data["search"];
    let items = array(&search["nodes"])?.iter().filter_map(|node| {
        let url = node["url"].as_str()?;
        let number = repo.number_from_url(url, PULLS).ok()?;
        let decision = node["reviewDecision"].as_str().map(|state|state.to_ascii_lowercase().replace('_', "-"));
        let checks = match node.pointer("/commits/nodes/0/commit/statusCheckRollup/state").and_then(Value::as_str) {
            Some("SUCCESS") => Some("passing"),
            Some("FAILURE"|"ERROR") => Some("failing"),
            Some("PENDING"|"EXPECTED") => Some("pending"),
            _ => None,
        };
        Some(json!({"number":number,"url":url,"title":node["title"],"author":node["author"]["login"],
            "headBranch":node["headRefName"],"baseBranch":node["baseRefName"],"headSha":node["headRefOid"],
            "state":node["state"].as_str().unwrap_or("unknown").to_ascii_lowercase(),"isDraft":node["isDraft"],
            "reviewDecision":decision,"checksState":checks,"updatedAt":node["updatedAt"]}))
    }).collect::<Vec<_>>();
    let more = search["pageInfo"]["hasNextPage"] == true;
    let cursor = more
        .then(|| search["pageInfo"]["endCursor"].clone())
        .unwrap_or(Value::Null);
    Ok(json!({"pullRequests":items,"truncated":more,"nextCursor":cursor}))
}

async fn read(
    cwd: &Path,
    repo: &Repository,
    args: &Value,
    number: u64,
    pr: &Value,
    mut result: Value,
) -> Result<Value, String> {
    let sections = args["include"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let includes = |section: &str| sections.iter().any(|value| value == section);
    result["mergeability"] = json!(match pr["mergeable"].as_bool() {
        Some(true) => "mergeable",
        Some(false) => "conflicting",
        None => "unknown",
    });
    result["autoMergeEnabled"] = json!(!pr["auto_merge"].is_null());
    let checks = check_runs(cwd, repo, head(pr)?).await?;
    let runs = array(&checks["check_runs"])?;
    let mut passed = 0;
    let mut pending = 0;
    let mut failed = Vec::new();
    for check in runs {
        if check["status"] != "completed" {
            pending += 1;
        } else if matches!(
            check["conclusion"].as_str(),
            Some("success" | "neutral" | "skipped")
        ) {
            passed += 1;
        } else if let Some(name) = check["name"].as_str() {
            failed.push(name);
        }
    }
    result["checks"] = json!({"passed":passed,"pending":pending,"failed":failed,
        "incomplete": checks["total_count"].as_u64().unwrap_or(0) > runs.len() as u64});
    if includes("body") {
        result["body"] = json!(pr["body"].as_str().unwrap_or(""));
    }
    if includes("checks") {
        result["checkRuns"] = json!(runs.iter().map(|run| json!({"name":run["name"],"url":run["html_url"],
            "state":run["status"],"conclusion":run["conclusion"],"workflowName":run["app"]["name"]})).collect::<Vec<_>>());
    }
    let (owner, name) = repo.slug.split_once('/').expect("qualified repository");
    let details = repo
        .graphql(
            cwd,
            REVIEW_THREADS,
            json!({"owner":owner,"repo":name,"number":number,"cursor":args["cursor"]}),
        )
        .await?;
    let threads = details
        .pointer("/repository/pullRequest/reviewThreads")
        .ok_or("GitHub returned no review threads")?;
    let nodes = array(&threads["nodes"])?;
    result["unresolvedThreads"] = json!(nodes
        .iter()
        .filter(|thread| thread["isResolved"] == false)
        .count());
    let more_threads = threads["pageInfo"]["hasNextPage"] == true;
    if more_threads {
        result["unresolvedThreadsTruncated"] = json!(true);
    }
    if includes("threads") || includes("comments") {
        let mut conversation =
            json!({"truncated":more_threads,"nextCursor":threads["pageInfo"]["endCursor"]});
        if includes("threads") {
            let include_resolved = args["includeResolved"] == true;
            conversation["reviewThreads"] = json!(nodes.iter().filter(|thread| include_resolved || thread["isResolved"] == false)
                .map(|thread| {
                    let comments = thread["comments"]["nodes"].as_array();
                    json!({"id":thread["id"],"path":thread["path"],"line":thread["line"],"isResolved":thread["isResolved"],"isOutdated":thread["isOutdated"],
                        "comments":comments.into_iter().flatten().map(|comment| json!({"id":comment["id"],"author":comment["author"]["login"],"body":comment["body"],"createdAt":comment["createdAt"]})).collect::<Vec<_>>(),
                        "moreComments":thread["comments"]["totalCount"].as_u64().unwrap_or(0) > comments.map_or(0,|items|items.len()) as u64})
                }).collect::<Vec<_>>());
        }
        if includes("comments") {
            let comments = repo
                .api(
                    cwd,
                    "GET",
                    &repo.path(&format!("issues/{number}/comments?per_page=50")),
                    None,
                )
                .await?;
            if pr["comments"].as_u64().unwrap_or(0) > 50 {
                conversation["truncated"] = json!(true);
            }
            conversation["comments"] = json!(array(&comments)?
                .iter()
                .map(super::comment_summary)
                .collect::<Vec<_>>());
        }
        result["conversation"] = conversation;
    }
    if includes("diff") {
        let bytes = repo
            .gh(
                cwd,
                &[
                    "pr",
                    "diff",
                    &number.to_string(),
                    "--repo",
                    &repo.slug,
                    "--color=never",
                ],
                MAX_LOG_BYTES,
            )
            .await?;
        let diff = String::from_utf8_lossy(&bytes);
        let truncated = diff.chars().take(65_537).count() > 65_536;
        result["diff"] = json!({"patch":diff.chars().take(65_536).collect::<String>(),"truncated":truncated,"nextCursor":null});
    }
    Ok(result)
}

async fn update(
    cwd: &Path,
    repo: &Repository,
    args: &Value,
    number: u64,
    endpoint: &str,
    mut result: Value,
) -> Result<Value, String> {
    let mut body = json!({});
    for field in ["title", "body", "state"] {
        if let Some(value) = args.get(field) {
            body[field] = value.clone();
        }
    }
    let labels = args["removeLabels"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for label in labels.iter().filter_map(Value::as_str) {
        if label == "." || label == ".." {
            return Err("Invalid GitHub label".into());
        }
    }
    if body != json!({}) {
        let updated = repo.api(cwd, "PATCH", endpoint, Some(body)).await?;
        result = summary(repo, &updated);
    }
    let labels_endpoint = repo.path(&format!("issues/{number}/labels"));
    if let Some(add) = args.get("addLabels") {
        repo.api(cwd, "POST", &labels_endpoint, Some(json!({"labels":add})))
            .await?;
    }
    for label in labels.iter().filter_map(Value::as_str) {
        let escaped = url::form_urlencoded::byte_serialize(label.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        repo.api(cwd, "DELETE", &format!("{labels_endpoint}/{escaped}"), None)
            .await?;
    }
    if let Some(reviewers) = args["requestReviewers"].as_array() {
        let (teams, users): (Vec<_>, Vec<_>) = reviewers
            .iter()
            .filter_map(Value::as_str)
            .partition(|name| name.contains('/'));
        let teams = teams
            .iter()
            .filter_map(|team| team.split_once('/').map(|(_, slug)| slug))
            .collect::<Vec<_>>();
        repo.api(
            cwd,
            "POST",
            &format!("{endpoint}/requested_reviewers"),
            Some(json!({"reviewers":users,"team_reviewers":teams})),
        )
        .await?;
    }
    if let Some(ready) = args["ready"].as_bool() {
        if result["isDraft"] == ready {
            let mut command = vec!["pr", "ready"];
            let number = number.to_string();
            command.extend([number.as_str(), "--repo", repo.slug.as_str()]);
            if !ready {
                command.push("--undo");
            }
            repo.gh(cwd, &command, 64 * 1024).await?;
            result["isDraft"] = json!(!ready);
        }
    }
    Ok(result)
}

async fn respond(
    cwd: &Path,
    repo: &Repository,
    args: &Value,
    number: u64,
    endpoint: &str,
    mut result: Value,
) -> Result<Value, String> {
    let body = args["body"].as_str();
    let resolved = args["resolved"].as_bool();
    if body.is_none() && resolved.is_none() {
        return Err("Provide a comment body or a review-thread resolution".into());
    }
    if let Some(id) = args["reviewThreadId"].as_str() {
        let data = repo.graphql(cwd, REVIEW_THREAD, json!({"id":id})).await?;
        let thread = &data["node"];
        if thread["pullRequest"]["number"] != number
            || !thread["pullRequest"]["repository"]["nameWithOwner"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(&repo.slug))
        {
            return Err("The review thread does not belong to the selected pull request".into());
        }
        if let Some(body) = body {
            let parent = thread
                .pointer("/comments/nodes/0/databaseId")
                .and_then(Value::as_u64)
                .ok_or("GitHub returned no parent review comment")?;
            repo.api(
                cwd,
                "POST",
                &format!("{endpoint}/comments/{parent}/replies"),
                Some(json!({"body":body})),
            )
            .await?;
        }
        if let Some(resolved) = resolved {
            let mutation = if resolved {
                "resolveReviewThread"
            } else {
                "unresolveReviewThread"
            };
            let query = format!(
                "mutation($id:ID!){{{mutation}(input:{{threadId:$id}}){{thread{{isResolved}}}}}}"
            );
            repo.graphql(cwd, &query, json!({"id":id})).await?;
        }
    } else {
        if resolved.is_some() {
            return Err("Pass reviewThreadId to resolve or reopen a review thread".into());
        }
        let body = body.ok_or("Provide a comment body")?;
        repo.api(
            cwd,
            "POST",
            &repo.path(&format!("issues/{number}/comments")),
            Some(json!({"body":body})),
        )
        .await?;
    }
    result["replied"] = json!(body.is_some());
    result["resolved"] = json!(resolved);
    Ok(result)
}

fn review_comment(input: &Value) -> Value {
    let side = if input["side"] == "old" {
        "LEFT"
    } else {
        "RIGHT"
    };
    let mut comment =
        json!({"path":input["path"],"line":input["line"],"side":side,"body":input["body"]});
    if let Some(start_line) = input.get("startLine") {
        comment["start_line"] = start_line.clone();
        comment["start_side"] = json!(side);
    }
    comment
}

pub(super) fn head(pr: &Value) -> Result<&str, String> {
    pr["head"]["sha"]
        .as_str()
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("GitHub returned no valid pull request head SHA".into())
}

fn check_head(args: &Value, head: &str, required: bool) -> Result<(), String> {
    match args["expectedHeadSha"].as_str() {
        Some(expected) if expected.eq_ignore_ascii_case(head) => Ok(()),
        Some(_) => Err("The pull request head changed; read it again before proceeding".into()),
        None if required => Err("Pass expectedHeadSha from pull_request_read".into()),
        None => Ok(()),
    }
}

async fn check_runs(cwd: &Path, repo: &Repository, head: &str) -> Result<Value, String> {
    repo.api(
        cwd,
        "GET",
        &repo.path(&format!("commits/{head}/check-runs?per_page=100")),
        None,
    )
    .await
}

fn action_run(repo: &Repository, url: &str) -> Option<u64> {
    let parsed = url::Url::parse(url).ok()?;
    let parts = super::github_url_parts(&parsed)?;
    match parts.as_slice() {
        [owner, name, "actions", "runs", run, "job" | "jobs", _]
            if parsed.scheme() == "https"
                && parsed.username().is_empty()
                && format!("{owner}/{name}").eq_ignore_ascii_case(&repo.slug) =>
        {
            parse_number(run).ok()
        }
        _ => None,
    }
}

async fn ci(
    cwd: &Path,
    repo: &Repository,
    args: &Value,
    head: &str,
    rerun: bool,
) -> Result<Value, String> {
    let checks = check_runs(cwd, repo, head).await?;
    let runs = array(&checks["check_runs"])?;
    let selected = args["check"].as_str();
    let tail_lines = args["tailLines"].as_u64().unwrap_or(200) as usize;
    let mut found = Vec::new();
    let mut rerun_ids = HashSet::new();
    for check in runs {
        let name = check["name"].as_str().unwrap_or("");
        let is_failure = matches!(
            check["conclusion"].as_str(),
            Some("failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure")
        );
        if !selected.map_or(is_failure, |selected| selected == name) {
            continue;
        }
        if found.len() >= 10 {
            return Err("More than ten CI jobs matched; pass a specific check name".into());
        }
        let url = check["details_url"].as_str().unwrap_or_default();
        let Some(run) = action_run(repo, url).filter(|_| check["app"]["slug"] == "github-actions")
        else {
            found.push(json!({"name":name,"url":url,"log":null,"rerun":false,"truncated":false,"detail":"The check is not a GitHub Actions job in this repository."}));
            continue;
        };
        let jobs = repo
            .api(
                cwd,
                "GET",
                &repo.path(&format!(
                    "actions/runs/{run}/jobs?{}",
                    query_string(&[("per_page", "100")])
                )),
                None,
            )
            .await?;
        let job = array(&jobs["jobs"])?.iter().find(|job|job["html_url"] == url && job["head_sha"] == head)
            .and_then(|job|job["id"].as_u64()).ok_or("The GitHub Actions run does not contain the matching job for this pull request head")?;
        let mut item =
            json!({"name":name,"url":url,"log":null,"rerun":false,"truncated":false,"detail":null});
        if rerun {
            if rerun_ids.insert(job) {
                repo.api(
                    cwd,
                    "POST",
                    &repo.path(&format!("actions/jobs/{job}/rerun")),
                    Some(json!({})),
                )
                .await?;
            }
            item["rerun"] = json!(true);
        } else {
            let log = repo
                .gh(
                    cwd,
                    &[
                        "run",
                        "view",
                        &run.to_string(),
                        "--repo",
                        &repo.slug,
                        "--job",
                        &job.to_string(),
                        "--log",
                    ],
                    MAX_LOG_BYTES,
                )
                .await?;
            let log = String::from_utf8_lossy(&log);
            let mut lines = log.lines().rev().take(tail_lines + 1).collect::<Vec<_>>();
            let truncated = lines.len() > tail_lines;
            lines.truncate(tail_lines);
            lines.reverse();
            let tail = lines.join("\n");
            item["truncated"] = json!(truncated || tail.chars().take(16_385).count() > 16_384);
            item["log"] = json!(tail
                .chars()
                .rev()
                .take(16_384)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>());
        }
        found.push(item);
    }
    if selected.is_some() && found.is_empty() {
        return Err("No check with that name was found for the current pull request head".into());
    }
    Ok(json!(found))
}
