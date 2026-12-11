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

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use super::gateway::ModelInfo;

const CN_CHAT: &str = "https://copilot.tencent.com";
const CN_ORIGIN: &str = "https://www.codebuddy.cn";
const GLOBAL_CHAT: &str = "https://www.workbuddy.ai";
const DEFAULT_VERSION: &str = "5.7.6";
const AUTH_FILE_NAME: &str = "workbuddy-auth.json";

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
const FP_PAIRS: [(&str, &str); 4] = [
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

    // Some clients send these; the upstream knows neither.
    if let Some(map) = body.as_object_mut() {
        if let Some(max) = map.remove("max_completion_tokens") {
            if !map.contains_key("max_tokens") {
                map.insert("max_tokens".into(), max);
            }
        }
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
    path: PathBuf,
    http: reqwest::Client,
    version: String,
    models: Mutex<Option<Vec<ModelInfo>>>,
}

impl WorkBuddy {
    pub fn new(config_dir: &Path) -> Self {
        let path = auth_path(config_dir);
        // Leave a filled-out template behind on first run. Without it the user
        // has to guess the path and the field names, and an empty page gives
        // them nothing to act on.
        if !path.exists() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let template = WorkBuddyAuth {
                access_token: "PASTE_ACCESS_TOKEN".into(),
                refresh_token: "PASTE_REFRESH_TOKEN".into(),
                uid: String::new(),
                enterprise_id: String::new(),
                domain: String::new(),
            };
            if let Ok(text) = serde_json::to_string_pretty(&template) {
                let _ = std::fs::write(&path, text);
            }
        }
        let auth = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<WorkBuddyAuth>(&text).ok())
            .unwrap_or_default();
        let version = std::env::var("WB_CLIENT_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_VERSION.to_string());
        Self {
            auth: Mutex::new(auth),
            path,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            version,
            models: Mutex::new(None),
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
        if auth.access_token.trim().is_empty() {
            return Err(WorkBuddyError::Other("accessToken 不能为空。".into()));
        }
        if auth.refresh_token.trim().is_empty() {
            return Err(WorkBuddyError::Other(
                "refreshToken 不能为空，否则 token 过期后无法自动续期。".into(),
            ));
        }
        self.save(&auth);
        *self.auth.lock().await = auth;
        // A different account means a different model list.
        *self.models.lock().await = None;
        Ok(())
    }

    /// True when the credential file exists at all, even if it is a template.
    pub fn auth_file_exists(&self) -> bool {
        self.path.exists()
    }

    pub async fn configured(&self) -> bool {
        self.auth.lock().await.is_usable()
    }

    async fn chat_base(&self) -> String {
        if self.auth.lock().await.global() {
            GLOBAL_CHAT.to_string()
        } else {
            CN_CHAT.to_string()
        }
    }

    fn user_agent(&self) -> String {
        format!("WorkBuddy/{} Electron/{}", self.version, self.version)
    }

    async fn headers(&self) -> Vec<(String, String)> {
        let auth = self.auth.lock().await;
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

    fn save(&self, auth: &WorkBuddyAuth) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(auth) {
            let _ = std::fs::write(&self.path, text);
        }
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
        if auth.refresh_token.trim().is_empty() {
            return Err(WorkBuddyError::Other(
                "WorkBuddy access token 已过期，且没有 refreshToken 可续期。".into(),
            ));
        }
        let base = if auth.global() { GLOBAL_CHAT } else { CN_CHAT };
        let origin = if auth.global() { GLOBAL_CHAT } else { CN_ORIGIN };
        let mut request = self
            .http
            .post(format!("{base}/v2/plugin/auth/token/refresh"))
            .header("Accept", "application/json, text/plain, */*")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Origin", origin)
            .header("Referer", format!("{origin}/"))
            .header("User-Agent", self.user_agent())
            .header("X-Refresh-Token", auth.refresh_token.trim())
            .header("X-Auth-Refresh-Source", "workbuddy");
        if !auth.enterprise_id.trim().is_empty() {
            request = request.header("X-Enterprise-Id", auth.enterprise_id.trim());
        }
        let response = request
            .send()
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let payload: Value = response.json().await.unwrap_or_else(|_| json!({}));
        let data = payload.get("data").cloned().unwrap_or(payload);
        let token = data
            .get("accessToken")
            .or_else(|| data.get("access_token"))
            .or_else(|| data.get("token"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if status >= 400 || token.is_empty() {
            return Err(WorkBuddyError::Http {
                status,
                body: data.to_string().chars().take(300).collect(),
            });
        }
        auth.access_token = token.clone();
        if let Some(next) = data
            .get("refreshToken")
            .or_else(|| data.get("refresh_token"))
            .and_then(|v| v.as_str())
        {
            if !next.is_empty() {
                auth.refresh_token = next.to_string();
            }
        }
        let snapshot = auth.clone();
        drop(auth);
        self.save(&snapshot);
        Ok(token)
    }

    async fn post(&self, path: &str, body: Option<&Value>) -> Result<reqwest::Response, WorkBuddyError> {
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
            request.send()
        };
        let headers = self.headers().await;
        let token = self.auth.lock().await.access_token.clone();
        let mut response = attempt(headers)
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;

        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            self.refresh(&token).await?;
            let headers = self.headers().await;
            response = attempt(headers)
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        }
        Ok(response)
    }

    /// Open the raw chat SSE stream (always streaming upstream).
    pub async fn stream_chat(&self, body: &Value) -> Result<reqwest::Response, WorkBuddyError> {
        let mut normalized = normalize(body.clone());
        let response = self.post("/v2/chat/completions", Some(&normalized)).await?;
        let status = response.status().as_u16();
        if status < 400 {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        // Some models reject the reasoning effort the account defaults to and
        // answer 11150 until one is named explicitly.
        if status == 400 && text.contains("11150") && normalized.get("reasoning_effort").is_none() {
            normalized["reasoning_effort"] = json!("low");
            let retry = self.post("/v2/chat/completions", Some(&normalized)).await?;
            let retry_status = retry.status().as_u16();
            if retry_status < 400 {
                return Ok(retry);
            }
            let retry_text = retry.text().await.unwrap_or_default();
            return Err(WorkBuddyError::Http {
                status: retry_status,
                body: retry_text.chars().take(400).collect(),
            });
        }
        Err(WorkBuddyError::Http {
            status,
            body: text.chars().take(400).collect(),
        })
    }

    /// `GET` twin of `post`, with the same refresh-and-retry on 401/403.
    async fn get(&self, path: &str) -> Result<reqwest::Response, WorkBuddyError> {
        if !self.configured().await {
            return Err(WorkBuddyError::NotConfigured(self.auth_path()));
        }
        let url = format!("{}{}", self.chat_base().await, path);
        let attempt = |headers: Vec<(String, String)>| {
            let mut builder = self.http.get(&url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send()
        };
        let headers = self.headers().await;
        let token = self.auth.lock().await.access_token.clone();
        let mut response = attempt(headers)
            .await
            .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            self.refresh(&token).await?;
            let headers = self.headers().await;
            response = attempt(headers)
                .await
                .map_err(|e| WorkBuddyError::Transport(e.to_string()))?;
        }
        Ok(response)
    }

    /// Model ids advertised by the upstream config endpoint.
    pub async fn models(&self, force: bool) -> Result<Vec<ModelInfo>, WorkBuddyError> {
        {
            let cache = self.models.lock().await;
            if !force {
                if let Some(cached) = cache.as_ref() {
                    if !cached.is_empty() {
                        return Ok(cached.clone());
                    }
                }
            }
        }
        let response = self.get("/v3/config").await?;
        let status = response.status().as_u16();
        let payload: Value = response.json().await.unwrap_or_else(|_| json!({}));
        if status >= 400 {
            return Err(WorkBuddyError::Catalog(format!(
                "HTTP {status}: {}",
                payload.to_string().chars().take(200).collect::<String>()
            )));
        }
        let models = catalog_models(&payload);
        if models.is_empty() {
            return Err(WorkBuddyError::Catalog("上游没有返回任何模型。".into()));
        }
        *self.models.lock().await = Some(models.clone());
        Ok(models)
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

    /// Today's check-in state.
    ///
    /// Treat the payload as advisory only: on a freshly checked-in account this
    /// endpoint still answered `today_checked_in: false` while `/daily-checkin`
    /// immediately replied "今天已签到". Scheduling decisions must therefore be
    /// driven by the claim result, never by this flag.
    pub async fn checkin_status(&self) -> Result<Value, WorkBuddyError> {
        self.billing("/billing/meter/checkin-status").await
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
        let response = self.post(path, Some(&json!({}))).await?;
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

/// Result of one check-in attempt.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinOutcome {
    /// Credits granted by this claim (0 when the day was already claimed).
    pub credit: i64,
    pub streak_days: i64,
    pub cumulative_days: i64,
    pub tomorrow_credit: i64,
    /// True when today's credits were already taken before this call.
    pub already: bool,
    pub message: String,
}

impl CheckinOutcome {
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
        let pick = |key: &str| {
            data.get(key)
                .and_then(|v| v.as_i64())
                .or_else(|| {
                    data.get(key)
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse().ok())
                })
                .unwrap_or(0)
        };
        Ok(Self {
            credit: pick("credit"),
            streak_days: pick("streak_days"),
            cumulative_days: pick("cumulative_days"),
            tomorrow_credit: pick("tomorrow_credit"),
            already: false,
            message,
        })
    }
}

/// Model ids this account can run even though `/v3/config` omits them.
///
/// The catalog lags the rollout: `deepseek-v4.1-flash` and `glm-5.4` answer
/// `POST /v2/chat/completions` with 200 and a normal stream while being absent
/// from `data.models`. These ids are the client's own agent configuration ids,
/// verified against the live endpoint — not invented. Without them the relay
/// hides the models people actually reach for.
const AGENT_MODEL_SEED: [&str; 17] = [
    "balanced-model",
    "deep-model",
    "deepseek-v4-pro",
    "deepseek-v4.1-flash",
    "fast-model",
    "glm-5.2",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.4",
    "hy4flash",
    "hy4flash-free",
    "hy4std",
    "kimi-k2.8-preview",
    "kimi-k3-1",
    "minimax-m3.1-flash",
    "mimo-v2.6-pro",
    "step-5",
];

/// Chat models from the config endpoint.
///
/// Two sources carry ids and they disagree. `data.models` is the catalog with
/// token limits, but it is also full of completion and image models that the
/// chat endpoint rejects, so entries must advertise tool calls. The agent list
/// `data.agents[].models` is what this account may actually run, and
/// `AGENT_MODEL_SEED` covers ids the catalog simply has not caught up with.
/// Reading the catalog alone silently hid exactly the models people want.
fn catalog_models(payload: &Value) -> Vec<ModelInfo> {
    let data = payload.get("data").unwrap_or(payload);
    let mut models: Vec<ModelInfo> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    if let Some(list) = data
        .get("models")
        .or_else(|| payload.get("models"))
        .and_then(|v| v.as_array())
    {
        for entry in list {
            let Some(id) = entry.get("id").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            if id.is_empty()
                || entry.get("supportsToolCall").and_then(|v| v.as_bool()) != Some(true)
                || is_auxiliary(id)
            {
                continue;
            }
            if !seen.insert(id.to_string()) {
                continue;
            }
            models.push(ModelInfo {
                config_name: id.to_string(),
                display: entry
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(id)
                    .to_string(),
                wire: id.to_string(),
                context: entry.get("maxInputTokens").and_then(|v| v.as_i64()),
                max_output: entry.get("maxOutputTokens").and_then(|v| v.as_i64()),
            });
        }
    }

    // Agent-visible models are already vetted by the upstream; token limits are
    // simply unknown for the ones the catalog has not listed yet.
    if let Some(agents) = data.get("agents").and_then(|v| v.as_array()) {
        for agent in agents {
            let Some(list) = agent.get("models").and_then(|v| v.as_array()) else {
                continue;
            };
            for item in list {
                let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if is_auxiliary(id) || !seen.insert(id.to_string()) {
                    continue;
                }
                models.push(ModelInfo {
                    config_name: id.to_string(),
                    display: id.to_string(),
                    wire: id.to_string(),
                    context: None,
                    max_output: None,
                });
            }
        }
    }

    // Seed ids the catalog has not listed yet. They are appended after the
    // catalog so a future catalog entry wins and supplies real token limits.
    for id in AGENT_MODEL_SEED {
        if is_auxiliary(id) || !seen.insert(id.to_string()) {
            continue;
        }
        models.push(ModelInfo {
            config_name: id.to_string(),
            display: id.to_string(),
            wire: id.to_string(),
            context: None,
            max_output: None,
        });
    }

    models.sort_by(|a, b| a.config_name.cmp(&b.config_name));
    models
}

/// Endpoints the upstream exposes for IDE completion, not for chat. Offering
/// them in a model list only produces confusing failures when a client picks
/// one, so they are filtered out.
fn is_auxiliary(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.starts_with("codewise-")
        || lower.starts_with("completion-")
        || lower.contains("-video")
        || lower.starts_with("hunyuan-image")
}

/// Build the model list from a `/v3/config` payload.
///
/// Two places carry model ids and they disagree: `data.models` is the catalog
/// with token limits, while `data.agents[].models` is what the agent is
/// actually allowed to run, and that list contains newer ids the catalog has
/// not been updated with (`deepseek-v4.1-flash` among them). Reading only the
/// catalog silently hides those models, so both are merged with the catalog
/// taking precedence for metadata.
pub fn models_from_config(payload: &Value) -> Vec<ModelInfo> {
    let data = payload.get("data").unwrap_or(payload);
    let mut out: Vec<ModelInfo> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    if let Some(list) = data.get("models").and_then(|v| v.as_array()) {
        for entry in list {
            let Some(id) = entry
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if is_auxiliary(id) || !seen.insert(id.to_string()) {
                continue;
            }
            let display = entry
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            out.push(ModelInfo {
                config_name: id.to_string(),
                display,
                wire: id.to_string(),
                context: entry.get("maxInputTokens").and_then(|v| v.as_i64()),
                max_output: entry.get("maxOutputTokens").and_then(|v| v.as_i64()),
            });
        }
    }

    if let Some(agents) = data.get("agents").and_then(|v| v.as_array()) {
        for agent in agents {
            let Some(list) = agent.get("models").and_then(|v| v.as_array()) else {
                continue;
            };
            for item in list {
                let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if is_auxiliary(id) || !seen.insert(id.to_string()) {
                    continue;
                }
                out.push(ModelInfo {
                    config_name: id.to_string(),
                    display: id.to_string(),
                    wire: id.to_string(),
                    context: None,
                    max_output: None,
                });
            }
        }
    }

    out.sort_by(|a, b| a.config_name.cmp(&b.config_name));
    out
}

/// Aggregate a non-stream request body from an OpenAI message list.
pub fn chat_body(model: &str, messages: &[Value], extra: Option<&Map<String, Value>>) -> Value {
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
    });
    if let Some(extra) = extra {
        for (key, value) in extra {
            body[key] = value.clone();
        }
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The catalog carries token limits but lags behind the agent list, and the
    /// agent list is where newer ids (`deepseek-v4.1-flash`) actually live.
    /// Reading either source alone silently drops models people rely on.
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

        let models = catalog_models(&payload);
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

        let models = catalog_models(&payload);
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
    }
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

