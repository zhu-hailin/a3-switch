//! Trae CN OAuth login loop (authorization code + PKCE) that registers a
//! chosen device identity with the service at login time.
//!
//! The installed Trae CN client tells the server which device the account is
//! logging in from: the device id and machine id appear both in the
//! `/authorization` URL and in the `DeviceInfo` block of the
//! `POST /trae/api/v3/oauth/ExchangeToken` body, and the pair must match. The
//! server then binds the account to that device, and the daily check-in
//! (`checkin_credits/claim`) only accepts the device registered at login —
//! any other `x-device-id` is answered `9074` ("too many users").
//!
//! This module mirrors that official loop so a pool account can be logged in
//! under one of A3's virtual device identities. It never reads or writes the
//! Trae CN client's storage: the resulting credential chain (token + refresh
//! token) is an independent one.
//!
//! Steps (all against the CN public endpoints):
//!   1. build `https://www.trae.cn/authorization?...` with `device_id`,
//!      `x_device_id`, `machine_id`, `x_machine_id` and the device profile
//!      taken from the chosen identity, plus PKCE S256 and the local callback;
//!   2. the user signs in inside the system browser; the authorization page
//!      calls back `http://127.0.0.1:<port>/authorize?authCodeInfo=...`;
//!   3. `POST https://api.trae.cn/trae/api/v3/oauth/ExchangeToken` with
//!      `{ClientID, AuthCode, CodeVerifier, DeviceInfo, IDEVersion}`;
//!   4. `POST https://api.trae.cn/cloudide/api/v3/trae/GetUserInfo` with the
//!      new token to learn the account's uid and screen name.

use super::auth;
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

/// Trae CN web console that hosts the authorization page.
pub const LOGIN_CONSOLE: &str = "https://www.trae.cn";
/// Host that exchanges an authorization code for tokens.
pub const LOGIN_EXCHANGE_HOST: &str = "https://api.trae.cn";
/// Public OAuth client id of the Trae CN desktop client.
pub const LOGIN_CLIENT_ID: &str = "ono9krqynydwx5";
/// IDE version string the client sends as `x_app_version` / `IDEVersion`.
pub const LOGIN_APP_VERSION: &str = "3.4.38";
/// `plugin_version` query value observed from the 3.4.38 desktop client.
pub const LOGIN_PLUGIN_VERSION: &str = "2.3.119685";
/// How long a login attempt waits for the browser callback.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// A device identity as presented to the authorization endpoint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoginIdentity {
    /// 16-digit numeric device id (`x-device-id` / `DeviceInfo.DeviceID`).
    pub device_id: String,
    /// Machine id (`machine_id` / `DeviceInfo.MachineID`).
    pub machine_id: String,
    /// Device model string (`x_device_brand` / `DeviceModel`).
    pub device_model: String,
    /// `windows` / `macos` (`x_device_type` / `OSInfo`).
    pub device_type: String,
    /// `Windows 11` / `macOS 15.2` (`x_os_version` / `OSVersion`).
    pub os_version: String,
    /// Display name of the device (`DeviceInfo.DeviceName`).
    pub device_name: String,
    /// Brand of the machine (`DeviceInfo.DeviceBrand`).
    pub device_brand: String,
    /// CPU description (`DeviceInfo.DeviceCPU`).
    pub device_cpu: String,
    /// `IDE_PC` for the desktop client.
    pub platform_code: String,
}

impl LoginIdentity {
    /// Build the identity for a virtual-device pool entry: its generated
    /// 16-digit id and profile, with the host's `machineid` file as the
    /// machine id so the identity stays stable across logins.
    pub fn for_profile(
        device_id: &str,
        device_type: &str,
        os_version: &str,
        device_name: &str,
    ) -> Self {
        let windows = !device_type.eq_ignore_ascii_case("macos");
        Self {
            device_id: device_id.trim().to_string(),
            machine_id: host_machine_id(),
            device_model: if windows { "83NN" } else { "Mac14,7" }.to_string(),
            device_type: if windows { "windows" } else { "macos" }.to_string(),
            os_version: os_version.to_string(),
            device_name: device_name.trim().to_string(),
            device_brand: if windows { "LENOVO" } else { "Apple" }.to_string(),
            device_cpu: if windows {
                "Intel(R) Core(TM) i7-14650HX".to_string()
            } else {
                "Apple M2".to_string()
            },
            platform_code: "IDE_PC".to_string(),
        }
    }

    /// Build the identity of the host machine itself: its real registered
    /// device id and machine id, as the installed client would present them.
    pub fn for_host_machine() -> Self {
        Self {
            device_id: auth::read_device_id(),
            machine_id: host_machine_id(),
            device_model: "83NN".to_string(),
            device_type: "windows".to_string(),
            os_version: "Windows 11".to_string(),
            device_name: host_display_name(),
            device_brand: "LENOVO".to_string(),
            device_cpu: "Intel(R) Core(TM) i7-14650HX".to_string(),
            platform_code: "IDE_PC".to_string(),
        }
    }
}

/// Host machine id: the client's `machineid` file when present, otherwise a
/// stable per-process random value.
pub fn host_machine_id() -> String {
    let detected = auth::read_machine_id();
    if !detected.trim().is_empty() {
        return detected.trim().to_string();
    }
    uuid::Uuid::new_v4().simple().to_string()
}

/// Display name for the host device (Windows user name or host name).
pub fn host_display_name() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("COMPUTERNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "PC".to_string())
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// PKCE S256 pair: 48 random bytes as base64url verifier, its SHA-256 digest
/// as base64url challenge (matching the client's `randomBytes(48)` scheme).
pub fn pkce_pair() -> (String, String) {
    let mut raw = [0u8; 48];
    auth::fill_random(&mut raw);
    let verifier = b64url(&raw);
    let challenge = b64url(&<sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// A fresh P-256 device key pair in PKCS#8. The public key is sent in
/// `DeviceInfo.DevicePublicKey`; the private key signs `DeviceProof` when the
/// token is refreshed later.
#[derive(Clone, Debug)]
pub struct DeviceKey {
    pkcs8: Vec<u8>,
    public_key: Vec<u8>,
}

impl DeviceKey {
    /// Generate a new P-256 key pair.
    pub fn generate() -> Result<Self, String> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| "生成设备密钥失败".to_string())?;
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                .map_err(|_| "读取设备密钥失败".to_string())?;
        Ok(Self {
            pkcs8: pkcs8.as_ref().to_vec(),
            public_key: pair.public_key().as_ref().to_vec(),
        })
    }

    /// Public key as an SPKI PEM (`-----BEGIN PUBLIC KEY-----`), the shape the
    /// official client sends in `DeviceInfo.DevicePublicKey`.
    pub fn public_pem(&self) -> String {
        spki_pem(&self.public_key)
    }

    /// PKCS#8 DER bytes, base64 — persisted with the account so refresh can
    /// rebuild the same signing key.
    pub fn pkcs8_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.pkcs8)
    }

    /// Rebuild from persisted PKCS#8 base64 and public key bytes.
    pub fn from_stored(pkcs8_base64: &str, public_key_base64: &str) -> Option<Self> {
        let pkcs8 = base64::engine::general_purpose::STANDARD
            .decode(pkcs8_base64.trim())
            .ok()?;
        let public_key = base64::engine::general_purpose::STANDARD
            .decode(public_key_base64.trim())
            .ok()?;
        Some(Self {
            pkcs8,
            public_key,
        })
    }

    /// Sign `message` (SHA-256 ECDSA, ASN.1 DER) and return base64.
    pub fn sign_base64(&self, message: &[u8]) -> Result<String, String> {
        let rng = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.pkcs8, &rng)
            .map_err(|_| "设备密钥不可用".to_string())?;
        let sig = pair
            .sign(&rng, message)
            .map_err(|_| "设备签名失败".to_string())?;
        Ok(base64::engine::general_purpose::STANDARD.encode(sig.as_ref()))
    }

    /// Uncompressed public point (65 bytes starting with 0x04).
    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }
}

/// Wrap an uncompressed P-256 point (0x04 || X || Y) in an SPKI PEM.
pub fn spki_pem(public_key: &[u8]) -> String {
    // SubjectPublicKeyInfo ::= SEQUENCE {
    //   algorithm  SEQUENCE { id-ecPublicKey, prime256v1 },
    //   subjectPublicKey BIT STRING (0x00 || point) }
    const ALG: [u8; 21] = [
        0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
        0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
    ];
    let mut bit = Vec::with_capacity(public_key.len() + 1);
    bit.push(0x00);
    bit.extend_from_slice(public_key);
    let mut content = Vec::with_capacity(ALG.len() + 2 + bit.len());
    content.extend_from_slice(&ALG);
    content.push(0x03);
    content.push(bit.len() as u8);
    content.extend_from_slice(&bit);
    // Content length (89 for an uncompressed P-256 point) fits the short DER
    // length form the official client's SPKI PEM uses: 30 59 30 13 ...
    let mut spki = Vec::with_capacity(content.len() + 2);
    spki.push(0x30);
    spki.push(content.len() as u8);
    spki.extend_from_slice(&content);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&spki);
    let mut pem = String::from("-----BEGIN PUBLIC KEY-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        pem.push('\n');
    }
    pem.push_str("-----END PUBLIC KEY-----\n");
    pem
}

/// `DeviceInfo` block for `ExchangeToken`. Every field is what the installed
/// 3.4.38 client sends; `device_id` / `machine_id` must equal the values that
/// went into the authorization URL.
pub fn device_info(identity: &LoginIdentity, public_pem: &str) -> Value {
    json!({
        "DeviceID": identity.device_id,
        "MachineID": identity.machine_id,
        "PlatformCode": identity.platform_code,
        "DeviceType": "PC",
        "DeviceName": identity.device_name,
        "DeviceModel": identity.device_model,
        "ClientVersion": LOGIN_APP_VERSION,
        "DevicePublicKey": public_pem,
        "DeviceBrand": identity.device_brand,
        "DeviceCPU": identity.device_cpu,
        "OSInfo": identity.device_type,
        "OSVersion": identity.os_version,
    })
}

/// Build the authorization URL the Trae CN desktop client opens.
pub fn authorize_url(
    identity: &LoginIdentity,
    callback_url: &str,
    trace_id: &str,
    code_challenge: &str,
) -> String {
    format!(
        "{LOGIN_CONSOLE}/authorization?login_version=1&auth_from=trae&login_channel=native_ide\
&plugin_version={plugin}&auth_type=local&client_id={client}&redirect=0&login_trace_id={trace}\
&auth_callback_url={callback}&machine_id={machine}&device_id={device}\
&x_device_id={device}&x_machine_id={machine}&x_device_brand={brand}&x_device_type={kind}\
&x_os_version={os}&x_env=&x_app_version={app}&x_app_type=stable&code_challenge={challenge}\
&code_challenge_method=S256&doubao_passport=1&loginScope=toc&channel_name=common",
        plugin = LOGIN_PLUGIN_VERSION,
        client = LOGIN_CLIENT_ID,
        trace = urlencode(trace_id),
        callback = urlencode(callback_url),
        machine = urlencode(&identity.machine_id),
        device = urlencode(&identity.device_id),
        brand = urlencode(&identity.device_model),
        kind = urlencode(&identity.device_type),
        os = urlencode(&identity.os_version),
        app = LOGIN_APP_VERSION,
        challenge = urlencode(code_challenge),
    )
}

/// Percent-encode a query value the way JavaScript's `encodeURIComponent` does.
pub fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*'
            | b'\'' | b'(' | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Decode a percent-encoded query value (`+` becomes a space).
pub fn urldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(decoded) => {
                        out.push(decoded);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `key=value&...` into decoded pairs.
pub fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((urldecode(key), urldecode(value)))
        })
        .collect()
}

/// What the browser delivered to the local callback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallbackParams {
    pub auth_code: String,
    /// `host` reported by the authorization page (usually `https://api.trae.cn`).
    pub host: String,
    /// `loginTraceID` echoed back by the page, when present.
    pub trace_id: String,
    /// Error text when the user refused or the authorization failed.
    pub error: String,
}

impl CallbackParams {
    /// Extract the authorization code and hints from a callback's raw query
    /// string. The page may percent-encode unevenly, so both the raw and
    /// once-decoded forms are considered.
    pub fn from_query(raw_query: &str) -> Self {
        let mut out = CallbackParams::default();
        for (key, value) in parse_query(raw_query) {
            match key.as_str() {
                "authCodeInfo" => {
                    // JSON like {"AuthCode":"...","ExpireAt":...} or plain code.
                    let code = if let Ok(inner) = serde_json::from_str::<Value>(&value) {
                        inner
                            .get("AuthCode")
                            .or_else(|| inner.get("authCode"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    } else {
                        value.clone()
                    };
                    if !code.is_empty() {
                        out.auth_code = code;
                    }
                }
                "code" | "authCode" => {
                    if out.auth_code.is_empty() {
                        out.auth_code = value;
                    }
                }
                "host" => out.host = value,
                "loginTraceID" | "loginTraceId" | "login_trace_id" => out.trace_id = value,
                "error" | "error_code" | "error_msg" | "errorMsg" | "errorMessage" => {
                    if !value.is_empty() {
                        out.error = format!("{key}={value}");
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// Result of the `ExchangeToken` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchanged {
    pub token: String,
    pub refresh_token: String,
    pub refresh_expire_at: Option<i64>,
}

/// Read a value that may sit at the top level or inside a `Result` /
/// `result` / `data` envelope.
fn field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    if let Some(obj) = value.as_object() {
        for name in names {
            if let Some(found) = obj.get(*name) {
                if !found.is_null() && found.as_str() != Some("") {
                    return Some(found);
                }
            }
        }
    }
    for wrapper in ["Result", "result", "data"] {
        if let Some(inner) = value.get(wrapper) {
            if let Some(found) = field(inner, names) {
                return Some(found);
            }
        }
    }
    None
}

fn str_field(value: &Value, names: &[&str]) -> String {
    field(value, names)
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_default()
}

/// Turn an `ExchangeToken` response into the exchanged credentials, or a
/// readable error carrying the upstream code/message.
pub fn parse_exchange_response(body: &Value) -> Result<Exchanged, String> {
    let token = str_field(body, &["Token", "token", "accessToken", "access_token"]);
    if token.is_empty() {
        let code = str_field(body, &["Code", "code"]);
        let meta = field(body, &["ResponseMetadata"]).cloned().unwrap_or(Value::Null);
        let meta_code = meta
            .pointer("/Error/Code")
            .and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .unwrap_or_default();
        let meta_message = meta
            .pointer("/Error/Message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let message = {
            let top = str_field(body, &["Message", "message", "msg", "error"]);
            if top.is_empty() {
                meta_message
            } else {
                top
            }
        };
        let detail = if !code.is_empty() {
            format!("{code} {message}")
        } else if !meta_code.is_empty() {
            format!("{meta_code} {message}")
        } else if !message.is_empty() {
            message
        } else {
            "响应缺少 Token".to_string()
        };
        return Err(format!("Trae 登录换取令牌失败：{}", detail.trim()));
    }
    Ok(Exchanged {
        token,
        refresh_token: str_field(body, &["RefreshToken", "refreshToken", "refresh_token"]),
        refresh_expire_at: field(body, &["RefreshExpireAt", "refreshExpireAt", "refresh_expire_at"])
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_f64().map(|n| n as i64))
                    .or_else(|| v.as_str()?.trim().parse::<i64>().ok())
            }),
    })
}

/// `ExchangeToken` request body for the authorization-code exchange.
pub fn exchange_body(
    identity: &LoginIdentity,
    public_pem: &str,
    auth_code: &str,
    code_verifier: &str,
) -> Value {
    json!({
        "ClientID": LOGIN_CLIENT_ID,
        "AuthCode": auth_code,
        "CodeVerifier": code_verifier,
        "DeviceInfo": device_info(identity, public_pem),
        "IDEVersion": LOGIN_APP_VERSION,
    })
}

/// `DeviceProof` for a refresh-token exchange. The installed client signs
/// `METHOD\nPATH\nClientID\nRefreshToken\nTimestamp\nNonce` with the device's
/// P-256 key and sends `{Signature, Timestamp, Nonce}`.
pub fn device_proof(
    key: &DeviceKey,
    method: &str,
    path: &str,
    client_id: &str,
    refresh_token: &str,
) -> Result<Value, String> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut nonce_bytes = [0u8; 16];
    auth::fill_random(&mut nonce_bytes);
    let nonce: String = nonce_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let payload = format!("{method}\n{path}\n{client_id}\n{refresh_token}\n{timestamp}\n{nonce}");
    let signature = key.sign_base64(payload.as_bytes())?;
    Ok(json!({
        "Signature": signature,
        "Timestamp": timestamp,
        "Nonce": nonce,
    }))
}

/// Only the documented Trae CN exchange hosts are accepted; anything else
/// (e.g. a tampered `host` callback parameter) falls back to the default.
/// Loopback is accepted in test builds so the exchange can be exercised
/// against a local fake server.
pub fn exchange_host(reported: &str) -> String {
    let trimmed = reported.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    #[cfg(test)]
    if lower.starts_with("http://127.0.0.1:") || lower.starts_with("http://localhost:") {
        return trimmed.to_string();
    }
    let allowed = [
        "https://api.trae.cn",
        "https://api.trae.com.cn",
        "https://www.trae.cn",
        "https://api.marscode.cn",
    ];
    if allowed.iter().any(|ok| lower.starts_with(ok)) {
        trimmed.to_string()
    } else {
        LOGIN_EXCHANGE_HOST.to_string()
    }
}

/// One HTTP client for the login and refresh calls.
#[derive(Clone)]
pub struct LoginHttp {
    pub client: reqwest::Client,
}

impl Default for LoginHttp {
    fn default() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
        }
    }
}

impl LoginHttp {
    /// Exchange an authorization code for tokens. `host` is the exchange host
    /// the authorization page reported; only Trae's own CN hosts are honoured.
    pub async fn exchange(
        &self,
        host: &str,
        identity: &LoginIdentity,
        public_pem: &str,
        auth_code: &str,
        code_verifier: &str,
    ) -> Result<Exchanged, String> {
        let host = exchange_host(host);
        let url = format!("{host}/trae/api/v3/oauth/ExchangeToken");
        let body = exchange_body(identity, public_pem, auth_code, code_verifier);
        let response = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("x-cloudide-token", "")
            .header("X-App-Id", super::gateway::APP_ID)
            .header("x-plugin-channel", "icube-ai")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Trae 登录换取令牌失败：{e}"))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| e.to_string())?;
        let parsed: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                return Err(format!(
                    "Trae 登录换取令牌失败：HTTP {} {}",
                    status.as_u16(),
                    text.chars().take(200).collect::<String>()
                ))
            }
        };
        match parse_exchange_response(&parsed) {
            Ok(exchanged) if status.is_success() => Ok(exchanged),
            Ok(_) => Err(format!(
                "Trae 登录换取令牌失败：HTTP {}，响应缺少 Result",
                status.as_u16()
            )),
            // A structured business error (code/message) is more useful than
            // the raw body, whatever the HTTP status is.
            Err(error) => {
                let structured = parsed
                    .pointer("/ResponseMetadata/Error/Code")
                    .is_some()
                    || parsed.get("code").is_some()
                    || parsed.get("message").is_some();
                if structured {
                    Err(error)
                } else {
                    Err(format!(
                        "Trae 登录换取令牌失败：HTTP {} {}",
                        status.as_u16(),
                        text.chars().take(200).collect::<String>()
                    ))
                }
            }
        }
    }

    /// `GetUserInfo` with the freshly issued token.
    pub async fn user_info(&self, host: &str, token: &str) -> Result<Value, String> {
        let host = exchange_host(host);
        let url = format!("{host}/cloudide/api/v3/trae/GetUserInfo");
        let response = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("x-cloudide-token", token)
            .header("X-App-Id", super::gateway::APP_ID)
            .header("x-plugin-channel", "icube-ai")
            .json(&json!({
                "ReqSource": "IDE",
                "IDEVersion": LOGIN_APP_VERSION,
                "GetUIDFusionInfo": true,
            }))
            .send()
            .await
            .map_err(|e| format!("读取 Trae 账号信息失败：{e}"))?;
        let text = response.text().await.map_err(|e| e.to_string())?;
        let parsed: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let info = field(&parsed, &["Result"]).cloned().unwrap_or(Value::Null);
        if info.is_null() || info.as_object().map_or(true, |o| o.is_empty()) {
            return Err(format!(
                "读取 Trae 账号信息失败：{}",
                text.chars().take(200).collect::<String>()
            ));
        }
        Ok(info)
    }
}

/// A finished login attempt: the identity that was registered, the exchanged
/// credential, the profile seen on `GetUserInfo`, and the private key
/// material needed to refresh the token later.
#[derive(Clone, Debug)]
pub struct LoginResult {
    pub identity: LoginIdentity,
    pub credential: auth::Credential,
    pub screen_name: String,
    pub user_info: Value,
    pub key: DeviceKey,
    pub refresh_expire_at: Option<i64>,
}

impl LoginResult {
    /// Build the `TraeLoginSnapshot` the rest of the pool expects (token,
    /// refresh token, host, user, account) so quota reads keep working.
    /// The device binding itself lives on `Credential.device`.
    pub fn snapshot(&self) -> auth::TraeLoginSnapshot {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let record = json!({
            "token": self.credential.token,
            "refreshToken": self.credential.refresh_token,
            "userId": self.credential.user_id,
            "host": self.credential.exchange_host,
            "tokenReleaseAt": now,
            "account": {
                "username": self.screen_name,
                "scope": "marscode",
                "loginScope": "trae",
                "userTag": "cn",
            },
        });
        auth::TraeLoginSnapshot {
            record,
            envelope: None,
        }
    }

    /// The persisted device binding: identity + key pair used at login.
    pub fn login_device(&self, registered_at: &str) -> auth::LoginDevice {
        auth::LoginDevice {
            device_id: self.identity.device_id.clone(),
            machine_id: self.identity.machine_id.clone(),
            device_model: self.identity.device_model.clone(),
            device_type: self.identity.device_type.clone(),
            os_version: self.identity.os_version.clone(),
            device_name: self.identity.device_name.clone(),
            device_brand: self.identity.device_brand.clone(),
            device_cpu: self.identity.device_cpu.clone(),
            platform_code: self.identity.platform_code.clone(),
            public_key: base64::engine::general_purpose::STANDARD.encode(self.key.public_key()),
            private_key: self.key.pkcs8_base64(),
            registered_at: registered_at.to_string(),
        }
    }

    /// The `Credential` to store, with the device binding attached.
    pub fn stored_credential(&self) -> auth::Credential {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut credential = self.credential.clone();
        credential.device = Some(self.login_device(&now));
        credential
    }
}

/// A running login attempt: the local callback listener, the PKCE verifier
/// and the device key pair whose public half goes into the URL and body.
struct Pending {
    identity: LoginIdentity,
    code_verifier: String,
    key: DeviceKey,
    trace_id: String,
    started_at: Instant,
    callback: Option<CallbackParams>,
}

impl Pending {
    /// Whether the callback's `loginTraceID` (when the page echoes it) matches
    /// the trace id this attempt put into the authorization URL. A missing
    /// echo is accepted; a different one is a callback for another attempt.
    fn trace_matches(&self, echoed: &str) -> bool {
        echoed.trim().is_empty() || echoed.trim() == self.trace_id
    }
}

/// Drives one OAuth login at a time: starts the loopback callback listener,
/// waits for the browser redirect, exchanges the code, and loads the account.
pub struct LoginService {
    pub http: LoginHttp,
    inner: Mutex<Option<Arc<PendingState>>>,
}

struct PendingState {
    attempt_id: String,
    pending: Mutex<Pending>,
    /// False once the attempt was superseded or cancelled; the callback
    /// listener task checks it and exits promptly.
    alive: std::sync::atomic::AtomicBool,
}

impl Default for LoginService {
    fn default() -> Self {
        Self {
            http: LoginHttp::default(),
            inner: Mutex::new(None),
        }
    }
}

impl LoginService {
    /// Start a login for `identity` and return the authorization URL. A
    /// previous unfinished attempt is dropped. A background task keeps
    /// serving the loopback callback until one arrives or the attempt ends.
    pub async fn begin(&self, identity: LoginIdentity) -> Result<(String, String), String> {
        if identity.device_id.trim().is_empty() {
            return Err("登录身份缺少 device_id。".into());
        }
        let key = DeviceKey::generate()?;
        let (verifier, challenge) = pkce_pair();
        let trace_id = uuid::Uuid::new_v4().to_string();
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("无法启动本机登录回调监听：{e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let callback_url = format!("http://127.0.0.1:{port}/authorize");
        let url = authorize_url(&identity, &callback_url, &trace_id, &challenge);
        let state = Arc::new(PendingState {
            attempt_id: trace_id.clone(),
            pending: Mutex::new(Pending {
                identity,
                code_verifier: verifier,
                key,
                trace_id: trace_id.clone(),
                started_at: Instant::now(),
                callback: None,
            }),
            alive: std::sync::atomic::AtomicBool::new(true),
        });
        // A superseded attempt stops serving its old callback port.
        if let Some(previous) = self.inner.lock().await.replace(state.clone()) {
            previous.alive.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        tokio::spawn(async move {
            serve_callback(listener, state).await;
        });
        Ok((url, trace_id))
    }

    /// Wait up to `wait` for the callback. Returns `Ok(None)` while the user
    /// is still signing in; `Ok(Some(result))` once the code was exchanged.
    pub async fn poll(&self, attempt_id: &str, wait: Duration) -> Result<Option<LoginResult>, String> {
        let Some(state) = self.inner.lock().await.clone().filter(|s| s.attempt_id == attempt_id) else {
            return Err("没有正在进行的 Trae 登录。".into());
        };
        let deadline = Instant::now() + wait;
        loop {
            let (callback, timed_out) = {
                let guard = state.pending.lock().await;
                (
                    guard.callback.clone(),
                    guard.started_at.elapsed() > LOGIN_TIMEOUT,
                )
            };
            if let Some(callback) = callback {
                return self.finish(&state, callback).await.map(Some);
            }
            if timed_out {
                self.cancel(&state.attempt_id).await;
                return Err("等待 Trae 登录超时，请重新点击登录。".into());
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// Exchange the captured authorization code and resolve the account.
    async fn finish(
        &self,
        state: &Arc<PendingState>,
        callback: CallbackParams,
    ) -> Result<LoginResult, String> {
        let (identity, code_verifier, key) = {
            let guard = state.pending.lock().await;
            (
                guard.identity.clone(),
                guard.code_verifier.clone(),
                guard.key.clone(),
            )
        };
        if callback.auth_code.is_empty() {
            self.cancel(&state.attempt_id).await;
            return Err(if callback.error.is_empty() {
                "Trae 授权回调缺少 AuthCode。".into()
            } else {
                format!("Trae 授权未完成：{}", callback.error)
            });
        }
        let host = exchange_host(&callback.host);
        let public_pem = key.public_pem();
        let exchanged = match self
            .http
            .exchange(&host, &identity, &public_pem, &callback.auth_code, &code_verifier)
            .await
        {
            Ok(exchanged) => exchanged,
            Err(error) => {
                self.cancel(&state.attempt_id).await;
                return Err(error);
            }
        };
        let info = self
            .http
            .user_info(&host, &exchanged.token)
            .await
            .unwrap_or(Value::Null);
        let uid = {
            let from_info = str_field(&info, &["UserID", "UserId", "userId", "uid"]);
            if from_info.is_empty() {
                auth::jwt_user_id(&exchanged.token)
            } else {
                from_info
            }
        };
        if uid.is_empty() {
            self.cancel(&state.attempt_id).await;
            return Err("登录成功但无法识别 Trae 账号 ID。".into());
        }
        let screen_name = str_field(&info, &["ScreenName", "screenName", "Username", "username"]);
        let credential = auth::Credential {
            token: exchanged.token.clone(),
            user_id: uid,
            refresh_token: exchanged.refresh_token.clone(),
            client_id: LOGIN_CLIENT_ID.to_string(),
            exchange_host: host,
            device: None,
        };
        if !self.cancel(&state.attempt_id).await {
            return Err("本次登录已取消或已被新的登录替代。".into());
        }
        Ok(LoginResult {
            identity,
            credential,
            screen_name,
            user_info: info,
            key,
            refresh_expire_at: exchanged.refresh_expire_at,
        })
    }

    /// Drop the current attempt; its listener task stops on its next tick.
    pub async fn cancel(&self, attempt_id: &str) -> bool {
        let mut current = self.inner.lock().await;
        if !current.as_ref().is_some_and(|s| s.attempt_id == attempt_id) {
            return false;
        }
        if let Some(state) = current.take() {
            state.alive.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        true
    }
}

/// Background loop: accept connections on the callback listener and record
/// the first `/authorize` callback that carries credentials. A probe request
/// without credentials is answered 200 with CORS headers and ignored, because
/// the authorization page probes the callback port before redirecting.
async fn serve_callback(listener: TcpListener, state: Arc<PendingState>) {
    use std::sync::atomic::Ordering;
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        if !state.alive.load(Ordering::Relaxed) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        // Short accept slices so a cancel is noticed quickly.
        let slice = remaining.min(Duration::from_millis(500));
        let Ok(Ok((mut socket, _peer))) = tokio::time::timeout(slice, listener.accept()).await
        else {
            continue;
        };
        let Some(request) = read_http_request(&mut socket).await else {
            continue;
        };
        let request_line = request.lines().next().unwrap_or("");
        let target = request_line.split_whitespace().nth(1).unwrap_or("");
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path, query),
            None => (target, ""),
        };
        if path != "/authorize" {
            let _ = write_http_response(&mut socket, 404, "Not Found", "").await;
            continue;
        }
        let params = CallbackParams::from_query(query);
        let is_probe = params.auth_code.is_empty()
            && params.error.is_empty()
            && !query.contains("authCodeInfo")
            && !query.contains("code=");
        if is_probe {
            let _ = write_http_response(&mut socket, 200, "OK", "").await;
            continue;
        }
        {
            let mut guard = state.pending.lock().await;
            if !guard.trace_matches(&params.trace_id) {
                // A callback for a different login attempt: ignore it and
                // keep waiting for the one this flow started.
                let _ = write_http_response(&mut socket, 200, "OK", "").await;
                continue;
            }
            if guard.callback.is_none() {
                guard.callback = Some(params);
            }
        }
        let body = concat!(
            r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>登录已完成 · A3Switch</title>
<style>
  :root { color-scheme: light dark }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; font-family: system-ui, sans-serif }
  main { padding: 24px; text-align: center }
  svg { width: 72px; height: 72px }
  h1 { margin: 20px 0 8px; font-size: 24px }
  p { margin: 0; opacity: .72; line-height: 1.65 }
</style><body><main>"#,
            include_str!("../../../src/assets/a3switch-logo.svg"),
            "<h1>登录已完成</h1><p>可以关闭此页面，回到 A3Switch 查看结果。</p></main></body></html>"
        );
        let _ = write_http_response(&mut socket, 200, "OK", body).await;
        break;
    }
}

/// Read one HTTP request (headers only) with a short timeout.
async fn read_http_request(socket: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    for _ in 0..32 {
        match tokio::time::timeout(Duration::from_secs(3), socket.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(read)) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Ok(Err(_)) => break,
        }
    }
    if buffer.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&buffer).into_owned())
    }
}

async fn write_http_response(
    socket: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET,POST,OPTIONS\r\n\
Access-Control-Allow-Headers: *\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        len = body.len()
    );
    socket.write_all(response.as_bytes()).await?;
    socket.flush().await
}

/// Refresh helper used by `CredentialStore`: rebuild the signing key from a
/// stored `LoginDevice` binding.
pub fn stored_device_key(device: &auth::LoginDevice) -> Option<DeviceKey> {
    DeviceKey::from_stored(&device.private_key, &device.public_key)
}

/// The `ClientID` the client uses for token refresh.
pub fn login_client_id() -> &'static str {
    LOGIN_CLIENT_ID
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    #[tokio::test]
    async fn stale_attempt_cannot_poll_or_cancel_next_login() {
        let service = LoginService::default();
        let (_, old) = service.begin(identity()).await.unwrap();
        let (_, new) = service.begin(identity()).await.unwrap();
        assert!(!service.cancel(&old).await);
        assert!(service.poll(&old, Duration::ZERO).await.is_err());
        assert!(service.poll(&new, Duration::ZERO).await.unwrap().is_none());
        assert!(service.cancel(&new).await);
    }

    fn identity() -> LoginIdentity {
        LoginIdentity {
            device_id: "6601568540728640".into(),
            machine_id: "7eec13fce5d4d9d8754ac65b2f0633d716208042673e9108557b3ff55688d8ad".into(),
            device_model: "83NN".into(),
            device_type: "windows".into(),
            os_version: "Windows 11".into(),
            device_name: "vdev-01".into(),
            device_brand: "LENOVO".into(),
            device_cpu: "Intel(R) Core(TM) i7-14650HX".into(),
            platform_code: "IDE_PC".into(),
        }
    }

    #[test]
    fn pkce_pair_is_s256_of_verifier() {
        let (verifier, challenge) = pkce_pair();
        assert!(verifier.len() >= 43 && verifier.len() <= 128);
        assert!(!verifier.contains('=') && !challenge.contains('='));
        let expected = b64url(&<sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        let (other, _) = pkce_pair();
        assert_ne!(other, verifier);
    }

    #[test]
    fn device_key_pem_is_an_spki_for_p256() {
        let key = DeviceKey::generate().unwrap();
        assert_eq!(key.public_key().len(), 65);
        assert_eq!(key.public_key()[0], 0x04);
        let pem = key.public_pem();
        assert!(pem.starts_with("-----BEGIN PUBLIC KEY-----\n"));
        assert!(pem.trim_end().ends_with("-----END PUBLIC KEY-----"));
        let der = base64::engine::general_purpose::STANDARD
            .decode(pem.lines().filter(|l| !l.starts_with("-----")).collect::<String>())
            .unwrap();
        // SEQUENCE header, then AlgorithmIdentifier for id-ecPublicKey/prime256v1.
        assert_eq!(der[0], 0x30);
        assert_eq!(&der[2..4], &[0x30, 0x13]);
        assert!(der.len() == 91, "P-256 SPKI is 91 bytes, got {}", der.len());
        // Round-trips through stored key.
        let restored = DeviceKey::from_stored(&key.pkcs8_base64(), &base64::engine::general_purpose::STANDARD.encode(key.public_key())).unwrap();
        assert_eq!(restored.public_key(), key.public_key());
        // Signatures verify with ring's P-256 ASN.1 verifier.
        let message = b"device proof message";
        let signature = base64::engine::general_purpose::STANDARD
            .decode(key.sign_base64(message).unwrap())
            .unwrap();
        let verifier = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            key.public_key(),
        );
        verifier.verify(message, &signature).unwrap();
    }

    #[test]
    fn authorize_url_carries_the_device_identity_everywhere() {
        let identity = identity();
        let url = authorize_url(
            &identity,
            "http://127.0.0.1:51234/authorize",
            "trace-1",
            "challenge-xyz",
        );
        assert!(url.starts_with("https://www.trae.cn/authorization?login_version=1&auth_from=trae"));
        for needle in [
            "auth_type=local",
            "client_id=ono9krqynydwx5",
            "redirect=0",
            "login_trace_id=trace-1",
            "auth_callback_url=http%3A%2F%2F127.0.0.1%3A51234%2Fauthorize",
            "machine_id=7eec13fce5d4d9d8754ac65b2f0633d716208042673e9108557b3ff55688d8ad",
            "device_id=6601568540728640",
            "x_device_id=6601568540728640",
            "x_device_brand=83NN",
            "x_device_type=windows",
            "x_os_version=Windows%2011",
            "code_challenge=challenge-xyz",
            "code_challenge_method=S256",
            "doubao_passport=1",
            "loginScope=toc",
            "channel_name=common",
        ] {
            assert!(url.contains(needle), "missing {needle} in {url}");
        }
    }

    #[test]
    fn exchange_body_puts_the_same_device_id_in_device_info() {
        let identity = identity();
        let pem = DeviceKey::generate().unwrap().public_pem();
        let body = exchange_body(&identity, &pem, "code-1", "verifier-1");
        assert_eq!(body["ClientID"], "ono9krqynydwx5");
        assert_eq!(body["AuthCode"], "code-1");
        assert_eq!(body["CodeVerifier"], "verifier-1");
        assert_eq!(body["IDEVersion"], LOGIN_APP_VERSION);
        let info = &body["DeviceInfo"];
        assert_eq!(info["DeviceID"], identity.device_id);
        assert_eq!(info["MachineID"], identity.machine_id);
        assert_eq!(info["PlatformCode"], "IDE_PC");
        assert_eq!(info["DeviceType"], "PC");
        assert_eq!(info["DeviceName"], "vdev-01");
        assert_eq!(info["DeviceModel"], "83NN");
        assert_eq!(info["DeviceBrand"], "LENOVO");
        assert_eq!(info["OSInfo"], "windows");
        assert_eq!(info["OSVersion"], "Windows 11");
        assert!(info["DevicePublicKey"].as_str().unwrap().contains("BEGIN PUBLIC KEY"));
    }

    #[test]
    fn callback_parses_auth_code_info_and_trace() {
        let raw = "authCodeInfo=%7B%22AuthCode%22%3A%22abc123%22%2C%22ExpireAt%22%3A123%7D\
&userInfo=%7B%7D&host=https%3A%2F%2Fapi.trae.cn&loginTraceID=trace-1";
        let params = CallbackParams::from_query(raw);
        assert_eq!(params.auth_code, "abc123");
        assert_eq!(params.host, "https://api.trae.cn");
        assert_eq!(params.trace_id, "trace-1");
        assert!(params.error.is_empty());
        // Plain code and error callbacks are also recognised.
        let plain = CallbackParams::from_query("code=xyz&error=access_denied");
        assert_eq!(plain.auth_code, "xyz");
        assert!(plain.error.contains("access_denied"));
    }

    #[test]
    fn exchange_response_parses_result_envelope() {
        let body = json!({"ResponseMetadata":{},"Result":{
            "Token":"tok-1","RefreshToken":"rt-1","RefreshExpireAt":1814027377555_i64,
            "TokenExpireAt":1799684977555_i64,"DeviceBindStatus":"BOUND"
        }});
        let ex = parse_exchange_response(&body).unwrap();
        assert_eq!(ex.token, "tok-1");
        assert_eq!(ex.refresh_token, "rt-1");
        assert_eq!(ex.refresh_expire_at, Some(1814027377555));
        let nested = json!({"result":{"accessToken":"tok-2","refreshToken":"rt-2"}});
        let ex = parse_exchange_response(&nested).unwrap();
        assert_eq!(ex.token, "tok-2");
        assert_eq!(ex.refresh_token, "rt-2");
        let failure = json!({"ResponseMetadata":{"Error":{"Code":"20403","Message":"Token device not match"}}});
        let error = parse_exchange_response(&failure).unwrap_err();
        assert!(error.contains("20403"), "{error}");
        assert!(error.contains("Token device not match"), "{error}");
    }

    #[test]
    fn exchange_host_only_accepts_trae_cn_hosts() {
        assert_eq!(exchange_host("https://api.trae.cn"), "https://api.trae.cn");
        assert_eq!(exchange_host("https://api.trae.cn/"), "https://api.trae.cn");
        assert_eq!(exchange_host("https://evil.example.com"), LOGIN_EXCHANGE_HOST);
        assert_eq!(exchange_host(""), LOGIN_EXCHANGE_HOST);
    }

    #[test]
    fn device_proof_signs_method_path_client_refresh_timestamp_nonce() {
        let key = DeviceKey::generate().unwrap();
        let proof = device_proof(&key, "POST", "/trae/api/v3/oauth/ExchangeToken", "ono9krqynydwx5", "rt-1").unwrap();
        let signature = base64::engine::general_purpose::STANDARD
            .decode(proof["Signature"].as_str().unwrap())
            .unwrap();
        let message = format!(
            "POST\n/trae/api/v3/oauth/ExchangeToken\nono9krqynydwx5\nrt-1\n{}\n{}",
            proof["Timestamp"].as_u64().unwrap(),
            proof["Nonce"].as_str().unwrap()
        );
        let verifier = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            key.public_key(),
        );
        verifier.verify(message.as_bytes(), &signature).unwrap();
        assert_eq!(proof["Nonce"].as_str().unwrap().len(), 32);
    }

    #[tokio::test]
    async fn login_service_drives_begin_callback_exchange_and_account_info() {
        use axum::extract::State;
        use axum::routing::post;
        use axum::{Json, Router};

        #[derive(Clone, Default)]
        struct Fake {
            exchange_bodies: StdArc<StdMutex<Vec<Value>>>,
            user_info_tokens: StdArc<StdMutex<Vec<String>>>,
        }
        async fn exchange(
            State(seen): State<Fake>,
            headers: axum::http::HeaderMap,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            seen.exchange_bodies.lock().unwrap().push(body.clone());
            assert_eq!(
                headers.get("x-app-id").unwrap().to_str().unwrap(),
                super::super::gateway::APP_ID
            );
            if body["AuthCode"] != "the-code" || body["CodeVerifier"].as_str().unwrap_or("").len() < 20 {
                return Json(json!({"ResponseMetadata":{"Error":{"Code":"1001","Message":"bad code"}}}));
            }
            Json(json!({"Result":{
                "Token":"tok-oauth","RefreshToken":"rt-oauth","RefreshExpireAt":1814027377555_i64,
                "TokenExpireAt":1799684977555_i64,"DeviceBindStatus":"BOUND","BoundDeviceID":"v8k1kvdkn7xvpo"
            }}))
        }
        async fn user_info(
            State(seen): State<Fake>,
            headers: axum::http::HeaderMap,
            _body: axum::body::Bytes,
        ) -> Json<Value> {
            seen.user_info_tokens
                .lock()
                .unwrap()
                .push(headers.get("x-cloudide-token").unwrap().to_str().unwrap().to_string());
            Json(json!({"Result":{"UserID":"731628408941802","ScreenName":"tester","AIRegion":"CN"}}))
        }
        let fake = Fake::default();
        let app = Router::new()
            .route("/trae/api/v3/oauth/ExchangeToken", post(exchange))
            .route("/cloudide/api/v3/trae/GetUserInfo", post(user_info))
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake_addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // The service's HTTP client is pointed at the fake host by rewriting
        // the reported `host` on the callback (allowed for loopback in tests).
        let service = LoginService::default();
        let (url, attempt) = service.begin(identity()).await.unwrap();
        // The authorization URL carries the loopback callback with its port.
        let parsed = parse_query(url.split_once('?').unwrap().1);
        let callback = parsed
            .iter()
            .find(|(k, _)| k == "auth_callback_url")
            .map(|(_, v)| v.clone())
            .unwrap();
        assert!(callback.starts_with("http://127.0.0.1:"), "{callback}");
        assert!(parsed.iter().any(|(k, v)| k == "device_id" && v == "6601568540728640"));
        assert!(parsed.iter().any(|(k, v)| k == "x_device_id" && v == "6601568540728640"));
        // Still waiting before any callback arrived.
        assert!(service.poll(&attempt, Duration::from_millis(50)).await.unwrap().is_none());

        // A probe request (no credentials) must not complete the flow.
        let probe = reqwest::Client::new()
            .get(format!("{callback}?probe=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(probe.status().as_u16(), 200);
        assert!(service.poll(&attempt, Duration::from_millis(150)).await.unwrap().is_none());

        // Simulate the authorization page redirecting back to the callback.
        let auth_code_info = urlencode(r#"{"AuthCode":"the-code","ExpireAt":1}"#);
        let target = format!(
            "{callback}?authCodeInfo={auth_code_info}&userInfo=%7B%7D&host={}&loginTraceID={trace}",
            urlencode(&format!("http://{fake_addr}")),
            trace = parsed.iter().find(|(k, _)| k == "login_trace_id").unwrap().1,
        );
        let response = reqwest::Client::new().get(target).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let body = response.text().await.unwrap();
        assert!(body.contains("登录已完成"), "{body}");
        assert!(body.contains(include_str!("../../../src/assets/a3switch-logo.svg")));

        // Poll returns the exchanged account.
        let mut result = None;
        for _ in 0..40 {
            if let Some(found) = service.poll(&attempt, Duration::from_millis(100)).await.unwrap() {
                result = Some(found);
                break;
            }
        }
        let result = result.expect("login should complete after the callback");
        assert_eq!(result.credential.token, "tok-oauth");
        assert_eq!(result.credential.refresh_token, "rt-oauth");
        assert_eq!(result.credential.user_id, "731628408941802");
        assert_eq!(result.credential.exchange_host, format!("http://{fake_addr}"));
        assert_eq!(result.screen_name, "tester");
        assert_eq!(result.identity.device_id, "6601568540728640");

        let bodies = fake.exchange_bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0]["AuthCode"], "the-code");
        assert_eq!(bodies[0]["DeviceInfo"]["DeviceID"], "6601568540728640");
        assert_eq!(bodies[0]["DeviceInfo"]["MachineID"], identity().machine_id);
        assert_eq!(bodies[0]["DeviceInfo"]["DeviceName"], "vdev-01");
        assert_eq!(bodies[0]["DeviceInfo"]["DevicePublicKey"], result.key.public_pem());
        assert_eq!(fake.user_info_tokens.lock().unwrap()[0], "tok-oauth");

        // The stored credential carries the device binding + private key.
        let stored = result.stored_credential();
        let device = stored.device.clone().expect("device binding attached");
        assert_eq!(device.device_id, "6601568540728640");
        assert_eq!(device.machine_id, identity().machine_id);
        assert!(!device.private_key.is_empty());
        let restored = stored_device_key(&device).expect("stored key rebuilds");
        assert_eq!(restored.public_key(), result.key.public_key());
    }
}
