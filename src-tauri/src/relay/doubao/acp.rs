//! Keep the official ACP transport warm, never reuse a conversation.
use super::{cli, ApiError, Event};
use axum::http::StatusCode;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
};

pub(super) struct Worker {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    seq: u64,
    _home: tempfile::TempDir,
}

fn disconnected() -> ApiError {
    ApiError::upstream("豆包 ACP 连接中断，请重新发起请求。")
}

impl Worker {
    pub(super) async fn start() -> Result<Self, ApiError> {
        let home = tempfile::Builder::new()
            .prefix("a3-acp-")
            .tempdir()
            .map_err(|_| ApiError::internal("无法创建豆包临时目录。"))?;
        let mut child = cli::command()?
            .current_dir(home.path())
            .args(["acp", "serve", "-C"])
            .arg(home.path())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|_| disconnected())?;
        let mut worker = Self {
            input: child.stdin.take().ok_or_else(disconnected)?,
            output: BufReader::new(child.stdout.take().ok_or_else(disconnected)?).lines(),
            child,
            seq: 0,
            _home: home,
        };
        let init = worker
            .call(
                "initialize",
                json!({
                    "protocolVersion":1, "clientCapabilities":{},
                    "clientInfo":{"name":"a3-switch","version":env!("CARGO_PKG_VERSION")}
                }),
                |_| Ok(()),
            )
            .await?;
        if init["protocolVersion"] != 1 {
            return Err(ApiError::upstream("豆包 ACP 版本不兼容。"));
        }
        Ok(worker)
    }

    async fn call(
        &mut self,
        method: &str,
        params: Value,
        mut update: impl FnMut(&Value) -> Result<(), ApiError>,
    ) -> Result<Value, ApiError> {
        self.seq += 1;
        let req = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        self.input
            .write_all(format!("{req}\n").as_bytes())
            .await
            .map_err(|_| disconnected())?;
        while let Some(line) = self.output.next_line().await.map_err(|_| disconnected())? {
            let mut v: Value = serde_json::from_str(&line).map_err(|_| disconnected())?;
            if let Some(kind) = v["method"].as_str() {
                // No local filesystem/terminal capabilities or permission grants.
                if !v["id"].is_null() {
                    return Err(ApiError::new(
                        StatusCode::FORBIDDEN,
                        "豆包请求额外权限或客户端操作，已停止。",
                    ));
                }
                if kind == "session/update" {
                    update(&v["params"])?;
                }
                continue;
            }
            if v["id"] != self.seq || !v["result"].is_object() || !v["error"].is_null() {
                return Err(ApiError::upstream("豆包 ACP 调用未成功。"));
            }
            return Ok(v["result"].take());
        }
        Err(disconnected())
    }

    async fn open(
        &mut self,
        dir: &std::path::Path,
        model: &str,
        effort: Option<&str>,
    ) -> Result<String, ApiError> {
        if self.child.try_wait().map_err(|_| disconnected())?.is_some() {
            return Err(disconnected());
        }
        let info = self
            .call(
                "session/new",
                json!({"cwd":dir,"mcpServers":[]}),
                |_| Ok(()),
            )
            .await?;
        let id = info["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(disconnected)?;
        if info["models"]["currentModelId"] != model {
            self.call(
                "session/set_model",
                json!({"sessionId":id,"modelId":model}),
                |_| Ok(()),
            )
            .await?;
        }
        if let Some(level) = effort {
            let options = self
                .call(
                    "session/set_config_option",
                    json!({
                        "sessionId":id,"configId":"effort","value":level
                    }),
                    |_| Ok(()),
                )
                .await?;
            if !options["configOptions"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|o| o["id"] == "effort" && o["currentValue"] == level)
            }) {
                return Err(ApiError::upstream("豆包 ACP 未确认推理强度。"));
            }
        }
        Ok(id.into())
    }
}

fn chunk<'a>(id: &str, params: &'a Value) -> Option<&'a str> {
    let u = &params["update"];
    if params["sessionId"] != id
        || u["sessionUpdate"] != "agent_message_chunk"
        || u["content"]["type"] != "text"
    {
        return None;
    }
    u["content"]["text"].as_str().filter(|s| !s.is_empty())
}

pub(super) async fn run(
    slot: &mut Option<Worker>,
    model: &str,
    effort: Option<&'static str>,
    prompt: &str,
    emit: &mut impl FnMut(Event) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    use std::time::Duration;
    let dir = tempfile::Builder::new()
        .prefix("a3-doubao-")
        .tempdir()
        .map_err(|_| ApiError::internal("无法创建豆包临时目录。"))?;
    // Only return a healthy, idle worker to the slot. Cancellation drops the child.
    let prepare = async {
        let mut worker = match slot.take() {
            Some(w) => w,
            None => Worker::start().await?,
        };
        let id = worker.open(dir.path(), model, effort).await?;
        Ok::<_, ApiError>((worker, id))
    };
    let Ok(Ok((mut worker, id))) = tokio::time::timeout(Duration::from_secs(12), prepare).await
    else {
        tracing::warn!("豆包 ACP 未就绪，使用单次 CLI");
        return cli::invoke(model, effort, prompt, emit).await;
    };
    emit(Event::Ready)?;
    // Never retry after sending user input, even on a broken pipe.
    let mut has_text = false;
    let result = worker
        .call(
            "session/prompt",
            json!({"sessionId":id,
        "prompt":[{"type":"text","text":prompt}]}),
            |p| {
                if let Some(text) = chunk(&id, p) {
                    has_text |= !text.trim().is_empty();
                    emit(Event::Text(text.into()))?;
                }
                Ok(())
            },
        )
        .await?;
    if result["stopReason"] != "end_turn" || !has_text {
        return Err(ApiError::upstream("豆包未正常完成回复或没有返回正文。"));
    }
    if let Some(usage) = result.get("usage") {
        emit(Event::Usage {
            input: usage["inputTokens"].as_u64(),
            output: usage["outputTokens"].as_u64(),
        })?;
    }
    *slot = Some(worker);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_this_sessions_visible_text_is_forwarded() {
        let mut p = json!({"sessionId":"current","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"OK"}}});
        assert_eq!(chunk("current", &p), Some("OK"));
        assert_eq!(chunk("previous", &p), None);
        for kind in [
            "agent_thought_chunk",
            "tool_call",
            "user_message_chunk",
            "config_option_update",
        ] {
            p["update"]["sessionUpdate"] = json!(kind);
            assert_eq!(chunk("current", &p), None);
        }
    }

    #[tokio::test]
    #[ignore = "Uses the signed-in Doubao account for two short prompts"]
    async fn live_warm_sessions() {
        use std::time::{Duration, Instant};
        let mut slot = Some(Worker::start().await.unwrap());
        let pid = slot.as_ref().unwrap().child.id();
        tokio::time::sleep(Duration::from_secs(12)).await;
        for (prompt, expected) in [
            ("只回复数字 731，不要使用工具。", "731"),
            ("只回复数字 286，不要使用工具。", "286"),
        ] {
            let start = Instant::now();
            let mut output = String::new();
            run(&mut slot, "9", None, prompt, &mut |e| {
                if let Event::Text(t) = e {
                    if output.is_empty() {
                        println!("first {:?}", start.elapsed());
                    }
                    output.push_str(&t);
                }
                Ok(())
            })
            .await
            .unwrap();
            println!("end {:?}", start.elapsed());
            assert_eq!(output.trim(), expected);
            assert_eq!(slot.as_ref().unwrap().child.id(), pid);
        }
    }
}
