//! User-initiated GitHub updates. The webview never chooses a URL, destination
//! path or expected hash, and checking for updates never executes a package.

use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::Manager;
use tokio::{io::AsyncWriteExt, sync::Mutex};

const RELEASES: &str = "https://api.github.com/repos/zhu-hailin/a3-switch/releases";
const RELEASE_PAGE: &str = "https://github.com/zhu-hailin/a3-switch/releases";

#[derive(Default)]
pub struct Updates(Mutex<Option<Release>>);

#[derive(Deserialize)]
struct Entry {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Asset {
    id: u64,
    name: String,
    size: u64,
    digest: Option<String>,
    #[serde(skip_serializing)]
    state: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    #[serde(skip)]
    downloaded: Option<PathBuf>,
    pub tag: String,
    pub prerelease: bool,
    pub published_at: String,
    pub notes: String,
    pub comparison: &'static str,
    pub asset: Asset,
}

fn select(entries: Vec<Entry>, installed: &Version) -> Option<Release> {
    entries
        .into_iter()
        .filter_map(|entry| {
            if entry.draft {
                return None;
            }
            let tag = entry.tag_name;
            let version = Version::parse(tag.strip_prefix('v').unwrap_or(&tag)).ok()?;
            let published_at = entry.published_at?;
            let asset = entry.assets.into_iter().find(|a| {
                let name = a.name.to_ascii_lowercase();
                a.state == "uploaded"
                    && a.size > 0
                    && name.starts_with("a3switch")
                    && name.ends_with("x64-setup.exe")
            })?;
            let comparison = match version.cmp_precedence(installed) {
                Ordering::Greater => "newer",
                Ordering::Equal => "same",
                Ordering::Less => "older",
            };
            let preview = entry.prerelease || !version.pre.is_empty();
            let release = Release {
                downloaded: None,
                tag,
                prerelease: preview,
                published_at,
                comparison,
                asset,
                notes: entry
                    .body
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(6000)
                    .collect(),
            };
            Some((version, release))
        })
        .max_by(|(a, x), (b, y)| {
            a.cmp_precedence(b)
                .then_with(|| y.prerelease.cmp(&x.prerelease))
        })
        .map(|(_, release)| release)
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("A3Switch/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "无法初始化 GitHub 连接。".into())
}

fn network_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        return "连接 GitHub 超时，请稍后重试。".into();
    }
    match error.status().map(|s| s.as_u16()) {
        Some(403 | 429) => "GitHub 暂时限制了访问，请稍后重试。".into(),
        Some(status) => format!("GitHub 请求失败（HTTP {status}）。"),
        None => "无法从 GitHub 读取数据，请检查网络连接。".into(),
    }
}

pub async fn latest() -> Result<Release, String> {
    // The /latest endpoint hides prereleases, even those with plain vX.Y.Z tags.
    let entries = client()?
        .get(format!("{RELEASES}?per_page=100"))
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(network_error)?
        .json::<Vec<Entry>>()
        .await
        .map_err(|_| "GitHub 发布列表格式不正确。")?;
    let installed = Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo package version");
    select(entries, &installed).ok_or_else(|| "GitHub 上暂无 Windows x64 安装包。".into())
}

fn verify(asset: &Asset, bytes: u64, hash: Sha256) -> Result<(), String> {
    if bytes != asset.size
        || asset.digest.as_deref() != Some(&format!("sha256:{:x}", hash.finalize()))
    {
        return Err("安装包大小或 SHA-256 不匹配，请移走异常文件并重新下载。".into());
    }
    Ok(())
}

// Keep the handle open through CreateProcess so the verified file cannot be
// overwritten or replaced between the digest check and launch on Windows.
async fn verified_file(path: &Path, asset: &Asset) -> Result<tokio::fs::File, String> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.share_mode(1); // FILE_SHARE_READ
    let mut file = options
        .open(path)
        .await
        .map_err(|e| format!("无法打开安装包，请检查文件或重新下载。{e}"))?;
    let mut hash = Sha256::new();
    let mut data = [0u8; 16384];
    let mut bytes = 0;
    loop {
        let size = tokio::io::AsyncReadExt::read(&mut file, &mut data)
            .await
            .map_err(|e| format!("无法读取安装包。{e}"))?;
        if size == 0 {
            break;
        }
        bytes += size as u64;
        if bytes > asset.size {
            break;
        }
        hash.update(&data[..size]);
    }
    verify(asset, bytes, hash)?;
    Ok(file)
}

pub async fn download(release: &Release, dir: &Path) -> Result<PathBuf, String> {
    let asset = &release.asset;
    if asset.digest.is_none() {
        return Err("GitHub 未提供安装包校验值，请查看发布页。".into());
    }
    // Only the parsed SemVer tag is used locally, never the remote filename.
    let version = release.tag.trim_start_matches('v');
    let path = dir.join(format!("A3Switch_{version}_x64-setup.exe"));
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("无法创建下载目录。{e}"))?;
    if path.exists() {
        verified_file(&path, asset).await?;
        return Ok(path);
    }
    let mut response = client()?
        .get(format!("{RELEASES}/assets/{}", asset.id))
        .header("Accept", "application/octet-stream")
        .timeout(Duration::from_secs(180))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(network_error)?;
    let tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| format!("无法创建下载文件。{e}"))?;
    let (file, partial) = tmp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut hash = Sha256::new();
    let mut bytes = 0;
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        bytes += chunk.len() as u64;
        if bytes > asset.size {
            return Err("下载内容超出发布大小，已取消保存。".into());
        }
        hash.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入安装包失败。{e}"))?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    verify(asset, bytes, hash)?;
    partial
        .persist_noclobber(&path)
        .map_err(|e| format!("保存安装包失败。{e}"))?;
    Ok(path)
}

fn download_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .download_dir()
        .map(|dir| dir.join("A3Switch"))
        .map_err(|_| "无法获取系统下载目录。".into())
}

#[tauri::command]
pub async fn check_update(state: tauri::State<'_, Updates>) -> Result<Release, String> {
    let release = latest().await?;
    *state.0.lock().await = Some(release.clone());
    Ok(release)
}

#[tauri::command]
pub async fn download_update(
    app: tauri::AppHandle,
    state: tauri::State<'_, Updates>,
    id: u64,
) -> Result<String, String> {
    let mut selected = state.0.lock().await;
    let release = selected
        .as_mut()
        .filter(|r| r.asset.id == id && r.comparison != "older")
        .ok_or("请先检查更新并选择当前版本或更高版本。")?;
    let path = download(release, &download_dir(&app)?).await?;
    release.downloaded = Some(path.clone());
    Ok(path.display().to_string())
}

async fn prepare_installer(
    release: &Release,
    id: u64,
) -> Result<(Command, tokio::fs::File), String> {
    let path = release
        .downloaded
        .as_ref()
        .filter(|_| release.asset.id == id && release.comparison != "older")
        .ok_or("请先下载当前版本或更高版本的安装包。")?;
    let file = verified_file(path, &release.asset).await?;
    let mut command = Command::new(path);
    // Tauri NSIS updates install in place, even if the old uninstaller is missing.
    command.arg("/UPDATE");
    Ok((command, file))
}

#[tauri::command]
pub async fn install_update(
    app: tauri::AppHandle,
    state: tauri::State<'_, Updates>,
    id: u64,
) -> Result<(), String> {
    let mut selected = state.0.lock().await;
    let release = selected.as_ref().ok_or("请先检查更新。")?;
    let (mut command, _file) = prepare_installer(release, id).await?;
    if app.state::<crate::AppState>().activity.is_busy() {
        return Err("仍有请求正在处理，请等待结束后再安装。".into());
    }
    command
        .spawn()
        .map_err(|e| format!("无法启动安装程序。{e}"))?;
    *selected = None;
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub fn open_update_folder(app: tauri::AppHandle) -> Result<(), String> {
    let dir = download_dir(&app)?;
    if !dir.is_dir() {
        return Err("下载目录不存在。".into());
    }
    open::that_detached(dir).map_err(|e| format!("无法打开下载目录。{e}"))
}

#[tauri::command]
pub fn open_releases() -> Result<(), String> {
    open::that_detached(RELEASE_PAGE).map_err(|e| format!("无法打开 GitHub 发布页。{e}"))
}

#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("只能打开 http 或 https 链接。".into());
    }
    open::that_detached(url).map_err(|e| format!("无法打开链接。{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(tag: &str, pre: bool, draft: bool, filename: &str) -> Entry {
        serde_json::from_value(json!({
            "tag_name": tag, "draft": draft, "prerelease": pre, "published_at": "2026-12-11T16:26:13Z",
            "assets":[{"name":filename, "size":4, "id":88, "state":"uploaded"}]
        })).unwrap()
    }

    #[test]
    fn github_selects_published_x64_including_plain_number_prereleases() {
        let exe = "A3Switch_0.1.5_x64-setup.exe";
        let rows = vec![
            entry("v0.9.0", false, true, exe),
            entry("v0.2.0", false, false, "sources.zip"),
            entry("v0.2.0", false, false, "A3Switch_arm64-setup.exe"),
            entry("v0.1.9", false, false, "A3Switch-Local_0.1.9_x64-setup.exe"),
            entry("latest", false, false, exe),
            entry("v0.1.10", true, false, exe),
            entry("v0.1.10-beta.2", true, false, exe),
        ];
        let result = select(rows, &Version::new(0, 1, 9)).unwrap();
        assert_eq!(result.tag, "v0.1.10");
        assert!(result.prerelease);
        assert_eq!(result.comparison, "newer");
        for (version, comparison) in [(5, "same"), (6, "older")] {
            let r = select(
                vec![entry("v0.1.5", true, false, exe)],
                &Version::new(0, 1, version),
            )
            .unwrap();
            assert_eq!(r.comparison, comparison);
        }
    }

    #[tokio::test]
    async fn installation_requires_the_selected_download_and_skips_legacy_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let mut release = select(
            vec![entry(
                "v0.1.6",
                false,
                false,
                "A3Switch_0.1.6_x64-setup.exe",
            )],
            &Version::new(0, 1, 5),
        )
        .unwrap();
        let id = release.asset.id;
        release.asset.digest = Some(format!("sha256:{:x}", Sha256::digest(b"test")));
        let path = dir.path().join("A3Switch_0.1.6_x64-setup.exe");
        std::fs::write(&path, b"test").unwrap();
        assert!(prepare_installer(&release, id).await.is_err());
        release.downloaded = Some(download(&release, dir.path()).await.unwrap());
        assert!(prepare_installer(&release, id + 1).await.is_err());
        let (command, file) = prepare_installer(&release, id).await.unwrap();
        assert_eq!(command.get_program(), path.as_os_str());
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["/UPDATE"]);
        #[cfg(windows)]
        assert!(std::fs::write(&path, b"diff").is_err());
        drop(file);
        release.comparison = "older";
        assert!(prepare_installer(&release, id).await.is_err());
        release.comparison = "same";
        std::fs::write(&path, b"diff").unwrap();
        assert!(prepare_installer(&release, id).await.is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(prepare_installer(&release, id).await.is_err());
    }

    #[tokio::test]
    async fn verified_download_reuses_matching_file_and_never_overwrites_a_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let mut release = select(
            vec![entry("v0.1.5", true, false, "A3Switch_0.1.5_x64-setup.exe")],
            &Version::new(0, 1, 4),
        )
        .unwrap();
        assert!(download(&release, dir.path()).await.is_err());
        release.asset.digest = Some(format!("sha256:{:x}", Sha256::digest(b"test")));
        assert!(verify(&release.asset, 3, Sha256::new().chain_update(b"test")).is_err());
        let path = dir.path().join("A3Switch_0.1.5_x64-setup.exe");
        std::fs::write(&path, b"test").unwrap();
        assert_eq!(download(&release, dir.path()).await.unwrap(), path);
        std::fs::write(&path, b"diff").unwrap();
        assert!(download(&release, dir.path()).await.is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"diff");
    }
}
