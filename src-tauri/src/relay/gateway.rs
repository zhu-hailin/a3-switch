//! Trae CN IDE gateway client: model catalog plus the raw chat SSE stream.

use std::io::Write;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use flate2::{write::GzEncoder, Compression};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use super::auth;
use super::effort::Effort;

pub const DEFAULT_GATEWAY: &str = "https://trae-api-cn.mchost.guru";
/// Commercial host: entitlements, credits and the daily check-in.
pub const CHECKIN_BASE: &str = "https://api.trae.cn";
pub const APP_ID: &str = "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8";
pub const CATALOG_PATH: &str = "/api/ide/v1/get_detail_param";
pub const CHAT_PATH: &str = "/api/ide/v2/llm_raw_chat";
const GZIP_MIN_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("Trae 网关 HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("Trae 网关连接失败: {0}")]
    Transport(String),
    #[error("模型目录错误 {code}: {message}")]
    Catalog { code: i64, message: String },
    #[error("未配置所选模型: {0}")]
    ModelNotFound(String),
    #[error("{0}")]
    Other(String),
}

pub struct GatewayConfig {
    pub base_url: String,
    pub ide_version: String,
    pub ide_version_code: String,
    pub solo_version: String,
    pub device_brand: String,
    pub device_id: String,
    pub machine_id: String,
    pub lscbd_aid: String,
    pub context_profile: ContextProfile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextProfile {
    Max,
    Dev,
}

impl GatewayConfig {
    pub fn from_env() -> Self {
        let profile = std::env::var("TRAE_CONTEXT_PROFILE")
            .map(|v| v.trim().to_lowercase())
            .unwrap_or_default();
        Self {
            base_url: std::env::var("TRAE_GATEWAY")
                .unwrap_or_else(|_| DEFAULT_GATEWAY.into())
                .trim_end_matches('/')
                .to_string(),
            ide_version: std::env::var("TRAE_IDE_VERSION").unwrap_or_else(|_| "1.107.1".into()),
            ide_version_code: std::env::var("TRAE_IDE_VERSION_CODE")
                .unwrap_or_else(|_| "20261210".into()),
            solo_version: std::env::var("TRAE_SOLO_VERSION").unwrap_or_else(|_| "1.107.1".into()),
            device_brand: std::env::var("TRAE_DEVICE_BRAND").unwrap_or_else(|_| "83DG".into()),
            // Read the ids the installed client registered. A fabricated device
            // id makes the gateway treat every request as an unknown machine
            // and answer business code 4011, which reads like an account rate
            // limit even though the IDE keeps working on the same account.
            device_id: {
                let detected = auth::read_device_id();
                if detected.is_empty() {
                    "183456789012345678".to_string()
                } else {
                    detected
                }
            },
            machine_id: {
                let detected = auth::read_machine_id();
                if detected.is_empty() {
                    uuid::Uuid::new_v4().simple().to_string()
                } else {
                    detected
                }
            },
            lscbd_aid: std::env::var("TRAE_LSCBD_AID").unwrap_or_else(|_| "787976".into()),
            context_profile: if profile == "dev" {
                ContextProfile::Dev
            } else {
                ContextProfile::Max
            },
        }
    }

    fn headers(&self, token: &str, user_id: &str, function: &str, accept: &str) -> Vec<(String, String)> {
        let mut h = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), accept.to_string()),
            ("Authorization".to_string(), format!("Cloud-IDE-JWT {token}")),
            ("X-Cloudide-Token".to_string(), token.to_string()),
            ("x-ide-token".to_string(), token.to_string()),
            ("x-uid".to_string(), user_id.to_string()),
            ("x-app-id".to_string(), APP_ID.to_string()),
            ("x-device-id".to_string(), self.device_id.clone()),
            ("x-machine-id".to_string(), self.machine_id.clone()),
            ("x-request-id".to_string(), uuid::Uuid::new_v4().to_string()),
            ("x-ide-version".to_string(), self.ide_version.clone()),
            ("x-ide-version-code".to_string(), self.ide_version_code.clone()),
            ("x-ide-version-type".to_string(), "stable".into()),
            ("x-device-cpu".to_string(), "AMD".into()),
            ("x-device-brand".to_string(), self.device_brand.clone()),
            ("x-device-type".to_string(), "windows".into()),
            ("x-device-platform".to_string(), "windows".into()),
            ("x-os-version".to_string(), "Windows 11 Pro".into()),
            ("x-system-type".to_string(), "Windows".into()),
            ("Origin".to_string(), "https://solo.trae.cn".into()),
            ("Referer".to_string(), "https://solo.trae.cn/".into()),
            ("x-app-version".to_string(), "default".into()),
            ("x-app-version-code".to_string(), self.ide_version_code.clone()),
            ("x-version-code".to_string(), self.ide_version_code.clone()),
            ("package-type".to_string(), "stable_cn".into()),
            ("x-lscbd-aid".to_string(), self.lscbd_aid.clone()),
            ("x-lscbd-platform".to_string(), "windows".into()),
            ("x-ss-dp".to_string(), self.lscbd_aid.clone()),
            ("x-plugin-channel".to_string(), "icube-ai".into()),
            ("app-version".to_string(), self.solo_version.clone()),
            ("request-traffic-type".to_string(), "prod".into()),
            ("User-Agent".to_string(), format!("Trae/{}", self.solo_version)),
            ("X-Ide-Function".to_string(), function.to_string()),
            ("X-App-Function".to_string(), function.to_string()),
        ];
        h.shrink_to_fit();
        h
    }
}

pub struct Gateway {
    pub config: GatewayConfig,
    http: reqwest::Client,
}

pub struct ChatTiming {
    pub request_bytes: usize,
    pub json_bytes: usize,
    pub gzip_time: Duration,
    pub sent_at: Instant,
    pub headers_at: Instant,
}

struct ChatPayload {
    bytes: Bytes,
    json_bytes: usize,
    gzip_time: Duration,
}

impl ChatPayload {
    async fn encode(body: Value, base_url: &str) -> Result<Self, GatewayError> {
        let json = serde_json::to_vec(&body)
            .map_err(|e| GatewayError::Other(format!("序列化上游请求失败: {e}")))?;
        drop(body);
        let json_bytes = json.len();
        // Request compression is verified only for the built-in Trae gateway.
        if base_url != DEFAULT_GATEWAY || json_bytes < GZIP_MIN_BYTES {
            return Ok(Self {
                bytes: json.into(),
                json_bytes,
                gzip_time: Duration::ZERO,
            });
        }
        let started = Instant::now();
        let bytes = tokio::task::spawn_blocking(move || {
            let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
            gzip.write_all(&json)?;
            let compressed = gzip.finish()?;
            Ok::<_, std::io::Error>(if compressed.len() < json_bytes { compressed } else { json })
        })
        .await
        .map_err(|e| GatewayError::Other(format!("压缩任务失败: {e}")))?
        .map_err(|e| GatewayError::Other(format!("压缩上游请求失败: {e}")))?;
        Ok(Self {
            bytes: bytes.into(),
            json_bytes,
            gzip_time: started.elapsed(),
        })
    }

    fn attach(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut request = request.body(self.bytes.clone());
        if self.bytes.len() < self.json_bytes {
            request = request.header(reqwest::header::CONTENT_ENCODING, "gzip");
        }
        request
    }
}

#[cfg(test)]
#[tokio::test]
async fn chat_encoding_preserves_json_and_reuses_bytes_only_for_supported_requests() {
    use std::io::Read;
    let client = reqwest::Client::new();
    let large = json!({"messages": [{"content": "示例 data ".repeat(12_000)}]});
    for (body, base_url, gzip) in [
        (json!({"messages": []}), DEFAULT_GATEWAY, false),
        (large.clone(), "http://127.0.0.1:8080", false),
        (large, DEFAULT_GATEWAY, true),
    ] {
        let expected = serde_json::to_vec(&body).unwrap();
        let payload = ChatPayload::encode(body, base_url).await.unwrap();
        assert_eq!(payload.json_bytes, expected.len());
        for _ in 0..2 {
            let request = payload.attach(client.post(base_url)).build().unwrap();
            let bytes = request.body().unwrap().as_bytes().unwrap();
            assert_eq!(bytes.as_ptr(), payload.bytes.as_ptr());
            let header = request.headers().get(reqwest::header::CONTENT_ENCODING);
            if gzip {
                assert_eq!(header.unwrap(), "gzip");
                assert!(bytes.len() < expected.len());
                let mut decoded = Vec::new();
                flate2::read::GzDecoder::new(bytes).read_to_end(&mut decoded).unwrap();
                assert_eq!(decoded, expected);
            } else {
                assert!(header.is_none());
                assert_eq!(bytes, expected);
            }
        }
    }
}

impl Gateway {
    pub fn new(config: GatewayConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                // Streaming answers are a train of tiny SSE frames; without
                // nodelay every one of them can wait on Nagle plus the peer's
                // delayed ACK.
                .tcp_nodelay(true)
                // The gateway accepts a stream and then may stay silent while a
                // reasoning model thinks. A short deadline aborts exactly the
                // long, high-effort turns people care about, and the client only
                // sees "disconnected". The relay emits its own keep-alive to the
                // caller, so this only has to outlast a slow first token.
                .read_timeout(Duration::from_secs(600))
                .build()
                .unwrap_or_default(),
        }
    }

    /// Commercial host calls (credits, usage). These authenticate with the
    /// Cloud-IDE JWT scheme; a bearer token answers code 1001.
    async fn commercial_post(
        &self,
        path: &str,
        token: &str,
        user_id: &str,
        body: Option<Value>,
    ) -> Result<Value, GatewayError> {
        let base = CHECKIN_BASE;
        #[cfg(test)]
        let base = if self.config.base_url.starts_with("http://127.0.0.1:") { &self.config.base_url } else { base };
        let mut request = self
            .http
            .post(format!("{base}{path}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("Authorization", format!("Cloud-IDE-JWT {token}"))
            .header("x-uid", user_id)
            .header("x-app-id", APP_ID)
            .header("x-device-id", self.config.device_id.clone())
            .header("x-machine-id", self.config.machine_id.clone())
            .header("x-request-id", uuid::Uuid::new_v4().to_string());
        request = match body {
            Some(value) => request.json(&value),
            None => request.body(""),
        };
        let response = request
            .send()
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(GatewayError::Http { status, body: text });
        }
        serde_json::from_str(&text)
            .map_err(|e| GatewayError::Other(format!("商业接口响应无法解析: {e}")))
    }

    /// Whether today's check-in has already been claimed.
    pub async fn checkin_status(
        &self,
        token: &str,
        user_id: &str,
    ) -> Result<Value, GatewayError> {
        self.commercial_post(
            "/trae/api/v2/ug/checkin_credits/status",
            token,
            user_id,
            Some(json!({"req_source": 1})),
        )
        .await
    }

    /// Claim today's check-in credits.
    pub async fn checkin_claim(
        &self,
        token: &str,
        user_id: &str,
    ) -> Result<Value, GatewayError> {
        self.commercial_post(
            "/trae/api/v2/ug/checkin_credits/claim",
            token,
            user_id,
            Some(json!({"req_source": 1})),
        )
        .await
    }

    /// Remaining quota for the account.
    pub async fn usage(&self, token: &str, user_id: &str) -> Result<Value, GatewayError> {
        self.commercial_post(
            "/trae/api/v2/pay/ide_user_ent_usage",
            token,
            user_id,
            Some(json!({"require_usage": true, "req_source": 1})),
        )
        .await
    }

    fn apply_headers(
        &self,
        builder: reqwest::RequestBuilder,
        token: &str,
        user_id: &str,
        function: &str,
        accept: &str,
    ) -> reqwest::RequestBuilder {
        let mut builder = builder;
        for (k, v) in self.config.headers(token, user_id, function, accept) {
            builder = builder.header(k, v);
        }
        builder
    }

    /// POST with one retry on a transport failure.
    ///
    /// A proxy switch, VPN flap or DNS re-resolution invalidates pooled
    /// connections in place; reqwest then fails the *next* request with a
    /// transport error even though the network is healthy again. One retry
    /// after a short pause turns that into a working call instead of a 502 the
    /// user has to fix by restarting the app.
    async fn send_with_retry(
        &self,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, GatewayError> {
        let mut last: Option<String> = None;
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            match build(&self.http).send().await {
                Ok(response) => return Ok(response),
                Err(e) => {
                    let retryable = e.is_connect() || e.is_timeout() || e.is_request();
                    last = Some(e.to_string());
                    if !retryable {
                        break;
                    }
                }
            }
        }
        Err(GatewayError::Transport(
            last.unwrap_or_else(|| "网关请求失败。".into()),
        ))
    }

    /// Return the raw `config_info_list` entries for one function scope.
    pub async fn fetch_catalog(
        &self,
        token: &str,
        user_id: &str,
        function: &str,
    ) -> Result<Vec<Value>, GatewayError> {
        let body = json!({
            "function": function,
            "config_names": null,
            "need_prompt": false,
            "current_config_info": null,
            "poly_prompt": true,
            "mode_type": null,
            "agent_type": null,
        });
        let url = format!("{}{}", self.config.base_url, CATALOG_PATH);
        let resp = self
            .send_with_retry(|client| {
                self.apply_headers(
                    client.post(&url),
                    token,
                    user_id,
                    function,
                    "application/json",
                )
                .json(&body)
                .timeout(Duration::from_secs(30))
            })
            .await?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))?;
        if status >= 400 {
            return Err(GatewayError::Http {
                status,
                body: text.chars().take(400).collect(),
            });
        }
        let mut data: Value = serde_json::from_str(&text)
            .map_err(|_| GatewayError::Other("模型目录返回非 JSON。".into()))?;
        let code = data.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
        if code != 0 {
            return Err(GatewayError::Catalog {
                code,
                message: data
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
        match data.get_mut("config_info_list").map(Value::take) {
            Some(Value::Array(entries)) => Ok(entries),
            _ => Err(GatewayError::Other("模型目录缺少 config_info_list。".into())),
        }
    }

    /// Open the raw chat SSE stream.
    pub async fn stream_chat(
        &self,
        body: Value,
        token: &str,
        user_id: &str,
    ) -> Result<(reqwest::Response, ChatTiming), GatewayError> {
        let payload = ChatPayload::encode(body, &self.config.base_url).await?;
        let url = format!("{}{}", self.config.base_url, CHAT_PATH);
        let sent_at = Instant::now();
        let resp = self
            .send_with_retry(|client| {
                let request = self.apply_headers(
                    client.post(&url),
                    token,
                    user_id,
                    "chat_v3",
                    "text/event-stream",
                );
                payload.attach(request)
            })
            .await?;
        let headers_at = Instant::now();
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::Http {
                status,
                body: text.chars().take(400).collect(),
            });
        }
        Ok((
            resp,
            ChatTiming {
                request_bytes: payload.bytes.len(),
                json_bytes: payload.json_bytes,
                gzip_time: payload.gzip_time,
                sent_at,
                headers_at,
            },
        ))
    }
}

// --- catalog shaping ---------------------------------------------------------

const INTERNAL_CONFIG_NAMES: [&str; 5] = [
    "summary",
    "title_generation",
    "input_optimization",
    "fast_apply",
    "fast_apply_new",
];

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub config_name: String,
    pub display: String,
    pub wire: String,
    pub context: Option<i64>,
    pub max_output: Option<i64>,
    pub context_source: &'static str,
    /// None means the catalog declares no list. An empty list disables effort.
    pub efforts: Option<Vec<Effort>>,
}

fn detail_wires(entry: &Value) -> Vec<String> {
    entry
        .get("model_detail_list")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|d| d.get("model_name").and_then(|v| v.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn profile_of(wire: &str) -> &str {
    match wire.rsplit_once("__") {
        Some((_, profile)) => profile,
        None => "default",
    }
}

/// Pick the wire model for the configured context profile.
pub fn preferred_wire(entry: &Value, profile: ContextProfile) -> Option<String> {
    let wires = detail_wires(entry);
    if wires.is_empty() {
        return None;
    }
    let order = match profile {
        ContextProfile::Max => ["max", "dev"],
        ContextProfile::Dev => ["dev", "max"],
    };
    for want in order {
        if let Some(w) = wires.iter().find(|w| profile_of(w).eq_ignore_ascii_case(want)) {
            return Some(w.clone());
        }
    }
    wires.first().cloned()
}

/// Context/output limits of one wire profile.
pub fn wire_limits(entry: &Value, wire: &str) -> (Option<i64>, Option<i64>) {
    let profile = profile_of(wire);
    let windows = entry.get("context_window_tokens");
    let mut context = windows
        .and_then(|w| w.get(profile))
        .and_then(|v| v.as_i64());
    if context.is_none() {
        context = windows.and_then(|w| w.get("max")).and_then(|v| v.as_i64());
    }
    if context.is_none() {
        context = windows.and_then(|w| w.get("dev")).and_then(|v| v.as_i64());
    }
    let detail = entry
        .get("model_detail_list")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter().find(|d| {
                d.get("model_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s == wire)
                    .unwrap_or(false)
            })
        });
    if context.is_none() {
        context = detail
            .and_then(|d| d.get("prompt_max_tokens"))
            .and_then(|v| v.as_i64());
    }
    let max_output = detail.and_then(|d| d.get("max_tokens")).and_then(|v| v.as_i64());
    (context, max_output)
}

/// Public model list derived from a catalog.
pub fn visible_models(entries: &[Value], profile: ContextProfile) -> Vec<ModelInfo> {
    let mut result = Vec::new();
    for entry in entries {
        if entry.get("is_invisible_to_user").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let name = entry
            .get("config_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty()
            || INTERNAL_CONFIG_NAMES.contains(&name.as_str())
            || name.starts_with("custom_model_")
        {
            continue;
        }
        let Some(wire) = preferred_wire(entry, profile) else {
            continue;
        };
        let display = entry
            .get("display_config")
            .and_then(|d| d.get("display_name"))
            .and_then(|v| v.as_str())
            .unwrap_or(&name)
            .to_string();
        let (context, max_output) = wire_limits(entry, &wire);
        let reasoning = &entry["reasoning_effort_config"];
        let efforts = if reasoning["support_thinking"] == false {
            Some(Vec::new())
        } else {
            reasoning["options"].as_array().map(|options| {
                options.iter().filter_map(|item| Effort::parse(item.as_str()?)).collect()
            })
        };
        result.push(ModelInfo {
            config_name: name,
            display,
            wire,
            context,
            max_output,
            context_source: "catalog",
            efforts,
        });
    }
    result
}

/// Map a requested model id to (config_name, wire_name).
pub fn resolve_model(
    entries: &[Value],
    requested: &str,
    profile: ContextProfile,
) -> Result<(String, String), GatewayError> {
    resolve_cached_model(entries, &visible_models(entries, profile), requested, profile)
}

pub(super) fn resolve_cached_model(
    entries: &[Value],
    models: &[ModelInfo],
    requested: &str,
    profile: ContextProfile,
) -> Result<(String, String), GatewayError> {
    let wanted = requested.trim();
    if wanted.is_empty() {
        return Err(GatewayError::ModelNotFound("(空)".into()));
    }
    let wanted_lower = wanted.to_lowercase();
    for m in models {
        let bare = m.wire.rsplit_once("__").map(|(b, _)| b).unwrap_or(&m.wire);
        for key in [m.config_name.as_str(), &m.display, &m.wire, bare] {
            if key.to_lowercase() == wanted_lower {
                return Ok((m.config_name.clone(), m.wire.clone()));
            }
        }
    }
    // Explicit profile names always resolve to that exact wire id.
    if wanted.contains("__") {
        for entry in entries {
            for wire in detail_wires(entry) {
                if wire.to_lowercase() == wanted_lower {
                    let name = entry.get("config_name").and_then(Value::as_str).unwrap_or("");
                    return Ok((name.to_owned(), wire));
                }
            }
        }
    }
    for entry in entries {
        let name = entry.get("config_name").and_then(|v| v.as_str()).unwrap_or("");
        if name.eq_ignore_ascii_case(wanted) {
            if let Some(wire) = preferred_wire(entry, profile) {
                return Ok((name.to_string(), wire));
            }
        }
    }
    Err(GatewayError::ModelNotFound(wanted.to_string()))
}

pub fn config_source(entries: &[Value], config_name: &str) -> i64 {
    for entry in entries {
        if entry.get("config_name").and_then(|v| v.as_str()) == Some(config_name) {
            return entry.get("config_source").and_then(|v| v.as_i64()).unwrap_or(1);
        }
    }
    1
}

/// Build the raw chat request body.
pub fn build_chat_body(
    config_name: &str,
    wire_name: &str,
    messages: Vec<Value>,
    config_source: i64,
    extra: Map<String, Value>,
) -> (Value, String) {
    let sid = uuid::Uuid::new_v4().to_string();
    let mut body = Map::new();
    body.insert("config_name".into(), json!(config_name));
    body.insert("model_name".into(), json!(wire_name));
    body.insert("config_source".into(), json!(config_source));
    body.insert("conversation_id".into(), json!(sid));
    body.insert("session_id".into(), json!(sid));
    body.insert("stream".into(), json!(true));
    body.insert("messages".into(), Value::Array(messages));
    body.extend(extra.into_iter().filter(|(_, value)| !value.is_null()));
    super::convert::stabilize_tools(&mut body);
    (Value::Object(body), sid)
}

// --- SSE parsing -------------------------------------------------------------

#[derive(Debug)]
pub struct SseEvent {
    pub event: String,
    pub data: Value,
}

impl SseEvent {
    /// Read the original completion reason carried by a Trae `done` event.
    pub(super) fn raw_finish_reason(&self) -> Option<&str> {
        self.data.get("finish_reason").and_then(Value::as_str)
    }
}

/// Split an SSE byte stream into (event, data) pairs.
pub struct SseReader {
    buffer: Vec<u8>,
    /// Offset to resume the separator search from, so a long stream does not
    /// rescan the whole buffer after every chunk.
    scan: usize,
    finished: bool,
}

impl SseReader {
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            scan: 0,
            finished: false,
        }
    }

    /// Earliest blank-line separator at or after the resume offset.
    fn find_split(&self) -> Option<(usize, usize)> {
        let start = self.scan.min(self.buffer.len());
        let rest = &self.buffer[start..];
        // A single HTTP chunk can contain both LF and CRLF events. Split on
        // the first blank line, regardless of the following event's style.
        for (i, &byte) in rest.iter().enumerate() {
            if byte == b'\n' {
                let next = &rest[i + 1..];
                if next.starts_with(b"\n") {
                    return Some((start + i, 2));
                }
                if next.starts_with(b"\r\n") {
                    return Some((start + i, 3));
                }
            }
        }
        None
    }

    fn take_event(&mut self) -> Option<SseEvent> {
        loop {
            // Events are separated by a blank line.
            let Some((idx, sep)) = self.find_split() else {
                // Keep the last three bytes: a separator can straddle chunks.
                self.scan = self.buffer.len().saturating_sub(3);
                return None;
            };
            let text = String::from_utf8_lossy(&self.buffer[..idx]);
            let mut event = String::new();
            let mut data_lines = Vec::new();
            for line in text.lines() {
                let line = line.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("event:") {
                    event = rest.trim().to_string();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim());
                }
            }
            let has_data = !data_lines.is_empty();
            let payload = data_lines.join("\n");
            self.buffer.drain(..idx + sep);
            self.scan = 0;
            if !has_data {
                continue;
            }
            let data = serde_json::from_str(&payload).unwrap_or_else(|_| json!({"_raw": payload}));
            return Some(SseEvent { event, data });
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(ev) = self.take_event() {
            out.push(ev);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<SseEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        if !self.buffer.is_empty() && !self.buffer.ends_with(b"\n\n") {
            self.buffer.extend_from_slice(b"\n\n");
        }
        self.push(&[])
    }
}

impl Default for SseReader {
    fn default() -> Self {
        Self::new()
    }
}

/// Consume a Trae chat response, yielding parsed SSE events.
pub fn read_events(
    response: reqwest::Response,
) -> impl futures_util::Stream<Item = SseEvent> {
    let (tx, rx) = tokio::sync::mpsc::channel::<SseEvent>(64);
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut reader = SseReader::new();
        while let Some(chunk) = tokio::select! {
            _ = tx.closed() => return,
            next = stream.next() => next,
        } {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    // A dropped connection used to end the stream quietly, and
                    // the relay then handed the client a half answer as a
                    // finished one.
                    let _ = tx
                        .send(SseEvent {
                            event: "error".into(),
                            data: json!({"message": format!("读取上游流中断: {e}")}),
                        })
                        .await;
                    return;
                }
            };
            for ev in reader.push(&chunk) {
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        }
        for ev in reader.finish() {
            if tx.send(ev).await.is_err() {
                return;
            }
        }
    });
    futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}
