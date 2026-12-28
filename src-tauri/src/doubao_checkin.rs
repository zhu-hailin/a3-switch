//! Doubao desktop daily check-in over plain HTTP.
//!
//! The Doubao desktop activity page is an ordinary web page that talks to
//! `https://www.doubao.com/alice/ug/campaign/...` with the desktop session
//! cookie plus a fixed set of public query parameters. Reverse-engineered
//! request flow (identical for the official 2.41.16 and 2.42.14 clients):
//!
//! 1. `POST /alice/ug/campaign/v3/detail/` with `{"campaign_group_code":
//!    "pc_incentive_task_mvp_v3"}` returns `tasks[]`; the daily check-in task
//!    has `campaign_code == "daily_signin"` and exposes
//!    `daily_checkin.checked_in_today` plus the reward.
//! 2. If not checked in, `POST /alice/ug/campaign/landing/checkin` with
//!    `{"scene": "pc_incentive_task_mvp_v3"}` performs the claim once.
//!
//! No `a_bogus`/`msToken` signature is needed for either read or claim, so the
//! whole flow runs in-process with `reqwest`: no browser, no page, no click.
//! The claim is sent at most once per run and never retried.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::{c_char, c_int, c_uchar, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const ORIGIN: &str = "https://www.doubao.com";
const CHECKIN_GROUP: &str = "pc_incentive_task_mvp_v3";
const DETAIL_PATH: &str = "/alice/ug/campaign/v3/detail/";
const CHECKIN_PATH: &str = "/alice/ug/campaign/landing/checkin";
const CODE_SYSTEM_ERROR: i64 = 710010702;

#[derive(Clone, Debug, Default)]
pub struct LocalStatus {
    pub connected: bool,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    /// `claimed`, `already`, `unavailable` or `error`.
    pub status: String,
    pub message: String,
    pub reward: Option<i64>,
    pub streak: Option<i64>,
}

#[derive(Clone)]
struct Cookie {
    name: String,
    value: String,
}

struct Session {
    cookies: Vec<Cookie>,
    native_version: String,
    device_id: String,
}

pub fn local_status() -> LocalStatus {
    match load_session() {
        Ok(session) => LocalStatus {
            connected: true,
            note: format!("豆包桌面端已登录 · {}", session.native_version),
        },
        Err(note) => LocalStatus {
            connected: false,
            note,
        },
    }
}

fn user_data_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("DOUBAO_USER_DATA_DIR") {
        let path = PathBuf::from(explicit);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Doubao")
        .join("User Data")
}

fn text_field(value: &Value) -> String {
    value.as_str().unwrap_or("").trim().to_string()
}

fn load_session() -> Result<Session, String> {
    let udd = user_data_dir();
    let local_state_path = udd.join("Local State");
    if !local_state_path.exists() {
        return Err("未检测到豆包桌面端登录".into());
    }
    let state: Value = std::fs::read_to_string(&local_state_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or("无法读取豆包客户端本地状态")?;
    // The running client reports its version through the loaded extension
    // metadata; `saman.hotfix.native_version` can lag behind after an update.
    let candidates = [
        text_field(&state["saman"]["extension"]["hotfix_native_version"]),
        text_field(&state["saman"]["hotfix"]["native_version"]),
    ];
    let native_version = candidates
        .into_iter()
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "2.41.16".to_string());
    let device_id = text_field(&state["aha"]["device"]["device_id"]);
    let encrypted_key = state["os_crypt"]["encrypted_key"]
        .as_str()
        .ok_or("当前豆包客户端不支持读取本地登录态")?;
    let key = aes_key(encrypted_key)?;
    let db = udd.join("Default").join("Network").join("Cookies");
    if !db.exists() {
        return Err("未检测到豆包客户端 Cookie".into());
    }
    let rows = read_cookie_rows(&db)?;
    let mut cookies: Vec<Cookie> = Vec::new();
    let mut has_session = false;
    for (host, name, value, encrypted) in rows {
        if !host.to_ascii_lowercase().ends_with("doubao.com") {
            continue;
        }
        let plain = if !value.is_empty() {
            value
        } else if !encrypted.is_empty() {
            match decrypt_cookie(&key, &host, &encrypted) {
                Ok(text) => text,
                Err(_) => continue,
            }
        } else {
            continue;
        };
        if plain.is_empty() {
            continue;
        }
        if name == "sessionid" || name == "sessionid_ss" {
            has_session = true;
        }
        if let Some(existing) = cookies.iter_mut().find(|cookie| cookie.name == name) {
            existing.value = plain;
        } else {
            cookies.push(Cookie { name, value: plain });
        }
    }
    if !has_session || cookies.is_empty() {
        return Err("未检测到豆包登录会话，请先登录豆包电脑版".into());
    }
    Ok(Session {
        cookies,
        native_version,
        device_id,
    })
}

fn aes_key(encrypted_key: &str) -> Result<Vec<u8>, String> {
    let bytes = STANDARD
        .decode(encrypted_key)
        .map_err(|_| "豆包本地密钥格式无效".to_string())?;
    if bytes.len() <= 5 || &bytes[..5] != b"DPAPI" {
        return Err("当前豆包客户端登录态暂不支持".into());
    }
    dpapi_unprotect(&bytes[5..]).ok_or_else(|| "无法解密豆包本地登录态".into())
}

#[cfg(windows)]
fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let source = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().ok()?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let ok = CryptUnprotectData(
            &source,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Some(result)
    }
}

#[cfg(not(windows))]
fn dpapi_unprotect(_: &[u8]) -> Option<Vec<u8>> {
    None
}

fn decrypt_cookie(key: &[u8], host: &str, encrypted: &[u8]) -> Result<String, String> {
    if encrypted.starts_with(b"v20") {
        return Err("v20 not supported".into());
    }
    if !encrypted.starts_with(b"v10") || encrypted.len() < 3 + 12 + 16 {
        return Err("unsupported cookie format".into());
    }
    let nonce = Nonce::from_slice(&encrypted[3..15]);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "invalid key".to_string())?;
    let plain = cipher
        .decrypt(nonce, &encrypted[15..])
        .map_err(|_| "cookie decrypt failed".to_string())?;
    let hash = Sha256::digest(host.as_bytes());
    let bytes = if plain.len() >= 32 && plain[..32] == hash[..] {
        &plain[32..]
    } else {
        &plain[..]
    };
    Ok(String::from_utf8_lossy(bytes).to_string())
}

#[cfg(windows)]
mod sqlite {
    use super::*;
    use std::ptr::null_mut;

    #[link(name = "winsqlite3")]
    extern "system" {
        fn sqlite3_open_v2(
            filename: *const c_char,
            db: *mut *mut c_void,
            flags: c_int,
            vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_close(db: *mut c_void) -> c_int;
        fn sqlite3_prepare_v2(
            db: *mut c_void,
            sql: *const c_char,
            nbyte: c_int,
            stmt: *mut *mut c_void,
            tail: *mut *const c_char,
        ) -> c_int;
        fn sqlite3_step(stmt: *mut c_void) -> c_int;
        fn sqlite3_column_text(stmt: *mut c_void, col: c_int) -> *const c_uchar;
        fn sqlite3_column_blob(stmt: *mut c_void, col: c_int) -> *const c_void;
        fn sqlite3_column_bytes(stmt: *mut c_void, col: c_int) -> c_int;
        fn sqlite3_finalize(stmt: *mut c_void);
    }

    pub fn query(path: &Path) -> Result<Vec<(String, String, String, Vec<u8>)>, String> {
        let path_text = path.to_str().ok_or("Cookie 路径无效")?.to_string();
        let c_path = CString::new(path_text).map_err(|_| "Cookie 路径无效")?;
        let sql_text = "select host_key, name, value, encrypted_value from cookies where host_key like '%doubao.com'";
        let c_sql = CString::new(sql_text).unwrap();
        unsafe {
            let mut db = null_mut();
            let flags = 0x0000_0001; // SQLITE_OPEN_READONLY
            if sqlite3_open_v2(c_path.as_ptr(), &mut db, flags, std::ptr::null()) != 0 {
                if !db.is_null() {
                    sqlite3_close(db);
                }
                return Err("无法读取豆包 Cookie 数据库".into());
            }
            let mut stmt = null_mut();
            if sqlite3_prepare_v2(db, c_sql.as_ptr(), -1, &mut stmt, null_mut()) != 0 {
                sqlite3_close(db);
                return Err("无法查询豆包 Cookie 数据库".into());
            }
            let mut rows = Vec::new();
            loop {
                let code = sqlite3_step(stmt);
                if code != 100 {
                    break;
                }
                let text_col = |col: c_int| -> String {
                    let ptr = sqlite3_column_text(stmt, col);
                    let len = sqlite3_column_bytes(stmt, col);
                    if ptr.is_null() || len <= 0 {
                        return String::new();
                    }
                    let slice = std::slice::from_raw_parts(ptr, len as usize);
                    String::from_utf8_lossy(slice).to_string()
                };
                let host = text_col(0);
                let name = text_col(1);
                let value = text_col(2);
                let ptr = sqlite3_column_blob(stmt, 3);
                let len = sqlite3_column_bytes(stmt, 3);
                let encrypted = if ptr.is_null() || len <= 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ptr as *const u8, len as usize).to_vec()
                };
                rows.push((host, name, value, encrypted));
            }
            sqlite3_finalize(stmt);
            sqlite3_close(db);
            Ok(rows)
        }
    }
}

#[cfg(not(windows))]
mod sqlite {
    use super::*;
    pub fn query(_: &Path) -> Result<Vec<(String, String, String, Vec<u8>)>, String> {
        Err("当前系统不支持豆包桌面端签到".into())
    }
}

fn read_cookie_rows(db: &Path) -> Result<Vec<(String, String, String, Vec<u8>)>, String> {
    // Prefer a private copy of the database so Chromium's lock or WAL does not
    // block us and our read can never mutate the browser's data.
    let temp = tempfile::Builder::new()
        .prefix("a3-doubao-db-")
        .tempdir()
        .map_err(|_| "无法创建豆包 Cookie 临时目录".to_string())?;
    let copied = temp.path().join("Cookies");
    let mut usable_copy = std::fs::copy(db, &copied).is_ok();
    if usable_copy {
        for suffix in ["-wal", "-shm"] {
            let src = PathBuf::from(format!("{}{suffix}", db.display()));
            if src.exists() {
                let dst = PathBuf::from(format!("{}{suffix}", copied.display()));
                let _ = std::fs::copy(src, dst);
            }
        }
    }
    if usable_copy {
        if let Ok(rows) = sqlite::query(&copied) {
            return Ok(rows);
        }
        usable_copy = false;
    }
    let _ = usable_copy;
    sqlite::query(db)
}

/// Desktop client public query parameters, in the order the client sends them.
fn public_params(session: &Session) -> Vec<(&'static str, String)> {
    let version = session.native_version.clone();
    let device = session.device_id.clone();
    vec![
        ("version_code", "20800".into()),
        ("language", "zh".into()),
        ("device_platform", "web".into()),
        ("doubao_device_platform", "desktop".into()),
        ("aid", "582478".into()),
        ("os", "windows".into()),
        ("real_aid", "582478".into()),
        ("pkg_type", "release_version".into()),
        ("device_id", device.clone()),
        ("pc_version", version.clone()),
        ("doubao_pc_version", version.clone()),
        ("web_id", String::new()),
        ("tea_uuid", device.clone()),
        ("region", "CN".into()),
        ("sys_region", "CN".into()),
        ("samantha_web", "1".into()),
        ("web_platform", "desktop".into()),
        ("use-olympus-account", "1".into()),
        ("runtime", "web".into()),
        ("runtime_version", "3.51.2".into()),
        ("client_platform", "pc_client".into()),
        ("chromium_version", "147.0.7727.149".into()),
        ("channel", "win".into()),
        ("fp", format!("verify_{device}")),
        ("web_tab_id", uuid::Uuid::new_v4().to_string()),
    ]
}

fn user_agent(session: &Session) -> String {
    format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.7727.149 Safari/537.36 SamanthaDoubao/{}",
        session.native_version
    )
}

fn http_client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .https_only(true)
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(25))
                .build()
                .map_err(|_| "无法初始化豆包签到网络连接".to_string())
        })
        .clone()
}

async fn post_json(
    client: &reqwest::Client,
    session: &Session,
    path: &str,
    body: &Value,
) -> Result<(u16, Value), String> {
    let mut request = client
        .post(format!("{ORIGIN}{path}"))
        .query(&public_params(session))
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("Origin", ORIGIN)
        .header("Referer", "chrome://doubao-chat/")
        .header("Agw-Js-Conv", "str")
        .header(reqwest::header::USER_AGENT, user_agent(session))
        .json(body);
    for cookie in &session.cookies {
        request = request.header(reqwest::header::COOKIE, format!("{}={}", cookie.name, cookie.value));
    }
    // `header(COOKIE, ...)` on reqwest appends each call, so every cookie in
    // `session.cookies` is sent exactly once.
    let response = request
        .send()
        .await
        .map_err(|error| network_error(&error))?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|_| "读取豆包签到响应失败，请稍后重试。".to_string())?;
    let payload: Value = serde_json::from_str(&text)
        .map_err(|_| format!("豆包签到响应格式异常（HTTP {status}）。"))?;
    Ok((status, payload))
}

fn network_error(error: &reqwest::Error) -> String {
    if error.is_timeout() || error.is_connect() {
        return "连接豆包服务超时，请检查网络后重试。".into();
    }
    "无法连接豆包服务，请检查网络后重试。".into()
}

fn business_code(payload: &Value) -> Option<i64> {
    payload
        .get("code")
        .or_else(|| payload.get("error_code"))
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
}

fn number_field(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value.as_str().and_then(|text| {
            let cleaned = text.replace(',', "");
            cleaned.trim().parse::<i64>().ok()
        })
    })
}

fn check_business(payload: &Value, http: u16, phase: &str) -> Result<(), String> {
    let code = business_code(payload);
    if http == 401 || http == 403 || code == Some(710012001) {
        return Err("豆包登录已过期，请重新登录豆包电脑版。".into());
    }
    if code == Some(710022004) {
        return Err("豆包要求人机验证，请先在官方客户端完成验证。".into());
    }
    if http == 429 {
        return Err("豆包暂时限制请求，请稍后再试。".into());
    }
    if code == Some(CODE_SYSTEM_ERROR) {
        return Err(format!(
            "豆包服务端暂时返回系统错误（{CODE_SYSTEM_ERROR}），{phase}未生效；请在豆包客户端稍后重试。"
        ));
    }
    if http != 200 || !matches!(code, Some(0) | Some(200)) {
        let mut detail = Vec::new();
        if http >= 100 {
            detail.push(format!("HTTP {http}"));
        }
        if let Some(code) = code {
            detail.push(format!("错误码 {code}"));
        }
        return Err(format!("豆包{phase}失败（{}）。", detail.join("，")));
    }
    Ok(())
}

#[derive(Debug)]
struct Activity {
    checked: bool,
    reward: Option<i64>,
    streak: Option<i64>,
    reward_failed: bool,
}

fn parse_activity(payload: &Value, http: u16) -> Result<Option<Activity>, String> {
    check_business(payload, http, "读取签到活动")?;
    let data = payload.get("data").ok_or("豆包签到活动响应缺少数据")?;
    let tasks = data
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or("豆包签到活动响应缺少任务列表")?;
    let task = tasks.iter().find(|task| {
        task.get("campaign_code").and_then(Value::as_str) == Some("daily_signin")
            || task.get("task_kind").and_then(Value::as_str) == Some("daily_signin")
    });
    let Some(task) = task else {
        return Ok(None);
    };
    let daily = task
        .get("daily_checkin")
        .ok_or("豆包签到任务状态缺少明细")?;
    let checked = daily
        .get("checked_in_today")
        .and_then(Value::as_bool)
        .ok_or("豆包签到任务状态缺少标记")?;
    let reward = daily
        .pointer("/reward/reward_amount")
        .and_then(number_field);
    let streak = daily
        .get("continuous_days")
        .or_else(|| daily.get("continue_days"))
        .and_then(number_field);
    let reward_failed = daily.get("reward_status").and_then(number_field) == Some(4);
    Ok(Some(Activity {
        checked,
        reward,
        streak,
        reward_failed,
    }))
}

fn parse_claim(payload: &Value, http: u16) -> Result<Outcome, String> {
    check_business(payload, http, "提交签到")?;
    let data = payload
        .get("data")
        .ok_or("豆包未确认签到完成，请在官方客户端核对。")?;
    if data.get("checked_in").and_then(Value::as_bool) != Some(true) {
        return Err("豆包未确认签到完成，请在官方客户端核对。".into());
    }
    if data.get("reward_status").and_then(number_field) == Some(4) {
        return Err("豆包已记录签到，但签到奖励发放失败，请在官方客户端查看。".into());
    }
    let idempotent = data
        .get("idempotent")
        .and_then(Value::as_bool)
        .ok_or("豆包签到回执不完整，请在官方客户端核对。")?;
    let reward = data.get("reward_amount").and_then(number_field);
    Ok(Outcome {
        status: if idempotent {
            "already".into()
        } else {
            "claimed".into()
        },
        message: if idempotent {
            "今日已签到".into()
        } else {
            "签到成功".into()
        },
        reward,
        streak: None,
    })
}

pub async fn run() -> Result<Outcome, String> {
    let session = tokio::task::spawn_blocking(load_session)
        .await
        .map_err(|_| "无法读取豆包本地登录态".to_string())??;
    let client = http_client()?;
    let (http, payload) = post_json(
        &client,
        &session,
        DETAIL_PATH,
        &json!({ "campaign_group_code": CHECKIN_GROUP }),
    )
    .await?;
    let activity = parse_activity(&payload, http)?;
    let Some(activity) = activity else {
        return Ok(Outcome {
            status: "unavailable".into(),
            message: "豆包当前未向该账号提供每日签到活动。".into(),
            reward: None,
            streak: None,
        });
    };
    if activity.reward_failed {
        return Err("豆包签到奖励发放失败，请在官方客户端查看。".into());
    }
    if activity.checked {
        return Ok(Outcome {
            status: "already".into(),
            message: "今日已签到".into(),
            reward: activity.reward,
            streak: activity.streak,
        });
    }
    // Single claim attempt, never retried.
    let (http, payload) = post_json(
        &client,
        &session,
        CHECKIN_PATH,
        &json!({ "scene": CHECKIN_GROUP }),
    )
    .await?;
    let mut outcome = parse_claim(&payload, http)?;
    outcome.streak = activity.streak;
    if outcome.reward.is_none() {
        outcome.reward = activity.reward;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_daily_activity_and_claim_results() {
        let payload = json!({
            "code": 0,
            "data": {
                "campaign_code": "pc_incentive_task_mvp_v3",
                "tasks": [{
                    "campaign_code": "daily_signin",
                    "daily_checkin": {
                        "checked_in_today": false,
                        "reward_status": 3,
                        "reward": {"reward_amount": "200"},
                        "continuous_days": 2
                    }
                }]
            }
        });
        let activity = parse_activity(&payload, 200).unwrap().unwrap();
        assert!(!activity.checked);
        assert_eq!(activity.reward, Some(200));
        assert_eq!(activity.streak, Some(2));
        let claim = json!({
            "code": 0,
            "data": {"checked_in": true, "idempotent": false, "reward_status": 3, "reward_amount": 200}
        });
        let outcome = parse_claim(&claim, 200).unwrap();
        assert_eq!(outcome.status, "claimed");
        assert_eq!(outcome.reward, Some(200));
        let already = json!({
            "code": 0,
            "data": {"checked_in": true, "idempotent": true, "reward_status": 3, "reward_amount": 400}
        });
        assert_eq!(parse_claim(&already, 200).unwrap().status, "already");
    }

    #[test]
    fn parses_real_v3_detail_payload() {
        let payload = json!({
            "code": 0,
            "data": {
                "campaign_code": "pc_incentive_task_mvp_v3",
                "tasks": [
                    {"campaign_code": "c2b_guide", "task_kind": "c2b_guide", "task_status": 0},
                    {"campaign_code": "daily_signin", "task_kind": "daily_signin", "task_status": 1,
                     "daily_checkin": {"checked_in_today": false, "continuous_days": 0,
                        "last_checkin_date": "2026-12-25",
                        "reward": {"reward_amount": 400, "reward_type": "quota_grant"}, "total_days": 4}},
                    {"campaign_code": "select_work_fields", "task_kind": "chat_activity", "task_status": 1}
                ]
            }
        });
        let activity = parse_activity(&payload, 200).unwrap().unwrap();
        assert!(!activity.checked);
        assert_eq!(activity.reward, Some(400));
        assert_eq!(activity.streak, Some(0));
        assert!(!activity.reward_failed);
    }

    #[test]
    fn system_error_is_reported_as_not_effective() {
        let failed = json!({"data": null, "code": 710010702, "msg": "系统错误", "message": "system error"});
        let activity_error = parse_activity(&failed, 200).unwrap_err();
        assert!(activity_error.contains("系统错误"), "{activity_error}");
        assert!(activity_error.contains("未生效"), "{activity_error}");
        let claim_error = parse_claim(&failed, 200).unwrap_err();
        assert!(claim_error.contains("系统错误"), "{claim_error}");
        assert!(claim_error.contains("未生效"), "{claim_error}");
    }

    #[test]
    fn expired_session_and_missing_task_are_reported_plainly() {
        let expired = json!({"code": 710012001, "msg": "登录已过期"});
        assert!(parse_activity(&expired, 200)
            .unwrap_err()
            .contains("登录已过期"));
        let empty = json!({"code": 0, "data": {"campaign_code": "pc_incentive_task_mvp_v3", "tasks": []}});
        assert!(parse_activity(&empty, 200).unwrap().is_none());
    }

    #[test]
    fn public_params_match_desktop_client() {
        let session = Session {
            cookies: Vec::new(),
            native_version: "2.42.14".into(),
            device_id: "907512481849100".into(),
        };
        let params = public_params(&session);
        let get = |name: &str| -> Option<String> {
            params.iter().find(|(key, _)| *key == name).map(|(_, value)| value.clone())
        };
        assert_eq!(get("aid").as_deref(), Some("582478"));
        assert_eq!(get("device_id").as_deref(), Some("907512481849100"));
        assert_eq!(get("tea_uuid").as_deref(), Some("907512481849100"));
        assert_eq!(get("fp").as_deref(), Some("verify_907512481849100"));
        assert_eq!(get("pc_version").as_deref(), Some("2.42.14"));
        assert_eq!(get("doubao_pc_version").as_deref(), Some("2.42.14"));
        assert_eq!(get("client_platform").as_deref(), Some("pc_client"));
        assert_eq!(get("runtime_version").as_deref(), Some("3.51.2"));
        assert_eq!(get("web_id").as_deref(), Some(""));
        assert!(get("web_tab_id").map(|v| v.len() == 36).unwrap_or(false));
        assert!(user_agent(&session).ends_with("SamanthaDoubao/2.42.14"));
    }

    #[test]
    #[ignore = "requires a logged-in local Doubao desktop session"]
    fn live_doubao_local_status_is_detected() {
        let status = local_status();
        assert!(status.connected, "{}", status.note);
    }

    #[tokio::test]
    #[ignore = "calls the real Doubao detail/checkin endpoints once"]
    async fn live_doubao_checkin_runs() {
        let result = run().await;
        println!("result={result:?}");
        match result {
            Ok(outcome) => assert!(matches!(
                outcome.status.as_str(),
                "claimed" | "already" | "unavailable"
            )),
            Err(error) => assert!(
                error.contains("系统错误") || error.contains("登录"),
                "unexpected error: {error}"
            ),
        }
    }
}
