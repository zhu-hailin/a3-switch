//! Centralized daily check-in for WorkBuddy, Trae and Doubao.
//!
//! All check-in controls live on the dedicated check-in page; the background
//! scheduler and manual one-click button share this module and its day guards.

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

pub const PROVIDERS: [&str; 3] = ["workbuddy", "trae", "doubao"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckinAuto {
    pub workbuddy: bool,
    pub trae: bool,
    pub doubao: bool,
}

impl CheckinAuto {
    fn get(&self, provider: &str) -> bool {
        match provider {
            "workbuddy" => self.workbuddy,
            "trae" => self.trae,
            "doubao" => self.doubao,
            _ => false,
        }
    }

    fn set(&mut self, provider: &str, enabled: bool) -> bool {
        match provider {
            "workbuddy" => self.workbuddy = enabled,
            "trae" => self.trae = enabled,
            "doubao" => self.doubao = enabled,
            _ => return false,
        }
        true
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckinAccountRow {
    pub uid: String,
    pub nickname: String,
    /// `claimed`, `already`, `device`, `unavailable` or `error`.
    pub status: String,
    pub reward: Option<i64>,
    pub streak: Option<i64>,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckinLastRun {
    pub date: String,
    pub updated_at: String,
    pub status: String,
    pub message: String,
    pub reward: Option<i64>,
    pub streak: Option<i64>,
    pub accounts: Vec<CheckinAccountRow>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CheckinData {
    version: u32,
    auto: CheckinAuto,
    last: HashMap<String, CheckinLastRun>,
    /// Provider -> local date when an automatic/manual claim was attempted.
    attempted: HashMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinProviderView {
    pub id: &'static str,
    pub name: &'static str,
    pub connected: bool,
    pub account_count: usize,
    pub connection_note: String,
    pub auto: bool,
    pub attempted_today: bool,
    pub last: Option<CheckinLastRun>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinOverview {
    pub today: String,
    pub running: bool,
    pub providers: Vec<CheckinProviderView>,
}

#[derive(Clone, Debug)]
struct ProviderRun {
    status: String,
    message: String,
    reward: Option<i64>,
    streak: Option<i64>,
    accounts: Vec<CheckinAccountRow>,
    attempted: bool,
}

pub struct CheckinManager {
    path: PathBuf,
    data: Mutex<CheckinData>,
    run_lock: Mutex<()>,
}

impl CheckinManager {
    pub fn load(dir: &Path, legacy_workbuddy_auto: bool) -> Self {
        let path = dir.join("checkin.json");
        let existed = path.exists();
        let mut data = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CheckinData>(&bytes).ok())
            .unwrap_or_default();
        if !existed {
            data.auto.workbuddy = legacy_workbuddy_auto;
            data.auto.doubao = true;
            data.version = 2;
            let _ = save_data(&path, &data);
        } else if data.version < 2 {
            // Doubao's verified browser check-in is safe to run automatically,
            // so enable its daily auto check-in for existing installs too.
            data.auto.doubao = true;
            data.version = 2;
            let _ = save_data(&path, &data);
        }
        data.version = data.version.max(2);
        Self {
            path,
            data: Mutex::new(data),
            run_lock: Mutex::new(()),
        }
    }

    async fn auto_prefs(&self) -> CheckinAuto {
        self.data.lock().await.auto.clone()
    }

    async fn skip_auto(&self, provider: &str, today: &str, startup: bool) -> bool {
        let data = self.data.lock().await;
        skip_auto_locked(&data, provider, today, startup)
    }

    async fn set_auto(&self, provider: &str, enabled: bool) -> Result<(), String> {
        let mut data = self.data.lock().await;
        if !data.auto.set(provider, enabled) {
            return Err("未知的签到供应商。".into());
        }
        save_data(&self.path, &data)
    }

    async fn record(&self, provider: &str, run: ProviderRun, today: &str) -> Result<(), String> {
        let mut data = self.data.lock().await;
        data.last.insert(
            provider.to_string(),
            CheckinLastRun {
                date: today.to_string(),
                updated_at: Local::now().to_rfc3339(),
                status: run.status,
                message: run.message,
                reward: run.reward,
                streak: run.streak,
                accounts: run.accounts,
            },
        );
        if run.attempted {
            data.attempted
                .insert(provider.to_string(), today.to_string());
        }
        save_data(&self.path, &data)
    }

    pub async fn overview(&self, state: &AppState) -> CheckinOverview {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let (auto, last, attempted) = {
            let data = self.data.lock().await;
            (data.auto.clone(), data.last.clone(), data.attempted.clone())
        };
        let running = self.run_lock.try_lock().is_err();
        let mut providers = Vec::with_capacity(3);
        for (id, name) in [
            ("workbuddy", "WorkBuddy"),
            ("trae", "Trae"),
            ("doubao", "豆包"),
        ] {
            let (connected, account_count, note) = connection_state(state, id).await;
            providers.push(CheckinProviderView {
                id,
                name,
                connected,
                account_count,
                connection_note: note,
                auto: auto.get(id),
                attempted_today: attempted.get(id).is_some_and(|date| date == &today),
                last: last.get(id).cloned(),
            });
        }
        CheckinOverview {
            today,
            running,
            providers,
        }
    }

    pub async fn run_all(&self, state: &AppState) -> Result<CheckinOverview, String> {
        let _guard = self.run_lock.lock().await;
        let today = Local::now().format("%Y-%m-%d").to_string();
        let (wb, trae, doubao) =
            tokio::join!(run_workbuddy(state), run_trae(state), run_doubao(state),);
        self.record("workbuddy", wb, &today).await?;
        self.record("trae", trae, &today).await?;
        self.record("doubao", doubao, &today).await?;
        Ok(self.overview(state).await)
    }

    /// Called by the background scheduler at startup and on date changes.
    /// Each enabled provider runs at most once per local day. `startup` lets a
    /// fresh launch retry today's unfinished/failed provider once, while still
    /// skipping providers already confirmed (`claimed` / `already`) today.
    pub async fn auto_tick(&self, state: &AppState, startup: bool) {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let auto = self.auto_prefs().await;
        for provider in PROVIDERS {
            if !auto.get(provider) || self.skip_auto(provider, &today, startup).await {
                continue;
            }
            let (connected, _, _) = connection_state(state, provider).await;
            if !connected {
                continue;
            }
            let Ok(_guard) = self.run_lock.try_lock() else {
                continue;
            };
            // Re-check after taking the lock so a manual run or another tick
            // cannot duplicate the same day's claim.
            if !self.auto_prefs().await.get(provider)
                || self.skip_auto(provider, &today, startup).await
            {
                continue;
            }
            let run = match provider {
                "workbuddy" => run_workbuddy(state).await,
                "trae" => run_trae(state).await,
                "doubao" => run_doubao(state).await,
                _ => continue,
            };
            let summary = format!("{} {}", run.status, run.message);
            if let Err(error) = self.record(provider, run, &today).await {
                relay::log::write(&format!("{provider} auto checkin save failed: {error}"));
            } else {
                relay::log::write(&format!("{provider} auto checkin: {summary}"));
            }
        }
    }
}

fn skip_auto_locked(data: &CheckinData, provider: &str, today: &str, startup: bool) -> bool {
    let last = data.last.get(provider);
    let confirmed_today = last.is_some_and(|run| {
        run.date == today && matches!(run.status.as_str(), "claimed" | "already")
    });
    if confirmed_today {
        return true;
    }
    if startup {
        // A fresh process checks today's unfinished provider again even if an
        // earlier attempt (error/partial/unavailable) was recorded today.
        return false;
    }
    data.attempted
        .get(provider)
        .is_some_and(|date| date == today)
}

/// Delay until the next background auto-checkin tick. Normal ticks are at most
/// 60 seconds apart; around midnight the sleep is shortened to wake at
/// 00:00:01 local time so the new day's check-in starts promptly.
fn next_tick_delay(now: DateTime<Local>) -> Duration {
    let next_day = now.date_naive().succ_opt();
    let midnight = next_day.and_then(|day| {
        let target = day.and_hms_opt(0, 0, 1)?;
        Local
            .from_local_datetime(&target)
            .earliest()
            .or_else(|| Local.from_local_datetime(&target).latest())
    });
    let until_midnight = midnight
        .map(|target| target.signed_duration_since(now))
        .and_then(|delta| delta.to_std().ok())
        .unwrap_or_else(|| Duration::from_secs(60));
    until_midnight
        .min(Duration::from_secs(60))
        .max(Duration::from_millis(200))
}

pub fn spawn_auto_scheduler(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        // Startup auto check: let the window/tray and credential stores settle
        // briefly, then inspect every enabled provider immediately.
        tokio::time::sleep(Duration::from_secs(3)).await;
        {
            let state = app.state::<AppState>();
            state.checkin.auto_tick(state.inner(), true).await;
        }
        loop {
            let delay = next_tick_delay(Local::now());
            tokio::time::sleep(delay).await;
            let state = app.state::<AppState>();
            state.checkin.auto_tick(state.inner(), false).await;
        }
    });
}

fn save_data(path: &Path, data: &CheckinData) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

async fn connection_state(state: &AppState, provider: &str) -> (bool, usize, String) {
    match provider {
        "workbuddy" => {
            let accounts = state
                .workbuddy
                .cloud_accounts()
                .await
                .map(|view| view.accounts)
                .unwrap_or_default();
            let configured = state.workbuddy.configured().await;
            let count = accounts.len();
            let active = accounts.iter().find(|account| account.active);
            let note = if configured || count > 0 {
                format!(
                    "{} 个账号{}",
                    count,
                    active
                        .map(|account| format!(" · 当前 {}", account.nickname))
                        .unwrap_or_default()
                )
            } else {
                "未登录 WorkBuddy".to_string()
            };
            (configured || count > 0, count, note)
        }
        "trae" => {
            let view = state.store.cloud_accounts().await;
            let active = view
                .accounts
                .iter()
                .find(|account| account.active)
                .or_else(|| view.accounts.first());
            let count = view.accounts.len();
            let connected = view.active_uid.is_some() || active.is_some();
            let note = if connected {
                format!(
                    "当前 {}",
                    active
                        .map(|account| account.nickname.clone())
                        .unwrap_or_else(|| "Trae 账号".into())
                )
            } else {
                "未登录 Trae".to_string()
            };
            (connected, count, note)
        }
        "doubao" => {
            let status = tokio::task::spawn_blocking(doubao_checkin::local_status)
                .await
                .unwrap_or_default();
            (status.connected, usize::from(status.connected), status.note)
        }
        _ => (false, 0, "未知供应商".into()),
    }
}

fn status_from_accounts(accounts: &[CheckinAccountRow]) -> (String, String) {
    let claimed = accounts
        .iter()
        .filter(|row| row.status == "claimed")
        .count();
    let already = accounts
        .iter()
        .filter(|row| row.status == "already" || row.status == "device")
        .count();
    let errors = accounts.iter().filter(|row| row.status == "error").count();
    if claimed > 0 && errors > 0 {
        (
            "partial".into(),
            format!("领取 {claimed} 个，失败 {errors} 个"),
        )
    } else if claimed > 0 {
        ("claimed".into(), format!("领取 {claimed} 个"))
    } else if errors > 0 && already == 0 {
        ("error".into(), format!("{errors} 个账号失败"))
    } else if errors > 0 {
        (
            "partial".into(),
            format!("已签到 {already} 个，失败 {errors} 个"),
        )
    } else if already > 0 {
        ("already".into(), format!("今日已签到 {already} 个"))
    } else {
        ("unavailable".into(), "没有可签到的账号".into())
    }
}

async fn run_workbuddy(state: &AppState) -> ProviderRun {
    let accounts = match state.workbuddy.cloud_accounts().await {
        Ok(view) => view.accounts,
        Err(error) => {
            return ProviderRun {
                status: "error".into(),
                message: error.to_string(),
                reward: None,
                streak: None,
                accounts: Vec::new(),
                attempted: false,
            }
        }
    };
    if accounts.is_empty() {
        return ProviderRun {
            status: "unavailable".into(),
            message: "未登录 WorkBuddy".into(),
            reward: None,
            streak: None,
            accounts: Vec::new(),
            attempted: false,
        };
    }
    let nicknames: HashMap<&str, &str> = accounts
        .iter()
        .map(|account| (account.uid.as_str(), account.nickname.as_str()))
        .collect();
    let _attempt = state.workbuddy_auto_attempt.lock().await;
    let report = state.workbuddy.cloud_checkin_all().await;
    let mut rows = Vec::new();
    let mut total_reward = 0i64;
    let mut total_streak = 0i64;
    for item in &report.results {
        let nickname = nicknames
            .get(item.uid.as_str())
            .copied()
            .unwrap_or("WorkBuddy 账号")
            .to_string();
        match (&item.outcome, &item.error) {
            (Some(outcome), _) => {
                if outcome.already {
                    rows.push(CheckinAccountRow {
                        uid: item.uid.clone(),
                        nickname,
                        status: "already".into(),
                        reward: (outcome.credit > 0).then_some(outcome.credit),
                        streak: (outcome.streak_days > 0).then_some(outcome.streak_days),
                        message: if outcome.credit > 0 {
                            format!("今日已签到 +{}", outcome.credit)
                        } else {
                            "今日已签到".into()
                        },
                    });
                } else {
                    total_reward += outcome.credit.max(0);
                    total_streak = total_streak.max(outcome.streak_days);
                    rows.push(CheckinAccountRow {
                        uid: item.uid.clone(),
                        nickname,
                        status: "claimed".into(),
                        reward: Some(outcome.credit),
                        streak: (outcome.streak_days > 0).then_some(outcome.streak_days),
                        message: "签到成功".into(),
                    });
                }
            }
            (None, Some(error)) => rows.push(CheckinAccountRow {
                uid: item.uid.clone(),
                nickname,
                status: "error".into(),
                reward: None,
                streak: None,
                message: error.clone(),
            }),
            _ => rows.push(CheckinAccountRow {
                uid: item.uid.clone(),
                nickname,
                status: "unavailable".into(),
                reward: None,
                streak: None,
                message: "未返回结果".into(),
            }),
        }
    }
    if let Some(active_uid) = &report.active_uid {
        if let Some(item) = report.results.iter().find(|item| &item.uid == active_uid) {
            if let Some(outcome) = &item.outcome {
                let _ = remember_checkin(state, Local::now(), outcome).await;
            }
        }
    }
    let (status, message) = status_from_accounts(&rows);
    ProviderRun {
        status,
        message,
        reward: (total_reward > 0).then_some(total_reward),
        streak: (total_streak > 0).then_some(total_streak),
        accounts: rows,
        attempted: true,
    }
}

async fn run_trae(state: &AppState) -> ProviderRun {
    let view = state.store.cloud_accounts().await;
    let active = view
        .accounts
        .iter()
        .find(|account| account.active)
        .or_else(|| view.accounts.first());
    let credential = match state.store.get().await {
        Ok(credential) => credential,
        Err(_) => {
            return ProviderRun {
                status: "unavailable".into(),
                message: "未登录 Trae".into(),
                reward: None,
                streak: None,
                accounts: Vec::new(),
                attempted: view.active_uid.is_some() || active.is_some(),
            }
        }
    };
    let uid = if credential.user_id.trim().is_empty() {
        view.active_uid.clone().unwrap_or_default()
    } else {
        credential.user_id.clone()
    };
    let nickname = active
        .filter(|account| account.uid == uid)
        .map(|account| account.nickname.clone())
        .unwrap_or_else(|| "Trae 当前账号".into());
    let result = state
        .gateway
        .checkin_claim(&credential.token, &credential.user_id)
        .await;
    let payload = match result {
        Ok(payload) => payload,
        Err(error) => {
            return ProviderRun {
                status: "error".into(),
                message: error.to_string(),
                reward: None,
                streak: None,
                accounts: vec![CheckinAccountRow {
                    uid,
                    nickname,
                    status: "error".into(),
                    reward: None,
                    streak: None,
                    message: error.to_string(),
                }],
                attempted: true,
            }
        }
    };
    let message = payload
        .get("message")
        .or_else(|| payload.get("msg"))
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let payload_code = payload.get("code").and_then(|value| value.as_i64());
    let success = payload_code.is_none_or(|code| code == 0);
    let already_device = payload_code == Some(9095);
    // Read status for reward/streak metadata; the claim response remains the
    // authority for whether this attempt succeeded.
    let status_payload = state
        .gateway
        .checkin_status(&credential.token, &credential.user_id)
        .await
        .unwrap_or_default();
    let credits = status_payload
        .get("credits")
        .and_then(|value| value.as_i64())
        .or_else(|| payload.get("credits").and_then(|value| value.as_i64()));
    let streak = status_payload
        .get("streak_days")
        .or_else(|| status_payload.get("consecutive_days"))
        .and_then(|value| value.as_i64())
        .or_else(|| payload.get("streak_days").and_then(|value| value.as_i64()));
    if success {
        state
            .trae_usage_cache
            .lock()
            .await
            .remove(credential.user_id.trim());
        let stamp = chrono::Utc::now().to_rfc3339();
        let _ = state
            .config
            .update(|cfg| {
                if let Some(provider) = cfg.providers.iter_mut().find(|p| p.id == "trae") {
                    provider.last_checkin_at = Some(stamp);
                }
            })
            .await;
        let row = CheckinAccountRow {
            uid,
            nickname,
            status: "claimed".into(),
            reward: credits,
            streak,
            message: if message.is_empty() {
                "签到成功".into()
            } else {
                message.clone()
            },
        };
        ProviderRun {
            status: "claimed".into(),
            message: "签到成功".into(),
            reward: credits,
            streak,
            accounts: vec![row],
            attempted: true,
        }
    } else if already_device {
        let text = if message.is_empty() {
            "本设备今日已签到".to_string()
        } else {
            message
        };
        ProviderRun {
            status: "already".into(),
            message: text.clone(),
            reward: credits,
            streak,
            accounts: vec![CheckinAccountRow {
                uid,
                nickname,
                status: "device".into(),
                reward: credits,
                streak,
                message: text,
            }],
            attempted: true,
        }
    } else {
        let text = if message.is_empty() {
            "签到未成功，请稍后再试。".to_string()
        } else {
            message
        };
        ProviderRun {
            status: "error".into(),
            message: text.clone(),
            reward: None,
            streak: None,
            accounts: vec![CheckinAccountRow {
                uid,
                nickname,
                status: "error".into(),
                reward: None,
                streak: None,
                message: text,
            }],
            attempted: true,
        }
    }
}

async fn run_doubao(state: &AppState) -> ProviderRun {
    let _ = state;
    match tokio::time::timeout(Duration::from_secs(120), doubao_checkin::run()).await {
        Ok(Ok(outcome)) => {
            let row = CheckinAccountRow {
                uid: "doubao-local".into(),
                nickname: "豆包桌面端".into(),
                status: outcome.status.clone(),
                reward: outcome.reward,
                streak: outcome.streak,
                message: outcome.message.clone(),
            };
            ProviderRun {
                status: outcome.status.clone(),
                message: outcome.message,
                reward: outcome.reward,
                streak: outcome.streak,
                accounts: vec![row],
                // The browser actually inspected Doubao's activity state, so
                // periodic ticks should not reopen it every minute today; a
                // fresh app launch still retries an unfinished/unavailable
                // state through the startup check.
                attempted: true,
            }
        }
        Ok(Err(error)) => ProviderRun {
            status: "error".into(),
            message: error.clone(),
            reward: None,
            streak: None,
            accounts: vec![CheckinAccountRow {
                uid: "doubao-local".into(),
                nickname: "豆包桌面端".into(),
                status: "error".into(),
                reward: None,
                streak: None,
                message: error,
            }],
            attempted: true,
        },
        Err(_) => ProviderRun {
            status: "error".into(),
            message: "豆包签到超时，请先到官方页面核对，勿重复提交。".into(),
            reward: None,
            streak: None,
            accounts: vec![CheckinAccountRow {
                uid: "doubao-local".into(),
                nickname: "豆包桌面端".into(),
                status: "error".into(),
                reward: None,
                streak: None,
                message: "豆包签到超时，请先到官方页面核对，勿重复提交。".into(),
            }],
            attempted: true,
        },
    }
}

#[tauri::command]
pub async fn checkin_overview(state: State<'_, AppState>) -> Result<CheckinOverview, String> {
    let state = state.inner();
    Ok(state.checkin.overview(state).await)
}

#[tauri::command]
pub async fn checkin_set_auto(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    provider: String,
    enabled: bool,
) -> Result<CheckinOverview, String> {
    let state = state.inner();
    state.checkin.set_auto(provider.as_str(), enabled).await?;
    if enabled {
        // Run the daily check-in on the next available tick immediately
        // instead of waiting for the 60-second scheduler loop.
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            state.checkin.auto_tick(state.inner(), false).await;
        });
    }
    Ok(state.checkin.overview(state).await)
}

#[tauri::command]
pub async fn checkin_run(state: State<'_, AppState>) -> Result<CheckinOverview, String> {
    let state = state.inner();
    state.checkin.run_all(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkin_auto_prefs_toggle_and_reject_unknown_provider() {
        let mut auto = CheckinAuto::default();
        assert!(auto.set("workbuddy", true));
        assert!(auto.workbuddy);
        assert!(auto.set("trae", true));
        assert!(auto.trae);
        assert!(auto.set("doubao", true));
        assert!(auto.doubao);
        assert!(!auto.set("unknown", true));
        auto.workbuddy = false;
        assert!(!auto.workbuddy);
    }

    #[test]
    fn accounts_summary_distinguishes_partial_and_already() {
        let rows = vec![
            CheckinAccountRow {
                status: "claimed".into(),
                ..Default::default()
            },
            CheckinAccountRow {
                status: "error".into(),
                ..Default::default()
            },
        ];
        assert_eq!(status_from_accounts(&rows).0, "partial");
        let rows = vec![
            CheckinAccountRow {
                status: "already".into(),
                ..Default::default()
            },
            CheckinAccountRow {
                status: "claimed".into(),
                ..Default::default()
            },
        ];
        assert_eq!(status_from_accounts(&rows).0, "claimed");
        let rows = vec![CheckinAccountRow {
            status: "error".into(),
            ..Default::default()
        }];
        assert_eq!(status_from_accounts(&rows).0, "error");
    }

    #[test]
    fn startup_retries_unfinished_but_skips_confirmed_days() {
        let mut data = CheckinData::default();
        assert!(!skip_auto_locked(&data, "doubao", "2026-12-25", false));
        data.attempted.insert("doubao".into(), "2026-12-25".into());
        assert!(skip_auto_locked(&data, "doubao", "2026-12-25", false));
        assert!(!skip_auto_locked(&data, "doubao", "2026-12-25", true));
        data.last.insert(
            "doubao".into(),
            CheckinLastRun {
                date: "2026-12-25".into(),
                status: "already".into(),
                ..Default::default()
            },
        );
        assert!(skip_auto_locked(&data, "doubao", "2026-12-25", true));
        assert!(!skip_auto_locked(&data, "doubao", "2026-12-26", true));
    }

    #[test]
    fn scheduler_wakes_right_after_local_midnight_and_caps_normal_ticks() {
        use chrono::TimeZone;
        let late = Local
            .with_ymd_and_hms(2026, 12, 25, 23, 59, 30)
            .single()
            .unwrap();
        let delay = next_tick_delay(late);
        assert!(delay >= Duration::from_secs(30), "{delay:?}");
        assert!(delay <= Duration::from_secs(32), "{delay:?}");
        let noon = Local
            .with_ymd_and_hms(2026, 12, 25, 12, 0, 0)
            .single()
            .unwrap();
        assert_eq!(next_tick_delay(noon), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn state_migrates_legacy_workbuddy_auto_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CheckinManager::load(dir.path(), true);
        assert!(manager.auto_prefs().await.workbuddy);
        manager.set_auto("trae", true).await.unwrap();
        let reopened = CheckinManager::load(dir.path(), false);
        assert!(reopened.auto_prefs().await.workbuddy);
        assert!(reopened.auto_prefs().await.trae);
        assert!(reopened.auto_prefs().await.doubao);
    }

    #[tokio::test]
    async fn existing_v1_state_enables_doubao_auto_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checkin.json");
        let old = serde_json::json!({
            "version": 1,
            "auto": {"workbuddy": true, "trae": false, "doubao": false}
        });
        std::fs::write(&path, old.to_string()).unwrap();
        let manager = CheckinManager::load(dir.path(), false);
        assert!(manager.auto_prefs().await.doubao);
        manager.set_auto("doubao", false).await.unwrap();
        let reopened = CheckinManager::load(dir.path(), false);
        assert!(!reopened.auto_prefs().await.doubao);
    }
}
