//! Trae credential handling: reads the signed-in Trae CN account out of the
//! IDE's own local storage and keeps its `Cloud-IDE-JWT` fresh through the
//! same ExchangeToken call the IDE uses. Nothing here writes to Trae's files.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes::Aes128;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use tokio::sync::Mutex;

const SALT_A: [u8; 64] = [
    82, 9, 106, 213, 48, 54, 165, 56, 191, 64, 163, 158, 129, 243, 215, 251, 124, 227, 57, 130,
    155, 47, 255, 135, 52, 142, 67, 68, 196, 222, 233, 203, 84, 123, 148, 50, 166, 194, 35, 61,
    238, 76, 149, 11, 66, 250, 195, 78, 8, 46, 161, 102, 40, 217, 36, 178, 118, 91, 162, 73,
    109, 139, 209, 37,
];
const SALT_B: [u8; 64] = [
    31, 221, 168, 51, 136, 7, 199, 49, 177, 18, 16, 89, 39, 128, 236, 95, 96, 81, 127, 169, 25,
    181, 74, 13, 45, 229, 122, 159, 147, 201, 156, 239, 160, 224, 59, 77, 174, 42, 245, 176, 200,
    235, 187, 60, 131, 83, 153, 97, 23, 43, 4, 126, 186, 119, 214, 38, 225, 105, 20, 99, 85, 33,
    12, 125,
];
const SALT_C: [u8; 64] = [
    191, 192, 216, 250, 122, 246, 220, 97, 31, 254, 98, 27, 8, 72, 71, 176, 135, 99, 96, 18,
    127, 101, 203, 104, 211, 102, 191, 125, 37, 72, 150, 156, 51, 229, 121, 35, 17, 153, 141,
    177, 110, 131, 150, 128, 172, 255, 254, 6, 18, 140, 55, 62, 236, 249, 135, 64, 135, 12, 117,
    4, 89, 149, 168, 209,
];
const SALT_D: [u8; 64] = [
    246, 204, 26, 232, 232, 70, 129, 109, 223, 146, 169, 242, 23, 241, 105, 145, 50, 196, 165,
    42, 254, 120, 3, 54, 244, 207, 209, 85, 53, 6, 138, 106, 175, 148, 31, 204, 186, 186, 165,
    182, 87, 142, 49, 10, 39, 110, 26, 154, 86, 56, 173, 125, 18, 64, 198, 225, 99, 99, 83, 82,
    191, 134, 76, 170,
];

const STORAGE_KEY: &str = "iCubeAuthInfo://icube.cloudide";
const DEFAULT_CLIENT_ID: &str = "ono9krqynydwx5";
const DEFAULT_EXCHANGE_HOST: &str = "https://api.trae.cn";
const REFRESH_MARGIN_SECS: u64 = 20 * 60;

type Aes128CbcDec = cbc::Decryptor<Aes128>;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("找不到 Trae 的 local storage：请先在 Trae CN 客户端登录，或用 TRAE_STORAGE_JSON 指定 storage.json 路径。")]
    StorageNotFound,
    #[error("Trae storage 中没有登录记录，请先在客户端登录。")]
    NoLoginRecord,
    #[error("Trae 登录记录缺少 token。")]
    NoToken,
    #[error("storage 解密失败: {0}")]
    Decrypt(String),
    #[error("读取 storage 失败: {0}")]
    Io(String),
    #[error("凭据刷新失败: {0}")]
    Refresh(String),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Credential {
    pub token: String,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default = "default_client_id")]
    pub client_id: String,
    #[serde(default = "default_exchange_host")]
    pub exchange_host: String,
}

fn default_client_id() -> String {
    DEFAULT_CLIENT_ID.to_string()
}

fn default_exchange_host() -> String {
    DEFAULT_EXCHANGE_HOST.to_string()
}

#[derive(Clone, Debug, Serialize)]
pub struct CredentialSummary {
    pub source: String,
    pub user_id_present: bool,
    pub expires_at: Option<String>,
    pub expires_in_seconds: Option<i64>,
    pub refreshable: bool,
}

fn xor64(a: &[u8; 64], b: &[u8; 64]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for i in 0..64 {
        out[i] = a[i] ^ b[i];
    }
    out
}

fn unpad(data: &[u8]) -> &[u8] {
    if data.is_empty() {
        return data;
    }
    let pad = data[data.len() - 1] as usize;
    if (1..=16).contains(&pad) && data.len() >= pad && data[data.len() - pad..].iter().all(|&b| b as usize == pad) {
        return &data[..data.len() - pad];
    }
    data
}

/// Decrypt one `tc`/AES_PRIVATE envelope from Trae's storage.json.
pub fn decrypt_storage_value(b64_value: &str) -> Result<String, AuthError> {
    let buf = B64
        .decode(b64_value.trim())
        .map_err(|e| AuthError::Decrypt(format!("base64: {e}")))?;
    if buf.len() < 38 {
        return Err(AuthError::Decrypt("envelope too short".into()));
    }
    let header = &buf[..6];
    let random_bytes = &buf[6..38];
    let ciphertext = &buf[38..];

    let salt = if &header[..2] == b"tc" {
        xor64(&SALT_A, &SALT_B)
    } else if header == [18u8, 57, 32, 32, 2, 3] {
        xor64(&SALT_C, &SALT_D)
    } else {
        return Err(AuthError::Decrypt(format!(
            "unrecognized storage envelope: {}",
            header.iter().map(|b| format!("{b:02x}")).collect::<String>()
        )));
    };

    let mut hasher = Sha512::new();
    hasher.update(random_bytes);
    let inner = hasher.finalize();
    let mut hasher = Sha512::new();
    hasher.update(inner);
    hasher.update(salt);
    let final_hash = hasher.finalize();

    let key = &final_hash[..16];
    let iv = &final_hash[16..32];
    let mut buf = ciphertext.to_vec();
    let decrypted = Aes128CbcDec::new(key.into(), iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|e| AuthError::Decrypt(format!("aes: {e}")))?;
    if decrypted.len() < 64 {
        return Err(AuthError::Decrypt("plaintext too short".into()));
    }
    let stored = &decrypted[..64];
    let body = unpad(&decrypted[64..]);
    let mut hasher = Sha512::new();
    hasher.update(body);
    if hasher.finalize().as_slice() != stored {
        return Err(AuthError::Decrypt("storage integrity check failed".into()));
    }
    String::from_utf8(body.to_vec()).map_err(|e| AuthError::Decrypt(format!("utf8: {e}")))
}

/// Locate the Trae CN (or international) global storage file.
pub fn find_storage_file() -> Result<PathBuf, AuthError> {
    if let Ok(override_path) = std::env::var("TRAE_STORAGE_JSON") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let mut candidates = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        for product in ["Trae CN", "Trae", "Trae SOLO CN"] {
            candidates.push(
                PathBuf::from(&appdata)
                    .join(product)
                    .join("User")
                    .join("globalStorage")
                    .join("storage.json"),
            );
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        for product in ["Trae CN", "Trae"] {
            candidates.push(
                PathBuf::from(&home)
                    .join("AppData")
                    .join("Roaming")
                    .join(product)
                    .join("User")
                    .join("globalStorage")
                    .join("storage.json"),
            );
        }
    }
    for path in &candidates {
        if path.exists() {
            return Ok(path.clone());
        }
    }
    Err(AuthError::StorageNotFound)
}

/// Directories of an installed Trae client, in preference order.
fn trae_app_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        for product in ["Trae CN", "Trae", "Trae SOLO CN"] {
            roots.push(PathBuf::from(&appdata).join(product));
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        for product in ["Trae CN", "Trae"] {
            roots.push(
                PathBuf::from(&home)
                    .join("AppData")
                    .join("Roaming")
                    .join(product),
            );
        }
    }
    roots
}

/// The device id the IDE itself presents as `x-device-id`.
///
/// The gateway rate-limits per device. A made-up id looks like an unknown
/// machine, and every chat request is then answered with business code 4011
/// ("exceeded the rate limit") even though the same account chats fine inside
/// the IDE. The client keeps its real id in the aha tiny storage as an
/// encrypted envelope, so decrypt that instead of inventing a value.
///
/// Returns an empty string when no client is installed; callers keep their own
/// fallback so the relay still starts.
pub fn read_device_id() -> String {
    if let Ok(value) = std::env::var("TRAE_DEVICE_ID") {
        let value = value.trim();
        if !value.is_empty() {
            return value.to_string();
        }
    }
    for root in trae_app_roots() {
        let path = root.join("aha").join("TinyStorage");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let data: serde_json::Value = match serde_json::from_str(&text) {
            Ok(data) => data,
            Err(_) => continue,
        };
        let raw = data
            .get("tiny_storage_data")
            .and_then(|v| v.get("aha.device.device_id"))
            .and_then(|v| v.as_str());
        let raw = match raw {
            Some(raw) if !raw.is_empty() => raw,
            _ => continue,
        };
        let decrypted = match decrypt_storage_value(raw) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let record: serde_json::Value = match serde_json::from_str(&decrypted) {
            Ok(record) => record,
            Err(_) => continue,
        };
        if let Some(id) = record.get("device_id_str").and_then(|v| v.as_str()) {
            let id = id.trim();
            if !id.is_empty() {
                return id.to_string();
            }
        }
    }
    String::new()
}

/// The IDE's own machine id, when a client is installed.
pub fn read_machine_id() -> String {
    if let Ok(value) = std::env::var("TRAE_MACHINE_ID") {
        let value = value.trim();
        if !value.is_empty() {
            return value.to_string();
        }
    }
    for root in trae_app_roots() {
        if let Ok(text) = std::fs::read_to_string(root.join("machineid")) {
            let value = text.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    String::new()
}

/// Return Trae's decrypted account record.
pub fn read_local_auth() -> Result<serde_json::Value, AuthError> {
    let path = find_storage_file()?;
    let text = std::fs::read_to_string(&path).map_err(|e| AuthError::Io(e.to_string()))?;
    let data: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| AuthError::Io(e.to_string()))?;
    let raw = data
        .get(STORAGE_KEY)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or(AuthError::NoLoginRecord)?;
    let decrypted = decrypt_storage_value(raw)?;
    let record: serde_json::Value =
        serde_json::from_str(&decrypted).map_err(|e| AuthError::Decrypt(e.to_string()))?;
    let has_token = record
        .get("token")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if !has_token {
        return Err(AuthError::NoToken);
    }
    Ok(record)
}

fn jwt_payload(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let padded = match payload.len() % 4 {
        0 => payload.to_string(),
        n => format!("{payload}{}", "=".repeat(4 - n)),
    };
    let decoded = base64::engine::general_purpose::URL_SAFE.decode(padded).ok()?;
    serde_json::from_slice(&decoded).ok()
}

pub fn jwt_expiry(token: &str) -> Option<f64> {
    jwt_payload(token)?.get("exp")?.as_f64()
}

pub fn jwt_user_id(token: &str) -> String {
    let Some(data) = jwt_payload(token) else {
        return String::new();
    };
    let info = data.get("data").cloned().unwrap_or(serde_json::Value::Null);
    info.get("user_id")
        .or_else(|| info.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Keeps one account's Cloud-IDE-JWT usable for the lifetime of the process.
pub struct CredentialStore {
    inner: Mutex<Option<Credential>>,
    source: Mutex<String>,
    http: reqwest::Client,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialStore {
    #[cfg(test)]
    pub(super) fn test_store() -> Self {
        Self {
            inner: Mutex::new(Some(Credential {
                token: "local-test".into(),
                ..Credential::default()
            })),
            ..Self::new()
        }
    }

    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            source: Mutex::new("none".into()),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
        }
    }

    pub async fn source(&self) -> String {
        self.source.lock().await.clone()
    }

    pub async fn describe(&self) -> Result<CredentialSummary, AuthError> {
        let cred = self.get().await?;
        let exp = jwt_expiry(&cred.token);
        let expires_at = exp.and_then(|e| {
            chrono::DateTime::from_timestamp(e as i64, 0).map(|d| d.to_rfc3339())
        });
        Ok(CredentialSummary {
            source: self.source().await,
            user_id_present: !cred.user_id.is_empty(),
            expires_at,
            expires_in_seconds: exp.map(|e| (e - now_secs()) as i64),
            refreshable: !cred.refresh_token.is_empty(),
        })
    }

    pub async fn get(&self) -> Result<Credential, AuthError> {
        let mut guard = self.inner.lock().await;
        if guard.is_none() {
            *guard = Some(self.load().await?);
        }
        let cred = guard.as_mut().unwrap();
        if needs_refresh(cred) {
            let _ = self.refresh_locked(cred).await;
        }
        Ok(cred.clone())
    }

    pub async fn invalidate(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(cred) = guard.as_mut() {
            if self.refresh_locked(cred).await {
                return;
            }
        }
        *guard = None;
    }

    async fn load(&self) -> Result<Credential, AuthError> {
        if let Ok(manual) = std::env::var("TRAE_TOKEN") {
            let manual = manual.trim().to_string();
            if !manual.is_empty() {
                *self.source.lock().await = "env:TRAE_TOKEN".into();
                let user_id = std::env::var("TRAE_USER_ID")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| jwt_user_id(&manual));
                return Ok(Credential {
                    token: manual,
                    user_id,
                    refresh_token: std::env::var("TRAE_REFRESH_TOKEN").unwrap_or_default(),
                    client_id: std::env::var("TRAE_CLIENT_ID")
                        .unwrap_or_else(|_| DEFAULT_CLIENT_ID.into()),
                    exchange_host: std::env::var("TRAE_EXCHANGE_HOST")
                        .unwrap_or_else(|_| DEFAULT_EXCHANGE_HOST.into())
                        .trim_end_matches('/')
                        .to_string(),
                });
            }
        }
        let record = read_local_auth()?;
        *self.source.lock().await = "local-storage".into();
        let token = record.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let host = record.get("host").and_then(|v| v.as_str()).unwrap_or("").trim_end_matches('/').to_string();
        let host = if host.is_empty() || host.contains("mchost.guru") || host.contains("trae-api-") {
            DEFAULT_EXCHANGE_HOST.to_string()
        } else {
            host
        };
        let user_id = record
            .get("userId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| jwt_user_id(&token));
        Ok(Credential {
            token,
            user_id,
            refresh_token: record
                .get("refreshToken")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            client_id: std::env::var("TRAE_CLIENT_ID").unwrap_or_else(|_| DEFAULT_CLIENT_ID.into()),
            exchange_host: host,
        })
    }

    async fn refresh_locked(&self, cred: &mut Credential) -> bool {
        if cred.refresh_token.is_empty() {
            return false;
        }
        let Ok(fresh) = self.exchange(cred).await else {
            return false;
        };
        let Some(result) = fresh.get("Result").filter(|v| v.is_object()) else {
            return false;
        };
        if let Some(token) = result
            .get("Token")
            .or_else(|| result.get("token"))
            .and_then(|v| v.as_str())
        {
            if !token.is_empty() {
                cred.token = token.to_string();
            }
        }
        if let Some(rt) = result
            .get("RefreshToken")
            .or_else(|| result.get("refreshToken"))
            .and_then(|v| v.as_str())
        {
            if !rt.is_empty() {
                cred.refresh_token = rt.to_string();
            }
        }
        true
    }

    async fn exchange(&self, cred: &Credential) -> Result<serde_json::Value, AuthError> {
        let url = format!(
            "{}/cloudide/api/v3/trae/oauth/ExchangeToken",
            cred.exchange_host
        );
        let body = serde_json::json!({
            "ClientID": cred.client_id,
            "RefreshToken": cred.refresh_token,
            "ClientSecret": "-",
            "UserID": cred.user_id,
        });
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| AuthError::Refresh(e.to_string()))?;
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| AuthError::Refresh(e.to_string()))
    }
}

fn needs_refresh(cred: &Credential) -> bool {
    match jwt_expiry(&cred.token) {
        Some(exp) => now_secs() >= exp - REFRESH_MARGIN_SECS as f64,
        None => false,
    }
}

pub type SharedStore = Arc<CredentialStore>;
