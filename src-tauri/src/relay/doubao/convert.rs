//! 豆包 block patch 流 ↔ OpenAI/Anthropic 事件，以及工具名/参数映射。
//!
//! 这里只做「报文 → 中性事件」的转换；SSE 写出复用了 `server.rs` 的
//! `ChatCompletions` / `AnthropicStreamer` 状态机，避免再维护一套 block 序号。
//!
//! 关键事实（见 `docs/doubao-relay-research.md` 第 4 节）：
//! * 正文既可能来自 `STREAM_CHUNK.patch_value.content_block[].content.text_block.text`，
//!   也可能来自 `CHUNK_DELTA.text`，两条路都要接；
//! * `block_type 10040` 是思考块，`10000` 的隐藏 summary 块也是思考；
//! * `patch_type 2` 是整块替换，不是追加；
//! * `end_type 3` 才是流结束。

use std::collections::{HashMap, HashSet};

use axum::http::StatusCode;
use serde_json::Value;

use super::client::ClientTools;
use crate::relay::convert as shared;
use crate::relay::ApiError;

#[derive(Clone, Debug, Default)]
pub struct Cursor {
    pub conversation_id: String,
    pub section_id: String,
    pub last_message_index: i64,
}

/// 中性流事件：上游是豆包，下游可以是 OpenAI 或 Anthropic。
#[derive(Debug)]
pub enum DoubaoEvent {
    Text(String),
    Thinking(String),
    /// `block_type 10019` 的工具执行展示。真正的工具调用在 toolhub，不在聊天 SSE。
    ToolDisplay(ToolDisplay),
    Ack(Cursor),
    End {
        end_type: i64,
    },
    Error(ApiError),
}

#[derive(Clone, Debug, Default)]
pub struct ToolDisplay {
    pub summary: String,
    pub file_type: String,
    pub operation: String,
    pub result: String,
    pub exit_code: Option<i64>,
}

/// 一轮回复的聚合结果，用来更新会话游标和日志。
#[derive(Clone, Debug, Default)]
pub struct DoubaoReply {
    pub text: String,
    pub thinking: String,
    pub cursor: Option<Cursor>,
    pub end_type: i64,
    pub tool_displays: Vec<ToolDisplay>,
}

impl DoubaoReply {
    pub fn has_content(&self) -> bool {
        !self.text.is_empty() || !self.thinking.is_empty()
    }
}

// --- 对话提示词 ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnRole {
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug)]
pub struct PromptTurn {
    pub role: TurnRole,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Prompt {
    pub system: String,
    pub turns: Vec<PromptTurn>,
    pub tools: ClientTools,
}

impl Prompt {
    pub fn first_user(&self) -> Option<&PromptTurn> {
        self.turns.iter().find(|turn| turn.role == TurnRole::User)
    }

    pub fn latest(&self) -> Option<&PromptTurn> {
        self.turns.last()
    }

    pub fn has_user(&self) -> bool {
        self.first_user().is_some()
    }

    /// 新会话用：系统提示 + 完整历史 + 当前请求都塞进一条 user 消息。
    pub fn render_full(&self) -> String {
        let latest = self.turns.len().saturating_sub(1);
        let mut out = String::new();
        if !self.system.trim().is_empty() {
            out.push_str("【系统说明】\n");
            out.push_str(self.system.trim());
            out.push_str("\n\n");
        }
        if latest > 0 {
            out.push_str("【对话记录】\n");
            for turn in &self.turns[..latest] {
                out.push_str(label(turn.role));
                out.push_str("：");
                out.push_str(turn.text.trim());
                out.push('\n');
            }
            out.push('\n');
        }
        if let Some(turn) = self.turns.last() {
            out.push_str("【当前请求】\n");
            out.push_str(turn.text.trim());
        }
        out.push_str(&self.tools.instructions());
        out
    }

    /// Parallel results at the end of the history belong to one tool turn.
    pub fn render_latest(&self) -> String {
        let mut start = self.turns.len().saturating_sub(1);
        while start > 0 && self.turns[start].role == TurnRole::Tool && self.turns[start - 1].role == TurnRole::Tool {
            start -= 1;
        }
        self.turns[start..]
            .iter()
            .map(|turn| turn.text.trim())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn label(role: TurnRole) -> &'static str {
    match role {
        TurnRole::User => "用户",
        TurnRole::Assistant => "助手",
        TurnRole::Tool => "工具结果",
    }
}

/// OpenAI Chat Completions → 豆包提示词。
pub fn openai_prompt(body: &Value) -> Result<Prompt, ApiError> {
    let Some(Value::Array(messages)) = body.get("messages") else {
        return Err(ApiError::bad_request("需要 messages 字段。"));
    };
    let mut prompt = Prompt {
        tools: ClientTools::from_request(body, false)?,
        ..Default::default()
    };
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let text = shared::text_of(message.get("content"));
        match role {
            "system" | "developer" => {
                if !text.trim().is_empty() {
                    if !prompt.system.is_empty() {
                        prompt.system.push('\n');
                    }
                    prompt.system.push_str(text.trim());
                }
            }
            "assistant" => {
                let mut composed = text;
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool");
                        let arguments = call
                            .pointer("/function/arguments")
                            .map(|value| match value {
                                Value::String(text) => text.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default();
                        let id = call["id"].as_str().unwrap_or("");
                        composed.push_str(&format!("\n[调用工具 {name} id={id}：{arguments}]"));
                    }
                }
                push_turn(&mut prompt, TurnRole::Assistant, composed);
            }
            "tool" | "function" => {
                let name = message
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let id = message["tool_call_id"].as_str().unwrap_or("");
                push_turn(
                    &mut prompt,
                    TurnRole::Tool,
                    format!("[工具结果 {name} id={id}] {text}"),
                );
            }
            _ => push_turn(&mut prompt, TurnRole::User, text),
        }
    }
    finish_prompt(prompt)
}

/// Anthropic Messages → 豆包提示词。复用 `convert::anthropic_text` 的文本规则，
/// 这里只补充 tool_use / tool_result 的文本化。
pub fn anthropic_prompt(body: &Value) -> Result<Prompt, ApiError> {
    let mut prompt = Prompt {
        system: shared::anthropic_text(body.get("system"))
            .trim()
            .to_string(),
        turns: Vec::new(),
        tools: ClientTools::from_request(body, true)?,
    };
    let Some(Value::Array(messages)) = body.get("messages") else {
        return Err(ApiError::bad_request("需要 messages 字段。"));
    };
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content");
        if role == "system" {
            let text = shared::anthropic_text(content);
            if !text.trim().is_empty() {
                if !prompt.system.is_empty() {
                    prompt.system.push('\n');
                }
                prompt.system.push_str(text.trim());
            }
            continue;
        }
        let mut composed = String::new();
        if let Some(blocks) = content.and_then(Value::as_array) {
            for block in blocks {
                let part = match block["type"].as_str() {
                    Some("text") => block["text"].as_str().unwrap_or_default().to_owned(),
                    Some("tool_use") if role == "assistant" => {
                        let name = block["name"].as_str().unwrap_or_default();
                        let id = block["id"].as_str().unwrap_or_default();
                        format!("[调用工具 {name} id={id}：{}]", block["input"])
                    }
                    Some("tool_result") if role == "user" => {
                        let id = block["tool_use_id"].as_str().unwrap_or_default();
                        let text = shared::anthropic_text(block.get("content"));
                        let label = if block["is_error"] == true {
                            "工具错误"
                        } else {
                            "工具结果"
                        };
                        format!("[{label} id={id}] {text}")
                    }
                    Some("thinking" | "redacted_thinking") => continue,
                    _ => return Err(ApiError::bad_request("豆包工作暂不支持该消息内容类型。")),
                };
                if !composed.is_empty() {
                    composed.push('\n');
                }
                composed.push_str(&part);
            }
        } else {
            composed = shared::anthropic_text(content);
        }
        let turn = if role == "assistant" {
            TurnRole::Assistant
        } else {
            TurnRole::User
        };
        push_turn(&mut prompt, turn, composed);
    }
    finish_prompt(prompt)
}

fn push_turn(prompt: &mut Prompt, role: TurnRole, text: String) {
    if text.trim().is_empty() {
        return;
    }
    prompt.turns.push(PromptTurn { role, text });
}

fn finish_prompt(prompt: Prompt) -> Result<Prompt, ApiError> {
    if !prompt.has_user() {
        return Err(ApiError::bad_request(
            "需要至少一条 user 消息（豆包工作模式不接受纯工具结果开场）。",
        ));
    }
    if matches!(
        prompt.latest().map(|turn| turn.role),
        Some(TurnRole::Assistant)
    ) {
        return Err(ApiError::bad_request(
            "最后一条消息须为 user 或 tool_result。",
        ));
    }
    Ok(prompt)
}

// --- 工具名 / 参数映射 ---------------------------------------------------------

/// 豆包本地工具 → Claude Code / OpenAI 客户端工具名。
pub fn tool_name_out(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "powershell" | "pwsh" | "shell" | "cmd" => "Bash".into(),
        "taskoutput" => "BashOutput".into(),
        _ => name.trim().to_string(),
    }
}

/// 客户端工具名 → 豆包本地工具名。
pub fn tool_name_in(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "bash" | "shell" => "PowerShell".into(),
        "bashoutput" => "TaskOutput".into(),
        _ => name.trim().to_string(),
    }
}

/// 豆包工具调用 → 客户端：名称映射后参数原样保留。
pub fn tool_call_out(name: &str, input: &Value) -> (String, Value) {
    (tool_name_out(name), map_tool_input(name, input))
}

/// 客户端工具调用 → 豆包：`Bash` 统一成 `PowerShell`，命令参数保持不变。
pub fn tool_call_in(name: &str, input: &Value) -> (String, Value) {
    (tool_name_in(name), map_tool_input(name, input))
}

/// 参数规范化：两边同构的工具保持字段名，只补上常见别名。
pub fn map_tool_input(name: &str, input: &Value) -> Value {
    let mut value = match input {
        Value::String(text) => serde_json::from_str::<Value>(text)
            .unwrap_or_else(|_| serde_json::json!({"command": text})),
        other => other.clone(),
    };
    let Some(map) = value.as_object_mut() else {
        return value;
    };
    let normalized = name.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "bash" | "powershell" | "pwsh" | "shell"
    ) {
        for alias in ["cmd", "script"] {
            if !map.contains_key("command") {
                if let Some(command) = map.remove(alias) {
                    map.insert("command".into(), command);
                }
            }
        }
    }
    if matches!(
        normalized.as_str(),
        "read" | "write" | "edit" | "notebookedit"
    ) {
        if !map.contains_key("file_path") {
            if let Some(path) = map.remove("path").or_else(|| map.remove("file")) {
                map.insert("file_path".into(), path);
            }
        }
    }
    if normalized == "edit" && !map.contains_key("replace_all") {
        map.insert("replace_all".into(), Value::Bool(false));
    }
    value
}

// --- SSE 解析 -----------------------------------------------------------------

/// 按 `block_id` 记住已经发出的文本，用来实现 `patch_type 2` 的整块替换。
#[derive(Default)]
pub struct StreamState {
    blocks: HashMap<String, String>,
    thinking_seen: HashSet<String>,
}

/// 把一帧 SSE 变成中性事件。
pub fn parse_event(event: &str, data: &Value, state: &mut StreamState) -> Vec<DoubaoEvent> {
    if let Some(error) = payload_error(data) {
        return vec![DoubaoEvent::Error(error)];
    }
    match event {
        "SSE_ACK" => {
            let meta = data.get("ack_client_meta").unwrap_or(&Value::Null);
            let conversation_id = meta
                .get("conversation_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let section_id = meta
                .get("section_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let message_index = meta
                .get("conversation_info")
                .and_then(|info| info.get("message_index"))
                .and_then(Value::as_i64)
                .or_else(|| {
                    data.get("query_list")
                        .and_then(Value::as_array)
                        .and_then(|list| list.first())
                        .and_then(|item| item.get("message_index"))
                        .and_then(Value::as_i64)
                })
                .unwrap_or(0);
            let cursor = Cursor {
                conversation_id,
                section_id,
                last_message_index: message_index,
            };
            if cursor.conversation_id.is_empty() {
                Vec::new()
            } else {
                vec![DoubaoEvent::Ack(cursor)]
            }
        }
        "STREAM_CHUNK" => {
            let mut out = Vec::new();
            for op in data
                .get("patch_op")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                // 1 = 消息内容；50/111 是 ext/tts，不参与正文。
                if op.get("patch_object").and_then(Value::as_i64) != Some(1) {
                    continue;
                }
                if let Some(blocks) = op.pointer("/patch_value/content_block") {
                    apply_blocks(blocks, state, &mut out, false);
                }
            }
            out
        }
        "STREAM_MSG_NOTIFY" => {
            let mut out = Vec::new();
            if let Some(blocks) = data.pointer("/content/content_block") {
                // 这个事件是首帧快照而不是增量：同一 block 若已经下发过，
                // 只补发新增后缀，避免把整段正文重复一遍。
                apply_blocks(blocks, state, &mut out, true);
            }
            out
        }
        "CHUNK_DELTA" => data
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(|text| vec![DoubaoEvent::Text(text.to_string())])
            .unwrap_or_default(),
        "SSE_REPLY_END" => {
            let end_type = data.get("end_type").and_then(Value::as_i64).unwrap_or(0);
            vec![DoubaoEvent::End { end_type }]
        }
        // 心跳、超时参数、用户消息回显都不产生客户端事件。
        _ => Vec::new(),
    }
}

fn payload_error(data: &Value) -> Option<ApiError> {
    let code = data.get("code").and_then(Value::as_i64)?;
    if code == 0 {
        return None;
    }
    let message = data
        .get("msg")
        .or_else(|| data.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("未知错误")
        .to_string();
    // 710012001: 登录已过期。其它 7xxxxx 也是账号类错误，统一按未授权返回，
    // 客户端看到 401 会提示用户重新登录，而不是无限重试。
    let status = if message.contains("登录") || (710_000_000..720_000_000).contains(&code) {
        StatusCode::UNAUTHORIZED
    } else {
        StatusCode::BAD_GATEWAY
    };
    Some(ApiError::new(
        status,
        format!("豆包上游错误（code {code}）：{message}"),
    ))
}

fn apply_blocks(
    blocks: &Value,
    state: &mut StreamState,
    out: &mut Vec<DoubaoEvent>,
    snapshot: bool,
) {
    let Some(blocks) = blocks.as_array() else {
        return;
    };
    for block in blocks {
        let block_id = block.get("block_id").and_then(Value::as_str).unwrap_or("");
        let block_type = block.get("block_type").and_then(Value::as_i64).unwrap_or(0);
        let patch_type = if snapshot {
            2
        } else {
            block.get("patch_type").and_then(Value::as_i64).unwrap_or(1)
        };
        let visible = block
            .pointer("/control_info/is_visible")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let parent = block.get("parent_id").and_then(Value::as_str).unwrap_or("");
        match block_type {
            10040 => {
                let thinking = block.get("content").and_then(|content| {
                    content
                        .pointer("/thinking_block/finish_title")
                        .or_else(|| content.pointer("/thinking_block/streaming_title"))
                        .or_else(|| content.pointer("/thinking_block/thinking"))
                        .or_else(|| content.pointer("/thinking_block/summary"))
                        .and_then(Value::as_str)
                });
                if let Some(text) = thinking {
                    push_thinking(state, out, text);
                }
            }
            10019 => {
                if let Some(block) = block.pointer("/content/file_operation_block") {
                    let display = block.get("display_content").unwrap_or(&Value::Null);
                    out.push(DoubaoEvent::ToolDisplay(ToolDisplay {
                        summary: block
                            .pointer("/header/summary")
                            .and_then(Value::as_str)
                            .unwrap_or("工具执行")
                            .to_string(),
                        file_type: block
                            .get("file_type")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        operation: display
                            .get("operation")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        result: display
                            .get("result")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        exit_code: display.get("exit_code").and_then(Value::as_i64),
                    }));
                }
            }
            10000 | 10008 => {
                let text = block
                    .pointer("/content/text_block/text")
                    .or_else(|| block.pointer("/content/code_block/text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let summary = block
                    .pointer("/content/text_block/summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                // 隐藏的 summary 块 / 挂在思考块下的 10000 块是思考过程。
                if !visible || !parent.is_empty() {
                    if !text.trim().is_empty() {
                        push_thinking(state, out, text);
                    } else if !summary.trim().is_empty() {
                        push_thinking(state, out, summary);
                    }
                    continue;
                }
                if let Some(delta) = append_block_text(state, block_id, text, patch_type) {
                    out.push(DoubaoEvent::Text(delta));
                }
            }
            _ => {
                // 其他卡片/文件块：有正文就按正文处理，没有就忽略。
                let text = block
                    .pointer("/content/text_block/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if visible && !text.is_empty() {
                    if let Some(delta) = append_block_text(state, block_id, text, patch_type) {
                        out.push(DoubaoEvent::Text(delta));
                    }
                }
            }
        }
    }
}

fn push_thinking(state: &mut StreamState, out: &mut Vec<DoubaoEvent>, text: &str) {
    let text = text.trim();
    if text.is_empty() || !state.thinking_seen.insert(text.to_string()) {
        return;
    }
    out.push(DoubaoEvent::Thinking(text.to_string()));
}

/// 同一 block 的增量/替换统一按「已发出前缀」计算真正的新文本。
fn append_block_text(
    state: &mut StreamState,
    block_id: &str,
    text: &str,
    patch_type: i64,
) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let previous = state.blocks.get(block_id).cloned().unwrap_or_default();
    let combined = if patch_type == 2 {
        text.to_string()
    } else {
        format!("{previous}{text}")
    };
    let delta = if combined.starts_with(&previous) {
        combined[previous.len()..].to_string()
    } else {
        // 客户端无法撤回已经发出的文本；整块替换的内容与已发内容不兼容时只保留旧内容。
        String::new()
    };
    state.blocks.insert(block_id.to_string(), combined);
    if delta.is_empty() {
        None
    } else {
        Some(delta)
    }
}

/// 一条还没结束的聊天流。
///
/// 工具桥在收到 `TOOL_CALL` 时把流挂起，等客户端下一轮回传结果后继续从
/// **同一条连接**读后续正文；因此解析器（`SseReader`）和 block 记账必须
/// 跟着流一起保存，不能每轮重建。
pub struct ChatStream {
    response: reqwest::Response,
    reader: crate::relay::gateway::SseReader,
    state: StreamState,
    finished: bool,
}

impl ChatStream {
    pub fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            reader: crate::relay::gateway::SseReader::new(),
            state: StreamState::default(),
            finished: false,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// 读一个 HTTP 数据块并解析成事件。
    ///
    /// 每块只等一次，心跳帧返回空 `Vec`：调用方靠空批次和
    /// [`Self::is_finished`] 区分「还没内容」和「流结束」，才能在两次读取之间
    /// 检查工具通道，而不是卡在正文里错过 `TOOL_CALL`。
    pub async fn next_batch(&mut self) -> Result<Vec<DoubaoEvent>, ApiError> {
        if self.finished {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        match self.response.chunk().await {
            Ok(Some(chunk)) => {
                for event in self.reader.push(&chunk) {
                    out.extend(parse_event(&event.event, &event.data, &mut self.state));
                }
            }
            Ok(None) => {
                self.finished = true;
                for event in self.reader.finish() {
                    out.extend(parse_event(&event.event, &event.data, &mut self.state));
                }
            }
            Err(e) => {
                self.finished = true;
                return Err(ApiError::upstream(format!("读取豆包流失败: {e}")));
            }
        }
        Ok(out)
    }
}

/// 消费豆包 SSE 直到 `end_type 3`，聚合成 [`DoubaoReply`] 并逐事件回调。
pub async fn collect_stream(
    response: reqwest::Response,
    reply: &mut DoubaoReply,
    mut on_event: impl FnMut(DoubaoEvent) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let mut chat = ChatStream::new(response);
    loop {
        let events = chat.next_batch().await?;
        for event in events {
            let failure = match &event {
                DoubaoEvent::Error(error) => {
                    Some(ApiError::new(error.status, error.message.clone()))
                }
                _ => None,
            };
            match &event {
                DoubaoEvent::Text(text) => reply.text.push_str(text),
                DoubaoEvent::Thinking(text) => {
                    if !reply.thinking.is_empty() {
                        reply.thinking.push('\n');
                    }
                    reply.thinking.push_str(text);
                }
                DoubaoEvent::ToolDisplay(display) => reply.tool_displays.push(display.clone()),
                DoubaoEvent::Ack(cursor) => reply.cursor = Some(cursor.clone()),
                DoubaoEvent::End { end_type } => {
                    reply.end_type = reply.end_type.max(*end_type);
                }
                DoubaoEvent::Error(_) => {}
            }
            let done = reply.end_type >= 3;
            on_event(event)?;
            if let Some(error) = failure {
                return Err(error);
            }
            if done {
                return Ok(());
            }
        }
        if reply.end_type >= 3 {
            return Ok(());
        }
        if chat.is_finished() {
            break;
        }
    }
    if reply.end_type < 3 {
        // 只有 end_type 3 才是完整结束；1/2 是消息/回答阶段结束，连接可能还会继续。
        return Err(ApiError::upstream("豆包连接提前结束，未收到 end_type 3。"));
    }
    Ok(())
}

// --- 客户端回传的工具结果 -----------------------------------------------------

/// 客户端带回的一条 `tool_result`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub text: String,
    pub is_error: bool,
}

/// OpenAI 的 `role: "tool"` 消息。
pub fn openai_tool_results(body: &Value) -> Vec<ToolResult> {
    let Some(Value::Array(messages)) = body.get("messages") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for message in &messages[messages
        .iter()
        .rposition(|m| m["role"] == "assistant")
        .map_or(0, |i| i + 1)..]
    {
        if message.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let id = message
            .get("tool_call_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if id.is_empty() {
            continue;
        }
        out.push(ToolResult {
            id: id.to_string(),
            name: message
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            text: shared::text_of(message.get("content")),
            // OpenAI 的 tool 消息没有 is_error 字段；错误由调用方自己写进正文。
            is_error: false,
        });
    }
    out
}

/// Anthropic 的 `tool_result` 内容块。
pub fn anthropic_tool_results(body: &Value) -> Vec<ToolResult> {
    let Some(Value::Array(messages)) = body.get("messages") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for message in &messages[messages
        .iter()
        .rposition(|m| m["role"] == "assistant")
        .map_or(0, |i| i + 1)..]
    {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if id.is_empty() {
                continue;
            }
            out.push(ToolResult {
                id: id.to_string(),
                name: String::new(),
                text: shared::anthropic_text(block.get("content")),
                is_error: block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        }
    }
    out
}

pub fn tool_results(body: &Value, anthropic: bool) -> Vec<ToolResult> {
    if anthropic {
        anthropic_tool_results(body)
    } else {
        openai_tool_results(body)
    }
}

/// 请求是否带工具定义。只有带工具时才值得打开工具通道。
pub fn has_tools(body: &Value) -> bool {
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|list| !list.is_empty())
}

// --- 测试 ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn blocks_event(blocks: Value) -> Value {
        json!({"message_id":"m","patch_op":[{"patch_object":1,"patch_type":1,"patch_value":{"content_block":blocks}}]})
    }

    #[test]
    fn body_text_arrives_from_block_patches_and_chunk_delta() {
        let mut state = StreamState::default();
        let first = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"b1",
                "content":{"text_block":{"text":"1+1 等于 2。"}},
                "is_finish":false,"patch_type":1
            }])),
            &mut state,
        );
        assert!(matches!(&first[0], DoubaoEvent::Text(text) if text == "1+1 等于 2。"));
        let delta = parse_event("CHUNK_DELTA", &json!({"text":"。"}), &mut state);
        assert!(matches!(&delta[0], DoubaoEvent::Text(text) if text == "。"));
        let finished = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"b1",
                "content":{"text_block":{}},"is_finish":true,"patch_type":1
            }])),
            &mut state,
        );
        assert!(finished.is_empty());
        let end = parse_event("SSE_REPLY_END", &json!({"end_type":3}), &mut state);
        assert!(matches!(&end[0], DoubaoEvent::End { end_type: 3 }));
    }

    #[test]
    fn thinking_titles_and_hidden_summaries_are_forwarded_once() {
        let mut state = StreamState::default();
        let title = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10040,"block_id":"t1",
                "content":{"thinking_block":{"finish_title":"正在思考","streaming_title":"正在思考"}},
                "patch_type":2
            }])),
            &mut state,
        );
        assert!(matches!(&title[0], DoubaoEvent::Thinking(text) if text == "正在思考"));
        let summary = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"s1","parent_id":"t1",
                "content":{"text_block":{"summary":"正在思考"}},
                "control_info":{"is_visible":false},"patch_type":1
            }])),
            &mut state,
        );
        assert!(summary.is_empty(), "相同的思考标题不应重复下发");
        let hidden_text = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"s2","parent_id":"t1",
                "content":{"text_block":{"text":"先看需求。"}},
                "control_info":{"is_visible":false},"patch_type":1
            }])),
            &mut state,
        );
        assert!(matches!(&hidden_text[0], DoubaoEvent::Thinking(text) if text == "先看需求。"));
    }

    #[test]
    fn patch_type_two_replaces_the_block_without_duplicating_the_prefix() {
        let mut state = StreamState::default();
        let first = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"b1",
                "content":{"text_block":{"text":"Hello"}},"patch_type":1
            }])),
            &mut state,
        );
        assert!(matches!(&first[0], DoubaoEvent::Text(text) if text == "Hello"));
        let replace = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"b1",
                "content":{"text_block":{"text":"Hello world"}},"patch_type":2
            }])),
            &mut state,
        );
        assert!(matches!(&replace[0], DoubaoEvent::Text(text) if text == " world"));
        let same = parse_event(
            "STREAM_CHUNK",
            &blocks_event(json!([{
                "block_type":10000,"block_id":"b1",
                "content":{"text_block":{"text":"Hello world"}},"patch_type":2
            }])),
            &mut state,
        );
        assert!(same.is_empty());
    }

    #[test]
    fn ack_carries_the_conversation_cursor() {
        let mut state = StreamState::default();
        let ack = parse_event(
            "SSE_ACK",
            &json!({
                "query_list":[{"question_id":"q","local_message_id":"m","message_index":4}],
                "ack_client_meta":{
                    "conversation_id":"conv",
                    "section_id":"sec",
                    "conversation_info":{"message_index":9}
                }
            }),
            &mut state,
        );
        match &ack[0] {
            DoubaoEvent::Ack(cursor) => {
                assert_eq!(cursor.conversation_id, "conv");
                assert_eq!(cursor.section_id, "sec");
                // 续聊要用会话总消息数，而不是本条 query 的序号。
                assert_eq!(cursor.last_message_index, 9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ack_falls_back_to_the_query_index_without_conversation_info() {
        let mut state = StreamState::default();
        let ack = parse_event(
            "SSE_ACK",
            &json!({
                "query_list":[{"question_id":"q","message_index":4}],
                "ack_client_meta":{"conversation_id":"conv","section_id":"sec"}
            }),
            &mut state,
        );
        match &ack[0] {
            DoubaoEvent::Ack(cursor) => assert_eq!(cursor.last_message_index, 4),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn login_expired_payload_maps_to_unauthorized() {
        let mut state = StreamState::default();
        let event = parse_event(
            "STREAM_MSG_NOTIFY",
            &json!({"code":710012001,"msg":"登录已过期，请重新登录"}),
            &mut state,
        );
        match &event[0] {
            DoubaoEvent::Error(error) => assert_eq!(error.status, StatusCode::UNAUTHORIZED),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tool_names_and_arguments_map_between_protocols() {
        assert_eq!(tool_name_out("PowerShell"), "Bash");
        assert_eq!(tool_name_out("powershell"), "Bash");
        assert_eq!(tool_name_out("TaskOutput"), "BashOutput");
        assert_eq!(tool_name_out("Read"), "Read");
        assert_eq!(tool_name_in("Bash"), "PowerShell");
        assert_eq!(tool_name_in("BashOutput"), "TaskOutput");
        assert_eq!(tool_name_in("Edit"), "Edit");

        let (name, input) = tool_call_out("PowerShell", &json!({"cmd":"echo hi"}));
        assert_eq!(name, "Bash");
        assert_eq!(input["command"], "echo hi");
        assert!(input.get("cmd").is_none());

        let (name, input) = tool_call_in("Bash", &json!("{\"command\":\"ls\"}"));
        assert_eq!(name, "PowerShell");
        assert_eq!(input["command"], "ls");

        let (_, input) = tool_call_out("Read", &json!({"path":"C:\\a.txt","limit":5}));
        assert_eq!(input["file_path"], "C:\\a.txt");
        assert!(input.get("path").is_none());
        assert_eq!(input["limit"], 5);
    }

    #[test]
    fn openai_prompt_flattens_system_history_and_tools() {
        let body = json!({
            "messages":[
                {"role":"system","content":"be brief"},
                {"role":"user","content":"first"},
                {"role":"assistant","content":"ok","tool_calls":[
                    {"function":{"name":"Bash","arguments":"{\"command\":\"ls\"}"}}
                ]},
                {"role":"tool","name":"Bash","content":"a.txt"},
                {"role":"user","content":[{"type":"text","text":"next"}]}
            ]
        });
        let prompt = openai_prompt(&body).unwrap();
        assert_eq!(prompt.system, "be brief");
        assert_eq!(prompt.turns.len(), 4);
        assert_eq!(prompt.first_user().unwrap().text, "first");
        assert_eq!(prompt.latest().unwrap().text, "next");
        let full = prompt.render_full();
        assert!(full.contains("【系统说明】"));
        assert!(full.contains("【对话记录】"));
        assert!(full.contains("【当前请求】"));
        assert!(full.contains("[调用工具 Bash"));
        assert_eq!(prompt.render_latest(), "next");
    }

    #[test]
    fn anthropic_prompt_keeps_tool_results_on_the_user_turn() {
        let body = json!({
            "system":[{"type":"text","text":"system"}],
            "messages":[
                {"role":"user","content":"run it"},
                {"role":"assistant","content":[
                    {"type":"text","text":"running"},
                    {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"a.txt"}]},
                    {"type":"text","text":"thanks"}
                ]}
            ]
        });
        let prompt = anthropic_prompt(&body).unwrap();
        assert_eq!(prompt.system, "system");
        assert_eq!(prompt.turns.len(), 3);
        assert_eq!(prompt.turns[1].role, TurnRole::Assistant);
        assert!(prompt.turns[1].text.contains("[调用工具 Bash"));
        assert_eq!(prompt.turns[2].role, TurnRole::User);
        assert_eq!(prompt.render_full().matches("a.txt").count(), 1);
        assert!(prompt.turns[2].text.contains("t1"));
        assert!(prompt.turns[2].text.contains("thanks"));
    }

    #[test]
    fn prompts_require_a_user_turn_and_a_user_ending() {
        let empty = json!({"messages":[]});
        assert!(openai_prompt(&empty).is_err());
        let assistant_only = json!({"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"}]});
        assert!(openai_prompt(&assistant_only).is_err());
    }

    #[test]
    fn keep_parallel_results_and_tool_definitions_without_replaying_old_results() {
        let mut body = json!({"messages":[
            {"role":"user","content":"check"},
            {"role":"assistant","tool_calls":[{"id":"old","function":{"name":"lookup","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"old","content":"previous"},
            {"role":"assistant","tool_calls":[
                {"id":"x1","function":{"name":"lookup","arguments":"{}"}},
                {"id":"x2","function":{"name":"lookup","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"x1","content":"result_one"},
            {"role":"tool","tool_call_id":"x2","content":"result_two"}
        ]});
        let plain = openai_prompt(&body).unwrap();
        let latest = plain.render_latest();
        assert!(latest.contains("x1") && latest.contains("x2"));
        assert!(latest.contains("result_one") && latest.contains("result_two"));
        assert!(!latest.contains("previous"));
        assert_eq!(openai_tool_results(&body).len(), 2);
        body["tools"] = json!([{"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}}]);
        assert_ne!(
            plain.render_full(),
            openai_prompt(&body).unwrap().render_full()
        );
    }

    #[test]
    fn tool_results_are_read_from_both_protocols() {
        let openai = json!({"messages":[
            {"role":"user","content":"run"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"call-1","type":"function","function":{"name":"Bash","arguments":"{\"command\":\"ls\"}"}}
            ]},
            {"role":"tool","tool_call_id":"call-1","name":"Bash","content":"a.txt"}
        ]});
        let results = tool_results(&openai, false);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "call-1");
        assert_eq!(results[0].text, "a.txt");
        assert!(!results[0].is_error);
        assert!(has_tools(&json!({"tools":[{"name":"Bash"}]})));
        assert!(!has_tools(&json!({"tools":[]})));
        assert!(!has_tools(&json!({})));

        let anthropic = json!({"messages":[
            {"role":"user","content":"run"},
            {"role":"assistant","content":[
                {"type":"tool_use","id":"toolu-1","name":"Bash","input":{"command":"ls"}}
            ]},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu-1","is_error":true,
                 "content":[{"type":"text","text":"boom"}]}
            ]}
        ]});
        let results = tool_results(&anthropic, true);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "toolu-1");
        assert_eq!(results[0].text, "boom");
        assert!(results[0].is_error);
    }

    #[tokio::test]
    async fn chat_stream_keeps_reading_after_a_replacement_patch() {
        let wire = concat!(
            "event: STREAM_CHUNK\n",
            "data: {\"patch_op\":[{\"patch_object\":1,\"patch_value\":{\"content_block\":[{\"block_type\":10000,\"block_id\":\"b1\",\"content\":{\"text_block\":{\"text\":\"hello\"}},\"patch_type\":1}]}}]}\n\n",
            "event: STREAM_CHUNK\n",
            "data: {\"patch_op\":[{\"patch_object\":1,\"patch_value\":{\"content_block\":[{\"block_type\":10000,\"block_id\":\"b1\",\"content\":{\"text_block\":{\"text\":\"hello world\"}},\"patch_type\":2}]}}]}\n\n",
            "event: SSE_REPLY_END\n",
            "data: {\"end_type\":3}\n\n"
        );
        let response: reqwest::Response = axum::http::Response::new(wire).into();
        let mut chat = ChatStream::new(response);
        let mut texts = String::new();
        let mut end = 0;
        loop {
            let events = chat.next_batch().await.unwrap();
            for event in events {
                match event {
                    DoubaoEvent::Text(text) => texts.push_str(&text),
                    DoubaoEvent::End { end_type } => end = end_type,
                    _ => {}
                }
            }
            if chat.is_finished() {
                break;
            }
        }
        assert_eq!(texts, "hello world");
        assert_eq!(end, 3);
    }
}
