//! Trae credential handling: reads the signed-in Trae CN account out of the
//! IDE's own local storage and keeps its `Cloud-IDE-JWT` fresh through the
//! same ExchangeToken call the IDE uses. The IDE's login state is only modified
//! by the explicit add-account flow (clear the login key after backup) and by
//! refreshing a token back after the IDE has fully exited.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use aes::Aes128;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use chrono::SecondsFormat;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha512};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::pool::{active_limits, clear_limit, is_limited, record_limit, AccountLimit, Health};
use super::wb_session;

const SALT_A: [u8; 64] = [
    82, 9, 106, 213, 48, 54, 165, 56, 191, 64, 163, 158, 129, 243, 215, 251, 124, 227, 57, 130,
    155, 47, 255, 135, 52, 142, 67, 68, 196, 222, 233, 203, 84, 123, 148, 50, 166, 194, 35, 61,
    238, 76, 149, 11, 66, 250, 195, 78, 8, 46, 161, 102, 40, 217, 36, 178, 118, 91, 162, 73, 109,
    139, 209, 37,
];
const SALT_B: [u8; 64] = [
    31, 221, 168, 51, 136, 7, 199, 49, 177, 18, 16, 89, 39, 128, 236, 95, 96, 81, 127, 169, 25,
    181, 74, 13, 45, 229, 122, 159, 147, 201, 156, 239, 160, 224, 59, 77, 174, 42, 245, 176, 200,
    235, 187, 60, 131, 83, 153, 97, 23, 43, 4, 126, 186, 119, 214, 38, 225, 105, 20, 99, 85, 33,
    12, 125,
];
const SALT_C: [u8; 64] = [
    191, 192, 216, 250, 122, 246, 220, 97, 31, 254, 98, 27, 8, 72, 71, 176, 135, 99, 96, 18, 127,
    101, 203, 104, 211, 102, 191, 125, 37, 72, 150, 156, 51, 229, 121, 35, 17, 153, 141, 177, 110,
    131, 150, 128, 172, 255, 254, 6, 18, 140, 55, 62, 236, 249, 135, 64, 135, 12, 117, 4, 89, 149,
    168, 209,
];
const SALT_D: [u8; 64] = [
    246, 204, 26, 232, 232, 70, 129, 109, 223, 146, 169, 242, 23, 241, 105, 145, 50, 196, 165, 42,
    254, 120, 3, 54, 244, 207, 209, 85, 53, 6, 138, 106, 175, 148, 31, 204, 186, 186, 165, 182, 87,
    142, 49, 10, 39, 110, 26, 154, 86, 56, 173, 125, 18, 64, 198, 225, 99, 99, 83, 82, 191, 134,
    76, 170,
];

const STORAGE_KEY: &str = "iCubeAuthInfo://icube.cloudide";
const DEFAULT_CLIENT_ID: &str = "ono9krqynydwx5";
const DEFAULT_EXCHANGE_HOST: &str = "https://api.trae.cn";
const REFRESH_MARGIN_SECS: u64 = 20 * 60;
const CLOUD_ACCOUNTS_FILE: &str = "trae-cloud-accounts.json";
const CLOUD_RETRY_SECS: i64 = 3600;
const CLOUD_INVALID_RETRY_SECS: i64 = 30 * 24 * 3600;
const TRAE_LOGIN_BACKUPS_DIR: &str = "trae-login-backups";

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
    #[error("账号授权已失效，请在 Trae CN 重新登录后导入：{0}")]
    RefreshInvalid(String),
    #[error("{0}")]
    Other(String),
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
    /// Device identity this account was registered under when A3 ran the
    /// OAuth login itself. Present only for accounts created by
    /// `relay::oauth_login`; imported accounts rely on what the Trae CN
    /// client registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<LoginDevice>,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraeLoginSnapshot {
    /// Complete decrypted Trae CN login record, kept for quota metadata and
    /// safe write-back to the IDE storage file.
    pub record: serde_json::Value,
    /// Original encrypted `iCubeAuthInfo://icube.cloudide` envelope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envelope: Option<String>,
}

/// The device identity an account was logged in with, plus the P-256 key
/// pair whose public half was sent in `ExchangeToken.DeviceInfo`. Refresh
/// exchanges sign `DeviceProof` with the same key and present the same
/// `DeviceID` / `MachineID`, so the server keeps accepting the account.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoginDevice {
    /// 16-digit numeric device id (`x-device-id`, `DeviceInfo.DeviceID`).
    pub device_id: String,
    /// Machine id (`MachineID`).
    pub machine_id: String,
    /// Device model string (`DeviceModel`).
    pub device_model: String,
    /// `windows` / `macos` (`OSInfo`).
    pub device_type: String,
    /// `Windows 11` / `macOS 15.2` (`OSVersion`).
    pub os_version: String,
    /// Display name of the device (`DeviceName`).
    pub device_name: String,
    /// Brand of the machine (`DeviceBrand`).
    pub device_brand: String,
    /// CPU description (`DeviceCPU`).
    pub device_cpu: String,
    /// `IDE_PC` for the desktop client.
    pub platform_code: String,
    /// Uncompressed P-256 public point (65 bytes), base64.
    pub public_key: String,
    /// PKCS#8 DER private key, base64.
    pub private_key: String,
    /// RFC 3339 timestamp of the login that registered this device.
    pub registered_at: String,
}

/// Fill bytes from the operating system CSPRNG.
pub fn fill_random(out: &mut [u8]) {
    use aes_gcm::aead::rand_core::{OsRng, RngCore};
    OsRng.fill_bytes(out);
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TraeCloudAccount {
    uid: String,
    nickname: String,
    alias: String,
    added_at: String,
    credential: Credential,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<TraeLoginSnapshot>,
    last_error: Option<String>,
    retry_after: Option<i64>,
    #[serde(default)]
    limits: Vec<AccountLimit>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TraeCloudAccountsFile {
    version: u32,
    active_uid: Option<String>,
    accounts: Vec<TraeCloudAccount>,
}

impl Default for TraeCloudAccountsFile {
    fn default() -> Self {
        Self {
            version: 1,
            active_uid: None,
            accounts: Vec::new(),
        }
    }
}

impl TraeCloudAccountsFile {
    fn upsert(
        &mut self,
        uid: &str,
        credential: &Credential,
        nickname: Option<&str>,
        login: Option<&TraeLoginSnapshot>,
    ) {
        let nickname = nickname.map(str::trim).filter(|text| !text.is_empty());
        if let Some(entry) = self.accounts.iter_mut().find(|entry| entry.uid == uid) {
            entry.credential = credential.clone();
            if let Some(login) = login {
                entry.login = Some(login.clone());
            }
            if let Some(nickname) = nickname {
                entry.nickname = nickname.to_string();
            }
            if entry.nickname.trim().is_empty() {
                entry.nickname = default_trae_nickname(uid);
            }
            entry.last_error = None;
            entry.retry_after = None;
        } else {
            self.accounts.push(TraeCloudAccount {
                uid: uid.to_string(),
                nickname: nickname
                    .map(str::to_string)
                    .unwrap_or_else(|| default_trae_nickname(uid)),
                alias: String::new(),
                added_at: chrono::Utc::now().to_rfc3339(),
                credential: credential.clone(),
                login: login.cloned(),
                last_error: None,
                retry_after: None,
                limits: Vec::new(),
            });
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCloudAccountView {
    pub uid: String,
    pub nickname: String,
    pub added_at: String,
    pub expires_at: Option<String>,
    pub refreshable: bool,
    pub active: bool,
    pub last_error: Option<String>,
    pub limits: Vec<AccountLimit>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCloudAccountsView {
    pub active_uid: Option<String>,
    pub accounts: Vec<TraeCloudAccountView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCloudRenewResult {
    pub uid: String,
    pub expires_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeCloudRenewReport {
    pub results: Vec<TraeCloudRenewResult>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeAddPrepared {
    pub storage_path: String,
    pub backup_path: String,
    pub cleared_keys: Vec<String>,
    pub opened: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraeAddPoll {
    /// `pending` or `added`.
    pub status: String,
    pub accounts: Option<TraeCloudAccountsView>,
    pub active_changed: bool,
    /// Uid of the account whose login was just captured (empty while pending).
    pub uid: String,
    /// Whether that uid was already in the account pool before this login.
    /// Re-logging an expired account reports `true`; it is not a new account.
    pub existed: bool,
}

#[derive(Clone, Debug)]
struct TraeAddFlow {
    id: u64,
    storage_path: PathBuf,
    before_envelope: Option<String>,
    started_at: i64,
}

impl TraeAddPoll {
    fn pending() -> Self {
        Self {
            status: "pending".into(),
            accounts: None,
            active_changed: false,
            uid: String::new(),
            existed: false,
        }
    }
}

impl Credential {
    // Process-local identity only. Never store credentials in the directory.
    pub(super) fn catalog_session(&self) -> super::directory::Session {
        use sha2::{Digest, Sha256};
        (credential_uid(self), Sha256::digest(self.token.as_bytes()).into())
    }
}

fn credential_uid(credential: &Credential) -> String {
    credential.user_id.trim().to_string()
}

fn default_trae_nickname(uid: &str) -> String {
    let short: String = uid.chars().take(8).collect();
    if short.is_empty() {
        "Trae 账号".to_string()
    } else {
        format!("Trae 账号 {short}")
    }
}

fn expires_at(credential: &Credential) -> Option<String> {
    jwt_expiry(&credential.token)
        .and_then(|exp| chrono::DateTime::from_timestamp(exp as i64, 0))
        .map(|date| date.to_rfc3339())
}

fn cloud_view(cloud: &TraeCloudAccountsFile) -> TraeCloudAccountsView {
    let active_uid = cloud.active_uid.clone();
    let now = chrono::Utc::now().timestamp();
    let mut accounts: Vec<TraeCloudAccountView> = cloud
        .accounts
        .iter()
        .map(|entry| {
            let active = active_uid.as_deref() == Some(entry.uid.as_str());
            let alias = entry.alias.trim();
            let official = entry.nickname.trim();
            let nickname = if !alias.is_empty() {
                alias.to_string()
            } else if official.is_empty() {
                default_trae_nickname(&entry.uid)
            } else {
                official.to_string()
            };
            TraeCloudAccountView {
                uid: entry.uid.clone(),
                nickname,
                added_at: entry.added_at.clone(),
                expires_at: expires_at(&entry.credential),
                refreshable: !entry.credential.refresh_token.trim().is_empty(),
                active,
                last_error: entry.last_error.clone(),
                limits: active_limits(&entry.limits, now),
            }
        })
        .collect();
    accounts.sort_by_key(|account| !account.active);
    TraeCloudAccountsView {
        active_uid,
        accounts,
    }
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
    if (1..=16).contains(&pad)
        && data.len() >= pad
        && data[data.len() - pad..].iter().all(|&b| b as usize == pad)
    {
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
            header
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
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

/// Encrypt a value with the same `"tc"` AES-CBC envelope Trae CN writes to
/// `storage.json`. Used when writing a refreshed token snapshot back to the
/// IDE while Trae is closed.
pub fn encrypt_storage_value(plaintext: &str) -> Result<String, AuthError> {
    let mut random_bytes = [0u8; 32];
    random_bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    random_bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let salt = xor64(&SALT_A, &SALT_B);

    let mut hasher = Sha512::new();
    hasher.update(random_bytes);
    let inner = hasher.finalize();
    let mut hasher = Sha512::new();
    hasher.update(inner);
    hasher.update(salt);
    let final_hash = hasher.finalize();
    let key = &final_hash[..16];
    let iv = &final_hash[16..32];

    let body = plaintext.as_bytes();
    let digest = Sha512::digest(body);
    let mut payload = Vec::with_capacity(64 + body.len());
    payload.extend_from_slice(&digest);
    payload.extend_from_slice(body);

    let ciphertext = cbc::Encryptor::<Aes128>::new(key.into(), iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(&payload);

    let mut out = Vec::with_capacity(6 + 32 + ciphertext.len());
    out.extend_from_slice(&[0x74, 0x63, 0x05, 0x10, 0x00, 0x00]);
    out.extend_from_slice(&random_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(B64.encode(out))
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
    read_local_login().map(|login| login.record)
}

/// Read the signed-in Trae CN account out of the IDE's local storage.
pub fn read_local_credential() -> Result<Credential, AuthError> {
    read_local_login().map(|login| login.credential)
}

#[derive(Clone, Debug)]
pub struct LocalTraeLogin {
    pub credential: Credential,
    pub record: serde_json::Value,
    pub envelope: String,
    pub storage_path: PathBuf,
}

impl LocalTraeLogin {
    pub fn snapshot(&self) -> TraeLoginSnapshot {
        TraeLoginSnapshot {
            record: self.record.clone(),
            envelope: Some(self.envelope.clone()),
        }
    }
}

fn credential_from_record(record: &serde_json::Value) -> Result<Credential, AuthError> {
    let token = record
        .get("token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or(AuthError::NoToken)?
        .to_string();
    let host = record
        .get("host")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();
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
        device: None,
    })
}

fn decode_login_text(text: &str) -> Result<LocalTraeLogin, AuthError> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    let data: serde_json::Value =
        serde_json::from_str(clean).map_err(|e| AuthError::Io(e.to_string()))?;
    let raw = data
        .get(STORAGE_KEY)
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or(AuthError::NoLoginRecord)?;
    let decrypted = decrypt_storage_value(raw)?;
    let record: serde_json::Value =
        serde_json::from_str(&decrypted).map_err(|e| AuthError::Decrypt(e.to_string()))?;
    let credential = credential_from_record(&record)?;
    Ok(LocalTraeLogin {
        credential,
        record,
        envelope: raw.to_string(),
        storage_path: PathBuf::new(),
    })
}

pub fn read_local_login_from(path: &Path) -> Result<LocalTraeLogin, AuthError> {
    let text = std::fs::read_to_string(path).map_err(|e| AuthError::Io(e.to_string()))?;
    let mut login = decode_login_text(&text)?;
    login.storage_path = path.to_path_buf();
    Ok(login)
}

pub fn read_local_login() -> Result<LocalTraeLogin, AuthError> {
    let path = find_storage_file()?;
    read_local_login_from(&path)
}

fn jwt_payload(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let padded = match payload.len() % 4 {
        0 => payload.to_string(),
        n => format!("{payload}{}", "=".repeat(4 - n)),
    };
    let decoded = base64::engine::general_purpose::URL_SAFE
        .decode(padded)
        .ok()?;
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

pub fn jwt_issued_at(token: &str) -> Option<f64> {
    jwt_payload(token)?.get("iat")?.as_f64()
}

fn token_rank(token: &str) -> Option<(i64, i64)> {
    let payload = jwt_payload(token)?;
    let iat = payload.get("iat")?.as_f64()? as i64;
    let exp = payload.get("exp")?.as_f64()? as i64;
    Some((iat, exp))
}

/// Whether `candidate` is a newer credential than `existing`.
/// Non-JWT opaque tokens are only allowed to fill a missing/older JWT, never
/// overwrite a JWT credential we cannot compare.
pub(crate) fn credential_is_newer(candidate: &Credential, existing: &Credential) -> bool {
    if candidate.token.trim().is_empty() {
        return false;
    }
    if candidate.token == existing.token {
        return false;
    }
    match (token_rank(&candidate.token), token_rank(&existing.token)) {
        (Some((ci, ce)), Some((si, se))) => ci > si || (ci == si && ce >= se),
        (Some(_), None) => true,
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct RefreshOutcome {
    credential: Credential,
    token_expire_at: Option<i64>,
    refresh_expire_at: Option<i64>,
}

fn epoch_millis_to_rfc3339(value: i64) -> Option<String> {
    let millis = if value.abs() >= 100_000_000_000 {
        value
    } else {
        value.checked_mul(1000)?
    };
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn jwt_expiry_to_rfc3339(token: &str) -> Option<String> {
    let exp = jwt_expiry(token)? as i64;
    chrono::DateTime::from_timestamp(exp, 0)
        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn apply_outcome_to_record(record: &mut serde_json::Value, outcome: &RefreshOutcome) {
    let Some(obj) = record.as_object_mut() else {
        return;
    };
    obj.insert("token".into(), json!(outcome.credential.token));
    obj.insert(
        "refreshToken".into(),
        json!(outcome.credential.refresh_token),
    );
    if let Some(expired) = outcome
        .token_expire_at
        .and_then(epoch_millis_to_rfc3339)
        .or_else(|| jwt_expiry_to_rfc3339(&outcome.credential.token))
    {
        obj.insert("expiredAt".into(), json!(expired));
    }
    if let Some(expired) = outcome.refresh_expire_at.and_then(epoch_millis_to_rfc3339) {
        obj.insert("refreshExpiredAt".into(), json!(expired));
    }
    obj.insert(
        "tokenReleaseAt".into(),
        json!(chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
    );
}

impl TraeLoginSnapshot {
    fn mark_refreshed(&mut self, outcome: &RefreshOutcome) {
        apply_outcome_to_record(&mut self.record, outcome);
        self.envelope = None;
    }
}

#[derive(Debug)]
struct TopLevelMember {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
}

fn json_scan_string(bytes: &[u8], start: usize) -> Result<usize, String> {
    if bytes.get(start) != Some(&b'"') {
        return Err("expected JSON string".into());
    }
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err("unterminated JSON string".into())
}

fn json_scan_value(bytes: &[u8], start: usize) -> Result<usize, String> {
    match bytes.get(start) {
        Some(b'"') => json_scan_string(bytes, start),
        Some(b'{') | Some(b'[') => {
            let mut depth = 0usize;
            let mut i = start;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => {
                        i = json_scan_string(bytes, i)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Ok(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            Err("unterminated JSON value".into())
        }
        Some(_) => {
            let mut i = start;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                i += 1;
            }
            if i == start {
                Err("missing JSON value".into())
            } else {
                Ok(i)
            }
        }
        None => Err("unexpected end of JSON".into()),
    }
}

fn skip_json_ws(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\r' | b'\n') {
        index += 1;
    }
    index
}

fn top_level_json_members(text: &str) -> Result<Vec<TopLevelMember>, String> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    let offset = text.len() - clean.len();
    let bytes = clean.as_bytes();
    let mut i = skip_json_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return Err("storage root is not a JSON object".into());
    }
    i += 1;
    let mut members = Vec::new();
    loop {
        i = skip_json_ws(bytes, i);
        if bytes.get(i) == Some(&b'}') {
            break;
        }
        if !members.is_empty() {
            if bytes.get(i) != Some(&b',') {
                return Err("expected comma in JSON object".into());
            }
            i += 1;
            i = skip_json_ws(bytes, i);
        }
        let key_start = i + offset;
        let key_end = json_scan_string(bytes, i)?;
        let key: String = serde_json::from_str(&clean[i..key_end]).map_err(|e| e.to_string())?;
        i = skip_json_ws(bytes, key_end);
        if bytes.get(i) != Some(&b':') {
            return Err("expected colon in JSON object".into());
        }
        i += 1;
        i = skip_json_ws(bytes, i);
        let value_start = i + offset;
        let value_end_rel = json_scan_value(bytes, i)?;
        let value_end = value_end_rel + offset;
        members.push(TopLevelMember {
            key,
            key_start,
            value_start,
            value_end,
        });
        i = value_end_rel;
    }
    Ok(members)
}

fn validate_json_text(text: &str) -> Result<serde_json::Value, String> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(clean).map_err(|e| e.to_string())
}

/// Remove top-level members without re-serializing the rest of the file.
pub(crate) fn remove_top_level_json_keys(text: &str, keys: &[&str]) -> Result<String, String> {
    let mut current = text.to_string();
    for key in keys {
        let members = top_level_json_members(&current)?;
        let Some(index) = members.iter().position(|member| member.key == *key) else {
            continue;
        };
        let member = &members[index];
        let (start, end) = if index + 1 < members.len() {
            (member.key_start, members[index + 1].key_start)
        } else if index > 0 {
            let previous = &members[index - 1];
            let comma = current[previous.value_end..member.key_start]
                .find(',')
                .map(|offset| previous.value_end + offset)
                .ok_or_else(|| "missing comma before last member".to_string())?;
            (comma, member.value_end)
        } else {
            (member.key_start, member.value_end)
        };
        current.replace_range(start..end, "");
        validate_json_text(&current)?;
    }
    Ok(current)
}

/// Replace one top-level JSON string value, preserving every other byte.
pub(crate) fn replace_top_level_json_string_member(
    text: &str,
    key: &str,
    value: &str,
) -> Result<String, String> {
    let members = top_level_json_members(text)?;
    let member = members
        .iter()
        .find(|member| member.key == key)
        .ok_or_else(|| "JSON member not found".to_string())?;
    let encoded = serde_json::to_string(value).map_err(|e| e.to_string())?;
    let mut out = String::with_capacity(text.len() + encoded.len());
    out.push_str(&text[..member.value_start]);
    out.push_str(&encoded);
    out.push_str(&text[member.value_end..]);
    validate_json_text(&out)?;
    Ok(out)
}

fn split_storage_bytes(bytes: &[u8]) -> Result<(bool, String), String> {
    let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let body = if has_bom { &bytes[3..] } else { bytes };
    let text = std::str::from_utf8(body)
        .map_err(|e| e.to_string())?
        .to_string();
    Ok((has_bom, text))
}

fn encode_storage_text(has_bom: bool, text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 3);
    if has_bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    out.extend_from_slice(text.as_bytes());
    out
}

fn read_storage_raw(path: &Path) -> Result<(bool, String, Vec<u8>), String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let (has_bom, text) = split_storage_bytes(&bytes)?;
    Ok((has_bom, text, bytes))
}

fn write_storage_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    tmp.write_all(bytes).map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

fn hidden_command(program: &str) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command
}

fn trae_running_status() -> Result<bool, String> {
    #[cfg(windows)]
    {
        let output = hidden_command("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .output()
            .map_err(|e| format!("无法执行 tasklist：{e}"))?;
        if !output.status.success() {
            return Err("无法确认 Trae CN 进程状态（tasklist 执行失败）。".into());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let line = line.trim();
            if !line.starts_with('"') {
                continue;
            }
            let Some(end) = line[1..].find('"') else {
                continue;
            };
            let name = line[1..1 + end].to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "trae cn.exe" | "trae.exe" | "trae solo cn.exe"
            ) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    #[cfg(not(windows))]
    {
        Err("当前系统不支持检测 Trae CN 进程。".into())
    }
}

fn default_storage_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Trae CN")
            .join("User")
            .join("globalStorage")
            .join("storage.json"),
    )
}

fn find_trae_executable() -> Option<PathBuf> {
    if let Ok(value) = std::env::var("TRAE_EXE") {
        let path = PathBuf::from(value.trim());
        if path.is_file() {
            return Some(path);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(output) = hidden_command("reg")
            .args([
                "query",
                "HKCU\\Software\\Classes\\trae-cn\\shell\\open\\command",
                "/ve",
            ])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                if let Some(first) = line.find('"') {
                    if let Some(second) = line[first + 1..].find('"') {
                        let candidate = PathBuf::from(&line[first + 1..first + 1 + second]);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
        for root in [
            std::env::var_os("LOCALAPPDATA"),
            std::env::var_os("ProgramFiles"),
            std::env::var_os("ProgramFiles(x86)"),
        ]
        .into_iter()
        .flatten()
        {
            for rel in ["Programs\\Trae CN\\Trae CN.exe", "Trae CN\\Trae CN.exe"] {
                let candidate = PathBuf::from(&root).join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn launch_trae(exe: &Path) -> Result<(), String> {
    let mut command = Command::new(exe);
    if let Some(parent) = exe.parent() {
        command.current_dir(parent);
    }
    command.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Keeps one account's Cloud-IDE-JWT usable for the lifetime of the process.
pub struct CredentialStore {
    inner: Mutex<Option<Credential>>,
    source: Mutex<String>,
    http: reqwest::Client,
    cloud_path: PathBuf,
    config_dir: PathBuf,
    cloud: Mutex<TraeCloudAccountsFile>,
    renew_lock: Mutex<()>,
    pool_switch: Mutex<()>,
    add_flow: Mutex<Option<TraeAddFlow>>,
    add_flow_seq: AtomicU64,
    add_cancel_epoch: AtomicU64,
    #[cfg(test)]
    local_storage_override: Option<PathBuf>,
    #[cfg(test)]
    trae_running_override: Option<bool>,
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
            cloud_path: PathBuf::new(),
            config_dir: PathBuf::new(),
            cloud: Mutex::new(TraeCloudAccountsFile::default()),
            renew_lock: Mutex::new(()),
            pool_switch: Mutex::new(()),
            add_flow: Mutex::new(None),
            add_flow_seq: AtomicU64::new(1),
            add_cancel_epoch: AtomicU64::new(0),
            #[cfg(test)]
            local_storage_override: None,
            #[cfg(test)]
            trae_running_override: None,
        }
    }

    /// Desktop store backed by the DPAPI-encrypted Trae cloud account vault.
    pub fn with_config_dir(config_dir: &Path) -> Self {
        let cloud_path = config_dir.join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = if cloud_path.exists() {
            match wb_session::load_json::<TraeCloudAccountsFile>(&cloud_path) {
                Ok((file, _)) => file,
                Err(_) => {
                    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
                    let backup =
                        config_dir.join(format!("{CLOUD_ACCOUNTS_FILE}.corrupt-{stamp}.bak"));
                    let _ = std::fs::copy(&cloud_path, &backup);
                    TraeCloudAccountsFile::default()
                }
            }
        } else {
            TraeCloudAccountsFile::default()
        };
        let mut dirty = false;
        // Never seed a temporary unit-test vault from the signed-in desktop.
        // Ignored integration probes link the normal library build.
        #[cfg(not(test))]
        if cloud.accounts.is_empty() {
            if let Ok(local) = read_local_login() {
                let uid = credential_uid(&local.credential);
                if !uid.is_empty() && !local.credential.token.trim().is_empty() {
                    cloud.upsert(&uid, &local.credential, None, Some(&local.snapshot()));
                    cloud.active_uid = Some(uid);
                    dirty = true;
                }
            }
        }
        if let Some(active) = cloud.active_uid.clone() {
            if !cloud.accounts.iter().any(|account| account.uid == active) {
                cloud.active_uid = cloud.accounts.first().map(|account| account.uid.clone());
                dirty = true;
            }
        } else if let Some(first) = cloud.accounts.first() {
            cloud.active_uid = Some(first.uid.clone());
            dirty = true;
        }
        if dirty {
            let _ = wb_session::save_json(&cloud_path, &cloud, cfg!(windows));
        }
        let inner = cloud
            .active_uid
            .as_ref()
            .and_then(|uid| cloud.accounts.iter().find(|account| &account.uid == uid))
            .map(|account| account.credential.clone());
        let source = if inner.is_some() {
            "cloud-account".to_string()
        } else {
            "none".to_string()
        };
        Self {
            inner: Mutex::new(inner),
            source: Mutex::new(source),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            cloud_path,
            config_dir: config_dir.to_path_buf(),
            cloud: Mutex::new(cloud),
            renew_lock: Mutex::new(()),
            pool_switch: Mutex::new(()),
            add_flow: Mutex::new(None),
            add_flow_seq: AtomicU64::new(1),
            add_cancel_epoch: AtomicU64::new(0),
            #[cfg(test)]
            local_storage_override: None,
            #[cfg(test)]
            trae_running_override: None,
        }
    }

    fn write_cloud(&self, cloud: &TraeCloudAccountsFile) -> Result<(), String> {
        if self.cloud_path.as_os_str().is_empty() {
            return Ok(());
        }
        wb_session::save_json(&self.cloud_path, cloud, cfg!(windows))
    }

    pub async fn cloud_accounts(&self) -> TraeCloudAccountsView {
        let cloud = self.cloud.lock().await;
        cloud_view(&cloud)
    }

    /// Clear a stale availability error after the account answered a request.
    pub async fn clear_cloud_error(&self, uid: &str) {
        let uid = uid.trim();
        let mut cloud = self.cloud.lock().await;
        let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            return;
        };
        if entry.last_error.is_none() && entry.retry_after.is_none() {
            return;
        }
        entry.last_error = None;
        entry.retry_after = None;
        let _ = self.write_cloud(&cloud);
    }

    #[cfg(test)]
    pub(super) async fn set_test_login(&self, uid: &str, token: &str) {
        *self.inner.lock().await = Some(Credential {
            user_id: uid.into(),
            token: token.into(),
            ..Credential::default()
        });
    }

    pub(super) async fn catalog_session(&self) -> Option<super::directory::Session> {
        self.inner.lock().await.as_ref().map(Credential::catalog_session)
    }

    pub async fn active_uid(&self) -> Option<String> {
        let inner = self.inner.lock().await;
        inner.as_ref().map(credential_uid)
    }

    pub async fn record_account_limit(
        &self,
        uid: &str,
        model: Option<&str>,
        until: i64,
        reason: &str,
    ) {
        let uid = uid.trim();
        let now = chrono::Utc::now().timestamp();
        let mut cloud = self.cloud.lock().await;
        let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            return;
        };
        record_limit(&mut entry.limits, model, until, reason, now);
        let _ = self.write_cloud(&cloud);
    }

    pub async fn clear_account_limit(&self, uid: &str, model: &str) {
        let uid = uid.trim();
        let now = chrono::Utc::now().timestamp();
        let mut cloud = self.cloud.lock().await;
        let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            return;
        };
        let before = entry.limits.len();
        clear_limit(&mut entry.limits, model, now);
        if entry.limits.len() != before || !entry.limits.is_empty() {
            let _ = self.write_cloud(&cloud);
        }
    }

    pub async fn has_active_limit(&self, uid: &str, model: Option<&str>) -> bool {
        let now = chrono::Utc::now().timestamp();
        let cloud = self.cloud.lock().await;
        cloud
            .accounts
            .iter()
            .find(|entry| entry.uid == uid.trim())
            .is_some_and(|entry| is_limited(&entry.limits, model, now))
    }

    /// Switch away from a just-limited Trae account to the healthiest backup.
    ///
    /// Accounts limited for this model (or account-wide) are excluded. The
    /// remaining candidates are tried in descending order of their remaining
    /// credits, reading the same `ide_user_ent_usage` balance the account list
    /// shows; a failed read sorts last and is not excluded. Guarded by the
    /// expected current login.
    pub async fn failover_after_limit(
        &self,
        gateway: &super::gateway::Gateway,
        failed_uid: &str,
        model: &str,
    ) -> Result<Option<String>, AuthError> {
        let _guard = self.pool_switch.lock().await;
        if let Some(current) = self.active_uid().await {
            if current != failed_uid {
                return Ok((!self.has_active_limit(&current, Some(model)).await).then_some(current));
            }
        } else {
            return Ok(None);
        }
        let now = chrono::Utc::now().timestamp();
        let view = self.cloud_accounts().await;
        let mut candidates: Vec<TraeCloudAccountView> = view
            .accounts
            .into_iter()
            .filter(|account| {
                account.uid != failed_uid
                    && !account
                        .limits
                        .iter()
                        .any(|limit| limit.is_active_for(Some(model), now))
            })
            .collect();
        // Remaining credits per candidate from the official balance endpoint.
        let balances: std::collections::HashMap<String, f64> = {
            let mut pairs = Vec::new();
            for account in &candidates {
                if let Some(credential) = self.cloud_credential_for(&account.uid).await {
                    if let Ok(payload) = gateway.usage(&credential.token, &credential.user_id).await {
                        if let Some(balance) = payload["balance_summary"][0]["total_balance"].as_f64() {
                            if balance.is_finite() {
                                pairs.push((account.uid.clone(), balance));
                            }
                        }
                    }
                }
            }
            pairs.into_iter().collect()
        };
        candidates.sort_by(|a, b| {
            let balance = |account: &TraeCloudAccountView| balances.get(&account.uid).copied();
            match (balance(a), balance(b)) {
                (Some(x), Some(y)) => y
                    .partial_cmp(&x)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.refreshable.cmp(&b.refreshable).reverse()),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.refreshable.cmp(&b.refreshable).reverse(),
            }
        });
        for account in candidates {
            if self.has_active_limit(&account.uid, Some(model)).await {
                continue;
            }
            if balances
                .get(&account.uid)
                .is_some_and(|balance| *balance <= 0.0)
            {
                continue;
            }
            if !matches!(
                self.check_pool_chat(gateway, &account.uid).await,
                Ok(Health::Ready)
            ) {
                continue;
            }
            if self
                .switch_if_current(&account.uid, Some(failed_uid))
                .await
                .is_ok()
            {
                return Ok(Some(account.uid));
            }
            if let Some(current) = self.active_uid().await {
                if current != failed_uid {
                    return Ok(
                        (!self.has_active_limit(&current, Some(model)).await).then_some(current)
                    );
                }
            }
        }
        Ok(None)
    }

    /// Explicit refresh: retry accounts whose last automatic renewal failed,
    /// ignoring the retry backoff once. Accounts whose access token is still
    /// valid are checked by the quota read instead.
    pub async fn refresh_cloud_status(&self) {
        if self.cloud_path.as_os_str().is_empty() {
            return;
        }
        if self.add_flow.lock().await.is_none() {
            let _renew = self.renew_lock.lock().await;
            self.sync_local_cloud_credential_locked().await;
        }
        let candidates: Vec<String> = {
            let cloud = self.cloud.lock().await;
            cloud
                .accounts
                .iter()
                .filter(|account| account.last_error.is_some())
                .filter(|account| {
                    !account.credential.refresh_token.trim().is_empty()
                        && needs_refresh(&account.credential)
                })
                .map(|account| account.uid.clone())
                .collect()
        };
        for uid in candidates {
            let _renew = self.renew_lock.lock().await;
            let Some(current) = ({
                let cloud = self.cloud.lock().await;
                cloud
                    .accounts
                    .iter()
                    .find(|entry| entry.uid == uid)
                    .cloned()
            }) else {
                continue;
            };
            if current.last_error.is_none()
                || current.credential.refresh_token.trim().is_empty()
                || !needs_refresh(&current.credential)
            {
                continue;
            }
            let local = if self.add_flow.lock().await.is_none() {
                self.read_local_login_opt()
            } else {
                None
            };
            if let Some(snap) = &local {
                if credential_uid(&snap.credential) == current.uid
                    && credential_is_newer(&snap.credential, &current.credential)
                {
                    self.apply_local_sync(snap).await;
                    continue;
                }
            }
            let owns_current = local
                .as_ref()
                .is_some_and(|snap| credential_uid(&snap.credential) == current.uid);
            let running = self.is_trae_running_for();
            let token_valid =
                jwt_expiry(&current.credential.token).map_or(false, |exp| exp > now_secs());
            if owns_current && running && token_valid {
                continue;
            }
            match self.exchange_refresh_meta(&current.credential).await {
                Ok(outcome) => {
                    self.commit_refreshed_locked(
                        &current.uid,
                        &current.credential,
                        &outcome,
                        local.as_ref(),
                        owns_current,
                        running,
                    )
                    .await;
                }
                Err(error) => {
                    self.mark_cloud_refresh_error(&current.uid, &current.credential, &error)
                        .await;
                }
            }
        }
    }

    /// Credentials for every saved Trae account, preferring the live active
    /// credential when it belongs to the pool. Callers must never log or expose
    /// these values; they are only used to query quotas.
    pub async fn cloud_usage_credentials(&self) -> Vec<(String, Credential)> {
        let inner = self.inner.lock().await.clone();
        let inner_uid = inner.as_ref().map(credential_uid);
        let cloud = self.cloud.lock().await;
        let mut targets = Vec::with_capacity(cloud.accounts.len());
        for account in &cloud.accounts {
            let credential = if inner_uid.as_deref() == Some(account.uid.as_str()) {
                inner
                    .as_ref()
                    .cloned()
                    .unwrap_or_else(|| account.credential.clone())
            } else {
                account.credential.clone()
            };
            if credential.token.trim().is_empty() {
                continue;
            }
            targets.push((account.uid.clone(), credential));
        }
        targets
    }

    /// Credential for one saved pool account, preferring the live login when
    /// it belongs to that account. Used by the per-account check-in so the
    /// claim always runs with the selected account's own token.
    pub async fn cloud_credential_for(&self, uid: &str) -> Option<Credential> {
        let uid = uid.trim();
        let inner = self.inner.lock().await.clone();
        let inner_matches = inner
            .as_ref()
            .is_some_and(|credential| credential_uid(credential) == uid);
        let cloud = self.cloud.lock().await;
        let account = cloud.accounts.iter().find(|account| account.uid == uid)?;
        let credential = if inner_matches {
            inner.unwrap_or_else(|| account.credential.clone())
        } else {
            account.credential.clone()
        };
        (!credential.token.trim().is_empty()).then_some(credential)
    }

    pub async fn import_cloud_credential(
        &self,
        credential: Credential,
        login: Option<TraeLoginSnapshot>,
    ) -> Result<TraeCloudAccountsView, AuthError> {
        let uid = credential_uid(&credential);
        if uid.is_empty() {
            return Err(AuthError::Other(
                "Trae 登录态缺少账号 ID，无法导入。".into(),
            ));
        }
        if credential.token.trim().is_empty() {
            return Err(AuthError::NoToken);
        }
        let _renew = self.renew_lock.lock().await;
        let mut inner = self.inner.lock().await;
        let mut cloud = self.cloud.lock().await;
        if let Some(current) = inner.as_ref() {
            let current_uid = credential_uid(current);
            if let Some(entry) = cloud
                .accounts
                .iter_mut()
                .find(|entry| entry.uid == current_uid)
            {
                if credential_is_newer(current, &entry.credential)
                    || entry.credential.token == current.token
                {
                    entry.credential = current.clone();
                }
            }
        }
        if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) {
            if credential_is_newer(&credential, &entry.credential) {
                entry.credential = credential.clone();
                if let Some(login) = &login {
                    entry.login = Some(login.clone());
                }
                entry.last_error = None;
                entry.retry_after = None;
            } else if credential.token == entry.credential.token {
                if entry.credential.refresh_token.trim().is_empty()
                    && !credential.refresh_token.trim().is_empty()
                {
                    entry.credential.refresh_token = credential.refresh_token.clone();
                }
                if let Some(login) = &login {
                    entry.login = Some(login.clone());
                }
                entry.last_error = None;
                entry.retry_after = None;
            }
        } else {
            cloud.upsert(&uid, &credential, None, login.as_ref());
        }
        // Importing the Trae CN login is an explicit request to use that account.
        cloud.active_uid = Some(uid.clone());
        if let Some(entry) = cloud.accounts.iter().find(|entry| entry.uid == uid) {
            *inner = Some(entry.credential.clone());
        }
        let view = cloud_view(&cloud);
        self.write_cloud(&cloud).map_err(AuthError::Other)?;
        drop(cloud);
        drop(inner);
        *self.source.lock().await = "cloud-account".into();
        Ok(view)
    }

    /// Add or update an account without changing the active account (unless the
    /// vault had no active account yet). Returns the view and whether the active
    /// credential was touched.
    pub async fn add_cloud_credential(
        &self,
        credential: Credential,
        login: Option<TraeLoginSnapshot>,
    ) -> Result<(TraeCloudAccountsView, bool), AuthError> {
        let _renew = self.renew_lock.lock().await;
        self.add_cloud_credential_locked(credential, login).await
    }

    /// Register (or replace) an account produced by A3's own OAuth login
    /// (`relay::oauth_login`). Unlike an import, the credential carries the
    /// device binding the server just recorded, so it always wins over an
    /// older entry for the same uid. Only the first login becomes active automatically.
    pub async fn register_oauth_account(
        &self,
        credential: Credential,
        login: Option<TraeLoginSnapshot>,
    ) -> Result<TraeCloudAccountsView, AuthError> {
        let uid = credential_uid(&credential);
        if uid.is_empty() {
            return Err(AuthError::Other("Trae 登录态缺少账号 ID，无法导入。".into()));
        }
        if credential.token.trim().is_empty() {
            return Err(AuthError::NoToken);
        }
        if credential.device.is_none() {
            return Err(AuthError::Other(
                "OAuth 登录结果缺少设备绑定，无法登记账号。".into(),
            ));
        }
        let _renew = self.renew_lock.lock().await;
        let mut inner = self.inner.lock().await;
        let mut stored = self.cloud.lock().await;
        let mut cloud = stored.clone();
        // Keep the stored copy of the currently active account current first.
        if let Some(current) = inner.as_ref() {
            let current_uid = credential_uid(current);
            if current_uid != uid {
                if let Some(entry) = cloud
                    .accounts
                    .iter_mut()
                    .find(|entry| entry.uid == current_uid)
                {
                    if credential_is_newer(current, &entry.credential)
                        || entry.credential.token == current.token
                    {
                        entry.credential = current.clone();
                    }
                }
            }
        }
        if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) {
            entry.credential = credential.clone();
            if let Some(login) = &login {
                entry.login = Some(login.clone());
            }
            entry.last_error = None;
            entry.retry_after = None;
        } else {
            cloud.upsert(&uid, &credential, None, login.as_ref());
        }
        let became_active = if cloud.active_uid.is_none() {
            cloud.active_uid = Some(uid.clone());
            true
        } else {
            false
        };
        let view = cloud_view(&cloud);
        self.write_cloud(&cloud).map_err(AuthError::Other)?;
        if cloud.active_uid.as_deref() == Some(uid.as_str()) {
            *inner = Some(credential);
        }
        *stored = cloud;
        drop(stored);
        drop(inner);
        if became_active {
            *self.source.lock().await = "cloud-account".into();
        }
        Ok(view)
    }

    /// Same as `add_cloud_credential`, but callers must already hold `renew_lock`.
    async fn add_cloud_credential_locked(
        &self,
        credential: Credential,
        login: Option<TraeLoginSnapshot>,
    ) -> Result<(TraeCloudAccountsView, bool), AuthError> {
        let uid = credential_uid(&credential);
        if uid.is_empty() {
            return Err(AuthError::Other(
                "Trae 登录态缺少账号 ID，无法导入。".into(),
            ));
        }
        if credential.token.trim().is_empty() {
            return Err(AuthError::NoToken);
        }
        let mut inner = self.inner.lock().await;
        let mut cloud = self.cloud.lock().await;
        if let Some(current) = inner.as_ref() {
            let current_uid = credential_uid(current);
            if let Some(entry) = cloud
                .accounts
                .iter_mut()
                .find(|entry| entry.uid == current_uid)
            {
                if credential_is_newer(current, &entry.credential)
                    || entry.credential.token == current.token
                {
                    entry.credential = current.clone();
                }
            }
        }
        if let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) {
            if credential_is_newer(&credential, &entry.credential) {
                entry.credential = credential.clone();
                if let Some(login) = &login {
                    entry.login = Some(login.clone());
                }
                entry.last_error = None;
                entry.retry_after = None;
            } else if credential.token == entry.credential.token {
                if entry.credential.refresh_token.trim().is_empty()
                    && !credential.refresh_token.trim().is_empty()
                {
                    entry.credential.refresh_token = credential.refresh_token.clone();
                }
                if let Some(login) = &login {
                    entry.login = Some(login.clone());
                }
                entry.last_error = None;
                entry.retry_after = None;
            }
        } else {
            cloud.upsert(&uid, &credential, None, login.as_ref());
        }
        let became_active = if cloud.active_uid.is_none() {
            cloud.active_uid = Some(uid.clone());
            true
        } else {
            false
        };
        let active_touched = became_active || cloud.active_uid.as_deref() == Some(uid.as_str());
        if active_touched {
            if let Some(entry) = cloud.accounts.iter().find(|entry| entry.uid == uid) {
                *inner = Some(entry.credential.clone());
            }
        }
        let view = cloud_view(&cloud);
        self.write_cloud(&cloud).map_err(AuthError::Other)?;
        drop(cloud);
        drop(inner);
        if active_touched {
            *self.source.lock().await = "cloud-account".into();
        }
        Ok((view, active_touched))
    }

    pub async fn switch_cloud_account(
        &self,
        uid: &str,
    ) -> Result<TraeCloudAccountsView, AuthError> {
        self.switch_if_current(uid, None).await
    }

    pub async fn switch_if_current(
        &self,
        uid: &str,
        expected: Option<&str>,
    ) -> Result<TraeCloudAccountsView, AuthError> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err(AuthError::Other("账号标识不能为空。".into()));
        }
        let _renew = self.renew_lock.lock().await;
        {
            let inner = self.inner.lock().await;
            let mut cloud = self.cloud.lock().await;
            if let Some(current) = inner.as_ref() {
                let current_uid = credential_uid(current);
                if let Some(entry) = cloud
                    .accounts
                    .iter_mut()
                    .find(|entry| entry.uid == current_uid)
                {
                    if credential_is_newer(current, &entry.credential)
                        || entry.credential.token == current.token
                    {
                        entry.credential = current.clone();
                    }
                }
            }
        }
        if self.add_flow.lock().await.is_none() {
            if let Some(local) = self.read_local_login_opt() {
                if credential_uid(&local.credential) == uid {
                    self.apply_local_sync(&local).await;
                }
            }
        }
        let Some(mut target_initial) = ({
            let cloud = self.cloud.lock().await;
            cloud
                .accounts
                .iter()
                .find(|entry| entry.uid == uid)
                .cloned()
        }) else {
            return Err(AuthError::Other(
                "找不到该账号，请先在 Trae 客户端登录后导入。".into(),
            ));
        };
        if target_initial.credential.token.trim().is_empty() {
            return Err(AuthError::NoToken);
        }
        if needs_refresh(&target_initial.credential) {
            let local = if self.add_flow.lock().await.is_none() {
                self.read_local_login_opt()
            } else {
                None
            };
            let owns = local
                .as_ref()
                .is_some_and(|snap| credential_uid(&snap.credential) == uid);
            if let Some(snap) = &local {
                if owns && credential_is_newer(&snap.credential, &target_initial.credential) {
                    self.apply_local_sync(snap).await;
                    if let Some(updated) = self
                        .cloud
                        .lock()
                        .await
                        .accounts
                        .iter()
                        .find(|entry| entry.uid == uid)
                        .cloned()
                    {
                        target_initial = updated;
                    }
                }
            }
            if needs_refresh(&target_initial.credential) {
                let running = self.is_trae_running_for();
                let token_valid = jwt_expiry(&target_initial.credential.token)
                    .map_or(false, |exp| exp > now_secs());
                let retry_due = self.refresh_retry_due(uid).await;
                if !retry_due {
                    if !token_valid {
                        return Err(AuthError::Other(
                            "账号授权已失效，请在 Trae CN 重新登录后导入。".into(),
                        ));
                    }
                } else if !(owns && running && token_valid) {
                    match self.exchange_refresh_meta(&target_initial.credential).await {
                        Ok(outcome) => {
                            self.commit_refreshed_locked(
                                uid,
                                &target_initial.credential,
                                &outcome,
                                local.as_ref(),
                                owns,
                                running,
                            )
                            .await;
                        }
                        Err(error) => {
                            self.mark_cloud_refresh_error(uid, &target_initial.credential, &error)
                                .await;
                            if !token_valid {
                                let message = if matches!(error, AuthError::RefreshInvalid(_)) {
                                    error.to_string()
                                } else {
                                    format!("账号刷新失败：{error}")
                                };
                                return Err(AuthError::Other(message));
                            }
                        }
                    }
                }
            }
        }
        let mut inner = self.inner.lock().await;
        let mut cloud = self.cloud.lock().await;
        let Some(target) = cloud
            .accounts
            .iter()
            .find(|entry| entry.uid == uid)
            .cloned()
        else {
            return Err(AuthError::Other(
                "找不到该账号，请先在 Trae 客户端登录后导入。".into(),
            ));
        };
        if expected.is_some_and(|id| {
            cloud.active_uid.as_deref() != Some(id)
                || inner.as_ref().is_some_and(|c| credential_uid(c) != id)
        }) {
            return Err(AuthError::Other("当前账号已变更，取消自动切换。".into()));
        }
        let previous_active = cloud.active_uid.clone();
        cloud.active_uid = Some(uid.to_string());
        if let Err(error) = self.write_cloud(&cloud) {
            cloud.active_uid = previous_active;
            return Err(AuthError::Other(error));
        }
        let view = cloud_view(&cloud);
        *inner = Some(target.credential);
        drop(cloud);
        drop(inner);
        *self.source.lock().await = "cloud-account".into();
        Ok(view)
    }

    pub async fn rename_cloud_account(
        &self,
        uid: &str,
        name: &str,
    ) -> Result<TraeCloudAccountsView, AuthError> {
        let uid = uid.trim();
        let alias: String = name.trim().chars().take(32).collect();
        let _renew = self.renew_lock.lock().await;
        let mut cloud = self.cloud.lock().await;
        let mut next = cloud.clone();
        let Some(entry) = next.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            return Err(AuthError::Other("找不到该账号。".into()));
        };
        entry.alias = alias;
        self.write_cloud(&next).map_err(AuthError::Other)?;
        *cloud = next;
        Ok(cloud_view(&cloud))
    }

    pub async fn check_pool_account(
        &self,
        gateway: &super::gateway::Gateway,
        uid: &str,
        cleanup: bool,
    ) -> Result<super::pool::Health, String> {
        self.check_pool_account_inner(gateway, uid, cleanup, false)
            .await
    }

    /// Lightweight checks pass for accounts whose chat endpoint still refuses
    /// real turns, so explicit verification and backup validation send one
    /// tiny real conversation ("你好") before declaring the account usable.
    pub async fn check_pool_chat(
        &self,
        gateway: &super::gateway::Gateway,
        uid: &str,
    ) -> Result<super::pool::Health, String> {
        self.check_pool_account_inner(gateway, uid, false, true)
            .await
    }

    async fn check_pool_account_inner(
        &self,
        gateway: &super::gateway::Gateway,
        uid: &str,
        cleanup: bool,
        probe_chat: bool,
    ) -> Result<super::pool::Health, String> {
        use super::{gateway::GatewayError, pool::Health};
        let Some(mut credential) = self.cloud_credential_for(uid).await else {
            return Ok(Health::Unknown);
        };
        for attempt in 0..2 {
            let result = gateway.usage(&credential.token, &credential.user_id).await;
            let health = match result {
                Ok(payload) => {
                    let code = payload["code"]
                        .as_u64()
                        .or_else(|| payload["code"].as_str()?.parse().ok())
                        .unwrap_or(0);
                    match code {
                        401 | 403 | 429 => Health::http(code as u16),
                        4011 => Health::Unauthorized,
                        0 | 200 => {
                            let balance = Health::balance(
                                payload["balance_summary"][0]["total_balance"].as_f64(),
                            );
                            if probe_chat && balance == Health::Ready {
                                probe_trae_chat(gateway, &credential).await
                            } else {
                                balance
                            }
                        }
                        _ => Health::Unknown,
                    }
                }
                Err(GatewayError::Http { status, .. }) => Health::http(status),
                Err(GatewayError::Transport(_)) => Health::Network,
                Err(_) => Health::Unknown,
            };
            let _renew = self.renew_lock.lock().await;
            let Some(current) = self.cloud_credential_for(uid).await else {
                return Ok(Health::Unknown);
            };
            if current.token != credential.token
                || current.refresh_token != credential.refresh_token
            {
                credential = current;
                continue;
            }
            if health != Health::Unauthorized
                || attempt != 0
                || credential.refresh_token.trim().is_empty()
            {
                if matches!(health, Health::Ready | Health::Empty) {
                    self.clear_cloud_error(uid).await;
                }
                return Ok(health);
            }
            let local = self.read_local_login_opt();
            let owns = local
                .as_ref()
                .is_some_and(|s| credential_uid(&s.credential) == uid);
            if let Some(snap) = local
                .as_ref()
                .filter(|s| owns && credential_is_newer(&s.credential, &credential))
            {
                self.apply_local_sync(snap).await;
                credential = snap.credential.clone();
                continue;
            }
            let running = self.is_trae_running_for();
            if owns && running {
                return Ok(Health::Unauthorized);
            }
            match self.exchange_refresh_meta(&credential).await {
                Ok(outcome) => {
                    self.commit_refreshed_locked(
                        uid,
                        &credential,
                        &outcome,
                        local.as_ref(),
                        owns,
                        running,
                    )
                    .await;
                    credential = outcome.credential;
                }
                Err(error @ AuthError::RefreshInvalid(_)) => {
                    self.mark_cloud_refresh_error(uid, &credential, &error)
                        .await;
                    if cleanup {
                        self.remove_locked(uid).await.map_err(|e| e.to_string())?;
                        return Ok(Health::Removed);
                    }
                    return Ok(Health::Invalid);
                }
                Err(_) => return Ok(Health::Unknown),
            }
        }
        Ok(Health::Unknown)
    }

    pub async fn remove_cloud_account(
        &self,
        uid: &str,
    ) -> Result<TraeCloudAccountsView, AuthError> {
        let _renew = self.renew_lock.lock().await;
        self.remove_locked(uid.trim()).await
    }

    async fn remove_locked(&self, uid: &str) -> Result<TraeCloudAccountsView, AuthError> {
        let mut inner = self.inner.lock().await;
        let mut cloud = self.cloud.lock().await;
        let before = cloud.accounts.len();
        let inner_uid = inner.as_ref().map(credential_uid);
        let mut next = cloud.clone();
        next.accounts.retain(|entry| entry.uid != uid);
        if next.accounts.len() == before {
            return Err(AuthError::Other("找不到该账号。".into()));
        }
        // Removing the account in use is allowed: the user may have signed
        // out of it in Trae CN or simply wants it gone. The pool falls back
        // to its next account, or to no active account when it is now empty.
        let active_removed = next.active_uid.as_deref() == Some(uid)
            || inner_uid.as_deref() == Some(uid);
        if next.active_uid.as_deref() == Some(uid) {
            next.active_uid = next.accounts.first().map(|entry| entry.uid.clone());
        }
        self.write_cloud(&next).map_err(AuthError::Other)?;
        *cloud = next;
        let view = cloud_view(&cloud);
        if active_removed {
            let next_credential = cloud
                .active_uid
                .as_ref()
                .and_then(|active| cloud.accounts.iter().find(|entry| &entry.uid == active))
                .map(|entry| entry.credential.clone());
            *inner = next_credential;
            let source = if inner.is_some() {
                "cloud-account"
            } else {
                "none"
            };
            drop(cloud);
            drop(inner);
            *self.source.lock().await = source.to_string();
            return Ok(view);
        }
        Ok(view)
    }

    /// Refresh saved Trae accounts whose access token is near expiry, persisting
    /// rotated refresh tokens back into the encrypted vault. Before refreshing,
    /// pull the latest credential for the account logged into the Trae IDE and
    /// defer to a running IDE for its own account.
    pub async fn renew_cloud_if_due(&self) {
        if self.cloud_path.as_os_str().is_empty() {
            return;
        }
        if self.add_flow.lock().await.is_none() {
            let _renew = self.renew_lock.lock().await;
            self.sync_local_cloud_credential_locked().await;
        }
        let now = chrono::Utc::now().timestamp();
        let candidates: Vec<TraeCloudAccount> = {
            let cloud = self.cloud.lock().await;
            cloud
                .accounts
                .iter()
                .filter(|account| account.retry_after.map_or(true, |retry_at| now >= retry_at))
                .filter(|account| {
                    !account.credential.refresh_token.trim().is_empty()
                        && needs_refresh(&account.credential)
                })
                .cloned()
                .collect()
        };
        for account in candidates {
            let _renew = self.renew_lock.lock().await;
            let Some(current) = ({
                let cloud = self.cloud.lock().await;
                cloud
                    .accounts
                    .iter()
                    .find(|entry| entry.uid == account.uid)
                    .cloned()
            }) else {
                continue;
            };
            if !current
                .retry_after
                .map_or(true, |retry_at| chrono::Utc::now().timestamp() >= retry_at)
                || current.credential.refresh_token.trim().is_empty()
                || !needs_refresh(&current.credential)
            {
                continue;
            }
            let local = if self.add_flow.lock().await.is_none() {
                self.read_local_login_opt()
            } else {
                None
            };
            if let Some(snap) = &local {
                if credential_uid(&snap.credential) == current.uid
                    && credential_is_newer(&snap.credential, &current.credential)
                {
                    self.apply_local_sync(snap).await;
                    continue;
                }
            }
            let owns_current = local
                .as_ref()
                .is_some_and(|snap| credential_uid(&snap.credential) == current.uid);
            let running = self.is_trae_running_for();
            let token_valid =
                jwt_expiry(&current.credential.token).map_or(false, |exp| exp > now_secs());
            if owns_current && running && token_valid {
                continue;
            }
            match self.exchange_refresh_meta(&current.credential).await {
                Ok(outcome) => {
                    self.commit_refreshed_locked(
                        &current.uid,
                        &current.credential,
                        &outcome,
                        local.as_ref(),
                        owns_current,
                        running,
                    )
                    .await;
                }
                Err(error) => {
                    self.mark_cloud_refresh_error(&current.uid, &current.credential, &error)
                        .await;
                }
            }
        }
    }

    /// User-triggered manual renewal for every saved pool account. Unlike the
    /// background pass this forces token exchange even when the access token is
    /// not near expiry and ignores `retry_after` cooldowns. It never rotates
    /// tokens behind a running Trae IDE that owns the same login.
    pub async fn renew_cloud_all(&self) -> TraeCloudRenewReport {
        let uids: Vec<String> = {
            let cloud = self.cloud.lock().await;
            cloud.accounts.iter().map(|entry| entry.uid.clone()).collect()
        };
        let mut results = Vec::with_capacity(uids.len());
        for uid in uids {
            let attempt = tokio::time::timeout(
                Duration::from_secs(25),
                self.renew_one_cloud_manual(&uid),
            )
            .await;
            let result = match attempt {
                Ok(Ok(expires_at)) => TraeCloudRenewResult {
                    uid,
                    expires_at,
                    error: None,
                },
                Ok(Err(error)) => TraeCloudRenewResult {
                    uid,
                    expires_at: None,
                    error: Some(error.to_string()),
                },
                Err(_) => TraeCloudRenewResult {
                    uid,
                    expires_at: None,
                    error: Some("手动续签超时（25 秒）。".into()),
                },
            };
            results.push(result);
        }
        TraeCloudRenewReport { results }
    }

    async fn renew_one_cloud_manual(&self, uid: &str) -> Result<Option<String>, AuthError> {
        if self.add_flow.lock().await.is_some() {
            return Err(AuthError::Other("正在添加账号，请完成或取消后再手动续签。".into()));
        }
        let _renew = self.renew_lock.lock().await;
        if self.add_flow.lock().await.is_some() {
            return Err(AuthError::Other("正在添加账号，请完成或取消后再手动续签。".into()));
        }
        self.sync_local_cloud_credential_locked().await;

        let current = {
            let cloud = self.cloud.lock().await;
            cloud
                .accounts
                .iter()
                .find(|entry| entry.uid == uid)
                .cloned()
        };
        let Some(current) = current else {
            return Err(AuthError::Other("找不到该云端账号。".into()));
        };
        if current.credential.refresh_token.trim().is_empty() {
            return Err(AuthError::Refresh("缺少续期凭据（refreshToken），无法手动续签。".into()));
        }

        let local = self.read_local_login_opt();
        if let Some(snap) = &local {
            if credential_uid(&snap.credential) == current.uid
                && credential_is_newer(&snap.credential, &current.credential)
            {
                if self.apply_local_sync(snap).await {
                    let cloud = self.cloud.lock().await;
                    return Ok(cloud
                        .accounts
                        .iter()
                        .find(|entry| entry.uid == uid)
                        .and_then(|entry| expires_at(&entry.credential)));
                }
            }
        }

        let owns_current = local
            .as_ref()
            .is_some_and(|snap| credential_uid(&snap.credential) == current.uid);
        let running = self.is_trae_running_for();
        if owns_current && running {
            return Err(AuthError::Other(
                "该账号正由运行中的 Trae 客户端托管登录，请先退出 Trae 客户端后再手动续签。".into(),
            ));
        }

        match self.exchange_refresh_meta(&current.credential).await {
            Ok(outcome) => {
                self.commit_refreshed_locked(
                    &current.uid,
                    &current.credential,
                    &outcome,
                    local.as_ref(),
                    owns_current,
                    running,
                )
                .await;
                let cloud = self.cloud.lock().await;
                Ok(cloud
                    .accounts
                    .iter()
                    .find(|entry| entry.uid == uid)
                    .and_then(|entry| expires_at(&entry.credential)))
            }
            Err(error) => {
                let message = error.to_string();
                {
                    let mut cloud = self.cloud.lock().await;
                    if let Some(entry) = cloud
                        .accounts
                        .iter_mut()
                        .find(|entry| entry.uid == uid && entry.credential.token == current.credential.token)
                    {
                        entry.last_error = Some(format!("手动续签失败：{message}"));
                        let _ = self.write_cloud(&cloud);
                    }
                }
                Err(AuthError::Refresh(message))
            }
        }
    }

    /// Pull the live Trae CN login into the vault when it belongs to an existing
    /// pool account. Never adds an account and never changes `active_uid`.
    pub async fn sync_local_cloud_credential(&self) -> bool {
        if self.cloud_path.as_os_str().is_empty() || self.add_flow.lock().await.is_some() {
            return false;
        }
        let _renew = self.renew_lock.lock().await;
        self.sync_local_cloud_credential_locked().await
    }

    async fn sync_local_cloud_credential_locked(&self) -> bool {
        let Some(local) = self.read_local_login_opt() else {
            return false;
        };
        self.apply_local_sync(&local).await
    }

    fn read_local_login_opt(&self) -> Option<LocalTraeLogin> {
        #[cfg(test)]
        if let Some(path) = &self.local_storage_override {
            if path.as_os_str().is_empty() {
                return None;
            }
            return read_local_login_from(path).ok();
        }
        read_local_login().ok()
    }

    fn read_local_credential_fallback(&self) -> Result<Credential, AuthError> {
        #[cfg(test)]
        if let Some(path) = &self.local_storage_override {
            if path.as_os_str().is_empty() {
                return Err(AuthError::StorageNotFound);
            }
            return read_local_login_from(path).map(|local| local.credential);
        }
        read_local_credential()
    }

    fn trae_running_strict(&self) -> Result<bool, String> {
        #[cfg(test)]
        if let Some(value) = self.trae_running_override {
            return Ok(value);
        }
        trae_running_status()
    }

    fn is_trae_running_for(&self) -> bool {
        self.trae_running_strict().unwrap_or(false)
    }

    async fn refresh_retry_due(&self, uid: &str) -> bool {
        let cloud = self.cloud.lock().await;
        cloud
            .accounts
            .iter()
            .find(|entry| entry.uid == uid)
            .and_then(|entry| entry.retry_after)
            .map_or(true, |retry_at| chrono::Utc::now().timestamp() >= retry_at)
    }

    /// Apply a freshly read local Trae login snapshot to the vault entry with
    /// the same uid. Must be called while holding `renew_lock`.
    async fn apply_local_sync(&self, local: &LocalTraeLogin) -> bool {
        let uid = credential_uid(&local.credential);
        if uid.is_empty() || local.credential.token.trim().is_empty() {
            return false;
        }
        let mut inner = self.inner.lock().await;
        let mut cloud = self.cloud.lock().await;
        let mut next = cloud.clone();
        let Some(entry) = next.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            return false;
        };
        // A device-bound account (created by A3's OAuth login) owns an
        // independent credential chain registered to its virtual device. The
        // Trae CN client's local login for the same uid belongs to a different
        // device, so syncing it would orphan the device binding and bring
        // back the 9074 refusal. Keep the bound chain.
        if entry.credential.device.is_some() {
            return false;
        }
        let existing = entry.credential.clone();
        let newer = credential_is_newer(&local.credential, &existing);
        let same_token = local.credential.token == existing.token;
        if !newer && !same_token {
            return false;
        }
        let mut changed = false;
        if newer {
            entry.credential = local.credential.clone();
            changed = true;
        } else if entry.credential.refresh_token.trim().is_empty()
            && !local.credential.refresh_token.trim().is_empty()
        {
            entry.credential.refresh_token = local.credential.refresh_token.clone();
            changed = true;
        }
        if newer || same_token {
            if entry.login.as_ref().map(|login| login.envelope.as_deref())
                != Some(Some(local.envelope.as_str()))
            {
                entry.login = Some(local.snapshot());
                changed = true;
            }
        }
        if !changed {
            return false;
        }
        entry.last_error = None;
        entry.retry_after = None;
        let updated = entry.credential.clone();
        let active = next.active_uid.as_deref() == Some(uid.as_str());
        if self.write_cloud(&next).is_err() {
            return false;
        }
        *cloud = next;
        drop(cloud);
        if active {
            if let Some(current) = inner.as_ref() {
                if credential_uid(current) == uid
                    && (current.token == updated.token || credential_is_newer(&updated, current))
                {
                    *inner = Some(updated);
                }
            }
        }
        true
    }

    async fn commit_refreshed_locked(
        &self,
        uid: &str,
        stale: &Credential,
        outcome: &RefreshOutcome,
        local: Option<&LocalTraeLogin>,
        owns_current: bool,
        running: bool,
    ) {
        let next = outcome.credential.clone();
        let mut inner = self.inner.lock().await;
        let mut cloud = self.cloud.lock().await;
        let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            drop(cloud);
            let mut updated_inner = false;
            if let Some(current) = inner.as_mut() {
                if credential_uid(current) == uid
                    && (current.token == stale.token || credential_is_newer(&next, current))
                {
                    *current = next.clone();
                    updated_inner = true;
                }
            }
            drop(inner);
            if updated_inner && !running && owns_current {
                if let Some(snap) = local {
                    if credential_uid(&snap.credential) == uid {
                        self.write_back_local_login(snap, outcome).await;
                    }
                }
            }
            return;
        };
        let stale_matches = entry.credential.token == stale.token
            && entry.credential.refresh_token == stale.refresh_token;
        if !stale_matches && !credential_is_newer(&next, &entry.credential) {
            return;
        }
        if entry.login.is_none() {
            if let Some(snap) = local {
                if credential_uid(&snap.credential) == uid {
                    entry.login = Some(snap.snapshot());
                }
            }
        }
        entry.credential = next.clone();
        if let Some(snapshot) = entry.login.as_mut() {
            snapshot.mark_refreshed(outcome);
        }
        entry.last_error = None;
        entry.retry_after = None;
        let active = cloud.active_uid.as_deref() == Some(uid);
        let _ = self.write_cloud(&cloud);
        if active {
            if let Some(current) = inner.as_ref() {
                if credential_uid(current) == uid
                    && (current.token == stale.token || credential_is_newer(&next, current))
                {
                    *inner = Some(next.clone());
                }
            }
        }
        drop(cloud);
        drop(inner);
        if !running && owns_current {
            if let Some(snap) = local {
                if credential_uid(&snap.credential) == uid {
                    self.write_back_local_login(snap, outcome).await;
                }
            }
        }
    }

    async fn mark_cloud_refresh_error(&self, uid: &str, stale: &Credential, error: &AuthError) {
        let mut cloud = self.cloud.lock().await;
        let Some(entry) = cloud.accounts.iter_mut().find(|entry| entry.uid == uid) else {
            return;
        };
        if entry.credential.refresh_token != stale.refresh_token
            || entry.credential.token != stale.token
        {
            return;
        }
        let now = chrono::Utc::now().timestamp();
        if matches!(error, AuthError::RefreshInvalid(_)) {
            entry.last_error = Some("账号授权已失效，请在 Trae CN 重新登录后导入。".into());
            entry.retry_after = Some(now + CLOUD_INVALID_RETRY_SECS);
        } else {
            entry.last_error = Some(format!("自动续期未完成：{error}"));
            entry.retry_after = Some(now + CLOUD_RETRY_SECS);
        }
        let _ = self.write_cloud(&cloud);
    }

    async fn write_back_local_login(&self, local: &LocalTraeLogin, outcome: &RefreshOutcome) {
        if self.is_trae_running_for() {
            return;
        }
        let Ok((bom, text, _)) = read_storage_raw(&local.storage_path) else {
            return;
        };
        let Ok(current) = decode_login_text(&text) else {
            return;
        };
        if credential_uid(&current.credential) != credential_uid(&local.credential)
            || current.credential.token != local.credential.token
            || current.credential.refresh_token != local.credential.refresh_token
        {
            return;
        }
        let mut record = local.record.clone();
        apply_outcome_to_record(&mut record, outcome);
        let Ok(plaintext) = serde_json::to_string(&record) else {
            return;
        };
        let Ok(envelope) = encrypt_storage_value(&plaintext) else {
            return;
        };
        let Ok(updated_text) = replace_top_level_json_string_member(&text, STORAGE_KEY, &envelope)
        else {
            return;
        };
        if self.is_trae_running_for() {
            return;
        }
        let _ = write_storage_atomic(
            &local.storage_path,
            &encode_storage_text(bom, &updated_text),
        );
    }

    /// Back up and clear only the Trae CN login key without calling the IDE's
    /// logout API, then launch Trae so the user can sign in to another account.
    pub async fn prepare_add_account(&self) -> Result<TraeAddPrepared, AuthError> {
        if self.config_dir.as_os_str().is_empty() {
            return Err(AuthError::Other("当前环境无法添加 Trae 账号。".into()));
        }
        if self.trae_running_strict().map_err(AuthError::Other)? {
            return Err(AuthError::Other(
                "请先完全退出 Trae CN 客户端（包括托盘和后台进程）再添加账号。".into(),
            ));
        }
        let cancel_epoch = self.add_cancel_epoch.load(Ordering::SeqCst);
        let exe = find_trae_executable().ok_or_else(|| {
            AuthError::Other("未找到 Trae CN 客户端程序，请确认已安装 Trae CN。".into())
        })?;
        let storage_path = match find_storage_file() {
            Ok(path) => path,
            Err(AuthError::StorageNotFound) => {
                default_storage_path().ok_or(AuthError::StorageNotFound)?
            }
            Err(error) => return Err(error),
        };
        let _renew = self.renew_lock.lock().await;
        if self.add_cancel_epoch.load(Ordering::SeqCst) != cancel_epoch {
            return Err(AuthError::Other("已取消添加账号。".into()));
        }
        if self.trae_running_strict().map_err(AuthError::Other)? {
            return Err(AuthError::Other(
                "检测到 Trae CN 已启动，请先完全退出后再添加账号。".into(),
            ));
        }
        let existed = storage_path.exists();
        let (bom, text, raw_bytes, raw_login) = if existed {
            let (bom, text, raw_bytes) = read_storage_raw(&storage_path).map_err(AuthError::Io)?;
            let parsed = validate_json_text(&text).map_err(AuthError::Other)?;
            if !parsed.is_object() {
                return Err(AuthError::Other("Trae 登录文件格式异常。".into()));
            }
            let raw_login = parsed
                .get(STORAGE_KEY)
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty())
                .map(str::to_string);
            (bom, text, raw_bytes, raw_login)
        } else {
            (false, String::new(), Vec::new(), None)
        };
        let backup_dir = self.config_dir.join(TRAE_LOGIN_BACKUPS_DIR);
        std::fs::create_dir_all(&backup_dir)
            .map_err(|e| AuthError::Other(format!("无法创建登录备份目录：{e}")))?;
        let backup_string = if existed {
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
            let path = backup_dir.join(format!("storage-{stamp}.json"));
            write_storage_atomic(&path, &raw_bytes)
                .map_err(|e| AuthError::Other(format!("备份 Trae 登录文件失败：{e}")))?;
            path.to_string_lossy().to_string()
        } else {
            "（原登录文件不存在）".to_string()
        };
        if raw_login.is_some() {
            let local = decode_login_text(&text).map_err(|error| {
                AuthError::Other(format!(
                    "无法解析当前 Trae 登录态，未清理登录文件（已备份：{backup_string}）：{error}"
                ))
            })?;
            if credential_uid(&local.credential).is_empty()
                || local.credential.token.trim().is_empty()
            {
                return Err(AuthError::Other(format!(
                    "当前 Trae 登录态缺少账号信息，未清理登录文件（已备份：{backup_string}）。"
                )));
            }
            self.add_cloud_credential_locked(local.credential.clone(), Some(local.snapshot()))
                .await
                .map_err(|error| {
                    AuthError::Other(format!(
                        "保存当前 Trae 账号失败，未清理登录文件（已备份：{backup_string}）：{error}"
                    ))
                })?;
        }
        if self.add_cancel_epoch.load(Ordering::SeqCst) != cancel_epoch {
            return Err(AuthError::Other("已取消添加账号。".into()));
        }
        if self.trae_running_strict().map_err(AuthError::Other)? {
            return Err(AuthError::Other(
                "检测到 Trae CN 已启动，请先完全退出后再添加账号。".into(),
            ));
        }
        let restore_original = || -> Result<(), String> {
            if existed {
                write_storage_atomic(&storage_path, &raw_bytes)
            } else if storage_path.exists() {
                std::fs::remove_file(&storage_path).map_err(|e| e.to_string())
            } else {
                Ok(())
            }
        };
        if existed {
            let updated_text =
                remove_top_level_json_keys(&text, &[STORAGE_KEY]).map_err(AuthError::Other)?;
            let updated_bytes = encode_storage_text(bom, &updated_text);
            write_storage_atomic(&storage_path, &updated_bytes)
                .map_err(|e| AuthError::Other(format!("清理 Trae 登录状态失败：{e}")))?;
        }
        if self.add_cancel_epoch.load(Ordering::SeqCst) != cancel_epoch {
            let _ = restore_original();
            return Err(AuthError::Other("已取消添加账号。".into()));
        }
        let flow_id = self.add_flow_seq.fetch_add(1, Ordering::Relaxed);
        *self.add_flow.lock().await = Some(TraeAddFlow {
            id: flow_id,
            storage_path: storage_path.clone(),
            before_envelope: raw_login,
            started_at: chrono::Utc::now().timestamp(),
        });
        if let Err(error) = launch_trae(&exe) {
            let restored = restore_original();
            {
                let mut flow = self.add_flow.lock().await;
                if flow.as_ref().is_some_and(|item| item.id == flow_id) {
                    *flow = None;
                }
            }
            return match restored {
                Ok(()) => Err(AuthError::Other(format!(
                    "启动 Trae CN 失败，已恢复原登录文件：{error}"
                ))),
                Err(restore_error) => Err(AuthError::Other(format!(
                    "启动 Trae CN 失败，且恢复登录文件失败（备份：{backup_string}）：{error}；恢复错误：{restore_error}"
                ))),
            };
        }
        Ok(TraeAddPrepared {
            storage_path: storage_path.to_string_lossy().to_string(),
            backup_path: backup_string,
            cleared_keys: vec![STORAGE_KEY.to_string()],
            opened: true,
        })
    }

    /// Watch the Trae storage file for a new login after `prepare_add_account`.
    pub async fn poll_add_account(&self) -> Result<TraeAddPoll, AuthError> {
        let flow = self
            .add_flow
            .lock()
            .await
            .clone()
            .ok_or_else(|| AuthError::Other("没有正在进行的添加账号流程。".into()))?;
        if chrono::Utc::now().timestamp() - flow.started_at > 600 {
            let mut guard = self.add_flow.lock().await;
            if guard.as_ref().is_some_and(|item| item.id == flow.id) {
                *guard = None;
            }
            return Err(AuthError::Other(
                "等待 Trae 登录已超时，请重新点击“添加账号”。".into(),
            ));
        }
        let Ok((_bom, text, _)) = read_storage_raw(&flow.storage_path) else {
            return Ok(TraeAddPoll::pending());
        };
        let Ok(parsed) = validate_json_text(&text) else {
            return Ok(TraeAddPoll::pending());
        };
        let Some(raw) = parsed.get(STORAGE_KEY).and_then(|value| value.as_str()) else {
            return Ok(TraeAddPoll::pending());
        };
        if raw.trim().is_empty() || flow.before_envelope.as_deref() == Some(raw) {
            return Ok(TraeAddPoll::pending());
        }
        let Ok(local) = decode_login_text(&text) else {
            return Ok(TraeAddPoll::pending());
        };
        if credential_uid(&local.credential).is_empty() || local.credential.token.trim().is_empty()
        {
            return Ok(TraeAddPoll::pending());
        }
        if self.add_flow.lock().await.as_ref().map(|item| item.id) != Some(flow.id) {
            return Ok(TraeAddPoll::pending());
        }
        let snapshot = local.snapshot();
        let uid = credential_uid(&local.credential);
        let existed = self
            .cloud
            .lock()
            .await
            .accounts
            .iter()
            .any(|entry| entry.uid == uid);
        let (view, active_changed) = self
            .add_cloud_credential(local.credential, Some(snapshot))
            .await?;
        {
            let mut guard = self.add_flow.lock().await;
            if guard.as_ref().is_some_and(|item| item.id == flow.id) {
                *guard = None;
            }
        }
        Ok(TraeAddPoll {
            status: "added".into(),
            accounts: Some(view),
            active_changed,
            uid,
            existed,
        })
    }

    pub async fn cancel_add_account(&self) {
        self.add_cancel_epoch.fetch_add(1, Ordering::SeqCst);
        *self.add_flow.lock().await = None;
    }

    pub async fn source(&self) -> String {
        self.source.lock().await.clone()
    }

    pub async fn describe(&self) -> Result<CredentialSummary, AuthError> {
        let cred = self.get().await?;
        let exp = jwt_expiry(&cred.token);
        let expires_at =
            exp.and_then(|e| chrono::DateTime::from_timestamp(e as i64, 0).map(|d| d.to_rfc3339()));
        Ok(CredentialSummary {
            source: self.source().await,
            user_id_present: !cred.user_id.is_empty(),
            expires_at,
            expires_in_seconds: exp.map(|e| (e - now_secs()) as i64),
            refreshable: !cred.refresh_token.is_empty(),
        })
    }

    pub async fn get(&self) -> Result<Credential, AuthError> {
        {
            let mut guard = self.inner.lock().await;
            if guard.is_none() {
                *guard = Some(self.load().await?);
            }
            let cred = guard.as_ref().unwrap();
            if !needs_refresh(cred) {
                return Ok(cred.clone());
            }
        }
        let _renew = self.renew_lock.lock().await;
        let current = self.inner.lock().await.clone();
        let Some(current) = current else {
            let loaded = self.load().await?;
            *self.inner.lock().await = Some(loaded.clone());
            return Ok(loaded);
        };
        if !needs_refresh(&current) {
            return Ok(current);
        }
        let add_active = self.add_flow.lock().await.is_some();
        let local = if add_active {
            None
        } else {
            self.read_local_login_opt()
        };
        if let Some(snap) = &local {
            if credential_uid(&snap.credential) == credential_uid(&current)
                && credential_is_newer(&snap.credential, &current)
            {
                self.apply_local_sync(snap).await;
            }
        }
        let current = self.inner.lock().await.clone().unwrap_or(current);
        if !needs_refresh(&current) {
            return Ok(current);
        }
        let owns_current = local
            .as_ref()
            .is_some_and(|snap| credential_uid(&snap.credential) == credential_uid(&current));
        let running = self.is_trae_running_for();
        if owns_current
            && running
            && jwt_expiry(&current.token).map_or(false, |exp| exp > now_secs())
        {
            return Ok(current);
        }
        if !self.refresh_retry_due(&credential_uid(&current)).await {
            return Ok(current);
        }
        match self.exchange_refresh_meta(&current).await {
            Ok(outcome) => {
                let uid = credential_uid(&current);
                self.commit_refreshed_locked(
                    &uid,
                    &current,
                    &outcome,
                    local.as_ref(),
                    owns_current && !add_active,
                    running,
                )
                .await;
                let updated = self.inner.lock().await.clone();
                Ok(match updated {
                    Some(cred) if credential_uid(&cred) == uid => cred,
                    _ => outcome.credential,
                })
            }
            Err(error) => {
                self.mark_cloud_refresh_error(&credential_uid(&current), &current, &error)
                    .await;
                Ok(current)
            }
        }
    }

    pub async fn invalidate(&self) {
        let _renew = self.renew_lock.lock().await;
        let current = self.inner.lock().await.clone();
        if let Some(current) = current {
            match self.exchange_refresh_meta(&current).await {
                Ok(outcome) => {
                    let uid = credential_uid(&current);
                    self.commit_refreshed_locked(&uid, &current, &outcome, None, false, true)
                        .await;
                    if self.inner.lock().await.is_some() {
                        return;
                    }
                }
                Err(error) => {
                    self.mark_cloud_refresh_error(&credential_uid(&current), &current, &error)
                        .await;
                }
            }
        }
        *self.inner.lock().await = None;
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
                    device: None,
                });
            }
        }
        let cloud_credential = {
            let cloud = self.cloud.lock().await;
            cloud
                .active_uid
                .as_ref()
                .and_then(|uid| cloud.accounts.iter().find(|account| &account.uid == uid))
                .map(|account| account.credential.clone())
        };
        if let Some(credential) = cloud_credential {
            *self.source.lock().await = "cloud-account".into();
            return Ok(credential);
        }
        let credential = self.read_local_credential_fallback()?;
        *self.source.lock().await = "local-storage".into();
        Ok(credential)
    }

    async fn exchange_refresh_meta(
        &self,
        credential: &Credential,
    ) -> Result<RefreshOutcome, AuthError> {
        if credential.refresh_token.trim().is_empty() {
            return Err(AuthError::Refresh("缺少 refreshToken，无法续期。".into()));
        }
        let fresh = self.exchange(credential).await?;
        if let Some(result) = fresh.get("Result").filter(|value| value.is_object()) {
            let mut next = credential.clone();
            let Some(token) = result
                .get("Token")
                .or_else(|| result.get("token"))
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
            else {
                return Err(AuthError::Refresh("ExchangeToken 返回缺少 Token。".into()));
            };
            next.token = token.to_string();
            if let Some(rt) = result
                .get("RefreshToken")
                .or_else(|| result.get("refreshToken"))
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
            {
                next.refresh_token = rt.to_string();
            }
            let number = |names: &[&str]| -> Option<i64> {
                names.iter().find_map(|name| {
                    let value = result.get(*name)?;
                    value
                        .as_i64()
                        .or_else(|| value.as_f64().map(|number| number as i64))
                        .or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok()))
                })
            };
            return Ok(RefreshOutcome {
                credential: next,
                token_expire_at: number(&["TokenExpireAt", "tokenExpireAt"]),
                refresh_expire_at: number(&["RefreshExpireAt", "refreshExpireAt"]),
            });
        }
        let (code, message) = fresh
            .pointer("/ResponseMetadata/Error")
            .map(|error| {
                let code = error
                    .get("Code")
                    .map(|value| match value {
                        serde_json::Value::String(text) => text.clone(),
                        serde_json::Value::Number(number) => number.to_string(),
                        _ => String::new(),
                    })
                    .unwrap_or_default();
                let message = error
                    .get("Message")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                (code, message)
            })
            .unwrap_or_else(|| {
                (
                    fresh
                        .get("code")
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    fresh
                        .get("message")
                        .and_then(|value| value.as_str())
                        .unwrap_or("ExchangeToken 返回缺少 Result。")
                        .to_string(),
                )
            });
        let normalized = code.trim_matches('"');
        if matches!(
            normalized,
            "20101" | "20324" | "20315" | "20125" | "20126" | "20401" | "20403" | "30021" | "30022"
        ) {
            return Err(AuthError::RefreshInvalid(format!(
                "刷新令牌已失效（错误码 {normalized}）"
            )));
        }
        Err(AuthError::Refresh(format!(
            "ExchangeToken 失败：{code} {message}"
        )))
    }

    async fn exchange(&self, cred: &Credential) -> Result<serde_json::Value, AuthError> {
        // A device-bound account (created by A3's own OAuth login) must
        // refresh exactly as the installed client does: v3 ExchangeToken with
        // the same DeviceInfo and a DeviceProof signed by the device key the
        // login registered. Otherwise the server would see a different device
        // and could drop the account's device binding.
        if let Some(device) = cred.device.as_ref() {
            return self.exchange_device_bound(cred, device).await;
        }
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
        if resp.status().is_server_error() || matches!(resp.status().as_u16(), 408 | 429) {
            return Err(AuthError::Refresh(format!(
                "ExchangeToken HTTP {}",
                resp.status()
            )));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| AuthError::Refresh(e.to_string()))
    }

    /// v3 refresh for a device-bound account: `{ClientID, ClientSecret,
    /// RefreshToken, DeviceInfo, DeviceProof, IDEVersion}` to
    /// `/trae/api/v3/oauth/ExchangeToken`, signed over
    /// `POST\n/trae/api/v3/oauth/ExchangeToken\n{client_id}\n{refresh_token}\n{ts}\n{nonce}`.
    async fn exchange_device_bound(
        &self,
        cred: &Credential,
        device: &LoginDevice,
    ) -> Result<serde_json::Value, AuthError> {
        let path = "/trae/api/v3/oauth/ExchangeToken";
        let url = format!("{}{path}", cred.exchange_host.trim_end_matches('/'));
        let key = super::oauth_login::stored_device_key(device).ok_or_else(|| {
            AuthError::Refresh("账号的设备密钥损坏，无法续期。".into())
        })?;
        let proof = super::oauth_login::device_proof(
            &key,
            "POST",
            path,
            &cred.client_id,
            &cred.refresh_token,
        )
        .map_err(AuthError::Refresh)?;
        let identity = login_identity_from_device(device);
        let body = serde_json::json!({
            "ClientID": cred.client_id,
            "ClientSecret": "",
            "RefreshToken": cred.refresh_token,
            "DeviceInfo": super::oauth_login::device_info(&identity, &key.public_pem()),
            "DeviceProof": proof,
            "IDEVersion": super::oauth_login::LOGIN_APP_VERSION,
        });
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("x-cloudide-token", cred.token.as_str())
            .header("X-App-Id", super::gateway::APP_ID)
            .header("x-plugin-channel", "icube-ai")
            .json(&body)
            .send()
            .await
            .map_err(|e| AuthError::Refresh(e.to_string()))?;
        if resp.status().is_server_error() || matches!(resp.status().as_u16(), 408 | 429) {
            return Err(AuthError::Refresh(format!(
                "ExchangeToken HTTP {}",
                resp.status()
            )));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| AuthError::Refresh(e.to_string()))
    }
}

/// Rebuild the login identity recorded on a device binding.
pub fn login_identity_from_device(device: &LoginDevice) -> super::oauth_login::LoginIdentity {
    super::oauth_login::LoginIdentity {
        device_id: device.device_id.clone(),
        machine_id: device.machine_id.clone(),
        device_model: device.device_model.clone(),
        device_type: if device.device_type.is_empty() {
            "windows".into()
        } else {
            device.device_type.clone()
        },
        os_version: device.os_version.clone(),
        device_name: device.device_name.clone(),
        device_brand: device.device_brand.clone(),
        device_cpu: device.device_cpu.clone(),
        platform_code: if device.platform_code.is_empty() {
            "IDE_PC".into()
        } else {
            device.platform_code.clone()
        },
    }
}

fn needs_refresh(cred: &Credential) -> bool {
    match jwt_expiry(&cred.token) {
        Some(exp) => now_secs() >= exp - REFRESH_MARGIN_SECS as f64,
        None => false,
    }
}

pub type SharedStore = Arc<CredentialStore>;

fn trae_chat_probe_error(error: &super::gateway::GatewayError) -> super::pool::Health {
    use super::gateway::GatewayError;
    use super::pool::Health;
    match error {
        // A rejected generation can coexist with a valid account and quota.
        // Do not rotate a working login in response to this gateway refusal.
        GatewayError::Http { status, body } if super::error::trae_http_denial(*status, body)
            .is_some_and(|e| e.message == super::error::TRAE_U002) => Health::Rejected,
        GatewayError::Http { status, body } => super::pool::chat_failure(Some(*status), body),
        GatewayError::Catalog { code, message } => super::pool::chat_failure(
            None,
            &format!("{{\"code\":{code},\"message\":{message:?}}}"),
        ),
        GatewayError::Transport(_) => Health::Network,
        _ => Health::Unknown,
    }
}

/// Send one real conversation turn ("你好") through the same model wire and
/// headers normal requests use. Trying up to two lowest-multiplier models keeps
/// a single saturated model from looking like an unusable account.
async fn probe_trae_chat(
    gateway: &super::gateway::Gateway,
    credential: &Credential,
) -> super::pool::Health {
    use super::effort::Effort;
    use super::gateway;
    use super::pool::Health;

    let entries = match tokio::time::timeout(
        Duration::from_secs(12),
        gateway.fetch_catalog(&credential.token, &credential.user_id, "chat_v3"),
    )
    .await
    {
        Ok(Ok(entries)) if !entries.is_empty() => entries,
        Ok(Ok(_)) => return Health::Unknown,
        Ok(Err(error)) => return trae_chat_probe_error(&error),
        Err(_) => return Health::Network,
    };
    let mut models = gateway::visible_models(&entries, gateway.config.context_profile);
    if models.is_empty() {
        return Health::Unknown;
    }
    let rank = |model: &gateway::ModelInfo| model.credit_multiplier.unwrap_or(f64::INFINITY);
    models.sort_by(|a, b| {
        rank(a)
            .total_cmp(&rank(b))
            .then_with(|| a.config_name.cmp(&b.config_name))
    });
    models.truncate(2);
    let messages = match super::convert::to_trae_messages(Some(&json!([{
        "role": "user", "content": "你好"
    }]))) {
        Ok(messages) => messages,
        Err(_) => return Health::Unknown,
    };
    let mut last = Health::Unknown;
    for model in &models {
        let source = gateway::config_source(&entries, &model.config_name);
        let mut extra = Map::new();
        extra.insert("max_tokens".into(), json!(16));
        if model
            .efforts
            .as_deref()
            .is_some_and(|levels| levels.contains(&Effort::None))
        {
            extra.insert("reasoning_effort_level".into(), json!("none"));
        }
        let (body, _sid) = gateway::build_chat_body(
            &model.config_name,
            &model.wire,
            messages.clone(),
            source,
            extra,
        );
        let health =
            probe_trae_chat_model(gateway, body, &credential.token, &credential.user_id).await;
        match health {
            Health::Ready => return Health::Ready,
            Health::Unauthorized | Health::Network => return health,
            other => last = other,
        }
    }
    last
}

async fn probe_trae_chat_model(
    gateway: &super::gateway::Gateway,
    body: Value,
    token: &str,
    user_id: &str,
) -> super::pool::Health {
    use super::gateway;
    use super::pool::{chat_failure, Health};

    let attempt = async {
        let (response, _) = match gateway.stream_chat(body, token, user_id).await {
            Ok(ok) => ok,
            Err(error) => return trae_chat_probe_error(&error),
        };
        let mut events = Box::pin(gateway::read_events(response));
        while let Some(event) = events.next().await {
            match event.event.as_str() {
                "output" => {
                    let text = event
                        .data
                        .get("response")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty());
                    let reasoning = event
                        .data
                        .get("reasoning_content")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty());
                    let tools = event
                        .data
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|list| !list.is_empty());
                    if text || reasoning || tools {
                        return Health::Ready;
                    }
                }
                "done" => return Health::Unknown,
                "error" => {
                    if super::error::trae_denial(&event.data).is_some() {
                        return Health::Rejected;
                    }
                    let message = event
                        .data
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| event.data.to_string());
                    return chat_failure(None, &message);
                }
                _ => {
                    if event.data.get("code").is_some() || event.data.get("error").is_some() {
                        return chat_failure(None, &event.data.to_string());
                    }
                }
            }
        }
        Health::Unknown
    };
    match tokio::time::timeout(Duration::from_secs(18), attempt).await {
        Ok(health) => health,
        Err(_) => Health::Network,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_credential(uid: &str, token: &str) -> Credential {
        Credential {
            token: token.into(),
            user_id: uid.into(),
            refresh_token: format!("refresh-{uid}"),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: DEFAULT_EXCHANGE_HOST.into(),
            device: None,
        }
    }

    #[tokio::test]
    async fn pool_trae_detects_and_rechecks_before_cleanup() {
        use super::super::{
            gateway::{Gateway, GatewayConfig},
            pool::Health,
        };
        use axum::{http::StatusCode, routing::post, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/trae/api/v2/pay/ide_user_ent_usage",
                post(|headers: axum::http::HeaderMap| async move {
                    match headers["x-uid"].to_str().unwrap() {
                        "empty" => (
                            StatusCode::OK,
                            Json(json!({"balance_summary":[{"total_balance":0}]})),
                        ),
                        "good" => (
                            StatusCode::OK,
                            Json(json!({"balance_summary":[{"total_balance":3}]})),
                        ),
                        "limited" => (StatusCode::TOO_MANY_REQUESTS, Json(json!({}))),
                        _ => (StatusCode::UNAUTHORIZED, Json(json!({}))),
                    }
                }),
            )
            .route(
                "/cloudide/api/v3/trae/oauth/ExchangeToken",
                post(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"ResponseMetadata":{"Error":{"Code":"20101"}}})),
                    )
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut config = GatewayConfig::from_env();
        config.base_url = base.clone();
        let gateway = Gateway::new(config);
        let dir = tempfile::tempdir().unwrap();
        let mut cloud = TraeCloudAccountsFile::default();
        for uid in ["empty", "limited", "bad", "good"] {
            let mut c = sample_credential(uid, &format!("token-{uid}"));
            c.exchange_host = base.clone();
            c.refresh_token = format!("rt-{uid}");
            cloud.upsert(uid, &c, None, None);
        }
        cloud.active_uid = Some("empty".into());
        wb_session::save_json(&dir.path().join(CLOUD_ACCOUNTS_FILE), &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);
        for (uid, expected) in [
            ("empty", Health::Empty),
            ("limited", Health::Limited),
            ("good", Health::Ready),
        ] {
            assert_eq!(
                store.check_pool_account(&gateway, uid, true).await.unwrap(),
                expected
            );
        }
        assert_eq!(
            store
                .check_pool_account(&gateway, "bad", false)
                .await
                .unwrap(),
            Health::Invalid
        );
        assert_eq!(
            store
                .check_pool_account(&gateway, "bad", true)
                .await
                .unwrap(),
            Health::Removed
        );
        assert_eq!(store.cloud_accounts().await.accounts.len(), 3);
        store
            .switch_if_current("good", Some("empty"))
            .await
            .unwrap();
        assert!(store
            .switch_if_current("limited", Some("empty"))
            .await
            .is_err());
        assert_eq!(
            store.cloud_accounts().await.active_uid.as_deref(),
            Some("good")
        );
        task.abort();
    }

    #[tokio::test]
    async fn trae_rate_limit_cooldown_and_failover_switch_to_verified_backup() {
        use super::super::{
            gateway::{Gateway, GatewayConfig},
            pool::Health,
        };
        use axum::{routing::post, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/trae/api/v2/pay/ide_user_ent_usage",
            post(|| async { Json(json!({"balance_summary":[{"total_balance":5}]})) }),
        )
        .route("/api/ide/v1/get_detail_param", post(|| async {
            Json(json!({"config_info_list":[{
                "config_name":"test-model","config_source":1,
                "display_config":{"display_name":"Test"},
                "display_contact_config":"{\"consumption_rate\":{\"enable\":true,\"data\":{\"rate\":0.5}}}",
                "model_detail_list":[{"model_name":"test-model__max"}]
            }]}))
        }))
        .route("/api/ide/v2/llm_raw_chat", post(|| async {
            "event: output\ndata: {\"response\":\"你好\"}\n\nevent: done\ndata: {\"finish_reason\":\"stop\"}\n\n"
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut config = GatewayConfig::from_env();
        config.base_url = base.clone();
        let gateway = Gateway::new(config);
        let dir = tempfile::tempdir().unwrap();
        let mut cloud = TraeCloudAccountsFile::default();
        let a = sample_credential(
            "uid-a",
            &jwt_fixture("uid-a", 100, now_secs() as i64 + 86400),
        );
        let b = sample_credential(
            "uid-b",
            &jwt_fixture("uid-b", 100, now_secs() as i64 + 86400),
        );
        cloud.upsert("uid-a", &a, None, None);
        cloud.upsert("uid-b", &b, None, None);
        cloud.active_uid = Some("uid-a".into());
        wb_session::save_json(&dir.path().join(CLOUD_ACCOUNTS_FILE), &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);
        let until = chrono::Utc::now().timestamp() + 3600;
        store
            .record_account_limit("uid-a", Some("model-a"), until, "频率限制")
            .await;
        assert!(store.has_active_limit("uid-a", Some("model-a")).await);
        assert!(!store.has_active_limit("uid-a", Some("model-b")).await);
        let view = store.cloud_accounts().await;
        let a = view.accounts.iter().find(|a| a.uid == "uid-a").unwrap();
        assert_eq!(a.limits[0].until, until);
        let switched = store
            .failover_after_limit(&gateway, "uid-a", "model-a")
            .await
            .unwrap();
        assert_eq!(switched.as_deref(), Some("uid-b"));
        assert_eq!(store.active_uid().await.as_deref(), Some("uid-b"));
        assert_eq!(
            store
                .check_pool_account(&gateway, "uid-b", false)
                .await
                .unwrap(),
            Health::Ready
        );
        let reopened = CredentialStore::with_config_dir(dir.path());
        let a = reopened
            .cloud_accounts()
            .await
            .accounts
            .into_iter()
            .find(|a| a.uid == "uid-a")
            .unwrap();
        assert_eq!(a.limits[0].model.as_deref(), Some("model-a"));
        store
            .record_account_limit("uid-b", Some("model-a"), until, "频率限制")
            .await;
        store.clear_account_limit("uid-b", "model-a").await;
        assert!(!store.has_active_limit("uid-b", Some("model-a")).await);
        task.abort();
    }

    #[tokio::test]
    async fn trae_chat_probe_catches_refused_sessions_and_survives_busy_model() {
        use super::super::{
            gateway::{Gateway, GatewayConfig},
            pool::Health,
        };
        use axum::{
            http::StatusCode,
            response::{IntoResponse, Response},
            routing::post,
            Json, Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let refused = super::super::gateway::GatewayError::Http {
            status: 403,
            body: r#"{"code":4011,"message":"access_rejected [U002]"}"#.into(),
        };
        assert_eq!(trae_chat_probe_error(&refused), Health::Rejected);

        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/trae/api/v2/pay/ide_user_ent_usage", post(|headers: axum::http::HeaderMap| async move {
                let uid = headers["x-uid"].to_str().unwrap_or_default();
                let balance = if uid == "empty" { 0 } else { 5 };
                Json(json!({"balance_summary":[{"total_balance":balance}]}))
            }))
            .route("/api/ide/v1/get_detail_param", post(|| async {
                Json(json!({"config_info_list":[
                    {
                        "config_name":"cheap-one","config_source":1,
                        "display_config":{"display_name":"Cheap One"},
                        "display_contact_config":"{\"consumption_rate\":{\"enable\":true,\"data\":{\"rate\":0.01}}}",
                        "model_detail_list":[{"model_name":"cheap-one__max"}]
                    },
                    {
                        "config_name":"cheap-two","config_source":1,
                        "display_config":{"display_name":"Cheap Two"},
                        "display_contact_config":"{\"consumption_rate\":{\"enable\":true,\"data\":{\"rate\":0.02}}}",
                        "model_detail_list":[{"model_name":"cheap-two__max"}]
                    }
                ]}))
            }))
            .route("/api/ide/v2/llm_raw_chat", post(move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    let uid = headers.get("x-uid").and_then(|value| value.to_str().ok()).unwrap_or_default();
                    let model = body["model_name"].as_str().unwrap_or_default();
                    let hello = body["messages"][0]["content"][0]["text"] == "你好";
                    if !hello || body["max_tokens"] != 16 {
                        return (StatusCode::BAD_REQUEST, "missing hello probe").into_response();
                    }
                    match (uid, model) {
                        ("refused", _) => (
                            StatusCode::OK,
                            "event: error\ndata: {\"message\":\"request rejected by risk control\"}\n\n",
                        ).into_response(),
                        ("limited", _) | ("busy-first", "cheap-one") => (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"code":429,"message":"rate limit"})),
                        ).into_response(),
                        _ => (
                            StatusCode::OK,
                            "event: output\ndata: {\"response\":\"你好\"}\n\nevent: done\ndata: {\"finish_reason\":\"stop\"}\n\n",
                        ).into_response(),
                    }
                }
            }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut config = GatewayConfig::from_env();
        config.base_url = base.clone();
        let gateway = Gateway::new(config);
        let dir = tempfile::tempdir().unwrap();
        let mut cloud = TraeCloudAccountsFile::default();
        for uid in ["ready", "refused", "limited", "busy-first", "empty"] {
            let mut credential = sample_credential(uid, &format!("token-{uid}"));
            credential.exchange_host = base.clone();
            cloud.upsert(uid, &credential, None, None);
        }
        cloud.active_uid = Some("ready".into());
        wb_session::save_json(&dir.path().join(CLOUD_ACCOUNTS_FILE), &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);
        for (uid, expected) in [
            ("ready", Health::Ready),
            ("refused", Health::Rejected),
            ("limited", Health::Limited),
            ("busy-first", Health::Ready),
            ("empty", Health::Empty),
        ] {
            assert_eq!(
                store.check_pool_chat(&gateway, uid).await.unwrap(),
                expected,
                "{uid}"
            );
        }
        // The old lightweight check still misses a real-chat refusal; the new
        // probe is what catches it.
        assert_eq!(
            store
                .check_pool_account(&gateway, "refused", false)
                .await
                .unwrap(),
            Health::Ready
        );
        assert_eq!(
            store
                .check_pool_account(&gateway, "empty", false)
                .await
                .unwrap(),
            Health::Empty
        );
        assert!(calls.load(Ordering::SeqCst) >= 5);
        task.abort();
    }

    #[tokio::test]
    async fn cloud_accounts_import_switch_rename_remove() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let a = sample_credential("uid-a", "token-a");
        let b = sample_credential("uid-b", "token-b");
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-a", &a, None, None);
        cloud.active_uid = Some("uid-a".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let mut store = CredentialStore::with_config_dir(dir.path());
        store.local_storage_override = Some(dir.path().join("missing-storage.json"));
        store.trae_running_override = Some(false);
        assert_eq!(store.source().await, "cloud-account");
        assert_eq!(store.get().await.unwrap().token, "token-a");

        let view = store
            .import_cloud_credential(b.clone(), None)
            .await
            .unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("uid-b"));
        assert!(view
            .accounts
            .iter()
            .any(|item| item.uid == "uid-b" && item.active));
        assert!(view
            .accounts
            .iter()
            .any(|item| item.uid == "uid-a" && !item.active));
        assert_eq!(store.get().await.unwrap().token, "token-b");

        let view = store.switch_cloud_account("uid-a").await.unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert_eq!(store.get().await.unwrap().token, "token-a");

        let view = store.rename_cloud_account("uid-b", "本地 B").await.unwrap();
        assert!(view
            .accounts
            .iter()
            .any(|item| item.uid == "uid-b" && item.nickname == "本地 B"));

        // Re-importing the locally logged-in account switches back to it.
        let view = store
            .import_cloud_credential(b.clone(), None)
            .await
            .unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("uid-b"));
        assert!(view
            .accounts
            .iter()
            .any(|item| item.uid == "uid-b" && item.nickname == "本地 B"));

        // The account in use can be removed too: the pool falls back to its
        // next account and the live credential switches with it.
        let view = store.remove_cloud_account("uid-b").await.unwrap();
        assert_eq!(view.accounts.len(), 1);
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert_eq!(store.get().await.unwrap().token, "token-a");
        assert_eq!(store.source().await, "cloud-account");

        let reopened = CredentialStore::with_config_dir(dir.path());
        assert_eq!(reopened.get().await.unwrap().token, "token-a");
        let view = reopened.cloud_accounts().await;
        assert_eq!(view.accounts.len(), 1);
        assert!(view.accounts.iter().all(|item| item.uid != "uid-b"));

        // Removing the last remaining (active) account leaves the pool empty.
        let view = reopened.remove_cloud_account("uid-a").await.unwrap();
        assert!(view.accounts.is_empty());
        assert_eq!(view.active_uid, None);
        assert_eq!(reopened.source().await, "none");
    }

    #[tokio::test]
    async fn removing_the_active_account_keeps_the_next_one_usable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let a = sample_credential("uid-a", "token-a");
        let b = sample_credential("uid-b", "token-b");
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-a", &a, None, None);
        cloud.upsert("uid-b", &b, None, None);
        cloud.active_uid = Some("uid-b".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);
        assert_eq!(store.get().await.unwrap().token, "token-b");

        // uid-a is first in the list, so it becomes the active account.
        let view = store.remove_cloud_account("uid-b").await.unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert_eq!(store.get().await.unwrap().token, "token-a");
        assert_eq!(store.active_uid().await.as_deref(), Some("uid-a"));

        // A subsequent switch to a non-existent account fails cleanly.
        assert!(store.switch_cloud_account("uid-b").await.is_err());

        // Add a third account without making it active, then remove the
        // active one again: the remaining pool still yields an active account.
        let c = sample_credential("uid-c", "token-c");
        let (view, touched) = store.add_cloud_credential(c, None).await.unwrap();
        assert!(!touched);
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        let view = store.remove_cloud_account("uid-a").await.unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("uid-c"));
        assert_eq!(store.get().await.unwrap().token, "token-c");
    }

    #[tokio::test]
    async fn oauth_login_refreshes_active_credential_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::with_config_dir(dir.path());
        for (uid, token) in [("a", "old"), ("b", "other"), ("a", "new")] {
            let mut credential = sample_credential(uid, token);
            credential.device = Some(LoginDevice { device_id: uid.into(), ..Default::default() });
            store.register_oauth_account(credential, None).await.unwrap();
            let active = store.inner.lock().await;
            assert!(active.as_ref().unwrap().token == if uid == "b" { "old" } else { token });
        }
        let reopened = CredentialStore::with_config_dir(dir.path());
        assert_eq!(reopened.cloud_credential_for("a").await.unwrap().token, "new");
    }

    #[tokio::test]
    async fn cloud_credential_for_returns_only_the_requested_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let a = sample_credential("uid-a", "token-a");
        let b = sample_credential("uid-b", "token-b");
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-a", &a, None, None);
        cloud.upsert("uid-b", &b, None, None);
        cloud.active_uid = Some("uid-a".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let mut store = CredentialStore::with_config_dir(dir.path());
        store.local_storage_override = Some(dir.path().join("missing-storage.json"));
        store.trae_running_override = Some(false);
        assert_eq!(
            store.cloud_credential_for("uid-a").await.unwrap().token,
            "token-a"
        );
        assert_eq!(
            store.cloud_credential_for("uid-b").await.unwrap().token,
            "token-b"
        );
        assert!(store.cloud_credential_for("missing").await.is_none());
        assert_eq!(
            store.cloud_credential_for(" uid-b ").await.unwrap().user_id,
            "uid-b"
        );
    }

    #[tokio::test]
    async fn cloud_accounts_renew_in_background_and_persist_rotated_token() {
        use axum::{routing::post, Json, Router};
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(|Json(body): Json<serde_json::Value>| async move {
                let refresh = body["RefreshToken"].as_str().unwrap_or("").to_string();
                Json(serde_json::json!({"Result": {
                    "Token": format!("renewed-{refresh}"),
                    "RefreshToken": format!("next-{refresh}")
                }}))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let soon = now_secs() as i64 + 10;
        let jwt = format!(
            "h.{}.s",
            URL_SAFE_NO_PAD.encode(serde_json::json!({"exp": soon}).to_string())
        );
        let due = Credential {
            token: jwt,
            user_id: "uid-due".into(),
            refresh_token: "rt-due".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host,
            device: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-due", &due, None, None);
        cloud.active_uid = Some("uid-due".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let mut store = CredentialStore::with_config_dir(dir.path());
        store.local_storage_override = Some(dir.path().join("missing-storage.json"));
        store.trae_running_override = Some(false);
        store.renew_cloud_if_due().await;
        {
            let cloud = store.cloud.lock().await;
            let entry = cloud
                .accounts
                .iter()
                .find(|item| item.uid == "uid-due")
                .unwrap();
            assert_eq!(entry.credential.token, "renewed-rt-due");
            assert_eq!(entry.credential.refresh_token, "next-rt-due");
        }
        assert_eq!(store.get().await.unwrap().token, "renewed-rt-due");
        let reopened = CredentialStore::with_config_dir(dir.path());
        assert_eq!(reopened.get().await.unwrap().token, "renewed-rt-due");
        task.abort();
    }

    #[tokio::test]
    async fn manual_cloud_renew_forces_rotation_despite_fresh_tokens_and_cooldowns() {
        use axum::{routing::post, Json, Router};
        use std::sync::{Arc, Mutex};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = seen.clone();
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen_srv.clone();
                async move {
                    let refresh = body["RefreshToken"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(refresh.clone());
                    let uid = body["UserID"].as_str().unwrap_or("u").to_string();
                    let now = now_secs() as i64;
                    let new_jwt = jwt_fixture(&uid, now, now + 30 * 86_400);
                    Json(json!({"Result": {
                        "Token": new_jwt,
                        "RefreshToken": format!("next-{refresh}")
                    }}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let now = now_secs() as i64;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        let mut old_tokens = std::collections::HashMap::new();
        for (uid, rt) in [("uid-fresh", "rt-fresh"), ("uid-cool", "rt-cool")] {
            let token = jwt_fixture(uid, now - 100, now + 4 * 86_400);
            old_tokens.insert(uid.to_string(), token.clone());
            let c = Credential {
                token,
                user_id: uid.into(),
                refresh_token: rt.into(),
                client_id: DEFAULT_CLIENT_ID.into(),
                exchange_host: host.clone(),
                device: None,
            };
            cloud.upsert(uid, &c, None, None);
        }
        // Put one account into a 1-hour cooldown with an error: background renew
        // would skip it, manual renew must ignore the cooldown.
        {
            let entry = cloud.accounts.iter_mut().find(|e| e.uid == "uid-cool").unwrap();
            entry.last_error = Some("自动续期未完成：旧错误".into());
            entry.retry_after = Some(now + 3600);
        }
        cloud.active_uid = Some("uid-fresh".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let store = test_store(dir.path(), None, false);
        let report = store.renew_cloud_all().await;
        assert_eq!(report.results.len(), 2);
        for item in &report.results {
            assert!(item.error.is_none(), "manual renew failed: {item:?}");
            let ts = chrono::DateTime::parse_from_rfc3339(item.expires_at.as_deref().unwrap())
                .unwrap()
                .timestamp();
            assert!(ts >= now + 29 * 86_400, "expected extended expiry, got {ts}");
        }
        let called: Vec<String> = seen.lock().unwrap().clone();
        assert_eq!(called.len(), 2, "both accounts must exchange tokens despite fresh expiry/cooldown");
        {
            let c = store.cloud.lock().await;
            for e in &c.accounts {
                assert!(e.credential.refresh_token.starts_with("next-rt-"));
                assert_ne!(e.credential.token, old_tokens[&e.uid]);
                assert!(e.last_error.is_none() && e.retry_after.is_none());
            }
        }
        let reopened = CredentialStore::with_config_dir(dir.path());
        let persisted = reopened.cloud.lock().await;
        assert_eq!(persisted.accounts.len(), 2);
        assert!(persisted.accounts.iter().all(|e| e.credential.refresh_token.starts_with("next-rt-")));
        task.abort();
    }

    #[tokio::test]
    async fn manual_cloud_renew_never_rotates_running_ide_login_or_empty_refresh_token() {
        use axum::{routing::post, Json, Router};
        use std::sync::{Arc, Mutex};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = seen.clone();
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen_srv.clone();
                async move {
                    let refresh = body["RefreshToken"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(refresh.clone());
                    let now = now_secs() as i64;
                    Json(json!({"Result": {
                        "Token": jwt_fixture("u", now, now + 30 * 86_400),
                        "RefreshToken": format!("rot-{refresh}")
                    }}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let now = now_secs() as i64;
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("storage.json");
        let ide_token = jwt_fixture("uid-ide", now - 50, now + 4 * 86_400);
        write_storage_fixture_host(&storage, "uid-ide", &ide_token, "rt-ide", &host);

        let mut cloud = TraeCloudAccountsFile::default();
        let mk = |uid: &str, rt: &str| Credential {
            token: jwt_fixture(uid, now - 50, now + 4 * 86_400),
            user_id: uid.into(),
            refresh_token: rt.into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host.clone(),
            device: None,
        };
        // Local storage token matches the vault token exactly (not newer), owned by running Trae.
        let mut ide_cred = mk("uid-ide", "rt-ide");
        ide_cred.token = ide_token.clone();
        cloud.upsert("uid-ide", &ide_cred, None, None);
        cloud.upsert("uid-free", &mk("uid-free", "rt-free"), None, None);
        cloud.upsert("uid-nort", &mk("uid-nort", ""), None, None);
        wb_session::save_json(&dir.path().join(CLOUD_ACCOUNTS_FILE), &cloud, false).unwrap();

        let store = test_store(dir.path(), Some(&storage), true);
        let report = store.renew_cloud_all().await;
        assert_eq!(report.results.len(), 3);
        let by_uid = |uid: &str| report.results.iter().find(|r| r.uid == uid).unwrap();
        assert!(by_uid("uid-ide").error.as_deref().unwrap().contains("Trae"));
        assert!(by_uid("uid-free").error.is_none());
        assert!(by_uid("uid-nort").error.as_deref().unwrap().contains("refreshToken"));

        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls, vec!["rt-free".to_string()], "only the non-IDE-owned account may be exchanged");
        let c = store.cloud.lock().await;
        let ide_entry = c.accounts.iter().find(|e| e.uid == "uid-ide").unwrap();
        assert_eq!(ide_entry.credential.token, ide_token);
        assert_eq!(ide_entry.credential.refresh_token, "rt-ide");
        task.abort();
    }

    fn jwt_fixture(uid: &str, iat: i64, exp: i64) -> String {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD
                .encode(serde_json::json!({"data":{"id":uid},"iat":iat,"exp":exp}).to_string())
        )
    }

    fn write_storage_fixture(path: &Path, uid: &str, token: &str, refresh: &str) -> String {
        write_storage_fixture_host(path, uid, token, refresh, "https://api.trae.cn")
    }

    fn write_storage_fixture_host(
        path: &Path,
        uid: &str,
        token: &str,
        refresh: &str,
        host: &str,
    ) -> String {
        let record = json!({
            "token": token,
            "refreshToken": refresh,
            "userId": uid,
            "host": host,
            "expiredAt": "2099-01-01T00:00:00.000Z",
            "refreshExpiredAt": "2099-06-01T00:00:00.000Z",
            "tokenReleaseAt": "2026-12-17T00:00:00.000Z",
            "uidFusionInfo": {"businessUid": uid, "oldUid": uid, "newUid": uid, "businessStatus": 3},
            "userRegion": {"region": "CN", "_aiRegion": "CN"},
            "account": {"username": "tester", "scope": "marscode", "userTag": "cn"}
        });
        let envelope = encrypt_storage_value(&record.to_string()).unwrap();
        let text = format!(
            "{{\n  \"iCubeAuthInfo://icube.cloudide\": {},\n  \"iCubeAuthInfo://icube-dc:device\": \"keep-device-key\",\n  \"telemetry.machineId\": \"keep-machine\"\n}}\n",
            serde_json::to_string(&envelope).unwrap()
        );
        std::fs::write(path, text).unwrap();
        envelope
    }

    fn test_store(dir: &Path, storage: Option<&Path>, running: bool) -> CredentialStore {
        let mut store = CredentialStore::with_config_dir(dir);
        store.local_storage_override = Some(
            storage
                .map(Path::to_path_buf)
                .unwrap_or_else(|| dir.join("missing-storage.json")),
        );
        store.trae_running_override = Some(running);
        store
    }

    #[test]
    fn storage_envelope_encrypts_and_decrypts() {
        let plaintext = json!({
            "token": "token-值",
            "refreshToken": "refresh-token",
            "account": {"username": "tester"}
        })
        .to_string();
        let envelope = encrypt_storage_value(&plaintext).unwrap();
        let bytes = B64.decode(&envelope).unwrap();
        assert_eq!(&bytes[..6], &[0x74, 0x63, 0x05, 0x10, 0x00, 0x00]);
        assert_eq!(decrypt_storage_value(&envelope).unwrap(), plaintext);
    }

    #[test]
    fn top_level_json_helpers_preserve_other_members() {
        let payload = json!({
            "keep": {"nested": "value, } \" quoted"},
            STORAGE_KEY: "encrypted-looking, } string",
            "list": [1, {"x": 2}],
            "tail": "最后"
        });
        let original = serde_json::to_string_pretty(&payload).unwrap();
        let removed = remove_top_level_json_keys(&original, &[STORAGE_KEY]).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&removed).unwrap();
        assert!(parsed.get(STORAGE_KEY).is_none());
        assert_eq!(parsed["keep"]["nested"], payload["keep"]["nested"]);
        assert_eq!(parsed["list"][1]["x"], 2);

        let first_removed = remove_top_level_json_keys(&original, &["keep"]).unwrap();
        let first_parsed: serde_json::Value = serde_json::from_str(&first_removed).unwrap();
        assert!(first_parsed.get("keep").is_none());
        assert_eq!(first_parsed[STORAGE_KEY], "encrypted-looking, } string");

        let last_removed = remove_top_level_json_keys(&original, &["tail"]).unwrap();
        let last_parsed: serde_json::Value = serde_json::from_str(&last_removed).unwrap();
        assert!(last_parsed.get("tail").is_none());
        assert_eq!(last_parsed["list"][0], 1);

        let replaced = replace_top_level_json_string_member(&removed, "tail", "新值").unwrap();
        let reparsed: serde_json::Value = serde_json::from_str(&replaced).unwrap();
        assert_eq!(reparsed["tail"], "新值");
        assert_eq!(reparsed["keep"]["nested"], payload["keep"]["nested"]);
    }

    #[test]
    fn credential_newer_comparison() {
        let old = sample_credential("uid", &jwt_fixture("uid", 100, 200));
        let new = sample_credential("uid", &jwt_fixture("uid", 200, 300));
        assert!(credential_is_newer(&new, &old));
        assert!(!credential_is_newer(&old, &new));
        assert!(!credential_is_newer(&old, &old));
        let opaque = sample_credential("uid", "opaque");
        assert!(credential_is_newer(&new, &opaque));
        assert!(!credential_is_newer(&opaque, &new));
        assert!(!credential_is_newer(
            &opaque,
            &sample_credential("uid", "opaque-2")
        ));
    }

    #[tokio::test]
    async fn cloud_add_account_does_not_switch_active() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let a = sample_credential("uid-a", "token-a");
        let b = sample_credential("uid-b", "token-b");
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-a", &a, None, None);
        cloud.active_uid = Some("uid-a".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let store = test_store(dir.path(), None, false);
        let (view, active_touched) = store.add_cloud_credential(b.clone(), None).await.unwrap();
        assert!(!active_touched);
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert!(view
            .accounts
            .iter()
            .any(|item| item.uid == "uid-b" && !item.active));
        assert_eq!(store.get().await.unwrap().token, "token-a");

        let reopened = CredentialStore::with_config_dir(dir.path());
        let view = reopened.cloud_accounts().await;
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert_eq!(view.accounts.len(), 2);

        let fresh = CredentialStore::new();
        let (view, active_touched) = fresh.add_cloud_credential(b, None).await.unwrap();
        assert!(active_touched);
        assert_eq!(view.active_uid.as_deref(), Some("uid-b"));
    }

    #[tokio::test]
    async fn sync_local_credential_adopts_newer_and_preserves_alias() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let now = now_secs() as i64;
        let old_token = jwt_fixture("uid-sync", 1_000, now + 10 * 86400);
        let new_token = jwt_fixture("uid-sync", 2_000, now + 14 * 86400);
        let old = Credential {
            token: old_token.clone(),
            user_id: "uid-sync".into(),
            refresh_token: "rt-old".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: DEFAULT_EXCHANGE_HOST.into(),
            device: None,
        };
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-sync", &old, None, None);
        cloud.accounts[0].alias = "我的账号".into();
        cloud.active_uid = Some("uid-sync".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let storage = dir.path().join("storage.json");
        let envelope = write_storage_fixture(&storage, "uid-sync", &new_token, "rt-new");
        let store = test_store(dir.path(), Some(&storage), false);
        assert!(store.sync_local_cloud_credential().await);
        {
            let cloud = store.cloud.lock().await;
            let entry = &cloud.accounts[0];
            assert_eq!(entry.credential.token, new_token);
            assert_eq!(entry.credential.refresh_token, "rt-new");
            assert_eq!(entry.alias, "我的账号");
            assert_eq!(
                entry
                    .login
                    .as_ref()
                    .and_then(|login| login.envelope.as_deref()),
                Some(envelope.as_str())
            );
        }
        assert_eq!(store.get().await.unwrap().token, new_token);
        assert!(matches!(store.get().await.unwrap().token.as_str(), s if s == new_token));

        let reopened = CredentialStore::with_config_dir(dir.path());
        assert_eq!(reopened.get().await.unwrap().token, new_token);

        // An older storage snapshot must never downgrade the vault.
        let older_token = jwt_fixture("uid-sync", 1_500, now + 12 * 86400);
        write_storage_fixture(&storage, "uid-sync", &older_token, "rt-older");
        assert!(!store.sync_local_cloud_credential().await);
        assert_eq!(store.get().await.unwrap().token, new_token);

        // Missing login key is a no-op.
        std::fs::write(&storage, "{\"other\": 1}\n").unwrap();
        assert!(!store.sync_local_cloud_credential().await);
        assert_eq!(store.get().await.unwrap().token, new_token);
    }

    #[tokio::test]
    async fn poll_add_account_adds_without_switching_active() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let a = sample_credential("uid-a", "token-a");
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-a", &a, None, None);
        cloud.active_uid = Some("uid-a".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);

        let storage = dir.path().join("storage.json");
        std::fs::write(&storage, "{\"other\": 1}\n").unwrap();
        *store.add_flow.lock().await = Some(TraeAddFlow {
            id: 1,
            storage_path: storage.clone(),
            before_envelope: None,
            started_at: chrono::Utc::now().timestamp(),
        });
        assert_eq!(store.poll_add_account().await.unwrap().status, "pending");

        let old_envelope = write_storage_fixture(&storage, "uid-old", "token-old", "rt-old");
        *store.add_flow.lock().await = Some(TraeAddFlow {
            id: 2,
            storage_path: storage.clone(),
            before_envelope: Some(old_envelope.clone()),
            started_at: chrono::Utc::now().timestamp(),
        });
        assert_eq!(store.poll_add_account().await.unwrap().status, "pending");

        let now = now_secs() as i64;
        let new_token = jwt_fixture("uid-new", 2_000, now + 14 * 86400);
        write_storage_fixture(&storage, "uid-new", &new_token, "rt-new");
        let poll = store.poll_add_account().await.unwrap();
        assert_eq!(poll.status, "added");
        assert!(!poll.active_changed);
        assert_eq!(poll.uid, "uid-new");
        assert!(!poll.existed, "a brand-new login is reported as not existing before");
        let view = poll.accounts.unwrap();
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert!(view
            .accounts
            .iter()
            .any(|item| item.uid == "uid-new" && !item.active));
        assert!(store.add_flow.lock().await.is_none());
        assert_eq!(store.get().await.unwrap().token, "token-a");
    }

    #[tokio::test]
    async fn poll_add_account_marks_relogin_of_existing_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let old = sample_credential("uid-a", "token-old");
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-a", &old, None, None);
        cloud.active_uid = Some("uid-a".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);

        let storage = dir.path().join("storage.json");
        let before = write_storage_fixture(&storage, "uid-other", "token-other", "rt-other");
        *store.add_flow.lock().await = Some(TraeAddFlow {
            id: 7,
            storage_path: storage.clone(),
            before_envelope: Some(before),
            started_at: chrono::Utc::now().timestamp(),
        });
        let now = now_secs() as i64;
        let fresh = jwt_fixture("uid-a", 2_000, now + 14 * 86400);
        write_storage_fixture(&storage, "uid-a", &fresh, "rt-fresh");
        let poll = store.poll_add_account().await.unwrap();
        assert_eq!(poll.status, "added");
        assert_eq!(poll.uid, "uid-a");
        assert!(poll.existed, "re-login of an account already in the pool is not new");
        let view = poll.accounts.unwrap();
        assert_eq!(view.accounts.len(), 1, "re-login updates the entry instead of adding one");
        assert_eq!(view.active_uid.as_deref(), Some("uid-a"));
        assert!(store.add_flow.lock().await.is_none());
    }

    #[tokio::test]
    async fn renew_invalid_refresh_token_is_terminal() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"ResponseMetadata":{"Error":{"Code":"20101","Message":"invalid"}}})),
                    )
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let now = now_secs() as i64;
        let due = Credential {
            token: jwt_fixture("uid-bad", now - 100, now + 10),
            user_id: "uid-bad".into(),
            refresh_token: "rt-bad".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host,
            device: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-bad", &due, None, None);
        cloud.active_uid = Some("uid-bad".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);
        store.renew_cloud_if_due().await;
        {
            let cloud = store.cloud.lock().await;
            let entry = &cloud.accounts[0];
            assert!(entry
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("授权已失效"));
            assert!(entry.retry_after.unwrap_or(0) > now + 20 * 86400);
        }
        store.renew_cloud_if_due().await;
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let _ = store.get().await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        task.abort();
    }

    #[tokio::test]
    async fn renew_syncs_newer_local_login_without_exchange() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"Result":{"Token":"unexpected","RefreshToken":"unexpected"}}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let now = now_secs() as i64;
        let old_token = jwt_fixture("uid-live", 1_000, now + 30);
        let new_token = jwt_fixture("uid-live", 2_000, now + 14 * 86400);
        let old = Credential {
            token: old_token,
            user_id: "uid-live".into(),
            refresh_token: "rt-old".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host,
            device: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-live", &old, None, None);
        cloud.active_uid = Some("uid-live".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let storage = dir.path().join("storage.json");
        write_storage_fixture(&storage, "uid-live", &new_token, "rt-local");
        let store = test_store(dir.path(), Some(&storage), false);
        store.renew_cloud_if_due().await;
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        assert_eq!(store.get().await.unwrap().token, new_token);
        task.abort();
    }

    #[tokio::test]
    async fn get_refreshes_local_storage_fallback_without_vault_entry() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let now = now_secs() as i64;
        let renewed_token = jwt_fixture("uid-fallback", now + 100, now + 14 * 86400);
        let renewed_for_server = renewed_token.clone();
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move || {
                let counter = counter.clone();
                let renewed = renewed_for_server.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"Result":{
                        "Token": renewed,
                        "RefreshToken": "next-fallback",
                        "TokenExpireAt": (now + 14 * 86400) * 1000,
                        "RefreshExpireAt": (now + 180 * 86400) * 1000
                    }}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let soon = jwt_fixture("uid-fallback", 1_000, now + 10);
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("storage.json");
        write_storage_fixture_host(&storage, "uid-fallback", &soon, "rt-fallback", &host);
        let mut store = CredentialStore::with_config_dir(dir.path());
        store.local_storage_override = Some(storage.clone());
        store.trae_running_override = Some(false);
        *store.inner.lock().await = None;
        *store.cloud.lock().await = TraeCloudAccountsFile::default();

        let cred = store.get().await.unwrap();
        assert_eq!(cred.token, renewed_token);
        assert_eq!(cred.refresh_token, "next-fallback");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.inner.lock().await.as_ref().unwrap().token,
            renewed_token
        );
        let local = read_local_login_from(&storage).unwrap();
        assert_eq!(local.credential.token, renewed_token);
        task.abort();
    }

    #[tokio::test]
    async fn explicit_refresh_retries_failed_renewal_and_clears_stale_error() {
        use axum::{routing::post, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let renewed = jwt_fixture(
            "uid-due",
            now_secs() as i64 + 100,
            now_secs() as i64 + 14 * 86400,
        );
        let renewed_for_server = renewed.clone();
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move || {
                let renewed = renewed_for_server.clone();
                async move {
                    Json(json!({"Result": {
                        "Token": renewed,
                        "RefreshToken": "next-rt",
                        "TokenExpireAt": (now_secs() as i64 + 14 * 86400) * 1000,
                        "RefreshExpireAt": (now_secs() as i64 + 180 * 86400) * 1000
                    }}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let now = now_secs() as i64;
        let soon = jwt_fixture("uid-due", now - 100, now + 10);
        let due = Credential {
            token: soon,
            user_id: "uid-due".into(),
            refresh_token: "rt-due".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host,
            device: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-due", &due, None, None);
        cloud.accounts[0].last_error = Some("自动续期未完成：temporary".into());
        cloud.accounts[0].retry_after = Some(now + 3600);
        cloud.active_uid = Some("uid-due".into());
        wb_session::save_json(&path, &cloud, false).unwrap();

        let store = test_store(dir.path(), None, false);
        store.refresh_cloud_status().await;
        let view = store.cloud_accounts().await;
        let account = view.accounts.iter().find(|a| a.uid == "uid-due").unwrap();
        assert!(account.last_error.is_none());
        {
            let cloud = store.cloud.lock().await;
            let entry = &cloud.accounts[0];
            assert_eq!(entry.credential.token, renewed);
            assert_eq!(entry.credential.refresh_token, "next-rt");
            assert!(entry.retry_after.is_none());
        }
        assert_eq!(store.get().await.unwrap().token, renewed);

        // A later quota success clears an availability error on a usable account.
        let mut cloud = store.cloud.lock().await;
        cloud.accounts[0].last_error = Some("old error".into());
        cloud.accounts[0].retry_after = Some(now + 600);
        drop(cloud);
        store.clear_cloud_error("uid-due").await;
        assert!(store.cloud_accounts().await.accounts[0]
            .last_error
            .is_none());
        task.abort();
    }

    #[tokio::test]
    async fn renew_defers_to_running_trae_and_writes_back_when_closed() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let now = now_secs() as i64;
        let renewed_token = jwt_fixture("uid-own", now + 100, now + 14 * 86400);
        let renewed_for_server = renewed_token.clone();
        let app = Router::new().route(
            "/cloudide/api/v3/trae/oauth/ExchangeToken",
            post(move || {
                let counter = counter.clone();
                let renewed = renewed_for_server.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"Result":{
                        "Token": renewed,
                        "RefreshToken": "next-rt",
                        "TokenExpireAt": (now + 14 * 86400) * 1000,
                        "RefreshExpireAt": (now + 180 * 86400) * 1000
                    }}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let own_token = jwt_fixture("uid-own", 1_000, now + 600);
        let own = Credential {
            token: own_token.clone(),
            user_id: "uid-own".into(),
            refresh_token: "rt-own".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host,
            device: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-own", &own, None, None);
        cloud.active_uid = Some("uid-own".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let storage = dir.path().join("storage.json");
        write_storage_fixture(&storage, "uid-own", &own_token, "rt-own");
        let mut store = test_store(dir.path(), Some(&storage), true);
        store.renew_cloud_if_due().await;
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        assert_eq!(store.get().await.unwrap().token, own_token);

        store.trae_running_override = Some(false);
        store.renew_cloud_if_due().await;
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        {
            let cloud = store.cloud.lock().await;
            let entry = &cloud.accounts[0];
            assert_eq!(entry.credential.token, renewed_token);
            assert_eq!(entry.credential.refresh_token, "next-rt");
            assert!(entry.last_error.is_none());
        }
        let local = read_local_login_from(&storage).unwrap();
        assert_eq!(local.credential.token, renewed_token);
        assert_eq!(local.credential.refresh_token, "next-rt");
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&storage).unwrap()).unwrap();
        assert_eq!(raw["iCubeAuthInfo://icube-dc:device"], "keep-device-key");
        assert_eq!(raw["telemetry.machineId"], "keep-machine");
        task.abort();
    }

    #[tokio::test]
    async fn device_bound_account_refreshes_with_device_info_and_signed_proof() {
        use axum::extract::State;
        use axum::routing::post;
        use axum::{Json, Router};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Seen {
            bodies: Arc<Mutex<Vec<Value>>>,
            headers: Arc<Mutex<Vec<(String, String)>>>,
        }
        async fn exchange(
            State(seen): State<Seen>,
            headers: axum::http::HeaderMap,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            seen.bodies.lock().unwrap().push(body);
            seen.headers.lock().unwrap().push((
                "x-cloudide-token".into(),
                headers
                    .get("x-cloudide-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string(),
            ));
            Json(json!({"Result":{
                "Token":"tok-new","RefreshToken":"rt-new","RefreshExpireAt":1814027377555_i64,
                "TokenExpireAt":1799684977555_i64
            }}))
        }
        let seen = Seen::default();
        let app = Router::new()
            .route("/trae/api/v3/oauth/ExchangeToken", post(exchange))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let key = super::super::oauth_login::DeviceKey::generate().unwrap();
        let identity = super::super::oauth_login::LoginIdentity {
            device_id: "6601568540728640".into(),
            machine_id: "7eec13fce5d4d9d8754ac65b2f0633d716208042673e9108557b3ff55688d8ad".into(),
            device_model: "83NN".into(),
            device_type: "windows".into(),
            os_version: "Windows 11".into(),
            device_name: "vdev-01".into(),
            device_brand: "LENOVO".into(),
            device_cpu: "Intel(R) Core(TM) i7-14650HX".into(),
            platform_code: "IDE_PC".into(),
        };
        let now = now_secs() as i64;
        let mut due = Credential {
            token: jwt_fixture("uid-bound", now - 100, now + 10),
            user_id: "uid-bound".into(),
            refresh_token: "rt-old".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_host: host.clone(),
            device: None,
        };
        due.device = Some(LoginDevice {
            device_id: identity.device_id.clone(),
            machine_id: identity.machine_id.clone(),
            device_model: identity.device_model.clone(),
            device_type: identity.device_type.clone(),
            os_version: identity.os_version.clone(),
            device_name: identity.device_name.clone(),
            device_brand: identity.device_brand.clone(),
            device_cpu: identity.device_cpu.clone(),
            platform_code: identity.platform_code.clone(),
            public_key: base64::engine::general_purpose::STANDARD.encode(key.public_key()),
            private_key: key.pkcs8_base64(),
            registered_at: "2026-12-29T00:00:00.000Z".into(),
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOUD_ACCOUNTS_FILE);
        let mut cloud = TraeCloudAccountsFile::default();
        cloud.upsert("uid-bound", &due, None, None);
        cloud.active_uid = Some("uid-bound".into());
        wb_session::save_json(&path, &cloud, false).unwrap();
        let store = test_store(dir.path(), None, false);
        store.renew_cloud_if_due().await;

        let bodies = seen.bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1, "device-bound account refreshes via v3 ExchangeToken");
        let body = &bodies[0];
        assert_eq!(body["ClientID"], DEFAULT_CLIENT_ID);
        assert_eq!(body["RefreshToken"], "rt-old");
        assert_eq!(body["ClientSecret"], "");
        assert_eq!(body["IDEVersion"], super::super::oauth_login::LOGIN_APP_VERSION);
        let info = &body["DeviceInfo"];
        assert_eq!(info["DeviceID"], "6601568540728640");
        assert_eq!(info["MachineID"], identity.machine_id);
        assert_eq!(info["DeviceName"], "vdev-01");
        assert_eq!(info["DevicePublicKey"], key.public_pem());
        let proof = &body["DeviceProof"];
        // Signature covers METHOD\nPATH\nClientID\nRefreshToken\ntimestamp\nnonce.
        let message = format!(
            "POST\n/trae/api/v3/oauth/ExchangeToken\n{}\nrt-old\n{}\n{}",
            DEFAULT_CLIENT_ID,
            proof["Timestamp"].as_u64().unwrap(),
            proof["Nonce"].as_str().unwrap()
        );
        let signature = base64::engine::general_purpose::STANDARD
            .decode(proof["Signature"].as_str().unwrap())
            .unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            key.public_key(),
        )
        .verify(message.as_bytes(), &signature)
        .unwrap();
        let headers = seen.headers.lock().unwrap().clone();
        assert_eq!(headers[0].1, due.token, "the current access token goes in x-cloudide-token");

        // The rotated credential keeps the device binding and the new tokens.
        let stored = store.cloud.lock().await.accounts[0].credential.clone();
        assert_eq!(stored.token, "tok-new");
        assert_eq!(stored.refresh_token, "rt-new");
        let device = stored.device.expect("device binding survives refresh");
        assert_eq!(device.device_id, "6601568540728640");
        assert_eq!(device.private_key, key.pkcs8_base64());
        task.abort();
    }
}
