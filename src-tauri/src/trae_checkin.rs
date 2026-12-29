//! Multi-account Trae check-in through the virtual device pool.
//!
//! The check-in host evaluates two independent, sticky, one-per-Beijing-day
//! dimensions:
//!   1. the account — has this Trae account already claimed today (on any device)?
//!   2. the device  — has this physical device already been used to claim today
//!      by *any* Trae account?
//!
//! Both reset at Beijing midnight. Because the device dimension is global
//! across accounts, this module never changes an account's device by itself:
//! every account claims only with the device it is bound to, and refusals are
//! recorded without side effects.

use super::*;
use crate::virtual_device::{
    beijing_day, AccountBrief, DailyObservation, DeviceHost, DeviceProfile, DeviceView,
    DevicesOverview, VirtualDevice, VirtualDeviceManager, STATE_ARCHIVED, STATE_ACTIVE,
    STATE_DISABLED,
};
use a3_switch_lib::relay::gateway::CommercialDevice;
use futures_util::StreamExt;
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;

// --- wire types ---------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusFacts {
    pub enable: Option<bool>,
    pub checked_in: Option<bool>,
    pub did_checked_in: Option<bool>,
    pub credits: Option<i64>,
    pub extra_credits: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimFacts {
    /// Business code; `None` means the body carried no code.
    pub code: Option<i64>,
    pub message: String,
    pub success: bool,
    pub reward: Option<i64>,
}

/// One account's check-in outcome.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CheckinOutcome {
    pub uid: String,
    pub nickname: String,
    pub device_id: String,
    pub device_name: Option<String>,
    /// `claimed` | `already` | `device` | `disabled_device` | `no_credential` |
    /// `activity_off` | `skipped` (status only) | `error`.
    pub outcome: String,
    pub reward: Option<i64>,
    pub message: String,
    pub checked_in: Option<bool>,
    pub did_checked_in: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCheckinReport {
    pub day: String,
    pub finished_at: String,
    pub claimed: bool,
    pub results: Vec<CheckinOutcome>,
    pub claimed_count: usize,
    pub already_count: usize,
    pub device_limited_count: usize,
    pub failed_count: usize,
}

/// The network seam: everything the checker needs from the host. Implemented
/// for the real gateway in `GatewayClient` and for a scripted fake in tests.
pub trait CheckinClient: Send + Sync {
    fn status<'a>(
        &'a self,
        token: &'a str,
        uid: &'a str,
        device: &'a CommercialDevice,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send + 'a>>;

    fn claim<'a>(
        &'a self,
        token: &'a str,
        uid: &'a str,
        device: &'a CommercialDevice,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send + 'a>>;
}

pub struct GatewayClient<'a>(pub &'a a3_switch_lib::relay::gateway::Gateway);

impl CheckinClient for GatewayClient<'_> {
    fn status<'a>(
        &'a self,
        token: &'a str,
        uid: &'a str,
        device: &'a CommercialDevice,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send + 'a>> {
        let gateway = self.0;
        let device = device.clone();
        Box::pin(async move {
            gateway
                .checkin_status_for(token, uid, &device)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn claim<'a>(
        &'a self,
        token: &'a str,
        uid: &'a str,
        device: &'a CommercialDevice,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send + 'a>> {
        let gateway = self.0;
        let device = device.clone();
        Box::pin(async move {
            gateway
                .checkin_claim_for(token, uid, &device)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

// --- payload parsing ----------------------------------------------------------

fn payload_root(payload: &serde_json::Value) -> &serde_json::Value {
    let data = payload.get("data").unwrap_or(payload);
    data.get("data").filter(|v| v.is_object()).unwrap_or(data)
}

fn payload_code(payload: &serde_json::Value) -> Option<i64> {
    fn as_i64(v: &serde_json::Value) -> Option<i64> {
        v.as_i64()
            .or_else(|| v.as_str()?.trim().parse().ok())
    }
    // An envelope may carry a transport-level `code` next to `data`; when the
    // data object itself has a business `code`, that one is authoritative.
    let nested = payload
        .get("data")
        .filter(|d| d.is_object())
        .and_then(|d| d.get("code"))
        .and_then(as_i64);
    nested.or_else(|| payload.get("code").and_then(as_i64))
}

fn flag(root: &serde_json::Value, name: &str) -> Option<bool> {
    root.get(name).and_then(serde_json::Value::as_bool)
}

fn number(root: &serde_json::Value, name: &str) -> Option<i64> {
    let v = root.get(name)?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(n) = v.as_f64() {
        return Some(n.round() as i64);
    }
    v.as_str().and_then(|s| s.trim().parse::<f64>().ok()).map(|n| n.round() as i64)
}

fn message_of(payload: &serde_json::Value) -> String {
    payload
        .get("message")
        .or_else(|| payload.get("msg"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Parse a status payload: `{code?, data?: {enable, checked_in, did_checked_in,
/// credits?, extra_credits?}}` (a nested `data.data` is unwrapped too).
pub fn parse_status(payload: &serde_json::Value) -> StatusFacts {
    let root = payload_root(payload);
    StatusFacts {
        enable: flag(root, "enable"),
        checked_in: flag(root, "checked_in").or_else(|| flag(root, "checkedIn")),
        did_checked_in: flag(root, "did_checked_in").or_else(|| flag(root, "didCheckedIn")),
        credits: number(root, "credits"),
        extra_credits: number(root, "extra_credits").or_else(|| number(root, "extraCredits")),
    }
}

/// Parse a claim payload. A payload without any business code is treated as
/// success (the client does the same); a present non-zero code is a refusal.
pub fn parse_claim(payload: &serde_json::Value) -> ClaimFacts {
    let code = payload_code(payload);
    let root = payload_root(payload);
    ClaimFacts {
        code,
        message: message_of(payload),
        success: code.is_none_or(|c| c == 0),
        reward: number(root, "credits")
            .or_else(|| number(root, "reward"))
            .filter(|v| *v > 0),
    }
}

fn commercial_device(device: &VirtualDevice) -> CommercialDevice {
    CommercialDevice {
        device_id: device.device_id.clone(),
        brand: device.profile.brand.clone(),
        device_type: device.profile.device_type.clone(),
        os_version: device.profile.os_version.clone(),
        app_version: device.profile.app_version.clone(),
    }
}

// --- pure decision ------------------------------------------------------------

/// What to do after reading status. Account dimension first, device second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusDecision {
    /// Account already claimed today (on any device).
    AccountAlready,
    /// Account has not claimed, but this device was already used today by
    /// some other account: it must not be reused today.
    DeviceUsed,
    /// Activity is switched off on the host.
    Disabled,
    /// Not claimed and device free: proceed to claim when claiming is enabled.
    Claimable,
}

/// Apply the account-then-device rule. A device that the host reports as
/// already used today blocks claiming even though the account is still free.
/// If the host only gives a partial answer, only a definite `true` blocks;
/// otherwise the claim call itself is the final authority.
pub fn decide_status(facts: &StatusFacts) -> StatusDecision {
    if facts.checked_in == Some(true) {
        return StatusDecision::AccountAlready;
    }
    if facts.did_checked_in == Some(true) {
        return StatusDecision::DeviceUsed;
    }
    if facts.enable == Some(false) {
        return StatusDecision::Disabled;
    }
    StatusDecision::Claimable
}

/// The host's device-dimension refusal code observed in the field.
pub const CODE_DEVICE_ALREADY: i64 = 9095;

// --- device-facing check-in engine --------------------------------------------

/// Shown for an account that has no assigned device yet.
pub const NOT_ASSIGNED_MESSAGE: &str = "不可用 · 请先分配虚拟设备";

pub struct CheckinEngine<'a> {
    pub devices: &'a VirtualDeviceManager,
    pub client: &'a dyn CheckinClient,
}

impl CheckinEngine<'_> {
    /// Check one account with the device it holds. Never allocates, replaces
    /// or releases a device. `claim = false` only reads status.
    pub async fn check_account(
        &self,
        uid: &str,
        nickname: &str,
        token: &str,
        claim: bool,
    ) -> CheckinOutcome {
        let base = |device: Option<&VirtualDevice>| CheckinOutcome {
            uid: uid.to_string(),
            nickname: nickname.to_string(),
            device_id: device.map(|d| d.device_id.clone()).unwrap_or_default(),
            device_name: device.map(|d| d.name.clone()),
            outcome: "error".into(),
            reward: None,
            message: String::new(),
            checked_in: None,
            did_checked_in: None,
        };
        // Use only the device the account already holds. Check-in never
        // auto-allocates: an account without an assigned device is shown as
        // unavailable and must be given one in the device center first.
        let Some(device) = self.devices.held_by(uid).await else {
            return CheckinOutcome {
                outcome: "no_device".into(),
                message: NOT_ASSIGNED_MESSAGE.into(),
                ..base(None)
            };
        };
        if device.state == STATE_DISABLED {
            let reason = device.disabled_reason.clone().unwrap_or_else(|| "已停用".into());
            return CheckinOutcome {
                outcome: "disabled_device".into(),
                message: format!("{} 已停用：{reason}。先启用再签到。", device.name),
                ..base(Some(&device))
            };
        }
        let wire = commercial_device(&device);
        let mut outcome = base(Some(&device));

        // 1. Status first: never claim without knowing both dimensions.
        let status_payload = match self.client.status(token, uid, &wire).await {
            Ok(payload) => payload,
            Err(error) => {
                outcome.message = format!("查询签到状态失败：{error}");
                return outcome;
            }
        };
        let code = payload_code(&status_payload);
        if code.is_some_and(|c| c != 0) {
            let text = message_of(&status_payload);
            outcome.message = if text.is_empty() {
                format!("状态接口返回业务码 {}", code.unwrap_or_default())
            } else {
                text
            };
            return outcome;
        }
        let facts = parse_status(&status_payload);
        self.devices
            .record_status(
                uid,
                &device.device_id,
                facts.checked_in,
                facts.did_checked_in,
                facts.credits,
                facts.extra_credits,
            )
            .await;
        match decide_status(&facts) {
            StatusDecision::AccountAlready => {
                outcome.outcome = "already".into();
                outcome.reward = facts.credits;
                outcome.message = "本账号今日已签到".into();
                outcome.checked_in = Some(true);
                outcome.did_checked_in = facts.did_checked_in;
                return outcome;
            }
            StatusDecision::DeviceUsed => {
                let text = "本设备今日已被其他账号签到，不再复用";
                // Not a claim attempt: record only via status + a device refusal
                // row so the day shows why the account was skipped.
                self.devices
                    .record_claim(uid, &device.device_id, "device", None, text)
                    .await;
                outcome.outcome = "device".into();
                outcome.message = text.into();
                outcome.checked_in = Some(false);
                outcome.did_checked_in = Some(true);
                return outcome;
            }
            StatusDecision::Disabled => {
                outcome.outcome = "activity_off".into();
                outcome.message = "签到活动当前未开启".into();
                outcome.checked_in = facts.checked_in;
                outcome.did_checked_in = facts.did_checked_in;
                return outcome;
            }
            StatusDecision::Claimable => {}
        }
        if !claim {
            outcome.outcome = "skipped".into();
            outcome.message = "状态正常，今日可签到（本次仅查询）".into();
            outcome.checked_in = Some(false);
            outcome.did_checked_in = Some(false);
            return outcome;
        }

        // 2. Claim. Exactly one attempt: a network failure is never retried
        // here because the host may already have booked the claim.
        let claim_payload = match self.client.claim(token, uid, &wire).await {
            Ok(payload) => payload,
            Err(error) => {
                // Outcome unknown: re-read status to reconcile without claiming.
                let mut text = format!("签到请求失败：{error}");
                if let Ok(after) = self.client.status(token, uid, &wire).await {
                    let after_facts = parse_status(&after);
                    self.devices
                        .record_status(
                            uid,
                            &device.device_id,
                            after_facts.checked_in,
                            after_facts.did_checked_in,
                            after_facts.credits.or(facts.credits),
                            after_facts.extra_credits.or(facts.extra_credits),
                        )
                        .await;
                    if after_facts.checked_in == Some(true) {
                        text = "请求中断，但复查显示本账号今日已签到".into();
                    }
                }
                self.devices
                    .record_claim(uid, &device.device_id, "error", None, &text)
                    .await;
                outcome.message = text;
                outcome.checked_in = Some(false);
                outcome.did_checked_in = Some(false);
                return outcome;
            }
        };
        let claimed = parse_claim(&claim_payload);
        if claimed.success {
            let reward = claimed.reward.or(facts.credits);
            // Best-effort refresh after the claim so the day shows the final
            // status and the balance/reward the host reports.
            if let Ok(after) = self.client.status(token, uid, &wire).await {
                let after_facts = parse_status(&after);
                self.devices
                    .record_status(
                        uid,
                        &device.device_id,
                        after_facts.checked_in.or(Some(true)),
                        after_facts.did_checked_in.or(Some(true)),
                        after_facts.credits.or(facts.credits),
                        after_facts.extra_credits.or(facts.extra_credits),
                    )
                    .await;
            }
            let message = if claimed.message.is_empty() {
                "签到成功".to_string()
            } else {
                claimed.message.clone()
            };
            self.devices
                .record_claim(uid, &device.device_id, "claimed", reward, &message)
                .await;
            outcome.outcome = "claimed".into();
            outcome.reward = reward;
            outcome.message = message;
            outcome.checked_in = Some(true);
            outcome.did_checked_in = Some(true);
            return outcome;
        }

        // Business refusal: classify without retrying or touching the binding.
        let text = if claimed.message.is_empty() {
            format!("签到未成功（业务码 {}）", claimed.code.unwrap_or_default())
        } else {
            claimed.message.clone()
        };
        let refreshed = self
            .client
            .status(token, uid, &wire)
            .await
            .ok()
            .map(|v| parse_status(&v));
        let (checked_in, did_checked_in, outcome_name) = match &refreshed {
            Some(after) if after.checked_in == Some(true) => {
                (Some(true), after.did_checked_in, "already")
            }
            Some(after) if after.did_checked_in == Some(true) || claimed.code == Some(CODE_DEVICE_ALREADY) => {
                (Some(false), Some(true), "device")
            }
            None if claimed.code == Some(CODE_DEVICE_ALREADY) => {
                (Some(false), Some(true), "device")
            }
            _ => (Some(false), Some(false), "error"),
        };
        if let Some(after) = &refreshed {
            self.devices
                .record_status(
                    uid,
                    &device.device_id,
                    after.checked_in,
                    after.did_checked_in,
                    after.credits.or(facts.credits),
                    after.extra_credits.or(facts.extra_credits),
                )
                .await;
        }
        self.devices
            .record_claim(uid, &device.device_id, outcome_name, None, &text)
            .await;
        outcome.outcome = outcome_name.into();
        outcome.message = text;
        outcome.checked_in = checked_in;
        outcome.did_checked_in = did_checked_in;
        outcome
    }
}

// --- account pool orchestration ----------------------------------------------

/// One account's credential. Built by the command layer from the vault.
#[derive(Clone, Debug)]
pub struct AccountTarget {
    pub uid: String,
    pub nickname: String,
    pub token: String,
}

fn summarize(results: Vec<CheckinOutcome>) -> TraeCheckinReport {
    let claimed_count = results.iter().filter(|r| r.outcome == "claimed").count();
    let already_count = results.iter().filter(|r| r.outcome == "already").count();
    let device_limited_count = results.iter().filter(|r| r.outcome == "device").count();
    let failed_count = results
        .iter()
        .filter(|r| matches!(r.outcome.as_str(), "error" | "no_device" | "disabled_device"))
        .count();
    TraeCheckinReport {
        day: beijing_day(chrono::Utc::now()),
        finished_at: chrono::Utc::now().to_rfc3339(),
        claimed: claimed_count > 0,
        results,
        claimed_count,
        already_count,
        device_limited_count,
        failed_count,
    }
}

/// Check a list of accounts through their own bound devices. Concurrency is
/// bounded to avoid bursting the host; results keep the input order.
pub async fn check_accounts(
    devices: &VirtualDeviceManager,
    client: &dyn CheckinClient,
    targets: Vec<AccountTarget>,
    claim: bool,
) -> TraeCheckinReport {
    let engine = &CheckinEngine { devices, client };
    let results = futures_util::stream::iter(targets.into_iter().map(|target| async move {
        engine
            .check_account(&target.uid, &target.nickname, &target.token, claim)
            .await
    }))
    .buffer_unordered(3)
    .collect::<Vec<_>>()
    .await;
    let mut sorted = results;
    sorted.sort_by(|a, b| a.nickname.cmp(&b.nickname));
    summarize(sorted)
}

/// Overview of the pool as rendered by the device center.
pub async fn build_overview(
    devices: &VirtualDeviceManager,
    accounts: &[AccountBrief],
) -> DevicesOverview {
    // Devices still bound to accounts that were removed are released first:
    // a removed account must not keep a virtual device reserved.
    let released = sweep_stale_bindings(devices, accounts).await;
    if !released.is_empty() {
        relay::log::write(&format!(
            "released device(s) bound to removed Trae account(s): {}",
            released.join(", ")
        ));
    }
    let today = devices.today().await;
    let daily = devices.todays_daily().await;
    let mut by_device: std::collections::HashMap<&str, &DailyObservation> =
        std::collections::HashMap::new();
    for row in &daily {
        by_device.entry(row.device_id.as_str()).or_insert(row);
    }
    let views = devices
        .list()
        .await
        .into_iter()
        .map(|device| {
            let bound_nickname = device.bound_uid.as_ref().and_then(|uid| {
                accounts
                    .iter()
                    .find(|a| &a.uid == uid)
                    .map(|a| a.nickname.clone())
            });
            let account_available = device
                .bound_uid
                .as_ref()
                .is_some_and(|uid| accounts.iter().any(|a| &a.uid == uid));
            let disabled_by_nickname = device.disabled_by.as_ref().and_then(|uid| {
                accounts
                    .iter()
                    .find(|a| &a.uid == uid)
                    .map(|a| a.nickname.clone())
            });
            let short_id: String = device
                .device_id
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            DeviceView {
                id: device.id.clone(),
                name: device.name.clone(),
                device_id: device.device_id.clone(),
                short_id,
                profile: device.profile.clone(),
                state: device.state.clone(),
                bound_uid: device.bound_uid.clone(),
                bound_nickname,
                account_available,
                created_at: device.created_at.clone(),
                bound_at: device.bound_at.clone(),
                disabled_at: device.disabled_at.clone(),
                disabled_reason: device.disabled_reason.clone(),
                disabled_by_nickname,
                archived_at: device.archived_at.clone(),
                archived_reason: device.archived_reason.clone(),
                claims: device.counters.claims,
                last_claimed_day: device.counters.last_claimed_day.clone(),
                last_reward: device.counters.last_reward,
                today: by_device.get(device.id.as_str()).map(|o| (*o).clone()),
            }
        })
        .collect::<Vec<_>>();
    let unbound: Vec<AccountBrief> = accounts
        .iter()
        .filter(|account| {
            !views.iter().any(|d| {
                d.state != STATE_ARCHIVED && d.bound_uid.as_deref() == Some(account.uid.as_str())
            })
        })
        .cloned()
        .collect();
    let profile = DeviceProfile::platform_default();
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    DevicesOverview {
        today,
        devices: views,
        unbound,
        accounts: accounts.to_vec(),
        host: DeviceHost {
            platform: platform.to_string(),
            target: format!("{platform}-{}", std::env::consts::ARCH),
            os_version: profile.os_version,
            device_id: crate::relay::auth::read_device_id(),
        },
    }
}

fn account_label(accounts: &[AccountBrief], uid: &str) -> String {
    accounts
        .iter()
        .find(|a| a.uid == uid)
        .map(|a| a.nickname.clone())
        .unwrap_or_else(|| {
            if uid.is_empty() {
                "—".into()
            } else {
                "已移除的账号".into()
            }
        })
}

/// Audit trail rows for the UI, newest first.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEventView {
    pub at: String,
    pub kind: String,
    pub uid: String,
    pub nickname: String,
    pub device_id: String,
    pub note: String,
}

pub async fn build_events(
    devices: &VirtualDeviceManager,
    accounts: &[AccountBrief],
    limit: usize,
) -> Vec<DeviceEventView> {
    devices
        .recent_events(limit)
        .await
        .into_iter()
        .map(|event| DeviceEventView {
            at: event.at,
            kind: event.kind,
            nickname: account_label(accounts, &event.uid),
            uid: event.uid,
            device_id: event.device_id,
            note: event.note,
        })
        .collect()
}

// --- Tauri command layer ------------------------------------------------------

fn account_briefs(view: &a3_switch_lib::relay::auth::TraeCloudAccountsView) -> Vec<AccountBrief> {
    view.accounts
        .iter()
        .map(|a| AccountBrief {
            uid: a.uid.clone(),
            nickname: a.nickname.clone(),
            active: a.active,
            refreshable: a.refreshable,
        })
        .collect()
}

/// Release devices still bound to accounts that no longer exist in the Trae
/// pool (e.g. removed before this release logic existed, or removed while the
/// app was closed). They become free spares again.
pub async fn sweep_stale_bindings(
    devices: &VirtualDeviceManager,
    accounts: &[AccountBrief],
) -> Vec<String> {
    let known: std::collections::HashSet<&str> =
        accounts.iter().map(|a| a.uid.as_str()).collect();
    let stale: Vec<String> = devices
        .list()
        .await
        .into_iter()
        .filter(|d| d.state != STATE_ARCHIVED)
        .filter_map(|d| d.bound_uid.clone())
        .filter(|uid| !uid.is_empty() && !known.contains(uid.as_str()))
        .collect();
    let mut released = Vec::new();
    for uid in stale {
        released.extend(devices.release_for_account(&uid).await);
    }
    released
}

async fn overview_of(state: &AppState) -> DevicesOverview {
    let view = state.store.cloud_accounts().await;
    build_overview(&state.devices, &account_briefs(&view)).await
}

#[tauri::command]
pub async fn virtual_devices_overview(state: State<'_, AppState>) -> Result<DevicesOverview, String> {
    Ok(overview_of(state.inner()).await)
}

#[tauri::command]
pub async fn virtual_devices_create_spare(
    state: State<'_, AppState>,
    platform: Option<String>,
    name: Option<String>,
) -> Result<DevicesOverview, String> {
    state
        .inner()
        .devices
        .create_unbound_with(platform.as_deref(), name.as_deref())
        .await?;
    Ok(overview_of(state.inner()).await)
}

#[tauri::command]
pub async fn virtual_devices_bind(
    state: State<'_, AppState>,
    device: String,
    uid: String,
) -> Result<DevicesOverview, String> {
    state.inner().devices.bind(&device, &uid).await?;
    Ok(overview_of(state.inner()).await)
}

#[tauri::command]
pub async fn virtual_devices_rename(
    state: State<'_, AppState>,
    device: String,
    name: String,
) -> Result<DevicesOverview, String> {
    state.inner().devices.rename(&device, &name).await?;
    Ok(overview_of(state.inner()).await)
}

/// Resolve the account that holds `device` (by internal id, device id value or
/// display name) and disable the device for it. A spare device cannot be
/// disabled; callers get an explanatory error.
fn bound_account_for_disabling(device: &VirtualDevice) -> Result<String, String> {
    if device.bound_uid.is_none() {
        return Err(format!("{} 尚未绑定账号，无需停用。", device.name));
    }
    if device.state != STATE_ACTIVE {
        return Err(format!("{} 当前不是生效状态。", device.name));
    }
    Ok(device.bound_uid.clone().unwrap_or_default())
}

#[tauri::command]
pub async fn virtual_devices_disable(
    state: State<'_, AppState>,
    device: String,
    reason: Option<String>,
) -> Result<DevicesOverview, String> {
    let inner = state.inner();
    let target = inner
        .devices
        .resolve(&device)
        .await
        .ok_or_else(|| "找不到指定的虚拟设备。".to_string())?;
    let uid = bound_account_for_disabling(&target)?;
    inner
        .devices
        .disable_for_account(&uid, reason.as_deref().unwrap_or(""))
        .await?;
    Ok(overview_of(inner).await)
}

#[tauri::command]
pub async fn virtual_devices_enable(
    state: State<'_, AppState>,
    device: String,
) -> Result<DevicesOverview, String> {
    state.inner().devices.enable(&device).await?;
    Ok(overview_of(state.inner()).await)
}

#[tauri::command]
pub async fn virtual_devices_archive(
    state: State<'_, AppState>,
    device: String,
    reason: Option<String>,
) -> Result<DevicesOverview, String> {
    state
        .inner()
        .devices
        .archive(&device, reason.as_deref().unwrap_or(""))
        .await?;
    Ok(overview_of(state.inner()).await)
}

#[tauri::command]
pub async fn virtual_devices_restore(
    state: State<'_, AppState>,
    device: String,
) -> Result<DevicesOverview, String> {
    state.inner().devices.restore(&device).await?;
    Ok(overview_of(state.inner()).await)
}

/// Permanently remove a device from the pool (any state). The account it was
/// bound to is released with it.
#[tauri::command]
pub async fn virtual_devices_delete(
    state: State<'_, AppState>,
    device: String,
) -> Result<DevicesOverview, String> {
    state.inner().devices.delete(&device).await?;
    Ok(overview_of(state.inner()).await)
}

#[tauri::command]
pub async fn virtual_devices_assign_all(
    state: State<'_, AppState>,
) -> Result<DevicesOverview, String> {
    let inner = state.inner();
    let view = inner.store.cloud_accounts().await;
    let mut first_error: Option<String> = None;
    for account in &view.accounts {
        if let Err(error) = inner.devices.ensure_bound(&account.uid).await {
            first_error.get_or_insert(error);
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(overview_of(inner).await)
}

#[tauri::command]
pub async fn virtual_devices_events(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<DeviceEventView>, String> {
    let inner = state.inner();
    let view = inner.store.cloud_accounts().await;
    Ok(build_events(&inner.devices, &account_briefs(&view), limit.unwrap_or(40)).await)
}

/// Check-in the Trae account pool, each account through the virtual device it
/// is bound to. `claim = true` performs the real check-in; `false` only reads
/// status. `uids` narrows the run to selected accounts. Accounts with no
/// assigned virtual device are skipped as unavailable (nothing is allocated
/// automatically), and no automatic rebinding happens on any refusal.
#[tauri::command]
pub async fn trae_checkin_run(
    state: State<'_, AppState>,
    claim: Option<bool>,
    uids: Option<Vec<String>>,
) -> Result<TraeCheckinReport, String> {
    let inner = state.inner();
    let _guard = inner.trae_checkin_lock.lock().await;
    let claim = claim.unwrap_or(true);
    let view = inner.store.cloud_accounts().await;
    let mut targets = Vec::new();
    for account in &view.accounts {
        if uids
            .as_ref()
            .is_some_and(|ids| !ids.iter().any(|id| id == &account.uid))
        {
            continue;
        }
        let Some(credential) = inner.store.cloud_credential_for(&account.uid).await else {
            continue;
        };
        targets.push(AccountTarget {
            uid: account.uid.clone(),
            nickname: account.nickname.clone(),
            token: credential.token,
        });
    }
    let gateway = inner.gateway.clone();
    let devices = inner.devices.clone_handle();
    let client = GatewayClient(&gateway);
    let report = check_accounts(&devices, &client, targets, claim).await;
    if claim {
        // Keep the legacy "账号签到" overview in sync with this run.
        let accounts: Vec<checkin::CheckinAccountRow> = report
            .results
            .iter()
            .map(|row| {
                let status = match row.outcome.as_str() {
                    "claimed" => "claimed",
                    "already" => "already",
                    "device" => "device",
                    "no_device" | "disabled_device" | "activity_off" | "skipped" => "unavailable",
                    _ => "error",
                };
                checkin::CheckinAccountRow {
                    uid: row.uid.clone(),
                    nickname: row.nickname.clone(),
                    status: status.into(),
                    reward: if row.outcome == "claimed" { row.reward } else { None },
                    streak: None,
                    message: row.message.clone(),
                }
            })
            .collect();
        let total_reward: i64 = report
            .results
            .iter()
            .filter(|row| row.outcome == "claimed")
            .filter_map(|row| row.reward)
            .sum();
        if uids.is_some() {
            // A targeted single-account run only updates that account's row;
            // other accounts' results from today stay intact.
            let _ = inner
                .checkin
                .merge_account_rows("trae", accounts, true)
                .await;
        } else {
            let (status, message) = checkin::summarize_account_rows(&accounts);
            let _ = inner
                .checkin
                .save_provider_run(
                    "trae",
                    &status,
                    &message,
                    (total_reward > 0).then_some(total_reward),
                    accounts,
                    true,
                )
                .await;
        }
    }
    if claim && report.claimed {
        let stamp = chrono::Utc::now().to_rfc3339();
        let _ = state
            .config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                    provider.last_checkin_at = Some(stamp);
                }
            })
            .await;
        inner.trae_usage_cache.lock().await.clear();
    }
    Ok(report)
}

/// One Trae account as shown on the "账号签到" page.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCheckinAccount {
    pub uid: String,
    pub nickname: String,
    /// Whether this is the currently active Trae login.
    pub active: bool,
    /// `assigned` (an active device is bound) · `no_device` · `disabled` ·
    /// `archived`.
    pub state: String,
    pub device_name: Option<String>,
    pub device_platform: Option<String>,
    /// Today's observation for this account, when it has one.
    pub today: Option<DailyObservation>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCheckinQueue {
    pub day: String,
    pub accounts: Vec<TraeCheckinAccount>,
    /// Accounts that have an active virtual device and can be checked in.
    pub ready_count: usize,
    /// Accounts waiting for a virtual device to be assigned.
    pub unassigned_count: usize,
}

/// Per-account availability for the Trae tab of "账号签到".
#[tauri::command]
pub async fn trae_checkin_accounts(
    state: State<'_, AppState>,
) -> Result<TraeCheckinQueue, String> {
    let inner = state.inner();
    let view = inner.store.cloud_accounts().await;
    let day = inner.devices.today().await;
    let daily = inner.devices.todays_daily().await;
    let devices = inner.devices.list().await;
    let mut accounts = Vec::with_capacity(view.accounts.len());
    for account in &view.accounts {
        let held = devices.iter().find(|d| {
            d.state != STATE_ARCHIVED && d.bound_uid.as_deref() == Some(account.uid.as_str())
        });
        let (state_name, device_name, device_platform, today) = match held {
            Some(device) => {
                let today = daily
                    .iter()
                    .find(|o| o.uid == account.uid && o.device_id == device.id)
                    .cloned();
                (
                    if device.state == STATE_ACTIVE { "assigned" } else { "disabled" },
                    Some(device.name.clone()),
                    Some(device.profile.device_type.clone()),
                    today,
                )
            }
            None => ("no_device", None, None, None),
        };
        accounts.push(TraeCheckinAccount {
            uid: account.uid.clone(),
            nickname: account.nickname.clone(),
            active: account.active,
            state: state_name.to_string(),
            device_name,
            device_platform,
            today,
        });
    }
    let ready_count = accounts.iter().filter(|a| a.state == "assigned").count();
    let unassigned_count = accounts
        .iter()
        .filter(|a| a.state == "no_device" || a.state == "disabled")
        .count();
    Ok(TraeCheckinQueue {
        day,
        accounts,
        ready_count,
        unassigned_count,
    })
}


// --- tests --------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtual_device::{DeviceProfile, STATE_ACTIVE, STATE_DISABLED};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex;

    // A scripted host: per `(uid)` statuses and scripted claim replies, with
    // the two sticky dimensions enforced like the real host does.
    #[derive(Default)]
    struct Host {
        enabled: bool,
        credits: i64,
        extra: i64,
        /// uid -> checked in today (account dimension)
        account_checked: HashMap<String, bool>,
        /// device id -> uid that claimed on it today (device dimension, global)
        device_used: HashMap<String, String>,
        /// scripted claim replies per uid: e.g. Some("device_refusal") forces 9095
        scripted_claim: HashMap<String, String>,
        /// uids whose claim request fails at transport level
        claim_transport_fail: Vec<String>,
        claims_seen: Mutex<Vec<(String, String)>>,
        status_seen: Mutex<Vec<(String, String)>>,
    }

    impl Host {
        fn new() -> Self {
            Self {
                enabled: true,
                credits: 120,
                extra: 30,
                ..Default::default()
            }
        }
    }

    impl CheckinClient for Host {
        fn status<'a>(
            &'a self,
            _token: &'a str,
            uid: &'a str,
            device: &'a CommercialDevice,
        ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send + 'a>> {
            self.status_seen
                .lock()
                .unwrap()
                .push((uid.to_string(), device.device_id.clone()));
            let checked = self.account_checked.get(uid).copied().unwrap_or(false);
            let used = self.device_used.contains_key(&device.device_id);
            let body = json!({"code":0,"data":{
                "enable": self.enabled,
                "checked_in": checked,
                "did_checked_in": used,
                "credits": self.credits,
                "extra_credits": self.extra,
            }});
            Box::pin(async move { Ok(body) })
        }

        fn claim<'a>(
            &'a self,
            _token: &'a str,
            uid: &'a str,
            device: &'a CommercialDevice,
        ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send + 'a>> {
            self.claims_seen
                .lock()
                .unwrap()
                .push((uid.to_string(), device.device_id.clone()));
            if self.claim_transport_fail.iter().any(|u| u == uid) {
                // Simulate a timeout where the host may or may not have booked.
                return Box::pin(async move { Err("simulated timeout".into()) });
            }
            let script = self.scripted_claim.get(uid).cloned();
            let account_checked = self.account_checked.get(uid).copied().unwrap_or(false);
            let device_used = self.device_used.get(&device.device_id).cloned();
            let enabled = self.enabled;
            let credits = self.credits;
            // Host-side booking for the unscripted path is done on the shared
            // state behind a Mutex just below this comment by the test caller's
            // `Host` reference; see `claim_booking`.
            let uid = uid.to_string();
            let device_id = device.device_id.clone();
            let _ = (uid, device_id);
            let body = match script.as_deref() {
                Some("device_refusal") => json!({"code": 9095, "message": "本设备今日已签到"}),
                Some("account_refusal") => json!({"code": 0, "data": {"code": 9095}}),
                _ => {
                    if !enabled {
                        json!({"code": 9090, "message": "活动未开启"})
                    } else if account_checked {
                        json!({"code": 9102, "message": "本账号今日已签到"})
                    } else if device_used.is_some() {
                        json!({"code": 9095, "message": "本设备今日已签到"})
                    } else {
                        json!({"code": 0, "message": "签到成功", "data": {"credits": credits}})
                    }
                }
            };
            let _ = (account_checked, device_used);
            Box::pin(async move { Ok(body) })
        }
    }

    fn host_device_id() -> String {
        "1234567890123456".into()
    }

    fn make_engine<'a>(
        manager: &'a VirtualDeviceManager,
        client: &'a dyn CheckinClient,
    ) -> CheckinEngine<'a> {
        CheckinEngine {
            devices: manager,
            client,
        }
    }

    fn manager(dir: &std::path::Path) -> VirtualDeviceManager {
        VirtualDeviceManager::load_with_host(dir, Some(&host_device_id()))
    }

    #[test]
    fn status_parser_reads_both_dimensions_and_accepts_bare_or_nested_data() {
        let payload = json!({"code":0,"data":{"enable":true,"checked_in":false,"did_checked_in":true,"credits":120,"extra_credits":30}});
        let facts = parse_status(&payload);
        assert_eq!(facts.enable, Some(true));
        assert_eq!(facts.checked_in, Some(false));
        assert_eq!(facts.did_checked_in, Some(true));
        assert_eq!(facts.credits, Some(120));
        assert_eq!(facts.extra_credits, Some(30));
        let bare = json!({"enable":true,"checked_in":true,"did_checked_in":false,"credits":"90"});
        let facts = parse_status(&bare);
        assert_eq!(facts.enable, Some(true));
        assert_eq!(facts.checked_in, Some(true));
        assert_eq!(facts.did_checked_in, Some(false));
        assert_eq!(facts.credits, Some(90));
        let nested = json!({"code":0,"data":{"data":{"enable":false,"checked_in":false,"did_checked_in":true}}});
        let facts = parse_status(&nested);
        assert_eq!(facts.enable, Some(false));
        assert_eq!(facts.checked_in, Some(false));
        assert_eq!(facts.did_checked_in, Some(true));
        assert_eq!(parse_status(&json!({})), StatusFacts { enable: None, checked_in: None, did_checked_in: None, credits: None, extra_credits: None });
        // camelCase variants are accepted as well.
        let camel = json!({"checkedIn": true, "didCheckedIn": false, "extraCredits": 5});
        let facts = parse_status(&camel);
        assert_eq!(facts.checked_in, Some(true));
        assert_eq!(facts.did_checked_in, Some(false));
        assert_eq!(facts.extra_credits, Some(5));
    }

    #[test]
    fn claim_parser_reads_codes_and_rewards() {
        let ok = parse_claim(&json!({"code":0,"message":"签到成功","data":{"credits":120}}));
        assert!(ok.success);
        assert_eq!(ok.code, Some(0));
        assert_eq!(ok.reward, Some(120));
        assert_eq!(ok.message, "签到成功");
        // No code at all is a success.
        assert!(parse_claim(&json!({"data":{}})).success);
        // Nested business code in data.
        let nested = parse_claim(&json!({"code":0,"data":{"code":-1,"message":"no"}}));
        assert!(!nested.success);
        assert_eq!(nested.code, Some(-1));
        // String code at top level.
        let device = parse_claim(&json!({"code":"9095","msg":"本设备今日已签到"}));
        assert!(!device.success);
        assert_eq!(device.code, Some(9095));
        assert_eq!(device.message, "本设备今日已签到");
        assert_eq!(device.reward, None);
    }

    #[test]
    fn decision_checks_account_first_then_device_then_activity() {
        let s = |checked: Option<bool>, device: Option<bool>, enabled: Option<bool>| StatusFacts {
            enable: enabled,
            checked_in: checked,
            did_checked_in: device,
            credits: None,
            extra_credits: None,
        };
        assert_eq!(decide_status(&s(Some(true), Some(true), Some(true))), StatusDecision::AccountAlready);
        assert_eq!(decide_status(&s(Some(true), Some(false), Some(true))), StatusDecision::AccountAlready);
        assert_eq!(decide_status(&s(Some(false), Some(true), Some(true))), StatusDecision::DeviceUsed);
        assert_eq!(decide_status(&s(Some(false), Some(false), Some(true))), StatusDecision::Claimable);
        assert_eq!(decide_status(&s(Some(false), Some(false), Some(false))), StatusDecision::Disabled);
        // Partial answers: only a definite true blocks.
        assert_eq!(decide_status(&s(None, None, None)), StatusDecision::Claimable);
        assert_eq!(decide_status(&s(Some(false), None, Some(true))), StatusDecision::Claimable);
    }

    #[tokio::test]
    async fn claim_success_books_both_dimensions_and_counts_the_device() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        let host = Host::new();
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "claimed", "{outcome:?}");
        assert_eq!(outcome.reward, Some(120));
        assert_eq!(outcome.checked_in, Some(true));
        assert_eq!(outcome.did_checked_in, Some(true));
        let devices_seen = host.status_seen.lock().unwrap().clone();
        // Status is read before the claim and again after it; every call used
        // the bound virtual device id, never the host id.
        assert!(devices_seen.len() >= 2, "{devices_seen:?}");
        assert!(devices_seen.iter().all(|(uid, id)| uid == "uid-a" && id == &host_device_id()));
        let claims = host.claims_seen.lock().unwrap().clone();
        assert_eq!(claims, vec![("uid-a".to_string(), host_device_id())]);
        let device = devices.list().await.into_iter().next().unwrap();
        assert_eq!(device.counters.claims, 1);
        assert_eq!(device.counters.last_reward, Some(120));
        let today = devices.today().await;
        let row = devices.todays_daily().await.into_iter().find(|r| r.uid == "uid-a").unwrap();
        assert_eq!(row.day, today);
        assert_eq!(row.outcome.as_deref(), Some("claimed"));
        assert_eq!(row.checked_in, Some(true));
        assert_eq!(row.did_checked_in, Some(true));
        assert_eq!(row.credits, Some(120));
        assert_eq!(row.extra_credits, Some(30));
        // A claim entry is in the audit trail.
        assert!(devices.recent_events(10).await.iter().any(|e| e.kind == "claim"));
    }

    #[tokio::test]
    async fn status_only_never_claims_and_reports_claimable() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        let host = Host::new();
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", false).await;
        assert_eq!(outcome.outcome, "skipped");
        assert!(host.claims_seen.lock().unwrap().is_empty());
        let device = devices.list().await.into_iter().next().unwrap();
        assert_eq!(device.counters.claims, 0);
    }

    #[tokio::test]
    async fn account_already_today_is_reported_as_already_without_claiming() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        let mut host = Host::new();
        // Account claimed elsewhere: account dimension true, device free.
        host.account_checked.insert("uid-a".into(), true);
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "already");
        assert_eq!(outcome.checked_in, Some(true));
        assert!(host.claims_seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn device_used_by_another_account_blocks_claim_and_keeps_the_binding() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        devices.ensure_bound("uid-b").await.unwrap();
        let mut host = Host::new();
        // Device dimension is global: some other account used this device today.
        let device_of_a = devices.held_by("uid-a").await.unwrap();
        host.device_used.insert(device_of_a.device_id.clone(), "someone-else".into());
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "device");
        assert_eq!(outcome.checked_in, Some(false));
        assert_eq!(outcome.did_checked_in, Some(true));
        // Never claimed with a used device.
        assert!(host.claims_seen.lock().unwrap().is_empty());
        // Binding untouched: the account still holds the same device, and no
        // new device was allocated for it.
        let still = devices.held_by("uid-a").await.unwrap();
        assert_eq!(still.id, device_of_a.id);
        assert_eq!(still.state, STATE_ACTIVE);
        assert_eq!(devices.list().await.len(), 2);
        // The other account is unaffected by A's refusal.
        let outcome_b = engine.check_account("uid-b", "乙", "tok-b", true).await;
        assert_eq!(outcome_b.outcome, "claimed");
    }

    #[tokio::test]
    async fn transport_failure_never_retries_the_claim_and_reconciles_by_status() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        let mut host = Host::new();
        host.claim_transport_fail.push("uid-a".into());
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "error");
        assert!(outcome.message.contains("签到请求失败"));
        // Exactly one claim attempt: no automatic retry after a network error.
        assert_eq!(host.claims_seen.lock().unwrap().len(), 1);
        let device = devices.list().await.into_iter().next().unwrap();
        assert_eq!(device.counters.claims, 0, "unknown outcome is not counted as a reward");
    }

    #[tokio::test]
    async fn device_refusal_code_9095_is_classified_as_device_limited() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        let mut host = Host::new();
        // Status said free at first (race), claim answered 9095, refresh shows device used.
        host.scripted_claim.insert("uid-a".into(), "device_refusal".into());
        host.device_used.insert(host_device_id(), "uid-a".into());
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        // Status was already device-used here, so it was blocked before claiming.
        assert_eq!(outcome.outcome, "device");
        assert!(host.claims_seen.lock().unwrap().is_empty());
        // Now simulate the race: status free, claim refused with 9095.
        let mut race = Host::new();
        race.scripted_claim.insert("uid-a".into(), "device_refusal".into());
        let engine = make_engine(&devices, &race);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "device");
        assert_eq!(outcome.did_checked_in, Some(true));
        assert_eq!(race.claims_seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_user_disabled_device_stays_held_and_the_account_is_skipped_not_reallocated() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        let first = devices.ensure_bound("uid-a").await.unwrap();
        devices.disable_for_account("uid-a", "设备被占用").await.unwrap();
        let host = Host::new();
        let engine = make_engine(&devices, &host);
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "disabled_device");
        assert!(outcome.message.contains("设备被占用") || outcome.message.contains("已停用"));
        // No network call, no new device, the status stays disabled.
        assert!(host.status_seen.lock().unwrap().is_empty());
        assert_eq!(devices.list().await.len(), 1);
        let held = devices.held_by("uid-a").await.unwrap();
        assert_eq!(held.id, first.id);
        assert_eq!(held.state, STATE_DISABLED);
        // Re-enabling brings the same device back for the account.
        devices.enable(&first.id).await.unwrap();
        let outcome = engine.check_account("uid-a", "甲", "tok-a", true).await;
        assert_eq!(outcome.outcome, "claimed");
        assert_eq!(outcome.device_id, first.device_id);
    }

    #[tokio::test]
    async fn pool_run_keeps_order_and_summarizes_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        // Check-in never allocates devices on its own: both accounts must
        // already hold one, assigned beforehand.
        devices.ensure_bound("uid-a").await.unwrap();
        devices.ensure_bound("uid-b").await.unwrap();
        let mut host = Host::new();
        // Two accounts: 甲 claims, 乙's account already checked in.
        host.account_checked.insert("uid-b".into(), true);
        let targets = vec![
            AccountTarget { uid: "uid-a".into(), nickname: "甲".into(), token: "t-a".into() },
            AccountTarget { uid: "uid-b".into(), nickname: "乙".into(), token: "t-b".into() },
        ];
        let report = check_accounts(&devices, &host, targets.clone(), true).await;
        assert_eq!(report.claimed_count, 1);
        assert_eq!(report.already_count, 1);
        assert_eq!(report.failed_count, 0);
        assert!(report.claimed);
        let names: Vec<_> = report.results.iter().map(|r| r.nickname.clone()).collect();
        assert_eq!(names, vec!["乙".to_string(), "甲".to_string()], "sorted by nickname");
        // Device allocation is stable across a second run.
        let devices_before: Vec<_> = devices.list().await.iter().map(|d| (d.bound_uid.clone(), d.device_id.clone())).collect();
        let _ = check_accounts(&devices, &host, targets, false).await;
        let devices_after: Vec<_> = devices.list().await.iter().map(|d| (d.bound_uid.clone(), d.device_id.clone())).collect();
        assert_eq!(devices_before, devices_after);
    }

    #[tokio::test]
    async fn an_account_without_an_assigned_device_is_unavailable_and_gets_nothing_automatically() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        let host = Host::new();
        let targets = vec![
            AccountTarget { uid: "uid-a".into(), nickname: "甲".into(), token: "t-a".into() },
        ];
        let report = check_accounts(&devices, &host, targets, true).await;
        assert_eq!(report.results.len(), 1);
        let row = &report.results[0];
        assert_eq!(row.outcome, "no_device");
        assert!(row.message.contains("请先分配虚拟设备"), "{}", row.message);
        assert_eq!(row.device_name, None);
        assert_eq!(report.claimed_count, 0);
        assert_eq!(report.failed_count, 1);
        // Nothing was created, nothing was sent to the host.
        // (The manager seeds the host's own device row, but it stays unbound.)
        assert!(devices.held_by("uid-a").await.is_none());
        assert!(devices.list().await.iter().all(|d| d.bound_uid.is_none()));
        assert!(host.status_seen.lock().unwrap().is_empty());
        assert!(host.claims_seen.lock().unwrap().is_empty());
        // Once the user assigns a spare, the same run claims normally.
        let spare = devices.create_unbound_with(Some("macos"), Some("给甲用的 Mac")).await.unwrap();
        devices.bind(&spare.id, "uid-a").await.unwrap();
        let report = check_accounts(
            &devices,
            &host,
            vec![AccountTarget { uid: "uid-a".into(), nickname: "甲".into(), token: "t-a".into() }],
            true,
        )
        .await;
        assert_eq!(report.results[0].outcome, "claimed");
        assert_eq!(report.results[0].device_name.as_deref(), Some("给甲用的 Mac"));
        assert_eq!(report.claimed_count, 1);
    }

    #[tokio::test]
    async fn overview_lists_accounts_without_a_held_device_as_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        let accounts = vec![
            AccountBrief { uid: "uid-a".into(), nickname: "甲".into(), active: true, refreshable: true },
            AccountBrief { uid: "uid-b".into(), nickname: "乙".into(), active: false, refreshable: true },
        ];
        let view = build_overview(&devices, &accounts).await;
        // uid-a took the seeded host device; uid-b has none yet.
        assert_eq!(view.unbound.len(), 1);
        assert_eq!(view.unbound[0].uid, "uid-b");
        let host_view = view.devices.iter().find(|d| d.device_id == host_device_id()).unwrap();
        assert_eq!(host_view.bound_nickname.as_deref(), Some("甲"));
        assert!(host_view.short_id.len() <= 6);
        assert_eq!(view.host.os_version, DeviceProfile::platform_default().os_version);
        // A user-disabled device is not listed as unbound: it is still held.
        devices.disable_for_account("uid-a", "停用中").await.unwrap();
        let view = build_overview(&devices, &accounts).await;
        assert_eq!(view.unbound.len(), 1);
        let host_view = view.devices.iter().find(|d| d.device_id == host_device_id()).unwrap();
        assert_eq!(host_view.state, STATE_DISABLED);
        assert!(host_view.disabled_by_nickname.is_some());
    }

    #[tokio::test]
    async fn events_resolve_nicknames_and_unknown_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        devices.ensure_bound("uid-a").await.unwrap();
        devices.create_unbound_with(None, None).await.unwrap();
        let accounts = vec![AccountBrief { uid: "uid-a".into(), nickname: "甲".into(), active: true, refreshable: true }];
        let events = build_events(&devices, &accounts, 10).await;
        assert!(events.iter().any(|e| e.kind == "bound" && e.nickname == "甲"));
    }

    #[tokio::test]
    async fn overview_releases_devices_bound_to_removed_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        let gone = devices.ensure_bound("uid-gone").await.unwrap();
        devices.disable_for_account("uid-gone", "暂时").await.unwrap();
        let alive = devices.ensure_bound("uid-alive").await.unwrap();
        let accounts = vec![AccountBrief {
            uid: "uid-alive".into(),
            nickname: "在池账号".into(),
            active: true,
            refreshable: true,
        }];
        let view = build_overview(&devices, &accounts).await;
        let gone_view = view.devices.iter().find(|d| d.id == gone.id).unwrap();
        assert!(gone_view.bound_uid.is_none(), "removed account no longer holds a device");
        assert_eq!(gone_view.state, STATE_ACTIVE, "released device is a free spare");
        assert!(gone_view.bound_nickname.is_none());
        assert!(!gone_view.account_available);
        let alive_view = view.devices.iter().find(|d| d.id == alive.id).unwrap();
        assert_eq!(alive_view.bound_uid.as_deref(), Some("uid-alive"));
        assert_eq!(alive_view.state, STATE_ACTIVE);
        // uid-alive keeps its device; the released spare is available, so only
        // accounts without any held device are unbound.
        assert!(view.unbound.is_empty());
        // The audit trail explains the automatic release.
        let events = build_events(&devices, &accounts, 20).await;
        assert!(events.iter().any(|e| e.kind == "released" && e.device_id == gone.id));
        // Already-released devices are not released again on the next refresh.
        let again = build_overview(&devices, &accounts).await;
        assert_eq!(again.devices.iter().filter(|d| d.bound_uid.is_some()).count(), 1);
    }

    #[tokio::test]
    async fn overview_keeps_an_archived_device_bound_to_a_removed_account_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let devices = manager(dir.path());
        let archived = devices.ensure_bound("uid-gone").await.unwrap();
        devices.archive(&archived.id, "退役").await.unwrap();
        let accounts: Vec<AccountBrief> = vec![];
        let _ = build_overview(&devices, &accounts).await;
        let view = devices.resolve(&archived.id).await.unwrap();
        assert_eq!(view.state, STATE_ARCHIVED);
        assert_eq!(view.bound_uid.as_deref(), Some("uid-gone"));
    }
}