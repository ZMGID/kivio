use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{
    command, command_configured, executable, schema as object, Context, DeveloperTool,
    DeveloperTool::*,
};

mod guides;
pub(super) mod links;
mod pull_request;
#[cfg(test)]
mod tests;
pub(super) mod watch;

const MAX_JSON: usize = 4 * 1024 * 1024;
const ISSUES: &str = "issues";
const PULLS: &str = "pull";
const ISSUE_DETAIL: &str = r#"query($owner:String!,$repo:String!,$number:Int!){
  repository(owner:$owner,name:$repo){issue(number:$number){
    comments(last:30){totalCount nodes{id body createdAt author{login}}}
    closedByPullRequestsReferences(first:20){nodes{url title state}}
  }}
}"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Repository {
    pub(super) slug: String,
    remote_url: String,
    branch: Option<String>,
    head: Option<String>,
    gh: PathBuf,
}

impl Repository {
    pub(super) async fn resolve(cwd: &Path) -> Result<Self, String> {
        let gh = executable("gh").ok_or("GitHub CLI (gh) is required")?;
        let git = executable("git").ok_or("Git is required")?;
        let (remote, slug) = resolve_origin(cwd, &git).await?;
        let branch = git_text(cwd, &git, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .ok();
        let head = git_text(cwd, &git, &["rev-parse", "--verify", "HEAD"])
            .await
            .ok();
        Ok(Self {
            slug,
            remote_url: remote,
            branch,
            head,
            gh,
        })
    }

    pub(super) fn validate_scope(
        &self,
        args: &Value,
        conversation: &str,
        project: Option<&str>,
    ) -> Result<(), String> {
        for property in ["repository", "scope"] {
            if let Some(value) = args[property].as_str() {
                if !value.eq_ignore_ascii_case(&self.slug) {
                    return Err("The repository must match the conversation's GitHub origin".into());
                }
            }
        }
        if args["host"]
            .as_str()
            .is_some_and(|host| !host.eq_ignore_ascii_case("github.com"))
            || args["threadId"]
                .as_str()
                .is_some_and(|id| id != conversation)
            || args["projectId"]
                .as_str()
                .is_some_and(|id| project != Some(id))
            || args["environmentId"]
                .as_str()
                .is_some_and(|id| id != "local")
        {
            return Err(
                "The target must match the current conversation and local workspace".into(),
            );
        }
        Ok(())
    }

    pub(super) fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    async fn gh(&self, cwd: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>, String> {
        command(cwd, &self.gh, args, None, limit).await
    }

    async fn api(
        &self,
        cwd: &Path,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut args = vec!["api", "--hostname", "github.com", "--method", method, path];
        let data = body.map(|body| body.to_string());
        if data.is_some() {
            args.extend(["--input", "-"]);
        }
        let bytes = command(
            cwd,
            &self.gh,
            &args,
            data.as_deref().map(str::as_bytes),
            MAX_JSON,
        )
        .await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|error| format!("Invalid GitHub response: {error}"))
    }

    fn path(&self, suffix: &str) -> String {
        format!("repos/{}/{}", self.slug, suffix)
    }

    async fn push_branch(&self, cwd: &Path, branch: &str, head: &str) -> Result<(), String> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let git = executable("git").ok_or("Git is required")?;
        let isolated = isolated_git_objects(cwd, &git).await?;
        let token = self
            .gh(cwd, &["auth", "token", "--hostname", "github.com"], 8192)
            .await?;
        let token = std::str::from_utf8(&token)
            .map_err(|_| "GitHub CLI returned an invalid token")?
            .trim();
        if token.is_empty()
            || !token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        {
            return Err("GitHub CLI returned an invalid token".into());
        }
        let authentication = format!(
            "Authorization: Basic {}",
            STANDARD.encode(format!("x-access-token:{token}"))
        );
        let url = format!("https://github.com/{}.git", self.slug);
        let reference = format!("{head}:refs/heads/{branch}");
        command_configured(
            isolated.path(),
            &git,
            &[
                "push",
                "--no-verify",
                "--no-follow-tags",
                "--",
                &url,
                &reference,
            ],
            None,
            64 * 1024,
            |command| {
                isolated_config(command)
                    .env("GIT_CONFIG_COUNT", "4")
                    .env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraHeader")
                    .env("GIT_CONFIG_VALUE_0", &authentication)
                    .env("GIT_CONFIG_KEY_1", "http.followRedirects")
                    .env("GIT_CONFIG_VALUE_1", "false")
                    .env("GIT_CONFIG_KEY_2", "protocol.allow")
                    .env("GIT_CONFIG_VALUE_2", "never")
                    .env("GIT_CONFIG_KEY_3", "protocol.https.allow")
                    .env("GIT_CONFIG_VALUE_3", "always");
            },
        )
        .await?;
        Ok(())
    }

    fn url(&self, kind: &str, number: u64) -> String {
        repository_url(&self.slug, kind, number)
    }

    fn number_from_url(&self, value: &str, kind: &str) -> Result<u64, String> {
        let url = url::Url::parse(value).map_err(|_| "Invalid GitHub URL")?;
        let pieces = github_url_parts(&url).ok_or("The target must be on github.com")?;
        let [owner, repo, actual_kind, number] = pieces.as_slice() else {
            return Err("Expected a GitHub issue or pull request URL".into());
        };
        if !format!("{owner}/{repo}").eq_ignore_ascii_case(&self.slug) || *actual_kind != kind {
            return Err("The target must belong to the conversation's GitHub repository".into());
        }
        parse_number(number)
    }

    fn issue_number(&self, args: &Value) -> Result<u64, String> {
        match (args["url"].as_str(), args["key"].as_str()) {
            (Some(url), None) => self.number_from_url(url, ISSUES),
            (None, Some(key)) => parse_number(key.strip_prefix('#').unwrap_or(key)),
            _ => Err("Pass exactly one issue URL or key".into()),
        }
    }

    async fn pull_number(&self, cwd: &Path, args: &Value) -> Result<u64, String> {
        match (args["url"].as_str(), args["number"].as_u64()) {
            (Some(url), None) => self.number_from_url(url, PULLS),
            (None, Some(number)) if number > 0 => Ok(number),
            (None, None) => self
                .branch_pull(cwd)
                .await?
                .ok_or("No open pull request for the current branch; pass number".into()),
            _ => Err("Pass exactly one pull request URL or positive number".into()),
        }
    }

    async fn branch_pull(&self, cwd: &Path) -> Result<Option<u64>, String> {
        let branch = self
            .branch
            .as_deref()
            .ok_or("The workspace has no current branch; pass a pull request number")?;
        let owner = self.slug.split('/').next().expect("qualified repository");
        let query = query_string(&[("head", &format!("{owner}:{branch}")), ("state", "open")]);
        let pulls = self
            .api(cwd, "GET", &self.path(&format!("pulls?{query}")), None)
            .await?;
        Ok(array(&pulls)?.first().and_then(|pr| pr["number"].as_u64()))
    }

    async fn graphql(&self, cwd: &Path, query: &str, variables: Value) -> Result<Value, String> {
        let result = self
            .api(
                cwd,
                "POST",
                "graphql",
                Some(json!({"query":query,"variables":variables})),
            )
            .await?;
        if let Some(errors) = result["errors"]
            .as_array()
            .filter(|errors| !errors.is_empty())
        {
            let message = errors
                .iter()
                .filter_map(|error| error["message"].as_str())
                .next()
                .unwrap_or("unknown error");
            return Err(format!("GitHub GraphQL: {message}"));
        }
        Ok(result["data"].clone())
    }
}

fn repository_url(repository: &str, kind: &str, number: u64) -> String {
    format!("https://github.com/{repository}/{kind}/{number}")
}

async fn git_text(cwd: &Path, git: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = command(cwd, git, args, None, 64 * 1024).await?;
    String::from_utf8(bytes)
        .map(|text| text.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| "Git returned an invalid UTF-8 reference".into())
}

fn isolated_config(command: &mut tokio::process::Command) -> &mut tokio::process::Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env_remove("GIT_EXEC_PATH")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
}

async fn isolated_git_objects(cwd: &Path, git: &Path) -> Result<tempfile::TempDir, String> {
    let objects = git_text(
        cwd,
        git,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )
    .await?;
    if !Path::new(&objects).is_absolute() || objects.contains(['\n', '\r']) {
        return Err("The Git object directory is invalid".into());
    }
    // Only committed objects cross into this repository. Its config cannot run workspace hooks or credential helpers.
    let isolated = tempfile::tempdir().map_err(|error| error.to_string())?;
    command_configured(
        isolated.path(),
        git,
        &["init", "--bare", "--template=", "--object-format=sha1"],
        None,
        64 * 1024,
        |command| {
            isolated_config(command);
        },
    )
    .await?;
    let info = isolated.path().join("objects").join("info");
    std::fs::create_dir_all(&info).map_err(|error| error.to_string())?;
    std::fs::write(info.join("alternates"), format!("{objects}\n"))
        .map_err(|error| error.to_string())?;
    Ok(isolated)
}

fn github_url_parts(url: &url::Url) -> Option<Vec<&str>> {
    if url.host_str() != Some("github.com") || url.port().is_some() || url.password().is_some() {
        return None;
    }
    Some(url.path_segments()?.collect())
}

pub(super) fn issue_url_slug(value: &str) -> Result<String, String> {
    let url = url::Url::parse(value).map_err(|_| "Invalid GitHub issue URL")?;
    let parts = github_url_parts(&url).ok_or("Expected a GitHub issue URL")?;
    let [owner, repo, "issues", number] = parts.as_slice() else {
        return Err("Expected a GitHub issue URL".into());
    };
    if url.scheme() != "https" || !url.username().is_empty() {
        return Err("Expected an HTTPS GitHub issue URL".into());
    }
    parse_number(number)?;
    Ok(format!("{owner}/{repo}"))
}

pub(super) async fn origin_matches(cwd: &Path, slug: &str) -> bool {
    origin_slug(cwd)
        .await
        .is_some_and(|origin| origin.eq_ignore_ascii_case(slug))
}

pub(super) async fn origin_slug(cwd: &Path) -> Option<String> {
    let git = executable("git")?;
    resolve_origin(cwd, &git).await.ok().map(|(_, slug)| slug)
}

async fn resolve_origin(cwd: &Path, git: &Path) -> Result<(String, String), String> {
    let remote = git_text(cwd, git, &["remote", "get-url", "origin"])
        .await
        .map_err(|error| format!("The current workspace needs a GitHub origin remote: {error}"))?;
    let slug =
        remote_slug(&remote).ok_or("The current workspace's origin must be on github.com")?;
    Ok((remote, slug))
}

fn remote_slug(remote: &str) -> Option<String> {
    let parsed;
    let parts = if let Some(path) = remote.strip_prefix("git@github.com:") {
        path.split('/').collect::<Vec<_>>()
    } else {
        parsed = url::Url::parse(remote).ok()?;
        if !matches!(
            (parsed.scheme(), parsed.username()),
            ("https", "") | ("ssh", "git")
        ) || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return None;
        }
        github_url_parts(&parsed)?
    };
    let [owner, repo] = parts.as_slice() else {
        return None;
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if owner.is_empty()
        || repo.is_empty()
        || *owner == "."
        || *owner == ".."
        || repo == "."
        || repo == ".."
        || !owner
            .bytes()
            .chain(repo.bytes())
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn query_string(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn parse_number(input: &str) -> Result<u64, String> {
    input
        .parse::<u64>()
        .ok()
        .filter(|number| *number > 0 && input.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or("Expected a positive GitHub number".into())
}

fn array(value: &Value) -> Result<&Vec<Value>, String> {
    value
        .as_array()
        .ok_or("GitHub returned an unexpected response".into())
}

fn save_json(path: &Path, state: &impl serde::Serialize) -> Result<(), String> {
    use std::io::Write;
    let directory = path.parent().ok_or("State path has no directory")?;
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("Could not create state directory: {error}"))?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut temporary, state).map_err(|error| error.to_string())?;
    temporary.flush().map_err(|error| error.to_string())?;
    temporary
        .persist(path)
        .map_err(|error| format!("Could not save developer tool state: {error}"))?;
    Ok(())
}

fn load_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid developer tool state: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(format!("Could not read developer tool state: {error}")),
    }
}

fn text(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max})
}
fn options(values: &[&str]) -> Value {
    json!({"type":"string","enum":values})
}
fn strings(max_items: usize, item_schema: Value) -> Value {
    json!({"type":"array","maxItems":max_items,"items":item_schema})
}
fn integer(maximum: u64) -> Value {
    json!({"type":"integer","minimum":1,"maximum":maximum})
}

pub(super) fn schema(tool: DeveloperTool) -> Value {
    let string = text(1024);
    let body = json!({"type":"string","maxLength":65536});
    let number = integer(i64::MAX as u64);
    let boolean = json!({"type":"boolean"});
    let mut properties = match tool {
        Issues => {
            json!({"projectId":string,"state":options(&["open","closed","all"]),"query":text(200),"limit":integer(100),"cursors":{"type":"object","additionalProperties":text(32)}})
        }
        Issue | IssueComment | IssueState | IssueLink | IssueUnlink => {
            json!({"projectId":string,"key":text(20),"url":string})
        }
        IssueCreate => {
            json!({"projectId":string,"scope":string,"title":string,"body":body,"labels":strings(50,text(100)),"assignees":strings(25,text(100))})
        }
        IssueLinks => json!({"threadId":string}),
        PullRequestLinksAdd => {
            json!({"environmentId":string,"threadId":string,"urls":strings(50,string.clone())})
        }
        PullRequestLinksRemove | PullRequestLinks => {
            json!({"environmentId":string,"threadId":string,"states":strings(3,options(&["open","closed","merged"])),"cursor":text(32)})
        }
        PullRequestLink | PullRequestUnlink | PullRequestWatch | PullRequestUnwatch
        | PullRequestGuideRead => {
            json!({"environmentId":string,"threadId":string,"url":string,"repository":string,"number":number,"host":string})
        }
        PullRequestGuidesWrite => {
            let target = object(
                json!({"url":string,"repository":string,"number":number,"host":string}),
                &[],
            );
            json!({"environmentId":string,"pullRequests":{"type":"array","minItems":1,"maxItems":20,"items":target}})
        }
        PullRequests => {
            json!({"environmentId":string,"state":options(&["open","closed","merged","all"]),"involvement":options(&["all","reviewing","authored"]),"query":text(200),"limit":integer(100),"cursor":text(512)})
        }
        PullRequestCreate => {
            json!({"environmentId":string,"title":string,"body":body,"base":string,"draft":boolean,"private":boolean})
        }
        _ => json!({"environmentId":string,"repository":string,"number":number}),
    };
    let required: &[&str] = match tool {
        IssueCreate => &["title"],
        IssueComment => {
            properties["body"] = text(65536);
            &["body"]
        }
        IssueState => {
            properties["state"] = options(&["open", "closed"]);
            &["state"]
        }
        IssueLink | IssueUnlink => {
            properties["threadId"] = string;
            &[]
        }
        PullRequestLinksAdd => &["urls"],
        PullRequestLinksRemove => &["states"],
        PullRequestWatch => {
            properties["until"] = options(&["checks", "merged"]);
            &[]
        }
        PullRequestGuidesWrite => &["pullRequests"],
        PullRequest => {
            properties["include"] = strings(
                5,
                options(&["body", "checks", "threads", "comments", "diff"]),
            );
            properties["includeResolved"] = boolean;
            properties["cursor"] = text(256);
            &[]
        }
        PullRequestCreate => &["title", "body"],
        PullRequestUpdate => {
            for (key, definition) in [
                ("title", string),
                ("body", body),
                ("ready", boolean),
                ("state", options(&["open", "closed"])),
                ("addLabels", strings(25, text(100))),
                ("removeLabels", strings(25, text(100))),
                ("requestReviewers", strings(25, text(100))),
            ] {
                properties[key] = definition;
            }
            &[]
        }
        PullRequestRespond => {
            properties["reviewThreadId"] = string;
            properties["body"] = text(65536);
            properties["resolved"] = boolean;
            &[]
        }
        PullRequestReview => {
            properties["verdict"] = options(&["approve", "request-changes", "comment"]);
            properties["expectedHeadSha"] = text(40);
            properties["body"] = body;
            properties["comments"] = strings(
                50,
                object(
                    json!({"path":string,"line":number,"startLine":number,"side":options(&["old","new"]),"body":text(65536)}),
                    &["path", "line", "body"],
                ),
            );
            &["verdict"]
        }
        PullRequestMerge => {
            properties["expectedHeadSha"] = text(40);
            properties["method"] = options(&["merge", "squash", "rebase", "fast-forward"]);
            properties["auto"] = boolean.clone();
            properties["stack"] = boolean;
            &["expectedHeadSha"]
        }
        CiLogs | CiRerun => {
            properties["check"] = string;
            if tool == CiLogs {
                properties["tailLines"] = integer(2_000);
            }
            &[]
        }
        _ => &[],
    };
    object(properties, required)
}

pub(super) async fn call(
    tool: DeveloperTool,
    context: &Context<'_>,
    repo: &Repository,
    args: &Value,
) -> Result<Value, String> {
    let cwd = context.cwd;
    match tool {
        Issues => {
            let limit = args["limit"].as_u64().unwrap_or(30);
            let page = args["cursors"][&repo.slug]
                .as_str()
                .map(parse_number)
                .transpose()?
                .unwrap_or(1);
            let items = list_issues(context, repo, args, page, limit).await?;
            let next = items
                .1
                .map(|next| json!({(&repo.slug): next.to_string()}))
                .unwrap_or_else(|| json!({}));
            Ok(json!({"issues":items.0,"nextCursors":next,"errors":[]}))
        }
        IssueCreate => {
            let mut body =
                json!({"title":args["title"],"body":args["body"].as_str().unwrap_or("")});
            for key in ["labels", "assignees"] {
                if let Some(value) = args.get(key) {
                    body[key] = value.clone();
                }
            }
            let issue = repo
                .api(cwd, "POST", &repo.path("issues"), Some(body))
                .await?;
            Ok(issue_summary(context, repo, &issue))
        }
        Issue | IssueComment | IssueState => {
            let number = repo.issue_number(args)?;
            let endpoint = repo.path(&format!("issues/{number}"));
            let issue = repo.api(cwd, "GET", &endpoint, None).await?;
            if issue.get("pull_request").is_some() {
                return Err("The GitHub number refers to a pull request".into());
            }
            let mut result = issue_summary(context, repo, &issue);
            match tool {
                IssueComment => {
                    let comment = repo
                        .api(
                            cwd,
                            "POST",
                            &format!("{endpoint}/comments"),
                            Some(json!({"body":args["body"]})),
                        )
                        .await?;
                    result["commentUrl"] = comment["html_url"].clone();
                }
                IssueState => {
                    let updated = repo
                        .api(
                            cwd,
                            "PATCH",
                            &endpoint,
                            Some(json!({"state":args["state"]})),
                        )
                        .await?;
                    result = issue_summary(context, repo, &updated);
                }
                Issue => {
                    let (owner, name) = repo.slug.split_once('/').expect("qualified repository");
                    let data = repo
                        .graphql(
                            cwd,
                            ISSUE_DETAIL,
                            json!({"owner":owner,"repo":name,"number":number}),
                        )
                        .await?;
                    let details = data
                        .pointer("/repository/issue")
                        .ok_or("GitHub returned no issue details")?;
                    let comments = array(&details["comments"]["nodes"])?;
                    result["comments"] = json!(comments
                        .iter()
                        .map(|comment|json!({"id":comment["id"],"author":comment["author"]["login"],"body":comment["body"],"createdAt":comment["createdAt"]}))
                        .collect::<Vec<_>>());
                    result["commentsTruncated"] = json!(
                        details["comments"]["totalCount"].as_u64().unwrap_or(0)
                            > comments.len() as u64
                    );
                    result["states"] = json!(["open", "closed"]);
                    result["body"] = json!(issue["body"].as_str().unwrap_or(""));
                    result["createdAt"] = issue["created_at"].clone();
                    result["closedAt"] = issue["closed_at"].clone();
                    result["linkedPullRequests"] = json!(array(&details["closedByPullRequestsReferences"]["nodes"])?
                        .iter().map(|pr|json!({"url":pr["url"],"title":pr["title"],"state":pr["state"].as_str().unwrap_or("").to_ascii_lowercase(),"closesIssue":true})).collect::<Vec<_>>());
                }
                _ => unreachable!(),
            }
            Ok(result)
        }
        IssueLink
        | IssueUnlink
        | IssueLinks
        | PullRequestLink
        | PullRequestLinksAdd
        | PullRequestUnlink
        | PullRequestLinksRemove
        | PullRequestLinks => links::call(tool, context, repo, args).await,
        PullRequestGuidesWrite | PullRequestGuideRead => {
            guides::call(tool, context, repo, args).await
        }
        _ => pull_request::call(tool, context, repo, args).await,
    }
}

async fn list_issues(
    context: &Context<'_>,
    repo: &Repository,
    args: &Value,
    page: u64,
    limit: u64,
) -> Result<(Vec<Value>, Option<u64>), String> {
    let query = search(repo, args, "issue");
    let params = query_string(&[
        ("q", &query),
        ("sort", "updated"),
        ("order", "desc"),
        ("per_page", &limit.to_string()),
        ("page", &page.to_string()),
    ]);
    let result = repo
        .api(context.cwd, "GET", &format!("search/issues?{params}"), None)
        .await?;
    let items = array(&result["items"])?
        .iter()
        .filter(|item| {
            item["html_url"]
                .as_str()
                .is_some_and(|url| repo.number_from_url(url, ISSUES).is_ok())
        })
        .map(|item| issue_summary(context, repo, item))
        .collect();
    let more = page.saturating_mul(limit) < result["total_count"].as_u64().unwrap_or(0).min(1000);
    Ok((items, more.then(|| page + 1)))
}

fn search(repo: &Repository, args: &Value, kind: &str) -> String {
    let mut query = format!("repo:{} is:{kind}", repo.slug);
    let state = args["state"].as_str().unwrap_or("open");
    if state != "all" {
        query.push_str(&format!(" is:{state}"));
    }
    query.push_str(match args["involvement"].as_str() {
        Some("reviewing") => " review-requested:@me",
        Some("authored") => " author:@me",
        _ => "",
    });
    if let Some(phrase) = args["query"].as_str() {
        let phrase = phrase.replace(['"', '\\'], " ");
        query.push_str(&format!(" \"{phrase}\""));
    }
    query
}

fn issue_summary(context: &Context<'_>, repo: &Repository, issue: &Value) -> Value {
    let number = issue["number"].as_u64().unwrap_or(0);
    let labels = issue["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|label| label["name"].as_str())
        .collect::<Vec<_>>();
    let assignees = issue["assignees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|user| user["login"].as_str())
        .collect::<Vec<_>>();
    json!({"projectId":context.project_id,"tracker":"github","host":"github.com","scope":repo.slug,"key":number.to_string(),
        "displayKey":format!("#{number}"),"url":repo.url(ISSUES,number),"title":issue["title"],"state":issue["state"],
        "author":issue["user"]["login"],"labels":labels,"assignees":assignees,"updatedAt":issue["updated_at"],"commentCount":issue["comments"]})
}

fn comment_summary(comment: &Value) -> Value {
    json!({"id":comment["id"].to_string(),"author":comment["user"]["login"],"body":comment["body"],"createdAt":comment["created_at"]})
}
