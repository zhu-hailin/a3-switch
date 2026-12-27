//! Manual desktop probe. Use the running handler in-process, so the local
//! relay key never leaves the app and the probe follows normal model routing.

use super::{anthropic_handler, gateway::SseReader, RelayState, RequestStarted};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    first_text_ms: u128,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

pub async fn probe_model(state: RelayState, model: &str) -> Result<ProbeResult, String> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-api-key",
        state.key.parse().map_err(|_| "本机转接密钥格式无效。")?,
    );
    let body = json!({
        "model": model, "stream": true, "max_tokens": 64,
        "messages": [{"role": "user", "content": "Reply with only OK."}]
    });
    let started = Instant::now();
    let seconds = 45;
    tokio::time::timeout(Duration::from_secs(seconds), async {
        let response = anthropic_handler(
            State(state),
            Extension(RequestStarted(started)),
            Uri::from_static("/v1/messages"),
            headers,
            body.to_string().into(),
        )
        .await;
        read_probe(response, started).await
    })
    .await
    .map_err(|_| format!("测速超过 {seconds} 秒，已停止。"))?
}

async fn read_probe(response: Response, started: Instant) -> Result<ProbeResult, String> {
    let status = response.status();
    if !status.is_success() {
        let reason = match status {
            StatusCode::NOT_FOUND => "找不到模型，请刷新列表。",
            StatusCode::SERVICE_UNAVAILABLE => "供应商未启用或暂不可用。",
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "请检查登录状态和访问权限。",
            StatusCode::TOO_MANY_REQUESTS => "请求受限，请稍后再试。",
            _ => "请求失败，请检查供应商连接和模型权限。",
        };
        return Err(format!("{reason}（HTTP {}）", status.as_u16()));
    }
    let mut reader = SseReader::new();
    let mut stream = response.into_body().into_data_stream();
    let mut first_text = None;
    let mut usage = None;
    while let Some(frame) = stream.next().await {
        for mut event in reader.push(&frame.map_err(|_| "读取响应失败。")?) {
            let delta = &event.data["delta"];
            match event.event.as_str() {
                "content_block_delta"
                    if delta["text"].as_str().is_some_and(|s| !s.trim().is_empty()) =>
                {
                    first_text.get_or_insert_with(|| started.elapsed().as_millis());
                }
                "message_delta" => {
                    if delta["stop_reason"] != "end_turn" {
                        return Err("模型未正常结束本次短回复。".into());
                    }
                    usage = Some(event.data["usage"].take());
                }
                "message_stop" => {
                    let usage = usage.ok_or("响应缺少结束原因。")?;
                    return Ok(ProbeResult {
                        first_text_ms: first_text.ok_or("未收到正文，请换一个模型测试。")?,
                        input_tokens: usage["input_tokens"].as_u64().map(|input| {
                            input
                                + usage["cache_read_input_tokens"].as_u64().unwrap_or(0)
                                + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0)
                        }),
                        output_tokens: usage["output_tokens"].as_u64(),
                    });
                }
                "error" => return Err("上游流式响应出错。".into()),
                _ => {}
            }
        }
    }
    Err("响应在结束前断开。".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[tokio::test]
    async fn probe_counts_cached_input_once() {
        let body = concat!(
            "event: content_block_delta\ndata: {\"delta\":{\"text\":\"ok\"}}\n\n",
            "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},",
            "\"usage\":{\"input_tokens\":5,\"cache_read_input_tokens\":70,\"cache_creation_input_tokens\":25}}\n\n",
            "event: message_stop\ndata: {}\n\n"
        );
        let result = read_probe(Response::new(Body::from(body)), Instant::now())
            .await
            .unwrap();
        assert_eq!(result.input_tokens, Some(100));
    }

    #[tokio::test]
    async fn probe_needs_text_and_a_clean_end_not_heartbeats_or_reasoning() {
        let text = "event: content_block_delta\ndata: {\"delta\":{\"text\":\"ok\"}}\n\n";
        let thinking = "event: content_block_delta\ndata: {\"delta\":{\"thinking\":\"ok\"}}\n\n";
        let end = "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"}}\n\nevent: message_stop\ndata: {}\n\n";
        for body in [
            format!(": ping\n\n{end}"),
            format!("{thinking}{end}"),
            text.to_string(),
            format!("{text}event: error\ndata: {{}}\n\n{end}"),
            format!("{text}{}", end.replace("end_turn", "max_tokens")),
        ] {
            assert!(read_probe(Response::new(Body::from(body)), Instant::now())
                .await
                .is_err());
        }
    }
}
