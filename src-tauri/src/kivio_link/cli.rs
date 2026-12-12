//! Headless CLI subcommands on the `kivio` binary:
//! - `kivio up [--lan] [--host <ip>] [--port 3773] [--data-dir <dir>] [--link] [--relay-url <url>] [--token <cloudToken>] [--for <email>]`
//! - `kivio pair [--url <base>] [--data-dir <dir>] [--json]`
//! - `kivio status [--data-dir <dir>] [--json]`
//! - `kivio link [login [--provider google|github] [--no-open]] [--relay-url <url>] [--token <cloudToken>] [--for <email>] [--unlink] [--approve-device <code>] [--revoke-device <jkt>] [--require-approval <bool>] [--data-dir <dir>] [--json]`

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::remote_web::types::{RemoteWebBindMode, RemoteWebConfig};

use super::auth::EnvironmentAuthStore;
use super::environment::EnvironmentDescriptorService;
use super::ownership::{
    is_server_ownership_held, load_or_init_local_admin_token, read_local_admin_token,
    read_persisted_server_runtime, OwnershipError, ServerOwnershipGuard,
};
use super::storage::load_or_init_environment_id;
use super::tunnel::{KivioLinkHostConnector, KivioLinkHostUpdateInput, DEFAULT_KIVIO_LINK_URL};

#[derive(Clone, Debug)]
pub enum HeadlessCliCommand {
    Up(UpOptions),
    Pair(PairOptions),
    Status(StatusOptions),
    Link(LinkOptions),
    Version,
    Help,
}

#[derive(Clone, Debug)]
pub struct UpOptions {
    pub lan: bool,
    pub port: u16,
    pub data_dir: Option<PathBuf>,
    pub link: bool,
    pub relay_url: Option<String>,
    pub cloud_token: Option<String>,
    pub for_email: Option<String>,
    pub label: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PairOptions {
    pub url: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub json: bool,
}

#[derive(Clone, Debug)]
pub struct StatusOptions {
    pub data_dir: Option<PathBuf>,
    pub json: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OAuthLoginProvider {
    Google,
    Github,
}

impl OAuthLoginProvider {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "google" => Ok(Self::Google),
            "github" => Ok(Self::Github),
            other => Err(format!(
                "unsupported OAuth provider `{other}` (expected `google` or `github`)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Github => "github",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LinkOptions {
    pub login: bool,
    pub provider: Option<OAuthLoginProvider>,
    pub no_open: bool,
    pub relay_url: Option<String>,
    pub cloud_token: Option<String>,
    pub for_email: Option<String>,
    pub label: Option<String>,
    pub unlink: bool,
    pub approve_device: Option<String>,
    pub revoke_device: Option<String>,
    pub require_approval: Option<bool>,
    pub data_dir: Option<PathBuf>,
    pub json: bool,
}

pub fn build_cli_device_login_url(
    relay_url: &str,
    user_code: &str,
    provider: Option<OAuthLoginProvider>,
) -> String {
    let base = relay_url.trim().trim_end_matches('/');
    let encoded_code: String =
        url::form_urlencoded::byte_serialize(user_code.trim().as_bytes()).collect();
    match provider {
        Some(p) => format!(
            "{base}/api/v1/auth/{}/start?user_code={encoded_code}",
            p.as_str()
        ),
        None => format!("{base}/device?user_code={encoded_code}"),
    }
}

pub fn parse_headless_cli(
    first: &str,
    rest: Vec<String>,
) -> Result<Option<HeadlessCliCommand>, String> {
    match first {
        "--version" | "-V" | "version" => Ok(Some(HeadlessCliCommand::Version)),
        "--help" | "-h" | "help" => Ok(Some(HeadlessCliCommand::Help)),
        "up" | "serve" => {
            let mut opts = UpOptions {
                lan: false,
                port: 3773,
                data_dir: None,
                link: false,
                relay_url: None,
                cloud_token: None,
                for_email: None,
                label: None,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--lan" => opts.lan = true,
                    "--host" => {
                        i += 1;
                        let host = rest.get(i).ok_or("--host requires an address")?;
                        opts.lan = host == "0.0.0.0" || host == "::";
                    }
                    "--port" | "-p" => {
                        i += 1;
                        let val = rest.get(i).ok_or("--port requires a port number")?;
                        opts.port = val
                            .parse::<u16>()
                            .map_err(|_| format!("invalid port: {val}"))?;
                        if opts.port < 1024 {
                            return Err("port must be between 1024 and 65535".into());
                        }
                    }
                    "--data-dir" | "--base-dir" => {
                        i += 1;
                        let dir = rest.get(i).ok_or("--data-dir requires a path")?;
                        opts.data_dir = Some(PathBuf::from(dir));
                    }
                    "--link" => opts.link = true,
                    "--relay-url" => {
                        i += 1;
                        opts.relay_url =
                            Some(rest.get(i).ok_or("--relay-url requires a URL")?.to_owned());
                        opts.link = true;
                    }
                    "--token" => {
                        i += 1;
                        opts.cloud_token =
                            Some(rest.get(i).ok_or("--token requires a token")?.to_owned());
                        opts.link = true;
                    }
                    "--for" => {
                        i += 1;
                        opts.for_email =
                            Some(rest.get(i).ok_or("--for requires an email")?.to_owned());
                        opts.link = true;
                    }
                    "--label" => {
                        i += 1;
                        opts.label = Some(rest.get(i).ok_or("--label requires a name")?.to_owned());
                    }
                    "--help" | "-h" => return Ok(Some(HeadlessCliCommand::Help)),
                    other => return Err(format!("unknown `kivio up` option: {other}")),
                }
                i += 1;
            }
            Ok(Some(HeadlessCliCommand::Up(opts)))
        }
        "pair" => {
            let mut opts = PairOptions {
                url: None,
                data_dir: None,
                json: false,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--url" => {
                        i += 1;
                        opts.url = Some(rest.get(i).ok_or("--url requires a base URL")?.to_owned());
                    }
                    "--data-dir" | "--base-dir" => {
                        i += 1;
                        opts.data_dir = Some(PathBuf::from(
                            rest.get(i).ok_or("--data-dir requires a path")?,
                        ));
                    }
                    "--json" => opts.json = true,
                    "--help" | "-h" => return Ok(Some(HeadlessCliCommand::Help)),
                    other => return Err(format!("unknown `kivio pair` option: {other}")),
                }
                i += 1;
            }
            Ok(Some(HeadlessCliCommand::Pair(opts)))
        }
        "status" => {
            let mut opts = StatusOptions {
                data_dir: None,
                json: false,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--data-dir" | "--base-dir" => {
                        i += 1;
                        opts.data_dir = Some(PathBuf::from(
                            rest.get(i).ok_or("--data-dir requires a path")?,
                        ));
                    }
                    "--json" => opts.json = true,
                    "--help" | "-h" => return Ok(Some(HeadlessCliCommand::Help)),
                    other => return Err(format!("unknown `kivio status` option: {other}")),
                }
                i += 1;
            }
            Ok(Some(HeadlessCliCommand::Status(opts)))
        }
        "link" => {
            let mut opts = LinkOptions::default();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "login" | "--login" => opts.login = true,
                    "--provider" => {
                        i += 1;
                        let raw = rest
                            .get(i)
                            .ok_or("--provider requires `google` or `github`")?;
                        opts.provider = Some(OAuthLoginProvider::parse(raw)?);
                        opts.login = true;
                    }
                    "--no-open" => opts.no_open = true,
                    "unlink" | "--unlink" => opts.unlink = true,
                    "status" => {}
                    "--relay-url" => {
                        i += 1;
                        opts.relay_url =
                            Some(rest.get(i).ok_or("--relay-url requires a URL")?.to_owned());
                    }
                    "--token" => {
                        i += 1;
                        opts.cloud_token =
                            Some(rest.get(i).ok_or("--token requires a token")?.to_owned());
                    }
                    "--for" => {
                        i += 1;
                        opts.for_email =
                            Some(rest.get(i).ok_or("--for requires an email")?.to_owned());
                    }
                    "--label" => {
                        i += 1;
                        opts.label = Some(rest.get(i).ok_or("--label requires a name")?.to_owned());
                    }
                    "--approve-device" => {
                        i += 1;
                        opts.approve_device = Some(
                            rest.get(i)
                                .ok_or("--approve-device requires a code or thumbprint")?
                                .to_owned(),
                        );
                    }
                    "--revoke-device" => {
                        i += 1;
                        opts.revoke_device = Some(
                            rest.get(i)
                                .ok_or("--revoke-device requires a thumbprint")?
                                .to_owned(),
                        );
                    }
                    "--require-approval" => {
                        i += 1;
                        let v = rest
                            .get(i)
                            .ok_or("--require-approval requires true or false")?;
                        opts.require_approval =
                            Some(matches!(v.as_str(), "true" | "1" | "yes" | "on"));
                    }
                    "--data-dir" | "--base-dir" => {
                        i += 1;
                        opts.data_dir = Some(PathBuf::from(
                            rest.get(i).ok_or("--data-dir requires a path")?,
                        ));
                    }
                    "--json" => opts.json = true,
                    "--help" | "-h" => return Ok(Some(HeadlessCliCommand::Help)),
                    other => {
                        if let Some(raw_provider) = other.strip_prefix("--provider=") {
                            opts.provider = Some(OAuthLoginProvider::parse(raw_provider)?);
                            opts.login = true;
                        } else {
                            return Err(format!("unknown `kivio link` option: {other}"));
                        }
                    }
                }
                i += 1;
            }
            if opts.login && opts.unlink {
                return Err("cannot combine `kivio link login` with `--unlink`".into());
            }
            Ok(Some(HeadlessCliCommand::Link(opts)))
        }
        _ => Ok(None),
    }
}

fn resolve_cli_data_dir(override_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        return dir
            .canonicalize()
            .map_err(|e| format!("canonicalize {}: {e}", dir.display()));
    }
    let dir = crate::app_data::app_data_dir()
        .ok_or_else(|| "Could not determine application data directory".to_owned())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

pub fn run_headless_command(cmd: HeadlessCliCommand) -> ExitCode {
    match cmd {
        HeadlessCliCommand::Version => {
            println!("kivio v{}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        HeadlessCliCommand::Help => {
            println!(
                "Kivio v{} — Desktop & Headless Multi-Device Host\n\n\
                 USAGE:\n  \
                   kivio up [--lan] [--port 3773] [--data-dir <dir>] [--link] [--relay-url <url>] [--token <jwt>] [--for <email>]\n  \
                   kivio pair [--url <base>] [--data-dir <dir>] [--json]\n  \
                   kivio status [--data-dir <dir>] [--json]\n  \
                   kivio link login [--provider google|github] [--relay-url <url>] [--no-open] [--json]\n  \
                   kivio link [--relay-url <url>] [--token <jwt>] [--for <email>] [--unlink] [--approve-device <code>] [--revoke-device <jkt>] [--json]\n",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        HeadlessCliCommand::Up(opts) => crate::run_headless_daemon(opts),
        HeadlessCliCommand::Pair(opts) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio cli runtime");
            match rt.block_on(exec_pair(opts)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("Error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        HeadlessCliCommand::Status(opts) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio cli runtime");
            match rt.block_on(exec_status(opts)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("Error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        HeadlessCliCommand::Link(opts) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio cli runtime");
            match rt.block_on(exec_link(opts)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("Error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

async fn call_running_local_rpc(
    data_dir: &Path,
    cmd: &str,
    args: Value,
) -> Result<Option<Value>, String> {
    let Some(runtime) = read_persisted_server_runtime(data_dir)? else {
        return Ok(None);
    };
    if runtime.port == 0 {
        return Ok(None);
    }
    let Some(admin_token) = read_local_admin_token(data_dir) else {
        return Ok(None);
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = match client
        .post(format!("http://127.0.0.1:{}/api/v1/rpc", runtime.port))
        .bearer_auth(admin_token)
        .json(&json!({ "cmd": cmd, "args": args }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Local Kivio server returned {status}: {body}"));
    }
    let val: Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(Some(val))
}

async fn exec_pair(opts: PairOptions) -> Result<(), String> {
    let data_dir = resolve_cli_data_dir(opts.data_dir.as_deref())?;
    let Some(val) = call_running_local_rpc(
        &data_dir,
        "remote_web_create_pairing",
        json!({ "preferredBaseUrl": opts.url }),
    )
    .await?
    else {
        return Err(format!(
            "No running Kivio server owns {}. Start `kivio up` or open Kivio Desktop first.",
            data_dir.display()
        ));
    };

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Pairing URL:  {}\nPairing Code: {}\nExpires At:   {}",
            val["pairingUrl"].as_str().unwrap_or_default(),
            val["code"].as_str().unwrap_or_default(),
            val["expiresAt"].as_i64().unwrap_or_default(),
        );
    }
    Ok(())
}

async fn exec_status(opts: StatusOptions) -> Result<(), String> {
    let data_dir = resolve_cli_data_dir(opts.data_dir.as_deref())?;
    let env_id = load_or_init_environment_id(&data_dir)?;
    let locked = is_server_ownership_held(&data_dir);
    let runtime = read_persisted_server_runtime(&data_dir)?;
    let mut live_descriptor = None;

    if let Some(rt) = &runtime {
        if rt.port > 0 {
            if let Ok(client) = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(1500))
                .build()
            {
                if let Ok(resp) = client
                    .get(format!("http://127.0.0.1:{}/api/v1/descriptor", rt.port))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        live_descriptor = resp.json::<Value>().await.ok();
                    }
                }
            }
        }
    }

    let link_snapshot = if let Ok(Some(snap)) =
        call_running_local_rpc(&data_dir, "kivio_link_host_snapshot", json!({})).await
    {
        Some(snap)
    } else {
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(&data_dir)?);
        let desc = Arc::new(EnvironmentDescriptorService::new(
            data_dir.clone(),
            "Kivio Host".into(),
        )?);
        let connector = KivioLinkHostConnector::load(data_dir.clone(), desc, auth)?;
        serde_json::to_value(connector.snapshot()).ok()
    };

    let report = json!({
        "environmentId": env_id,
        "dataDir": data_dir,
        "running": locked && live_descriptor.is_some(),
        "ownershipLockHeld": locked,
        "runtime": runtime,
        "descriptor": live_descriptor,
        "kivioLink": link_snapshot,
    });

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Environment ID: {}\nData Dir:       {}\nServer Running: {}\nHTTP Endpoint:  {}\nKivio Link:     {}",
            env_id,
            data_dir.display(),
            report["running"].as_bool().unwrap_or(false),
            runtime
                .as_ref()
                .map(|r| r.http_base_url.as_str())
                .unwrap_or("stopped"),
            if report["kivioLink"]["linked"].as_bool().unwrap_or(false) {
                if report["kivioLink"]["tunnelConnected"].as_bool().unwrap_or(false) {
                    "linked (tunnel online)"
                } else {
                    "linked (tunnel offline)"
                }
            } else {
                "not linked"
            }
        );
    }
    Ok(())
}

struct CliDeviceLoginOutcome {
    relay_url: String,
    launch_url: String,
    user_code: String,
    access_token: String,
    expires_in: i64,
    user: Value,
}

fn try_open_system_browser(url: &str) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    if std::env::var_os("KIVIO_NO_BROWSER").is_some() {
        return;
    }
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn build_cli_relay_http_client(relay_url: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(15));
    if relay_url.contains("127.0.0.1")
        || relay_url.contains("localhost")
        || relay_url.contains("[::1]")
    {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| e.to_string())
}

async fn perform_cli_device_login(
    relay_url: &str,
    provider: Option<OAuthLoginProvider>,
    open_browser: bool,
    json_mode: bool,
) -> Result<CliDeviceLoginOutcome, String> {
    let base = relay_url.trim().trim_end_matches('/').to_owned();
    let client = build_cli_relay_http_client(&base)?;

    let device_resp = client
        .post(format!("{base}/oauth/device"))
        .json(&json!({
            "client_id": "kivio-cli",
            "scope": "environments:all",
        }))
        .send()
        .await
        .map_err(|e| format!("request device authorization from {base}: {e}"))?;
    if !device_resp.status().is_success() {
        let status = device_resp.status();
        let body = device_resp.text().await.unwrap_or_default();
        return Err(format!(
            "Kivio Link device authorization returned {status}: {body}"
        ));
    }
    let device_json: Value = device_resp
        .json()
        .await
        .map_err(|e| format!("parse device authorization response: {e}"))?;
    let device_code = device_json
        .get("device_code")
        .or_else(|| device_json.get("deviceCode"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing device_code in /oauth/device response".to_owned())?
        .to_owned();
    let user_code = device_json
        .get("user_code")
        .or_else(|| device_json.get("userCode"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing user_code in /oauth/device response".to_owned())?
        .to_owned();
    let expires_in = device_json
        .get("expires_in")
        .or_else(|| device_json.get("expiresIn"))
        .and_then(Value::as_i64)
        .unwrap_or(600);
    let interval = device_json
        .get("interval")
        .and_then(Value::as_i64)
        .unwrap_or(4);

    let launch_url = build_cli_device_login_url(&base, &user_code, provider);
    if json_mode {
        eprintln!(
            "Open this URL in your browser to sign in to Kivio Link:\n  {launch_url}\nVerification code: {user_code}\nWaiting for authorization..."
        );
    } else {
        println!(
            "Open this URL in your browser to sign in to Kivio Link:\n  {launch_url}\nVerification code: {user_code}\nWaiting for authorization..."
        );
    }

    if open_browser {
        try_open_system_browser(&launch_url);
    }

    let mut poll_delay = if interval <= 0 {
        Duration::from_millis(40)
    } else {
        Duration::from_secs(interval as u64)
    };
    let deadline = Instant::now() + Duration::from_secs(expires_in.max(5) as u64);

    let (access_token, token_expires_in) = loop {
        if Instant::now() >= deadline {
            return Err("Device authorization timed out before browser approval.".into());
        }
        tokio::time::sleep(poll_delay).await;

        let poll_resp = client
            .post(format!("{base}/oauth/token"))
            .json(&json!({
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
                "device_code": device_code,
            }))
            .send()
            .await
            .map_err(|e| format!("poll {base}/oauth/token: {e}"))?;

        if poll_resp.status().is_success() {
            let tok_json: Value = poll_resp
                .json()
                .await
                .map_err(|e| format!("parse /oauth/token response: {e}"))?;
            let token = tok_json
                .get("access_token")
                .or_else(|| tok_json.get("accessToken"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing access_token in /oauth/token response".to_owned())?
                .to_owned();
            let ttl = tok_json
                .get("expires_in")
                .or_else(|| tok_json.get("expiresIn"))
                .and_then(Value::as_i64)
                .unwrap_or(3600);
            break (token, ttl);
        }

        let status = poll_resp.status();
        let err_json: Value = poll_resp.json().await.unwrap_or(Value::Null);
        let oauth_err = err_json
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| err_json.get("error").and_then(Value::as_str))
            .or_else(|| err_json.get("reason").and_then(Value::as_str))
            .unwrap_or("");
        if status.as_u16() == 400 && oauth_err == "authorization_pending" {
            continue;
        }
        if status.as_u16() == 400 && oauth_err == "slow_down" {
            poll_delay += Duration::from_secs(5);
            continue;
        }
        if status.as_u16() == 400 && oauth_err == "expired_token" {
            return Err(
                "Device verification code expired. Run `kivio link login` again.".into(),
            );
        }
        let detail = err_json
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err_json.get("error").and_then(Value::as_str))
            .unwrap_or("OAuth device authorization failed");
        return Err(format!("Device login failed ({status}): {detail}"));
    };

    let me_resp = client
        .get(format!("{base}/api/v1/auth/me"))
        .bearer_auth(&access_token)
        .send()
        .await
        .map_err(|e| format!("fetch {base}/api/v1/auth/me: {e}"))?;
    if !me_resp.status().is_success() {
        let status = me_resp.status();
        let body = me_resp.text().await.unwrap_or_default();
        return Err(format!(
            "Kivio Link /api/v1/auth/me returned {status}: {body}"
        ));
    }
    let me_json: Value = me_resp
        .json()
        .await
        .map_err(|e| format!("parse /api/v1/auth/me response: {e}"))?;
    let user = me_json.get("user").cloned().unwrap_or(me_json);

    Ok(CliDeviceLoginOutcome {
        relay_url: base,
        launch_url,
        user_code,
        access_token,
        expires_in: token_expires_in,
        user,
    })
}

async fn exec_link(mut opts: LinkOptions) -> Result<(), String> {
    let data_dir = resolve_cli_data_dir(opts.data_dir.as_deref())?;
    let mut login_outcome: Option<CliDeviceLoginOutcome> = None;

    if opts.login {
        let target_relay = opts
            .relay_url
            .clone()
            .or_else(|| std::env::var("KIVIO_LINK_URL").ok())
            .unwrap_or_else(|| DEFAULT_KIVIO_LINK_URL.to_owned());
        let outcome =
            perform_cli_device_login(&target_relay, opts.provider, !opts.no_open, opts.json)
                .await?;
        let expires_at_ms =
            chrono::Utc::now().timestamp_millis() + (outcome.expires_in.max(0) * 1000);
        let persisted_session = json!({
            "user": outcome.user,
            "accessToken": outcome.access_token,
            "relayUrl": outcome.relay_url,
            "expiresAt": expires_at_ms,
        });
        super::storage::client_store_write(
            &data_dir,
            "cloud_session",
            Some(&serde_json::to_string(&persisted_session).map_err(|e| e.to_string())?),
        )?;
        opts.relay_url = Some(outcome.relay_url.clone());
        opts.cloud_token = Some(outcome.access_token.clone());
        login_outcome = Some(outcome);
    }

    if let Some(code_or_jkt) = &opts.approve_device {
        let res = if let Some(val) = call_running_local_rpc(
            &data_dir,
            "kivio_link_approve_device",
            json!({ "thumbprintOrCode": code_or_jkt }),
        )
        .await?
        {
            val
        } else {
            let auth = EnvironmentAuthStore::load_or_init(&data_dir)?;
            serde_json::to_value(auth.approve_connect_device(code_or_jkt)?)
                .map_err(|e| e.to_string())?
        };
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&res).unwrap());
        } else {
            let printed = res
                .get("thumbprint")
                .and_then(Value::as_str)
                .unwrap_or(code_or_jkt);
            println!("Approved device: {printed}");
        }
        return Ok(());
    }

    if let Some(jkt) = &opts.revoke_device {
        let res = if let Some(val) = call_running_local_rpc(
            &data_dir,
            "kivio_link_revoke_device",
            json!({ "thumbprint": jkt }),
        )
        .await?
        {
            val
        } else {
            let auth = EnvironmentAuthStore::load_or_init(&data_dir)?;
            let _ = auth.revoke_connect_device(jkt)?;
            json!({ "ok": true, "revokedThumbprint": jkt })
        };
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&res).unwrap());
        } else {
            println!("Revoked device: {jkt}");
        }
        return Ok(());
    }

    let has_mutation = opts.unlink
        || opts.cloud_token.is_some()
        || opts.for_email.is_some()
        || opts.relay_url.is_some()
        || opts.label.is_some()
        || opts.require_approval.is_some();

    let mut snap_val = if has_mutation {
        let update = KivioLinkHostUpdateInput {
            enabled: (!opts.unlink).then_some(true),
            relay_url: opts
                .relay_url
                .or_else(|| std::env::var("KIVIO_LINK_URL").ok()),
            label: opts.label,
            require_connect_device_approval: opts.require_approval,
            hold_webhooks_while_offline: None,
            notifications_enabled: None,
            cloud_token: opts
                .cloud_token
                .or_else(|| std::env::var("KIVIO_LINK_TOKEN").ok()),
            for_email: opts.for_email,
            unlink: opts.unlink.then_some(true),
        };
        if let Some(val) = call_running_local_rpc(
            &data_dir,
            "kivio_link_host_update",
            json!({ "config": update }),
        )
        .await?
        {
            val
        } else {
            let auth = Arc::new(EnvironmentAuthStore::load_or_init(&data_dir)?);
            let desc = Arc::new(EnvironmentDescriptorService::new(
                data_dir.clone(),
                "Kivio Host".into(),
            )?);
            let connector = KivioLinkHostConnector::load(data_dir, desc, auth)?;
            let updated = connector.update_host_config(update).await?;
            serde_json::to_value(updated).map_err(|e| e.to_string())?
        }
    } else if let Some(val) =
        call_running_local_rpc(&data_dir, "kivio_link_host_snapshot", json!({})).await?
    {
        val
    } else {
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(&data_dir)?);
        let desc = Arc::new(EnvironmentDescriptorService::new(
            data_dir.clone(),
            "Kivio Host".into(),
        )?);
        let connector = KivioLinkHostConnector::load(data_dir, desc, auth)?;
        serde_json::to_value(connector.snapshot()).map_err(|e| e.to_string())?
    };

    if let Some(ref outcome) = login_outcome {
        if let Some(obj) = snap_val.as_object_mut() {
            obj.insert("signedInUser".into(), outcome.user.clone());
            obj.insert("verificationUrl".into(), Value::String(outcome.launch_url.clone()));
            obj.insert("userCode".into(), Value::String(outcome.user_code.clone()));
        }
    }

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&snap_val).map_err(|e| e.to_string())?
        );
    } else if let Some(pending) = snap_val.get("pendingHostRequest").filter(|v| !v.is_null()) {
        println!(
            "Created Kivio Link host approval request for {}\nRequest ID:        {}\nVerification Code: {}\nApprove this code in Settings -> Kivio Link on any signed-in device.",
            pending["email"].as_str().unwrap_or_default(),
            pending["requestId"].as_str().unwrap_or_default(),
            pending["verificationCode"].as_str().unwrap_or_default(),
        );
    } else {
        if let Some(ref outcome) = login_outcome {
            let signed_email = outcome
                .user
                .get("email")
                .and_then(Value::as_str)
                .unwrap_or("authenticated user");
            println!("Signed in to Kivio Link as {signed_email}");
        }
        println!(
            "Environment ID:   {}\nRelay URL:        {}\nLinked:           {}\nTunnel Connected: {}",
            snap_val["environmentId"].as_str().unwrap_or_default(),
            snap_val["relayUrl"]
                .as_str()
                .unwrap_or(DEFAULT_KIVIO_LINK_URL),
            snap_val["linked"].as_bool().unwrap_or(false),
            snap_val["tunnelConnected"].as_bool().unwrap_or(false),
        );
    }
    Ok(())
}

/// Pre-flight helper for `kivio up`: acquires `server-owner.sqlite` and prepares
/// `RemoteWebConfig` before initializing headless Tauri services.
pub fn prepare_headless_up(
    opts: &UpOptions,
) -> Result<(PathBuf, ServerOwnershipGuard, RemoteWebConfig), (ExitCode, String)> {
    let data_dir =
        resolve_cli_data_dir(opts.data_dir.as_deref()).map_err(|e| (ExitCode::FAILURE, e))?;
    let _ = load_or_init_local_admin_token(&data_dir).map_err(|e| (ExitCode::FAILURE, e))?;
    let guard = ServerOwnershipGuard::acquire(&data_dir).map_err(|err| match err {
        OwnershipError::AlreadyOwned { .. } => (ExitCode::from(75), err.to_string()),
        OwnershipError::Io(msg) => (ExitCode::FAILURE, msg),
    })?;
    let config = RemoteWebConfig {
        enabled: true,
        auto_start: true,
        bind_mode: if opts.lan {
            RemoteWebBindMode::Lan
        } else {
            RemoteWebBindMode::Loopback
        },
        port: opts.port,
        ssh_host_hint: String::new(),
    };
    Ok((data_dir, guard, config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };

    #[test]
    fn parses_kivio_link_login_with_and_without_provider() {
        let Some(HeadlessCliCommand::Link(default_login)) =
            parse_headless_cli("link", vec!["login".into()]).unwrap()
        else {
            panic!("expected Link command");
        };
        assert!(default_login.login);
        assert_eq!(default_login.provider, None);

        let Some(HeadlessCliCommand::Link(google_login)) = parse_headless_cli(
            "link",
            vec![
                "login".into(),
                "--provider".into(),
                "google".into(),
                "--no-open".into(),
            ],
        )
        .unwrap()
        else {
            panic!("expected Link command");
        };
        assert!(google_login.login);
        assert_eq!(google_login.provider, Some(OAuthLoginProvider::Google));
        assert!(google_login.no_open);

        let Some(HeadlessCliCommand::Link(github_login)) = parse_headless_cli(
            "link",
            vec!["login".into(), "--provider=GitHub".into()],
        )
        .unwrap()
        else {
            panic!("expected Link command");
        };
        assert!(github_login.login);
        assert_eq!(github_login.provider, Some(OAuthLoginProvider::Github));

        let err = parse_headless_cli(
            "link",
            vec!["login".into(), "--provider".into(), "gitlab".into()],
        )
        .unwrap_err();
        assert!(err.contains("unsupported OAuth provider"));
    }

    #[test]
    fn builds_expected_device_login_urls_for_google_github_and_default() {
        assert_eq!(DEFAULT_KIVIO_LINK_URL, "https://link.kivio-desktop.xyz");
        let relay = "https://link.kivio-desktop.xyz/";
        assert_eq!(
            build_cli_device_login_url(relay, "ABCD-1234", Some(OAuthLoginProvider::Google)),
            "https://link.kivio-desktop.xyz/api/v1/auth/google/start?user_code=ABCD-1234"
        );
        assert_eq!(
            build_cli_device_login_url(relay, "ABCD-1234", Some(OAuthLoginProvider::Github)),
            "https://link.kivio-desktop.xyz/api/v1/auth/github/start?user_code=ABCD-1234"
        );
        assert_eq!(
            build_cli_device_login_url(relay, "ABCD-1234", None),
            "https://link.kivio-desktop.xyz/device?user_code=ABCD-1234"
        );
    }

    #[tokio::test]
    async fn cli_device_login_polls_until_approved_and_persists_private_cloud_session() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_for_route = Arc::clone(&polls);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/kivio-link");
        let base_for_health = base_url.clone();

        let app = Router::new()
            .route(
                "/kivio-link/oauth/device",
                post(|| async {
                    Json(json!({
                        "device_code": "dc-test-999",
                        "user_code": "WXYZ-5678",
                        "verification_uri": "http://127.0.0.1/kivio-link/device",
                        "verification_uri_complete": "http://127.0.0.1/kivio-link/device?user_code=WXYZ-5678",
                        "expires_in": 120,
                        "interval": 0
                    }))
                }),
            )
            .route(
                "/kivio-link/oauth/token",
                post(move || {
                    let count = polls_for_route.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if count == 0 {
                            (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "code": "authorization_pending",
                                    "error": "authorization_pending",
                                    "message": "Waiting for user approval."
                                })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "access_token": "oauth-tok-google-1",
                                    "token_type": "Bearer",
                                    "expires_in": 3600,
                                    "scope": "environments:all"
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/kivio-link/api/v1/auth/me",
                get(|| async {
                    Json(json!({
                        "user": {
                            "id": "usr-google-42",
                            "userId": "usr-google-42",
                            "email": "founder@eastforce.io",
                            "displayName": "Founder",
                            "emailVerified": true,
                            "createdAt": "2026-12-12T00:00:00Z"
                        }
                    }))
                }),
            )
            .route(
                "/kivio-link/api/v1/health",
                get(move || {
                    let issuer = base_for_health.clone();
                    async move {
                        Json(json!({
                            "ok": true,
                            "version": "0.1.0",
                            "relayIssuer": issuer,
                            "cloudMintPublicKey": "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA1111111111111111111111111111111111111111111=\n-----END PUBLIC KEY-----"
                        }))
                    }
                }),
            )
            .route(
                "/kivio-link/api/v1/environments/link",
                post(move || {
                    let issuer = base_url.clone();
                    async move {
                        Json(json!({
                            "environmentId": "env-cli-test",
                            "environmentCredential": "env-cred-test-1",
                            "relayIssuer": issuer,
                            "cloudMintPublicKey": "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA1111111111111111111111111111111111111111111=\n-----END PUBLIC KEY-----",
                            "linkedEmail": "founder@eastforce.io",
                            "userId": "usr-google-42"
                        }))
                    }
                }),
            );

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let temp = tempfile::tempdir().unwrap();
        let relay_url = format!("http://{addr}/kivio-link");
        let outcome = perform_cli_device_login(
            &relay_url,
            Some(OAuthLoginProvider::Google),
            false,
            true,
        )
        .await
        .unwrap();

        assert_eq!(polls.load(Ordering::SeqCst), 2);
        assert_eq!(
            outcome.launch_url,
            format!("{relay_url}/api/v1/auth/google/start?user_code=WXYZ-5678")
        );
        assert_eq!(outcome.access_token, "oauth-tok-google-1");
        assert_eq!(
            outcome.user.get("email").and_then(Value::as_str),
            Some("founder@eastforce.io")
        );

        let polls_before_exec = polls.load(Ordering::SeqCst);
        exec_link(LinkOptions {
            login: true,
            provider: Some(OAuthLoginProvider::Github),
            no_open: true,
            relay_url: Some(relay_url.clone()),
            data_dir: Some(temp.path().to_path_buf()),
            json: true,
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(polls.load(Ordering::SeqCst) > polls_before_exec);

        let stored_raw = super::super::storage::client_store_read(temp.path(), "cloud_session")
            .unwrap()
            .expect("cloud_session stored");
        let stored_json: Value = serde_json::from_str(&stored_raw).unwrap();
        assert_eq!(
            stored_json["accessToken"].as_str(),
            Some("oauth-tok-google-1")
        );
        assert_eq!(
            stored_json["user"]["email"].as_str(),
            Some("founder@eastforce.io")
        );

        server_task.abort();
    }
}
