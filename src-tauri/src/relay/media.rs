//! Trae CN multimodal image upload.
//!
//! The native v5 channel (`/api/agent/v5/generate`) and the agent task do not
//! take inline images: the picture is first stored with Trae's own three-step
//! upload and the native user message names the resulting `image_id` in a
//! `{ "type": "image", "image_id": ... }` part. Raw Chat accepted `image_url`
//! inline, but the gateway has refused that route with a rate-limit error for
//! every account, so pictures ride the same upload as the desktop client.
//!
//! 1. `POST {billing}/api/ide/v1/get_resource_upload_url`
//!    `{ "targets": ["<uuid>.<ext>"], "biz_type": "image" }`
//!    → `{ session_key, store_infos: [{ auth, store_uri, ... }], upload_hosts }`
//! 2. `PUT https://{upload_host}/{store_uri}` with the store's own host key
//!    (`Authorization: <auth>`), the picture bytes, `Content-Type: <mime>` and
//!    `Content-CRC32: %08x` (the zlib CRC-32, zero padded to 8 hex digits).
//! 3. `POST {billing}/api/ide/v1/commit_resource_upload_result`
//!    `{ oids: [store_uri], success_oids: [store_uri], session_key, biz_type: "image" }`
//!    A commit failure does not undo the PUT; the id falls back to the store
//!    URI (or an `override_resource_id` when the answer names one).
//!
//! The store's host takes the picture with the key Trae issued for it, never
//! the account token. Uploads are cached per `(uid, sha256(bytes))` so an
//! image that is re-sent with every tool call of a turn goes up once.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};

use super::agent_v5;
use super::ApiError;

/// Response codes that mean the upload endpoints themselves refused the
/// caller (not a transient network failure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// The upload was refused by the account's own credentials / quota; the
    /// caller may still retry on another account after switching.
    Rejected { status: u16, message: String },
    /// A transport or malformed-answer failure.
    Transport(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected { status, message } => write!(f, "Trae 图片上传被拒绝（HTTP {status}）：{message}"),
            Self::Transport(message) => write!(f, "Trae 图片上传失败：{message}"),
        }
    }
}

impl std::error::Error for MediaError {}

impl From<MediaError> for ApiError {
    fn from(e: MediaError) -> Self {
        match e {
            MediaError::Rejected { status, message } => {
                // Preserve a 413/429 style status so the caller can tell a
                // refused upload from a relay outage.
                let code = axum::http::StatusCode::from_u16(status)
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
                if code.is_success() || code.is_redirection() {
                    ApiError::upstream(format!("Trae 图片上传被拒绝：{message}"))
                } else {
                    ApiError::new(code, format!("Trae 图片上传被拒绝：{message}"))
                }
            }
            MediaError::Transport(message) => ApiError::upstream(format!("Trae 图片上传失败：{message}")),
        }
    }
}

/// One picture decoded from an OpenAI `image_url` part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    /// SHA-256 of the decoded bytes, lowercase hex: the cache key material.
    pub sha256: String,
    /// MIME type, lowercased (`image/png`, `image/jpeg`, `image/webp`, `image/gif`).
    pub mime: &'static str,
    /// Original bytes exactly as sent.
    pub data: Vec<u8>,
}

/// The MIME kinds the client uploads. Only these four are accepted; the
/// extension in the upload target follows the MIME.
const IMAGE_KINDS: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

fn mime_kind(mime: &str) -> Option<(&'static str, &'static str)> {
    let lowered = mime.trim().to_ascii_lowercase().replace("image/jpg", "image/jpeg");
    IMAGE_KINDS
        .iter()
        .find(|(m, _)| *m == lowered)
        .map(|(m, ext)| (*m, *ext))
}

/// The `data:` URL of one content part, if the part carries an inline image.
/// Filesystem paths, http(s) links and empty payloads are not uploaded; the
/// caller decides how to present those.
pub fn inline_image(part: &Value) -> Option<Value> {
    let url: String = match part.get("type").and_then(Value::as_str) {
        Some("image_url") => {
            let field = part.get("image_url")?;
            field
                .as_str()
                .map(str::to_string)
                .or_else(|| field.get("url")?.as_str().map(str::to_string))?
        }
        Some("input_image") => part.get("image_url").and_then(Value::as_str)?.to_string(),
        Some("image") => {
            let source = part.get("source")?;
            if source.get("type").and_then(Value::as_str) == Some("base64") {
                let mime = source.get("media_type").and_then(Value::as_str).unwrap_or("image/png");
                let data = source.get("data").and_then(Value::as_str)?;
                format!("data:{mime};base64,{data}")
            } else {
                source.get("url").and_then(Value::as_str)?.to_string()
            }
        }
        _ => return None,
    };
    Some(Value::String(url))
}

/// Decode one inline `data:` URL into bytes and MIME. Returns `None` for
/// links, unsupported MIME kinds and empty payloads.
pub fn parse_data_url(url: &str) -> Option<InlineImage> {
    let (mime, payload) = image_payload(url)?;
    decoded_image(mime, payload)
}

fn image_payload(url: &str) -> Option<(&'static str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta.to_ascii_lowercase().ends_with(";base64") {
        return None;
    }
    let mime = meta.trim_end_matches(";base64").trim_end_matches(';');
    let mime = mime.split(';').next().unwrap_or("").trim();
    let (mime, _ext) = mime_kind(mime)?;
    Some((mime, payload))
}

fn decoded_image(mime: &'static str, payload: &str) -> Option<InlineImage> {
    let data = decode_payload(payload)?;
    let digest = <sha2::Sha256 as sha2::Digest>::digest(&data);
    let sha256 = digest.iter().map(|b| format!("{b:02x}")).collect();
    Some(InlineImage { sha256, mime, data })
}

fn decode_payload(payload: &str) -> Option<Vec<u8>> {
    let data = BASE64.decode(payload).or_else(|_| {
        let raw: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        BASE64.decode(raw)
    }).ok()?;
    (!data.is_empty()).then_some(data)
}

/// One image waiting to be sent with a native turn: the original content
/// part index it came from and the decoded bytes. `image_id` is filled by
/// the upload; when it is `None` the prompt keeps a text marker instead.
#[derive(Debug, Clone)]
pub struct PendingImage {
    pub inline: InlineImage,
    pub image_id: Option<String>,
}

/// Extract all inline images from OpenAI-shaped messages in conversation
/// order. User turns and tool/function results can both carry pictures the
/// model is asked about (a Read of a screenshot returns it as a tool result);
/// the client uploads those too. Non-inline links and unsupported MIME kinds
/// are skipped here — `image_situation` decides whether they force Raw Chat.
pub fn collect_inline_images(messages: &[Value]) -> Vec<InlineImage> {
    let mut out: Vec<InlineImage> = Vec::new();
    let mut seen_hash = std::collections::HashSet::new();
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if !matches!(role, "user" | "tool" | "function") {
            continue;
        }
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            let Some(kind) = block.get("type").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(kind, "image" | "image_url" | "input_image") {
                continue;
            }
            let Some(Value::String(url)) = inline_image(block) else {
                continue;
            };
            let Some(image) = parse_data_url(&url) else {
                continue;
            };
            if !seen_hash.insert(image.sha256.clone()) {
                continue;
            }
            out.push(image);
        }
    }
    out
}

/// How pictures in one request affect channel selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSituation {
    /// No image part at all: an ordinary text turn.
    None,
    /// Inline pictures only; every one can be uploaded and sent as a part.
    Uploadable,
    /// At least one picture is a remote link, an unsupported kind or sits in
    /// an assistant/system turn: the native channel cannot carry it as an
    /// upload, so the turn stays on Raw Chat (the previous behaviour).
    Unuploadable,
}

/// Classify the pictures of a request for channel selection.
pub fn image_situation(messages: &[Value]) -> ImageSituation {
    let mut any = false;
    let mut inline_ok = false;
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            let Some(kind) = block.get("type").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(kind, "image" | "image_url" | "input_image") {
                continue;
            }
            any = true;
            if !matches!(role, "user" | "tool" | "function") {
                return ImageSituation::Unuploadable;
            }
            let inline = inline_image(block)
                .and_then(|v| decode_payload(image_payload(v.as_str()?)?.1))
                .is_some();
            if !inline {
                return ImageSituation::Unuploadable;
            }
            inline_ok = true;
        }
    }
    if !any {
        ImageSituation::None
    } else if inline_ok {
        ImageSituation::Uploadable
    } else {
        ImageSituation::Unuploadable
    }
}

/// Message that explains the client could not hand a picture to the model.
pub const IMAGE_LABEL_PREFIX: &str = "[Image #";
/// Stand-in text for a picture the turn could not send (a link, an unsupported
/// kind, or a failed upload). Mirrors the client's wording for a model that
/// takes no images, so the model knows something was there instead of
/// answering as if no screenshot had been attached.
pub const UNSEEN_IMAGE_MARKER: &str = "[an image, which this model can't see]";

// --- cache ------------------------------------------------------------------

struct CachedUpload {
    image_id: String,
    at: Instant,
}

/// Shared upload cache: `(uid, sha256(bytes)) → image_id`. Kept for an hour
/// so a picture re-sent with every tool call of a turn goes up once.
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const CACHE_MAX: usize = 500;

static UPLOAD_CACHE: LazyLock<Mutex<HashMap<String, CachedUpload>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache_key(uid: &str, sha256: &str) -> String {
    format!("{uid}\u{0}{sha256}")
}

fn cache_lookup(uid: &str, sha256: &str) -> Option<String> {
    let mut cache = UPLOAD_CACHE.lock().ok()?;
    let key = cache_key(uid, sha256);
    let fresh = cache.get(&key).filter(|entry| entry.at.elapsed() < CACHE_TTL).map(|entry| entry.image_id.clone());
    if fresh.is_none() {
        cache.remove(&key);
    }
    fresh
}

fn cache_store(uid: &str, sha256: &str, image_id: &str) {
    let Ok(mut cache) = UPLOAD_CACHE.lock() else {
        return;
    };
    if cache.len() >= CACHE_MAX {
        if let Some(oldest) = cache.iter().min_by_key(|(_, entry)| entry.at).map(|(k, _)| k.clone()) {
            cache.remove(&oldest);
        }
    }
    cache.insert(
        cache_key(uid, sha256),
        CachedUpload {
            image_id: image_id.to_string(),
            at: Instant::now(),
        },
    );
}

/// Drop the whole upload cache (tests and account changes).
pub fn clear_upload_cache() {
    if let Ok(mut cache) = UPLOAD_CACHE.lock() {
        cache.clear();
    }
}

/// Drop one account's cached uploads (a sign-out should not leave usable ids
/// for the next account on a shared machine).
pub fn forget_account(uid: &str) {
    if let Ok(mut cache) = UPLOAD_CACHE.lock() {
        let prefix = format!("{uid}\u{0}");
        cache.retain(|key, _| !key.starts_with(&prefix));
    }
}

// --- upload -----------------------------------------------------------------

/// The account identity an upload runs as. The picture must be uploaded by
/// the same account that will send the native turn; a different account's
/// token gets a different store namespace and the turn cannot see the image.
pub struct UploadAccount<'a> {
    pub token: &'a str,
    pub uid: &'a str,
    /// Device identity of the account (its bound pool device), as presented
    /// on v5 model requests.
    pub device: &'a super::gateway::DeviceIdentity,
}

/// Result of the `get_resource_upload_url` step.
#[derive(Debug, Clone)]
pub struct UploadTicket {
    pub store_uri: String,
    pub auth: String,
    pub upload_host: String,
    pub session_key: String,
}

/// Extract the upload ticket from the gateway's answer. The payload may be
/// wrapped in `data`/`result`/`Result` (the gateway has used each envelope).
pub fn parse_upload_ticket(value: &Value) -> Result<UploadTicket, MediaError> {
    let root = unwrap_envelope(value);
    let store = root
        .get("store_infos")
        .and_then(Value::as_array)
        .and_then(|infos| infos.first())
        .ok_or_else(|| MediaError::Transport("上传地址响应缺少 store_infos".into()))?;
    let store_uri = store
        .get("store_uri")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| MediaError::Transport("上传地址响应缺少 store_uri".into()))?
        .to_string();
    let auth = store
        .get("auth")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let host_value = root.get("upload_hosts");
    let upload_host = match host_value {
        Some(Value::Array(list)) => list
            .first()
            .and_then(|v| v.as_str().or_else(|| v.get("host").and_then(Value::as_str)))
            .unwrap_or("")
            .to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    if upload_host.trim().is_empty() {
        return Err(MediaError::Transport("上传地址响应缺少 upload_hosts".into()));
    }
    let session_key = root
        .get("session_key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(UploadTicket { store_uri, auth, upload_host, session_key })
}

/// Peel the gateway's usual envelopes so field lookup works for both the bare
/// payload and `{ code, data: {...} }` / `{ Result: {...} }` wrappers.
fn unwrap_envelope(value: &Value) -> &Value {
    if value.get("store_infos").is_some() || value.get("upload_hosts").is_some() {
        return value;
    }
    for key in ["data", "result", "Result"] {
        if let Some(inner) = value.get(key).filter(|v| v.is_object()) {
            return unwrap_envelope(inner);
        }
    }
    value
}

/// Find `override_resource_id` anywhere in a commit answer (recursively).
fn renamed_id(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            if let Some(id) = map.get("override_resource_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return Some(id.to_string());
            }
            for child in map.values() {
                if let Some(id) = renamed_id(child) {
                    return Some(id);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(renamed_id),
        _ => None,
    }
}

/// `Content-CRC32` uses the same zlib polynomial as `zlib.crc32` in Python and
/// `crc32` in Node: IEEE 802.3, reflected, initial 0xFFFFFFFF, final XOR.
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Hex form required by `Content-CRC32`: 8 lowercase digits, zero padded.
pub fn crc32_header(bytes: &[u8]) -> String {
    format!("{:08x}", crc32_ieee(bytes))
}

/// The URL the picture is PUT to: the host from the ticket, prefixed with
/// `https://` unless it already carries a scheme. The store URI is appended
/// as-is (it is a path-like key, not URL-encoded again).
pub fn put_url(upload_host: &str, store_uri: &str) -> String {
    let host = upload_host.trim().trim_end_matches('/');
    let scheme = if host.starts_with("https://") || host.starts_with("http://") {
        host.to_string()
    } else {
        format!("https://{host}")
    };
    format!("{scheme}/{}", store_uri.trim_start_matches('/'))
}

/// Upload one picture as `account` and return the `image_id` the native turn
/// names. Uses the `/api/ide/v1/get_resource_upload_url` and
/// `/api/ide/v1/commit_resource_upload_result` endpoints on the billing host.
pub async fn upload_image(
    http: &reqwest::Client,
    billing_base: &str,
    account: &UploadAccount<'_>,
    image: &InlineImage,
) -> Result<String, MediaError> {
    let _ext = mime_kind(image.mime).map(|(_, ext)| ext).unwrap_or("png");
    let headers = agent_v5::upload_headers(account.token, account.device);
    let base = billing_base.trim_end_matches('/');

    let ask = |path: String, body: Value| {
        let headers = headers.clone();
        let url = format!("{base}{path}");
        async move {
            let mut request = http.post(&url);
            for (k, v) in &headers {
                request = request.header(k.as_str(), v.as_str());
            }
            let response = request
                .json(&body)
                .send()
                .await
                .map_err(|e| MediaError::Transport(format!("{path} 连接失败：{e}")))?;
            let status = response.status().as_u16();
            let text = response.text().await.unwrap_or_default();
            if status >= 400 {
                return Err(MediaError::Rejected {
                    status,
                    message: format!("{path} 返回 HTTP {status}：{}", snippet(&text)),
                });
            }
            serde_json::from_str::<Value>(&text)
                .map_err(|e| MediaError::Transport(format!("{path} 响应无法解析：{e}（{}）", snippet(&text))))
        }
    };

    let target = format!("{}.{}", uuid::Uuid::new_v4(), _ext);
    let answer = ask(
        "/api/ide/v1/get_resource_upload_url".into(),
        json!({ "targets": [target], "biz_type": "image" }),
    )
    .await?;
    let ticket = parse_upload_ticket(&answer)?;

    let url = put_url(&ticket.upload_host, &ticket.store_uri);
    let put = http
        .put(&url)
        .header("Authorization", ticket.auth.as_str())
        .header("Content-CRC32", crc32_header(&image.data))
        .header("Content-Type", image.mime)
        .body(image.data.clone())
        .send()
        .await
        .map_err(|e| MediaError::Transport(format!("图片 PUT 失败：{e}")))?;
    let status = put.status().as_u16();
    if status >= 400 {
        let text = put.text().await.unwrap_or_default();
        return Err(MediaError::Rejected {
            status,
            message: format!("图片 PUT 返回 HTTP {status}：{}", snippet(&text)),
        });
    }
    drop(put);

    let commit = json!({
        "oids": [ticket.store_uri],
        "success_oids": [ticket.store_uri],
        "session_key": ticket.session_key,
        "biz_type": "image",
    });
    // Commit failing does not undo the PUT; the id falls back below.
    let committed = ask("/api/ide/v1/commit_resource_upload_result".into(), commit).await.ok();
    let image_id = committed
        .as_ref()
        .and_then(renamed_id)
        .or_else(|| renamed_id(&answer))
        .unwrap_or_else(|| ticket.store_uri.clone());
    Ok(image_id)
}

fn snippet(text: &str) -> String {
    text.chars().take(200).collect()
}

/// Collect by digest so completion order never changes the order in the prompt.
pub async fn upload_all(
    http: &reqwest::Client,
    billing_base: &str,
    account: &UploadAccount<'_>,
    images: &[InlineImage],
) -> Result<std::collections::BTreeMap<String, String>, MediaError> {
    let uploads = stream::iter((0..images.len()).map(|index| async move {
        let image = &images[index];
        if let Some(id) = cache_lookup(account.uid, &image.sha256) {
            return Ok((image.sha256.clone(), id));
        }
        let result = upload_image(http, billing_base, account, image).await;
        match result {
            Ok(id) => {
                cache_store(account.uid, &image.sha256, &id);
                super::log::write(&format!(
                    "trae media upload ok uid={} kind={} bytes={} id_len={}",
                    mask_uid(account.uid), image.mime, image.data.len(), id.len()
                ));
                Ok((image.sha256.clone(), id))
            }
            Err(error) => {
                super::log::write(&format!(
                    "trae media upload failed uid={} kind={} bytes={} error={error}",
                    mask_uid(account.uid), image.mime, image.data.len(),
                ));
                Err(error)
            }
        }
    })).buffer_unordered(3);
    futures_util::pin_mut!(uploads);
    let mut ids = std::collections::BTreeMap::new();
    let mut failure = None;
    while let Some(result) = uploads.next().await {
        match result {
            Ok((sha, id)) => { ids.insert(sha, id); }
            Err(error @ MediaError::Rejected { status: 401 | 403 | 429, .. }) => return Err(error),
            Err(error) => { failure.get_or_insert(error); }
        }
    }
    failure.map_or(Ok(ids), Err)
}

/// Log an account id without writing the full uid into the relay log.
pub fn mask_uid(uid: &str) -> String {
    let trimmed = uid.trim();
    if trimmed.len() <= 4 {
        return "****".to_string();
    }
    let keep = &trimmed[..4];
    format!("{keep}…{}", &trimmed[trimmed.len() - 2..])
}

/// Whether the upload failure means the account's sign-in was refused. Only
/// a 401/403 lets the native send with a clean account be switched.
pub fn is_auth_rejection(error: &MediaError) -> bool {
    matches!(error, MediaError::Rejected { status: 401 | 403, .. })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    #[test]
    fn crc32_matches_the_zlib_reference() {
        // zlib.crc32(b"123456789") == 0xCBF43926
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_header(b"123456789"), "cbf43926");
        assert_eq!(crc32_header(&[]), "00000000");
        // Zero padding keeps the header 8 digits for small CRCs.
        assert_eq!(crc32_header(b"a").len(), 8);
    }

    #[test]
    fn put_url_uses_https_unless_scheme_is_given() {
        assert_eq!(
            put_url("tos-cn-beijing.volces.com", "obj/abc.png"),
            "https://tos-cn-beijing.volces.com/obj/abc.png"
        );
        assert_eq!(
            put_url("http://127.0.0.1:9000", "/bucket/key.png"),
            "http://127.0.0.1:9000/bucket/key.png"
        );
        assert_eq!(
            put_url("https://cdn.example.com/", "key.png"),
            "https://cdn.example.com/key.png"
        );
    }

    #[test]
    fn data_url_parsing_accepts_the_four_kinds_and_rejects_others() {
        let png = parse_data_url(&format!("data:image/png;base64,{PNG_1X1}")).unwrap();
        assert_eq!(png.mime, "image/png");
        assert_eq!(png.data.len(), 68);
        assert_eq!(png.sha256.len(), 64);
        // image/jpg is normalized to image/jpeg; case-insensitive.
        assert_eq!(parse_data_url("data:IMAGE/JPG;base64,AAAA").unwrap().mime, "image/jpeg");
        assert_eq!(parse_data_url("data:image/webp;base64,AAAA").unwrap().mime, "image/webp");
        assert_eq!(parse_data_url("data:image/gif;base64,AAAA").unwrap().mime, "image/gif");
        // Unsupported kinds, links and empty payloads are not uploaded.
        assert!(parse_data_url("data:image/bmp;base64,AAAA").is_none());
        assert!(parse_data_url("https://example.com/a.png").is_none());
        assert!(parse_data_url("data:image/png;base64,").is_none());
        assert!(parse_data_url("data:image/png,raw").is_none());
    }

    #[test]
    fn inline_image_reads_openai_and_anthropic_parts() {
        let url = format!("data:image/png;base64,{PNG_1X1}");
        assert_eq!(
            inline_image(&json!({"type":"image_url","image_url":{"url":url}})),
            Some(Value::String(url.clone()))
        );
        assert_eq!(
            inline_image(&json!({"type":"image_url","image_url":url})),
            Some(Value::String(url.clone()))
        );
        assert_eq!(
            inline_image(&json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG_1X1}})),
            Some(Value::String(url))
        );
        assert!(inline_image(&json!({"type":"text","text":"x"})).is_none());
        assert!(inline_image(&json!({"type":"image_url","image_url":{"url":"https://x/y.png"}})).is_some());
    }

    #[test]
    fn collect_inline_images_walks_user_messages_and_dedupes() {
        let a = format!("data:image/png;base64,{PNG_1X1}");
        let b = "data:image/webp;base64,AAAA";
        let c = "data:image/gif;base64,BBBB";
        let messages = vec![
            json!({"role":"system","content":[{"type":"text","text":"sys"}]}),
            json!({"role":"user","content":[{"type":"text","text":"q"},{"type":"image_url","image_url":{"url":a}}]}),
            json!({"role":"assistant","content":"ok"}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":a}},{"type":"image_url","image_url":{"url":b}}]}),
            json!({"role":"tool","content":[{"type":"text","text":"screenshot"},{"type":"image_url","image_url":{"url":b}}]}),
            json!({"role":"tool","content":[{"type":"image_url","image_url":{"url":c}}]}),
        ];
        let images = collect_inline_images(&messages);
        assert_eq!(images.len(), 3, "duplicates collapse; user and tool pictures both collected");
        assert_eq!(images[0].mime, "image/png");
        assert_eq!(images[1].mime, "image/webp");
        assert_eq!(images[2].mime, "image/gif");
    }

    #[test]
    fn image_situation_classifies_inline_user_and_tool_pictures() {
        let png = format!("data:image/png;base64,{PNG_1X1}");
        let none = vec![json!({"role":"user","content":"hi"})];
        assert_eq!(image_situation(&none), ImageSituation::None);
        let user_inline = vec![json!({"role":"user","content":[
            {"type":"image_url","image_url":{"url":png}}
        ]})];
        assert_eq!(image_situation(&user_inline), ImageSituation::Uploadable);
        let tool_inline = vec![
            json!({"role":"assistant","content":"calling"}),
            json!({"role":"tool","content":[{"type":"image_url","image_url":{"url":png}}]}),
        ];
        assert_eq!(image_situation(&tool_inline), ImageSituation::Uploadable);
        let link = vec![json!({"role":"user","content":[
            {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
        ]})];
        assert_eq!(image_situation(&link), ImageSituation::Unuploadable);
        let unsupported = vec![json!({"role":"user","content":[
            {"type":"image_url","image_url":{"url":"data:image/bmp;base64,AAAA"}}
        ]})];
        assert_eq!(image_situation(&unsupported), ImageSituation::Unuploadable);
        let assistant_image = vec![json!({"role":"assistant","content":[
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG_1X1}")}}
        ]})];
        assert_eq!(image_situation(&assistant_image), ImageSituation::Unuploadable);
    }

    #[test]
    fn ticket_parsing_unwraps_envelopes_and_errors_loudly() {
        let bare = json!({
            "session_key": "sk-1",
            "upload_hosts": ["tos.example.com"],
            "store_infos": [{"auth": "ak", "store_uri": "bucket/obj.png"}]
        });
        let ticket = parse_upload_ticket(&bare).unwrap();
        assert_eq!(ticket.store_uri, "bucket/obj.png");
        assert_eq!(ticket.auth, "ak");
        assert_eq!(ticket.upload_host, "tos.example.com");
        assert_eq!(ticket.session_key, "sk-1");

        let wrapped = json!({"code": 0, "data": bare});
        assert_eq!(parse_upload_ticket(&wrapped).unwrap().store_uri, "bucket/obj.png");
        let result_wrapped = json!({"Result": {"data": bare}});
        assert_eq!(parse_upload_ticket(&result_wrapped).unwrap().upload_host, "tos.example.com");

        assert!(matches!(parse_upload_ticket(&json!({"session_key":"x"})), Err(MediaError::Transport(_))));
        assert!(matches!(
            parse_upload_ticket(&json!({"upload_hosts":["h"],"store_infos":[]})),
            Err(MediaError::Transport(_))
        ));
        assert!(matches!(
            parse_upload_ticket(&json!({"upload_hosts":[],"store_infos":[{"store_uri":"u"}]})),
            Err(MediaError::Transport(_))
        ));
    }

    #[test]
    fn commit_answer_override_resource_id_is_found_at_any_depth() {
        assert_eq!(renamed_id(&json!({"override_resource_id": "rid-1"})), Some("rid-1".into()));
        assert_eq!(
            renamed_id(&json!({"data": {"items": [{"store_uri": "x"}, {"override_resource_id": "rid-2"}]}})),
            Some("rid-2".into())
        );
        assert_eq!(renamed_id(&json!({"data": {"success_oids": ["x"]}})), None);
    }

    #[test]
    fn cache_is_scoped_per_account_and_forgets_on_signout() {
        clear_upload_cache();
        cache_store("uid-a", "hash-1", "id-a");
        assert_eq!(cache_lookup("uid-a", "hash-1").as_deref(), Some("id-a"));
        assert_eq!(cache_lookup("uid-b", "hash-1"), None, "another account never reuses the id");
        forget_account("uid-a");
        assert_eq!(cache_lookup("uid-a", "hash-1"), None);
        clear_upload_cache();
    }

    #[test]
    fn mask_uid_never_logs_the_full_id() {
        assert_eq!(mask_uid("123456789012345"), "1234…45");
        assert_eq!(mask_uid("abc"), "****");
    }

    struct UploadSeen {
        barrier: tokio::sync::Barrier,
        host: String,
        asks: Mutex<Vec<(String, String, Vec<(String, String)>)>>,
        puts: Mutex<Vec<(String, String, String, String, Vec<u8>)>>,
    }

    async fn spawn_upload_server(parallel: usize) -> (String, Arc<UploadSeen>) {
        use axum::extract::State;
        use axum::http::HeaderMap;
        use axum::routing::{post, put};
        use axum::Router;

        async fn ask(
            State(seen): State<Arc<UploadSeen>>,
            uri: axum::http::Uri,
            headers: HeaderMap,
            axum::Json(body): axum::Json<Value>,
        ) -> axum::Json<Value> {
            let header_pairs: Vec<(String, String)> = headers
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();
            let path = uri.path().to_string();
            seen.asks.lock().unwrap().push((path.clone(), body.to_string(), header_pairs));
            if path.ends_with("get_resource_upload_url") {
                seen.barrier.wait().await;
                axum::Json(json!({
                    "session_key": "sk-test",
                    "upload_hosts": [seen.host],
                    "store_infos": [{"auth": "store-key", "store_uri": "bucket/obj.png"}]
                }))
            } else {
                axum::Json(json!({"code": 0, "data": {"success_oids": ["bucket/obj.png"]}}))
            }
        }
        async fn put_it(
            State(seen): State<Arc<UploadSeen>>,
            uri: axum::http::Uri,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> &'static str {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let crc = headers.get("content-crc32").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let ctype = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            seen.puts
                .lock()
                .unwrap()
                .push((uri.path().to_string(), auth, crc, ctype, body.to_vec()));
            "OK"
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let seen = Arc::new(UploadSeen {
            barrier: tokio::sync::Barrier::new(parallel),
            // The production host is bare (`tos-cn-beijing.volces.com`), to
            // which put_url adds https://. The fake is plain HTTP, so it
            // advertises the full scheme, which put_url keeps as given.
            host: base.clone(),
            asks: Mutex::new(Vec::new()),
            puts: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/api/ide/v1/get_resource_upload_url", post(ask))
            .route("/api/ide/v1/commit_resource_upload_result", post(ask))
            .route("/bucket/obj.png", put(put_it))
            .with_state(seen.clone());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, seen)
    }

    #[tokio::test]
    async fn uploads_three_pictures_concurrently() {
        let (base, seen) = spawn_upload_server(3).await;
        let http = reqwest::Client::new();
        let device = crate::relay::gateway::DeviceIdentity {
            device_id: "123456789012345".into(),
            machine_id: "machine-64hex".into(),
            brand: "83DG".into(),
            cpu: "Intel".into(),
            device_type: "windows".into(),
            os_version: "Windows 11".into(),
        };
        let account = UploadAccount {
            token: "tok-1",
            uid: "parallel-test",
            device: &device,
        };
        let images = ["AAAA", "AQEB", "AgIC"].map(|payload| {
            parse_data_url(&format!("data:image/png;base64,{payload}")).unwrap()
        });
        let ids = tokio::time::timeout(Duration::from_secs(5),
            upload_all(&http, &base, &account, &images)).await.unwrap().unwrap();
        assert_eq!(ids.len(), 3);
        assert_eq!(seen.puts.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn upload_walks_three_steps_with_the_store_key_and_crc32() {
        clear_upload_cache();
        let (base, seen) = spawn_upload_server(1).await;
        let http = reqwest::Client::new();
        let device = crate::relay::gateway::DeviceIdentity {
            device_id: "123456789012345".into(),
            machine_id: "machine-64hex".into(),
            brand: "83DG".into(),
            cpu: "Intel".into(),
            device_type: "windows".into(),
            os_version: "Windows 11".into(),
        };
        let account = UploadAccount {
            token: "tok-1",
            uid: "uid-1",
            device: &device,
        };
        let image = parse_data_url(&format!("data:image/png;base64,{PNG_1X1}")).unwrap();
        let id = upload_image(&http, &base, &account, &image).await.unwrap();
        assert_eq!(id, "bucket/obj.png", "no override_resource_id → store_uri");

        let asks = seen.asks.lock().unwrap().clone();
        assert_eq!(asks.len(), 2, "get_resource_upload_url then commit_resource_upload_result");
        // Step 1: upload URL request body and account headers.
        let (path1, body1, headers1) = &asks[0];
        assert_eq!(path1, "/api/ide/v1/get_resource_upload_url");
        let b1: Value = serde_json::from_str(body1).unwrap();
        assert_eq!(b1["biz_type"], "image");
        let target = b1["targets"][0].as_str().unwrap();
        assert!(target.ends_with(".png"), "target keeps the mime extension: {target}");
        assert_eq!(target.matches('.').count(), 1);
        let header = |pairs: &[(String, String)], name: &str| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert_eq!(header(headers1, "authorization"), "Cloud-IDE-JWT tok-1");
        assert_eq!(header(headers1, "x-ide-token"), "tok-1");
        assert_eq!(header(headers1, "x-device-id"), "123456789012345");
        assert_eq!(header(headers1, "x-machine-id"), "machine-64hex");
        assert_eq!(header(headers1, "x-app-id"), super::super::agent_native::NATIVE_APP_ID);
        assert!(header(headers1, "x-request-pin").is_empty(), "plain JSON calls carry no pin");
        assert_eq!(header(headers1, "accept"), "application/json");

        // Step 2: the PUT goes to the given host with the store's own key, the
        // picture bytes untouched, zlib CRC-32 and the picture's mime.
        let puts = seen.puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1);
        let (put_path, put_auth, put_crc, put_type, put_body) = &puts[0];
        assert_eq!(put_path, "/bucket/obj.png");
        assert_eq!(put_auth, "store-key", "PUT uses the store key, never the account token");
        assert_eq!(put_type, "image/png");
        assert_eq!(put_body, &image.data, "bytes go up untouched");
        assert_eq!(put_crc, &crc32_header(&image.data));

        // Step 3: commit names the same oid in both lists plus the session key.
        let (path3, body3, headers3) = &asks[1];
        assert_eq!(path3, "/api/ide/v1/commit_resource_upload_result");
        let b3: Value = serde_json::from_str(body3).unwrap();
        assert_eq!(b3["oids"], json!(["bucket/obj.png"]));
        assert_eq!(b3["success_oids"], json!(["bucket/obj.png"]));
        assert_eq!(b3["session_key"], "sk-test");
        assert_eq!(b3["biz_type"], "image");
        assert_eq!(header(headers3, "authorization"), "Cloud-IDE-JWT tok-1");
        clear_upload_cache();
    }
}
