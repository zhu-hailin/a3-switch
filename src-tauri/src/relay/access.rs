use axum::http::{header, HeaderMap};

use super::config::ConfigStore;

pub(super) async fn authorized(
    headers: &HeaderMap,
    default_key: &str,
    managed_keys: Option<&ConfigStore>,
) -> bool {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let matches = |expected: &str| {
        !expected.is_empty()
            && [bearer, api_key]
                .into_iter()
                .flatten()
                .any(|key| constant_time_eq(key.as_bytes(), expected.as_bytes()))
    };
    if matches(default_key) {
        return true;
    }
    match managed_keys {
        Some(config) => config.has_access_key(matches).await,
        None => false,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod local_access_tests {
    use super::*;
    use crate::relay::config::ApiKey;

    #[tokio::test]
    async fn local_access_keys_take_effect_on_save_and_revoke_individually() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("a3-access-{}", uuid::Uuid::new_v4()));
        let config = ConfigStore::load(&dir);
        let default = "sk-test-default";
        let mut bearer = HeaderMap::new();
        bearer.insert(
            header::AUTHORIZATION,
            "Bearer sk-test-first".parse().unwrap(),
        );
        let mut api_key = HeaderMap::new();
        api_key.insert("x-api-key", "sk-test-second".parse().unwrap());
        let mut default_headers = HeaderMap::new();
        default_headers.insert("x-api-key", default.parse().unwrap());

        assert!(!authorized(&bearer, default, Some(&config)).await);
        assert!(!authorized(&HeaderMap::new(), default, Some(&config)).await);
        config
            .update(|cfg| {
                for (id, key) in [("first", "sk-test-first"), ("second", "sk-test-second")] {
                    cfg.keys.push(ApiKey {
                        legacy_scope: None,
                        id: id.into(),
                        name: id.into(),
                        key: key.into(),
                        created_at: "2026-12-10T12:00:00Z".into(),
                    });
                }
            })
            .await
            .unwrap();
        assert!(authorized(&bearer, default, Some(&config)).await);
        assert!(authorized(&api_key, default, Some(&config)).await);
        assert!(authorized(&default_headers, default, None).await);
        assert!(!authorized(&bearer, default, None).await);

        let blocked_tmp_path = dir.join("config.json.tmp");
        std::fs::create_dir(&blocked_tmp_path).unwrap();
        let delete_first = |cfg: &mut crate::relay::config::AppConfig| {
            cfg.keys.retain(|item| item.id != "first");
        };
        assert!(config.update(delete_first).await.is_err());
        assert!(authorized(&bearer, default, Some(&config)).await);
        std::fs::remove_dir(&blocked_tmp_path).unwrap();

        config.update(delete_first).await.unwrap();
        assert!(!authorized(&bearer, default, Some(&config)).await);
        assert!(authorized(&api_key, default, Some(&config)).await);
        assert!(authorized(&default_headers, default, Some(&config)).await);

        let reloaded = ConfigStore::load(&dir);
        assert!(!authorized(&bearer, default, Some(&reloaded)).await);
        assert!(authorized(&api_key, default, Some(&reloaded)).await);
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
