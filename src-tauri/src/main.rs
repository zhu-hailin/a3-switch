//! A3Switch desktop commands and local configuration.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account_pool;
mod cc_switch;
#[cfg(test)]
mod release_regression;
mod checkin;
#[allow(dead_code)]
mod doubao_checkin;
mod trae_checkin;
mod update;
mod virtual_device;

use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, State, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tokio::sync::{oneshot, Mutex};

use a3_switch_lib::relay::{
    self,
    auth::CredentialStore,
    config,
    gateway::{Gateway, GatewayConfig},
    server,
    workbuddy::{CheckinOutcome, WorkBuddy},
};
use config::{ApiKey, ConfigStore, ProviderConfig, RelayPrefs, Settings, SharedConfig};

pub struct AppState {
    config: SharedConfig,
    activity: relay::activity::Activity,
    relay: Mutex<Option<RelayHandle>>,
    relay_key: Mutex<String>,
    /// Trae credential source (local storage + ExchangeToken refresh).
    store: Arc<CredentialStore>,
    /// Trae IDE gateway client (catalog + raw chat SSE).
    gateway: Arc<Gateway>,
    /// Short-lived cache of Trae cloud account quota summaries.
    trae_usage_cache: Mutex<HashMap<String, CachedTraeUsage>>,
    catalog: Arc<server::Catalog>,
    /// The relay checks the current provider setting for each request.
    workbuddy: Arc<WorkBuddy>,
    /// Serializes WorkBuddy claims and account switches.
    workbuddy_auto_attempt: Mutex<Option<NaiveDate>>,
    /// Centralized check-in preferences, captured results and scheduler state.
    checkin: checkin::CheckinManager,
    workbuddy_resume_error: Mutex<Option<String>>,
    /// Virtual device pool for multi-account Trae check-in.
    devices: virtual_device::VirtualDeviceManager,
    /// Serializes multi-account Trae check-in runs.
    trae_checkin_lock: Mutex<()>,
    /// A3's own Trae CN OAuth login loop (registers a virtual device at login).
    trae_login: Arc<relay::oauth_login::LoginService>,
}

const TRAE_CLOUD_USAGE_TTL: Duration = Duration::from_secs(300);

/// Resolves the device identity bound to a Trae account for model requests.
///
/// The identity is the virtual-device pool device held by the account: its
/// 16-digit `device_id` and profile (`brand`, `device_type`, `os_version`)
/// plus the machine id the account was logged in under. For an account
/// created by A3's own OAuth login (`relay::oauth_login`) the binding stored
/// on the credential (`LoginDevice`) wins — it carries the exact machine id,
/// device model, cpu and os version registered at login. Accounts without a
/// pool binding fall back to `None`, which keeps the host identity from the
/// gateway config.
struct PoolDeviceResolver {
    devices: virtual_device::VirtualDeviceManager,
    store: Arc<CredentialStore>,
    /// Host machine id (the gateway config's value), used for pool devices
    /// that were not registered through A3's OAuth login.
    machine_id: String,
}

impl relay::gateway::DeviceResolver for PoolDeviceResolver {
    fn identity_for<'a>(
        &'a self,
        uid: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Option<relay::gateway::DeviceIdentity>> + Send + 'a>,
    > {
        Box::pin(async move {
            let uid = uid.trim();
            if uid.is_empty() {
                return None;
            }
            // 1. The identity registered at A3's OAuth login, when present.
            if let Some(credential) = self.store.cloud_credential_for(uid).await {
                if let Some(device) = credential.device.as_ref() {
                    return Some(relay::gateway::DeviceIdentity {
                        device_id: device.device_id.clone(),
                        machine_id: device.machine_id.clone(),
                        brand: if device.device_model.is_empty() {
                            "83DG".to_string()
                        } else {
                            device.device_model.clone()
                        },
                        cpu: if device.device_cpu.is_empty() {
                            relay::gateway::DeviceIdentity::cpu_for(&device.device_type)
                        } else {
                            device.device_cpu.clone()
                        },
                        device_type: device.device_type.clone(),
                        os_version: device.os_version.clone(),
                    });
                }
            }
            // 2. Otherwise the pool device the account holds.
            let device = self.devices.held_by(uid).await?;
            Some(relay::gateway::DeviceIdentity {
                device_id: device.device_id.clone(),
                machine_id: self.machine_id.clone(),
                brand: if device.profile.brand.is_empty() {
                    "83DG".to_string()
                } else {
                    device.profile.brand.clone()
                },
                cpu: relay::gateway::DeviceIdentity::cpu_for(&device.profile.device_type),
                device_type: device.profile.device_type.clone(),
                os_version: device.profile.os_version.clone(),
            })
        })
    }
}

#[derive(Clone, Debug)]
struct CachedTraeUsage {
    balance: Option<f64>,
    quota: Option<f64>,
    fetched_at: Instant,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCloudUsage {
    uid: String,
    balance: Option<f64>,
    quota: Option<f64>,
}

struct RelayHandle {
    state: server::RelayState,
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
    client_id: String,
    provider: &'static str,
    display: String,
    context_window: Option<i64>,
    context_source: &'static str,
    supported_efforts: Option<Vec<relay::effort::Effort>>,
    max_output_tokens: Option<i64>,
    supports_max_profile: bool,
    cache_recommended: bool,
    /// Official credit consumption multiplier (e.g. 0.06 = 0.06x), when known.
    credit_multiplier: Option<f64>,
    /// Whether the active account's membership permits this model. Unknown
    /// entitlement is not treated as proof of membership restriction.
    locked: bool,
    require_membership: bool,
    lock_reason: Option<String>,
    /// Active signed-in plan summary used to compute lock state.
    membership_status: String,
    membership_plan: String,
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
    auto_model: Option<String>,
    reasoning_effort: Option<relay::effort::Effort>,
    theme: Option<String>,
    language: Option<String>,
    launch_at_startup: Option<bool>,
    silent_start: Option<bool>,
    lightweight: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderPatch {
    name: Option<String>,
    enabled: Option<bool>,
    auto_switch: Option<bool>,
    options: Option<serde_json::Value>,
    selected_models: Option<Vec<String>>,
    models_hidden: Option<bool>,
}

// --- helpers -----------------------------------------------------------------

fn lan_addresses(bind: &str, port: u16) -> Vec<String> {
    if bind != "0.0.0.0" {
        return Vec::new();
    }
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
        name: if key.legacy_scope.is_some() {
            format!("已停用 · {}", key.name)
        } else {
            key.name.clone()
        },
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
            lan_addresses: lan_addresses(&handle.bind, handle.port),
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
    // Bind before publishing a running handle or persisting a new key.
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port))
        .await
        .map_err(|e| format!("启动失败，无法监听 {bind}:{port}（{e}）。"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let relay_key = match key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        Some(k) => {
            state.config.update(|cfg| cfg.relay.key = k.clone()).await?;
            k
        }
        None => {
            let current = state.relay_key.lock().await.clone();
            if !current.is_empty() {
                current
            } else if !prefs.key.trim().is_empty() {
                prefs.key.clone()
            } else {
                let generated = uuid::Uuid::new_v4().simple().to_string();
                let value = generated.clone();
                state.config.update(|cfg| cfg.relay.key = value).await?;
                generated
            }
        }
    };
    let (tx, rx) = oneshot::channel();
    let relay_state = server::RelayState::new(
        relay_key.clone(),
        state.catalog.clone(),
        Some(state.config.clone()),
        Some(state.workbuddy.clone()),
        state.activity.clone(),
    );
    let runner = server::serve(listener, relay_state.clone(), rx);
    *state.relay_key.lock().await = relay_key.clone();
    tokio::spawn(async move {
        if let Err(e) = runner.await {
            relay::log::write(&format!("relay server exited: {}", e.message));
        }
    });
    *guard = Some(RelayHandle {
        state: relay_state,
        port,
        bind: bind.clone(),
        shutdown: Some(tx),
    });
    drop(guard);
    // The listener is already running. A failed restoration must not take Trae down.
    if state.config.provider_enabled("workbuddy").await
        && !state.workbuddy.configured().await
        && state.workbuddy.has_saved_auth()
    {
        let _attempt = state.workbuddy_auto_attempt.lock().await;
        if !state.workbuddy.configured().await {
            *state.workbuddy_resume_error.lock().await = state
                .workbuddy
                .authorize()
                .await
                .err()
                .map(|e| e.to_string());
        }
    }
    Ok(RelayStatus {
        running: true,
        port,
        lan_addresses: lan_addresses(&bind, port),
        bind,
        key: relay_key,
    })
}

#[tauri::command(async)]
fn interaction_state(state: State<'_, AppState>, provider: String) -> relay::history::HistoryState {
    state.activity.history.state(&provider)
}

#[tauri::command(async)]
fn interaction_detail(
    state: State<'_, AppState>,
    provider: String,
    id: u64,
) -> Option<relay::history::Detail> {
    state.activity.history.detail(&provider, id)
}

#[tauri::command(async)]
fn interaction_clear(state: State<'_, AppState>, provider: String) -> Result<(), String> {
    state.activity.clear_history(&provider).map_err(|error| error.to_string())
}

#[tauri::command(async)]
fn trajectory_get(
    state: State<'_, AppState>,
    provider: String,
    before: Option<u32>,
    limit: Option<usize>,
) -> relay::trajectory::TrajectoryView {
    relay::trajectory::build(&state.activity.history, &provider, before, limit)
}

#[tauri::command]
async fn relay_activity(
    state: State<'_, AppState>,
    after: Option<u64>,
) -> Result<relay::activity::Snapshot, String> {
    Ok(state.activity.snapshot(after).await)
}

#[tauri::command]
async fn test_model(
    state: State<'_, AppState>,
    model: String,
) -> Result<server::ProbeResult, String> {
    let relay = state
        .relay
        .lock()
        .await
        .as_ref()
        .map(|handle| handle.state.clone())
        .ok_or("请先启动转接服务。")?;
    server::probe_model(relay, &model).await
}

#[tauri::command]
async fn relay_stop(state: State<'_, AppState>) -> Result<(), String> {
    let mut guard = state.relay.lock().await;
    if let Some(mut handle) = guard.take() {
        if let Some(tx) = handle.shutdown.take() {
            let _ = tx.send(());
        }
    }
    drop(guard);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelDirectory {
    models: Vec<ModelInfo>,
    workbuddy: Option<serde_json::Value>,
    warning: Option<String>,
}

fn desktop_models(provider: &'static str, directory: relay::directory::Directory) -> Vec<ModelInfo> {
    let membership = directory.membership;
    directory.models.into_iter().map(|m| {
        let lock = &directory.access[&m.config_name];
        ModelInfo {
            client_id: server::model_id(&m.config_name, provider),
            cache_recommended: config::cache_recommended(provider, &m.config_name),
            supports_max_profile: directory.max_profiles.contains(&m.config_name),
            provider,
            id: m.config_name,
            display: m.display,
            context_window: m.context,
            context_source: m.context_source,
            supported_efforts: m.efforts,
            max_output_tokens: m.max_output,
            credit_multiplier: m.credit_multiplier,
            locked: lock.locked,
            require_membership: lock.require_membership,
            lock_reason: lock.reason.clone(),
            membership_status: membership.status.clone(),
            membership_plan: membership.plan.clone(),
        }
    }).collect()
}

/// One response per provider. Status and model rows describe the same login.
#[tauri::command]
async fn model_directory(
    state: State<'_, AppState>,
    provider: String,
    force: bool,
) -> Result<ModelDirectory, String> {
    match provider.as_str() {
        "trae" => {
            let directory = state.catalog.directory(force).await.map_err(|e| e.message)?;
            Ok(ModelDirectory {
                warning: directory.warning.clone(),
                models: desktop_models("trae", directory),
                workbuddy: None,
            })
        }
        "workbuddy" => workbuddy_directory(&state, force).await,
        _ => Err("未知供应商".into()),
    }
}

#[tauri::command]
async fn trae_cloud_accounts(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<relay::auth::TraeCloudAccountsView, String> {
    if refresh.unwrap_or(false) {
        state.store.refresh_cloud_status().await;
    }
    Ok(state.store.cloud_accounts().await)
}

#[tauri::command]
async fn trae_cloud_import(
    state: State<'_, AppState>,
) -> Result<relay::auth::TraeCloudAccountsView, String> {
    let local = relay::auth::read_local_login().map_err(|e| e.to_string())?;
    let view = state
        .store
        .import_cloud_credential(local.credential.clone(), Some(local.snapshot()))
        .await
        .map_err(|e| e.to_string())?;
    state
        .config
        .update(|cfg| {
            if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                provider.enabled = true;
                provider.last_checkin_at = None;
            }
        })
        .await?;
    Ok(view)
}

#[tauri::command]
async fn trae_cloud_prepare_add(
    state: State<'_, AppState>,
) -> Result<relay::auth::TraeAddPrepared, String> {
    state
        .store
        .prepare_add_account()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn trae_cloud_poll_add(
    state: State<'_, AppState>,
) -> Result<relay::auth::TraeAddPoll, String> {
    let poll = state
        .store
        .poll_add_account()
        .await
        .map_err(|e| e.to_string())?;
    if poll.active_changed {
        state
            .config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                    provider.enabled = true;
                    provider.last_checkin_at = None;
                }
            })
            .await?;
    }
    Ok(poll)
}

#[tauri::command]
async fn trae_cloud_cancel_add(state: State<'_, AppState>) -> Result<(), String> {
    state.store.cancel_add_account().await;
    Ok(())
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct TraeOAuthBegin {
    attempt_id: String,
    /// Authorization URL to open in the system browser.
    url: String,
    /// Pool device whose identity is registered at login.
    device_id: String,
    device_name: String,
    device_value: String,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct TraeOAuthPoll {
    /// `waiting` | `added`.
    status: String,
    accounts: Option<relay::auth::TraeCloudAccountsView>,
    uid: String,
    nickname: String,
    device_name: String,
    existed: bool,
    active_changed: bool,
}

/// Resolve the pool device an OAuth login should register: the named device
/// when given, otherwise the first free active device (preferring the
/// 「本机设备」 host row), otherwise a freshly created one.
async fn oauth_login_device(
    devices: &virtual_device::VirtualDeviceManager,
    requested: Option<&str>,
) -> Result<virtual_device::VirtualDevice, String> {
    use virtual_device::STATE_ACTIVE;
    if let Some(reference) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let device = devices
            .resolve(reference)
            .await
            .ok_or_else(|| "找不到指定的虚拟设备。".to_string())?;
        if device.state == "archived" {
            return Err(format!(
                "设备「{}」已归档，请先恢复或选择其他空闲设备。",
                device.name
            ));
        }
        // The account that will log in is not known yet, so a device already
        // held by some account cannot be registered to a new login: the
        // server would bind the new account to it while this pool still keeps
        // it for the old one, and the post-login bind would fail. Refuse up
        // front instead of leaving a logged-in account without a device.
        if let Some(owner) = device.bound_uid.as_deref().filter(|uid| !uid.is_empty()) {
            let owner_name = devices
                .list()
                .await
                .iter()
                .find(|d| d.id == device.id)
                .and_then(|d| d.bound_uid.clone())
                .map(|uid| format!("账号 {uid}"))
                .unwrap_or_else(|| format!("账号 {owner}"));
            return Err(format!(
                "设备「{}」已绑定给{}，不能再用于新的登录。请选择一台空闲设备，或先在「虚拟设备」页归档/释放该设备后再试。",
                device.name, owner_name
            ));
        }
        return Ok(device);
    }
    let list = devices.list().await;
    if let Some(free) = list
        .iter()
        .find(|d| d.state == STATE_ACTIVE && d.bound_uid.is_none())
    {
        return Ok(free.clone());
    }
    devices.create_unbound_with(None, None).await
}

/// Start a Trae CN OAuth login (official client loop) that registers the
/// chosen virtual device with the service, and open the authorization page
/// in the system browser.
#[tauri::command]
async fn trae_cloud_oauth_begin(
    state: State<'_, AppState>,
    device: Option<String>,
) -> Result<TraeOAuthBegin, String> {
    let chosen = oauth_login_device(&state.devices, device.as_deref()).await?;
    let identity = relay::oauth_login::LoginIdentity::for_profile(
        &chosen.device_id,
        &chosen.profile.device_type,
        &chosen.profile.os_version,
        &chosen.name,
    );
    let (url, attempt_id) = state.trae_login.begin(identity).await?;
    if let Err(error) = open::that_detached(&url) {
        state.trae_login.cancel(&attempt_id).await;
        return Err(format!("无法打开浏览器：{error}"));
    }
    Ok(TraeOAuthBegin {
        attempt_id,
        url,
        device_id: chosen.id.clone(),
        device_name: chosen.name.clone(),
        device_value: chosen.device_id.clone(),
    })
}

/// Wait briefly for the OAuth callback. While the user has not finished,
/// `status` stays `waiting`. Once the authorization code has been exchanged,
/// the account is saved with its device binding and the pool device is bound
/// to it.
#[tauri::command]
async fn trae_cloud_oauth_poll(
    state: State<'_, AppState>,
    attempt_id: String,
) -> Result<TraeOAuthPoll, String> {
    let Some(result) = state
        .trae_login
        .poll(&attempt_id, std::time::Duration::from_millis(600))
        .await?
    else {
        return Ok(TraeOAuthPoll {
            status: "waiting".into(),
            accounts: None,
            uid: String::new(),
            nickname: String::new(),
            device_name: String::new(),
            existed: false,
            active_changed: false,
        });
    };
    let uid = result.credential.user_id.clone();
    let before = state.store.cloud_accounts().await;
    let existed = before.accounts.iter().any(|account| account.uid == uid);
    let previous_active = before.active_uid.clone();
    let credential = result.stored_credential();
    let login = result.snapshot();
    let device_name = state.devices.bind_and_save(&result.identity.device_id, &uid, true, async {
        state.store.register_oauth_account(credential, Some(login))
            .await.map(|_| ()).map_err(|e| e.to_string())
    }).await?.name;
    relay::log::write(&format!(
        "trae oauth login ok uid={} device={} existed={existed}",
        uid,
        device_name
    ));
    let view = state.store.cloud_accounts().await;
    let nickname = view
        .accounts
        .iter()
        .find(|account| account.uid == uid)
        .map(|account| account.nickname.clone())
        .unwrap_or_default();
    let active_changed = view.active_uid != previous_active;
    if active_changed {
        state
            .config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                    provider.enabled = true;
                    provider.last_checkin_at = None;
                }
            })
            .await?;
    }
    Ok(TraeOAuthPoll {
        status: "added".into(),
        accounts: Some(view),
        uid,
        nickname,
        device_name,
        existed,
        active_changed,
    })
}

#[tauri::command]
async fn trae_cloud_oauth_cancel(state: State<'_, AppState>, attempt_id: String) -> Result<(), String> {
    state.trae_login.cancel(&attempt_id).await;
    Ok(())
}

#[tauri::command]
async fn trae_cloud_switch(
    state: State<'_, AppState>,
    uid: String,
) -> Result<relay::auth::TraeCloudAccountsView, String> {
    let view = state
        .store
        .switch_cloud_account(&uid)
        .await
        .map_err(|e| e.to_string())?;
    state
        .config
        .update(|cfg| {
            if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                provider.enabled = true;
                provider.last_checkin_at = None;
            }
        })
        .await?;
    Ok(view)
}

#[tauri::command]
async fn trae_cloud_renew(
    state: State<'_, AppState>,
) -> Result<relay::auth::TraeCloudRenewReport, String> {
    Ok(state.store.renew_cloud_all().await)
}

#[tauri::command]
async fn trae_cloud_remove(
    state: State<'_, AppState>,
    uid: String,
) -> Result<relay::auth::TraeCloudAccountsView, String> {
    let view = state
        .store
        .remove_cloud_account(&uid)
        .await
        .map_err(|e| e.to_string())?;
    // A removed account no longer needs its virtual device: release the
    // binding so the device becomes a free spare again.
    let released = state.devices.release_for_account(&uid).await;
    if !released.is_empty() {
        relay::log::write(&format!(
            "trae cloud account removed uid={uid}; released device(s): {}",
            released.join(", ")
        ));
    }
    Ok(view)
}

#[tauri::command]
async fn trae_cloud_rename(
    state: State<'_, AppState>,
    uid: String,
    name: String,
) -> Result<relay::auth::TraeCloudAccountsView, String> {
    state
        .store
        .rename_cloud_account(&uid, &name)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
fn trae_checkin_error(result: &serde_json::Value) -> Option<String> {
    let code = result.get("code").and_then(|value| value.as_i64())?;
    if code == 0 {
        return None;
    }
    // Business code 9095 is device-scoped ("already checked in on this
    // device"), not proof that this account claimed today's credits, so it
    // stays a failure message instead of being reported as success.
    let message = result
        .get("message")
        .or_else(|| result.get("msg"))
        .and_then(|value| value.as_str())
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("签到未成功，请稍后再试。");
    Some(message.to_string())
}

fn trae_usage_summary(payload: &serde_json::Value) -> (Option<f64>, Option<f64>) {
    let first = payload
        .get("balance_summary")
        .and_then(|value| value.as_array())
        .and_then(|items| items.first());
    let balance = first
        .and_then(|item| item.get("total_balance"))
        .and_then(|value| value.as_f64());
    let quota = first
        .and_then(|item| item.get("total_quota"))
        .and_then(|value| value.as_f64());
    (balance, quota)
}

/// Quota summaries for every saved Trae account. Successful reads are cached
/// for five minutes; failures are retried on the next call.
#[tauri::command]
async fn trae_cloud_usages(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<Vec<TraeCloudUsage>, String> {
    let force = force.unwrap_or(false);
    let targets = state.store.cloud_usage_credentials().await;
    let now = Instant::now();
    let mut cached: HashMap<String, CachedTraeUsage> = HashMap::new();
    if !force {
        let cache = state.trae_usage_cache.lock().await;
        for (uid, _) in &targets {
            if let Some(entry) = cache.get(uid) {
                if now.duration_since(entry.fetched_at) < TRAE_CLOUD_USAGE_TTL {
                    cached.insert(uid.clone(), entry.clone());
                }
            }
        }
    }
    let total = targets.len();
    let mut results: Vec<Option<TraeCloudUsage>> = vec![None; total];
    let mut pending = Vec::new();
    for (index, (uid, credential)) in targets.into_iter().enumerate() {
        if let Some(hit) = cached.remove(&uid) {
            results[index] = Some(TraeCloudUsage {
                uid,
                balance: hit.balance,
                quota: hit.quota,
            });
        } else {
            pending.push((index, uid, credential));
        }
    }
    let gateway = state.gateway.clone();
    let fetched =
        futures_util::future::join_all(pending.into_iter().map(|(index, uid, credential)| {
            let gateway = gateway.clone();
            async move {
                let payload = tokio::time::timeout(
                    Duration::from_secs(15),
                    gateway.usage(&credential.token, &credential.user_id),
                )
                .await
                .ok()
                .and_then(|result| result.ok());
                let (balance, quota) = payload
                    .as_ref()
                    .map(trae_usage_summary)
                    .unwrap_or((None, None));
                (index, uid, balance, quota)
            }
        }))
        .await;
    let mut fetched_cache = Vec::new();
    for (index, uid, balance, quota) in fetched {
        if balance.is_some() {
            // A successful quota read proves the account is reachable with its
            // current credential; dismiss any stale availability error.
            state.store.clear_cloud_error(&uid).await;
            fetched_cache.push((
                uid.clone(),
                CachedTraeUsage {
                    balance,
                    quota,
                    fetched_at: Instant::now(),
                },
            ));
        }
        results[index] = Some(TraeCloudUsage {
            uid,
            balance,
            quota,
        });
    }
    let results: Vec<TraeCloudUsage> = results.into_iter().flatten().collect();
    {
        let live_uids: HashSet<&str> = results.iter().map(|item| item.uid.as_str()).collect();
        let mut cache = state.trae_usage_cache.lock().await;
        cache.retain(|uid, entry| {
            live_uids.contains(uid.as_str())
                && now.duration_since(entry.fetched_at) < TRAE_CLOUD_USAGE_TTL
        });
        for (uid, entry) in fetched_cache {
            cache.insert(uid, entry);
        }
    }
    Ok(results)
}

#[tauri::command]
async fn credential_info(state: State<'_, AppState>) -> Result<CredentialInfo, String> {
    let summary = state.store.describe().await.map_err(|e| e.to_string())?;
    Ok(CredentialInfo {
        source: summary.source,
        user_id_present: summary.user_id_present,
        expires_at: summary.expires_at,
        expires_in_seconds: summary.expires_in_seconds,
        refreshable: summary.refreshable,
    })
}

#[tauri::command]
async fn provider_usage(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let cred = state.store.get().await.map_err(|e| e.to_string())?;
    state
        .gateway
        .usage(&cred.token, &cred.user_id)
        .await
        .map_err(|e| e.to_string())
}

fn checked_in_on<Tz: TimeZone>(provider: &ProviderConfig, now: &DateTime<Tz>) -> bool {
    provider
        .last_checkin_at
        .as_deref()
        .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
        .is_some_and(|stamp| stamp.with_timezone(&now.timezone()).date_naive() == now.date_naive())
}

async fn remember_checkin(
    state: &AppState,
    now: DateTime<Local>,
    outcome: &CheckinOutcome,
) -> Result<(), String> {
    let stamp = now.with_timezone(&Utc).to_rfc3339();
    state
        .config
        .update(|cfg| {
            if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "workbuddy") {
                let keep_previous = outcome.already
                    && checked_in_on(provider, &now)
                    && provider
                        .last_workbuddy_checkin
                        .as_ref()
                        .is_some_and(|s| s.credit > 0);
                if !keep_previous {
                    provider.last_workbuddy_checkin = Some(outcome.clone());
                }
                provider.last_checkin_at = Some(stamp);
            }
        })
        .await
        .map_err(|e| format!("WorkBuddy 已签到，本机记录保存失败：{e}"))
}

async fn workbuddy_directory(state: &AppState, force: bool) -> Result<ModelDirectory, String> {
    let session = state.workbuddy.catalog_session().await;
    let configured = state.workbuddy.configured().await;
    let mut failure = None;
    let mut auth_expired = false;
    let mut warning = None;
    let mut models = Vec::new();
    if configured {
        match state.workbuddy.directory(force).await {
            Ok(directory) => {
                warning = directory.warning.clone();
                models = desktop_models("workbuddy", directory);
            }
            Err(error) => {
                auth_expired = error.is_terminal_refresh();
                failure = Some(error.to_string());
            }
        }
    } else {
        failure = state.workbuddy_resume_error.lock().await.clone();
    }
    let path = state.workbuddy.auth_path();
    let base_url = state.workbuddy.base_url().await;
    let (expires_at, refreshable) = state.workbuddy.session_info().await;
    let status = serde_json::json!({
        "configured": configured,
        "expiresAt": expires_at,
        "refreshable": refreshable,
        "authFile": path,
        "savedAuth": state.workbuddy.has_saved_auth(),
        "encrypted": state.workbuddy.encrypted(),
        "warning": state.workbuddy.warning().await.or(warning.clone()),
        "authExpired": auth_expired,
        "authFileExists": state.workbuddy.auth_file_exists(),
        "baseUrl": base_url,
        "models": models.len(),
        "failure": failure,
    });
    if state.workbuddy.catalog_session().await != session {
        return Err("WorkBuddy 账号已变更，请刷新目录。".into());
    }
    Ok(ModelDirectory { models, workbuddy: Some(status), warning })
}

#[tauri::command]
async fn workbuddy_usage(
    state: State<'_, AppState>,
) -> Result<relay::workbuddy::CreditSummary, String> {
    tokio::time::timeout(std::time::Duration::from_secs(25), state.workbuddy.usage())
        .await
        .map_err(|_| "读取积分超时".to_string())?
        .map_err(|_| "暂时无法读取积分".to_string())
}

/// Save WorkBuddy credentials pasted in the UI and verify them immediately.
#[tauri::command]
async fn workbuddy_set_auth(
    state: State<'_, AppState>,
    access_token: String,
    refresh_token: String,
    uid: Option<String>,
    enterprise_id: Option<String>,
    domain: Option<String>,
) -> Result<serde_json::Value, String> {
    let auth = relay::workbuddy::WorkBuddyAuth {
        access_token: access_token.trim().to_string(),
        refresh_token: refresh_token.trim().to_string(),
        uid: uid.unwrap_or_default().trim().to_string(),
        enterprise_id: enterprise_id.unwrap_or_default().trim().to_string(),
        domain: domain.unwrap_or_default().trim().to_string(),
    };
    connect_workbuddy(&state, Some(auth), None).await
}

#[tauri::command]
async fn workbuddy_authorize(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    if state.relay.lock().await.is_none() {
        return Err("请先启动转接服务。".into());
    }
    connect_workbuddy(&state, None, None).await
}

/// Open WorkBuddy's official browser login and save the issued token pair.
#[tauri::command]
async fn workbuddy_login(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let session = state
        .workbuddy
        .begin_login()
        .await
        .map_err(|e| e.to_string())?;
    open::that_detached(&session.auth_url)
        .map_err(|e| format!("无法打开浏览器完成 WorkBuddy 登录：{e}"))?;
    let login = state
        .workbuddy
        .complete_login(&session.state)
        .await
        .map_err(|e| e.to_string())?;
    connect_workbuddy(
        &state,
        Some(login.auth),
        Some((login.nickname, login.avatar_url)),
    )
    .await
}

#[tauri::command]
async fn workbuddy_cloud_accounts(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<relay::workbuddy::CloudAccountsView, String> {
    if refresh.unwrap_or(false) {
        state
            .workbuddy
            .refresh_cloud_status()
            .await
            .map_err(|e| e.to_string())
    } else {
        state
            .workbuddy
            .cloud_accounts()
            .await
            .map_err(|e| e.to_string())
    }
}

/// Log in another WorkBuddy account into the cloud vault without switching.
#[tauri::command]
async fn workbuddy_cloud_login(
    state: State<'_, AppState>,
    expected_uid: Option<String>,
) -> Result<serde_json::Value, String> {
    let session = state
        .workbuddy
        .begin_login()
        .await
        .map_err(|e| e.to_string())?;
    open::that_detached(&session.auth_url)
        .map_err(|e| format!("无法打开浏览器完成 WorkBuddy 登录：{e}"))?;
    let login = state
        .workbuddy
        .complete_login(&session.state)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(uid) = expected_uid {
        if uid != login.auth.uid.trim() {
            return Err(
                "浏览器登录的账号与所选账号不同，未更改账号池。请切换到原账号再授权。".into(),
            );
        }
        if matches!(login.auth.refresh_token.trim(), "" | "PASTE_REFRESH_TOKEN") {
            return Err("未收到新的续期凭据，原登录已保留。".into());
        }
    }
    state
        .workbuddy
        .add_cloud_account(&login)
        .await
        .map_err(|e| e.to_string())?;
    let added_uid = relay::workbuddy::WorkBuddy::login_account_key(&login);
    let view = state
        .workbuddy
        .cloud_accounts()
        .await
        .map_err(|e| e.to_string())?;
    let mut value = serde_json::to_value(view).map_err(|e| e.to_string())?;
    value["addedUid"] = serde_json::Value::String(added_uid);
    Ok(value)
}

/// Switch the active WorkBuddy login to a saved cloud account.
#[tauri::command]
async fn workbuddy_cloud_switch(
    state: State<'_, AppState>,
    uid: String,
) -> Result<relay::workbuddy::CloudAccountsView, String> {
    let target = state
        .workbuddy
        .prepare_cloud_switch(&uid)
        .await
        .map_err(|e| e.to_string())?;
    let generation = target.generation();
    if let Err(error) = connect_workbuddy_switch(&state, target).await {
        state
            .workbuddy
            .mark_cloud_error_if_generation(&uid, generation, &error)
            .await;
        return Err(error);
    }
    state
        .workbuddy
        .cloud_accounts()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn workbuddy_cloud_remove(
    state: State<'_, AppState>,
    uid: String,
) -> Result<relay::workbuddy::CloudAccountsView, String> {
    state
        .workbuddy
        .remove_cloud_account(&uid)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn workbuddy_cloud_rename(
    state: State<'_, AppState>,
    uid: String,
    name: String,
) -> Result<relay::workbuddy::CloudAccountsView, String> {
    state
        .workbuddy
        .rename_cloud_account(&uid, &name)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn workbuddy_cloud_set_auto_renew(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<relay::workbuddy::CloudAccountsView, String> {
    state
        .workbuddy
        .set_cloud_auto_renew(enabled)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn workbuddy_cloud_checkin(
    state: State<'_, AppState>,
    uid: String,
) -> Result<relay::workbuddy::CloudCheckinResult, String> {
    let result = state
        .workbuddy
        .cloud_checkin_one(&uid)
        .await
        .map_err(|e| e.to_string())?;
    // Mirror the outcome into the "账号签到" overview so the row reflects it.
    let accounts = state.workbuddy.cloud_accounts().await.ok();
    let nickname = accounts
        .as_ref()
        .and_then(|view| view.accounts.iter().find(|a| a.uid == uid))
        .map(|a| a.nickname.clone())
        .unwrap_or_else(|| "WorkBuddy 账号".into());
    let row = match (&result.outcome, &result.error) {
        (Some(outcome), _) if outcome.already => checkin::CheckinAccountRow {
            uid: result.uid.clone(),
            nickname,
            status: "already".into(),
            reward: (outcome.credit > 0).then_some(outcome.credit),
            streak: (outcome.streak_days > 0).then_some(outcome.streak_days),
            message: if outcome.credit > 0 {
                format!("今日已签到 +{}", outcome.credit)
            } else {
                "今日已签到".into()
            },
        },
        (Some(outcome), _) => checkin::CheckinAccountRow {
            uid: result.uid.clone(),
            nickname,
            status: "claimed".into(),
            reward: Some(outcome.credit),
            streak: (outcome.streak_days > 0).then_some(outcome.streak_days),
            message: "签到成功".into(),
        },
        (None, Some(error)) => checkin::CheckinAccountRow {
            uid: result.uid.clone(),
            nickname,
            status: "error".into(),
            reward: None,
            streak: None,
            message: error.clone(),
        },
        _ => checkin::CheckinAccountRow {
            uid: result.uid.clone(),
            nickname,
            status: "unavailable".into(),
            reward: None,
            streak: None,
            message: "未返回结果".into(),
        },
    };
    let _ = state
        .checkin
        .merge_account_rows("workbuddy", vec![row], true)
        .await;
    if let (Some(outcome), Some(active_uid)) = (
        result.outcome.as_ref(),
        accounts.as_ref().and_then(|view| view.active_uid.as_ref()),
    ) {
        if active_uid == &result.uid {
            let _ = remember_checkin(state.inner(), Local::now(), outcome).await;
        }
    }
    Ok(result)
}

#[tauri::command]
async fn workbuddy_cloud_usages(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<Vec<relay::workbuddy::CloudAccountUsage>, String> {
    Ok(state.workbuddy.cloud_usages(force.unwrap_or(false)).await)
}

#[tauri::command]
async fn workbuddy_cloud_renew(
    state: State<'_, AppState>,
) -> Result<relay::workbuddy::CloudRenewReport, String> {
    Ok(state.workbuddy.cloud_renew_all().await)
}

async fn connect_workbuddy(
    state: &AppState,
    auth: Option<relay::workbuddy::WorkBuddyAuth>,
    profile: Option<(String, String)>,
) -> Result<serde_json::Value, String> {
    {
        let mut last_attempt = state.workbuddy_auto_attempt.lock().await;
        let replacing = auth.is_some() || !state.workbuddy.configured().await;
        match auth {
            Some(next) => match profile {
                Some((nickname, avatar_url)) => {
                    state
                        .workbuddy
                        .store_auth_profile(next, Some(&nickname), Some(&avatar_url))
                        .await
                }
                None => state.workbuddy.store_auth(next).await,
            },
            None => state.workbuddy.authorize().await,
        }
        .map_err(|e| e.to_string())?;
        *state.workbuddy_resume_error.lock().await = None;
        if replacing {
            *last_attempt = None;
        }
        state
            .config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "workbuddy") {
                    provider.enabled = true;
                    if replacing {
                        provider.last_checkin_at = None;
                        provider.last_workbuddy_checkin = None;
                    }
                }
            })
            .await?;
    }
    let models = state
        .workbuddy
        .models(false)
        .await
        .map_err(|e| format!("凭据已保存，但验证失败：{e}"))?;
    Ok(serde_json::json!({ "models": models.len() }))
}

/// Activate a prepared cloud account through the credential coordinator, then
/// apply the same provider settings as a regular login. The target is never
/// revalidated through an isolated client, which could race its token refresh.
async fn connect_workbuddy_switch(
    state: &AppState,
    target: relay::workbuddy::SwitchTarget,
) -> Result<serde_json::Value, String> {
    {
        let mut last_attempt = state.workbuddy_auto_attempt.lock().await;
        state
            .workbuddy
            .store_switch(target)
            .await
            .map_err(|e| e.to_string())?;
        *state.workbuddy_resume_error.lock().await = None;
        *last_attempt = None;
        state
            .config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "workbuddy") {
                    provider.enabled = true;
                    provider.last_checkin_at = None;
                    provider.last_workbuddy_checkin = None;
                }
            })
            .await?;
    }
    let models = state
        .workbuddy
        .models(false)
        .await
        .map_err(|e| format!("凭据已保存，但验证失败：{e}"))?;
    Ok(serde_json::json!({ "models": models.len() }))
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
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<Settings, String> {
    if let Some(target) = patch.auto_model.as_deref() {
        if !server::valid_auto_target(target) {
            return Err("请选择带供应商名称的模型。".into());
        }
    }
    let theme_changed = patch.theme.is_some();
    let lightweight_change = patch.lightweight;
    let settings = state
        .config
        .update(|cfg| {
            if let Some(target) = patch.auto_model {
                cfg.settings.auto_model = target;
            }
            if let Some(theme) = patch.theme {
                cfg.settings.theme = theme;
            }
            if let Some(effort) = patch.reasoning_effort {
                cfg.settings.reasoning_effort = effort;
            }
            if let Some(language) = patch.language {
                cfg.settings.language = language;
            }
            if let Some(launch) = patch.launch_at_startup {
                cfg.settings.launch_at_startup = launch;
            }
            if let Some(silent) = patch.silent_start {
                cfg.settings.silent_start = silent;
            }
            if let Some(lightweight) = patch.lightweight {
                cfg.settings.lightweight = lightweight;
            }
            cfg.settings.clone()
        })
        .await?;
    if theme_changed {
        sync_window_theme(&window, &settings.theme);
    }
    if let Some(enable) = lightweight_change {
        // Toggling lightweight mode from the settings page tears the window
        // down; only the transition into the mode can run from here.
        if enable && !lightweight_enabled() {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = run_on_main_thread_blocking(&handle, {
                    let handle = handle.clone();
                    move || enter_lightweight_inner(&handle)
                });
            });
        } else if !enable && lightweight_enabled() {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = run_on_main_thread_blocking(&handle, {
                    let handle = handle.clone();
                    move || leave_lightweight_inner(&handle)
                });
            });
        }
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
        legacy_scope: None,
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
    Ok(CreatedKey {
        item: view,
        key: secret,
    })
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
            if let Some(enabled) = patch.auto_switch {
                provider.auto_switch = enabled;
            }
            if let Some(options) = patch.options {
                provider.options = options;
            }
            if let Some(models) = patch.selected_models {
                provider.models_hidden = models.is_empty() && patch.models_hidden.unwrap_or(false);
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
    app.autolaunch()
        .is_enabled()
        .map_err(|error| error.to_string())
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

/// Process-wide lightweight-mode flag.
///
/// `true` means the backend runs alone: the main webview window is destroyed
/// (not merely hidden) so its renderer and WebView2 processes release their
/// memory. The relay, check-in scheduler, renewals and account monitors keep
/// running because they only depend on `AppState`.
static LIGHTWEIGHT: AtomicBool = AtomicBool::new(false);
/// The tray's "轻量化模式" check item, kept for check-state updates.
static LIGHTWEIGHT_ITEM: OnceLock<CheckMenuItem<tauri::Wry>> = OnceLock::new();

fn lightweight_enabled() -> bool {
    LIGHTWEIGHT.load(Ordering::Relaxed)
}

/// Marks lightweight mode on/off in memory and syncs the tray check mark.
fn apply_lightweight_flag(app: &tauri::AppHandle, enabled: bool) {
    LIGHTWEIGHT.store(enabled, Ordering::Relaxed);
    if let Some(item) = LIGHTWEIGHT_ITEM.get() {
        let _ = item.set_checked(enabled);
    }
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(if enabled {
            "A3Switch（轻量化模式）"
        } else {
            "A3Switch"
        }));
    }
}

/// Creates the main webview window from `tauri.conf.json` if it is absent.
fn ensure_main_window(app: &tauri::AppHandle) -> Result<(), String> {
    if app.get_webview_window("main").is_some() {
        return Ok(());
    }
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .cloned()
        .ok_or_else(|| "缺少主窗口配置。".to_string())?;
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)
        .map_err(|error| error.to_string())?
        .build()
        .map_err(|error| error.to_string())?;
    let _ = window.set_title("A3Switch");
    // Each HWND needs its own close-to-tray hook and saved theme.
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        close_to_tray::install(hwnd.0);
    }
    let theme = tauri::async_runtime::block_on(app.state::<AppState>().config.get())
        .settings
        .theme;
    sync_window_theme(&window, &theme);
    Ok(())
}

/// Shows the main window, creating it again when lightweight mode destroyed it.
///
/// Returns `true` when a new window had to be created (the renderer starts
/// from a fresh page in that case).
fn show_main_window(app: &tauri::AppHandle) -> bool {
    let mut created = false;
    if app.get_webview_window("main").is_none() {
        match ensure_main_window(app) {
            Ok(()) => created = true,
            Err(error) => {
                relay::log::write(&format!(
                    "lightweight: could not recreate main window: {error}"
                ));
                return false;
            }
        }
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        #[cfg(windows)]
        close_to_tray::ensure_visible();
    }
    created
}

/// Runs `task` on the Tauri main thread and waits for it to finish.
///
/// On the main thread the closure runs inline (Tauri's dispatcher handles
/// that); from a worker thread it is queued on the event loop.
fn run_on_main_thread_blocking<T: Send + 'static>(
    app: &tauri::AppHandle,
    task: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(task());
    })
    .map_err(|error| error.to_string())?;
    rx.recv().map_err(|error| error.to_string())
}

/// Background cadence for re-validating model catalogs. WorkBuddy's own cache
/// decides whether its TTL (or a promotion boundary) has passed, so this only
/// triggers a read-through; fresh snapshots cost no upstream request.
const CATALOG_REFRESH_INTERVAL: Duration = Duration::from_secs(120);

/// Startup warm-up and periodic background validation of both providers'
/// model/rate directories. Failures are logged and leave the previous
/// snapshots in place; neither blocks the other provider.
async fn refresh_catalogs_in_background(state: &AppState) {
    let trae = async {
        if !state.config.provider_enabled("trae").await {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(30), state.catalog.snapshot()).await {
            Ok(Ok(snapshot)) => relay::log::write(&format!(
                "trae catalog warm: {} models",
                snapshot.models.len()
            )),
            Ok(Err(error)) => relay::log::write(&format!(
                "trae catalog warm failed (serving previous snapshot if any): {}",
                error.message
            )),
            Err(_) => relay::log::write("trae catalog warm timed out"),
        }
    };
    let workbuddy = async {
        if !state.config.provider_enabled("workbuddy").await || !state.workbuddy.configured().await {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(30), state.workbuddy.models(false)).await {
            Ok(Ok(rows)) => relay::log::write(&format!("workbuddy catalog warm: {} models", rows.len())),
            Ok(Err(error)) => relay::log::write(&format!(
                "workbuddy catalog warm failed (serving previous snapshot if any): {error}"
            )),
            Err(_) => relay::log::write("workbuddy catalog warm timed out"),
        }
    };
    tokio::join!(trae, workbuddy);
}

/// Enters lightweight mode: the main window is destroyed so its webview
/// renderer exits. Backend tasks are untouched.
fn enter_lightweight_inner(app: &tauri::AppHandle) {
    if LIGHTWEIGHT.load(Ordering::Relaxed) && app.get_webview_window("main").is_none() {
        return;
    }
    apply_lightweight_flag(app, true);
    let history = app.state::<AppState>().activity.history.clone();
    tauri::async_runtime::spawn_blocking(move || history.release_cache());
    if let Some(window) = app.get_webview_window("main") {
        // `destroy` skips the close-to-tray interception in the native window
        // proc, which is what actually releases the webview processes.
        if let Err(error) = window.destroy() {
            relay::log::write(&format!(
                "lightweight: failed to destroy main window: {error}"
            ));
            let _ = window.hide();
        }
    }
}

/// Leaves lightweight mode: the window is recreated and brought to the front.
fn leave_lightweight_inner(app: &tauri::AppHandle) {
    apply_lightweight_flag(app, false);
    show_main_window(app);
}

fn show_main(app: &tauri::AppHandle) {
    show_main_window(app);
}

/// Toggles lightweight mode at the user's request: persists the setting,
/// then enters or leaves the mode on the main thread.
fn set_lightweight_mode(app: &tauri::AppHandle, enable: bool) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        let _ = state
            .config
            .update(|cfg| {
                cfg.settings.lightweight = enable;
            })
            .await;
        let _ = run_on_main_thread_blocking(&handle, {
            let handle = handle.clone();
            move || {
                if enable {
                    enter_lightweight_inner(&handle);
                } else {
                    leave_lightweight_inner(&handle);
                }
            }
        });
    });
}

/// Opens the main window from outside the webview (tray, second instance).
///
/// In lightweight mode this first leaves the mode and persists that choice,
/// so the next launch is not lightweight again by surprise. The window may
/// have to be rebuilt, which is why the work runs on the async runtime and
/// hops to the main thread for the window operations.
fn open_main_window(app: &tauri::AppHandle) {
    if !lightweight_enabled() {
        show_main(app);
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        let _ = state
            .config
            .update(|cfg| {
                cfg.settings.lightweight = false;
            })
            .await;
        let _ = run_on_main_thread_blocking(&handle, {
            let handle = handle.clone();
            move || leave_lightweight_inner(&handle)
        });
    });
}

#[cfg(windows)]
mod close_to_tray {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, GetForegroundWindow, GWLP_WNDPROC, IsIconic, IsWindowVisible, SC_CLOSE,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW, WM_CLOSE,
        WM_SYSCOMMAND, WNDPROC,
    };

    static OLD_WNDPROC: AtomicIsize = AtomicIsize::new(0);
    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

    /// Intercept `WM_CLOSE` / `SC_CLOSE` at the native window level and hide to tray.
    ///
    /// Tao 0.38 caches window flags (`VISIBLE`, `MINIMIZED`) and `apply_diff` returns
    /// early when `old ^ new` is empty (`window_state.rs:312-320`). If the cache is
    /// out of sync with the real HWND (e.g. the window was shown/hidden externally
    /// or via Win+D), `window.hide()` becomes a silent no-op while still reporting
    /// `Ok(())`. Handling close natively guarantees close-to-tray works regardless
    /// of Tao's cached flags or event handler state.
    unsafe extern "system" fn main_close_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let is_close_command =
            msg == WM_CLOSE || (msg == WM_SYSCOMMAND && (wparam & 0xFFF0) as u32 == SC_CLOSE);
        if is_close_command {
            unsafe {
                ShowWindow(hwnd, SW_HIDE);
            }
            return 0;
        }
        let prev = OLD_WNDPROC.load(Ordering::Relaxed);
        let prev_proc: WNDPROC = unsafe { std::mem::transmute(prev) };
        unsafe { CallWindowProcW(prev_proc, hwnd, msg, wparam, lparam) }
    }

    pub fn install(hwnd: HWND) {
        MAIN_HWND.store(hwnd as isize, Ordering::Relaxed);
        let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, main_close_proc as *const () as isize) };
        if prev != 0 {
            // A recreated main window has its own proc chain; the previous
            // value from the destroyed window is stale and must be replaced.
            OLD_WNDPROC.store(prev, Ordering::Relaxed);
        }
    }

    /// Force the window hidden even when Tao's cached `VISIBLE` flag says otherwise.
    pub fn hide_now() {
        let raw = MAIN_HWND.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                ShowWindow(raw as HWND, SW_HIDE);
            }
        }
    }

    /// Counterpart to native hiding: if Tao's cache made `window.show()` a no-op
    /// (or the window is iconic due to an external minimize), restore it directly.
    pub fn ensure_visible() {
        let raw = MAIN_HWND.load(Ordering::Relaxed);
        if raw == 0 {
            return;
        }
        let hwnd = raw as HWND;
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOW);
            }
            if GetForegroundWindow() != hwnd {
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    tauri::Builder::default()
        .manage(update::Updates::default())
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--background") {
                open_main_window(app);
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
                    api.prevent_close();
                    let _ = window.hide();
                    #[cfg(windows)]
                    close_to_tray::hide_now();
                }
            }
        })
        .setup(|app| {
            let config_dir = app.path().app_config_dir().unwrap_or_else(|_| {
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
            });
            let config = Arc::new(ConfigStore::load(&config_dir));
            // Transport failures otherwise reach the user as a bare
            // "disconnected" with nothing recorded on this side.
            relay::log::init(&config_dir);
            let snapshot = tauri::async_runtime::block_on(config.get());
            let auto_start = snapshot.relay.start_on_launch;
            let silent_start = snapshot.settings.silent_start;
            let lightweight_on = snapshot.settings.lightweight;
            let store = Arc::new(CredentialStore::with_config_dir(&config_dir));
            let gateway = Arc::new(Gateway::new(GatewayConfig::from_env()));
            let catalog = server::Catalog::new(gateway.clone(), store.clone());
            let workbuddy = Arc::new(WorkBuddy::new(&config_dir));
            let legacy_auto =
                tauri::async_runtime::block_on(workbuddy.cloud_auto_checkin_enabled());
            let checkin = checkin::CheckinManager::load(&config_dir, legacy_auto);
            let devices = virtual_device::VirtualDeviceManager::load(&config_dir);
            // Devices bound to Trae accounts that no longer exist (removed in
            // an earlier version or while the app was closed) are released at
            // startup so they become free spares again.
            {
                let view = tauri::async_runtime::block_on(store.cloud_accounts());
                let known: std::collections::HashSet<&str> =
                    view.accounts.iter().map(|a| a.uid.as_str()).collect();
                let stale: Vec<String> = tauri::async_runtime::block_on(devices.list())
                    .into_iter()
                    .filter(|d| d.state != "archived")
                    .filter_map(|d| d.bound_uid.clone())
                    .filter(|uid| !uid.is_empty() && !known.contains(uid.as_str()))
                    .collect();
                for uid in stale {
                    let released = tauri::async_runtime::block_on(devices.release_for_account(&uid));
                    if !released.is_empty() {
                        relay::log::write(&format!(
                            "startup released device(s) bound to removed Trae account {uid}: {}",
                            released.join(", ")
                        ));
                    }
                }
            }
            // Model requests (native v5, tool continuations, image upload,
            // raw chat, catalog, usage) present the device bound to the
            // account: virtual device identity instead of the host's.
            let machine_id = gateway.config.machine_id.clone();
            gateway.set_device_resolver(Arc::new(PoolDeviceResolver {
                devices: devices.clone_handle(),
                store: store.clone(),
                machine_id,
            }));
            let activity = relay::activity::Activity::with_dir(&config_dir);
            catalog.updates.get_or_init(|| activity.clone());
            workbuddy.updates.get_or_init(|| activity.clone());
            app.manage(AppState {
                config,
                activity,
                relay: Mutex::new(None),
                relay_key: Mutex::new(String::new()),
                store,
                gateway,
                trae_usage_cache: Mutex::new(HashMap::new()),
                catalog,
                workbuddy,
                workbuddy_auto_attempt: Mutex::new(None),
                checkin,
                workbuddy_resume_error: Mutex::new(None),
                devices,
                trae_checkin_lock: Mutex::new(()),
                trae_login: Arc::new(relay::oauth_login::LoginService::default()),
            });
            // Dedicated scheduler: startup detection plus a tick aligned to
            // every local midnight (and 60-second fallback for sleep/clock jumps).
            checkin::spawn_auto_scheduler(app.handle().clone());
            let open = MenuItem::with_id(app, "open", "打开 A3Switch", true, None::<&str>)?;
            let lightweight = CheckMenuItem::with_id(
                app,
                "lightweight",
                "轻量化模式",
                true,
                lightweight_on,
                None::<&str>,
            )?;
            let _ = LIGHTWEIGHT_ITEM.set(lightweight.clone());
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &lightweight, &quit])?;
            let tray = TrayIconBuilder::with_id("main")
                .tooltip("A3Switch")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    // Opening from the tray leaves lightweight mode: the
                    // setting is on only while the window is gone.
                    "open" => open_main_window(app),
                    "lightweight" => {
                        // Toggle: choosing it enters lightweight mode (window
                        // closed to tray as a backend service). Choosing it
                        // again, or "打开 A3Switch", restores the window.
                        let enable = !lightweight_enabled();
                        set_lightweight_mode(app, enable);
                    }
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
                        open_main_window(tray.app_handle());
                    }
                });
            let icon = app
                .default_window_icon()
                .ok_or("缺少 A3Switch 托盘图标。")?;
            tray.icon(icon.clone()).build(app)?;

            // Defer creation until after reading preferences. Lightweight startup
            // never launches WebView2, even briefly. Silent mode still preloads it.
            if lightweight_on {
                apply_lightweight_flag(app.handle(), true);
            } else {
                ensure_main_window(app.handle()).map_err(std::io::Error::other)?;
                if !silent_start && !std::env::args_os().any(|arg| arg == "--background") {
                    show_main(app.handle());
                }
            }

            // "Stay in the tray" only means something if the relay comes back
            // with it, so honour start_on_launch without waiting for a click.
            if auto_start {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    if let Err(error) = relay_start(state, None, None, None).await {
                        relay::log::write(&format!("relay auto-start failed: {error}"));
                    }
                });
            }
            // A slow account pool must not block the other provider or scheduled renewals.
            for provider in ["trae", "workbuddy"] {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    loop {
                        if let Err(error) = account_pool::monitor(&state, provider).await {
                            relay::log::write(&format!(
                                "{provider} automatic account switch failed: {error}"
                            ));
                        }
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                });
            }
            // WorkBuddy keeps checking while the app is in the tray, including after sleep.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let state = handle.state::<AppState>();
                loop {
                    if state.config.provider_enabled("workbuddy").await {
                        state.workbuddy.renew_if_due().await;
                    }
                    state.workbuddy.renew_cloud_if_due().await;
                    state.store.renew_cloud_if_due().await;
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                }
            });

            // Bypass-style catalog cache (read-through + TTL): warm both
            // providers at launch so the first model/rate read is a cache hit,
            // then keep them fresh in the background. WorkBuddy's loader only
            // calls upstream once its TTL (or a promotion boundary) has passed.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let state = handle.state::<AppState>();
                refresh_catalogs_in_background(state.inner()).await;
                loop {
                    tokio::time::sleep(CATALOG_REFRESH_INTERVAL).await;
                    let state = handle.state::<AppState>();
                    refresh_catalogs_in_background(state.inner()).await;
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            account_pool::pool_check,
            checkin::checkin_overview,
            checkin::checkin_set_auto,
            checkin::checkin_run,
            trae_checkin::virtual_devices_overview,
            trae_checkin::virtual_devices_create_spare,
            trae_checkin::virtual_devices_bind,
            trae_checkin::virtual_devices_rename,
            trae_checkin::virtual_devices_disable,
            trae_checkin::virtual_devices_enable,
            trae_checkin::virtual_devices_archive,
            trae_checkin::virtual_devices_restore,
            trae_checkin::virtual_devices_delete,
            trae_checkin::virtual_devices_assign_all,
            trae_checkin::virtual_devices_events,
            trae_checkin::trae_checkin_run,
            trae_checkin::trae_checkin_accounts,
            update::check_update,
            update::download_update,
            update::install_update,
            update::open_releases,
            update::open_external,
            update::open_update_folder,
            cc_switch::cc_switch_import,
            relay_status,
            relay_start,
            relay_activity,
            interaction_state,
            interaction_detail,
            interaction_clear,
            trajectory_get,
            test_model,
            relay_stop,
            model_directory,
            trae_cloud_accounts,
            trae_cloud_import,
            trae_cloud_prepare_add,
            trae_cloud_poll_add,
            trae_cloud_cancel_add,
            trae_cloud_oauth_begin,
            trae_cloud_oauth_poll,
            trae_cloud_oauth_cancel,
            trae_cloud_switch,
            trae_cloud_renew,
            trae_cloud_remove,
            trae_cloud_rename,
            trae_cloud_usages,
            credential_info,
            config_get,
            relay_prefs_update,
            settings_update,
            startup_status,
            startup_set,
            provider_usage,
            workbuddy_usage,
            workbuddy_authorize,
            workbuddy_login,
            workbuddy_cloud_accounts,
            workbuddy_cloud_login,
            workbuddy_cloud_switch,
            workbuddy_cloud_remove,
            workbuddy_cloud_rename,
            workbuddy_cloud_set_auto_renew,
            workbuddy_cloud_usages,
            workbuddy_cloud_checkin,
            workbuddy_cloud_renew,
            workbuddy_set_auth,
            keys_list,
            key_create,
            key_delete,
            providers_list,
            provider_update,
            app_info
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, event| {
            // Destroying the main window (lightweight mode) makes Tauri request
            // an exit because no window remains. The backend must stay alive
            // in that case; only an explicit "退出" (AppHandle::exit) or the
            // OS ending the session may terminate the process.
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                if lightweight_enabled() {
                    api.prevent_exit();
                }
            }
        });
}

fn main() {
    run();
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn trae_usage_reads_balance_summary() {
        let payload = serde_json::json!({
            "balance_summary": [{"total_balance": 1465.35, "total_quota": 2250}]
        });
        assert_eq!(trae_usage_summary(&payload), (Some(1465.35), Some(2250.0)));
        assert_eq!(
            trae_usage_summary(&serde_json::json!({"code": 401})),
            (None, None)
        );
    }
}

#[cfg(test)]
mod checkin_tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn saved_utc_checkin_is_compared_in_the_local_timezone() {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let now = tz.with_ymd_and_hms(2026, 12, 12, 0, 30, 0).unwrap();
        let mut provider = ProviderConfig {
            last_checkin_at: Some("2026-12-11T16:10:00+00:00".into()),
            ..Default::default()
        };
        assert!(checked_in_on(&provider, &now));
        provider.last_checkin_at = Some("2026-12-11T13:44:06+00:00".into());
        assert!(!checked_in_on(&provider, &now));
    }

    #[test]
    fn trae_checkin_error_reads_business_codes() {
        assert_eq!(trae_checkin_error(&serde_json::json!({"code": 0})), None);
        assert_eq!(trae_checkin_error(&serde_json::json!({"code": "0"})), None);
        assert_eq!(
            trae_checkin_error(&serde_json::json!({"code": 9095, "message": "本设备今日已签到"})),
            Some("本设备今日已签到".to_string())
        );
        assert_eq!(
            trae_checkin_error(&serde_json::json!({"code": 9074, "msg": "too many users"})),
            Some("too many users".to_string())
        );
        assert_eq!(
            trae_checkin_error(&serde_json::json!({"code": 9074})),
            Some("签到未成功，请稍后再试。".to_string())
        );
    }
}

#[cfg(test)]
mod oauth_login_device_tests {
    use super::*;

    #[tokio::test]
    async fn occupied_devices_are_refused_before_login_and_free_ones_accepted() {
        let dir = std::env::temp_dir().join(format!("a3-oauth-device-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let devices = virtual_device::VirtualDeviceManager::load(&dir);
        // 本机设备 (host row) is bound to uid-old.
        let host = devices.ensure_bound("uid-old").await.unwrap();
        // A free active spare.
        let spare = devices.create_unbound_with(None, Some("空闲一号")).await.unwrap();
        // An archived device.
        let archived = devices.create_unbound_with(None, Some("旧的")).await.unwrap();
        devices.archive(&archived.id, "测试").await.unwrap();

        let conflict = devices.bind_and_save(&spare.device_id, "uid-old", true, async {
            panic!("conflicting login must not replace credentials")
        }).await.unwrap_err();
        assert!(conflict.contains("已绑定"));
        let failed = devices.bind_and_save(&spare.device_id, "uid-new", true, async {
            Err("save failed".into())
        }).await.unwrap_err();
        assert_eq!(failed, "save failed");
        assert!(virtual_device::VirtualDeviceManager::load(&dir)
            .resolve(&spare.id).await.unwrap().bound_uid.is_none());

        // Selecting an occupied device is refused up front, naming the holder.
        let error = oauth_login_device(&devices, Some(&host.id)).await.unwrap_err();
        assert!(error.contains("已绑定"), "{error}");
        assert!(error.contains("uid-old"), "{error}");
        assert!(error.contains(&host.name), "{error}");
        // Disabled devices (held) and archived devices are refused too.
        devices.disable_for_account("uid-old", "暂时").await.unwrap();
        assert!(oauth_login_device(&devices, Some(&host.id)).await.is_err());
        let error = oauth_login_device(&devices, Some(&archived.id)).await.unwrap_err();
        assert!(error.contains("已归档"), "{error}");
        // A free device is accepted.
        let chosen = oauth_login_device(&devices, Some(&spare.id)).await.unwrap();
        assert_eq!(chosen.id, spare.id);
        // With no explicit choice the free device is picked, never the bound one.
        let chosen = oauth_login_device(&devices, None).await.unwrap();
        assert_eq!(chosen.id, spare.id);
        assert!(chosen.bound_uid.is_none());
        // With no free device at all a fresh one is created.
        devices.bind(&spare.id, "uid-second").await.unwrap();
        let chosen = oauth_login_device(&devices, None).await.unwrap();
        assert!(chosen.bound_uid.is_none());
        assert_ne!(chosen.id, spare.id);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
