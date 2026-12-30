//! Trae CN IDE gateway client: model catalog plus the raw chat SSE stream.

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use flate2::{write::GzEncoder, Compression};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::agent_native;
use super::agent_v5;
use super::auth;
use super::effort::Effort;
use super::media;
use super::ApiError;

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

pub(super) const CERTIFICATE_ERROR: &str =
    "Trae 网关 TLS 证书校验失败，请检查系统时间及代理的 HTTPS 解密设置。";

fn certificate_error(error: &dyn std::error::Error) -> bool {
    // reqwest hides the TLS cause behind a generic request error. Only
    // classify the source chain, never expose a URL or certificate details.
    let mut cause = error.source();
    while let Some(err) = cause {
        if err.to_string().contains("invalid peer certificate") {
            return true;
        }
        cause = err.source();
    }
    false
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
    /// Native SOLO task channel. Defaults to the billing host from the
    /// installed client's product config. `TRAE_NATIVE_GATEWAY` overrides it;
    /// `TRAE_NATIVE_CHANNEL=raw` keeps the old Raw Chat transport.
    pub native_task_url: Option<String>,
    pub native_enabled: bool,
}

/// Device identity attached to one commercial-host request. Built from a
/// virtual device record so check-in calls present that device's id and
/// headers instead of the host machine's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommercialDevice {
    pub device_id: String,
    pub brand: String,
    pub device_type: String,
    pub os_version: String,
    pub app_version: String,
}

/// Device identity presented on Trae model requests (native v5 generate and
/// its tool continuations, image upload, raw chat, catalog) for one account.
/// It is the pool device bound to that account (virtual device or the host's
/// own registered device), so every request the account makes carries the
/// same `x-device-id` / `x-machine-id` / `x-device-*` / `x-os-version` as its
/// login and check-in — the account stays inside one consistent device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// `x-device-id` (16 digits for pool devices; the host's real id for 本机设备).
    pub device_id: String,
    /// `x-machine-id` (64 hex for an OAuth-bound virtual device; host value otherwise).
    pub machine_id: String,
    /// `x-device-brand` (device model string, e.g. `83DG`).
    pub brand: String,
    /// `x-device-cpu`.
    pub cpu: String,
    /// `x-device-type` / `x-lscbd-platform` (`windows` or `macos`).
    pub device_type: String,
    /// `x-os-version`.
    pub os_version: String,
}

impl DeviceIdentity {
    /// The host machine's own identity, taken from the gateway config. Used
    /// when no device is bound to the account (legacy behaviour).
    pub fn from_config(config: &GatewayConfig) -> Self {
        Self {
            device_id: config.device_id.clone(),
            machine_id: config.machine_id.clone(),
            brand: config.device_brand.clone(),
            cpu: "AMD".into(),
            device_type: "windows".into(),
            os_version: "Windows 11 Pro".into(),
        }
    }

    /// CPU string that fits the device type.
    pub fn cpu_for(device_type: &str) -> String {
        if device_type.eq_ignore_ascii_case("macos") {
            "Apple M2".into()
        } else {
            "Intel".into()
        }
    }
}

/// Resolves the device identity bound to a Trae account (`uid`). Implemented
/// by the desktop shell over the virtual-device pool and the credential store;
/// the headless relay (tests) runs without one and falls back to the host
/// identity from the gateway config.
pub trait DeviceResolver: Send + Sync {
    fn identity_for<'a>(
        &'a self,
        uid: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<DeviceIdentity>> + Send + 'a>>;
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
            native_task_url: std::env::var("TRAE_NATIVE_GATEWAY")
                .ok()
                .map(|v| v.trim().trim_end_matches('/').to_string())
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    #[cfg(test)]
                    {
                        let test_probe = std::env::var("TRAE_GATEWAY_TEST_NATIVE").ok();
                        if test_probe.is_some() {
                            None
                        } else {
                            Some(agent_native::DEFAULT_NATIVE_GATEWAY.into())
                        }
                    }
                    #[cfg(not(test))]
                    {
                        Some(agent_native::DEFAULT_NATIVE_GATEWAY.into())
                    }
                }),
            native_enabled: !matches!(
                std::env::var("TRAE_NATIVE_CHANNEL")
                    .ok()
                    .as_deref()
                    .map(str::trim),
                Some("raw") | Some("0") | Some("off") | Some("false")
            ),
        }
    }

    fn headers(
        &self,
        token: &str,
        user_id: &str,
        function: &str,
        accept: &str,
    ) -> Vec<(String, String)> {
        let mut h = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), accept.to_string()),
            (
                "Authorization".to_string(),
                format!("Cloud-IDE-JWT {token}"),
            ),
            ("X-Cloudide-Token".to_string(), token.to_string()),
            ("x-ide-token".to_string(), token.to_string()),
            ("x-uid".to_string(), user_id.to_string()),
            ("x-app-id".to_string(), APP_ID.to_string()),
            ("x-device-id".to_string(), self.device_id.clone()),
            ("x-machine-id".to_string(), self.machine_id.clone()),
            ("x-request-id".to_string(), uuid::Uuid::new_v4().to_string()),
            ("x-ide-version".to_string(), self.ide_version.clone()),
            (
                "x-ide-version-code".to_string(),
                self.ide_version_code.clone(),
            ),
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
            (
                "x-app-version-code".to_string(),
                self.ide_version_code.clone(),
            ),
            ("x-version-code".to_string(), self.ide_version_code.clone()),
            ("package-type".to_string(), "stable_cn".into()),
            ("x-lscbd-aid".to_string(), self.lscbd_aid.clone()),
            ("x-lscbd-platform".to_string(), "windows".into()),
            ("x-ss-dp".to_string(), self.lscbd_aid.clone()),
            ("x-plugin-channel".to_string(), "icube-ai".into()),
            ("app-version".to_string(), self.solo_version.clone()),
            ("request-traffic-type".to_string(), "prod".into()),
            (
                "User-Agent".to_string(),
                format!("Trae/{}", self.solo_version),
            ),
            ("X-Ide-Function".to_string(), function.to_string()),
            ("X-App-Function".to_string(), function.to_string()),
        ];
        h.shrink_to_fit();
        h
    }
}

pub struct Gateway {
    pub(super) history: Arc<super::v5_history::History>,
    #[cfg(debug_assertions)]
    pub history_probe: Option<NativeProbe>,
    pub config: GatewayConfig,
    http: reqwest::Client,
    /// Per-account device identity (virtual-device pool binding). `None` for
    /// a headless relay: requests then use the host identity from `config`.
    device_resolver: std::sync::RwLock<Option<std::sync::Arc<dyn DeviceResolver>>>,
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
            Ok::<_, std::io::Error>(if compressed.len() < json_bytes {
                compressed
            } else {
                json
            })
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

#[derive(Clone, Debug)]
pub struct NativeRequest {
    pub requested_model: String,
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub choice: Option<Value>,
    pub effort: Effort,
    pub session_seed: String,
}

/// Stable textual labels from Trae's membership enum. Used only when the
/// numeric field is absent; a numeric `user_pay_identity` always takes priority.
fn identity_code_from_label(label: &str) -> Option<u16> {
    match label.trim().to_ascii_lowercase().as_str() {
        "free" => Some(TRAE_IDENTITY_FREE),
        "pro" => Some(TRAE_IDENTITY_PRO),
        "pro+" | "proplus" => Some(TRAE_IDENTITY_PRO_PLUS),
        "ultra" => Some(TRAE_IDENTITY_ULTRA),
        "pro trial" | "trial" => Some(TRAE_IDENTITY_TRIAL),
        "lite" => Some(TRAE_IDENTITY_LITE),
        "express" => Some(TRAE_IDENTITY_EXPRESS),
        _ => None,
    }
}

/// Installed Trae CN membership enum (`Fo` in workbench): these are the
/// values of the official `user_pay_identity` field, not guessed booleans.
pub const TRAE_IDENTITY_FREE: u16 = 0;
pub const TRAE_IDENTITY_PRO: u16 = 1;
pub const TRAE_IDENTITY_PRO_PLUS: u16 = 2;
pub const TRAE_IDENTITY_ULTRA: u16 = 3;
pub const TRAE_IDENTITY_TRIAL: u16 = 4;
pub const TRAE_IDENTITY_LITE: u16 = 5;
pub const TRAE_IDENTITY_EXPRESS: u16 = 100;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MembershipInfo {
    /// "active", "free", "expired" or "unknown".
    pub status: String,
    /// Raw official product label, for example "免费", "Pro".
    pub plan: String,
    pub is_paid: bool,
    pub identity: Option<u16>,
    pub source: String,
    /// Normalized paid tier for WorkBuddy paywall checks; not shown to clients.
    #[serde(skip)]
    pub tier_rank: Option<u8>,
}

impl MembershipInfo {
    pub fn unknown() -> Self {
        Self {
            status: "unknown".into(),
            plan: String::new(),
            is_paid: false,
            identity: None,
            source: "catalog_only".into(),
            tier_rank: None,
        }
    }
    pub fn trae_free() -> Self {
        Self {
            status: "free".into(),
            plan: "免费".into(),
            is_paid: false,
            identity: Some(TRAE_IDENTITY_FREE),
            source: "trae_pay_status".into(),
            tier_rank: None,
        }
    }
    pub fn trae_identity(identity: u16, plan: Option<String>) -> Self {
        let names = [
            (0u16, "免费"),
            (1, "Pro"),
            (2, "Pro+"),
            (3, "Ultra"),
            (4, "Pro 试用"),
            (5, "Lite"),
            (100, "Express"),
        ];
        let plan = plan
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                names
                    .iter()
                    .find(|(id, _)| *id == identity)
                    .map(|(_, s)| (*s).into())
            })
            .unwrap_or_else(|| format!("identity {identity}"));
        Self {
            status: if identity == TRAE_IDENTITY_FREE {
                "free".into()
            } else {
                "active".into()
            },
            plan,
            is_paid: identity != TRAE_IDENTITY_FREE,
            identity: Some(identity),
            source: "trae_pay_status".into(),
            tier_rank: None,
        }
    }
    pub fn wb(plan: Option<String>, is_paid: bool, status: &str) -> Self {
        Self {
            status: status.into(),
            plan: plan.unwrap_or_else(|| {
                if is_paid {
                    "WorkBuddy 会员"
                } else {
                    "免费"
                }
                .into()
            }),
            is_paid,
            identity: None,
            source: "workbuddy_resource_summary".into(),
            tier_rank: Some(if is_paid { 2 } else { 1 }),
        }
    }
    /// Attach the normalized WorkBuddy rank derived from the official package
    /// code: free/youth=1, Pro/standard=2, Advanced=3, Flagship=4.
    pub fn with_wb_tier(mut self, rank: u8) -> Self {
        self.tier_rank = Some(rank);
        self
    }
}

/// One settled native-turn booking, read from the account's own Trae CN
/// commercial record keyed by the turn's `user_message_id`.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelAccess {
    pub locked: bool,
    pub require_membership: bool,
    pub reason: Option<String>,
}

/// Compare a Trae catalog model's allowed pay identities with the account's
/// validated membership. Official rule: absent/empty list means unrestricted;
/// otherwise the account identity must appear in the list. If identity is
/// unknown, do not guess a paid requirement is active.
pub fn model_membership(allowed_identities: &[u16], account: &MembershipInfo) -> ModelAccess {
    let Some(identity) = account.identity else {
        return ModelAccess {
            locked: false,
            require_membership: false,
            reason: None,
        };
    };
    let require_membership = !allowed_identities.is_empty()
        && !allowed_identities
            .iter()
            .any(|id| *id == TRAE_IDENTITY_FREE);
    let allowed = allowed_identities.is_empty() || allowed_identities.contains(&identity);
    if require_membership && !allowed {
        ModelAccess {
            locked: true,
            require_membership: true,
            reason: Some(format!("需要 Trae 会员（当前：{}）", account.plan)),
        }
    } else {
        ModelAccess {
            locked: false,
            require_membership,
            reason: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettledUsage {
    /// `credits_by_source` precise total when present; else `credits_float`.
    pub credits: Option<f64>,
    pub credits_float: Option<f64>,
    pub credits_by_source: Map<String, Value>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub source: String,
}

/// Result of one commercial usage lookup for a native turn.
#[derive(Clone, Debug)]
pub enum BillingOutcome {
    Settled(SettledUsage),
    /// The HTTP request succeeded but the envelope has no settlement yet.
    Pending,
    /// A refusal that will not become a usable record by retrying.
    Unavailable(String),
}

// The ignored binary test links this library without cfg(test). Keep the
// observer opt-in, in process and out of release builds and HTTP responses.
#[cfg(debug_assertions)]
pub type NativeProbe = Arc<dyn Fn(NativeSample<'_>) + Send + Sync>;

#[cfg(debug_assertions)]
pub enum NativeSample<'a> {
    Attempt {
        account: &'a str,
        conversation: &'a str,
        model: &'a agent_v5::V5Model,
        refs: Option<usize>,
        new_messages: usize,
        input: &'static str,
        reason: &'static str,
    },
    Round { cumulative: Option<&'a Value>, missing_history: bool },
    Bill { usage: &'a SettledUsage, polls: usize },
}

#[derive(Clone)]
pub struct NativeReceipt {
    #[cfg(debug_assertions)]
    pub(super) history_probe: Option<NativeProbe>,
    #[cfg(debug_assertions)]
    pub(super) new_messages: usize,
    pub(super) history_reason: &'static str,
    pub(super) history_key: [u8; 32],
    pub(super) recovery: Option<NativeRecovery>,
    pub sealed: agent_native::SealedRequest,
    pub template: Value,
    pub continuation: agent_v5::V5Continuation,
    pub declared: Vec<agent_v5::ToolDecl>,
    pub model: agent_v5::V5Model,
    pub token: String,
    pub uid: String,
    pub base_url: String,
    pub request_bytes: usize,
    pub sent_at: Instant,
}

#[derive(Clone)]
pub(super) struct NativeRecovery {
    pub history: Arc<super::v5_history::History>,
    pub request: NativeRequest,
    pub images: Option<std::collections::BTreeMap<String, String>>,
}

impl std::fmt::Debug for NativeReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeReceipt")
            .field("model", &self.model.config_name)
            .field("function", &self.model.function)
            .field(
                "conversation_id",
                &self.continuation.turn["conversation_id"],
            )
            .finish()
    }
}

impl Gateway {
    /// Native v5 can carry pictures: inline images are uploaded first and the
    /// user message names each by id. Only image parts that cannot be
    /// uploaded (a remote link, an unsupported kind, or a picture outside a
    /// user turn) keep the turn on Raw Chat as before.
    pub fn native_task_available(&self, messages: &[Value]) -> bool {
        self.config.native_enabled
            && self.config.native_task_url.is_some()
            && !matches!(
                media::image_situation(messages),
                media::ImageSituation::Unuploadable
            )
    }

    fn native_url(&self) -> &str {
        self.config
            .native_task_url
            .as_deref()
            .unwrap_or(agent_native::DEFAULT_NATIVE_GATEWAY)
    }

    /// Install the per-account device resolver (desktop shell: virtual-device
    /// pool + credential store). Without one, requests use the host identity.
    pub fn set_device_resolver(&self, resolver: std::sync::Arc<dyn DeviceResolver>) {
        if let Ok(mut guard) = self.device_resolver.write() {
            *guard = Some(resolver);
        }
    }

    /// Device identity to present for `uid`: the device bound to that account
    /// when a resolver is installed and knows one, otherwise the host's own
    /// identity from the gateway config.
    pub async fn device_identity(&self, uid: &str) -> DeviceIdentity {
        match self.resolved_device(uid).await {
            Some(identity) => identity,
            None => DeviceIdentity::from_config(&self.config),
        }
    }

    /// The device bound to `uid` when a resolver is installed and knows one.
    /// `None` means "no binding known": request builders then keep the legacy
    /// host-config behaviour.
    pub async fn resolved_device(&self, uid: &str) -> Option<DeviceIdentity> {
        let resolver = self
            .device_resolver
            .read()
            .ok()
            .and_then(|guard| guard.clone())?;
        resolver.identity_for(uid).await
    }

    async fn headers_for_v5(
        &self,
        sealed: &agent_native::SealedRequest,
        token: &str,
        uid: &str,
    ) -> Vec<(String, String)> {
        let device = self.device_identity(uid).await;
        agent_v5::v5_headers(token, &self.config.ide_version, &device, sealed)
    }

    /// Build the sealed native request for the selected account without
    /// transmitting it. `conversation_id` is derived from the client session
    /// lineage, so independent turns of one session stay on one native route.
    ///
    /// Inline pictures are uploaded as this account first; `image_ids` maps
    /// each picture's SHA-256 to its upload id. When any picture failed to
    /// upload, none is sent and the prompt marks its place as unseen.
    pub fn prepare_native_v5(
        &self,
        request: &NativeRequest,
        cred: &auth::Credential,
        image_ids: Option<&std::collections::BTreeMap<String, String>>,
    ) -> Result<NativeReceipt, ApiError> {
        if !self.native_task_available(&request.messages) {
            return Err(ApiError::bad_request("该请求不适用于 Trae 原生 v5 通道。"));
        }
        let (resume, history_reason) = match self.history.resume_checked(request, &cred.user_id) {
            Ok(resume) => (Some(resume), "hit"),
            Err(reason) => (None, reason),
        };
        let start = resume.as_ref().map_or(0, |r| r.start);
        let (mut template, mut sealed, model, declared) = agent_v5::build_v5_request_sticky_with_images(
            &request.requested_model,
            &request.messages[start..],
            &request.tools,
            request.choice.as_ref(),
            request.effort,
            &cred.user_id,
            &request.session_seed,
            chrono::Utc::now(),
            image_ids,
        )?;
        let mut ids = Vec::new();
        let recovery = if let Some(resume) = resume {
            ids = resume.ids;
            // A fresh turn requires run_context. context_id is scoped to a single
            // agent run (5100013 if reused with a new user_message_id).
            template["history_id_list"] = json!(ids);
            if let Some(results) = resume.results {
                template["input"] = json!({"tool_results": {"results":results,
                    "materials":{"goal":{"reason":4},"session_initial_items":null}}});
            }
            sealed = agent_native::seal_value(&template)?;
            super::log::write(&format!("trae v5 history refs={} new_messages={} prior_messages={}",
                ids.len(), request.messages.len()-start, start));
            Some(NativeRecovery {history:self.history.clone(),request:request.clone(),images:image_ids.cloned()})
        } else { None };
        let mut continuation = agent_v5::V5Continuation::from_template(&template, String::new(), ids);
        continuation.can_resume = image_ids.is_some() || !agent_native::contains_images(&request.messages);
        Ok(NativeReceipt {
            #[cfg(debug_assertions)]
            history_probe: self.history_probe.clone(),
            #[cfg(debug_assertions)]
            new_messages: request.messages.len() - start,
            history_reason,
            history_key: super::v5_history::key(request, &cred.user_id),
            recovery,
            sealed,
            template,
            continuation,
            declared,
            model,
            token: cred.token.clone(),
            uid: cred.user_id.clone(),
            base_url: self.native_url().to_string(),
            request_bytes: 0,
            sent_at: Instant::now(),
        })
    }

    /// Upload the request's inline pictures as `cred`'s account and return the
    /// `sha256 → image_id` map `prepare_native_v5` needs. A request without
    /// pictures returns `None` without touching the network. Any failure
    /// returns `Err`; the native turn then goes text-only with each picture
    /// marked unseen (or the caller may report the failure).
    ///
    /// A model the v5 catalog marks `vision: false` gets no upload at all:
    /// the turn is sent text-only and the prompt marks each picture as unseen,
    /// exactly as if the upload had failed.
    pub async fn upload_request_images(
        &self,
        messages: &[Value],
        cred: &auth::Credential,
        requested_model: &str,
        effort: Effort,
    ) -> Result<Option<std::collections::BTreeMap<String, String>>, media::MediaError> {
        if !agent_v5::resolve_model(requested_model, effort).is_some_and(|m| m.vision) {
            return Ok(None);
        }
        let images = media::collect_inline_images(messages);
        if images.is_empty() {
            return Ok(None);
        }
        let device = self.device_identity(&cred.user_id).await;
        let account = media::UploadAccount {
            token: &cred.token,
            uid: &cred.user_id,
            device: &device,
        };
        let billing = self.billing_base();
        media::upload_all(&self.http, &billing, &account, &images).await.map(Some)
    }

    /// Host that serves the multimodal resource endpoints (the account's
    /// commercial billing host; the native gateway override, when set, wins so
    /// tests and private gateways can point at a fake).
    pub fn billing_base(&self) -> String {
        match self.config.native_task_url.as_deref() {
            Some(url) => url.trim_end_matches('/').to_string(),
            None => agent_native::DEFAULT_NATIVE_GATEWAY.to_string(),
        }
    }

    /// Query the settled billing for one native turn. Installed Trae CN's
    /// AssistantBar reads `user_message_id` as `session_id`; conversation_id,
    /// agent_run_id and context_id return empty records. Keep the body private:
    /// `user_input_preview` can contain conversation text.
    pub async fn native_turn_usage(
        &self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        user_message_id: &str,
    ) -> BillingOutcome {
        use BillingOutcome::{Pending, Settled, Unavailable};
        if user_message_id.trim().is_empty()
            || base_url.trim().is_empty()
            || token.trim().is_empty()
        {
            return Unavailable("缺少原生 user_message_id、主机或凭据。".into());
        }
        let url = format!(
            "{}{}",
            base_url.trim_end_matches('/'),
            agent_native::NATIVE_USAGE_PATH
        );
        let response = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Cloud-IDE-JWT {token}"))
            .timeout(Duration::from_millis(1500))
            .json(&json!({"session_id": user_message_id}))
            .send()
            .await;
        let response = match response {
            Ok(r) => r,
            Err(_) => return Pending,
        };
        let status = response.status();
        if status.as_u16() == 429 || status.is_server_error() {
            return Pending;
        }
        if !status.is_success() {
            return Unavailable(format!("HTTP {}", status.as_u16()));
        }
        let text = match response.text().await {
            Ok(t) => t,
            Err(_) => return Pending,
        };
        match parse_billing_payload(&text) {
            Ok(Some(record)) if matches_billed_turn(&record, user_message_id) => Settled(record),
            Ok(_) => Pending,
            Err(e) => Unavailable(e),
        }
    }

    pub async fn stream_native_v5(
        &self,
        request: &NativeRequest,
        cred: &auth::Credential,
    ) -> Result<(reqwest::Response, ChatTiming, NativeReceipt), GatewayError> {
        // Inline pictures go up first, as this account. A picture that fails
        // to upload does not block the text: the turn is sent without any
        // picture and the prompt marks each place as unseen (never a silent
        // drop). An auth/rate rejection on the upload is returned so the
        // account-switch logic can react; other upload failures are logged
        // and the turn proceeds text-only.
        let image_ids = match self
            .upload_request_images(&request.messages, cred, &request.requested_model, request.effort)
            .await
        {
            Ok(ids) => ids,
            Err(media::MediaError::Rejected { status, message }) if status == 401 || status == 403 || status == 429 => {
                // A refused sign-in or a rate-limited upload belongs to this
                // account: surface it the same way an HTTP rejection from the
                // generate call is surfaced, so auto-switch can try another.
                return Err(GatewayError::Http {
                    status,
                    body: message.chars().take(300).collect(),
                });
            }
            Err(error) => {
                super::log::write(&format!(
                    "trae native v5 images unavailable, sending without them: {error}"
                ));
                None
            }
        };
        let image_count = image_ids.as_ref().map(|map| map.len()).unwrap_or(0);
        if image_count > 0 {
            super::log::write(&format!("trae native v5 uploading images count={image_count}"));
        }
        let mut receipt = self
            .prepare_native_v5(request, cred, image_ids.as_ref())
            .map_err(|e| GatewayError::Other(e.message))?;
        let headers = self.headers_for_v5(&receipt.sealed, &cred.token, &cred.user_id).await;
        let url = format!("{}{}", receipt.base_url, agent_v5::V5_PATH);
        let bytes = receipt.sealed.body.len();
        let sent_at = Instant::now();
        let resp = self
            .send_with_retry(false, |client| {
                #[cfg(debug_assertions)]
                if let Some(probe) = &receipt.history_probe {
                    let template = &receipt.template;
                    probe(NativeSample::Attempt {
                        account: &receipt.uid,
                        conversation: template["turn"]["conversation_id"].as_str().unwrap_or(""),
                        model: &receipt.model,
                        refs: template["history_id_list"].as_array().map(Vec::len),
                        new_messages: receipt.new_messages,
                        input: match &template["input"] {
                            v if v["user_message"].is_object() => "user_message",
                            v if v["tool_results"].is_object() => "tool_results",
                            _ => "unknown",
                        },
                        reason: receipt.history_reason,
                    });
                }
                let mut r = client.post(&url);
                for (k, v) in &headers {
                    r = r.header(k.as_str(), v.as_str());
                }
                r.body(receipt.sealed.body.clone())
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
        receipt.request_bytes = bytes;
        receipt.sent_at = sent_at;
        Ok((
            resp,
            ChatTiming {
                request_bytes: bytes,
                json_bytes: bytes,
                gzip_time: Duration::ZERO,
                sent_at,
                headers_at,
            },
            receipt,
        ))
    }

    pub fn send_v5_continuation(
        self: Arc<Self>,
        token: String,
        uid: String,
        base_url: String,
        sealed: agent_native::SealedRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<reqwest::Response, ApiError>> {
        Box::pin(async move {
            let url = format!("{}{}", base_url, agent_v5::V5_PATH);
            let headers = self.headers_for_v5(&sealed, &token, &uid).await;
            let sent = self
                .http
                .post(&url)
                .headers(Self::native_headers_from(&headers))
                .body(sealed.body);
            let response = sent
                .send()
                .await
                .map_err(|e| if certificate_error(&e) {
                    ApiError::upstream(CERTIFICATE_ERROR)
                } else {
                    ApiError::upstream(format!("Trae v5 工具轮次连接失败: {e}"))
                })?;
            let status = response.status();
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                if let Some(denied) = super::error::trae_http_denial(status.as_u16(), &text) {
                    return Err(denied);
                }
                return Err(ApiError::upstream(format!(
                    "Trae v5 工具轮次 HTTP {}: {}",
                    status.as_u16(),
                    text.chars().take(300).collect::<String>()
                )));
            }
            Ok(response)
        })
    }

    fn native_headers_from(headers: &[(String, String)]) -> reqwest::header::HeaderMap {
        let mut map = reqwest::header::HeaderMap::new();
        for (k, v) in headers {
            if let (Ok(name), Ok(value)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                map.insert(name, value);
            }
        }
        map
    }
}

type BillingMap = Map<String, Value>;

/// Parse the native `get_session_usage` response without trusting HTTP 200
/// alone. Trae may return an empty `user_usage_group_by_session` envelope first.
/// The bill is keyed by the native user message; text previews are ignored.
pub(super) fn parse_billing_payload(text: &str) -> Result<Option<SettledUsage>, String> {
    let payload: Value =
        serde_json::from_str(text).map_err(|_| "原生账单返回非 JSON。".to_string())?;
    let root = payload
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(&payload);
    for code in [payload.get("code"), root.get("code")].into_iter().flatten() {
        let ok = code.as_i64() == Some(0) || code.as_str().map(str::trim) == Some("0");
        if !ok {
            // This error can reach diagnostic logs. Never echo arbitrary JSON.
            let number = code.as_i64().or_else(|| code.as_str()?.trim().parse().ok());
            return Err(match number {
                Some(n) => format!("原生账单业务码拒绝: {n}"),
                None => "原生账单业务码无效。".to_string(),
            });
        }
    }
    let bill = root
        .get("user_usage_group_by_session")
        .or_else(|| root.get("userUsageGroupBySession"))
        .unwrap_or(root);
    if !bill.is_object() {
        return Err("原生账单缺少 user_usage_group_by_session。".into());
    }
    // The API can use an empty/zero placeholder while billing is not written.
    let source = bill
        .get("session_id")
        .or_else(|| bill.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if source.is_empty() {
        return Ok(None);
    }
    let info = bill
        .get("extra_info")
        .or_else(|| bill.get("extraInfo"))
        .unwrap_or(&Value::Null);
    let to_num = |v: Option<&Value>| -> Option<f64> {
        match v? {
            Value::Number(n) => n.as_f64().filter(|n| n.is_finite()),
            Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
            _ => None,
        }
    };
    let credits_float = to_num(
        bill.get("credits_float")
            .or_else(|| bill.get("creditsFloat")),
    );
    // Observed Trae CN response: the precise per-source amounts sit under
    // usage_group_details[].credits_by_source; the top-level credits_float
    // (and amount_float) round to two decimals. Some realms put the source map
    // at top level, so read both, but never sum both levels for the same row.
    let mut credits_by_source: BillingMap = bill
        .get("credits_by_source")
        .or_else(|| bill.get("creditsBySource"))
        .and_then(Value::as_object)
        .map(|sources| {
            sources
                .iter()
                .filter_map(|(alias, raw)| {
                    let amount = to_num(Some(raw)).filter(|n| *n >= 0.0)?;
                    Some((alias.clone(), json!(amount)))
                })
                .collect()
        })
        .unwrap_or_default();
    if credits_by_source.is_empty() {
        for detail in bill
            .get("usage_group_details")
            .or_else(|| bill.get("usageGroupDetails"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for (alias, raw) in detail
                .get("credits_by_source")
                .or_else(|| detail.get("creditsBySource"))
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let Some(amount) = to_num(Some(raw)).filter(|n| *n >= 0.0) else {
                    continue;
                };
                if let Some(existing) = credits_by_source.get_mut(alias) {
                    if let Some(sum) = existing.as_f64() {
                        *existing = json!(sum + amount);
                    }
                } else {
                    credits_by_source.insert(alias.clone(), json!(amount));
                }
            }
        }
    }
    let credits = if !credits_by_source.is_empty() {
        Some(credits_by_source.values().filter_map(Value::as_f64).sum())
    } else {
        credits_float
    };
    let pick_count = |keys: &[&str]| -> Option<u64> {
        keys.iter().find_map(|k| {
            to_num(info.get(*k))
                .or_else(|| info.get(*k).and_then(Value::as_u64).map(|n| n as f64))
                .filter(|n| *n >= 0.0 && n.fract() == 0.0)
                .map(|n| n as u64)
        })
    };
    let record = SettledUsage {
        credits: credits.filter(|n| *n >= 0.0),
        credits_float,
        credits_by_source,
        cache_read: pick_count(&["cache_read_token", "cacheReadToken"]),
        cache_write: pick_count(&["cache_write_token", "cacheWriteToken"]),
        input_tokens: pick_count(&["input_token", "inputToken"]),
        output_tokens: pick_count(&["output_token", "outputToken"]),
        source: source.to_owned(),
    };
    let any_settled = record.credits.unwrap_or(0.0) > 0.0
        || record.cache_read.unwrap_or(0) > 0
        || record.cache_write.unwrap_or(0) > 0
        || record.input_tokens.unwrap_or(0) > 0
        || record.output_tokens.unwrap_or(0) > 0;
    Ok(any_settled.then_some(record))
}

/// A stale or foreign billing row must never be charged to this request.
fn matches_billed_turn(record: &SettledUsage, user_message_id: &str) -> bool {
    record.source == user_message_id
}

/// Poll a native turn's billing by the exact `turn.user_message_id` (same key
/// as Trae CN's UI) after the upstream turn completed. The short wait only
/// precedes the client's final metadata frame; answer text stays incremental.
/// Timeout or refusal leaves credit unknown, never 0 and never a guessed value.
pub async fn settle_native_turn(
    gateway: &Gateway,
    base_url: &str,
    token: &str,
    user_message_id: &str,
) -> Result<Option<SettledUsage>, String> {
    if user_message_id.trim().is_empty() {
        return Err("missing_native_user_message_id".into());
    }
    let started = Instant::now();
    let deadline = Duration::from_millis(3500);
    // Poll immediately and after every delay, including the final interval.
    let delays = [0u64, 150, 300, 550, 800, 900];
    let last_reason = String::from("native_billing_pending");
    for (i, delay) in delays.iter().enumerate() {
        if *delay > 0 {
            tokio::time::sleep(Duration::from_millis(*delay).min(deadline.saturating_sub(started.elapsed()))).await;
        }
        if started.elapsed() >= deadline {
            break;
        }
        let Ok(outcome) = tokio::time::timeout(
            deadline.saturating_sub(started.elapsed()),
            gateway.native_turn_usage(&gateway.http, base_url, token, user_message_id),
        ).await else { break };
        match outcome {
            BillingOutcome::Settled(record) => {
                #[cfg(debug_assertions)]
                if let Some(probe) = &gateway.history_probe {
                    probe(NativeSample::Bill { usage: &record, polls: i + 1 });
                }
                super::log::write(&format!(
                    "trae native billing settled credits={:?} credits_float={:?} source_count={} input={:?} output={:?} cache_read={:?} cache_write={:?} polls={} elapsed_ms={}",
                    record.credits, record.credits_float, record.credits_by_source.len(),
                    record.input_tokens, record.output_tokens, record.cache_read, record.cache_write,
                    i + 1, started.elapsed().as_millis(),
                ));
                return Ok(Some(record));
            }
            BillingOutcome::Unavailable(reason) => {
                super::log::write(&format!(
                    "trae native billing unavailable reason={reason}"
                ));
                return Err(reason);
            }
            BillingOutcome::Pending => {}
        }
    }
    super::log::write(&format!(
        "trae native billing pending elapsed_ms={} reason={last_reason}",
        started.elapsed().as_millis()
    ));
    Err(last_reason)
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
                flate2::read::GzDecoder::new(bytes)
                    .read_to_end(&mut decoded)
                    .unwrap();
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
            #[cfg(debug_assertions)]
            history_probe: None,
            history: Arc::default(),
            device_resolver: std::sync::RwLock::new(None),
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
        // Commercial calls (usage, membership, legacy check-in) present the
        // account's bound device too, so quota/plan queries carry the same
        // identity as the account's model requests and check-in.
        if let Some(identity) = self.resolved_device(user_id).await {
            let device = CommercialDevice {
                device_id: identity.device_id,
                brand: identity.brand,
                device_type: identity.device_type,
                os_version: identity.os_version,
                app_version: "default".into(),
            };
            return self
                .commercial_post_as(path, token, user_id, body, Some(&device))
                .await;
        }
        self.commercial_post_as(path, token, user_id, body, None).await
    }

    /// Commercial host POST with an optional virtual device identity. When
    /// `device` is `Some`, `x-device-id` and the `x-device-*` / `x-os-version`
    /// / `x-app-version` headers come from that identity instead of the host
    /// machine; `x-machine-id` stays the host value. `None` keeps the original
    /// host-device behaviour used by the legacy single-account check-in.
    pub async fn commercial_post_as(
        &self,
        path: &str,
        token: &str,
        user_id: &str,
        body: Option<Value>,
        device: Option<&CommercialDevice>,
    ) -> Result<Value, GatewayError> {
        let base = CHECKIN_BASE;
        #[cfg(test)]
        let base = if self.config.base_url.starts_with("http://127.0.0.1:") {
            &self.config.base_url
        } else {
            base
        };
        // `reqwest::RequestBuilder::header` appends, so the device id is set
        // exactly once: the virtual device's when given, the host machine's
        // otherwise. The optional device headers are only added for virtual
        // devices so the legacy single-account call stays byte-compatible.
        let device_id = device
            .map(|d| d.device_id.clone())
            .unwrap_or_else(|| self.config.device_id.clone());
        let mut request = self
            .http
            .post(format!("{base}{path}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("Authorization", format!("Cloud-IDE-JWT {token}"))
            .header("x-uid", user_id)
            .header("x-app-id", APP_ID)
            .header("x-device-id", device_id)
            .header("x-machine-id", self.config.machine_id.clone())
            .header("x-request-id", uuid::Uuid::new_v4().to_string());
        if let Some(device) = device {
            request = request
                .header("x-device-brand", device.brand.clone())
                .header("x-device-type", device.device_type.clone())
                .header("x-os-version", device.os_version.clone())
                .header("x-app-version", device.app_version.clone());
        }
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
    pub async fn checkin_status(&self, token: &str, user_id: &str) -> Result<Value, GatewayError> {
        self.commercial_post(
            "/trae/api/v2/ug/checkin_credits/status",
            token,
            user_id,
            Some(json!({"req_source": 1})),
        )
        .await
    }

    /// Claim today's check-in credits.
    pub async fn checkin_claim(&self, token: &str, user_id: &str) -> Result<Value, GatewayError> {
        self.commercial_post(
            "/trae/api/v2/ug/checkin_credits/claim",
            token,
            user_id,
            Some(json!({"req_source": 1})),
        )
        .await
    }

    /// Daily check-in status for a token, presented under a specific device
    /// identity (virtual device pool). Reads `checked_in` (account dimension)
    /// and `did_checked_in` (this device was already used today by any
    /// account).
    pub async fn checkin_status_for(
        &self,
        token: &str,
        user_id: &str,
        device: &CommercialDevice,
    ) -> Result<Value, GatewayError> {
        self.commercial_post_as(
            "/trae/api/v2/ug/checkin_credits/status",
            token,
            user_id,
            Some(json!({"req_source": 1})),
            Some(device),
        )
        .await
    }

    /// Claim today's check-in credits under a specific device identity.
    pub async fn checkin_claim_for(
        &self,
        token: &str,
        user_id: &str,
        device: &CommercialDevice,
    ) -> Result<Value, GatewayError> {
        self.commercial_post_as(
            "/trae/api/v2/ug/checkin_credits/claim",
            token,
            user_id,
            Some(json!({"req_source": 1})),
            Some(device),
        )
        .await
    }

    /// Real-time usage/credits summary for an account token (commercial host).
    pub async fn usage_as(
        &self,
        token: &str,
        user_id: &str,
        device: &CommercialDevice,
    ) -> Result<Value, GatewayError> {
        self.commercial_post_as(
            "/trae/api/v2/pay/ide_user_ent_usage",
            token,
            user_id,
            Some(json!({"require_usage": true, "req_source": 1})),
            Some(device),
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

    /// Official Trae CN paid-plan status (`ide_user_pay_status`) for the
    /// signed-in account. Only a validated `user_pay_identity` makes the plan
    /// known; transport/error responses leave caller's prior facts intact.
    pub async fn membership(
        &self,
        token: &str,
        user_id: &str,
    ) -> Result<MembershipInfo, GatewayError> {
        let value = self
            .commercial_post(
                "/trae/api/v2/pay/ide_user_pay_status",
                token,
                user_id,
                Some(json!({"trae_client": "IDE"})),
            )
            .await?;
        let data = value.get("data").unwrap_or(&value);
        let root = data.get("data").filter(|v| v.is_object()).unwrap_or(data);
        if let Some(code) = root.get("code").or_else(|| data.get("code")) {
            let ok = code.as_i64() == Some(0) || code.as_str().map(str::trim) == Some("0");
            if !ok {
                return Err(GatewayError::Other(format!(
                    "Trae 会员状态业务码拒绝: {code}"
                )));
            }
        }
        let identity = root
            .get("user_pay_identity")
            .and_then(|v| v.as_u64())
            .and_then(|v| u16::try_from(v).ok())
            .or_else(|| {
                root.get("user_pay_identity")
                    .and_then(|v| v.as_str()?.trim().parse::<u16>().ok())
            })
            .or_else(|| {
                root.get("user_pay_identity_str")
                    .and_then(Value::as_str)
                    .and_then(identity_code_from_label)
            })
            .ok_or_else(|| {
                GatewayError::Other("Trae 会员状态响应缺少可识别的 user_pay_identity。".into())
            })?;
        let name = root
            .get("user_pay_identity_str")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(MembershipInfo::trae_identity(identity, name))
    }

    /// Apply the Trae gateway headers for one account. When `device` is
    /// `Some`, the device headers (`x-device-id`, `x-machine-id`,
    /// `x-device-brand`, `x-device-cpu`, `x-device-type`, `x-os-version`)
    /// come from the account's bound device instead of the host config.
    fn apply_headers(
        &self,
        builder: reqwest::RequestBuilder,
        token: &str,
        user_id: &str,
        function: &str,
        accept: &str,
        device: Option<&DeviceIdentity>,
    ) -> reqwest::RequestBuilder {
        let mut builder = builder;
        // Headers the bound device identity replaces wholesale; the host
        // values must not be appended alongside them (`RequestBuilder::header`
        // appends, so a duplicate `x-device-id` would be sent otherwise).
        const DEVICE_HEADERS: [&str; 7] = [
            "x-device-id",
            "x-machine-id",
            "x-device-brand",
            "x-device-cpu",
            "x-device-type",
            "x-os-version",
            "x-lscbd-platform",
        ];
        for (k, v) in self.config.headers(token, user_id, function, accept) {
            if device.is_some()
                && DEVICE_HEADERS
                    .iter()
                    .any(|name| k.eq_ignore_ascii_case(name))
            {
                continue;
            }
            builder = builder.header(k, v);
        }
        if let Some(device) = device {
            let device_type = if device.device_type.trim().is_empty() {
                "windows"
            } else {
                device.device_type.as_str()
            };
            builder = builder
                .header("x-device-id", device.device_id.as_str())
                .header("x-machine-id", device.machine_id.as_str())
                .header("x-device-brand", device.brand.as_str())
                .header("x-device-cpu", device.cpu.as_str())
                .header("x-device-type", device_type)
                .header("x-os-version", device.os_version.as_str())
                .header("x-lscbd-platform", device_type);
        }
        builder
    }

    /// Only connection establishment is safe to retry for billable requests.
    /// Once a POST may have reached the provider, a lost response is ambiguous.
    async fn send_with_retry(
        &self,
        read_only: bool,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, GatewayError> {
        let mut last: Option<String> = None;
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            match build(&self.http).send().await {
                Ok(response) => return Ok(response),
                Err(e) if certificate_error(&e) => {
                    return Err(GatewayError::Transport(CERTIFICATE_ERROR.into()));
                }
                Err(e) => {
                    let retryable = e.is_connect() || (read_only && (e.is_timeout() || e.is_request()));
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
        let device = self.device_identity(user_id).await;
        let resp = self
            .send_with_retry(true, |client| {
                self.apply_headers(
                    client.post(&url),
                    token,
                    user_id,
                    function,
                    "application/json",
                    Some(&device),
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
            _ => Err(GatewayError::Other(
                "模型目录缺少 config_info_list。".into(),
            )),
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
        let device = self.device_identity(user_id).await;
        let resp = self
            .send_with_retry(false, |client| {
                let request = self.apply_headers(
                    client.post(&url),
                    token,
                    user_id,
                    "chat_v3",
                    "text/event-stream",
                    Some(&device),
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
    /// Official credit consumption multiplier for this model (e.g. 0.06 = 0.06x).
    pub credit_multiplier: Option<f64>,
    /// Official Trae `access.data.identity_list` membership identities allowed
    /// to use this model. Empty means no identity restriction was published.
    pub allowed_identities: Vec<u16>,
}

fn contact_config(entry: &Value) -> Option<Value> {
    match entry.get("display_contact_config") {
        Some(Value::String(text)) => serde_json::from_str(text).ok(),
        Some(value @ Value::Object(_)) => Some(value.clone()),
        _ => None,
    }
}

fn rate_from(container: &Value) -> Option<f64> {
    let rate = &container["consumption_rate"];
    if rate["enable"].as_bool() == Some(false) {
        return None;
    }
    let raw = &rate["data"]["rate"];
    let value = raw.as_f64().or_else(|| raw.as_str()?.trim().parse().ok())?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// The official Trae model catalog keeps its per-model consumption rate inside
/// `display_contact_config`, serialized as a JSON string. Read both that and
/// already-decoded objects so catalog format changes do not silently drop it.
fn credit_multiplier(entry: &Value) -> Option<f64> {
    let contact = contact_config(entry);
    let found = [contact.as_ref(), entry.get("features"), Some(entry)]
        .into_iter()
        .flatten()
        .find_map(rate_from);
    found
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
        if let Some(w) = wires
            .iter()
            .find(|w| profile_of(w).eq_ignore_ascii_case(want))
        {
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
    let max_output = detail
        .and_then(|d| d.get("max_tokens"))
        .and_then(|v| v.as_i64());
    (context, max_output)
}

/// Trae model contract `access.data.identity_list`: a non-empty list names
/// the pay identities allowed to use the model. Absent or empty means no
/// membership restriction was declared, not that the account is disallowed.
fn allowed_identities(entry: &Value) -> Vec<u16> {
    contact_config(entry)
        .and_then(|contact| {
            contact
                .get("access")?
                .get("data")?
                .get("identity_list")?
                .as_array()
                .cloned()
        })
        .or_else(|| {
            entry
                .pointer("/features/access/data/identity_list")?
                .as_array()
                .cloned()
        })
        .unwrap_or_default()
        .iter()
        .filter_map(|item| item.as_u64().and_then(|n| u16::try_from(n).ok()))
        .collect()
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
                options
                    .iter()
                    .filter_map(|item| Effort::parse(item.as_str()?))
                    .collect()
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
            credit_multiplier: credit_multiplier(entry),
            allowed_identities: allowed_identities(entry),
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
    resolve_cached_model(
        entries,
        &visible_models(entries, profile),
        requested,
        profile,
    )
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
                    let name = entry
                        .get("config_name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    return Ok((name.to_owned(), wire));
                }
            }
        }
    }
    for entry in entries {
        let name = entry
            .get("config_name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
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
            return entry
                .get("config_source")
                .and_then(|v| v.as_i64())
                .unwrap_or(1);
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

/// Queue lifecycle notifications emitted by Trae before model generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueEvent {
    Start,
    Update(Option<u64>),
    End,
}

/// Parse a Trae SSE frame into a queue notice. Raw Chat and native v5 both
/// emit `queue_begin`, `request_wait_in_queue` (`position`) and `queue_end`.
pub fn queue_event(event: &str, data: &Value) -> Option<QueueEvent> {
    match event {
        "queue_begin" => Some(QueueEvent::Start),
        "request_wait_in_queue" => {
            let position = data.get("position").and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64))
                    .or_else(|| v.as_str()?.trim().parse::<u64>().ok())
            });
            Some(QueueEvent::Update(position))
        }
        "queue_end" => Some(QueueEvent::End),
        _ => None,
    }
}

#[cfg(test)]
mod queue_event_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_queue_lifecycle_and_position_forms() {
        assert_eq!(
            queue_event("queue_begin", &json!({"queue_id":"opaque"})),
            Some(QueueEvent::Start)
        );
        assert_eq!(
            queue_event("request_wait_in_queue", &json!({"position":155})),
            Some(QueueEvent::Update(Some(155)))
        );
        assert_eq!(
            queue_event("request_wait_in_queue", &json!({"position":"42"})),
            Some(QueueEvent::Update(Some(42)))
        );
        assert_eq!(
            queue_event("request_wait_in_queue", &json!({"message":"queued"})),
            Some(QueueEvent::Update(None))
        );
        assert_eq!(
            queue_event("queue_end", &json!({})),
            Some(QueueEvent::End)
        );
        assert_eq!(queue_event("output", &json!({"response":"ok"})), None);
        assert_eq!(queue_event("progress_notice", &json!({"content":";Processing"})), None);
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
pub fn read_events(response: reqwest::Response) -> impl futures_util::Stream<Item = SseEvent> {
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

#[cfg(test)]
mod catalog_multiplier_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn visible_models_read_official_consumption_rate() {
        let contact = json!({
            "consumption_rate": {"enable": true, "data": {"rate": 0.06}}
        });
        let entries = vec![
            json!({
                "config_name": "string-contact",
                "display_config": {"display_name": "String Contact"},
                "display_contact_config": contact.to_string(),
                "model_detail_list": [{"model_name": "string-contact__max"}]
            }),
            json!({
                "config_name": "object-contact",
                "display_config": {"display_name": "Object Contact"},
                "display_contact_config": {
                    "consumption_rate": {"enable": true, "data": {"rate": "1.91"}}
                },
                "model_detail_list": [{"model_name": "object-contact__max"}]
            }),
            json!({
                "config_name": "disabled-rate",
                "display_contact_config": {
                    "consumption_rate": {"enable": false, "data": {"rate": 0.5}}
                },
                "model_detail_list": [{"model_name": "disabled-rate__max"}]
            }),
            json!({
                "config_name": "no-rate",
                "model_detail_list": [{"model_name": "no-rate__max"}]
            }),
        ];
        let models = visible_models(&entries, ContextProfile::Max);
        let rate = |id: &str| {
            models
                .iter()
                .find(|model| model.config_name == id)
                .unwrap()
                .credit_multiplier
        };
        assert_eq!(rate("string-contact"), Some(0.06));
        assert_eq!(rate("object-contact"), Some(1.91));
        assert_eq!(rate("disabled-rate"), None);
        assert_eq!(rate("no-rate"), None);
    }
    #[test]
    fn membership_rules_follow_trae_identity_list_and_never_lock_free_models_for_pro_accounts() {
        let free = MembershipInfo::trae_identity(0, None);
        let pro = MembershipInfo::trae_identity(1, None);
        let unknown = MembershipInfo::unknown();
        let free_model = [0, 5, 1, 2, 3, 100];
        let paid_model = [5, 1, 2, 3, 100];
        for account in [&free, &pro] {
            assert_eq!(model_membership(&free_model, account).locked, false);
            assert_eq!(model_membership(&[], account).locked, false);
        }
        let denied = model_membership(&paid_model, &free);
        assert!(denied.locked && denied.require_membership);
        assert!(denied.reason.unwrap().contains("会员"));
        let allowed = model_membership(&paid_model, &pro);
        assert!(!allowed.locked && allowed.require_membership);
        assert!(!model_membership(&paid_model, &unknown).locked);
        assert_eq!(MembershipInfo::trae_identity(0, None).status, "free");
        assert_eq!(MembershipInfo::trae_identity(2, None).plan, "Pro+");
        assert_eq!(MembershipInfo::trae_identity(4, None).plan, "Pro 试用");
        assert_eq!(MembershipInfo::trae_identity(100, None).plan, "Express");
    }
}

#[cfg(test)]
mod commercial_device_tests {
    use super::*;
    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Seen {
        calls: Arc<Mutex<Vec<(String, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)>>>,
    }

    async fn record(
        State(seen): State<Seen>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        seen.calls.lock().unwrap().push((
            "path".into(),
            get("x-uid").unwrap_or_default(),
            get("x-device-id"),
            get("x-device-brand"),
            get("x-device-type"),
            get("x-os-version"),
            get("x-app-version"),
        ));
        // Every check-in request must carry exactly one x-device-id and a
        // JSON body whose req_source is 1 (IDE).
        assert_eq!(
            headers.get_all("x-device-id").iter().count(),
            1,
            "x-device-id must not be duplicated"
        );
        assert_eq!(body["req_source"], json!(1));
        Json(json!({"code":0,"data":{"enable":true,"checked_in":false,"did_checked_in":false,"credits":10,"ok":true}}))
    }

    async fn spawn() -> (String, Seen) {
        let seen = Seen::default();
        let app = Router::new()
            .route("/trae/api/v2/ug/checkin_credits/status", post(record))
            .route("/trae/api/v2/ug/checkin_credits/claim", post(record))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    fn gateway(base: &str) -> Gateway {
        let mut config = GatewayConfig::from_env();
        config.base_url = base.to_string();
        config.device_id = "9999000011112222".into();
        Gateway::new(config)
    }

    fn virtual_device() -> CommercialDevice {
        CommercialDevice {
            device_id: "1234567890123456".into(),
            brand: "Apple".into(),
            device_type: "macos".into(),
            os_version: "macOS 15.2".into(),
            app_version: "default".into(),
        }
    }

    #[tokio::test]
    async fn commercial_post_as_presents_the_given_device_identity() {
        let (base, seen) = spawn().await;
        let gateway = gateway(&base);
        let device = virtual_device();
        let status = gateway.checkin_status_for("tok-a", "uid-a", &device).await.unwrap();
        assert_eq!(status["data"]["checked_in"], json!(false));
        let claim = gateway.checkin_claim_for("tok-a", "uid-a", &device).await.unwrap();
        assert_eq!(claim["code"], json!(0));
        let calls = seen.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        for (_, uid, device_id, brand, kind, os, app) in calls {
            assert_eq!(uid, "uid-a");
            assert_eq!(device_id.as_deref(), Some("1234567890123456"));
            assert_eq!(brand.as_deref(), Some("Apple"));
            assert_eq!(kind.as_deref(), Some("macos"));
            assert_eq!(os.as_deref(), Some("macOS 15.2"));
            assert_eq!(app.as_deref(), Some("default"));
        }
    }

    #[tokio::test]
    async fn legacy_checkin_calls_keep_the_host_device_identity() {
        let (base, seen) = spawn().await;
        let gateway = gateway(&base);
        gateway.checkin_status("tok-a", "uid-a").await.unwrap();
        let calls = seen.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let (_, uid, device_id, brand, kind, os, app) = calls[0].clone();
        assert_eq!(uid, "uid-a");
        assert_eq!(device_id.as_deref(), Some("9999000011112222"), "host device id stays for legacy calls");
        assert!(brand.is_none() && kind.is_none() && os.is_none() && app.is_none());
    }

    #[tokio::test]
    async fn two_tokens_present_two_virtual_devices_and_keep_their_own_body() {
        let (base, seen) = spawn().await;
        let gateway = gateway(&base);
        let mut second = virtual_device();
        second.device_id = "2234567890123456".into();
        second.device_type = "windows".into();
        gateway.checkin_status_for("tok-a", "uid-a", &virtual_device()).await.unwrap();
        gateway.checkin_claim_for("tok-b", "uid-b", &second).await.unwrap();
        let calls = seen.calls.lock().unwrap().clone();
        assert_eq!(calls[0].2.as_deref(), Some("1234567890123456"));
        assert_eq!(calls[0].1, "uid-a");
        assert_eq!(calls[1].2.as_deref(), Some("2234567890123456"));
        assert_eq!(calls[1].4.as_deref(), Some("windows"));
        assert_eq!(calls[1].1, "uid-b");
    }
}

#[cfg(test)]
mod native_image_tests {
    use super::*;
    use crate::relay::auth::Credential;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    struct Seen {
        base: String,
        upload_bodies: Mutex<Vec<(String, String, Vec<(String, String)>)>>,
        /// `(path, authorization, content-crc32, content-type, body)` of each PUT.
        puts: Mutex<Vec<(String, String, String, String, Vec<u8>)>>,
        /// Decrypted `input.user_message.messages` from the v5 generate call.
        v5_messages: Mutex<Vec<Value>>,
    }

    fn header(pairs: &[(String, String)], name: &str) -> String {
        pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    async fn spawn_fake_trae() -> (String, Arc<Seen>) {
        use axum::extract::State;
        use axum::http::HeaderMap;
        use axum::routing::{post, put};
        use axum::Router;

        async fn upload_ask(
            State(seen): State<Arc<Seen>>,
            uri: axum::http::Uri,
            headers: HeaderMap,
            axum::Json(body): axum::Json<Value>,
        ) -> axum::Json<Value> {
            let pairs: Vec<(String, String)> = headers
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();
            let path = uri.path().to_string();
            seen.upload_bodies.lock().unwrap().push((path.clone(), body.to_string(), pairs));
            if path.ends_with("get_resource_upload_url") {
                axum::Json(json!({
                    "session_key": "sk-e2e",
                    "upload_hosts": [seen.base],
                    "store_infos": [{"auth": "store-key-e2e", "store_uri": "bucket/pic.png"}]
                }))
            } else {
                axum::Json(json!({"code": 0, "data": {"override_resource_id": "rid-pic-1"}}))
            }
        }
        async fn put_pic(
            State(seen): State<Arc<Seen>>,
            uri: axum::http::Uri,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> &'static str {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let crc = headers.get("content-crc32").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let ctype = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            seen.puts.lock().unwrap().push((uri.path().to_string(), auth, crc, ctype, body.to_vec()));
            "OK"
        }
        async fn generate(
            State(seen): State<Arc<Seen>>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            // Decrypt the sealed v5 body with the client key, exactly as the
            // real gateway does, to inspect what the relay actually sent.
            let root = crate::relay::agent_native::reveal_root_key().unwrap();
            let pin = headers.get("x-request-pin").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let at = headers.get("x-requested-at").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let text = body.to_vec();
            let sealed = crate::relay::agent_native::SealedRequest {
                body: String::from_utf8(text).unwrap(),
                pin,
                at,
                at_ms: String::new(),
            };
            let plain = crate::relay::agent_native::unseal_with(&sealed, &root).unwrap();
            let parsed: Value = serde_json::from_str(&plain).unwrap();
            if let Some(parts) = parsed["input"]["user_message"]["messages"].as_array() {
                seen.v5_messages.lock().unwrap().push(Value::Array(parts.clone()));
            }
            let wire = concat!(
                "event: output_text_delta\ndata: {\"delta\":\"我看到图片了\"}\n\n",
                "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"stop\"}\n\n"
            );
            axum::http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from(wire))
                .unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let seen = Arc::new(Seen {
            base: base.clone(),
            upload_bodies: Mutex::new(Vec::new()),
            puts: Mutex::new(Vec::new()),
            v5_messages: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/api/ide/v1/get_resource_upload_url", post(upload_ask))
            .route("/api/ide/v1/commit_resource_upload_result", post(upload_ask))
            .route("/bucket/pic.png", put(put_pic))
            .route(crate::relay::agent_v5::V5_PATH, post(generate))
            .with_state(seen.clone());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, seen)
    }

    fn fake_gateway(base: &str) -> Gateway {
        Gateway::new(GatewayConfig {
            base_url: base.to_string(),
            ide_version: "test".into(),
            ide_version_code: "test".into(),
            solo_version: "test".into(),
            device_brand: "test".into(),
            device_id: "9999000011112222".into(),
            machine_id: "machine-test".into(),
            lscbd_aid: "787976".into(),
            context_profile: ContextProfile::Max,
            native_task_url: Some(base.to_string()),
            native_enabled: true,
        })
    }

    fn cred() -> Credential {
        Credential {
            token: "tok-account-1".into(),
            user_id: "uid-account-1".into(),
            ..Credential::default()
        }
    }

    #[tokio::test]
    async fn native_no_replay_after_accepted_body_and_lost_headers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g = fake_gateway(&format!("http://{}", listener.local_addr().unwrap()));
        let calls = Arc::new(AtomicUsize::new(0));
        let sent = calls.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut frame = Vec::new();
                loop {
                    let mut buf = [0; 4096];
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 { break; }
                    frame.extend_from_slice(&buf[..n]);
                    if let Some(end) = frame.windows(4).position(|v| v == b"\r\n\r\n") {
                        let len: usize = String::from_utf8_lossy(&frame[..end])
                            .lines().find_map(|s| s.to_lowercase().strip_prefix("content-length: ")?.parse().ok())
                            .unwrap();
                        if frame.len() >= end + 4 + len {
                            sent.fetch_add(1, Ordering::SeqCst);
                            break; // Lose the response after the full POST reached the service.
                        }
                    }
                }
            }
        });
        let req = NativeRequest {
            requested_model:"deepseek-v4.1-flash-1214".into(),
            messages:vec![json!({"role":"user","content":"synthetic"})],
            tools:vec![], choice:None, effort:Effort::Auto, session_seed:"s".into()
        };
        let result = tokio::time::timeout(Duration::from_secs(5), g.stream_native_v5(&req, &cred())).await.unwrap();
        server.abort();
        assert!(matches!(result, Err(GatewayError::Transport(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn native_billing_skips_stale_and_checks_last_delay() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let app = axum::Router::new().route(agent_native::NATIVE_USAGE_PATH, axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let i = n.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(body["session_id"], "current");
                axum::Json(match i {
                    0 => json!({"session_id":"stale","extra_info":{"cache_read_token":999}}),
                    1..=4 => json!({"session_id":"","credits_float":0}),
                    _ => json!({"session_id":"current","extra_info":{"input_token":400,"cache_read_token":128}})
                })
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let bill = settle_native_turn(&fake_gateway(&url), &url, "synthetic", "current").await;
        server.abort();
        assert_eq!(bill.unwrap().unwrap().cache_read, Some(128));
        assert_eq!(calls.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn history_resumes_claude_tool_results_with_budget_metadata() {
        use crate::relay::convert::{from_anthropic, ToolFragment};
        let g = fake_gateway("http://127.0.0.1:1");
        let mut body = json!({
            "model":"deepseek-v4.1-flash-1214",
            "tools":[{"name":"lookup","input_schema":{"type":"object","properties":{}}}],
            "messages":[
                {"role":"user","content":"first-secret"},
                {"role":"system","content":"<total_tokens>5400 tokens left</total_tokens>"}
            ]
        });
        let prepare = |body: &Value| {
            let req = from_anthropic(body, &[]).unwrap();
            g.prepare_native_v5(&NativeRequest {
                requested_model: body["model"].as_str().unwrap().into(),
                messages: req.messages,
                tools: req.tools,
                choice: None,
                effort: Effort::Auto,
                session_seed: "budget".into(),
            }, &cred(), None).unwrap()
        };
        let first = prepare(&body);
        let mut state = first.continuation;
        state.context_id = "run".into();
        state.history_ids = vec!["h1".into(), "h2".into()];
        let call = ToolFragment {
            index: 0, id: "t".into(), name: "lookup".into(), arguments: "{}".into(),
        };
        g.history.save(first.history_key, state, "", &[call]);
        let reminder = "<system-reminder><total_tokens>5000 tokens left</total_tokens></system-reminder>";
        body["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":[{"type":"tool_use","id":"t","name":"lookup","input":{}}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"receipt"}]}),
            json!({"role":"system","content":[{"type":"text","text":reminder}]}),
        ]);
        let t = prepare(&body).template;
        assert_eq!(t["history_id_list"], json!(["h1","h2"]));
        assert!(!t.to_string().contains("first-secret"));
        assert_eq!(t["input"]["tool_results"]["results"][0]["content"], "receipt");
        let vars = &t["run_context"]["base_render_context"]["render_context"]["variables"];
        let vars: Value = serde_json::from_str(vars.as_str().unwrap()).unwrap();
        assert!(vars["raw_input"].as_str().unwrap().ends_with(reminder));
        body["messages"][3]["content"][0]["is_error"] = json!(true);
        let replay = prepare(&body).template;
        assert_eq!(replay["history_id_list"], json!([]));
        assert!(replay["input"].to_string().contains("[Tool error]"));
    }

    #[tokio::test]
    async fn history_resume_is_scoped_and_missing_replays_only_before_output() {
        let g = fake_gateway("http://127.0.0.1:1");
        let mut req = NativeRequest {
            requested_model: "deepseek-v4.1-flash-1214".into(),
            messages: vec![json!({"role":"user","content":"first-secret"})],
            tools: vec![],
            choice: None,
            effort: Effort::Auto,
            session_seed: "a".into(),
        };
        let first = g.prepare_native_v5(&req, &cred(), None).unwrap();
        req.messages.extend([
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"next-question"}),
        ]);
        for late in [false, true] {
            let mut state = first.continuation.clone();
            state.context_id = "old-run".into();
            state.history_ids = vec!["h1".into(), "h2".into()];
            g.history.save(first.history_key, state, "answer", &[]);
            let uid = &first.uid;
            assert!(g.history.resume(&req, "other").is_none());
            let mut changed = req.clone();
            changed.session_seed = "other".into();
            assert!(g.history.resume(&changed, uid).is_none());
            for i in [0, 1] {
                let mut changed = req.clone();
                changed.messages[i]["content"] = json!("edited");
                assert!(g.history.resume(&changed, uid).is_none());
            }
            let receipt = g.prepare_native_v5(&req, &cred(), None).unwrap();
            let t = &receipt.template;
            assert_eq!(t["history_id_list"], json!(["h1","h2"]));
            assert!(!t["run_context"].is_null() && t["context_id"].is_null());
            assert!(!t["input"].to_string().contains("first-secret"));
            assert!(t["input"].to_string().contains("next-question"));
            let turn = t["turn"].clone();
            let mut wire = String::new();
            if late {
                wire.push_str("event: output_text_delta\ndata: {\"delta\":\"partial\"}\n\n");
            }
            wire.push_str("event: missing_history\ndata: {}\n\n");
            let sent = std::cell::Cell::new(0);
            let result = agent_v5::run_v5_stream(
                (axum::http::Response::new(wire).into(), receipt, vec![]),
                |sealed, _, _, _| {
                    sent.set(sent.get() + 1);
                    let key = agent_native::reveal_root_key().unwrap();
                    let text = agent_native::unseal_with(&sealed, &key).unwrap();
                    let full: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(full["turn"], turn);
                    assert_eq!(full["history_id_list"], json!([]));
                    assert!(full["input"].to_string().contains("first-secret"));
                    let vars = &full["run_context"]["base_render_context"]["render_context"]["variables"];
                    let vars: Value = serde_json::from_str(vars.as_str().unwrap()).unwrap();
                    let memory: Value = serde_json::from_str(vars["external_memory_context"].as_str().unwrap()).unwrap();
                    assert_eq!(memory["requestId"], turn["user_message_id"]);
                    Box::pin(async {
                        Ok(axum::http::Response::new(
                            "event: request_completion\ndata: {\"finish_reason\":\"stop\",\"status\":\"completed\"}\n\n".to_owned()
                        ).into())
                    })
                },
                || Box::pin(async { Ok(None) }),
                |_| Ok(()),
            ).await;
            assert_eq!(sent.get(), usize::from(!late));
            assert_eq!(result.is_ok(), !late);
            assert!(g.history.resume(&req, uid).is_none());
        }
    }

    #[test]
    fn native_channel_accepts_inline_images_and_rejects_links() {
        let gateway = fake_gateway("http://127.0.0.1:1");
        let inline = json!([{"role":"user","content":[
            {"type":"text","text":"看图"},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG}")}}
        ]}]);
        assert!(gateway.native_task_available(inline.as_array().unwrap()));
        let link = json!([{"role":"user","content":[
            {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
        ]}]);
        assert!(!gateway.native_task_available(link.as_array().unwrap()), "remote link stays on Raw Chat");
        let text_only = json!([{"role":"user","content":"hi"}]);
        assert!(gateway.native_task_available(text_only.as_array().unwrap()));
    }

    #[tokio::test]
    async fn stream_native_v5_uploads_inline_picture_and_sends_image_part() {
        crate::relay::media::clear_upload_cache();
        let (base, seen) = spawn_fake_trae().await;
        let gateway = fake_gateway(&base);
        let messages = json!([
            {"role":"system","content":"你是助手"},
            {"role":"user","content":[
                {"type":"text","text":"这张图是什么颜色？"},
                {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG}")}}
            ]}
        ]);
        let request = NativeRequest {
            requested_model: "deepseek-v4.1-flash-1214".into(),
            messages: messages.as_array().unwrap().clone(),
            tools: Vec::new(),
            choice: None,
            effort: Effort::Auto,
            session_seed: "seed-img-1".into(),
        };
        let (response, _timing, _receipt) = gateway.stream_native_v5(&request, &cred()).await.unwrap();
        assert_eq!(response.status().as_u16(), 200);

        // Upload ran as the sending account, against the billing host.
        let asks = seen.upload_bodies.lock().unwrap().clone();
        let paths: Vec<&str> = asks.iter().map(|(p, _, _)| p.as_str()).collect();
        assert_eq!(paths, vec![
            "/api/ide/v1/get_resource_upload_url",
            "/api/ide/v1/commit_resource_upload_result"
        ]);
        assert_eq!(header(&asks[0].2, "authorization"), "Cloud-IDE-JWT tok-account-1");
        let ticket_body: Value = serde_json::from_str(&asks[0].1).unwrap();
        assert_eq!(ticket_body["biz_type"], "image");
        assert!(ticket_body["targets"][0].as_str().unwrap().ends_with(".png"));
        // The PUT went up with the store key and the decoded picture bytes.
        let puts = seen.puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].1, "store-key-e2e");
        assert_eq!(puts[0].3, "image/png");
        let expected = crate::relay::media::parse_data_url(&format!("data:image/png;base64,{PNG}")).unwrap();
        assert_eq!(puts[0].4, expected.data);
        assert_eq!(puts[0].2, crate::relay::media::crc32_header(&expected.data));

        // What the gateway received: one text part with the [Image #1]
        // placeholder, then one image part naming the uploaded id.
        let sent = seen.v5_messages.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        let parts = sent[0].as_array().unwrap();
        assert_eq!(parts.len(), 2, "text part + image part");
        assert_eq!(parts[0]["type"], "text");
        let text = parts[0]["text_content"].as_str().unwrap();
        assert!(text.contains("这张图是什么颜色？"));
        assert!(text.contains("[Image #1]"));
        assert!(!text.contains("iVBORw0KGgo"), "base64 never travels inline on v5");
        assert_eq!(parts[1]["type"], "image");
        assert_eq!(parts[1]["image_id"], "rid-pic-1");
        crate::relay::media::clear_upload_cache();
    }

    #[tokio::test]
    async fn stream_native_v5_sends_text_only_when_the_picture_cannot_be_uploaded() {
        crate::relay::media::clear_upload_cache();
        // A server whose upload URL endpoint refuses: the turn still goes out
        // as text, and the prompt marks the picture as unseen.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let seen_messages: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = seen_messages.clone();
        let app = {
            use axum::routing::post;
            use axum::Router;
            let captured = captured.clone();
            Router::new()
                .route("/api/ide/v1/get_resource_upload_url", post(|| async {
                    (axum::http::StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message":"storage down"})))
                }))
                .route(crate::relay::agent_v5::V5_PATH, post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let captured = captured.clone();
                    async move {
                        let root = crate::relay::agent_native::reveal_root_key().unwrap();
                        let sealed = crate::relay::agent_native::SealedRequest {
                            body: String::from_utf8(body.to_vec()).unwrap(),
                            pin: headers.get("x-request-pin").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(),
                            at: headers.get("x-requested-at").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(),
                            at_ms: String::new(),
                        };
                        let plain = crate::relay::agent_native::unseal_with(&sealed, &root).unwrap();
                        let parsed: Value = serde_json::from_str(&plain).unwrap();
                        captured.lock().unwrap().push(parsed["input"]["user_message"]["messages"].clone());
                        axum::http::Response::builder()
                            .status(200)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(concat!(
                                "event: output_text_delta\ndata: {\"delta\":\"ok\"}\n\n",
                                "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"stop\"}\n\n"
                            )))
                            .unwrap()
                    }
                }))
        };
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let gateway = fake_gateway(&base);
        let messages = vec![json!({"role":"user","content":[
            {"type":"text","text":"看看"},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG}")}}
        ]})];
        let request = NativeRequest {
            requested_model: "deepseek-v4.1-flash-1214".into(),
            messages,
            tools: Vec::new(),
            choice: None,
            effort: Effort::Auto,
            session_seed: "seed-img-2".into(),
        };
        let (response, _, _) = gateway.stream_native_v5(&request, &cred()).await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let sent = seen_messages.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        let parts = sent[0].as_array().unwrap();
        assert_eq!(parts.len(), 1, "no image part when the upload was refused");
        let text = parts[0]["text_content"].as_str().unwrap();
        assert!(text.contains("看看"));
        assert!(text.contains(crate::relay::media::UNSEEN_IMAGE_MARKER));
        crate::relay::media::clear_upload_cache();
    }
}

#[cfg(test)]
mod device_identity_tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    const VDEV_ID: &str = "6601568540728640";
    const VDEV_MACHINE: &str = "7eec13fce5d4d9d8754ac65b2f0633d716208042673e9108557b3ff55688d8ad";

    fn vdev_identity() -> DeviceIdentity {
        DeviceIdentity {
            device_id: VDEV_ID.into(),
            machine_id: VDEV_MACHINE.into(),
            brand: "83NN".into(),
            cpu: "Intel(R) Core(TM) i7-14650HX".into(),
            device_type: "windows".into(),
            os_version: "Windows 11".into(),
        }
    }

    /// Resolver returning the virtual device for `uid-a` and nothing for others.
    struct OneDevice {
        uid: String,
        identity: DeviceIdentity,
    }
    impl DeviceResolver for OneDevice {
        fn identity_for<'a>(
            &'a self,
            uid: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<DeviceIdentity>> + Send + 'a>>
        {
            Box::pin(async move {
                (uid == self.uid).then(|| self.identity.clone())
            })
        }
    }

    fn gateway_with(base: &str, resolver: Arc<dyn DeviceResolver>) -> Gateway {
        let gateway = Gateway::new(GatewayConfig {
            base_url: base.to_string(),
            ide_version: "test".into(),
            ide_version_code: "test".into(),
            solo_version: "test".into(),
            device_brand: "83DG".into(),
            device_id: "9999000011112222".into(),
            machine_id: "machine-test".into(),
            lscbd_aid: "787976".into(),
            context_profile: ContextProfile::Max,
            native_task_url: Some(base.to_string()),
            native_enabled: true,
        });
        gateway.set_device_resolver(resolver);
        gateway
    }

    fn cred(uid: &str) -> auth::Credential {
        auth::Credential {
            token: "tok-account-1".into(),
            user_id: uid.into(),
            ..auth::Credential::default()
        }
    }

    struct Seen {
        base: String,
        v5_headers: Mutex<Vec<Vec<(String, String)>>>,
        upload_headers: Mutex<Vec<Vec<(String, String)>>>,
        catalog_headers: Mutex<Vec<Vec<(String, String)>>>,
        raw_headers: Mutex<Vec<Vec<(String, String)>>>,
        calls: AtomicUsize,
    }

    fn pairs(headers: &axum::http::HeaderMap) -> Vec<(String, String)> {
        headers
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
            .collect()
    }

    fn header(pairs: &[(String, String)], name: &str) -> String {
        pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    async fn spawn() -> (String, Arc<Seen>) {
        use axum::extract::State;
        use axum::http::HeaderMap;
        use axum::routing::post;
        use axum::Router;

        async fn v5(
            State(seen): State<Arc<Seen>>,
            headers: HeaderMap,
            _body: axum::body::Bytes,
        ) -> axum::response::Response {
            seen.v5_headers.lock().unwrap().push(pairs(&headers));
            let wire = concat!(
                "event: output_text_delta\ndata: {\"delta\":\"ok\"}\n\n",
                "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"stop\"}\n\n"
            );
            axum::http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from(wire))
                .unwrap()
        }
        async fn upload(
            State(seen): State<Arc<Seen>>,
            headers: HeaderMap,
            axum::Json(body): axum::Json<Value>,
        ) -> axum::Json<Value> {
            seen.upload_headers.lock().unwrap().push(pairs(&headers));
            if body["targets"].is_array() {
                axum::Json(json!({
                    "session_key": "sk",
                    "upload_hosts": [seen.base],
                    "store_infos": [{"auth": "store-key", "store_uri": "bucket/x.png"}]
                }))
            } else {
                axum::Json(json!({"code": 0, "data": {"override_resource_id": "rid-1"}}))
            }
        }
        async fn catalog(
            State(seen): State<Arc<Seen>>,
            headers: HeaderMap,
            _body: axum::body::Bytes,
        ) -> axum::Json<Value> {
            seen.catalog_headers.lock().unwrap().push(pairs(&headers));
            axum::Json(json!({"config_info_list": []}))
        }
        async fn raw(
            State(seen): State<Arc<Seen>>,
            headers: HeaderMap,
            _body: axum::body::Bytes,
        ) -> axum::response::Response {
            seen.raw_headers.lock().unwrap().push(pairs(&headers));
            axum::http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from("data: [DONE]\n\n"))
                .unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let seen = Arc::new(Seen {
            base: base.clone(),
            v5_headers: Mutex::new(Vec::new()),
            upload_headers: Mutex::new(Vec::new()),
            catalog_headers: Mutex::new(Vec::new()),
            raw_headers: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        });
        async fn put_pic() -> &'static str {
            "OK"
        }
        let app = Router::new()
            .route(crate::relay::agent_v5::V5_PATH, post(v5))
            .route("/api/ide/v1/get_resource_upload_url", post(upload))
            .route("/api/ide/v1/commit_resource_upload_result", post(upload))
            .route("/bucket/x.png", axum::routing::put(put_pic))
            .route(CATALOG_PATH, post(catalog))
            .route(CHAT_PATH, post(raw))
            .with_state(seen.clone());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, seen)
    }

    #[tokio::test]
    async fn native_v5_and_upload_use_the_accounts_bound_device_identity() {
        crate::relay::media::clear_upload_cache();
        let (base, seen) = spawn().await;
        let gateway = gateway_with(
            &base,
            Arc::new(OneDevice {
                uid: "uid-a".into(),
                identity: vdev_identity(),
            }),
        );
        let request = NativeRequest {
            requested_model: "deepseek-v4.1-flash-1214".into(),
            messages: vec![json!({"role":"user","content":[
                {"type":"text","text":"看图"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}}
            ]})],
            tools: Vec::new(),
            choice: None,
            effort: Effort::Auto,
            session_seed: "seed-device".into(),
        };
        let (resp, _timing, _receipt) = gateway.stream_native_v5(&request, &cred("uid-a")).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);

        // v5 generate headers carry the virtual device identity, not the host's.
        let v5 = seen.v5_headers.lock().unwrap().clone();
        assert_eq!(v5.len(), 1);
        let device_ids: Vec<&(String, String)> = v5[0]
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("x-device-id"))
            .collect();
        assert_eq!(device_ids.len(), 1, "x-device-id must be sent exactly once: {device_ids:?}");
        assert_eq!(header(&v5[0], "x-ide-version"), "test");
        assert_eq!(header(&v5[0], "x-app-version"), crate::relay::agent_v5::V5_VERSION);
        assert_eq!(header(&v5[0], "x-device-id"), VDEV_ID);
        assert_eq!(header(&v5[0], "x-machine-id"), VDEV_MACHINE);
        assert_eq!(header(&v5[0], "x-device-brand"), "83NN");
        assert_eq!(header(&v5[0], "x-device-cpu"), "Intel(R) Core(TM) i7-14650HX");
        assert_eq!(header(&v5[0], "x-device-type"), "windows");
        assert_eq!(header(&v5[0], "x-os-version"), "Windows 11");
        // The image upload runs as the same account and the same device.
        let uploads = seen.upload_headers.lock().unwrap().clone();
        assert_eq!(uploads.len(), 2, "ask + commit");
        for headers in &uploads {
            assert_eq!(header(headers, "x-device-id"), VDEV_ID);
            assert_eq!(header(headers, "x-machine-id"), VDEV_MACHINE);
            assert_eq!(header(headers, "x-device-brand"), "83NN");
            assert_eq!(header(headers, "x-device-type"), "windows");
            assert_eq!(header(headers, "x-os-version"), "Windows 11");
        }
        crate::relay::media::clear_upload_cache();
    }

    #[tokio::test]
    async fn other_accounts_and_unbound_accounts_keep_the_host_identity() {
        let (base, seen) = spawn().await;
        let gateway = gateway_with(
            &base,
            Arc::new(OneDevice {
                uid: "uid-a".into(),
                identity: vdev_identity(),
            }),
        );
        // uid-b has no device bound: host identity from the gateway config.
        gateway.fetch_catalog("tok", "uid-b", "chat_v3").await.unwrap();
        let headers = seen.catalog_headers.lock().unwrap().clone();
        assert_eq!(headers.len(), 1);
        assert_eq!(header(&headers[0], "x-device-id"), "9999000011112222");
        assert_eq!(header(&headers[0], "x-machine-id"), "machine-test");
        // uid-a: the bound device identity.
        gateway.fetch_catalog("tok", "uid-a", "chat_v3").await.unwrap();
        let headers = seen.catalog_headers.lock().unwrap().clone();
        assert_eq!(headers.len(), 2);
        assert_eq!(header(&headers[1], "x-device-id"), VDEV_ID);
        assert_eq!(header(&headers[1], "x-machine-id"), VDEV_MACHINE);
    }

    #[tokio::test]
    async fn raw_chat_presents_the_bound_device_identity() {
        let (base, seen) = spawn().await;
        let gateway = gateway_with(
            &base,
            Arc::new(OneDevice {
                uid: "uid-a".into(),
                identity: vdev_identity(),
            }),
        );
        let _ = gateway
            .stream_chat(json!({"messages": []}), "tok", "uid-a")
            .await
            .unwrap();
        let headers = seen.raw_headers.lock().unwrap().clone();
        assert_eq!(headers.len(), 1);
        assert_eq!(header(&headers[0], "x-device-id"), VDEV_ID);
        assert_eq!(header(&headers[0], "x-machine-id"), VDEV_MACHINE);
        assert_eq!(header(&headers[0], "x-device-brand"), "83NN");
        assert_eq!(header(&headers[0], "x-os-version"), "Windows 11");
    }

    #[tokio::test]
    async fn without_a_resolver_the_host_identity_is_kept() {
        let (base, seen) = spawn().await;
        let gateway = gateway_with(&base, Arc::new(OneDevice { uid: String::new(), identity: vdev_identity() }));
        let identity = gateway.device_identity("uid-z").await;
        assert_eq!(identity.device_id, "9999000011112222");
        assert_eq!(identity.machine_id, "machine-test");
        gateway.fetch_catalog("tok", "uid-z", "chat_v3").await.unwrap();
        let headers = seen.catalog_headers.lock().unwrap().clone();
        assert_eq!(header(&headers[0], "x-device-id"), "9999000011112222");
    }
}
