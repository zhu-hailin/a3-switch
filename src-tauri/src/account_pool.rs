use super::*;
use futures_util::{stream, StreamExt};
use relay::pool::Health;

async fn accounts(state: &AppState, provider: &str) -> Result<Vec<(String, bool)>, String> {
    match provider {
        "workbuddy" => {
            let mut accounts = state
                .workbuddy
                .cloud_accounts()
                .await
                .map_err(|e| e.to_string())?
                .accounts;
            // Keep working, non-renewable sessions as a last resort.
            accounts.sort_by_key(|a| !a.refreshable);
            Ok(accounts.into_iter().map(|a| (a.uid, a.active)).collect())
        }
        "trae" => Ok(state
            .store
            .cloud_accounts()
            .await
            .accounts
            .into_iter()
            .map(|a| (a.uid, a.active))
            .collect()),
        _ => Err("未知供应商".into()),
    }
}

async fn check(
    state: &AppState,
    provider: &str,
    uid: &str,
    cleanup: bool,
    probe_chat: bool,
) -> Result<Health, String> {
    let probe = async {
        match provider {
            "workbuddy" => {
                if probe_chat {
                    state.workbuddy.check_pool_chat(uid).await
                } else {
                    state.workbuddy.check_pool_account(uid, cleanup).await
                }
            }
            "trae" => {
                if probe_chat {
                    state.store.check_pool_chat(&state.gateway, uid).await
                } else {
                    state
                        .store
                        .check_pool_account(&state.gateway, uid, cleanup)
                        .await
                }
            }
            _ => Err("未知供应商".into()),
        }
    };
    tokio::time::timeout(Duration::from_secs(75), probe)
        .await
        .unwrap_or(Ok(Health::Network))
}

#[derive(Serialize)]
pub struct Checks {
    states: HashMap<String, Health>,
    errors: Vec<String>,
}

#[tauri::command]
pub async fn pool_check(
    state: State<'_, AppState>,
    provider: String,
    remove: Option<Vec<String>>,
) -> Result<Checks, String> {
    let state = state.inner();
    let provider = provider.as_str();
    let cleanup = remove.is_some();
    // Manual "check" verifies the real chat path; cleanup only needs auth.
    let probe_chat = remove.is_none();
    let targets = accounts(state, provider)
        .await?
        .into_iter()
        .filter(|(uid, active)| {
            remove
                .as_ref()
                .is_none_or(|ids| !active && ids.contains(uid))
        })
        .collect::<Vec<_>>();
    let results = stream::iter(targets)
        .map(|(uid, _)| async move {
            let result = check(state, provider, &uid, cleanup, probe_chat).await;
            (uid, result)
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    let mut report = Checks {
        states: HashMap::new(),
        errors: vec![],
    };
    for (uid, result) in results {
        match result {
            Ok(status) => {
                if status == Health::Removed && provider == "trae" {
                    state.trae_usage_cache.lock().await.remove(&uid);
                    // The account was removed by cleanup: release its virtual
                    // device binding so the device is a free spare again.
                    let released = state.devices.release_for_account(&uid).await;
                    if !released.is_empty() {
                        relay::log::write(&format!(
                            "trae cloud account removed by cleanup uid={uid}; released device(s): {}",
                            released.join(", ")
                        ));
                    }
                }
                report.states.insert(uid, status);
            }
            Err(e) => report.errors.push(e),
        }
    }
    Ok(report)
}

async fn has_active_limit(state: &AppState, provider: &str, uid: &str) -> bool {
    match provider {
        "workbuddy" => state.workbuddy.has_active_limit(uid, None).await,
        "trae" => state.store.has_active_limit(uid, None).await,
        _ => false,
    }
}

async fn enabled(state: &AppState, provider: &str) -> bool {
    state
        .config
        .get()
        .await
        .providers
        .iter()
        .any(|p| p.id == provider && p.enabled && p.auto_switch)
}

// Switch the login for subsequent requests only. Never replay an in-flight conversation.
pub async fn monitor(state: &AppState, provider: &'static str) -> Result<(), String> {
    if !enabled(state, provider).await {
        return Ok(());
    }
    let pool = accounts(state, provider).await?;
    let Some((current, _)) = pool.iter().find(|(_, active)| *active) else {
        return Ok(());
    };
    if pool.len() < 2
        || !(has_active_limit(state, provider, current).await
            || check(state, provider, current, false, false)
                .await?
                .needs_switch())
    {
        return Ok(());
    }
    for (uid, active) in &pool {
        if *active
            || has_active_limit(state, provider, uid).await
            || check(state, provider, uid, false, true).await? != Health::Ready
        {
            continue;
        }
        if !enabled(state, provider).await || state.activity.is_busy() {
            return Ok(());
        }
        if switch(state, provider, current, uid).await.is_err() {
            // A candidate may have disappeared or failed final validation.
            // Recheck the active account before trying another one.
            relay::log::write(&format!("{provider} backup account switch failed"));
            if !accounts(state, provider)
                .await?
                .iter()
                .any(|(id, active)| *active && id == current)
            {
                return Ok(());
            }
            continue;
        }
        state.activity.account_switched(provider);
        state
            .config
            .update(|cfg| {
                if let Some(p) = cfg.providers.iter_mut().find(|p| p.id == provider) {
                    p.last_checkin_at = None;
                    p.last_workbuddy_checkin = None;
                }
            })
            .await?;
        relay::log::write(&format!("{provider} automatic account switch completed"));
        return Ok(());
    }
    relay::log::write(&format!("{provider} no available backup account"));
    Ok(())
}

async fn switch(state: &AppState, provider: &str, current: &str, uid: &str) -> Result<(), String> {
    if provider == "workbuddy" {
        let target = state
            .workbuddy
            .prepare_cloud_switch(uid)
            .await
            .map_err(|e| e.to_string())?;
        let mut last = state.workbuddy_auto_attempt.lock().await;
        state
            .workbuddy
            .switch_if_current(target, Some(current))
            .await
            .map_err(|e| e.to_string())?;
        *last = None;
        *state.workbuddy_resume_error.lock().await = None;
    } else {
        state
            .store
            .switch_if_current(uid, Some(current))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
