//! Protocol conversion: OpenAI <-> Trae native, Anthropic <-> OpenAI.
//!
//! Tool history keeps its native correlation: assistant `tool_calls` stay on
//! the assistant turn and `tool` turns stay tool results, which is the shape
//! the gateway accepts for a continued tool conversation.

use serde_json::{json, Map, Value};

use super::ApiError;

/// Drop Claude Code's context annotation (`[1m]`, `[200k]`).
pub fn strip_context_suffix(model: &str) -> String {
    let mut value = model.trim().to_string();
    while let Some(start) = value.rfind('[') {
        if !value.ends_with(']') || start >= value.len() - 1 {
            break;
        }
        let inner = &value[start + 1..value.len() - 1];
        if !is_context_annotation(inner) {
            break;
        }
        value.truncate(start);
    }
    value
}

fn is_context_annotation(inner: &str) -> bool {
    let bytes = inner.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let (num, unit) = bytes.split_at(bytes.len() - 1);
    matches!(unit[0], b'k' | b'K' | b'm' | b'M') && num.iter().all(|b| b.is_ascii_digit())
}

/// Join the text blocks of an OpenAI-style content value.
pub fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                .collect();
            parts.join("\n")
        }
        _ => String::new(),
    }
}

/// Turn an Anthropic `image` block into the gateway's `image_url` block.
///
/// Dropping images used to be silent, which cost twice: the model answered as
/// if no screenshot had been sent, and the base64 stayed in the request for
/// nothing. The gateway accepts only the object form — a bare string is
/// rejected with `invalid image_url content`.
fn image_block(block: &Value) -> Option<Value> {
    let source = block.get("source")?;
    let url = match source.get("type").and_then(|v| v.as_str()) {
        Some("base64") => {
            let media = source
                .get("media_type")
                .and_then(|v| v.as_str())
                .unwrap_or("image/png");
            let data = source.get("data").and_then(|v| v.as_str())?;
            if data.is_empty() {
                return None;
            }
            format!("data:{media};base64,{data}")
        }
        Some("url") => source.get("url").and_then(|v| v.as_str())?.to_string(),
        _ => return None,
    };
    Some(json!({
        "type": "image_url",
        "image_url": {"url": url}
    }))
}

/// Build the gateway content list for one message: text first, then images.
///
/// Ordering matters for the vision models: a leading text instruction keeps the
/// image attached to the question it belongs to. A plain string is the most
/// common OpenAI shape and must not be dropped — treating only arrays as
/// content silently deleted every string-content message and made the endpoint
/// answer "no user message".
fn to_gateway_content(content: Option<&Value>) -> Option<Value> {
    if let Some(Value::String(text)) = content {
        if text.trim().is_empty() {
            return None;
        }
        return Some(json!([{ "type": "text", "text": text }]));
    }
    let blocks = match content {
        Some(Value::Array(blocks)) => blocks.as_slice(),
        _ => return None,
    };
    let mut out: Vec<Value> = Vec::new();
    let text = text_of(content);
    if !text.trim().is_empty() {
        out.push(json!({"type": "text", "text": text}));
    }
    for block in blocks {
        if block.get("type").and_then(|v| v.as_str()) == Some("image") {
            if let Some(item) = image_block(block) {
                out.push(item);
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(Value::Array(out))
    }
}

/// Serialize tool-call arguments the way the gateway expects: a string.
pub fn tool_arguments(arguments: Option<&Value>) -> String {
    match arguments {
        Some(Value::String(s)) => s.clone(),
        Some(v @ (Value::Object(_) | Value::Array(_))) => {
            serde_json::to_string(v).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// Convert OpenAI tool definitions to the gateway's FunctionDefinition.
/// `parameters` must be a serialized JSON string; the object shape is
/// rejected with HTTP 400 before model dispatch.
pub fn gateway_tools(tools: Option<&Value>) -> Vec<Value> {
    let mut converted = Vec::new();
    let Some(Value::Array(list)) = tools else {
        return converted;
    };
    for tool in list {
        let fn_def = match tool.get("function") {
            Some(f @ Value::Object(_)) => f,
            _ => tool,
        };
        let name = fn_def
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            continue;
        }
        let parameters = match fn_def.get("parameters") {
            Some(v @ Value::Object(_)) => serde_json::to_string(v).unwrap_or_default(),
            Some(Value::String(s)) => s.clone(),
            _ => json!({"type": "object"}).to_string(),
        };
        converted.push(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": fn_def.get("description").and_then(|v| v.as_str()).unwrap_or(""),
                "parameters": parameters,
            }
        }));
    }
    converted
}

/// Build the gateway `tools`/`tool_choice` fields from an OpenAI body.
pub fn tool_extra(body: &Value) -> Map<String, Value> {
    let mut extra = Map::new();
    let converted = gateway_tools(body.get("tools"));
    if converted.is_empty() {
        return extra;
    }
    extra.insert("tools".into(), Value::Array(converted));
    match body.get("tool_choice") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            extra.insert("tool_choice".into(), json!(s.trim()));
        }
        Some(Value::Object(obj)) => {
            let name = obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            extra.insert(
                "tool_choice".into(),
                json!(if name.is_empty() { "auto" } else { name }),
            );
        }
        _ => {}
    }
    extra
}

fn generation_extra(body: &Value, stop_field: &str) -> Map<String, Value> {
    let mut extra = Map::new();
    for (input, output) in [
        ("max_tokens", "max_tokens"),
        ("temperature", "temperature"),
        ("top_p", "top_p"),
        (stop_field, "stop"),
    ] {
        if let Some(value) = body.get(input) {
            extra.insert(output.into(), value.clone());
        }
    }
    extra
}

pub(super) fn openai_gateway_extra(body: &Value) -> Map<String, Value> {
    let mut extra = generation_extra(body, "stop");
    extra.extend(tool_extra(body));
    extra
}

/// Convert OpenAI-shaped messages into Trae's native message shape.
pub fn to_trae_messages(messages: Option<&Value>) -> Result<Vec<Value>, ApiError> {
    let Some(Value::Array(list)) = messages else {
        return Err(ApiError::bad_request("messages 不能为空。"));
    };
    if list.is_empty() {
        return Err(ApiError::bad_request("messages 不能为空。"));
    }
    let mut converted = Vec::new();
    for message in list {
        let Some(obj) = message.as_object() else {
            return Err(ApiError::bad_request("消息格式无效。"));
        };
        let role = match obj.get("role").and_then(|v| v.as_str()).unwrap_or("") {
            "developer" => "system",
            r => r,
        };
        if role == "tool" {
            let text = match obj.get("content") {
                Some(Value::String(s)) => s.clone(),
                other => text_of(other),
            };
            let mut item = Map::new();
            item.insert("role".into(), json!("tool"));
            item.insert(
                "tool_call_id".into(),
                json!(obj.get("tool_call_id").and_then(|v| v.as_str()).unwrap_or("")),
            );
            item.insert("content".into(), json!([{"type": "text", "text": text}]));
            if let Some(name) = obj.get("name").and_then(|v| v.as_str()) {
                if !name.is_empty() {
                    item.insert("name".into(), json!(name));
                }
            }
            converted.push(Value::Object(item));
            continue;
        }
        if !matches!(role, "system" | "user" | "assistant") {
            continue;
        }
        let mut item = Map::new();
        item.insert("role".into(), json!(role));
        // An image-only turn still needs its blocks forwarded; keying on text
        // alone dropped every screenshot the user attached.
        if let Some(content) = to_gateway_content(obj.get("content")) {
            item.insert("content".into(), content);
        }
        if role == "assistant" {
            if let Some(Value::Array(calls)) = obj.get("tool_calls") {
                let mut native = Vec::new();
                for call in calls {
                    let fn_def = call.get("function").cloned().unwrap_or(Value::Null);
                    let name = fn_def
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if name.is_empty() {
                        continue;
                    }
                    native.push(json!({
                        "id": call.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": tool_arguments(fn_def.get("arguments")),
                        }
                    }));
                }
                if !native.is_empty() {
                    item.insert("tool_calls".into(), Value::Array(native));
                }
            }
        }
        if !item.contains_key("content") && !item.contains_key("tool_calls") {
            continue;
        }
        converted.push(Value::Object(item));
    }
    if !converted
        .iter()
        .any(|m| m.get("role").and_then(|v| v.as_str()) == Some("user"))
    {
        return Err(ApiError::bad_request("需要至少一条 user 消息。"));
    }
    Ok(converted)
}

// --- tool-call fragments -----------------------------------------------------

#[derive(Clone, Debug)]
pub struct ToolFragment {
    pub index: u32,
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Normalize one upstream `tool_calls` event into relay fragments.
pub fn tool_fragments(calls: &Value) -> Vec<ToolFragment> {
    let mut fragments = Vec::new();
    let Some(Value::Array(list)) = calls.as_array().map(|_| calls).cloned() else {
        return fragments;
    };
    for call in &list {
        let fn_def = call
            .get("function_call")
            .filter(|v| v.is_object())
            .or_else(|| call.get("function"))
            .cloned()
            .unwrap_or(Value::Null);
        let arguments = fn_def
            .get("arguments")
            .or_else(|| fn_def.get("input"));
        fragments.push(ToolFragment {
            index: call.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            id: call.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            name: fn_def
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            arguments: tool_arguments(arguments),
        });
    }
    fragments
}

/// Merge streamed fragments into complete OpenAI tool calls.
pub fn aggregate_tool_calls(fragments: &[ToolFragment]) -> Vec<Value> {
    let mut slots: Vec<(u32, String, String, String)> = Vec::new();
    for fragment in fragments {
        let pos = match slots.iter().position(|s| s.0 == fragment.index) {
            Some(p) => p,
            None => {
                slots.push((fragment.index, String::new(), String::new(), String::new()));
                slots.len() - 1
            }
        };
        let slot = &mut slots[pos];
        if !fragment.id.is_empty() && slot.1.is_empty() {
            slot.1 = fragment.id.clone();
        }
        if !fragment.name.is_empty() && slot.2.is_empty() {
            slot.2 = fragment.name.clone();
        }
        slot.3.push_str(&fragment.arguments);
    }
    slots
        .into_iter()
        .filter(|s| !s.2.is_empty())
        .map(|(_, id, name, arguments)| {
            let id = if id.is_empty() {
                format!("call_{}", &uuid::Uuid::new_v4().simple().to_string()[..24])
            } else {
                id
            };
            json!({
                "id": id,
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": if arguments.is_empty() { "{}".to_string() } else { arguments },
                }
            })
        })
        .collect()
}

/// One OpenAI `delta.tool_calls` entry for a streamed fragment.
pub fn openai_tool_delta(fragment: &ToolFragment) -> Value {
    let mut function = Map::new();
    function.insert("arguments".into(), json!(fragment.arguments));
    if !fragment.name.is_empty() {
        function.insert("name".into(), json!(fragment.name));
    }
    let mut item = Map::new();
    item.insert("index".into(), json!(fragment.index));
    item.insert("type".into(), json!("function"));
    item.insert("function".into(), Value::Object(function));
    if !fragment.id.is_empty() {
        item.insert("id".into(), json!(fragment.id));
    }
    Value::Object(item)
}

// --- Anthropic ---------------------------------------------------------------

const ANTHROPIC_MODEL_FAMILY: &[(&str, &[&str])] = &[
    ("claude-opus-5-5", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
    ("claude-opus-5", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
    ("claude-sonnet-5-5", &["glm-5.3", "glm-5", "glm"]),
    ("claude-sonnet-5", &["glm-5.3", "glm-5", "glm"]),
    ("claude-haiku-5-5", &["minimax-m4", "minimax", "doubao"]),
    ("claude-haiku-5", &["minimax-m4", "minimax", "doubao"]),
    ("claude-fable-5", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
    ("opus", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
    ("sonnet", &["glm-5.3", "glm-5", "glm"]),
    ("haiku", &["minimax-m4", "minimax", "doubao"]),
    ("fable", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
];

/// Resolve a Claude Code model id to a live Trae config name.
pub fn anthropic_alias(requested: &str, names: &[String]) -> String {
    let stripped = strip_context_suffix(requested);
    let lowered = stripped.to_lowercase();
    let mut family: Option<&[&str]> = ANTHROPIC_MODEL_FAMILY
        .iter()
        .find(|(k, _)| *k == lowered)
        .map(|(_, v)| *v);
    if family.is_none() {
        for word in ["opus", "sonnet", "haiku", "fable"] {
            if lowered.contains(word) {
                family = ANTHROPIC_MODEL_FAMILY
                    .iter()
                    .find(|(k, _)| *k == word)
                    .map(|(_, v)| *v);
                break;
            }
        }
    }
    let Some(patterns) = family else {
        return stripped;
    };
    for pattern in patterns {
        for name in names {
            if name.to_lowercase().contains(pattern) {
                return name.clone();
            }
        }
    }
    patterns[0].to_string()
}

/// Join text and tool_result content of an Anthropic content value.
pub fn anthropic_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                            parts.push(text.to_string());
                        }
                    }
                    Some("tool_result") => match block.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => parts.push(s.clone()),
                        Some(inner @ Value::Array(_)) => {
                            let text = anthropic_text(Some(inner));
                            if !text.is_empty() {
                                parts.push(text);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

/// Translate Anthropic tool definitions into OpenAI function tools.
pub fn anthropic_tools(tools: Option<&Value>) -> Vec<Value> {
    let mut converted = Vec::new();
    let Some(Value::Array(list)) = tools else {
        return converted;
    };
    for tool in list {
        let name = tool.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let schema = tool
            .get("input_schema")
            .cloned()
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({"type": "object"}));
        converted.push(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": tool.get("description").and_then(|v| v.as_str()).unwrap_or(""),
                "parameters": schema,
            }
        }));
    }
    converted
}

pub fn anthropic_tool_choice(choice: Option<&Value>) -> Option<String> {
    let choice = choice?;
    let kind = choice.get("type").and_then(|v| v.as_str())?;
    match kind {
        "auto" | "none" | "required" => Some(kind.to_string()),
        "any" => Some("required".to_string()),
        "tool" => choice
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        _ => None,
    }
}

pub struct AnthropicRequest {
    pub model: String,
    pub messages: Vec<Value>,
    pub stream: bool,
    pub tools: Vec<Value>,
    pub tool_choice: Option<String>,
    pub(super) generation_extra: Map<String, Value>,
}

/// Translate an Anthropic Messages request into OpenAI messages + model.
pub fn from_anthropic(body: &Value, names: &[String]) -> Result<AnthropicRequest, ApiError> {
    let requested = body.get("model").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut messages = Vec::new();
    match body.get("system") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            messages.push(json!({"role": "system", "content": [{"type": "text", "text": s}]}));
        }
        Some(inner @ Value::Array(_)) => {
            let text = anthropic_text(Some(inner));
            if !text.trim().is_empty() {
                messages.push(json!({"role": "system", "content": [{"type": "text", "text": text}]}));
            }
        }
        _ => {}
    }
    if let Some(Value::Array(list)) = body.get("messages") {
        for message in list {
            let role = message.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let content = message.get("content");
            if role == "system" {
                let text = anthropic_text(content);
                if !text.trim().is_empty() {
                    messages.insert(0, json!({"role": "system", "content": [{"type": "text", "text": text}]}));
                }
                continue;
            }
            if role != "user" && role != "assistant" {
                continue;
            }
            let blocks = match content {
                Some(Value::Array(b)) => b.as_slice(),
                _ => &[],
            };
            let tool_uses: Vec<&Value> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_use"))
                .collect();
            let tool_results: Vec<&Value> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
                .collect();
            let text = anthropic_text(content);
            if role == "assistant" {
                let mut item = Map::new();
                item.insert("role".into(), json!("assistant"));
                if !text.trim().is_empty() {
                    item.insert("content".into(), json!([{"type": "text", "text": text}]));
                }
                let calls: Vec<Value> = tool_uses
                    .iter()
                    .filter(|b| b.get("name").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false))
                    .map(|block| {
                        json!({
                            "id": block.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                            "type": "function",
                            "function": {
                                "name": block.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                                "arguments": tool_arguments(block.get("input")),
                            }
                        })
                    })
                    .collect();
                if !calls.is_empty() {
                    item.insert("tool_calls".into(), Value::Array(calls));
                }
                if item.contains_key("content") || item.contains_key("tool_calls") {
                    messages.push(Value::Object(item));
                }
                continue;
            }
            for block in &tool_results {
                let inner_text = match block.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    other => anthropic_text(other),
                };
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": block.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or(""),
                    "content": [{"type": "text", "text": inner_text}],
                }));
            }
            let user_text = if blocks.is_empty() {
                text
            } else {
                let filtered: Vec<Value> = blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(|v| v.as_str()) != Some("tool_result"))
                    .cloned()
                    .collect();
                anthropic_text(Some(&Value::Array(filtered)))
            };
            // Images ride along with the user turn. Without this the request
            // still carried megabytes of base64 that never reached the model.
            let images: Vec<Value> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("image"))
                .filter_map(image_block)
                .collect();
            if !user_text.trim().is_empty() || !images.is_empty() {
                let mut content = Vec::new();
                if !user_text.trim().is_empty() {
                    content.push(json!({"type": "text", "text": user_text}));
                }
                content.extend(images);
                messages.push(json!({"role": "user", "content": content}));
            }
        }
    }
    if !messages
        .iter()
        .any(|m| m.get("role").and_then(|v| v.as_str()) == Some("user"))
    {
        return Err(ApiError::bad_request("需要至少一条 user 消息。"));
    }
    Ok(AnthropicRequest {
        model: anthropic_alias(requested, names),
        messages,
        stream: body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false),
        tools: anthropic_tools(body.get("tools")),
        tool_choice: anthropic_tool_choice(body.get("tool_choice")),
        generation_extra: generation_extra(body, "stop_sequences"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::gateway::build_chat_body;
    use serde_json::json;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[test]
    fn anthropic_generation_parameters_reach_gateway() {
        let body = json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "Hello"}],
            "max_tokens": 256,
            "temperature": 0.0,
            "top_p": 0.75,
            "stop_sequences": ["END"]
        });
        let req = from_anthropic(&body, &[]).expect("conversion must succeed");
        let (upstream, _) = build_chat_body(
            "test-model",
            "test-model",
            req.messages,
            1,
            req.generation_extra,
        );

        assert_eq!(upstream["max_tokens"], json!(256));
        assert_eq!(upstream["temperature"], json!(0.0));
        assert_eq!(upstream["top_p"], json!(0.75));
        assert_eq!(upstream["stop"], json!(["END"]));
        assert!(upstream.get("stop_sequences").is_none());
    }

    #[test]
    fn openai_generation_parameters_reach_gateway() {
        for stop in [json!("END"), json!(["END", "DONE"])] {
            let body = json!({
                "model": "test-model",
                "messages": [{"role": "user", "content": "Hello"}],
                "max_tokens": 16000,
                "temperature": 0.25,
                "top_p": 0.9,
                "stop": stop
            });
            let messages =
                to_trae_messages(body.get("messages")).expect("conversion must succeed");
            let extra = openai_gateway_extra(&body);
            let (upstream, _) =
                build_chat_body("test-model", "test-model", messages, 1, extra);

            assert_eq!(upstream["max_tokens"], json!(16000));
            assert_eq!(upstream["temperature"], json!(0.25));
            assert_eq!(upstream["top_p"], json!(0.9));
            assert_eq!(upstream["stop"], stop);
        }
    }

    #[test]
    fn omitted_or_null_generation_parameters_are_absent_from_gateway_body() {
        let body = json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let mut with_nulls = body.clone();
        for key in ["max_tokens", "temperature", "top_p", "stop", "stop_sequences"] {
            with_nulls[key] = Value::Null;
        }

        for request in [body, with_nulls] {
            let req = from_anthropic(&request, &[]).expect("conversion must succeed");
            let openai_extra = openai_gateway_extra(&request);
            for (protocol, extra) in [
                ("OpenAI", openai_extra),
                ("Anthropic", req.generation_extra),
            ] {
                let (upstream, _) =
                    build_chat_body("test-model", "test-model", req.messages.clone(), 1, extra);
                for key in ["max_tokens", "temperature", "top_p", "stop"] {
                    assert!(
                        upstream.get(key).is_none(),
                        "unexpected {protocol} field: {key}"
                    );
                }
            }
        }
    }

    #[test]
    fn owned_chat_body_matches_legacy_large_request_shape() {
        let text = "example detail ".repeat(239);
        let messages = (0..1001)
            .map(|i| {
                json!({
                    "role": if i % 2 == 0 { "user" } else { "assistant" },
                    "content": [{"type": "text", "text": text}],
                })
            })
            .collect::<Vec<_>>();
        let tools = (0..283)
            .map(|i| {
                json!({
                    "type": "function",
                    "function": {
                        "name": format!("tool_{i}"),
                        "description": "fixture",
                        "parameters": {"type": "object", "properties": {}},
                    },
                })
            })
            .collect::<Vec<_>>();
        let mut extra = tool_extra(&json!({"tools": tools, "tool_choice": "auto"}));
        extra.insert("temperature".into(), json!(0));
        extra.insert("stop".into(), Value::Null);

        let mut expected = json!({
            "config_name": "test-model",
            "model_name": "test-model__max",
            "config_source": 1,
            "stream": true,
            "messages": &messages,
        });
        for (key, value) in &extra {
            if !value.is_null() {
                expected[key] = value.clone();
            }
        }
        let (actual, sid) = build_chat_body("test-model", "test-model__max", messages, 1, extra);
        expected["session_id"] = json!(sid);
        expected["conversation_id"] = json!(sid);
        assert_eq!(actual, expected);
    }

    /// Images used to be dropped by `text_of`, which only reads `text` blocks.
    /// The model then answered as if no screenshot had been sent while the
    /// base64 still travelled the whole way, so this locks the forwarding.
    #[test]
    fn image_blocks_reach_the_gateway() {
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "text", "text": "这张图是什么颜色？"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}}
            ]
        }]);

        let out = to_trae_messages(Some(&messages)).expect("conversion must succeed");
        let content = out[0]["content"].as_array().expect("content must be an array");
        assert_eq!(content.len(), 2, "text plus one image block");
        assert_eq!(content[0]["type"], json!("text"));
        assert_eq!(content[1]["type"], json!("image_url"));
        // The gateway rejects a bare string here with `invalid image_url content`.
        assert_eq!(
            content[1]["image_url"]["url"],
            json!(format!("data:image/png;base64,{PNG}"))
        );
    }

    /// An image-only turn has no text at all; keying the message on text alone
    /// dropped the entire message.
    #[test]
    fn image_only_turn_survives() {
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}}
            ]
        }]);

        let out = to_trae_messages(Some(&messages)).expect("conversion must succeed");
        let content = out[0]["content"].as_array().expect("content must be an array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], json!("image_url"));
    }

    /// The Anthropic endpoint builds its own message list; it needs the same
    /// treatment or `/v1/messages` keeps losing screenshots.
    #[test]
    fn anthropic_request_keeps_images() {
        let body = json!({
            "model": "deepseek-v4.1-flash",
            "max_tokens": 64,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "描述这张图"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}}
                ]
            }]
        });

        let req = from_anthropic(&body, &[]).expect("conversion must succeed");
        let content = req.messages[0]["content"].as_array().expect("content array");
        assert_eq!(content.len(), 2);
        assert_eq!(content[1]["type"], json!("image_url"));
    }
}
    /// A plain string is the most common OpenAI content shape. Handling only
    /// arrays dropped every such message, and the endpoint then answered
    /// "需要至少一条 user 消息" for a perfectly valid request.
    #[test]
    fn string_content_messages_survive_conversion() {
        let messages = json!([
            {"role": "system", "content": "你是助手"},
            {"role": "user", "content": "读取 README.md"}
        ]);
        let out = to_trae_messages(Some(&messages)).expect("conversion must succeed");
        assert_eq!(out.len(), 2, "both messages must survive");
        assert_eq!(out[1]["role"], json!("user"));
        assert_eq!(out[1]["content"][0]["type"], json!("text"));
        assert_eq!(out[1]["content"][0]["text"], json!("读取 README.md"));
    }

