//! Transport for the official Doubao Work CLI. Prompts only travel over stdin.
use axum::http::StatusCode;
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

use super::{executable, ApiError};

pub(super) fn command() -> Result<Command, ApiError> {
    let mut task = Command::new(executable()?);
    #[cfg(windows)]
    task.creation_flags(0x08000000);
    task.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(task)
}

fn failure(code: &str) -> ApiError {
    match code {
        "login_required" | "unauthorized" => ApiError::new(
            StatusCode::UNAUTHORIZED,
            "豆包工作尚未登录或登录已失效，请重新登录。",
        ),
        "permission_denied" | "interaction_required" => ApiError::new(
            StatusCode::FORBIDDEN,
            "豆包工作要求额外权限或人工操作，已拒绝执行。",
        ),
        "invalid_model" | "model_not_found" => {
            ApiError::new(StatusCode::NOT_FOUND, "豆包模型不可用，请刷新列表。")
        }
        "invalid_arguments" => {
            ApiError::bad_request("豆包工作不接受当前参数，请核对模型、推理强度和执行权限。")
        }
        "timed_out" => ApiError::new(StatusCode::GATEWAY_TIMEOUT, "豆包工作响应超时。"),
        _ => ApiError::upstream("豆包工作请求失败，请检查官方 CLI、账号及网络。"),
    }
}

pub(super) fn check_result(value: &Value) -> Result<(), ApiError> {
    if value["type"] != "result" || value["subtype"] != "success" || value["is_error"] != false {
        return Err(failure(value["error"]["code"].as_str().unwrap_or_default()));
    }
    Ok(())
}

pub(super) async fn list() -> Result<Value, ApiError> {
    let mut cmd = command()?;
    cmd.current_dir(std::env::temp_dir())
        .stderr(Stdio::piped())
        .args(["model", "list", "--json"]);
    let output = tokio::time::timeout(Duration::from_secs(100), cmd.output())
        .await
        .map_err(|_| failure("timed_out"))?
        .map_err(|_| ApiError::upstream("无法启动豆包工作 CLI，请检查安装和运行权限。"))?;
    let json = serde_json::from_slice::<Value>(&output.stdout);
    if !output.status.success() {
        if output.status.code() == Some(4) {
            return Err(failure("login_required"));
        }
        if let Ok(ref value) = json {
            check_result(value)?;
        }
        // Only classify the diagnostic. Never forward the CLI's raw stderr.
        if String::from_utf8_lossy(&output.stderr)
            .to_ascii_lowercase()
            .contains("[runtimelock]")
        {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "豆包工作 CLI 无法获取运行锁。请检查运行目录的权限或等待 CLI 更新完成。",
            ));
        }
        let status = tokio::time::timeout(
            Duration::from_secs(8),
            command()?.args(["auth", "status"]).output(),
        )
        .await;
        if matches!(status, Ok(Ok(ref out)) if out.status.code() == Some(4)) {
            return Err(failure("login_required"));
        }
        return Err(failure("catalog"));
    }
    json.map_err(|_| ApiError::upstream("豆包工作模型清单不是有效 JSON。"))
}

pub enum Event {
    Ready,
    Text(String),
    Usage {
        input: Option<u64>,
        output: Option<u64>,
    },
}

#[derive(Default)]
pub(super) struct Stream {
    text: String,
    ended: bool,
}

impl Stream {
    pub(super) fn line(
        &mut self,
        line: &str,
        emit: &mut impl FnMut(Event) -> Result<(), ApiError>,
    ) -> Result<(), ApiError> {
        if line.trim().is_empty() {
            return Ok(());
        }
        if self.ended {
            return Err(ApiError::upstream("豆包工作结束后又收到了额外事件。"));
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|_| ApiError::upstream("豆包工作返回了无效的事件。"))?;
        // Work owns its native tools. Do not replay their events as client calls.
        if value["type"] == "permission_request"
            || value["permission_denials"]
                .as_array()
                .is_some_and(|d| !d.is_empty())
        {
            return Err(failure("permission_denied"));
        }
        match value["type"].as_str() {
            Some("system") if value["subtype"] == "init" => emit(Event::Ready)?,
            Some("stream_event") if value["event"]["delta"]["type"] == "text_delta" => {
                if let Some(piece) = value["event"]["delta"]["text"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                {
                    self.text.push_str(piece);
                    emit(Event::Text(piece.into()))?;
                }
            }
            Some("assistant") => {
                // A completed message is a snapshot. Only the authoritative
                // final result below can add a suffix to the streamed text.
            }
            Some("result") => {
                check_result(&value)?;
                let result = &value["result"];
                let text = result["content"]
                    .as_str()
                    .filter(|s| result["type"] == "text" && !s.trim().is_empty())
                    .ok_or_else(|| ApiError::upstream("豆包工作没有返回正文。"))?;
                let tail = text
                    .strip_prefix(&self.text)
                    .ok_or_else(|| ApiError::upstream("豆包最终结果与已发送文本不一致。"))?;
                if !tail.is_empty() {
                    emit(Event::Text(tail.into()))?;
                }
                let usage = &value["usage"];
                emit(Event::Usage {
                    input: usage["input_tokens"]
                        .as_u64()
                        .or_else(|| usage["prompt_tokens"].as_u64()),
                    output: usage["output_tokens"]
                        .as_u64()
                        .or_else(|| usage["completion_tokens"].as_u64()),
                })?;
                self.ended = true;
            }
            Some("error") => {
                return Err(failure(value["error"]["code"].as_str().unwrap_or_default()))
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<(), ApiError> {
        if !self.ended {
            return Err(ApiError::upstream("豆包工作连接提前结束，未收到最终结果。"));
        }
        Ok(())
    }
}

pub(super) async fn invoke(
    model: &str,
    effort: Option<&'static str>,
    prompt: &str,
    emit: &mut impl FnMut(Event) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    // Start a fresh Work session and leave permissions to the official CLI.
    let dir = tempfile::Builder::new()
        .prefix("a3-doubao-")
        .tempdir()
        .map_err(|_| ApiError::internal("无法创建豆包临时目录。"))?;
    let mut cmd = command()?;
    cmd.current_dir(dir.path()).arg("-C").arg(dir.path()).args([
        "-p",
        "-",
        "--model",
        model,
        "--output-format",
        "stream-json",
    ]);
    if let Some(level) = effort {
        cmd.args(["--effort", level]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| failure("start"))?;
    let mut stdin = child.stdin.take().ok_or_else(|| failure("stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| failure("stdout"))?;
    let mut lines = BufReader::new(stdout).lines();
    let mut state = Stream::default();
    let send = async move {
        let status = stdin.write_all(prompt.as_bytes()).await;
        drop(stdin);
        status.map_err(|_| failure("stdin"))
    };
    let receive = async {
        while let Some(line) = lines.next_line().await.map_err(|_| failure("stdout"))? {
            state.line(&line, emit)?;
        }
        Ok::<_, ApiError>(())
    };
    tokio::try_join!(send, receive)?;
    let status = child.wait().await.map_err(|_| failure("wait"))?;
    if !status.success() {
        return Err(failure(if status.code() == Some(4) {
            "login_required"
        } else {
            "exit"
        }));
    }
    state.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deltas_snapshots_and_final_result_do_not_duplicate() {
        let mut s = Stream::default();
        let mut text = String::new();
        let mut usage = None;
        let mut receive = |event| {
            match event {
                Event::Text(t) => text.push_str(&t),
                Event::Usage { input, output } => usage = Some((input, output)),
                _ => {}
            }
            Ok(())
        };
        s.line(
            r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"你好"}}}"#,
            &mut receive,
        )
        .unwrap();
        s.line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"你好"}]}}"#,
            &mut receive,
        )
        .unwrap();
        assert!(s.finish().is_err());
        s.line(r#"{"type":"result","subtype":"success","is_error":false,"result":{"type":"text","content":"你好！"},"usage":{"input_tokens":0,"output_tokens":9}}"#,&mut receive).unwrap();
        s.finish().unwrap();
        assert_eq!(text, "你好！");
        assert_eq!(usage, Some((Some(0), Some(9))));
    }
    #[test]
    fn native_work_read_finishes_once_without_replaying_the_tool() {
        let mut stream = Stream::default();
        let mut text = String::new();
        for line in [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"private"}]}}"#,
            r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"OK"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"OK"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":{"type":"text","content":"OK"},"tool_calls":[{}]}"#,
        ] {
            stream
                .line(line, &mut |event| {
                    if let Event::Text(part) = event {
                        text.push_str(&part);
                    }
                    Ok(())
                })
                .unwrap();
        }
        stream.finish().unwrap();
        assert_eq!(text, "OK");
    }

    #[test]
    fn permission_requests_and_unsuccessful_exits_remain_errors() {
        for line in [
            r#"{"type":"permission_request"}"#,
            r#"{"type":"result","permission_denials":[{}]}"#,
        ] {
            assert_eq!(
                Stream::default()
                    .line(line, &mut |_| Ok(()))
                    .unwrap_err()
                    .status,
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            Stream::default()
                .line(
                    r#"{"type":"result","is_error":true,"error":{"code":"login_required"}}"#,
                    &mut |_| Ok(())
                )
                .unwrap_err()
                .status,
            StatusCode::UNAUTHORIZED
        );
    }
}
