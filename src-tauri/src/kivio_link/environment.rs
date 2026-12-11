//! Execution environment descriptor (`GET /api/v1/descriptor`), 3-day 288-slot
//! `alwaysOn` rolling uptime classifier, smart `DirectEndpoints` discovery
//! (cloud-VM `169.254.169.254:80` raw TCP probe, Linux sysfs isolated container
//! bridge filter, Windows Hyper-V/WSL MAC filter, Tailscale HTTPS self-probe),
//! 1-second single-flight disk read fallback, and `hostResources` sampling.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{OnceCell, Semaphore};
use ts_rs::TS;

use super::storage::{kivio_link_dir, load_or_init_environment_id, read_private_json, write_private_json};

pub const UPTIME_HISTORY_FILE: &str = "uptime_history.json";
pub const SLOT_MILLIS: i64 = 5 * 60_000;
pub const SLOTS_PER_DAY: i64 = 288;
pub const HISTORY_DAYS: i64 = 3;
pub const ALWAYS_ON_SLOTS_PER_DAY: usize = 264;
pub const DEFAULT_WS_ACK_WINDOW: u32 = 16;

const CLOUD_METADATA_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 80);
const CLOUD_METADATA_TIMEOUT: Duration = Duration::from_millis(300);
const DESCRIPTOR_IO_TIMEOUT: Duration = Duration::from_secs(1);
const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UptimeHistory {
    pub since: i64,
    pub slots: Vec<i64>,
}

fn slot_of(now_millis: i64) -> i64 {
    now_millis.div_euclid(SLOT_MILLIS)
}

/// Marks the current 5-minute slot as online.
pub fn record_uptime(history: Option<&UptimeHistory>, now_millis: i64) -> UptimeHistory {
    let slot = slot_of(now_millis);
    if let Some(existing) = history {
        if existing.slots.last().copied() == Some(slot) {
            return existing.clone();
        }
    }
    let oldest = slot - SLOTS_PER_DAY * HISTORY_DAYS;
    let mut slots: Vec<i64> = history
        .map(|h| {
            h.slots
                .iter()
                .copied()
                .filter(|&recorded| recorded >= oldest && recorded < slot)
                .collect()
        })
        .unwrap_or_default();
    slots.push(slot);
    let since = history.map_or(slot, |h| h.since.min(slot));
    UptimeHistory { since, slots }
}

/// Returns:
/// - `Some(true)` if `>= 264` slots (22h) answered on `>= 2` of the last 3 full days;
/// - `Some(false)` if `< 264` slots answered on `>= 2` of the last 3 full days;
/// - `None` until at least 2 full days have been measured.
pub fn classify_always_on(history: &UptimeHistory, now_millis: i64) -> Option<bool> {
    let end = slot_of(now_millis);
    let mut on = 0usize;
    let mut off = 0usize;
    for day in 0..HISTORY_DAYS {
        let from = end - SLOTS_PER_DAY * (day + 1);
        if from < history.since {
            break;
        }
        let to = from + SLOTS_PER_DAY;
        let answered = history
            .slots
            .iter()
            .filter(|&&slot| slot >= from && slot < to)
            .count();
        if answered >= ALWAYS_ON_SLOTS_PER_DAY {
            on += 1;
        } else {
            off += 1;
        }
    }
    if on >= 2 {
        Some(true)
    } else if off >= 2 {
        Some(false)
    } else {
        None
    }
}

pub fn save_uptime_slot(app_data_dir: &Path, now_millis: i64) -> Result<UptimeHistory, String> {
    let path = kivio_link_dir(app_data_dir).join(UPTIME_HISTORY_FILE);
    let existing: Option<UptimeHistory> = read_private_json(&path, "uptime_history")?;
    let next = record_uptime(existing.as_ref(), now_millis);
    if existing.as_ref() != Some(&next) {
        write_private_json(&path, &next, "uptime_history")?;
    }
    Ok(next)
}

pub fn read_always_on(app_data_dir: &Path, now_millis: i64) -> Option<bool> {
    let path = kivio_link_dir(app_data_dir).join(UPTIME_HISTORY_FILE);
    let history: UptimeHistory = read_private_json(&path, "uptime_history").ok().flatten()?;
    classify_always_on(&history, now_millis)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename_all = "lowercase")]
pub enum DirectEndpointKind {
    Lan,
    Tailnet,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ServerDirectEndpoint {
    pub kind: DirectEndpointKind,
    pub http_base_url: String,
    pub ws_base_url: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct EnvironmentPlatformInfo {
    pub os: String,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub machine: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ExecutionEnvironmentDescriptor {
    pub environment_id: String,
    pub label: String,
    pub server_version: String,
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub db_migration: Option<String>,
    pub platform: EnvironmentPlatformInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub always_on: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_endpoints: Vec<ServerDirectEndpoint>,
    #[ts(type = "Record<string, unknown>")]
    pub capabilities: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct HostResourcesSnapshot {
    pub cpu_count: u32,
    pub cpu_utilization: f64,
    pub available_memory_bytes: u64,
    pub total_memory_bytes: u64,
    pub sampled_at: i64,
}

#[derive(Clone, Debug)]
pub struct NetworkInterfaceEntry {
    pub ip: IpAddr,
    pub internal: bool,
    pub mac: Option<[u8; 6]>,
}

pub fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [100, 64..=127, _, _])
}

pub fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
}

pub fn is_private_or_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && (ip.is_private() || is_tailnet_ipv4(ip))
}

/// Hyper-V / WSL virtual host switch adapters use Microsoft's 00:15:5D OUI.
pub fn is_windows_virtual_host_adapter_mac(mac: &[u8; 6]) -> bool {
    mac[0] == 0x00 && mac[1] == 0x15 && mac[2] == 0x5d
}

pub fn is_virtual_interface_name(name: &str, platform: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "lo"
        || lower.starts_with("lo")
        || lower.starts_with("docker")
        || lower.starts_with("veth")
        || lower.starts_with("br-")
        || lower.starts_with("virbr")
        || lower.starts_with("cni")
        || lower.starts_with("flannel")
        || lower.starts_with("cali")
        || lower.starts_with("kube")
        || lower.starts_with("vboxnet")
        || lower.starts_with("vmnet")
    {
        return true;
    }
    if platform == "darwin"
        && (lower.starts_with("awdl")
            || lower.starts_with("llw")
            || lower.starts_with("anpi")
            || lower.starts_with("gif")
            || lower.starts_with("stf")
            || lower.starts_with("ap"))
    {
        return true;
    }
    false
}

pub fn is_tailscale_interface(name: &str, entries: &[NetworkInterfaceEntry]) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("tailscale") {
        return true;
    }
    let has_ts_v6 = entries.iter().any(|entry| match entry.ip {
        IpAddr::V6(v6) => is_tailnet_ipv6(v6),
        IpAddr::V4(_) => false,
    });
    if has_ts_v6 {
        return true;
    }
    // On macOS/Linux utun/tun interfaces without IPv6 enabled, 100.64.0.0/10 on utun/tun is Tailscale.
    (lower.starts_with("utun") || lower.starts_with("tun"))
        && entries.iter().any(|entry| match entry.ip {
            IpAddr::V4(v4) => is_tailnet_ipv4(v4),
            IpAddr::V6(_) => false,
        })
}

/// Identifies Linux bridge interfaces under `sysfs_root` (default `/sys/class/net`)
/// that have no bridge port reaching a hardware `device` symlink within 3 `lower_*` hops.
pub fn read_isolated_linux_bridges(names: &[String], sysfs_root: &Path) -> HashSet<String> {
    fn reaches_hardware(sysfs_root: &Path, iface: &str, depth: usize) -> bool {
        let iface_dir = sysfs_root.join(iface);
        if iface_dir.join("device").exists() {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let Ok(entries) = fs::read_dir(&iface_dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if let Some(lower) = name_str.strip_prefix("lower_") {
                if reaches_hardware(sysfs_root, lower, depth - 1) {
                    return true;
                }
            }
        }
        false
    }

    let mut isolated = HashSet::new();
    for name in names {
        let iface_dir = sysfs_root.join(name);
        if !iface_dir.join("bridge").exists() {
            continue;
        }
        let mut uplinked = false;
        if let Ok(ports) = fs::read_dir(iface_dir.join("brif")) {
            for port in ports.flatten() {
                if let Some(port_name) = port.file_name().to_str() {
                    if reaches_hardware(sysfs_root, port_name, 3) {
                        uplinked = true;
                        break;
                    }
                }
            }
        }
        if !uplinked {
            isolated.insert(name.clone());
        }
    }
    isolated
}

pub fn resolve_bound_direct_endpoints(
    platform: &str,
    bound_host: IpAddr,
    port: u16,
    interfaces: &HashMap<String, Vec<NetworkInterfaceEntry>>,
    on_cloud_vm: bool,
    isolated_bridges: &HashSet<String>,
) -> Vec<ServerDirectEndpoint> {
    if bound_host.is_loopback() || port == 0 {
        return Vec::new();
    }

    let mut tailscale_addrs = HashSet::new();
    for (name, entries) in interfaces {
        if is_tailscale_interface(name, entries) {
            for entry in entries {
                tailscale_addrs.insert(entry.ip);
            }
        }
    }

    let mut candidates: Vec<IpAddr> = Vec::new();
    if bound_host.is_unspecified() {
        let mut names: Vec<_> = interfaces.keys().cloned().collect();
        names.sort_unstable();
        for name in names {
            let entries = &interfaces[&name];
            let is_ts = is_tailscale_interface(&name, entries);
            if !is_ts && (is_virtual_interface_name(&name, platform) || isolated_bridges.contains(&name)) {
                continue;
            }
            // Skip non-Tailscale utun interfaces on macOS (VPN/system tunnels).
            if platform == "darwin" && name.to_ascii_lowercase().starts_with("utun") && !is_ts {
                continue;
            }
            for entry in entries {
                if entry.internal {
                    continue;
                }
                if platform == "windows"
                    && entry
                        .mac
                        .as_ref()
                        .is_some_and(is_windows_virtual_host_adapter_mac)
                {
                    continue;
                }
                if let IpAddr::V4(v4) = entry.ip {
                    if is_private_or_tailnet_ipv4(v4) && !candidates.contains(&entry.ip) {
                        candidates.push(entry.ip);
                    }
                }
            }
        }
    } else {
        match bound_host {
            IpAddr::V4(v4) if is_private_or_tailnet_ipv4(v4) => candidates.push(bound_host),
            IpAddr::V6(v6) if is_tailnet_ipv6(v6) => candidates.push(bound_host),
            _ => {}
        }
    }

    candidates
        .into_iter()
        .filter(|ip| !on_cloud_vm || tailscale_addrs.contains(ip) || matches!(ip, IpAddr::V4(v4) if is_tailnet_ipv4(*v4)))
        .map(|ip| {
            let is_ts = tailscale_addrs.contains(&ip)
                || matches!(ip, IpAddr::V4(v4) if is_tailnet_ipv4(v4))
                || matches!(ip, IpAddr::V6(v6) if is_tailnet_ipv6(v6));
            let host_str = match ip {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => format!("[{v6}]"),
            };
            ServerDirectEndpoint {
                kind: if is_ts {
                    DirectEndpointKind::Tailnet
                } else {
                    DirectEndpointKind::Lan
                },
                http_base_url: format!("http://{host_str}:{port}/"),
                ws_base_url: format!("ws://{host_str}:{port}/"),
            }
        })
        .collect()
}

/// Raw 300ms TCP connect probe to `169.254.169.254:80` (skips all HTTP proxies).
pub async fn probe_cloud_metadata_endpoint(addr: SocketAddr, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

#[cfg(unix)]
pub fn collect_system_interfaces() -> HashMap<String, Vec<NetworkInterfaceEntry>> {
    let mut head = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return HashMap::new();
    }
    let mut map: HashMap<String, Vec<NetworkInterfaceEntry>> = HashMap::new();
    let mut current = head;
    unsafe {
        while let Some(ifa) = current.as_ref() {
            if ifa.ifa_flags & libc::IFF_UP as u32 != 0 && !ifa.ifa_name.is_null() {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name)
                    .to_string_lossy()
                    .into_owned();
                let internal = (ifa.ifa_flags & libc::IFF_LOOPBACK as u32) != 0;
                if let Some(addr) = ifa.ifa_addr.as_ref() {
                    let family = addr.sa_family as libc::c_int;
                    if family == libc::AF_INET {
                        let sin = &*ifa.ifa_addr.cast::<libc::sockaddr_in>();
                        let ip = IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes()));
                        map.entry(name).or_default().push(NetworkInterfaceEntry {
                            ip,
                            internal,
                            mac: None,
                        });
                    } else if family == libc::AF_INET6 {
                        let sin6 = &*ifa.ifa_addr.cast::<libc::sockaddr_in6>();
                        let ip = IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr));
                        map.entry(name).or_default().push(NetworkInterfaceEntry {
                            ip,
                            internal,
                            mac: None,
                        });
                    }
                }
            }
            current = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    map
}

#[cfg(not(unix))]
pub fn collect_system_interfaces() -> HashMap<String, Vec<NetworkInterfaceEntry>> {
    use std::net::UdpSocket;
    let mut map = HashMap::new();
    for (idx, dest) in [
        Ipv4Addr::new(192, 0, 2, 1),
        Ipv4Addr::new(100, 100, 100, 100),
    ]
    .into_iter()
    .enumerate()
    {
        if let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            if sock.connect((dest, 9)).is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    let name = if is_tailnet_ipv4(ip) {
                        format!("tailscale{idx}")
                    } else {
                        format!("eth{idx}")
                    };
                    map.entry(name).or_default().push(NetworkInterfaceEntry {
                        ip: IpAddr::V4(ip),
                        internal: ip.is_loopback(),
                        mac: None,
                    });
                }
            }
        }
    }
    map
}

async fn probe_tailscale_https_endpoint(environment_id: &str) -> Option<ServerDirectEndpoint> {
    let output = tokio::time::timeout(
        TAILSCALE_PROBE_TIMEOUT,
        tokio::process::Command::new("tailscale")
            .args(["status", "--json"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
    let dns_name = parsed
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(Value::as_str)?
        .trim()
        .trim_end_matches('.');
    if dns_name.is_empty() {
        return None;
    }
    let http_base_url = format!("https://{dns_name}/");
    let ws_base_url = format!("wss://{dns_name}/");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{http_base_url}api/v1/descriptor"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    if body.get("environmentId").and_then(Value::as_str) != Some(environment_id) {
        return None;
    }
    Some(ServerDirectEndpoint {
        kind: DirectEndpointKind::Tailnet,
        http_base_url,
        ws_base_url,
    })
}

pub fn current_platform_info() -> EnvironmentPlatformInfo {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "windows",
        "linux" => "linux",
        other => other,
    }
    .to_owned();
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
    .to_owned();
    EnvironmentPlatformInfo {
        os,
        arch,
        machine: detect_machine_label(),
    }
}

fn detect_machine_label() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 128];
        let mut len = buf.len();
        let name = std::ffi::CString::new("hw.model").ok()?;
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && len > 0 {
            let slice = &buf[..len];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            let model = String::from_utf8_lossy(&slice[..end]).trim().to_owned();
            if !model.is_empty() {
                return Some(model);
            }
        }
    }
    None
}

pub fn default_capabilities(agent_activity_publishing: bool) -> BTreeMap<String, Value> {
    let mut caps = BTreeMap::new();
    caps.insert("accessTokenRenewal".into(), json!(true));
    caps.insert("sessionKeyPairing".into(), json!(true));
    caps.insert("connectionProbe".into(), json!(true));
    caps.insert("attachmentUploads".into(), json!(true));
    caps.insert("signedAssets".into(), json!(true));
    caps.insert("htmlPreviewTheme".into(), json!(true));
    caps.insert("shellStream".into(), json!(true));
    caps.insert("shellThreadFamilies".into(), json!(true));
    caps.insert("shellOlderSettled".into(), json!(true));
    caps.insert("commandReceipts".into(), json!(true));
    caps.insert("hostResources".into(), json!(true));
    caps.insert("previewTunnel".into(), json!(true));
    caps.insert("previewTunnelSetting".into(), json!(true));
    caps.insert("kivioLink".into(), json!(true));
    caps.insert("deviceApproval".into(), json!(true));
    caps.insert("wsAckWindow".into(), json!(DEFAULT_WS_ACK_WINDOW));
    // Peer Links & Thread Handoff capabilities aligned with @peer-handoff (#9)
    caps.insert("peerLinks".into(), json!(true));
    caps.insert("mcpModeLimitHeader".into(), json!(true));
    caps.insert("linkFence".into(), json!(true));
    caps.insert("linkThreadStream".into(), json!(true));
    caps.insert("linkClientPairing".into(), json!(true));
    caps.insert("linkPairingForLink".into(), json!(true));
    caps.insert("threadHandoff".into(), json!(true));
    caps.insert("threadImport".into(), json!(true));
    caps.insert(
        "agentActivityPublishing".into(),
        json!(agent_activity_publishing),
    );
    caps
}

#[derive(Clone, Default)]
struct CachedRuntimeDescriptorFields {
    always_on: Option<bool>,
    custom_label: Option<String>,
    agent_activity_publishing: bool,
}

/// Manages `GET /api/v1/descriptor` with a 1s single-flight disk read timeout
/// and last-value memory fallback so liveness probes never stall on slow I/O.
pub struct EnvironmentDescriptorService {
    app_data_dir: PathBuf,
    environment_id: String,
    default_label: String,
    platform: EnvironmentPlatformInfo,
    on_cloud_vm: OnceCell<bool>,
    tailscale_https: Mutex<Option<ServerDirectEndpoint>>,
    tailscale_probed: OnceCell<()>,
    last_fields: Arc<Mutex<CachedRuntimeDescriptorFields>>,
    single_flight: Arc<Semaphore>,
}

impl EnvironmentDescriptorService {
    pub fn new(app_data_dir: PathBuf, default_label: String) -> Result<Self, String> {
        let environment_id = load_or_init_environment_id(&app_data_dir)?;
        let label = if default_label.trim().is_empty() {
            "Kivio Host".to_owned()
        } else {
            default_label.trim().to_owned()
        };
        // Record initial uptime slot best-effort.
        let _ = save_uptime_slot(&app_data_dir, chrono::Utc::now().timestamp_millis());
        let initial_always_on =
            read_always_on(&app_data_dir, chrono::Utc::now().timestamp_millis());

        Ok(Self {
            app_data_dir,
            environment_id,
            default_label: label,
            platform: current_platform_info(),
            on_cloud_vm: OnceCell::new(),
            tailscale_https: Mutex::new(None),
            tailscale_probed: OnceCell::new(),
            last_fields: Arc::new(Mutex::new(CachedRuntimeDescriptorFields {
                always_on: initial_always_on,
                custom_label: None,
                agent_activity_publishing: false,
            })),
            single_flight: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn environment_id(&self) -> &str {
        &self.environment_id
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub async fn is_cloud_vm(&self) -> bool {
        *self
            .on_cloud_vm
            .get_or_init(|| async {
                probe_cloud_metadata_endpoint(CLOUD_METADATA_ADDR, CLOUD_METADATA_TIMEOUT).await
            })
            .await
    }

    pub async fn resolve_direct_endpoints(
        &self,
        bound_addr: Option<SocketAddr>,
    ) -> Vec<ServerDirectEndpoint> {
        let Some(addr) = bound_addr else {
            return Vec::new();
        };
        if addr.ip().is_loopback() {
            return Vec::new();
        }
        let on_cloud_vm = self.is_cloud_vm().await;
        let interfaces = collect_system_interfaces();
        let isolated_bridges = if self.platform.os == "linux" && addr.ip().is_unspecified() {
            let names: Vec<String> = interfaces.keys().cloned().collect();
            tokio::task::spawn_blocking(move || {
                read_isolated_linux_bridges(&names, Path::new("/sys/class/net"))
            })
            .await
            .unwrap_or_default()
        } else {
            HashSet::new()
        };

        let mut endpoints = resolve_bound_direct_endpoints(
            &self.platform.os,
            addr.ip(),
            addr.port(),
            &interfaces,
            on_cloud_vm,
            &isolated_bridges,
        );

        // Background single-shot Tailscale Serve HTTPS probe so we never block descriptor reads.
        let env_id = self.environment_id.clone();
        let ts_slot = self.tailscale_https.lock().clone();
        if let Some(ts_ep) = ts_slot {
            if !endpoints
                .iter()
                .any(|e| e.http_base_url == ts_ep.http_base_url)
            {
                endpoints.push(ts_ep);
            }
        } else if self.tailscale_probed.get().is_none() {
            let _ = self
                .tailscale_probed
                .get_or_init(|| async {
                    if let Some(found) = probe_tailscale_https_endpoint(&env_id).await {
                        *self.tailscale_https.lock() = Some(found);
                    }
                })
                .await;
            if let Some(ts_ep) = self.tailscale_https.lock().clone() {
                endpoints.push(ts_ep);
            }
        }

        endpoints
    }

    async fn read_runtime_fields_with_fallback(&self) -> CachedRuntimeDescriptorFields {
        self.read_runtime_fields_with_loader(DESCRIPTOR_IO_TIMEOUT, {
            let app_data_dir = self.app_data_dir.clone();
            move || {
                let now_ms = chrono::Utc::now().timestamp_millis();
                let always_on = read_always_on(&app_data_dir, now_ms);
                let link_cfg_path = kivio_link_dir(&app_data_dir).join("cloud_link.json");
                let link_val: Option<Value> =
                    read_private_json(&link_cfg_path, "cloud_link").ok().flatten();
                let custom_label = link_val
                    .as_ref()
                    .and_then(|v| v.get("label"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let agent_activity_publishing = link_val
                    .as_ref()
                    .and_then(|v| v.get("notificationsEnabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                CachedRuntimeDescriptorFields {
                    always_on,
                    custom_label,
                    agent_activity_publishing,
                }
            }
        })
        .await
    }

    async fn read_runtime_fields_with_loader<F>(
        &self,
        timeout: Duration,
        loader: F,
    ) -> CachedRuntimeDescriptorFields
    where
        F: FnOnce() -> CachedRuntimeDescriptorFields + Send + 'static,
    {
        let last_fields = Arc::clone(&self.last_fields);
        let single_flight = Arc::clone(&self.single_flight);

        let refresh = async move {
            let Ok(_permit) = single_flight.acquire_owned().await else {
                return last_fields.lock().clone();
            };
            let loaded = tokio::task::spawn_blocking(loader).await.ok();
            if let Some(fields) = loaded {
                *last_fields.lock() = fields.clone();
                fields
            } else {
                last_fields.lock().clone()
            }
        };

        match tokio::time::timeout(timeout, refresh).await {
            Ok(fields) => fields,
            Err(_) => self.last_fields.lock().clone(),
        }
    }

    pub async fn descriptor(
        &self,
        bound_addr: Option<SocketAddr>,
    ) -> ExecutionEnvironmentDescriptor {
        let fields = self.read_runtime_fields_with_fallback().await;
        let direct_endpoints = self.resolve_direct_endpoints(bound_addr).await;
        let label = fields
            .custom_label
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.default_label.clone());
        ExecutionEnvironmentDescriptor {
            environment_id: self.environment_id.clone(),
            label,
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: 1,
            db_migration: Some("v1".into()),
            platform: self.platform.clone(),
            always_on: fields.always_on,
            direct_endpoints,
            capabilities: default_capabilities(fields.agent_activity_publishing),
        }
    }
}

#[derive(Default)]
struct CpuTicksSample {
    busy: u64,
    total: u64,
}

static PREV_CPU_SAMPLE: std::sync::LazyLock<Mutex<Option<CpuTicksSample>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

/// Samples live host CPU & memory availability for cross-machine load balancing.
pub fn sample_host_resources() -> HostResourcesSnapshot {
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
        .max(1);
    let (available_memory_bytes, total_memory_bytes) = sample_memory_bytes();
    let cpu_utilization = sample_cpu_utilization().clamp(0.0, 1.0);
    HostResourcesSnapshot {
        cpu_count,
        cpu_utilization,
        available_memory_bytes,
        total_memory_bytes,
        sampled_at: chrono::Utc::now().timestamp_millis(),
    }
}

fn sample_cpu_utilization() -> f64 {
    let Some(curr) = read_os_cpu_ticks() else {
        return 0.0;
    };
    let mut prev_guard = PREV_CPU_SAMPLE.lock();
    let util = if let Some(prev) = prev_guard.as_ref() {
        let delta_total = curr.total.saturating_sub(prev.total);
        let delta_busy = curr.busy.saturating_sub(prev.busy);
        if delta_total > 0 {
            (delta_busy as f64) / (delta_total as f64)
        } else {
            0.0
        }
    } else if curr.total > 0 {
        // First sample: short 15ms micro-window or instantaneous loadavg fallback
        loadavg_utilization_fallback().unwrap_or(0.05)
    } else {
        0.0
    };
    *prev_guard = Some(curr);
    util
}

#[cfg(unix)]
fn loadavg_utilization_fallback() -> Option<f64> {
    let mut avg = [0.0f64; 3];
    let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 1) };
    if n >= 1 {
        let cpus = std::thread::available_parallelism()
            .map(|c| c.get() as f64)
            .unwrap_or(1.0)
            .max(1.0);
        Some((avg[0] / cpus).clamp(0.0, 1.0))
    } else {
        None
    }
}

#[cfg(not(unix))]
fn loadavg_utilization_fallback() -> Option<f64> {
    None
}

#[cfg(target_os = "macos")]
fn read_os_cpu_ticks() -> Option<CpuTicksSample> {
    #[repr(C)]
    #[derive(Default)]
    struct HostCpuLoadInfo {
        cpu_ticks: [u32; 4], // USER=0, SYSTEM=1, IDLE=2, NICE=3
    }
    extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics(
            host_priv: u32,
            flavor: i32,
            host_info_out: *mut i32,
            host_info_out_cnt: *mut u32,
        ) -> i32;
    }
    const HOST_CPU_LOAD_INFO: i32 = 3;
    let mut info = HostCpuLoadInfo::default();
    let mut count = 4u32;
    let kr = unsafe {
        host_statistics(
            mach_host_self(),
            HOST_CPU_LOAD_INFO,
            (&mut info as *mut HostCpuLoadInfo).cast::<i32>(),
            &mut count,
        )
    };
    if kr != 0 {
        return None;
    }
    let user = u64::from(info.cpu_ticks[0]);
    let sys = u64::from(info.cpu_ticks[1]);
    let idle = u64::from(info.cpu_ticks[2]);
    let nice = u64::from(info.cpu_ticks[3]);
    let busy = user + sys + nice;
    Some(CpuTicksSample {
        busy,
        total: busy + idle,
    })
}

#[cfg(target_os = "linux")]
fn read_os_cpu_ticks() -> Option<CpuTicksSample> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Some(CpuTicksSample {
        busy: total.saturating_sub(idle),
        total,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_os_cpu_ticks() -> Option<CpuTicksSample> {
    None
}

#[cfg(target_os = "macos")]
fn sample_memory_bytes() -> (u64, u64) {
    let mut total: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    if let Ok(name) = std::ffi::CString::new("hw.memsize") {
        unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut total as *mut u64).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
        }
    }
    #[repr(C)]
    #[derive(Default)]
    struct VmStatistics64 {
        free_count: u32,
        active_count: u32,
        inactive_count: u32,
        wire_count: u32,
        zero_fill_count: u64,
        reactivations: u64,
        pageins: u64,
        pageouts: u64,
        faults: u64,
        cow_faults: u64,
        lookups: u64,
        hits: u64,
        purges: u64,
        purgeable_count: u32,
        speculative_count: u32,
        decompressions: u64,
        compressions: u64,
        swapins: u64,
        swapouts: u64,
        compressor_page_count: u32,
        throttled_count: u32,
        external_page_count: u32,
        internal_page_count: u32,
        total_uncompressed_pages_in_compressor: u64,
    }
    extern "C" {
        fn mach_host_self() -> u32;
        fn host_page_size(host: u32, out_page_size: *mut usize) -> i32;
        fn host_statistics64(
            host_priv: u32,
            flavor: i32,
            host_info64_out: *mut i32,
            host_info64_out_cnt: *mut u32,
        ) -> i32;
    }
    const HOST_VM_INFO64: i32 = 4;
    let mut page_size: usize = 4096;
    let mut vm = VmStatistics64::default();
    let mut count = (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<i32>()) as u32;
    let kr = unsafe {
        let host = mach_host_self();
        let _ = host_page_size(host, &mut page_size);
        host_statistics64(
            host,
            HOST_VM_INFO64,
            (&mut vm as *mut VmStatistics64).cast::<i32>(),
            &mut count,
        )
    };
    if kr == 0 && total > 0 {
        // Available reclaimable + free pages on macOS (free + inactive + external file cache).
        let avail_pages = u64::from(vm.free_count)
            .saturating_add(u64::from(vm.inactive_count))
            .saturating_add(u64::from(vm.purgeable_count));
        let avail = (avail_pages.saturating_mul(page_size as u64)).min(total);
        return (avail.max(total / 20), total);
    }
    let fallback_total = total.max(8 * 1024 * 1024 * 1024);
    (fallback_total / 2, fallback_total)
}

#[cfg(target_os = "linux")]
fn sample_memory_bytes() -> (u64, u64) {
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let mut total_kb = None;
        let mut avail_kb = None;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok());
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok());
            }
        }
        if let (Some(t), Some(a)) = (total_kb, avail_kb) {
            return ((a * 1024).min(t * 1024), t * 1024);
        }
    }
    let fallback = 8 * 1024 * 1024 * 1024;
    (fallback / 2, fallback)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sample_memory_bytes() -> (u64, u64) {
    let fallback = 8 * 1024 * 1024 * 1024;
    (fallback / 2, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_on_requires_two_full_days_and_tolerates_one_maintenance_day() {
        let base_slot = 1_000_000i64;
        let mut history: Option<UptimeHistory> = None;

        // Only 1 full day measured -> None!
        for s in 0..=SLOTS_PER_DAY {
            let next = record_uptime(history.as_ref(), (base_slot + s) * SLOT_MILLIS);
            history = Some(next);
        }
        assert_eq!(
            classify_always_on(
                history.as_ref().unwrap(),
                (base_slot + SLOTS_PER_DAY) * SLOT_MILLIS
            ),
            None
        );

        // Build 3 full days: Day 1 = 270 slots (>=264), Day 2 = 100 slots (maintenance), Day 3 = 265 slots (>=264).
        let since = base_slot;
        let mut slots = Vec::new();
        for s in 0..270 {
            slots.push(since + s);
        }
        for s in 0..100 {
            slots.push(since + SLOTS_PER_DAY + s);
        }
        for s in 0..265 {
            slots.push(since + SLOTS_PER_DAY * 2 + s);
        }
        let end_slot = since + SLOTS_PER_DAY * 3;
        let hist = UptimeHistory { since, slots };
        assert_eq!(
            classify_always_on(&hist, end_slot * SLOT_MILLIS),
            Some(true)
        );

        // Laptop offline most of 2 of 3 days -> Some(false)
        let mut laptop_slots = Vec::new();
        for s in 0..80 {
            laptop_slots.push(since + s);
        }
        for s in 0..280 {
            laptop_slots.push(since + SLOTS_PER_DAY + s);
        }
        for s in 0..120 {
            laptop_slots.push(since + SLOTS_PER_DAY * 2 + s);
        }
        let laptop_hist = UptimeHistory {
            since,
            slots: laptop_slots,
        };
        assert_eq!(
            classify_always_on(&laptop_hist, end_slot * SLOT_MILLIS),
            Some(false)
        );
    }

    #[test]
    fn direct_endpoints_suppress_cloud_vm_lan_isolated_linux_bridges_and_hyperv_macs() {
        let sysfs = tempfile::tempdir().unwrap();
        // Create isolated container bridge `br-isolated` (veth0 without `device`)
        fs::create_dir_all(sysfs.path().join("br-isolated/bridge")).unwrap();
        fs::create_dir_all(sysfs.path().join("br-isolated/brif/veth0")).unwrap();
        fs::create_dir_all(sysfs.path().join("veth0")).unwrap();
        // Create hardware-uplinked bridge `br0` -> `bond0` -> `lower_eth0` -> `eth0/device`
        fs::create_dir_all(sysfs.path().join("br0/bridge")).unwrap();
        fs::create_dir_all(sysfs.path().join("br0/brif/bond0")).unwrap();
        fs::create_dir_all(sysfs.path().join("bond0/lower_eth0")).unwrap();
        fs::create_dir_all(sysfs.path().join("eth0/device")).unwrap();

        let isolated = read_isolated_linux_bridges(
            &["br-isolated".into(), "br0".into()],
            sysfs.path(),
        );
        assert!(isolated.contains("br-isolated"));
        assert!(!isolated.contains("br0"));

        let mut ifaces = HashMap::new();
        ifaces.insert(
            "br-isolated".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(172, 18, 0, 1)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "br0".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "tailscale0".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(100, 90, 10, 5)),
                internal: false,
                mac: None,
            }],
        );
        ifaces.insert(
            "vEthernet (WSL)".into(),
            vec![NetworkInterfaceEntry {
                ip: IpAddr::V4(Ipv4Addr::new(172, 24, 16, 1)),
                internal: false,
                mac: Some([0x00, 0x15, 0x5d, 0x12, 0x34, 0x56]),
            }],
        );

        // On Linux non-cloud host: keeps br0 (lan) and tailscale0 (tailnet), drops br-isolated.
        let linux_eps = resolve_bound_direct_endpoints(
            "linux",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            false,
            &isolated,
        );
        assert!(linux_eps
            .iter()
            .any(|e| e.kind == DirectEndpointKind::Lan && e.http_base_url == "http://192.168.1.50:3773/"));
        assert!(linux_eps
            .iter()
            .any(|e| e.kind == DirectEndpointKind::Tailnet && e.http_base_url == "http://100.90.10.5:3773/"));
        assert!(!linux_eps
            .iter()
            .any(|e| e.http_base_url.contains("172.18.0.1")));

        // On Cloud VM (`on_cloud_vm = true`): suppresses RFC1918 LAN `192.168.1.50`, keeps ONLY Tailscale!
        let cloud_eps = resolve_bound_direct_endpoints(
            "linux",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            true,
            &isolated,
        );
        assert_eq!(cloud_eps.len(), 1);
        assert_eq!(cloud_eps[0].kind, DirectEndpointKind::Tailnet);
        assert_eq!(cloud_eps[0].http_base_url, "http://100.90.10.5:3773/");

        // On Windows: drops 00:15:5D Hyper-V/WSL MAC.
        let win_eps = resolve_bound_direct_endpoints(
            "windows",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            3773,
            &ifaces,
            false,
            &HashSet::new(),
        );
        assert!(!win_eps
            .iter()
            .any(|e| e.http_base_url.contains("172.24.16.1")));
    }

    #[tokio::test]
    async fn descriptor_single_flight_timeout_falls_back_to_last_cached_fields() {
        let dir = tempfile::tempdir().unwrap();
        let svc =
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Studio Mac".into())
                .unwrap();

        let fast = svc
            .read_runtime_fields_with_loader(Duration::from_millis(200), || {
                CachedRuntimeDescriptorFields {
                    always_on: Some(true),
                    custom_label: Some("Office Mac".into()),
                    agent_activity_publishing: true,
                }
            })
            .await;
        assert_eq!(fast.always_on, Some(true));
        assert_eq!(fast.custom_label.as_deref(), Some("Office Mac"));

        // Simulate stalled disk read exceeding timeout -> immediately returns cached "Office Mac"!
        let stalled = svc
            .read_runtime_fields_with_loader(Duration::from_millis(30), || {
                std::thread::sleep(Duration::from_millis(250));
                CachedRuntimeDescriptorFields {
                    always_on: Some(false),
                    custom_label: Some("Stalled".into()),
                    agent_activity_publishing: false,
                }
            })
            .await;
        assert_eq!(stalled.always_on, Some(true));
        assert_eq!(stalled.custom_label.as_deref(), Some("Office Mac"));

        let snap = sample_host_resources();
        assert!(snap.cpu_count >= 1);
        assert!(snap.total_memory_bytes >= snap.available_memory_bytes);
        assert!((0.0..=1.0).contains(&snap.cpu_utilization));
    }
}
