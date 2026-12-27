//! Doubao desktop daily check-in.
//!
//! Doubao's daily campaign requires the official activity page's own SDK to
//! sign and submit the claim, and the click must be a trusted native event.
//! This module therefore decrypts the local Doubao desktop session cookie,
//! injects it into a disposable headless Edge/Chrome profile, opens the
//! official activity page, reads its activity response, clicks the unique
//! "立即签到" button once through CDP input events, and verifies the response.
//! It never retries a failed claim and never logs cookies.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::{c_char, c_int, c_uchar, c_void, CString};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PAGE_URL: &str = "https://www.doubao.com/pc/agent-explore?enter_method=fixed_entry";
const ORIGIN: &str = "https://www.doubao.com";
const CHECKIN_GROUP: &str = "pc_incentive_task_mvp_v3";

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
    let native_version = state["saman"]["hotfix"]["native_version"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("2.41.16")
        .to_string();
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
        fn sqlite3_finalize(stmt: *mut c_void) -> c_int;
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

struct Browser {
    child: Option<tokio::process::Child>,
    _profile: tempfile::TempDir,
    cdp: Option<Cdp>,
}

impl Browser {
    async fn close(&mut self) {
        if let Some(cdp) = self.cdp.as_mut() {
            let _ = cdp.call_browser("Browser.close", json!({})).await;
        }
        self.cdp = None;
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        self.child = None;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}

fn browser_executable() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("A3_BROWSER") {
        if !path.trim().is_empty() {
            candidates.push(PathBuf::from(path));
        }
    }
    if let Ok(program_files) = std::env::var("PROGRAMFILES") {
        candidates.push(Path::new(&program_files).join("Google/Chrome/Application/chrome.exe"));
        candidates.push(Path::new(&program_files).join("Microsoft/Edge/Application/msedge.exe"));
    }
    if let Ok(program_files) = std::env::var("PROGRAMFILES(X86)") {
        candidates.push(Path::new(&program_files).join("Google/Chrome/Application/chrome.exe"));
        candidates.push(Path::new(&program_files).join("Microsoft/Edge/Application/msedge.exe"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(Path::new(&local).join("Google/Chrome/Application/chrome.exe"));
    }
    candidates.into_iter().find(|path| path.is_file())
}

async fn launch_browser() -> Result<Browser, String> {
    let executable = browser_executable().ok_or("未找到 Chrome 或 Edge 浏览器，无法签到豆包")?;
    let profile = tempfile::Builder::new()
        .prefix("a3-doubao-checkin-")
        .tempdir()
        .map_err(|_| "无法创建豆包签到临时目录".to_string())?;
    let mut command = tokio::process::Command::new(&executable);
    command
        .args([
            "--headless=new",
            "--window-size=1280,900",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
            &format!("--user-data-dir={}", profile.path().display()),
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-extensions",
            "--disable-background-networking",
            "about:blank",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|_| "无法启动豆包签到浏览器".to_string())?;
    let port_file = profile.path().join("DevToolsActivePort");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut ws_url = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            let mut lines = text.lines();
            let port = lines.next().unwrap_or("").trim();
            let path = lines.next().unwrap_or("").trim();
            if !port.is_empty() && path.starts_with("/devtools/browser/") {
                ws_url = Some(format!("ws://127.0.0.1:{port}{path}"));
                break;
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            // Windows Edge/Chrome can relaunch itself; keep polling briefly if
            // the launcher exits before DevToolsActivePort appears.
            if !status.success() && tokio::time::Instant::now() + Duration::from_secs(2) > deadline
            {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ws_url = ws_url.ok_or_else(|| "豆包签到浏览器未能启动".to_string())?;
    let mut cdp = Cdp::connect(&ws_url).await?;
    cdp.attach_page().await?;
    Ok(Browser {
        child: Some(child),
        _profile: profile,
        cdp: Some(cdp),
    })
}

struct Cdp {
    stream: tokio::net::TcpStream,
    buf: Vec<u8>,
    next_id: u64,
    session: Option<String>,
}

impl Cdp {
    async fn connect(url: &str) -> Result<Self, String> {
        let rest = url.strip_prefix("ws://").ok_or("无效的调试地址")?;
        let (authority, path) = rest.split_once('/').ok_or("无效的调试地址")?;
        let stream = tokio::net::TcpStream::connect(authority)
            .await
            .map_err(|_| "无法连接豆包签到浏览器".to_string())?;
        let key = STANDARD.encode(uuid::Uuid::new_v4().into_bytes());
        let request = format!(
            "GET /{path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        let mut client = Self {
            stream,
            buf: Vec::new(),
            next_id: 1,
            session: None,
        };
        client
            .stream
            .write_all(request.as_bytes())
            .await
            .map_err(|_| "无法连接豆包签到浏览器".to_string())?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pos) = client
                .buf
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
            {
                let headers = String::from_utf8_lossy(&client.buf[..pos]).to_string();
                if !headers.starts_with("HTTP/1.1 101") {
                    return Err("豆包签到浏览器调试握手失败".into());
                }
                client.buf.drain(..pos + 4);
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("豆包签到浏览器调试超时".into());
            }
            client.fill().await?;
        }
        Ok(client)
    }

    async fn fill(&mut self) -> Result<(), String> {
        let mut chunk = [0u8; 8192];
        let n = self
            .stream
            .read(&mut chunk)
            .await
            .map_err(|_| "豆包签到浏览器连接中断".to_string())?;
        if n == 0 {
            return Err("豆包签到浏览器连接已关闭".into());
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = uuid::Uuid::new_v4().into_bytes();
        frame.extend_from_slice(&mask[..4]);
        for (index, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[index % 4]);
        }
        self.stream
            .write_all(&frame)
            .await
            .map_err(|_| "豆包签到浏览器连接中断".to_string())
    }

    async fn read_text(&mut self) -> Result<String, String> {
        loop {
            if self.buf.len() < 2 {
                self.fill().await?;
                continue;
            }
            let first = self.buf[0];
            let second = self.buf[1];
            let opcode = first & 0x0f;
            let masked = second & 0x80 != 0;
            let mut len = (second & 0x7f) as usize;
            let mut offset = 2;
            if len == 126 {
                if self.buf.len() < offset + 2 {
                    self.fill().await?;
                    continue;
                }
                len = u16::from_be_bytes([self.buf[offset], self.buf[offset + 1]]) as usize;
                offset += 2;
            } else if len == 127 {
                if self.buf.len() < offset + 8 {
                    self.fill().await?;
                    continue;
                }
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&self.buf[offset..offset + 8]);
                len = u64::from_be_bytes(bytes) as usize;
                offset += 8;
            }
            let mask = if masked {
                if self.buf.len() < offset + 4 {
                    self.fill().await?;
                    continue;
                }
                let bytes = [
                    self.buf[offset],
                    self.buf[offset + 1],
                    self.buf[offset + 2],
                    self.buf[offset + 3],
                ];
                offset += 4;
                Some(bytes)
            } else {
                None
            };
            if self.buf.len() < offset + len {
                self.fill().await?;
                continue;
            }
            let mut payload = self.buf[offset..offset + len].to_vec();
            self.buf.drain(..offset + len);
            if let Some(mask) = mask {
                for (index, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[index % 4];
                }
            }
            match opcode {
                0x1 => return Ok(String::from_utf8_lossy(&payload).to_string()),
                0x9 => {
                    self.write_frame(0xA, &payload).await?;
                }
                0xA => continue,
                0x8 => return Err("豆包签到浏览器连接已关闭".into()),
                _ => continue,
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value, session: bool) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({"id": id, "method": method, "params": params});
        if session {
            if let Some(session) = &self.session {
                message["sessionId"] = json!(session);
            }
        }
        self.write_frame(0x1, message.to_string().as_bytes())
            .await?;
        loop {
            let text = self.read_text().await?;
            let value: Value = match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(format!("豆包签到浏览器命令失败: {error}"));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    async fn attach_page(&mut self) -> Result<(), String> {
        let targets = self.call_browser("Target.getTargets", json!({})).await?;
        let target_id = targets
            .get("targetInfos")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row.get("type").and_then(Value::as_str) == Some("page"))
                    .and_then(|row| row.get("targetId").and_then(Value::as_str))
            })
            .map(str::to_string);
        let target_id = match target_id {
            Some(id) => id,
            None => {
                let created = self
                    .call_browser("Target.createTarget", json!({"url": "about:blank"}))
                    .await?;
                created
                    .get("targetId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or("无法创建豆包签到页面")?
            }
        };
        let attached = self
            .call_browser(
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
            )
            .await?;
        let session = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or("无法连接豆包签到页面")?;
        self.session = Some(session.to_string());
        Ok(())
    }

    async fn call_browser(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call(method, params, false).await
    }

    async fn call_page(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call(method, params, true).await
    }

    async fn evaluate(&mut self, expression: &str) -> Result<Value, String> {
        let result = self
            .call_page(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true
                }),
            )
            .await?;
        if result.get("exceptionDetails").is_some() {
            return Err("无法读取豆包活动页面".into());
        }
        Ok(result
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }
}

const INSTRUMENT_JS: &str = r#"(() => {
  const log = window.__a3CheckinLog = window.__a3CheckinLog || [];
  const push = (entry) => { try { log.push(entry); if (log.length > 80) log.shift(); } catch (_) {} };
  const wanted = (url) => typeof url === 'string' && url.includes('/alice/ug/campaign/');
  const rawFetch = window.fetch;
  if (rawFetch) {
    window.fetch = async function(input, init) {
      const url = typeof input === 'string' ? input : (input && input.url) || '';
      const method = (init && init.method) || (input && input.method) || 'GET';
      const body = init && typeof init.body === 'string' ? init.body.slice(0, 2000) : '';
      if (wanted(url)) push({ kind: 'request', url, method, body });
      const response = await rawFetch.apply(this, arguments);
      if (wanted(url)) {
        try {
          response.clone().text().then((text) => push({ kind: 'response', url, status: response.status, text: String(text).slice(0, 50000) })).catch(() => {});
        } catch (_) {}
      }
      return response;
    };
  }
  const rawOpen = XMLHttpRequest.prototype.open;
  const rawSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open = function(method, url) {
    this.__a3 = { method, url: String(url) };
    return rawOpen.apply(this, arguments);
  };
  XMLHttpRequest.prototype.send = function(body) {
    const info = this.__a3;
    if (info && wanted(info.url)) {
      push({ kind: 'request', url: info.url, method: info.method, body: typeof body === 'string' ? body.slice(0, 2000) : '' });
      this.addEventListener('load', () => {
        let text = '';
        try { text = this.responseText || ''; } catch (_) {}
        push({ kind: 'response', url: info.url, status: this.status, text: String(text).slice(0, 50000) });
      });
    }
    return rawSend.apply(this, arguments);
  };
})();"#;

async fn wait_page_ready(cdp: &mut Cdp) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let ready = cdp
            .evaluate("document.readyState !== 'loading'")
            .await
            .unwrap_or(Value::Bool(false));
        if ready.as_bool() == Some(true) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("豆包活动页面未能打开，请检查网络后重试。".into());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

fn response_log_entry(cdp_log: &str, needle: &str) -> Option<(u16, Value)> {
    let entries: Vec<Value> = serde_json::from_str(cdp_log).ok()?;
    let last = entries.iter().rev().find(|entry| {
        entry["kind"] == "response"
            && entry["url"]
                .as_str()
                .is_some_and(|url| url.contains(needle))
    })?;
    let status = last["status"].as_u64().unwrap_or(0) as u16;
    let mut payload: Value = serde_json::from_str(last["text"].as_str().unwrap_or("")).ok()?;
    if payload.is_string() {
        if let Some(text) = payload.as_str() {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                payload = parsed;
            }
        }
    }
    Some((status, payload))
}

async fn get_log(cdp: &mut Cdp, needle: &str) -> Option<(u16, Value)> {
    let expression = format!(
        "(()=>{{const l=window.__a3CheckinLog||[];const r=l.filter(e=>e.kind==='response'&&typeof e.url==='string'&&e.url.includes({needle:?})).slice(-1)[0];return r?JSON.stringify([r]):'[]';}})()"
    );
    let raw = cdp.evaluate(&expression).await.ok()?;
    response_log_entry(raw.as_str()?, needle)
}

async fn wait_log(cdp: &mut Cdp, needle: &str, timeout: Duration) -> Option<(u16, Value)> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(found) = get_log(cdp, needle).await {
            return Some(found);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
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
        return Err("豆包要求人机验证，请先在官方页面完成验证。".into());
    }
    if http == 429 {
        return Err("豆包暂时限制请求，请稍后再试。".into());
    }
    if http != 200 || !matches!(code, Some(0) | Some(200)) {
        let mut detail = Vec::new();
        if http >= 100 {
            detail.push(format!("HTTP {http}"));
        }
        if let Some(code) = code {
            detail.push(format!("错误码 {code}"));
        }
        let suffix = if phase == "claim" || phase == "verify" {
            "请先在豆包官方页面核对签到状态，不要重复提交。"
        } else {
            "尚未提交领取请求。"
        };
        return Err(format!(
            "豆包{phase}失败（{}）。{suffix}",
            detail.join("，")
        ));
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
    let group = data
        .get("campaign_group_code")
        .or_else(|| data.get("campaign_code"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if group != CHECKIN_GROUP {
        return Err("豆包签到活动响应未确认当前活动。".into());
    }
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
        .ok_or("豆包未确认签到完成，请先到官方页面核对。")?;
    if data.get("checked_in").and_then(Value::as_bool) != Some(true) {
        return Err("豆包未确认签到完成，请先到官方页面核对。".into());
    }
    if data.get("reward_status").and_then(number_field) == Some(4) {
        return Err("豆包已记录签到，但签到奖励发放失败，请在官方页面查看。".into());
    }
    let idempotent = data
        .get("idempotent")
        .and_then(Value::as_bool)
        .ok_or("豆包签到回执不完整，请先到官方页面核对。")?;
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

async fn run_inner() -> Result<Outcome, String> {
    let session = tokio::task::spawn_blocking(load_session)
        .await
        .map_err(|_| "无法读取豆包本地登录态".to_string())??;
    let mut browser = launch_browser().await?;
    let result = run_browser(&mut browser, &session).await;
    browser.close().await;
    result
}

async fn run_browser(browser: &mut Browser, session: &Session) -> Result<Outcome, String> {
    let cdp = browser.cdp.as_mut().ok_or("豆包签到浏览器未就绪")?;
    let version = cdp.call_browser("Browser.getVersion", json!({})).await?;
    let raw_ua = version["userAgent"]
        .as_str()
        .ok_or("无法读取签到浏览器身份")?;
    let clean_ua = raw_ua.replace("HeadlessChrome/", "Chrome/");
    let version_part = clean_ua
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("147.0.0.0");
    let major = version_part.split('.').next().unwrap_or("147");
    let user_agent = format!("{clean_ua} SamanthaDoubao/{}", session.native_version);
    let metadata = json!({
        "brands": [
            {"brand": "Not_A Brand", "version": "24"},
            {"brand": "Chromium", "version": major},
            {"brand": "Google Chrome", "version": major}
        ],
        "fullVersionList": [
            {"brand": "Not_A Brand", "version": "24.0.0.0"},
            {"brand": "Chromium", "version": version_part},
            {"brand": "Google Chrome", "version": version_part}
        ],
        "platform": "Windows",
        "platformVersion": "10.0.0",
        "architecture": "x86",
        "model": "",
        "mobile": false,
        "bitness": "64",
        "wow64": false
    });
    cdp.call_page("Network.enable", json!({})).await?;
    cdp.call_page("Page.enable", json!({})).await?;
    cdp.call_page("Runtime.enable", json!({})).await?;
    let cookies: Vec<Value> = session
        .cookies
        .iter()
        .map(|cookie| {
            json!({
                "name": cookie.name,
                "value": cookie.value,
                "domain": ".doubao.com",
                "path": "/",
                "secure": true,
                "httpOnly": false,
                "sameSite": "Lax"
            })
        })
        .collect();
    cdp.call_page("Network.setCookies", json!({ "cookies": cookies }))
        .await?;
    cdp.call_page(
        "Emulation.setUserAgentOverride",
        json!({
            "userAgent": user_agent,
            "acceptLanguage": "zh-CN,zh;q=0.9",
            "userAgentMetadata": metadata
        }),
    )
    .await?;
    cdp.call_page(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": INSTRUMENT_JS }),
    )
    .await?;
    let nav = cdp
        .call_page("Page.navigate", json!({ "url": PAGE_URL }))
        .await?;
    if nav.get("errorText").and_then(Value::as_str).is_some() {
        return Err("豆包活动页面未能打开，请检查网络后重试。".into());
    }
    wait_page_ready(cdp).await?;
    let Some((http, payload)) =
        wait_log(cdp, "/alice/ug/campaign/v3/detail", Duration::from_secs(25)).await
    else {
        return Err("未能读取豆包签到活动，请确认豆包客户端已登录后重试。".into());
    };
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
        return Err("豆包签到奖励发放失败，请在官方页面查看。".into());
    }
    if activity.checked {
        return Ok(Outcome {
            status: "already".into(),
            message: "今日已签到".into(),
            reward: activity.reward,
            streak: activity.streak,
        });
    }
    // Find the unique visible enabled 立即签到 button, then click it with real
    // CDP mouse events. HTMLElement.click() would create an untrusted event.
    let button_js = |point: bool| {
        format!(
            r#"(()=>{{
  if (location.origin !== {origin:?} || !location.pathname.startsWith('/pc/agent-explore')) return JSON.stringify({{wrong:true}});
  const buttons = [...document.querySelectorAll('button,[role="button"]')].filter((el) => {{
    const text = (el.textContent || '').replace(/\s+/g, '');
    const style = getComputedStyle(el);
    return text === '立即签到' && !el.disabled && el.getAttribute('aria-disabled') !== 'true'
      && el.getClientRects().length > 0 && style.display !== 'none' && style.visibility !== 'hidden';
  }});
  if (buttons.length !== 1) return JSON.stringify({{count: buttons.length}});
  {point_js}
  return JSON.stringify({{count: 1, x, y}});
}})()"#,
            origin = ORIGIN,
            point_js = if point {
                "buttons[0].scrollIntoView({block:'center',inline:'center',behavior:'instant'});const rect=buttons[0].getBoundingClientRect();const x=rect.x+rect.width/2;const y=rect.y+rect.height/2;if(x<0||y<0||x>=innerWidth||y>=innerHeight||!buttons[0].contains(document.elementFromPoint(x,y)))return JSON.stringify({blocked:true,count:1});"
            } else {
                ""
            }
        )
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let (x, y) = loop {
        let raw = cdp.evaluate(&button_js(false)).await.unwrap_or(Value::Null);
        let state: Value =
            serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
        if state.get("wrong").and_then(Value::as_bool) == Some(true) {
            return Err("豆包活动页面发生跳转，请在官方页面核对后再试。".into());
        }
        let count = state.get("count").and_then(Value::as_i64).unwrap_or(0);
        if count > 1 {
            return Err("检测到多个可用的豆包签到按钮，已停止签到。".into());
        }
        if count == 1 {
            let raw = cdp.evaluate(&button_js(true)).await.unwrap_or(Value::Null);
            let point: Value =
                serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if point.get("blocked").and_then(Value::as_bool) == Some(true) {
                return Err("无法确认豆包签到按钮的可点击位置，已停止签到。".into());
            }
            if let (Some(x), Some(y)) = (
                point.get("x").and_then(Value::as_f64),
                point.get("y").and_then(Value::as_f64),
            ) {
                break (x, y);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("未找到豆包签到按钮，请在官方页面确认活动状态。".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    // Remember how many claim responses existed before clicking so the wait
    // below can only accept a response to this single click.
    let before_claims = {
        let expression = "(()=>{const l=window.__a3CheckinLog||[];return l.filter(e=>e.kind==='response'&&typeof e.url==='string'&&e.url.includes('/alice/ug/campaign/landing/checkin')).length;})()";
        cdp.evaluate(expression)
            .await
            .ok()
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
    };
    cdp.call_page(
        "Input.dispatchMouseEvent",
        json!({"type":"mouseMoved","x":x,"y":y}),
    )
    .await?;
    cdp.call_page(
        "Input.dispatchMouseEvent",
        json!({"type":"mousePressed","x":x,"y":y,"button":"left","buttons":1,"clickCount":1}),
    )
    .await?;
    cdp.call_page(
        "Input.dispatchMouseEvent",
        json!({"type":"mouseReleased","x":x,"y":y,"button":"left","buttons":0,"clickCount":1}),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        let expression = "(()=>{const l=window.__a3CheckinLog||[];return l.filter(e=>e.kind==='response'&&typeof e.url==='string'&&e.url.includes('/alice/ug/campaign/landing/checkin')).length;})()";
        let count = cdp
            .evaluate(expression)
            .await
            .ok()
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if count > before_claims {
            if let Some((http, payload)) = get_log(cdp, "/alice/ug/campaign/landing/checkin").await
            {
                let mut outcome = parse_claim(&payload, http)?;
                outcome.streak = activity.streak;
                if outcome.reward.is_none() {
                    outcome.reward = activity.reward;
                }
                return Ok(outcome);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("尚未确认豆包签到结果，请先到官方页面核对，勿重复提交。".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub async fn run() -> Result<Outcome, String> {
    run_inner().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_daily_activity_and_claim_results() {
        let payload = json!({
            "code": 0,
            "data": {
                "campaign_group_code": "pc_incentive_task_mvp_v3",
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
        let failed = json!({"code": 710010702, "data": null});
        assert!(parse_claim(&failed, 200).is_err());
    }

    #[test]
    #[ignore = "requires a logged-in local Doubao desktop session"]
    fn live_doubao_local_status_is_detected() {
        let status = local_status();
        assert!(status.connected, "{}", status.note);
    }

    #[tokio::test]
    #[ignore = "submits the one real daily Doubao check-in when not already checked in"]
    async fn live_doubao_checkin_runs() {
        let outcome = run().await.expect("doubao checkin should complete");
        println!(
            "status={} message={} reward={:?}",
            outcome.status, outcome.message, outcome.reward
        );
        assert!(matches!(
            outcome.status.as_str(),
            "claimed" | "already" | "unavailable"
        ));
    }

    #[test]
    fn expired_session_and_missing_task_are_reported_plainly() {
        let expired = json!({"code": 710012001, "msg": "登录已过期"});
        assert!(parse_activity(&expired, 200)
            .unwrap_err()
            .contains("登录已过期"));
        let empty = json!({"code": 0, "data": {"campaign_group_code": "pc_incentive_task_mvp_v3", "tasks": []}});
        assert!(parse_activity(&empty, 200).unwrap().is_none());
    }
}
