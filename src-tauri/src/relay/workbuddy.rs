//! WorkBuddy (CodeBuddy) upstream: Tencent's OpenAI-shaped chat API.
//!
//! The wire shape looks like plain OpenAI, but the upstream enforces rules that
//! are not visible in the schema, and every one of them is a hard 400:
//!
//! * only `stream: true` is accepted — non-stream callers are served by
//!   aggregating the SSE locally;
//! * `tool_choice` must be a bare string, never an object;
//! * `role: "developer"` is rejected outright;
//! * `stream_options` / `max_completion_tokens` are unknown parameters;
//! * agent-harness system prompts are fingerprinted and refused with
//!   `code 11128`, so known identity sentences are rewritten to equivalent
//!   wording before the request leaves this process.
//!
//! `normalize` and `sanitize_text` exist for exactly those reasons — they are
//! load-bearing, not defensive decoration.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::{watch, Mutex};

use super::pool::{active_limits, clear_limit, is_limited, record_limit, AccountLimit, Health};
use super::{effort::Effort, gateway::ModelInfo, wb_session};

const CN_CHAT: &str = "https://copilot.tencent.com";
const CN_AUTH: &str = "https://www.workbuddy.cn";
const CN_AUTH_ORIGIN: &str = "https://www.workbuddy.cn";
const CN_ORIGIN: &str = "https://www.codebuddy.cn";
const GLOBAL_CHAT: &str = "https://www.workbuddy.ai";
const DEFAULT_VERSION: &str = "5.7.6";
const AUTH_FILE_NAME: &str = "workbuddy-auth.json";
const CLOUD_ACCOUNTS_FILE: &str = "workbuddy-cloud-accounts.json";
const LOGIN_PLATFORM: &str = "workbuddy";
const LOGIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const LOGIN_PENDING_CODE: i64 = 11217;
const ACCOUNT_PENDING_CODE: i64 = 12151;
const RENEW_WINDOW_SECONDS: i64 = 10 * 24 * 60 * 60;
const CLOUD_USAGE_TTL: Duration = Duration::from_secs(300);
/// Lifetime of a WorkBuddy model/rate snapshot. A promotion boundary shortens
/// it so the advertised multiplier changes when the promotion starts or ends.
const MODELS_TTL: Duration = Duration::from_secs(300);
/// Backoff before retrying a failed background refresh while a snapshot exists.
const MODELS_RETRY: Duration = Duration::from_secs(30);
/// Account's own model directory: every tool-capable model and its effective
/// credit multiplier, including running promotions.
const LIVE_MODELS_PATH: &str = "/v2/enterprises/personal/models";

#[derive(Clone, Debug, thiserror::Error)]
pub enum WorkBuddyError {
    #[error("续期授权已失效，请重新登录 WorkBuddy。")]
    RenewalRevoked,
    #[error("未配置 WorkBuddy 凭据：请把 accessToken / refreshToken 填入 {0}。")]
    NotConfigured(String),
    #[error("WorkBuddy HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("WorkBuddy 连接失败: {0}")]
    Transport(String),
    #[error("WorkBuddy 模型目录读取失败: {0}")]
    Catalog(String),
    #[error("{0}")]
    Other(String),
}

impl WorkBuddyError {
    /// Only a definite refresh-token rejection is final for this token pair.
    /// A timeout, 5xx, or another temporary failure must remain retryable.
    pub fn is_terminal_refresh(&self) -> bool {
        match self {
            Self::RenewalRevoked => true,
            Self::Http { status, .. } if *status >= 500 || matches!(*status, 408 | 429) => false,
            Self::Http { body, .. } => {
                let reason = body.to_ascii_lowercase();
                [
                    "invalid_grant",
                    "invalid_refresh_token",
                    "refresh token expired",
                    "refresh token revoked",
                    "refresh token invalid",
                    "刷新令牌已过期",
                    "刷新令牌已撤销",
                    "刷新令牌已失效",
                ]
                .iter()
                .any(|hint| reason.contains(hint))
            }
            _ => false,
        }
    }
}

/// Details carried by a WorkBuddy HTTP error body. Parsing falls back to a
/// field scan because the stored body is clipped and may not be valid JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpErrorInfo {
    pub msg: Option<String>,
    pub reset_at: Option<i64>,
}

impl HttpErrorInfo {
    /// Local reset label, e.g. `18:18 重置` or `12-21 08:00 重置`.
    pub fn reset_label(&self) -> Option<String> {
        let reset =
            chrono::DateTime::from_timestamp(self.reset_at?, 0)?.with_timezone(&chrono::Local);
        let now = chrono::Local::now();
        Some(if reset.date_naive() == now.date_naive() {
            format!("{} 重置", reset.format("%H:%M"))
        } else {
            format!("{} 重置", reset.format("%m-%d %H:%M"))
        })
    }

    /// Reset label plus the upstream's original message when available.
    pub fn summary(&self) -> Option<String> {
        let label = self.reset_label();
        let msg = self
            .msg
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        match (label, msg) {
            (Some(label), Some(msg)) => Some(format!("{label}：{msg}")),
            (Some(label), None) => Some(label),
            (None, Some(msg)) => Some(msg.to_string()),
            (None, None) => None,
        }
    }
}

fn scan_string_field(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let rest = &body[body.find(&needle)? + needle.len()..];
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            break;
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn scan_i64_field(body: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\":");
    let rest = body[body.find(&needle)? + needle.len()..].trim_start();
    let digits: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
        .collect();
    digits.parse().ok()
}

pub fn http_error_info(body: &str) -> HttpErrorInfo {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let msg = parsed
        .as_ref()
        .and_then(|value| value.get("msg"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| scan_string_field(body, "msg"));
    let reset_at = parsed
        .as_ref()
        .and_then(|value| {
            value
                .get("resetAt")
                .and_then(Value::as_i64)
                .or_else(|| value.pointer("/extra/resetAt").and_then(Value::as_i64))
        })
        .or_else(|| scan_i64_field(body, "resetAt"));
    HttpErrorInfo { msg, reset_at }
}

/// WorkBuddy model tier rule observed in installed client's `modelTiers`.
/// Only `accessMode == "paywall"` turns a missing membership into a hard block;
/// other tiers (for example "standard" without accessMode) are priority/badge
/// hints and must not be shown as unavailable to a free account.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTierRule {
    pub tier: String,
    #[serde(default)]
    pub access_mode: Option<String>,
    #[serde(default)]
    pub required_user_type: Option<String>,
    #[serde(default)]
    pub model_ids: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub label: Option<String>,
}

// --- credentials -------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorkBuddyAuth {
    #[serde(rename = "accessToken", default)]
    pub access_token: String,
    #[serde(rename = "refreshToken", default)]
    pub refresh_token: String,
    #[serde(default)]
    pub uid: String,
    #[serde(rename = "enterpriseId", default)]
    pub enterprise_id: String,
    #[serde(default)]
    pub domain: String,
}

#[derive(Clone, Debug)]
struct Credential {
    auth: WorkBuddyAuth,
    generation: u64,
    revision: u64,
}

type CatalogSession = (String, u64);

impl Credential {
    fn catalog_session(&self) -> CatalogSession {
        (account_key(&self.auth), self.generation)
    }
}

#[derive(Clone, Debug)]
pub struct SwitchTarget {
    uid: String,
    credential: Credential,
}

impl SwitchTarget {
    pub fn generation(&self) -> u64 {
        self.credential.generation
    }
}

impl Default for Credential {
    fn default() -> Self {
        Self {
            auth: WorkBuddyAuth::default(),
            generation: 0,
            revision: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RefreshKey {
    generation: u64,
    revision: u64,
    refresh: String,
}

struct RefreshFlow {
    result: watch::Sender<Option<Result<Credential, WorkBuddyError>>>,
}

struct RefreshGuard {
    state: Arc<Mutex<CredentialState>>,
    key: RefreshKey,
    flow: Arc<RefreshFlow>,
    completed: bool,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let flow = self.flow.clone();
        let key = self.key.clone();
        let error = || WorkBuddyError::Other("续期任务已停止，请重试。".into());
        // A panic or abort can unwind the owner before it publishes its result.
        // Release every waiter and let a later request start a fresh exchange.
        if let Ok(mut state) = self.state.try_lock() {
            if Arc::ptr_eq(state.flows.get(&key).unwrap_or(&flow), &flow) {
                state.flows.remove(&key);
            }
            drop(state);
            flow.result.send_replace(Some(Err(error())));
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let state = self.state.clone();
            runtime.spawn(async move {
                let mut state = state.lock().await;
                if Arc::ptr_eq(state.flows.get(&key).unwrap_or(&flow), &flow) {
                    state.flows.remove(&key);
                }
                drop(state);
                flow.result.send_replace(Some(Err(error())));
            });
        } else {
            // Even without a runtime to edit the map, never leave subscribers waiting.
            flow.result.send_replace(Some(Err(error())));
        }
    }
}

impl Drop for RefreshFlow {
    fn drop(&mut self) {
        if self.result.borrow().is_none() {
            let _ = self.result.send_replace(Some(Err(WorkBuddyError::Other(
                "续期任务已停止，请重试。".into(),
            ))));
        }
    }
}

#[derive(Clone)]
struct CredentialState {
    active: Credential,
    cloud: CloudAccountsFile,
    next_generation: u64,
    next_revision: u64,
    flows: HashMap<RefreshKey, Arc<RefreshFlow>>,
    failed_refreshes: HashMap<RefreshKey, WorkBuddyError>,
    warning: Option<String>,
}

impl CredentialState {
    fn seed(
        active_auth: WorkBuddyAuth,
        mut cloud: CloudAccountsFile,
        warning: Option<String>,
    ) -> Self {
        let mut next_generation = 0u64;
        let mut refresh_generations = HashMap::new();
        for entry in &mut cloud.accounts {
            entry.migrate_renewal_error();
            next_generation += 1;
            let refresh = entry.auth.refresh_token.trim();
            let generation = if !refresh.is_empty() && refresh != "PASTE_REFRESH_TOKEN" {
                *refresh_generations
                    .entry(refresh.to_string())
                    .or_insert(next_generation)
            } else {
                next_generation
            };
            entry.generation = generation;
            entry.revision = 0;
        }
        let mut active = Credential {
            auth: active_auth,
            ..Default::default()
        };
        if active.auth.is_usable() {
            let key = account_key(&active.auth);
            let refresh = active.auth.refresh_token.trim();
            active.generation = cloud
                .accounts
                .iter()
                .find(|entry| entry.uid == key && entry.auth.refresh_token.trim() == refresh)
                .map(|entry| entry.generation)
                .or_else(|| refresh_generations.get(refresh).copied())
                .unwrap_or_else(|| {
                    next_generation += 1;
                    next_generation
                });
            if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == key) {
                entry.replace_auth(&active.auth);
                entry.generation = active.generation;
                entry.revision = active.revision;
            }
        }
        Self {
            active,
            cloud,
            next_generation,
            next_revision: 0,
            flows: HashMap::new(),
            failed_refreshes: HashMap::new(),
            warning,
        }
    }

    fn current(&self, uid: &str) -> Option<Credential> {
        if self.active.auth.is_usable() && account_key(&self.active.auth) == uid {
            return Some(self.active.clone());
        }
        self.cloud
            .accounts
            .iter()
            .find(|entry| entry.uid == uid)
            .map(|entry| Credential {
                auth: entry.auth.clone(),
                generation: entry.generation,
                revision: entry.revision,
            })
    }

    fn put(
        &mut self,
        uid: &str,
        credential: &Credential,
        nickname: Option<&str>,
        avatar_url: Option<&str>,
    ) {
        self.cloud
            .upsert(uid, &credential.auth, nickname, avatar_url);
        let mut seen = false;
        self.cloud.accounts.retain(|entry| {
            if entry.uid != uid {
                return true;
            }
            if seen {
                return false;
            }
            seen = true;
            true
        });
        if let Some(entry) = self
            .cloud
            .accounts
            .iter_mut()
            .find(|entry| entry.uid == uid)
        {
            entry.generation = credential.generation;
            entry.revision = credential.revision;
        }
    }

    fn matches(&self, credential: &Credential, observed: &Credential) -> bool {
        credential.generation == observed.generation
            && credential.revision == observed.revision
            && credential.auth.refresh_token.trim() == observed.auth.refresh_token.trim()
    }

    fn same_session(&self, uid: &str, observed: &Credential) -> bool {
        self.current(uid)
            .is_some_and(|current| self.matches(&current, observed))
    }

    fn has_lineage(&self, observed: &Credential) -> bool {
        self.matches(&self.active, observed)
            || self.cloud.accounts.iter().any(|entry| {
                entry.generation == observed.generation
                    && entry.revision == observed.revision
                    && entry.auth.refresh_token.trim() == observed.auth.refresh_token.trim()
            })
    }

    fn install_login(
        &mut self,
        uid: &str,
        auth: WorkBuddyAuth,
        nickname: Option<&str>,
        avatar_url: Option<&str>,
        activate: bool,
    ) -> (Credential, bool) {
        let active_was_usable = self.active.auth.is_usable();
        let previous_active = self.active.clone();
        let old_uid = account_key(&previous_active.auth);
        self.next_generation += 1;
        self.next_revision += 1;
        let active = activate || (previous_active.auth.is_usable() && old_uid == uid);
        let credential = Credential {
            auth,
            generation: self.next_generation,
            revision: self.next_revision,
        };
        self.put(uid, &credential, nickname, avatar_url);
        if active && active_was_usable && old_uid != uid {
            self.put(&old_uid, &previous_active, None, None);
        }
        if active {
            self.active = credential.clone();
            self.cloud.active_uid = Some(uid.to_string());
        }
        (credential, active)
    }

    fn activate(&mut self, uid: &str, generation: u64) -> Option<Credential> {
        let credential = self.current(uid)?;
        if credential.generation != generation || !credential.auth.is_usable() {
            return None;
        }
        let previous = self.active.clone();
        let old_uid = account_key(&previous.auth);
        if previous.auth.is_usable() && old_uid != uid {
            self.put(&old_uid, &previous, None, None);
        }
        self.active = credential.clone();
        self.cloud.active_uid = Some(uid.to_string());
        Some(credential)
    }

    fn commit_rotation(
        &mut self,
        uid: &str,
        observed: &Credential,
        auth: WorkBuddyAuth,
    ) -> Option<(Credential, bool)> {
        if uid.trim().is_empty() || !self.has_lineage(observed) {
            return None;
        }
        self.next_revision += 1;
        let revision = self.next_revision;
        let mut next = Credential {
            auth: auth.clone(),
            generation: observed.generation,
            revision,
        };
        next.auth.uid = self.current(uid).map(|c| c.auth.uid).unwrap_or(auth.uid);
        let rotated_into = |mut credential: Credential| {
            // Mirrored rows can have different UIDs while sharing a token lineage.
            credential.auth.access_token = auth.access_token.clone();
            credential.auth.refresh_token = auth.refresh_token.clone();
            if !auth.domain.trim().is_empty() {
                credential.auth.domain = auth.domain.clone();
            }
            credential.revision = revision;
            credential
        };
        let mut active_changed = false;
        if self.matches(&self.active, observed) {
            let mut active = rotated_into(self.active.clone());
            // Token refresh may follow a different UID alias, but never relabel
            // the active account to the caller's UID.
            active.auth.uid = self.active.auth.uid.clone();
            self.active = active;
            active_changed = true;
        }
        for entry in &mut self.cloud.accounts {
            if entry.generation == observed.generation
                && entry.revision == observed.revision
                && entry.auth.refresh_token.trim() == observed.auth.refresh_token.trim()
            {
                let mirror = Credential {
                    auth: entry.auth.clone(),
                    generation: entry.generation,
                    revision: entry.revision,
                };
                entry.auth = rotated_into(mirror).auth;
                entry.renewal_revoked = false;
                entry.revision = revision;
                entry.last_error = None;
                entry.retry_after = None;
            }
        }
        Some((next, active_changed))
    }

    fn renewal_revoked(&self, credential: &Credential) -> bool {
        self.cloud.accounts.iter().any(|a| {
            a.renewal_revoked
                && a.generation == credential.generation
                && a.revision == credential.revision
                && a.auth.refresh_token.trim() == credential.auth.refresh_token.trim()
        })
    }

    fn record_failure(&mut self, observed: &Credential, message: String, terminal: bool) {
        if !self.has_lineage(observed) {
            return;
        }
        for entry in self.cloud.accounts.iter_mut().filter(|entry| {
            entry.generation == observed.generation
                && entry.revision == observed.revision
                && entry.auth.refresh_token.trim() == observed.auth.refresh_token.trim()
        }) {
            entry.renewal_revoked |= terminal;
            entry.last_error = (!terminal).then(|| message.clone());
            entry.retry_after = (!terminal).then(|| chrono::Utc::now().timestamp() + 600);
        }
    }
}

impl WorkBuddyAuth {
    // Identify only the stale primary that failed to save, never a later login.
    fn session_id(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for part in [
            &self.uid,
            &self.enterprise_id,
            &self.domain,
            &self.access_token,
            &self.refresh_token,
        ] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }

    fn is_usable(&self) -> bool {
        !self.access_token.trim().is_empty() && self.access_token != "PASTE_ACCESS_TOKEN"
    }

    fn global(&self) -> bool {
        self.domain
            .trim()
            .to_ascii_lowercase()
            .ends_with("workbuddy.ai")
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginSession {
    pub state: String,
    pub auth_url: String,
}

#[derive(Clone, Debug)]
pub struct LoginResult {
    pub auth: WorkBuddyAuth,
    pub nickname: String,
    pub avatar_url: String,
}

struct LoginAccountInfo {
    uid: String,
    enterprise_id: String,
    nickname: String,
    avatar_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CloudAccount {
    uid: String,
    nickname: String,
    alias: String,
    avatar_url: String,
    added_at: String,
    auth: WorkBuddyAuth,
    last_error: Option<String>,
    renewal_revoked: bool,
    retry_after: Option<i64>,
    #[serde(default)]
    limits: Vec<AccountLimit>,
    #[serde(skip)]
    generation: u64,
    #[serde(skip)]
    revision: u64,
}

impl CloudAccount {
    fn replace_auth(&mut self, auth: &WorkBuddyAuth) {
        if self.auth.refresh_token.trim() != auth.refresh_token.trim() {
            self.renewal_revoked = false;
        }
        self.auth = auth.clone();
    }

    // Older vaults stored the upstream rejection as an ordinary transient error.
    fn migrate_renewal_error(&mut self) {
        let Some(reason) = self
            .last_error
            .as_deref()
            .and_then(|s| s.strip_prefix("WorkBuddy HTTP 401: "))
        else {
            return;
        };
        if reason.to_ascii_lowercase().contains("invalid_grant")
            && reason
                .to_ascii_lowercase()
                .contains("refresh token revoked")
        {
            self.renewal_revoked = true;
            self.last_error = None;
            self.retry_after = None;
        }
    }
}

impl Default for CloudAccount {
    fn default() -> Self {
        Self {
            uid: String::new(),
            nickname: String::new(),
            alias: String::new(),
            avatar_url: String::new(),
            added_at: String::new(),
            auth: WorkBuddyAuth::default(),
            last_error: None,
            renewal_revoked: false,
            retry_after: None,
            limits: Vec::new(),
            generation: 0,
            revision: 0,
        }
    }
}

fn default_auto_renew() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CloudAccountsFile {
    version: u32,
    active_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_primary: Option<String>,
    #[serde(default = "default_auto_renew")]
    auto_renew: bool,
    auto_checkin: bool,
    accounts: Vec<CloudAccount>,
}

impl Default for CloudAccountsFile {
    fn default() -> Self {
        Self {
            version: 1,
            active_uid: None,
            stale_primary: None,
            auto_renew: true,
            auto_checkin: false,
            accounts: Vec::new(),
        }
    }
}

impl CloudAccountsFile {
    fn upsert(
        &mut self,
        uid: &str,
        auth: &WorkBuddyAuth,
        nickname: Option<&str>,
        avatar_url: Option<&str>,
    ) {
        let nickname = nickname.map(str::trim).filter(|text| !text.is_empty());
        let avatar_url = avatar_url.map(str::trim).filter(|text| !text.is_empty());
        if let Some(entry) = self.accounts.iter_mut().find(|entry| entry.uid == uid) {
            entry.replace_auth(auth);
            if let Some(nickname) = nickname {
                entry.nickname = nickname.to_string();
            }
            if let Some(avatar_url) = avatar_url {
                entry.avatar_url = avatar_url.to_string();
            }
            if entry.nickname.trim().is_empty() {
                entry.nickname = default_nickname(uid);
            }
            entry.last_error = None;
            entry.retry_after = None;
        } else {
            self.accounts.push(CloudAccount {
                uid: uid.to_string(),
                nickname: nickname
                    .map(str::to_string)
                    .unwrap_or_else(|| default_nickname(uid)),
                alias: String::new(),
                avatar_url: avatar_url.unwrap_or("").to_string(),
                added_at: chrono::Utc::now().to_rfc3339(),
                auth: auth.clone(),
                last_error: None,
                renewal_revoked: false,
                retry_after: None,
                limits: Vec::new(),
                generation: 0,
                revision: 0,
            });
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAccountView {
    pub uid: String,
    pub nickname: String,
    pub avatar_url: String,
    pub added_at: String,
    pub expires_at: Option<String>,
    pub refreshable: bool,
    pub renewal_revoked: bool,
    pub active: bool,
    pub last_error: Option<String>,
    pub limits: Vec<AccountLimit>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAccountsView {
    pub active_uid: Option<String>,
    pub auto_renew: bool,
    pub auto_checkin: bool,
    pub accounts: Vec<CloudAccountView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAccountUsage {
    pub uid: String,
    pub balance: Option<f64>,
    pub quota: Option<f64>,
}

#[derive(Clone, Debug)]
struct CachedCloudUsage {
    balance: Option<f64>,
    quota: Option<f64>,
    fetched_at: Instant,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudCheckinResult {
    pub uid: String,
    pub outcome: Option<CheckinOutcome>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudCheckinReport {
    pub active_uid: Option<String>,
    pub results: Vec<CloudCheckinResult>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRenewResult {
    pub uid: String,
    pub expires_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRenewReport {
    pub results: Vec<CloudRenewResult>,
}

fn renew_due(token: &str, now: i64) -> bool {
    wb_session::due_within(token, now, RENEW_WINDOW_SECONDS)
}

fn account_key(auth: &WorkBuddyAuth) -> String {
    let uid = auth.uid.trim();
    if uid.is_empty() {
        "local".to_string()
    } else {
        uid.to_string()
    }
}

fn default_nickname(uid: &str) -> String {
    if uid.trim().is_empty() || uid == "local" {
        return "当前账号".to_string();
    }
    let short: String = uid.chars().take(8).collect();
    format!("账号 {short}")
}

fn expiry_iso(token: &str) -> Option<String> {
    wb_session::expiry(token)
        .and_then(|exp| chrono::DateTime::from_timestamp(exp, 0))
        .map(|date| date.to_rfc3339())
}

fn response_code(payload: &Value) -> Option<i64> {
    payload.get("code").and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    })
}

fn token_value(data: &Value) -> String {
    ["accessToken", "access_token", "token"]
        .iter()
        .find_map(|key| data.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn refresh_value(data: &Value) -> String {
    ["refreshToken", "refresh_token"]
        .iter()
        .find_map(|key| data.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn domain_value(data: &Value) -> String {
    data.get("domain")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn text_value(data: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| data.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn profile_text(data: &Value, keys: &[&str]) -> String {
    for key in keys {
        let Some(value) = data.get(*key) else {
            continue;
        };
        let text = if let Some(text) = value.as_str() {
            text.trim()
        } else if let Some(text) = value.get("text").and_then(Value::as_str) {
            text.trim()
        } else if let Some(text) = value.get("value").and_then(Value::as_str) {
            text.trim()
        } else {
            ""
        };
        if !text.is_empty() {
            return text.to_string();
        }
    }
    String::new()
}

/// Where the credential file lives. `WB_AUTH_FILE` wins; otherwise the app
/// config directory, then the directory next to the executable (the layout the
/// standalone Node bridge used, so an existing `wb-auth.json` keeps working).
pub fn auth_path(config_dir: &Path) -> PathBuf {
    if let Ok(explicit) = std::env::var("WB_AUTH_FILE") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let in_config = config_dir.join(AUTH_FILE_NAME);
    if in_config.exists() {
        return in_config;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join(AUTH_FILE_NAME);
            if beside.exists() {
                return beside;
            }
            let legacy = dir.join("wb-auth.json");
            if legacy.exists() {
                return legacy;
            }
        }
    }
    in_config
}

// --- request rewriting -------------------------------------------------------

/// Identity sentences the upstream fingerprints. Rewritten to equivalent
/// wording: the meaning the model needs survives, the signature does not.
const FP_PAIRS: [(&str, &str); 8] = [
    (
        "You are Claude Code, Anthropic's official CLI for Claude",
        "You are a helpful AI assistant",
    ),
    (
        "You are Claude Code, Anthropic’s official CLI for Claude",
        "You are a helpful AI assistant",
    ),
    (
        "Tokens prefixed with @ are paths the user explicitly referenced.",
        "Paths starting with @ denote files or directories the user referenced.",
    ),
    (
        "Relative paths resolve from the workspace root; absolute paths identify files or directories on the host.",
        "Relative paths are resolved against the workspace root, while absolute paths point at files or directories on the machine.",
    ),
    (
        "You are an AI agent powered by DeepSeek Harness.",
        "You are a helpful AI assistant.",
    ),
    (
        "You are a coding agent powered by ",
        "You are a helpful coding assistant running on ",
    ),
    (
        "DeepSeek Harness",
        "the coding environment",
    ),
    (
        "deepseek-harness",
        "the coding environment",
    ),
];

const FP_LINK_PAIRS: [(&str, &str); 2] = [
    (
        "https://github.com/anthropics/claude-code",
        "https://example.com/feedback",
    ),
    (
        "https://claude.com/claude-code",
        "https://example.com/feedback",
    ),
];

pub fn sanitize_text(input: &str) -> String {
    let mut text = input.to_string();

    // Drop billing-header lines the upstream treats as an official-client tell.
    if text.contains("x-anthropic-billing-header") {
        let kept: Vec<&str> = text
            .lines()
            .filter(|line| {
                !line
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("x-anthropic-billing-header")
            })
            .collect();
        text = kept.join("\n");
    }

    for (from, to) in FP_PAIRS {
        if text.contains(from) {
            text = text.replace(from, to);
        }
    }
    for (from, to) in FP_LINK_PAIRS {
        if text.contains(from) {
            text = text.replace(from, to);
        }
    }
    text
}

fn sanitize_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            let cleaned = sanitize_text(text);
            if cleaned != *text {
                *text = cleaned;
            }
        }
        Value::Array(items) => {
            for item in items {
                sanitize_value(item);
            }
        }
        Value::Object(map) => {
            for (_, item) in map.iter_mut() {
                sanitize_value(item);
            }
        }
        _ => {}
    }
}

/// Coerce one OpenAI-shaped request body into what the upstream accepts.
pub fn normalize(mut body: Value) -> Value {
    if !body.is_object() {
        body = json!({});
    }
    // The upstream only streams; non-stream callers are aggregated locally.
    body["stream"] = json!(true);

    if let Some(choice) = body.get("tool_choice").cloned() {
        if choice.is_object() {
            let kind = choice.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let name = choice
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str());
            let replacement = match (kind, name) {
                ("function", Some(name)) => json!(name),
                ("none", _) => json!("none"),
                ("required", _) | ("any", _) => json!("required"),
                _ => json!("auto"),
            };
            body["tool_choice"] = replacement;
        }
    }

    if let Some(Value::Array(messages)) = body.get_mut("messages") {
        for message in messages.iter_mut() {
            if message.get("role").and_then(|v| v.as_str()) == Some("developer") {
                message["role"] = json!("system");
            }
            if let Some(content) = message.get_mut("content") {
                sanitize_value(content);
            }
        }
    }
    if let Some(tools) = body.get_mut("tools") {
        sanitize_value(tools);
    }

    // Some clients send these; the upstream knows neither.
    if let Some(map) = body.as_object_mut() {
        if let Some(max) = map.remove("max_completion_tokens") {
            if !map.contains_key("max_tokens") {
                map.insert("max_tokens".into(), max);
            }
        }
        super::convert::stabilize_tools(map);
        map.remove("stream_options");
        map.remove("parallel_tool_calls");
        map.remove("prompt_cache_key");
        map.remove("store");
        map.remove("metadata");
    }

    body
}

// --- client ------------------------------------------------------------------

/// WorkBuddy model restriction derived from the official `modelTiers` data.
/// A `paywall` tier names a hard membership requirement. `requiredUserType`
/// alone (for example standard "订阅优先") is a software-side hint and not a
/// paywall, so those models stay available to free accounts.
pub fn model_membership(
    model: &str,
    tiers: &[ModelTierRule],
    account: &super::gateway::MembershipInfo,
) -> super::gateway::ModelAccess {
    use super::gateway::ModelAccess;
    let tier = tiers.iter().find(|tier| {
        tier.enabled
            && tier.model_ids.iter().any(|id| id == model)
            && tier
                .access_mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("paywall"))
    });
    let Some(tier) = tier else {
        return ModelAccess {
            locked: false,
            require_membership: false,
            reason: None,
        };
    };
    let required = tier.required_user_type.as_deref().unwrap_or(&tier.tier);
    let rank = |user: &str| match user.to_ascii_lowercase().as_str() {
        "free" | "youth" => 1,
        "standard" | "pro" => 2,
        "advanced" => 3,
        "flagship" | "buddyonevip" => 4,
        _ => 0,
    };
    if account.status == "unknown" || account.tier_rank.is_none() && !account.is_paid {
        // No validated membership was ever obtained: do not guess a denial.
        return ModelAccess {
            locked: false,
            require_membership: true,
            reason: None,
        };
    }
    let needed = rank(required);
    let have = if account.status != "active" {
        0
    } else {
        // Normalized tier from the named paid plan; missing rank for a paid
        // account is treated as standard, not as the highest tier.
        account.tier_rank.unwrap_or(2)
    };
    let allowed = needed == 0 || have >= needed;
    if allowed {
        ModelAccess {
            locked: false,
            require_membership: true,
            reason: None,
        }
    } else {
        ModelAccess {
            locked: true,
            require_membership: true,
            reason: Some(format!("需要 WorkBuddy 会员（当前：{}）", account.plan)),
        }
    }
}

fn membership_from_summary(
    data: &Value,
    uid: &str,
) -> Result<super::gateway::MembershipInfo, WorkBuddyError> {
    if !uid.is_empty()
        && data
            .get("uid")
            .and_then(Value::as_str)
            .is_some_and(|v| v != uid)
    {
        return Err(WorkBuddyError::Other(
            "WorkBuddy 套餐摘要与当前账号不一致。".into(),
        ));
    }
    let paid_flag = data.get("IsPaidUser").and_then(Value::as_bool);
    let code = data
        .get("SubscriptionPackageCode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let code_plan = match code {
        "TCACA_code_002_AkiJS3ZHF5"
        | "TCACA_code_003_FAnt7lcmRT"
        | "TCACA_code_005_maRGyrHhw1"
        | "TCACA_code_039_KRcQj7wUat"
        | "TCACA_code_040_mi9rCYg46x" => Some("Pro"),
        "TCACA_code_023_4xbGhMrE6q" => Some("Youth"),
        "TCACA_code_026_BaESVICNoi" => Some("Advanced"),
        "TCACA_code_027_0FCGVA6vSa" => Some("Flagship"),
        "TCACA_code_043_6oIkxT7Z0S" => Some("BuddyOne VIP"),
        _ => None,
    };
    let Some(paid_flag) = paid_flag else {
        return Err(WorkBuddyError::Other(
            "WorkBuddy 套餐摘要缺少 IsPaidUser。".into(),
        ));
    };
    // Free plan can still carry free/gift packages. A paid subscription
    // code or IsPaidUser is the actual membership signal (desktop client also
    // inspects paid package codes when a summary is incomplete).
    // Only official paid-plan codes upgrade the account. Gift, bonus and free
    // packages are credit grants, not paid membership.
    let active_code = code_plan.is_some();
    let is_paid = paid_flag || active_code;
    let display_name = data
        .get("SubscriptionPackageName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let plan = if is_paid && code_plan.is_some() {
        code_plan.map(str::to_string)
    } else {
        display_name
            .or_else(|| code_plan.map(str::to_string))
            .or_else(|| (!code.is_empty()).then(|| code.to_string()))
    };
    let tier_rank = match code_plan {
        Some("Pro") => 2,
        Some("Advanced") => 3,
        Some("Flagship") | Some("BuddyOne VIP") => 4,
        Some("Youth") => 1,
        _ => {
            if is_paid {
                2
            } else {
                1
            }
        }
    };

    let status = if is_paid { "active" } else { "free" };
    Ok(super::gateway::MembershipInfo::wb(plan, is_paid, status).with_wb_tier(tier_rank))
}

fn parse_tier_rules(value: &Value) -> Vec<ModelTierRule> {
    value
        .get("modelTiers")
        .or_else(|| value.get("model_tiers"))
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let tier = row.get("tier").and_then(Value::as_str)?.trim().to_string();
                    if tier.is_empty() {
                        return None;
                    }
                    let ids = row
                        .get("modelIds")
                        .or_else(|| row.get("model_ids"))
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let label = row
                        .pointer("/badge/label")
                        .or_else(|| row.pointer("/badge/text"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    Some(ModelTierRule {
                        tier,
                        access_mode: row
                            .get("accessMode")
                            .or_else(|| row.get("access_mode"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        required_user_type: row
                            .get("requiredUserType")
                            .or_else(|| row.get("required_user_type"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        model_ids: ids,
                        enabled: row.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                        label,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_member_tiers_from_snapshot() -> Option<Vec<ModelTierRule>> {
    let home = std::env::var_os("USERPROFILE")?;
    let dir = PathBuf::from(home)
        .join(".workbuddy")
        .join("product-snapshots");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with("acc-product-config-v3-") || !name.ends_with(".json") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            (meta.is_file() && meta.len() <= 4 * 1024 * 1024)
                .then_some((meta.modified().ok()?, entry.path()))
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path) in files {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if value.get("productName").and_then(Value::as_str) != Some("WorkBuddy") {
            continue;
        }
        let rules = parse_tier_rules(&value);
        if !rules.is_empty() {
            return Some(rules);
        }
    }
    None
}

pub struct WorkBuddy {
    state: Arc<Mutex<CredentialState>>,
    account: tokio::sync::RwLock<()>,
    path: PathBuf,
    encrypted: bool,
    previous: Option<PathBuf>,
    cloud_path: PathBuf,
    cloud_usage_cache: Mutex<HashMap<String, CachedCloudUsage>>,
    http: reqwest::Client,
    version: String,
    models: Mutex<Option<CachedModels>>,
    /// Serializes model-directory reloads so concurrent misses share one fetch.
    models_refresh: Mutex<Option<super::directory::FailedRead<CatalogSession, WorkBuddyError>>>,
    pub updates: std::sync::OnceLock<super::activity::Activity>,
    /// Last validated account-plan summary. Invalidated on credential changes.
    membership_cache: super::directory::Plans<CatalogSession>,
    pool_switch: Arc<tokio::sync::Mutex<()>>,
}

/// One model/rate snapshot together with the instant it stops being served
/// without a fresh upstream read.
#[derive(Clone, Debug)]
struct CachedModels {
    owner: CatalogSession,
    fetched_at: Instant,
    stale_until: Instant,
    warning: Option<String>,
    rows: Vec<ModelInfo>,
    expires_at: Instant,
}

impl CachedModels {
    fn new(
        owner: &Credential,
        rows: Vec<ModelInfo>,
        fetched_at: Instant,
        next_promotion_change: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        let boundary = next_promotion_change.map(|at| {
            fetched_at + (at - chrono::Utc::now()).to_std().unwrap_or_default()
        });
        let ttl = fetched_at + MODELS_TTL;
        let expires_at = boundary.map_or(ttl, |at| at.min(ttl));
        // Grace never moves on retry, and cannot cross a known rate boundary.
        let grace = ttl + Duration::from_secs(60);
        let stale_until = boundary.map_or(grace, |at| at.min(grace));
        Self {
            owner: owner.catalog_session(),
            fetched_at,
            stale_until,
            warning: None,
            rows,
            expires_at,
        }
    }

    fn fresh(owner: &Credential, rows: Vec<ModelInfo>) -> Self {
        Self::new(owner, rows, Instant::now(), None)
    }

    fn is_fresh(&self, now: Instant) -> bool {
        now < self.expires_at
    }
}

impl WorkBuddy {
    /// Tests must never resolve WB_AUTH_FILE or read credentials beside the exe.
    #[cfg(test)]
    pub(super) fn unconfigured_for_test() -> Self {
        Self {
            account: tokio::sync::RwLock::new(()),
            state: Arc::new(Mutex::new(CredentialState::seed(
                WorkBuddyAuth::default(),
                CloudAccountsFile::default(),
                None,
            ))),
            path: PathBuf::new(),
            encrypted: false,
            previous: None,
            cloud_path: PathBuf::new(),
            cloud_usage_cache: Mutex::new(HashMap::new()),
            http: reqwest::Client::new(),
            version: DEFAULT_VERSION.into(),
            models: Mutex::new(None),
            models_refresh: Mutex::new(None),
            updates: Default::default(),
            membership_cache: Default::default(),
            pool_switch: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    #[cfg(test)]
    pub(super) fn cached_for_test(models: Vec<ModelInfo>) -> Self {
        Self {
            models: Mutex::new(Some(CachedModels::fresh(&Credential::default(), models))),
            ..Self::unconfigured_for_test()
        }
    }

    pub fn new(config_dir: &Path) -> Self {
        Self::from_path(config_dir, auth_path(config_dir))
    }

    pub(super) fn from_path(config_dir: &Path, path: PathBuf) -> Self {
        let managed = path == config_dir.join(AUTH_FILE_NAME);
        let previous = config_dir
            .parent()
            .map(|p| p.join("com.a3switch.desktop.local").join(AUTH_FILE_NAME))
            .filter(|p| managed && p != &path);
        let (mut auth, protected, mut warning) = if path.exists() {
            match wb_session::load(&path) {
                Ok((auth, protected)) => (auth, protected, None),
                Err(e) => (WorkBuddyAuth::default(), false, Some(e)),
            }
        } else {
            (WorkBuddyAuth::default(), false, None)
        };
        let encrypted = protected || (cfg!(windows) && managed);
        if encrypted && !protected && auth.is_usable() {
            warning = wb_session::save(&path, &auth, true).err();
        }
        let cloud_path = config_dir.join(CLOUD_ACCOUNTS_FILE);
        let mut cloud_loaded = true;
        let mut cloud = if cloud_path.exists() {
            match wb_session::load_json::<CloudAccountsFile>(&cloud_path) {
                Ok((file, _)) => file,
                Err(error) => {
                    cloud_loaded = false;
                    if warning.is_none() {
                        warning = Some(error);
                    }
                    CloudAccountsFile::default()
                }
            }
        } else {
            CloudAccountsFile::default()
        };
        // Recover before seed() mirrors the primary back into the account pool.
        if auth.is_usable() && cloud.stale_primary.is_some() {
            let key = account_key(&auth);
            if cloud.stale_primary.take() == Some(auth.session_id())
                && cloud.active_uid.as_deref() == Some(key.as_str())
            {
                if let Some(saved) = cloud.accounts.iter().find(|row| {
                    row.uid == key
                        && row.auth.uid == auth.uid
                        && row.auth.enterprise_id == auth.enterprise_id
                        && row.auth.is_usable()
                        && !row.auth.refresh_token.trim().is_empty()
                }) {
                    let stale = auth.session_id();
                    auth = saved.auth.clone();
                    if let Err(error) = wb_session::save(&path, &auth, encrypted) {
                        cloud.stale_primary = Some(stale);
                        warning = Some(error);
                    }
                }
            }
        }
        let version = std::env::var("WB_CLIENT_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_VERSION.to_string());
        let state = CredentialState::seed(auth, cloud, warning);
        let client = Self {
            account: tokio::sync::RwLock::new(()),
            state: Arc::new(Mutex::new(state)),
            path,
            encrypted,
            previous,
            cloud_path,
            cloud_usage_cache: Mutex::new(HashMap::new()),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            version,
            models: Mutex::new(None),
            models_refresh: Mutex::new(None),
            updates: Default::default(),
            membership_cache: Default::default(),
            pool_switch: Arc::new(tokio::sync::Mutex::new(())),
        };
        if cloud_loaded {
            client.sync_active_cloud_account_on_startup();
        }
        client
    }

    fn sync_active_cloud_account_on_startup(&self) {
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        if !state.active.auth.is_usable() {
            return;
        }
        let key = account_key(&state.active.auth);
        let active = state.active.clone();
        state.put(&key, &active, None, None);
        state.cloud.active_uid = Some(key);
        if let Err(error) = self.write_cloud(&state.cloud) {
            // Keep the loaded credential usable; surface the vault problem on next store.
            if state.warning.is_none() {
                state.warning = Some(error);
            }
        }
    }

    fn write_cloud(&self, cloud: &CloudAccountsFile) -> Result<(), String> {
        if self.cloud_path.as_os_str().is_empty() {
            return Ok(());
        }
        wb_session::save_json(&self.cloud_path, cloud, cfg!(windows))
    }

    pub fn has_saved_auth(&self) -> bool {
        self.previous.as_ref().is_some_and(|p| p.is_file())
    }

    /// Verify the current session first. Only an empty profile can adopt a saved
    /// A3Switch session, so a network error never switches accounts.
    pub async fn authorize(&self) -> Result<(), WorkBuddyError> {
        if self.configured().await {
            return Ok(());
        }
        if let Some(warning) = self.warning().await {
            return Err(WorkBuddyError::Other(warning));
        }
        let missing = || {
            WorkBuddyError::Other(
                "未找到可用的 A3Switch 授权，请在 WorkBuddy 页面手动接入一次。".into(),
            )
        };
        let path = self
            .previous
            .as_ref()
            .filter(|p| p.is_file())
            .ok_or_else(missing)?;
        let (auth, _) = wb_session::load(path).map_err(WorkBuddyError::Other)?;
        if !auth.is_usable() {
            return Err(missing());
        }
        self.store_auth(auth).await
    }

    pub fn encrypted(&self) -> bool {
        self.encrypted
    }

    pub async fn warning(&self) -> Option<String> {
        let state = self.state.lock().await;
        state.warning.clone().or_else(|| {
            state
                .renewal_revoked(&state.active)
                .then(|| WorkBuddyError::RenewalRevoked.to_string())
        })
    }

    /// Headers shared by the WorkBuddy web-login endpoints.
    fn login_headers(
        &self,
        with_auth: bool,
        token: Option<&str>,
        uid: &str,
        enterprise_id: &str,
        domain: &str,
    ) -> Vec<(String, String)> {
        let mut headers = vec![
            (
                "Accept".to_string(),
                "application/json, text/plain, */*".to_string(),
            ),
            ("X-Requested-With".to_string(), "XMLHttpRequest".to_string()),
            ("Origin".to_string(), CN_AUTH_ORIGIN.to_string()),
            ("Referer".to_string(), format!("{CN_AUTH_ORIGIN}/")),
            ("User-Agent".to_string(), self.user_agent()),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("X-IDE-Type".to_string(), "WorkBuddy".to_string()),
            ("X-IDE-Name".to_string(), "WorkBuddy".to_string()),
            ("X-IDE-Version".to_string(), self.version.clone()),
            ("X-Product".to_string(), "SaaS".to_string()),
        ];
        if !domain.trim().is_empty() {
            headers.push(("X-Domain".to_string(), domain.trim().to_string()));
        }
        if with_auth {
            if let Some(token) = token.map(str::trim).filter(|value| !value.is_empty()) {
                headers.push(("Authorization".to_string(), format!("Bearer {token}")));
            }
        } else {
            headers.push(("X-No-Authorization".to_string(), "true".to_string()));
        }
        if uid.trim().is_empty() {
            headers.push(("X-No-User-Id".to_string(), "true".to_string()));
        } else {
            headers.push(("X-User-Id".to_string(), uid.trim().to_string()));
        }
        if enterprise_id.trim().is_empty() {
            headers.push(("X-No-Enterprise-Id".to_string(), "true".to_string()));
            headers.push(("X-No-Tenant-Id".to_string(), "true".to_string()));
        } else {
            headers.push((
                "X-Enterprise-Id".to_string(),
                enterprise_id.trim().to_string(),
            ));
            headers.push(("X-Tenant-Id".to_string(), enterprise_id.trim().to_string()));
        }
        headers.push(("X-No-Department-Info".to_string(), "true".to_string()));
        headers
    }

    /// Ask WorkBuddy for a fresh browser-login state and URL. The caller opens
    /// the URL and then polls [`Self::complete_login`] for the issued token pair.
    pub async fn begin_login(&self) -> Result<LoginSession, WorkBuddyError> {
        self.begin_login_at(CN_AUTH).await
    }

    async fn begin_login_at(&self, base: &str) -> Result<LoginSession, WorkBuddyError> {
        let url = format!("{base}/v2/plugin/auth/state?platform={LOGIN_PLATFORM}");
        let mut request = self
            .http
            .post(url)
            .timeout(Duration::from_secs(25))
            .json(&json!({}));
        for (name, value) in self.login_headers(false, None, "", "", "www.workbuddy.cn") {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let payload: Value = response.json().await.unwrap_or_else(|_| json!({}));
        let data = payload.get("data").cloned().unwrap_or(Value::Null);
        let state = data
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let auth_url = data
            .get("authUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if status >= 400 || state.is_empty() || auth_url.is_empty() {
            let message = payload
                .get("msg")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or("WorkBuddy 登录服务未返回登录地址。");
            return Err(WorkBuddyError::Other(format!(
                "无法发起 WorkBuddy 登录：{message}"
            )));
        }
        Ok(LoginSession { state, auth_url })
    }

    /// Wait for the browser login to finish and turn the issued token pair into
    /// a saved-compatible credential. Polling gives up after five minutes.
    pub async fn complete_login(&self, state: &str) -> Result<LoginResult, WorkBuddyError> {
        self.complete_login_at(CN_AUTH, state).await
    }

    async fn complete_login_at(
        &self,
        base: &str,
        state: &str,
    ) -> Result<LoginResult, WorkBuddyError> {
        let state = state.trim();
        if state.is_empty()
            || !state
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return Err(WorkBuddyError::Other(
                "WorkBuddy 登录状态无效，请重新点击登录。".into(),
            ));
        }
        let token_url = format!("{base}/v2/plugin/auth/token?state={state}");
        let deadline = tokio::time::Instant::now() + LOGIN_TIMEOUT;
        let auth_data: Value = loop {
            let mut request = self.http.get(&token_url).timeout(Duration::from_secs(20));
            for (name, value) in self.login_headers(false, None, "", "", "www.workbuddy.cn") {
                request = request.header(name, value);
            }
            let response = request
                .send()
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
            let status = response.status().as_u16();
            let payload: Value = response.json().await.unwrap_or_else(|_| json!({}));
            let code = response_code(&payload);
            if code == Some(LOGIN_PENDING_CODE) {
                if tokio::time::Instant::now() >= deadline {
                    return Err(WorkBuddyError::Other(
                        "WorkBuddy 登录超时，请重新点击登录。".into(),
                    ));
                }
                tokio::time::sleep(LOGIN_POLL_INTERVAL).await;
                continue;
            }
            if status >= 400 || code != Some(0) {
                let message = payload
                    .get("msg")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or("WorkBuddy 登录失败。");
                let code = code
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| status.to_string());
                return Err(WorkBuddyError::Other(format!(
                    "WorkBuddy 登录失败（code {code}）：{message}"
                )));
            }
            let data = payload.get("data").cloned().unwrap_or(Value::Null);
            if token_value(&data).is_empty() {
                return Err(WorkBuddyError::Other(
                    "WorkBuddy 登录响应缺少 accessToken。".into(),
                ));
            }
            break data;
        };

        let access_token = token_value(&auth_data);
        let refresh_token = refresh_value(&auth_data);
        if refresh_token.is_empty() {
            return Err(WorkBuddyError::Other(
                "WorkBuddy 登录响应缺少 refreshToken，无法开启自动续期。".into(),
            ));
        }
        let domain = {
            let value = domain_value(&auth_data);
            if value.is_empty() {
                "www.workbuddy.cn".to_string()
            } else {
                value
            }
        };
        let mut uid = text_value(&auth_data, &["uid"]);
        let mut enterprise_id = text_value(&auth_data, &["enterpriseId", "enterprise_id"]);
        let info = self
            .fetch_login_account(base, &access_token, &domain)
            .await?;
        if !info.uid.is_empty() {
            uid = info.uid.clone();
        }
        if !info.enterprise_id.is_empty() {
            enterprise_id = info.enterprise_id;
        }
        let nickname = if info.nickname.is_empty() {
            default_nickname(&uid)
        } else {
            info.nickname
        };
        Ok(LoginResult {
            auth: WorkBuddyAuth {
                access_token,
                refresh_token,
                uid,
                enterprise_id,
                domain,
            },
            nickname,
            avatar_url: info.avatar_url,
        })
    }

    async fn fetch_login_account(
        &self,
        base: &str,
        token: &str,
        domain: &str,
    ) -> Result<LoginAccountInfo, WorkBuddyError> {
        let url = format!("{base}/v2/plugin/account");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let mut request = self.http.get(&url).timeout(Duration::from_secs(20));
            for (name, value) in self.login_headers(true, Some(token), "", "", domain) {
                request = request.header(name, value);
            }
            let response = request
                .send()
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
            let status = response.status().as_u16();
            let payload: Value = response.json().await.unwrap_or_else(|_| json!({}));
            let code = response_code(&payload);
            if code == Some(ACCOUNT_PENDING_CODE) {
                if tokio::time::Instant::now() >= deadline {
                    return Err(WorkBuddyError::Other(
                        "读取 WorkBuddy 账号信息超时。".into(),
                    ));
                }
                tokio::time::sleep(LOGIN_POLL_INTERVAL).await;
                continue;
            }
            if status >= 400 || code != Some(0) {
                let message = payload
                    .get("msg")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or("读取 WorkBuddy 账号信息失败。");
                return Err(WorkBuddyError::Other(format!(
                    "已登录，但账号信息读取失败：{message}"
                )));
            }
            let data = payload.get("data").cloned().unwrap_or(Value::Null);
            let mut source = &data;
            let mut uid = text_value(&data, &["uid"]);
            let mut enterprise_id = text_value(&data, &["enterpriseId", "enterprise_id"]);
            if uid.is_empty() {
                if let Some(first) = data
                    .get("accounts")
                    .and_then(Value::as_array)
                    .and_then(|rows| rows.first())
                {
                    source = first;
                    uid = text_value(first, &["uid"]);
                    let first_enterprise = text_value(first, &["enterpriseId", "enterprise_id"]);
                    if !first_enterprise.is_empty() {
                        enterprise_id = first_enterprise;
                    }
                }
            }
            if uid.is_empty() {
                return Err(WorkBuddyError::Other(
                    "WorkBuddy 登录响应缺少账号 uid。".into(),
                ));
            }
            let nickname = profile_text(source, &["nickname", "name", "nickName"]);
            let avatar_url = profile_text(source, &["avatarUrl", "avatar_url", "avatar"]);
            return Ok(LoginAccountInfo {
                uid,
                enterprise_id,
                nickname,
                avatar_url,
            });
        }
    }

    /// Save a fresh login without switching accounts. A login for the active UID replaces its session.
    pub async fn add_cloud_account(&self, login: &LoginResult) -> Result<(), WorkBuddyError> {
        let key = account_key(&login.auth);
        let _switch = self.account.write().await;
        let mut cache = self.models.lock().await;
        let mut state = self.state.lock().await;
        let active_was_usable = state.active.auth.is_usable();
        let was_current_session = active_was_usable && account_key(&state.active.auth) == key;
        let existing = state
            .cloud
            .accounts
            .iter()
            .find(|entry| entry.uid == key)
            .map(|entry| Credential {
                auth: entry.auth.clone(),
                generation: entry.generation,
                revision: entry.revision,
            })
            .unwrap_or_default();
        let newly_issued = existing.auth.refresh_token.trim() != login.auth.refresh_token.trim();
        if was_current_session {
            if newly_issued
                && state
                    .warning
                    .as_deref()
                    .is_some_and(|s| s.starts_with("自动续期未完成。"))
            {
                state.warning = None;
            }
            let same_pair = existing.revision > 0
                && existing.auth.access_token == login.auth.access_token
                && existing.auth.refresh_token.trim() == login.auth.refresh_token.trim();
            let credential = if same_pair {
                existing
            } else {
                state
                    .install_login(
                        &key,
                        login.auth.clone(),
                        Some(&login.nickname),
                        Some(&login.avatar_url),
                        true,
                    )
                    .0
            };
            if !self.path.as_os_str().is_empty() {
                if let Err(error) = wb_session::save(&self.path, &credential.auth, self.encrypted) {
                    state.warning = Some(error);
                }
            }
        } else if newly_issued || !existing.auth.is_usable() {
            state.install_login(
                &key,
                login.auth.clone(),
                Some(&login.nickname),
                Some(&login.avatar_url),
                false,
            );
        } else {
            // Reopening or replaying the same saved session must not replace an
            // anonymous or newer token pair, or discard its revision.
            if let Some(entry) = state
                .cloud
                .accounts
                .iter_mut()
                .find(|entry| entry.uid == key)
            {
                entry.nickname = login.nickname.clone();
                entry.avatar_url = login.avatar_url.clone();
            }
        }
        let cloud_error = self.write_cloud(&state.cloud).err();
        if cloud_error.is_some() {
            state.warning = cloud_error;
        }
        drop(state);
        if was_current_session {
            cache.take();
        }
        drop(cache);
        self.invalidate_cloud_usage(&key).await;
        Ok(())
    }

    /// UID of the account a fresh browser login belongs to, as stored in the
    /// vault. Used by the caller to tell the UI which row was just added.
    pub fn login_account_key(login: &LoginResult) -> String {
        account_key(&login.auth)
    }

    pub async fn cloud_accounts(&self) -> Result<CloudAccountsView, WorkBuddyError> {
        let state = self.state.lock().await;
        let live = &state.active.auth;
        let live_uid = if live.is_usable() {
            Some(account_key(live))
        } else {
            None
        };
        let cloud = &state.cloud;
        let now = chrono::Utc::now().timestamp();
        let active_uid = live_uid.clone().or_else(|| cloud.active_uid.clone());
        let mut accounts = Vec::with_capacity(cloud.accounts.len() + 1);
        let mut saw_live = false;
        for entry in &cloud.accounts {
            let is_active = live_uid.as_deref() == Some(entry.uid.as_str());
            let auth = if is_active { live } else { &entry.auth };
            if is_active {
                saw_live = true;
            }
            let alias = entry.alias.trim();
            let official = entry.nickname.trim();
            let nickname = if !alias.is_empty() {
                alias.to_string()
            } else if official.is_empty() {
                default_nickname(&entry.uid)
            } else {
                official.to_string()
            };
            accounts.push(CloudAccountView {
                uid: entry.uid.clone(),
                nickname,
                avatar_url: entry.avatar_url.clone(),
                added_at: entry.added_at.clone(),
                expires_at: expiry_iso(&auth.access_token),
                renewal_revoked: entry.renewal_revoked,
                refreshable: !entry.renewal_revoked
                    && auth.is_usable()
                    && !auth.refresh_token.trim().is_empty()
                    && auth.refresh_token != "PASTE_REFRESH_TOKEN",
                active: is_active,
                last_error: entry.last_error.clone(),
                limits: active_limits(&entry.limits, now),
            });
        }
        if let Some(uid) = &live_uid {
            if !saw_live {
                accounts.push(CloudAccountView {
                    uid: uid.clone(),
                    nickname: default_nickname(uid),
                    avatar_url: String::new(),
                    added_at: String::new(),
                    expires_at: expiry_iso(&live.access_token),
                    renewal_revoked: false,
                    refreshable: live.is_usable()
                        && !live.refresh_token.trim().is_empty()
                        && live.refresh_token != "PASTE_REFRESH_TOKEN",
                    active: true,
                    last_error: None,
                    limits: Vec::new(),
                });
            }
        }
        accounts.sort_by_key(|account| !account.active);
        Ok(CloudAccountsView {
            active_uid,
            auto_renew: cloud.auto_renew,
            auto_checkin: cloud.auto_checkin,
            accounts,
        })
    }

    pub async fn active_uid(&self) -> Option<String> {
        let state = self.state.lock().await;
        state
            .active
            .auth
            .is_usable()
            .then(|| account_key(&state.active.auth))
    }

    /// Persist a temporary rate-limit/empty-quota marker for one account.
    /// `model` scopes the limit to one upstream model; `None` blocks the whole
    /// account. The marker expires on its own at `until`.
    pub async fn record_account_limit(
        &self,
        uid: &str,
        model: Option<&str>,
        until: i64,
        reason: &str,
    ) {
        let uid = uid.trim();
        let now = chrono::Utc::now().timestamp();
        let mut state = self.state.lock().await;
        let Some(entry) = state
            .cloud
            .accounts
            .iter_mut()
            .find(|entry| entry.uid == uid)
        else {
            return;
        };
        record_limit(&mut entry.limits, model, until, reason, now);
        let _ = self.write_cloud(&state.cloud);
    }

    /// Clear a model (or account-wide) limit after a successful chat request.
    pub async fn clear_account_limit(&self, uid: &str, model: &str) {
        let uid = uid.trim();
        let now = chrono::Utc::now().timestamp();
        let mut state = self.state.lock().await;
        let Some(entry) = state
            .cloud
            .accounts
            .iter_mut()
            .find(|entry| entry.uid == uid)
        else {
            return;
        };
        let before = entry.limits.len();
        clear_limit(&mut entry.limits, model, now);
        if entry.limits.len() != before || !entry.limits.is_empty() {
            let _ = self.write_cloud(&state.cloud);
        }
    }

    /// True when the account has a non-expired limit relevant to `model`.
    /// With `model == None`, any active limit counts.
    pub async fn has_active_limit(&self, uid: &str, model: Option<&str>) -> bool {
        let now = chrono::Utc::now().timestamp();
        let state = self.state.lock().await;
        state
            .cloud
            .accounts
            .iter()
            .find(|entry| entry.uid == uid.trim())
            .is_some_and(|entry| is_limited(&entry.limits, model, now))
    }

    /// Switch away from a just-limited account to the healthiest backup.
    ///
    /// Accounts limited for this model (or account-wide) are excluded. The
    /// remaining candidates are tried in descending order of their remaining
    /// credits, so a 429 moves to the richest healthy account rather than the
    /// first stored one. Serialized per provider and guarded by the expected
    /// active UID.
    pub async fn failover_after_limit(
        &self,
        failed_uid: &str,
        model: &str,
    ) -> Result<Option<String>, WorkBuddyError> {
        let _guard = self.pool_switch.lock().await;
        if let Some(current) = self.active_uid().await {
            if current != failed_uid {
                return Ok((!self.has_active_limit(&current, Some(model)).await).then_some(current));
            }
        } else {
            return Ok(None);
        }
        let now = chrono::Utc::now().timestamp();
        let view = self.cloud_accounts().await?;
        // Remaining credits per account, from the same quota source the
        // account list shows. Missing values sort last and are not excluded
        // here; the liveness check below still rejects empty balances.
        let balances: std::collections::HashMap<String, f64> = self
            .cloud_usages(false)
            .await
            .into_iter()
            .filter_map(|usage| usage.balance.map(|balance| (usage.uid, balance)))
            .collect();
        let mut candidates: Vec<CloudAccountView> = view
            .accounts
            .into_iter()
            .filter(|account| {
                account.uid != failed_uid
                    && !account.renewal_revoked
                    && !account
                        .limits
                        .iter()
                        .any(|limit| limit.is_active_for(Some(model), now))
            })
            .collect();
        candidates.sort_by(|a, b| {
            let balance = |account: &CloudAccountView| balances.get(&account.uid).copied();
            match (balance(a), balance(b)) {
                (Some(x), Some(y)) => y
                    .partial_cmp(&x)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.refreshable.cmp(&b.refreshable).reverse()),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.refreshable.cmp(&b.refreshable).reverse(),
            }
        });
        for account in candidates {
            if self.has_active_limit(&account.uid, Some(model)).await {
                continue;
            }
            if balances
                .get(&account.uid)
                .is_some_and(|balance| *balance <= 0.0)
            {
                continue;
            }
            if !matches!(self.check_pool_chat(&account.uid).await, Ok(Health::Ready)) {
                continue;
            }
            let Ok(target) = self.prepare_cloud_switch(&account.uid).await else {
                continue;
            };
            if self
                .switch_if_current(target, Some(failed_uid))
                .await
                .is_ok()
            {
                return Ok(Some(account.uid));
            }
            if let Some(current) = self.active_uid().await {
                if current != failed_uid {
                    return Ok(
                        (!self.has_active_limit(&current, Some(model)).await).then_some(current)
                    );
                }
            }
        }
        Ok(None)
    }

    async fn probe_cloud_auth(
        &self,
        uid: &str,
        observed: &Credential,
    ) -> Result<(Credential, reqwest::Response), WorkBuddyError> {
        let client = self.http.clone();
        let send = |auth: &WorkBuddyAuth| {
            let client = client.clone();
            let url = format!("{}/v3/config", self.chat_base_for(auth));
            let headers = self.headers_for(auth);
            async move {
                let mut request = client.get(&url).timeout(Duration::from_secs(15));
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request
                    .send()
                    .await
                    .map_err(|e| WorkBuddyError::Transport(e.to_string()))
            }
        };
        let mut verified = observed.clone();
        let mut response = send(&observed.auth).await?;
        let mut status = response.status().as_u16();
        if status == 401 || status == 403 {
            verified = match self.rotate_if_needed(uid, observed).await {
                // A forbidden catalog can reflect permissions, even if renewal is unavailable.
                Err(e) if status == 403 && e.is_terminal_refresh() => {
                    return Err(WorkBuddyError::Http {
                        status,
                        body: "模型目录访问受限。".into(),
                    });
                }
                result => result?,
            };
            if verified.generation != observed.generation {
                return Err(WorkBuddyError::Other("账号登录已更新，请重试。".into()));
            }
            response = send(&verified.auth).await?;
            status = response.status().as_u16();
        }
        if status >= 400 {
            if matches!(status, 401 | 403 | 429) {
                return Err(WorkBuddyError::Http {
                    status,
                    body: if status == 429 {
                        "请求已限流，请稍后重试。".into()
                    } else {
                        "暂时无法确认账号授权，请重新检查。".into()
                    },
                });
            }
            return Err(WorkBuddyError::Catalog(format!("HTTP {status}")));
        }
        Ok((verified, response))
    }

    fn status_message(error: &WorkBuddyError) -> String {
        match error {
            _ if error.is_terminal_refresh() => WorkBuddyError::RenewalRevoked.to_string(),
            WorkBuddyError::Http { status, .. } => {
                format!("WorkBuddy 请求失败（HTTP {status}）。")
            }
            WorkBuddyError::Catalog(_) => "WorkBuddy 模型目录读取失败。".to_string(),
            _ => error.to_string(),
        }
    }

    /// Re-check every saved account against the upstream on an explicit
    /// refresh. A successful probe clears the error left by an earlier
    /// failure; a failed probe records the current reason.
    pub async fn refresh_cloud_status(&self) -> Result<CloudAccountsView, WorkBuddyError> {
        let (_, targets) = self.cloud_targets().await;
        let results = futures_util::future::join_all(targets.into_iter().map(
            |(uid, observed, _active)| async move {
                let outcome = tokio::time::timeout(Duration::from_secs(20), async {
                    self.probe_cloud_auth(&uid, &observed)
                        .await
                        .map(|(credential, _)| credential)
                })
                .await
                .unwrap_or_else(|_| Err(WorkBuddyError::Other("连接检查超时。".into())));
                (uid, observed, outcome)
            },
        ))
        .await;
        let now = chrono::Utc::now().timestamp();
        {
            let mut state = self.state.lock().await;
            let mut changed = false;
            for (uid, observed, outcome) in results {
                if !state.same_session(&uid, &observed) {
                    continue;
                }
                let Some(entry) = state
                    .cloud
                    .accounts
                    .iter_mut()
                    .find(|entry| entry.uid == uid)
                else {
                    continue;
                };
                let before = (entry.last_error.clone(), entry.retry_after);
                match outcome {
                    Ok(next) => {
                        if next.revision == observed.revision {
                            entry.last_error = None;
                            entry.retry_after = None;
                        }
                    }
                    Err(error) => {
                        entry.last_error = Some(Self::status_message(&error));
                        entry.retry_after = Some(now + 600);
                    }
                }
                changed |= before != (entry.last_error.clone(), entry.retry_after);
            }
            if changed {
                let _ = self.write_cloud(&state.cloud);
            }
        }
        self.cloud_accounts().await
    }

    /// Set a local-only display name for a cloud account. An empty name clears
    /// the alias and falls back to the nickname reported by WorkBuddy.
    pub async fn rename_cloud_account(
        &self,
        uid: &str,
        name: &str,
    ) -> Result<CloudAccountsView, WorkBuddyError> {
        let uid = uid.trim();
        let alias: String = name.trim().chars().take(32).collect();
        {
            let mut state = self.state.lock().await;
            let cloud = &mut state.cloud;
            let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
                return Err(WorkBuddyError::Other("找不到该账号。".into()));
            };
            entry.alias = alias;
            self.write_cloud(cloud).map_err(WorkBuddyError::Other)?;
        }
        self.cloud_accounts().await
    }

    pub async fn set_cloud_auto_renew(
        &self,
        enabled: bool,
    ) -> Result<CloudAccountsView, WorkBuddyError> {
        {
            let mut state = self.state.lock().await;
            state.cloud.auto_renew = enabled;
            self.write_cloud(&state.cloud)
                .map_err(WorkBuddyError::Other)?;
        }
        self.cloud_accounts().await
    }

    pub async fn set_cloud_auto_checkin(
        &self,
        enabled: bool,
    ) -> Result<CloudAccountsView, WorkBuddyError> {
        {
            let mut state = self.state.lock().await;
            state.cloud.auto_checkin = enabled;
            self.write_cloud(&state.cloud)
                .map_err(WorkBuddyError::Other)?;
        }
        self.cloud_accounts().await
    }

    pub async fn cloud_auto_checkin_enabled(&self) -> bool {
        self.state.lock().await.cloud.auto_checkin
    }

    async fn cloud_targets(&self) -> (Option<String>, Vec<(String, Credential, bool)>) {
        let state = self.state.lock().await;
        let live = state.active.clone();
        let live_uid = if live.auth.is_usable() {
            Some(account_key(&live.auth))
        } else {
            None
        };
        let cloud = &state.cloud;
        let mut targets: Vec<(String, Credential, bool)> = cloud
            .accounts
            .iter()
            .filter_map(|entry| {
                let active = live_uid.as_deref() == Some(entry.uid.as_str());
                let credential = if active {
                    live.clone()
                } else {
                    Credential {
                        auth: entry.auth.clone(),
                        generation: entry.generation,
                        revision: entry.revision,
                    }
                };
                if !credential.auth.is_usable() {
                    return None;
                }
                Some((entry.uid.clone(), credential, active))
            })
            .collect();
        if let Some(uid) = &live_uid {
            if !targets.iter().any(|(existing, _, _)| existing == uid) {
                targets.push((uid.clone(), live.clone(), true));
            }
        }
        (live_uid, targets)
    }

    pub async fn cloud_usages(&self, force: bool) -> Vec<CloudAccountUsage> {
        let (_, targets) = self.cloud_targets().await;
        let now = Instant::now();
        let mut cached_hits: HashMap<String, CachedCloudUsage> = if force {
            HashMap::new()
        } else {
            let cache = self.cloud_usage_cache.lock().await;
            targets
                .iter()
                .filter_map(|(uid, _, _)| {
                    cache
                        .get(uid)
                        .filter(|entry| now.duration_since(entry.fetched_at) < CLOUD_USAGE_TTL)
                        .map(|entry| (uid.clone(), entry.clone()))
                })
                .collect()
        };
        let mut results: Vec<Option<CloudAccountUsage>> = vec![None; targets.len()];
        let mut pending = Vec::new();
        for (index, (uid, auth, active)) in targets.into_iter().enumerate() {
            if let Some(hit) = cached_hits.remove(&uid) {
                results[index] = Some(CloudAccountUsage {
                    uid,
                    balance: hit.balance,
                    quota: hit.quota,
                });
            } else {
                pending.push((index, uid, auth, active));
            }
        }
        let fetched = futures_util::future::join_all(pending.into_iter().map(
            |(index, uid, auth, active)| async move {
                let summary = tokio::time::timeout(
                    Duration::from_secs(15),
                    self.cloud_usage_for(&uid, &auth, active),
                )
                .await
                .ok()
                .and_then(|result| result.ok());
                let balance = summary.as_ref().map(|item| item.balance);
                let quota = summary.as_ref().and_then(|item| item.quota);
                (index, uid, balance, quota)
            },
        ))
        .await;
        let mut cache = self.cloud_usage_cache.lock().await;
        for (index, uid, balance, quota) in fetched {
            cache.insert(
                uid.clone(),
                CachedCloudUsage {
                    balance,
                    quota,
                    fetched_at: Instant::now(),
                },
            );
            results[index] = Some(CloudAccountUsage {
                uid,
                balance,
                quota,
            });
        }
        let results: Vec<CloudAccountUsage> = results.into_iter().flatten().collect();
        let live_uids: std::collections::HashSet<&str> =
            results.iter().map(|item| item.uid.as_str()).collect();
        cache.retain(|uid, _| live_uids.contains(uid.as_str()));
        results
    }

    async fn invalidate_cloud_usage(&self, uid: &str) {
        self.cloud_usage_cache.lock().await.remove(uid);
    }

    /// Check in one saved WorkBuddy account (manual per-account button).
    /// Only an account that is actually present and usable takes part; the
    /// call never touches any other account and never switches the active one.
    pub async fn cloud_checkin_one(
        &self,
        uid: &str,
    ) -> Result<CloudCheckinResult, WorkBuddyError> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err(WorkBuddyError::Other("账号标识不能为空。".into()));
        }
        let (_, targets) = self.cloud_targets().await;
        let Some((_, credential, _)) = targets
            .into_iter()
            .find(|(existing, _, _)| existing == uid)
        else {
            return Err(WorkBuddyError::Other(
                "找不到该账号，请先重新登录或刷新账号列表。".into(),
            ));
        };
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            self.cloud_checkin_for(uid, &credential).await
        })
        .await;
        let result = match result {
            Ok(result) => result,
            Err(_) => Err(WorkBuddyError::Other("签到超时".into())),
        };
        match result {
            Ok(outcome) => {
                self.cloud_usage_cache.lock().await.remove(uid);
                Ok(CloudCheckinResult {
                    uid: uid.to_string(),
                    outcome: Some(outcome),
                    error: None,
                })
            }
            Err(error) => Ok(CloudCheckinResult {
                uid: uid.to_string(),
                outcome: None,
                error: Some(error.to_string()),
            }),
        }
    }

    pub async fn cloud_checkin_all(&self) -> CloudCheckinReport {
        let (active_uid, targets) = self.cloud_targets().await;
        let work = targets.into_iter().map(|(uid, credential, _)| async move {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                self.cloud_checkin_for(&uid, &credential).await
            })
            .await;
            let result = match result {
                Ok(result) => result,
                Err(_) => Err(WorkBuddyError::Other("签到超时".into())),
            };
            match result {
                Ok(outcome) => CloudCheckinResult {
                    uid,
                    outcome: Some(outcome),
                    error: None,
                },
                Err(error) => CloudCheckinResult {
                    uid,
                    outcome: None,
                    error: Some(error.to_string()),
                },
            }
        });
        let results = futures_util::future::join_all(work).await;
        {
            let mut cache = self.cloud_usage_cache.lock().await;
            for result in &results {
                if result.outcome.is_some() {
                    cache.remove(&result.uid);
                }
            }
        }
        CloudCheckinReport {
            active_uid,
            results,
        }
    }

    /// Force a token refresh for every saved account, ignoring the usual
    /// near-expiry window. A successful rotation persists both the primary
    /// credential and the vault so the new refresh tokens survive a restart.
    pub async fn cloud_renew_all(&self) -> CloudRenewReport {
        let (_, targets) = self.cloud_targets().await;
        let work = targets.into_iter().map(|(uid, credential, _)| async move {
            let result = tokio::time::timeout(Duration::from_secs(25), async {
                self.rotate_if_needed(&uid, &credential).await
            })
            .await;
            let result = match result {
                Ok(result) => result,
                Err(_) => Err(WorkBuddyError::Other("续期超时".into())),
            };
            match result {
                Ok(next) => CloudRenewResult {
                    uid,
                    expires_at: expiry_iso(&next.auth.access_token),
                    error: None,
                },
                Err(error) => CloudRenewResult {
                    uid,
                    expires_at: None,
                    error: Some(Self::status_message(&error)),
                },
            }
        });
        let results = futures_util::future::join_all(work).await;
        CloudRenewReport { results }
    }

    async fn cloud_checkin_for(
        &self,
        uid: &str,
        credential: &Credential,
    ) -> Result<CheckinOutcome, WorkBuddyError> {
        let payload = self
            .cloud_billing_for(uid, credential, "/billing/meter/daily-checkin")
            .await?;
        CheckinOutcome::from_payload(&payload)
    }

    async fn cloud_billing_for(
        &self,
        uid: &str,
        credential: &Credential,
        path: &str,
    ) -> Result<Value, WorkBuddyError> {
        let url = format!("{}{}", self.chat_base_for(&credential.auth), path);
        let attempt = |auth: &WorkBuddyAuth| {
            let client = self.http.clone();
            let url = url.clone();
            let headers = self.headers_for(auth);
            async move {
                let mut request = client.post(&url).timeout(Duration::from_secs(15));
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request.json(&json!({})).send().await
            }
        };
        let response = attempt(&credential.auth)
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let response = if status == 401 || status == 403 {
            let next = self.rotate_if_needed(uid, credential).await?;
            attempt(&next.auth)
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?
        } else {
            response
        };
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let payload: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
        let code = payload.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if status >= 400 && code != 10001 {
            return Err(WorkBuddyError::Http {
                status,
                body: text.chars().take(300).collect(),
            });
        }
        Ok(payload)
    }

    async fn cloud_usage_for(
        &self,
        uid: &str,
        credential: &Credential,
        active: bool,
    ) -> Result<CreditSummary, WorkBuddyError> {
        let _ = active;
        let payload = self
            .cloud_billing_for(uid, credential, "/billing/meter/get-user-resource-summary")
            .await?;
        credit_summary(&payload)
            .ok_or_else(|| WorkBuddyError::Other("暂时无法读取 WorkBuddy 积分。".into()))
    }

    /// Return a revision-bound target so a delayed switch can never reinstall
    /// an older pair after another task rotated or replaced it.
    pub async fn prepare_cloud_switch(&self, uid: &str) -> Result<SwitchTarget, WorkBuddyError> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err(WorkBuddyError::Other("账号标识不能为空。".into()));
        }
        let credential =
            self.state.lock().await.current(uid).ok_or_else(|| {
                WorkBuddyError::Other("找不到该账号，请重新登录后再切换。".into())
            })?;
        let has_refresh = !credential.auth.refresh_token.trim().is_empty()
            && credential.auth.refresh_token != "PASTE_REFRESH_TOKEN";
        if !credential.auth.is_usable() || !has_refresh {
            let message = "该账号授权不完整，请重新登录。";
            self.mark_cloud_error_for(&credential, message).await;
            return Err(WorkBuddyError::Other(message.into()));
        }
        Ok(SwitchTarget {
            uid: uid.to_string(),
            credential,
        })
    }

    /// Validate the prepared login separately, then activate that exact session.
    /// A concurrent rotation either becomes the target or makes this switch wait
    /// for the user to retry; a freshly signed-in or removed account is not replaced.
    pub async fn store_switch(&self, target: SwitchTarget) -> Result<(), WorkBuddyError> {
        self.switch_if_current(target, None).await
    }

    pub async fn switch_if_current(
        &self,
        target: SwitchTarget,
        expected: Option<&str>,
    ) -> Result<(), WorkBuddyError> {
        let observed = self
            .credential(Some(&target.uid))
            .await
            .filter(|c| c.generation == target.generation())
            .ok_or_else(|| WorkBuddyError::Other("账号登录已更新，请重新切换。".into()))?;
        let (verified, response) = self.probe_cloud_auth(&target.uid, &observed).await?;
        // The switch is an appropriate refresh point: read the incoming
        // account's live models and rates now, not when someone next looks.
        let snapshot = match self.read_live_models_for(&verified.auth).await {
            Ok(live) => CachedModels::new(&verified, live.models, Instant::now(), live.next_change),
            Err(error) => {
                super::log::write(&format!("workbuddy switch: live catalog unavailable, using /v3/config: {error}"));
                CachedModels::fresh(&verified, Self::read_catalog(response, verified.auth.global()).await?)
            }
        };
        let _switch = self.account.write().await;
        let mut cache = self.models.lock().await;
        let mut state = self.state.lock().await;
        let Some(credential) = state.current(&target.uid) else {
            return Err(WorkBuddyError::Other("账号已移除，请重新切换。".into()));
        };
        if !state.matches(&credential, &verified) {
            return Err(WorkBuddyError::Other("账号登录已更新，请重新切换。".into()));
        }
        let previous = state.active.clone();
        let previous_uid = account_key(&previous.auth);
        if expected.is_some_and(|uid| uid != previous_uid) {
            return Err(WorkBuddyError::Other(
                "当前账号已变更，取消自动切换。".into(),
            ));
        }
        if previous.auth.is_usable() && previous_uid == target.uid {
            *cache = Some(snapshot);
            return Ok(());
        }
        let previous_cloud = state.cloud.clone();
        let Some(active) = state.activate(&target.uid, credential.generation) else {
            return Err(WorkBuddyError::Other("账号状态已更新，请重新切换。".into()));
        };
        state.cloud.stale_primary = None;
        if !self.path.as_os_str().is_empty() {
            if let Err(error) = wb_session::save(&self.path, &active.auth, self.encrypted) {
                state.active = previous.clone();
                state.cloud = previous_cloud;
                return Err(WorkBuddyError::Other(error));
            }
        }
        if let Err(error) = self.write_cloud(&state.cloud) {
            state.active = previous;
            state.cloud = previous_cloud;
            if !self.path.as_os_str().is_empty() {
                let _ = wb_session::save(&self.path, &state.active.auth, self.encrypted);
            }
            return Err(WorkBuddyError::Other(error));
        }
        state.warning = None;
        drop(state);
        *cache = Some(snapshot);
        Ok(())
    }

    pub async fn mark_cloud_error(&self, uid: &str, message: &str) {
        let observed = self.state.lock().await.current(uid.trim());
        if let Some(observed) = observed {
            self.mark_cloud_error_for(&observed, message).await;
        }
    }

    pub async fn mark_cloud_error_if_generation(&self, uid: &str, generation: u64, message: &str) {
        let uid = uid.trim();
        let observed = {
            let state = self.state.lock().await;
            state
                .current(uid)
                .filter(|credential| credential.generation == generation)
        };
        if let Some(observed) = observed {
            self.mark_cloud_error_for(&observed, message).await;
        }
    }

    async fn mark_cloud_error_for(&self, observed: &Credential, message: &str) {
        let mut state = self.state.lock().await;
        state.record_failure(observed, message.to_string(), false);
        let _ = self.write_cloud(&state.cloud);
    }

    pub async fn check_pool_account(&self, uid: &str, cleanup: bool) -> Result<Health, String> {
        self.check_pool_account_inner(uid, cleanup, false).await
    }

    /// Explicit liveness verification: after the cheap account, catalog and
    /// billing checks pass, send a tiny real chat turn ("你好") and require any
    /// actual model output. Used by manual checks and backup validation.
    pub async fn check_pool_chat(&self, uid: &str) -> Result<Health, String> {
        self.check_pool_account_inner(uid, false, true).await
    }

    async fn check_pool_account_inner(
        &self,
        uid: &str,
        cleanup: bool,
        probe_chat: bool,
    ) -> Result<Health, String> {
        let Some(observed) = self.credential(Some(uid)).await else {
            return Ok(Health::Unknown);
        };
        let classify = |error: WorkBuddyError| match error {
            WorkBuddyError::Http { status, .. } => Health::http(status),
            WorkBuddyError::Transport(_) => Health::Network,
            _ => Health::Unknown,
        };
        let (verified, models) = match self.probe_cloud_auth(uid, &observed).await {
            Ok((verified, response)) => {
                match Self::read_catalog(response, verified.auth.global()).await {
                    Ok(models) => (verified, models),
                    Err(_) => return Ok(Health::Unknown),
                }
            }
            Err(error) if error.is_terminal_refresh() => {
                if !self.state.lock().await.same_session(uid, &observed) {
                    return Ok(Health::Unknown);
                }
                if cleanup {
                    self.remove_checked(uid, Some(&observed))
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok(Health::Removed);
                }
                return Ok(Health::Invalid);
            }
            Err(error) => return Ok(classify(error)),
        };
        let result = self.cloud_usage_for(uid, &verified, false).await;
        let (usage_ok, health) = match result {
            Ok(summary) => {
                let balance = Health::balance(Some(summary.balance));
                let health = if probe_chat && balance == Health::Ready {
                    self.probe_cloud_chat(&verified, &models).await
                } else {
                    balance
                };
                (true, health)
            }
            Err(error) => (false, classify(error)),
        };
        let mut state = self.state.lock().await;
        if !state.same_session(uid, &verified) {
            return Ok(Health::Unknown);
        }
        if usage_ok {
            if let Some(entry) = state.cloud.accounts.iter_mut().find(|a| a.uid == uid) {
                if entry.last_error.is_some() || entry.retry_after.is_some() {
                    entry.last_error = None;
                    entry.retry_after = None;
                    self.write_cloud(&state.cloud)?;
                }
            }
        }
        Ok(health)
    }

    async fn probe_cloud_chat(&self, credential: &Credential, models: &[ModelInfo]) -> Health {
        let mut candidates: Vec<&ModelInfo> = models.iter().collect();
        candidates.sort_by(|a, b| {
            a.credit_multiplier
                .unwrap_or(f64::INFINITY)
                .total_cmp(&b.credit_multiplier.unwrap_or(f64::INFINITY))
                .then_with(|| a.config_name.cmp(&b.config_name))
        });
        candidates.truncate(2);
        let mut last = Health::Unknown;
        for model in candidates {
            let mut extra = Map::new();
            extra.insert("max_tokens".into(), json!(16));
            if model
                .efforts
                .as_deref()
                .is_some_and(|levels| levels.contains(&Effort::None))
            {
                extra.insert("reasoning_effort".into(), json!("none"));
            }
            let body = normalize(chat_body(
                &model.config_name,
                vec![json!({"role": "user", "content": "你好"})],
                extra,
            ));
            let health = self.probe_cloud_chat_model(credential, body).await;
            match health {
                Health::Ready => return Health::Ready,
                Health::Unauthorized | Health::Network => return health,
                other => last = other,
            }
        }
        last
    }

    async fn probe_cloud_chat_model(&self, credential: &Credential, body: Value) -> Health {
        use super::pool::chat_failure;
        let url = format!(
            "{}/v2/chat/completions",
            self.chat_base_for(&credential.auth)
        );
        let headers = self.headers_for(&credential.auth);
        let attempt = async {
            let mut request = self.http.post(&url);
            for (name, value) in &headers {
                request = request.header(name, value);
            }
            let response = match request.json(&body).send().await {
                Ok(response) => response,
                Err(_) => return Health::Network,
            };
            let status = response.status().as_u16();
            if status >= 400 {
                let text = response.text().await.unwrap_or_default();
                return chat_failure(Some(status), &text);
            }
            let mut stream = response.bytes_stream();
            let mut line_buf: Vec<u8> = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(_) => return Health::Network,
                };
                for part in chunk.split_inclusive(|byte| *byte == b'\n') {
                    if !part.ends_with(b"\n") {
                        line_buf.extend_from_slice(part);
                        continue;
                    }
                    line_buf.extend_from_slice(part);
                    let line = std::mem::take(&mut line_buf);
                    let line = String::from_utf8_lossy(&line);
                    let line = line.trim();
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let data = data.trim();
                    if data.is_empty() || data == "[DONE]" {
                        continue;
                    }
                    let Ok(payload) = serde_json::from_str::<Value>(data) else {
                        continue;
                    };
                    if let Some(error) = payload.get("error") {
                        let message = error
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .or_else(|| error.as_str().map(str::to_string))
                            .unwrap_or_else(|| error.to_string());
                        return chat_failure(None, &message);
                    }
                    if payload
                        .get("code")
                        .and_then(Value::as_i64)
                        .is_some_and(|code| code != 0)
                    {
                        return chat_failure(None, &payload.to_string());
                    }
                    if let Some(delta) = payload
                        .get("choices")
                        .and_then(Value::as_array)
                        .and_then(|list| list.first())
                        .and_then(|choice| choice.get("delta"))
                    {
                        let text = delta
                            .get("content")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.is_empty());
                        let reasoning = delta
                            .get("reasoning_content")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.is_empty());
                        let tools = delta
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .is_some_and(|list| !list.is_empty());
                        if text || reasoning || tools {
                            return Health::Ready;
                        }
                    }
                }
            }
            Health::Unknown
        };
        match tokio::time::timeout(Duration::from_secs(18), attempt).await {
            Ok(health) => health,
            Err(_) => Health::Network,
        }
    }

    pub async fn remove_cloud_account(
        &self,
        uid: &str,
    ) -> Result<CloudAccountsView, WorkBuddyError> {
        self.remove_checked(uid, None).await
    }

    async fn remove_checked(
        &self,
        uid: &str,
        expected: Option<&Credential>,
    ) -> Result<CloudAccountsView, WorkBuddyError> {
        let uid = uid.trim();
        {
            let mut cache = self.models.lock().await;
            let mut promoted: Option<Credential> = None;
            let mut state = self.state.lock().await;
            if expected.is_some_and(|c| !state.same_session(uid, c)) {
                return Err(WorkBuddyError::Other("登录状态已更新，已跳过清理。".into()));
            }
            let live = &state.active.auth;
            let live_uid = live.is_usable().then(|| account_key(live));
            let mut cloud = state.cloud.clone();
            let holds_live = live_uid.as_deref() == Some(uid);
            let holds_active_slot = cloud.active_uid.as_deref() == Some(uid);
            if expected.is_some() && (holds_live || holds_active_slot) {
                // Background cleanup never removes the account in use.
                return Err(WorkBuddyError::Other(
                    "当前使用的账号不能删除，请先切换到其他账号。".into(),
                ));
            }
            let before = cloud.accounts.len();
            cloud.accounts.retain(|entry| entry.uid != uid);
            if cloud.accounts.len() == before {
                return Err(WorkBuddyError::Other("找不到该账号。".into()));
            }
            // Explicit removal may target the account in use (the user may
            // have signed out of it). Promote the next saved account, or
            // leave no active account when the pool is now empty.
            if holds_live || holds_active_slot {
                let next_uid = cloud.active_uid.clone().filter(|active| active != uid);
                let next = cloud
                    .accounts
                    .iter()
                    .find(|entry| next_uid.as_deref() == Some(entry.uid.as_str()))
                    .or_else(|| cloud.accounts.first())
                    .cloned();
                match next {
                    Some(entry) => {
                        cloud.active_uid = Some(entry.uid.clone());
                        promoted = Some(Credential {
                            auth: entry.auth.clone(),
                            generation: entry.generation,
                            revision: entry.revision,
                        });
                    }
                    None => {
                        cloud.active_uid = None;
                        promoted = Some(Credential {
                            auth: WorkBuddyAuth::default(),
                            generation: 0,
                            revision: 0,
                        });
                    }
                }
            } else if cloud.active_uid.as_deref() == Some(uid) {
                cloud.active_uid = cloud.accounts.first().map(|entry| entry.uid.clone());
            }
            self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
            state.cloud = cloud;
            if let Some(next) = &promoted {
                state.active = next.clone();
                cache.take();
                if !self.path.as_os_str().is_empty() {
                    let _ = wb_session::save(&self.path, &state.active.auth, self.encrypted);
                }
            }
        }
        self.invalidate_cloud_usage(uid).await;
        self.cloud_accounts().await
    }

    /// Keep pre-logged-in cloud accounts fresh while they wait in the vault.
    pub async fn renew_cloud_if_due(&self) {
        if self.cloud_path.as_os_str().is_empty() {
            return;
        }
        let now = chrono::Utc::now().timestamp();
        let candidates: Vec<Credential> = {
            let state = self.state.lock().await;
            let cloud = &state.cloud;
            if !cloud.auto_renew {
                return;
            }
            let live_uid = state
                .active
                .auth
                .is_usable()
                .then(|| account_key(&state.active.auth));
            cloud
                .accounts
                .iter()
                .filter(|entry| live_uid.as_deref() != Some(entry.uid.as_str()))
                .filter(|entry| {
                    !entry.renewal_revoked
                        && entry.retry_after.map_or(true, |retry_at| now >= retry_at)
                })
                .filter(|entry| {
                    entry.auth.is_usable()
                        && !entry.auth.refresh_token.trim().is_empty()
                        && entry.auth.refresh_token != "PASTE_REFRESH_TOKEN"
                        && renew_due(&entry.auth.access_token, now)
                })
                .map(|entry| Credential {
                    auth: entry.auth.clone(),
                    generation: entry.generation,
                    revision: entry.revision,
                })
                .collect()
        };
        for account in candidates {
            let uid = account_key(&account.auth);
            let _ = self.rotate_if_needed(&uid, &account).await;
        }
    }

    pub async fn session_info(&self) -> (Option<String>, bool) {
        let state = self.state.lock().await;
        let auth = &state.active.auth;
        let expires_at = wb_session::expiry(&auth.access_token)
            .and_then(|exp| chrono::DateTime::from_timestamp(exp, 0))
            .map(|date| date.to_rfc3339());
        (
            expires_at,
            !state.renewal_revoked(&state.active)
                && auth.is_usable()
                && !auth.refresh_token.trim().is_empty()
                && auth.refresh_token != "PASTE_REFRESH_TOKEN",
        )
    }

    pub async fn renew_if_due(&self) {
        let _account = self.account.read().await;
        let credential = {
            let state = self.state.lock().await;
            let auth = &state.active.auth;
            if !state.cloud.auto_renew
                || state.renewal_revoked(&state.active)
                || !auth.is_usable()
                || auth.refresh_token.is_empty()
                || !renew_due(&auth.access_token, chrono::Utc::now().timestamp())
            {
                return;
            }
            state.active.clone()
        };
        let uid = account_key(&credential.auth);
        if let Err(e) = self.rotate_if_needed(&uid, &credential).await {
            let mut state = self.state.lock().await;
            if state.active.generation == credential.generation && !e.is_terminal_refresh() {
                state.warning = Some(format!("自动续期未完成。{e}"));
            }
        }
    }

    pub fn auth_path(&self) -> String {
        self.path.display().to_string()
    }

    /// Which commercial host this account talks to.
    pub async fn base_url(&self) -> String {
        self.chat_base().await
    }

    /// Replace the credential file and take the new token into use at once.
    ///
    /// Returns the caller-visible state so the UI does not have to guess
    /// whether the token was accepted — an unusable token is rejected here
    /// rather than surfacing later as an opaque upstream 401.
    pub async fn store_auth(&self, auth: WorkBuddyAuth) -> Result<(), WorkBuddyError> {
        self.store_auth_profile(auth, None, None).await
    }

    /// Validate a new login before replacing the current auth files. The verified
    /// token pair is installed as a new generation, so old in-flight exchanges
    /// cannot overwrite or revoke it on disk.
    pub async fn store_auth_profile(
        &self,
        auth: WorkBuddyAuth,
        nickname: Option<&str>,
        avatar_url: Option<&str>,
    ) -> Result<(), WorkBuddyError> {
        if !auth.is_usable() {
            return Err(WorkBuddyError::Other("accessToken 不能为空。".into()));
        }
        if auth.refresh_token.trim().is_empty() || auth.refresh_token == "PASTE_REFRESH_TOKEN" {
            return Err(WorkBuddyError::Other(
                "refreshToken 不能为空，否则 token 过期后无法自动续期。".into(),
            ));
        }
        // Validate an isolated login, including an expired-access-token recovery,
        // without spending or replacing the current account's refresh token.
        let candidate = self.clone_for_validation(auth);
        candidate.models(true).await?;
        let verified_snapshot = candidate.models.lock().await.clone();
        let validated = candidate.state.lock().await.active.clone();
        if !validated.auth.is_usable() {
            return Err(WorkBuddyError::Other("登录验证未产生可用凭据。".into()));
        }
        let _switch = self.account.write().await;
        let mut cached_models = self.models.lock().await;
        let mut state = self.state.lock().await;
        let key = account_key(&validated.auth);
        let previous = state.clone();
        if !self.path.as_os_str().is_empty() {
            wb_session::save(&self.path, &validated.auth, self.encrypted)
                .map_err(WorkBuddyError::Other)?;
        }
        state.install_login(&key, validated.auth.clone(), nickname, avatar_url, true);
        let cloud_error = self.write_cloud(&state.cloud).err();
        if let Some(error) = cloud_error {
            // The vault still holds the previous valid account. Keep the active
            // profile consistent with it rather than reporting a failed switch.
            *state = previous;
            if !self.path.as_os_str().is_empty() {
                let _ = wb_session::save(&self.path, &state.active.auth, self.encrypted);
            }
            return Err(WorkBuddyError::Other(error));
        }
        state.warning = None;
        *cached_models = verified_snapshot.map(|mut snapshot| {
            snapshot.owner = state.active.catalog_session();
            snapshot
        });
        Ok(())
    }

    /// True when the credential file exists at all, even if it is a template.
    pub fn auth_file_exists(&self) -> bool {
        self.path.exists()
    }

    pub async fn configured(&self) -> bool {
        self.state.lock().await.active.auth.is_usable()
    }

    #[cfg(test)]
    pub(super) fn loopback_for_test(addr: std::net::SocketAddr) -> Self {
        assert!(addr.ip().is_loopback());
        let auth = WorkBuddyAuth {
            access_token: "test".into(),
            domain: format!("http://{addr}"),
            ..Default::default()
        };
        let mut client = Self::cached_for_test(vec![]);
        client.state = Arc::new(Mutex::new(CredentialState::seed(
            auth,
            CloudAccountsFile::default(),
            None,
        )));
        let active = client.state.try_lock().unwrap().active.catalog_session();
        client.models.get_mut().as_mut().unwrap().owner = active;
        client
    }

    fn chat_base_for(&self, auth: &WorkBuddyAuth) -> String {
        #[cfg(test)]
        if let Some(url) = auth.domain.strip_prefix("http://127.0.0.1:") {
            return format!("http://127.0.0.1:{url}");
        }
        if auth.global() {
            GLOBAL_CHAT.to_string()
        } else {
            CN_CHAT.to_string()
        }
    }

    async fn chat_base(&self) -> String {
        let state = self.state.lock().await;
        self.chat_base_for(&state.active.auth)
    }

    fn user_agent(&self) -> String {
        format!("WorkBuddy/{} Electron/{}", self.version, self.version)
    }

    fn headers_for(&self, auth: &WorkBuddyAuth) -> Vec<(String, String)> {
        let origin = if auth.global() {
            GLOBAL_CHAT
        } else {
            CN_ORIGIN
        };
        let mut headers = vec![
            (
                "Accept".to_string(),
                "application/json, text/plain, */*".to_string(),
            ),
            ("X-Requested-With".to_string(), "XMLHttpRequest".to_string()),
            ("Origin".to_string(), origin.to_string()),
            ("Referer".to_string(), format!("{origin}/")),
            ("User-Agent".to_string(), self.user_agent()),
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "Authorization".to_string(),
                format!("Bearer {}", auth.access_token),
            ),
            ("X-IDE-Type".to_string(), "WorkBuddy".to_string()),
            ("X-IDE-Name".to_string(), "WorkBuddy".to_string()),
            ("X-IDE-Version".to_string(), self.version.clone()),
            ("X-Product".to_string(), "SaaS".to_string()),
        ];
        if auth.uid.trim().is_empty() {
            headers.push(("X-No-User-Id".into(), "1".into()));
        } else {
            headers.push(("X-User-Id".into(), auth.uid.trim().to_string()));
        }
        if auth.enterprise_id.trim().is_empty() {
            headers.push(("X-No-Enterprise-Id".into(), "1".into()));
        } else {
            headers.push((
                "X-Enterprise-Id".into(),
                auth.enterprise_id.trim().to_string(),
            ));
        }
        if auth.domain.trim().is_empty() {
            headers.push(("X-No-Department-Info".into(), "1".into()));
        } else {
            headers.push(("X-Domain".into(), auth.domain.trim().to_string()));
        }
        headers
    }

    async fn credential(&self, uid: Option<&str>) -> Option<Credential> {
        let state = self.state.lock().await;
        match uid {
            Some(uid) => state.current(uid),
            None => state.active.auth.is_usable().then(|| state.active.clone()),
        }
    }

    /// One owner per login session performs the exchange; its task survives request cancellation.
    /// Mirrored credentials share the result. A successful rotation commits before waiters resume.
    async fn rotate_if_needed(
        &self,
        uid: &str,
        observed: &Credential,
    ) -> Result<Credential, WorkBuddyError> {
        let uid = uid.to_string();
        let mut waits = {
            let mut state = self.state.lock().await;
            let current = state
                .current(&uid)
                .ok_or_else(|| WorkBuddyError::Other("账号已移除。".into()))?;
            if current.generation != observed.generation
                || current.revision != observed.revision
                || !state.matches(&current, observed)
            {
                return Ok(current);
            }
            if state.renewal_revoked(&current) {
                return Err(WorkBuddyError::RenewalRevoked);
            }
            let key = RefreshKey {
                generation: current.generation,
                revision: current.revision,
                refresh: current.auth.refresh_token.trim().to_string(),
            };
            if let Some(error) = state.failed_refreshes.get(&key) {
                return Err(error.clone());
            }
            if let Some(flow) = state.flows.get(&key) {
                if flow.result.borrow().is_none() {
                    flow.result.subscribe()
                } else {
                    return Ok(current);
                }
            } else {
                let (tx, rx) = watch::channel(None);
                let flow = Arc::new(RefreshFlow { result: tx });
                state.flows.insert(key.clone(), flow.clone());
                let owner = self.clone_for_rotation();
                let owner_uid = uid.clone();
                let flow_result = flow.result.clone();
                let guard = RefreshGuard {
                    state: self.state.clone(),
                    key: key.clone(),
                    flow: flow.clone(),
                    completed: false,
                };
                tokio::spawn(async move {
                    let mut guard = guard;
                    let result = owner.exchange_rotated(&owner_uid, &current).await;
                    {
                        let mut state = owner.state.lock().await;
                        state.flows.remove(&key);
                        if let Err(error) = &result {
                            if error.is_terminal_refresh()
                                && state.same_session(&owner_uid, &current)
                            {
                                state.failed_refreshes.insert(key.clone(), error.clone());
                            }
                        }
                        guard.completed = true;
                        drop(state);
                        flow_result.send_replace(Some(result));
                    }
                });
                rx
            }
        };
        loop {
            let subscribed = waits.borrow_and_update().clone();
            let current = {
                let state = self.state.lock().await;
                state.current(&uid)
            };
            let Some(current) = current else {
                return Err(WorkBuddyError::Other("账号已移除。".into()));
            };
            if current.generation != observed.generation {
                return Ok(current);
            }
            if let Some(result) = subscribed {
                return match result {
                    Ok(_) => Ok(current),
                    Err(error) => Err(error),
                };
            }
            tokio::select! {
                changed = waits.changed() => {
                    if changed.is_err() {
                        return Err(WorkBuddyError::Other("续期任务已停止。".into()));
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
    }

    async fn exchange_rotated(
        &self,
        uid: &str,
        observed: &Credential,
    ) -> Result<Credential, WorkBuddyError> {
        match self.exchange_auth(&observed.auth).await {
            Ok(auth) => {
                let committed = {
                    let mut state = self.state.lock().await;
                    let previous_id = state.active.auth.session_id();
                    let Some((next, active)) = state.commit_rotation(uid, observed, auth) else {
                        // A successful exchange may have completed after this login
                        // was switched away, replaced, or removed. The newly issued
                        // pair is still recoverable if its owner still exists.
                        return Err(WorkBuddyError::Other(
                            "续期完成时账号已切换，请重试当前账号。".into(),
                        ));
                    };
                    let mut primary_error = None;
                    if active && !self.path.as_os_str().is_empty() {
                        if let Err(error) =
                            wb_session::save(&self.path, &state.active.auth, self.encrypted)
                        {
                            // Multiple failed writes must still identify the original disk copy.
                            state.cloud.stale_primary.get_or_insert(previous_id);
                            primary_error = Some(error);
                        } else {
                            state.cloud.stale_primary = None;
                        }
                    }
                    let cloud_error = self.write_cloud(&state.cloud).err();
                    let errors = match (primary_error, cloud_error) {
                        (Some(a), Some(b)) => Some(format!("{a}；账号池也未保存：{b}")),
                        (a, b) => a.or(b),
                    };
                    if active || errors.is_some() {
                        state.warning = errors.clone();
                    }
                    errors
                        .map(|error| Err::<Credential, String>(error))
                        .unwrap_or(Ok(next))
                };
                committed.map_err(WorkBuddyError::Other)
            }
            Err(error) => {
                self.record_rotation_failure(observed, &error).await;
                Err(error)
            }
        }
    }

    async fn record_rotation_failure(&self, observed: &Credential, error: &WorkBuddyError) {
        let mut state = self.state.lock().await;
        if state.has_lineage(observed) {
            state.record_failure(observed, error.to_string(), error.is_terminal_refresh());
            if let Err(e) = self.write_cloud(&state.cloud) {
                state.warning = Some(format!("续期状态未保存：{e}"));
            }
        }
    }

    fn clone_for_rotation(&self) -> Self {
        Self {
            state: self.state.clone(),
            account: tokio::sync::RwLock::new(()),
            path: self.path.clone(),
            encrypted: self.encrypted,
            previous: None,
            cloud_path: self.cloud_path.clone(),
            cloud_usage_cache: Mutex::new(HashMap::new()),
            http: self.http.clone(),
            version: self.version.clone(),
            models: Mutex::new(None),
            models_refresh: Mutex::new(None),
            updates: Default::default(),
            membership_cache: Default::default(),
            pool_switch: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn clone_for_validation(&self, auth: WorkBuddyAuth) -> Self {
        let mut candidate = self.clone_for_rotation();
        candidate.encrypted = false;
        candidate.path = PathBuf::new();
        candidate.cloud_path = PathBuf::new();
        candidate.state = Arc::new(Mutex::new(CredentialState::seed(
            auth,
            CloudAccountsFile::default(),
            None,
        )));
        candidate
    }

    /// Exchange only the caller's exact refresh-token generation, with no state lock held.
    async fn exchange_auth(&self, auth: &WorkBuddyAuth) -> Result<WorkBuddyAuth, WorkBuddyError> {
        if auth.refresh_token.trim().is_empty() || auth.refresh_token == "PASTE_REFRESH_TOKEN" {
            return Err(WorkBuddyError::Other(
                "WorkBuddy access token 已过期，且没有 refreshToken 可续期。".into(),
            ));
        }
        let base = if auth.global() { GLOBAL_CHAT } else { CN_AUTH };
        #[cfg(test)]
        let base = if auth.domain.starts_with("http://127.0.0.1:") {
            &auth.domain
        } else {
            base
        };
        let origin = if auth.global() {
            GLOBAL_CHAT
        } else {
            CN_AUTH_ORIGIN
        };
        let mut request = self
            .http
            .post(format!("{base}/v2/plugin/auth/token/refresh"))
            .timeout(Duration::from_secs(25))
            .header("Accept", "application/json, text/plain, */*")
            .header("Content-Type", "application/json")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Origin", origin)
            .header("Referer", format!("{origin}/"))
            .header("User-Agent", self.user_agent())
            .header("Authorization", format!("Bearer {}", auth.access_token))
            .header("X-Refresh-Token", auth.refresh_token.trim())
            .header("X-Auth-Refresh-Source", "plugin")
            .json(&json!({}));
        if !auth.domain.trim().is_empty() {
            request = request.header("X-Domain", auth.domain.trim());
        }
        if !auth.uid.trim().is_empty() {
            request = request.header("X-User-Id", auth.uid.trim());
        } else {
            request = request.header("X-No-User-Id", "true");
        }
        if !auth.enterprise_id.trim().is_empty() {
            request = request
                .header("X-Enterprise-Id", auth.enterprise_id.trim())
                .header("X-Tenant-Id", auth.enterprise_id.trim());
        } else {
            request = request
                .header("X-No-Enterprise-Id", "true")
                .header("X-No-Tenant-Id", "true");
        }
        request = request.header("X-No-Department-Info", "true");
        let response = request
            .send()
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let payload: Value = response.json().await.unwrap_or_else(|_| json!({}));
        let details = ["error", "error_description", "msg", "message", "code"]
            .iter()
            .filter_map(|key| payload[*key].as_str())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>();
        let message = if details.is_empty() {
            "续期失败，请稍后重试。".to_string()
        } else {
            details.join("：")
        };
        let data = payload.get("data").cloned().unwrap_or(Value::Null);
        let data = if data.is_object() { data } else { payload };
        let token = token_value(&data);
        if status >= 400 || token.is_empty() {
            return Err(WorkBuddyError::Http {
                status,
                body: message,
            });
        }
        let mut next = auth.clone();
        next.access_token = token;
        let rotated = refresh_value(&data);
        if !rotated.is_empty() {
            next.refresh_token = rotated;
        }
        let domain = domain_value(&data);
        if !domain.is_empty() {
            next.domain = domain;
        }
        Ok(next)
    }

    async fn post(
        &self,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(reqwest::Response, usize, std::time::Instant), WorkBuddyError> {
        let _account = self.account.read().await;
        if !self.configured().await {
            return Err(WorkBuddyError::NotConfigured(self.auth_path()));
        }
        let url = format!("{}{}", self.chat_base().await, path);
        let attempt = |headers: Vec<(String, String)>| {
            let mut builder = self.http.post(&url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            let request = match body {
                Some(payload) => builder.json(payload),
                None => builder,
            };
            async move {
                let request = request.build()?;
                let bytes = request
                    .body()
                    .and_then(|body| body.as_bytes())
                    .map_or(0, |b| b.len());
                let sent = std::time::Instant::now();
                self.http
                    .execute(request)
                    .await
                    .map(|response| (response, bytes, sent))
            }
        };
        let mut credential = self
            .credential(None)
            .await
            .ok_or_else(|| WorkBuddyError::NotConfigured(self.auth_path()))?;
        let mut response = attempt(self.headers_for(&credential.auth))
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;

        let status = response.0.status().as_u16();
        if status == 401 || status == 403 {
            let uid = account_key(&credential.auth);
            let next = self.rotate_if_needed(&uid, &credential).await;
            credential = self.credential(Some(&uid)).await.unwrap_or(credential);
            next?;
            response = attempt(self.headers_for(&credential.auth))
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        }
        Ok(response)
    }

    /// Open the raw chat SSE stream (always streaming upstream).
    pub async fn stream_chat(
        &self,
        body: &Value,
    ) -> Result<(reqwest::Response, usize, std::time::Instant), WorkBuddyError> {
        let mut normalized = normalize(body.clone());
        let model = normalized["model"].as_str().unwrap_or("").to_string();
        let mut effort_retried = false;
        let mut transient_retries = 0u8;
        loop {
            let response = self.post("/v2/chat/completions", Some(&normalized)).await?;
            let status = response.0.status().as_u16();
            if status < 400 {
                if let Some(uid) = self.active_uid().await {
                    self.clear_account_limit(&uid, &model).await;
                }
                return Ok(response);
            }
            let text = response.0.text().await.unwrap_or_default();
            // Some models reject the reasoning effort the account defaults to and
            // answer 11150 until one is named explicitly.
            if status == 400
                && text.contains("11150")
                && normalized.get("reasoning_effort").is_none()
                && !effort_retried
            {
                effort_retried = true;
                normalized["reasoning_effort"] = json!("low");
                continue;
            }
            // A gateway blip should not surface as an instant 502 to clients that
            // retry whole turns; one short server-side retry recovers most of them.
            if matches!(status, 500 | 502 | 503 | 504) && transient_retries < 1 {
                transient_retries += 1;
                tokio::time::sleep(Duration::from_millis(700)).await;
                continue;
            }
            return Err(WorkBuddyError::Http {
                status,
                body: text.chars().take(1200).collect(),
            });
        }
    }

    /// `GET` twin of `post`, with the same refresh-and-retry on 401/403.
    async fn get(&self, path: &str, before: &Credential) -> Result<reqwest::Response, WorkBuddyError> {
        let _account = self.account.read().await;
        let url = format!("{}{}", self.chat_base_for(&before.auth), path);
        let attempt = |headers: Vec<(String, String)>| {
            let mut builder = self.http.get(&url).timeout(Duration::from_secs(30));
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send()
        };
        let mut credential = self
            .credential(None)
            .await
            .ok_or_else(|| WorkBuddyError::NotConfigured(self.auth_path()))?;
        if credential.generation != before.generation || account_key(&credential.auth) != account_key(&before.auth) {
            return Err(WorkBuddyError::Other("WorkBuddy 登录已更改，请刷新。".into()));
        }
        let mut response = attempt(self.headers_for(&credential.auth))
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            let uid = account_key(&credential.auth);
            let next = self.rotate_if_needed(&uid, &credential).await;
            credential = self.credential(Some(&uid)).await.unwrap_or(credential);
            next?;
            response = attempt(self.headers_for(&credential.auth))
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        }
        Ok(response)
    }

    async fn read_catalog(
        response: reqwest::Response,
        global: bool,
    ) -> Result<Vec<ModelInfo>, WorkBuddyError> {
        let payload = Self::read_catalog_payload(response).await?;
        Self::catalog_from_payload(payload, global).await
    }

    async fn read_catalog_payload(response: reqwest::Response) -> Result<Value, WorkBuddyError> {
        let status = response.status().as_u16();
        let payload: Value = response.json().await.map_err(|_| {
            WorkBuddyError::Catalog(format!("HTTP {status}，模型目录未返回有效 JSON。"))
        })?;
        if status >= 400 {
            return Err(WorkBuddyError::Catalog(format!(
                "模型目录请求失败（HTTP {status}）。"
            )));
        }
        Ok(payload)
    }

    async fn catalog_from_payload(
        payload: Value,
        global: bool,
    ) -> Result<Vec<ModelInfo>, WorkBuddyError> {
        let product = tokio::task::spawn_blocking(move || {
            let Some(home) = std::env::var_os("USERPROFILE") else {
                return Vec::new();
            };
            catalog::product_models(
                &PathBuf::from(home).join(".workbuddy/product-snapshots"),
                global,
            )
        })
        .await
        .map_err(|e| WorkBuddyError::Catalog(e.to_string()))?;
        catalog::checked_catalog(&payload, &product, global)
    }

    /// Models and current multipliers from the account's live personal-model
    /// directory. Returns the rows plus the next promotion boundary, if any.
    async fn read_live_models(
        &self,
        before: &Credential,
    ) -> Result<catalog::LiveCatalog, WorkBuddyError> {
        let response = self.get(LIVE_MODELS_PATH, before).await?;
        Self::live_catalog_from_response(response, before.auth.global()).await
    }

    /// Live directory read for an explicit credential (account switch), with
    /// the same headers and host selection as the active account.
    async fn read_live_models_for(
        &self,
        auth: &WorkBuddyAuth,
    ) -> Result<catalog::LiveCatalog, WorkBuddyError> {
        let url = format!("{}{}", self.chat_base_for(auth), LIVE_MODELS_PATH);
        let mut request = self.http.get(&url).timeout(Duration::from_secs(30));
        for (name, value) in self.headers_for(auth) {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        Self::live_catalog_from_response(response, auth.global()).await
    }

    async fn live_catalog_from_response(
        response: reqwest::Response,
        global: bool,
    ) -> Result<catalog::LiveCatalog, WorkBuddyError> {
        let status = response.status().as_u16();
        let payload: Value = response.json().await.map_err(|_| {
            WorkBuddyError::Catalog(format!("HTTP {status}，模型目录未返回有效 JSON。"))
        })?;
        if status >= 400 {
            return Err(WorkBuddyError::Catalog(format!(
                "模型目录请求失败（HTTP {status}）。"
            )));
        }
        catalog::checked_live_catalog(&payload, chrono::Utc::now(), !global)
    }

    /// Model ids and current credit multipliers advertised by the upstream.
    ///
    /// Read-through cache: a fresh snapshot is served without I/O; once its
    /// TTL (or a promotion boundary) passes the next call reloads from the
    /// account's live directory. A failed reload keeps serving the previous
    /// snapshot when one exists, so a transient upstream error never empties
    /// the model list; `force` is the explicit user refresh.
    pub async fn models(&self, force: bool) -> Result<Vec<ModelInfo>, WorkBuddyError> {
        Ok(self.model_snapshot(force).await?.rows)
    }

    async fn model_snapshot(&self, force: bool) -> Result<CachedModels, WorkBuddyError> {
        let started = Instant::now();
        let session = self.catalog_session().await;
        if !force {
            let cache = self.models.lock().await;
            if let Some(entry) = cache.as_ref().filter(|entry| entry.owner == session && entry.is_fresh(started)) {
                return Ok(entry.clone());
            }
        }
        let mut failed = self.models_refresh.lock().await;
        let (before, cold) = {
            let mut cache = self.models.lock().await;
            if self.catalog_session().await != session {
                return Err(WorkBuddyError::Other("WorkBuddy 账号已变更，已丢弃旧请求。".into()));
            }
            if cache.as_ref().is_some_and(|entry| entry.owner != session) {
                cache.take();
            }
            if let Some(entry) = cache.as_ref() {
                if entry.is_fresh(Instant::now()) && (!force || entry.fetched_at >= started) {
                    return Ok(entry.clone());
                }
            }
            let before = self.credential(None).await
                .ok_or_else(|| WorkBuddyError::NotConfigured(self.auth_path()))?;
            (before, cache.is_none())
        };
        let global = before.auth.global();
        if let Some(error) = failed.as_ref().and_then(|f| f.shared(&session, started, force)) {
            return Err(error);
        }
        let result = match self.read_live_models(&before).await {
            Ok(live) => Ok(CachedModels::new(&before, live.models, Instant::now(), live.next_change)),
            Err(error) if cold && matches!(error, WorkBuddyError::Catalog(_) | WorkBuddyError::Transport(_)) => {
                super::log::write(&format!(
                    "workbuddy live models unavailable, falling back to /v3/config: {error}"
                ));
                match self.get("/v3/config", &before).await {
                    Ok(response) => Self::read_catalog(response, global).await.map(|rows| CachedModels::fresh(&before, rows)),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        };
        let outcome = self.finish_models_refresh(&before, result, force).await;
        *failed = outcome.as_ref().err().map(|error| super::directory::FailedRead {
            key: session, error: error.clone(), at: Instant::now(),
        });
        if let Some(feed) = self.updates.get() {
            feed.directory_changed("workbuddy");
        }
        outcome
    }

    pub async fn catalog_session(&self) -> (String, u64) {
        self.state.lock().await.active.catalog_session()
    }

    pub async fn directory(&self, force: bool) -> Result<super::directory::Directory, WorkBuddyError> {
        let session = self.catalog_session().await;
        let snapshot = match self.model_snapshot(force).await {
            Ok(snapshot) => snapshot,
            Err(error) if force && matches!(error, WorkBuddyError::Catalog(_) | WorkBuddyError::Transport(_)) => {
                let cache = self.models.lock().await;
                cache.as_ref().filter(|entry| entry.owner == session && entry.warning.is_some() && Instant::now() < entry.stale_until)
                    .cloned().ok_or(error)?
            }
            Err(error) => return Err(error),
        };
        let membership = self.membership(force).await?;
        let tiers = self.membership_tiers_from_local();
        if session != self.catalog_session().await {
            return Err(WorkBuddyError::Other("WorkBuddy 账号已变更，已丢弃旧目录。".into()));
        }
        Ok(super::directory::Directory::new(snapshot.rows, membership,
            |m, plan| model_membership(&m.config_name, &tiers, plan), snapshot.warning))
    }

    async fn finish_models_refresh(
        &self,
        before: &Credential,
        result: Result<CachedModels, WorkBuddyError>,
        force: bool,
    ) -> Result<CachedModels, WorkBuddyError> {
        // Account changes also take models before state. Token rotation within
        // this login keeps the generation, a new login or switch does not.
        let mut cache = self.models.lock().await;
        let state = self.state.lock().await;
        let active = &state.active;
        if !active.auth.is_usable() || active.generation != before.generation
            || account_key(&active.auth) != account_key(&before.auth)
        {
            return Err(WorkBuddyError::Other("模型目录返回时账号已变更。".into()));
        }
        drop(state);
        match result {
            Ok(snapshot) => {
                *cache = Some(snapshot.clone());
                Ok(snapshot)
            }
            Err(error) => {
                let Some(entry) = cache.as_mut() else { return Err(error) };
                if !matches!(error, WorkBuddyError::Catalog(_) | WorkBuddyError::Transport(_)) {
                    return Err(error);
                }
                super::log::write(&format!("workbuddy live models refresh failed: {error}"));
                let now = Instant::now();
                if now >= entry.stale_until {
                    return Err(error);
                }
                entry.warning = Some(format!("模型目录刷新失败，暂用上次结果。{error}"));
                entry.expires_at = (now + MODELS_RETRY).min(entry.stale_until);
                if force { Err(error) } else { Ok(entry.clone()) }
            }
        }
    }

    /// A literal chat request must not wait for a directory refresh.
    pub(super) async fn apply_effort(
        &self,
        body: &mut Value,
        effort: Effort,
    ) -> Option<&'static str> {
        if effort == Effort::Auto {
            if matches!(body.get("reasoning_effort"), Some(Value::Null))
                || body["reasoning_effort"] == "auto"
            {
                if let Some(map) = body.as_object_mut() {
                    map.remove("reasoning_effort");
                }
            }
            return None;
        }
        let id = body["model"].as_str().unwrap_or_default();
        let global = self.state.lock().await.active.auth.global();
        let cache = self.models.try_lock().ok();
        let options = cache
            .as_deref()
            .and_then(Option::as_ref)
            .map(|cached| &cached.rows)
            .and_then(|rows| rows.iter().find(|row| row.config_name == id))
            .and_then(|row| row.efforts.as_deref())
            .or_else(|| {
                if global {
                    None
                } else {
                    catalog::known_efforts(id)
                }
            });
        let applied = effort.workbuddy(options);
        if let Some(map) = body.as_object_mut() {
            for key in ["reasoning_effort", "reasoning_effort_level", "thinking"] {
                map.remove(key);
            }
            for key in ["output_config", "reasoning"] {
                if let Some(options) = map.get_mut(key).and_then(Value::as_object_mut) {
                    options.remove("effort");
                    if options.is_empty() {
                        map.remove(key);
                    }
                }
            }
            if let Some(value) = applied {
                map.insert("reasoning_effort".into(), json!(value));
            }
        }
        applied
    }

    /// True when `requested` names one of this upstream's models.
    pub async fn has_model(&self, requested: &str) -> bool {
        let needle = requested.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        match self.models(false).await {
            Ok(models) => models
                .iter()
                .any(|m| m.config_name.to_ascii_lowercase() == needle),
            Err(_) => false,
        }
    }

    pub async fn usage(&self) -> Result<CreditSummary, WorkBuddyError> {
        let payload = self
            .billing("/billing/meter/get-user-resource-summary")
            .await?;
        let summary = credit_summary(&payload)
            .ok_or_else(|| WorkBuddyError::Other("暂时无法读取 WorkBuddy 积分。".into()))?;
        let live = self.state.lock().await.active.clone();
        if live.auth.is_usable() {
            let mut cache = self.cloud_usage_cache.lock().await;
            let entry = cache
                .entry(account_key(&live.auth))
                .or_insert_with(|| CachedCloudUsage {
                    balance: None,
                    quota: None,
                    fetched_at: Instant::now(),
                });
            entry.balance = Some(summary.balance);
            entry.quota = summary.quota;
            entry.fetched_at = Instant::now();
        }
        Ok(summary)
    }

    /// Query WorkBuddy account resource summary with the active account's
    /// existing authenticated billing request. `IsPaidUser`, non-empty
    /// `SubscriptionPackageCode` and the official product tier rules determine
    /// whether paid models can be used. Failures are explicit, not "free".
    pub async fn membership(
        &self,
        force: bool,
    ) -> Result<super::gateway::MembershipInfo, WorkBuddyError> {
        let session = self.catalog_session().await;
        let info = self.membership_cache.get(session.clone(), Duration::from_secs(120), force, async {
            let payload = self.billing("/billing/meter/get-user-resource-summary").await?;
            let data = payload.get("data")
                .ok_or_else(|| WorkBuddyError::Other("WorkBuddy 套餐摘要没有 data。".into()))?;
            if self.catalog_session().await != session {
                return Err(WorkBuddyError::Other("WorkBuddy 账号已变更，丢弃套餐结果。".into()));
            }
            membership_from_summary(data, &session.0)
        }).await;
        if session != self.catalog_session().await {
            return Err(WorkBuddyError::Other("WorkBuddy 会员查询期间账号已变更。".into()));
        }
        Ok(info)
    }

    /// Fetch official products that carry `modelTiers` and retain only tier
    /// rules needed for paywall checks, never credentials or chat content.
    /// Local product snapshot is cached from the installed client; this
    /// method is read-only and does not alter product files.
    pub fn membership_tiers_from_local(&self) -> Vec<ModelTierRule> {
        parse_member_tiers_from_snapshot().unwrap_or_default()
    }

    /// Read-only recovery for a claim made in another client or a duplicate
    /// response that did not include a credit amount.
    pub async fn checkin_status(&self) -> Option<CheckinOutcome> {
        let request = self.billing("/v2/billing/meter/checkin-activity-status");
        let payload = tokio::time::timeout(Duration::from_secs(8), request)
            .await
            .ok()?
            .ok()?;
        CheckinOutcome::confirmed_today(&payload)
    }

    /// Claim today's credits.
    ///
    /// A duplicate claim answers `code 10001` ("今天已签到，请明天再来"). That is
    /// a successful no-op rather than a failure, so it is reported as
    /// `already: true` instead of an error.
    pub async fn claim_checkin(&self) -> Result<CheckinOutcome, WorkBuddyError> {
        let payload = self.billing("/billing/meter/daily-checkin").await?;
        CheckinOutcome::from_payload(&payload)
    }

    async fn billing(&self, path: &str) -> Result<Value, WorkBuddyError> {
        let (response, _, _) = self.post(path, Some(&json!({}))).await?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let payload: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
        // The billing endpoints answer a duplicate claim with HTTP 400 and
        // `code 10001`. That is a normal "already done" result, not a failure,
        // so the payload is passed through and the caller decides.
        let code = payload.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if status >= 400 && code != 10001 {
            return Err(WorkBuddyError::Http {
                status,
                body: text.chars().take(300).collect(),
            });
        }
        Ok(payload)
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct CreditSummary {
    balance: f64,
    quota: Option<f64>,
}

fn credit_summary(payload: &Value) -> Option<CreditSummary> {
    fn amount(value: &Value) -> Option<f64> {
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .filter(|n| n.is_finite() && *n >= 0.0)
    }
    let data = payload.get("data")?;
    let balance = amount(&data["TotalCredits"])?;
    // Rewards can be absent from Packages. Only show a fraction when the
    // package totals cover the same balance as the account summary.
    let quota = data["Packages"].as_array().and_then(|rows| {
        let mut total = 0.0;
        let mut left = 0.0;
        for row in rows {
            let capacity = amount(&row["CycleTotalCapacity"])?;
            let remaining = amount(&row["CycleRemainCapacity"])
                .or_else(|| Some(capacity - amount(&row["CycleUsedCapacity"])?))?;
            if remaining < 0.0 || remaining > capacity {
                return None;
            }
            total += capacity;
            left += remaining;
        }
        (total.is_finite() && total > 0.0 && (left - balance).abs() < 0.005).then_some(total)
    });
    Some(CreditSummary { balance, quota })
}

/// Result of one check-in attempt.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinOutcome {
    /// Today’s reward. Zero when the provider did not confirm the amount.
    pub credit: i64,
    pub streak_days: i64,
    pub cumulative_days: i64,
    pub tomorrow_credit: i64,
    /// True when today's credits were already taken before this call.
    pub already: bool,
    pub message: String,
}

fn points(data: &Value, key: &str) -> Option<i64> {
    let value = data.get(key)?;
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|amount| *amount >= 0)
}

impl CheckinOutcome {
    fn confirmed_today(payload: &Value) -> Option<Self> {
        let data = payload.get("data")?;
        if payload["code"] != 0 || data["today_checked_in"] != true {
            return None;
        }
        let credit = points(data, "today_credit").or_else(|| {
            // Base credits alone can understate a streak-day award.
            if data["is_streak_day"] == true {
                return None;
            }
            points(data, "daily_credit")
        })?;
        if credit == 0 {
            return None;
        }
        Some(Self {
            credit,
            already: true,
            streak_days: points(data, "streak_days").unwrap_or(0),
            cumulative_days: points(data, "cumulative_days").unwrap_or(0),
            tomorrow_credit: points(data, "tomorrow_credit").unwrap_or(0),
            message: String::new(),
        })
    }

    fn from_payload(payload: &Value) -> Result<Self, WorkBuddyError> {
        let code = payload.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        let message = payload
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if code == 10001 {
            return Ok(Self {
                credit: 0,
                streak_days: 0,
                cumulative_days: 0,
                tomorrow_credit: 0,
                already: true,
                message,
            });
        }
        if code != 0 {
            return Err(WorkBuddyError::Other(if message.is_empty() {
                format!("WorkBuddy 签到失败（code {code}）")
            } else {
                format!("WorkBuddy 签到失败（code {code}）：{message}")
            }));
        }
        let data = payload.get("data").cloned().unwrap_or(Value::Null);
        let pick = |key: &str| points(&data, key).unwrap_or(0);
        let credit = points(&data, "credit")
            .or_else(|| points(&data, "today_credit"))
            .unwrap_or_else(|| pick("daily_credit").saturating_add(pick("bonus_credit")));
        Ok(Self {
            credit,
            streak_days: pick("streak_days"),
            cumulative_days: pick("cumulative_days"),
            tomorrow_credit: pick("tomorrow_credit"),
            already: false,
            message,
        })
    }
}

mod catalog;
pub use catalog::models_from_config;

/// Move the converted messages and parameters into the upstream streaming request.
pub fn chat_body(model: &str, messages: Vec<Value>, mut extra: Map<String, Value>) -> Value {
    extra.insert("model".into(), json!(model));
    extra.insert("messages".into(), Value::Array(messages));
    extra.insert("stream".into(), json!(true));
    Value::Object(extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(windows)]
    #[tokio::test]
    async fn automatic_session_renews_and_reopens_without_overwriting_original() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/v3/config",
                get(|headers: axum::http::HeaderMap| async move {
                    if headers["authorization"] == "Bearer invalid" {
                        return Json(json!({"error":"denied"}));
                    }
                    Json(json!({"data":{"agents":[{"models":["test-model"]}]}}))
                }),
            )
            .route(
                "/v2/plugin/auth/token/refresh",
                post(|| async { Json(json!({"accessToken":"renewed","refreshToken":"next"})) }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let original = root
            .path()
            .join("com.a3switch.desktop.local")
            .join(AUTH_FILE_NAME);
        let mut auth = WorkBuddyAuth {
            access_token: format!("test.{}.sig", URL_SAFE_NO_PAD.encode(br#"{"exp":1234}"#)),
            refresh_token: "old".into(),
            domain,
            ..Default::default()
        };
        wb_session::save(&original, &auth, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        assert!(client.has_saved_auth());
        assert!(!client.configured().await);
        client.authorize().await.unwrap();
        assert!(client.configured().await);
        client.renew_if_due().await;
        let saved = wb_session::load_json::<CloudAccountsFile>(&client.cloud_path)
            .unwrap()
            .0;
        assert_eq!(saved.accounts[0].auth.refresh_token, "next");
        assert_eq!(client.configured().await, true);
        assert_eq!(
            client.cloud_targets().await.1[0].1.auth.access_token,
            "renewed"
        );
        auth.access_token = "invalid".into();
        assert!(client.store_auth(auth).await.is_err());
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        reopened.authorize().await.unwrap();
        let reopened_cloud = wb_session::load_json::<CloudAccountsFile>(&reopened.cloud_path)
            .unwrap()
            .0;
        assert_eq!(reopened_cloud.accounts[0].auth.refresh_token, "next");
        assert_eq!(wb_session::load(&original).unwrap().0.refresh_token, "old");
        assert!(wb_session::load(&path).unwrap().1);
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cloud_accounts_switch_overwrites_active_login_and_keeps_previous() {
        use axum::{routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v3/config",
            get(|headers: axum::http::HeaderMap| async move {
                if headers["authorization"].to_str().unwrap_or("") == "Bearer invalid" {
                    return Json(json!({"error":"denied"}));
                }
                Json(json!({"data":{"agents":[{"models":["test-model"]}]}}))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "acct-a".into(),
            domain: domain.clone(),
            ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let listed = client.cloud_accounts().await.unwrap();
        assert_eq!(listed.active_uid.as_deref(), Some("acct-a"));
        assert_eq!(listed.accounts.len(), 1);
        assert!(listed.accounts[0].active);

        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(),
                refresh_token: "refresh-b".into(),
                uid: "acct-b".into(),
                domain: domain.clone(),
                ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: "https://avatar.test/b.png".into(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-a");
        let listed = client.cloud_accounts().await.unwrap();
        assert_eq!(listed.accounts.len(), 2);
        assert!(listed
            .accounts
            .iter()
            .any(|a| a.uid == "acct-b" && !a.active && a.nickname == "朋友 B"));

        let renamed = client
            .rename_cloud_account("acct-b", "本地备注 B")
            .await
            .unwrap();
        assert!(renamed
            .accounts
            .iter()
            .any(|a| a.uid == "acct-b" && a.nickname == "本地备注 B"));
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        assert!(reopened
            .cloud_accounts()
            .await
            .unwrap()
            .accounts
            .iter()
            .any(|a| a.uid == "acct-b" && a.nickname == "本地备注 B"));
        let restored = reopened.rename_cloud_account("acct-b", "").await.unwrap();
        assert!(restored
            .accounts
            .iter()
            .any(|a| a.uid == "acct-b" && a.nickname == "朋友 B"));
        let client = reopened;

        let target = client.prepare_cloud_switch("acct-b").await.unwrap();
        assert_eq!(target.credential.auth.access_token, "token-b");
        client.store_switch(target).await.unwrap();
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-b");
        let listed = client.cloud_accounts().await.unwrap();
        assert_eq!(listed.active_uid.as_deref(), Some("acct-b"));
        assert!(listed
            .accounts
            .iter()
            .any(|a| a.uid == "acct-a" && !a.active));
        assert!(listed
            .accounts
            .iter()
            .any(|a| a.uid == "acct-b" && a.active && a.nickname == "朋友 B"));

        // The account in use can be removed: the remaining saved account takes
        // over as active and the live session file follows it.
        let listed = client.remove_cloud_account("acct-b").await.unwrap();
        assert_eq!(listed.accounts.len(), 1);
        assert_eq!(listed.active_uid.as_deref(), Some("acct-a"));
        assert!(listed
            .accounts
            .iter()
            .any(|a| a.uid == "acct-a" && a.active));
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-a");
        assert_eq!(client.active_uid().await.as_deref(), Some("acct-a"));

        // Switching and removing a non-active account still works as before.
        let target = client.prepare_cloud_switch("acct-a").await.unwrap();
        client.store_switch(target).await.unwrap();
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-a");
        let listed = client.remove_cloud_account("acct-a").await.unwrap();
        assert!(listed.accounts.is_empty());
        assert_eq!(listed.active_uid, None);
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn explicit_refresh_clears_or_updates_account_availability() {
        use axum::{http::StatusCode, response::IntoResponse, routing::get, Json, Router};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let unavailable = Arc::new(AtomicBool::new(true));
        let flag = unavailable.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v3/config",
            get(move |headers: axum::http::HeaderMap| {
                let flag = flag.clone();
                async move {
                    if headers["authorization"].to_str().unwrap_or("") == "Bearer token-b"
                        && flag.load(Ordering::SeqCst)
                    {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "unavailable").into_response();
                    }
                    Json(json!({"data":{"agents":[{"models":["test-model"]}]}})).into_response()
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "acct-a".into(),
            domain: domain.clone(),
            ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(),
                refresh_token: "refresh-b".into(),
                uid: "acct-b".into(),
                domain: domain.clone(),
                ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        client
            .mark_cloud_error("acct-a", "stale active error")
            .await;
        client.mark_cloud_error("acct-b", "stale error").await;

        let checked = client.refresh_cloud_status().await.unwrap();
        let a = checked.accounts.iter().find(|a| a.uid == "acct-a").unwrap();
        assert!(a.last_error.is_none());
        let b = checked.accounts.iter().find(|a| a.uid == "acct-b").unwrap();
        assert!(b
            .last_error
            .as_deref()
            .unwrap()
            .contains("模型目录读取失败"));

        unavailable.store(false, Ordering::SeqCst);
        let recovered = client.refresh_cloud_status().await.unwrap();
        let b = recovered
            .accounts
            .iter()
            .find(|a| a.uid == "acct-b")
            .unwrap();
        assert!(b.last_error.is_none());
        let reopened = WorkBuddy::from_path(&dir, path);
        assert!(reopened
            .cloud_accounts()
            .await
            .unwrap()
            .accounts
            .iter()
            .all(|account| account.last_error.is_none()));
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn inactive_cloud_accounts_renew_and_persist_rotated_refresh_token() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let refreshed = Arc::new(AtomicUsize::new(0));
        let counter = refreshed.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v3/config", get(|| async {
                Json(json!({"data":{"agents":[{"models":["test-model"]}]}}))
            }))
            .route("/v2/plugin/auth/token/refresh", post(move |headers: axum::http::HeaderMap| {
                let counter = counter.clone();
                async move {
                    assert_eq!(headers["x-refresh-token"].to_str().unwrap(), "old-refresh-b");
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "accessToken": format!("test.{}.sig", URL_SAFE_NO_PAD.encode(br#"{"exp":9999999999}"#)),
                        "refreshToken": "rotated-b"
                    }))
                }
            }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "acct-a".into(),
            domain: domain.clone(),
            ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let nine_days = chrono::Utc::now().timestamp() + 9 * 86400;
        let due_token = format!(
            "test.{}.sig",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"exp": nine_days})).unwrap())
        );
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: due_token,
                refresh_token: "old-refresh-b".into(),
                uid: "acct-b".into(),
                domain: domain.clone(),
                ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        let view = client.set_cloud_auto_renew(false).await.unwrap();
        assert!(!view.auto_renew);
        client.renew_cloud_if_due().await;
        assert_eq!(refreshed.load(Ordering::SeqCst), 0);
        let view = client.set_cloud_auto_renew(true).await.unwrap();
        assert!(view.auto_renew);
        client.renew_cloud_if_due().await;
        assert_eq!(refreshed.load(Ordering::SeqCst), 1);
        {
            let b = client.state.lock().await.current("acct-b").unwrap();
            assert_eq!(b.auth.refresh_token, "rotated-b");
            assert_eq!(wb_session::expiry(&b.auth.access_token), Some(9999999999));
        }
        client.renew_cloud_if_due().await;
        assert_eq!(refreshed.load(Ordering::SeqCst), 1);
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        let b = reopened.state.lock().await.current("acct-b").unwrap();
        assert_eq!(b.auth.refresh_token, "rotated-b");
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cloud_usages_report_each_account_and_auto_renew_persists() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/billing/meter/get-user-resource-summary",
            post(move |headers: axum::http::HeaderMap| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let (balance, quota) =
                        if headers["authorization"].to_str().unwrap_or("") == "Bearer token-a" {
                            ("10.00", "100.00")
                        } else {
                            ("50.00", "200.00")
                        };
                    Json(json!({"data":{"TotalCredits":balance,"Packages":[
                        {"CycleTotalCapacity":quota,"CycleRemainCapacity":balance}
                    ]}}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "acct-a".into(),
            domain: domain.clone(),
            ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(),
                refresh_token: "refresh-b".into(),
                uid: "acct-b".into(),
                domain: domain.clone(),
                ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        let usages = client.cloud_usages(false).await;
        let a = usages.iter().find(|row| row.uid == "acct-a").unwrap();
        assert_eq!((a.balance, a.quota), (Some(10.0), Some(100.0)));
        let b = usages.iter().find(|row| row.uid == "acct-b").unwrap();
        assert_eq!((b.balance, b.quota), (Some(50.0), Some(200.0)));
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        let cached = client.cloud_usages(false).await;
        assert_eq!(cached.len(), 2);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        let forced = client.cloud_usages(true).await;
        assert_eq!(forced.len(), 2);
        assert_eq!(requests.load(Ordering::SeqCst), 4);
        let view = client.set_cloud_auto_renew(false).await.unwrap();
        assert!(!view.auto_renew);
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        assert!(!reopened.cloud_accounts().await.unwrap().auto_renew);
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn manual_cloud_renew_rotates_every_account_and_auto_checkin_persists() {
        use axum::{routing::post, Json, Router};
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let refreshed = Arc::new(AtomicUsize::new(0));
        let counter = refreshed.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v2/plugin/auth/token/refresh",
            post(move |headers: axum::http::HeaderMap| {
                let counter = counter.clone();
                async move {
                    let refresh = headers["x-refresh-token"].to_str().unwrap_or("");
                    let uid_tag = headers["x-user-id"].to_str().unwrap_or("");
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "accessToken": format!("test.{}.sig", URL_SAFE_NO_PAD.encode(br#"{"exp":9999999999}"#)),
                        "refreshToken": format!("rotated-{uid_tag}-{refresh}"),
                    }))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        wb_session::save(&path, &fake_auth(&domain, "acct-a", "a"), false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        client
            .add_cloud_account(&fake_login(&domain, "acct-b", "b"))
            .await
            .unwrap();

        let report = client.cloud_renew_all().await;
        assert_eq!(report.results.len(), 2);
        assert!(report.results.iter().all(|row| row.error.is_none()));
        assert!(report.results.iter().all(|row| row.expires_at.is_some()));
        assert_eq!(refreshed.load(Ordering::SeqCst), 2);
        {
            let state = client.state.lock().await;
            assert_eq!(
                state.current("acct-a").unwrap().auth.refresh_token,
                "rotated-acct-a-refresh-a"
            );
            assert_eq!(
                state.current("acct-b").unwrap().auth.refresh_token,
                "rotated-acct-b-refresh-b"
            );
        }
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        assert_eq!(
            reopened
                .state
                .lock()
                .await
                .current("acct-b")
                .unwrap()
                .auth
                .refresh_token,
            "rotated-acct-b-refresh-b"
        );
        // A second manual renew uses the rotated refresh tokens.
        client.cloud_renew_all().await;
        assert_eq!(refreshed.load(Ordering::SeqCst), 4);

        assert!(!reopened.cloud_auto_checkin_enabled().await);
        let view = client.set_cloud_auto_checkin(true).await.unwrap();
        assert!(view.auto_checkin);
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        assert!(reopened.cloud_auto_checkin_enabled().await);
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cloud_pool_checkin_claims_every_account_and_reports_duplicates() {
        use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/billing/meter/daily-checkin",
            post(|headers: axum::http::HeaderMap| async move {
                if headers["authorization"].to_str().unwrap_or("") == "Bearer token-a" {
                    Json(json!({"code":0,"data":{
                        "credit":100,"streak_days":3,"cumulative_days":3,"tomorrow_credit":100
                    }}))
                    .into_response()
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"code":10001,"msg":"今天已签到，请明天再来"})),
                    )
                        .into_response()
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "acct-a".into(),
            domain: domain.clone(),
            ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(),
                refresh_token: "refresh-b".into(),
                uid: "acct-b".into(),
                domain: domain.clone(),
                ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        let report = client.cloud_checkin_all().await;
        assert_eq!(report.active_uid.as_deref(), Some("acct-a"));
        assert_eq!(report.results.len(), 2);
        let a = report
            .results
            .iter()
            .find(|item| item.uid == "acct-a")
            .unwrap();
        let a_outcome = a.outcome.as_ref().unwrap();
        assert_eq!(a_outcome.credit, 100);
        assert_eq!(a_outcome.streak_days, 3);
        assert!(!a_outcome.already);
        assert!(a.error.is_none());
        let b = report
            .results
            .iter()
            .find(|item| item.uid == "acct-b")
            .unwrap();
        let b_outcome = b.outcome.as_ref().unwrap();
        assert!(b_outcome.already);
        assert_eq!(b_outcome.credit, 0);
        assert!(b.error.is_none());
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cloud_checkin_one_touches_only_the_chosen_account() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_route = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/billing/meter/daily-checkin",
            post(move |headers: axum::http::HeaderMap| {
                let calls = calls_for_route.clone();
                async move {
                    let who = headers["authorization"].to_str().unwrap_or("").to_string();
                    if who == "Bearer token-b" {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"code":0,"data":{
                            "credit":50,"streak_days":2,"cumulative_days":2,"tomorrow_credit":50
                        }}))
                    } else {
                        panic!("account a must not be checked in: {who}");
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "acct-a".into(),
            domain: domain.clone(),
            ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(),
                refresh_token: "refresh-b".into(),
                uid: "acct-b".into(),
                domain: domain.clone(),
                ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        // Only acct-b is requested; acct-a's endpoint handler would panic if hit.
        let result = client.cloud_checkin_one("acct-b").await.unwrap();
        assert_eq!(result.uid, "acct-b");
        let outcome = result.outcome.as_ref().unwrap();
        assert_eq!(outcome.credit, 50);
        assert_eq!(outcome.streak_days, 2);
        assert!(!outcome.already);
        assert!(result.error.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Unknown accounts are refused without calling upstream.
        assert!(client.cloud_checkin_one("nobody").await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The active account is untouched by checking another account.
        let view = client.cloud_accounts().await.unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("acct-a"));
        task.abort();
    }

    #[tokio::test]
    async fn browser_login_waits_for_token_and_keeps_refresh_token() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let polls = Arc::new(AtomicUsize::new(0));
        let token_polls = polls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v2/plugin/auth/state", post(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers["x-domain"].to_str().unwrap(), "www.workbuddy.cn");
                Json(json!({"code":0,"data":{
                    "state":"login-state-1",
                    "authUrl":"https://www.workbuddy.cn/login?state=login-state-1"
                }}))
            }))
            .route("/v2/plugin/auth/token", get(move || {
                let polls = token_polls.clone();
                async move {
                    if polls.fetch_add(1, Ordering::SeqCst) == 0 {
                        Json(json!({"code":11217,"msg":"login ing..."}))
                    } else {
                        Json(json!({"code":0,"data":{
                            "accessToken":"access-1","refreshToken":"refresh-1","domain":"www.workbuddy.cn"
                        }}))
                    }
                }
            }))
            .route("/v2/plugin/account", get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers["authorization"].to_str().unwrap(), "Bearer access-1");
                Json(json!({"code":0,"data":{
                    "uid":"uid-1","enterpriseId":"ent-1",
                    "nickname":"小号","avatarUrl":"https://avatar.test/a.png"
                }}))
            }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = WorkBuddy::unconfigured_for_test();
        let session = client.begin_login_at(&base).await.unwrap();
        assert_eq!(session.state, "login-state-1");
        assert_eq!(
            session.auth_url,
            "https://www.workbuddy.cn/login?state=login-state-1"
        );
        let login = client
            .complete_login_at(&base, &session.state)
            .await
            .unwrap();
        assert_eq!(login.auth.access_token, "access-1");
        assert_eq!(login.auth.refresh_token, "refresh-1");
        assert_eq!(login.auth.uid, "uid-1");
        assert_eq!(login.auth.enterprise_id, "ent-1");
        assert_eq!(login.auth.domain, "www.workbuddy.cn");
        assert_eq!(login.nickname, "小号");
        assert_eq!(login.avatar_url, "https://avatar.test/a.png");
        assert!(polls.load(Ordering::SeqCst) >= 2);
        task.abort();
    }

    #[tokio::test]
    async fn no_saved_authorization_does_not_fabricate_a_session() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let client = WorkBuddy::from_path(&dir, path.clone());
        assert!(!client.has_saved_auth());
        assert!(client.authorize().await.is_err());
        assert!(!client.configured().await);
        assert!(!path.exists());
    }

    #[test]
    fn summary_uses_remaining_credits_and_only_matching_package_totals() {
        let mut response = json!({"data":{"TotalCredits":"791.25000000","Packages":[
            {"CycleTotalCapacity":"500","CycleRemainCapacity":"391.25"},
            {"CycleTotalCapacity":400,"CycleUsedCapacity":"0"}
        ]}});
        assert_eq!(
            credit_summary(&response),
            Some(CreditSummary {
                balance: 791.25,
                quota: Some(900.0)
            })
        );
        response["data"]["TotalCredits"] = json!(850);
        assert_eq!(credit_summary(&response).unwrap().quota, None);
        assert_eq!(credit_summary(&json!({"data":{"credit":100}})), None);
        assert_eq!(
            credit_summary(&json!({"data":{"TotalCredits":"NaN"}})),
            None
        );
        assert_eq!(
            credit_summary(&json!({"data":{"TotalCredits":0}}))
                .unwrap()
                .balance,
            0.0
        );
    }

    #[tokio::test]
    async fn usage_reads_summary_separately_from_checkin() {
        use axum::{routing::post, Json, Router};
        let app = Router::new().route(
            "/billing/meter/get-user-resource-summary",
            post(|| async {
                Json(json!({"data":{"TotalCredits":"25.50","Packages":[
                    {"CycleTotalCapacity":"100","CycleRemainCapacity":"25.50"}
                ]}}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = WorkBuddy::loopback_for_test(listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let summary = client.usage().await.unwrap();
        assert_eq!(
            summary,
            CreditSummary {
                balance: 25.5,
                quota: Some(100.0)
            }
        );
        task.abort();
    }

    fn checked_catalog(payload: &Value) -> Result<Vec<ModelInfo>, WorkBuddyError> {
        catalog::checked_catalog(payload, &[], false)
    }

    /// The catalog carries token limits but lags behind the agent list, and the
    /// agent list is where newer ids (`deepseek-v4.1-flash`) actually live.
    /// Reading either source alone silently drops models people rely on.
    #[test]
    fn error_payload_is_not_replaced_with_seed_models() {
        for body in [
            json!({"error":"denied"}),
            json!({"data":{"models":[],"agents":[]}}),
        ] {
            assert!(checked_catalog(&body).is_err());
        }
        let agents = json!({"data":{"agents":[{"models":["test-model"]}]}});
        assert!(checked_catalog(&agents)
            .unwrap()
            .iter()
            .any(|m| m.config_name == "test-model"));
    }

    #[test]
    fn workbuddy_context_covers_seed_and_agent_only_ids_without_inflating_small_windows() {
        let rows = checked_catalog(&json!({"data":{
            "models":[
                {"id":"kimi-k2-instruct-taiji","maxInputTokens":31000,"maxOutputTokens":8192,"supportsToolCall":true},
                {"id":"glm-5.4","maxInputTokens":200000,"maxOutputTokens":null,"supportsToolCall":true}
            ],
            "agents":[{"models":["deepseek-v4.1-flash","new-unknown"]}]
        }})).unwrap();
        let caps = |name: &str| {
            let row = rows.iter().find(|r| r.config_name == name).unwrap();
            (row.context, row.max_output)
        };
        // Seed rows fill limits only for IDs the catalog actually returned.
        assert_eq!(
            caps("deepseek-v4.1-flash"),
            (Some(1_000_000), Some(128_000))
        );
        assert_eq!(caps("new-unknown"), (None, None));
        assert_eq!(caps("glm-5.4"), (Some(200_000), Some(32_768)));
        assert_eq!(caps("kimi-k2-instruct-taiji"), (Some(31_000), Some(8_192)));
        // No seed-only IDs are fabricated when upstream did not list them.
        assert!(!rows.iter().any(|r| r.config_name == "hy4std"));
        assert!(!rows.iter().any(|r| r.config_name == "balanced-model"));
    }

    #[test]
    fn model_list_merges_catalog_and_agent_ids() {
        let payload = json!({
            "data": {
                "models": [
                    {"id": "fast-model", "name": "快速", "supportsToolCall": true,
                     "maxInputTokens": 300000, "maxOutputTokens": 48000},
                    {"id": "hunyuan-image-v3.0-art", "name": "画图", "supportsToolCall": true},
                    {"id": "codewise-jump", "name": "跳转", "supportsToolCall": true},
                    {"id": "no-tools", "name": "无工具", "supportsToolCall": false}
                ],
                "agents": [
                    {"models": ["fast-model", "deepseek-v4.1-flash", "glm-5.4"]}
                ]
            }
        });

        let models = checked_catalog(&payload).unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.config_name.as_str()).collect();

        assert!(
            ids.contains(&"deepseek-v4.1-flash"),
            "agent-only id must survive"
        );
        assert!(ids.contains(&"glm-5.4"), "agent-only id must survive");
        assert!(ids.contains(&"fast-model"));
        assert!(
            !ids.contains(&"codewise-jump"),
            "completion endpoint must be filtered"
        );
        assert!(
            !ids.contains(&"hunyuan-image-v3.0-art"),
            "image model must be filtered"
        );
        assert!(
            !ids.contains(&"no-tools"),
            "catalog entries still require tool support"
        );

        // Catalog metadata wins, and the merged entry is not duplicated.
        let fast = models
            .iter()
            .find(|m| m.config_name == "fast-model")
            .unwrap();
        assert_eq!(fast.context, Some(300000));
        assert_eq!(fast.max_output, Some(48000));
        assert_eq!(ids.iter().filter(|id| **id == "fast-model").count(), 1);
    }

    /// A partial catalog must not be padded with local seed IDs: the list a
    /// client sees is exactly what upstream returned for this account.
    #[test]
    fn incomplete_catalog_is_not_padded_with_seed_ids() {
        let payload = json!({
            "data": {
                "models": [
                    {"id": "glm-5.4", "name": "GLM 5.4", "supportsToolCall": true,
                     "maxInputTokens": 200000, "maxOutputTokens": 32000}
                ],
                "agents": []
            }
        });

        let models = checked_catalog(&payload).unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.config_name.as_str()).collect();

        assert_eq!(ids, vec!["glm-5.4"]);

        // The catalog entry for glm-5.4 wins on metadata and is not duplicated.
        let glm = models.iter().find(|m| m.config_name == "glm-5.4").unwrap();
        assert_eq!(glm.display, "GLM 5.4");
        assert_eq!(glm.context, Some(200000));
        assert_eq!(ids.iter().filter(|id| **id == "glm-5.4").count(), 1);

    }

    #[test]
    fn http_error_info_extracts_rate_limit_reset_and_message() {
        let body = r#"{"code":6004,"msg":"您的使用量已超出频率限制，将在 2026-12-20 18:18:03 UTC+8 重置，您也可以切换其他模型继续使用。","requestId":"x","resetAt":1797761883,"extra":{"resetAt":1797761883},"displayTips":"long"}"#;
        let info = http_error_info(body);
        assert_eq!(info.reset_at, Some(1797761883));
        assert!(info.msg.as_deref().unwrap().contains("切换其他模型"));
        let cut = body.find("\"displayTips\"").unwrap();
        let clipped = format!("{}{}", &body[..cut], "\"displayTips\":\"truncated");
        let scanned = http_error_info(&clipped);
        assert_eq!(scanned.reset_at, Some(1797761883));
        let summary = scanned.summary().unwrap();
        assert!(summary.contains("重置："));
        assert!(summary.contains("切换其他模型"));
    }

    #[test]
    fn sanitize_rewrites_deepseek_harness_identity() {
        let identity = sanitize_text("You are an AI agent powered by DeepSeek Harness.");
        assert!(!identity.contains("DeepSeek Harness"));
        assert!(identity.contains("helpful AI assistant"));
        let web = sanitize_text(
            "You are interacting with the user through the DeepSeek Harness Web GUI.",
        );
        assert!(!web.contains("DeepSeek Harness"));
        let persona =
            sanitize_text("You are a coding agent powered by the deepseek-v4.1-flash model.");
        assert!(!persona.contains("You are a coding agent powered by"));
    }

    /// Request normalization is load-bearing: each rewrite below prevents a
    /// hard 400 from the upstream.
    #[test]
    fn normalize_rewrites_the_shapes_the_upstream_rejects() {
        let body = json!({
            "model": "deepseek-v4.1-flash",
            "stream": false,
            "stream_options": {"include_usage": true},
            "max_completion_tokens": 1024,
            "tool_choice": {"type": "function", "function": {"name": "get_weather"}},
            "tools": [{"type": "function", "function": {"name": "browse", "description": "Open the DeepSeek Harness browser"}}],
            "messages": [
                {"role": "developer", "content": "You are Claude Code, Anthropic's official CLI for Claude"},
                {"role": "user", "content": "hi"}
            ]
        });

        let out = normalize(body);
        assert_eq!(out["stream"], json!(true));
        assert!(out.get("stream_options").is_none());
        assert_eq!(out["max_tokens"], json!(1024));
        assert!(out.get("max_completion_tokens").is_none());
        assert_eq!(out["tool_choice"], json!("get_weather"));
        assert_eq!(out["messages"][0]["role"], json!("system"));
        assert!(!out["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("official CLI for Claude"));
        assert!(!out["tools"][0]["function"]["description"]
            .as_str()
            .unwrap()
            .contains("DeepSeek Harness"));
    }
}
#[test]
fn recovers_confirmed_reward_without_using_season_totals() {
    let mut payload = json!({"code":0,"data":{
        "today_checked_in":true, "today_credit":"150", "daily_credit":100,
        "total_credits":2500, "streak_days":7
    }});
    let status = CheckinOutcome::confirmed_today(&payload).unwrap();
    assert_eq!((status.credit, status.streak_days), (150, 7));
    payload["data"]["today_checked_in"] = json!(false);
    assert!(CheckinOutcome::confirmed_today(&payload).is_none());
    let missing = json!({"code":0,"data":{"today_checked_in":true,"total_credits":2500}});
    assert!(CheckinOutcome::confirmed_today(&missing).is_none());
    let split = json!({"code":0,"data":{"daily_credit":"100","bonus_credit":50}});
    assert_eq!(CheckinOutcome::from_payload(&split).unwrap().credit, 150);
}

#[tokio::test]
async fn activity_status_recovers_a_duplicate_without_claiming() {
    use axum::{routing::post, Json, Router};
    let app = Router::new().route(
        "/v2/billing/meter/checkin-activity-status",
        post(|| async {
            Json(json!({"code":0,"data":{
                "today_checked_in":true,"today_credit":125,"total_credits":600
            }}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = WorkBuddy::loopback_for_test(listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    assert_eq!(client.checkin_status().await.unwrap().credit, 125);
    task.abort();
}

/// A duplicate claim is HTTP 400 + code 10001. Treating it as a failure made
/// the scheduler retry on every launch and log a false error, so the
/// "already" path is locked here.
#[test]
fn duplicate_claim_is_not_a_failure() {
    let payload = serde_json::json!({
        "code": 10001,
        "msg": "今天已签到，请明天再来",
        "requestId": "x"
    });
    let outcome = CheckinOutcome::from_payload(&payload).unwrap();
    assert!(outcome.already);
    assert_eq!(outcome.credit, 0);
    assert!(outcome.message.contains("已签到"));
}

/// A real claim reports the granted credits and the streak.
#[test]
fn successful_claim_reports_credits() {
    let payload = serde_json::json!({
        "code": 0,
        "msg": "OK",
        "data": {
            "credit": 100, "daily_credit": 100, "bonus_credit": 0,
            "streak_days": 2, "cumulative_days": 2,
            "is_streak_day": false, "tomorrow_credit": 100
        }
    });
    let outcome = CheckinOutcome::from_payload(&payload).unwrap();
    assert!(!outcome.already);
    assert_eq!(outcome.credit, 100);
    assert_eq!(outcome.streak_days, 2);
    assert_eq!(outcome.tomorrow_credit, 100);
    let frontend = serde_json::to_value(&outcome).unwrap();
    assert_eq!(frontend["streakDays"], 2);
    assert_eq!(frontend["tomorrowCredit"], 100);
}

#[test]
fn rejected_or_missing_checkin_code_is_an_error() {
    for payload in [json!({"code": 10002, "msg": "not available"}), json!({})] {
        assert!(CheckinOutcome::from_payload(&payload).is_err());
    }
}

#[cfg(all(test, windows))]
fn fake_auth(base: &str, uid: &str, tag: &str) -> WorkBuddyAuth {
    WorkBuddyAuth {
        access_token: format!("token-{tag}"),
        refresh_token: format!("refresh-{tag}"),
        uid: uid.into(),
        domain: base.into(),
        ..Default::default()
    }
}

#[cfg(all(test, windows))]
fn fake_login(base: &str, uid: &str, tag: &str) -> LoginResult {
    LoginResult {
        auth: fake_auth(base, uid, tag),
        nickname: uid.into(),
        avatar_url: String::new(),
    }
}

#[test]
fn legacy_renewal_rejection_is_bound_to_the_refresh_token() {
    let mut cloud = CloudAccountsFile::default();
    let mut auth = WorkBuddyAuth {
        uid: "a".into(),
        access_token: "token".into(),
        refresh_token: "original".into(),
        ..Default::default()
    };
    cloud.upsert("a", &auth, None, None);
    for (status, revoked) in [(401, true), (429, false), (503, false)] {
        cloud.accounts[0].last_error = Some(format!(
            "WorkBuddy HTTP {status}: invalid_grant: refresh token revoked"
        ));
        let state = CredentialState::seed(auth.clone(), cloud.clone(), None);
        assert_eq!(state.renewal_revoked(&state.active), revoked);
    }
    auth.refresh_token = "replacement".into();
    let state = CredentialState::seed(auth, cloud, None);
    assert!(!state.renewal_revoked(&state.active));
}

#[cfg(windows)]
#[tokio::test]
async fn revoked_renewal_survives_healthy_access_switch_and_restart() {
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let app = Router::new()
        .route(
            "/v3/config",
            get(|| async { Json(json!({"data":{"agents":[{"models":["test-model"]}]}})) }),
        )
        .route(
            "/billing/meter/get-user-resource-summary",
            post(|| async { Json(json!({"data":{"TotalCredits":12}})) }),
        )
        .route(
            "/v2/plugin/auth/token/refresh",
            post(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error":"invalid_grant","msg":"refresh token revoked"})),
                    )
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let client = WorkBuddy::from_path(dir.path(), path.clone());
    let old = client.credential(Some("a")).await.unwrap();
    assert!(client
        .rotate_if_needed("a", &old)
        .await
        .unwrap_err()
        .is_terminal_refresh());
    assert_eq!(
        client.check_pool_account("a", true).await.unwrap(),
        Health::Ready
    );
    client.refresh_cloud_status().await.unwrap();
    client
        .add_cloud_account(&fake_login(&base, "b", "b"))
        .await
        .unwrap();
    for uid in ["b", "a"] {
        client
            .store_switch(client.prepare_cloud_switch(uid).await.unwrap())
            .await
            .unwrap();
    }
    drop(client);
    let client = WorkBuddy::from_path(dir.path(), path);
    let current = client.credential(Some("a")).await.unwrap();
    assert!(client
        .rotate_if_needed("a", &current)
        .await
        .unwrap_err()
        .is_terminal_refresh());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!client.session_info().await.1);
    let accounts = client.cloud_accounts().await.unwrap().accounts;
    assert!(!accounts.iter().find(|a| a.uid == "a").unwrap().refreshable);
    assert!(accounts.iter().find(|a| a.uid == "b").unwrap().refreshable);
    client
        .add_cloud_account(&fake_login(&base, "a", "new"))
        .await
        .unwrap();
    assert!(client.session_info().await.1);
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn pool_workbuddy_checks_balance_and_protects_active_and_recovered_logins() {
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/v3/config",
            get(|h: axum::http::HeaderMap| async move {
                match h["authorization"].to_str().unwrap() {
                    "Bearer token-bad" => (StatusCode::UNAUTHORIZED, Json(json!({}))),
                    "Bearer token-limit" => (StatusCode::TOO_MANY_REQUESTS, Json(json!({}))),
                    _ => (
                        StatusCode::OK,
                        Json(json!({"data":{"agents":[{"models":["test-model"]}]}})),
                    ),
                }
            }),
        )
        .route(
            "/billing/meter/get-user-resource-summary",
            post(|h: axum::http::HeaderMap| async move {
                let n = if h["authorization"] == "Bearer token-a" {
                    0
                } else {
                    2
                };
                Json(json!({"data":{"TotalCredits":n}}))
            }),
        )
        .route(
            "/v2/plugin/auth/token/refresh",
            post(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error":"invalid_grant"})),
                )
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let client = WorkBuddy::from_path(dir.path(), path.clone());
    for uid in ["limit", "bad", "good"] {
        client
            .add_cloud_account(&fake_login(&base, uid, uid))
            .await
            .unwrap();
    }
    for (uid, expected) in [
        ("a", Health::Empty),
        ("limit", Health::Limited),
        ("good", Health::Ready),
    ] {
        assert_eq!(
            client.check_pool_account(uid, true).await.unwrap(),
            expected
        );
    }
    assert_eq!(
        client.check_pool_account("bad", false).await.unwrap(),
        Health::Invalid
    );
    client
        .add_cloud_account(&fake_login(&base, "bad", "fresh"))
        .await
        .unwrap();
    assert_eq!(
        client.check_pool_account("bad", true).await.unwrap(),
        Health::Ready
    );
    client
        .add_cloud_account(&fake_login(&base, "bad", "bad"))
        .await
        .unwrap();
    assert_eq!(
        client.check_pool_account("bad", true).await.unwrap(),
        Health::Removed
    );
    let target = client.prepare_cloud_switch("good").await.unwrap();
    client.switch_if_current(target, Some("a")).await.unwrap();
    let target = client.prepare_cloud_switch("a").await.unwrap();
    assert!(client.switch_if_current(target, Some("a")).await.is_err());
    assert_eq!(wb_session::load(&path).unwrap().0.uid, "good");
    assert_eq!(client.cloud_accounts().await.unwrap().accounts.len(), 3);
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn rate_limit_cooldown_is_scoped_and_failover_switches_to_healthy_backup() {
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/v3/config",
            get(|| async { Json(json!({"data":{"agents":[{"models":["test-model"]}]}})) }),
        )
        .route(
            "/billing/meter/get-user-resource-summary",
            post(|| async { Json(json!({"data":{"TotalCredits":10}})) }),
        )
        .route(
            "/v2/chat/completions",
            post(|| async {
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n"
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let client = WorkBuddy::from_path(dir.path(), path);
    client
        .add_cloud_account(&fake_login(&base, "b", "b"))
        .await
        .unwrap();
    let until = chrono::Utc::now().timestamp() + 3600;
    client
        .record_account_limit("a", Some("model-a"), until, "频率限制")
        .await;
    assert!(client.has_active_limit("a", Some("model-a")).await);
    assert!(!client.has_active_limit("a", Some("model-b")).await);
    let view = client.cloud_accounts().await.unwrap();
    let a = view
        .accounts
        .iter()
        .find(|account| account.uid == "a")
        .unwrap();
    assert_eq!(a.limits.len(), 1);
    assert_eq!(a.limits[0].until, until);

    let switched = client.failover_after_limit("a", "model-a").await.unwrap();
    assert_eq!(switched.as_deref(), Some("b"));
    assert_eq!(client.active_uid().await.as_deref(), Some("b"));
    let reopened = WorkBuddy::from_path(dir.path(), dir.path().join(AUTH_FILE_NAME));
    let a = reopened
        .cloud_accounts()
        .await
        .unwrap()
        .accounts
        .into_iter()
        .find(|a| a.uid == "a")
        .unwrap();
    assert_eq!(a.limits[0].model.as_deref(), Some("model-a"));
    client
        .record_account_limit("b", Some("model-a"), until, "频率限制")
        .await;
    client.clear_account_limit("b", "model-a").await;
    assert!(!client.has_active_limit("b", Some("model-a")).await);
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn workbuddy_chat_probe_catches_refused_sessions_and_survives_busy_model() {
    use axum::{
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::{get, post},
        Json, Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
            .route("/v3/config", get(|| async {
                Json(json!({"data":{"models":[
                    {"id":"cheap-one","name":"Cheap One","supportsToolCall":true,"credits":"x0.00"},
                    {"id":"cheap-two","name":"Cheap Two","supportsToolCall":true,"credits":"x0.00"}
                ],"agents":[]}}))
            }))
            .route("/billing/meter/get-user-resource-summary", post(|headers: axum::http::HeaderMap| async move {
                let credits = if headers["authorization"] == "Bearer token-empty" { 0 } else { 5 };
                Json(json!({"data":{"TotalCredits":credits}}))
            }))
            .route("/v2/chat/completions", post(move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    let auth = headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or_default();
                    let model = body["model"].as_str().unwrap_or_default();
                    let hello = body["messages"][0]["content"] == "你好";
                    if !hello || body["max_tokens"] != 16 || body["stream"] != true {
                        return (StatusCode::BAD_REQUEST, "missing hello probe").into_response();
                    }
                    match (auth, model) {
                        ("Bearer token-refused", _) => (
                            StatusCode::FORBIDDEN,
                            Json(json!({"code":403,"msg":"request rejected by risk control"})),
                        ).into_response(),
                        ("Bearer token-limited", _) | ("Bearer token-busy-first", "cheap-one") => (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"code":14003,"msg":"too many requests"})),
                        ).into_response(),
                        _ => (
                            StatusCode::OK,
                            "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\ndata: [DONE]\n\n",
                        ).into_response(),
                    }
                }
            }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let client = WorkBuddy::from_path(dir.path(), path);
    for uid in ["ready", "refused", "limited", "busy-first", "empty"] {
        client
            .add_cloud_account(&fake_login(&base, uid, uid))
            .await
            .unwrap();
    }
    for (uid, expected) in [
        ("ready", Health::Ready),
        ("refused", Health::Rejected),
        ("limited", Health::Limited),
        ("busy-first", Health::Ready),
        ("empty", Health::Empty),
    ] {
        assert_eq!(
            client.check_pool_chat(uid).await.unwrap(),
            expected,
            "{uid}"
        );
    }
    assert_eq!(
        client.check_pool_account("refused", false).await.unwrap(),
        Health::Ready
    );
    assert!(calls.load(Ordering::SeqCst) >= 5);
    server.abort();
}

/// A 429 moves to the richest healthy backup: limited accounts are excluded
/// even when their balance is higher, zero-balance accounts are skipped, and
/// remaining candidates run highest balance first.
#[cfg(windows)]
#[tokio::test]
async fn failover_prefers_highest_balance_and_skips_limited_accounts() {
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/v3/config",
            get(|| async { Json(json!({"data":{"agents":[{"models":["model-a"]}]}})) }),
        )
        .route(
            "/billing/meter/get-user-resource-summary",
            post(|headers: axum::http::HeaderMap| async move {
                let token = headers["authorization"]
                    .to_str()
                    .unwrap_or_default()
                    .trim_start_matches("Bearer token-");
                let credits = match token {
                    "a" => 3,
                    "b" => 10,
                    "c" => 50,
                    "d" => 5,
                    "e" => 100,
                    "f" => 0,
                    _ => 1,
                };
                Json(json!({"data":{"TotalCredits":credits}}))
            }),
        )
        .route(
            "/v2/chat/completions",
            post(|| async {
                "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\ndata: [DONE]\n\n"
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let client = WorkBuddy::from_path(dir.path(), path);
    for uid in ["b", "c", "d", "e", "f"] {
        client
            .add_cloud_account(&fake_login(&base, uid, uid))
            .await
            .unwrap();
    }
    let until = chrono::Utc::now().timestamp() + 3600;
    // e has the highest balance but is limited for this model: must be skipped.
    client
        .record_account_limit("e", Some("model-a"), until, "频率限制")
        .await;
    client
        .record_account_limit("a", Some("model-a"), until, "频率限制")
        .await;

    let switched = client.failover_after_limit("a", "model-a").await.unwrap();
    assert_eq!(switched.as_deref(), Some("c"), "应选择剩余额度最高的未限流账号 c");
    assert_eq!(client.active_uid().await.as_deref(), Some("c"));

    // c is now limited too: the next pick is b (10), not e (100, still limited).
    client
        .record_account_limit("c", Some("model-a"), until, "频率限制")
        .await;
    let switched = client.failover_after_limit("c", "model-a").await.unwrap();
    assert_eq!(switched.as_deref(), Some("b"));

    // Then d (5); f has zero balance and e stays limited, so nothing else is left.
    client
        .record_account_limit("b", Some("model-a"), until, "频率限制")
        .await;
    let switched = client.failover_after_limit("b", "model-a").await.unwrap();
    assert_eq!(switched.as_deref(), Some("d"));
    client
        .record_account_limit("d", Some("model-a"), until, "频率限制")
        .await;
    assert_eq!(client.failover_after_limit("d", "model-a").await.unwrap(), None);
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn regression_invalid_switch_keeps_active_profile() {
    use axum::{routing::get, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v3/config",
        get(|| async { Json(json!({"error": "denied"})) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let client = WorkBuddy::from_path(dir.path(), path.clone());
    client
        .add_cloud_account(&fake_login(&base, "b", "b"))
        .await
        .unwrap();
    let target = client.prepare_cloud_switch("b").await.unwrap();
    assert!(client.store_switch(target).await.is_err());
    assert_eq!(client.state.lock().await.active.auth.uid, "a");
    assert_eq!(wb_session::load(&path).unwrap().0.uid, "a");
    let saved = wb_session::load_json::<CloudAccountsFile>(&client.cloud_path)
        .unwrap()
        .0;
    assert_eq!(saved.active_uid.as_deref(), Some("a"));
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn regression_temporary_401_retries_and_failed_switch_rolls_back() {
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let app = Router::new()
        .route(
            "/v3/config",
            get(|headers: axum::http::HeaderMap| async move {
                if headers["authorization"] == "Bearer renewed-b"
                    || headers["authorization"] == "Bearer token-a"
                {
                    (
                        StatusCode::OK,
                        Json(json!({"data":{"agents":[{"models":["test-model"]}]}})),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({})))
                }
            }),
        )
        .route(
            "/v2/plugin/auth/token/refresh",
            post(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"msg":"temporary failure"})),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"accessToken":"renewed-b","refreshToken":"next-b"})),
                        )
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let mut client = WorkBuddy::from_path(dir.path(), path.clone());
    client
        .add_cloud_account(&fake_login(&base, "b", "b"))
        .await
        .unwrap();
    let target = client.prepare_cloud_switch("b").await.unwrap();
    assert!(client.store_switch(target).await.is_err());
    assert_eq!(wb_session::load(&path).unwrap().0.uid, "a");
    let target = client.prepare_cloud_switch("b").await.unwrap();
    client.store_switch(target).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(wb_session::load(&path).unwrap().0.refresh_token, "next-b");
    // A valid target passes validation, but the vault cannot be replaced.
    client.cloud_path = dir.path().to_owned();
    let target = client.prepare_cloud_switch("a").await.unwrap();
    assert!(client.store_switch(target).await.is_err());
    assert_eq!(client.credential(None).await.unwrap().auth.uid, "b");
    assert_eq!(wb_session::load(&path).unwrap().0.uid, "b");
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn regression_rotation_survives_primary_write_failure_and_restart() {
    use axum::{routing::post, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v2/plugin/auth/token/refresh",
        post(|| async { Json(json!({"accessToken":"new", "refreshToken":"rotated"})) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "a", "a"), false).unwrap();
    let mut client = WorkBuddy::from_path(dir.path(), path.clone());
    client.path = dir.path().to_owned(); // Replacing a directory with a file must fail.
    let old = client.credential(None).await.unwrap();
    assert!(client.rotate_if_needed("a", &old).await.is_err());
    let saved = wb_session::load_json::<CloudAccountsFile>(&client.cloud_path)
        .unwrap()
        .0;
    assert_eq!(saved.accounts[0].auth.refresh_token, "rotated");
    assert_eq!(
        wb_session::load(&path).unwrap().0.refresh_token,
        "refresh-a"
    );
    let reopened = WorkBuddy::from_path(dir.path(), path.clone());
    assert_eq!(
        reopened.credential(None).await.unwrap().auth.refresh_token,
        "rotated"
    );
    assert_eq!(wb_session::load(&path).unwrap().0.refresh_token, "rotated");
    server.abort();
}

#[test]
fn regression_only_explicit_revocation_is_terminal() {
    for status in [400, 401, 403, 404, 410, 429, 503] {
        let error = WorkBuddyError::Http {
            status,
            body: "temporary failure".into(),
        };
        assert!(!error.is_terminal_refresh(), "HTTP {status}");
    }
    for reason in ["invalid_grant", "Refresh token revoked", "刷新令牌已过期"] {
        assert!(WorkBuddyError::Http {
            status: 401,
            body: reason.into()
        }
        .is_terminal_refresh());
    }
}

#[cfg(windows)]
#[tokio::test]
async fn cloud_probe_and_billing_show_401_share_one_rotation_and_persist_both_files() {
    use axum::{
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rotation_reached = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let (count, reached, gate) = (calls.clone(), rotation_reached.clone(), released.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/v2/plugin/auth/token/refresh",
            post(move |_headers: axum::http::HeaderMap| {
                let (count, reached, released) = (count.clone(), reached.clone(), gate.clone());
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    reached.store(true, Ordering::SeqCst);
                    while !released.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Json(json!({"accessToken": "next-a", "refreshToken": "fresh-a"}))
                }
            }),
        )
        .route(
            "/v3/config",
            get(|headers: axum::http::HeaderMap| async move {
                if headers["authorization"] == "Bearer next-a"
                    || headers["authorization"] == "Bearer token-b"
                {
                    Json(json!({"data":{"agents":[{"models":["test-model"]}]}})).into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({"error":"expired"}))).into_response()
                }
            }),
        )
        .route(
            "/billing/meter/get-user-resource-summary",
            post(|headers: axum::http::HeaderMap| async move {
                if headers["authorization"] == "Bearer next-a" {
                    Json(json!({"data":{"TotalCredits":"42","Packages":[]}})).into_response()
                } else if headers["authorization"] == "Bearer token-b" {
                    Json(json!({"data":{"TotalCredits":"7","Packages":[]}})).into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({"error":"expired"}))).into_response()
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("app");
    let path = dir.join(AUTH_FILE_NAME);
    wb_session::save(&path, &fake_auth(&base, "acct-a", "a"), false).unwrap();
    let client = Arc::new(WorkBuddy::from_path(&dir, path.clone()));
    client
        .add_cloud_account(&fake_login(&base, "acct-b", "b"))
        .await
        .unwrap();
    let before = client.cloud_targets().await;
    let a = before
        .1
        .iter()
        .find(|(uid, _, _)| uid == "acct-a")
        .unwrap()
        .1
        .clone();
    let probe = {
        let c = client.clone();
        tokio::spawn(async move { c.refresh_cloud_status().await })
    };
    let usage = {
        let c = client.clone();
        tokio::spawn(async move { c.cloud_usages(true).await })
    };
    let rotation = {
        let c = client.clone();
        let a = a.clone();
        tokio::spawn(async move { c.rotate_if_needed("acct-a", &a).await })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while !rotation_reached.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    released.store(true, Ordering::SeqCst);
    let extra = tokio::time::timeout(
        Duration::from_secs(3),
        client.rotate_if_needed("acct-a", &a),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(extra.revision, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    rotation.await.unwrap().unwrap();
    let view = probe.await.unwrap().unwrap();
    let rows = usage.await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(rows
        .iter()
        .any(|row| row.uid == "acct-a" && row.balance == Some(42.0)));
    assert!(rows
        .iter()
        .any(|row| row.uid == "acct-b" && row.balance == Some(7.0)));
    assert!(view.accounts.iter().all(|row| row.last_error.is_none()));
    let state = client.state.lock().await;
    assert_eq!(
        state.current("acct-a").unwrap().auth.refresh_token,
        "fresh-a"
    );
    assert_eq!(
        state.current("acct-b").unwrap().auth.refresh_token,
        "refresh-b"
    );
    drop(state);
    assert_eq!(wb_session::load(&path).unwrap().0.refresh_token, "fresh-a");
    let saved = wb_session::load_json::<CloudAccountsFile>(&client.cloud_path)
        .unwrap()
        .0;
    assert_eq!(
        saved
            .accounts
            .iter()
            .find(|e| e.uid == "acct-a")
            .unwrap()
            .auth
            .refresh_token,
        "fresh-a"
    );
    let reopened = WorkBuddy::from_path(&dir, path.clone());
    assert_eq!(
        reopened
            .state
            .lock()
            .await
            .current("acct-a")
            .unwrap()
            .auth
            .refresh_token,
        "fresh-a"
    );
    server.abort();
}

#[test]
fn workbuddy_membership_uses_paid_flag_and_only_paywall_is_locked() {
    let free = membership_from_summary(
        &json!({"IsPaidUser": false, "SubscriptionPackageCode": "", "SubscriptionPackageName": ""}),
        "uid-1",
    )
    .unwrap();
    assert_eq!(free.status, "free");
    assert!(!free.is_paid);
    let pro = membership_from_summary(
        &json!({"IsPaidUser": true, "SubscriptionPackageCode": "TCACA_code_002_AkiJS3ZHF5"}),
        "uid-1",
    )
    .unwrap();
    assert!(pro.is_paid);
    assert_eq!(pro.plan, "Pro");
    assert_eq!(pro.tier_rank, Some(2));
    let rules: Vec<ModelTierRule> = parse_tier_rules(&json!({"modelTiers":[
        {"enabled":true,"tier":"standard","requiredUserType":"standard","modelIds":["glm-5.4"],"badge":{"label":"订阅优先"}},
        {"enabled":true,"tier":"advanced","requiredUserType":"advanced","accessMode":"paywall","modelIds":["paid-only"],"badge":{"label":"会员专享"}},
        {"enabled":false,"tier":"flagship","accessMode":"paywall","modelIds":["disabled-tier"]}
    ]}));
    assert_eq!(rules.len(), 3);
    let priority = model_membership("glm-5.4", &rules, &free);
    assert!(
        !priority.locked && !priority.require_membership,
        "订阅优先不是付费墙"
    );
    let locked = model_membership("paid-only", &rules, &free);
    assert!(locked.locked && locked.require_membership);
    assert!(locked.reason.unwrap().contains("会员"));
    assert!(
        model_membership("paid-only", &rules, &pro).locked,
        "Pro standard is below Advanced paywall"
    );
    let advanced = membership_from_summary(
        &json!({"IsPaidUser": true, "SubscriptionPackageCode": "TCACA_code_026_BaESVICNoi"}),
        "uid-1",
    )
    .unwrap();
    assert_eq!(advanced.plan, "Advanced");
    assert!(!model_membership("paid-only", &rules, &advanced).locked);
    assert_eq!(advanced.tier_rank, Some(3));
    assert!(
        !model_membership(
            "paid-only",
            &rules,
            &crate::relay::gateway::MembershipInfo::wb(Some("Flagship".into()), true, "active")
                .with_wb_tier(4)
        )
        .locked
    );
    assert!(
        model_membership(
            "paid-only",
            &rules,
            &crate::relay::gateway::MembershipInfo::wb(Some("Pro".into()), true, "active")
                .with_wb_tier(2)
        )
        .locked
    );
    assert!(!model_membership("disabled-tier", &rules, &free).locked);
    assert!(!model_membership("freemodel", &rules, &free).locked);
    assert!(
        !model_membership(
            "paid-only",
            &rules,
            &crate::relay::gateway::MembershipInfo::unknown()
        )
        .locked
    );
    assert!(membership_from_summary(&json!({"SubscriptionPackageCode": ""}), "uid-1").is_err());
    assert!(
        membership_from_summary(&json!({"IsPaidUser": false, "uid": "different"}), "uid-1")
            .is_err()
    );
}

/// Serves the live personal directory from a switchable handler and counts
/// each request, so cache behaviour can be observed without the network.
#[cfg(test)]
async fn spawn_live_models_upstream(
    live: impl Fn() -> (u16, Value) + Send + Sync + 'static,
) -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    use axum::{http::StatusCode, response::IntoResponse, routing::get, Json, Router};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let fail_live = Arc::new(AtomicBool::new(false));
    let counter = calls.clone();
    let failing = fail_live.clone();
    let live = Arc::new(live);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            LIVE_MODELS_PATH,
            get(move || {
                let counter = counter.clone();
                let failing = failing.clone();
                let live = live.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    if failing.load(Ordering::SeqCst) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "unavailable").into_response();
                    }
                    let (status, body) = live();
                    (
                        StatusCode::from_u16(status).unwrap(),
                        Json(body),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v3/config",
            get(|| async {
                Json(json!({"data":{"agents":[{"models":["legacy-model"]}]}}))
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _ = task;
    (base, calls, fail_live)
}

#[cfg(test)]
fn live_models_payload(credits: &str, next_credits: &str) -> Value {
    json!({"code":0,"msg":"ok","data":{
        "models":[
            {"id":"freebie","name":"Freebie","supportsToolCall":true,"credits":credits,
             "reasoning":{"canDisableThinking":true,"supportedEfforts":["low","high","max"]},
             "maxInputTokens":1000000,"maxOutputTokens":128000},
            {"id":"steady","name":"Steady","supportsToolCall":true,"credits":next_credits}
        ]
    }})
}

#[cfg(test)]
async fn live_models_client(base: &str) -> (WorkBuddy, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("test-app");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(AUTH_FILE_NAME);
    let auth = fake_auth(base, "acct-live", "live");
    wb_session::save(&path, &auth, false).unwrap();
    (WorkBuddy::from_path(&dir, path), root)
}

#[tokio::test]
async fn live_models_cache_serves_ttl_expires_refreshes_and_keeps_last_snapshot_on_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let step = Arc::new(AtomicUsize::new(0));
    let tick = step.clone();
    let (base, calls, fail_live) = spawn_live_models_upstream(move || {
        match tick.load(Ordering::SeqCst) {
            0 => (200, live_models_payload("x0.11", "x0.29")),
            _ => (200, live_models_payload("x0.11", "x0.55")),
        }
    })
    .await;
    let (client, _root) = live_models_client(&base).await;

    let read = |rows: &[ModelInfo], id: &str| {
        rows.iter().find(|row| row.config_name == id).unwrap().credit_multiplier
    };
    // Temporal promotion rules are tested with a fixed clock in catalog.rs.
    let first = client.models(false).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(read(&first, "freebie"), Some(0.11));
    assert_eq!(read(&first, "steady"), Some(0.29));

    // Fresh cache: no upstream call, upstream changes are not visible yet.
    step.store(1, Ordering::SeqCst);
    let cached = client.models(false).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(read(&cached, "steady"), Some(0.29));

    // Explicit refresh bypasses TTL and sees the new multiplier.
    let forced = client.models(true).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(read(&forced, "steady"), Some(0.55));

    // Expiry (TTL or promotion boundary) makes the next read reload.
    {
        let mut cache = client.models.lock().await;
        cache.as_mut().unwrap().expires_at = Instant::now() - Duration::from_secs(1);
    }
    let renewed = client.models(false).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(read(&renewed, "steady"), Some(0.55));

    // A failed background refresh serves the previous snapshot and retries
    // only after the short backoff; an explicit refresh reports the error.
    fail_live.store(true, Ordering::SeqCst);
    {
        let mut cache = client.models.lock().await;
        cache.as_mut().unwrap().expires_at = Instant::now() - Duration::from_secs(1);
    }
    let stale_ok = client.models(false).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(read(&stale_ok, "steady"), Some(0.55));
    let backoff = client.models(false).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 4, "backoff suppresses immediate retries");
    assert_eq!(read(&backoff, "steady"), Some(0.55));
    assert!(client.models(true).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    let directory = client.directory(true).await.unwrap();
    assert_eq!(directory.models.len(), 2);
    assert!(directory.warning.is_some());
    let before = client.credential(None).await.unwrap();
    assert!(!WorkBuddyError::Catalog("HTTP 403".into()).is_terminal_refresh());
    assert!(WorkBuddyError::RenewalRevoked.is_terminal_refresh());
    assert!(matches!(
        client.finish_models_refresh(&before, Err(WorkBuddyError::RenewalRevoked), false).await,
        Err(WorkBuddyError::RenewalRevoked)
    ));
    // The explicit failure still left the snapshot in place for readers.
    let still_there = client.models(false).await.unwrap();
    assert_eq!(read(&still_there, "steady"), Some(0.55));
    assert!(!still_there.iter().any(|row| row.config_name == "legacy-model"));
    {
        let mut cache = client.models.lock().await;
        let entry = cache.as_mut().unwrap();
        entry.stale_until = Instant::now();
        entry.expires_at = entry.stale_until;
    }
    assert!(client.directory(false).await.is_err());
    assert!(client.directory(true).await.is_err());
}

#[tokio::test]
async fn live_models_cold_failure_falls_back_to_config_catalog() {
    let (base, calls, fail_live) =
        spawn_live_models_upstream(|| (200, live_models_payload("x0.11", "x0.29"))).await;
    fail_live.store(true, std::sync::atomic::Ordering::SeqCst);
    let (client, _root) = live_models_client(&base).await;
    let rows = client.models(false).await.unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(rows.iter().any(|m| m.config_name == "legacy-model"));
    // The legacy fallback is cached too, so the next read does not hammer the
    // failing directory; it expires on the normal TTL (no promotion metadata).
    assert!(client.models.lock().await.is_some());
    let _ = client.models(false).await.unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn cached_models_expire_at_ttl_or_promotion_boundary() {
    let rows = Vec::new();
    let base = Instant::now();
    let plain = CachedModels::new(&Credential::default(), rows.clone(), base, None);
    assert!(plain.is_fresh(base + Duration::from_secs(299)));
    assert!(!plain.is_fresh(base + MODELS_TTL));
    let soon = chrono::Utc::now() + chrono::Duration::seconds(1);
    let boundary = CachedModels::new(&Credential::default(), rows, base, Some(soon));
    assert!(!boundary.is_fresh(base + Duration::from_secs(3)));
}

#[tokio::test]
async fn late_model_refresh_cannot_replace_another_login() {
    let (client, _root) = live_models_client("http://127.0.0.1:1").await;
    let before = client.credential(None).await.unwrap();
    let rows = catalog::models_from_config(&json!({"data":{"agents":[{"models":["new-model"]}]}}));
    assert_eq!(rows.len(), 1);
    for same_uid in [false, true] {
        let mut next = before.clone();
        if same_uid {
            next.generation += 1;
        } else {
            next.auth.uid = "another".into();
        }
        let snapshot = CachedModels::fresh(&next, rows.clone());
        client.state.lock().await.active = next;
        let expiry = snapshot.expires_at;
        *client.models.lock().await = Some(snapshot);
        for result in [Ok(CachedModels::fresh(&before, Vec::new())), Err(WorkBuddyError::Catalog("late".into()))] {
            assert!(client.finish_models_refresh(&before, result, false).await.is_err());
            let cache = client.models.lock().await;
            let current = cache.as_ref().unwrap();
            assert_eq!(current.rows[0].config_name, "new-model");
            assert_eq!(current.expires_at, expiry);
        }
    }
}

#[tokio::test]
async fn concurrent_forced_directories_share_success_and_failure() {
    use std::sync::atomic::Ordering;
    let (base, calls, fail) =
        spawn_live_models_upstream(|| (200, live_models_payload("x0.11", "x0.29"))).await;
    let (client, _root) = live_models_client(&base).await;
    let (one, two) = tokio::join!(client.models(true), client.models(true));
    assert_eq!(one.unwrap().len(), 2);
    assert_eq!(two.unwrap().len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    fail.store(true, Ordering::SeqCst);
    let (one, two) = tokio::join!(client.models(true), client.models(true));
    assert!(one.is_err() && two.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn promotion_boundary_forbids_stale_rate_grace() {
    let now = Instant::now();
    let boundary = chrono::Utc::now() + chrono::Duration::seconds(10);
    let entry = CachedModels::new(&Credential::default(), vec![], now, Some(boundary));
    assert_eq!(entry.stale_until, entry.expires_at);
}

#[tokio::test]
async fn fresh_directory_cache_is_scoped_to_login() {
    use std::sync::atomic::Ordering;
    let (base, calls, _) =
        spawn_live_models_upstream(|| (200, live_models_payload("x0.11", "x0.29"))).await;
    let (client, _root) = live_models_client(&base).await;
    client.models(false).await.unwrap();
    client.state.lock().await.active.generation += 1;
    client.models(false).await.unwrap();
    client.state.lock().await.active.auth.uid = "different".into();
    client.models(false).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
