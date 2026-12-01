use std::{
    fs,
    io::{Read, Write},
};

const ISSUE: &str = r#"{"number":7,"html_url":"https://github.com/owner/project/issues/7","title":"Fixture issue","state":"open","body":"Issue body","comments":1,"labels":[],"assignees":[]}"#;
const PR: &str = r#"{"number":42,"state":"open","title":"Fixture PR","body":"PR body","head":{"ref":"feature","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},"base":{"ref":"main"},"draft":false}"#;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|command| command == "run") {
        assert_eq!(
            args,
            [
                "run",
                "view",
                "18",
                "--repo",
                "owner/project",
                "--job",
                "19",
                "--log"
            ]
        );
        println!("first line\nlast line");
        return;
    }
    assert_eq!(&args[..4], ["api", "--hostname", "github.com", "--method"]);
    let method = &args[4];
    let path = &args[5];
    let mut body = String::new();
    if args.len() > 6 {
        assert_eq!(&args[6..], ["--input", "-"]);
        std::io::stdin().read_to_string(&mut body).unwrap();
    }
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("requests.txt")
        .unwrap();
    writeln!(log, "{method} {path} {body}").unwrap();
    let response = match (method.as_str(), path.as_str()) {
        ("GET","repos/owner/project/issues/7") => ISSUE.to_owned(),
        ("GET", p) if p.starts_with("search/issues?") && p.contains("repo%3Aowner%2Fproject") =>
            format!(r#"{{"total_count":2,"items":[{ISSUE}]}}"#),
        ("POST","repos/owner/project/issues") if body.contains("literal -f as text") =>
            ISSUE.replace("\"number\":7", "\"number\":8"),
        ("POST","repos/owner/project/issues/7/comments") if body == r#"{"body":"A fixture comment"}"# =>
            r#"{"html_url":"https://github.com/owner/project/issues/7#issuecomment-1"}"#.to_owned(),
        ("PATCH","repos/owner/project/issues/7") if body == r#"{"state":"closed"}"# =>
            ISSUE.replace("\"open\"", "\"closed\""),
        ("GET", p) if p.starts_with("repos/owner/project/pulls?") && p.contains("owner%3Afeature") =>
            "[{\"number\":42}]".to_owned(),
        ("GET","repos/owner/project/pulls/42") if fs::exists("merged").unwrap() =>
            PR.replace("\"state\":\"open\"", "\"state\":\"closed\",\"merged\":true"),
        ("GET","repos/owner/project/pulls/42") => PR.to_owned(),
        ("POST","repos/owner/project/pulls/42/reviews") if body.contains(r#""event":"APPROVE""#) && body.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa") => "{}".to_owned(),
        ("PUT","repos/owner/project/pulls/42/merge") if body.contains(r#""merge_method":"squash""#) && body.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa") => {
            fs::write("merged", b"").unwrap();
            r#"{"merged":true}"#.to_owned()
        }
        ("GET","repos/owner/project/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/check-runs?per_page=100") =>
            r#"{"total_count":1,"check_runs":[{"name":"build","status":"completed","conclusion":"failure","details_url":"https://github.com/owner/project/actions/runs/18/job/19","app":{"slug":"github-actions"}}]}"#.to_owned(),
        ("GET","repos/owner/project/actions/runs/18/jobs?per_page=100") =>
            r#"{"jobs":[{"id":19,"html_url":"https://github.com/owner/project/actions/runs/18/job/19","head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}"#.to_owned(),
        ("POST","repos/owner/project/actions/jobs/19/rerun") if body == "{}" => "{}".to_owned(),
        ("POST","graphql") if body.contains("closedByPullRequestsReferences") =>
            r#"{"data":{"repository":{"issue":{"comments":{"totalCount":1,"nodes":[{"id":"c1","body":"Latest feedback"}]},"closedByPullRequestsReferences":{"nodes":[{"url":"https://github.com/owner/project/pull/42","title":"Fixture PR","state":"OPEN"}]}}}}}"#.to_owned(),
        ("POST","graphql") if body.contains("reviewThreads") =>
            r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"id":"test-thread","isResolved":false,"comments":{"totalCount":0,"nodes":[]}}]}}}}}"#.to_owned(),
        ("POST","graphql") if body.contains("search(query:") =>
            r#"{"data":{"search":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"number":42,"url":"https://github.com/owner/project/pull/42","title":"Fixture PR","state":"OPEN","isDraft":false,"headRefName":"feature","baseRefName":"main"}]}}}"#.to_owned(),
        ("GET","repos/owner/project/pulls/42/files?per_page=100") =>
            r#"[{"filename":"src/main.rs","status":"modified","additions":2,"deletions":1,"patch":"@@ -20,3 +21,4 @@\n-old\n+new"}]"#.to_owned(),
        _ => panic!("Unexpected fixture call {method} {path} {body}"),
    };
    println!("{response}");
}
