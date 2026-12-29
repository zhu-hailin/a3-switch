use crate::{AppState, RelayStatus};
use serde::Deserialize;
use tauri::{State, Url};

#[derive(Deserialize)]
struct Route {
    id: String,
    path: String,
    format: String,
}

fn import_url(agent: &str, status: &RelayStatus) -> Result<Url, String> {
    if !status.running || status.key.trim().is_empty() {
        return Err("请先启动转接服务并设置默认密钥".into());
    }
    let routes: Vec<Route> = serde_json::from_str(include_str!("../../src/cc-switch.json"))
        .expect("invalid bundled CC Switch routes");
    let route = routes
        .iter()
        .find(|r| r.id == agent)
        .ok_or("不支持该 Agent")?;
    // CC Switch runs locally, even when the relay also accepts LAN connections.
    let endpoint = format!("http://127.0.0.1:{}{}", status.port, route.path);
    let mut url = Url::parse("ccswitch://v1/import").unwrap();
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("resource", "provider")
            .append_pair("app", agent)
            .append_pair("name", "A3Switch")
            .append_pair("endpoint", &endpoint)
            .append_pair("apiFormat", &route.format)
            .append_pair("apiKey", &status.key)
            .append_pair("model", "auto");
        if route.format == "anthropic" {
            for alias in ["haikuModel", "sonnetModel", "opusModel", "fableModel"] {
                query.append_pair(alias, "auto");
            }
        }
    }
    Ok(url)
}

#[tauri::command]
pub async fn cc_switch_import(state: State<'_, AppState>, agent: String) -> Result<(), String> {
    let status = crate::relay_status(state).await?;
    let url = import_url(&agent, &status)?;
    // OS launch errors may contain the complete URL and its key.
    open::that_detached(url.as_str())
        .map_err(|_| "无法打开 CC Switch，请检查是否已安装并注册 ccswitch 协议".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relay() -> RelayStatus {
        RelayStatus {
            running: true,
            port: 18888,
            bind: "0.0.0.0".into(),
            key: "test+a&b=#%".into(),
            lan_addresses: vec![],
        }
    }

    #[test]
    fn provider_routes() {
        for (agent, path, format) in [
            ("claude", "", "anthropic"),
            ("claude-desktop", "", "anthropic"),
            ("codex", "/v1", "openai_chat"),
            ("grokbuild", "/v1", "openai_chat"),
            ("opencode", "/v1", "openai_chat"),
            ("dsh", "/v1", "openai_chat"),
            ("workbuddy", "/v1/chat/completions", "openai_chat"),
            ("zcode", "/v1", "openai_chat"),
        ] {
            let url = import_url(agent, &relay()).unwrap();
            assert!(url.as_str().starts_with("ccswitch://v1/import?"));
            let q = url
                .query_pairs()
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(q["resource"], "provider");
            assert_eq!(q["app"], agent);
            assert_eq!(q["endpoint"], format!("http://127.0.0.1:18888{path}"));
            assert_eq!(q["apiFormat"], format);
            assert_eq!(q["apiKey"], relay().key);
            assert_eq!(q["model"], "auto");
            for alias in ["haikuModel", "sonnetModel", "opusModel", "fableModel"] {
                assert_eq!(
                    q.get(alias).map(|v| v.as_ref()),
                    (format == "anthropic").then_some("auto")
                );
            }
        }
    }

    #[test]
    fn rejects_invalid_imports() {
        let mut status = relay();
        assert!(import_url("other", &status).is_err());
        status.running = false;
        assert!(import_url("codex", &status).is_err());
        status.running = true;
        status.key.clear();
        assert!(import_url("codex", &status).is_err());
    }
}
