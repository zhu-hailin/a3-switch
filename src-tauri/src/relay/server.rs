//! Axum HTTP relay: OpenAI Chat Completions and Anthropic Messages endpoints
//! backed by Trae and WorkBuddy.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use super::access::authorized;
use super::activity::{Activity, Pending};
use super::auth::{CredentialStore, SharedStore};
use super::config::SharedConfig;
use super::convert::{self, ToolFragment};
use super::doubao::{self, Doubao};
use super::effort::Effort;
use super::gateway::{self, Gateway, GatewayConfig, ModelInfo};
use super::workbuddy::{self, WorkBuddy};
use super::ApiError;

mod probe;
mod doubao_work;
pub use probe::{probe_model, ProbeResult};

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

/// The desktop and HTTP server share one immutable catalog per refresh.
pub struct CatalogSnapshot {
    entries: Vec<Value>,
    pub models: Vec<ModelInfo>,
    names: Vec<String>,
    fetched_at: Instant,
}

impl CatalogSnapshot {
    pub fn supports_max(&self, config_name: &str) -> bool {
        self.entries.iter().any(|entry| {
            entry.get("config_name").and_then(Value::as_str) == Some(config_name)
                && entry.get("model_detail_list").and_then(Value::as_array).is_some_and(|details| {
                    details.iter().any(|detail| {
                        detail.get("model_name").and_then(Value::as_str)
                            .is_some_and(|wire| wire.ends_with("__max"))
                    })
                })
        })
    }
}

pub struct Catalog {
    current: Mutex<Option<Arc<CatalogSnapshot>>>,
    refreshing: Mutex<()>,
    gateway: Arc<Gateway>,
    store: SharedStore,
}

impl Catalog {
    pub fn new(gateway: Arc<Gateway>, store: SharedStore) -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(None),
            refreshing: Mutex::new(()),
            gateway,
            store,
        })
    }

    pub async fn snapshot(&self) -> Result<Arc<CatalogSnapshot>, ApiError> {
        let current = self.current.lock().await.clone();
        if let Some(snapshot) = &current {
            if !snapshot.entries.is_empty() && snapshot.fetched_at.elapsed() < CATALOG_TTL {
                return Ok(snapshot.clone());
            }
        }
        self.refresh(current.as_ref()).await
    }

    /// Collapse concurrent cold starts and misses against the same snapshot.
    async fn refresh(
        &self,
        previous: Option<&Arc<CatalogSnapshot>>,
    ) -> Result<Arc<CatalogSnapshot>, ApiError> {
        let _refreshing = self.refreshing.lock().await;
        if let Some(current) = self.current.lock().await.as_ref() {
            if !previous.is_some_and(|old| Arc::ptr_eq(old, current)) {
                return Ok(current.clone());
            }
        }
        let cred = self.store.get().await.map_err(ApiError::from)?;
        let entries = self.gateway
            .fetch_catalog(&cred.token, &cred.user_id, "chat_v3")
            .await
            .map_err(ApiError::from)?;
        let models = gateway::visible_models(&entries, self.gateway.config.context_profile);
        let names = models.iter().map(|model| model.config_name.clone()).collect();
        let snapshot = Arc::new(CatalogSnapshot {
            entries,
            models,
            names,
            fetched_at: Instant::now(),
        });
        *self.current.lock().await = Some(snapshot.clone());
        Ok(snapshot)
    }

    pub async fn reload(&self) -> Result<Arc<CatalogSnapshot>, ApiError> {
        let previous = self.current.lock().await.clone();
        self.refresh(previous.as_ref()).await
    }

    async fn resolve(
        &self,
        snapshot: &Arc<CatalogSnapshot>,
        requested: &str,
        effort: Effort,
    ) -> Result<(String, String, i64, Option<&'static str>), ApiError> {
        let lookup = |catalog: &CatalogSnapshot| {
            let (name, wire) = gateway::resolve_cached_model(
                &catalog.entries,
                &catalog.models,
                requested,
                self.gateway.config.context_profile,
            )?;
            let source = gateway::config_source(&catalog.entries, &name);
            let level = catalog.models.iter().find(|m| m.config_name == name)
                .and_then(|m| m.efforts.as_deref()).and_then(|levels| effort.trae(levels));
            Ok((name, wire, source, level))
        };
        match lookup(snapshot) {
            Err(gateway::GatewayError::ModelNotFound(_)) => {
                let updated = self.refresh(Some(snapshot)).await?;
                lookup(&updated).map_err(ApiError::from)
            }
            result => result.map_err(ApiError::from),
        }
    }
}

#[derive(Clone)]
pub struct RelayState {
    pub key: Arc<String>,
    activity: Activity,
    managed_keys: Option<SharedConfig>,
    pub catalog: Arc<Catalog>,
    pub gateway: Arc<Gateway>,
    pub store: SharedStore,
    /// Optional adapter. The desktop can switch it on and off while serving.
    pub workbuddy: Option<Arc<WorkBuddy>>,
    /// Shared Doubao Work catalog and CLI runner.
    pub doubao: Option<Arc<Doubao>>,
}

impl RelayState {
    pub fn new(
        relay_key: String,
        catalog: Arc<Catalog>,
        managed_keys: Option<SharedConfig>,
        workbuddy: Option<Arc<WorkBuddy>>,
        activity: Activity,
    ) -> Self {
        Self {
            key: Arc::new(relay_key),
            activity,
            managed_keys,
            gateway: catalog.gateway.clone(),
            store: catalog.store.clone(),
            catalog,
            workbuddy,
            doubao: None,
        }
    }

    /// 桌面端在启动转接服务时注入豆包适配器。
    pub fn with_doubao(mut self, doubao: Option<Arc<Doubao>>) -> Self {
        self.doubao = doubao;
        self
    }

    async fn provider_enabled(&self, id: &str) -> bool {
        match &self.managed_keys {
            Some(config) => config.provider_enabled(id).await,
            None => true,
        }
    }

    async fn workbuddy(&self) -> Result<&WorkBuddy, ApiError> {
        if let Some(wb) = self.workbuddy.as_deref() {
            if self.provider_enabled("workbuddy").await {
                return Ok(wb);
            }
        }
        Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "WorkBuddy 供应商未启用。"))
    }

    async fn doubao(&self) -> Result<Arc<Doubao>, ApiError> {
        if let Some(db) = self.doubao.as_ref() {
            if self.provider_enabled("doubao").await {
                return Ok(db.clone());
            }
        }
        Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "豆包供应商未启用。"))
    }
}

pub fn router(state: RelayState) -> Router {
    let mut router = Router::new();
    // Some clients append /v1 to an already versioned base URL.
    for path in ["/v1", "/v1/v1"] {
        router = router
            .route(&format!("{path}/models"), get(models_handler))
            .route(&format!("{path}/chat/completions"), post(openai_handler))
            .route(&format!("{path}/messages"), post(anthropic_handler))
            .route(&format!("{path}/messages/count_tokens"), post(count_tokens_handler));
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

#[derive(Clone, Copy)]
struct RequestStarted(Instant);

/// Time request extraction and routing until the handler produces a response.
async fn log_request(
    mut request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let started = Instant::now();
    request.extensions_mut().insert(RequestStarted(started));
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| "-".to_string());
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
    super::log::write(&format!("unmatched {method} {path}"));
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
    let body = match serde_json::from_slice::<Value>(&body) {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => return ApiError::bad_request("请求体须为 JSON 对象。").into_response(),
        Err(_) => return ApiError::bad_request("请求体不是有效 JSON。").into_response(),
    };
    let mut selected = None;
    if let Some(model) = body["model"].as_str() {
        let stripped = convert::strip_context_suffix(model);
        let (hint, bare) = split_provider(&stripped);
        if let Err(e) = check_hint(hint, split_provider(bare).0) {
            return e.into_response();
        }
        selected = hint;
    }
    if selected == Some("workbuddy") {
        if let Err(e) = state.workbuddy().await {
            return e.into_response();
        }
    } else if selected == Some("doubao") {
        if let Err(e) = state.doubao().await {
            return e.into_response();
        }
    } else if !state.provider_enabled("trae").await {
        return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Trae 供应商未启用。").into_response();
    }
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

/// Split a model selector into an optional upstream hint and the bare id.
///
/// The merged model list has to name the upstream somewhere, and clients only
/// echo back `id`, so the hint travels inside the selector itself. Both the
/// full-width and ASCII parentheses are accepted because the annotation is
/// rendered by whatever UI the user pastes it into.
fn split_provider(model: &str) -> (Option<&'static str>, &str) {
    let trimmed = model.trim();
    for (suffix, provider) in [
        ("（Trae）", "trae"),
        ("（WorkBuddy）", "workbuddy"),
        ("（豆包）", "doubao"),
        ("(Trae)", "trae"),
        ("(WorkBuddy)", "workbuddy"),
        ("(豆包)", "doubao"),
    ] {
        if let Some(bare) = trimmed.strip_suffix(suffix) {
            return (Some(provider), bare.trim());
        }
    }
    if let Some(rest) = trimmed.strip_prefix("workbuddy/") {
        return (Some("workbuddy"), rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("doubao/") {
        return (Some("doubao"), rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("trae/") {
        return (Some("trae"), rest.trim());
    }
    (None, trimmed)
}

pub fn model_id(name: &str, provider: &str) -> String {
    let label = match provider {
        "workbuddy" => "WorkBuddy",
        "doubao" => "豆包",
        _ => "Trae",
    };
    format!("{name}（{label}）")
}

fn check_hint(scope: Option<&str>, hint: Option<&str>) -> Result<(), ApiError> {
    if let (Some(expected), Some(actual)) = (scope, hint) {
        if actual != expected {
            return Err(ApiError::bad_request(format!("当前路由仅限 {expected}，模型标记为 {actual}。")));
        }
    }
    Ok(())
}

struct RoutedChat<'a> {
    body: Value,
    effort: Effort,
    workbuddy: Option<&'a WorkBuddy>,
    doubao: Option<Arc<Doubao>>,
    activity: Pending,
    // Keep the client's tagged selector out of the upstream request.
    reply_id: Option<String>,
}

/// Select the provider before consulting either catalog. A bare id stays
/// on Trae, even if the other provider also has it.
async fn route_chat<'a>(
    state: &'a RelayState,
    uri: &Uri,
    headers: &HeaderMap,
    raw_body: axum::body::Bytes,
) -> Result<RoutedChat<'a>, ApiError> {
    if !authorized(headers, &state.key, state.managed_keys.as_deref()).await {
        return Err(ApiError::unauthorized());
    }
    let mut body = match serde_json::from_slice::<Value>(&raw_body) {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => return Err(ApiError::bad_request("请求体须为 JSON 对象。")),
        Err(_) => return Err(ApiError::bad_request("请求体不是有效 JSON。")),
    };
    let bytes = raw_body.len();
    drop(raw_body);
    let requested = body.get("model").and_then(Value::as_str).unwrap_or("").trim();
    let stripped = convert::strip_context_suffix(requested);
    let (hint, model) = split_provider(&stripped);
    let reply_id = hint.map(|_| requested.to_owned());
    let model = if hint.is_some() { convert::strip_context_suffix(model) } else { stripped };
    if model.is_empty() {
        return Err(ApiError::bad_request("需要 model 字段。"));
    }
    check_hint(hint, split_provider(&model).0)?;
    let client_model = requested.to_owned();
    body["model"] = Value::String(model);
    let workbuddy = if hint == Some("workbuddy") {
        Some(state.workbuddy().await?)
    } else {
        None
    };
    let doubao = if hint == Some("doubao") {
        Some(state.doubao().await?)
    } else {
        None
    };
    // A bare id still routes to Trae, so only check Trae when neither tagged
    // upstream claimed the request.
    if workbuddy.is_none() && doubao.is_none() && !state.provider_enabled("trae").await {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Trae 供应商未启用。"));
    }
    let provider = if workbuddy.is_some() {
        "workbuddy"
    } else if doubao.is_some() {
        "doubao"
    } else {
        "trae"
    };
    let agent = headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let source = if agent.contains("harness") || agent.contains("dsh-desktop") {
        "Harness"
    } else if agent.contains("claude-code") {
        "Claude Code"
    } else if agent.contains("cherry-studio") {
        "Cherry Studio"
    } else if uri.path().ends_with("/messages") {
        "Messages 客户端"
    } else {
        "OpenAI 兼容客户端"
    };
    let mut activity = state.activity.start(provider, body["model"].as_str().unwrap(), source);
    activity.trace.request(&body, bytes, &client_model, uri.path().ends_with("/messages"));
    activity.publish();
    let setting = match &state.managed_keys {
        Some(config) => config.reasoning_effort().await,
        None => Effort::Auto,
    };
    let effort = setting.requested(&body);
    Ok(RoutedChat { body, workbuddy, doubao, reply_id, activity, effort })
}

async fn models_handler(State(state): State<RelayState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let (trae, wb, db) = tokio::join!(
        provider_models(&state, "trae", true),
        provider_models(&state, "workbuddy", state.workbuddy.is_some()),
        provider_models(&state, "doubao", state.doubao.is_some()),
    );
    let mut data = Vec::new();
    let mut first_error = None;
    for (label, result) in [("trae", trae), ("workbuddy", wb), ("doubao", db)] {
        match result {
            Ok(mut rows) => data.append(&mut rows),
            Err(e) => {
                super::log::write(&format!("{label} catalog failed status={}", e.status));
                first_error.get_or_insert(e);
            }
        }
    }
    // 一个上游挂了不该拖垮其他供应商；只有全部失败才把错误抛给客户端。
    if data.is_empty() {
        if let Some(e) = first_error {
            return e.into_response();
        }
    }
    axum::Json(json!({"object":"list", "data":data})).into_response()
}

async fn provider_models(
    state: &RelayState,
    provider: &'static str,
    include: bool,
) -> Result<Vec<Value>, ApiError> {
    if !include {
        return Ok(Vec::new());
    }
    let selected = match &state.managed_keys {
        Some(config) => match config.model_selection(provider).await {
            Some(ids) => ids,
            None => return Ok(Vec::new()),
        },
        None => Vec::new(),
    };
    if provider == "trae" {
        let snapshot = state.catalog.snapshot().await?;
        Ok(listed_models(provider, &snapshot.models, &selected))
    } else if provider == "doubao" {
        let db = state.doubao().await?;
        Ok(listed_models(provider, &db.models(false).await?, &selected))
    } else {
        let wb = state.workbuddy().await?;
        let models = wb.models(false).await.map_err(|e| ApiError::upstream(e.to_string()))?;
        Ok(listed_models(provider, &models, &selected))
    }
}

fn listed_models(provider: &str, models: &[ModelInfo], selected: &[String]) -> Vec<Value> {
    let mut rows = Vec::new();
    for model in models {
        // Filter the original name before expanding context variants or labels.
        if !selected.is_empty() && !selected.contains(&model.config_name) {
            continue;
        }
        let mut add = |id: &str, display: &str| {
            let mut item = json!({
                "id": model_id(id, provider),
                "object": "model",
                "created": 0,
                "owned_by": provider,
                "provider": provider,
                "display_name": model_id(display, provider),
                "config_name": id,
                "context_window": model.context,
                "max_output_tokens": model.max_output,
            });
            if let Some(context) = model.context {
                item["context_length"] = json!(context);
                item["context_source"] = json!(model.context_source);
            }
            if let Some(options) = &model.efforts {
                item["supported_reasoning_efforts"] = json!(options);
            }
            rows.push(item);
        };
        add(&model.config_name, &model.display);
        if model.context.unwrap_or(0) >= 1_000_000 {
            add(&format!("{}[1m]", model.config_name), &format!("{} (1M)", model.display));
        }
    }
    rows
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
    // Finish a last unterminated data line at EOF. Decode only whole lines:
    // transport chunks can end in the middle of a UTF-8 character.
    let eof = Ok(axum::body::Bytes::from_static(b"\n"));
    let mut body = response.bytes_stream().chain(futures_util::stream::iter([eof]));
    let mut pending = Vec::new();
    let mut upstream_error: Option<String> = None;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| ApiError::upstream(format!("读取上游流失败: {e}")))?;
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            if !part.ends_with(b"\n") {
                pending.extend_from_slice(part);
                continue;
            }
            let mut buffered = std::mem::take(&mut pending);
            let line = if buffered.is_empty() {
                part
            } else {
                buffered.extend_from_slice(part);
                &buffered
            };
            let line = String::from_utf8_lossy(line);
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
                        let at = *result.first_text_at.get_or_insert_with(Instant::now);
                        result.first_content_at.get_or_insert(at);
                        result.text_parts.push(piece.to_string());
                        on_event(StreamEvent::Text(piece.to_string()))?;
                    }
                }
                if let Some(thought) = ev.data.get("reasoning_content").and_then(|v| v.as_str()) {
                    if !thought.is_empty() {
                        result.first_content_at.get_or_insert_with(Instant::now);
                        result.reasoning_parts.push(thought.to_string());
                        on_event(StreamEvent::Reasoning(thought.to_string()))?;
                    }
                }
                if let Some(calls) = ev.data.get("tool_calls") {
                    let fragments = convert::tool_fragments(calls);
                    if !fragments.is_empty() {
                        result.first_content_at.get_or_insert_with(Instant::now);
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
                let raw_finish = ev.raw_finish_reason();
                result.raw_finish = raw_finish.map(str::to_owned);
                if let Some(reason) = raw_finish.filter(|reason| !reason.is_empty()) {
                    result.finish = reason.to_owned();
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
    raw_finish: Option<String>,
    first_content_at: Option<Instant>,
    first_text_at: Option<Instant>,
}

impl StreamResult {
    fn new() -> Self {
        Self {
            finish: "stop".into(),
            ..Default::default()
        }
    }

    fn completion_log_fields(&self) -> String {
        format!(
            "finish={} text={} reasoning={} tools={} raw_finish={} prompt_tokens={} completion_tokens={}",
            self.finish.escape_debug(),
            self.text_parts.len(),
            self.reasoning_parts.len(),
            self.tool_parts.len(),
            json!(self.raw_finish.as_deref()),
            self.usage.get("prompt_tokens").unwrap_or(&Value::Null),
            self.usage.get("completion_tokens").unwrap_or(&Value::Null),
        )
    }

    fn tool_drop_log(&self, protocol: &str, finished_without_tools: bool) -> Option<String> {
        if finished_without_tools && !self.tool_parts.is_empty() {
            Some(format!(
                "{protocol}/trae tool_calls dropped fragments={}",
                self.tool_parts.len(),
            ))
        } else {
            None
        }
    }

    fn log_trae_done(
        &self,
        protocol: &str,
        event: &str,
        request_id: &str,
        finished_without_tools: bool,
    ) {
        super::log::write(&format!(
            "{protocol}/trae {event} {} request_id={request_id}",
            self.completion_log_fields(),
        ));
        if let Some(line) = self.tool_drop_log(protocol, finished_without_tools) {
            super::log::write(&format!("{line} request_id={request_id}"));
        }
    }

    fn anthropic_delta_usage(&self) -> Value {
        let output_tokens = self
            .usage
            .get("completion_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let mut usage = json!({"output_tokens": output_tokens});
        if let Some(input_tokens) = self.usage.get("prompt_tokens").and_then(Value::as_i64) {
            usage["input_tokens"] = json!(input_tokens);
        }
        usage
    }
}

struct TraeRequestTiming {
    started: Instant,
    received: Instant,
    input_bytes: usize,
    catalog_wait: Duration,
    credential_wait: Duration,
}

impl TraeRequestTiming {
    fn new(started: Instant, input_bytes: usize) -> Self {
        Self {
            started,
            received: Instant::now(),
            input_bytes,
            catalog_wait: Duration::ZERO,
            credential_wait: Duration::ZERO,
        }
    }

    fn log_fields(&self, upstream: &gateway::ChatTiming, result: &StreamResult) -> String {
        let local = upstream
            .sent_at
            .duration_since(self.received)
            .saturating_sub(self.catalog_wait + self.credential_wait);
        let elapsed_ms = |at: Instant| at.duration_since(self.started).as_millis();
        format!(
            "input_bytes={} upstream_bytes={} upstream_json_bytes={} gzip_ms={} read_body_ms={} local_prepare_ms={} catalog_ms={} credentials_ms={} upstream_headers_ms={} headers_ms={} first_content_ms={} first_text_ms={}",
            self.input_bytes,
            upstream.request_bytes,
            upstream.json_bytes,
            upstream.gzip_time.as_millis(),
            elapsed_ms(self.received),
            local.as_millis(),
            self.catalog_wait.as_millis(),
            self.credential_wait.as_millis(),
            upstream.headers_at.duration_since(upstream.sent_at).as_millis(),
            elapsed_ms(upstream.headers_at),
            json!(result.first_content_at.map(elapsed_ms)),
            json!(result.first_text_at.map(elapsed_ms)),
        )
    }

    fn log(
        &self,
        protocol: &str,
        request_id: &str,
        wire: &str,
        upstream: &gateway::ChatTiming,
        result: &StreamResult,
    ) {
        super::log::write(&format!(
            "{protocol}/trae timing request_id={request_id} wire={wire:?} {}",
            self.log_fields(upstream, result),
        ));
    }
}

enum StreamEvent {
    Text(String),
    Reasoning(String),
    ToolCalls(Vec<ToolFragment>),
}

impl StreamEvent {
    fn record(&self, activity: &mut Pending) {
        match self {
            Self::Text(text) => activity.trace.text(text),
            Self::Reasoning(_) => activity.trace.thought(),
            Self::ToolCalls(parts) => {
                for part in parts { activity.trace.tool(part); }
            }
        }
        activity.progress(self.units());
    }

    // Approximate four ASCII characters or one CJK character per token.
    fn units(&self) -> u64 {
        let count = |s: &str| s.chars().map(|c| if c.is_ascii() { 1u64 } else { 4 }).sum::<u64>();
        match self {
            Self::Text(t) | Self::Reasoning(t) => count(t),
            Self::ToolCalls(parts) => parts.iter().map(|p| count(&p.name) + count(&p.arguments)).sum(),
        }
    }
}

fn record_outcome(activity: &mut Pending, result: &StreamResult, outcome: &Result<(), ApiError>) {
    activity.trace.outcome(result.usage.get("prompt_tokens").and_then(Value::as_u64), result.raw_finish.as_deref());
    match outcome {
        Ok(()) => activity.complete(result.usage.get("completion_tokens").and_then(Value::as_u64)),
        Err(e) => activity.fail(e),
    }
}

fn failed(activity: &mut Pending, error: ApiError) -> Response {
    activity.fail(&error);
    error.into_response()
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

type SseFrame = Result<Vec<u8>, std::io::Error>;
type SseTx = tokio::sync::mpsc::UnboundedSender<SseFrame>;

/// Stop reading upstream as soon as the client drops the response body.
fn spawn_sse(tx: SseTx, producer: impl std::future::Future<Output = ()> + Send + 'static) {
    tokio::spawn(async move {
        tokio::select! {
            _ = tx.closed() => {}
            _ = producer => {}
        }
    });
}

fn sse_response(rx: tokio::sync::mpsc::UnboundedReceiver<SseFrame>) -> Response {
    // Waiting on the receiver sends heartbeats only during silence and ends
    // the response as soon as the last producer is done.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(frame) => frame.map(|frame| (frame, rx)),
            Err(_) => Some((Ok(b": keep-alive\n\n".to_vec()), rx)),
        }
    });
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

fn record_effort(
    activity: &mut Pending, provider: &str, model: &str, requested: Effort, applied: Option<&'static str>,
) {
    activity.resolved(model, applied);
    if requested != Effort::Auto {
        super::log::write(&format!(
            "{provider} effort model={:?} requested={} sent={}",
            model.chars().take(96).collect::<String>(), requested.name(), applied.unwrap_or("default"),
        ));
    }
}

async fn openai_handler(
    State(state): State<RelayState>,
    Extension(RequestStarted(started)): Extension<RequestStarted>,
    uri: Uri,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Response {
    let mut timing = TraeRequestTiming::new(started, raw_body.len());
    let RoutedChat { body, workbuddy, doubao, reply_id, mut activity, effort } = match route_chat(&state, &uri, &headers, raw_body).await {
        Ok(chat) => chat,
        Err(e) => return e.into_response(),
    };
    if let Some(db) = doubao {
        return doubao_work::respond(db, body, reply_id, activity, effort, false).await;
    }
    if let Some(wb) = workbuddy {
        return wb_openai_response(wb, body, reply_id, activity, effort).await;
    }
    let request_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let model = body["model"].as_str().unwrap().to_owned();
    let stream = match body.get("stream") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return failed(&mut activity, ApiError::bad_request("stream 必须为布尔值。")),
    };
    let messages = match convert::to_trae_messages(body.get("messages")) {
        Ok(m) => m,
        Err(e) => return failed(&mut activity, e),
    };
    let catalog_started = Instant::now();
    let catalog = match state.catalog.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(e) => return failed(&mut activity, e),
    };
    let (config_name, wire_name, config_source, level) = match state.catalog.resolve(&catalog, &model, effort).await {
        Ok(v) => v,
        Err(e) => return failed(&mut activity, e),
    };
    timing.catalog_wait = catalog_started.elapsed();
    let model = reply_id.unwrap_or(model);
    let mut extra = convert::openai_gateway_extra(&body);
    drop(body);
    record_effort(&mut activity, "trae", &config_name, effort, level);
    if let Some(value) = level {
        extra.insert("reasoning_effort_level".into(), json!(value));
    }
    let (upstream, _sid) = gateway::build_chat_body(
        &config_name,
        &wire_name,
        messages,
        config_source,
        extra,
    );
    activity.trace.converted();
    let credential_started = Instant::now();
    let cred = match state.store.get().await {
        Ok(c) => c,
        Err(e) => return failed(&mut activity, ApiError::from(e)),
    };
    timing.credential_wait = credential_started.elapsed();
    activity.trace.sending();
    activity.publish();
    let (response, upstream_timing) = match state
        .gateway
        .stream_chat(upstream, &cred.token, &cred.user_id)
        .await
    {
        Ok(r) => r,
        Err(e) => return failed(&mut activity, ApiError::from(e)),
    };
    activity.trace.headers(upstream_timing.request_bytes, upstream_timing.sent_at);
    activity.publish();

    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let model_owned = model.clone();
        let request_id_stream = request_id.clone();
        spawn_sse(tx.clone(), async move {
            let mut result = StreamResult::new();
            let mut sent_role = false;
            let outcome = collect_stream(response, &mut result, |event| {
                event.record(&mut activity);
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
            record_outcome(&mut activity, &result, &outcome);
            match outcome {
                Ok(()) => {
                    let finish =
                        normalize_finish_reason(&result.finish, !result.tool_parts.is_empty()).openai;
                    activity.trace.client(finish);
                    let usage = if result.usage.is_empty() {
                        None
                    } else {
                        Some(Value::Object(result.usage.clone()))
                    };
                    let payload = chunk(&model_owned, &request_id_stream, json!({}), Some(finish), usage.as_ref());
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                    let stopped = tx.send(Ok(b"data: [DONE]\n\n".to_vec()));
                    let has_named_tool = result.tool_parts.iter().any(|part| !part.name.is_empty());
                    result.log_trae_done(
                        "openai",
                        "stream done:",
                        &request_id_stream,
                        stopped.is_ok() && !has_named_tool,
                    );
                }
                Err(e) => {
                    let payload = json!({"error": {"message": e.message, "type": "upstream_error"}});
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                }
            }
            timing.log("openai", &request_id_stream, &wire_name, &upstream_timing, &result);
        });
        return sse_response(rx);
    }

    let mut result = StreamResult::new();
    let outcome = collect_stream(response, &mut result, |event| {
        event.record(&mut activity);
        Ok(())
    }).await;
    timing.log("openai", &request_id, &wire_name, &upstream_timing, &result);
    record_outcome(&mut activity, &result, &outcome);
    if let Err(e) = outcome {
        return e.into_response();
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(result.text_parts.join("")));
    if !result.reasoning_parts.is_empty() {
        message.insert("reasoning_content".into(), json!(result.reasoning_parts.join("")));
    }
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    activity.trace.aggregated_ids(&calls);
    let has_tool_calls = !calls.is_empty();
    if has_tool_calls {
        message.insert("tool_calls".into(), Value::Array(calls));
    }
    let finish = normalize_finish_reason(&result.finish, has_tool_calls).openai;
    activity.trace.client(finish);
    result.log_trae_done("openai", "response done:", &request_id, !has_tool_calls);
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

struct FinishReasons {
    anthropic: &'static str,
    openai: &'static str,
}

/// Map an upstream finish reason to legal values for both client protocols.
fn normalize_finish_reason(finish: &str, has_tool_calls: bool) -> FinishReasons {
    let (anthropic, openai) = if has_tool_calls {
        ("tool_use", "tool_calls")
    } else {
        match finish {
            "length" | "max_tokens" => ("max_tokens", "length"),
            "stop_sequence" => ("stop_sequence", "stop"),
            "tool_calls" | "tool_use" => ("tool_use", "tool_calls"),
            "content_filter" => ("end_turn", "content_filter"),
            "function_call" => ("end_turn", "function_call"),
            _ => ("end_turn", "stop"),
        }
    };
    FinishReasons {
        anthropic,
        openai,
    }
}

// Claude Code may append a system reminder after the tool results.
fn latest_tool_results(body: &Value) -> (usize, usize) {
    let Some(turn) = body.get("messages").and_then(Value::as_array)
        .and_then(|messages| messages.iter().rev().find(|m| m["role"] != "system"))
        .filter(|m| m["role"] == "user")
    else {
        return (0, 0);
    };
    turn["content"].as_array().into_iter().flatten()
        .filter(|b| b["type"] == "tool_result")
        .fold((0, 0), |(total, failed), b| {
            (total + 1, failed + usize::from(b["is_error"] == true))
        })
}

async fn anthropic_handler(
    State(state): State<RelayState>,
    Extension(RequestStarted(started)): Extension<RequestStarted>,
    uri: Uri,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Response {
    let mut timing = TraeRequestTiming::new(started, raw_body.len());
    let RoutedChat { body, workbuddy, doubao, reply_id, mut activity, effort } = match route_chat(&state, &uri, &headers, raw_body).await {
        Ok(chat) => chat,
        Err(e) => return e.into_response(),
    };
    if let Some(db) = doubao {
        return doubao_work::respond(db, body, reply_id, activity, effort, true).await;
    }
    if let Some(wb) = workbuddy {
        return wb_anthropic_response(wb, body, reply_id, activity, effort).await;
    }
    // Record the shape of every turn. Without this a failure only reaches the
    // user as "disconnected", and the cause (size, tool count, model) is lost.
    let request_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let (results, errors) = latest_tool_results(&body);
    super::log::write(&format!(
        "anthropic/trae enter body={}KB tools={} msgs={} stream={} model={} request_id={request_id} tool_results={results} tool_errors={errors}",
        timing.input_bytes / 1024,
        body.get("tools").and_then(|t| t.as_array()).map(|a| a.len()).unwrap_or(0),
        body.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0),
        body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false),
        body.get("model").and_then(|v| v.as_str()).unwrap_or("")
    ));
    let catalog_started = Instant::now();
    let catalog = match state.catalog.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(e) => return failed(&mut activity, e),
    };
    timing.catalog_wait = catalog_started.elapsed();
    let req = match convert::from_anthropic(&body, &catalog.names) {
        Ok(r) => r,
        Err(e) => {
            super::log::write(&format!(
                "anthropic/trae convert rejected: {} (tools={} msgs={}) request_id={request_id}",
                e.message,
                body.get("tools").and_then(|t| t.as_array()).map(|a| a.len()).unwrap_or(0),
                body.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0)
            ));
            return failed(&mut activity, e);
        }
    };
    drop(body);
    let catalog_started = Instant::now();
    let (config_name, wire_name, config_source, level) = match state.catalog.resolve(&catalog, &req.model, effort).await {
        Ok(v) => v,
        Err(e) => return failed(&mut activity, e),
    };
    timing.catalog_wait += catalog_started.elapsed();
    let mut extra = req.generation_extra;
    record_effort(&mut activity, "trae", &config_name, effort, level);
    if let Some(value) = level {
        extra.insert("reasoning_effort_level".into(), json!(value));
    }
    let tool_count = req.tools.len();
    let message_count = req.messages.len();
    if tool_count > 0 {
        extra.insert("tools".into(), Value::Array(req.tools));
        if let Some(choice) = &req.tool_choice {
            extra.insert("tool_choice".into(), json!(choice));
        }
    }
    let (upstream, _sid) = gateway::build_chat_body(
        &config_name,
        &wire_name,
        req.messages,
        config_source,
        extra,
    );
    activity.trace.converted();
    let credential_started = Instant::now();
    let cred = match state.store.get().await {
        Ok(c) => c,
        Err(e) => return failed(&mut activity, ApiError::from(e)),
    };
    timing.credential_wait = credential_started.elapsed();
    activity.trace.sending();
    activity.publish();
    let (response, upstream_timing) = match state
        .gateway
        .stream_chat(upstream, &cred.token, &cred.user_id)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            super::log::write(&format!(
                "anthropic/trae upstream rejected: {e} (model={config_name} tools={tool_count} msgs={message_count}) request_id={request_id}",
            ));
            return failed(&mut activity, ApiError::from(e));
        }
    };
    activity.trace.headers(upstream_timing.request_bytes, upstream_timing.sent_at);
    activity.publish();
    let model_name = reply_id.unwrap_or(req.model);

    if req.stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_sse(tx.clone(), async move {
            let mut streamer = AnthropicStreamer::new(tx);
            streamer.start(&request_id, &model_name);
            let mut result = StreamResult::new();
            let outcome = collect_stream(response, &mut result, |event| {
                event.record(&mut activity);
                streamer.on_event(event)?;
                for (slot, id) in streamer.generated_ids.drain(..) {
                    activity.trace.generated_id(slot, &id);
                }
                Ok(())
            }).await;
            record_outcome(&mut activity, &result, &outcome);
            if let Err(e) = outcome {
                // A stream that dies mid-flight is what the client reports as
                // "disconnected", so the reason has to be recorded here.
                super::log::write(&format!(
                    "anthropic/trae stream error: {} (text={} reasoning={} tools={}) request_id={request_id}",
                    e.message,
                    result.text_parts.len(),
                    result.reasoning_parts.len(),
                    result.tool_parts.len()
                ));
                streamer.error(e);
                timing.log("anthropic", &request_id, &wire_name, &upstream_timing, &result);
                return;
            }
            let (delta_sent, stop_sent) = streamer.finish(&result);
            activity.trace.client(normalize_finish_reason(&result.finish, !streamer.tool_blocks.is_empty()).anthropic);
            result.log_trae_done(
                "anthropic",
                &format!("stream done: delta_sent={delta_sent} stop_sent={stop_sent}"),
                &request_id,
                stop_sent && streamer.tool_blocks.is_empty(),
            );
            timing.log("anthropic", &request_id, &wire_name, &upstream_timing, &result);
        });
        return sse_response(rx);
    }

    let mut result = StreamResult::new();
    let outcome = collect_stream(response, &mut result, |event| {
        event.record(&mut activity);
        Ok(())
    }).await;
    timing.log("anthropic", &request_id, &wire_name, &upstream_timing, &result);
    record_outcome(&mut activity, &result, &outcome);
    if let Err(e) = outcome {
        return e.into_response();
    }
    let mut content = Vec::new();
    let text = result.text_parts.join("");
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    activity.trace.aggregated_ids(&calls);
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
    let has_tool_calls = !calls.is_empty();
    let finish = normalize_finish_reason(&result.finish, has_tool_calls).anthropic;
    activity.trace.client(finish);
    result.log_trae_done("anthropic", "response done:", &request_id, !has_tool_calls);
    (
        StatusCode::OK,
        axum::Json(json!({
            "id": request_id,
            "type": "message",
            "role": "assistant",
            "model": model_name,
            "content": content,
            "stop_reason": finish,
            "stop_sequence": null,
            "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens},
        })),
    )
        .into_response()
}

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
    tool_pending: std::collections::HashMap<u32, ToolFragment>,
    generated_ids: Vec<(u32, String)>,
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
            generated_ids: Vec::new(),
        }
    }

    fn emit(&self, name: &str, body: Value) -> bool {
        self.tx.send(Ok(anthropic_event(name, &body))).is_ok()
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
                for fragment in fragments {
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
                        // The id and argument prefix can precede the tool name.
                        self.tool_pending
                            .entry(slot)
                            .and_modify(|pending| {
                                if pending.id.is_empty() {
                                    pending.id.clone_from(&fragment.id);
                                }
                                pending.arguments.push_str(&fragment.arguments);
                            })
                            .or_insert(fragment);
                        continue;
                    }
                    let pending = self.tool_pending.remove(&slot);
                    let id = pending
                        .as_ref()
                        .map(|p| p.id.as_str())
                        .filter(|id| !id.is_empty())
                        .unwrap_or(&fragment.id);
                    let index = self.block_index;
                    self.block_index += 1;
                    self.tool_blocks.insert(slot, index);
                    let id = if id.is_empty() {
                        let generated = format!("toolu_{}", uuid::Uuid::new_v4().simple());
                        self.generated_ids.push((slot, generated.clone()));
                        generated
                    } else {
                        id.to_owned()
                    };
                    self.emit(
                        "content_block_start",
                        json!({
                            "type": "content_block_start", "index": index,
                            "content_block": {
                                "type": "tool_use",
                                "id": id,
                                "name": fragment.name,
                                "input": {}
                            }
                        }),
                    );
                    let buffered = pending.map(|p| p.arguments).unwrap_or_default();
                    for piece in [buffered, fragment.arguments] {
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

    fn error(&self, error: ApiError) {
        self.emit(
            "error",
            json!({"type": "error", "error": {"type": "api_error", "message": error.message}}),
        );
    }

    /// Return the enqueue status of message_delta and message_stop for logging.
    fn finish(&mut self, result: &StreamResult) -> (bool, bool) {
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
        // Each named tool opens a block as it arrives. The block map already
        // tells us the stop reason without rebuilding all streamed arguments.
        let finish = normalize_finish_reason(&result.finish, !self.tool_blocks.is_empty());
        let delta_sent = self.emit(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": finish.anthropic, "stop_sequence": null},
                "usage": result.anthropic_delta_usage()
            }),
        );
        let stop_sent = self.emit("message_stop", json!({"type": "message_stop"}));
        (delta_sent, stop_sent)
    }
}

// --- WorkBuddy handlers ------------------------------------------------------

async fn wb_openai_response(
    wb: &WorkBuddy, mut body: Value, reply_id: Option<String>, mut activity: Pending, effort: Effort,
) -> Response {
    let model = reply_id.unwrap_or_else(|| body["model"].as_str().unwrap().to_owned());
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let request_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());

    let level = wb.apply_effort(&mut body, effort).await;
    record_effort(&mut activity, "workbuddy", body["model"].as_str().unwrap(), effort, level);
    activity.trace.converted();
    activity.trace.sending();
    activity.publish();
    let (response, bytes, sent) = match wb.stream_chat(body).await {
        Ok(r) => r,
        Err(e) => return failed(&mut activity, ApiError::upstream(e.to_string())),
    };
    activity.trace.headers(bytes, sent);
    activity.publish();

    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let model_owned = model.clone();
        let request_id_stream = request_id.clone();
        spawn_sse(tx.clone(), async move {
            let mut result = StreamResult::new();
            let mut sent_role = false;
            let outcome = collect_openai_stream(response, &mut result, |event| {
                event.record(&mut activity);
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
            record_outcome(&mut activity, &result, &outcome);
            match outcome {
                Ok(()) => {
                    let finish = if !result.tool_parts.is_empty() {
                        "tool_calls"
                    } else {
                        result.finish.as_str()
                    };
                    activity.trace.client(finish);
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
        return sse_response(rx);
    }

    let mut result = StreamResult::new();
    let outcome = collect_openai_stream(response, &mut result, |event| {
        event.record(&mut activity);
        Ok(())
    }).await;
    record_outcome(&mut activity, &result, &outcome);
    if let Err(e) = outcome {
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
    activity.trace.aggregated_ids(&calls);
    if !calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(calls));
        finish = "tool_calls".into();
    }
    activity.trace.client(&finish);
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

async fn wb_anthropic_response(
    wb: &WorkBuddy, body: Value, reply_id: Option<String>, mut activity: Pending, effort: Effort,
) -> Response {
    // A literal WorkBuddy model id can go straight to chat, just as it does
    // on the OpenAI route. Only Claude family aliases need the directory.
    let model = body["model"].as_str().unwrap();
    let names = if convert::anthropic_family(model).is_some() {
        match wb.models(false).await {
            Ok(models) => models.into_iter().map(|m| m.config_name).collect::<Vec<_>>(),
            Err(e) => return failed(&mut activity, ApiError::upstream(e.to_string())),
        }
    } else {
        Vec::new()
    };
    let req = match convert::workbuddy_from_anthropic(body, &names) {
        Ok(r) => r,
        Err(e) => return failed(&mut activity, e),
    };
    let mut extra = req.generation_extra;
    if !matches!(extra.get("stop"), Some(Value::Array(items)) if !items.is_empty()) {
        extra.remove("stop");
    }
    if !req.tools.is_empty() {
        extra.insert("tools".into(), Value::Array(req.tools));
        if let Some(choice) = req.tool_choice {
            extra.insert("tool_choice".into(), Value::String(choice));
        }
    }
    let mut upstream = workbuddy::chat_body(&req.model, req.messages, extra);
    let level = wb.apply_effort(&mut upstream, effort).await;
    record_effort(&mut activity, "workbuddy", &req.model, effort, level);
    activity.trace.converted();
    activity.trace.sending();
    activity.publish();
    let (response, bytes, sent) = match wb.stream_chat(upstream).await {
        Ok(r) => r,
        Err(e) => return failed(&mut activity, ApiError::upstream(e.to_string())),
    };
    activity.trace.headers(bytes, sent);
    activity.publish();
    let request_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let model_name = reply_id.unwrap_or(req.model);

    if req.stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_sse(tx.clone(), async move {
            let mut streamer = AnthropicStreamer::new(tx);
            streamer.start(&request_id, &model_name);
            let mut result = StreamResult::new();
            let outcome = collect_openai_stream(response, &mut result, |event| {
                event.record(&mut activity);
                streamer.on_event(event)?;
                for (slot, id) in streamer.generated_ids.drain(..) {
                    activity.trace.generated_id(slot, &id);
                }
                Ok(())
            }).await;
            record_outcome(&mut activity, &result, &outcome);
            match outcome {
                Ok(()) => {
                    streamer.finish(&result);
                    activity.trace.client(normalize_finish_reason(&result.finish, !streamer.tool_blocks.is_empty()).anthropic);
                }
                Err(error) => streamer.error(error),
            }
        });
        return sse_response(rx);
    }

    let mut result = StreamResult::new();
    let outcome = collect_openai_stream(response, &mut result, |event| {
        event.record(&mut activity);
        Ok(())
    }).await;
    record_outcome(&mut activity, &result, &outcome);
    if let Err(e) = outcome {
        return e.into_response();
    }
    let mut content = Vec::new();
    let text = result.text_parts.join("");
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    let calls = convert::aggregate_tool_calls(&result.tool_parts);
    activity.trace.aggregated_ids(&calls);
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
    activity.trace.client(normalize_finish_reason(&result.finish, !calls.is_empty()).anthropic);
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
            "stop_reason": normalize_finish_reason(&result.finish, !calls.is_empty()).anthropic,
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

/// Start accepting requests on a socket already bound by the desktop command.
pub async fn serve(
    listener: tokio::net::TcpListener,
    state: RelayState,
    shutdown: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), ApiError> {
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

    fn test_gateway(base_url: String) -> Gateway {
        Gateway::new(GatewayConfig {
            base_url,
            ide_version: "test".into(),
            ide_version_code: "test".into(),
            solo_version: "test".into(),
            device_brand: "test".into(),
            device_id: "test".into(),
            machine_id: "test".into(),
            lscbd_aid: "test".into(),
            context_profile: gateway::ContextProfile::Max,
        })
    }

    #[tokio::test]
    async fn catalog_shares_cold_fetch_and_coalesces_model_misses() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let app = Router::new().route(gateway::CATALOG_PATH, post(move || {
            let generation = counter.fetch_add(1, Ordering::Relaxed);
            async move {
                axum::Json(json!({"config_info_list": [{
                    "config_name": format!("m{generation}"),
                    "config_source": 31 + generation,
                    "display_config": {"display_name": "Visible"},
                    "model_detail_list": [{"model_name":"test__dev"}, {"model_name":"test__max"}]
                }]}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gateway = Arc::new(test_gateway(format!("http://{addr}")));
        let catalog = Catalog::new(gateway, Arc::new(CredentialStore::test_store()));
        let (desktop, relay) = tokio::join!(catalog.snapshot(), catalog.snapshot());
        let snapshot = desktop.unwrap();
        assert!(Arc::ptr_eq(&snapshot, &relay.unwrap()));
        assert!(snapshot.supports_max("m0"));
        for (name, expected) in [
            ("M0", "test__max"),
            ("visible", "test__max"),
            ("test", "test__max"),
            ("test__dev", "test__dev"),
        ] {
            let selected = catalog.resolve(&snapshot, name, Effort::Auto).await.unwrap();
            assert_eq!(selected, ("m0".into(), expected.into(), 31, None));
        }
        assert_eq!(requests.load(Ordering::Relaxed), 1);
        let (a, b) = tokio::join!(catalog.resolve(&snapshot, "m1", Effort::Auto), catalog.resolve(&snapshot, "m1", Effort::Auto));
        for selected in [a, b] {
            assert_eq!(selected.unwrap(), ("m1".into(), "test__max".into(), 32, None));
        }
        assert_eq!(requests.load(Ordering::Relaxed), 2);
        task.abort();
    }

    fn isolated_relay(config: Option<SharedConfig>) -> RelayState {
        let gateway = Arc::new(test_gateway("http://127.0.0.1:1".into()));
        let store = Arc::new(CredentialStore::test_store());
        RelayState {
            key: Arc::new("local-test".into()),
            activity: Activity::default(),
            managed_keys: config,
            catalog: Catalog::new(gateway.clone(), store.clone()),
            gateway,
            store,
            workbuddy: Some(Arc::new(WorkBuddy::unconfigured_for_test())),
            doubao: None,
        }
    }

    #[tokio::test]
    async fn merged_model_ids_route_back_to_the_advertised_provider() {
        let info = |id: &str| ModelInfo {
            config_name: id.into(), display: id.into(), wire: id.into(),
            context: None, max_output: None,
            context_source: "catalog", efforts: None,
        };
        let mut rows = listed_models("trae", &[info("shared"), info("primary")], &[]);
        rows.extend(listed_models("workbuddy", &[info("shared"), info("other")], &[]));
        assert_eq!(rows[0]["id"], "shared（Trae）");
        assert_eq!(rows[1]["id"], "primary（Trae）");
        assert_eq!(rows[2]["id"], "shared（WorkBuddy）");
        assert_eq!(rows[3]["id"], "other（WorkBuddy）");
        let state = isolated_relay(None);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for path in ["/v1/messages", "/v1/v1/chat/completions"] {
            let uri = path.parse().unwrap();
            for row in &rows {
                let raw = json!({"model":row["id"]}).to_string().into();
                let chat = route_chat(&state, &uri, &headers, raw).await.unwrap();
                let provider = if chat.workbuddy.is_some() { "workbuddy" } else { "trae" };
                assert_eq!(provider, row["owned_by"]);
                assert_eq!(chat.reply_id.as_deref(), row["id"].as_str());
                assert_eq!(chat.body["model"], row["config_name"]);
            }
        }
        let body = |model| json!({"model":model}).to_string().into();
        let uri = Uri::from_static("/v1/messages");
        for model in ["shared", "shared[1m]", "trae/shared"] {
            assert!(matches!(route_chat(&state, &uri, &headers, body(model)).await,
                Ok(chat) if chat.workbuddy.is_none() && chat.body["model"] == "shared"));
        }
        for model in ["shared(WorkBuddy)[1m]", "workbuddy/shared", "shared[1m]（WorkBuddy）"] {
            assert!(matches!(route_chat(&state, &uri, &headers, body(model)).await,
                Ok(chat) if chat.workbuddy.is_some() && chat.body["model"] == "shared"));
        }

    }

    #[tokio::test]
    async fn ordinary_keys_select_by_model_and_retired_keys_do_not_gain_access() {
        use crate::relay::config::{ApiKey, ConfigStore};
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::load(dir.path()));
        cfg.update(|c| {
            for p in &mut c.providers { p.enabled = true; }
            for id in ["ordinary", "retired"] {
                c.keys.push(ApiKey {
                    id: id.into(), key: id.into(), name: id.into(),
                    legacy_scope: (id == "retired").then(|| "workbuddy".into()), created_at: String::new(),
                });
            }
        }).await.unwrap();
        let state = isolated_relay(Some(Arc::new(ConfigStore::load(dir.path()))));
        let uri = Uri::from_static("/v1/messages");
        for key in ["ordinary", "local-test", "retired"] {
            let mut headers = HeaderMap::new();
            headers.insert("x-api-key", key.parse().unwrap());
            for (model, wb) in [("shared", false), ("shared（Trae）", false), ("shared（WorkBuddy）", true)] {
                let result = route_chat(&state, &uri, &headers, json!({"model":model}).to_string().into()).await;
                if key == "retired" {
                    assert!(matches!(result, Err(e) if e.status == StatusCode::UNAUTHORIZED));
                } else {
                    assert_eq!(result.unwrap().workbuddy.is_some(), wb);
                }
            }
        }
    }

    #[tokio::test]
    async fn model_selection_updates_both_directories_and_keeps_context_variants_together() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target").join(format!("listing-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(crate::relay::config::ConfigStore::load(&dir));
        let mut state = isolated_relay(Some(config.clone()));
        let models = |other: &str| ["same", other].map(|id| ModelInfo {
            config_name: id.into(), display: id.into(), wire: id.into(),
            context: Some(1_000_000), max_output: Some(8192),
            context_source: "catalog", efforts: None,
        }).to_vec();
        *state.catalog.current.lock().await = Some(Arc::new(CatalogSnapshot {
            entries: vec![json!({})], models: models("trae-only"),
            names: vec![], fetched_at: Instant::now(),
        }));
        state.workbuddy = Some(Arc::new(WorkBuddy::cached_for_test(models("wb-only"))));
        let list = |key: &'static str| {
            let state = state.clone();
            async move {
                let mut headers = HeaderMap::new();
                headers.insert("x-api-key", key.parse().unwrap());
                let response = models_handler(State(state), headers).await;
                assert_eq!(response.status(), StatusCode::OK);
                let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
                let data: Value = serde_json::from_slice(&body).unwrap();
                data["data"].as_array().unwrap().iter().map(|item| {
                    assert_eq!(item["display_name"], model_id(
                        &item["config_name"].as_str().unwrap().replace("[1m]", " (1M)"),
                        item["provider"].as_str().unwrap()));
                    item["id"].as_str().unwrap().to_owned()
                }).collect::<Vec<_>>()
            }
        };
        config.update(|cfg| {
            for p in &mut cfg.providers {
                p.enabled = true;
                p.selected_models = vec![if p.id == "trae" { "same" } else { "wb-only" }.into()];
            }
        }).await.unwrap();
        assert_eq!(list("local-test").await, [
            "same（Trae）", "same[1m]（Trae）", "wb-only（WorkBuddy）", "wb-only[1m]（WorkBuddy）",
        ]);
        config.update(|cfg| {
            for p in &mut cfg.providers {
                p.selected_models.clear();
                p.models_hidden = p.id == "workbuddy";
            }
        }).await.unwrap();
        assert_eq!(list("local-test").await.len(), 4);
        let persisted = crate::relay::config::ConfigStore::load(&dir);
        assert_eq!(persisted.model_selection("workbuddy").await, None);
        assert!(persisted.provider_enabled("workbuddy").await);
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn workbuddy_effort_updates_live_and_survives_restart_without_touching_other_parameters() {
        use crate::relay::config::ConfigStore;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target").join(format!("effort-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(ConfigStore::load(&dir));
        assert_eq!(config.reasoning_effort().await, Effort::Auto);
        config.update(|cfg| {
            cfg.providers.iter_mut().find(|p| p.id == "workbuddy").unwrap().enabled = true;
        }).await.unwrap();
        let state = isolated_relay(Some(config.clone()));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for (setting, expected) in [(Effort::Auto, "low"), (Effort::Max, "max"), (Effort::None, "none")] {
            config.update(|cfg| cfg.settings.reasoning_effort = setting).await.unwrap();
            let raw = json!({"model":"deepseek-v4.1-flash[1m]（WorkBuddy）", "max_tokens":37,
                "messages":[{"role":"user","content":"ok"}], "temperature":0,
                "thinking":{"type":"adaptive"}, "output_config":{"effort":"low"}}).to_string();
            for path in ["/v1/messages", "/v1/chat/completions"] {
                let chat = route_chat(&state, &Uri::from_static(path), &headers, raw.clone().into()).await.unwrap();
                let mut body = if path.ends_with("messages") {
                    let req = convert::workbuddy_from_anthropic(chat.body, &[]).unwrap();
                    workbuddy::chat_body(&req.model, req.messages, req.generation_extra)
                } else {
                    chat.body
                };
                let sent = chat.workbuddy.unwrap().apply_effort(&mut body, chat.effort).await;
                let wire = workbuddy::normalize(body);
                assert_eq!(sent, Some(expected));
                assert_eq!(wire["reasoning_effort"], expected);
                assert_eq!(wire["model"], "deepseek-v4.1-flash");
                assert_eq!(wire["max_tokens"], 37);
                assert_eq!(wire["temperature"], 0);
                assert!(wire.get("thinking").is_none() && wire.get("output_config").is_none());
            }
        }
        let loaded = ConfigStore::load(&dir);
        assert_eq!(loaded.reasoning_effort().await, Effort::None);
        assert_eq!(json!(loaded.get().await.settings)["reasoningEffort"], "none");
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn doubao_tagged_models_route_to_the_doubao_provider() {
        let mut state = isolated_relay(None);
        state.doubao = Some(Arc::new(Doubao::default()));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        let uri = Uri::from_static("/v1/chat/completions");
        for model in [
            "person-deepseek-v4-1-flash-261017（豆包）",
            "doubao/person-deepseek-v4-1-flash-261017",
            "person-deepseek-v4-1-flash-261017[1m]（豆包）",
        ] {
            let raw = json!({"model": model}).to_string().into();
            let chat = route_chat(&state, &uri, &headers, raw).await.unwrap();
            assert!(chat.doubao.is_some(), "{model}");
            assert!(chat.workbuddy.is_none());
            assert_eq!(chat.body["model"], "person-deepseek-v4-1-flash-261017");
            assert_eq!(chat.reply_id.as_deref(), Some(model));
        }
        // 不带标记的裸 id 仍然走 Trae。
        let raw = json!({"model": "person-deepseek-v4-1-flash-261017"}).to_string().into();
        let chat = route_chat(&state, &uri, &headers, raw).await.unwrap();
        assert!(chat.doubao.is_none());
    }

    #[tokio::test]
    async fn disabled_doubao_never_falls_back_to_another_provider() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(crate::relay::config::ConfigStore::load(dir.path()));
        let mut state = isolated_relay(Some(cfg));
        state.doubao = Some(Arc::new(Doubao::default()));
        assert!(provider_models(&state, "doubao", true)
            .await
            .unwrap()
            .is_empty());
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for model in [
            "doubao/5",
            "9(豆包)",
            "person-deepseek-v4-1-flash-261017[1m]（豆包）",
        ] {
            for stream in [false, true] {
                for path in ["/v1/chat/completions", "/v1/messages"] {
                    let body = json!({"model":model, "stream":stream, "messages":[{"role":"user","content":"private"}]});
                    let start = Extension(RequestStarted(Instant::now()));
                    let raw = body.to_string().into();
                    let uri = Uri::from_static(path);
                    let response = if path.ends_with("messages") {
                        anthropic_handler(State(state.clone()), start, uri, headers.clone(), raw)
                            .await
                    } else {
                        openai_handler(State(state.clone()), start, uri, headers.clone(), raw).await
                    };
                    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                    let bytes = axum::body::to_bytes(response.into_body(), 2048)
                        .await
                        .unwrap();
                    assert!(String::from_utf8_lossy(&bytes).contains("豆包供应商未启用"));
                }
            }
        }
        let raw = json!({"model":"doubao/5","messages":[{"role":"user","content":"test"}]});
        let count =
            count_tokens_handler(State(state.clone()), headers, raw.to_string().into()).await;
        assert_eq!(count.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(probe_model(state, "5（豆包）").await.is_err());
    }

    #[tokio::test]
    async fn enabled_doubao_lists_selected_models_and_accepts_probes_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::relay::config::ConfigStore::load(dir.path()));
        config.update(|cfg| {
            let db = cfg.providers.iter_mut().find(|p| p.id == "doubao").unwrap();
            db.enabled = true;
            db.selected_models = vec!["flash".into()];
        }).await.unwrap();
        let mut state = isolated_relay(Some(config));
        state.doubao = Some(Arc::new(Doubao::test_output(&[
            r#"{"type":"result","subtype":"success","is_error":false,"result":{"type":"text","content":"OK"}}"#,
        ])));
        let models = provider_models(&state, "doubao", true).await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "flash（豆包）");
        assert_eq!(models[0]["supported_reasoning_efforts"], json!(["low","high"]));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        let body = json!({"model":"doubao/flash","messages":[{"role":"user","content":"test"}]});
        let count = count_tokens_handler(State(state.clone()), headers, body.to_string().into()).await;
        assert_eq!(count.status(), StatusCode::OK);
        probe_model(state, "flash（豆包）").await.unwrap();
    }

    #[tokio::test]
    async fn doubao_text_completion_serves_both_protocols() {
        check_doubao_response(false, false).await;
    }

    #[tokio::test]
    async fn doubao_stream_emits_sse_for_both_protocols() {
        check_doubao_response(true, false).await;
    }

    #[tokio::test]
    async fn doubao_client_tools_use_the_requested_protocol() {
        for streaming in [false, true] {
            check_doubao_response(streaming, true).await;
        }
    }

    async fn check_doubao_response(stream: bool, tools: bool) {
        let answer = if tools {
            r#"{"calls":[{"name":"Lookup","arguments":{"key":"a"}},{"name":"Lookup","arguments":{"key":"b"}}]}"#
        } else {
            "你好，世界"
        };
        let line=json!({"type":"result","subtype":"success","is_error":false,"result":{"type":"text","content":answer}}).to_string();
        let mut state = isolated_relay(None);
        state.doubao = Some(Arc::new(Doubao::test_output(&[&line])));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for path in ["/v1/messages", "/v1/chat/completions"] {
            let anthropic = path.ends_with("messages");
            let mut body = json!({"model":"flash（豆包）","stream":stream,"messages":[{"role":"user","content":"hi"}]});
            if tools {
                body["tools"] = if anthropic {
                    json!([{"name":"Lookup","input_schema":{"type":"object"}}])
                } else {
                    json!([{"type":"function","function":{"name":"Lookup","parameters":{"type":"object"}}}])
                };
            }
            let start = Extension(RequestStarted(Instant::now()));
            let raw = body.to_string().into();
            let uri = Uri::from_static(path);
            let response = if anthropic {
                anthropic_handler(State(state.clone()), start, uri, headers.clone(), raw).await
            } else {
                openai_handler(State(state.clone()), start, uri, headers.clone(), raw).await
            };
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(text.contains("flash（豆包）"), "{text}");
            if tools {
                assert_eq!(text.matches("Lookup").count(), 2, "{text}");
                assert!(text.contains(if anthropic { "tool_use" } else { "tool_calls" }));
                if stream && anthropic {
                    assert_eq!(text.matches("input_json_delta").count(), 2);
                }
            } else {
                assert_eq!(text.matches("你好，世界").count(), 1, "{text}");
            }
            if stream {
                assert!(text.contains(if anthropic {
                    "event: message_stop"
                } else {
                    "data: [DONE]"
                }));
            }
        }
    }

    #[test]
    fn tool_result_counts_exclude_history_and_skip_trailing_system_reminders() {
        let mut body = json!({"messages":[
            {"role":"user","content":[{"type":"tool_result","is_error":true}]},
            {"role":"assistant","content":[]},
            {"role":"user","content":[{"type":"tool_result","is_error":true},{"type":"tool_result"},{"type":"text"}]},
            {"role":"system","content":"reminder"}
        ]});
        assert_eq!(latest_tool_results(&body), (2, 1));
        body["messages"][2]["content"] = json!("continue");
        assert_eq!(latest_tool_results(&body), (0, 0));
    }

    #[tokio::test]
    async fn effort_reaches_trae_for_claude_code_and_openai_after_alias_resolution() {
        let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new()
            .route(gateway::CATALOG_PATH, post(|| async {
                axum::Json(json!({"config_info_list":[{
                    "config_name":"deepseek-v4.1-flash",
                    "model_detail_list":[{"model_name":"ds__max"}],
                    "reasoning_effort_config":{"support_thinking":true,"options":["light","high","extra_high"]}
                }]}))
            }))
            .route(gateway::CHAT_PATH, post(move |axum::Json(body): axum::Json<Value>| async move {
                send.send(body).unwrap();
                "event: output\ndata: {\"response\":\"OK\"}\n\nevent: done\ndata: {\"finish_reason\":\"stop\"}\n\n"
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw = Arc::new(test_gateway(format!("http://{}", listener.local_addr().unwrap())));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = RelayState::new("local-test".into(),
            Catalog::new(gw, Arc::new(CredentialStore::test_store())), None, None, Activity::default());
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for (path, mut body, expected) in [
            ("/v1/messages", json!({"model":"opus[1m]", "output_config":{"effort":"max"}}), Some("extra_high")),
            ("/v1/chat/completions", json!({"model":"deepseek-v4.1-flash（Trae）","reasoning_effort":"low"}), Some("light")),
            ("/v1/messages", json!({"model":"opus","thinking":{"type":"adaptive"}}), None),
        ] {
            body["messages"] = json!([{"role":"user","content":"OK"}]);
            let start = Extension(RequestStarted(Instant::now()));
            let raw = body.to_string().into();
            let uri = Uri::from_static(path);
            let response = if path.ends_with("messages") {
                anthropic_handler(State(state.clone()), start, uri, headers.clone(), raw).await
            } else {
                openai_handler(State(state.clone()), start, uri, headers.clone(), raw).await
            };
            assert_eq!(response.status(), StatusCode::OK);
            let wire = received.try_recv().unwrap();
            assert_eq!(wire["reasoning_effort_level"].as_str(), expected);
            assert!(wire.get("reasoning_effort").is_none() && wire.get("output_config").is_none());
        }
        task.abort();
    }

    #[tokio::test]
    async fn probe_tracks_real_handler_phases_and_validates_the_stream() {
        let (notify, mut connections) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new()
            .route(gateway::CATALOG_PATH, post(|| async {
                axum::Json(json!({"config_info_list":[{
                    "config_name":"test-model",
                    "model_detail_list":[{"model_name":"test__max"}]
                }]}))
            }))
            .route(gateway::CHAT_PATH, post(move |axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["config_name"], "test-model");
                assert_eq!(body["max_tokens"], 64);
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                notify.send(tx).unwrap();
                sse_response(rx)
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gw = Arc::new(test_gateway(format!("http://{addr}")));
        let activity = Activity::default();
        let state = RelayState::new("local-test".into(),
            Catalog::new(gw, Arc::new(CredentialStore::test_store())), None, None, activity.clone());
        let probe = tokio::spawn(async move { probe_model(state, "test-model[1m]（Trae）").await });
        let tx = tokio::time::timeout(Duration::from_secs(3), connections.recv()).await.unwrap().unwrap();
        let waiting = json!(activity.snapshot(None).await);
        assert_eq!(waiting["requests"][0]["model"], "test-model");
        assert_eq!(waiting["requests"][0]["streaming"], false);
        tx.send(Ok(b"event: output\ndata: {\"reasoning_content\":\"... \"}\n\n".to_vec())).unwrap();
        let update = activity.snapshot(waiting["revision"].as_u64());
        let output = tokio::time::timeout(Duration::from_secs(2), update).await.unwrap();
        assert_eq!(json!(output)["requests"][0]["streaming"], true);
        tx.send(Ok(concat!(
            "event: output\ndata: {\"response\":\"OK\"}\n\n",
            "event: token_usage\ndata: {\"prompt_tokens\":12,\"completion_tokens\":2}\n\n",
            "event: done\ndata: {\"finish_reason\":\"stop\"}\n\n",
        ).as_bytes().to_vec())).unwrap();
        drop(tx);
        let stats = json!(probe.await.unwrap().unwrap());
        assert_eq!(stats["inputTokens"], 12);
        assert_eq!(stats["outputTokens"], 2);
        assert!(stats["firstTextMs"].is_number());
        let id = json!(activity.history.list("trae"))[0]["id"].as_u64().unwrap();
        let detail = json!(activity.history.detail("trae", id));
        assert_eq!(detail["input"], 12);
        assert_eq!(detail["fragments"], 1);
        assert_eq!(detail["raw"], "stop");
        assert!(detail["first"].is_number() && detail["headers"].is_number());
        assert_eq!(detail["row"]["tokens"], 2);
        assert_eq!(json!(activity.snapshot(None).await)["requests"], json!([]));
        upstream.abort();
    }

    #[tokio::test]
    async fn dropped_client_and_rejected_request_both_clear_activity() {
        let state = isolated_relay(None);
        assert!(probe_model(state.clone(), "test（WorkBuddy）").await.is_err());
        let idle = json!(state.activity.snapshot(None).await);
        assert_eq!(idle["requests"], json!([]));
        assert_eq!(idle["revision"], 2);
        assert_eq!(idle["stats"]["workbuddy"]["failed"], 1);
        assert!(idle["stats"]["workbuddy"]["error"].as_str().unwrap().contains("凭据"));
        let pending = state.activity.begin("trae", "test");
        let started = json!(state.activity.snapshot(None).await);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_sse(tx, async move {
            let _pending = pending;
            std::future::pending::<()>().await;
        });
        drop(sse_response(rx));
        let update = state.activity.snapshot(started["revision"].as_u64());
        let cleared = tokio::time::timeout(Duration::from_secs(1), update).await.unwrap();
        assert_eq!(json!(cleared)["requests"], json!([]));
        assert!(json!(state.activity.history.list("trae"))[0]["error"].as_str().unwrap().contains("取消"));
    }

    #[tokio::test]
    async fn provider_switches_apply_without_restarting_the_relay() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target").join(format!("wb-switch-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(crate::relay::config::ConfigStore::load(&dir));
        let app = router(isolated_relay(Some(config.clone())));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let post = |path: &str| client.post(format!("http://{address}{path}"))
            .header("x-api-key", "local-test");
        for enabled in [false, true, false] {
            config.update(|cfg| {
                for p in &mut cfg.providers {
                    p.enabled = p.id == "workbuddy" && enabled;
                }
            }).await.unwrap();
            let count = post("/v1/messages/count_tokens").json(&json!({"model":"test（WorkBuddy）"})).send().await.unwrap();
            assert_eq!(count.status(), if enabled { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE });
            for path in ["/v1/messages", "/v1/chat/completions", "/v1/v1/messages"] {
                let response = post(path).json(&json!({
                    "model":"test（WorkBuddy）", "messages":[{"role":"user","content":"test"}]
                })).send().await.unwrap();
                // When enabled the isolated adapter has no credentials, so
                // it rejects locally without sending a request to either host.
                assert_eq!(response.status(), if enabled { StatusCode::BAD_GATEWAY } else { StatusCode::SERVICE_UNAVAILABLE });
                assert!(response.text().await.unwrap().contains("WorkBuddy"));
            }
            let trae = post("/v1/messages").json(&json!({"model":"test"})).send().await.unwrap();
            assert_eq!(trae.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert!(trae.text().await.unwrap().contains("Trae"));
        }
        task.abort();
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn workbuddy_count_tokens_uses_local_auth_and_both_url_prefixes() {
        let app = router(isolated_relay(None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in ["/v1/messages/count_tokens", "/v1/v1/messages/count_tokens"] {
            let url = format!("http://{address}{path}");
            let denied = client.post(&url).send().await.unwrap();
            assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
            let post = || client.post(&url).header("x-api-key", "local-test");
            let valid = post().json(&json!({"model":"test（WorkBuddy）","messages":[{"role":"user","content":"你好"}]}))
                .send().await.unwrap();
            assert_eq!(valid.status(), StatusCode::OK);
            assert_eq!(valid.json::<Value>().await.unwrap()["input_tokens"], 6);
            let malformed = post().body("{").send().await.unwrap();
            assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
        }
        task.abort();
    }

    #[tokio::test]
    async fn anthropic_tools_keep_an_early_id_and_forward_arguments_immediately() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut streamer = AnthropicStreamer::new(tx);
        let mut reader = gateway::SseReader::new();
        let mut next = || reader.push(&rx.try_recv().unwrap().unwrap()).pop().unwrap();
        let call = |function| StreamEvent::ToolCalls(convert::tool_fragments(&json!([
            {"index": 0, "function": function}
        ])));
        streamer.on_event(StreamEvent::ToolCalls(convert::tool_fragments(&json!([
            {"index": 0, "id": "call_original", "function": {"arguments": "{\"x\":"}}
        ])))).unwrap();
        streamer.on_event(call(json!({"name": "example"}))).unwrap();
        let start = next();
        assert_eq!(start.data["content_block"]["id"], "call_original");
        assert_eq!(next().data["delta"]["partial_json"], "{\"x\":");
        streamer.on_event(call(json!({"arguments": "1}"}))).unwrap();
        assert_eq!(next().data["delta"]["partial_json"], "1}");
        streamer.finish(&StreamResult::new());
        assert_eq!(next().event, "content_block_stop");
        assert_eq!(next().data["delta"]["stop_reason"], "tool_use");
        assert_eq!(next().event, "message_stop");
    }

    #[tokio::test]
    async fn workbuddy_reports_stream_and_nonstream_usage_without_trae_activity() {
        let mock = Router::new().route("/v2/chat/completions", post(|| async {
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"completion_tokens\":19}}\n\n",
                "data: [DONE]\n\n",
            )
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut state = isolated_relay(None);
        state.workbuddy = Some(Arc::new(WorkBuddy::loopback_for_test(listener.local_addr().unwrap())));
        let task = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for (index, stream) in [true, false].into_iter().enumerate() {
            let raw = json!({"model":"shared（WorkBuddy）","stream":stream,"messages":[{"role":"user","content":"test"}]});
            let response = openai_handler(State(state.clone()), Extension(RequestStarted(Instant::now())),
                Uri::from_static("/v1/chat/completions"), headers.clone(), raw.to_string().into()).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
            assert!(std::str::from_utf8(&body).unwrap().contains("ok"));
            let snapshot = json!(state.activity.snapshot(None).await);
            assert!(snapshot["stats"].get("trae").is_none());
            let stats = &snapshot["stats"]["workbuddy"];
            assert_eq!(stats["success"], index + 1);
            assert_eq!(stats["last"]["tokens"], 19);
            let detail = json!(state.activity.history.detail("workbuddy",stats["last"]["id"].as_u64().unwrap()));
            assert_eq!(detail["stream"], stream);
            assert_eq!(detail["row"]["tokens"],19);
            assert_eq!(detail["parts"][1]["text"],"ok");
            assert!(detail["upstream"].as_u64().unwrap()>0);
            assert_eq!(stats["last"]["estimated"], false);
            assert!(stats["last"]["first_ms"].is_number());
        }
        task.abort();
    }

    #[tokio::test]
    async fn workbuddy_stream_delivers_prompt_usage_to_anthropic_clients() {
        let response = axum::http::Response::new(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":448566,\"completion_tokens\":1143}}\n\n",
            "data: [DONE]\n\n",
        )).into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut streamer = AnthropicStreamer::new(tx);
        streamer.start("msg_test", "test");
        let mut result = StreamResult::new();
        collect_openai_stream(response, &mut result, |event| streamer.on_event(event))
            .await
            .unwrap();
        assert_eq!(streamer.finish(&result), (true, true));
        drop(streamer);

        let mut reader = gateway::SseReader::new();
        let mut events = Vec::new();
        while let Some(frame) = rx.recv().await {
            events.extend(reader.push(&frame.unwrap()));
        }
        assert_eq!(events.last().unwrap().event, "message_stop");
        let delta = &events[events.len() - 2];
        assert_eq!(delta.event, "message_delta");
        assert_eq!(delta.data["usage"], json!({"input_tokens": 448566, "output_tokens": 1143}));
    }

    #[tokio::test]
    async fn workbuddy_preserves_split_utf8_and_final_usage_without_newline() {
        let wire = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"你好🌏\"}}]}\r\n\r\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":123}}",
        );
        let chunks = wire.as_bytes().chunks(1).map(Ok::<_, std::io::Error>);
        let body = reqwest::Body::wrap_stream(futures_util::stream::iter(chunks));
        let response = axum::http::Response::new(body).into();
        let mut result = StreamResult::new();
        collect_openai_stream(response, &mut result, |_| Ok(())).await.unwrap();
        assert_eq!(result.text_parts, ["你好🌏"]);
        assert_eq!(result.usage.get("prompt_tokens"), Some(&json!(123)));
    }

    #[tokio::test]
    async fn trae_mixed_sse_line_endings_preserve_usage_and_completion() {
        let wire = concat!(
            "event: output\r\ndata: {\"response\":\"你好\"}\r\n\r\n",
            "event: token_usage\ndata: {\"prompt_tokens\":448566}\n\n",
            "event: done\r\ndata: {\"finish_reason\":\"stop\"}\r\n\r\n",
        );
        let response = axum::http::Response::new(wire).into();
        let mut result = StreamResult::new();
        collect_stream(response, &mut result, |_| Ok(())).await.unwrap();
        assert_eq!(result.text_parts, ["你好"]);
        assert_eq!(result.usage.get("prompt_tokens"), Some(&json!(448566)));
        assert_eq!(result.raw_finish.as_deref(), Some("stop"));
    }

    #[tokio::test]
    async fn keep_alive_releases_stream_immediately_after_last_frame() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let body = sse_response(rx).into_body();
        tx.send(Ok(b"data: [DONE]\n\n".to_vec())).unwrap();
        drop(tx);
        let bytes = tokio::time::timeout(
            Duration::from_millis(500),
            axum::body::to_bytes(body, 1024),
        )
        .await
        .expect("heartbeat held the response open")
        .unwrap();
        assert_eq!(bytes.as_ref(), b"data: [DONE]\n\n");
    }

    #[test]
    fn anthropic_stream_delta_reports_observed_input_usage() {
        for prompt in [Some(441927), Some(0), None] {
            let mut result = StreamResult::new();
            result.usage.insert("completion_tokens".into(), json!(29));
            if let Some(tokens) = prompt {
                result.usage.insert("prompt_tokens".into(), json!(tokens));
            }
            let usage = result.anthropic_delta_usage();
            assert_eq!(usage.get("input_tokens").and_then(Value::as_i64), prompt);
            assert_eq!(usage["output_tokens"], json!(29));
            assert_eq!(usage.get("input_tokens").is_some(), prompt.is_some());
        }
    }

    #[tokio::test]
    async fn timing_distinguishes_headers_reasoning_and_text() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;

        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let gateway = test_gateway(format!("http://{address}"));
            let request = json!({"messages": []});
            let expected = serde_json::to_vec(&request).unwrap();
            let request_len = expected.len();
            let (request_seen, wait_request) = oneshot::channel();
            let (release_headers, wait_headers) = oneshot::channel();
            let (release_reasoning, wait_reasoning) = oneshot::channel();
            let (release_text, wait_text) = oneshot::channel();
            let upstream = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut received = Vec::new();
                while !received.ends_with(&expected) {
                    assert_ne!(socket.read_buf(&mut received).await.unwrap(), 0);
                }
                request_seen.send(()).unwrap();
                wait_headers.await.unwrap();
                socket
                    .write_all(concat!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                        ": heartbeat\n\n",
                        "event: token_usage\ndata: {\"prompt_tokens\":3}\n\n",
                    ).as_bytes())
                    .await
                    .unwrap();
                wait_reasoning.await.unwrap();
                socket
                    .write_all(b"event: output\ndata: {\"reasoning_content\":\"thinking\"}\n\n")
                    .await
                    .unwrap();
                wait_text.await.unwrap();
                socket
                    .write_all(concat!(
                        "event: output\ndata: {\"response\":\"hello\"}\n\n",
                        "event: done\ndata: {\"finish_reason\":\"stop\"}\n\n",
                    ).as_bytes())
                    .await
                    .unwrap();
            });
            let timing = TraeRequestTiming::new(Instant::now(), request_len);
            let send = tokio::spawn(async move { gateway.stream_chat(request, "token", "user").await });
            wait_request.await.unwrap();
            assert!(!send.is_finished());
            let headers_released_at = Instant::now();
            release_headers.send(()).unwrap();
            let (response, upstream_timing) = send.await.unwrap().unwrap();
            assert_eq!(upstream_timing.request_bytes, request_len);
            assert!(upstream_timing.sent_at <= headers_released_at);
            assert!(upstream_timing.headers_at >= headers_released_at);

            let pending = timing.log_fields(&upstream_timing, &StreamResult::new());
            assert!(pending.ends_with("first_content_ms=null first_text_ms=null"));
            let (reasoning_seen, wait_reasoning_seen) = oneshot::channel();
            let collect = tokio::spawn(async move {
                let mut result = StreamResult::new();
                let mut reasoning_seen = Some(reasoning_seen);
                collect_stream(response, &mut result, |event| {
                    if matches!(event, StreamEvent::Reasoning(_)) {
                        reasoning_seen.take().unwrap().send(()).unwrap();
                    }
                    Ok(())
                })
                .await
                .unwrap();
                result
            });
            let reasoning_released_at = Instant::now();
            release_reasoning.send(()).unwrap();
            wait_reasoning_seen.await.unwrap();
            assert!(!collect.is_finished());
            let text_released_at = Instant::now();
            release_text.send(()).unwrap();
            let result = collect.await.unwrap();
            upstream.await.unwrap();

            let first_content = result.first_content_at.unwrap();
            let first_text = result.first_text_at.unwrap();
            assert!(first_content >= reasoning_released_at && first_content <= text_released_at);
            assert!(first_text >= text_released_at);
            assert_eq!(result.text_parts, ["hello"]);
            assert_eq!(result.usage["prompt_tokens"], json!(3));
            let recorded = timing.log_fields(&upstream_timing, &result);
            assert!(recorded.ends_with(&format!(
                "first_content_ms={} first_text_ms={}",
                (first_content - timing.started).as_millis(),
                (first_text - timing.started).as_millis(),
            )));
        })
        .await
        .expect("timing fixture stalled");
    }

    #[test]
    fn finish_reasons_match_client_protocols() {
        for (raw, anthropic, openai) in [
            ("end_turn", "end_turn", "stop"),
            ("stop", "end_turn", "stop"),
            ("length", "max_tokens", "length"),
            ("max_tokens", "max_tokens", "length"),
            ("", "end_turn", "stop"),
            ("upstream_cutoff", "end_turn", "stop"),
            ("stop_sequence", "stop_sequence", "stop"),
            ("tool_use", "tool_use", "tool_calls"),
            ("tool_calls", "tool_use", "tool_calls"),
            ("content_filter", "end_turn", "content_filter"),
            ("function_call", "end_turn", "function_call"),
        ] {
            let finish = normalize_finish_reason(raw, false);
            assert_eq!(
                (finish.anthropic, finish.openai),
                (anthropic, openai),
                "{raw:?}",
            );

            let finish = normalize_finish_reason(raw, true);
            assert_eq!(
                (finish.anthropic, finish.openai),
                ("tool_use", "tool_calls"),
                "{raw:?}",
            );
        }
    }

    #[tokio::test]
    async fn trae_completion_log_preserves_raw_reason_and_usage() {
        let output = "event: output\ndata: {\"response\":\"hello\"}\n\n";
        for (ending, raw_finish, finish, log_fields) in [
            (
                concat!(
                    "event: done\ndata: {\"finish_reason\":\"  upstream\\ncutoff  \"}\n\n",
                    "event: token_usage\ndata: {\"prompt_tokens\":0,\"completion_tokens\":7}\n\n",
                ),
                Some("  upstream\ncutoff  "),
                "  upstream\ncutoff  ",
                r#"raw_finish="  upstream\ncutoff  " prompt_tokens=0 completion_tokens=7"#,
            ),
            (
                "event: done\ndata: {\"finish_reason\":\"\"}\n\n",
                Some(""),
                "stop",
                r#"raw_finish="" prompt_tokens=null completion_tokens=null"#,
            ),
            (
                "event: done\ndata: {}\n\n",
                None,
                "stop",
                "raw_finish=null prompt_tokens=null completion_tokens=null",
            ),
            (
                "",
                None,
                "length",
                "raw_finish=null prompt_tokens=null completion_tokens=null",
            ),
        ] {
            let response = axum::http::Response::new(format!("{output}{ending}")).into();
            let mut result = StreamResult::new();
            collect_stream(response, &mut result, |_| Ok(()))
                .await
                .expect("fixture stream should have content");
            assert_eq!(result.raw_finish.as_deref(), raw_finish);
            assert_eq!(result.finish, finish);
            assert_eq!(
                result.completion_log_fields(),
                format!(
                    "finish={} text=1 reasoning=0 tools=0 {log_fields}",
                    finish.escape_debug(),
                ),
            );
        }
    }

    #[test]
    fn tool_drop_log_counts_fragments_without_complete_calls() {
        let args = json!({"index": 0, "function": {"arguments": "{}"}});
        let named = json!({"index": 0, "id": "call_1", "function": {"name": "example"}});
        for (calls, dropped) in [
            (json!([]), None),
            (json!([args, args]), Some(2)),
            (json!([named, args]), None),
        ] {
            let result = StreamResult {
                tool_parts: convert::tool_fragments(&calls),
                ..StreamResult::new()
            };
            let has_aggregated_tool = !convert::aggregate_tool_calls(&result.tool_parts).is_empty();
            let has_named_tool = result.tool_parts.iter().any(|part| !part.name.is_empty());
            for (protocol, has_tools) in [
                ("anthropic", has_aggregated_tool),
                ("openai", has_named_tool),
            ] {
                let expected = dropped
                    .map(|count| format!("{protocol}/trae tool_calls dropped fragments={count}"));
                assert_eq!(result.tool_drop_log(protocol, !has_tools), expected);
            }
        }
    }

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

    #[tokio::test]
    async fn doubao_missing_final_result_is_a_stream_error() {
        let mut state = isolated_relay(None);
        state.doubao = Some(Arc::new(Doubao::test_output(&[
            r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"partial"}}}"#,
        ])));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        let body =
            json!({"model":"doubao/pro","stream":true,"messages":[{"role":"user","content":"hi"}]});
        let response = anthropic_handler(
            State(state),
            Extension(RequestStarted(Instant::now())),
            Uri::from_static("/v1/messages"),
            headers,
            body.to_string().into(),
        )
        .await;
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("partial")
                && text.contains("event: error")
                && !text.contains("message_stop")
        );
    }
}
