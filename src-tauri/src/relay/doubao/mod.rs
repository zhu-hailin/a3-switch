//! Doubao Work provider using the vendor's non-interactive CLI.
mod acp;
mod cli;
pub mod client;
pub mod convert;

use super::{effort::Effort, gateway::ModelInfo, ApiError};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub use cli::Event;

const FRESH: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Catalog {
    rows: Vec<ModelInfo>,
    refreshed: Option<Instant>,
}

#[derive(Default)]
pub struct Doubao {
    catalog: Mutex<Catalog>,
    tasks: Mutex<Option<acp::Worker>>,
    #[cfg(test)]
    pub(crate) fixture: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    name: String,
    #[serde(default)]
    efforts: Vec<String>,
}

fn parse_models(response: &Value) -> Result<Vec<ModelInfo>, ApiError> {
    cli::check_result(response)?;
    let invalid = || ApiError::upstream("豆包工作返回的模型目录无效。");
    if response["result"]["type"] != "model_list" {
        return Err(invalid());
    }
    let entries: Vec<Entry> =
        serde_json::from_value(response["result"]["models"].clone()).map_err(|_| invalid())?;
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for e in entries {
        if e.id.trim().is_empty()
            || e.id.starts_with('-')
            || e.id.chars().any(char::is_control)
            || e.name.trim().is_empty()
            || !seen.insert(e.id.clone())
        {
            return Err(invalid());
        }
        rows.push(ModelInfo {
            config_name: e.id.clone(),
            wire: e.id,
            display: match e.name.as_str() {
                "Auto" => "自动".into(),
                _ => e.name,
            },
            context: None,
            max_output: None,
            context_source: "doubao",
            efforts: Some(
                e.efforts
                    .iter()
                    .filter_map(|level| Effort::parse(level))
                    .collect(),
            ),
        });
    }
    Ok(rows)
}

fn executable() -> Result<PathBuf, ApiError> {
    let path = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| {
            p.join("doubao_cli")
                .join("app")
                .join("current")
                .join("doubao.exe")
        });
    path.filter(|p| p.is_absolute() && p.is_file())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "未安装豆包工作 CLI，请安装 @bytedance/doubao-cli。",
            )
        })
}

impl Doubao {
    // Warm only the official transport. No conversation, prompt or model usage.
    pub async fn warm(&self) {
        let Ok(mut worker) = self.tasks.try_lock() else { return };
        if worker.is_none() && self.installed() {
            if let Ok(Ok(ready)) = tokio::time::timeout(Duration::from_secs(5), acp::Worker::start()).await {
                *worker = Some(ready);
            }
        }
    }

    pub async fn reset_worker(&self) {
        self.tasks.lock().await.take();
    }


    pub fn installed(&self) -> bool {
        executable().is_ok()
    }

    pub fn login(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Only the explicit sign-in action opens an interactive window.
            let exe = executable().map_err(|e| e.message)?;
            std::process::Command::new(exe)
                .arg("login")
                .current_dir(std::env::temp_dir())
                .creation_flags(0x00000010)
                .spawn()
                .map_err(|_| "无法启动豆包登录窗口。")?;
            Ok(())
        }
        #[cfg(not(windows))]
        Err("请在 Windows 上使用豆包工作。".into())
    }

    pub async fn models(&self, force: bool) -> Result<Vec<ModelInfo>, ApiError> {
        if force { self.reset_worker().await; }
        let mut cache = self.catalog.lock().await;
        if !force && cache.refreshed.is_some_and(|t| t.elapsed() < FRESH) {
            return Ok(cache.rows.clone());
        }
        let result = cli::list().await.and_then(|v| parse_models(&v));
        match result {
            Ok(rows) => {
                cache.rows = rows.clone();
                cache.refreshed = Some(Instant::now());
                Ok(rows)
            }
            Err(e) => {
                *cache = Catalog::default();
                Err(e)
            }
        }
    }

    pub async fn resolve(&self, id: &str) -> Result<ModelInfo, ApiError> {
        self.models(false)
            .await?
            .into_iter()
            .find(|m| m.config_name == id)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "豆包工作模型不可用，请刷新模型列表并重新选择。",
                )
            })
    }

    pub(super) async fn run(
        &self,
        model: &str,
        effort: Option<&'static str>,
        prompt: &str,
        mut emit: impl FnMut(Event) -> Result<(), ApiError>,
    ) -> Result<(), ApiError> {
        if prompt.len() > 1024 * 1024 || prompt.chars().count() > 262_144 {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "豆包工作单次输入最多 262144 个字符、1 MiB。请先压缩上下文或减少工具。",
            ));
        }
        let mut worker = self.tasks.lock().await;
        #[cfg(test)]
        if let Some(lines) = &self.fixture {
            let mut output = cli::Stream::default();
            for line in lines {
                output.line(line, &mut emit)?;
            }
            return output.finish();
        }
        let result = tokio::time::timeout(
            Duration::from_secs(240),
            acp::run(&mut worker, model, effort, prompt, &mut emit),
        )
        .await
        .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "豆包工作请求超时。"))?;
        drop(worker);
        if let Err(error) = &result {
            let mut cache = self.catalog.lock().await;
            if error.status == StatusCode::UNAUTHORIZED || error.status == StatusCode::NOT_FOUND {
                *cache = Catalog::default();
            }
        }
        result
    }

    #[cfg(test)]
    pub(crate) fn test_output(lines: &[&str]) -> Self {
        let mut cache = Catalog::default();
        cache.refreshed = Some(Instant::now());
        cache.rows=parse_models(&serde_json::json!({"type":"result","subtype":"success","is_error":false,
            "result":{"type":"model_list","models":[{"id":"flash","name":"Flash","efforts":["low","high"]},{"id":"pro","name":"Pro"}]}})).unwrap();
        Self {
            catalog: Mutex::new(cache),
            tasks: Mutex::new(None),
            fixture: Some(lines.iter().map(|s| s.to_string()).collect()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "Requires the signed-in Work CLI; lists models without sending a prompt."]
    async fn live_work_catalog_is_read_only() {
        let db = Doubao::default();
        let rows = db.models(true).await.unwrap();
        assert!(!rows.is_empty());
        println!("work models={}", rows.len());
        for row in &rows {
            println!("{} {:?} {:?}", row.config_name, row.display, row.efforts);
            assert_eq!(db.resolve(&row.config_name).await.unwrap().wire, row.wire);
        }
    }

    #[test]
    fn bad_or_duplicate_work_model_ids_are_not_listed() {
        let mut response = serde_json::json!({"type":"result","subtype":"success","is_error":false,
            "result":{"type":"model_list","models":[]}});
        for rows in [
            serde_json::json!([{"id":"--help","name":"X"}]),
            serde_json::json!([{"id":"5","name":"X"},{"id":"5","name":"Y"}]),
        ] {
            response["result"]["models"] = rows;
            assert!(parse_models(&response).is_err());
        }
        assert_eq!(
            parse_models(
                &serde_json::json!({"type":"result","subtype":"error_during_execution",
            "is_error":true,"error":{"code":"login_required"}})
            )
            .unwrap_err()
            .status,
            StatusCode::UNAUTHORIZED
        );
    }
    #[tokio::test]
    async fn model_choice_is_not_an_adapter_wide_default() {
        let db = Doubao::test_output(&[]);
        let flash = db.resolve("flash").await.unwrap();
        assert_eq!(flash.wire, "flash");
        assert_eq!(flash.context, None);
        assert_eq!(flash.efforts, Some(vec![Effort::Low, Effort::High]));
        assert_eq!(db.resolve("pro").await.unwrap().wire, "pro");
        assert_eq!(
            db.resolve("unknown").await.unwrap_err().status,
            StatusCode::NOT_FOUND
        );
    }
}
