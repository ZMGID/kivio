use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::ToolOutput;
use crate::{
    chat::{
        orchestration::{approve_once, workspace_source},
        storage::{self, resolve_conversation_project},
    },
    external_agents::{spawn::AgentChild, workspace::resolve_loaded_cwd},
};

pub(crate) mod device;
mod github;

macro_rules! developer_tools {
    ($($variant:ident => ($name:literal, $write:literal, $description:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum DeveloperTool { $($variant),+ }

        const TOOLS: &[DeveloperTool] = &[$(DeveloperTool::$variant),+];

        impl DeveloperTool {
            fn metadata(self) -> (&'static str, bool, &'static str) {
                match self { $(Self::$variant => ($name, $write, $description)),+ }
            }
        }
    };
}

developer_tools! {
    Issues => ("list_issues", false, "List GitHub issues in this workspace or the registered project selected by projectId."),
    Issue => ("read_issue", false, "Read a GitHub issue by key and optional projectId, or by URL from a registered repository, including recent comments."),
    IssueCreate => ("create_issue", true, "Create an issue in the current workspace's GitHub repository."),
    IssueComment => ("comment_on_issue", true, "Post a GitHub issue comment."),
    IssueState => ("set_issue_state", true, "Close or reopen a GitHub issue."),
    IssueLink => ("link_issue", true, "Link a GitHub issue to the current conversation."),
    IssueUnlink => ("unlink_issue", true, "Remove a GitHub issue link from the current conversation."),
    IssueLinks => ("list_thread_issues", false, "List GitHub issues linked to the current conversation."),
    PullRequestLink => ("link_pull_request", true, "Link a GitHub pull request (PR) URL to the current conversation; call after opening or pushing to a PR outside pull_request_create."),
    PullRequestLinksAdd => ("link_pull_requests", true, "Link several GitHub pull requests (PRs) to the current conversation."),
    PullRequestUnlink => ("unlink_pull_request", true, "Remove a GitHub pull request link from the current conversation."),
    PullRequestLinksRemove => ("unlink_pull_requests", true, "Remove GitHub pull request links in the selected states."),
    PullRequestLinks => ("list_thread_pull_requests", false, "List GitHub pull requests (PRs) linked to the current conversation."),
    PullRequestWatch => ("watch_pull_request", true, "Watch a GitHub pull request (PR) and wake this conversation on meaningful CI or review changes; end your turn instead of polling with sleep or gh --watch."),
    PullRequestUnwatch => ("unwatch_pull_request", true, "Stop watching a GitHub pull request. Its conversation link remains."),
    PullRequestGuidesWrite => ("write_pull_request_guides", true, "Generate review guides from GitHub pull request diffs in the current repository."),
    PullRequestGuideRead => ("read_pull_request_guide", false, "Read a saved GitHub pull request review guide and check whether its head changed."),
    PullRequest => ("pull_request_read", false, "Read a GitHub pull request (PR). Include body, checks, threads, comments or diff for more detail."),
    PullRequests => ("pull_request_list", false, "List GitHub pull requests (PRs) in the current workspace's repository."),
    PullRequestCreate => ("pull_request_create", true, "Push the current workspace branch, open a GitHub pull request (PR), and link it to this conversation."),
    PullRequestUpdate => ("pull_request_update", true, "Update a GitHub pull request's text, labels, reviewers, ready status or open state."),
    PullRequestRespond => ("pull_request_respond", true, "Comment on a GitHub pull request, or reply to and resolve a review thread."),
    PullRequestReview => ("pull_request_review", true, "Review a GitHub pull request against an exact commit."),
    PullRequestMerge => ("pull_request_merge", true, "Merge a GitHub pull request only if its head matches expectedHeadSha."),
    CiLogs => ("ci_logs", false, "Read the tail of GitHub Actions CI job logs for a GitHub pull request."),
    CiRerun => ("ci_rerun", true, "Rerun GitHub Actions CI jobs for a GitHub pull request."),
    DeviceList => ("device_list", false, "List local Android devices/emulators and iOS Simulators for the Kivio Device panel."),
    DeviceOpen => ("device_open", true, "Open a local Android device/emulator or iOS Simulator for this conversation and return its bound control command; prefer device_* over raw adb/xcrun simctl UI steps."),
    DeviceScreenshot => ("device_screenshot", false, "Capture a PNG from a device opened by this conversation."),
    DeviceClose => ("device_close", true, "Close this conversation's device selection and optionally shut down its emulator or simulator."),
}

pub(super) fn definitions(writable: bool, allow_watches: bool) -> impl Iterator<Item = Value> {
    TOOLS
        .iter()
        .copied()
        .filter(move |tool| writable || !tool.metadata().1)
        .filter(move |tool| {
            allow_watches
                || !matches!(
                    tool,
                    DeveloperTool::PullRequestWatch | DeveloperTool::PullRequestUnwatch
                )
        })
        .map(DeveloperTool::definition)
}

pub(super) fn find(name: &str) -> Option<DeveloperTool> {
    TOOLS.iter().copied().find(|tool| tool.metadata().0 == name)
}

impl DeveloperTool {
    fn is_device(self) -> bool {
        matches!(
            self,
            Self::DeviceList | Self::DeviceOpen | Self::DeviceScreenshot | Self::DeviceClose
        )
    }

    fn definition(self) -> Value {
        let (name, write, description) = self.metadata();
        json!({
            "name": name, "description": description,
            "inputSchema": if self.is_device() { device::schema(self) } else { github::schema(self) },
            "annotations": {"readOnlyHint": !write, "openWorldHint": true},
        })
    }

    pub(super) async fn call(
        self,
        app: &AppHandle,
        conversation_id: &str,
        grant: Option<&str>,
        arguments: &Value,
    ) -> Result<ToolOutput, String> {
        let (name, write, _) = self.metadata();
        crate::chat::tools::schema::validate_arguments(
            &self.definition()["inputSchema"],
            arguments,
        )?;
        let thread = workspace_source(app, conversation_id, grant, write)?;
        let source_cwd = resolve_loaded_cwd(app, &thread)?;
        let mut cwd = source_cwd.clone();
        let mut project = resolve_conversation_project(app, &thread)?;
        let source_project_id = project.as_ref().map(|p| p.id.clone());
        let issue_target = matches!(
            self,
            Self::Issues | Self::Issue | Self::IssueCreate | Self::IssueComment | Self::IssueState
        );
        if issue_target {
            if let Some(id) = arguments["projectId"].as_str() {
                if project.as_ref().is_none_or(|p| p.id != id) {
                    let target = storage::find_project_by_id(app, id)?;
                    cwd = crate::external_agents::workspace::project_cli_root(target.clone())?;
                    project = Some(target);
                }
            } else if self == Self::Issue {
                if let Some(url) = arguments["url"].as_str() {
                    let slug = github::issue_url_slug(url)?;
                    if !github::origin_matches(&cwd, &slug).await {
                        let mut found = None;
                        for target in storage::load_project_index(app)?.projects {
                            let Ok(root) =
                                crate::external_agents::workspace::project_cli_root(target.clone())
                            else {
                                continue;
                            };
                            if github::origin_matches(&root, &slug).await {
                                found = Some((root, target));
                                break;
                            }
                        }
                        let (root, target) =
                            found.ok_or("No registered project matches this GitHub issue URL")?;
                        cwd = root;
                        project = Some(target);
                    }
                }
            }
        }
        let state_dir = state_directory(app)?;
        let context = Context {
            cwd: &cwd,
            state_dir: &state_dir,
            conversation_id,
            project_id: project.as_ref().map(|project| project.id.as_str()),
        };
        let repo = if self.is_device() {
            None
        } else {
            let repo = github::Repository::resolve(&cwd).await?;
            repo.validate_scope(arguments, conversation_id, context.project_id)?;
            Some(repo)
        };
        if write {
            let mut details = arguments.clone();
            if let Some(repo) = &repo {
                details["repository"] = json!(repo.slug);
                if let Some(branch) = repo.branch() {
                    details["branch"] = json!(branch);
                }
            } else {
                details["hostId"] = json!("local");
            }
            details["cwd"] = json!(cwd);
            if context.project_id != source_project_id.as_deref() {
                details["project_id"] = json!(context.project_id);
            }
            if !matches!(
                self,
                Self::IssueLink
                    | Self::IssueUnlink
                    | Self::PullRequestLink
                    | Self::PullRequestLinksAdd
                    | Self::PullRequestUnlink
                    | Self::PullRequestLinksRemove
            ) {
                approve_once(app, conversation_id, name, &details).await?;
            }
            let current = workspace_source(app, conversation_id, grant, true)?;
            if resolve_loaded_cwd(app, &current)? != source_cwd {
                return Err("The conversation's working directory changed during approval".into());
            }
            if context.project_id != source_project_id.as_deref() {
                let target = storage::find_project_by_id(
                    app,
                    context.project_id.ok_or("Missing target project")?,
                )?;
                if crate::external_agents::workspace::project_cli_root(target)? != cwd {
                    return Err("The target project changed during approval".into());
                }
            }
            if let Some(repo) = &repo {
                if github::Repository::resolve(&cwd).await? != *repo {
                    return Err(
                        "The GitHub repository or local branch changed during approval".into(),
                    );
                }
            }
        }
        let result = match repo {
            Some(repo) if matches!(self, Self::PullRequestWatch | Self::PullRequestUnwatch) => {
                let result =
                    github::watch::change(app, self, &context, &repo, grant, arguments).await?;
                if self == Self::PullRequestWatch {
                    app.state::<super::KivioServer>().resume_developer(app);
                }
                Ok(result.into())
            }
            Some(repo) => github::call(self, &context, &repo, arguments)
                .await
                .map(Into::into),
            None => device::call(app, self, &context, arguments).await,
        };
        if result.is_ok()
            && matches!(
                self,
                Self::PullRequestLink
                    | Self::PullRequestLinksAdd
                    | Self::PullRequestUnlink
                    | Self::PullRequestLinksRemove
                    | Self::PullRequestWatch
                    | Self::PullRequestUnwatch
            )
        {
            emit_pull_requests_changed(app, conversation_id);
        }
        result
    }
}

pub(crate) use github::links::LinkedPullRequest;
pub(crate) use github::watch::remove_thread_watches;
pub(super) use github::watch::{resume, WatchWorker};

pub(crate) async fn load_linked_pull_requests(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<(PathBuf, Vec<LinkedPullRequest>), String> {
    let conversation = storage::load_conversation(app, conversation_id)?;
    let cwd = resolve_loaded_cwd(app, &conversation)?;
    let Some(repository) = github::origin_slug(&cwd).await else {
        return Ok((cwd, Vec::new()));
    };
    let links = github::links::pull_requests_for_dock(
        &state_directory(app)?,
        conversation_id,
        &repository,
    )?;
    Ok((cwd, links))
}

fn emit_pull_requests_changed(app: &AppHandle, conversation_id: &str) {
    let _ = app.emit("dock-pr-links-changed", conversation_id);
}

struct Context<'a> {
    cwd: &'a Path,
    state_dir: &'a Path,
    conversation_id: &'a str,
    project_id: Option<&'a str>,
}

fn state_directory(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?
        .join("developer-tools"))
}

async fn read_capped(mut pipe: impl AsyncRead + Unpin, cap: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut pipe)
        .take((cap + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > cap {
        return Err(std::io::Error::other(format!("output exceeds {cap} bytes")));
    }
    Ok(bytes)
}

async fn command(
    cwd: &Path,
    program: &Path,
    arguments: &[&str],
    input: Option<&[u8]>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    command_configured(cwd, program, arguments, input, max_bytes, |_| {}).await
}

async fn command_configured(
    cwd: &Path,
    program: &Path,
    arguments: &[&str],
    input: Option<&[u8]>,
    max_bytes: usize,
    configure: impl FnOnce(&mut tokio::process::Command),
) -> Result<Vec<u8>, String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments)
        .current_dir(cwd)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_HOST", "github.com")
        .env_remove("GH_REPO")
        .env_remove("DEBUG")
        .env_remove("GH_DEBUG")
        .env_remove("GH_FORCE_TTY")
        .env_remove("ADB_SERVER_SOCKET")
        .env_remove("ANDROID_ADB_SERVER_ADDRESS")
        .env_remove("ANDROID_ADB_SERVER_PORT")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("NO_COLOR", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_TRACE") || name == "GIT_CURL_VERBOSE" {
            command.env_remove(name);
        }
    }
    configure(&mut command);
    let mut child = AgentChild::spawn(&mut command)
        .map_err(|error| format!("{} could not start: {error}", program.display()))?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let stdin = child.stdin.take();
    let send = async {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            stdin.write_all(input).await?;
        }
        Ok::<_, std::io::Error>(())
    };
    let (status, stdout, stderr, ()) = tokio::time::timeout(Duration::from_secs(100), async {
        tokio::try_join!(
            child.wait(),
            read_capped(stdout, max_bytes),
            read_capped(stderr, 64 * 1024),
            send
        )
    })
    .await
    .map_err(|_| {
        format!(
            "{} timed out; its outcome may be unknown",
            program.display()
        )
    })?
    .map_err(|error| format!("{} failed: {error}", program.display()))?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim().chars().take(2_000).collect::<String>();
        return Err(format!(
            "{} exited with {status}: {detail}",
            program.display()
        ));
    }
    Ok(stdout)
}

fn executable(program: &str) -> Option<std::path::PathBuf> {
    let filename = if cfg!(windows) {
        format!("{program}.exe")
    } else {
        program.to_owned()
    };
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&filename))
        .find(|path| path.is_file())
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
