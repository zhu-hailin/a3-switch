//! Virtual device pool for Trae daily check-in.
//!
//! Each Trae account is bound 1:1 to a long-lived device identity that is
//! presented to the check-in host through `x-device-id` and the matching
//! `x-device-*` / `x-os-version` / `x-app-version` headers.
//!
//! The host enforces two independent, sticky, one-per-Beijing-day dimensions:
//!   1. the account — has this account already claimed today (on any device)?
//!   2. the device  — has this device already been used to claim today by
//!      *any* account?
//!
//! Because the device dimension is global across accounts, a device is never
//! recycled to another account by automatic logic. Bindings are sticky and
//! only explicit user actions change them. Nothing is ever deleted: a device
//! is `disabled` (temporarily held for its account) or `archived` (retired,
//! record kept forever), and both can be undone by hand.
//!
//! The pool is stored as plain JSON (no credentials) in the app config
//! directory; tokens stay in the encrypted vault owned by `relay::auth`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

const POOL_FILE: &str = "virtual-devices.json";
/// Active and bound to an account: used by check-in.
pub const STATE_ACTIVE: &str = "active";
/// Temporarily held for its bound account; never handed to another account.
pub const STATE_DISABLED: &str = "disabled";
/// Retired by an explicit user action; the record and binding stay visible.
pub const STATE_ARCHIVED: &str = "archived";

/// Stable descriptive profile sent with every check-in request for a device.
/// Mirrors the headers `_applyUgDeviceHeaders` attaches in the Trae CN client.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceProfile {
    pub brand: String,
    pub device_type: String,
    pub os_version: String,
    pub app_version: String,
}

impl Default for DeviceProfile {
    fn default() -> Self {
        Self::platform_default()
    }
}

impl DeviceProfile {
    /// Platform-native default: Windows builds present a Windows profile, macOS
    /// builds present an Apple one, so a device looks consistent with its host.
    pub fn platform_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::for_platform("macos")
        } else {
            Self::for_platform("windows")
        }
    }

    /// Profile for a user-chosen platform. `macos` (or `mac`) presents an
    /// Apple desktop; anything else presents a Windows PC.
    pub fn for_platform(platform: &str) -> Self {
        if matches!(platform.trim().to_ascii_lowercase().as_str(), "macos" | "mac" | "darwin" | "osx") {
            Self {
                brand: "Apple".into(),
                device_type: "macos".into(),
                os_version: "macOS 15.2".into(),
                app_version: "default".into(),
            }
        } else {
            Self {
                brand: "83DG".into(),
                device_type: "windows".into(),
                os_version: "Windows 11".into(),
                app_version: "default".into(),
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceCounters {
    /// Lifetime successful claims made with this device for its bound account.
    pub claims: u64,
    pub last_claimed_day: Option<String>,
    /// Most recent reward observed for this device (server-reported).
    pub last_reward: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VirtualDevice {
    pub id: String,
    /// Human-facing name, unique in the pool, e.g. `vdev-01`.
    pub name: String,
    /// The value sent as `x-device-id` (16 decimal digits for pool devices, or
    /// the host machine's genuine registered id for the seeded host row).
    pub device_id: String,
    pub profile: DeviceProfile,
    pub state: String,
    pub bound_uid: Option<String>,
    pub created_at: String,
    pub bound_at: Option<String>,
    pub disabled_at: Option<String>,
    pub disabled_reason: Option<String>,
    /// Which account last disabled this device, kept for the audit trail.
    pub disabled_by: Option<String>,
    pub archived_at: Option<String>,
    pub archived_reason: Option<String>,
    pub counters: DeviceCounters,
}

impl Default for VirtualDevice {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            device_id: String::new(),
            profile: DeviceProfile::default(),
            state: STATE_ACTIVE.into(),
            bound_uid: None,
            created_at: String::new(),
            bound_at: None,
            disabled_at: None,
            disabled_reason: None,
            disabled_by: None,
            archived_at: None,
            archived_reason: None,
            counters: DeviceCounters::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BindingEvent {
    pub at: String,
    /// `bound` | `disabled` | `enabled` | `archived` | `restored` | `claim`
    pub kind: String,
    pub uid: String,
    pub device_id: String,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DailyObservation {
    /// Beijing day the observation belongs to (`YYYY-MM-DD`).
    pub day: String,
    pub uid: String,
    /// Internal device id (`VirtualDevice::id`).
    pub device_id: String,
    /// Account dimension: whether the account has claimed today.
    pub checked_in: Option<bool>,
    /// Device dimension: whether this device was already used today by any
    /// account.
    pub did_checked_in: Option<bool>,
    /// `claimed` | `already` | `device` | `error`, absent when only status
    /// was inspected.
    pub outcome: Option<String>,
    pub reward: Option<i64>,
    /// Reward the host currently offers for a check-in today.
    pub credits: Option<i64>,
    /// Extra reward for paid members today.
    pub extra_credits: Option<i64>,
    pub message: Option<String>,
    pub attempted_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceData {
    pub version: u32,
    pub devices: Vec<VirtualDevice>,
    /// UID → device internal id chosen for that account. Kept only as a
    /// hint for rendering; the authoritative binding is `bound_uid` on the
    /// device row for `active` / `disabled` states.
    pub preferred: BTreeMap<String, String>,
    pub bindings: Vec<BindingEvent>,
    /// key = `<day>|<uid>|<device internal id>`
    pub daily: BTreeMap<String, DailyObservation>,
}

impl DeviceData {
    fn normalize(&mut self) {
        self.version = 3;
        let now = Utc::now().to_rfc3339();
        for device in &mut self.devices {
            if device.state.is_empty() {
                // A record without a state starts as an active binding when it
                // names an account, otherwise as a free spare.
                device.state = STATE_ACTIVE.into();
            }
            // An active row without an account is a free spare (created by
            // 「新建设备」, seeded as 本机设备, or released when its account was
            // removed): it stays available for assignment and must survive a
            // restart as a spare rather than turning into a disabled row.
            device.profile = if device.profile.brand.is_empty() {
                DeviceProfile::platform_default()
            } else {
                device.profile.clone()
            };
        }
        // An account can hold at most one active binding. If an older file
        // breaks that rule, the earliest binding wins and the others are only
        // marked out of the active set — no device is ever deleted.
        let mut claimed: BTreeMap<String, String> = BTreeMap::new();
        for device in self
            .devices
            .iter_mut()
            .filter(|d| d.state == STATE_ACTIVE)
        {
            if let Some(uid) = device.bound_uid.clone() {
                if claimed.contains_key(&uid) {
                    device.state = STATE_DISABLED.into();
                    device.disabled_at.get_or_insert_with(|| now.clone());
                    device.disabled_reason = Some("该账号已有其他生效设备，重复绑定已停用".into());
                } else {
                    claimed.insert(uid, device.id.clone());
                }
            }
        }
    }
}

/// One device as rendered by the device center.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub device_id: String,
    /// Last six digits, for compact display next to the name.
    pub short_id: String,
    pub profile: DeviceProfile,
    pub state: String,
    pub bound_uid: Option<String>,
    pub bound_nickname: Option<String>,
    /// Whether the bound account is still present in the Trae pool.
    pub account_available: bool,
    pub created_at: String,
    pub bound_at: Option<String>,
    pub disabled_at: Option<String>,
    pub disabled_reason: Option<String>,
    pub disabled_by_nickname: Option<String>,
    pub archived_at: Option<String>,
    pub archived_reason: Option<String>,
    pub claims: u64,
    pub last_claimed_day: Option<String>,
    pub last_reward: Option<i64>,
    /// Today's facts for this device, when it has been checked today.
    pub today: Option<DailyObservation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHost {
    /// `windows` | `macos` | `linux`
    pub platform: String,
    /// `<platform>-<arch>` of the running app, e.g. `windows-x86_64`.
    pub target: String,
    pub os_version: String,
    /// The host machine's genuine registered device id (empty when Trae is
    /// not installed); only used for the seeded 本机设备 row.
    pub device_id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesOverview {
    pub today: String,
    pub devices: Vec<DeviceView>,
    /// Trae pool accounts that do not hold an active device yet (auto-
    /// allocation candidates and manual-binding targets).
    pub unbound: Vec<AccountBrief>,
    pub accounts: Vec<AccountBrief>,
    pub host: DeviceHost,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBrief {
    pub uid: String,
    pub nickname: String,
    pub active: bool,
    pub refreshable: bool,
}

/// Beijing day key for an instant, matching the check-in host's UTC+8 day.
pub fn beijing_day(now: DateTime<Utc>) -> String {
    (now + chrono::Duration::hours(8))
        .format("%Y-%m-%d")
        .to_string()
}

/// A synthetic device id shaped like the ones the installed Trae CN client
/// registers: 16 decimal digits, derived from fresh randomness and never the
/// host's real id.
pub fn generate_device_id() -> String {
    use aes_gcm::aead::rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    let value = u64::from_le_bytes(bytes) % 10_000_000_000_000_000;
    format!("{value:016}")
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

fn next_name(devices: &[VirtualDevice], platform: &str) -> String {
    let prefix = if platform == "macos" { "mac" } else { "win" };
    let mut max = 0u32;
    for device in devices {
        let rest = device
            .name
            .strip_prefix(&format!("{prefix}-"))
            .or_else(|| device.name.strip_prefix("vdev-"));
        if let Some(rest) = rest {
            if let Ok(value) = rest.parse::<u32>() {
                max = max.max(value);
            }
        }
    }
    format!("{prefix}-{:02}", max + 1)
}

fn unique_device_id(devices: &[VirtualDevice], host: &str) -> String {
    loop {
        let candidate = generate_device_id();
        if candidate != host && devices.iter().all(|d| d.device_id != candidate) {
            return candidate;
        }
    }
}


#[derive(Clone)]
pub struct VirtualDeviceManager {
    inner: std::sync::Arc<ManagerInner>,
}

struct ManagerInner {
    path: PathBuf,
    data: Mutex<DeviceData>,
    /// Genuine host device id (empty when unknown); synthetic ids must differ.
    host_id: String,
}

impl VirtualDeviceManager {
    /// Shared, cheaply clonable handle to the same pool (used to keep the
    /// manager alive across a spawned check-in run).
    pub fn clone_handle(&self) -> Self {
        self.clone()
    }

    /// Desktop entry: reads the host's genuine Trae device id (if installed)
    /// and seeds it as the first pool row on a fresh pool.
    pub fn load(config_dir: &Path) -> Self {
        let host = crate::relay::auth::read_device_id();
        Self::load_with_host(config_dir, Some(host.as_str()))
    }

    /// Testable loader with an explicit host id (`None` or empty disables the
    /// host seed and exclusion, so tests never depend on the machine state).
    pub fn load_with_host(config_dir: &Path, host: Option<&str>) -> Self {
        let path = config_dir.join(POOL_FILE);
        let mut data = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<DeviceData>(&bytes).ok())
            .unwrap_or_default();
        data.normalize();
        let host_id = host
            .map(str::trim)
            .filter(|h| h.chars().count() >= 10)
            .unwrap_or("")
            .to_string();
        let manager = Self {
            inner: std::sync::Arc::new(ManagerInner {
                path,
                data: Mutex::new(data),
                host_id,
            }),
        };
        manager.seed_host_device();
        manager
    }

    /// On a fresh pool, register the host machine's real Trae device id as the
    /// first device ("本机设备"). It behaves like any other pool device — one
    /// account, one Beijing day — and gives the first account a genuine
    /// hardware id. Later virtual devices are synthetic.
    fn seed_host_device(&self) {
        if self.inner.host_id.is_empty() {
            return;
        }
        let mut data = match self.inner.data.try_lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if !data.devices.is_empty() {
            return;
        }
        data.devices.push(VirtualDevice {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name: "本机设备".into(),
            device_id: self.inner.host_id.clone(),
            profile: DeviceProfile::platform_default(),
            state: STATE_ACTIVE.into(),
            bound_uid: None,
            created_at: now_rfc3339(),
            ..Default::default()
        });
        let _ = self.persist(&data);
    }

    fn persist(&self, data: &DeviceData) -> Result<(), String> {
        if let Some(parent) = self.inner.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("无法创建设备目录：{e}"))?;
            }
        }
        let text = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        let tmp = self.inner.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("虚拟设备池保存失败：{e}"))?;
        std::fs::rename(&tmp, &self.inner.path).map_err(|e| format!("虚拟设备池保存失败：{e}"))
    }

    async fn snapshot(&self) -> DeviceData {
        self.inner.data.lock().await.clone()
    }

    fn daily_key(day: &str, uid: &str, device_id: &str) -> String {
        format!("{day}|{uid}|{device_id}")
    }

    fn spare_index(devices: &[VirtualDevice]) -> Option<usize> {
        devices
            .iter()
            .position(|d| d.state == STATE_ACTIVE && d.bound_uid.is_none())
    }

    fn new_device(
        &self,
        data: &mut DeviceData,
        uid: Option<&str>,
        profile: DeviceProfile,
        name: Option<&str>,
    ) -> VirtualDevice {
        let device_id = unique_device_id(&data.devices, &self.inner.host_id);
        let now = now_rfc3339();
        let device = VirtualDevice {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name: name
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| next_name(&data.devices, &profile.device_type)),
            device_id,
            profile,
            state: STATE_ACTIVE.into(),
            bound_uid: uid.map(str::to_string),
            created_at: now.clone(),
            bound_at: uid.map(|_| now.clone()),
            ..Default::default()
        };
        data.devices.push(device.clone());
        device
    }

    /// Current Beijing day.
    pub async fn today(&self) -> String {
        beijing_day(Utc::now())
    }

    /// The device a bound account holds: `active` (in use) or `disabled`
    /// (held for the account). Archived devices do not hold their account.
    pub async fn held_by(&self, uid: &str) -> Option<VirtualDevice> {
        let uid = uid.trim();
        let data = self.inner.data.lock().await;
        data.devices
            .iter()
            .find(|d| {
                d.state != STATE_ARCHIVED && d.bound_uid.as_deref() == Some(uid)
            })
            .cloned()
    }

    /// Resolve the device bound to `uid`, or bind the spare device / create a
    /// fresh one. Sticky: an existing active binding is returned unchanged.
    ///
    /// Automatic allocation refuses while the account still holds a `disabled`
    /// device, so a temporary disable is never turned into a silent rebind.
    pub async fn ensure_bound(&self, uid: &str) -> Result<VirtualDevice, String> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err("缺少 Trae 账号标识，无法分配虚拟设备。".into());
        }
        let mut data = self.inner.data.lock().await;
        if let Some(device) = data
            .devices
            .iter()
            .find(|d| d.state == STATE_ACTIVE && d.bound_uid.as_deref() == Some(uid))
        {
            return Ok(device.clone());
        }
        if let Some(disabled) = data
            .devices
            .iter()
            .find(|d| d.state == STATE_DISABLED && d.bound_uid.as_deref() == Some(uid))
        {
            return Err(format!(
                "{} 已停用并保留给该账号，请先在设备中心重新启用或归档后再分配。",
                disabled.name
            ));
        }
        let now = now_rfc3339();
        let device = if let Some(index) = Self::spare_index(&data.devices) {
            let spare = &mut data.devices[index];
            spare.bound_uid = Some(uid.to_string());
            spare.bound_at = Some(now.clone());
            spare.clone()
        } else {
            self.new_device(&mut data, Some(uid), DeviceProfile::platform_default(), None)
        };
        data.preferred.insert(uid.to_string(), device.id.clone());
        data.bindings.push(BindingEvent {
            at: now,
            kind: "bound".into(),
            uid: uid.to_string(),
            device_id: device.id.clone(),
            note: format!("自动分配 {}，此后固定使用", device.name),
        });
        self.persist(&data)?;
        Ok(device)
    }

    /// Allocate a new unbound device on a chosen platform (`windows` or
    /// `macos`) with an optional custom display name. Spare devices are only
    /// used by an explicit assignment; nothing is allocated behind the user's
    /// back.
    pub async fn create_unbound_with(
        &self,
        platform: Option<&str>,
        name: Option<&str>,
    ) -> Result<VirtualDevice, String> {
        let mut data = self.inner.data.lock().await;
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        if let Some(name) = name {
            if name.chars().count() > 32 {
                return Err("设备名称需要 1–32 个字符。".into());
            }
            if data.devices.iter().any(|d| d.name == name) {
                return Err("已有同名设备，请换一个名称。".into());
            }
        }
        let profile = match platform {
            Some(value) => DeviceProfile::for_platform(value),
            None => DeviceProfile::platform_default(),
        };
        let device = self.new_device(&mut data, None, profile, name);
        self.persist(&data)?;
        Ok(device)
    }

    /// Resolve any device reference accepted by the UI (internal id, device
    /// id value, or display name).
    pub async fn resolve(&self, device_ref: &str) -> Option<VirtualDevice> {
        let data = self.inner.data.lock().await;
        data.devices
            .iter()
            .find(|d| d.id == device_ref || d.device_id == device_ref || d.name == device_ref)
            .cloned()
    }

    /// Bind a chosen device to an account. Only allowed when the account has
    /// no held device and the target is either free or already held by that
    /// same account. Never silently rebinds an existing pair.
    pub async fn bind(&self, device_ref: &str, uid: &str) -> Result<VirtualDevice, String> {
        self.bind_and_save(device_ref, uid, false, async { Ok(()) }).await
    }

    pub async fn bind_and_save(
        &self,
        device_ref: &str,
        uid: &str,
        oauth: bool,
        save: impl std::future::Future<Output = Result<(), String>>,
    ) -> Result<VirtualDevice, String> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err("缺少 Trae 账号标识。".into());
        }
        let mut current = self.inner.data.lock().await;
        let mut data = current.clone();
        let target = data
            .devices
            .iter()
            .find(|d| d.device_id == device_ref || (!oauth && (d.id == device_ref || d.name == device_ref)))
            .cloned()
            .ok_or_else(|| "找不到指定的虚拟设备。".to_string())?;
        if oauth && target.state != STATE_ACTIVE {
            return Err("登录设备已停用或归档，请重新选择。".into());
        }
        if target.state == STATE_ARCHIVED {
            return Err("该设备已归档，需先恢复才能绑定。".into());
        }
        if let Some(held) = data.devices.iter().find(|d| {
            d.state != STATE_ARCHIVED && d.bound_uid.as_deref() == Some(uid)
        }) {
            if held.id == target.id {
                save.await?;
                return Ok(held.clone());
            }
            return Err(format!(
                "该账号已绑定 {}（{}），不会自动改绑；如确需更换，请先归档原设备。",
                held.name,
                if held.state == STATE_DISABLED { "停用" } else { "生效" }
            ));
        }
        if let Some(owner) = target
            .bound_uid
            .clone()
            .filter(|owner| owner != uid && target.state != STATE_ARCHIVED)
        {
            return Err(format!(
                "{} 仍保留给另一个账号（{owner}），同一设备不会自动转给其他账号；如确需转移，请先归档该设备。",
                target.name
            ));
        }
        let now = now_rfc3339();
        let cloned = {
            let device = data
                .devices
                .iter_mut()
                .find(|d| d.id == target.id)
                .ok_or_else(|| "找不到指定的虚拟设备。".to_string())?;
            device.state = STATE_ACTIVE.into();
            device.bound_uid = Some(uid.to_string());
            device.bound_at = Some(now.clone());
            device.disabled_at = None;
            device.disabled_reason = None;
            device.disabled_by = None;
            device.clone()
        };
        data.preferred.insert(uid.to_string(), cloned.id.clone());
        data.bindings.push(BindingEvent {
            at: now,
            kind: "bound".into(),
            uid: uid.to_string(),
            device_id: cloned.id.clone(),
            note: format!("手动分配 {}", cloned.name),
        });
        self.persist(&data)?;
        if let Err(error) = save.await {
            self.persist(&current).map_err(|rollback| {
                format!("{error}；恢复设备绑定失败：{rollback}")
            })?;
            return Err(error);
        }
        *current = data;
        Ok(cloned)
    }

    /// Rename the local display label only; the device identity is untouched.
    pub async fn rename(&self, device_ref: &str, name: &str) -> Result<VirtualDevice, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 32 {
            return Err("设备名称需要 1–32 个字符。".into());
        }
        let mut data = self.inner.data.lock().await;
        let Some(index) = data.devices.iter().position(|d| {
            d.id == device_ref || d.device_id == device_ref || d.name == device_ref
        }) else {
            return Err("找不到指定的虚拟设备。".into());
        };
        if data.devices[index].name == name {
            return Ok(data.devices[index].clone());
        }
        if data.devices.iter().any(|d| d.name == name) {
            return Err("已有同名设备，请换一个名称。".into());
        }
        data.devices[index].name = name.to_string();
        let cloned = data.devices[index].clone();
        self.persist(&data)?;
        Ok(cloned)
    }

    /// Temporarily disable the device held by `uid`. The binding stays: the
    /// account cannot be auto-rebound while this device is only disabled.
    pub async fn disable_for_account(
        &self,
        uid: &str,
        reason: &str,
    ) -> Result<VirtualDevice, String> {
        let uid = uid.trim();
        let mut data = self.inner.data.lock().await;
        let Some(index) = data
            .devices
            .iter()
            .position(|d| d.state == STATE_ACTIVE && d.bound_uid.as_deref() == Some(uid))
        else {
            return Err("该账号没有生效中的虚拟设备。".into());
        };
        let now = now_rfc3339();
        {
            let device = &mut data.devices[index];
            device.state = STATE_DISABLED.into();
            device.disabled_at = Some(now.clone());
            device.disabled_reason = Some(reason.trim().to_string()).filter(|s| !s.is_empty());
            device.disabled_by = Some(uid.to_string());
        }
        let cloned = data.devices[index].clone();
        data.bindings.push(BindingEvent {
            at: now,
            kind: "disabled".into(),
            uid: uid.to_string(),
            device_id: cloned.id.clone(),
            note: format!(
                "停用 {}：{}",
                cloned.name,
                if reason.trim().is_empty() { "未填写原因" } else { reason.trim() }
            ),
        });
        self.persist(&data)?;
        Ok(cloned)
    }

    /// Re-enable a disabled device. It returns to the same account; refused
    /// if that account meanwhile received another active device.
    pub async fn enable(&self, device_ref: &str) -> Result<VirtualDevice, String> {
        let mut data = self.inner.data.lock().await;
        let Some(index) = data.devices.iter().position(|d| {
            d.id == device_ref || d.device_id == device_ref || d.name == device_ref
        }) else {
            return Err("找不到指定的虚拟设备。".into());
        };
        match data.devices[index].state.as_str() {
            STATE_ARCHIVED => return Err("归档设备需先恢复，再启用。".into()),
            STATE_ACTIVE => return Ok(data.devices[index].clone()),
            STATE_DISABLED => {}
            _ => return Err("该设备当前状态无法启用。".into()),
        }
        let self_id = data.devices[index].id.clone();
        let conflict = data.devices[index].bound_uid.clone().and_then(|uid| {
            data.devices
                .iter()
                .find(|d| {
                    d.state == STATE_ACTIVE
                        && d.bound_uid.as_deref() == Some(uid.as_str())
                        && d.id != self_id
                })
                .map(|other| (uid, other.name.clone()))
        });
        if let Some((_uid, other)) = conflict {
            return Err(format!(
                "该账号已启用另一台设备 {other}，请先停用或归档它，再启用这台。"
            ));
        }
        let now = now_rfc3339();
        let device = &mut data.devices[index];
        device.state = STATE_ACTIVE.into();
        device.disabled_at = None;
        device.disabled_reason = None;
        device.disabled_by = None;
        let cloned = device.clone();
        data.bindings.push(BindingEvent {
            at: now,
            kind: "enabled".into(),
            uid: cloned.bound_uid.clone().unwrap_or_default(),
            device_id: cloned.id.clone(),
            note: format!("重新启用 {}", cloned.name),
        });
        self.persist(&data)?;
        Ok(cloned)
    }

    /// Archive a device (retire). The record and its last binding stay for
    /// audit; a retired device never returns to the pool automatically and
    /// cannot be handed to another account. An archived row no longer holds
    /// its account, so the same account may afterwards receive a fresh
    /// device if the user explicitly allocates again.
    pub async fn archive(&self, device_ref: &str, reason: &str) -> Result<VirtualDevice, String> {
        let mut data = self.inner.data.lock().await;
        let Some(index) = data.devices.iter().position(|d| {
            d.id == device_ref || d.device_id == device_ref || d.name == device_ref
        }) else {
            return Err("找不到指定的虚拟设备。".into());
        };
        if data.devices[index].state == STATE_ARCHIVED {
            return Ok(data.devices[index].clone());
        }
        let now = now_rfc3339();
        let device = &mut data.devices[index];
        device.state = STATE_ARCHIVED.into();
        device.archived_at = Some(now.clone());
        device.archived_reason = Some(reason.trim().to_string()).filter(|s| !s.is_empty());
        device.disabled_at = None;
        device.disabled_reason = None;
        device.disabled_by = None;
        let cloned = device.clone();
        data.bindings.push(BindingEvent {
            at: now,
            kind: "archived".into(),
            uid: cloned.bound_uid.clone().unwrap_or_default(),
            device_id: cloned.id.clone(),
            note: format!(
                "归档 {}：{}",
                cloned.name,
                if reason.trim().is_empty() { "未填写原因" } else { reason.trim() }
            ),
        });
        self.persist(&data)?;
        Ok(cloned)
    }

    /// Undo an archive. The device becomes active only if its bound account
    /// has no other active device; otherwise it comes back as `disabled` so
    /// nothing changes behind the user's back.
    pub async fn restore(&self, device_ref: &str) -> Result<VirtualDevice, String> {
        let mut data = self.inner.data.lock().await;
        let Some(index) = data.devices.iter().position(|d| {
            d.id == device_ref || d.device_id == device_ref || d.name == device_ref
        }) else {
            return Err("找不到指定的虚拟设备。".into());
        };
        if data.devices[index].state != STATE_ARCHIVED {
            return Err("该设备未归档。".into());
        }
        let self_id = data.devices[index].id.clone();
        let uid = data.devices[index].bound_uid.clone();
        let busy = uid.as_ref().is_some_and(|uid| {
            data.devices.iter().any(|d| {
                d.state == STATE_ACTIVE && d.bound_uid.as_deref() == Some(uid.as_str()) && d.id != self_id
            })
        });
        let now = now_rfc3339();
        if uid.is_some() && busy {
            let device = &mut data.devices[index];
            device.state = STATE_DISABLED.into();
            device.disabled_at = Some(now.clone());
            device.disabled_reason = Some("原账号已有其他生效设备，恢复后保持停用".into());
        } else if uid.is_some() {
            data.devices[index].state = STATE_ACTIVE.into();
        } else {
            // Unbound spare archived earlier: restore only as disabled so it
            // is not silently offered for allocation again.
            let device = &mut data.devices[index];
            device.state = STATE_DISABLED.into();
            device.disabled_at = Some(now.clone());
            device.disabled_reason = Some("恢复的空闲设备需手动启用".into());
        }
        let device = &mut data.devices[index];
        device.archived_at = None;
        device.archived_reason = None;
        let cloned = device.clone();
        data.bindings.push(BindingEvent {
            at: now,
            kind: "restored".into(),
            uid: cloned.bound_uid.clone().unwrap_or_default(),
            device_id: cloned.id.clone(),
            note: format!(
                "恢复 {}（{}）",
                cloned.name,
                if cloned.state == STATE_ACTIVE { "生效" } else { "停用" }
            ),
        });
        self.persist(&data)?;
        Ok(cloned)
    }

    /// Permanently remove a device from the pool. Any state is accepted
    /// (active, disabled or archived); its `bound_uid` binding disappears with
    /// it, so the account it held becomes free and may receive a new device.
    /// `preferred` hints pointing to it and its per-day observations are
    /// dropped as well; a `deleted` audit row records what was removed.
    pub async fn delete(&self, device_ref: &str) -> Result<VirtualDevice, String> {
        let mut data = self.inner.data.lock().await;
        let Some(index) = data.devices.iter().position(|d| {
            d.id == device_ref || d.device_id == device_ref || d.name == device_ref
        }) else {
            return Err("找不到指定的虚拟设备。".into());
        };
        let removed = data.devices.remove(index);
        data.preferred.retain(|_, id| id != &removed.id);
        data.daily.retain(|key, row| {
            row.device_id != removed.id && !key.ends_with(&format!("|{}", removed.id))
        });
        data.bindings.push(BindingEvent {
            at: now_rfc3339(),
            kind: "deleted".into(),
            uid: removed.bound_uid.clone().unwrap_or_default(),
            device_id: removed.id.clone(),
            note: format!("删除 {}", removed.name),
        });
        self.persist(&data)?;
        Ok(removed)
    }

    /// Release the device(s) held by a removed account: its `bound_uid` is
    /// cleared so the device becomes a free spare again (active, not bound),
    /// its preferred hint is dropped, and a `released` binding event records
    /// why. Devices in `archived` state already hold nobody and are left as
    /// they are. Returns the released device names.
    pub async fn release_for_account(&self, uid: &str) -> Vec<String> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Vec::new();
        }
        let mut data = self.inner.data.lock().await;
        let now = now_rfc3339();
        let mut released = Vec::new();
        let mut events = Vec::new();
        for device in data.devices.iter_mut() {
            if device.state == STATE_ARCHIVED || device.bound_uid.as_deref() != Some(uid) {
                continue;
            }
            device.bound_uid = None;
            device.bound_at = None;
            device.state = STATE_ACTIVE.into();
            device.disabled_at = None;
            device.disabled_reason = None;
            device.disabled_by = None;
            released.push(device.name.clone());
            events.push(BindingEvent {
                at: now.clone(),
                kind: "released".into(),
                uid: uid.to_string(),
                device_id: device.id.clone(),
                note: format!("账号 {uid} 已移除，自动解绑 {}", device.name),
            });
        }
        data.bindings.extend(events);
        data.preferred.remove(uid);
        if !released.is_empty() {
            let _ = self.persist(&data);
        }
        released
    }

    /// Record what the status endpoint reported for `(uid, device)` today.
    pub async fn record_status(
        &self,
        uid: &str,
        device_id_value: &str,
        checked_in: Option<bool>,
        did_checked_in: Option<bool>,
        credits: Option<i64>,
        extra_credits: Option<i64>,
    ) {
        let day = self.today().await;
        let mut data = self.inner.data.lock().await;
        let Some(device) = data
            .devices
            .iter()
            .find(|d| d.device_id == device_id_value)
            .cloned()
        else {
            return;
        };
        if device.state == STATE_ARCHIVED {
            return;
        }
        let key = Self::daily_key(&day, uid, &device.id);
        let entry = data.daily.entry(key).or_insert_with(|| DailyObservation {
            day: day.clone(),
            uid: uid.to_string(),
            device_id: device.id.clone(),
            ..Default::default()
        });
        entry.checked_in = checked_in;
        entry.did_checked_in = did_checked_in;
        if credits.is_some() {
            entry.credits = credits;
        }
        if extra_credits.is_some() {
            entry.extra_credits = extra_credits;
        }
        let _ = self.persist(&data);
    }

    /// Record an explicit claim attempt. Only `claimed` increments the
    /// lifetime counters and stamps the last claimed day.
    pub async fn record_claim(
        &self,
        uid: &str,
        device_id_value: &str,
        outcome: &str,
        reward: Option<i64>,
        message: &str,
    ) -> Option<DailyObservation> {
        let day = self.today().await;
        let mut data = self.inner.data.lock().await;
        let device_index = data
            .devices
            .iter()
            .position(|d| d.device_id == device_id_value)?;
        let device_id = data.devices[device_index].id.clone();
        let device_name = data.devices[device_index].name.clone();
        let now = now_rfc3339();
        let key = Self::daily_key(&day, uid, &device_id);
        let cloned = {
            let entry = data.daily.entry(key).or_insert_with(|| DailyObservation {
                day: day.clone(),
                uid: uid.to_string(),
                device_id: device_id.clone(),
                ..Default::default()
            });
            entry.outcome = Some(outcome.to_string());
            if reward.is_some() {
                entry.reward = reward;
            }
            entry.message = Some(message.to_string());
            entry.attempted_at = Some(now.clone());
            match outcome {
                "claimed" => {
                    entry.checked_in = Some(true);
                    entry.did_checked_in = Some(true);
                }
                "already" => {
                    entry.checked_in = Some(true);
                }
                "device" => {
                    entry.checked_in = Some(false);
                    entry.did_checked_in = Some(true);
                }
                "error" => {}
                _ => {}
            }
            entry.clone()
        };
        if outcome == "claimed" {
            {
                let device = &mut data.devices[device_index];
                device.counters.claims = device.counters.claims.saturating_add(1);
                device.counters.last_claimed_day = Some(day.clone());
                if reward.is_some() {
                    device.counters.last_reward = reward;
                }
            }
            data.bindings.push(BindingEvent {
                at: now,
                kind: "claim".into(),
                uid: uid.to_string(),
                device_id: device_id.clone(),
                note: format!(
                    "{device_name} 领取成功{}",
                    reward.map(|r| format!(" +{r}")).unwrap_or_default()
                ),
            });
        }
        let _ = self.persist(&data);
        Some(cloned)
    }

    /// Today's observation for `(uid, device id value)`, if any.
    #[cfg(test)]
    pub async fn today_observation(&self, uid: &str, device_id_value: &str) -> Option<DailyObservation> {
        let day = self.today().await;
        let data = self.inner.data.lock().await;
        let device = data.devices.iter().find(|d| d.device_id == device_id_value)?;
        data.daily
            .get(&Self::daily_key(&day, uid, &device.id))
            .cloned()
    }

    /// Latest binding events first, capped for the overview panel.
    pub async fn recent_events(&self, limit: usize) -> Vec<BindingEvent> {
        let data = self.inner.data.lock().await;
        data.bindings.iter().rev().take(limit).cloned().collect()
    }

    pub async fn list(&self) -> Vec<VirtualDevice> {
        self.snapshot().await.devices
    }

    /// Today's observation rows.
    pub async fn todays_daily(&self) -> Vec<DailyObservation> {
        let day = self.today().await;
        let data = self.inner.data.lock().await;
        data.daily.values().filter(|o| o.day == day).cloned().collect()
    }

    /// Full snapshot for tests.
    #[cfg(test)]
    pub(crate) async fn debug_snapshot(&self) -> DeviceData {
        self.inner.data.lock().await.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> (tempfile::TempDir, VirtualDeviceManager) {
        let dir = tempfile::tempdir().unwrap();
        let manager = VirtualDeviceManager::load_with_host(dir.path(), None);
        (dir, manager)
    }

    #[tokio::test]
    async fn allocation_is_sticky_and_ids_have_the_client_shape() {
        let (_dir, manager) = manager();
        let first = manager.ensure_bound("uid-a").await.unwrap();
        assert_eq!(first.name, "win-01");
        assert_eq!(first.device_id.len(), 16);
        assert!(first.device_id.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(first.state, STATE_ACTIVE);
        assert_eq!(first.bound_uid.as_deref(), Some("uid-a"));
        let again = manager.ensure_bound("uid-a").await.unwrap();
        assert_eq!(again.id, first.id);
        assert_eq!(again.device_id, first.device_id);
        assert_eq!(manager.debug_snapshot().await.devices.len(), 1);
    }

    #[tokio::test]
    async fn distinct_accounts_never_share_a_device_and_persistence_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let manager = VirtualDeviceManager::load_with_host(dir.path(), Some("9988776655443322"));
        let a = manager.ensure_bound("uid-a").await.unwrap();
        let b = manager.ensure_bound("uid-b").await.unwrap();
        assert_ne!(a.device_id, b.device_id);
        assert_ne!(a.id, b.id);
        // The first account receives the seeded genuine host device; every
        // later (synthetic) device must differ from it.
        assert_eq!(a.device_id, "9988776655443322");
        assert_eq!(a.name, "本机设备");
        assert_ne!(b.device_id, "9988776655443322", "synthetic ids must differ from the host id");
        let reopened = VirtualDeviceManager::load_with_host(dir.path(), Some("9988776655443322"));
        let devices = reopened.debug_snapshot().await.devices;
        let bound: Vec<_> = devices
            .iter()
            .filter(|d| d.state == STATE_ACTIVE && d.bound_uid.is_some())
            .map(|d| (d.bound_uid.clone().unwrap(), d.device_id.clone()))
            .collect();
        assert!(bound.contains(&("uid-a".into(), a.device_id.clone())));
        assert!(bound.contains(&("uid-b".into(), b.device_id.clone())));
        assert_eq!(reopened.ensure_bound("uid-a").await.unwrap().device_id, a.device_id);
    }

    #[tokio::test]
    async fn host_device_is_seeded_once_and_preferred_for_first_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let manager = VirtualDeviceManager::load_with_host(dir.path(), Some("1234509876543210"));
        let devices = manager.debug_snapshot().await.devices;
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "本机设备");
        assert_eq!(devices[0].device_id, "1234509876543210");
        assert_eq!(devices[0].bound_uid, None);
        // First account gets the genuine host device; second gets synthetic.
        let first = manager.ensure_bound("uid-a").await.unwrap();
        assert_eq!(first.device_id, "1234509876543210");
        let second = manager.ensure_bound("uid-b").await.unwrap();
        assert_ne!(second.device_id, "1234509876543210");
        assert_eq!(second.device_id.len(), 16);
        // Reloading never seeds a second host row.
        let reopened = VirtualDeviceManager::load_with_host(dir.path(), Some("1234509876543210"));
        assert_eq!(reopened.debug_snapshot().await.devices.len(), 2);
    }

    #[tokio::test]
    async fn spare_devices_are_handed_out_before_new_ones_are_created() {
        let (_dir, manager) = manager();
        let spare = manager.create_unbound_with(None, None).await.unwrap();
        assert!(spare.bound_uid.is_none());
        let second = manager.create_unbound_with(None, None).await.unwrap();
        assert_ne!(second.device_id, spare.device_id);
        let bound = manager.ensure_bound("uid-a").await.unwrap();
        assert_eq!(bound.id, spare.id);
        assert_eq!(bound.device_id, spare.device_id);
        // The next allocation consumes the second spare before making a new one.
        let bound_b = manager.ensure_bound("uid-b").await.unwrap();
        assert_eq!(bound_b.id, second.id);
        let fresh = manager.ensure_bound("uid-b").await.unwrap();
        assert_eq!(fresh.id, second.id, "an existing spare keeps its binding");
        let another = manager.ensure_bound("uid-c").await.unwrap();
        assert_ne!(another.device_id, spare.device_id);
        assert_ne!(another.device_id, second.device_id);
    }

    #[tokio::test]
    async fn an_account_cannot_be_silently_rebound_or_a_device_reassigned() {
        let (_dir, manager) = manager();
        let a = manager.ensure_bound("uid-a").await.unwrap();
        let spare = manager.create_unbound_with(None, None).await.unwrap();
        let error = manager.bind(&spare.id, "uid-a").await.unwrap_err();
        assert!(error.contains(&a.name), "{error}");
        let error = manager.bind(&a.id, "uid-b").await.unwrap_err();
        assert!(error.contains("不会自动转给"), "{error}");
        let bound = manager.bind(&spare.id, "uid-b").await.unwrap();
        assert_eq!(bound.state, STATE_ACTIVE);
        assert_eq!(bound.bound_uid.as_deref(), Some("uid-b"));
        // Binding is idempotent for the same pair.
        assert_eq!(manager.bind("win-02", "uid-b").await.unwrap().id, bound.id);
    }

    #[tokio::test]
    async fn user_can_create_a_spare_device_on_either_platform_with_a_custom_name() {
        let (_dir, manager) = manager();
        // Factory: mac -> Apple profile, win -> Windows profile.
        let mac = manager
            .create_unbound_with(Some("macos"), Some("我的 MacBook"))
            .await
            .unwrap();
        assert_eq!(mac.profile.device_type, "macos");
        assert_eq!(mac.profile.brand, "Apple");
        assert_eq!(mac.profile.os_version, "macOS 15.2");
        assert_eq!(mac.name, "我的 MacBook");
        assert_eq!(mac.state, STATE_ACTIVE);
        assert!(mac.bound_uid.is_none());
        // Users may build up several spares; each is a distinct identity.
        let win = manager.create_unbound_with(Some("windows"), None).await.unwrap();
        assert_ne!(win.device_id, mac.device_id);
        assert_eq!(win.id.len(), 32);
        let mac2 = manager.create_unbound_with(Some("macos"), None).await.unwrap();
        assert_eq!(mac2.name, "mac-01");
        // Assign the mac to an account; the device profile is kept.
        let bound = manager.bind(&mac.id, "uid-a").await.unwrap();
        assert_eq!(bound.profile.device_type, "macos");
        assert_eq!(win.profile.device_type, "windows");
        assert_eq!(win.profile.brand, "83DG");
        assert_eq!(win.profile.os_version, "Windows 11");
        assert_eq!(win.name, "win-01", "windows default names use the win- prefix");
        // A duplicate custom name is refused.
        assert!(manager.create_unbound_with(Some("macos"), Some("我的 MacBook")).await.is_err());
        // Unknown platforms fall back to Windows; names are trimmed and capped.
        let other = manager.create_unbound_with(Some("linux"), Some("办公室电脑")).await.unwrap();
        assert_eq!(other.profile.device_type, "windows");
        assert_eq!(other.name, "办公室电脑");
        let too_long = "x".repeat(33);
        assert!(manager.create_unbound_with(Some("macos"), Some(&too_long)).await.is_err());
        // An explicit spare is still consumed first by the legacy auto-allocation helper.
        let fresh = manager.create_unbound_with(Some("macos"), Some("备用机")).await.unwrap();
        let got = manager.bind("备用机", "uid-z").await.unwrap();
        assert_eq!(got.id, fresh.id);
        assert_eq!(got.profile.device_type, "macos");
        // Persisted rows keep platform and custom labels.
        let snapshot = manager.debug_snapshot().await;
        let saved = snapshot.devices.iter().find(|d| d.id == mac.id).unwrap();
        assert_eq!(saved.name, "我的 MacBook");
        assert_eq!(saved.profile.device_type, "macos");
    }

    #[tokio::test]
    async fn disable_keeps_binding_and_enable_restores_the_same_device() {
        let (_dir, manager) = manager();
        let a = manager.ensure_bound("uid-a").await.unwrap();
        let disabled = manager
            .disable_for_account("uid-a", "本设备今日已被其他账号占用")
            .await
            .unwrap();
        assert_eq!(disabled.state, STATE_DISABLED);
        assert_eq!(disabled.bound_uid.as_deref(), Some("uid-a"));
        assert_eq!(disabled.disabled_by.as_deref(), Some("uid-a"));
        assert!(manager.disable_for_account("uid-a", "again").await.is_err());
        // A disabled device still owns its account: automatic allocation must
        // not replace it behind the user's back.
        let refused = manager.ensure_bound("uid-a").await.unwrap_err();
        assert!(refused.contains(&a.name), "{refused}");
        let held = manager.held_by("uid-a").await.unwrap();
        assert_eq!(held.id, a.id);
        assert_eq!(held.state, STATE_DISABLED);
        // No other account can take the held device.
        let error = manager.bind(&a.id, "uid-b").await.unwrap_err();
        assert!(error.contains("保留给另一个账号"), "{error}");
        // Enable returns the very same device to the same account.
        let restored = manager.enable(&a.id).await.unwrap();
        assert_eq!(restored.state, STATE_ACTIVE);
        assert_eq!(restored.device_id, a.device_id);
        assert_eq!(manager.ensure_bound("uid-a").await.unwrap().id, a.id);
    }

    #[tokio::test]
    async fn archived_devices_are_never_recycled_and_restore_is_explicit() {
        let (_dir, manager) = manager();
        let a = manager.ensure_bound("uid-a").await.unwrap();
        let archived = manager.archive(&a.id, "更换新机").await.unwrap();
        assert_eq!(archived.state, STATE_ARCHIVED);
        assert_eq!(archived.bound_uid.as_deref(), Some("uid-a"));
        // Archived devices cannot be bound to anyone, including other accounts.
        assert!(manager.bind(&a.id, "uid-c").await.is_err());
        // Archived no longer holds the account, so a fresh device may be
        // allocated; the archived row stays visible and is never returned.
        let fresh = manager.ensure_bound("uid-a").await.unwrap();
        assert_ne!(fresh.id, a.id);
        assert_ne!(fresh.device_id, a.device_id);
        let devices = manager.debug_snapshot().await.devices;
        assert_eq!(devices.len(), 2, "archived row is kept");
        assert_eq!(devices.iter().find(|d| d.id == a.id).unwrap().state, STATE_ARCHIVED);
        // Restoring the old one while a new one is active keeps it disabled.
        let restored = manager.restore(&a.id).await.unwrap();
        assert_eq!(restored.state, STATE_DISABLED);
        assert_eq!(manager.debug_snapshot().await.devices.len(), 2);
        let events = manager.recent_events(50).await;
        assert!(events.iter().any(|e| e.kind == "archived"));
        assert!(events.iter().any(|e| e.kind == "restored"));
    }

    #[tokio::test]
    async fn enable_refuses_when_the_account_already_has_another_active_device() {
        let (_dir, manager) = manager();
        let a = manager.ensure_bound("uid-a").await.unwrap();
        manager.archive(&a.id, "换机").await.unwrap();
        let fresh = manager.ensure_bound("uid-a").await.unwrap();
        let restored = manager.restore(&a.id).await.unwrap();
        assert_eq!(restored.state, STATE_DISABLED);
        let error = manager.enable(&a.id).await.unwrap_err();
        assert!(error.contains(&fresh.name), "{error}");
    }

    #[tokio::test]
    async fn rename_only_changes_the_label() {
        let (_dir, manager) = manager();
        let a = manager.ensure_bound("uid-a").await.unwrap();
        let renamed = manager.rename(&a.id, "办公室台式机").await.unwrap();
        assert_eq!(renamed.name, "办公室台式机");
        assert_eq!(renamed.device_id, a.device_id);
        assert!(manager.rename(&a.id, "  ").await.is_err());
    }

    #[tokio::test]
    async fn daily_observations_persist_and_only_claimed_counts_as_credit() {
        let dir = tempfile::tempdir().unwrap();
        let manager = VirtualDeviceManager::load_with_host(dir.path(), None);
        let a = manager.ensure_bound("uid-a").await.unwrap();
        manager
            .record_status("uid-a", &a.device_id, Some(false), Some(true), Some(120), Some(30))
            .await;
        let observed = manager.today_observation("uid-a", &a.device_id).await.unwrap();
        assert_eq!(observed.checked_in, Some(false));
        assert_eq!(observed.did_checked_in, Some(true));
        assert_eq!(observed.credits, Some(120));
        assert_eq!(observed.extra_credits, Some(30));
        let row = manager
            .record_claim("uid-a", &a.device_id, "claimed", Some(120), "签到成功")
            .await
            .unwrap();
        assert_eq!(row.outcome.as_deref(), Some("claimed"));
        let reopened = VirtualDeviceManager::load_with_host(dir.path(), None);
        let again = reopened.ensure_bound("uid-a").await.unwrap();
        assert_eq!(again.counters.claims, 1);
        assert_eq!(again.counters.last_reward, Some(120));
        assert_eq!(again.counters.last_claimed_day, Some(beijing_day(Utc::now())));
        assert_eq!(again.counters.last_claimed_day.as_deref().unwrap().len(), 10);
        // A device-dimension refusal never increments lifetime claims.
        let b = manager.ensure_bound("uid-b").await.unwrap();
        manager
            .record_claim("uid-b", &b.device_id, "device", None, "本设备今日已签到")
            .await;
        let b_again = manager
            .debug_snapshot()
            .await
            .devices
            .into_iter()
            .find(|d| d.id == b.id)
            .unwrap();
        assert_eq!(b_again.counters.claims, 0);
        // The archived device does not accept new observations.
        manager.archive(&a.id, "x").await.unwrap();
        let before = manager.today_observation("uid-a", &a.device_id).await.unwrap();
        manager
            .record_status("uid-a", &a.device_id, Some(true), Some(true), None, None)
            .await;
        let after = manager.today_observation("uid-a", &a.device_id).await.unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn beijing_day_rolls_at_utc_1600() {
        use chrono::TimeZone;
        let before = Utc.with_ymd_and_hms(2026, 12, 27, 15, 59, 59).unwrap();
        let after = Utc.with_ymd_and_hms(2026, 12, 27, 16, 0, 0).unwrap();
        assert_eq!(beijing_day(before), "2026-12-27");
        assert_eq!(beijing_day(after), "2026-12-28");
    }

    #[tokio::test]
    async fn a_legacy_file_with_duplicate_active_bindings_is_normalized_without_deleting() {
        let dir = tempfile::tempdir().unwrap();
        let bad = serde_json::json!({
            "version": 1,
            "devices": [
                {"id":"d1","name":"vdev-01","deviceId":"1000000000000001","state":"active","boundUid":"uid-a","createdAt":"x","profile":{"brand":"83DG","deviceType":"windows","osVersion":"Windows 11","appVersion":"default"}},
                {"id":"d2","name":"vdev-02","deviceId":"1000000000000002","state":"active","boundUid":"uid-a","createdAt":"y","profile":{"brand":"83DG","deviceType":"windows","osVersion":"Windows 11","appVersion":"default"}},
                {"id":"d3","name":"vdev-03","deviceId":"1000000000000003","state":"","boundUid":"uid-b","createdAt":"z"}
            ]
        });
        std::fs::write(dir.path().join("virtual-devices.json"), bad.to_string()).unwrap();
        let manager = VirtualDeviceManager::load_with_host(dir.path(), None);
        let devices = manager.debug_snapshot().await.devices;
        assert_eq!(devices.len(), 3, "no device row is dropped");
        let active: Vec<_> = devices.iter().filter(|d| d.state == STATE_ACTIVE).collect();
        assert_eq!(active.len(), 2);
        assert_eq!(devices.iter().find(|d| d.id == "d1").unwrap().state, STATE_ACTIVE);
        assert_eq!(devices.iter().find(|d| d.id == "d2").unwrap().state, STATE_DISABLED);
        // Empty state with a bound account is treated as an active binding.
        assert_eq!(devices.iter().find(|d| d.id == "d3").unwrap().state, STATE_ACTIVE);
        // Omitted profile defaults to the platform profile.
        assert_eq!(
            devices.iter().find(|d| d.id == "d3").unwrap().profile,
            DeviceProfile::platform_default()
        );
    }

    #[tokio::test]
    async fn delete_removes_the_device_and_releases_its_account() {
        let (dir, devices) = manager();
        let bound = devices.ensure_bound("uid-a").await.unwrap();
        // A daily observation for the device to be deleted.
        devices
            .record_status("uid-a", &bound.device_id, Some(false), Some(false), Some(50), Some(100))
            .await;
        let spare = devices.create_unbound_with(None, Some("空闲一号")).await.unwrap();
        devices.bind(&spare.id, "uid-b").await.unwrap();

        let removed = devices.delete(&bound.id).await.unwrap();
        assert_eq!(removed.id, bound.id);
        let left = devices.list().await;
        assert!(left.iter().all(|d| d.id != bound.id), "deleted device is gone");
        assert!(left.iter().any(|d| d.id == spare.id), "other devices stay");
        // The account it held is free again and may take a new device.
        assert!(devices.held_by("uid-a").await.is_none());
        let fresh = devices.ensure_bound("uid-a").await.unwrap();
        assert_ne!(fresh.id, bound.id);
        // A `deleted` audit row records the removal.
        let events = devices.recent_events(20).await;
        assert!(events.iter().any(|e| e.kind == "deleted" && e.device_id == bound.id));
        // Observations for the deleted device are dropped with it.
        let persisted = std::fs::read_to_string(dir.path().join(POOL_FILE)).unwrap();
        let data: serde_json::Value = serde_json::from_str(&persisted).unwrap();
        let daily = data["daily"].as_object().unwrap();
        assert!(daily.values().all(|row| row["deviceId"] != serde_json::json!(bound.id)));

        // Deleting an unknown device is an error.
        assert!(devices.delete("no-such-device").await.is_err());
    }

    #[tokio::test]
    async fn releasing_a_removed_account_frees_its_devices_and_survives_restart() {
        let (dir, devices) = manager();
        // uid-a holds an active device, uid-b holds a disabled one; uid-c is untouched.
        let a = devices.ensure_bound("uid-a").await.unwrap();
        let b = devices.ensure_bound("uid-b").await.unwrap();
        devices.disable_for_account("uid-b", "稍后启用").await.unwrap();
        let c = devices.ensure_bound("uid-c").await.unwrap();
        // An archived device keeps its record and is not touched.
        let archived = devices.ensure_bound("uid-d").await.unwrap();
        devices.archive(&archived.id, "退役").await.unwrap();

        let released = devices.release_for_account("uid-a").await;
        assert_eq!(released, vec![a.name.clone()]);
        let after_a = devices.resolve(&a.id).await.unwrap();
        assert!(after_a.bound_uid.is_none());
        assert_eq!(after_a.state, STATE_ACTIVE);
        assert!(after_a.bound_at.is_none());
        assert!(devices.held_by("uid-a").await.is_none());

        // A disabled device of the removed account is released as well and
        // loses its disabled markers.
        let released = devices.release_for_account("uid-b").await;
        assert_eq!(released, vec![b.name.clone()]);
        let after_b = devices.resolve(&b.id).await.unwrap();
        assert!(after_b.bound_uid.is_none());
        assert_eq!(after_b.state, STATE_ACTIVE);
        assert!(after_b.disabled_at.is_none());
        assert!(after_b.disabled_reason.is_none());
        assert!(after_b.disabled_by.is_none());

        // Unrelated accounts and archived records are untouched.
        assert_eq!(devices.held_by("uid-c").await.unwrap().id, c.id);
        let still_archived = devices.resolve(&archived.id).await.unwrap();
        assert_eq!(still_archived.state, STATE_ARCHIVED);
        assert_eq!(still_archived.bound_uid.as_deref(), Some("uid-d"));

        // A `released` audit row records why each device was freed.
        let events = devices.recent_events(30).await;
        assert!(events.iter().any(|e| e.kind == "released" && e.device_id == a.id && e.uid == "uid-a"));
        assert!(events.iter().any(|e| e.kind == "released" && e.device_id == b.id && e.uid == "uid-b"));

        // The freed devices are free spares again: they survive a restart as
        // spares (not turned into disabled rows) and are consumed by the next
        // account that needs a device.
        let reopened = VirtualDeviceManager::load_with_host(dir.path(), None);
        let a_after = reopened.resolve(&a.id).await.unwrap();
        assert_eq!(a_after.state, STATE_ACTIVE);
        assert!(a_after.bound_uid.is_none());
        let next = reopened.ensure_bound("uid-e").await.unwrap();
        assert!(next.id == a.id || next.id == b.id, "a released spare is reused first");
        // Releasing an account that holds nothing is a no-op.
        assert!(reopened.release_for_account("uid-nobody").await.is_empty());
    }

    #[tokio::test]
    async fn legacy_active_rows_without_an_account_stay_free_spares_after_reload() {
        let dir = tempfile::tempdir().unwrap();
        let file = serde_json::json!({
            "version": 3,
            "devices": [
                {"id":"s1","name":"空闲一号","deviceId":"1000000000000001","state":"active","boundUid":null,"createdAt":"x"},
                {"id":"s2","name":"无状态","deviceId":"1000000000000002","state":"","boundUid":null,"createdAt":"y"}
            ]
        });
        std::fs::write(dir.path().join(POOL_FILE), file.to_string()).unwrap();
        let devices = VirtualDeviceManager::load_with_host(dir.path(), None);
        let snapshot = devices.debug_snapshot().await.devices;
        for id in ["s1", "s2"] {
            let d = snapshot.iter().find(|d| d.id == id).unwrap();
            assert_eq!(d.state, STATE_ACTIVE, "{id} stays a free spare");
            assert!(d.disabled_at.is_none(), "{id} is not marked disabled");
        }
    }
}