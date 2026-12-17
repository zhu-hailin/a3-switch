use super::workbuddy::WorkBuddyAuth;
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use serde::{de::DeserializeOwned, Serialize};
use std::{io::Write, path::Path};

#[cfg(windows)]
fn protect(input: &mut [u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let source = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into().map_err(|_| "凭据过长")?,
        pbData: input.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI allocates the result with LocalAlloc. The input lives through the call.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &source,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &source,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err("Windows 凭据保护失败，请确认使用原 Windows 账户。".into());
        }
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(data)
    }
}

#[cfg(not(windows))]
fn protect(_: &mut [u8], _: bool) -> Result<Vec<u8>, String> {
    Err("当前系统不支持 Windows 凭据保护".into())
}

pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<(T, bool), String> {
    let bytes =
        std::fs::read(path).map_err(|_| "无法读取 A3Switch 凭据文件，请检查路径和权限。")?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "凭据文件损坏，未覆盖原文件。")?;
    let encrypted = value.get("dpapi").is_some();
    let data = if encrypted {
        let mut blob = STANDARD
            .decode(value["dpapi"].as_str().ok_or("无效的凭据格式")?)
            .map_err(|_| "凭据密文损坏")?;
        serde_json::from_slice(&protect(&mut blob, false)?)
    } else {
        serde_json::from_value(value)
    }
    .map_err(|_| "无法解析凭据")?;
    Ok((data, encrypted))
}

pub fn save_json<T: Serialize>(path: &Path, value: &T, encrypted: bool) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| "无法序列化凭据")?;
    if encrypted {
        let blob = protect(&mut bytes, true)?;
        bytes = serde_json::json!({"dpapi":STANDARD.encode(blob)})
            .to_string()
            .into_bytes();
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let persist = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    };
    persist().map_err(|e| format!("凭据保存失败，请检查文件权限和磁盘空间。{e}"))
}

pub fn load(path: &Path) -> Result<(WorkBuddyAuth, bool), String> {
    load_json(path)
}

pub fn save(path: &Path, auth: &WorkBuddyAuth, encrypted: bool) -> Result<(), String> {
    save_json(path, auth, encrypted)
}

// Unverified expiry is only a scheduling hint; only the server can validate a session.
pub fn expiry(token: &str) -> Option<i64> {
    let mut parts = token.split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    URL_SAFE_NO_PAD
        .decode(payload)
        .ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
        .and_then(|value| value["exp"].as_i64())
        .filter(|exp| *exp > 0)
}

pub fn due_within(token: &str, now: i64, window_secs: i64) -> bool {
    expiry(token).is_some_and(|exp| exp <= now + window_secs)
}

#[cfg(test)]
pub fn due(token: &str, now: i64) -> bool {
    due_within(token, now, 300)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expiry_is_optional_and_only_schedules_near_deadline() {
        let jwt = format!("test.{}.sig", URL_SAFE_NO_PAD.encode(br#"{"exp":1000}"#));
        assert!(!due(&jwt, 699));
        assert!(due(&jwt, 700));
        assert!(!due("opaque", 999));
    }

    #[cfg(windows)]
    #[test]
    fn legacy_upgrade_survives_restart_and_detects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let auth = WorkBuddyAuth {
            access_token: "test-access".into(),
            refresh_token: "test-refresh".into(),
            ..Default::default()
        };
        save(&path, &auth, false).unwrap();
        assert!(!load(&path).unwrap().1);
        save(&path, &auth, true).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("test-access") && !raw.contains("test-refresh"));
        let (restored, encrypted) = load(&path).unwrap();
        assert!(encrypted);
        assert_eq!(restored.refresh_token, auth.refresh_token);
        assert!(save(&path.join("invalid"), &auth, true).is_err());
        std::fs::write(&path, r#"{"dpapi":"bad"}"#).unwrap();
        assert!(load(&path).is_err());
    }
}
