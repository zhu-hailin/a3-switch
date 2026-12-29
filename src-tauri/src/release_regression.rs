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
    run_probe("../scripts/live-history.mjs", false).await;
}

async fn run_probe(script: &str, both: bool) {
    let dir = std::path::PathBuf::from(std::env::var_os("APPDATA").expect("Windows APPDATA"))
        .join("com.a3switch.desktop.local");
    assert!(dir.is_dir(), "请先在 A3Switch 中登录两家供应商");
    let store = Arc::new(CredentialStore::with_config_dir(&dir));
    let key = uuid::Uuid::new_v4().simple().to_string();
    let mut addrs = vec![];
    let mut servers = vec![];
    // Each control turn starts with no local history references.
    for _ in 0..(if both { 1 } else { 3 }) {
        let config = GatewayConfig::from_env();
        assert!(config.native_enabled, "请使用正式 Trae 原生通道");
        let machine_id = config.machine_id.clone();
        let gateway = Arc::new(Gateway::new(config));
        assert_eq!(
            gateway.billing_base(),
            relay::agent_native::DEFAULT_NATIVE_GATEWAY
        );
        gateway.set_device_resolver(Arc::new(PoolDeviceResolver {
            devices: virtual_device::VirtualDeviceManager::load(&dir),
            store: store.clone(),
            machine_id,
        }));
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
            relay::activity::Activity::default(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(server::serve(listener, state, rx));
        servers.push((tx, task));
        addrs.push(addr.to_string());
    }
    let status = std::process::Command::new("node")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg(script)
        .env("A3_TEST_ADDR", &addrs[0])
        .env("A3_COLD_ADDRS", addrs[1..].join(","))
        .env("A3_TEST_KEY", key)
        .status()
        .expect("启动 Node.js 回归测试失败");
    for (tx, task) in servers {
        let _ = tx.send(());
        task.await.unwrap().unwrap();
    }
    assert!(status.success(), "真实供应商回归失败，已停止打包");
}
