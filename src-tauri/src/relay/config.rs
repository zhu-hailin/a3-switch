//! Persisted application configuration: relay preferences, API keys, provider
//! entries and general settings. Stored as one JSON file in the app config
//! directory; every mutation is written atomically.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::effort::Effort;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

fn default_port() -> u16 {
    15722
}

fn default_bind() -> String {
    "127.0.0.1".into()
}

fn default_theme() -> String {
    "dark".into()
}

fn default_language() -> String {
    "zh-CN".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RelayPrefs {
    pub port: u16,
    pub bind: String,
    /// Start the relay together with the desktop app.
    pub start_on_launch: bool,
    /// Bearer key clients present. Persisted so a client configured once keeps
    /// working across restarts; minted on first start when empty.
    pub key: String,
}

impl Default for RelayPrefs {
    fn default() -> Self {
        Self {
            port: default_port(),
            bind: default_bind(),
            start_on_launch: false,
            key: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKey {
    // Do not widen permissions of keys issued by the scoped-key preview.
    #[serde(default, rename = "provider", skip_serializing_if = "Option::is_none")]
    pub legacy_scope: Option<String>,
    pub id: String,
    pub name: String,
    pub key: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub auto_switch: bool,
    pub last_checkin_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_workbuddy_checkin: Option<super::workbuddy::CheckinOutcome>,
    /// Free-form adapter settings (base URL, port, work dir, timeout...).
    pub options: serde_json::Value,
    /// Bare ids listed for clients. Existing empty selections mean all.
    pub selected_models: Vec<String>,
    /// Distinguish an explicit "hide all" from the original empty default.
    pub models_hidden: bool,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: false,
            auto_switch: false,
            last_checkin_at: None,
            last_workbuddy_checkin: None,
            options: serde_json::json!({}),
            selected_models: Vec::new(),
            models_hidden: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub auto_model: String,
    pub reasoning_effort: Effort,
    pub theme: String,
    pub language: String,
    pub launch_at_startup: bool,
    /// Start into the tray without showing the window.
    pub silent_start: bool,
    /// Lightweight mode: keep the backend (relay, auto check-in, renewals)
    /// running without a webview window, so the UI does not take memory.
    pub lightweight: bool,
}

pub const DEFAULT_AUTO_MODEL: &str = "deepseek-v4.1-flash（WorkBuddy）";

// Current variants with a measured cache hit. See CACHE-TEST.md.
// Trae list is the native v5 matrix measured 2026-12-27. Failed calls and
// unmeasured models are not recommendations; older hidden catalog entries
// are intentionally absent. This only orders Auto choices and never routes
// or filters unrelated models.
pub fn cache_recommended(provider: &str, model: &str) -> bool {
    match provider {
        "workbuddy" => matches!(
            model,
            "deepseek-v4.1-flash" | "deepseek-v4-pro" | "kimi-k3.1-pro" | "step-5" | "minimax-m4"
        ),
        "trae" => {
            let model = model.strip_suffix("[1m]").unwrap_or(model);
            matches!(
                model,
                "doubao-seed-2.2-turbo"
                    | "Doubao-Seed-2.1-Turbo"
                    | "Doubao-Seed-Code"
                    | "deepseek-v4.1-flash-1214"
                    | "deepseek-v4.1-flash"
                    | "kimi-k3.2-flash"
                    | "kimi-k3"
                    | "glm-5.3-flash"
                    | "glm-5.3-flashx"
                    | "glm-5.3"
                    | "minimax-m4"
                    | "minimax-m3.1-flash"
                    | "minimax-m3"
                    | "mimo-v2.6-flash"
                    | "mimo-v2.6-pro"
                    | "step-5-preview"
                    | "qwen3.8-flash"
                    | "qwen3.8-max"
            )
        }
        _ => false,
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_model: DEFAULT_AUTO_MODEL.into(),
            reasoning_effort: Effort::Auto,
            theme: default_theme(),
            language: default_language(),
            launch_at_startup: false,
            silent_start: false,
            lightweight: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    pub relay: RelayPrefs,
    pub keys: Vec<ApiKey>,
    pub providers: Vec<ProviderConfig>,
    pub settings: Settings,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            relay: RelayPrefs::default(),
            keys: Vec::new(),
            providers: vec![
                ProviderConfig {
                    id: "trae".into(),
                    name: "Trae".into(),
                    enabled: true,
                    options: serde_json::json!({
                        "port": default_port(),
                        "workDir": "",
                        "timeoutSeconds": 300,
                    }),
                    ..Default::default()
                },
                // Route requests only after the user enables the provider.
                ProviderConfig {
                    id: "workbuddy".into(),
                    name: "WorkBuddy".into(),
                    enabled: false,
                    options: serde_json::json!({
                        "clientVersion": "5.7.6",
                    }),
                    ..Default::default()
                },
            ],
            settings: Settings::default(),
        }
    }
}

/// Shared, lock-guarded configuration with file persistence.
pub struct ConfigStore {
    path: PathBuf,
    inner: Mutex<AppConfig>,
}

pub type SharedConfig = Arc<ConfigStore>;

impl ConfigStore {
    /// Load from `dir/config.json`, creating defaults when absent.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("config.json");
        let mut config = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<AppConfig>(&text).ok())
            .unwrap_or_default();
        let mut changed = false;
        let before = config.providers.len();
        config.providers.retain(|provider| provider.id != "doubao");
        if config.providers.len() != before {
            changed = true;
        }
        // Configs written before a provider shipped would never see it, because
        // the file always wins over the defaults. Backfill any missing entries.
        if ensure_known_providers(&mut config).is_some() {
            changed = true;
        }
        if changed {
            let text = serde_json::to_string_pretty(&config).unwrap_or_default();
            let tmp = path.with_extension("json.tmp");
            if std::fs::create_dir_all(dir).is_ok()
                && std::fs::write(&tmp, text).is_ok()
                && std::fs::rename(&tmp, &path).is_ok()
            {}
        }
        Self {
            path,
            inner: Mutex::new(config),
        }
    }

    pub async fn get(&self) -> AppConfig {
        self.inner.lock().await.clone()
    }

    pub async fn has_access_key(&self, matches: impl Fn(&str) -> bool) -> bool {
        let config = self.inner.lock().await;
        config
            .keys
            .iter()
            .any(|item| item.legacy_scope.is_none() && matches(&item.key))
    }

    pub async fn provider_enabled(&self, id: &str) -> bool {
        let config = self.inner.lock().await;
        config.providers.iter().any(|p| p.id == id && p.enabled)
    }

    /// 读取某个 provider 的适配参数（模型 key、客户端版本等）。
    pub async fn provider_text(&self, id: &str, key: &str) -> Option<String> {
        let config = self.inner.lock().await;
        config
            .providers
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.options.get(key))
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    pub async fn auto_model(&self) -> String {
        self.inner.lock().await.settings.auto_model.clone()
    }

    pub async fn reasoning_effort(&self) -> Effort {
        self.inner.lock().await.settings.reasoning_effort
    }

    /// Model discovery is a display preference, independent of chat routing.
    pub async fn model_selection(&self, id: &str) -> Option<Vec<String>> {
        let config = self.inner.lock().await;
        config
            .providers
            .iter()
            .find(|p| p.id == id && p.enabled && !p.models_hidden)
            .map(|p| p.selected_models.clone())
    }

    /// Apply a mutation and persist the result.
    pub async fn update<T>(&self, mutate: impl FnOnce(&mut AppConfig) -> T) -> Result<T, String> {
        let mut guard = self.inner.lock().await;
        let mut next = guard.clone();
        let output = mutate(&mut next);
        self.save_locked(&next)?;
        *guard = next;
        Ok(output)
    }

    fn save_locked(&self, config: &AppConfig) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

/// Add provider entries that a newer build ships but this config predates.
///
/// Returns the ids appended, so a caller can decide whether to persist. New
/// providers always land disabled: shipping a provider must never silently
/// start routing traffic to an upstream the user has not set up.
fn ensure_known_providers(config: &mut AppConfig) -> Option<Vec<String>> {
    let defaults = AppConfig::default();
    let mut added = Vec::new();
    for candidate in defaults.providers {
        if config.providers.iter().any(|p| p.id == candidate.id) {
            continue;
        }
        added.push(candidate.id.clone());
        config.providers.push(candidate);
    }
    if added.is_empty() {
        None
    } else {
        Some(added)
    }
}

/// Mask a secret for display: keep the first 3 and last 4 characters.
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len().max(4));
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}{}{tail}", "•".repeat(8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn auto_switch_defaults_off_and_persists_per_provider() {
        let old: ProviderConfig = serde_json::from_str(r#"{"id":"trae","enabled":true}"#).unwrap();
        assert!(!old.auto_switch);
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::load(dir.path());
        store
            .update(|cfg| {
                cfg.providers
                    .iter_mut()
                    .find(|p| p.id == "workbuddy")
                    .unwrap()
                    .auto_switch = true;
            })
            .await
            .unwrap();
        let saved = ConfigStore::load(dir.path()).get().await;
        assert!(
            !saved
                .providers
                .iter()
                .find(|p| p.id == "trae")
                .unwrap()
                .auto_switch
        );
        let wb = saved
            .providers
            .iter()
            .find(|p| p.id == "workbuddy")
            .unwrap();
        assert_eq!(serde_json::to_value(wb).unwrap()["autoSwitch"], true);
        assert!(!wb.enabled);
    }

    #[tokio::test]
    async fn legacy_doubao_provider_is_removed_from_config() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = AppConfig {
            providers: vec![
                ProviderConfig {
                    id: "trae".into(),
                    name: "Trae".into(),
                    enabled: true,
                    ..Default::default()
                },
                ProviderConfig {
                    id: "workbuddy".into(),
                    name: "WorkBuddy".into(),
                    enabled: true,
                    ..Default::default()
                },
                ProviderConfig {
                    id: "doubao".into(),
                    name: "豆包".into(),
                    enabled: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        std::fs::write(
            dir.path().join("config.json"),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();
        let store = ConfigStore::load(dir.path());
        let loaded = store.get().await;
        assert!(loaded
            .providers
            .iter()
            .all(|provider| provider.id != "doubao"));
        assert!(loaded
            .providers
            .iter()
            .any(|provider| provider.id == "workbuddy"));
        let disk: AppConfig =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("config.json")).unwrap())
                .unwrap();
        assert!(disk
            .providers
            .iter()
            .all(|provider| provider.id != "doubao"));
    }

    #[tokio::test]
    async fn lightweight_defaults_off_persists_and_keeps_old_configs_valid() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::load(dir.path());
        let fresh = store.get().await;
        assert!(!fresh.settings.lightweight);
        assert_eq!(
            serde_json::to_value(&fresh.settings).unwrap()["lightweight"],
            false
        );

        store
            .update(|cfg| cfg.settings.lightweight = true)
            .await
            .unwrap();
        let reopened = ConfigStore::load(dir.path()).get().await;
        assert!(reopened.settings.lightweight);
        assert_eq!(
            serde_json::to_value(&reopened.settings).unwrap()["lightweight"],
            true
        );

        // A config.json written before the setting existed has no
        // `lightweight` key and must load as a normal (windowed) launch.
        let legacy = r#"{"settings":{"theme":"dark","silentStart":true},"providers":[],"keys":[]}"#;
        std::fs::write(dir.path().join("config.json"), legacy).unwrap();
        let loaded = ConfigStore::load(dir.path()).get().await;
        assert!(!loaded.settings.lightweight);
        assert!(
            loaded.settings.silent_start,
            "sibling settings must survive"
        );
    }
}
