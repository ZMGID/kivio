#![cfg_attr(target_os = "macos", allow(unexpected_cfgs))]

pub mod agents;
pub mod api;
pub mod app_data;
mod app_mcp;
#[doc(hidden)]
pub use app_mcp::stdio::{run_stdio_mcp_bridge, STDIO_MCP_BRIDGE_ARG};
pub mod automation;
pub mod backup;
pub mod bots;
pub mod capture_geometry;
pub mod chat;
pub mod commands;
mod computer_control;
pub mod connectors;
pub mod desktop_pet;
pub mod dock;
#[path = "../../extensions/sdk/native.rs"]
mod extension_sdk;
mod extensions;
pub mod external_agents;
pub mod fonts;
mod html_preview;
mod html_render;
pub mod im;
pub mod kivio_link;
pub mod lens;
pub mod lens_commands;
#[cfg(any(target_os = "macos", test))]
mod macos_hang_watchdog;
#[cfg(target_os = "macos")]
pub mod macos_ocr;
pub mod market;
pub mod mcp;
pub mod native_tools;
pub mod network_proxy;
pub mod notes;
pub mod offline_models;
mod opencode_free;
pub mod path_env;
pub mod peer_handoff;
pub mod plugins;
pub mod proc;
pub mod prompts;
pub mod provider_oauth;
pub mod provider_request;
pub mod rapidocr;
#[path = "../../extensions/study/native/mod.rs"]
pub mod reading;
pub mod remote_web;
pub mod replace_translation;
pub mod scheduled_tasks;
#[cfg(target_os = "macos")]
pub mod sck;
pub mod screenshot;
pub mod self_config;
pub mod settings;
pub mod shortcuts;
pub mod skills;
pub mod state;
pub mod updates;
pub mod usage;
pub mod utils;
mod voice_codex;
mod voice_live;
pub mod web_search;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod window_focus;
pub mod windows;
#[cfg(target_os = "windows")]
pub mod windows_ocr;

use std::time::Duration;

use tauri::{Emitter, Manager, State};
#[cfg(target_os = "macos")]
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_single_instance::init as init_single_instance;

use api::shared_http_client;
use commands::initialize_launch_at_startup;
use native_tools::cleanup_stale_sandbox_exports;
use screenshot::cleanup_orphan_temp_files;
use settings::load_settings;
#[cfg(target_os = "macos")]
use shortcuts::set_macos_regular_activation_policy;
use shortcuts::{
    display_hotkey_errors, hide_chat_window, open_chat_window, open_settings_window_for_activation,
    register_hotkeys, setup_tray,
};
use state::AppState;
use updates::check_github_latest_release;
#[cfg(target_os = "macos")]
use windows::{ensure_overlay_panel, restore_previous_frontmost_app};

/// 自启动参数，用于区分用户手动启动和系统自动启动
const AUTOSTART_ARG: &str = "--from-autostart";

#[cfg(target_os = "macos")]
const USER_WINDOW_LABELS: &[&str] = &["chat", "translator"];

#[cfg(target_os = "macos")]
fn first_visible_user_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    USER_WINDOW_LABELS
        .iter()
        .find_map(|label| {
            app.get_webview_window(label)
                .filter(|window| window.is_visible().ok().unwrap_or(false))
        })
        .or_else(|| crate::chat::popout::first_visible_popout(app))
}

/// Windows：让本进程退出 EcoQoS 执行速度节流，使其在无窗口/后台空闲时仍保持正常调度，
/// 避免全局热键的 WM_HOTKEY 消息泵被饿死。ControlMask=EXECUTION_SPEED + StateMask=0 表示
/// "由本进程接管该项节流并关闭它"。best-effort：失败静默忽略。
#[cfg(target_os = "windows")]
fn disable_process_power_throttling() {
    use ::windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

// Generate once: on macOS this macro embeds a process-wide Info.plist symbol.
// The identity regression test must use the same context as the application.
fn app_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

fn ensure_async_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
        let stack = cfg!(debug_assertions)
            .then(|| std::env::var("KIVIO_WORKER_STACK_BYTES").ok()?.parse().ok())
            .flatten()
            .unwrap_or(8 * 1024 * 1024);
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(stack)
            .build()
            .expect("failed to build the async runtime")
    });
    tauri::async_runtime::set(RUNTIME.handle().clone());
    &RUNTIME
}

/// Marker state registered only by `kivio up` (`run_headless_daemon`) so shared commands
/// skip desktop-only plugins (`autostart`, `global_shortcut`, system tray, desktop pet).
pub struct HeadlessDaemonMode;

pub fn is_headless_daemon<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    app.try_state::<HeadlessDaemonMode>().is_some()
}

fn wire_peer_handoff_into_gateway(
    app: &tauri::AppHandle,
    gateway: &std::sync::Arc<remote_web::RemoteWebGateway>,
) {
    let svc = match peer_handoff::PeerHandoffService::load_for_app(app) {
        Ok(svc) => svc,
        Err(error) => {
            eprintln!("Failed to initialize peer handoff service: {error}");
            return;
        }
    };

    let gw_for_pairing = std::sync::Arc::clone(gateway);
    svc.set_client_pairing_issuer(std::sync::Arc::new(move |_client_label, scopes| {
        let now = chrono::Utc::now();
        let snap = gw_for_pairing.snapshot(now);
        let base = if snap.config.bind_mode == remote_web::types::RemoteWebBindMode::Lan {
            snap.network
                .lan_urls
                .into_iter()
                .next()
                .unwrap_or(snap.network.local_url)
        } else {
            snap.network.local_url
        };
        let scope_vec = (!scopes.is_empty()).then(|| scopes.to_vec());
        let issued = gw_for_pairing
            .kivio_link()
            .auth()
            .issue_pairing_credential(&base, None, scope_vec, now)?;
        Ok(peer_handoff::IssuedClientPairingCredential {
            credential: issued.code,
            expires_at: peer_handoff::format_rfc3339_ms(issued.expires_at),
            pairing_url: Some(issued.pairing_url),
        })
    }));

    gateway.set_peer_router(peer_handoff::peer_v1_root_router(std::sync::Arc::clone(&svc)));

    gateway.set_extension_rpc_handler(std::sync::Arc::new(|app, cmd, args| match cmd {
        "kivio_peer_settings" => {
            let app_clone = app.clone();
            let action_val = args
                .get("action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: app_mcp::peers::SettingsAction = serde_json::from_value(action_val)
                    .map_err(|e| format!("invalid kivio_peer_settings action: {e}"))?;
                app_mcp::peers::kivio_peer_settings(app_clone, parsed).await
            }))
        }
        "kivio_peer_client_pairing" => {
            let app_clone = app.clone();
            let input_val = args
                .get("input")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: peer_handoff::PeerClientPairingInput = serde_json::from_value(input_val)
                    .map_err(|e| format!("invalid kivio_peer_client_pairing input: {e}"))?;
                let res = peer_handoff::kivio_peer_client_pairing(app_clone, parsed).await?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }))
        }
        "kivio_peer_thread_relay" => {
            let app_clone = app.clone();
            let action_val = args
                .get("action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: peer_handoff::PeerThreadRelayCommandAction =
                    serde_json::from_value(action_val)
                        .map_err(|e| format!("invalid kivio_peer_thread_relay action: {e}"))?;
                peer_handoff::kivio_peer_thread_relay(app_clone, parsed).await
            }))
        }
        "kivio_peer_handoff" => {
            let app_clone = app.clone();
            let action_val = args
                .get("action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: peer_handoff::PeerHandoffCommandAction =
                    serde_json::from_value(action_val)
                        .map_err(|e| format!("invalid kivio_peer_handoff action: {e}"))?;
                peer_handoff::kivio_peer_handoff(app_clone, parsed).await
            }))
        }
        _ => None,
    }));

    app.manage(svc);
}

/// 应用入口函数
/// 初始化 Tauri Builder，加载插件，配置窗口事件处理，设置全局状态、热键和托盘
pub fn run() {
    let _ = ensure_async_runtime();
    let context = app_context();
    assert_eq!(
        context.config().identifier,
        app_data::APP_IDENTIFIER,
        "Tauri and headless storage identities must match"
    );

    assert!(
        !cfg!(debug_assertions) || app_data::is_dev(),
        "Debug GUI builds must use the Dev identity: run npm run dev or pass --config src-tauri/tauri.dev.conf.json"
    );

    // GUI launches don't always inherit the *current* user PATH, so packaged
    // builds can't find user-installed CLIs. Enrich the process PATH once,
    // before any window creation or CLI probing. macOS: login-shell PATH is not
    // inherited from Finder/Dock. Windows: explorer's PATH is a stale login-time
    // snapshot, so read the current value from the registry, then also run the
    // user's PowerShell profile to pick up version-manager dirs (fnm/nvm) that
    // never touch the registry. No-op on Linux. Locale is the other half of
    // the same gap (see ensure_utf8_locale below). See `path_env` module docs.
    #[cfg(target_os = "macos")]
    path_env::enrich_path_macos();
    #[cfg(target_os = "windows")]
    path_env::enrich_path_windows();
    // Same GUI-launch gap as PATH: Finder/Dock often hands us no LANG, so libc
    // stays in C and BSD `ls` prints `?` for CJK filenames. One process-wide
    // fix is inherited by the dock PTY, run_command, MCP, and CLI probes.
    path_env::ensure_utf8_locale();

    let autostart_plugin = {
        #[cfg(target_os = "macos")]
        {
            tauri_plugin_autostart::Builder::new()
                .arg(AUTOSTART_ARG)
                .macos_launcher(MacosLauncher::LaunchAgent)
                .build()
        }
        #[cfg(not(target_os = "macos"))]
        {
            tauri_plugin_autostart::Builder::new()
                .arg(AUTOSTART_ARG)
                .build()
        }
    };

    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("kivio-preview", |context, request, responder| {
            let app = context.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(html_preview::serve(&app, request));
            });
        })
        .plugin(init_single_instance(|app, _args, _cwd| {
            if let Err(err) = open_settings_window_for_activation(app) {
                eprintln!("Single-instance activation failed: {err}");
            }
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(autostart_plugin)
        .on_page_load(|webview, payload| {
            if webview.label() == "chat" && payload.event() == tauri::webview::PageLoadEvent::Started {
                if let Some(voice) = webview.app_handle().try_state::<voice_codex::VoiceCodexService>() {
                    voice.cancel();
                }
            }
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if window.label() == "chat" {
                    let keep_alive = window
                        .app_handle()
                        .state::<AppState>()
                        .settings_read()
                        .keep_chat_window_alive
                        || window
                            .app_handle()
                            .try_state::<std::sync::Arc<remote_web::RemoteWebGateway>>()
                            .is_some_and(|gateway| gateway.is_running());
                    if keep_alive {
                        api.prevent_close();
                        chat::notification_viewing::clear_window(window.label());
                        hide_chat_window(window.app_handle(), window);
                    }
                    return;
                }
                if crate::chat::popout::is_popout_label(window.label()) {
                    // 弹出窗关即销毁，不走主聊天窗 keep-alive。
                    return;
                }
                if window.label() == "lens" || window.label() == "translate" {
                    api.prevent_close();
                    // Windows：原生关闭（Alt+F4 等 WM_CLOSE）也要走完整清理 + destroy，回收内存，
                    // 不留隐藏僵尸 overlay（active_overlay_window 只认可见窗，hide 掉的再也销毁不到）。
                    #[cfg(target_os = "windows")]
                    {
                        let _ = lens_commands::lens_close(window.app_handle().clone());
                    }
                    // macOS：换回原类后可安全 destroy（见 windows::destroy_overlay_window），
                    // 原生关闭也走完整清理 + destroy 回收内存，不留隐藏僵尸 overlay。
                    #[cfg(not(target_os = "windows"))]
                    {
                        let _ = lens_commands::lens_close(window.app_handle().clone());
                    }
                    return;
                }
                // 翻译浮层若仍收到默认 CloseRequested，必须拦截并走安全销毁：先恢复
                // TaoWindow 原类，再 destroy WebView/NSPanel，同时把前台交还给打开它之前的 App。
                #[cfg(target_os = "macos")]
                if window.label() == windows::TRANSLATOR_WINDOW_LABEL {
                    api.prevent_close();
                    let handle = window.app_handle();
                    let st = handle.state::<AppState>();
                    restore_previous_frontmost_app(handle, st.frontmost_apps().translator());
                    if let Some(webview_window) = handle.get_webview_window(windows::TRANSLATOR_WINDOW_LABEL) {
                        windows::destroy_overlay_window(&webview_window);
                    }
                    return;
                }
            }
            tauri::WindowEvent::Focused(false) => {
                chat::notification_viewing::clear_window(window.label());
            }
            tauri::WindowEvent::Focused(true) =>
            {
                #[cfg(target_os = "macos")]
                if window.label() == "lens" || window.label() == "translate" {
                    if let Some(webview_window) =
                        window.app_handle().get_webview_window(window.label())
                    {
                        ensure_overlay_panel(&webview_window);
                    }
                }
            }
            tauri::WindowEvent::Destroyed => {
                let label = window.label();
                if let Some(flows) = window.app_handle().try_state::<connectors::OAuthFlows>() {
                    flows.cancel_window(label);
                }
                chat::notification_viewing::clear_window(label);
                if crate::chat::popout::is_popout_label(label) {
                    crate::chat::popout::on_popout_destroyed(window.app_handle(), label);
                } else if label == "chat" {
                    window.app_handle().state::<voice_codex::VoiceCodexService>().cancel();
                    crate::chat::protocol::unsubscribe_label(
                        &window.app_handle().state::<AppState>(),
                        "chat",
                    );
                }
                #[cfg(target_os = "macos")]
                if label == "chat" || crate::chat::popout::is_popout_label(label) {
                    crate::chat::popout::sync_macos_activation_policy(window.app_handle());
                }
            }
            _ => {}
        })
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            let (desktop_ownership_guard, reused_daemon_bootstrap) =
                match kivio_link::ownership::ServerOwnershipGuard::acquire(&app_data_dir) {
                    Ok(guard) => (Some(guard), None),
                    Err(kivio_link::ownership::OwnershipError::AlreadyOwned { .. }) => {
                        match tauri::async_runtime::block_on(
                            kivio_link::ownership::probe_reusable_local_daemon(&app_data_dir),
                        ) {
                            Some(reused) => (None, Some(reused)),
                            None => {
                                return Err(std::io::Error::other(format!(
                                    "A Kivio server already owns {}. Stop that server before launching another owner.",
                                    app_data_dir.display()
                                ))
                                .into());
                            }
                        }
                    }
                    Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
                };
            let reusing_local_daemon = reused_daemon_bootstrap.is_some();

            if !reusing_local_daemon {
                backup::recover_at_startup(&app_data_dir).map_err(std::io::Error::other)?;
            }
            extensions::resume(app.handle().clone());
            let launched_from_autostart = std::env::args().any(|arg| arg == AUTOSTART_ARG);

            // Windows：退出后台执行速度节流（EcoQoS）。无可见窗口时进程会被 Win11 当后台空闲
            // 进程节流,饿死全局热键的 WM_HOTKEY 消息泵 → 热键失灵（托盘点击是 shell 唤醒故仍
            // 可用）。退出 EXECUTION_SPEED 节流后,即便无窗口空闲也保持正常调度,热键消息泵持续工作。
            #[cfg(target_os = "windows")]
            disable_process_power_throttling();

            #[cfg(target_os = "macos")]
            {
                if launched_from_autostart {
                    let _ = app
                        .handle()
                        .set_activation_policy(tauri::ActivationPolicy::Accessory);
                } else {
                    set_macos_regular_activation_policy(app.handle());
                }
            }

            if !reusing_local_daemon {
                if !app_data::is_dev() {
                    cleanup_orphan_temp_files();
                    cleanup_stale_sandbox_exports();
                }
                chat::gc::sweep_conversation_side_artifacts(app.handle());
            }

            // 周期性回收闲置的持久外部 CLI **进程**（10 分钟无活动即丢弃 → actor 关闭子进程）。
            // 原生会话 id 仍落在 disk 上，下一轮（或重新打开这条对话）必须 resume，不是开新会话。
            {
                let sweeper = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
                        // 启动竞态加固：AppState 可能尚未 manage（极早期 tick），此时跳过本轮，
                        // 120s 后再试，避免 state() panic。
                        let Some(state) = sweeper.try_state::<AppState>() else {
                            continue;
                        };
                        state.external_live_sessions().sweep_default_idle();
                    }
                });
            }

            let mut settings = load_settings(&app.handle());
            // Before any client, child process or window exists: everything follows one route.
            network_proxy::install(&settings.network_proxy);
            external_agents::overrides::sync_from_settings(&settings);
            if let Err(err) = chat::storage::sync_builtin_assistants(&app.handle()) {
                eprintln!("Failed to sync built-in assistants: {err}");
            }

            if let Err(err) = initialize_launch_at_startup(&app.handle(), &mut settings) {
                eprintln!("Failed to initialize launch-at-startup setting: {err}");
            }
            // 开机自启带 `--from-autostart` 时不弹窗；用户显式打开「启动后最小化到托盘」时
            // 任何启动路径都不弹（含参数丢失的自启、开始菜单快捷方式）。
            let skip_chat_on_launch =
                launched_from_autostart || settings.launch_minimized_to_tray;
            #[cfg(target_os = "macos")]
            if skip_chat_on_launch {
                let _ = app
                    .handle()
                    .set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
            let usage_dir = usage::usage_dir(&app.handle()).unwrap_or_else(|err| {
                eprintln!("Failed to initialize usage ledger dir: {err}");
                std::env::temp_dir().join("kivio-usage")
            });

            let offline_models =
                offline_models::OfflineModelManager::new(&app.handle(), shared_http_client());
            app.manage(AppState::base(
                settings,
                usage_dir,
                shared_http_client(),
                #[cfg(target_os = "macos")]
                macos_ocr::MacOcrClient::new(&app.handle()),
                offline_models.clone(),
                rapidocr::RapidOcrClient::new(offline_models),
            ));
            app.manage(chat::repository::ConversationRepository::default());
            usage::start_price_refresh(app.handle().clone());
            app.manage(scheduled_tasks::ScheduledTasks::load(
                app.path()
                    .app_data_dir()
                    .map_err(|err| format!("app_data_dir unavailable: {err}"))?
                    .join("scheduled_tasks"),
            )?);
            app.manage(bots::Bots::load(
                app.path()
                    .app_data_dir()
                    .map_err(|err| format!("app_data_dir unavailable: {err}"))?
                    .join("bots"),
            )?);
            app.manage(im::ImGateway::load(
                app.path()
                    .app_data_dir()
                    .map_err(|err| format!("app_data_dir unavailable: {err}"))?
                    .join("im"),
            )?);
            let gateway = std::sync::Arc::new(remote_web::RemoteWebGateway::load(
                app.path().app_data_dir()?.join("remote_web"),
            )?);
            if let Some(guard) = desktop_ownership_guard {
                gateway.attach_ownership_guard(guard, "desktop");
            }
            if let Some(reused) = reused_daemon_bootstrap {
                gateway.set_reused_daemon(reused);
            }
            app.manage(std::sync::Arc::clone(&gateway));
            app.manage(chat::media_station::MediaStation::default());
            app.manage(connectors::OAuthFlows::default());
            app.manage(voice_codex::VoiceCodexService::default());
            app.manage(app_mcp::KivioServer::default());
            wire_peer_handoff_into_gateway(app.handle(), &gateway);
            match chat::orchestration_queue::OrchestrationQueue::load(
                &app.path().app_data_dir()?.join("orchestration"),
            ) {
                Ok(queue) => { app.manage(queue); }
                Err(error) => eprintln!("Failed to load orchestration queue: {error}"),
            }

            // 崩溃残留的中断草稿日志:按每个 message_id 的最后一行合并回会话文件后删除。
            // setup 返回前完成草稿恢复，确保 UI run 不与日志恢复/删除并发。
            // 必须放在 ConversationRepository manage 之后：恢复路径要取仓库状态，
            // 曾在 manage 之前 spawn，有草稿残留且调度赶巧时直接 state() panic、启动即崩。
            if reusing_local_daemon {
                app.manage(chat::draft_journal::RecoveryFailures::default());
            } else {
                let handle = app.handle().clone();
                // Recovery only awaits filesystem/repository work, never the UI event loop.
                let failures = tauri::async_runtime::block_on(
                    chat::draft_journal::recover_orphan_drafts(&handle),
                )
                .map_err(std::io::Error::other)?;
                app.manage(failures);
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = chat::goal::pause_unfinished_after_restart(&handle).await {
                        eprintln!("Failed to pause unfinished Goals after restart: {error}");
                    }
                });
            }
            // Dock 的 workspace 文件监听服务（文件树 / Git 面板的秒级刷新源）。
            app.manage(std::sync::Arc::new(dock::watch::WorkspaceWatchService::new(
                app.handle().clone(),
            )));
            // Dock 终端面板的 PTY 会话登记表（会话 drop 时兜底 kill 子进程）。
            app.manage(std::sync::Arc::new(dock::terminal::TerminalService::new(
                app.handle().clone(),
            )));

            crate::chat::sub_agent::delivery::install(app.handle());

            if let Err(err) = register_hotkeys(&app.handle()) {
                eprintln!(
                    "Failed to register hotkeys: {}",
                    display_hotkey_errors(&err)
                );
            }
            if let Err(err) = desktop_pet::initialize(&app.handle()) {
                eprintln!("Failed to initialize desktop pet: {err}");
            }
            if !reusing_local_daemon {
                crate::automation::spawn_scheduler(app.handle().clone());
                crate::scheduled_tasks::spawn_scheduler(app.handle().clone());
                crate::bots::tidy_up::spawn_scheduler(app.handle().clone());
                if let Some(queue) =
                    app.try_state::<chat::orchestration_queue::OrchestrationQueue>()
                {
                    queue.resume(app.handle());
                    app.state::<app_mcp::KivioServer>()
                        .resume_developer(app.handle());
                }
                crate::bots::peer::spawn_delivery_worker(app.handle().clone());
                crate::im::start_all(app.handle());
                crate::remote_web::install(app.handle());
            }
            if let Err(err) = setup_tray(&app.handle()) {
                eprintln!("Failed to setup tray: {err}");
            }

            // 启动后 5s 静默检查更新（settings.auto_check_update 控制）
            // 发现新版 → emit "update-available" 事件，前端 Settings 打开时会展示提示
            // 失败 / 限流 / 网络问题全部静默，不打扰用户
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                // 启动竞态加固：若 AppState 尚未 manage（异常早期），直接跳过本次更新检查。
                let Some(state) = app_handle.try_state::<AppState>() else {
                    return;
                };
                if !state.settings_read().auto_check_update {
                    return;
                }
                if let Ok(value) = check_github_latest_release(state).await {
                    if value
                        .get("available")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        let _ = app_handle.emit("update-available", value);
                    }
                }
            });

            // MCP 持久连接空闲回收 + HTTP 保活：每 60s 扫描连接池。stdio 空闲会话
            // Drop 杀子进程；活着的 HTTP 会话不收，改发 ping（失败则按握手配置重连，
            // 含 OAuth 刷新）。
            {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let mut ticker = tokio::time::interval(Duration::from_secs(60));
                    loop {
                        ticker.tick().await;
                        // 启动竞态加固：AppState 可能尚未 manage（极早期 tick），跳过本轮，60s 后再试。
                        let Some(state) = app_handle.try_state::<AppState>() else {
                            continue;
                        };
                        let idle_timeout = state.mcp_idle_timeout();
                        let evicted = state.mcp_reap_idle(idle_timeout).await;
                        for (server_id, _) in evicted {
                            let _ = app_handle.emit(
                                "mcp-server-state",
                                serde_json::json!({
                                    "serverId": server_id,
                                    "state": { "kind": "disconnected" },
                                }),
                            );
                        }
                        state.mcp_keepalive_http(Some(&app_handle)).await;
                    }
                });
            }

            // 无头测试通道（probe）——仅 debug 构建。轮询 <app_data>/chat_probe/request.json，
            // 走与聊天窗口相同的生成路径并把结果写 result.json，供自动化真实验证工具调用。
            #[cfg(debug_assertions)]
            {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    crate::chat::probe::run_probe_watcher(app_handle).await;
                });
            }

            // MCP connects when generation discovers tools or the user explicitly
            // enables/tests a server. Tray startup must not launch tool processes.

            // 手动启动默认打开聊天窗口；自启 / 「启动后最小化到托盘」则只留托盘常驻。
            // Remote Web / Kivio Link 已彻底消除隐藏 WebView 依赖，无需预建 #remote-standby 窗口。
            if !skip_chat_on_launch {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if let Err(err) = open_chat_window(&app_handle) {
                        eprintln!("Failed to open chat on launch: {err}");
                    }
                });
            }
            #[cfg(target_os = "macos")]
            macos_hang_watchdog::start(app.handle());
            Ok(())
        })
        .invoke_handler(|invoke| {
            if extensions::owns_command(invoke.message.command()) {
                return extensions::invoke(invoke);
            }
            let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
            extensions::extensions_list,
            extensions::extensions_set_enabled,
            html_preview::create_html_preview,
            html_preview::release_html_preview,
            desktop_pet::desktop_pet_get_enabled,
            desktop_pet::desktop_pet_set_enabled,
            provider_oauth::provider_oauth_start,
            provider_oauth::provider_oauth_poll,
            provider_oauth::provider_oauth_cancel,
            provider_oauth::chatgpt::provider_oauth_chatgpt_accounts,
            provider_oauth::provider_oauth_disconnect,
            provider_oauth::usage::provider_oauth_usage,
            provider_oauth::account::provider_oauth_account,
            chat::media_station::media_station_list,
            chat::media_station::media_station_start,
            chat::media_station::media_station_cancel,
            chat::media_station::media_station_delete,
            chat::media_station::media_station_resume,
            chat::media_station::media_station_read,
            chat::media_station::media_station_export,
            chat::media_station::media_station_reference,
            voice_live::voice_live_start,
            voice_live::voice_delegate,
            voice_codex::voice_codex_reserve,
            voice_codex::voice_codex_start,
            voice_codex::voice_codex_stop,
            voice_codex::voice_codex_mute,
            commands::get_settings,
            windows::chat_window_apply_mica,
            windows::chat_window_set_material_appearance,
            windows::chat_window_set_opaque,
            windows::chat_traffic_light_center_y,
            chat::notification_viewing::chat_report_notification_view,
            windows::chat_remember_last_route,
            fonts::list_system_fonts,
            commands::get_default_prompt_templates,
            commands::save_settings,
            commands::set_favorite_models,
            commands::mark_release_highlights_seen,
            commands::set_translate_card_size,
            backup::webdav::webdav_load,
            backup::webdav::webdav_save,
            backup::webdav::webdav_test,
            network_proxy::network_proxy_test,
            backup::webdav::webdav_list,
            backup::webdav::webdav_upload,
            backup::webdav::webdav_download,
            backup::webdav::webdav_release,
            backup::webdav::webdav_delete,
            commands::export_settings,
            backup::export_chat_backup,
            backup::restore_chat_backup,
            commands::import_settings,
            commands::open_settings_window,
            commands::close_translator_window,
            commands::resolve_translation_target_lang,
            commands::translate_text,
            commands::commit_translation,
            commands::open_external,
            commands::open_local_file,
            commands::reveal_local_file,
            commands::open_data_url_file,
            commands::open_html_preview,
            html_preview::open_html_render,
            lens_commands::explain_read_image,
            lens_commands::lens_read_freeze_frame,
            lens_commands::lens_read_image,
            commands::fetch_models,
            commands::test_provider_connection,
            commands::test_web_search,
            commands::get_permission_status,
            commands::open_permission_settings,
            lens_commands::lens_list_windows,
            lens_commands::lens_capture_window,
            lens_commands::lens_capture_region,
            lens_commands::lens_register_annotated_image,
            lens_commands::lens_copy_image_to_clipboard,
            lens_commands::lens_save_annotated_png,
            lens_commands::lens_ask,
            lens_commands::lens_send_to_chat,
            lens_commands::lens_send_history_to_chat,
            lens_commands::lens_translate,
            lens_commands::lens_translate_text,
            lens_commands::lens_replace_translate,
            lens_commands::lens_cancel_stream,
            lens_commands::lens_focus_webview,
            lens_commands::lens_close,
            lens_commands::lens_set_escape_guard,
            lens_commands::lens_take_reset_payload,
            lens_commands::lens_set_floating,
            lens_commands::lens_animate_floating,
            commands::take_lens_selection,
            lens_commands::lens_commit_image_to_history,
            lens_commands::lens_delete_history_image,
            updates::check_github_latest_release,
            chat::model_database::get_model_database,
            chat::model_database::update_model_database,
            updates::download_update_asset,
            updates::install_update_and_quit,
            commands::rapidocr_status,
            commands::rapidocr_install,
            commands::replace_translation_pack_status,
            commands::replace_translation_pack_install,
            usage::usage_get_stats,
            usage::usage_clear,
            usage::usage_sync_cli,
            chat::commands::interaction::get_request_debug_records,
            chat::commands::interaction::clear_request_debug_records,
            chat::protocol::chat_sync_state,
            chat::protocol::chat_protocol_subscribe,
            chat::popout::chat_open_conversation_popout,
            chat::popout::chat_focus_conversation_popout,
            chat::popout::chat_close_conversation_popout,
            chat::popout::chat_list_conversation_popouts,
            // Chat 模块命令
            chat::commands::catalog::chat_get_conversations,
            chat::commands::catalog::chat_get_conversation_summaries,
            app_mcp::peers::kivio_peer_settings,
            peer_handoff::kivio_peer_client_pairing,
            peer_handoff::kivio_peer_thread_relay,
            peer_handoff::kivio_peer_handoff,
            chat::commands::interaction::chat_list_background_tasks,
            chat::commands::interaction::chat_clear_finished_background_tasks,
            chat::commands::interaction::chat_stop_external_background_task,
            chat::commands::interaction::chat_kill_background_command,
            chat::commands::catalog::chat_search_conversations,
            chat::commands::catalog::chat_query_conversations,
            chat::commands::catalog::chat_get_conversation,
            chat::orchestration::chat_get_delegated_task,
            chat::orchestration::chat_get_delegation_projection,
            chat::orchestration::chat_get_pending_delegation_parents,
            chat::orchestration::chat_cancel_delegated_task,
            chat::commands::catalog::chat_get_conversation_window,
            chat::commands::catalog::chat_get_conversation_directory,
            chat::commands::catalog::chat_get_conversation_page,
            chat::commands::history_tool_results::chat_get_tool_result,
            chat::turn_diff::chat_get_turn_diff,
            chat::export::chat_export_conversation_markdown,
            chat::export::chat_export_set_backup,
            chat::export::chat_import_set_backup,
            chat::commands::catalog::chat_create_conversation,
            chat::commands::catalog::chat_import_external_conversation,
            chat::commands::catalog::chat_create_builder_conversation,
            chat::commands::catalog::chat_get_assistants,
            chat::commands::catalog::chat_create_assistant,
            chat::commands::catalog::chat_update_assistant,
            chat::commands::catalog::chat_duplicate_assistant,
            chat::commands::catalog::chat_delete_assistant,
            chat::commands::catalog::chat_get_projects,
            chat::commands::catalog::chat_reorder_projects,
            chat::commands::catalog::chat_get_conversation_pins,
            chat::commands::catalog::chat_set_conversation_pins,
            chat::commands::catalog::chat_create_project,
            chat::commands::catalog::chat_clone_project,
            chat::commands::catalog::chat_update_project,
            chat::commands::catalog::chat_delete_project,
            chat::commands::catalog::chat_project_open_folder,
            chat::commands::catalog::chat_get_sets,
            chat::commands::catalog::chat_reorder_sets,
            chat::commands::catalog::chat_create_set,
            chat::commands::catalog::chat_update_set,
            chat::commands::catalog::chat_delete_set,
            chat::commands::context::chat_get_context_stats,
            chat::commands::context::chat_compress_context,
            chat::commands::context::chat_clear_context,
            chat::commands::interaction::chat_take_external_sends,
            chat::commands::interaction::chat_ack_external_send,
            chat::commands::interaction::chat_renew_external_sends,
            chat::commands::interaction::chat_release_external_sends,
            chat::commands::interaction::chat_set_agent_plan_mode,
            chat::commands::interaction::chat_execute_agent_plan,
            chat::goal::chat_get_goal,
            chat::goal::chat_start_goal,
            chat::goal::chat_edit_goal,
            chat::goal::chat_pause_goal,
            chat::goal::chat_resume_goal,
            chat::goal::chat_cancel_goal,
            chat::goal::chat_set_goal_user_queue_pending,
            chat::commands::send::chat_continue_goal,
            chat::commands::send::chat_send_message,
            chat::commands::interaction::chat_cancel_stream,
            chat::sub_agent::commands::chat_subagent_snapshot,
            chat::sub_agent::commands::chat_subagent_waiting,
            chat::sub_agent::commands::chat_subagent_roles,
            chat::sub_agent::commands::chat_subagent_open,
            chat::sub_agent::commands::chat_subagent_send,
            chat::sub_agent::commands::chat_subagent_kill,
            chat::sub_agent::commands::chat_subagent_park,
            chat::sub_agent::commands::chat_subagent_transcript,
            chat::sub_agent::commands::chat_subagent_activity,
            chat::commands::interaction::chat_confirm_tool_call,
            chat::commands::interaction::chat_respond_session_consent,
            chat::commands::interaction::chat_submit_user_choice,
            chat::commands::interaction::chat_steer_message,
            chat::commands::interaction::chat_follow_up_message,
            chat::commands::attachments::chat_read_attachment,
            chat::artifacts::chat_artifacts_list,
            chat::artifacts::chat_artifact_action,
            chat::commands::attachments::chat_open_attachment,
            chat::commands::attachments::chat_reveal_attachment,
            chat::commands::attachments::chat_open_generated_artifact,
            chat::commands::attachments::chat_reveal_generated_artifact,
            chat::commands::attachments::chat_save_pasted_image,
            chat::commands::attachments::chat_save_pasted_attachment,
            chat::commands::attachments::chat_inspect_attachment_paths,
            chat::commands::attachments::chat_read_clipboard_files,
            chat::commands::attachments::chat_read_clipboard,
            chat::commands::attachments::chat_write_clipboard_text,
            chat::commands::mutations::chat_delete_conversation,
            chat::commands::mutations::chat_update_conversation,
            chat::commands::title::chat_regenerate_title,
            chat::commands::worktree::chat_create_conversation_worktree,
            chat::commands::worktree::chat_generate_commit_message,
            chat::workspace_board::workspace_board_snapshot,
            chat::workspace_board::workspace_board_project_git,
            chat::workspace_board::workspace_board_update_config,
            chat::workspace_board::workspace_board_update_items,
            chat::workspace_board::workspace_board_create_workspace,
            chat::commands::prompt_optimize::chat_optimize_prompt,
            chat::commands::side_ask::chat_side_ask_stream,
            chat::commands::side_ask::chat_side_ask_cancel,
            chat::commands::mutations::chat_bulk_update_conversations,
            chat::commands::mutations::chat_bulk_delete_conversations,
            chat::commands::reasoning::chat_thinking_capabilities_for_model,
            chat::commands::mutations::chat_update_message,
            chat::commands::mutations::chat_delete_message,
            chat::commands::mutations::chat_set_group_selection,
            chat::commands::mutations::chat_get_branches,
            chat::commands::mutations::chat_switch_branch,
            chat::commands::mutations::chat_reply_with_model,
            chat::commands::mutations::chat_regenerate_message,
            chat::commands::mutations::chat_rewind_to_message,
            chat::commands::mutations::chat_fork_conversation,
            external_agents::commands::chat_detect_external_agents,
            external_agents::commands::chat_detect_external_agent_models,
            external_agents::commands::chat_external_cli_account,
            external_agents::commands::chat_external_cli_redeem_codex_reset_credit,
            external_agents::commands::chat_list_external_cli_slash_commands,
            external_agents::composer_plugins::chat_list_composer_plugins,
            external_agents::commands::chat_external_cli_pi_agent_dir,
            external_agents::commands::chat_external_cli_scan_cc_switch,
            external_agents::commands::chat_external_cli_import_cc_switch,
            external_agents::commands::chat_external_cli_fetch_relay_models,
            external_agents::installer::chat_external_cli_install_info,
            external_agents::installer::chat_external_cli_install,
            external_agents::installer::chat_external_cli_cancel_install_wait,
            external_agents::installer::chat_external_cli_open_config_dir,
            external_agents::pi_extensions::chat_pi_extensions_inventory,
            external_agents::pi_extensions::chat_pi_extension_set_enabled,
            external_agents::pi_extensions::chat_pi_extension_install,
            external_agents::pi_extensions::chat_pi_extension_update,
            external_agents::pi_extensions::chat_pi_extension_remove,
            external_agents::pi_extensions::chat_pi_extension_open,
            external_agents::pi_extensions::chat_pi_extensions_open_dir,
            external_agents::pi_skills::chat_pi_skills_inventory,
            external_agents::pi_skills::chat_pi_skill_set_enabled,
            external_agents::pi_skills::chat_pi_skill_commands_set_enabled,
            external_agents::pi_skills::chat_pi_skill_add_path,
            external_agents::pi_skills::chat_pi_skill_remove_path,
            external_agents::pi_skills::chat_pi_skill_remove,
            external_agents::pi_skills::chat_pi_skill_open,
            external_agents::pi_skills::chat_pi_skills_open_dir,
            external_agents::dsh_plugins::chat_dsh_plugin_settings_get,
            external_agents::dsh_plugins::chat_dsh_plugin_settings_save,
            external_agents::dsh_plugins::chat_dsh_plugin_inventory,
            external_agents::dsh_plugins::chat_dsh_open_settings_file,
            external_agents::dsh_plugins::chat_dsh_official_credential_status,
            external_agents::dsh_plugins::chat_dsh_official_credential_save,
            external_agents::dsh_plugins::chat_dsh_native_provider_get,
            external_agents::dsh_plugins::chat_dsh_native_provider_delete,
            external_agents::dsh_profile::chat_dsh_list_agent_presets,
            external_agents::commands::chat_set_agent_runtime,
            external_agents::commands::chat_list_importable_cli_sessions,
            external_agents::commands::chat_import_cli_sessions,
            external_agents::commands::chat_imported_history_stale,
            external_agents::commands::chat_external_native_session_id,
            chat::memory::chat_memory_get,
            chat::memory::chat_memory_save,
            chat::memory::chat_memory_open_folder,
            mcp::registry::chat_mcp_list_tools,
            mcp::registry::chat_mcp_test_server,
            computer_control::computer_control_check,
            computer_control::computer_control_status,
            computer_control::computer_control_install,
            computer_control::computer_control_update,
            mcp::registry::chat_mcp_import_json,
            mcp::registry::chat_cli_import_scan,
            mcp::registry::chat_mcp_server_status,
            mcp::registry::chat_mcp_list_tool_defs,
            mcp::registry::chat_mcp_reload_server,
            mcp::registry::chat_mcp_warmup,
            mcp::registry::mcp_app_load_resource,
            mcp::registry::mcp_app_call_tool,
            connectors::connector_oauth_connect,
            connectors::connector_oauth_cancel,
            market::market_snapshot,
            market::market_install,
            market::market_uninstall,
            market::market_set_enabled,
            plugins::plugins_list,
            plugins::packages::plugin_packages_list,
            plugins::packages::details::plugin_packages_describe,
            plugins::marketplaces::plugin_marketplaces_describe,
            plugins::marketplaces::plugin_marketplaces_list,
            plugins::marketplaces::plugin_marketplaces_add,
            plugins::marketplaces::plugin_marketplaces_refresh,
            plugins::marketplaces::plugin_marketplaces_remove,
            plugins::marketplaces::plugin_marketplaces_install,
            plugins::packages::plugin_packages_import,
            plugins::packages::plugin_packages_set_enabled,
            plugins::packages::plugin_packages_remove,
            plugins::packages::workflow_hooks_get,
            plugins::packages::workflow_hooks_save,
            plugins::plugins_list_cached,
            plugins::plugins_install_brief,
            plugins::plugins_run_official_install,
            plugins::plugins_set_enabled,
            plugins::plugins_uninstall,
            notes::notes_list,
            notes::notes_search,
            notes::notes_read,
            notes::notes_create,
            notes::notes_update,
            notes::notes_delete,
            notes::notes_trash_list,
            notes::notes_restore,
            notes::notes_folders_list,
            notes::notes_folder_create,
            notes::notes_folder_rename,
            notes::notes_folder_delete,
            notes::notes_open_folder,
            notes::notes_dir_path,
            automation::commands::automation_list,
            automation::commands::automation_get,
            automation::commands::automation_save,
            automation::commands::automation_delete,
            automation::commands::automation_set_enabled,
            automation::commands::automation_run,
            automation::commands::automation_test_node,
            automation::commands::automation_validate,
            automation::commands::automation_cancel,
            automation::commands::automation_active_run,
            automation::commands::chat_workflow_runs,
            automation::commands::automation_export,
            automation::commands::automation_import,
            automation::commands::automation_runs_list,
            automation::commands::automation_run_get,
            scheduled_tasks::commands::scheduled_tasks_snapshot,
            scheduled_tasks::commands::scheduled_task_save,
            scheduled_tasks::commands::scheduled_task_delete,
            scheduled_tasks::commands::scheduled_task_set_enabled,
            scheduled_tasks::commands::scheduled_task_run_now,
            scheduled_tasks::commands::scheduled_task_runs,
            scheduled_tasks::commands::scheduled_task_preview,
            scheduled_tasks::commands::scheduled_task_run_delete,
            scheduled_tasks::commands::scheduled_task_cancel_run,
            scheduled_tasks::commands::scheduled_tasks_runs_dashboard,
            scheduled_tasks::commands::scheduled_task_webhook_status,
            scheduled_tasks::commands::scheduled_task_webhook_issue,
            scheduled_tasks::commands::scheduled_task_webhook_revoke,
            chat::commands::catalog::chat_session_skills,
            skills::chat_skills_list,
            skills::chat_skills_read,
            skills::chat_skills_import,
            skills::chat_skills_uninstall,
            skills::chat_skills_install_from_url,
            skills::chat_skills_open_folder,
            chat::knowledge_base::commands::kb_list_libraries,
            chat::knowledge_base::commands::kb_create_library,
            chat::knowledge_base::commands::kb_rename_library,
            chat::knowledge_base::commands::kb_delete_library,
            chat::knowledge_base::commands::kb_list_documents,
            chat::knowledge_base::commands::kb_open_source,
            chat::knowledge_base::commands::kb_delete_document,
            chat::knowledge_base::commands::kb_retrieval_test,
            chat::knowledge_base::ingest::kb_upload_document,
            chat::knowledge_base::ingest::kb_import_url,
            chat::knowledge_base::ingest::kb_reindex_library,
            chat::knowledge_base::ingest::kb_update_embedding,
            chat::knowledge_base::ingest::kb_set_embed_batch_size,
            // Dock 模块命令（右侧文件树 + Git 面板 + 终端面板 + workspace 监听）
            dock::dock_resolve_cwd,
            dock::fs::dock_fs_list,
            dock::fs::dock_fs_search,
            dock::fs::dock_fs_read,
            dock::fs::dock_project_icon,
            dock::fs::dock_fs_write,
            dock::fs::dock_fs_create,
            dock::fs::dock_fs_rename,
            dock::fs::dock_fs_move,
            dock::fs::dock_fs_delete,
            dock::fs::dock_fs_open_path,
            dock::fs::dock_open_in_editor,
            dock::fs::dock_available_editors,
            dock::git::dock_git_status,
            dock::git::dock_git_snapshot,
            dock::git::dock_git_diff,
            dock::git::dock_git_log,
            dock::git::dock_git_commit_diff,
            dock::git::dock_git_branches,
            dock::git::dock_git_stage,
            dock::git::dock_git_stage_all,
            dock::git::dock_git_unstage,
            dock::git::dock_git_unstage_all,
            dock::git::dock_git_discard,
            dock::git::dock_git_discard_all,
            dock::git::dock_git_commit,
            dock::git::dock_git_push,
            dock::git::dock_git_pull,
            dock::git::dock_git_publish,
            dock::git::dock_git_publish_readiness,
            dock::git::dock_git_switch_branch,
            dock::git::dock_git_create_branch,
            dock::git::dock_git_init,
            dock::git::dock_git_diff_stat,
            dock::git::dock_git_add_to_gitignore,
            dock::pull_requests::dock_pr_list,
            dock::pull_requests::dock_pr_links,
            dock::pull_requests::dock_pr_detail,
            dock::pull_requests::dock_pr_checkout,
            dock::pull_requests::dock_pr_create,
            app_mcp::device::dock_device_control,
            html_render::live::dock_preview_control,
            dock::watch::dock_workspace_watch_set,
            dock::terminal::dock_terminal_create,
            dock::terminal::dock_terminal_write,
            dock::terminal::dock_terminal_resize,
            dock::terminal::dock_terminal_close,
            bots::commands::bots_get_snapshot,
            bots::commands::bots_get_usage,
            bots::commands::bots_list_pages,
            bots::commands::bots_open_page_preview,
            bots::commands::bots_open_page_in_browser,
            bots::commands::bots_delete_page,
            bots::commands::bots_vault_list,
            bots::commands::bots_vault_upsert,
            bots::commands::bots_vault_delete,
            bots::commands::bots_get_peer_request,
            bots::commands::bot_dm_contacts,
            bots::commands::bot_dm_receiving_topics,
            bots::commands::bot_dm_page,
            bots::commands::bot_dm_retry,
            bots::commands::bot_dm_rebind,
            bots::commands::bots_list_templates,
            bots::commands::bots_create,
            bots::commands::bots_open_home_chat,
            bots::commands::bots_create_topic_chat,
            bots::commands::bots_update,
            bots::commands::bots_reorder,
            bots::commands::bots_delete,
            bots::commands::bots_read_home_doc,
            bots::commands::bots_write_home_doc,
            bots::commands::bots_mark_items_seen,
            bots::commands::bots_list_items,
            bots::commands::bots_get_item_detail,
            bots::commands::bots_save_item,
            bots::commands::bots_comment_item,
            bots::commands::bots_answer_needs_you,
            bots::commands::bots_list_memory_history,
            bots::commands::bots_undo_memory_change,
            bots::commands::bots_run_tidy_up_now,
            im::commands::im_snapshot,
            im::commands::im_create_channel,
            im::commands::im_update_channel,
            im::commands::im_delete_channel,
            im::commands::im_reconnect_channel,
            im::commands::im_test_channel,
            im::commands::im_approve_pairing,
            im::commands::im_reject_pairing,
            im::commands::im_remove_allowed_sender,
            im::commands::im_start_wechat_qr,
            im::commands::im_poll_wechat_qr,
            im::commands::im_start_feishu_qr,
            im::commands::im_poll_feishu_qr,
            im::commands::im_start_qq_qr,
            im::commands::im_poll_qq_qr,
            remote_web::commands::remote_web_snapshot,
            remote_web::commands::remote_web_update_config,
            remote_web::commands::remote_web_create_pairing,
            remote_web::commands::remote_web_reveal_master_token,
            remote_web::commands::remote_web_revoke_session,
            remote_web::commands::remote_web_reset_master_token,
            kivio_link::commands::kivio_client_store_read,
            kivio_link::commands::kivio_client_store_write,
            kivio_link::commands::kivio_primary_local_info,
            kivio_link::commands::kivio_link_host_snapshot,
            kivio_link::commands::kivio_link_host_update,
            kivio_link::commands::kivio_link_approve_device,
            kivio_link::commands::kivio_link_revoke_device,
            kivio_link::commands::kivio_ssh_environments_list,
            kivio_link::commands::kivio_ssh_environment_connect,
            kivio_link::commands::kivio_ssh_environment_disconnect,
            kivio_link::commands::kivio_preview_tunnels_list,
            kivio_link::commands::kivio_preview_tunnel_open,
            kivio_link::commands::kivio_preview_tunnel_close,
            kivio_link::commands::host_resources_snapshot,
            kivio_link::commands::remote_sign_asset_url,
        ];
            handler(invoke)
        })
        .build(context)
        .expect("error while building tauri application")
        .run(|app_handle, event| match event {
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                if code.is_none() {
                    api.prevent_exit();
                } else {
                    // 真正退出：同步排干 MCP 连接池，杀掉所有持久子进程，避免孤儿进程。
                    let state: State<AppState> = app_handle.state();
                    let voice: State<voice_codex::VoiceCodexService> = app_handle.state();
                    if tauri::async_runtime::block_on(voice.shutdown()).is_err() {
                        eprintln!("Voice cleanup has not completed; keeping the application alive.");
                        api.prevent_exit();
                        return;
                    }
                    tauri::async_runtime::block_on(extensions::shutdown());
                    // 自动化先于 MCP：运行中的图可能正跑 agent loop（依赖 MCP/供应商）或
                    // 命令节点（Child 靠 kill_on_drop 收尸）。先标记取消、限时等收尾，
                    // 此时运行时还活着，select! 的取消分支才来得及 drop 掉 Child。
                    let cancelled = crate::automation::cancel_all_runs(app_handle);
                    if cancelled > 0 {
                        // 同上：timeout 必须在 async 块里构造。
                        let finished = tauri::async_runtime::block_on(async {
                            tokio::time::timeout(
                                std::time::Duration::from_secs(3),
                                crate::automation::wait_runs_finished(app_handle),
                            )
                            .await
                        });
                        if finished.is_err() {
                            eprintln!("Automation runs did not finish in time on exit.");
                        }
                    }
                    // 带超时：一个卡在握手里的 server 会占着会话锁不放，没有这层
                    // 上限的话退出钩子会永久阻塞在主线程上 —— 表现是「点关闭没反应、
                    // 进程不退」，连带其余所有 MCP 子进程全留在系统里。
                    //
                    // ⚠️ `timeout(..)` **必须在 async 块里构造**，不能当参数传给 block_on。
                    // 参数在进入运行时之前就求值了，而 `tokio::time::Sleep` 构造时就要求时间
                    // 驱动在场，否则 panic「there is no reactor running」。这条 panic 会让
                    // 下面整段退出清理（外部 CLI 会话 / 后台命令进程组 / 插件预览）全部不执行
                    // —— 表现是每次退出漏一批孤儿子进程，外加退出码 101。
                    let drained = tauri::async_runtime::block_on(async {
                        tokio::time::timeout(
                            std::time::Duration::from_secs(3),
                            state.mcp_disconnect_all(),
                        )
                        .await
                    });
                    if drained.is_err() {
                        // 超时说明某个会话锁拿不到（多半卡在握手里）。优雅关停这条路已经走不通，
                        // 按 pid 杀进程树兜底 —— 否则那句「falling back to process kill」就是空话，
                        // stdio 子进程（及它自己拉起的孙子）会留在系统里。
                        let killed = state.kill_mcp_children_now();
                        eprintln!(
                            "MCP disconnect timed out on exit; killed {killed} stdio child process tree(s)."
                        );
                    }
                    // 外部 CLI 会话：必须**同步**等它们关完。只 clear 掉 sender 是不够的
                    // —— actor 要等下一次被 poll 才会走 close()，而运行时马上就随进程走了，
                    // `kill_on_drop` 也因此不会触发（Child 在那个永不 drop 的帧里）。
                    // 结果是每次退出留下一批 CLI 进程，各自还挂着自己拉起的 MCP 子进程。
                    // 同上：timeout 必须在 async 块里构造。
                    let closed = tauri::async_runtime::block_on(async {
                        tokio::time::timeout(
                            std::time::Duration::from_secs(3),
                            state.external_live_sessions().close_all(),
                        )
                        .await
                    });
                    if closed.is_err() {
                        eprintln!("External CLI sessions did not close in time on exit.");
                    }
                    app_handle.state::<app_mcp::KivioServer>().shutdown();
                    // 杀掉所有跟踪中的后台 run_command 进程组（跨 turn 存活，只在这里或
                    // 显式 kill_background 才清理），删除其 per-job 日志，避免孤儿进程/文件。
                    tauri::async_runtime::block_on(state.lsp.shutdown());
                    let killed = state.background_commands_handle().kill_all();
                    if killed > 0 {
                        eprintln!("Killed {killed} background command process group(s) on exit.");
                    }
                    #[cfg(target_os = "macos")]
                    state.macos_ocr.shutdown();
                    // OfficeCLI live preview (`officecli watch`) 等插件附属进程
                    crate::plugins::stop_all_previews();
                }
            }
            // 桌宠只在最终退出时拆掉。ExitRequested 在用户关窗（code 为空）
            // 和子进程清理未完成时都会 prevent_exit，那种路径进程还活着。
            tauri::RunEvent::Exit => {
                crate::im::shutdown(app_handle);
                crate::remote_web::shutdown(app_handle);
                desktop_pet::shutdown(app_handle);
            }
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } => {
                if !has_visible_windows {
                    if let Err(err) = open_chat_window(app_handle) {
                        eprintln!("Failed to open chat on dock reopen: {err}");
                    }
                } else if let Some(window) = first_visible_user_window(app_handle) {
                    // 已有可见窗口：只把它带到前台，绝不调 open_chat_window——那会把停在
                    // #chat/settings 的用户重置回 #chat，丢失填到一半的配置。
                    let _ = app_handle.set_activation_policy(tauri::ActivationPolicy::Regular);
                    if window.is_minimized().ok().unwrap_or(false) {
                        let _ = window.unminimize();
                    }
                    let _ = window.show();
                    let _ = window.set_focus();
                } else if let Err(err) = open_chat_window(app_handle) {
                    eprintln!("Failed to open chat on dock reopen: {err}");
                }
            }
            _ => {}
        });
}

/// Runs `kivio up` in pure headless daemon mode (zero GUI windows, zero tray, zero hotkeys).
pub fn run_headless_daemon(opts: kivio_link::cli::UpOptions) -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicU8, Ordering};

    let _ = ensure_async_runtime();
    let (data_dir, ownership_guard, remote_cfg) = match kivio_link::cli::prepare_headless_up(&opts) {
        Ok(prepared) => prepared,
        Err((code, err)) => {
            eprintln!("Error: {err}");
            return code;
        }
    };
    app_data::set_app_data_dir_override(data_dir.clone());

    #[cfg(target_os = "macos")]
    path_env::enrich_path_macos();
    #[cfg(target_os = "windows")]
    path_env::enrich_path_windows();
    path_env::ensure_utf8_locale();

    let mut context = app_context();
    context.config_mut().app.app_directories_override =
        Some(tauri::utils::config::AppDirectoriesOverride::Root(data_dir.clone()));

    static EXIT_STATUS: AtomicU8 = AtomicU8::new(0);
    EXIT_STATUS.store(0, Ordering::Release);

    let mut guard_slot = Some(ownership_guard);
    let opts_for_setup = opts.clone();

    let built = tauri::Builder::default()
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_shell::init())
        .setup(move |app| {
            app.manage(HeadlessDaemonMode);
            #[cfg(target_os = "macos")]
            let _ = app
                .handle()
                .set_activation_policy(tauri::ActivationPolicy::Accessory);

            let app_data_dir = app.path().app_data_dir()?;
            backup::recover_at_startup(&app_data_dir).map_err(std::io::Error::other)?;
            extensions::resume(app.handle().clone());
            chat::gc::sweep_conversation_side_artifacts(app.handle());

            {
                let sweeper = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(120)).await;
                        let Some(state) = sweeper.try_state::<AppState>() else {
                            continue;
                        };
                        state.external_live_sessions().sweep_default_idle();
                    }
                });
            }

            let settings = load_settings(app.handle());
            network_proxy::install(&settings.network_proxy);
            external_agents::overrides::sync_from_settings(&settings);
            let _ = chat::storage::sync_builtin_assistants(app.handle());

            let usage_dir = usage::usage_dir(app.handle())
                .unwrap_or_else(|_| app_data_dir.join("usage"));
            let offline_models =
                offline_models::OfflineModelManager::new(app.handle(), shared_http_client());
            app.manage(AppState::base(
                settings,
                usage_dir,
                shared_http_client(),
                #[cfg(target_os = "macos")]
                macos_ocr::MacOcrClient::new(app.handle()),
                offline_models.clone(),
                rapidocr::RapidOcrClient::new(offline_models),
            ));
            app.manage(chat::repository::ConversationRepository::default());
            usage::start_price_refresh(app.handle().clone());
            app.manage(scheduled_tasks::ScheduledTasks::load(
                app_data_dir.join("scheduled_tasks"),
            )?);
            app.manage(bots::Bots::load(app_data_dir.join("bots"))?);
            app.manage(im::ImGateway::load(app_data_dir.join("im"))?);

            let gateway = std::sync::Arc::new(remote_web::RemoteWebGateway::load(
                app_data_dir.join("remote_web"),
            )?);
            if let Some(guard) = guard_slot.take() {
                gateway.attach_ownership_guard(guard, "headless");
            }
            app.manage(std::sync::Arc::clone(&gateway));
            app.manage(chat::media_station::MediaStation::default());
            app.manage(connectors::OAuthFlows::default());
            app.manage(voice_codex::VoiceCodexService::default());
            app.manage(app_mcp::KivioServer::default());
            wire_peer_handoff_into_gateway(app.handle(), &gateway);
            if let Ok(queue) =
                chat::orchestration_queue::OrchestrationQueue::load(&app_data_dir.join("orchestration"))
            {
                app.manage(queue);
            }

            {
                let handle = app.handle().clone();
                let failures = tauri::async_runtime::block_on(
                    chat::draft_journal::recover_orphan_drafts(&handle),
                )
                .map_err(std::io::Error::other)?;
                app.manage(failures);
                tauri::async_runtime::spawn(async move {
                    let _ = chat::goal::pause_unfinished_after_restart(&handle).await;
                });
            }

            app.manage(std::sync::Arc::new(dock::watch::WorkspaceWatchService::new(
                app.handle().clone(),
            )));
            app.manage(std::sync::Arc::new(dock::terminal::TerminalService::new(
                app.handle().clone(),
            )));

            crate::chat::sub_agent::delivery::install(app.handle());
            crate::automation::spawn_scheduler(app.handle().clone());
            crate::scheduled_tasks::spawn_scheduler(app.handle().clone());
            crate::bots::tidy_up::spawn_scheduler(app.handle().clone());
            if let Some(queue) = app.try_state::<chat::orchestration_queue::OrchestrationQueue>() {
                queue.resume(app.handle());
                app.state::<app_mcp::KivioServer>()
                    .resume_developer(app.handle());
            }
            crate::bots::peer::spawn_delivery_worker(app.handle().clone());
            crate::im::start_all(app.handle());

            // Bind headless HTTP/WS listener synchronously before returning from setup so startup failures surface cleanly.
            let handle = app.handle().clone();
            let bound = tauri::async_runtime::block_on(
                gateway.start_with_override_config(&handle, remote_cfg),
            )
            .map_err(std::io::Error::other)?;

            let env_id = gateway
                .kivio_link()
                .descriptor_service()
                .environment_id()
                .to_owned();
            println!(
                "Kivio Headless Server v{} running\n  Environment ID: {}\n  Data Dir:       {}\n  HTTP Endpoint:  http://{}\n  WS Endpoint:    ws://{}/ws/v1",
                env!("CARGO_PKG_VERSION"),
                env_id,
                app_data_dir.display(),
                bound,
                bound,
            );

            if opts_for_setup.link
                || opts_for_setup.cloud_token.is_some()
                || opts_for_setup.for_email.is_some()
                || opts_for_setup.label.is_some()
            {
                let connector = std::sync::Arc::clone(gateway.kivio_link().connector());
                let update = kivio_link::tunnel::KivioLinkHostUpdateInput {
                    enabled: Some(true),
                    relay_url: opts_for_setup
                        .relay_url
                        .or_else(|| std::env::var("KIVIO_LINK_URL").ok()),
                    label: opts_for_setup.label,
                    require_connect_device_approval: None,
                    hold_webhooks_while_offline: None,
                    notifications_enabled: None,
                    cloud_token: opts_for_setup
                        .cloud_token
                        .or_else(|| std::env::var("KIVIO_LINK_TOKEN").ok()),
                    for_email: opts_for_setup.for_email,
                    unlink: None,
                };
                tauri::async_runtime::spawn(async move {
                    match connector.update_host_config(update).await {
                        Ok(snap) => {
                            if let Some(pending) = snap.pending_host_request {
                                println!(
                                    "Kivio Link waiting for approval ({}): verification code {}",
                                    pending.email, pending.verification_code
                                );
                            } else if snap.linked {
                                println!("Kivio Link active ({})", snap.relay_url);
                            }
                        }
                        Err(err) => {
                            eprintln!("Kivio Link setup warning: {err}");
                        }
                    }
                });
            }

            // Signal handler for clean headless daemon shutdown.
            let sig_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                #[cfg(unix)]
                {
                    let mut sigterm =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                            .ok();
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = async {
                            match sigterm.as_mut() {
                                Some(s) => { s.recv().await; }
                                None => std::future::pending::<()>().await,
                            }
                        } => {}
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = tokio::signal::ctrl_c().await;
                }
                sig_handle.exit(0);
            });

            Ok(())
        })
        .build(context);

    let app = match built {
        Ok(app) => app,
        Err(err) => {
            eprintln!("Headless startup failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    app.run(|app_handle, event| match event {
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            if code.is_none() {
                api.prevent_exit();
                return;
            }
            if let Some(c) = code {
                if c != 0 {
                    EXIT_STATUS.store((c.clamp(1, 255)) as u8, Ordering::Release);
                }
            }
            if let Some(state) = app_handle.try_state::<AppState>() {
                let _ = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(Duration::from_secs(3), state.mcp_disconnect_all()).await
                });
                let _ = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(
                        Duration::from_secs(3),
                        state.external_live_sessions().close_all(),
                    )
                    .await
                });
                tauri::async_runtime::block_on(state.lsp.shutdown());
                let _ = state.background_commands_handle().kill_all();
            }
            let cancelled = crate::automation::cancel_all_runs(app_handle);
            if cancelled > 0 {
                let _ = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(
                        Duration::from_secs(3),
                        crate::automation::wait_runs_finished(app_handle),
                    )
                    .await
                });
            }
            if let Some(mcp_srv) = app_handle.try_state::<app_mcp::KivioServer>() {
                mcp_srv.shutdown();
            }
            crate::plugins::stop_all_previews();
        }
        tauri::RunEvent::Exit => {
            crate::im::shutdown(app_handle);
            crate::remote_web::shutdown(app_handle);
        }
        _ => {}
    });

    let code = EXIT_STATUS.load(Ordering::Acquire);
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(code)
    }
}
