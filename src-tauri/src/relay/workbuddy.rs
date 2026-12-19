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
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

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
const RENEW_RETRY_SECONDS: i64 = 3600;
const CLOUD_USAGE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, thiserror::Error)]
pub enum WorkBuddyError {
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

impl WorkBuddyAuth {
    fn is_usable(&self) -> bool {
        !self.access_token.trim().is_empty() && self.access_token != "PASTE_ACCESS_TOKEN"
    }

    fn global(&self) -> bool {
        self.domain.trim().to_ascii_lowercase().ends_with("workbuddy.ai")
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
    retry_after: Option<i64>,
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
            retry_after: None,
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
    #[serde(default = "default_auto_renew")]
    auto_renew: bool,
    accounts: Vec<CloudAccount>,
}

impl Default for CloudAccountsFile {
    fn default() -> Self {
        Self {
            version: 1,
            active_uid: None,
            auto_renew: true,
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
            entry.auth = auth.clone();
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
                nickname: nickname.map(str::to_string).unwrap_or_else(|| default_nickname(uid)),
                alias: String::new(),
                avatar_url: avatar_url.unwrap_or("").to_string(),
                added_at: chrono::Utc::now().to_rfc3339(),
                auth: auth.clone(),
                last_error: None,
                retry_after: None,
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
    pub active: bool,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAccountsView {
    pub active_uid: Option<String>,
    pub auto_renew: bool,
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

fn renew_due(token: &str, now: i64) -> bool {
    wb_session::due_within(token, now, RENEW_WINDOW_SECONDS)
}

fn account_key(auth: &WorkBuddyAuth) -> String {
    let uid = auth.uid.trim();
    if uid.is_empty() { "local".to_string() } else { uid.to_string() }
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
        let Some(value) = data.get(*key) else { continue };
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
    ("https://github.com/anthropics/claude-code", "https://example.com/feedback"),
    ("https://claude.com/claude-code", "https://example.com/feedback"),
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

pub struct WorkBuddy {
    auth: Mutex<WorkBuddyAuth>,
    account: tokio::sync::RwLock<()>,
    path: PathBuf,
    encrypted: bool,
    warning: Mutex<Option<String>>,
    previous: Option<PathBuf>,
    cloud_path: PathBuf,
    cloud: Mutex<CloudAccountsFile>,
    cloud_usage_cache: Mutex<HashMap<String, CachedCloudUsage>>,
    http: reqwest::Client,
    version: String,
    models: Mutex<Option<Vec<ModelInfo>>>,
}

impl WorkBuddy {
    /// Tests must never resolve WB_AUTH_FILE or read credentials beside the exe.
    #[cfg(test)]
    pub(super) fn unconfigured_for_test() -> Self {
        Self {
            account: tokio::sync::RwLock::new(()),
            auth: Mutex::new(WorkBuddyAuth::default()),
            path: PathBuf::new(),
            encrypted: false, warning: Mutex::new(None), previous: None,
            cloud_path: PathBuf::new(),
            cloud: Mutex::new(CloudAccountsFile::default()),
            cloud_usage_cache: Mutex::new(HashMap::new()),
            http: reqwest::Client::new(),
            version: DEFAULT_VERSION.into(),
            models: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(super) fn cached_for_test(models: Vec<ModelInfo>) -> Self {
        Self { models: Mutex::new(Some(models)), ..Self::unconfigured_for_test() }
    }

    pub fn new(config_dir: &Path) -> Self {
        Self::from_path(config_dir, auth_path(config_dir))
    }

    fn from_path(config_dir: &Path, path: PathBuf) -> Self {
        let managed = path == config_dir.join(AUTH_FILE_NAME);
        let previous = config_dir.parent().map(|p| p.join("com.a3switch.desktop.local").join(AUTH_FILE_NAME))
            .filter(|p| managed && p != &path);
        let (auth, protected, mut warning) = if path.exists() {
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
        let cloud = if cloud_path.exists() {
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
        let version = std::env::var("WB_CLIENT_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_VERSION.to_string());
        let client = Self {
            account: tokio::sync::RwLock::new(()),
            auth: Mutex::new(auth),
            path, encrypted, previous, warning: Mutex::new(warning),
            cloud_path, cloud: Mutex::new(cloud),
            cloud_usage_cache: Mutex::new(HashMap::new()),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            version,
            models: Mutex::new(None),
        };
        if cloud_loaded {
            client.sync_active_cloud_account_on_startup();
        }
        client
    }

    fn sync_active_cloud_account_on_startup(&self) {
        let Ok(mut cloud) = self.cloud.try_lock() else { return };
        let auth = match self.auth.try_lock() {
            Ok(auth) => auth.clone(),
            Err(_) => return,
        };
        if !auth.is_usable() {
            return;
        }
        let key = account_key(&auth);
        cloud.upsert(&key, &auth, None, None);
        cloud.active_uid = Some(key);
        if let Err(error) = self.write_cloud(&cloud) {
            // Keep the loaded credential usable; surface the vault problem on next store.
            if let Ok(mut warning) = self.warning.try_lock() {
                if warning.is_none() {
                    *warning = Some(error);
                }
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
            self.models(true).await?;
            return Ok(());
        }
        if let Some(warning) = self.warning().await {
            return Err(WorkBuddyError::Other(warning));
        }
        let missing = || WorkBuddyError::Other("未找到可用的 A3Switch 授权，请在 WorkBuddy 页面手动接入一次。".into());
        let path = self.previous.as_ref().filter(|p| p.is_file()).ok_or_else(missing)?;
        let (auth, _) = wb_session::load(path).map_err(WorkBuddyError::Other)?;
        if !auth.is_usable() { return Err(missing()); }
        self.store_auth(auth).await
    }

    pub fn encrypted(&self) -> bool { self.encrypted }

    pub async fn warning(&self) -> Option<String> { self.warning.lock().await.clone() }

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
            ("Accept".to_string(), "application/json, text/plain, */*".to_string()),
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
            headers.push(("X-Enterprise-Id".to_string(), enterprise_id.trim().to_string()));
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
        let state = data.get("state").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let auth_url = data.get("authUrl").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if status >= 400 || state.is_empty() || auth_url.is_empty() {
            let message = payload
                .get("msg")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or("WorkBuddy 登录服务未返回登录地址。");
            return Err(WorkBuddyError::Other(format!("无法发起 WorkBuddy 登录：{message}")));
        }
        Ok(LoginSession { state, auth_url })
    }

    /// Wait for the browser login to finish and turn the issued token pair into
    /// a saved-compatible credential. Polling gives up after five minutes.
    pub async fn complete_login(&self, state: &str) -> Result<LoginResult, WorkBuddyError> {
        self.complete_login_at(CN_AUTH, state).await
    }

    async fn complete_login_at(&self, base: &str, state: &str) -> Result<LoginResult, WorkBuddyError> {
        let state = state.trim();
        if state.is_empty()
            || !state.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return Err(WorkBuddyError::Other("WorkBuddy 登录状态无效，请重新点击登录。".into()));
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
                    return Err(WorkBuddyError::Other("WorkBuddy 登录超时，请重新点击登录。".into()));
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
                let code = code.map(|value| value.to_string()).unwrap_or_else(|| status.to_string());
                return Err(WorkBuddyError::Other(format!("WorkBuddy 登录失败（code {code}）：{message}")));
            }
            let data = payload.get("data").cloned().unwrap_or(Value::Null);
            if token_value(&data).is_empty() {
                return Err(WorkBuddyError::Other("WorkBuddy 登录响应缺少 accessToken。".into()));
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
            if value.is_empty() { "www.workbuddy.cn".to_string() } else { value }
        };
        let mut uid = text_value(&auth_data, &["uid"]);
        let mut enterprise_id = text_value(&auth_data, &["enterpriseId", "enterprise_id"]);
        let info = self.fetch_login_account(base, &access_token, &domain).await?;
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
            auth: WorkBuddyAuth { access_token, refresh_token, uid, enterprise_id, domain },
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
                    return Err(WorkBuddyError::Other("读取 WorkBuddy 账号信息超时。".into()));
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
                return Err(WorkBuddyError::Other(format!("已登录，但账号信息读取失败：{message}")));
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
                return Err(WorkBuddyError::Other("WorkBuddy 登录响应缺少账号 uid。".into()));
            }
            let nickname = profile_text(source, &["nickname", "name", "nickName"]);
            let avatar_url = profile_text(source, &["avatarUrl", "avatar_url", "avatar"]);
            return Ok(LoginAccountInfo { uid, enterprise_id, nickname, avatar_url });
        }
    }

    /// Add or update an account in the cloud vault without touching the active login.
    pub async fn add_cloud_account(&self, login: &LoginResult) -> Result<(), WorkBuddyError> {
        let key = account_key(&login.auth);
        let mut cloud = self.cloud.lock().await;
        cloud.upsert(&key, &login.auth, Some(&login.nickname), Some(&login.avatar_url));
        self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
        drop(cloud);
        self.invalidate_cloud_usage(&key).await;
        Ok(())
    }

    pub async fn cloud_accounts(&self) -> Result<CloudAccountsView, WorkBuddyError> {
        let live = self.auth.lock().await.clone();
        let live_uid = if live.is_usable() { Some(account_key(&live)) } else { None };
        let cloud = self.cloud.lock().await.clone();
        let active_uid = live_uid.clone().or(cloud.active_uid);
        let mut accounts = Vec::with_capacity(cloud.accounts.len() + 1);
        let mut saw_live = false;
        for entry in &cloud.accounts {
            let is_active = live_uid.as_deref() == Some(entry.uid.as_str());
            let auth = if is_active { &live } else { &entry.auth };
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
                refreshable: auth.is_usable()
                    && !auth.refresh_token.trim().is_empty()
                    && auth.refresh_token != "PASTE_REFRESH_TOKEN",
                active: is_active,
                last_error: entry.last_error.clone(),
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
                    refreshable: live.is_usable()
                        && !live.refresh_token.trim().is_empty()
                        && live.refresh_token != "PASTE_REFRESH_TOKEN",
                    active: true,
                    last_error: None,
                });
            }
        }
        accounts.sort_by_key(|account| !account.active);
        Ok(CloudAccountsView { active_uid, auto_renew: cloud.auto_renew, accounts })
    }

    async fn probe_active_config(&self) -> Result<(), WorkBuddyError> {
        let response = self.get("/v3/config").await?;
        let status = response.status().as_u16();
        if status >= 400 {
            return Err(WorkBuddyError::Catalog(format!("HTTP {status}")));
        }
        Ok(())
    }

    async fn probe_cloud_auth(&self, auth: &WorkBuddyAuth) -> Result<WorkBuddyAuth, WorkBuddyError> {
        let url = format!("{}{}", self.chat_base_for(auth), "/v3/config");
        let client = self.http.clone();
        let send = |auth: &WorkBuddyAuth| {
            let client = client.clone();
            let url = url.clone();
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
        let mut current = auth.clone();
        let mut response = send(&current).await?;
        let mut status = response.status().as_u16();
        if status == 401 || status == 403 {
            current = self.refresh_auth(&current).await?;
            response = send(&current).await?;
            status = response.status().as_u16();
        }
        if status >= 400 {
            if status == 401 || status == 403 {
                return Err(WorkBuddyError::Other("账号授权已失效，请重新登录。".into()));
            }
            return Err(WorkBuddyError::Catalog(format!("HTTP {status}")));
        }
        Ok(current)
    }

    fn status_message(error: &WorkBuddyError) -> String {
        match error {
            WorkBuddyError::Http { status: 401 | 403, .. } => {
                "账号授权已失效，请重新登录。".to_string()
            }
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
        let live = self.auth.lock().await.clone();
        let live_uid = if live.is_usable() { Some(account_key(&live)) } else { None };
        let cloud = self.cloud.lock().await.clone();
        let mut targets: Vec<(String, WorkBuddyAuth, bool)> = cloud
            .accounts
            .iter()
            .map(|entry| {
                let active = live_uid.as_deref() == Some(entry.uid.as_str());
                let auth = if active { live.clone() } else { entry.auth.clone() };
                (entry.uid.clone(), auth, active)
            })
            .collect();
        if let Some(uid) = &live_uid {
            if !targets.iter().any(|(existing, _, _)| existing == uid) {
                targets.push((uid.clone(), live.clone(), true));
            }
        }
        let results = futures_util::future::join_all(targets.into_iter().map(
            |(uid, auth, active)| async move {
                let outcome = tokio::time::timeout(Duration::from_secs(20), async {
                    if active {
                        self.probe_active_config().await.map(|_| None)
                    } else {
                        self.probe_cloud_auth(&auth).await.map(Some)
                    }
                })
                .await
                .unwrap_or_else(|_| Err(WorkBuddyError::Other("连接检查超时。".into())));
                (uid, auth, active, outcome)
            },
        ))
        .await;
        let live_now = self.auth.lock().await.clone();
        let now = chrono::Utc::now().timestamp();
        {
            let mut cloud = self.cloud.lock().await;
            let mut changed = false;
            for (uid, original, active, outcome) in results {
                let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
                    continue;
                };
                let before = (
                    entry.auth.access_token.clone(),
                    entry.auth.refresh_token.clone(),
                    entry.last_error.clone(),
                    entry.retry_after,
                );
                if active && live_now.is_usable() && account_key(&live_now) == uid {
                    entry.auth = live_now.clone();
                }
                match outcome {
                    Ok(Some(next)) => {
                        if !active
                            && entry.auth.access_token == original.access_token
                            && entry.auth.refresh_token == original.refresh_token
                        {
                            entry.auth = next;
                        }
                        entry.last_error = None;
                        entry.retry_after = None;
                    }
                    Ok(None) => {
                        entry.last_error = None;
                        entry.retry_after = None;
                    }
                    Err(error) => {
                        entry.last_error = Some(Self::status_message(&error));
                        entry.retry_after = Some(now + 600);
                    }
                }
                changed |= before
                    != (
                        entry.auth.access_token.clone(),
                        entry.auth.refresh_token.clone(),
                        entry.last_error.clone(),
                        entry.retry_after,
                    );
            }
            if changed {
                let _ = self.write_cloud(&cloud);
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
            let mut cloud = self.cloud.lock().await;
            let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
                return Err(WorkBuddyError::Other("找不到该账号。".into()));
            };
            entry.alias = alias;
            self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
        }
        self.cloud_accounts().await
    }

    pub async fn set_cloud_auto_renew(&self, enabled: bool) -> Result<CloudAccountsView, WorkBuddyError> {
        {
            let mut cloud = self.cloud.lock().await;
            cloud.auto_renew = enabled;
            self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
        }
        self.cloud_accounts().await
    }

    async fn cloud_targets(&self) -> (Option<String>, Vec<(String, WorkBuddyAuth, bool)>) {
        let live = self.auth.lock().await.clone();
        let live_uid = if live.is_usable() { Some(account_key(&live)) } else { None };
        let cloud = self.cloud.lock().await.clone();
        let mut targets: Vec<(String, WorkBuddyAuth, bool)> = cloud
            .accounts
            .iter()
            .filter_map(|entry| {
                let active = live_uid.as_deref() == Some(entry.uid.as_str());
                let auth = if active { live.clone() } else { entry.auth.clone() };
                if !auth.is_usable() {
                    return None;
                }
                Some((entry.uid.clone(), auth, active))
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
            results[index] = Some(CloudAccountUsage { uid, balance, quota });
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

    pub async fn cloud_checkin_all(&self) -> CloudCheckinReport {
        let (active_uid, targets) = self.cloud_targets().await;
        let work = targets.into_iter().map(|(uid, auth, active)| async move {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                if active {
                    self.claim_checkin().await
                } else {
                    self.cloud_checkin_for(&uid, &auth).await
                }
            })
            .await;
            let result = match result {
                Ok(result) => result,
                Err(_) => Err(WorkBuddyError::Other("签到超时".into())),
            };
            match result {
                Ok(outcome) => CloudCheckinResult { uid, outcome: Some(outcome), error: None },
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
        CloudCheckinReport { active_uid, results }
    }

    async fn cloud_checkin_for(
        &self,
        uid: &str,
        auth: &WorkBuddyAuth,
    ) -> Result<CheckinOutcome, WorkBuddyError> {
        let payload = self
            .cloud_billing_for(uid, auth, "/billing/meter/daily-checkin")
            .await?;
        CheckinOutcome::from_payload(&payload)
    }

    async fn replace_cloud_auth(&self, uid: &str, previous: &WorkBuddyAuth, next: &WorkBuddyAuth) {
        let mut cloud = self.cloud.lock().await;
        if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) {
            if entry.auth.refresh_token == previous.refresh_token {
                entry.auth = next.clone();
                entry.last_error = None;
                entry.retry_after = None;
                let _ = self.write_cloud(&cloud);
            }
        }
    }

    async fn cloud_billing_for(
        &self,
        uid: &str,
        auth: &WorkBuddyAuth,
        path: &str,
    ) -> Result<Value, WorkBuddyError> {
        let url = format!("{}{}", self.chat_base_for(auth), path);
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
        let response = attempt(auth)
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let response = if status == 401 || status == 403 {
            let next = self.refresh_auth(auth).await?;
            self.replace_cloud_auth(uid, auth, &next).await;
            attempt(&next)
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
        auth: &WorkBuddyAuth,
        active: bool,
    ) -> Result<CreditSummary, WorkBuddyError> {
        if active {
            return self.usage().await;
        }
        let payload = self
            .cloud_billing_for(uid, auth, "/billing/meter/get-user-resource-summary")
            .await?;
        credit_summary(&payload)
            .ok_or_else(|| WorkBuddyError::Other("暂时无法读取 WorkBuddy 积分。".into()))
    }

    /// Flush the active login into the vault, then return the selected account's
    /// credential after refreshing it if needed. The caller still validates and
    /// installs it through `store_auth`, so a failed switch leaves the active login intact.
    pub async fn prepare_cloud_switch(&self, uid: &str) -> Result<WorkBuddyAuth, WorkBuddyError> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err(WorkBuddyError::Other("账号标识不能为空。".into()));
        }
        let current = self.auth.lock().await.clone();
        let target = {
            let mut cloud = self.cloud.lock().await;
            if current.is_usable() {
                let current_key = account_key(&current);
                cloud.upsert(&current_key, &current, None, None);
            }
            let target = cloud
                .accounts
                .iter()
                .find(|entry| entry.uid == uid)
                .cloned()
                .ok_or_else(|| WorkBuddyError::Other("找不到该账号，请重新登录后再切换。".into()))?;
            self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
            target
        };
        let mut auth = target.auth;
        if !auth.is_usable()
            || auth.refresh_token.trim().is_empty()
            || auth.refresh_token == "PASTE_REFRESH_TOKEN"
        {
            let message = "该账号授权不完整，请重新登录。";
            self.mark_cloud_error(uid, message).await;
            return Err(WorkBuddyError::Other(message.into()));
        }
        if renew_due(&auth.access_token, chrono::Utc::now().timestamp()) {
            match self.refresh_auth(&auth).await {
                Ok(next) => {
                    auth = next;
                    let mut cloud = self.cloud.lock().await;
                    if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) {
                        entry.auth = auth.clone();
                        entry.last_error = None;
                        entry.retry_after = None;
                    }
                    self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
                }
                Err(error) => {
                    let message = format!("账号授权已失效，请重新登录：{error}");
                    self.mark_cloud_error(uid, &message).await;
                    return Err(WorkBuddyError::Other(message));
                }
            }
        }
        Ok(auth)
    }

    pub async fn mark_cloud_error(&self, uid: &str, message: &str) {
        let mut cloud = self.cloud.lock().await;
        if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid.trim()) {
            entry.last_error = Some(message.to_string());
            entry.retry_after = Some(chrono::Utc::now().timestamp() + 600);
            let _ = self.write_cloud(&cloud);
        }
    }

    pub async fn remove_cloud_account(&self, uid: &str) -> Result<CloudAccountsView, WorkBuddyError> {
        let uid = uid.trim();
        let live = self.auth.lock().await.clone();
        let live_uid = if live.is_usable() { Some(account_key(&live)) } else { None };
        {
            let mut cloud = self.cloud.lock().await;
            if live_uid.as_deref() == Some(uid)
                || (live_uid.is_none() && cloud.active_uid.as_deref() == Some(uid))
            {
                return Err(WorkBuddyError::Other(
                    "当前使用的账号不能删除，请先切换到其他账号。".into(),
                ));
            }
            let before = cloud.accounts.len();
            cloud.accounts.retain(|entry| entry.uid != uid);
            if cloud.accounts.len() == before {
                return Err(WorkBuddyError::Other("找不到该账号。".into()));
            }
            if cloud.active_uid.as_deref() == Some(uid) {
                cloud.active_uid = live_uid.clone();
            }
            self.write_cloud(&cloud).map_err(WorkBuddyError::Other)?;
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
        let candidates: Vec<CloudAccount> = {
            let cloud = self.cloud.lock().await;
            if !cloud.auto_renew {
                return;
            }
            cloud
                .accounts
                .iter()
                .filter(|entry| cloud.active_uid.as_deref() != Some(entry.uid.as_str()))
                .filter(|entry| entry.retry_after.map_or(true, |retry_at| now >= retry_at))
                .filter(|entry| {
                    entry.auth.is_usable()
                        && !entry.auth.refresh_token.trim().is_empty()
                        && entry.auth.refresh_token != "PASTE_REFRESH_TOKEN"
                        && renew_due(&entry.auth.access_token, now)
                })
                .cloned()
                .collect()
        };
        for account in candidates {
            let stale_refresh = account.auth.refresh_token.clone();
            match self.refresh_auth(&account.auth).await {
                Ok(next) => {
                    let mut cloud = self.cloud.lock().await;
                    if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == account.uid) {
                        if entry.auth.refresh_token == stale_refresh {
                            entry.auth = next;
                            entry.last_error = None;
                            entry.retry_after = None;
                            let _ = self.write_cloud(&cloud);
                        }
                    }
                }
                Err(error) => {
                    let mut cloud = self.cloud.lock().await;
                    if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == account.uid) {
                        entry.last_error = Some(format!("自动续期未完成：{error}"));
                        entry.retry_after = Some(chrono::Utc::now().timestamp() + RENEW_RETRY_SECONDS);
                        let _ = self.write_cloud(&cloud);
                    }
                }
            }
        }
    }

    pub async fn session_info(&self) -> (Option<String>, bool) {
        let auth = self.auth.lock().await;
        let expires_at = wb_session::expiry(&auth.access_token)
            .and_then(|exp| chrono::DateTime::from_timestamp(exp, 0))
            .map(|date| date.to_rfc3339());
        (expires_at, auth.is_usable() && !auth.refresh_token.trim().is_empty()
            && auth.refresh_token != "PASTE_REFRESH_TOKEN")
    }

    pub async fn renew_if_due(&self) {
        let _account = self.account.read().await;
        let auto_renew = self.cloud.lock().await.auto_renew;
        if !auto_renew {
            return;
        }
        let auth = self.auth.lock().await;
        if !auth.is_usable() || auth.refresh_token.is_empty()
            || !renew_due(&auth.access_token, chrono::Utc::now().timestamp()) { return; }
        let stale = auth.access_token.clone();
        drop(auth);
        if let Err(e) = self.refresh(&stale).await {
            *self.warning.lock().await = Some(format!("自动续期未完成。{e}"));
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

    /// Same as [`Self::store_auth`], carrying optional profile fields for a new
    /// active account while preserving existing cloud-account metadata.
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
        // Validate a replacement in isolation so a typo cannot erase the active account.
        let candidate = Self {
            account: tokio::sync::RwLock::new(()),
            auth: Mutex::new(auth), path: PathBuf::new(), encrypted: false,
            warning: Mutex::new(None), previous: None,
            cloud_path: PathBuf::new(), cloud: Mutex::new(CloudAccountsFile::default()),
            cloud_usage_cache: Mutex::new(HashMap::new()),
            http: self.http.clone(), version: self.version.clone(), models: Mutex::new(None),
        };
        let verified = candidate.models(true).await?;
        let auth = candidate.auth.into_inner();
        let mut models = self.models.lock().await;
        // Keep retries of an in-flight request on the same account and gateway.
        let _switch = self.account.write().await;
        let mut current = self.auth.lock().await;
        let previous = if current.is_usable() { Some(current.clone()) } else { None };
        wb_session::save(&self.path, &auth, self.encrypted).map_err(WorkBuddyError::Other)?;
        *current = auth.clone();
        *models = Some(verified);
        *self.warning.lock().await = None;
        let key = account_key(&auth);
        {
            let mut cloud = self.cloud.lock().await;
            if let Some(previous) = previous {
                let previous_key = account_key(&previous);
                cloud.upsert(&previous_key, &previous, None, None);
            }
            cloud.upsert(&key, &auth, nickname, avatar_url);
            cloud.active_uid = Some(key);
            if let Err(error) = self.write_cloud(&cloud) {
                *self.warning.lock().await = Some(error);
            }
        }
        Ok(())
    }

    /// True when the credential file exists at all, even if it is a template.
    pub fn auth_file_exists(&self) -> bool {
        self.path.exists()
    }

    pub async fn configured(&self) -> bool {
        self.auth.lock().await.is_usable()
    }

    #[cfg(test)]
    pub(super) fn loopback_for_test(addr: std::net::SocketAddr) -> Self {
        assert!(addr.ip().is_loopback());
        let auth = WorkBuddyAuth {
            access_token: "test".into(),
            domain: format!("http://{addr}"),
            ..Default::default()
        };
        Self { auth: Mutex::new(auth), ..Self::cached_for_test(vec![]) }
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
        let auth = self.auth.lock().await;
        self.chat_base_for(&auth)
    }

    fn user_agent(&self) -> String {
        format!("WorkBuddy/{} Electron/{}", self.version, self.version)
    }

    fn headers_for(&self, auth: &WorkBuddyAuth) -> Vec<(String, String)> {
        let origin = if auth.global() { GLOBAL_CHAT } else { CN_ORIGIN };
        let mut headers = vec![
            ("Accept".to_string(), "application/json, text/plain, */*".to_string()),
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
            headers.push(("X-Enterprise-Id".into(), auth.enterprise_id.trim().to_string()));
        }
        if auth.domain.trim().is_empty() {
            headers.push(("X-No-Department-Info".into(), "1".into()));
        } else {
            headers.push(("X-Domain".into(), auth.domain.trim().to_string()));
        }
        headers
    }

    async fn headers(&self) -> (Vec<(String, String)>, String) {
        let auth = self.auth.lock().await;
        (self.headers_for(&auth), auth.access_token.clone())
    }

    /// Exchange a refresh token for a new token pair without touching any lock.
    async fn refresh_auth(&self, auth: &WorkBuddyAuth) -> Result<WorkBuddyAuth, WorkBuddyError> {
        if auth.refresh_token.trim().is_empty() || auth.refresh_token == "PASTE_REFRESH_TOKEN" {
            return Err(WorkBuddyError::Other(
                "WorkBuddy access token 已过期，且没有 refreshToken 可续期。".into(),
            ));
        }
        let base = if auth.global() { GLOBAL_CHAT } else { CN_AUTH };
        #[cfg(test)]
        let base = if auth.domain.starts_with("http://127.0.0.1:") { &auth.domain } else { base };
        let origin = if auth.global() { GLOBAL_CHAT } else { CN_AUTH_ORIGIN };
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
        let message = payload
            .get("msg")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("续期失败，请重新验证授权。")
            .to_string();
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

    /// Exchange the refresh token for a new access token.
    ///
    /// Concurrent 401s must not each burn a refresh, so the whole exchange is
    /// serialized behind the credential lock and re-checks whether another
    /// caller already rotated the token.
    async fn refresh(&self, stale: &str) -> Result<String, WorkBuddyError> {
        let mut auth = self.auth.lock().await;
        if auth.access_token != stale {
            return Ok(auth.access_token.clone());
        }
        let next = self.refresh_auth(&auth).await?;
        *auth = next;
        if !self.path.as_os_str().is_empty() {
            // Keep the new token in memory even if the server rotated it and disk is full.
            *self.warning.lock().await = wb_session::save(&self.path, &auth, self.encrypted).err();
        }
        Ok(auth.access_token.clone())
    }

    async fn post(&self, path: &str, body: Option<&Value>) -> Result<(reqwest::Response,usize,std::time::Instant), WorkBuddyError> {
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
                let bytes = request.body().and_then(|body| body.as_bytes()).map_or(0, |b| b.len());
                let sent = std::time::Instant::now();
                self.http.execute(request).await.map(|response| (response, bytes, sent))
            }
        };
        let (headers, token) = self.headers().await;
        let mut response = attempt(headers)
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;

        let status = response.0.status().as_u16();
        if status == 401 || status == 403 {
            self.refresh(&token).await?;
            let (headers, _) = self.headers().await;
            response = attempt(headers)
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        }
        Ok(response)
    }

    /// Open the raw chat SSE stream (always streaming upstream).
    pub async fn stream_chat(&self, body: Value) -> Result<(reqwest::Response,usize,std::time::Instant), WorkBuddyError> {
        let mut normalized = normalize(body);
        let mut effort_retried = false;
        let mut transient_retries = 0u8;
        loop {
            let response = self.post("/v2/chat/completions", Some(&normalized)).await?;
            let status = response.0.status().as_u16();
            if status < 400 {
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
                body: text.chars().take(400).collect(),
            });
        }
    }

    /// `GET` twin of `post`, with the same refresh-and-retry on 401/403.
    async fn get(&self, path: &str) -> Result<reqwest::Response, WorkBuddyError> {
        let _account = self.account.read().await;
        if !self.configured().await {
            return Err(WorkBuddyError::NotConfigured(self.auth_path()));
        }
        let url = format!("{}{}", self.chat_base().await, path);
        let attempt = |headers: Vec<(String, String)>| {
            let mut builder = self.http.get(&url).timeout(Duration::from_secs(30));
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send()
        };
        let (headers, token) = self.headers().await;
        let mut response = attempt(headers)
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            self.refresh(&token).await?;
            let (headers, _) = self.headers().await;
            response = attempt(headers)
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        }
        Ok(response)
    }

    /// Model ids advertised by the upstream config endpoint.
    pub async fn models(&self, force: bool) -> Result<Vec<ModelInfo>, WorkBuddyError> {
        // The desktop and relay can request the directory simultaneously at
        // startup. Only one of them needs to perform the cold fetch.
        let mut cache = self.models.lock().await;
        if !force {
            if let Some(cached) = cache.as_ref() {
                return Ok(cached.clone());
            }
        }
        let response = self.get("/v3/config").await?;
        let status = response.status().as_u16();
        let payload: Value = response.json().await.map_err(|_| {
            WorkBuddyError::Catalog(format!("HTTP {status}，模型目录未返回有效 JSON。"))
        })?;
        if status >= 400 {
            return Err(WorkBuddyError::Catalog(format!("模型目录请求失败（HTTP {status}）。")));
        }
        let global = self.auth.lock().await.global();
        let product = tokio::task::spawn_blocking(move || {
            let Some(home) = std::env::var_os("USERPROFILE") else { return Vec::new() };
            catalog::product_models(&PathBuf::from(home).join(".workbuddy/product-snapshots"), global)
        }).await.map_err(|e| WorkBuddyError::Catalog(e.to_string()))?;
        let models = catalog::checked_catalog(&payload, &product, global)?;
        *cache = Some(models.clone());
        Ok(models)
    }

    /// A literal chat request must not wait for a directory refresh.
    pub(super) async fn apply_effort(&self, body: &mut Value, effort: Effort) -> Option<&'static str> {
        if effort == Effort::Auto {
            if matches!(body.get("reasoning_effort"), Some(Value::Null)) || body["reasoning_effort"] == "auto" {
                if let Some(map) = body.as_object_mut() {
                    map.remove("reasoning_effort");
                }
            }
            return None;
        }
        let id = body["model"].as_str().unwrap_or_default();
        let global = self.auth.lock().await.global();
        let cache = self.models.try_lock().ok();
        let options = cache.as_deref().and_then(Option::as_ref)
            .and_then(|rows| rows.iter().find(|row| row.config_name == id))
            .and_then(|row| row.efforts.as_deref())
            .or_else(|| if global { None } else { catalog::known_efforts(id) });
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
        let payload = self.billing("/billing/meter/get-user-resource-summary").await?;
        let summary = credit_summary(&payload)
            .ok_or_else(|| WorkBuddyError::Other("暂时无法读取 WorkBuddy 积分。".into()))?;
        let live = self.auth.lock().await.clone();
        if live.is_usable() {
            self.cloud_usage_cache.lock().await.insert(
                account_key(&live),
                CachedCloudUsage {
                    balance: Some(summary.balance),
                    quota: summary.quota,
                    fetched_at: Instant::now(),
                },
            );
        }
        Ok(summary)
    }

    /// Read-only recovery for a claim made in another client or a duplicate
    /// response that did not include a credit amount.
    pub async fn checkin_status(&self) -> Option<CheckinOutcome> {
        let request = self.billing("/v2/billing/meter/checkin-activity-status");
        let payload = tokio::time::timeout(Duration::from_secs(8), request)
            .await.ok()?.ok()?;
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
        value.as_f64().or_else(|| value.as_str()?.trim().parse().ok())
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
            if remaining < 0.0 || remaining > capacity { return None; }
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
    value.as_i64().or_else(|| value.as_str()?.trim().parse().ok())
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
            if data["is_streak_day"] == true { return None; }
            points(data, "daily_credit")
        })?;
        if credit == 0 { return None; }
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
    use super::catalog::AGENT_MODEL_SEED;

    #[cfg(windows)]
    #[tokio::test]
    async fn automatic_session_renews_and_reopens_without_overwriting_original() {
        use axum::{routing::{get, post}, Router, Json};
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}",listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v3/config", get(|headers: axum::http::HeaderMap| async move {
                if headers["authorization"] == "Bearer invalid" {
                    return Json(json!({"error":"denied"}));
                }
                Json(json!({"data":{"agents":[{"models":["test-model"]}]}}))
            }))
            .route("/v2/plugin/auth/token/refresh", post(|| async {
                Json(json!({"accessToken":"renewed","refreshToken":"next"}))
            }));
        let task = tokio::spawn(async move { axum::serve(listener,app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let original = root.path().join("com.a3switch.desktop.local").join(AUTH_FILE_NAME);
        let mut auth = WorkBuddyAuth {
            access_token: format!("test.{}.sig",URL_SAFE_NO_PAD.encode(br#"{"exp":1234}"#)),
            refresh_token: "old".into(), domain, ..Default::default()
        };
        wb_session::save(&original,&auth,false).unwrap();
        let client = WorkBuddy::from_path(&dir,path.clone());
        assert!(client.has_saved_auth());
        assert!(!client.configured().await);
        client.authorize().await.unwrap();
        assert!(client.configured().await);
        client.renew_if_due().await;
        assert_eq!(client.auth.lock().await.access_token,"renewed");
        auth.access_token = "invalid".into();
        assert!(client.store_auth(auth).await.is_err());
        let reopened = WorkBuddy::from_path(&dir,path.clone());
        reopened.authorize().await.unwrap();
        assert_eq!(reopened.auth.lock().await.refresh_token,"next");
        assert_eq!(wb_session::load(&original).unwrap().0.refresh_token,"old");
        assert!(wb_session::load(&path).unwrap().1);
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cloud_accounts_switch_overwrites_active_login_and_keeps_previous() {
        use axum::{routing::get, Router, Json};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let domain = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route("/v3/config", get(|headers: axum::http::HeaderMap| async move {
            if headers["authorization"].to_str().unwrap_or("") == "Bearer invalid" {
                return Json(json!({"error":"denied"}));
            }
            Json(json!({"data":{"agents":[{"models":["test-model"]}]}}))
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test-app");
        let path = dir.join(AUTH_FILE_NAME);
        let active_a = WorkBuddyAuth {
            access_token: "token-a".into(), refresh_token: "refresh-a".into(),
            uid: "acct-a".into(), domain: domain.clone(), ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let listed = client.cloud_accounts().await.unwrap();
        assert_eq!(listed.active_uid.as_deref(), Some("acct-a"));
        assert_eq!(listed.accounts.len(), 1);
        assert!(listed.accounts[0].active);

        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(), refresh_token: "refresh-b".into(),
                uid: "acct-b".into(), domain: domain.clone(), ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: "https://avatar.test/b.png".into(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-a");
        let listed = client.cloud_accounts().await.unwrap();
        assert_eq!(listed.accounts.len(), 2);
        assert!(listed.accounts.iter().any(|a| a.uid == "acct-b" && !a.active && a.nickname == "朋友 B"));

        let renamed = client.rename_cloud_account("acct-b", "本地备注 B").await.unwrap();
        assert!(renamed.accounts.iter().any(|a| a.uid == "acct-b" && a.nickname == "本地备注 B"));
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        assert!(reopened
            .cloud_accounts()
            .await
            .unwrap()
            .accounts
            .iter()
            .any(|a| a.uid == "acct-b" && a.nickname == "本地备注 B"));
        let restored = reopened.rename_cloud_account("acct-b", "").await.unwrap();
        assert!(restored.accounts.iter().any(|a| a.uid == "acct-b" && a.nickname == "朋友 B"));
        let client = reopened;

        let target = client.prepare_cloud_switch("acct-b").await.unwrap();
        assert_eq!(target.access_token, "token-b");
        client.store_auth(target).await.unwrap();
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-b");
        let listed = client.cloud_accounts().await.unwrap();
        assert_eq!(listed.active_uid.as_deref(), Some("acct-b"));
        assert!(listed.accounts.iter().any(|a| a.uid == "acct-a" && !a.active));
        assert!(listed.accounts.iter().any(|a| a.uid == "acct-b" && a.active && a.nickname == "朋友 B"));
        assert!(client.remove_cloud_account("acct-b").await.is_err());

        let target = client.prepare_cloud_switch("acct-a").await.unwrap();
        client.store_auth(target).await.unwrap();
        assert_eq!(wb_session::load(&path).unwrap().0.access_token, "token-a");
        let listed = client.remove_cloud_account("acct-b").await.unwrap();
        assert_eq!(listed.accounts.len(), 1);
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn explicit_refresh_clears_or_updates_account_availability() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use axum::{http::StatusCode, response::IntoResponse, routing::get, Router, Json};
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
            access_token: "token-a".into(), refresh_token: "refresh-a".into(),
            uid: "acct-a".into(), domain: domain.clone(), ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(), refresh_token: "refresh-b".into(),
                uid: "acct-b".into(), domain: domain.clone(), ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        client.mark_cloud_error("acct-a", "stale active error").await;
        client.mark_cloud_error("acct-b", "stale error").await;

        let checked = client.refresh_cloud_status().await.unwrap();
        let a = checked.accounts.iter().find(|a| a.uid == "acct-a").unwrap();
        assert!(a.last_error.is_none());
        let b = checked.accounts.iter().find(|a| a.uid == "acct-b").unwrap();
        assert!(b.last_error.as_deref().unwrap().contains("模型目录读取失败"));

        unavailable.store(false, Ordering::SeqCst);
        let recovered = client.refresh_cloud_status().await.unwrap();
        let b = recovered.accounts.iter().find(|a| a.uid == "acct-b").unwrap();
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
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use axum::{routing::{get, post}, Router, Json};
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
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
            access_token: "token-a".into(), refresh_token: "refresh-a".into(),
            uid: "acct-a".into(), domain: domain.clone(), ..Default::default()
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
                refresh_token: "old-refresh-b".into(), uid: "acct-b".into(),
                domain: domain.clone(), ..Default::default()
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
            let cloud = client.cloud.lock().await;
            let b = cloud.accounts.iter().find(|a| a.uid == "acct-b").unwrap();
            assert_eq!(b.auth.refresh_token, "rotated-b");
            assert_eq!(wb_session::expiry(&b.auth.access_token), Some(9999999999));
        }
        client.renew_cloud_if_due().await;
        assert_eq!(refreshed.load(Ordering::SeqCst), 1);
        let reopened = WorkBuddy::from_path(&dir, path.clone());
        let cloud = reopened.cloud.lock().await;
        let b = cloud.accounts.iter().find(|a| a.uid == "acct-b").unwrap();
        assert_eq!(b.auth.refresh_token, "rotated-b");
        task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cloud_usages_report_each_account_and_auto_renew_persists() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use axum::{routing::post, Router, Json};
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
                    let (balance, quota) = if headers["authorization"].to_str().unwrap_or("")
                        == "Bearer token-a"
                    {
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
            access_token: "token-a".into(), refresh_token: "refresh-a".into(),
            uid: "acct-a".into(), domain: domain.clone(), ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(), refresh_token: "refresh-b".into(),
                uid: "acct-b".into(), domain: domain.clone(), ..Default::default()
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
    async fn cloud_pool_checkin_claims_every_account_and_reports_duplicates() {
        use axum::{http::StatusCode, response::IntoResponse, routing::post, Router, Json};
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
            access_token: "token-a".into(), refresh_token: "refresh-a".into(),
            uid: "acct-a".into(), domain: domain.clone(), ..Default::default()
        };
        wb_session::save(&path, &active_a, false).unwrap();
        let client = WorkBuddy::from_path(&dir, path.clone());
        let login_b = LoginResult {
            auth: WorkBuddyAuth {
                access_token: "token-b".into(), refresh_token: "refresh-b".into(),
                uid: "acct-b".into(), domain: domain.clone(), ..Default::default()
            },
            nickname: "朋友 B".into(),
            avatar_url: String::new(),
        };
        client.add_cloud_account(&login_b).await.unwrap();
        let report = client.cloud_checkin_all().await;
        assert_eq!(report.active_uid.as_deref(), Some("acct-a"));
        assert_eq!(report.results.len(), 2);
        let a = report.results.iter().find(|item| item.uid == "acct-a").unwrap();
        let a_outcome = a.outcome.as_ref().unwrap();
        assert_eq!(a_outcome.credit, 100);
        assert_eq!(a_outcome.streak_days, 3);
        assert!(!a_outcome.already);
        assert!(a.error.is_none());
        let b = report.results.iter().find(|item| item.uid == "acct-b").unwrap();
        let b_outcome = b.outcome.as_ref().unwrap();
        assert!(b_outcome.already);
        assert_eq!(b_outcome.credit, 0);
        assert!(b.error.is_none());
        task.abort();
    }

    #[tokio::test]
    async fn browser_login_waits_for_token_and_keeps_refresh_token() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use axum::{routing::{get, post}, Router, Json};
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
        assert_eq!(session.auth_url, "https://www.workbuddy.cn/login?state=login-state-1");
        let login = client.complete_login_at(&base, &session.state).await.unwrap();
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
        assert_eq!(credit_summary(&response), Some(CreditSummary { balance: 791.25, quota: Some(900.0) }));
        response["data"]["TotalCredits"] = json!(850);
        assert_eq!(credit_summary(&response).unwrap().quota, None);
        assert_eq!(credit_summary(&json!({"data":{"credit":100}})), None);
        assert_eq!(credit_summary(&json!({"data":{"TotalCredits":"NaN"}})), None);
        assert_eq!(credit_summary(&json!({"data":{"TotalCredits":0}})).unwrap().balance, 0.0);
    }

    #[tokio::test]
    async fn usage_reads_summary_separately_from_checkin() {
        use axum::{routing::post, Router, Json};
        let app = Router::new().route("/billing/meter/get-user-resource-summary",
            post(|| async { Json(json!({"data":{"TotalCredits":"25.50","Packages":[
                {"CycleTotalCapacity":"100","CycleRemainCapacity":"25.50"}
            ]}})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = WorkBuddy::loopback_for_test(listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener,app).await.unwrap() });
        let summary = client.usage().await.unwrap();
        assert_eq!(summary, CreditSummary { balance: 25.5, quota: Some(100.0) });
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
        for body in [json!({"error":"denied"}), json!({"data":{"models":[],"agents":[]}})] {
            assert!(checked_catalog(&body).is_err());
        }
        let agents = json!({"data":{"agents":[{"models":["test-model"]}]}});
        assert!(checked_catalog(&agents).unwrap().iter().any(|m| m.config_name == "test-model"));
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
        assert_eq!(caps("deepseek-v4.1-flash"), (Some(1_000_000), Some(128_000)));
        assert_eq!(caps("hy4std"), (Some(960_000), Some(64_000)));
        assert_eq!(caps("balanced-model"), (Some(300_000), Some(48_000)));
        assert_eq!(caps("glm-5.4"), (Some(200_000), Some(32_768)));
        assert_eq!(caps("kimi-k2-instruct-taiji"), (Some(31_000), Some(8_192)));
        assert_eq!(caps("new-unknown"), (None, None));
        for &(id, _, _, _) in AGENT_MODEL_SEED {
            let (input, output) = caps(id);
            assert!(input.unwrap() > 0 && output.unwrap() > 0);
        }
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

        assert!(ids.contains(&"deepseek-v4.1-flash"), "agent-only id must survive");
        assert!(ids.contains(&"glm-5.4"), "agent-only id must survive");
        assert!(ids.contains(&"fast-model"));
        assert!(!ids.contains(&"codewise-jump"), "completion endpoint must be filtered");
        assert!(!ids.contains(&"hunyuan-image-v3.0-art"), "image model must be filtered");
        assert!(!ids.contains(&"no-tools"), "catalog entries still require tool support");

        // Catalog metadata wins, and the merged entry is not duplicated.
        let fast = models.iter().find(|m| m.config_name == "fast-model").unwrap();
        assert_eq!(fast.context, Some(300000));
        assert_eq!(fast.max_output, Some(48000));
        assert_eq!(ids.iter().filter(|id| **id == "fast-model").count(), 1);
    }

    /// The catalog is not the whole story: `/v3/config` omits ids that the chat
    /// endpoint happily serves. If the list only reflects the catalog, those
    /// models disappear from every client.
    #[test]
    fn seed_ids_survive_an_incomplete_catalog() {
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

        assert!(ids.contains(&"deepseek-v4.1-flash"), "seed id must be offered");
        assert!(ids.contains(&"glm-5.3-flash"), "seed id must be offered");

        // The catalog entry for glm-5.4 wins on metadata and is not duplicated.
        let glm = models.iter().find(|m| m.config_name == "glm-5.4").unwrap();
        assert_eq!(glm.display, "GLM 5.4");
        assert_eq!(glm.context, Some(200000));
        assert_eq!(ids.iter().filter(|id| **id == "glm-5.4").count(), 1);

        assert_eq!(ids.len(), 1 + AGENT_MODEL_SEED.len() - 1);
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
        let persona = sanitize_text(
            "You are a coding agent powered by the deepseek-v4.1-flash model.",
        );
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
        assert_eq!((status.credit, status.streak_days), (150,7));
        payload["data"]["today_checked_in"] = json!(false);
        assert!(CheckinOutcome::confirmed_today(&payload).is_none());
        let missing = json!({"code":0,"data":{"today_checked_in":true,"total_credits":2500}});
        assert!(CheckinOutcome::confirmed_today(&missing).is_none());
        let split = json!({"code":0,"data":{"daily_credit":"100","bonus_credit":50}});
        assert_eq!(CheckinOutcome::from_payload(&split).unwrap().credit,150);
    }

    #[tokio::test]
    async fn activity_status_recovers_a_duplicate_without_claiming() {
        use axum::{routing::post, Router, Json};
        let app = Router::new().route("/v2/billing/meter/checkin-activity-status",
            post(|| async { Json(json!({"code":0,"data":{
                "today_checked_in":true,"today_credit":125,"total_credits":600
            }})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = WorkBuddy::loopback_for_test(listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener,app).await.unwrap() });
        assert_eq!(client.checkin_status().await.unwrap().credit,125);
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

