//! Run the candidate relay on an ephemeral loopback port without touching the installed process.
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Uses the signed-in Trae and WorkBuddy accounts and consumes credits"]
async fn live_providers() {
    run_probe("../scripts/live-providers.mjs", true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Uses real Trae credits for the multi-turn history comparison"]
async fn live_trae_history() {
    assert!(cfg!(debug_assertions), "历史对照需要调试测试构建");
    run_probe("../scripts/live-history.mjs", false).await;
}

/// Compare the active relay login and desktop login without refreshing,
/// switching accounts, or printing identifiers. No chat traffic.
#[tokio::test]
#[ignore = "Queries Trae account status without sending a chat"]
async fn live_trae_login() {
    let dir = std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap())
        .join("com.a3switch.desktop.local");
    let store = Arc::new(CredentialStore::with_config_dir(&dir));
    let uid = store.active_uid().await.expect("A3 未选择 Trae 账号");
    let active = store.cloud_credential_for(&uid).await.expect("A3 缺少当前账号");
    let ttl = |c: &relay::auth::Credential| {
        relay::auth::jwt_expiry(&c.token).map(|t| t as i64 - chrono::Utc::now().timestamp())
    };
    eprintln!("LOGIN active_ttl_s={:?}", ttl(&active));
    if let Ok(local) = relay::auth::read_local_credential() {
        eprintln!("LOGIN same_account={} same_session={} desktop_ttl_s={:?}",
            local.user_id == active.user_id, local.token == active.token, ttl(&local));
    } else {
        eprintln!("LOGIN desktop_unavailable");
    }
    let config = GatewayConfig::from_env();
    let machine_id = config.machine_id.clone();
    let gateway = Gateway::new(config);
    let devices = virtual_device::VirtualDeviceManager::load(&dir);
    gateway.set_device_resolver(Arc::new(PoolDeviceResolver {
        devices: devices.clone(), store: store.clone(), machine_id,
    }));
    let usage = gateway.usage(&active.token, &active.user_id).await.unwrap_or_else(|e| {
        if let relay::gateway::GatewayError::Http {status, ..} = e {
            panic!("LOGIN usage HTTP {status}");
        }
        panic!("LOGIN 账号查询失败");
    });
    let code = usage["code"].as_i64().or_else(|| usage["code"].as_str()?.parse().ok());
    let (balance, _) = trae_usage_summary(&usage);
    eprintln!("LOGIN usage_code={code:?} positive_balance={:?}", balance.map(|v| v > 0.0));
    let resolved = gateway.resolved_device(&uid).await;
    let bound_device = resolved.is_some();
    let login_device = active.device.as_ref();
    let pool_device = devices.held_by(&uid).await;
    let bindings_match = match (login_device, pool_device.as_ref()) {
        (Some(login), Some(pool)) => Some(login.device_id == pool.device_id),
        _ => None,
    };
    let resolved_matches_login = match (resolved.as_ref(), login_device) {
        (Some(resolved), Some(login)) => Some(resolved.device_id == login.device_id
            && resolved.machine_id == login.machine_id),
        _ => None,
    };
    let resolved_matches_pool = match (resolved.as_ref(), pool_device.as_ref()) {
        (Some(resolved), Some(pool)) => Some(resolved.device_id == pool.device_id),
        _ => None,
    };
    eprintln!(
        "LOGIN bound_device={bound_device} login_binding={} pool_binding={} bindings_match={bindings_match:?} resolved_matches_login={resolved_matches_login:?} resolved_matches_pool={resolved_matches_pool:?}",
        login_device.is_some(), pool_device.is_some(),
    );
    let entries = gateway
        .fetch_catalog(&active.token, &active.user_id, "chat_v3")
        .await
        .unwrap_or_else(|e| match e {
            relay::gateway::GatewayError::Http { status, .. } => {
                panic!("LOGIN catalog HTTP {status}")
            }
            relay::gateway::GatewayError::Catalog { code, .. } => {
                panic!("LOGIN catalog code={code}")
            }
            _ => panic!("LOGIN 模型目录查询失败"),
        });
    let models = relay::gateway::visible_models(&entries, gateway.config.context_profile);
    let target = "deepseek-v4.1-flash-1214";
    let target_listed = models.iter().any(|model| model.config_name == target);
    let target_native = relay::agent_v5::resolve_model(target, relay::effort::Effort::Auto).is_some();
    eprintln!(
        "LOGIN bound_device={bound_device} catalog_entries={} visible_models={} target_listed={target_listed} target_native={target_native}",
        entries.len(), models.len(),
    );
    assert!(target_listed && target_native, "普通档目标模型未通过目录预检");
    if std::env::var("A3_CHECK_POOL").as_deref() == Ok("1") {
        let targets = store.cloud_usage_credentials().await;
        let mut positive = 0;
        let mut empty = 0;
        let mut failed = 0;
        let mut expired = 0;
        for (id, credential) in &targets {
            if ttl(credential).is_some_and(|v| v <= 0) {
                expired += 1;
                continue;
            }
            let available = if id == &uid {
                balance
            } else {
                gateway.usage(&credential.token, id).await.ok()
                    .and_then(|payload| trae_usage_summary(&payload).0)
            };
            match available {
                Some(b) if b > 0.0 => positive += 1,
                Some(_) => empty += 1,
                None => failed += 1,
            }
        }
        eprintln!("LOGIN pool={} positive={positive} empty={empty} expired={expired} failed={failed}", targets.len());
    }
    assert!(matches!(code, None | Some(0 | 200)) && balance.is_some(), "账号用量未通过验证");
}

// One serial request at a time. The only channel to the probe script is an
// anonymous pipe, never a debug route on the relay. No conversation, token,
// tool input, upstream identifier or billing-source map crosses the pipe.
#[cfg(debug_assertions)]
#[derive(Default)]
struct HistoryProbe {
    tags: std::collections::hash_map::RandomState,
    slots: Vec<(std::sync::mpsc::Receiver<serde_json::Value>, relay::history::History)>,
}

#[cfg(debug_assertions)]
impl HistoryProbe {
    fn attach(&mut self, mut gateway: Gateway, activity: &relay::activity::Activity) -> Gateway {
        use relay::gateway::NativeSample;
        use serde_json::{json, Value};
        use std::hash::BuildHasher;
        let tags = self.tags.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        gateway.history_probe = Some(Arc::new(move |event| {
            let tag = |s: &str| (!s.is_empty()).then(|| format!("{:016x}", tags.hash_one(s)));
            let sample = match event {
                NativeSample::Attempt { account, conversation, model, refs, new_messages, input, reason } => json!({
                    "type":"send", "account":tag(account), "session":tag(conversation),
                    "model":model.config_name, "effort":model.level, "input":input,
                    "refs":refs, "messages":new_messages, "reason":reason
                }),
                NativeSample::Round { cumulative, missing_history } => {
                    let count = |k: &str| cumulative.and_then(|v| v.get(k)).and_then(Value::as_u64);
                    json!({
                        "type":"stream", "observed":cumulative.is_some(), "missing_history":missing_history,
                        "total":count("prompt_tokens"), "output":count("completion_tokens"),
                        "read":count("cache_read_input_tokens"), "write":count("cache_creation_input_tokens")
                    })
                }
                NativeSample::Bill { usage, polls } => json!({
                    "type":"bill", "polls":polls, "total":usage.input_tokens, "output":usage.output_tokens,
                    "read":usage.cache_read, "write":usage.cache_write, "credit":usage.credits
                }),
            };
            let _ = tx.send(sample);
        }));
        self.slots.push((rx, activity.history.clone()));
        gateway
    }

    fn run(&self, command: &mut std::process::Command) -> std::io::Result<std::process::ExitStatus> {
        use serde_json::json;
        use std::io::{BufRead, BufReader, Write};
        use std::process::Stdio;
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let mut input = child.stdin.take().unwrap();
        for line in BufReader::new(child.stdout.take().unwrap()).lines() {
            let index: usize = line?.parse().expect("需要本次实验的实例编号");
            let (events, history) = &self.slots[index];
            let trace = history.list("trae").first()
                .and_then(|row| history.detail("trae", row.id))
                .map(|d| json!({
                    "n":d.row.id, "total":d.input, "output":d.row.exact.then_some(d.row.tokens),
                    "read":d.cache_read, "write":d.cache_write, "credit":d.credit
                }));
            let data = json!({"events":events.try_iter().collect::<Vec<_>>(), "trace":trace});
            writeln!(input, "{data}")?;
        }
        child.wait()
    }
}

async fn run_probe(script: &str, both: bool) {
    let dir = std::path::PathBuf::from(std::env::var_os("APPDATA").expect("Windows APPDATA"))
        .join("com.a3switch.desktop.local");
    assert!(dir.is_dir(), "请先在 A3Switch 中登录两家供应商");
    // Explicit comparison with the session used by the official client.
    // Never import this login, switch the selected account, or mix its device
    // with the pool. The release gate always tests the normal A3 selection.
    let desktop = !both && std::env::var("A3_HISTORY_LOGIN").as_deref() == Ok("desktop");
    let store = if desktop {
        assert!(std::env::var_os("TRAE_TOKEN").is_none(), "本机对照不接受环境令牌");
        let store = Arc::new(CredentialStore::new());
        assert!(store.get().await.is_ok(), "请先登录 Trae CN");
        assert_eq!(store.source().await, "local-storage");
        store
    } else {
        Arc::new(CredentialStore::with_config_dir(&dir))
    };
    let key = uuid::Uuid::new_v4().simple().to_string();
    let mut addrs = vec![];
    let mut servers = vec![];
    #[cfg(debug_assertions)]
    let mut probe = HistoryProbe::default();
    // Each control turn starts with no local history references.
    for _ in 0..(if both { 1 } else { 3 }) {
        let config = GatewayConfig::from_env();
        assert!(config.native_enabled, "请使用正式 Trae 原生通道");
        let machine_id = config.machine_id.clone();
        let activity = relay::activity::Activity::default();
        let gateway = Gateway::new(config);
        #[cfg(debug_assertions)]
        let gateway = if both { gateway } else { probe.attach(gateway, &activity) };
        let gateway = Arc::new(gateway);
        assert_eq!(
            gateway.billing_base(),
            relay::agent_native::DEFAULT_NATIVE_GATEWAY
        );
        if !desktop {
            gateway.set_device_resolver(Arc::new(PoolDeviceResolver {
                devices: virtual_device::VirtualDeviceManager::load(&dir),
                store: store.clone(),
                machine_id,
            }));
        }
        let wb = if both {
            let wb = Arc::new(WorkBuddy::new(&dir));
            if !wb.configured().await {
                wb.authorize().await.expect("WorkBuddy 授权失败");
            }

            Some(wb)
        } else {
            None
        };
        let state = server::RelayState::new(
            key.clone(),
            server::Catalog::new(gateway, store.clone()),
            None,
            wb,
            activity,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(server::serve(listener, state, rx));
        servers.push((tx, task));
        addrs.push(addr.to_string());
    }
    let mut command = std::process::Command::new("node");
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg(script)
        .env("A3_TEST_ADDR", &addrs[0])
        .env("A3_COLD_ADDRS", addrs[1..].join(","))
        .env("A3_TEST_KEY", key);
    #[cfg(debug_assertions)]
    let status = if both { command.status() } else { probe.run(&mut command) };
    #[cfg(not(debug_assertions))]
    let status = command.status();
    for (tx, task) in servers {
        let _ = tx.send(());
        task.await.unwrap().unwrap();
    }
    assert!(status.expect("启动 Node.js 回归测试失败").success(), "真实供应商回归失败，已停止打包");
}
