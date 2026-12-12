use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::access::authorized;
use super::{ApiError, SharedConfig};

#[derive(Clone)]
struct LocalState {
    default_key: Arc<str>,
    config: SharedConfig,
}

async fn require_access(State(state): State<LocalState>, request: Request, next: Next) -> Response {
    if !authorized(request.headers(), &state.default_key, Some(&state.config)).await {
        return ApiError::unauthorized().into_response();
    }
    next.run(request).await
}

async fn unavailable() -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "本地版暂无上游模型服务。")
}

pub async fn serve(
    listener: TcpListener,
    default_key: String,
    config: SharedConfig,
    shutdown: oneshot::Receiver<()>,
) -> Result<(), ApiError> {
    let state = LocalState {
        default_key: default_key.into(),
        config,
    };
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"object": "list", "data": []})) }),
        )
        .route("/v1/chat/completions", post(unavailable))
        .route("/v1/messages", post(unavailable))
        .route_layer(middleware::from_fn_with_state(state, require_access));
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = shutdown.await;
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::config::{ApiKey, ConfigStore};

    #[tokio::test]
    async fn local_http_applies_changes_to_a_running_server() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("a3-http-{}", uuid::Uuid::new_v4()));
        let config = Arc::new(ConfigStore::load(&dir));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, shutdown) = oneshot::channel();
        let server = tokio::spawn(serve(
            listener,
            "sk-fixture-default".into(),
            config.clone(),
            shutdown,
        ));
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let models = || {
            client
                .get(format!("{base}/v1/models"))
                .bearer_auth("sk-fixture-managed")
        };

        assert_eq!(
            models().send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        config
            .update(|cfg| {
                cfg.keys.push(ApiKey {
                    legacy_scope: None,
                    id: "fixture".into(),
                    name: "Fixture".into(),
                    key: "sk-fixture-managed".into(),
                    created_at: "2026-12-10T00:00:00Z".into(),
                })
            })
            .await
            .unwrap();
        let response = models().send().await.unwrap().error_for_status().unwrap();
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["data"],
            json!([])
        );

        for endpoint in ["chat/completions", "messages"] {
            let response = client
                .post(format!("{base}/v1/{endpoint}"))
                .header("x-api-key", "sk-fixture-managed")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        config.update(|cfg| cfg.keys.clear()).await.unwrap();
        assert_eq!(
            models().send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
        std::fs::remove_file(dir.join("config.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
