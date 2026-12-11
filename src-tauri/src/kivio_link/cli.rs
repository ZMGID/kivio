//! Headless CLI subcommands on the `kivio` binary:
//! - `kivio up [--lan] [--host <ip>] [--port 3773] [--data-dir <dir>] [--link] [--relay-url <url>] [--token <cloudToken>] [--for <email>]`
//! - `kivio pair [--url <base>] [--data-dir <dir>] [--json]`
//! - `kivio status [--data-dir <dir>] [--json]`
//! - `kivio link [--relay-url <url>] [--token <cloudToken>] [--for <email>] [--unlink] [--approve-device <code>] [--revoke-device <jkt>] [--require-approval <bool>] [--data-dir <dir>] [--json]`

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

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

#[derive(Clone, Debug, Default)]
pub struct LinkOptions {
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

pub fn parse_headless_cli(first: &str, rest: Vec<String>) -> Result<Option<HeadlessCliCommand>, String> {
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
                        opts.relay_url = Some(
                            rest.get(i)
                                .ok_or("--relay-url requires a URL")?
                                .to_owned(),
                        );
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
                        opts.label =
                            Some(rest.get(i).ok_or("--label requires a name")?.to_owned());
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
                    "unlink" | "--unlink" => opts.unlink = true,
                    "status" => {}
                    "--relay-url" => {
                        i += 1;
                        opts.relay_url = Some(
                            rest.get(i)
                                .ok_or("--relay-url requires a URL")?
                                .to_owned(),
                        );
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
                        opts.label =
                            Some(rest.get(i).ok_or("--label requires a name")?.to_owned());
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
                        opts.require_approval = Some(matches!(
                            v.as_str(),
                            "true" | "1" | "yes" | "on"
                        ));
                    }
                    "--data-dir" | "--base-dir" => {
                        i += 1;
                        opts.data_dir = Some(PathBuf::from(
                            rest.get(i).ok_or("--data-dir requires a path")?,
                        ));
                    }
                    "--json" => opts.json = true,
                    "--help" | "-h" => return Ok(Some(HeadlessCliCommand::Help)),
                    other => return Err(format!("unknown `kivio link` option: {other}")),
                }
                i += 1;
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

async fn exec_link(opts: LinkOptions) -> Result<(), String> {
    let data_dir = resolve_cli_data_dir(opts.data_dir.as_deref())?;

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

    let snap_val = if has_mutation {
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
