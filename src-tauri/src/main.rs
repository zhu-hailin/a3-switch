//! A3Switch desktop commands and local configuration.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, State, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tokio::sync::{oneshot, Mutex};

use a3_switch_lib::relay::{config, server};
use config::{ApiKey, ConfigStore, ProviderConfig, RelayPrefs, Settings, SharedConfig};

pub struct AppState {
    config: SharedConfig,
    relay: Mutex<Option<RelayHandle>>,
    relay_key: Mutex<String>,
}

struct RelayHandle {
    port: u16,
    bind: String,
    shutdown: Option<oneshot::Sender<()>>,
}

// --- DTOs --------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayStatus {
    running: bool,
    port: u16,
    bind: String,
    key: String,
    lan_addresses: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    id: String,
    display: String,
    context_window: Option<i64>,
    max_output_tokens: Option<i64>,
    supports_max_profile: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialInfo {
    source: String,
    user_id_present: bool,
    expires_at: Option<String>,
    expires_in_seconds: Option<i64>,
    refreshable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyView {
    id: String,
    name: String,
    masked: String,
    created_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedKey {
    item: KeyView,
    /// Full secret; only returned once, at creation time.
    key: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    relay: RelayPrefs,
    keys: Vec<KeyView>,
    providers: Vec<ProviderConfig>,
    settings: Settings,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    name: String,
    version: String,
    platform: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RelayPrefsPatch {
    port: Option<u16>,
    bind: Option<String>,
    start_on_launch: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsPatch {
    theme: Option<String>,
    language: Option<String>,
    launch_at_startup: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderPatch {
    name: Option<String>,
    enabled: Option<bool>,
    auto_checkin: Option<bool>,
    options: Option<serde_json::Value>,
    selected_models: Option<Vec<String>>,
}

// --- helpers -----------------------------------------------------------------

fn lan_addresses(port: u16) -> Vec<String> {
    let mut out = Vec::new();
    let mut command = std::process::Command::new("ipconfig");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    if let Ok(output) = command.output() {
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            let Some(rest) = trimmed.strip_prefix("IPv4") else {
                continue;
            };
            let Some(addr) = rest.split(':').nth(1).map(|s| s.trim()) else {
                continue;
            };
            if addr.parse::<std::net::Ipv4Addr>().is_ok() && !addr.starts_with("127.") {
                out.push(format!("{addr}:{port}"));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn key_view(key: &ApiKey) -> KeyView {
    KeyView {
        id: key.id.clone(),
        name: key.name.clone(),
        masked: config::mask_key(&key.key),
        created_at: key.created_at.clone(),
    }
}

// --- relay commands ----------------------------------------------------------

#[tauri::command]
async fn relay_status(state: State<'_, AppState>) -> Result<RelayStatus, String> {
    let guard = state.relay.lock().await;
    let key = state.relay_key.lock().await.clone();
    match guard.as_ref() {
        Some(handle) => Ok(RelayStatus {
            running: true,
            port: handle.port,
            bind: handle.bind.clone(),
            key,
            lan_addresses: lan_addresses(handle.port),
        }),
        None => {
            let prefs = state.config.get().await.relay;
            Ok(RelayStatus {
                running: false,
                port: prefs.port,
                bind: prefs.bind,
                key,
                lan_addresses: Vec::new(),
            })
        }
    }
}

#[tauri::command]
async fn relay_start(
    state: State<'_, AppState>,
    port: Option<u16>,
    bind: Option<String>,
    key: Option<String>,
) -> Result<RelayStatus, String> {
    let mut guard = state.relay.lock().await;
    if guard.is_some() {
        return Err("转接服务已在运行。".into());
    }
    let prefs = state.config.get().await.relay;
    let port = port.unwrap_or(prefs.port);
    let bind = bind
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or(prefs.bind);
    let relay_key = match key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        Some(k) => k,
        None => {
            let current = state.relay_key.lock().await.clone();
            if current.is_empty() {
                uuid::Uuid::new_v4().simple().to_string()
            } else {
                current
            }
        }
    };
    let (tx, rx) = oneshot::channel();
    let runner = {
        let listener = tokio::net::TcpListener::bind((bind.as_str(), port))
            .await
            .map_err(|error| format!("无法监听 {bind}:{port}（{error}）。"))?;
        server::serve(listener, relay_key.clone(), state.config.clone(), rx)
    };
    *state.relay_key.lock().await = relay_key.clone();
    tokio::spawn(async move {
        if let Err(e) = runner.await {
            eprintln!("relay server exited: {}", e.message);
        }
    });
    *guard = Some(RelayHandle {
        port,
        bind: bind.clone(),
        shutdown: Some(tx),
    });
    Ok(RelayStatus {
        running: true,
        port,
        bind,
        key: relay_key,
        lan_addresses: lan_addresses(port),
    })
}

#[tauri::command]
async fn relay_stop(state: State<'_, AppState>) -> Result<(), String> {
    let mut guard = state.relay.lock().await;
    if let Some(mut handle) = guard.take() {
        if let Some(tx) = handle.shutdown.take() {
            let _ = tx.send(());
        }
    }
    Ok(())
}

#[tauri::command]
fn list_models() -> Vec<ModelInfo> {
    Vec::new()
}

#[tauri::command]
fn credential_info() -> Option<CredentialInfo> {
    None
}

// --- configuration commands --------------------------------------------------

#[tauri::command]
async fn config_get(state: State<'_, AppState>) -> Result<ConfigView, String> {
    let cfg = state.config.get().await;
    Ok(ConfigView {
        relay: cfg.relay,
        keys: cfg.keys.iter().map(key_view).collect(),
        providers: cfg.providers,
        settings: cfg.settings,
    })
}

#[tauri::command]
async fn relay_prefs_update(
    state: State<'_, AppState>,
    patch: RelayPrefsPatch,
) -> Result<RelayPrefs, String> {
    state
        .config
        .update(|cfg| {
            if let Some(port) = patch.port {
                if port > 0 {
                    cfg.relay.port = port;
                }
            }
            if let Some(bind) = patch.bind {
                if !bind.trim().is_empty() {
                    cfg.relay.bind = bind.trim().to_string();
                }
            }
            if let Some(start) = patch.start_on_launch {
                cfg.relay.start_on_launch = start;
            }
            cfg.relay.clone()
        })
        .await
}

fn sync_window_theme(window: &tauri::WebviewWindow, theme: &str) {
    let theme = match theme {
        "dark" => tauri::Theme::Dark,
        _ => tauri::Theme::Light,
    };
    if let Err(error) = window.set_theme(Some(theme)) {
        tracing::warn!(%error, "Could not apply the window theme");
    }
}

#[tauri::command]
async fn settings_update(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<Settings, String> {
    let theme_changed = patch.theme.is_some();
    let settings = state
        .config
        .update(|cfg| {
            if let Some(theme) = patch.theme {
                cfg.settings.theme = theme;
            }
            if let Some(language) = patch.language {
                cfg.settings.language = language;
            }
            if let Some(launch) = patch.launch_at_startup {
                cfg.settings.launch_at_startup = launch;
            }
            cfg.settings.clone()
        })
        .await?;
    if theme_changed {
        sync_window_theme(&window, &settings.theme);
    }
    Ok(settings)
}

#[tauri::command]
async fn keys_list(state: State<'_, AppState>) -> Result<Vec<KeyView>, String> {
    let cfg = state.config.get().await;
    Ok(cfg.keys.iter().map(key_view).collect())
}

#[tauri::command]
async fn key_create(state: State<'_, AppState>, name: String) -> Result<CreatedKey, String> {
    let name = name.trim().to_string();
    let name = if name.is_empty() {
        "未命名密钥".to_string()
    } else {
        name
    };
    let secret = format!("sk-a3-{}", uuid::Uuid::new_v4().simple());
    let item = ApiKey {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        key: secret.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    let item_clone = item.clone();
    let view = state
        .config
        .update(|cfg| {
            cfg.keys.push(item_clone);
            key_view(cfg.keys.last().unwrap())
        })
        .await?;
    Ok(CreatedKey { item: view, key: secret })
}

#[tauri::command]
async fn key_delete(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state
        .config
        .update(|cfg| {
            let before = cfg.keys.len();
            cfg.keys.retain(|k| k.id != id);
            cfg.keys.len() != before
        })
        .await
}

#[tauri::command]
async fn providers_list(state: State<'_, AppState>) -> Result<Vec<ProviderConfig>, String> {
    Ok(state.config.get().await.providers)
}

#[tauri::command]
async fn provider_update(
    state: State<'_, AppState>,
    id: String,
    patch: ProviderPatch,
) -> Result<ProviderConfig, String> {
    state
        .config
        .update(|cfg| {
            let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == id) else {
                return Err(format!("未知的供应商: {id}"));
            };
            if let Some(name) = patch.name {
                provider.name = name;
            }
            if let Some(enabled) = patch.enabled {
                provider.enabled = enabled;
            }
            if let Some(auto) = patch.auto_checkin {
                provider.auto_checkin = auto;
            }
            if let Some(options) = patch.options {
                provider.options = options;
            }
            if let Some(models) = patch.selected_models {
                provider.selected_models = models;
            }
            Ok(provider.clone())
        })
        .await
        .and_then(|result| result)
}

// --- misc --------------------------------------------------------------------

#[tauri::command]
async fn app_info() -> Result<AppInfo, String> {
    Ok(AppInfo {
        name: "A3Switch".into(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        platform: std::env::consts::OS.to_string(),
    })
}

#[tauri::command]
fn startup_status(app: tauri::AppHandle) -> Result<bool, String> {
    app.autolaunch().is_enabled().map_err(|error| error.to_string())
}

#[tauri::command]
fn startup_set(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    let startup = app.autolaunch();
    if enabled {
        startup.enable()
    } else {
        startup.disable()
    }
    .map_err(|error| error.to_string())?;
    startup.is_enabled().map_err(|error| error.to_string())
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--background") {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .plugin(tauri_plugin_shell::init())
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    if window.hide().is_ok() {
                        api.prevent_close();
                    }
                }
            }
        })
        .setup(|app| {
            let config_dir = app.path().app_config_dir().unwrap_or_else(|_| {
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
            });
            let config = Arc::new(ConfigStore::load(&config_dir));
            let theme = tauri::async_runtime::block_on(config.get()).settings.theme;
            app.manage(AppState {
                config,
                relay: Mutex::new(None),
                relay_key: Mutex::new(String::new()),
            });
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title("A3Switch");
                sync_window_theme(&window, &theme);
            }

            let open = MenuItem::with_id(app, "open", "打开 A3Switch", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            let tray = TrayIconBuilder::with_id("main")
                .tooltip("A3Switch")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                });
            let icon = app.default_window_icon().ok_or("缺少 A3Switch 托盘图标。")?;
            tray.icon(icon.clone()).build(app)?;

            if !std::env::args_os().any(|arg| arg == "--background") {
                show_main(app.handle());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            relay_status,
            relay_start,
            relay_stop,
            list_models,
            credential_info,
            config_get,
            relay_prefs_update,
            settings_update,
            startup_status,
            startup_set,
            keys_list,
            key_create,
            key_delete,
            providers_list,
            provider_update,
            app_info
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn main() {
    run();
}
