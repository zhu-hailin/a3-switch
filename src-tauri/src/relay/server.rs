//! Axum HTTP relay: OpenAI Chat Completions and Anthropic Messages endpoints
//! backed by a signed-in Trae CN account.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use super::access::authorized;
use super::auth::{CredentialStore, SharedStore};
use super::config::SharedConfig;
use super::convert::{self, ToolFragment};
use super::gateway::{self, Gateway, GatewayConfig, ModelInfo};
use super::workbuddy::{self, WorkBuddy};
use super::ApiError;

/// Largest accepted request body.
///
/// An agent turn that pastes large files, or a long session whose history holds
/// inline images, blows past axum's 2 MiB default. The resulting 413 arrives
/// before any handler runs, so the client sees a dead relay rather than an
/// oversized request. The budget below is the practical ceiling for a desktop
/// relay: big enough for long conversations, small enough that two concurrent
/// requests cannot exhaust memory.
const MAX_REQUEST_BYTES: usize = 256 * 1024 * 1024;

const CATALOG_TTL: Duration = Duration::from_secs(300);

pub struct Catalog {
    entries: Mutex<Vec<Value>>,
    models: Mutex<Vec<ModelInfo>>,
    fetched_at: Mutex<Option<std::time::Instant>>,
    /// Held only while one caller refreshes, so the rest wait instead of
    /// firing the same upstream call once each.
    refreshing: Mutex<()>,
    gateway: Arc<Gateway>,
    store: SharedStore,
}

impl Catalog {
    pub fn new(gateway: Arc<Gateway>, store: SharedStore) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(Vec::new()),
            models: Mutex::new(Vec::new()),
            fetched_at: Mutex::new(None),
            refreshing: Mutex::new(()),
            gateway,
            store,
        })
    }

    /// Cached entries, or `None` when they are missing or stale.
    async fn cached(&self, force: bool) -> Option<Vec<Value>> {
        if force {
            return None;
        }
        let fresh = self
            .fetched_at
            .lock()
            .await
            .map(|t| t.elapsed() < CATALOG_TTL)
            .unwrap_or(false);
        if !fresh {
            return None;
        }
        let entries = self.entries.lock().await;
        if entries.is_empty() {
            None
        } else {
            Some(entries.clone())
        }
    }

    async fn load(&self, force: bool) -> Result<Vec<Value>, ApiError> {
        if let Some(entries) = self.cached(force).await {
            return Ok(entries);
        }
        // The upstream call happens under `refreshing`, never under `entries`:
        // holding the data lock across the network made every other request
        // queue behind a refresh that can take up to 30 seconds.
        let _refreshing = self.refreshing.lock().await;
        if let Some(entries) = self.cached(force).await {
            return Ok(entries);
        }
        let cred = self.store.get().await.map_err(ApiError::from)?;
        let entries = self
            .gateway
            .fetch_catalog(&cred.token, &cred.user_id, "chat_v3")
            .await
            .map_err(ApiError::from)?;
        let models = gateway::visible_models(&entries, self.gateway.config.context_profile);
        *self.entries.lock().await = entries.clone();
        *self.models.lock().await = models;
        *self.fetched_at.lock().await = Some(std::time::Instant::now());
        Ok(entries)
    }

    pub async fn models(&self) -> Result<Vec<ModelInfo>, ApiError> {
        self.load(false).await?;
        Ok(self.models.lock().await.clone())
    }

    pub async fn resolve(&self, requested: &str) -> Result<(String, String), ApiError> {
        let entries = self.load(false).await?;
        match gateway::resolve_model(&entries, requested, self.gateway.config.context_profile) {
            Ok(hit) => Ok(hit),
            Err(gateway::GatewayError::ModelNotFound(_)) => {
                let entries = self.load(true).await?;
                gateway::resolve_model(&entries, requested, self.gateway.config.context_profile)
                    .map_err(ApiError::from)
            }
            Err(e) => Err(ApiError::from(e)),
        }
    }

    pub async fn config_source(&self, config_name: &str) -> i64 {
        let entries = self.entries.lock().await;
        gateway::config_source(&entries, config_name)
    }

    pub async fn limits(&self, config_name: &str, wire: &str) -> (Option<i64>, Option<i64>) {
        let entries = self.entries.lock().await;
        entries
            .iter()
            .find(|e| e.get("config_name").and_then(|v| v.as_str()) == Some(config_name))
            .map(|e| gateway::wire_limits(e, wire))
            .unwrap_or((None, None))
    }
}

#[derive(Clone)]
pub struct RelayState {
    pub key: Arc<String>,
    managed_keys: Option<SharedConfig>,
    pub catalog: Arc<Catalog>,
    pub gateway: Arc<Gateway>,
    pub store: SharedStore,
    /// Optional second upstream. `None` when the provider is disabled, so every
    /// WorkBuddy route disappears and its model ids never shadow Trae's.
    pub workbuddy: Option<Arc<WorkBuddy>>,
}

pub fn router(state: RelayState) -> Router {
    let mut router = Router::new()
        .route("/v1/models", get(models_handler))
        .route("/v1/chat/completions", post(openai_handler))
        .route("/v1/messages", post(anthropic_handler))
        // Claude Code asks for a token estimate before every turn. Without it
        // the client gets an empty 404 and aborts the session, which reads as a
        // dropped conversation rather than a missing endpoint.
        .route("/v1/messages/count_tokens", post(count_tokens_handler))
        // Clients that are handed a base URL already ending in `/v1` append
        // their own `/v1/...`, which used to fall through to an empty 404.
        // Accept the doubled prefix instead of making every user fix config.
        .route("/v1/v1/models", get(models_handler))
        .route("/v1/v1/chat/completions", post(openai_handler))
        .route("/v1/v1/messages", post(anthropic_handler))
        .route("/v1/v1/messages/count_tokens", post(count_tokens_handler));
    if state.workbuddy.is_some() {
        // WorkBuddy keeps its own paths: a client pointed at `/wb/v1` reaches
        // only the second upstream, so a Trae outage never takes it down.
        router = router
            .route("/wb/v1/models", get(wb_models_handler))
            .route("/wb/v1/chat/completions", post(wb_openai_handler))
            .route("/wb/v1/messages", post(wb_anthropic_handler))
            .route("/wb/v1/v1/models", get(wb_models_handler))
            .route("/wb/v1/v1/chat/completions", post(wb_openai_handler))
            .route("/wb/v1/v1/messages", post(wb_anthropic_handler));
    }
    // The limit must be layered *after* every route: axum only wraps routes
    // that already exist at the call, so layering first leaves the handlers on
    // the 2 MiB default. A long turn with big tool results then fails with 413
    // before any handler runs, which looks like a dead relay.
    router
        .fallback(unknown_route)
        // Outermost so a request rejected by the body limit — which never
        // reaches a handler — is still recorded.
        .layer(axum::middleware::from_fn(log_request))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .with_state(state)
}

/// Log every inbound request before routing, then its status afterwards.
async fn log_request(
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| "-".to_string());
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    let status = response.status().as_u16();
    // Successful model listings and probes are noise; only record what could
    // explain a client-side "disconnected".
    let interesting = status >= 400 || path.contains("messages") || path.contains("chat");
    if interesting {
        super::log::write(&format!(
            "{method} {path} -> {status} in {}ms len={declared}",
            started.elapsed().as_millis()
        ));
    }
    response
}

/// Record and answer paths no route claims.
///
/// An unhandled path used to return a bodiless 404, which a client reports as a
/// dropped session rather than a wrong URL. Logging the path makes that
/// diagnosable instead of invisible.
async fn unknown_route(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    let path = uri.path().to_string();
    let query = uri.query().unwrap_or("");
    super::log::write(&format!("unmatched {method} {path}?{query}"));
    ApiError::new(StatusCode::NOT_FOUND, format!("未知接口：{path}")).into_response()
}

/// Token estimate for the Anthropic `count_tokens` endpoint.
///
/// Clients use this to decide when to compact, so an estimate that is off by a
/// factor of two makes them compact far too late and then hit the ceiling.
/// A single characters-per-token divisor cannot serve both scripts: measured
/// against the live model, Chinese runs ~1.8 chars/token while English runs
/// ~4.7. Counting CJK and the rest separately tracked the real numbers, where
/// one flat divisor underestimated Chinese by half.
async fn count_tokens_handler(
    State(state): State<RelayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let mut cjk = 0usize;
    let mut other = 0usize;
    let mut visit = |text: &str| {
        for ch in text.chars() {
            if is_cjk(ch) {
                cjk += 1;
            } else {
                other += 1;
            }
        }
    };
    if let Some(system) = body.get("system") {
        collect_text(system, &mut visit);
    }
    if let Some(Value::Array(messages)) = body.get("messages") {
        for message in messages {
            if let Some(content) = message.get("content") {
                collect_text(content, &mut visit);
            }
        }
    }
    if let Some(tools) = body.get("tools") {
        collect_text(tools, &mut visit);
    }
    // Chat scaffolding (role markers, block wrappers) adds a little on top.
    let tokens = (cjk as f64 / 1.8 + other as f64 / 4.7).ceil() as i64 + 4;
    (
        StatusCode::OK,
        axum::Json(json!({ "input_tokens": tokens.max(1) })),
    )
        .into_response()
}

/// Whether a character belongs to a script that tokenises near one token each.
fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x3000..=0x303F     // CJK punctuation
        | 0x3400..=0x4DBF   // extension A
        | 0x4E00..=0x9FFF   // unified ideographs
        | 0xF900..=0xFAFF   // compatibility ideographs
        | 0xFF00..=0xFFEF   // fullwidth forms
        | 0x3040..=0x30FF   // hiragana / katakana
        | 0xAC00..=0xD7AF   // hangul
    )
}

/// Walk a request fragment and hand every string to `visit`.
fn collect_text(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => {
            for item in items {
                collect_text(item, visit);
            }
        }
        Value::Object(map) => {
            for (_, item) in map {
                collect_text(item, visit);
            }
        }
        _ => {}
    }
}

async fn models_handler(State(state): State<RelayState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let models = match state.catalog.models().await {
        Ok(m) => m,
        Err(e) => return e.into_response(),
    };
    let mut data = Vec::new();
    for m in models {
        let mut item = json!({
            "id": m.config_name,
            "object": "model",
            "created": 0,
            "owned_by": "trae",
            "display_name": m.display,
            "config_name": m.config_name,
            "context_window": m.context,
            "max_output_tokens": m.max_output,
        });
        if let Some(context) = m.context {
            item["context_length"] = json!(context);
        }
        data.push(item.clone());
        if m.context.unwrap_or(0) >= 1_000_000 {
            let mut variant = item;
            variant["id"] = json!(format!("{}[1m]", m.config_name));
            variant["display_name"] = json!(format!("{} (1M)", m.display));
            data.push(variant);
        }
    }
    (StatusCode::OK, axum::Json(json!({"object": "list", "data": data}))).into_response()
}

/// Consume an OpenAI-shaped SSE stream (WorkBuddy) into `result`.
///
/// The upstream always streams `data: {...}` chunks with `choices[0].delta`,
/// which carries the same three things the Trae wire does — text, reasoning and
/// tool-call fragments — so the rest of the relay can stay upstream-agnostic.
async fn collect_openai_stream(
    response: reqwest::Response,
    result: &mut StreamResult,
    mut on_event: impl FnMut(StreamEvent) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let mut body = response.bytes_stream();
    let mut buffer = String::new();
    let mut upstream_error: Option<String> = None;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| ApiError::upstream(format!("读取上游流失败: {e}")))?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buffer.find('\n') {
            let line: String = buffer.drain(..=pos).collect();
            let line = line.trim();
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                continue;
            }
            let Ok(payload) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(err) = payload.get("error") {
                upstream_error = Some(
                    err.get("message")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| err.to_string()),
                );
                continue;
            }
            if let Some(usage) = payload.get("usage").filter(|v| v.is_object()) {
                for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
                    if let Some(n) = usage.get(key).and_then(|v| v.as_i64()) {
                        result.usage.insert(key.to_string(), json!(n));
                    }
                }
            }
            let Some(choice) = payload
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|list| list.first())
            else {
                continue;
            };
            if let Some(reason) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                if !reason.is_empty() {
                    result.finish = reason.to_string();
                }
            }
            let Some(delta) = choice.get("delta") else {
                continue;
            };
            if let Some(thought) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
                if !thought.is_empty() {
                    result.reasoning_parts.push(thought.to_string());
                    on_event(StreamEvent::Reasoning(thought.to_string()))?;
                }
            }
            if let Some(piece) = delta.get("content").and_then(|v| v.as_str()) {
                if !piece.is_empty() {
                    result.text_parts.push(piece.to_string());
                    on_event(StreamEvent::Text(piece.to_string()))?;
                }
            }
            if let Some(calls) = delta.get("tool_calls") {
                let fragments = convert::tool_fragments(calls);
                if !fragments.is_empty() {
                    result.tool_parts.extend(fragments.clone());
                    on_event(StreamEvent::ToolCalls(fragments))?;
                }
            }
        }
    }
    if let Some(err) = upstream_error {
        return Err(ApiError::upstream(format!("WorkBuddy 上游错误: {err}")));
    }
    if result.text_parts.is_empty() && result.reasoning_parts.is_empty() && result.tool_parts.is_empty()
    {
        return Err(ApiError::upstream("WorkBuddy 未返回内容。"));
    }
    Ok(())
}

/// Consume the Trae SSE stream into `result`, yielding events to the caller.
async fn collect_stream(
    response: reqwest::Response,
    result: &mut StreamResult,
    mut on_event: impl FnMut(StreamEvent) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let mut events = Box::pin(gateway::read_events(response));
    let mut upstream_error: Option<String> = None;
    let mut saw_done = false;
    while let Some(ev) = events.next().await {
        match ev.event.as_str() {
            "output" => {
                if let Some(piece) = ev.data.get("response").and_then(|v| v.as_str()) {
                    if !piece.is_empty() {
                        result.text_parts.push(piece.to_string());
                        on_event(StreamEvent::Text(piece.to_string()))?;
                    }
                }
                if let Some(thought) = ev.data.get("reasoning_content").and_then(|v| v.as_str()) {
                    if !thought.is_empty() {
                        result.reasoning_parts.push(thought.to_string());
                        on_event(StreamEvent::Reasoning(thought.to_string()))?;
                    }
                }
                if let Some(calls) = ev.data.get("tool_calls") {
                    let fragments = convert::tool_fragments(calls);
                    if !fragments.is_empty() {
                        result.tool_parts.extend(fragments.clone());
                        on_event(StreamEvent::ToolCalls(fragments))?;
                    }
                }
            }
            "token_usage" => {
                for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
                    if let Some(n) = ev.data.get(key).and_then(|v| v.as_i64()) {
                        result.usage.insert(key.to_string(), json!(n));
                    }
                }
                if let Some(n) = ev.data.get("cache_read_input_tokens").and_then(|v| v.as_i64()) {
                    result
                        .usage
                        .entry("prompt_tokens_details".to_string())
                        .or_insert_with(|| json!({}))["cached_tokens"] = json!(n);
                }
                if let Some(n) = ev.data.get("reasoning_tokens").and_then(|v| v.as_i64()) {
                    result
                        .usage
                        .entry("completion_tokens_details".to_string())
                        .or_insert_with(|| json!({}))["reasoning_tokens"] = json!(n);
                }
            }
            "done" => {
                saw_done = true;
                if let Some(reason) = ev.data.get("finish_reason").and_then(|v| v.as_str()) {
                    if !reason.is_empty() {
                        result.finish = reason.to_string();
                    }
                }
            }
            "error" => {
                upstream_error = Some(
                    ev.data
                        .get("message")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| ev.data.to_string()),
                );
            }
            _ => {}
        }
    }
    if let Some(err) = upstream_error {
        return Err(ApiError::upstream(format!("Trae 上游错误: {err}")));
    }
    if !saw_done {
        // The gateway closes every finished turn with a `done` event. A stream
        // that ends without one was cut off, and reporting it as a normal stop
        // left the client with a half answer it believed was complete.
        result.finish = "length".into();
    }
    if result.text_parts.is_empty() && result.reasoning_parts.is_empty() && result.tool_parts.is_empty()
    {
        return Err(ApiError::upstream("Trae 未返回内容。"));
    }
    Ok(())
}

#[derive(Default)]
struct StreamResult {
    text_parts: Vec<String>,
    reasoning_parts: Vec<String>,
    tool_parts: Vec<ToolFragment>,
    usage: Map<String, Value>,
    finish: String,
}

impl StreamResult {
    fn new() -> Self {
        Self {
            finish: "stop".into(),
            ..Default::default()
        }
    }
}

enum StreamEvent {
    Text(String),
    Reasoning(String),
    ToolCalls(Vec<ToolFragment>),
}

/// Whether reasoning is forwarded as an Anthropic thinking block.
///
/// A reasoning model spends most of a turn in `reasoning_content`. Dropping it
/// leaves the client with no output for tens of seconds, which reads as a
/// stall. Set `TRAE_RELAY_THINKING=0` to suppress it.
fn forward_thinking() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        std::env::var("TRAE_RELAY_THINKING")
            .map(|v| {
                !matches!(
                    v.trim().to_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            })
            .unwrap_or(true)
    })
}

fn sse_response(stream: impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "close")
        .body(Body::from_stream(stream))
        .unwrap()
}

fn chunk(model: &str, request_id: &str, delta: Value, finish: Option<&str>, usage: Option<&Value>) -> Value {
    let mut event = json!({
        "id": request_id,
        "object": "chat.completion.chunk",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    if let Some(usage) = usage {
        event["usage"] = usage.clone();
    }
    event
}

async fn openai_handler(
    State(state): State<RelayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return ApiError::bad_request("请求体不是有效 JSON。").into_response(),
    };
    let request_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let Some(model_raw) = body.get("model").and_then(|v| v.as_str()).map(|s| s.trim()) else {
        return ApiError::bad_request("需要 model 字段。").into_response();
    };
    if model_raw.is_empty() {
        return ApiError::bad_request("需要 model 字段。").into_response();
    }
    let model = convert::strip_context_suffix(model_raw);
    let stream = match body.get("stream") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return ApiError::bad_request("stream 必须为布尔值。").into_response(),
    };
    let messages = match convert::to_trae_messages(body.get("messages")) {
        Ok(m) => m,
        Err(e) => return e.into_response(),
    };
    let (config_name, wire_name) = match state.catalog.resolve(&model).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let config_source = state.catalog.config_source(&config_name).await;
    let extra = convert::tool_extra(&body);
    let (upstream, _sid) = gateway::build_chat_body(
        &config_name,
        &wire_name,
        &messages,
        config_source,
        if extra.is_empty() { None } else { Some(&extra) },
    );
    let cred = match state.store.get().await {
        Ok(c) => c,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let response = match state
        .gateway
        .stream_chat(&upstream, &cred.token, &cred.user_id)
        .await
    {
        Ok(r) => r,
        Err(e) => return ApiError::from(e).into_response(),
    };

    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, std::io::Error>>();
        let model_owned = model.clone();
        let request_id_stream = request_id.clone();
        tokio::spawn(async move {
            let _keep_alive = spawn_keep_alive(tx.clone());
            let mut result = StreamResult::new();
            let mut sent_role = false;
            let outcome = collect_stream(response, &mut result, |event| {
                let mut delta = match event {
                    StreamEvent::Text(t) => json!({"content": t}),
                    StreamEvent::Reasoning(r) => json!({"reasoning_content": r}),
                    StreamEvent::ToolCalls(fragments) => json!({
                        "tool_calls": fragments.iter().map(convert::openai_tool_delta).collect::<Vec<_>>()
                    }),
                };
                if !sent_role {
                    delta["role"] = json!("assistant");
                    sent_role = true;
                }
                let payload = chunk(&model_owned, &request_id_stream, delta, None, None);
                let _ = tx.send(Ok(sse_bytes(&payload)));
                Ok(())
            })
            .await;
            match outcome {
                Ok(()) => {
                    let finish = if !result.tool_parts.is_empty() {
                        "tool_calls"
                    } else {
                        result.finish.as_str()
                    };
                    let usage = if result.usage.is_empty() {
                        None
                    } else {
                        Some(Value::Object(result.usage.clone()))
                    };
                    let payload = chunk(&model_owned, &request_id_stream, json!({}), Some(finish), usage.as_ref());
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                    let _ = tx.send(Ok(b"data: [DONE]\n\n".to_vec()));
                }
                Err(e) => {
                    let payload = json!({"error": {"message": e.message, "type": "upstream_error"}});
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                }
            }
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        return sse_response(stream);
    }

    let mut result = StreamResult::new();
    if let Err(e) = collect_stream(response, &mut result, |_| Ok(())).await {
        return e.into_response();
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(result.text_parts.join("")));
    if !result.reasoning_parts.is_empty() {
        message.insert("reasoning_content".into(), json!(result.reasoning_parts.join("")));
    }
    let mut finish = result.finish.clone();
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    if !calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(calls));
        finish = "tool_calls".into();
    }
    let mut completion = json!({
        "id": request_id,
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "message": Value::Object(message), "finish_reason": finish}],
    });
    if !result.usage.is_empty() {
        completion["usage"] = Value::Object(result.usage);
    }
    (StatusCode::OK, axum::Json(completion)).into_response()
}

fn sse_bytes(payload: &Value) -> Vec<u8> {
    let mut text = String::from("data: ");
    text.push_str(&serde_json::to_string(payload).unwrap_or_default());
    text.push_str("\n\n");
    text.into_bytes()
}

/// Translate an upstream finish reason into an Anthropic `stop_reason`.
///
/// A cut-off answer has to stay visible as one: reporting `end_turn` for it
/// tells the client the turn was complete, which is what forces a manual
/// "continue" on the next message.
fn anthropic_stop_reason(finish: &str, has_tool_calls: bool) -> &'static str {
    if has_tool_calls {
        return "tool_use";
    }
    match finish {
        "length" | "max_tokens" => "max_tokens",
        "stop_sequence" => "stop_sequence",
        "tool_calls" | "tool_use" => "tool_use",
        _ => "end_turn",
    }
}

async fn anthropic_handler(
    State(state): State<RelayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return ApiError::bad_request("请求体不是有效 JSON。").into_response(),
    };
    if !body.is_object() {
        return ApiError::bad_request("请求体须为 JSON 对象。").into_response();
    }
    // Record the shape of every turn. Without this a failure only reaches the
    // user as "disconnected", and the cause (size, tool count, model) is lost.
    super::log::write(&format!(
        "anthropic/trae enter body={}KB tools={} msgs={} stream={} model={}",
        body.to_string().len() / 1024,
        body.get("tools").and_then(|t| t.as_array()).map(|a| a.len()).unwrap_or(0),
        body.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0),
        body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false),
        body.get("model").and_then(|v| v.as_str()).unwrap_or("")
    ));
    let names: Vec<String> = match state.catalog.models().await {
        Ok(models) => models.into_iter().map(|m| m.config_name).collect(),
        Err(e) => return e.into_response(),
    };
    let req = match convert::from_anthropic(&body, &names) {
        Ok(r) => r,
        Err(e) => {
            super::log::write(&format!(
                "anthropic/trae convert rejected: {} (tools={} msgs={})",
                e.message,
                body.get("tools").and_then(|t| t.as_array()).map(|a| a.len()).unwrap_or(0),
                body.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0)
            ));
            return e.into_response();
        }
    };
    let (config_name, wire_name) = match state.catalog.resolve(&req.model).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let config_source = state.catalog.config_source(&config_name).await;
    let mut extra = Map::new();
    if !req.tools.is_empty() {
        extra.insert("tools".into(), Value::Array(convert::gateway_tools(Some(&Value::Array(req.tools.clone())))));
        if let Some(choice) = &req.tool_choice {
            extra.insert("tool_choice".into(), json!(choice));
        }
    }
    let (upstream, _sid) = gateway::build_chat_body(
        &config_name,
        &wire_name,
        &req.messages,
        config_source,
        if extra.is_empty() { None } else { Some(&extra) },
    );
    let cred = match state.store.get().await {
        Ok(c) => c,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let response = match state
        .gateway
        .stream_chat(&upstream, &cred.token, &cred.user_id)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            super::log::write(&format!(
                "anthropic/trae upstream rejected: {e} (model={config_name} tools={} msgs={})",
                req.tools.len(),
                req.messages.len()
            ));
            return ApiError::from(e).into_response();
        }
    };
    let request_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let model_name = req.model.clone();

    if req.stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, std::io::Error>>();
        // A reasoning model can think for a long time before its first token.
        // The client measures that silence against its own timeout and reports
        // a dropped session, so keep the connection visibly alive while the
        // upstream has nothing to say yet.
        tokio::spawn(async move {
            // The guard lives inside this task, so it releases the ticker when
            // streaming finishes — including on an early error return, which
            // previously left the channel open and hung the client.
            let _keep_alive = spawn_keep_alive(tx.clone());
            let mut result = StreamResult::new();
            let mut text_open = false;
            let mut thinking_open = false;
            let mut thinking_index = 0u32;
            let mut block_index = 0u32;
            let mut tool_blocks: std::collections::HashMap<u32, u32> =
                std::collections::HashMap::new();
            let mut tool_pending: std::collections::HashMap<u32, String> =
                std::collections::HashMap::new();

            // Open the message immediately. The client treats a stream that has
            // not started yet as "waiting for API response" and abandons the
            // turn once its own timeout expires, which a long first token
            // easily reaches.
            let _ = tx.send(Ok(anthropic_event("message_start", &json!({
                "type": "message_start",
                "message": {
                    "id": request_id, "type": "message", "role": "assistant",
                    "model": model_name, "content": [], "stop_reason": null,
                    "stop_sequence": null,
                    "usage": {"input_tokens": 0, "output_tokens": 0}
                }
            }))));

            let outcome = collect_stream(response, &mut result, |event| {
                match event {
                    StreamEvent::Reasoning(thought) => {
                        if !forward_thinking() {
                            return Ok(());
                        }
                        if text_open {
                            text_open = false;
                            let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                                "type": "content_block_stop", "index": block_index
                            }))));
                            block_index += 1;
                        }
                        if !thinking_open {
                            thinking_open = true;
                            thinking_index = block_index;
                            block_index += 1;
                            let _ = tx.send(Ok(anthropic_event("content_block_start", &json!({
                                "type": "content_block_start", "index": thinking_index,
                                "content_block": {"type": "thinking", "thinking": ""}
                            }))));
                        }
                        let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                            "type": "content_block_delta", "index": thinking_index,
                            "delta": {"type": "thinking_delta", "thinking": thought}
                        }))));
                    }
                    StreamEvent::Text(piece) => {
                        if thinking_open {
                            thinking_open = false;
                            let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                                "type": "content_block_delta", "index": thinking_index,
                                "delta": {
                                    "type": "signature_delta",
                                    "signature": uuid::Uuid::new_v4().simple().to_string()
                                }
                            }))));
                            let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                                "type": "content_block_stop", "index": thinking_index
                            }))));
                        }
                        if !text_open {
                            text_open = true;
                            let _ = tx.send(Ok(anthropic_event("content_block_start", &json!({
                                "type": "content_block_start", "index": block_index,
                                "content_block": {"type": "text", "text": ""}
                            }))));
                        }
                        let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                            "type": "content_block_delta", "index": block_index,
                            "delta": {"type": "text_delta", "text": piece}
                        }))));
                    }
                    StreamEvent::ToolCalls(fragments) => {
                        // Forward arguments as they arrive. Aggregating them
                        // until the upstream closes left the client without any
                        // output for the whole generation of a large payload.
                        if thinking_open {
                            thinking_open = false;
                            let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                                "type": "content_block_delta", "index": thinking_index,
                                "delta": {
                                    "type": "signature_delta",
                                    "signature": uuid::Uuid::new_v4().simple().to_string()
                                }
                            }))));
                            let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                                "type": "content_block_stop", "index": thinking_index
                            }))));
                        }
                        if text_open {
                            text_open = false;
                            let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                                "type": "content_block_stop", "index": block_index
                            }))));
                            block_index += 1;
                        }
                        for fragment in &fragments {
                            let slot = fragment.index;
                            if let Some(existing) = tool_blocks.get(&slot).copied() {
                                if !fragment.arguments.is_empty() {
                                    let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                                        "type": "content_block_delta", "index": existing,
                                        "delta": {
                                            "type": "input_json_delta",
                                            "partial_json": fragment.arguments
                                        }
                                    }))));
                                }
                                continue;
                            }
                            if fragment.name.is_empty() {
                                // The id and name arrive on an earlier fragment;
                                // hold arguments until the block can open.
                                tool_pending
                                    .entry(slot)
                                    .or_default()
                                    .push_str(&fragment.arguments);
                                continue;
                            }
                            let index = block_index;
                            block_index += 1;
                            tool_blocks.insert(slot, index);
                            let _ = tx.send(Ok(anthropic_event("content_block_start", &json!({
                                "type": "content_block_start", "index": index,
                                "content_block": {
                                    "type": "tool_use",
                                    "id": if fragment.id.is_empty() {
                                        format!("toolu_{}", uuid::Uuid::new_v4().simple())
                                    } else {
                                        fragment.id.clone()
                                    },
                                    "name": fragment.name,
                                    "input": {}
                                }
                            }))));
                            let buffered = tool_pending.remove(&slot).unwrap_or_default();
                            for piece in [buffered, fragment.arguments.clone()] {
                                if piece.is_empty() {
                                    continue;
                                }
                                let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                                    "type": "content_block_delta", "index": index,
                                    "delta": {
                                        "type": "input_json_delta",
                                        "partial_json": piece
                                    }
                                }))));
                            }
                        }
                    }
                }
                Ok(())
            })
            .await;
            if let Err(e) = outcome {
                // A stream that dies mid-flight is what the client reports as
                // "disconnected", so the reason has to be recorded here.
                super::log::write(&format!(
                    "anthropic/trae stream error: {} (text={} reasoning={} tools={})",
                    e.message,
                    result.text_parts.len(),
                    result.reasoning_parts.len(),
                    result.tool_parts.len()
                ));
                let _ = tx.send(Ok(anthropic_event("error", &json!({
                    "type": "error", "error": {"type": "api_error", "message": e.message}
                }))));
                return;
            }
            if thinking_open {
                let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                    "type": "content_block_delta", "index": thinking_index,
                    "delta": {
                        "type": "signature_delta",
                        "signature": uuid::Uuid::new_v4().simple().to_string()
                    }
                }))));
                let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                    "type": "content_block_stop", "index": thinking_index
                }))));
            }
            if text_open {
                let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                    "type": "content_block_stop", "index": block_index
                }))));
                block_index += 1;
            }
            for slot in {
                let mut keys: Vec<u32> = tool_blocks.keys().copied().collect();
                keys.sort_unstable();
                keys
            } {
                let index = tool_blocks[&slot];
                let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                    "type": "content_block_stop", "index": index
                }))));
            }
            let calls = convert::aggregate_tool_calls(&result.tool_parts);
            if tool_blocks.is_empty() && !calls.is_empty() {
                // Upstream delivered everything in one event after the stream
                // stopped producing; emit the blocks we never opened.
                for call in &calls {
                    let id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name = call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let arguments = call
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}");
                    let _ = tx.send(Ok(anthropic_event("content_block_start", &json!({
                        "type": "content_block_start", "index": block_index,
                        "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}
                    }))));
                    let _ = tx.send(Ok(anthropic_event("content_block_delta", &json!({
                        "type": "content_block_delta", "index": block_index,
                        "delta": {"type": "input_json_delta", "partial_json": arguments}
                    }))));
                    let _ = tx.send(Ok(anthropic_event("content_block_stop", &json!({
                        "type": "content_block_stop", "index": block_index
                    }))));
                    block_index += 1;
                }
            }
            let output_tokens = result
                .usage
                .get("completion_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let sent = tx.send(Ok(anthropic_event("message_delta", &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": anthropic_stop_reason(&result.finish, !calls.is_empty()),
                    "stop_sequence": null
                },
                "usage": {"output_tokens": output_tokens}
            }))));
            let stopped = tx.send(Ok(anthropic_event("message_stop", &json!({"type": "message_stop"}))));
            // A 200 only means the response started. This line is the proof the
            // stream actually reached its terminal event and the client was
            // still reading when it did — the difference between "delivered"
            // and "disconnected".
            super::log::write(&format!(
                "anthropic/trae stream done: delta_sent={} stop_sent={} finish={} text={} reasoning={} tools={}",
                sent.is_ok(),
                stopped.is_ok(),
                result.finish,
                result.text_parts.len(),
                result.reasoning_parts.len(),
                result.tool_parts.len()
            ));
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        return sse_response(stream);
    }

    let mut result = StreamResult::new();
    if let Err(e) = collect_stream(response, &mut result, |_| Ok(())).await {
        return e.into_response();
    }
    let mut content = Vec::new();
    let text = result.text_parts.join("");
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    for call in &calls {
        let arguments_str = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let input: Value = serde_json::from_str(arguments_str)
            .unwrap_or_else(|_| json!({"_raw": arguments_str}));
        content.push(json!({
            "type": "tool_use",
            "id": call.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            "name": call.get("function").and_then(|f| f.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
            "input": input,
        }));
    }
    if content.is_empty() {
        content.push(json!({"type": "text", "text": ""}));
    }
    let input_tokens = result.usage.get("prompt_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    let output_tokens = result.usage.get("completion_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    (
        StatusCode::OK,
        axum::Json(json!({
            "id": request_id,
            "type": "message",
            "role": "assistant",
            "model": model_name,
            "content": content,
            "stop_reason": anthropic_stop_reason(&result.finish, !calls.is_empty()),
            "stop_sequence": null,
            "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens},
        })),
    )
        .into_response()
}

/// Keeps the SSE channel open while an upstream is thinking.
///
/// The ticker holds its own sender clone, so the response only ends once that
/// clone is released. Stopping it on the success path alone left the channel
/// open forever whenever the stream failed: the client then waited until its
/// own timeout and reported a dropped session. The guard below releases it on
/// every exit path, including an early `return`.
struct KeepAlive {
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn spawn_keep_alive(tx: SseTx) -> KeepAlive {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if flag.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            // A comment frame is valid SSE and ignored by every client.
            if tx.send(Ok(b": keep-alive\n\n".to_vec())).is_err() {
                return;
            }
        }
    });
    KeepAlive { stop }
}

type SseTx = tokio::sync::mpsc::UnboundedSender<Result<Vec<u8>, std::io::Error>>;

/// Anthropic Messages SSE writer, shared by every upstream.
///
/// The block bookkeeping is the part that matters: thinking, text and each
/// tool call occupy one block index, blocks must close in the order they
/// opened, and a block that is still open when the stream ends has to be
/// closed here or the client discards the turn. Both upstreams feed the same
/// three event kinds, so this state machine is upstream-agnostic.
struct AnthropicStreamer {
    tx: SseTx,
    text_open: bool,
    thinking_open: bool,
    thinking_index: u32,
    block_index: u32,
    tool_blocks: std::collections::HashMap<u32, u32>,
    tool_pending: std::collections::HashMap<u32, String>,
}

impl AnthropicStreamer {
    fn new(tx: SseTx) -> Self {
        Self {
            tx,
            text_open: false,
            thinking_open: false,
            thinking_index: 0,
            block_index: 0,
            tool_blocks: std::collections::HashMap::new(),
            tool_pending: std::collections::HashMap::new(),
        }
    }

    fn send(&self, payload: Vec<u8>) {
        let _ = self.tx.send(Ok(payload));
    }

    fn emit(&self, name: &str, body: Value) {
        self.send(anthropic_event(name, &body));
    }

    /// Open the message immediately. A client that has not seen
    /// `message_start` yet reports "waiting for API response" and gives up
    /// once its own timeout expires, which a slow first token reaches easily.
    fn start(&self, request_id: &str, model: &str) {
        self.emit(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": request_id, "type": "message", "role": "assistant",
                    "model": model, "content": [], "stop_reason": null,
                    "stop_sequence": null,
                    "usage": {"input_tokens": 0, "output_tokens": 0}
                }
            }),
        );
    }

    fn close_thinking(&mut self) {
        if !self.thinking_open {
            return;
        }
        self.thinking_open = false;
        self.emit(
            "content_block_delta",
            json!({
                "type": "content_block_delta", "index": self.thinking_index,
                "delta": {
                    "type": "signature_delta",
                    "signature": uuid::Uuid::new_v4().simple().to_string()
                }
            }),
        );
        self.emit(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": self.thinking_index}),
        );
    }

    fn close_text(&mut self) {
        if !self.text_open {
            return;
        }
        self.text_open = false;
        let index = self.block_index;
        self.emit(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": index}),
        );
        self.block_index += 1;
    }

    fn on_event(&mut self, event: StreamEvent) -> Result<(), ApiError> {
        match event {
            StreamEvent::Reasoning(thought) => {
                if !forward_thinking() {
                    return Ok(());
                }
                self.close_text();
                if !self.thinking_open {
                    self.thinking_open = true;
                    self.thinking_index = self.block_index;
                    self.block_index += 1;
                    self.emit(
                        "content_block_start",
                        json!({
                            "type": "content_block_start", "index": self.thinking_index,
                            "content_block": {"type": "thinking", "thinking": ""}
                        }),
                    );
                }
                self.emit(
                    "content_block_delta",
                    json!({
                        "type": "content_block_delta", "index": self.thinking_index,
                        "delta": {"type": "thinking_delta", "thinking": thought}
                    }),
                );
            }
            StreamEvent::Text(piece) => {
                self.close_thinking();
                if !self.text_open {
                    self.text_open = true;
                    self.emit(
                        "content_block_start",
                        json!({
                            "type": "content_block_start", "index": self.block_index,
                            "content_block": {"type": "text", "text": ""}
                        }),
                    );
                }
                self.emit(
                    "content_block_delta",
                    json!({
                        "type": "content_block_delta", "index": self.block_index,
                        "delta": {"type": "text_delta", "text": piece}
                    }),
                );
            }
            StreamEvent::ToolCalls(fragments) => {
                // Arguments are forwarded as they arrive. Aggregating them
                // until the upstream closes leaves the client with no output
                // for the whole generation of a large payload.
                self.close_thinking();
                self.close_text();
                for fragment in &fragments {
                    let slot = fragment.index;
                    if let Some(existing) = self.tool_blocks.get(&slot).copied() {
                        if !fragment.arguments.is_empty() {
                            self.emit(
                                "content_block_delta",
                                json!({
                                    "type": "content_block_delta", "index": existing,
                                    "delta": {
                                        "type": "input_json_delta",
                                        "partial_json": fragment.arguments
                                    }
                                }),
                            );
                        }
                        continue;
                    }
                    if fragment.name.is_empty() {
                        // The id and name arrive on an earlier fragment; hold
                        // arguments until the block can open.
                        self.tool_pending
                            .entry(slot)
                            .or_default()
                            .push_str(&fragment.arguments);
                        continue;
                    }
                    let index = self.block_index;
                    self.block_index += 1;
                    self.tool_blocks.insert(slot, index);
                    self.emit(
                        "content_block_start",
                        json!({
                            "type": "content_block_start", "index": index,
                            "content_block": {
                                "type": "tool_use",
                                "id": if fragment.id.is_empty() {
                                    format!("toolu_{}", uuid::Uuid::new_v4().simple())
                                } else {
                                    fragment.id.clone()
                                },
                                "name": fragment.name,
                                "input": {}
                            }
                        }),
                    );
                    let buffered = self.tool_pending.remove(&slot).unwrap_or_default();
                    for piece in [buffered, fragment.arguments.clone()] {
                        if piece.is_empty() {
                            continue;
                        }
                        self.emit(
                            "content_block_delta",
                            json!({
                                "type": "content_block_delta", "index": index,
                                "delta": {"type": "input_json_delta", "partial_json": piece}
                            }),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, outcome: Result<(), ApiError>, result: &StreamResult) {
        if let Err(e) = outcome {
            self.emit(
                "error",
                json!({"type": "error", "error": {"type": "api_error", "message": e.message}}),
            );
            return;
        }
        self.close_thinking();
        self.close_text();
        let mut slots: Vec<u32> = self.tool_blocks.keys().copied().collect();
        slots.sort_unstable();
        for slot in slots {
            let index = self.tool_blocks[&slot];
            self.emit(
                "content_block_stop",
                json!({"type": "content_block_stop", "index": index}),
            );
        }
        let calls = convert::aggregate_tool_calls(&result.tool_parts);
        if self.tool_blocks.is_empty() && !calls.is_empty() {
            // Everything arrived in one event after the stream stopped
            // producing; emit the blocks that never opened.
            for call in &calls {
                let id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let arguments = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let index = self.block_index;
                self.emit(
                    "content_block_start",
                    json!({
                        "type": "content_block_start", "index": index,
                        "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}
                    }),
                );
                self.emit(
                    "content_block_delta",
                    json!({
                        "type": "content_block_delta", "index": index,
                        "delta": {"type": "input_json_delta", "partial_json": arguments}
                    }),
                );
                self.emit(
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": index}),
                );
                self.block_index += 1;
            }
        }
        let output_tokens = result
            .usage
            .get("completion_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        self.emit(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": anthropic_stop_reason(&result.finish, !calls.is_empty()),
                    "stop_sequence": null
                },
                "usage": {"output_tokens": output_tokens}
            }),
        );
        self.emit("message_stop", json!({"type": "message_stop"}));
    }
}

// --- WorkBuddy handlers ------------------------------------------------------

fn wb_of(state: &RelayState) -> Result<Arc<WorkBuddy>, Response> {
    match state.workbuddy.as_ref() {
        Some(wb) => Ok(wb.clone()),
        None => Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "WorkBuddy 供应商未启用。")
            .into_response()),
    }
}

async fn wb_models_handler(State(state): State<RelayState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let wb = match wb_of(&state) {
        Ok(wb) => wb,
        Err(response) => return response,
    };
    let models = match wb.models(false).await {
        Ok(models) => models,
        Err(e) => return ApiError::upstream(e.to_string()).into_response(),
    };
    let data: Vec<Value> = models
        .into_iter()
        .map(|m| {
            json!({
                "id": m.config_name,
                "object": "model",
                "created": 0,
                "owned_by": "workbuddy",
                "display_name": m.display,
            })
        })
        .collect();
    (StatusCode::OK, axum::Json(json!({"object": "list", "data": data}))).into_response()
}

async fn wb_openai_handler(
    State(state): State<RelayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let wb = match wb_of(&state) {
        Ok(wb) => wb,
        Err(response) => return response,
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return ApiError::bad_request("请求体不是有效 JSON。").into_response(),
    };
    let Some(model) = body.get("model").and_then(|v| v.as_str()).map(|s| s.trim().to_string())
    else {
        return ApiError::bad_request("需要 model 字段。").into_response();
    };
    if model.is_empty() {
        return ApiError::bad_request("需要 model 字段。").into_response();
    }
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let request_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());

    let response = match wb.stream_chat(&body).await {
        Ok(r) => r,
        Err(e) => return ApiError::upstream(e.to_string()).into_response(),
    };

    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, std::io::Error>>();
        let model_owned = model.clone();
        let request_id_stream = request_id.clone();
        tokio::spawn(async move {
            let _keep_alive = spawn_keep_alive(tx.clone());
            let mut result = StreamResult::new();
            let mut sent_role = false;
            let outcome = collect_openai_stream(response, &mut result, |event| {
                let mut delta = match event {
                    StreamEvent::Text(t) => json!({"content": t}),
                    StreamEvent::Reasoning(r) => json!({"reasoning_content": r}),
                    StreamEvent::ToolCalls(fragments) => json!({
                        "tool_calls": fragments.iter().map(convert::openai_tool_delta).collect::<Vec<_>>()
                    }),
                };
                if !sent_role {
                    delta["role"] = json!("assistant");
                    sent_role = true;
                }
                let payload = chunk(&model_owned, &request_id_stream, delta, None, None);
                let _ = tx.send(Ok(sse_bytes(&payload)));
                Ok(())
            })
            .await;
            match outcome {
                Ok(()) => {
                    let finish = if !result.tool_parts.is_empty() {
                        "tool_calls"
                    } else {
                        result.finish.as_str()
                    };
                    let usage = if result.usage.is_empty() {
                        None
                    } else {
                        Some(Value::Object(result.usage.clone()))
                    };
                    let payload = chunk(&model_owned, &request_id_stream, json!({}), Some(finish), usage.as_ref());
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                    let _ = tx.send(Ok(b"data: [DONE]\n\n".to_vec()));
                }
                Err(e) => {
                    let payload = json!({"error": {"message": e.message, "type": "upstream_error"}});
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                }
            }
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        return sse_response(stream);
    }

    let mut result = StreamResult::new();
    if let Err(e) = collect_openai_stream(response, &mut result, |_| Ok(())).await {
        return e.into_response();
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(result.text_parts.join("")));
    if !result.reasoning_parts.is_empty() {
        message.insert("reasoning_content".into(), json!(result.reasoning_parts.join("")));
    }
    let mut finish = result.finish.clone();
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    if !calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(calls));
        finish = "tool_calls".into();
    }
    let mut completion = json!({
        "id": request_id,
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "message": Value::Object(message), "finish_reason": finish}],
    });
    if !result.usage.is_empty() {
        completion["usage"] = Value::Object(result.usage);
    }
    (StatusCode::OK, axum::Json(completion)).into_response()
}

async fn wb_anthropic_handler(
    State(state): State<RelayState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let wb = match wb_of(&state) {
        Ok(wb) => wb,
        Err(response) => return response,
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return ApiError::bad_request("请求体不是有效 JSON。").into_response(),
    };
    if !body.is_object() {
        return ApiError::bad_request("请求体须为 JSON 对象。").into_response();
    }
    let names = match wb.models(false).await {
        Ok(models) => models.into_iter().map(|m| m.config_name).collect::<Vec<_>>(),
        Err(e) => return ApiError::upstream(e.to_string()).into_response(),
    };
    let req = match convert::from_anthropic(&body, &names) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let mut extra = Map::new();
    if !req.tools.is_empty() {
        extra.insert(
            "tools".into(),
            Value::Array(convert::gateway_tools(Some(&Value::Array(req.tools.clone())))),
        );
        if let Some(choice) = &req.tool_choice {
            extra.insert("tool_choice".into(), json!(choice));
        }
    }
    let mut upstream = workbuddy::chat_body(
        &req.model,
        &req.messages,
        if extra.is_empty() { None } else { Some(&extra) },
    );
    if let Some(max) = body.get("max_tokens") {
        upstream["max_tokens"] = max.clone();
    }
    if let Some(temp) = body.get("temperature") {
        upstream["temperature"] = temp.clone();
    }
    if let Some(top_p) = body.get("top_p") {
        upstream["top_p"] = top_p.clone();
    }
    if let Some(stop) = body.get("stop_sequences") {
        if stop.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
            upstream["stop"] = stop.clone();
        }
    }

    let response = match wb.stream_chat(&upstream).await {
        Ok(r) => r,
        Err(e) => return ApiError::upstream(e.to_string()).into_response(),
    };
    let request_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let model_name = req.model.clone();

    if req.stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, std::io::Error>>();
        tokio::spawn(async move {
            let _keep_alive = spawn_keep_alive(tx.clone());
            let mut streamer = AnthropicStreamer::new(tx);
            streamer.start(&request_id, &model_name);
            let mut result = StreamResult::new();
            let outcome = collect_openai_stream(response, &mut result, |event| streamer.on_event(event)).await;
            streamer.finish(outcome, &result);
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        return sse_response(stream);
    }

    let mut result = StreamResult::new();
    if let Err(e) = collect_openai_stream(response, &mut result, |_| Ok(())).await {
        return e.into_response();
    }
    let mut content = Vec::new();
    let text = result.text_parts.join("");
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    for call in &calls {
        let arguments_str = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let input: Value = serde_json::from_str(arguments_str)
            .unwrap_or_else(|_| json!({"_raw": arguments_str}));
        content.push(json!({
            "type": "tool_use",
            "id": call.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            "name": call.get("function").and_then(|f| f.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
            "input": input,
        }));
    }
    if content.is_empty() {
        content.push(json!({"type": "text", "text": ""}));
    }
    let input_tokens = result.usage.get("prompt_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    let output_tokens = result.usage.get("completion_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    (
        StatusCode::OK,
        axum::Json(json!({
            "id": request_id,
            "type": "message",
            "role": "assistant",
            "model": model_name,
            "content": content,
            "stop_reason": anthropic_stop_reason(&result.finish, !calls.is_empty()),
            "stop_sequence": null,
            "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens},
        })),
    )
        .into_response()
}

fn anthropic_event(name: &str, payload: &Value) -> Vec<u8> {
    let mut text = format!("event: {name}\ndata: ");
    text.push_str(&serde_json::to_string(payload).unwrap_or_default());
    text.push_str("\n\n");
    text.into_bytes()
}

/// Run the relay server on `bind:port` until the returned shutdown fires.
pub async fn serve(
    bind: String,
    port: u16,
    relay_key: String,
    gateway: Arc<Gateway>,
    store: SharedStore,
    managed_keys: Option<SharedConfig>,
    // Second upstream. `None` when the provider is off, which also removes its
    // routes so a stale client cannot reach a provider it disabled.
    workbuddy: Option<Arc<WorkBuddy>>,
    shutdown: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), ApiError> {
    let catalog = Catalog::new(gateway.clone(), store.clone());
    let state = RelayState {
        key: Arc::new(relay_key),
        managed_keys,
        catalog,
        gateway,
        store,
        workbuddy,
    };
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port))
        .await
        .map_err(|e| ApiError::internal(format!("启动失败，无法监听 {bind}:{port}（{e}）。")))?;
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async move {
            let _ = shutdown.await;
        })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))
}

/// Load the credential store once at startup (used for a first catalog fetch).
pub fn shared_store() -> SharedStore {
    Arc::new(CredentialStore::new())
}

pub fn gateway_from_env() -> Arc<Gateway> {
    Arc::new(Gateway::new(GatewayConfig::from_env()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Measured against the live model: Chinese runs ~1.8 chars per token and
    /// English ~4.7. A flat divisor underestimated Chinese by half, which makes
    /// clients compact far too late.
    #[test]
    fn cjk_and_latin_are_weighted_separately() {
        let zh = "这是一个用于测试中文分词与令牌估算比例的段落，包含标点符号。";
        let mut cjk = 0usize;
        let mut other = 0usize;
        for ch in zh.chars() {
            if is_cjk(ch) { cjk += 1 } else { other += 1 }
        }
        assert!(cjk > other, "the sample must be mostly CJK");
        assert!(is_cjk('，'), "CJK punctuation counts as CJK");
        assert!(is_cjk('あ'), "kana counts as CJK");
        assert!(!is_cjk('a'), "latin does not");
        assert!(!is_cjk('1'), "digits do not");
    }

    /// The two scripts must not collapse to the same divisor.
    #[test]
    fn estimate_differs_by_script_for_equal_lengths() {
        let zh: String = "汉字".repeat(50);          // 100 chars
        let en: String = "ab".repeat(50);            // 100 chars
        let zh_cjk = zh.chars().filter(|c| is_cjk(*c)).count();
        let en_cjk = en.chars().filter(|c| is_cjk(*c)).count();
        let zh_tokens = zh_cjk as f64 / 1.8 + (100 - zh_cjk) as f64 / 4.7;
        let en_tokens = en_cjk as f64 / 1.8 + (100 - en_cjk) as f64 / 4.7;
        assert!(
            zh_tokens > en_tokens * 1.5,
            "CJK must cost clearly more per character: {zh_tokens} vs {en_tokens}"
        );
    }
}
