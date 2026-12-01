use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{codecs::png::PngDecoder, ImageDecoder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, WebviewWindow};

use super::{
    command, executable, schema as object, Context, DeveloperTool, DeveloperTool::*, ToolOutput,
};
use crate::proc::NoConsoleWindow;

static OPEN: tokio::sync::Mutex<Option<HashMap<String, Vec<Device>>>> =
    tokio::sync::Mutex::const_new(None);
const MAX_PNG: usize = 12 * 1024 * 1024;
const DEVICE_CHANGED_EVENT: &str = "dock-device-changed";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum DeviceChange {
    Opened,
    Closed,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceChanged<'a> {
    conversation_id: &'a str,
    kind: DeviceChange,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum DevicePanelAction {
    List,
    Open { device_id: String },
    Close { device_id: String },
    Screenshot { device_id: String },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DevicePanelReply {
    data: Option<Value>,
    image_png_base64: Option<String>,
}

#[tauri::command]
pub(crate) async fn dock_device_control(
    app: AppHandle,
    window: WebviewWindow,
    conversation_id: String,
    action: DevicePanelAction,
) -> Result<DevicePanelReply, String> {
    if window.label() != "chat"
        && crate::chat::popout::conversation_id_from_label(window.label())
            != Some(conversation_id.as_str())
    {
        return Err("This window cannot control the conversation's devices".into());
    }
    let thread = crate::chat::history_projection::get_metadata(&app, &conversation_id)?;
    if crate::chat::voice_orchestrator::is_brain_conversation(&thread)
        || (thread.archived && matches!(action, DevicePanelAction::Open { .. }))
    {
        return Err("This conversation cannot open local devices".into());
    }
    let (tool, args) = match action {
        DevicePanelAction::List => (DeviceList, json!({})),
        DevicePanelAction::Open { device_id } => (DeviceOpen, json!({"deviceId":device_id})),
        DevicePanelAction::Close { device_id } => (DeviceClose, json!({"deviceId":device_id})),
        DevicePanelAction::Screenshot { device_id } => {
            (DeviceScreenshot, json!({"deviceId":device_id}))
        }
    };
    crate::chat::tools::schema::validate_arguments(&schema(tool), &args)?;
    let cwd = crate::external_agents::workspace::resolve_loaded_cwd(&app, &thread)
        .ok()
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let state_dir = super::state_directory(&app)?;
    let context = Context {
        cwd: &cwd,
        state_dir: &state_dir,
        conversation_id: &conversation_id,
        project_id: thread.project_id.as_deref(),
    };
    let result = call(&app, tool, &context, &args).await?;
    Ok(DevicePanelReply {
        data: result.structured,
        image_png_base64: result.image_png_base64,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Platform {
    Android,
    Ios,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    id: String,
    name: String,
    platform: Platform,
    host_id: &'static str,
    state: String,
    version: String,
}

impl Device {
    fn new(id: &str, name: &str, platform: Platform, state: &str, version: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            platform,
            host_id: "local",
            state: state.into(),
            version: version.into(),
        }
    }

    fn booted(&self) -> bool {
        self.state == "booted"
    }

    fn output(&self) -> Value {
        let physical = self.platform == Platform::Android
            && !self.id.starts_with("emulator-")
            && !self.id.starts_with("avd:");
        json!({"id":self.id,"hostId":self.host_id,"platform":self.platform,"name":self.name,
            "version":self.version,"state":self.state,"booted":self.booted(),"physical":physical})
    }
}

pub(super) fn schema(tool: DeveloperTool) -> Value {
    let mut properties = json!({"hostId":{"type":"string","enum":["local"]}});
    if tool != DeviceList {
        properties["deviceId"] = json!({"type":"string","minLength":1,"maxLength":128});
    }
    if tool == DeviceOpen {
        properties["platform"] = json!({"type":"string","enum":["android","ios"]});
    }
    if tool == DeviceClose {
        properties["shutdown"] = json!({"type":"boolean"});
    }
    object(properties, &[])
}

pub(super) async fn call(
    app: &AppHandle,
    tool: DeveloperTool,
    context: &Context<'_>,
    args: &Value,
) -> Result<ToolOutput, String> {
    let result = control(tool, context, args).await?;
    let kind = match tool {
        DeviceOpen => Some(DeviceChange::Opened),
        DeviceClose
            if result
                .structured
                .as_ref()
                .and_then(|data| data["closed"].as_u64())
                .unwrap_or_default()
                > 0 =>
        {
            Some(DeviceChange::Closed)
        }
        _ => None,
    };
    if let Some(kind) = kind {
        let _ = app.emit(
            DEVICE_CHANGED_EVENT,
            DeviceChanged {
                conversation_id: context.conversation_id,
                kind,
            },
        );
    }
    Ok(result)
}

pub(crate) fn close_conversation_devices(conversation_id: &str) {
    let id = conversation_id.to_owned();
    tauri::async_runtime::spawn(async move {
        let mut opened = OPEN.lock().await;
        if let Some(open) = opened.as_mut() {
            open.remove(&id);
        }
    });
}

async fn control(
    tool: DeveloperTool,
    context: &Context<'_>,
    args: &Value,
) -> Result<ToolOutput, String> {
    let tools = Toolchain::local();
    let target = args["deviceId"].as_str();
    if tool == DeviceList {
        let (mut devices, status) = tools.inventory(context.cwd).await;
        let opened = OPEN.lock().await;
        let attachments = opened
            .as_ref()
            .and_then(|open| open.get(context.conversation_id))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let open = attachments
            .iter()
            .map(|device| json!({"hostId":"local","deviceId":device.id}))
            .collect::<Vec<_>>();
        for attachment in attachments {
            if !devices
                .iter()
                .any(|device| device.id == attachment.id && device.platform == attachment.platform)
            {
                let mut unavailable = attachment.clone();
                unavailable.state = "unavailable".into();
                devices.push(unavailable);
            }
        }
        let platforms = ["android","ios"].into_iter().map(|platform| {
            let reason = &status[platform];
            json!({"platform":platform,"available":reason == "ready","reason":(reason != "ready").then_some(reason)})
        }).collect::<Vec<_>>();
        let available = status.values().any(|state| state == "ready");
        return Ok(
            json!({"hosts":[{"id":"local","kind":"local","label":"This computer",
            "platforms":platforms,"hubInstalled":false,"agentDeviceInstalled":false}],
            "hostStatuses": {"local":{"status":if available {"ready"}else{"failed"}}},
            "devices":devices.iter().map(Device::output).collect::<Vec<_>>(),"open":open})
            .into(),
        );
    }
    if tool == DeviceScreenshot {
        let device = {
            let opened = OPEN.lock().await;
            let devices = opened
                .as_ref()
                .and_then(|open| open.get(context.conversation_id))
                .map(Vec::as_slice)
                .unwrap_or_default();
            match target {
                Some(id) => devices.iter().find(|device| device.id == id),
                None => devices.last(),
            }
            .cloned()
            .ok_or("Open the selected device in this conversation first")?
        };
        let bytes = tools.screenshot(context.cwd, &device).await?;
        let opened = OPEN.lock().await;
        if !opened
            .as_ref()
            .and_then(|open| open.get(context.conversation_id))
            .is_some_and(|devices| devices.contains(&device))
        {
            return Err("The device has been closed in this conversation".into());
        }
        return screenshot_result(&device, &bytes);
    }
    match tool {
        DeviceOpen => {
            let (devices, status) = tools.inventory(context.cwd).await;
            let last = OPEN
                .lock()
                .await
                .as_ref()
                .and_then(|open| open.get(context.conversation_id))
                .and_then(|open| open.last())
                .cloned();
            let device = pick(&devices, target, args["platform"].as_str(), last.as_ref()).map_err(
                |error| {
                    if devices.is_empty() {
                        format!("{error}. Local toolchain: {status:?}")
                    } else {
                        error
                    }
                },
            )?;
            let device = tools.open(context.cwd, device).await?;
            {
                let mut opened = OPEN.lock().await;
                let open = opened.get_or_insert_with(HashMap::new);
                let selection = open.entry(context.conversation_id.to_owned()).or_default();
                selection.retain(|item| item.id != device.id || item.platform != device.platform);
                selection.push(device.clone());
            }
            let cli = match device.platform {
                Platform::Android => {
                    json!({"command":tools.adb()?.to_string_lossy(),"targetArgs":["-s",device.id]})
                }
                Platform::Ios => {
                    json!({"command":tools.xcrun()?.to_string_lossy(),"targetArgs":["simctl"]})
                }
            };
            let quick_start = match device.platform {
                Platform::Android => format!("Use adb -s {} for this device.", device.id),
                Platform::Ios => format!(
                    "Use xcrun simctl and pass {} as the device UDID.",
                    device.id
                ),
            };
            Ok(json!({"device":device.output(),"deviceCli":cli,"quickStart":quick_start}).into())
        }
        DeviceClose => {
            let shutdown = args["shutdown"] == true;
            let selected = {
                let mut opened = OPEN.lock().await;
                let open = opened.get_or_insert_with(HashMap::new);
                let selected = open
                    .get(context.conversation_id)
                    .into_iter()
                    .flatten()
                    .filter(|device| target.is_none_or(|id| device.id == id))
                    .cloned()
                    .collect::<Vec<_>>();
                for device in &selected {
                    if shutdown
                        && open.iter().any(|(id, items)| {
                            id != context.conversation_id
                                && items.iter().any(|item| {
                                    item.id == device.id && item.platform == device.platform
                                })
                        })
                    {
                        return Err("This device is open in another conversation".into());
                    }
                    if shutdown
                        && device.platform == Platform::Android
                        && !device.id.starts_with("emulator-")
                    {
                        return Err(
                            "Only Android emulators and iOS Simulators can be shut down by this tool"
                                .into(),
                        );
                    }
                }
                selected
            };
            for device in &selected {
                if shutdown {
                    tools.shutdown(context.cwd, device).await?;
                }
                let mut opened = OPEN.lock().await;
                if let Some(open) = opened.as_mut() {
                    if let Some(devices) = open.get_mut(context.conversation_id) {
                        devices.retain(|item| item != device);
                    }
                    if open.get(context.conversation_id).is_some_and(Vec::is_empty) {
                        open.remove(context.conversation_id);
                    }
                }
            }
            Ok(json!({"closed":selected.len(),"shutdown":shutdown && !selected.is_empty()}).into())
        }
        _ => unreachable!(),
    }
}

fn pick<'a>(
    devices: &'a [Device],
    target: Option<&str>,
    platform: Option<&str>,
    last: Option<&Device>,
) -> Result<&'a Device, String> {
    let matching = devices.iter().filter(|device| {
        platform.is_none_or(|name| match device.platform {
            Platform::Android => name == "android",
            Platform::Ios => name == "ios",
        })
    });
    let available = matching
        .clone()
        .filter(|device| matches!(device.state.as_str(), "booted" | "shutdown"))
        .collect::<Vec<_>>();
    if let Some(target) = target {
        return available
            .into_iter()
            .find(|device| device.id == target)
            .ok_or("Device is unavailable. Call device_list first".into());
    }
    if let Some(last) = last {
        if let Some(device) = available
            .iter()
            .find(|device| device.id == last.id && device.platform == last.platform)
        {
            return Ok(device);
        }
    }
    let booted = available
        .iter()
        .copied()
        .filter(|device| device.booted())
        .collect::<Vec<_>>();
    match (booted.as_slice(), available.as_slice()) {
        ([device], _) | ([], [device]) => Ok(device),
        (_, []) => Err("No supported local devices are available".into()),
        _ => Err("Several devices are available. Pass a deviceId from device_list".into()),
    }
}

struct Toolchain {
    adb: Option<PathBuf>,
    emulator: Option<PathBuf>,
    xcrun: Option<PathBuf>,
}

impl Toolchain {
    fn local() -> Self {
        let android = |folder: &str, name: &str| {
            executable(name).or_else(|| {
                let binary = if cfg!(windows) {
                    format!("{name}.exe")
                } else {
                    name.to_owned()
                };
                ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
                    .into_iter()
                    .filter_map(std::env::var_os)
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .map(|root| root.join(folder).join(&binary))
                    .find(|path| path.is_file())
            })
        };
        Self {
            adb: android("platform-tools", "adb"),
            emulator: android("emulator", "emulator"),
            xcrun: if cfg!(target_os = "macos") {
                executable("xcrun")
            } else {
                None
            },
        }
    }

    fn adb(&self) -> Result<&Path, String> {
        self.adb
            .as_deref()
            .ok_or("Android Platform-Tools (adb) are not installed".into())
    }
    fn xcrun(&self) -> Result<&Path, String> {
        self.xcrun
            .as_deref()
            .ok_or("iOS Simulator requires Xcode on macOS".into())
    }

    async fn inventory(&self, cwd: &Path) -> (Vec<Device>, HashMap<&'static str, String>) {
        let (android, ios) = tokio::join!(self.android(cwd), self.ios(cwd));
        let mut devices = Vec::new();
        let mut status = HashMap::new();
        for (platform, result) in [("android", android), ("ios", ios)] {
            match result {
                Ok(items) => {
                    devices.extend(items);
                    status.insert(platform, "ready".into());
                }
                Err(error) => {
                    status.insert(platform, error);
                }
            }
        }
        (devices, status)
    }

    async fn android(&self, cwd: &Path) -> Result<Vec<Device>, String> {
        let adb = self.adb()?;
        let bytes = command(cwd, adb, &["devices", "-l"], None, 64 * 1024).await?;
        let mut devices = parse_adb(&String::from_utf8_lossy(&bytes));
        if let Some(emulator) = &self.emulator {
            if let Ok(bytes) = command(cwd, emulator, &["-list-avds"], None, 64 * 1024).await {
                let mut running = Vec::new();
                for device in &mut devices {
                    if device.id.starts_with("emulator-") && device.booted() {
                        if let Ok(name) = android_avd(cwd, adb, &device.id).await {
                            device.name = name.clone();
                            running.push(name);
                        }
                    }
                }
                for name in String::from_utf8_lossy(&bytes)
                    .lines()
                    .map(str::trim)
                    .filter(|name| valid_id(name) && !running.iter().any(|entry| entry == name))
                {
                    devices.push(Device::new(
                        &format!("avd:{name}"),
                        name,
                        Platform::Android,
                        "shutdown",
                        "",
                    ));
                }
            }
        }
        Ok(devices)
    }

    async fn ios(&self, cwd: &Path) -> Result<Vec<Device>, String> {
        let bytes = command(
            cwd,
            self.xcrun()?,
            &["simctl", "list", "devices", "available", "-j"],
            None,
            512 * 1024,
        )
        .await?;
        let value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid iOS Simulator inventory: {error}"))?;
        parse_simctl(&value)
    }

    async fn open(&self, cwd: &Path, device: &Device) -> Result<Device, String> {
        if device.booted() {
            return Ok(device.clone());
        }
        match device.platform {
            Platform::Ios => {
                command(
                    cwd,
                    self.xcrun()?,
                    &["simctl", "boot", &device.id],
                    None,
                    64 * 1024,
                )
                .await?;
                command(
                    cwd,
                    self.xcrun()?,
                    &["simctl", "bootstatus", &device.id, "-b"],
                    None,
                    64 * 1024,
                )
                .await?;
                let mut device = device.clone();
                device.state = "booted".into();
                Ok(device)
            }
            Platform::Android => {
                let avd = device
                    .id
                    .strip_prefix("avd:")
                    .ok_or("Android device is not connected")?;
                let emulator = self
                    .emulator
                    .as_deref()
                    .ok_or("Android Emulator is not installed")?;
                let mut process = tokio::process::Command::new(emulator);
                let mut process = EmulatorStartup(Some(
                    process
                        .args(["-avd", avd])
                        .current_dir(cwd)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .no_console_window()
                        .spawn()
                        .map_err(|error| format!("Android Emulator could not start: {error}"))?,
                ));
                let found = tokio::time::timeout(Duration::from_secs(90), async {
                    loop {
                        if let Some(status) = process
                            .0
                            .as_mut()
                            .expect("starting emulator")
                            .try_wait()
                            .map_err(|error| error.to_string())?
                        {
                            return Err(format!(
                                "Android Emulator exited before connecting: {status}"
                            ));
                        }
                        if let Ok(devices) = self.android(cwd).await {
                            if let Some(mut ready) = devices.into_iter().find(|item| {
                                item.booted()
                                    && item.id.starts_with("emulator-")
                                    && item.name == avd
                            }) {
                                let boot = command(
                                    cwd,
                                    self.adb()?,
                                    &["-s", &ready.id, "shell", "getprop", "sys.boot_completed"],
                                    None,
                                    512,
                                )
                                .await;
                                if boot.ok().is_some_and(|bytes| {
                                    String::from_utf8_lossy(&bytes).trim() == "1"
                                }) {
                                    ready.version = "Android".into();
                                    return Ok(ready);
                                }
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                })
                .await
                .map_err(|_| "Timed out waiting for the Android Emulator to boot")??;
                process.0.take();
                Ok(found)
            }
        }
    }

    async fn screenshot(&self, cwd: &Path, device: &Device) -> Result<Vec<u8>, String> {
        match device.platform {
            Platform::Android => {
                command(
                    cwd,
                    self.adb()?,
                    &["-s", &device.id, "exec-out", "screencap", "-p"],
                    None,
                    MAX_PNG,
                )
                .await
            }
            Platform::Ios => {
                let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
                let path = directory.path().join("screenshot.png");
                let filename = path
                    .to_str()
                    .ok_or("The temporary file path is not UTF-8")?;
                command(
                    cwd,
                    self.xcrun()?,
                    &[
                        "simctl",
                        "io",
                        &device.id,
                        "screenshot",
                        "--type=png",
                        filename,
                    ],
                    None,
                    64 * 1024,
                )
                .await?;
                let file = tokio::fs::File::open(path)
                    .await
                    .map_err(|error| error.to_string())?;
                super::read_capped(file, MAX_PNG)
                    .await
                    .map_err(|error| error.to_string())
            }
        }
    }

    async fn shutdown(&self, cwd: &Path, device: &Device) -> Result<(), String> {
        match device.platform {
            Platform::Android => {
                let current = self.android(cwd).await?;
                if let Some(current) = current.iter().find(|item| item.id == device.id) {
                    if current.name != device.name {
                        return Err("The Android emulator ID moved to a different device".into());
                    }
                    command(
                        cwd,
                        self.adb()?,
                        &["-s", &device.id, "emu", "kill"],
                        None,
                        64 * 1024,
                    )
                    .await?;
                }
            }
            Platform::Ios => {
                if self
                    .ios(cwd)
                    .await?
                    .iter()
                    .any(|item| item.id == device.id && item.booted())
                {
                    command(
                        cwd,
                        self.xcrun()?,
                        &["simctl", "shutdown", &device.id],
                        None,
                        64 * 1024,
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }
}

struct EmulatorStartup(Option<tokio::process::Child>);
impl Drop for EmulatorStartup {
    fn drop(&mut self) {
        if let Some(process) = &mut self.0 {
            let _ = process.start_kill();
        }
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
}

fn parse_adb(output: &str) -> Vec<Device> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let id = fields.next().filter(|id| valid_id(id))?;
            let state = match fields.next()? {
                "device" => "booted",
                "offline" => "offline",
                "unauthorized" => "unauthorized",
                _ => return None,
            };
            let model = fields
                .find_map(|field| field.strip_prefix("model:"))
                .unwrap_or(id);
            Some(Device::new(id, model, Platform::Android, state, ""))
        })
        .collect()
}

async fn android_avd(cwd: &Path, adb: &Path, serial: &str) -> Result<String, String> {
    let bytes = command(cwd, adb, &["-s", serial, "emu", "avd", "name"], None, 2048).await?;
    let name = String::from_utf8_lossy(&bytes);
    let name = name
        .lines()
        .map(str::trim)
        .next()
        .filter(|name| valid_id(name))
        .ok_or("Android Emulator did not return an AVD name")?;
    Ok(name.into())
}

fn parse_simctl(value: &Value) -> Result<Vec<Device>, String> {
    let versions = value["devices"]
        .as_object()
        .ok_or("Invalid iOS Simulator inventory")?;
    Ok(versions
        .iter()
        .flat_map(|(version, devices)| {
            devices
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|device| {
                    if device["isAvailable"] != true {
                        return None;
                    }
                    let id = device["udid"]
                        .as_str()
                        .filter(|id| uuid::Uuid::parse_str(id).is_ok())?;
                    let platform_version = version
                        .rsplit(".iOS-")
                        .next()
                        .unwrap_or(version)
                        .replace('-', ".");
                    let state = if device["state"] == "Booted" {
                        "booted"
                    } else if device["state"] == "Shutdown" {
                        "shutdown"
                    } else {
                        "unavailable"
                    };
                    Some(Device::new(
                        id,
                        device["name"].as_str().unwrap_or(id),
                        Platform::Ios,
                        state,
                        &platform_version,
                    ))
                })
        })
        .collect())
}

fn screenshot_result(device: &Device, bytes: &[u8]) -> Result<ToolOutput, String> {
    let decoder = PngDecoder::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("Invalid device screenshot: {error}"))?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 16_000_000 {
        return Err("Device screenshot dimensions exceed the supported limits".into());
    }
    let result = json!({"device":device.output(),"screenshot":{"mimeType":"image/png","width":width,"height":height}});
    Ok(ToolOutput {
        text: result.to_string(),
        structured: Some(result),
        image_png_base64: Some(STANDARD.encode(bytes)),
        pending_image: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_selection_uses_only_connected_and_available_inventory() {
        let android = parse_adb("List of devices attached\nemulator-5554 device model:Pixel_8\nphysical-123 unauthorized\n--bad device\n");
        assert_eq!(android.len(), 2);
        assert!(pick(&android, Some("physical-123"), None, None).is_err());
        assert!(pick(&android, Some("--bad"), None, None).is_err());
        assert_eq!(
            pick(&android, None, Some("android"), None).unwrap().id,
            "emulator-5554"
        );
        let ios = parse_simctl(&json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-18-1":[
            {"udid":"67abaa2e-dad6-4cf8-adc4-f8d0da522a9a","isAvailable":true,"state":"Shutdown","name":"iPhone"},
            {"udid":"bad","isAvailable":true,"state":"Booted","name":"Invalid"}
        ]}})).unwrap();
        assert_eq!(ios.len(), 1);
        assert_eq!(ios[0].version, "18.1");
        assert_eq!(ios[0].output()["booted"], false);
    }

    #[test]
    fn screenshot_contains_the_original_png_and_pixel_dimensions() {
        let device = Device::new("emulator-5554", "Pixel", Platform::Android, "booted", "");
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let bytes = png.into_inner();
        let result = screenshot_result(&device, &bytes).unwrap();
        assert_eq!(
            result.structured.unwrap()["screenshot"],
            json!({"mimeType":"image/png","width":2,"height":3})
        );
        assert_eq!(
            STANDARD.decode(result.image_png_base64.unwrap()).unwrap(),
            bytes
        );
        assert!(screenshot_result(&device, b"not a PNG").is_err());
    }
}
