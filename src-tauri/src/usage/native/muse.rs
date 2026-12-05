use super::*;
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

pub(crate) async fn discover_home() -> Result<Option<PathBuf>, String> {
    let Some(paths) = std::env::var_os("PATH") else {
        return Ok(None);
    };
    let names: &[&str] = if cfg!(windows) {
        &["muse.exe", "muse.cmd", "muse.bat"]
    } else {
        &["muse"]
    };
    let Some(bin) = std::env::split_paths(&paths)
        .filter(|p| p.is_absolute())
        .flat_map(|p| names.iter().map(move |n| p.join(n)))
        .find(|p| p.is_file())
    else {
        return Ok(None);
    };
    let mut child = crate::external_agents::spawn::cli_probe_command(bin)
        .args([
            "serve",
            "--disable-shell",
            "--disable-write",
            "--no-session-log",
        ])
        .env_remove("META_API_KEY")
        .env("MUSE_NO_AUTO_UPDATE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Muse initialize: {e}"))?;
    let probe = async {
        let mut stdin = child.stdin.take()?;
        stdin.write_all(concat!(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"kivio","title":"Kivio","version":"1"},"capabilities":{"requestedCapabilities":[]}}}"#, "\n").as_bytes()).await.ok()?;
        let mut lines = tokio::io::BufReader::new(child.stdout.take()?.take(1024 * 1024)).lines();
        while let Some(line) = lines.next_line().await.ok()? {
            let frame: Value = serde_json::from_str(&line).ok()?;
            if frame["id"] != 1 {
                continue;
            }
            let home = directories::BaseDirs::new()?;
            let path = expand(frame["result"]["museHome"].as_str()?, home.home_dir());
            return path.is_absolute().then_some(path);
        }
        None
    };
    let result = tokio::time::timeout(Duration::from_secs(5), probe).await;
    let _ = child.kill().await;
    result
        .map_err(|_| "Muse initialize timed out")?
        .map(Some)
        .ok_or_else(|| "Muse did not return its data directory".into())
}

pub(super) fn parse(v: &Value) -> Option<UsageRecord> {
    let event = &v["payload"]["event"];
    let session = string(&v["stream"], "id");
    if v["schema_version"] != 1
        || v["record_type"] != "event"
        || v["payload_type"] != "runtime.session"
        || !matches!(v["payload_schema_version"].as_u64(), Some(1 | 3))
        || v["stream"]["kind"] != "session"
        || session.is_empty()
        || string(v, "id").is_empty()
        || !matches!(
            string(event, "kind"),
            "model_completed" | "automated_review_completed"
        )
    {
        return None;
    }
    let u = &event["usage"];
    let read = ["cache_read_tokens", "cached_input_tokens", "cached_tokens"]
        .iter()
        .find_map(|key| u[*key].as_u64())
        .unwrap_or(0);
    let output = count(u, "output_tokens");
    let mut usage = tokens(
        count(u, "input_tokens"),
        output,
        read,
        count(u, "cache_write_tokens"),
        true,
    );
    usage.reasoning_tokens = Some(count(u, "reasoning_tokens").min(output));
    let model = event["model"]
        .as_str()
        .unwrap_or(string(&event["model"], "model_id"));
    let key = v["payload"]["source_run_record_id"]
        .as_str()
        .unwrap_or(string(v, "id"));
    if key.is_empty() {
        return None;
    }
    record(
        "muse",
        session,
        key,
        model,
        v["recorded_at"].as_i64()? / 1000,
        usage,
        None,
    )
}
