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
use futures_util::{FutureExt as _, StreamExt};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use super::access::authorized;
use super::directory::{Directory, FailedRead, Plans, Session};
use super::activity::{Activity, Pending};
use super::agent_native;
use super::agent_v5;
use super::auth::{Credential, CredentialStore, SharedStore};
use super::config::SharedConfig;
use super::convert::{self, ToolFragment};
use super::effort::Effort;
use super::gateway::{self, Gateway, GatewayConfig, ModelInfo};
use super::workbuddy::{self, WorkBuddy};
use super::ApiError;

mod probe;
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
    session: Session,
    entries: Vec<Value>,
    pub models: Vec<ModelInfo>,
    names: Vec<String>,
    fetched_at: Instant,
}

impl CatalogSnapshot {
    pub fn supports_max(&self, config_name: &str) -> bool {
        self.entries.iter().any(|entry| {
            entry.get("config_name").and_then(Value::as_str) == Some(config_name)
                && entry
                    .get("model_detail_list")
                    .and_then(Value::as_array)
                    .is_some_and(|details| {
                        details.iter().any(|detail| {
                            detail
                                .get("model_name")
                                .and_then(Value::as_str)
                                .is_some_and(|wire| wire.ends_with("__max"))
                        })
                    })
        })
    }
}

pub struct Catalog {
    current: Mutex<Option<Arc<CatalogSnapshot>>>,
    refreshing: Mutex<Option<FailedRead<Session, ApiError>>>,
    plans: Plans<Session>,
    pub updates: std::sync::OnceLock<Activity>,
    gateway: Arc<Gateway>,
    store: SharedStore,
}

impl Catalog {
    pub fn new(gateway: Arc<Gateway>, store: SharedStore) -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(None),
            refreshing: Mutex::new(None),
            plans: Plans::default(),
            updates: Default::default(),
            gateway,
            store,
        })
    }

    pub async fn snapshot(&self) -> Result<Arc<CatalogSnapshot>, ApiError> {
        let current = self.current.lock().await.clone();
        if let Some(snapshot) = &current {
            if !snapshot.entries.is_empty() && snapshot.fetched_at.elapsed() < CATALOG_TTL
                && self.store.catalog_session().await.as_ref() == Some(&snapshot.session) {
                return Ok(snapshot.clone());
            }
        }
        self.refresh(current.as_ref(), false).await
    }

    /// Collapse concurrent cold starts and misses against the same snapshot.
    async fn refresh(
        &self,
        previous: Option<&Arc<CatalogSnapshot>>,
        force: bool,
    ) -> Result<Arc<CatalogSnapshot>, ApiError> {
        let started = Instant::now();
        let mut failed = self.refreshing.lock().await;
        let cred = self.store.get().await.map_err(ApiError::from)?;
        let session = cred.catalog_session();
        if let Some(current) = self.current.lock().await.as_ref() {
            if current.session == session && !previous.is_some_and(|old| Arc::ptr_eq(old, current)) {
                return Ok(current.clone());
            }
        }
        if let Some(error) = failed.as_ref().and_then(|f| f.shared(&session, started, force)) {
            return Err(error);
        }
        let entries = match self.gateway.fetch_catalog(&cred.token, &cred.user_id, "chat_v3").await {
            Ok(entries) => entries,
            Err(error) => {
                let error = ApiError::from(error);
                *failed = Some(FailedRead { key: session, error: error.clone(), at: Instant::now() });
                if let Some(feed) = self.updates.get() {
                    feed.directory_changed("trae");
                }
                return Err(error);
            }
        };
        *failed = None;
        let models = gateway::visible_models(&entries, self.gateway.config.context_profile);
        let names = models
            .iter()
            .map(|model| model.config_name.clone())
            .collect();
        let snapshot = Arc::new(CatalogSnapshot {
            session,
            entries,
            models,
            names,
            fetched_at: Instant::now(),
        });
        let mut slot = self.current.lock().await;
        self.ensure_current(&snapshot).await?;
        *slot = Some(snapshot.clone());
        if let Some(feed) = self.updates.get() {
            feed.directory_changed("trae");
        }
        Ok(snapshot)
    }

    pub async fn reload(&self) -> Result<Arc<CatalogSnapshot>, ApiError> {
        let previous = self.current.lock().await.clone();
        self.refresh(previous.as_ref(), true).await
    }

    async fn ensure_current(&self, snapshot: &CatalogSnapshot) -> Result<(), ApiError> {
        if self.store.catalog_session().await.as_ref() != Some(&snapshot.session) {
            return Err(ApiError::upstream("Trae 账号已变更，已丢弃旧目录。"));
        }
        Ok(())
    }

    async fn plan(&self, snapshot: &CatalogSnapshot, force: bool) -> Result<gateway::MembershipInfo, ApiError> {
        let cred = self.store.get().await.map_err(ApiError::from)?;
        if cred.catalog_session() != snapshot.session {
            return Err(ApiError::upstream("Trae 账号已变更，请刷新目录。"));
        }
        let info = self.plans.get(snapshot.session.clone(), Duration::from_secs(60), force,
            self.gateway.membership(&cred.token, &cred.user_id)).await;
        self.ensure_current(snapshot).await?;
        Ok(info)
    }

    pub async fn directory(&self, force: bool) -> Result<Directory, ApiError> {
        // Rotate an expiring token before selecting a session-scoped snapshot.
        self.store.get().await.map_err(ApiError::from)?;
        let (snapshot, warning) = if force {
            match self.reload().await {
                Ok(snapshot) => (snapshot, None),
                Err(error) => {
                    let cached = self.current.lock().await.clone()
                        .filter(|s| s.fetched_at.elapsed() < CATALOG_TTL)
                        .ok_or_else(|| error.clone())?;
                    self.ensure_current(&cached).await?;
                    (cached, Some(error.message))
                }
            }
        } else {
            (self.snapshot().await?, None)
        };
        let plan = self.plan(&snapshot, force).await?;
        let mut directory = Directory::new(snapshot.models.clone(), plan,
            |m, plan| gateway::model_membership(&m.allowed_identities, plan), warning);
        directory.max_profiles = snapshot.names.iter()
            .filter(|id| snapshot.supports_max(id)).cloned().collect();
        Ok(directory)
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
            let level = catalog
                .models
                .iter()
                .find(|m| m.config_name == name)
                .and_then(|m| m.efforts.as_deref())
                .and_then(|levels| effort.trae(levels));
            Ok((name, wire, source, level))
        };
        match lookup(snapshot) {
            Err(gateway::GatewayError::ModelNotFound(_)) => {
                let updated = self.refresh(Some(snapshot), false).await?;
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
        }
    }

    /// Plan check for a particular Trae model before contacting the upstream.
    async fn trae_blocked(&self, model: &str) -> Option<ApiError> {
        let Ok(snapshot) = self.catalog.snapshot().await else {
            return None;
        };
        let info = snapshot.models.iter().find(|m| m.config_name == model)?;
        if info.allowed_identities.is_empty() {
            return None;
        }
        let membership = self.catalog.plan(&snapshot, false).await.ok()?;
        let lock = gateway::model_membership(&info.allowed_identities, &membership);
        lock.locked
            .then(|| ApiError::membership(lock.reason.unwrap_or_else(|| "需要会员。".into())))
    }

    async fn workbuddy_blocked(&self, wb: &WorkBuddy, model: &str) -> Option<ApiError> {
        let tiers = wb.membership_tiers_from_local();
        if tiers.is_empty() {
            return None;
        }
        let membership = wb.membership(false).await.ok()?;
        let lock = workbuddy::model_membership(model, &tiers, &membership);
        lock.locked
            .then(|| ApiError::membership(lock.reason.unwrap_or_else(|| "需要会员。".into())))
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
        Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "WorkBuddy 供应商未启用。",
        ))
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
            .route(
                &format!("{path}/messages/count_tokens"),
                post(count_tokens_handler),
            )
            .route(&format!("{path}/queue/status"), get(queue_status_handler));
    }
    router = router.route("/queue/status", get(queue_status_handler));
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
        selected = match resolve_selector(&state, model).await {
            Ok((hint, _)) => hint,
            Err(e) => return e.into_response(),
        };
    }
    if selected == Some("workbuddy") {
        if let Err(e) = state.workbuddy().await {
            return e.into_response();
        }
    } else if !state.provider_enabled("trae").await {
        return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Trae 供应商未启用。")
            .into_response();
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
        ("(Trae)", "trae"),
        ("(WorkBuddy)", "workbuddy"),
    ] {
        if let Some(bare) = trimmed.strip_suffix(suffix) {
            return (Some(provider), bare.trim());
        }
    }
    if let Some(rest) = trimmed.strip_prefix("workbuddy/") {
        return (Some("workbuddy"), rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("trae/") {
        return (Some("trae"), rest.trim());
    }
    (None, trimmed)
}

pub fn model_id(name: &str, provider: &str) -> String {
    let label = match provider {
        "workbuddy" => "WorkBuddy",
        _ => "Trae",
    };
    format!("{name}（{label}）")
}

pub fn valid_auto_target(target: &str) -> bool {
    let (provider, name) = split_provider(target);
    provider.is_some_and(|id| {
        !name.is_empty() && split_provider(name).0.is_none() && model_id(name, id) == target
    })
}

async fn resolve_selector(
    state: &RelayState,
    requested: &str,
) -> Result<(Option<&'static str>, String), ApiError> {
    let mut selector = convert::strip_context_suffix(requested);
    if selector == "auto" {
        let Some(config) = &state.managed_keys else {
            return Err(ApiError::bad_request(
                "请在 A3 的 Auto 模式中设置映射模型。",
            ));
        };
        selector = config.auto_model().await;
        if !valid_auto_target(&selector) {
            return Err(ApiError::bad_request("Auto 映射无效，请重新选择模型。"));
        }
    }
    let (hint, bare) = split_provider(&selector);
    let model = convert::strip_context_suffix(bare);
    check_hint(hint, split_provider(&model).0)?;
    Ok((hint, model))
}

fn check_hint(scope: Option<&str>, hint: Option<&str>) -> Result<(), ApiError> {
    if let (Some(expected), Some(actual)) = (scope, hint) {
        if actual != expected {
            return Err(ApiError::bad_request(format!(
                "当前路由仅限 {expected}，模型标记为 {actual}。"
            )));
        }
    }
    Ok(())
}

struct RoutedChat<'a> {
    body: Value,
    effort: Effort,
    workbuddy: Option<&'a WorkBuddy>,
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
    let requested = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let (hint, model) = resolve_selector(state, requested).await?;
    let reply_id = hint.map(|_| requested.to_owned());
    if model.is_empty() {
        return Err(ApiError::bad_request("需要 model 字段。"));
    }
    let client_model = requested.to_owned();
    body["model"] = Value::String(model);
    let stripped_queue_lines = super::queue::strip_queue_lines_from_messages(&mut body);
    if stripped_queue_lines > 0 {
        super::log::write(&format!(
            "trae stripped {stripped_queue_lines} A3 queue notice lines from history"
        ));
    }
    let workbuddy = if hint == Some("workbuddy") {
        Some(state.workbuddy().await?)
    } else {
        None
    };
    // A bare id still routes to Trae, so only check Trae when WorkBuddy did not claim it.
    if workbuddy.is_none() && !state.provider_enabled("trae").await {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Trae 供应商未启用。",
        ));
    }
    let provider = if workbuddy.is_some() {
        "workbuddy"
    } else {
        "trae"
    };
    // Enforce membership before creating an upstream request. A literal id
    // that bypasses the client UI cannot use a plan-gated model.
    let blocked = if let Some(wb) = workbuddy {
        state
            .workbuddy_blocked(wb, body["model"].as_str().unwrap_or_default())
            .await
    } else {
        state
            .trae_blocked(body["model"].as_str().unwrap_or_default())
            .await
    };
    if let Some(error) = blocked {
        return Err(error);
    }
    let source = request_source(&uri, &headers);
    let mut activity = state
        .activity
        .start(provider, body["model"].as_str().unwrap(), source);
    if source == "模型测速" {
        activity.set_cancel_reason("测速超时或已停止");
    }
    let queue_text_off = headers
        .get("x-a3-queue-text")
        .and_then(|v| v.to_str().ok())
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
        .unwrap_or(false);
    activity.set_queue_text_enabled(!queue_text_off);
    activity.trace.request(
        &body,
        bytes,
        &client_model,
        uri.path().ends_with("/messages"),
    );
    activity.publish();
    let setting = match &state.managed_keys {
        Some(config) => config.reasoning_effort().await,
        None => Effort::Auto,
    };
    let effort = setting.requested(&body);
    Ok(RoutedChat {
        body,
        workbuddy,
        reply_id,
        activity,
        effort,
    })
}

fn request_source(uri: &Uri, headers: &HeaderMap) -> &'static str {
    let agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if agent.contains("a3switch-probe") {
        "模型测速"
    } else if agent.contains("harness") || agent.contains("dsh-desktop") {
        "Harness"
    } else if agent.contains("claude-code") {
        "Claude Code"
    } else if agent.contains("cherry-studio") {
        "Cherry Studio"
    } else if uri.path().ends_with("/messages") {
        "Messages 客户端"
    } else {
        "OpenAI 兼容客户端"
    }
}

/// Local queue status feed for host bridges (status line scripts, plugins).
/// Carries only model names and queue positions/timing, never prompts or keys.
async fn queue_status_handler(State(state): State<RelayState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let queues = state.activity.queues.snapshot();
    (
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({
            "version": 1,
            "now": chrono::Utc::now().timestamp_millis(),
            "queues": queues,
        })),
    )
        .into_response()
}

async fn models_handler(State(state): State<RelayState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.key, state.managed_keys.as_deref()).await {
        return ApiError::unauthorized().into_response();
    }
    let target = match &state.managed_keys {
        Some(config) => config.auto_model().await,
        None => String::new(),
    };
    let (trae, wb) = tokio::join!(
        provider_models(&state, "trae", true, &target),
        provider_models(&state, "workbuddy", state.workbuddy.is_some(), &target),
    );
    let mut data = Vec::new();
    let mut first_error = None;
    for (label, result) in [("trae", trae), ("workbuddy", wb)] {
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
    data.sort_by_key(|row| match row["id"].as_str() {
        Some("auto") => 0,
        Some(super::config::DEFAULT_AUTO_MODEL) => 1,
        _ if super::config::cache_recommended(
            row["provider"].as_str().unwrap_or_default(),
            row["config_name"]
                .as_str()
                .unwrap_or_default()
                .trim_end_matches("[1m]"),
        ) =>
        {
            2
        }
        _ => 3,
    });
    axum::Json(json!({"object":"list", "data":data})).into_response()
}

async fn provider_models(
    state: &RelayState,
    provider: &'static str,
    include: bool,
    target: &str,
) -> Result<Vec<Value>, ApiError> {
    if !include {
        return Ok(Vec::new());
    }
    let (scope, name) = split_provider(target);
    let mapped = scope == Some(provider) && valid_auto_target(target);
    let selected = match &state.managed_keys {
        Some(config) => config.model_selection(provider).await,
        None => Some(Vec::new()),
    };
    if selected.is_none() && !(mapped && state.provider_enabled(provider).await) {
        return Ok(Vec::new());
    }
    // The alias is independent of which direct model IDs the client can discover.
    // Catalog membership is attached to every returned row, including auto, so
    // clients can disable a plan-gated choice rather than hitting a 403.
    let directory = if provider == "trae" {
        state.catalog.directory(false).await?
    } else {
        state.workbuddy().await?.directory(false).await
            .map_err(|e| ApiError::upstream(e.to_string()))?
    };
    directory_rows(provider, selected.as_deref(), mapped.then_some(name), &directory)
}

fn directory_rows(
    provider: &str,
    selected: Option<&[String]>,
    target: Option<&str>,
    directory: &super::directory::Directory,
) -> Result<Vec<Value>, ApiError> {
    let models = &directory.models;
    let membership = &directory.membership;
    let mut data = selected
        .map(|ids| listed_models(provider, models, ids))
        .unwrap_or_default();
    if let Some(name) = target {
        if let Some(model) = models.iter().find(|m| m.config_name == name) {
            let mut alias = listed_models(provider, std::slice::from_ref(model), &[]).remove(0);
            alias["id"] = json!("auto");
            alias["config_name"] = json!("auto");
            alias["display_name"] = json!("Auto");
            // Clients group the model menu by `owned_by`; keep auto out of a provider group.
            alias["owned_by"] = json!("自动选择");
            data.push(alias);
        }
    }
    for item in &mut data {
        let config_name = item["config_name"]
            .as_str()
            .unwrap_or_default();
        let target_id = target.filter(|_| item["id"] == "auto").unwrap_or(config_name);
        let lock = directory.access.get(target_id)
            .or_else(|| directory.access.get(target_id.trim_end_matches("[1m]")))
            .ok_or_else(|| ApiError::upstream("模型与目录权限快照不一致。"))?;
        item["locked"] = json!(lock.locked);
        item["require_membership"] = json!(lock.require_membership);
        item["membership_status"] = json!(membership.status);
        item["membership_plan"] = json!(membership.plan);
        if let Some(reason) = &lock.reason {
            item["lock_reason"] = json!(reason);
        }
    }
    Ok(data)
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
            if let Some(multiplier) = model.credit_multiplier {
                item["credit_multiplier"] = json!(multiplier);
            }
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
            add(
                &format!("{}[1m]", model.config_name),
                &format!("{} (1M)", model.display),
            );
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
    let mut body = response
        .bytes_stream()
        .chain(futures_util::stream::iter([eof]));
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
                result.merge_usage(usage);
                // The charge is a per-request total, not an incremental stream delta.
                if let Some(credit) = usage["credit"].as_f64().filter(|n| *n >= 0.0) {
                    result.credit = Some(credit);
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
    if result.text_parts.is_empty()
        && result.reasoning_parts.is_empty()
        && result.tool_parts.is_empty()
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
        if let Some(queue) = gateway::queue_event(&ev.event, &ev.data) {
            on_event(StreamEvent::Queue(queue))?;
            continue;
        }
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
                result.merge_usage(&ev.data);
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
                if let Some(denied) = super::error::trae_denial(&ev.data) {
                    return Err(denied);
                }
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
    if result.text_parts.is_empty()
        && result.reasoning_parts.is_empty()
        && result.tool_parts.is_empty()
    {
        return Err(ApiError::upstream("Trae 未返回内容。"));
    }
    Ok(())
}

#[derive(Default)]
struct StreamResult {
    /// Settled native commercial record, never guessed from placeholders.
    native_billed: Option<gateway::SettledUsage>,
    native_stream: Option<Value>,
    text_parts: Vec<String>,
    reasoning_parts: Vec<String>,
    tool_parts: Vec<ToolFragment>,
    usage: Map<String, Value>,
    credit: Option<f64>,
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

    fn merge_usage(&mut self, data: &Value) {
        for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
            if let Some(n) = data[key].as_u64() {
                self.usage.insert(key.into(), json!(n));
            }
        }
        // WorkBuddy can report zero in its compatibility fields alongside a real hit.
        let read = [
            &data["prompt_tokens_details"]["cached_tokens"],
            &data["prompt_cache_hit_tokens"],
            &data["cache_read_input_tokens"],
            &data["cached_tokens"],
        ]
        .into_iter()
        .filter_map(Value::as_u64)
        .max();
        let write = [
            &data["cache_creation_input_tokens"],
            &data["prompt_cache_write_tokens"],
        ]
        .into_iter()
        .filter_map(Value::as_u64)
        .max();
        if let Some(n) = read {
            self.usage
                .entry("prompt_tokens_details")
                .or_insert_with(|| json!({}))["cached_tokens"] = json!(n);
        }
        if let Some(n) = write {
            self.usage
                .insert("cache_creation_input_tokens".into(), json!(n));
        }
    }

    fn merge_v5_usage(&mut self, usage: &Value) {
        self.native_stream = Some(usage.clone());
        self.refresh_native_usage();
    }

    fn apply_native_settlement(&mut self, bill: &gateway::SettledUsage) {
        self.native_billed = Some(bill.clone());
        self.credit = bill.credits;
        self.refresh_native_usage();
    }

    // Build a projection of the two independent observations. Never feed a
    // reconciled counter back into the stream sample, even on late settlement.
    fn refresh_native_usage(&mut self) {
        let stream = self.native_stream.as_ref();
        let bill = self.native_billed.as_ref();
        let count = |k: &str| stream.and_then(|v| v.get(k)).and_then(Value::as_u64);
        let sin = count("prompt_tokens");
        let sout = count("completion_tokens");
        let sr = count("cache_read_input_tokens");
        let sw = count("cache_creation_input_tokens");
        let input = bill.and_then(|b| b.input_tokens).or(sin);
        let output = bill.and_then(|b| b.output_tokens).or(sout);
        // A stream zero is often a placeholder. A settled explicit zero is
        // measured. A partial bill may use positive SSE counters only when
        // the prompt denominator hasn't changed.
        let fallback = |n: Option<u64>| n.filter(|&v| v > 0 && sin == input);
        let mut read = bill.and_then(|b| b.cache_read).or_else(|| fallback(sr));
        let mut write = bill.and_then(|b| b.cache_write).or_else(|| fallback(sw));
        let fits = |r: Option<u64>, w: Option<u64>| input.map_or(true, |n|
            r.unwrap_or(0).checked_add(w.unwrap_or(0)).is_some_and(|sum| sum <= n)
        );
        if !fits(read, write) {
            // The missing bucket may have been filled on a different basis.
            read = bill.and_then(|b| b.cache_read);
            write = bill.and_then(|b| b.cache_write);
            if !fits(read, write) {
                read = None;
                write = None;
            }
        }
        let mut out = Map::new();
        if let Some(n) = input { out.insert("prompt_tokens".into(), json!(n)); }
        if let Some(n) = output { out.insert("completion_tokens".into(), json!(n)); }
        if let (Some(i), Some(o)) = (input, output) {
            out.insert("total_tokens".into(), json!(i.saturating_add(o)));
        }
        if let Some(n) = count("reasoning_tokens").filter(|&n| n > 0) {
            out.insert("completion_tokens_details".into(), json!({"reasoning_tokens":n}));
        }
        if let Some(n) = read {
            out.insert("prompt_tokens_details".into(), json!({"cached_tokens":n}));
            out.insert("cache_read_input_tokens".into(), json!(n));
        }
        if let Some(n) = write {
            out.insert("cache_creation_input_tokens".into(), json!(n));
        }
        if read.is_none() && write.is_none() && (bill.is_some() || sr.is_some() || sw.is_some()
            || stream.is_some_and(|v| v["magpie_cache_unknown"] == true)) {
            out.insert("magpie_cache_unknown".into(), json!(true));
        }
        // Only allowlisted counts, never billing/session identifiers or previews.
        out.insert("trae_usage_sources".into(), json!({
            "stream":stream.map(|_| json!({"input":sin,"output":sout,"read":sr,"write":sw})),
            "billing":bill.map(|b| json!({"input":b.input_tokens,"output":b.output_tokens,
                "read":b.cache_read,"write":b.cache_write}))
        }));
        self.usage = out;
    }

    /// OpenAI-compatible usage with settled native credits when available.
    /// No credit fields when the ledger is pending or refused.
    fn outgoing_usage(&self) -> Option<Value> {
        if self.usage.is_empty() && self.native_billed.is_none() {
            return None;
        }
        let mut usage = Value::Object(self.usage.clone());
        if let Some(bill) = &self.native_billed {
            if let Some(value) = bill.credits {
                usage["credit"] = json!(value);
                usage["credits_float"] = json!(bill.credits_float.unwrap_or(value));
                if !bill.credits_by_source.is_empty() {
                    usage["credits_by_source"] = Value::Object(bill.credits_by_source.clone());
                }
                usage["credit_source"] = json!("trae_native_billing");
            }
        }
        Some(usage)
    }

    fn cache_counts(&self) -> (Option<u64>, Option<u64>) {
        let read = self
            .usage
            .get("prompt_tokens_details")
            .and_then(|v| v["cached_tokens"].as_u64());
        let write = self
            .usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64);
        (read, write)
    }

    fn outgoing_anthropic_usage(&self) -> Value {
        let mut usage = self.anthropic_delta_usage();
        if let Some(sources) = self.usage.get("trae_usage_sources") {
            usage["trae_usage_sources"] = sources.clone();
        }
        if let Some(bill) = &self.native_billed {
            if let Some(value) = bill.credits {
                usage["credit"] = json!(value);
                usage["credits_float"] = json!(bill.credits_float.unwrap_or(value));
                if !bill.credits_by_source.is_empty() {
                    usage["credits_by_source"] = Value::Object(bill.credits_by_source.clone());
                }
                usage["credit_source"] = json!("trae_native_billing");
            }
        }
        usage
    }

    fn anthropic_delta_usage(&self) -> Value {
        let output_tokens = self
            .usage
            .get("completion_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let mut usage = json!({"output_tokens": output_tokens});
        let (read, write) = self.cache_counts();
        // OpenAI counts the whole prompt. Anthropic reports three disjoint buckets.
        if let Some(total) = self.usage.get("prompt_tokens").and_then(Value::as_u64) {
            usage["input_tokens"] = json!(total);
            let Some(rest) = total
                .checked_sub(read.unwrap_or(0))
                .and_then(|v| v.checked_sub(write.unwrap_or(0)))
            else {
                return usage;
            };
            usage["input_tokens"] = json!(rest);
        }
        if let Some(n) = read {
            usage["cache_read_input_tokens"] = json!(n);
        }
        if let Some(n) = write {
            usage["cache_creation_input_tokens"] = json!(n);
        }
        usage
    }

    fn anthropic_response_usage(&self) -> Value {
        let mut usage = self.anthropic_delta_usage();
        if usage.get("input_tokens").is_none() {
            usage["input_tokens"] = json!(0);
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
    Queue(gateway::QueueEvent),
}

impl StreamEvent {
    fn record(&self, activity: &mut Pending) {
        if let Self::Queue(event) = self {
            let _ = activity.queue(*event);
            return;
        }
        match self {
            Self::Text(text) => activity.trace.text(text),
            Self::Reasoning(_) => activity.trace.thought(),
            Self::ToolCalls(parts) => {
                for part in parts {
                    activity.trace.tool(part);
                }
            }
            Self::Queue(_) => unreachable!(),
        }
        activity.progress(self.units());
    }

    // Approximate four ASCII characters or one CJK character per token.
    fn units(&self) -> u64 {
        let count = |s: &str| {
            s.chars()
                .map(|c| if c.is_ascii() { 1u64 } else { 4 })
                .sum::<u64>()
        };
        match self {
            Self::Text(t) | Self::Reasoning(t) => count(t),
            Self::ToolCalls(parts) => parts
                .iter()
                .map(|p| count(&p.name) + count(&p.arguments))
                .sum(),
            Self::Queue(_) => 0,
        }
    }
}

/// Complete native v5 lifecycle adapter for the existing OpenAI/Anthropic
/// stream result type.
async fn collect_v5(
    response: reqwest::Response,
    receipt: gateway::NativeReceipt,
    declared: Vec<agent_v5::ToolDecl>,
    gateway: Arc<Gateway>,
    result: &mut StreamResult,
    mut on_event: impl FnMut(StreamEvent) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let bill_gateway = gateway.clone();
    let history_key = receipt.history_key;
    let bill_token = receipt.token.clone();
    let bill_base = receipt.base_url.clone();
    let bill_turn = receipt.continuation.user_message_id.clone();
    let first = (response, receipt, declared);
    let mut saw_output = false;
    let mut saw_reasoning = false;
    let run = agent_v5::run_v5_stream(
        first,
        |sealed, token, uid, base_url| {
            let gateway = gateway.clone();
            let token = token.to_string();
            let uid = uid.to_string();
            let base_url = base_url.to_string();
            async move {
                gateway
                    .send_v5_continuation(token, uid, base_url, sealed)
                    .await
            }
            .boxed()
        },
        move || {
            let gateway = bill_gateway.clone();
            let token = bill_token.clone();
            let base_url = bill_base.clone();
            let turn = bill_turn.clone();
            async move { gateway::settle_native_turn(&gateway, &base_url, &token, &turn).await }
                .boxed()
        },
        |ev| {
            let mapped = match ev {
                agent_v5::V5StreamEvent::Text(t) => {
                    if result.first_text_at.is_none() {
                        result.first_text_at = Some(Instant::now());
                    }
                    result.first_content_at.get_or_insert_with(Instant::now);
                    saw_output = true;
                    result.text_parts.push(t.clone());
                    Some(StreamEvent::Text(t))
                }
                agent_v5::V5StreamEvent::Reasoning(t) => {
                    result.first_content_at.get_or_insert_with(Instant::now);
                    saw_reasoning = true;
                    result.reasoning_parts.push(t.clone());
                    Some(StreamEvent::Reasoning(t))
                }
                agent_v5::V5StreamEvent::ToolCalls(parts) => {
                    result.first_content_at.get_or_insert_with(Instant::now);
                    result.tool_parts.extend(parts.clone());
                    Some(StreamEvent::ToolCalls(parts))
                }
                agent_v5::V5StreamEvent::Queue(queue) => Some(StreamEvent::Queue(queue)),
                agent_v5::V5StreamEvent::Settlement(Some(billed)) => {
                    result.apply_native_settlement(&billed);
                    None
                }
                agent_v5::V5StreamEvent::Settlement(None) => None,
                agent_v5::V5StreamEvent::Usage(usage) => {
                    result.merge_v5_usage(&usage);
                    None
                }
                agent_v5::V5StreamEvent::Done {
                    finish_reason,
                    tool_calls,
                } => {
                    if tool_calls {
                        result.finish = "tool_calls".into();
                    } else if let Some(reason) = finish_reason {
                        result.raw_finish = Some(reason.clone());
                        result.finish = if matches!(
                            reason.as_str(),
                            "max_tokens" | "length" | "content_filter"
                        ) {
                            if reason == "max_tokens" {
                                "length".into()
                            } else {
                                reason
                            }
                        } else {
                            "stop".into()
                        };
                    }
                    None
                }
            };
            if let Some(event) = mapped {
                on_event(event)?;
            }
            Ok(())
        },
    )
    .await;
    let continuation = run?;
    if !saw_output && !saw_reasoning && result.tool_parts.is_empty() {
        return Err(ApiError::upstream(
            "Trae 原生 v5 未返回文本、推理或客户端工具调用。",
        ));
    }
    if continuation.added_history >= 2 && matches!(result.finish.as_str(), "stop" | "tool_calls") {
        gateway.history.save(history_key, continuation, &result.text_parts.concat(), &result.tool_parts);
    }
    Ok(())
}

fn log_trae_route(
    protocol: &str,
    request_id: &str,
    wire: &str,
    native: Option<&gateway::NativeReceipt>,
) {
    match native {
        Some(receipt) => super::log::write(&format!(
            "{protocol}/trae route=native_v5 request_id={request_id} wire={wire:?} conversation_tag={} model={} function={} effort={} history={} {}",
            short_sha256(receipt.continuation.turn["conversation_id"].as_str().unwrap_or("").as_bytes()),
            receipt.model.config_name, receipt.model.function, receipt.model.level,
            receipt.history_reason, cache_fingerprint(&receipt.template, &receipt.declared),
        )),
        None => super::log::write(&format!("{protocol}/trae route=raw_chat request_id={request_id} wire={wire:?}")),
    }
}

/// Short diagnostic digest of the transmitted bytes. History references
/// cannot tell us which full prefix the upstream reconstructed.
fn short_sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn cache_fingerprint(template: &Value, declared: &[agent_v5::ToolDecl]) -> String {
    let input = &template["input"];
    let (kind, payload) = if let Some(results) = input.get("tool_results") {
        ("tool_results", &results["results"])
    } else if let Some(user) = input.get("user_message") {
        ("user_message", &user["messages"])
    } else {
        ("other", input)
    };
    let refs = &template["history_id_list"];
    let prompt = input["user_message"]["messages"][0]["text_content"].as_str();
    let prefix = prompt.map(|p| {
        let end = p.char_indices().nth(4096).map_or(p.len(), |(i, _)| i);
        short_sha256(&p.as_bytes()[..end])
    }).unwrap_or_else(|| "unavailable".into());
    let tools: Vec<_> = declared.iter().map(|t| (&t.name, &t.description, &t.schema)).collect();
    let bytes = payload.to_string();
    format!(
        "input={kind} refs={} history_sha256={} prompt_sha256={} prompt_bytes={} prompt_prefix4k_sha256={prefix} tools_sha256={} tools_count={}",
        refs.as_array().map_or(0, Vec::len),
        short_sha256(refs.to_string().as_bytes()),
        short_sha256(bytes.as_bytes()),
        prompt.map_or(bytes.len(), str::len),
        short_sha256(&serde_json::to_vec(&tools).expect("string tuples")),
        declared.len(),
    )
}

fn record_outcome(activity: &mut Pending, result: &StreamResult, outcome: &Result<(), ApiError>) {
    if let Some(sources) = result.usage.get("trae_usage_sources") {
        super::log::write(&format!("trae v5 usage sources={sources} projected={:?}", result.cache_counts()));
    }
    activity.trace.cost(result.cache_counts(), result.credit);
    activity.trace.cache_unknown(
        result
            .usage
            .get("magpie_cache_unknown")
            .and_then(Value::as_bool)
            == Some(true),
    );
    activity.trace.outcome(
        result.usage.get("prompt_tokens").and_then(Value::as_u64),
        result.raw_finish.as_deref(),
    );
    match outcome {
        Ok(()) => activity.complete(
            result
                .usage
                .get("completion_tokens")
                .and_then(Value::as_u64),
        ),
        Err(e) => activity.fail(e),
    }
}

fn failed(activity: &mut Pending, error: ApiError) -> Response {
    activity.fail(&error);
    error.into_response()
}

async fn auto_switch_enabled(state: &RelayState, provider: &str) -> bool {
    let Some(config) = &state.managed_keys else {
        return false;
    };
    config
        .get()
        .await
        .providers
        .iter()
        .any(|entry| entry.id == provider && entry.enabled && entry.auto_switch)
}

async fn note_account_switch(state: &RelayState, provider: &'static str) {
    state.activity.account_switched(provider);
    if let Some(config) = &state.managed_keys {
        let _ = config
            .update(|cfg| {
                if let Some(entry) = cfg.providers.iter_mut().find(|entry| entry.id == provider) {
                    entry.last_checkin_at = None;
                    entry.last_workbuddy_checkin = None;
                }
            })
            .await;
    }
}

/// A reset timestamp in the past (clock skew) must not disable an account
/// forever; use a short fallback window when upstream provides none.
fn limit_until(reset_at: Option<i64>, now: i64) -> i64 {
    match reset_at {
        Some(until) if until > now && until <= now + 14 * 24 * 3600 => until,
        Some(until) if until > now + 14 * 24 * 3600 => now + 14 * 24 * 3600,
        _ => now + 300,
    }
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

fn chunk(
    model: &str,
    request_id: &str,
    delta: Value,
    finish: Option<&str>,
    usage: Option<&Value>,
) -> Value {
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
    activity: &mut Pending,
    provider: &str,
    model: &str,
    requested: Effort,
    applied: Option<&'static str>,
) {
    activity.resolved(model, applied);
    if requested != Effort::Auto {
        super::log::write(&format!(
            "{provider} effort model={:?} requested={} sent={}",
            model.chars().take(96).collect::<String>(),
            requested.name(),
            applied.unwrap_or("default"),
        ));
    }
}

fn trae_limit_detail(error: &gateway::GatewayError) -> Option<(Option<i64>, String)> {
    let gateway::GatewayError::Http { status, body } = error else {
        return None;
    };
    let limited = *status == 429
        || body.contains("\"code\":429")
        || body.contains("\"code\": 429")
        || body.contains("频率限制")
        || body.contains("额度不足")
        || body.contains("rate limit");
    if !limited {
        return None;
    }
    let payload = serde_json::from_str::<Value>(body).ok();
    let mut reset_at = payload
        .as_ref()
        .and_then(|value| {
            value
                .get("resetAt")
                .or_else(|| value.get("reset_at"))
                .and_then(Value::as_i64)
        })
        .or_else(|| workbuddy::http_error_info(body).reset_at);
    if reset_at.is_none() {
        if let Some(index) = body.find("\"reset_at\":") {
            let digits: String = body[index + "\"reset_at\":".len()..]
                .trim_start()
                .chars()
                .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
                .collect();
            reset_at = digits.parse().ok();
        }
    }
    let message = payload
        .as_ref()
        .and_then(|value| {
            ["msg", "message"]
                .iter()
                .find_map(|key| value.get(*key).and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| workbuddy::http_error_info(body).msg)
        .unwrap_or_else(|| format!("HTTP {status}"));
    Some((reset_at, message))
}

/// Trae counterpart of `send_workbuddy_with_failover`: record a 429 cooldown,
/// switch to a healthy backup when enabled, and retry once.
async fn send_trae_with_failover(
    state: &RelayState,
    upstream: &Value,
    model: &str,
    mut cred: Credential,
) -> Result<(reqwest::Response, gateway::ChatTiming), ApiError> {
    let auto = auto_switch_enabled(state, "trae").await;
    let mut retried = false;
    loop {
        let failed_uid = state.store.active_uid().await;
        match state
            .gateway
            .stream_chat(upstream.clone(), &cred.token, &cred.user_id)
            .await
        {
            Ok(ok) => {
                if let Some(uid) = failed_uid.as_deref() {
                    state.store.clear_account_limit(uid, model).await;
                }
                return Ok(ok);
            }
            Err(error) => {
                if let Some((reset_at, reason)) = trae_limit_detail(&error) {
                    let now = chrono::Utc::now().timestamp();
                    let until = limit_until(reset_at, now);
                    if let Some(uid) = failed_uid.as_deref() {
                        let scope = (!model.is_empty()).then_some(model);
                        state
                            .store
                            .record_account_limit(uid, scope, until, &reason)
                            .await;
                        if auto {
                            if !retried {
                                match state
                                    .store
                                    .failover_after_limit(&state.gateway, uid, model)
                                    .await
                                {
                                    Ok(Some(_)) => {
                                        if let Ok(next) = state.store.get().await {
                                            cred = next;
                                            retried = true;
                                            note_account_switch(state, "trae").await;
                                            super::log::write(
                                                "trae rate limited; switched account and retrying once",
                                            );
                                            continue;
                                        }
                                    }
                                    Ok(None) => super::log::write(
                                        "trae rate limited; no available backup account",
                                    ),
                                    Err(e) => super::log::write(&format!(
                                        "trae rate limited; switch failed: {e}"
                                    )),
                                }
                            } else if let Ok(Some(_)) = state
                                .store
                                .failover_after_limit(&state.gateway, uid, model)
                                .await
                            {
                                note_account_switch(state, "trae").await;
                            }
                        }
                    }
                }
                return Err(ApiError::from(error));
            }
        }
    }
}

/// Native v5 is selected by default for catalog-recognized text models. Explicit
/// Raw selection (`trae_channel: "raw"`), images, and models outside the native
/// mapping stay on Raw Chat. `TRAE_NATIVE_CHANNEL=raw` disables native globally.
#[derive(Default)]
struct NativeAffinity {
    by_session: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl NativeAffinity {
    fn get(&self, seed: &str) -> Option<String> {
        self.by_session.lock().ok()?.get(seed).cloned()
    }
    fn remember(&self, seed: &str, uid: &str) {
        if uid.trim().is_empty() {
            return;
        }
        if let Ok(mut map) = self.by_session.lock() {
            if map.len() >= 2048 && !map.contains_key(seed) {
                if let Some(oldest) = map.keys().next().cloned() {
                    map.remove(&oldest);
                }
            }
            map.insert(seed.to_string(), uid.to_string());
        }
    }
}

static NATIVE_AFFINITY: std::sync::LazyLock<NativeAffinity> =
    std::sync::LazyLock::new(NativeAffinity::default);

/// Pick the account this conversation already used, if present and healthy.
/// This does not alter the persisted global active UID; new conversations
/// continue to use the global selection and switch as before.
async fn affinity_credential(
    state: &RelayState,
    seed: &str,
    wire: &str,
) -> Option<(Credential, String)> {
    let uid = NATIVE_AFFINITY.get(seed)?;
    let accounts = state.store.cloud_accounts().await;
    if !accounts.accounts.iter().any(|a| a.uid == uid) {
        return None;
    }
    if state.store.has_active_limit(&uid, Some(wire)).await {
        return None;
    }
    let cred = state.store.cloud_credential_for(&uid).await?;
    Some((cred, uid))
}

fn scoped_lineage(body: &Value, headers: &axum::http::HeaderMap) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for key in ["authorization", "x-api-key"] {
        if let Some(value) = headers.get(key) {
            h.update(value.as_bytes());
        }
        h.update([0]);
    }
    h.update(agent_native::session_seed(body, headers));
    format!("{:x}", h.finalize())
}

fn native_request_for(
    config_name: &str,
    messages: &[Value],
    tools: &[Value],
    choice: Option<&str>,
    effort: Effort,
    session_seed: &str,
) -> Option<gateway::NativeRequest> {
    let _ = agent_v5::resolve_model(config_name, effort)?;
    Some(gateway::NativeRequest {
        requested_model: config_name.to_string(),
        messages: messages.to_vec(),
        tools: tools.to_vec(),
        choice: choice.map(|s| Value::String(s.to_string())),
        effort,
        session_seed: session_seed.to_string(),
    })
}

enum TraeWire {
    Raw(reqwest::Response),
    Native {
        response: reqwest::Response,
        receipt: gateway::NativeReceipt,
        declared: Vec<agent_v5::ToolDecl>,
    },
}

impl TraeWire {
    fn response(
        self,
    ) -> (
        reqwest::Response,
        Option<(gateway::NativeReceipt, Vec<agent_v5::ToolDecl>)>,
    ) {
        match self {
            Self::Raw(response) => (response, None),
            Self::Native {
                response,
                receipt,
                declared,
            } => (response, Some((receipt, declared))),
        }
    }
}

/// Send native v5; a limit may switch accounts once when auto-switch is on.
/// The same conversation id is preserved by re-sealing for the actual sender.
async fn send_native_with_failover(
    state: &RelayState,
    request: &gateway::NativeRequest,
    model: &str,
    mut cred: Credential,
    mut selected_uid: Option<String>,
) -> Result<
    (
        reqwest::Response,
        gateway::ChatTiming,
        gateway::NativeReceipt,
    ),
    ApiError,
> {
    let auto = auto_switch_enabled(state, "trae").await;
    let mut retried = false;
    if selected_uid.is_none() {
        selected_uid = state
            .store
            .active_uid()
            .await
            .or_else(|| (!cred.user_id.trim().is_empty()).then(|| cred.user_id.clone()));
    }
    loop {
        let failed_uid = selected_uid.clone();
        match state.gateway.stream_native_v5(request, &cred).await {
            Ok((response, timing, receipt)) => {
                if let Some(uid) = failed_uid.as_deref() {
                    state.store.clear_account_limit(uid, model).await;
                    NATIVE_AFFINITY.remember(&request.session_seed, uid);
                }
                return Ok((response, timing, receipt));
            }
            Err(error) => {
                if let Some((reset_at, reason)) = trae_limit_detail(&error) {
                    let now = chrono::Utc::now().timestamp();
                    let until = limit_until(reset_at, now);
                    if let Some(uid) = failed_uid.as_deref() {
                        let scope = (!model.is_empty()).then_some(model);
                        state
                            .store
                            .record_account_limit(uid, scope, until, &reason)
                            .await;
                        if auto && !retried {
                            if let Ok(Some(_)) = state
                                .store
                                .failover_after_limit(&state.gateway, uid, model)
                                .await
                            {
                                if let Ok(next) = state.store.get().await {
                                    cred = next;
                                    selected_uid = state.store.active_uid().await;
                                    retried = true;
                                    note_account_switch(state, "trae").await;
                                    super::log::write("trae native v5 limited; switched account and retrying once");
                                    continue;
                                }
                            } else {
                                super::log::write(
                                    "trae native v5 limited; no available backup account",
                                );
                            }
                        }
                    }
                }
                return Err(ApiError::from(error));
            }
        }
    }
}

/// Native failures are returned explicitly rather than replayed as Raw (which
/// could bill twice). Raw is retained for explicit selection/fallbacks.
async fn send_trae_any(
    state: &RelayState,
    native: Option<&gateway::NativeRequest>,
    upstream: &Value,
    cred: Credential,
    selected_uid: Option<String>,
    model: &str,
    config_name: &str,
) -> Result<(TraeWire, gateway::ChatTiming), ApiError> {
    if let Some(request) = native {
        let (response, timing, receipt) =
            send_native_with_failover(state, request, model, cred, selected_uid).await?;
        let declared = receipt.declared.clone();
        return Ok((
            TraeWire::Native {
                response,
                receipt,
                declared,
            },
            timing,
        ));
    }
    let (response, timing) = send_trae_with_failover(state, upstream, config_name, cred).await?;
    Ok((TraeWire::Raw(response), timing))
}

async fn openai_handler(
    State(state): State<RelayState>,
    Extension(RequestStarted(started)): Extension<RequestStarted>,
    uri: Uri,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Response {
    let mut timing = TraeRequestTiming::new(started, raw_body.len());
    let RoutedChat {
        body,
        workbuddy,
        reply_id,
        mut activity,
        effort,
    } = match route_chat(&state, &uri, &headers, raw_body).await {
        Ok(chat) => chat,
        Err(e) => return e.into_response(),
    };
    if let Some(wb) = workbuddy {
        return wb_openai_response(&state, wb, body, reply_id, activity, effort).await;
    }
    let request_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let model = body["model"].as_str().unwrap().to_owned();
    let stream = match body.get("stream") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return failed(
                &mut activity,
                ApiError::bad_request("stream 必须为布尔值。"),
            )
        }
    };
    let messages = match convert::to_trae_messages(body.get("messages")) {
        Ok(m) => m,
        Err(e) => return failed(&mut activity, e),
    };
    let session_lineage = scoped_lineage(&body, &headers);
    let native_eligible = state.gateway.native_task_available(&messages)
        && body.get("trae_channel").and_then(Value::as_str) != Some("raw");
    let catalog_started = Instant::now();
    let catalog = match state.catalog.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(e) => return failed(&mut activity, e),
    };
    let (config_name, wire_name, config_source, level) =
        match state.catalog.resolve(&catalog, &model, effort).await {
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
    let native_request = if native_eligible {
        native_request_for(
            &config_name,
            &messages,
            extra
                .get("tools")
                .and_then(Value::as_array)
                .map(|v| v.as_slice())
                .unwrap_or(&[]),
            extra.get("tool_choice").and_then(Value::as_str),
            effort,
            &session_lineage,
        )
    } else {
        None
    };
    let _ = extra.get("max_tokens").map(|v| v.as_u64());
    let raw_upstream = if native_request.is_some() {
        None
    } else {
        Some(gateway::build_chat_body(&config_name, &wire_name, messages, config_source, extra).0)
    };
    activity.trace.converted();
    let credential_started = Instant::now();
    let affinity = match native_request.as_ref() {
        Some(req) => affinity_credential(&state, &req.session_seed, &wire_name).await,
        None => None,
    };
    let (cred, affinity_bound) = match affinity {
        Some((cred, uid)) => (cred, Some(uid)),
        None => match state.store.get().await {
            Ok(c) => (c, None),
            Err(e) => return failed(&mut activity, ApiError::from(e)),
        },
    };
    timing.credential_wait = credential_started.elapsed();
    activity.trace.sending();
    activity.publish();
    let (wire, upstream_timing) = match send_trae_any(
        &state,
        native_request.as_ref(),
        raw_upstream.as_ref().unwrap_or(&Value::Null),
        cred,
        affinity_bound,
        &wire_name,
        &config_name,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return failed(&mut activity, e),
    };
    let (response, native_meta) = wire.response();
    log_trae_route(
        "openai",
        &request_id,
        &wire_name,
        native_meta.as_ref().map(|(r, _)| r),
    );
    activity
        .trace
        .headers(upstream_timing.request_bytes, upstream_timing.sent_at);
    activity.publish();
    let gateway_for_stream = state.gateway.clone();

    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let model_owned = model.clone();
        let request_id_stream = request_id.clone();
        spawn_sse(tx.clone(), async move {
            let mut result = StreamResult::new();
            let mut sent_role = false;
            let send_notice_delta = |key: &str, line: String, sent_role: &mut bool| {
                let mut delta = json!({});
                delta[key] = json!(line);
                if !*sent_role {
                    delta["role"] = json!("assistant");
                    *sent_role = true;
                }
                let payload = chunk(&model_owned, &request_id_stream, delta, None, None);
                let _ = tx.send(Ok(sse_bytes(&payload)));
            };
            let forward = |event: StreamEvent,
                           sent_role: &mut bool,
                           activity: &mut Pending|
             -> Result<(), ApiError> {
                if let StreamEvent::Queue(ev) = event {
                    let notice = activity.queue(ev);
                    let frame = super::queue::openai_queue_frame(
                        &request_id_stream,
                        &model_owned,
                        &notice.payload,
                    );
                    let _ = tx.send(Ok(sse_bytes(&frame)));
                    if let Some(b) = notice.body_line {
                        send_notice_delta("content", b, sent_role);
                    }
                    if let Some(t) = notice.thinking_line {
                        send_notice_delta("reasoning_content", t, sent_role);
                    }
                    return Ok(());
                }
                event.record(activity);
                if let Some(t) = activity.take_queue_closing() {
                    send_notice_delta("reasoning_content", t, sent_role);
                }
                let mut delta = match event {
                    StreamEvent::Text(t) => json!({"content": t}),
                    StreamEvent::Reasoning(r) => json!({"reasoning_content": r}),
                    StreamEvent::ToolCalls(fragments) => json!({
                        "tool_calls": fragments.iter().map(convert::openai_tool_delta).collect::<Vec<_>>()
                    }),
                    StreamEvent::Queue(_) => unreachable!(),
                };
                if !*sent_role {
                    delta["role"] = json!("assistant");
                    *sent_role = true;
                }
                let payload = chunk(&model_owned, &request_id_stream, delta, None, None);
                let _ = tx.send(Ok(sse_bytes(&payload)));
                Ok(())
            };
            let outcome = if let Some((receipt, declared)) = native_meta {
                collect_v5(
                    response,
                    receipt,
                    declared,
                    gateway_for_stream,
                    &mut result,
                    |event| forward(event, &mut sent_role, &mut activity),
                )
                .await
            } else {
                collect_stream(response, &mut result, |event| {
                    forward(event, &mut sent_role, &mut activity)
                })
                .await
            };
            record_outcome(&mut activity, &result, &outcome);
            match outcome {
                Ok(()) => {
                    let finish =
                        normalize_finish_reason(&result.finish, !result.tool_parts.is_empty())
                            .openai;
                    activity.trace.client(finish);
                    let usage = result.outgoing_usage();
                    let payload = chunk(
                        &model_owned,
                        &request_id_stream,
                        json!({}),
                        Some(finish),
                        usage.as_ref(),
                    );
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
                    let kind = if e.status == StatusCode::FORBIDDEN { "permission_error" } else { "upstream_error" };
                    let payload = json!({"error": {"message": e.message, "type": kind}});
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                }
            }
            timing.log(
                "openai",
                &request_id_stream,
                &wire_name,
                &upstream_timing,
                &result,
            );
        });
        return sse_response(rx);
    }

    let mut result = StreamResult::new();
    let outcome = if let Some((receipt, declared)) = native_meta {
        collect_v5(
            response,
            receipt,
            declared,
            gateway_for_stream,
            &mut result,
            |event| {
                event.record(&mut activity);
                Ok(())
            },
        )
        .await
    } else {
        collect_stream(response, &mut result, |event| {
            event.record(&mut activity);
            Ok(())
        })
        .await
    };
    timing.log("openai", &request_id, &wire_name, &upstream_timing, &result);
    record_outcome(&mut activity, &result, &outcome);
    if let Err(e) = outcome {
        return e.into_response();
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(result.text_parts.join("")));
    if !result.reasoning_parts.is_empty() {
        message.insert(
            "reasoning_content".into(),
            json!(result.reasoning_parts.join("")),
        );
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
    if let Some(usage) = result.outgoing_usage() {
        completion["usage"] = usage;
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
    FinishReasons { anthropic, openai }
}

// Claude Code may append a system reminder after the tool results.
fn latest_tool_results(body: &Value) -> (usize, usize) {
    let Some(turn) = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.iter().rev().find(|m| m["role"] != "system"))
        .filter(|m| m["role"] == "user")
    else {
        return (0, 0);
    };
    turn["content"]
        .as_array()
        .into_iter()
        .flatten()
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
    let RoutedChat {
        body,
        workbuddy,
        reply_id,
        mut activity,
        effort,
    } = match route_chat(&state, &uri, &headers, raw_body).await {
        Ok(chat) => chat,
        Err(e) => return e.into_response(),
    };
    if let Some(wb) = workbuddy {
        return wb_anthropic_response(&state, wb, body, reply_id, activity, effort).await;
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
    let session_lineage = scoped_lineage(&body, &headers);
    let req =
        match convert::from_anthropic(&body, &catalog.names) {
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
    let raw_channel = body.get("trae_channel").and_then(Value::as_str) == Some("raw");
    drop(body);
    let catalog_started = Instant::now();
    let (config_name, wire_name, config_source, level) =
        match state.catalog.resolve(&catalog, &req.model, effort).await {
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
    let native_eligible = !raw_channel && state.gateway.native_task_available(&req.messages);
    let native_request = if native_eligible {
        native_request_for(
            &config_name,
            &req.messages,
            extra
                .get("tools")
                .and_then(Value::as_array)
                .map(|v| v.as_slice())
                .unwrap_or(&[]),
            extra.get("tool_choice").and_then(Value::as_str),
            effort,
            &session_lineage,
        )
    } else {
        None
    };
    let raw_upstream = if native_request.is_some() {
        None
    } else {
        Some(
            gateway::build_chat_body(&config_name, &wire_name, req.messages, config_source, extra)
                .0,
        )
    };
    activity.trace.converted();
    let credential_started = Instant::now();
    let affinity = match native_request.as_ref() {
        Some(req) => affinity_credential(&state, &req.session_seed, &wire_name).await,
        None => None,
    };
    let (cred, affinity_bound) = match affinity {
        Some((cred, uid)) => (cred, Some(uid)),
        None => match state.store.get().await {
            Ok(c) => (c, None),
            Err(e) => return failed(&mut activity, ApiError::from(e)),
        },
    };
    timing.credential_wait = credential_started.elapsed();
    activity.trace.sending();
    activity.publish();
    let (wire, upstream_timing) = match send_trae_any(
        &state,
        native_request.as_ref(),
        raw_upstream.as_ref().unwrap_or(&Value::Null),
        cred,
        affinity_bound,
        &wire_name,
        &config_name,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            super::log::write(&format!(
                "anthropic/trae upstream rejected: {} (model={config_name} tools={tool_count} msgs={message_count}) request_id={request_id}",
                e.message,
            ));
            return failed(&mut activity, e);
        }
    };
    let (response, native_meta) = wire.response();
    log_trae_route(
        "anthropic",
        &request_id,
        &wire_name,
        native_meta.as_ref().map(|(r, _)| r),
    );
    activity
        .trace
        .headers(upstream_timing.request_bytes, upstream_timing.sent_at);
    activity.publish();
    let model_name = reply_id.unwrap_or(req.model);
    let gateway_for_stream = state.gateway.clone();

    if req.stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let notify_tx = tx.clone();
        spawn_sse(tx.clone(), async move {
            let mut streamer = AnthropicStreamer::new(tx);
            streamer.start(&request_id, &model_name);
            let mut result = StreamResult::new();
            let forward = |event: StreamEvent,
                           streamer: &mut AnthropicStreamer,
                           activity: &mut Pending|
             -> Result<(), ApiError> {
                if let StreamEvent::Queue(ev) = event {
                    let notice = activity.queue(ev);
                    let frame = anthropic_event(
                        "ping",
                        &super::queue::anthropic_ping_frame(&notice.payload),
                    );
                    let _ = notify_tx.send(Ok(frame));
                    if let Some(b) = notice.body_line {
                        streamer.on_event(StreamEvent::Text(b))?;
                        streamer.close_text();
                    }
                    if let Some(t) = notice.thinking_line {
                        streamer.on_event(StreamEvent::Reasoning(t))?;
                    }
                    if notice.payload.state == "dequeued" {
                        streamer.close_thinking();
                    }
                    return Ok(());
                }
                event.record(activity);
                if let Some(line) = activity.take_queue_closing() {
                    streamer.on_event(StreamEvent::Reasoning(line))?;
                    streamer.close_thinking();
                }
                streamer.on_event(event)?;
                for (slot, id) in streamer.generated_ids.drain(..) {
                    activity.trace.generated_id(slot, &id);
                }
                Ok(())
            };
            let outcome = if let Some((receipt, declared)) = native_meta {
                collect_v5(
                    response,
                    receipt,
                    declared,
                    gateway_for_stream,
                    &mut result,
                    |event| forward(event, &mut streamer, &mut activity),
                )
                .await
            } else {
                collect_stream(response, &mut result, |event| {
                    forward(event, &mut streamer, &mut activity)
                })
                .await
            };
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
                timing.log(
                    "anthropic",
                    &request_id,
                    &wire_name,
                    &upstream_timing,
                    &result,
                );
                return;
            }
            let (delta_sent, stop_sent) = streamer.finish(&result);
            activity.trace.client(
                normalize_finish_reason(&result.finish, !streamer.tool_blocks.is_empty()).anthropic,
            );
            result.log_trae_done(
                "anthropic",
                &format!("stream done: delta_sent={delta_sent} stop_sent={stop_sent}"),
                &request_id,
                stop_sent && streamer.tool_blocks.is_empty(),
            );
            timing.log(
                "anthropic",
                &request_id,
                &wire_name,
                &upstream_timing,
                &result,
            );
        });
        return sse_response(rx);
    }

    let mut result = StreamResult::new();
    let outcome = if let Some((receipt, declared)) = native_meta {
        collect_v5(
            response,
            receipt,
            declared,
            gateway_for_stream,
            &mut result,
            |event| {
                event.record(&mut activity);
                Ok(())
            },
        )
        .await
    } else {
        collect_stream(response, &mut result, |event| {
            event.record(&mut activity);
            Ok(())
        })
        .await
    };
    timing.log(
        "anthropic",
        &request_id,
        &wire_name,
        &upstream_timing,
        &result,
    );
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
        let input: Value =
            serde_json::from_str(arguments_str).unwrap_or_else(|_| json!({"_raw": arguments_str}));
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
            "usage": result.outgoing_anthropic_usage(),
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
            StreamEvent::Queue(_) => {}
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
        let kind = if error.status == StatusCode::FORBIDDEN { "permission_error" } else { "api_error" };
        self.emit(
            "error",
            json!({"type": "error", "error": {"type": kind, "message": error.message}}),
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
                "usage": result.outgoing_anthropic_usage()
            }),
        );
        let stop_sent = self.emit("message_stop", json!({"type": "message_stop"}));
        (delta_sent, stop_sent)
    }
}

// --- WorkBuddy handlers ------------------------------------------------------

fn log_workbuddy_failure(error: &workbuddy::WorkBuddyError) {
    let text: String = error.to_string().chars().take(600).collect();
    super::log::write(&format!(
        "workbuddy chat failed: {}",
        super::history::redact(&text)
    ));
}

/// Preserve upstream client errors instead of flattening every WorkBuddy
/// failure into 502, which makes clients retry malformed turns forever.
fn workbuddy_api_error(error: workbuddy::WorkBuddyError) -> ApiError {
    use workbuddy::WorkBuddyError;
    match &error {
        WorkBuddyError::Http { status: 429, body } => {
            let info = workbuddy::http_error_info(body);
            let mut message = error.to_string();
            if let Some(label) = info.reset_label() {
                message.push_str(&format!("（{label}）"));
            }
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, message)
        }
        WorkBuddyError::Http { status, .. } if (400..500).contains(status) => {
            let code = match *status {
                401 | 403 => StatusCode::UNAUTHORIZED,
                _ => StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_REQUEST),
            };
            ApiError::new(code, error.to_string())
        }
        WorkBuddyError::RenewalRevoked => {
            ApiError::new(StatusCode::UNAUTHORIZED, error.to_string())
        }
        WorkBuddyError::Other(message) if message.starts_with("WorkBuddy access token") => {
            ApiError::new(StatusCode::UNAUTHORIZED, error.to_string())
        }
        _ => ApiError::upstream(error.to_string()),
    }
}

fn workbuddy_limit_info(error: &workbuddy::WorkBuddyError) -> Option<workbuddy::HttpErrorInfo> {
    match error {
        workbuddy::WorkBuddyError::Http { status, body } => {
            let limited = *status == 429
                || body.contains("\"code\":6004")
                || body.contains("\"code\": 6004")
                || body.contains("频率限制")
                || body.contains("额度不足")
                || body.contains("quota exceeded")
                || body.contains("rate limit");
            limited.then(|| workbuddy::http_error_info(body))
        }
        _ => None,
    }
}

/// Send a WorkBuddy chat request. A recognized rate-limit error records a
/// cooldown on the failed account, switches to a healthy backup when the
/// provider's auto-switch setting is on, and retries the same request once.
async fn send_workbuddy_with_failover(
    state: &RelayState,
    wb: &WorkBuddy,
    body: &Value,
    model: &str,
) -> Result<(reqwest::Response, usize, std::time::Instant), workbuddy::WorkBuddyError> {
    let auto = auto_switch_enabled(state, "workbuddy").await;
    let mut retried = false;
    loop {
        let failed_uid = wb.active_uid().await;
        match wb.stream_chat(body).await {
            Ok(ok) => return Ok(ok),
            Err(error) => {
                if let Some(info) = workbuddy_limit_info(&error) {
                    let now = chrono::Utc::now().timestamp();
                    let until = limit_until(info.reset_at, now);
                    let reason = info
                        .msg
                        .clone()
                        .unwrap_or_else(|| "请求频率受限".to_string());
                    if let Some(uid) = failed_uid.as_deref() {
                        let scope = (!model.is_empty()).then_some(model);
                        wb.record_account_limit(uid, scope, until, &reason).await;
                        if auto {
                            if !retried {
                                match wb.failover_after_limit(uid, model).await {
                                    Ok(Some(_)) => {
                                        retried = true;
                                        note_account_switch(state, "workbuddy").await;
                                        super::log::write(&format!(
                                            "workbuddy rate limited model={model}; switched account and retrying once"
                                        ));
                                        continue;
                                    }
                                    Ok(None) => super::log::write(
                                        "workbuddy rate limited; no available backup account",
                                    ),
                                    Err(e) => super::log::write(&format!(
                                        "workbuddy rate limited; switch failed: {e}"
                                    )),
                                }
                            } else if let Ok(Some(_)) = wb.failover_after_limit(uid, model).await {
                                note_account_switch(state, "workbuddy").await;
                            }
                        }
                    }
                }
                return Err(error);
            }
        }
    }
}

async fn wb_openai_response(
    state: &RelayState,
    wb: &WorkBuddy,
    mut body: Value,
    reply_id: Option<String>,
    mut activity: Pending,
    effort: Effort,
) -> Response {
    let model = reply_id.unwrap_or_else(|| body["model"].as_str().unwrap().to_owned());
    let stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let request_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());

    let level = wb.apply_effort(&mut body, effort).await;
    let wire_model = body["model"].as_str().unwrap_or("").to_string();
    record_effort(&mut activity, "workbuddy", &wire_model, effort, level);
    activity.trace.converted();
    activity.trace.sending();
    activity.publish();
    let (response, bytes, sent) =
        match send_workbuddy_with_failover(state, wb, &body, &wire_model).await {
            Ok(r) => r,
            Err(e) => {
                log_workbuddy_failure(&e);
                return failed(&mut activity, workbuddy_api_error(e));
            }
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
                    StreamEvent::Queue(_) => return Ok(()),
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
                    let payload = chunk(
                        &model_owned,
                        &request_id_stream,
                        json!({}),
                        Some(finish),
                        usage.as_ref(),
                    );
                    let _ = tx.send(Ok(sse_bytes(&payload)));
                    let _ = tx.send(Ok(b"data: [DONE]\n\n".to_vec()));
                }
                Err(e) => {
                    let payload =
                        json!({"error": {"message": e.message, "type": "upstream_error"}});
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
    })
    .await;
    record_outcome(&mut activity, &result, &outcome);
    if let Err(e) = outcome {
        return e.into_response();
    }
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(result.text_parts.join("")));
    if !result.reasoning_parts.is_empty() {
        message.insert(
            "reasoning_content".into(),
            json!(result.reasoning_parts.join("")),
        );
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
    state: &RelayState,
    wb: &WorkBuddy,
    body: Value,
    reply_id: Option<String>,
    mut activity: Pending,
    effort: Effort,
) -> Response {
    // A literal WorkBuddy model id can go straight to chat, just as it does
    // on the OpenAI route. Only Claude family aliases need the directory.
    let model = body["model"].as_str().unwrap();
    let names = if convert::anthropic_family(model).is_some() {
        match wb.models(false).await {
            Ok(models) => models
                .into_iter()
                .map(|m| m.config_name)
                .collect::<Vec<_>>(),
            Err(e) => {
                log_workbuddy_failure(&e);
                return failed(&mut activity, workbuddy_api_error(e));
            }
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
    let model_scope = req.model.clone();
    let mut upstream = workbuddy::chat_body(&req.model, req.messages, extra);
    let level = wb.apply_effort(&mut upstream, effort).await;
    record_effort(&mut activity, "workbuddy", &req.model, effort, level);
    activity.trace.converted();
    activity.trace.sending();
    activity.publish();
    let (response, bytes, sent) =
        match send_workbuddy_with_failover(state, wb, &upstream, &model_scope).await {
            Ok(r) => r,
            Err(e) => {
                log_workbuddy_failure(&e);
                return failed(&mut activity, workbuddy_api_error(e));
            }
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
            })
            .await;
            record_outcome(&mut activity, &result, &outcome);
            match outcome {
                Ok(()) => {
                    streamer.finish(&result);
                    activity.trace.client(
                        normalize_finish_reason(&result.finish, !streamer.tool_blocks.is_empty())
                            .anthropic,
                    );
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
    })
    .await;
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
        let input: Value =
            serde_json::from_str(arguments_str).unwrap_or_else(|_| json!({"_raw": arguments_str}));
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
    activity
        .trace
        .client(normalize_finish_reason(&result.finish, !calls.is_empty()).anthropic);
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
            "usage": result.anthropic_response_usage(),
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
            native_task_url: std::env::var("TRAE_GATEWAY_TEST_NATIVE").ok(),
            native_enabled: std::env::var("TRAE_GATEWAY_TEST_NATIVE").is_ok(),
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
            let selected = catalog
                .resolve(&snapshot, name, Effort::Auto)
                .await
                .unwrap();
            assert_eq!(selected, ("m0".into(), expected.into(), 31, None));
        }
        assert_eq!(requests.load(Ordering::Relaxed), 1);
        let (a, b) = tokio::join!(
            catalog.resolve(&snapshot, "m1", Effort::Auto),
            catalog.resolve(&snapshot, "m1", Effort::Auto)
        );
        for selected in [a, b] {
            assert_eq!(
                selected.unwrap(),
                ("m1".into(), "test__max".into(), 32, None)
            );
        }
        assert_eq!(requests.load(Ordering::Relaxed), 2);
        task.abort();
    }

    #[tokio::test]
    async fn catalog_discards_late_account_and_same_uid_relogin() {
        use tokio::sync::Notify;
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let app = Router::new().route(gateway::CATALOG_PATH, post({
            let started = started.clone();
            let resume = resume.clone();
            move || {
                let started = started.clone();
                let resume = resume.clone();
                async move {
                    started.notify_one();
                    resume.notified().await;
                    axum::Json(json!({"config_info_list": [{
                        "config_name":"example","config_source":31,
                        "model_detail_list":[{"model_name":"example__dev"}]
                    }]}))
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let store = Arc::new(CredentialStore::test_store());
        let catalog = Catalog::new(Arc::new(test_gateway(format!("http://{addr}"))), store.clone());
        store.set_test_login("a", "first").await;
        for (uid, token) in [("b", "second"), ("b", "new-login")] {
            let request = tokio::spawn({
                let catalog = catalog.clone();
                async move { catalog.reload().await }
            });
            tokio::time::timeout(Duration::from_secs(4), started.notified()).await.unwrap();
            store.set_test_login(uid, token).await;
            resume.notify_one();
            assert!(request.await.unwrap().is_err());
            assert!(catalog.current.lock().await.is_none());
        }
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
        }
    }

    #[tokio::test]
    async fn auto_switches_live_without_redirecting_tagged_models() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::relay::config::ConfigStore::load(dir.path()));
        let state = isolated_relay(Some(config.clone()));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        let body = |model| json!({"model":model}).to_string().into();
        let uri = Uri::from_static("/v1/messages");
        assert!(route_chat(&state, &uri, &headers, body("auto"))
            .await
            .is_err());
        config
            .update(|cfg| {
                cfg.providers
                    .iter_mut()
                    .find(|p| p.id == "workbuddy")
                    .unwrap()
                    .enabled = true
            })
            .await
            .unwrap();
        let first = route_chat(&state, &uri, &headers, body("auto"))
            .await
            .unwrap();
        assert!(first.workbuddy.is_some());
        assert_eq!(first.body["model"], "deepseek-v4.1-flash");
        assert_eq!(first.reply_id.as_deref(), Some("auto"));
        config
            .update(|cfg| cfg.settings.auto_model = model_id("other", "trae"))
            .await
            .unwrap();
        let uri = Uri::from_static("/v1/chat/completions");
        let next = route_chat(&state, &uri, &headers, body("auto[1m]"))
            .await
            .unwrap();
        assert!(next.workbuddy.is_none());
        assert_eq!(next.body["model"], "other");
        assert_eq!(next.reply_id.as_deref(), Some("auto[1m]"));
        let native = route_chat(&state, &uri, &headers, body("auto（WorkBuddy）"))
            .await
            .unwrap();
        assert!(native.workbuddy.is_some());
        assert_eq!(native.body["model"], "auto");
        assert_eq!(
            crate::relay::config::ConfigStore::load(dir.path())
                .auto_model()
                .await,
            "other（Trae）"
        );
        assert!(!valid_auto_target("auto"));
        assert!(!valid_auto_target("trae/test（WorkBuddy）"));
    }

    #[test]
    fn cache_recommendations_are_provider_specific() {
        for id in [
            "deepseek-v4.1-flash",
            "deepseek-v4-pro",
            "kimi-k3.1-pro",
            "step-5",
            "minimax-m4",
        ] {
            assert!(crate::relay::config::cache_recommended("workbuddy", id));
        }
        for id in [
            "doubao-seed-2.2-turbo",
            "Doubao-Seed-2.1-Turbo",
            "Doubao-Seed-Code",
            "deepseek-v4.1-flash-1214",
            "deepseek-v4.1-flash",
            "kimi-k3.2-flash",
            "kimi-k3",
            "glm-5.3-flash",
            "glm-5.3-flashx",
            "glm-5.3",
            "minimax-m4",
            "minimax-m3.1-flash",
            "minimax-m3",
            "mimo-v2.6-flash",
            "mimo-v2.6-pro",
            "step-5-preview",
            "qwen3.8-flash",
            "qwen3.8-max",
        ] {
            assert!(
                crate::relay::config::cache_recommended("trae", id),
                "{id} was measured with cache reads"
            );
        }
        // Native v5 answered code 1005 for these models on both the matrix
        // and short-message recheck: they must not be advertised as hit.
        for id in [
            "glm-5.4",
            "minimax-m4-highspeed",
            "kimi-k3.1-pro-highspeed",
            "kimi-k3.1-pro",
            "qwen4-max",
        ] {
            assert!(
                !crate::relay::config::cache_recommended("trae", id),
                "{id} is unverified/failed"
            );
        }
        for id in [
            "deepseek-v4-pro",
            "DeepSeek-V4-Pro-Official",
            "glm-5.2",
            "kimi-k2.5",
            "kimi-k2.6",
        ] {
            assert!(
                !crate::relay::config::cache_recommended("trae", id),
                "{id} is excluded/old or unmeasured"
            );
        }
        for id in [
            "auto",
            "glm-5.2",
            "deepseek-v4-flash",
            "kimi-k2.5",
            "minimax-m3.1-flash",
        ] {
            assert!(!crate::relay::config::cache_recommended("workbuddy", id));
        }
        assert!(!crate::relay::config::cache_recommended(
            "workbuddy",
            "glm-5.4"
        ));
    }

    #[test]
    fn listed_models_exposes_official_credit_multiplier() {
        let model = ModelInfo {
            config_name: "example".into(),
            display: "Example".into(),
            wire: "example__max".into(),
            context: Some(128_000),
            max_output: Some(8192),
            context_source: "catalog",
            efforts: None,
            credit_multiplier: Some(0.06),
            allowed_identities: Vec::new(),
        };
        let rows = listed_models("trae", &[model], &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["credit_multiplier"], json!(0.06));
    }

    #[test]
    fn auto_and_long_context_rows_inherit_target_access() {
        let model = ModelInfo {
            config_name: "paid".into(),
            display: "Paid".into(),
            wire: "paid".into(),
            context: Some(1_000_000),
            max_output: None,
            context_source: "catalog",
            efforts: None,
            credit_multiplier: None,
            allowed_identities: Vec::new(),
        };
        let directory = crate::relay::directory::Directory::new(
            vec![model],
            gateway::MembershipInfo::unknown(),
            |_, _| gateway::ModelAccess {
                locked: true,
                require_membership: true,
                reason: Some("paid only".into()),
            },
            None,
        );
        let rows = directory_rows("trae", Some(&[]), Some("paid"), &directory).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1]["config_name"], "paid[1m]");
        assert_eq!(rows[2]["id"], "auto");
        for row in rows {
            assert_eq!(row["locked"], true);
            assert_eq!(row["require_membership"], true);
            assert_eq!(row["lock_reason"], "paid only");
        }
    }

    #[tokio::test]
    async fn auto_directory_inherits_target_limits_and_respects_provider_state() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::relay::config::ConfigStore::load(dir.path()));
        let mut state = isolated_relay(Some(config.clone()));
        let models = ["auto", "deepseek-v4.1-flash", "step-5"].map(|id| ModelInfo {
            config_name: id.into(),
            display: id.into(),
            wire: id.into(),
            context: Some(128000),
            max_output: Some(8192),
            context_source: "catalog",
            efforts: None,
            credit_multiplier: None,
            allowed_identities: Vec::new(),
        });
        state.workbuddy = Some(Arc::new(WorkBuddy::cached_for_test(models.to_vec())));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for enabled in [true, false] {
            config
                .update(|cfg| {
                    for p in &mut cfg.providers {
                        p.enabled = enabled && p.id == "workbuddy";
                    }
                })
                .await
                .unwrap();
            let response = models_handler(State(state.clone()), headers.clone()).await;
            let body = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            let rows = &serde_json::from_slice::<Value>(&body).unwrap()["data"];
            if enabled {
                assert_eq!(rows[0]["id"], "auto");
                assert_eq!(rows[0]["owned_by"], "自动选择");
                assert_eq!(rows[0]["context_length"], 128000);
                assert_eq!(rows[1]["id"], "deepseek-v4.1-flash（WorkBuddy）");
                assert_eq!(rows[2]["id"], "step-5（WorkBuddy）");
                assert_eq!(rows[3]["id"], "auto（WorkBuddy）");
                let response = count_tokens_handler(
                    State(state.clone()),
                    headers.clone(),
                    json!({"model":"auto","messages":[]}).to_string().into(),
                )
                .await;
                assert_eq!(response.status(), StatusCode::OK);
            } else {
                assert_eq!(rows, &json!([]));
            }
        }
    }

    #[tokio::test]
    async fn merged_model_ids_route_back_to_the_advertised_provider() {
        let info = |id: &str| ModelInfo {
            config_name: id.into(),
            display: id.into(),
            wire: id.into(),
            context: None,
            max_output: None,
            context_source: "catalog",
            efforts: None,
            credit_multiplier: None,
            allowed_identities: Vec::new(),
        };
        let mut rows = listed_models("trae", &[info("shared"), info("primary")], &[]);
        rows.extend(listed_models(
            "workbuddy",
            &[info("shared"), info("other")],
            &[],
        ));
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
                let provider = if chat.workbuddy.is_some() {
                    "workbuddy"
                } else {
                    "trae"
                };
                assert_eq!(provider, row["owned_by"]);
                assert_eq!(chat.reply_id.as_deref(), row["id"].as_str());
                assert_eq!(chat.body["model"], row["config_name"]);
            }
        }
        let body = |model| json!({"model":model}).to_string().into();
        let uri = Uri::from_static("/v1/messages");
        for model in ["shared", "shared[1m]", "trae/shared"] {
            assert!(
                matches!(route_chat(&state, &uri, &headers, body(model)).await,
                Ok(chat) if chat.workbuddy.is_none() && chat.body["model"] == "shared")
            );
        }
        for model in [
            "shared(WorkBuddy)[1m]",
            "workbuddy/shared",
            "shared[1m]（WorkBuddy）",
        ] {
            assert!(
                matches!(route_chat(&state, &uri, &headers, body(model)).await,
                Ok(chat) if chat.workbuddy.is_some() && chat.body["model"] == "shared")
            );
        }
    }

    #[tokio::test]
    async fn ordinary_keys_select_by_model_and_retired_keys_do_not_gain_access() {
        use crate::relay::config::{ApiKey, ConfigStore};
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::load(dir.path()));
        cfg.update(|c| {
            for p in &mut c.providers {
                p.enabled = true;
            }
            for id in ["ordinary", "retired"] {
                c.keys.push(ApiKey {
                    id: id.into(),
                    key: id.into(),
                    name: id.into(),
                    legacy_scope: (id == "retired").then(|| "workbuddy".into()),
                    created_at: String::new(),
                });
            }
        })
        .await
        .unwrap();
        let state = isolated_relay(Some(Arc::new(ConfigStore::load(dir.path()))));
        let uri = Uri::from_static("/v1/messages");
        for key in ["ordinary", "local-test", "retired"] {
            let mut headers = HeaderMap::new();
            headers.insert("x-api-key", key.parse().unwrap());
            for (model, wb) in [
                ("shared", false),
                ("shared（Trae）", false),
                ("shared（WorkBuddy）", true),
            ] {
                let result = route_chat(
                    &state,
                    &uri,
                    &headers,
                    json!({"model":model}).to_string().into(),
                )
                .await;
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
            .join("target")
            .join(format!("listing-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(crate::relay::config::ConfigStore::load(&dir));
        let mut state = isolated_relay(Some(config.clone()));
        let models = |other: &str| {
            ["same", other]
                .map(|id| ModelInfo {
                    config_name: id.into(),
                    display: id.into(),
                    wire: id.into(),
                    context: Some(1_000_000),
                    max_output: Some(8192),
                    context_source: "catalog",
                    efforts: None,
                    credit_multiplier: None,
                    allowed_identities: Vec::new(),
                })
                .to_vec()
        };
        *state.catalog.current.lock().await = Some(Arc::new(CatalogSnapshot {
            session: state.store.catalog_session().await.unwrap(),
            entries: vec![json!({})],
            models: models("trae-only"),
            names: vec![],
            fetched_at: Instant::now(),
        }));
        state.workbuddy = Some(Arc::new(WorkBuddy::cached_for_test(models("wb-only"))));
        let list = |key: &'static str| {
            let state = state.clone();
            async move {
                let mut headers = HeaderMap::new();
                headers.insert("x-api-key", key.parse().unwrap());
                let response = models_handler(State(state), headers).await;
                assert_eq!(response.status(), StatusCode::OK);
                let body = axum::body::to_bytes(response.into_body(), 8192)
                    .await
                    .unwrap();
                let data: Value = serde_json::from_slice(&body).unwrap();
                data["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| {
                        assert_eq!(
                            item["display_name"],
                            model_id(
                                &item["config_name"]
                                    .as_str()
                                    .unwrap()
                                    .replace("[1m]", " (1M)"),
                                item["provider"].as_str().unwrap()
                            )
                        );
                        item["id"].as_str().unwrap().to_owned()
                    })
                    .collect::<Vec<_>>()
            }
        };
        config
            .update(|cfg| {
                for p in &mut cfg.providers {
                    p.enabled = true;
                    p.selected_models =
                        vec![if p.id == "trae" { "same" } else { "wb-only" }.into()];
                }
            })
            .await
            .unwrap();
        assert_eq!(
            list("local-test").await,
            [
                "same（Trae）",
                "same[1m]（Trae）",
                "wb-only（WorkBuddy）",
                "wb-only[1m]（WorkBuddy）",
            ]
        );
        config
            .update(|cfg| {
                for p in &mut cfg.providers {
                    p.selected_models.clear();
                    p.models_hidden = p.id == "workbuddy";
                }
            })
            .await
            .unwrap();
        assert_eq!(list("local-test").await.len(), 4);
        let persisted = crate::relay::config::ConfigStore::load(&dir);
        assert_eq!(persisted.model_selection("workbuddy").await, None);
        assert!(persisted.provider_enabled("workbuddy").await);
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn workbuddy_effort_updates_live_and_survives_restart_without_touching_other_parameters()
    {
        use crate::relay::config::ConfigStore;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("effort-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(ConfigStore::load(&dir));
        assert_eq!(config.reasoning_effort().await, Effort::Auto);
        config
            .update(|cfg| {
                cfg.providers
                    .iter_mut()
                    .find(|p| p.id == "workbuddy")
                    .unwrap()
                    .enabled = true;
            })
            .await
            .unwrap();
        let state = isolated_relay(Some(config.clone()));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for (setting, expected) in [
            (Effort::Auto, "low"),
            (Effort::Max, "max"),
            (Effort::None, "none"),
        ] {
            config
                .update(|cfg| cfg.settings.reasoning_effort = setting)
                .await
                .unwrap();
            let raw = json!({"model":"deepseek-v4.1-flash[1m]（WorkBuddy）", "max_tokens":37,
                "messages":[{"role":"user","content":"ok"}], "temperature":0,
                "thinking":{"type":"adaptive"}, "output_config":{"effort":"low"}})
            .to_string();
            for path in ["/v1/messages", "/v1/chat/completions"] {
                let chat = route_chat(
                    &state,
                    &Uri::from_static(path),
                    &headers,
                    raw.clone().into(),
                )
                .await
                .unwrap();
                let mut body = if path.ends_with("messages") {
                    let req = convert::workbuddy_from_anthropic(chat.body, &[]).unwrap();
                    workbuddy::chat_body(&req.model, req.messages, req.generation_extra)
                } else {
                    chat.body
                };
                let sent = chat
                    .workbuddy
                    .unwrap()
                    .apply_effort(&mut body, chat.effort)
                    .await;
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
        assert_eq!(
            json!(loaded.get().await.settings)["reasoningEffort"],
            "none"
        );
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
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
        let gw = Arc::new(test_gateway(format!(
            "http://{}",
            listener.local_addr().unwrap()
        )));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = RelayState::new(
            "local-test".into(),
            Catalog::new(gw, Arc::new(CredentialStore::test_store())),
            None,
            None,
            Activity::default(),
        );
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for (path, mut body, expected) in [
            (
                "/v1/messages",
                json!({"model":"opus[1m]", "output_config":{"effort":"max"}}),
                Some("extra_high"),
            ),
            (
                "/v1/chat/completions",
                json!({"model":"deepseek-v4.1-flash（Trae）","reasoning_effort":"low"}),
                Some("light"),
            ),
            (
                "/v1/messages",
                json!({"model":"opus","thinking":{"type":"adaptive"}}),
                None,
            ),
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
            .route(
                gateway::CATALOG_PATH,
                post(|| async {
                    axum::Json(json!({"config_info_list":[{
                        "config_name":"test-model",
                        "model_detail_list":[{"model_name":"test__max"}]
                    }]}))
                }),
            )
            .route(
                gateway::CHAT_PATH,
                post(move |axum::Json(body): axum::Json<Value>| async move {
                    assert_eq!(body["config_name"], "test-model");
                    assert_eq!(body["max_tokens"], 64);
                    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                    notify.send(tx).unwrap();
                    sse_response(rx)
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gw = Arc::new(test_gateway(format!("http://{addr}")));
        let activity = Activity::default();
        let state = RelayState::new(
            "local-test".into(),
            Catalog::new(gw, Arc::new(CredentialStore::test_store())),
            None,
            None,
            activity.clone(),
        );
        let probe = tokio::spawn(async move { probe_model(state, "test-model[1m]（Trae）").await });
        let tx = tokio::time::timeout(Duration::from_secs(3), connections.recv())
            .await
            .unwrap()
            .unwrap();
        let waiting = json!(activity.snapshot(None).await);
        assert_eq!(waiting["requests"][0]["model"], "test-model");
        assert_eq!(waiting["requests"][0]["source"], "模型测速");
        assert_eq!(waiting["requests"][0]["streaming"], false);
        tx.send(Ok(
            b"event: output\ndata: {\"reasoning_content\":\"... \"}\n\n".to_vec(),
        ))
        .unwrap();
        let update = activity.snapshot(waiting["revision"].as_u64());
        let output = tokio::time::timeout(Duration::from_secs(2), update)
            .await
            .unwrap();
        assert_eq!(json!(output)["requests"][0]["streaming"], true);
        tx.send(Ok(concat!(
            "event: output\ndata: {\"response\":\"OK\"}\n\n",
            "event: token_usage\ndata: {\"prompt_tokens\":12,\"completion_tokens\":2}\n\n",
            "event: done\ndata: {\"finish_reason\":\"stop\"}\n\n",
        )
        .as_bytes()
        .to_vec()))
            .unwrap();
        drop(tx);
        let stats = json!(probe.await.unwrap().unwrap());
        assert_eq!(stats["inputTokens"], 12);
        assert_eq!(stats["outputTokens"], 2);
        assert!(stats["firstTextMs"].is_number());
        let id = json!(activity.history.list("trae"))[0]["id"]
            .as_u64()
            .unwrap();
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
        assert!(probe_model(state.clone(), "test（WorkBuddy）")
            .await
            .is_err());
        let idle = json!(state.activity.snapshot(None).await);
        assert_eq!(idle["requests"], json!([]));
        assert_eq!(idle["revision"], 2);
        assert_eq!(idle["stats"]["workbuddy"]["failed"], 1);
        assert!(idle["stats"]["workbuddy"]["error"]
            .as_str()
            .unwrap()
            .contains("凭据"));
        let pending = state.activity.begin("trae", "test");
        let started = json!(state.activity.snapshot(None).await);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_sse(tx, async move {
            let _pending = pending;
            std::future::pending::<()>().await;
        });
        drop(sse_response(rx));
        let update = state.activity.snapshot(started["revision"].as_u64());
        let cleared = tokio::time::timeout(Duration::from_secs(1), update)
            .await
            .unwrap();
        assert_eq!(json!(cleared)["requests"], json!([]));
        assert!(json!(state.activity.history.list("trae"))[0]["error"]
            .as_str()
            .unwrap()
            .contains("取消"));
    }

    #[tokio::test]
    async fn provider_switches_apply_without_restarting_the_relay() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("wb-switch-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(crate::relay::config::ConfigStore::load(&dir));
        let app = router(isolated_relay(Some(config.clone())));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let post = |path: &str| {
            client
                .post(format!("http://{address}{path}"))
                .header("x-api-key", "local-test")
        };
        for enabled in [false, true, false] {
            config
                .update(|cfg| {
                    for p in &mut cfg.providers {
                        p.enabled = p.id == "workbuddy" && enabled;
                    }
                })
                .await
                .unwrap();
            let count = post("/v1/messages/count_tokens")
                .json(&json!({"model":"test（WorkBuddy）"}))
                .send()
                .await
                .unwrap();
            assert_eq!(
                count.status(),
                if enabled {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                }
            );
            for path in ["/v1/messages", "/v1/chat/completions", "/v1/v1/messages"] {
                let response = post(path)
                    .json(&json!({
                        "model":"test（WorkBuddy）", "messages":[{"role":"user","content":"test"}]
                    }))
                    .send()
                    .await
                    .unwrap();
                // When enabled the isolated adapter has no credentials, so
                // it rejects locally without sending a request to either host.
                assert_eq!(
                    response.status(),
                    if enabled {
                        StatusCode::BAD_GATEWAY
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                );
                assert!(response.text().await.unwrap().contains("WorkBuddy"));
            }
            let trae = post("/v1/messages")
                .json(&json!({"model":"test"}))
                .send()
                .await
                .unwrap();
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
        let call = |function| {
            StreamEvent::ToolCalls(convert::tool_fragments(&json!([
                {"index": 0, "function": function}
            ])))
        };
        streamer
            .on_event(StreamEvent::ToolCalls(convert::tool_fragments(&json!([
                {"index": 0, "id": "call_original", "function": {"arguments": "{\"x\":"}}
            ]))))
            .unwrap();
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
                "data: {\"choices\":[],\"usage\":{\"credit\":0.51,\"completion_tokens\":19,\"prompt_tokens\":50,\"prompt_cache_hit_tokens\":40,\"prompt_cache_write_tokens\":2}}\n\n",
                "data: [DONE]\n\n",
            )
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut state = isolated_relay(None);
        state.workbuddy = Some(Arc::new(WorkBuddy::loopback_for_test(
            listener.local_addr().unwrap(),
        )));
        let task = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        for (index, stream) in [true, false].into_iter().enumerate() {
            let raw = json!({"model":"shared（WorkBuddy）","stream":stream,"messages":[{"role":"user","content":"test"}]});
            let response = openai_handler(
                State(state.clone()),
                Extension(RequestStarted(Instant::now())),
                Uri::from_static("/v1/chat/completions"),
                headers.clone(),
                raw.to_string().into(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            assert!(std::str::from_utf8(&body).unwrap().contains("ok"));
            let snapshot = json!(state.activity.snapshot(None).await);
            assert!(snapshot["stats"].get("trae").is_none());
            let stats = &snapshot["stats"]["workbuddy"];
            assert_eq!(stats["success"], index + 1);
            assert_eq!(stats["last"]["tokens"], 19);
            let detail = json!(state
                .activity
                .history
                .detail("workbuddy", stats["last"]["id"].as_u64().unwrap()));
            assert_eq!(detail["stream"], stream);
            assert_eq!(detail["row"]["tokens"], 19);
            assert_eq!(detail["input"], 50);
            assert_eq!(detail["cache_read"], 40);
            assert_eq!(detail["cache_write"], 2);
            assert_eq!(detail["credit"], 0.51);
            assert!(!std::str::from_utf8(&body).unwrap().contains("credit"));
            assert!(std::str::from_utf8(&body)
                .unwrap()
                .contains(r#""cached_tokens":40"#));
            assert_eq!(detail["parts"][1]["text"], "ok");
            assert!(detail["upstream"].as_u64().unwrap() > 0);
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
        assert_eq!(
            delta.data["usage"],
            json!({"input_tokens": 448566, "output_tokens": 1143})
        );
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
        collect_openai_stream(response, &mut result, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(result.text_parts, ["你好🌏"]);
        assert_eq!(result.usage.get("prompt_tokens"), Some(&json!(123)));
    }

    #[tokio::test]
    async fn trae_rejected_generation_is_not_a_bad_gateway() {
        let body = r#"{"code":4011,"message":"access_rejected [U002]","detail":"private"}"#;
        let direct = ApiError::from(gateway::GatewayError::Http { status: 403, body: body.into() });
        assert_eq!(direct.status, StatusCode::FORBIDDEN);
        assert!(direct.message.contains("U002") && !direct.message.contains("private"));
        for (data, status) in [
            (body, StatusCode::FORBIDDEN),
            (r#"{"error":{"code":"4011","message":"private"}}"#, StatusCode::FORBIDDEN),
            (r#"{"code":5000,"message":"server busy"}"#, StatusCode::BAD_GATEWAY),
        ] {
            let response = axum::http::Response::new(format!("event: error\ndata: {data}\n\n"));
            let err = collect_stream(response.into(), &mut StreamResult::new(), |_| Ok(()))
                .await.unwrap_err();
            assert_eq!(err.status, status);
            assert!(!err.message.contains("private"));
        }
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
        collect_stream(response, &mut result, |_| Ok(()))
            .await
            .unwrap();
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
        let bytes =
            tokio::time::timeout(Duration::from_millis(500), axum::body::to_bytes(body, 1024))
                .await
                .expect("heartbeat held the response open")
                .unwrap();
        assert_eq!(bytes.as_ref(), b"data: [DONE]\n\n");
    }

    #[tokio::test]
    async fn workbuddy_credit_preserves_zero_and_does_not_sum_snapshots() {
        for (usage, expected) in [
            ("{}", None),
            (r#"{"credit":0}"#, Some(0.0)),
            (r#"{"credit":0.23}"#, Some(0.23)),
        ] {
            let frame = format!("data: {{\"choices\":[],\"usage\":{usage}}}\n\n");
            let response = axum::http::Response::new(format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"ok\"}}}}]}}\n\n{frame}{frame}data: [DONE]\n\n"
            )).into();
            let mut result = StreamResult::new();
            collect_openai_stream(response, &mut result, |_| Ok(()))
                .await
                .unwrap();
            assert_eq!(result.credit, expected);
        }
    }

    #[tokio::test]
    async fn workbuddy_cache_aliases_count_hits_once_despite_placeholder_zeros() {
        let response = axum::http::Response::new(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            r#"data: {"choices":[],"usage":{"prompt_tokens":6538,"completion_tokens":3,"prompt_cache_hit_tokens":6400,"prompt_tokens_details":{"cached_tokens":6400},"cached_tokens":0,"cache_read_input_tokens":0,"prompt_cache_write_tokens":0}}"#,
            "\n\ndata: [DONE]\n\n",
        )).into();
        let mut result = StreamResult::new();
        collect_openai_stream(response, &mut result, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(result.usage["prompt_tokens"], 6538);
        assert_eq!(result.usage["prompt_tokens_details"]["cached_tokens"], 6400);
        let expected = json!({"input_tokens":138,"output_tokens":3,
            "cache_read_input_tokens":6400,"cache_creation_input_tokens":0});
        assert_eq!(result.anthropic_delta_usage(), expected);
        assert_eq!(result.anthropic_response_usage(), expected);
    }

    #[tokio::test]
    async fn trae_cache_reads_and_writes_are_separate_from_uncached_input() {
        let response = axum::http::Response::new(concat!(
            "event: output\ndata: {\"response\":\"ok\"}\n\n",
            "event: token_usage\ndata: {\"prompt_tokens\":100,\"cache_read_input_tokens\":70,\"cache_creation_input_tokens\":20}\n\n",
            "event: done\ndata: {\"finish_reason\":\"stop\"}\n\n"
        )).into();
        let mut result = StreamResult::new();
        collect_stream(response, &mut result, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(result.cache_counts(), (Some(70), Some(20)));
        assert_eq!(
            result.anthropic_delta_usage(),
            json!({"input_tokens":10,"output_tokens":0,
            "cache_read_input_tokens":70,"cache_creation_input_tokens":20})
        );
    }

    #[test]
    fn cache_stats_distinguish_absent_zero_and_invalid_counts() {
        let mut result = StreamResult::new();
        result.merge_usage(&json!({"prompt_tokens":10}));
        assert_eq!(result.cache_counts(), (None, None));
        result.merge_usage(&json!({"prompt_cache_hit_tokens":0}));
        assert_eq!(result.cache_counts(), (Some(0), None));
        result.merge_usage(&json!({"prompt_cache_hit_tokens":8,"cache_creation_input_tokens":5}));
        assert_eq!(
            result.anthropic_delta_usage(),
            json!({"input_tokens":10,"output_tokens":0})
        );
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

    #[tokio::test]
    async fn raw_chat_queue_frames_reach_local_status_and_stay_out_of_text() {
        let wire = concat!(
            "event: queue_begin\ndata: {\"queue_id\":\"opaque\"}\n\n",
            "event: request_wait_in_queue\ndata: {\"position\":150}\n\n",
            "event: queue_end\ndata: {}\n\n",
            "event: output\ndata: {\"response\":\"OK\"}\n\n",
            "event: done\ndata: {\"finish_reason\":\"stop\"}\n\n"
        );
        let response = axum::http::Response::new(wire).into();
        let activity = Activity::default();
        let mut pending = activity.begin("trae", "kimi-k3.2-flash");
        let mut result = StreamResult::new();
        let mut queue_seen = 0usize;
        collect_stream(response, &mut result, |event| {
            if matches!(event, StreamEvent::Queue(_)) {
                queue_seen += 1;
            }
            event.record(&mut pending);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(queue_seen, 3);
        assert_eq!(result.text_parts, ["OK"]);
        assert!(result.reasoning_parts.is_empty());
        assert!(result.tool_parts.is_empty());
        pending.complete(Some(2));
        drop(pending);
        let snap = json!(activity.snapshot(None).await);
        assert_eq!(snap["stats"]["trae"]["success"], 1);
        assert_eq!(snap["stats"]["trae"]["failed"], 0);
        assert_eq!(snap["stats"]["trae"]["error"], Value::Null);
        let id = activity.history.list("trae")[0].id;
        let detail = activity.history.detail("trae", id).unwrap();
        assert_eq!(detail.queue_position, None);
        assert_eq!(detail.queue_start_position, Some(150));
        let text: String = detail
            .parts
            .iter()
            .filter(|p| p.kind == "text")
            .map(|p| p.text.as_str())
            .collect();
        assert_eq!(text, "OK");
    }

    #[tokio::test]
    async fn relay_streams_emit_in_band_queue_frames_and_expose_status_endpoint() {
        let app = Router::new()
            .route(
                gateway::CATALOG_PATH,
                post(|| async {
                    axum::Json(json!({"config_info_list":[{
                        "config_name":"q-model",
                        "model_detail_list":[{"model_name":"q-model__max"}]
                    }]}))
                }),
            )
            .route(
                gateway::CHAT_PATH,
                post(|| async {
                    let wire = concat!(
                        "event: queue_begin\ndata: {\"queue_id\":\"q\"}\n\n",
                        "event: request_wait_in_queue\ndata: {\"position\":138}\n\n",
                        "event: queue_end\ndata: {}\n\n",
                        "event: output\ndata: {\"reasoning_content\":\"model-thought\"}\n\n",
                        "event: output\ndata: {\"response\":\"OK\"}\n\n",
                        "event: done\ndata: {\"finish_reason\":\"stop\"}\n\n"
                    );
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(wire))
                        .unwrap()
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let base = format!("http://{addr}");
        let gw = Arc::new(test_gateway(base));
        let store = Arc::new(CredentialStore::test_store());
        let state = RelayState {
            key: Arc::new("local-test".into()),
            activity: Activity::default(),
            managed_keys: None,
            catalog: Catalog::new(gw.clone(), store.clone()),
            gateway: gw,
            store,
            workbuddy: Some(Arc::new(WorkBuddy::unconfigured_for_test())),
        };
        let activity = state.activity.clone();
        let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let app = router(state);
        let relay = tokio::spawn(async move { axum::serve(relay_listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{relay_addr}");

        let anth = client
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", "local-test")
            .json(&json!({
                "model": "q-model", "stream": true, "max_tokens": 64, "trae_channel": "raw",
                "messages": [{"role":"user","content":"hi"}]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(anth.contains("event: ping"), "anth queue should use ping: {anth}");
        assert!(anth.contains("\"a3_queue\""), "{anth}");
        assert!(anth.contains("\"state\":\"queued\"") && anth.contains("\"state\":\"dequeued\""), "{anth}");
        assert!(anth.contains("\"text\":\"OK\""), "model text intact: {anth}");

        let openai = client
            .post(format!("{base}/v1/chat/completions"))
            .header("x-api-key", "local-test")
            .json(&json!({
                "model": "q-model", "stream": true, "trae_channel": "raw",
                "messages": [{"role":"user","content":"hi"}]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let mut openai_model_text = String::new();
        let mut openai_body_lines = 0usize;
        let mut openai_think_lines = 0usize;
        let mut saw_openai_queue = false;
        for line in openai.lines().filter(|l| l.starts_with("data: ")) {
            let body = line.trim_start_matches("data: ");
            if body == "[DONE]" {
                continue;
            }
            let v: Value = serde_json::from_str(body).unwrap();
            if v["a3_queue"]["state"] == "queued" {
                saw_openai_queue = true;
                assert_eq!(v["choices"], json!([]));
            }
            for c in v["choices"].as_array().unwrap() {
                if let Some(t) = c["delta"]["content"].as_str() {
                    if t.starts_with("【A3Switch】") {
                        openai_body_lines += 1;
                    } else {
                        openai_model_text.push_str(t);
                    }
                }
                if let Some(t) = c["delta"]["reasoning_content"].as_str() {
                    if t.contains("【A3Switch】") {
                        openai_think_lines += 1;
                    }
                }
            }
        }
        assert!(saw_openai_queue, "openai stream should carry a3_queue: {openai}");
        assert_eq!(openai_body_lines, 1, "openai body shows one concise queue line: {openai}");
        assert!(openai.contains("正在排队中，还剩"), "body text includes remaining count: {openai}");
        assert!(openai_think_lines >= 2, "thinking carries queue detail and closing: {openai}");
        assert_eq!(openai_model_text, "OK", "queue lines must not mix into model answer");
        assert!(anth.contains("正在排队中，还剩"), "anth body shows remaining count: {anth}");
        assert_eq!(
            anth.matches(r#""type":"thinking""#).count(),
            2,
            "A3 queue thinking block and model thinking block must be separate: {anth}"
        );
        // A3's own trajectory keeps only real model output in text parts.
        for row in activity.history.list("trae") {
            let detail = activity.history.detail("trae", row.id).unwrap();
            let text: String = detail
                .parts
                .iter()
                .filter(|p| p.kind == "text")
                .map(|p| p.text.as_str())
                .collect();
            assert_eq!(text, "OK", "local trace text stays model-only");
        }

        let status = client
            .get(format!("{base}/v1/queue/status"))
            .header("x-api-key", "local-test")
            .send()
            .await
            .unwrap();
        assert!(status.status().is_success());
        let doc: Value = status.json().await.unwrap();
        assert_eq!(doc["queues"].as_array().unwrap().len(), 0);
        let unauth = client.get(format!("{base}/v1/queue/status")).send().await.unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        relay.abort();
        upstream.abort();
    }

    #[test]
    fn anthropic_streamer_does_not_forward_queue_events_to_client() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut streamer = AnthropicStreamer::new(tx);
        streamer
            .on_event(StreamEvent::Queue(gateway::QueueEvent::Start))
            .unwrap();
        streamer
            .on_event(StreamEvent::Queue(gateway::QueueEvent::Update(Some(10))))
            .unwrap();
        streamer
            .on_event(StreamEvent::Queue(gateway::QueueEvent::End))
            .unwrap();
        assert!(rx.try_recv().is_err(), "queue events must not emit client SSE frames");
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
            if is_cjk(ch) {
                cjk += 1
            } else {
                other += 1
            }
        }
        assert!(cjk > other, "the sample must be mostly CJK");
        assert!(is_cjk('，'), "CJK punctuation counts as CJK");
        assert!(is_cjk('あ'), "kana counts as CJK");
        assert!(!is_cjk('a'), "latin does not");
        assert!(!is_cjk('1'), "digits do not");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn workbuddy_rate_limit_switches_backup_and_retries_once() {
        use axum::{
            http::StatusCode,
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };
        use std::sync::Mutex as StdMutex;
        let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
        let recorder = seen.clone();
        let reset_at = chrono::Utc::now().timestamp() + 3600;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v3/config", get(|| async {
                Json(json!({"data":{"agents":[{"models":["deepseek-v4.1-flash"]}]}}))
            }))
            .route("/billing/meter/get-user-resource-summary", post(|| async {
                Json(json!({"data":{"TotalCredits":10}}))
            }))
            .route("/v2/chat/completions", post(move |headers: axum::http::HeaderMap| {
                let recorder = recorder.clone();
                async move {
                    let token = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    recorder.lock().unwrap().push(token.clone());
                    if token == "Bearer token-a" {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"code":6004,"msg":"频率限制","resetAt":reset_at})),
                        )
                            .into_response();
                    }
                    (StatusCode::OK, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n").into_response()
                }
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbuddy-auth.json");
        let auth_a = workbuddy::WorkBuddyAuth {
            access_token: "token-a".into(),
            refresh_token: "refresh-a".into(),
            uid: "a".into(),
            domain: base.clone(),
            ..Default::default()
        };
        super::super::wb_session::save(&path, &auth_a, false).unwrap();
        let wb = Arc::new(WorkBuddy::from_path(dir.path(), path));
        wb.add_cloud_account(&workbuddy::LoginResult {
            auth: workbuddy::WorkBuddyAuth {
                access_token: "token-b".into(),
                refresh_token: "refresh-b".into(),
                uid: "b".into(),
                domain: base,
                ..Default::default()
            },
            nickname: "b".into(),
            avatar_url: String::new(),
        })
        .await
        .unwrap();
        let config = Arc::new(crate::relay::config::ConfigStore::load(dir.path()));
        config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "workbuddy") {
                    provider.enabled = true;
                    provider.auto_switch = true;
                }
            })
            .await
            .unwrap();
        let base_gateway = Arc::new(test_gateway("http://127.0.0.1:1".into()));
        let store = Arc::new(CredentialStore::test_store());
        let state = RelayState {
            key: Arc::new("local-test".into()),
            activity: Activity::default(),
            managed_keys: Some(config),
            catalog: Catalog::new(base_gateway.clone(), store.clone()),
            gateway: base_gateway,
            store,
            workbuddy: Some(wb.clone()),
        };
        let body = json!({
            "model": "deepseek-v4.1-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true
        });
        let result = send_workbuddy_with_failover(&state, &wb, &body, "deepseek-v4.1-flash").await;
        assert!(
            result.is_ok(),
            "retry on backup account should succeed: {:?}",
            result.err()
        );
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.first().map(String::as_str), Some("Bearer token-a"));
        assert!(seen.len() >= 3, "probe + retry on backup: {seen:?}");
        assert!(
            seen[1..].iter().all(|token| token == "Bearer token-b"),
            "{seen:?}"
        );
        assert_eq!(wb.active_uid().await.as_deref(), Some("b"));
        assert!(wb.has_active_limit("a", Some("deepseek-v4.1-flash")).await);
        let snapshot = json!(state.activity.snapshot(None).await);
        assert_eq!(snapshot["stats"]["workbuddy"]["switches"], 1);
        server.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn trae_rate_limit_switches_backup_and_retries_once() {
        use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
        use std::sync::Mutex as StdMutex;
        let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
        let recorder = seen.clone();
        let reset_at = chrono::Utc::now().timestamp() + 3600;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/trae/api/v2/pay/ide_user_ent_usage", post(|| async {
                Json(json!({"balance_summary":[{"total_balance":5}]}))
            }))
            .route("/api/ide/v1/get_detail_param", post(|| async {
                Json(json!({"config_info_list":[{
                    "config_name":"deepseek-v4.1-flash","config_source":1,
                    "display_config":{"display_name":"DeepSeek-V4.1-Flash"},
                    "display_contact_config":"{\"consumption_rate\":{\"enable\":true,\"data\":{\"rate\":0.06}}}",
                    "model_detail_list":[{"model_name":"deepseek-v4.1-flash__max"}]
                }]}))
            }))
            .route("/api/ide/v2/llm_raw_chat", post(move |headers: axum::http::HeaderMap| {
                let recorder = recorder.clone();
                async move {
                    let uid = headers
                        .get("x-uid")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    recorder.lock().unwrap().push(uid.clone());
                    if uid == "uid-a" {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"code":429,"message":"频率限制","resetAt":reset_at})),
                        )
                            .into_response();
                    }
                    (StatusCode::OK, "event: output\ndata: {\"response\":\"ok\"}\n\nevent: done\ndata: {\"finish_reason\":\"stop\"}\n\n").into_response()
                }
            }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let cloud = json!({
            "version": 1,
            "activeUid": "uid-a",
            "accounts": [
                {"uid":"uid-a","nickname":"A","alias":"","addedAt":"","retryAfter":null,
                 "credential":{"token":"token-a","user_id":"uid-a","refresh_token":"rt-a","client_id":"test","exchange_host":base}},
                {"uid":"uid-b","nickname":"B","alias":"","addedAt":"","retryAfter":null,
                 "credential":{"token":"token-b","user_id":"uid-b","refresh_token":"rt-b","client_id":"test","exchange_host":base}}
            ]
        });
        super::super::wb_session::save_json(
            &dir.path().join("trae-cloud-accounts.json"),
            &cloud,
            false,
        )
        .unwrap();
        let store = Arc::new(CredentialStore::with_config_dir(dir.path()));
        let config = Arc::new(crate::relay::config::ConfigStore::load(dir.path()));
        config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                    provider.enabled = true;
                    provider.auto_switch = true;
                }
            })
            .await
            .unwrap();
        let gateway = Arc::new(test_gateway(base));
        let state = RelayState {
            key: Arc::new("local-test".into()),
            activity: Activity::default(),
            managed_keys: Some(config),
            catalog: Catalog::new(gateway.clone(), store.clone()),
            gateway,
            store: store.clone(),
            workbuddy: None,
        };
        let cred = store.get().await.unwrap();
        let result = send_trae_with_failover(
            &state,
            &json!({"model":"deepseek-v4.1-flash","messages":[]}),
            "deepseek-v4.1-flash",
            cred,
        )
        .await;
        assert!(
            result.is_ok(),
            "retry on backup account should succeed: {:?}",
            result.err()
        );
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.first().map(String::as_str), Some("uid-a"));
        assert!(seen.len() >= 3, "probe + retry on backup: {seen:?}");
        assert!(seen[1..].iter().all(|uid| uid == "uid-b"), "{seen:?}");
        assert_eq!(store.active_uid().await.as_deref(), Some("uid-b"));
        assert!(
            store
                .has_active_limit("uid-a", Some("deepseek-v4.1-flash"))
                .await
        );
        let snapshot = json!(state.activity.snapshot(None).await);
        assert_eq!(snapshot["stats"]["trae"]["switches"], 1);
        server.abort();
    }

    /// The two scripts must not collapse to the same divisor.
    #[test]
    fn estimate_differs_by_script_for_equal_lengths() {
        let zh: String = "汉字".repeat(50); // 100 chars
        let en: String = "ab".repeat(50); // 100 chars
        let zh_cjk = zh.chars().filter(|c| is_cjk(*c)).count();
        let en_cjk = en.chars().filter(|c| is_cjk(*c)).count();
        let zh_tokens = zh_cjk as f64 / 1.8 + (100 - zh_cjk) as f64 / 4.7;
        let en_tokens = en_cjk as f64 / 1.8 + (100 - en_cjk) as f64 / 4.7;
        assert!(
            zh_tokens > en_tokens * 1.5,
            "CJK must cost clearly more per character: {zh_tokens} vs {en_tokens}"
        );
    }
    #[test]
    fn native_v5_usage_reports_real_counts_and_keeps_unknown_cache_fields_unset() {
        let mut result = StreamResult::new();
        result.merge_v5_usage(&json!({
            "prompt_tokens": 1200, "completion_tokens": 16, "total_tokens": 1216,
            "reasoning_tokens": 12, "magpie_cache_unknown": true
        }));
        assert_eq!(result.usage["prompt_tokens"], 1200);
        assert_eq!(result.usage["completion_tokens"], 16);
        assert_eq!(
            result.usage["completion_tokens_details"]["reasoning_tokens"],
            12
        );
        assert_eq!(result.cache_counts().0, None);
        assert_eq!(result.cache_counts().1, None);
        assert_eq!(result.credit, None);
        assert_eq!(result.usage["magpie_cache_unknown"], true);
        let anthropic = result.anthropic_delta_usage();
        assert_eq!(anthropic["input_tokens"], 1200);
        assert_eq!(anthropic["output_tokens"], 16);
        assert!(anthropic.get("cache_read_input_tokens").is_none());
        // A later real native report replaces the unknown marker.
        result.merge_v5_usage(&json!({
            "prompt_tokens": 1200, "completion_tokens": 18, "cache_read_input_tokens": 1150,
            "cache_creation_input_tokens": 40
        }));
        assert_eq!(result.cache_counts(), (Some(1150), Some(40)));
        assert!(result.usage.get("magpie_cache_unknown").is_none());
        let anthropic = result.anthropic_delta_usage();
        assert_eq!(anthropic["input_tokens"], 10);
        assert_eq!(anthropic["cache_read_input_tokens"], 1150);
        assert_eq!(anthropic["cache_creation_input_tokens"], 40);
        assert_eq!(anthropic["output_tokens"], 18);
    }

    #[test]
    fn native_affinity_is_per_session_and_does_not_change_when_other_session_remembers() {
        let affinity = NativeAffinity::default();
        assert_eq!(affinity.get("session-a"), None);
        affinity.remember("session-a", "uid-one");
        affinity.remember("session-b", "uid-two");
        assert_eq!(affinity.get("session-a").as_deref(), Some("uid-one"));
        assert_eq!(affinity.get("session-b").as_deref(), Some("uid-two"));
        affinity.remember("session-a", "uid-two-after-failover");
        assert_eq!(
            affinity.get("session-a").as_deref(),
            Some("uid-two-after-failover")
        );
        assert_eq!(affinity.get("session-c"), None);
        affinity.remember("session-a", "");
        assert_eq!(
            affinity.get("session-a").as_deref(),
            Some("uid-two-after-failover")
        );
    }
    #[test]
    fn native_billing_credits_prefer_source_precision_and_zero_cache_is_measured() {
        let gateway = test_gateway("http://127.0.0.1:9".into());
        let _ = gateway;
        let bill = gateway::SettledUsage {
            credits: Some(0.05280),
            credits_float: Some(0.05),
            credits_by_source: [("trae".to_string(), json!(0.05280))].into_iter().collect(),
            cache_read: Some(0),
            cache_write: Some(0),
            input_tokens: Some(2683),
            output_tokens: Some(18),
            source: "f59cada746d8d0fc389763df".into(),
        };
        let mut result = StreamResult::new();
        result.merge_v5_usage(&json!({"prompt_tokens":2683,"completion_tokens":18,"total_tokens":2701,"magpie_cache_unknown":true}));
        assert_eq!(result.cache_counts().0, None);
        result.apply_native_settlement(&bill);
        assert_eq!(result.credit, Some(0.05280));
        assert_eq!(result.cache_counts(), (Some(0), Some(0)));
        result.merge_v5_usage(&json!({"prompt_tokens":2683,"completion_tokens":18,"total_tokens":2701,"reasoning_tokens":16,"magpie_cache_unknown":true}));
        assert!(
            result.usage.get("magpie_cache_unknown").is_none(),
            "bill has explicit measured cache counters, should replace unknown"
        );
        let out = result.outgoing_usage().unwrap();
        assert_eq!(out["credit"], 0.05280);
        assert_eq!(out["credits_float"], 0.05);
        assert_eq!(out["credits_by_source"]["trae"], 0.05280);
        assert_eq!(out["prompt_tokens_details"]["cached_tokens"], 0);
        assert_eq!(out["cache_read_input_tokens"], 0);
        assert_eq!(out["credit_source"], "trae_native_billing");
        // Without a settled bill, no credits are invented.
        let mut pending = StreamResult::new();
        pending.merge_v5_usage(
            &json!({"prompt_tokens":100,"completion_tokens":5,"magpie_cache_unknown":true}),
        );
        let out = pending.outgoing_usage().unwrap();
        assert!(out.get("credit").is_none());
        assert_eq!(out["magpie_cache_unknown"], true);
        assert!(out.get("credit_source").is_none());
    }

    #[test]
    fn native_billing_rejects_stale_foreign_empty_and_error_envelopes() {
        use gateway::{parse_billing_payload, BillingOutcome};
        let real = r#"{"user_usage_group_by_session":{"amount_float":0.05,"credits_float":0.05,"extra_info":{"cache_read_token":0,"cache_write_token":0,"input_token":2683,"output_token":18},"session_id":"turn-expected","usage_group_details":[{"credits_by_source":{"trae":"0.05280"},"amount_float":0.05}],"user_input_preview":"private prompt"}}"#;
        let bill = parse_billing_payload(real).unwrap().unwrap();
        assert_eq!(bill.credits, Some(0.0528));
        assert_eq!(bill.credits_float, Some(0.05));
        assert_eq!(bill.cache_read, Some(0));
        assert_eq!(bill.cache_write, Some(0));
        assert_eq!(bill.input_tokens, Some(2683));
        assert_eq!(bill.output_tokens, Some(18));
        assert_eq!(bill.source, "turn-expected");
        assert!(!format!("{bill:?}").contains("private prompt"));
        let empty = r#"{"user_usage_group_by_session":{"credits_float":0,"extra_info":{"cache_read_token":0,"input_token":0,"output_token":0},"session_id":""}}"#;
        assert!(parse_billing_payload(empty).unwrap().is_none());
        assert!(parse_billing_payload(r#"{"code":4011,"message":"denied"}"#).is_err());
        let err = parse_billing_payload(r#"{"code":{"text":"private preview"}}"#).unwrap_err();
        assert!(!err.contains("private preview"));
        assert!(parse_billing_payload("not JSON").is_err());
        let wrapped = r#"{"code":0,"data":{"user_usage_group_by_session":{"credits_float":"0.07","session_id":"turn-expected","extra_info":{"cache_read_token":"123","input_token":500,"output_token":8}}}}"#;
        let b = parse_billing_payload(wrapped).unwrap().unwrap();
        assert_eq!(b.credits, Some(0.07));
        assert_eq!(b.cache_read, Some(123));
        let _ = BillingOutcome::Pending;
    }

    #[test]
    fn native_affinity_never_offers_unknown_credit_keys_from_reconciliation() {
        let result = StreamResult::new();
        assert!(result.outgoing_usage().is_none());
        let mut r = StreamResult::new();
        r.merge_v5_usage(&json!({"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}));
        let u = r.outgoing_usage().unwrap();
        assert_eq!(u["prompt_tokens"], 10);
        assert!(u.get("credit").is_none());
        assert!(u.get("magpie_cache_unknown").is_none());
    }
    #[test]
    fn native_billing_anthropic_usage_splits_cache_and_exposes_settled_credits() {
        let bill = gateway::SettledUsage {
            credits: Some(0.0736),
            credits_float: Some(0.07),
            credits_by_source: [("trae".to_string(), json!(0.0736))].into_iter().collect(),
            cache_read: Some(11840),
            cache_write: Some(0),
            input_tokens: Some(12193),
            output_tokens: Some(24),
            source: "dba26504da4afc2113efe769".into(),
        };
        let mut result = StreamResult::new();
        result.merge_v5_usage(&json!({"prompt_tokens":12193,"completion_tokens":24,"reasoning_tokens":12,"magpie_cache_unknown":true}));
        result.apply_native_settlement(&bill);
        result.merge_v5_usage(&json!({"prompt_tokens":12193,"completion_tokens":24,"reasoning_tokens":12,"cache_read_input_tokens":11840,"magpie_cache_unknown":true}));
        let usage = result.anthropic_delta_usage();
        assert_eq!(usage["input_tokens"], 353);
        assert_eq!(usage["cache_read_input_tokens"], 11840);
        assert_eq!(usage["cache_creation_input_tokens"], 0);
        assert_eq!(usage["output_tokens"], 24);
        assert!(
            usage.get("credit").is_none(),
            "pure Anthropic loader usage should stay unchanged"
        );
        let model_usage = result.outgoing_anthropic_usage();
        assert_eq!(model_usage["credit"], 0.0736);
        assert_eq!(model_usage["credits_float"], 0.07);
        assert_eq!(model_usage["credits_by_source"]["trae"], 0.0736);
        assert_eq!(model_usage["input_tokens"], 353);
        assert_eq!(model_usage["cache_read_input_tokens"], 11840);
        // History must reflect settled values if recorded before bills settle.
        let record = result.cache_counts();
        assert_eq!(record, (Some(11840), Some(0)));
        let out = result.outgoing_usage().unwrap();
        assert_eq!(out["credit"], 0.0736);
        assert_eq!(out["credit_source"], "trae_native_billing");
        assert!(out.get("magpie_cache_unknown").is_none());
    }

    #[test]
    fn native_counters_keep_both_sources_and_do_not_mix_bases() {
        for (raw, billed, expected) in [
            (Some(60), Some(0), Some(0)), (Some(0), Some(70), Some(70)),
            (Some(0), Some(0), Some(0)), (None, None, None),
            (Some(60), None, Some(60)), (None, Some(12), Some(12)),
            (Some(0), None, None), (Some(32), Some(12), Some(12)),
        ] {
            let mut result = StreamResult::new();
            result.merge_v5_usage(&json!({"prompt_tokens":100, "completion_tokens":4,
                "cache_read_input_tokens":raw, "cache_creation_input_tokens":7}));
            result.apply_native_settlement(&gateway::SettledUsage {
                input_tokens:Some(100), output_tokens:Some(5), cache_read:billed, cache_write:Some(0),
                source:"never-expose".into(), ..Default::default()
            });
            // A later stream update cannot override a measured zero.
            result.merge_v5_usage(&json!({"prompt_tokens":100, "completion_tokens":4,
                "cache_read_input_tokens":raw, "cache_creation_input_tokens":7}));
            let oa = result.outgoing_usage().unwrap();
            let an = result.outgoing_anthropic_usage();
            assert_eq!(result.cache_counts(), (expected, Some(0)));
            assert_eq!(oa["prompt_tokens_details"]["cached_tokens"].as_u64(), expected);
            assert_eq!(an["cache_read_input_tokens"].as_u64(), expected);
            assert_eq!(an["input_tokens"], 100 - expected.unwrap_or(0));
            assert_eq!(an["output_tokens"], 5);
            assert_eq!(oa["total_tokens"], 105);
            assert_eq!(oa["trae_usage_sources"], an["trae_usage_sources"]);
            assert_eq!(oa["trae_usage_sources"]["stream"]["read"], json!(raw));
            assert_eq!(oa["trae_usage_sources"]["billing"]["read"], json!(billed));
            assert!(!oa.to_string().contains("never-expose"));
        }
        let mut result = StreamResult::new();
        result.apply_native_settlement(&gateway::SettledUsage {
            input_tokens:Some(12), output_tokens:Some(3), cache_read:Some(9), cache_write:Some(4),
            ..Default::default()
        });
        assert_eq!(result.cache_counts(), (None, None));
        assert_eq!(result.outgoing_anthropic_usage()["input_tokens"], 12);
        assert_eq!(result.outgoing_usage().unwrap()["trae_usage_sources"]["billing"]["read"], 9);
        result.merge_v5_usage(&json!({"prompt_tokens":100, "cache_read_input_tokens":8}));
        result.apply_native_settlement(&gateway::SettledUsage {
            input_tokens:Some(12), output_tokens:Some(3), ..Default::default()
        });
        assert_eq!(result.cache_counts(), (None, None));
    }

    #[test]
    fn native_counters_bill_without_stream_and_write_only() {
        let mut result = StreamResult::new();
        result.apply_native_settlement(&gateway::SettledUsage {
            input_tokens:Some(12), output_tokens:Some(3), cache_write:Some(4),
            ..Default::default()
        });
        assert_eq!(result.cache_counts(), (None, Some(4)));
        let oa = result.outgoing_usage().unwrap();
        assert_eq!(oa["prompt_tokens"], 12);
        assert_eq!(oa["total_tokens"], 15);
        assert_eq!(result.outgoing_anthropic_usage()["input_tokens"], 8);
        assert!(oa.get("magpie_cache_unknown").is_none());
        assert!(oa.get("prompt_tokens_details").is_none());
    }

    #[test]
    fn billing_alternate_casing_and_write_only_are_not_lost() {
        let bill = gateway::parse_billing_payload(r#"{"data":{"userUsageGroupBySession":{
            "sessionId":"test","usageGroupDetails":[{"creditsBySource":{"trae":"0.0036"}}],
            "extraInfo":{"inputToken":"120","cacheReadToken":"0","cacheWriteToken":"5"}}}}"#)
            .unwrap().unwrap();
        assert_eq!(bill.credits, Some(0.0036));
        assert_eq!(bill.cache_write, Some(5));
        assert_eq!(bill.cache_read, Some(0));
        assert_eq!(bill.input_tokens, Some(120));
        let write = gateway::parse_billing_payload(r#"{"session_id":"turn","extra_info":{"cache_write_token":8}}"#)
            .unwrap().unwrap();
        assert_eq!(write.cache_write, Some(8));
        assert!(gateway::parse_billing_payload(r#"{"code":4011,"data":{"code":0,"session_id":"turn","credits_float":1}}"#).is_err());
    }

    #[test]
    fn cache_fingerprint_distinguishes_tool_result_history_and_equal_length_descriptions() {
        let template = |text: &str, id: &str| json!({"history_id_list":[id],
            "input":{"tool_results":{"results":[{"content":text}]}}});
        let fingerprint = |value: Value, desc: &str| {
            let tools = [json!({"type":"function","function":{"name":"Example","description":desc,"parameters":{}}})];
            cache_fingerprint(&value, &agent_v5::declared_tools(&tools, None))
        };
        let a = fingerprint(template("sensitive-a","reference-one"),"aaa");
        assert_ne!(a, fingerprint(template("sensitive-b","reference-one"),"aaa"));
        assert_ne!(a, fingerprint(template("sensitive-a","reference-two"),"aaa"));
        assert_ne!(a, fingerprint(template("sensitive-a","reference-one"),"bbb"));
        assert!(a.contains("input=tool_results") && a.contains("refs=1"));
        assert!(!a.contains("sensitive") && !a.contains("reference-one") && !a.contains("Example"));
    }

    #[test]
    fn cache_fingerprint_is_stable_for_the_same_prompt_and_changes_with_prefix() {
        let tools = [json!({"type":"function","function":{"name":"Read","parameters":{}}})];
        let declared = agent_v5::declared_tools(&tools, None);
        let template = |text: &str| {
            json!({"input":{"user_message":{"messages":[{"type":"text","text_content":text}]}}})
        };
        let first = cache_fingerprint(&template("System: rules\n\nUser: hello"), &declared);
        let same = cache_fingerprint(&template("System: rules\n\nUser: hello"), &declared);
        assert_eq!(first, same, "identical prompt must fingerprint identically");
        assert!(first.contains(&format!("prompt_bytes={}", "System: rules\n\nUser: hello".len())));
        let grown = cache_fingerprint(
            &template("System: rules\n\nUser: hello\n\nAssistant: hi\n\nUser: next"),
            &declared,
        );
        assert_ne!(first, grown, "a longer history changes the prompt digest");
        assert!(first.contains("prompt_prefix4k_sha256="));
        assert!(first.contains("tools_count=1"));
        // The tool catalog is part of the cache key: same prompt, different
        // tools must be distinguishable in the log.
        let more_tools = agent_v5::declared_tools(
            &[
                json!({"type":"function","function":{"name":"Read","parameters":{}}}),
                json!({"type":"function","function":{"name":"Bash","parameters":{}}}),
            ],
            None,
        );
        let with_more = cache_fingerprint(&template("System: rules\n\nUser: hello"), &more_tools);
        let tools_a = first.split("tools_sha256=").nth(1).unwrap().split(' ').next().unwrap();
        let tools_b = with_more.split("tools_sha256=").nth(1).unwrap().split(' ').next().unwrap();
        assert_ne!(tools_a, tools_b);
    }
}

#[cfg(test)]
mod native_image_e2e_tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    #[derive(Default)]
    struct Traffic {
        upload_asks: Mutex<Vec<String>>,
        v5_parts: Mutex<Vec<Value>>,
        raw_chat_hits: Mutex<usize>,
        next_v5: Mutex<Option<Body>>,
        next_bill: Mutex<Option<Value>>,
    }

    /// One fake Trae CN host: catalog, multimodal upload, sealed v5 generate
    /// and the legacy raw chat (which must not be reached for inline images).
    async fn spawn_upstream() -> (String, Arc<Traffic>) {
        use axum::extract::State;
        use axum::http::HeaderMap;
        use axum::routing::post;
        use axum::Router;

        async fn generate(
            State(traffic): State<Arc<Traffic>>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            let root = crate::relay::agent_native::reveal_root_key().unwrap();
            let sealed = crate::relay::agent_native::SealedRequest {
                body: String::from_utf8(body.to_vec()).unwrap(),
                pin: headers.get("x-request-pin").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(),
                at: headers.get("x-requested-at").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(),
                at_ms: String::new(),
            };
            let plain = crate::relay::agent_native::unseal_with(&sealed, &root).unwrap();
            let parsed: Value = serde_json::from_str(&plain).unwrap();
            traffic
                .v5_parts
                .lock()
                .unwrap()
                .push(parsed["input"]["user_message"]["messages"].clone());
            if let Some(body) = traffic.next_v5.lock().unwrap().take() {
                return Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(body)
                    .unwrap();
            }
            axum::http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from(concat!(
                    "event: output_text_delta\ndata: {\"delta\":\"图片里是一张白色截图\"}\n\n",
                    "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"stop\"}\n\n"
                )))
                .unwrap()
        }
        async fn raw(State(traffic): State<Arc<Traffic>>) -> &'static str {
            *traffic.raw_chat_hits.lock().unwrap() += 1;
            "event: output\ndata: {\"response\":\"raw\"}\n\nevent: done\ndata: {\"finish_reason\":\"stop\"}\n\n"
        }
        async fn bill(
            State(traffic): State<Arc<Traffic>>,
            axum::Json(request): axum::Json<Value>,
        ) -> Response {
            let Some(info) = traffic.next_bill.lock().unwrap().take() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            axum::Json(json!({
                "session_id": request["session_id"], "extra_info": info,
                "credits_by_source":{"trae":"0.0036"}, "credits_float":0
            })).into_response()
        }
        async fn catalog() -> axum::Json<Value> {
            axum::Json(json!({"config_info_list": [{
                "config_name": "deepseek-v4.1-flash-1214",
                "config_source": 1,
                "display_config": {"display_name": "DeepSeek-V4.1-Flash-1214"},
                "model_detail_list": [{"model_name": "deepseek-v4.1-flash-1214__max"}]
            }]}))
        }
        async fn upload_ticket() -> axum::Json<Value> {
            // Filled in by the closure below, which knows the local address.
            axum::Json(json!({}))
        }
        let _ = upload_ticket;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let traffic = Arc::new(Traffic::default());
        let ticket_base = base.clone();
        let traffic_state = traffic.clone();
        let app = Router::new()
            .route(gateway::CATALOG_PATH, post(catalog))
            .route(gateway::CHAT_PATH, post(raw))
            .route(crate::relay::agent_v5::V5_PATH, post(generate))
            .route(crate::relay::agent_native::NATIVE_USAGE_PATH, post(bill))
            .route(
                "/api/ide/v1/get_resource_upload_url",
                post(move |State(traffic): State<Arc<Traffic>>, axum::Json(body): axum::Json<Value>| {
                    let base = ticket_base.clone();
                    async move {
                        traffic.upload_asks.lock().unwrap().push(body.to_string());
                        axum::Json(json!({
                            "session_key": "sk-live-test",
                            "upload_hosts": [base],
                            "store_infos": [{"auth": "store-key", "store_uri": "bucket/uuid.png"}]
                        }))
                    }
                }),
            )
            .route(
                "/api/ide/v1/commit_resource_upload_result",
                post(|| async { axum::Json(json!({"code": 0, "data": {"override_resource_id": "img-uploaded-42"}})) }),
            )
            .route("/bucket/uuid.png", axum::routing::put(|| async { "OK" }))
            .with_state(traffic_state);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, traffic)
    }

    fn gateway_with_native(base: &str) -> Arc<Gateway> {
        Arc::new(Gateway::new(GatewayConfig {
            base_url: base.to_string(),
            ide_version: "test".into(),
            ide_version_code: "test".into(),
            solo_version: "test".into(),
            device_brand: "test".into(),
            device_id: "123456789012345".into(),
            machine_id: "machine".into(),
            lscbd_aid: "test".into(),
            context_profile: gateway::ContextProfile::Max,
            native_task_url: Some(base.to_string()),
            native_enabled: true,
        }))
    }

    #[tokio::test]
    async fn anthropic_messages_with_inline_image_routes_native_and_uploads() {
        crate::relay::media::clear_upload_cache();
        let (base, traffic) = spawn_upstream().await;
        let gateway = gateway_with_native(&base);
        let store = Arc::new(CredentialStore::test_store());
        let state = RelayState::new(
            "local-test".into(),
            Catalog::new(gateway.clone(), store.clone()),
            None,
            None,
            Activity::default(),
        );
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "local-test".parse().unwrap());
        let body = json!({
            "model": "deepseek-v4.1-flash-1214",
            "max_tokens": 64,
            "stream": false,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "这张截图里是什么？"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}}
                ]
            }]
        });
        let response = anthropic_handler(
            State(state.clone()),
            Extension(RequestStarted(Instant::now())),
            Uri::from_static("/v1/messages"),
            headers,
            body.to_string().into(),
        )
        .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(status, StatusCode::OK, "body: {text}");
        assert!(text.contains("图片里是一张白色截图"), "native answer reached the client: {text}");
        assert_eq!(*traffic.raw_chat_hits.lock().unwrap(), 0, "raw_chat must not be used for inline images");
        let asks = traffic.upload_asks.lock().unwrap().clone();
        assert_eq!(asks.len(), 1, "one upload ticket request");
        let ticket: Value = serde_json::from_str(&asks[0]).unwrap();
        assert_eq!(ticket["biz_type"], "image");
        assert!(ticket["targets"][0].as_str().unwrap().ends_with(".png"));
        let parts = traffic.v5_parts.lock().unwrap().clone();
        assert_eq!(parts.len(), 1);
        let arr = parts[0].as_array().unwrap();
        assert_eq!(arr.len(), 2, "text + image part");
        assert_eq!(arr[1]["type"], "image");
        assert_eq!(arr[1]["image_id"], "img-uploaded-42");
        assert!(arr[0]["text_content"].as_str().unwrap().contains("[Image #1]"));
        crate::relay::media::clear_upload_cache();
    }

    mod native_tool_http_tests {
        use super::*;

        const PREFIX: &str = concat!(
            "event: reasoning_delta\ndata: {\"delta\":\"checking\"}\n\n",
            "event: output_text_delta\ndata: {\"delta\":\"preview\"}\n\n"
        );
        const CALL: &str = concat!(
            "event: tool_call_delta\ndata: ",
            r#"{"tool_call_id":"fake-a","index":0,"tool_name":"DeferExecuteTool","execution_target":"client","#,
            r#""arguments_delta":"{\"toolName\":\"lookup\",\"params\":"}"#,
            "\n\nevent: tool_call_delta\ndata: ",
            r#"{"tool_call_id":"fake-a","index":0,"arguments_delta":"{\"code\":\"京42\"}}"}"#,
            "\n\nevent: tool_call_done\ndata: ",
            r#"{"tool_call_id":"fake-a","index":0,"status":"completed"}"#,
            "\n\n"
        );
        const BROKEN: &str = concat!(
            "event: tool_call_delta\ndata: ",
            r#"{"tool_call_id":"fake-b","index":1,"tool_name":"lookup","execution_target":"client","#,
            r#""arguments_delta":"{\"code\":"}"#,
            "\n\n"
        );
        const END: &str = concat!(
            "event: request_completion\ndata: ",
            r#"{"finish_reason":"tool_calls","status":"completed"}"#,
            "\n\n"
        );

        async fn request(
            client: &reqwest::Client,
            url: &str,
            traffic: &Traffic,
            body: &Value,
            tail: &str,
        ) -> (StatusCode, String) {
            let before = traffic.v5_parts.lock().unwrap().len();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            *traffic.next_v5.lock().unwrap() = Some(sse_response(rx).into_body());
            tx.send(Ok(PREFIX.as_bytes().to_vec())).unwrap();
            let stream = body["stream"] == true;
            if !stream {
                tx.send(Ok(tail.as_bytes().to_vec())).unwrap();
            }
            let tx = stream.then_some(tx);
            let mut response = client
                .post(url)
                .header("x-api-key", "local-test")
                .json(body)
                .send()
                .await
                .unwrap();
            let status = response.status();
            let mut bytes = Vec::new();
            if let Some(tx) = tx {
                assert_eq!(status, StatusCode::OK);
                // The native tool batch is still outstanding. Prove the client
                // already received text (and thinking, when enabled).
                while !String::from_utf8_lossy(&bytes).contains("preview") {
                    bytes.extend_from_slice(&response.chunk().await.unwrap().expect("early text"));
                }
                if url.ends_with("/completions") || forward_thinking() {
                    assert!(String::from_utf8_lossy(&bytes).contains("checking"));
                }
                tx.send(Ok(tail.as_bytes().to_vec())).unwrap();
            }
            bytes.extend_from_slice(&response.bytes().await.unwrap());
            assert_eq!(traffic.v5_parts.lock().unwrap().len(), before + 1, "unexpected retry");
            assert_eq!(*traffic.raw_chat_hits.lock().unwrap(), 0);
            (status, String::from_utf8(bytes).unwrap())
        }

        fn frames(text: &str, stream: bool) -> Vec<Value> {
            if !stream {
                return vec![serde_json::from_str(text).unwrap()];
            }
            text.lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter(|line| *line != "[DONE]")
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        fn verify_call(text: &str, anthropic: bool, stream: bool) {
            let events = frames(text, stream);
            assert!(events.iter().all(|e| e.get("error").is_none()));
            let last = events.last().unwrap();
            let args = json!({"code":"京42"});
            if anthropic {
                if stream {
                    assert_eq!(last["type"], "message_stop");
                    assert_eq!(events[events.len() - 2]["delta"]["stop_reason"], "tool_use");
                    let calls: Vec<_> = events.iter()
                        .filter(|e| e["content_block"]["type"] == "tool_use").collect();
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0]["content_block"]["id"], "fake-a");
                    assert_eq!(calls[0]["content_block"]["name"], "lookup");
                    let parts: String = events.iter()
                        .filter(|e| e["index"] == calls[0]["index"])
                        .filter_map(|e| e["delta"]["partial_json"].as_str()).collect();
                    assert_eq!(serde_json::from_str::<Value>(&parts).unwrap(), args);
                    assert_eq!(events.iter().filter(|e| e["type"] == "content_block_stop"
                        && e["index"] == calls[0]["index"]).count(), 1);
                } else {
                    assert_eq!(last["stop_reason"], "tool_use");
                    assert_eq!(last["content"], json!([
                        {"type":"text","text":"preview"},
                        {"type":"tool_use","id":"fake-a","name":"lookup","input":args}
                    ]));
                }
            } else {
                assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
                assert_eq!(text.matches("data: [DONE]").count(), usize::from(stream));
                let field = if stream { "delta" } else { "message" };
                let calls: Vec<_> = events.iter().filter_map(|e|
                    e["choices"][0][field]["tool_calls"].as_array()).flatten().collect();
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0]["id"], "fake-a");
                assert_eq!(calls[0]["function"]["name"], "lookup");
                let raw = calls[0]["function"]["arguments"].as_str().unwrap();
                assert_eq!(serde_json::from_str::<Value>(raw).unwrap(), args);
            }
        }

        #[tokio::test]
        async fn native_counters_match_both_protocols_and_trace_over_http() {
            let (base, traffic) = spawn_upstream().await;
            let activity = Activity::default();
            let history = activity.history.clone();
            let state = RelayState::new(
                "local-test".into(),
                Catalog::new(gateway_with_native(&base), Arc::new(CredentialStore::test_store())),
                None, None, activity,
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
            let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(8)).build().unwrap();
            for anthropic in [false, true] {
                let path = if anthropic { "messages" } else { "chat/completions" };
                let url = format!("http://{addr}/v1/{path}");
                for stream in [false, true] {
                    let body = json!({"model":"deepseek-v4.1-flash-1214", "stream":stream, "max_tokens":64,
                        "messages":[{"role":"user","content":"sample"}]});
                    for (sse_read, bill_read) in [(60,0), (0,70)] {
                        *traffic.next_bill.lock().unwrap() = Some(json!({
                            "input_token":100, "output_token":5,
                            "cache_read_token":bill_read, "cache_write_token":3
                        }));
                        let sample = json!({"prompt_tokens":100, "completion_tokens":4,
                            "cache_read_input_tokens":sse_read, "cache_creation_input_tokens":7});
                        let wire = format!("event: token_usage\ndata: {sample}\n\nevent: request_completion\ndata: {{\"status\":\"completed\",\"finish_reason\":\"stop\"}}\n\n");
                        let (status, text) = request(&client, &url, &traffic, &body, &wire).await;
                        assert_eq!(status, StatusCode::OK);
                        let events = frames(&text, stream);
                        let usage = events.iter().rev().find_map(|e| e.get("usage")).unwrap();
                        let sources = &usage["trae_usage_sources"];
                        assert_eq!(sources["stream"]["read"], sse_read);
                        assert_eq!(sources["billing"]["read"], bill_read);
                        assert_eq!(usage["credit"], 0.0036);
                        if anthropic {
                            assert_eq!(usage["input_tokens"], 100 - bill_read - 3);
                            assert_eq!(usage["cache_read_input_tokens"], bill_read);
                            assert_eq!(usage["output_tokens"], 5);
                        } else {
                            assert_eq!(usage["prompt_tokens"], 100);
                            assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], bill_read);
                            assert_eq!(usage["completion_tokens"], 5);
                        }
                        let trace = history.detail("trae", history.list("trae")[0].id).unwrap();
                        assert_eq!((trace.input, trace.cache_read, trace.cache_write), (Some(100), Some(bill_read), Some(3)));
                        assert_eq!(trace.credit, Some(0.0036));
                        assert!(!trace.cache_unknown);
                    }
                }
            }
            server.abort();
        }

        #[tokio::test]
        async fn valid_bad_sibling_and_eof_on_both_apis() {
            let (base, traffic) = spawn_upstream().await;
            let state = RelayState::new(
                "local-test".into(),
                Catalog::new(gateway_with_native(&base), Arc::new(CredentialStore::test_store())),
                None, None, Activity::default(),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
            let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(8)).build().unwrap();
            let schema = json!({"type":"object","properties":{"code":{"type":"string"}},"required":["code"]});
            for anthropic in [false, true] {
                let path = if anthropic { "messages" } else { "chat/completions" };
                let url = format!("http://{addr}/v1/{path}");
                let tool = if anthropic {
                    json!({"name":"lookup","input_schema":schema})
                } else {
                    json!({"type":"function","function":{"name":"lookup","parameters":schema}})
                };
                for stream in [false, true] {
                    let mut body = json!({
                        "model":"deepseek-v4.1-flash-1214", "stream":stream, "max_tokens":64,
                        "tools":[tool], "messages":[{"role":"user","content":"lookup"}]
                    });
                    for tail in [format!("{CALL}{BROKEN}{END}"), CALL.to_owned()] {
                        let (status, text) = request(&client, &url, &traffic, &body, &tail).await;
                        assert_eq!(status, if stream { StatusCode::OK } else { StatusCode::BAD_GATEWAY });
                        let events = frames(&text, stream);
                        assert!(events.last().unwrap()["error"]["message"].is_string(), "{text}");
                        assert_eq!(events.iter().filter(|e| e["error"].is_object()).count(), 1);
                        if stream && anthropic {
                            assert!(text.contains("event: error"));
                        }
                        for forbidden in [
                            "fake-a", "fake-b", "input_json_delta", "tool_use",
                            "\"tool_calls\":", "message_delta", "message_stop", "data: [DONE]",
                        ] {
                            assert!(!text.contains(forbidden), "unsafe or false success: {text}");
                        }
                        assert!(events.iter().all(|v| v["choices"][0]["finish_reason"].is_null()));
                    }
                    let (status, text) = request(&client, &url, &traffic, &body, &format!("{CALL}{END}")).await;
                    assert_eq!(status, StatusCode::OK);
                    verify_call(&text, anthropic, stream);

                    // No local tool is executed. Feed its synthetic result back
                    // through the same endpoint and inspect the mock's input.
                    let messages = body["messages"].as_array_mut().unwrap();
                    if anthropic {
                        messages.extend([
                            json!({"role":"assistant","content":[{"type":"text","text":"preview"},
                                {"type":"tool_use","id":"fake-a","name":"lookup","input":{"code":"京42"}}]}),
                            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"fake-a","content":"mock-receipt"}]}),
                        ]);
                    } else {
                        messages.extend([
                            json!({"role":"assistant","content":"preview","tool_calls":[{"id":"fake-a","type":"function",
                                "function":{"name":"lookup","arguments":"{\"code\":\"京42\"}"}}]}),
                            json!({"role":"tool","tool_call_id":"fake-a","content":"mock-receipt"}),
                        ]);
                    }
                    let response = concat!(
                        "event: output_text_delta\ndata: {\"delta\":\"mock-receipt\"}\n\n",
                        "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"stop\"}\n\n"
                    );
                    let (status, text) = request(&client, &url, &traffic, &body, response).await;
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(text.matches("mock-receipt").count(), 1);
                    let sent = traffic.v5_parts.lock().unwrap().last().unwrap().to_string();
                    assert_eq!(sent.matches("mock-receipt").count(), 1);
                }
            }
            server.abort();
        }
    }
}
