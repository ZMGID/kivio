use super::*;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Fixture {
    directory: tempfile::TempDir,
    repository: Repository,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("mock_gh.rs");
        let binary = directory
            .path()
            .join(format!("mock_gh{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&source, include_str!("mock_gh.rs")).unwrap();
        let compiled = std::process::Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let repository = Repository {
            slug: "owner/project".into(),
            remote_url: "https://github.com/owner/project.git".into(),
            branch: Some("feature".into()),
            head: Some(HEAD.into()),
            gh: binary,
        };
        Self {
            directory,
            repository,
        }
    }

    async fn invoke(&self, tool: DeveloperTool, args: Value) -> Result<Value, String> {
        let context = Context {
            cwd: self.directory.path(),
            state_dir: self.directory.path(),
            conversation_id: "test-thread",
            project_id: Some("test-project"),
        };
        crate::chat::tools::schema::validate_arguments(&tool.definition()["inputSchema"], &args)?;
        self.repository
            .validate_scope(&args, context.conversation_id, context.project_id)?;
        call(tool, &context, &self.repository, &args).await
    }

    fn requests(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("requests.txt")).unwrap_or_default()
    }
}

#[tokio::test]
async fn issues_serialize_writes_and_keep_idempotent_thread_links() {
    let fixture = Fixture::new();
    let issue = fixture.invoke(Issue, json!({"key":"#7"})).await.unwrap();
    assert_eq!(issue["comments"][0]["body"], "Latest feedback");
    assert_eq!(
        issue["linkedPullRequests"][0]["url"],
        "https://github.com/owner/project/pull/42"
    );
    let listed = fixture.invoke(Issues, json!({"limit":1})).await.unwrap();
    assert_eq!(listed["issues"][0]["key"], "7");
    assert_eq!(listed["nextCursors"]["owner/project"], "2");
    let created = fixture
        .invoke(
            IssueCreate,
            json!({"title":"Fixture","body":"literal -f as text"}),
        )
        .await
        .unwrap();
    assert_eq!(created["key"], "8");
    let commented = fixture
        .invoke(IssueComment, json!({"key":"7","body":"A fixture comment"}))
        .await
        .unwrap();
    assert_eq!(
        commented["commentUrl"],
        "https://github.com/owner/project/issues/7#issuecomment-1"
    );
    let closed = fixture
        .invoke(IssueState, json!({"key":"7","state":"closed"}))
        .await
        .unwrap();
    assert_eq!(closed["state"], "closed");
    for expected in [false, true] {
        let linked = fixture.invoke(IssueLink, json!({"key":"7"})).await.unwrap();
        assert_eq!(linked["alreadyLinked"], expected);
    }
    let listed = fixture.invoke(IssueLinks, json!({})).await.unwrap();
    assert_eq!(listed["issues"].as_array().unwrap().len(), 1);
    assert_eq!(listed["issues"][0]["title"], "Fixture issue");
    let unlinked = fixture
        .invoke(IssueUnlink, json!({"key":"7"}))
        .await
        .unwrap();
    assert_eq!(unlinked["wasLinked"], true);
    assert_eq!(
        fixture.invoke(IssueLinks, json!({})).await.unwrap()["issues"],
        json!([])
    );
    let before = fixture.requests();
    assert!(fixture
        .invoke(
            Issue,
            json!({"url":"https://github.com/other/project/issues/7"})
        )
        .await
        .is_err());
    assert!(fixture
        .invoke(Issue, json!({"key":"7","cwd":"C:/Elsewhere"}))
        .await
        .is_err());
    assert_eq!(fixture.requests(), before);
}

#[tokio::test]
async fn pr_reviews_and_merge_use_exact_head_and_actions_job_identity() {
    let fixture = Fixture::new();
    let created = fixture
        .invoke(PullRequestCreate, json!({"title":"Use existing","body":""}))
        .await
        .unwrap();
    assert_eq!(created["created"], false);
    let listed = fixture.invoke(PullRequestLinks, json!({})).await.unwrap();
    assert_eq!(listed["pullRequests"][0]["number"], 42);
    let listed = fixture.invoke(PullRequests, json!({})).await.unwrap();
    assert_eq!(listed["pullRequests"][0]["headBranch"], "feature");
    let pr = fixture
        .invoke(
            PullRequest,
            json!({"number":42,"include":["body","threads"]}),
        )
        .await
        .unwrap();
    assert_eq!(pr["headSha"], HEAD);
    assert_eq!(pr["checks"]["failed"], json!(["build"]));
    assert_eq!(pr["conversation"]["reviewThreads"][0]["id"], "test-thread");
    let logs = fixture
        .invoke(CiLogs, json!({"number":42,"tailLines":1}))
        .await
        .unwrap();
    assert_eq!(logs["checks"][0]["log"], "last line");
    assert_eq!(logs["checks"][0]["truncated"], true);
    let rerun = fixture
        .invoke(CiRerun, json!({"number":42,"check":"build"}))
        .await
        .unwrap();
    assert_eq!(rerun["checks"][0]["rerun"], true);
    let stale = fixture
        .invoke(
            PullRequestMerge,
            json!({"number":42,"expectedHeadSha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}),
        )
        .await;
    assert!(stale.unwrap_err().contains("head changed"));
    assert!(!fixture.requests().contains("PUT "));
    let review = fixture
        .invoke(
            PullRequestReview,
            json!({"number":42,"verdict":"approve","expectedHeadSha":HEAD}),
        )
        .await
        .unwrap();
    assert_eq!(review["number"], 42);
    let merge = fixture
        .invoke(
            PullRequestMerge,
            json!({"number":42,"expectedHeadSha":HEAD,"method":"squash"}),
        )
        .await
        .unwrap();
    assert_eq!(merge["state"], "merged");
    assert!(fixture
        .requests()
        .contains("POST repos/owner/project/actions/jobs/19/rerun"));
}

#[tokio::test]
async fn a_review_guide_persists_a_real_hunk_from_the_approved_repository() {
    let fixture = Fixture::new();
    let start = fixture
        .invoke(
            PullRequestGuidesWrite,
            json!({"pullRequests":[{"number":42},{"number":42,"repository":"other/project"}]}),
        )
        .await
        .unwrap();
    assert_eq!(start["guides"][0]["outcome"], "started");
    assert_eq!(start["guides"][1]["outcome"], "failed");
    let guide = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let result = fixture
                .invoke(PullRequestGuideRead, json!({"number":42}))
                .await
                .unwrap();
            if result["run"]["_tag"] != "Running" {
                break result;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(guide["stale"], false);
    assert_eq!(
        guide["guide"]["stops"][0]["excerpts"][0],
        json!({"path":"src/main.rs","side":"new","start":21,"end":24,"caption":"First changed hunk"})
    );
}

#[tokio::test]
async fn isolated_git_push_reads_commit_objects_without_workspace_git_config() {
    let git = executable("git").expect("Git required");
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path();
    git_text(cwd, &git, &["init", "--template="]).await.unwrap();
    git_text(
        cwd,
        &git,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    )
    .await
    .unwrap();
    git_text(
        cwd,
        &git,
        &[
            "config",
            "credential.helper",
            "!unexpected-workspace-helper",
        ],
    )
    .await
    .unwrap();
    git_text(
        cwd,
        &git,
        &[
            "config",
            "url.ext::unexpected.insteadOf",
            "https://github.com/owner/project.git",
        ],
    )
    .await
    .unwrap();
    let head = git_text(cwd, &git, &["rev-parse", "HEAD"]).await.unwrap();
    let isolated = isolated_git_objects(cwd, &git).await.unwrap();
    let bytes = command_configured(
        isolated.path(),
        &git,
        &["cat-file", "-t", &head],
        None,
        1024,
        |command| {
            isolated_config(command);
        },
    )
    .await
    .unwrap();
    assert_eq!(String::from_utf8(bytes).unwrap().trim(), "commit");
    let bytes = command_configured(
        isolated.path(),
        &git,
        &["config", "--local", "--list"],
        None,
        1024,
        |command| {
            isolated_config(command);
        },
    )
    .await
    .unwrap();
    let config = String::from_utf8(bytes).unwrap();
    assert!(!config.contains("unexpected"), "{config}");
    assert!(remote_slug("ext::unexpected").is_none());
    assert!(remote_slug("https://github.com.attacker.example/owner/project").is_none());
    assert_eq!(
        remote_slug("git@github.com:owner/project.git").as_deref(),
        Some("owner/project")
    );
}
