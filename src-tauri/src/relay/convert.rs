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

/// Normalize an OpenAI `image_url` part into the gateway's object form.
///
/// OpenAI clients send either `{"type":"image_url","image_url":{"url":...}}`
/// or the older `{"type":"image_url","image_url":"data:..."}` / plain `url`.
/// The gateway only accepts the object form, so a string is wrapped and a
/// malformed part (missing or empty URL) is dropped rather than forwarded.
fn openai_image_block(block: &Value) -> Option<Value> {
    let field = block.get("image_url")?;
    let url = field
        .as_str()
        .or_else(|| field.get("url").and_then(Value::as_str))?;
    if url.is_empty() {
        return None;
    }
    let mut out = json!({
        "type": "image_url",
        "image_url": {"url": url}
    });
    if let Some(detail) = field.get("detail").and_then(Value::as_str) {
        out["image_url"]["detail"] = json!(detail);
    }
    Some(out)
}

fn gateway_image(block: &Value) -> Option<Value> {
    match block.get("type")?.as_str()? {
        "image" => image_block(block),
        "image_url" => openai_image_block(block),
        _ => None,
    }
}

/// Images inside tool results must follow the same call ID as their text.
/// Otherwise a mixed result can appear safe to resume as a text-only success.
fn tool_content(content: Option<&Value>, is_error: bool) -> Result<Value, ApiError> {
    // The native history cannot carry an is_error flag. Use the same explicit
    // marker for both protocols so the result never resumes as a success.
    let prefix = if is_error { "[Tool error] " } else { "" };
    let mut parts = Vec::new();
    if let Some(Value::Array(blocks)) = content {
        let mut start = 0;
        for (i, block) in blocks.iter().enumerate() {
            if !matches!(block["type"].as_str(), Some("image" | "image_url")) {
                continue;
            }
            let image = gateway_image(block)
                .filter(|v| v["image_url"]["url"].as_str().is_some_and(|s| !s.trim().is_empty()))
                .ok_or_else(|| ApiError::bad_request("工具回执包含无效或不支持的图片。"))?;
            let caption = anthropic_text(Some(&Value::Array(blocks[start..i].to_vec())));
            if parts.is_empty() || !caption.is_empty() {
                let text = if parts.is_empty() { format!("{prefix}{caption}") } else { caption };
                parts.push(json!({"type":"text","text":text}));
            }
            parts.push(image);
            start = i + 1;
        }
        if start > 0 {
            let tail = anthropic_text(Some(&Value::Array(blocks[start..].to_vec())));
            if !tail.is_empty() {
                parts.push(json!({"type":"text","text":tail}));
            }
            return Ok(Value::Array(parts));
        }
    }
    let text = format!("{prefix}{}", anthropic_text(content));
    Ok(json!([{"type":"text","text":text}]))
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
    out.extend(blocks.iter().filter_map(gateway_image));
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

// Trae reads assistant history under function_call, even though its tool
// definitions use function. WorkBuddy uses function for both.
const TRAE_HISTORY_FUNCTION: &str = "function_call";

fn history_call(field: &str, id: &str, name: &str, arguments: Option<&Value>) -> Value {
    json!({
        "id": id,
        "type": "function",
        (field): {"name": name, "arguments": tool_arguments(arguments)}
    })
}

/// Stabilize only plain function catalogs. Preserve mixed tools and explicit cache boundaries.
pub(super) fn stabilize_tools(body: &mut Map<String, Value>) {
    let Some(Value::Array(tools)) = body.get_mut("tools") else {
        return;
    };
    if tools.len() < 2
        || tools.iter().any(|t| {
            t["type"] != "function"
                || !t["function"]["name"].is_string()
                || t.get("cache_control").is_some()
                || t["function"].get("cache_control").is_some()
        })
    {
        return;
    }
    tools.sort_by(|a, b| {
        a["function"]["name"]
            .as_str()
            .cmp(&b["function"]["name"].as_str())
    });
}

/// Convert OpenAI tool definitions to the gateway's FunctionDefinition.
/// `parameters` must be a serialized JSON string; the object shape is
/// rejected with HTTP 400 before model dispatch.
pub fn gateway_tools(tools: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(list)) = tools else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|tool| {
            let function = tool
                .get("function")
                .filter(|v| v.is_object())
                .unwrap_or(tool);
            gateway_function(function, function.get("parameters"))
        })
        .collect()
}

fn gateway_function(function: &Value, schema: Option<&Value>) -> Option<Value> {
    let parameters = match schema {
        Some(v @ Value::Object(_)) => v.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => r#"{"type":"object"}"#.to_owned(),
    };
    function_definition(function, Value::String(parameters))
}

fn function_definition(function: &Value, parameters: Value) -> Option<Value> {
    let name = function.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let mut definition = Map::new();
    definition.insert("name".into(), json!(name));
    definition.insert(
        "description".into(),
        json!(function
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")),
    );
    definition.insert("parameters".into(), parameters);
    let mut tool = Map::new();
    tool.insert("type".into(), json!("function"));
    tool.insert("function".into(), Value::Object(definition));
    Some(Value::Object(tool))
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
            let mut item = Map::new();
            item.insert("role".into(), json!("tool"));
            item.insert(
                "tool_call_id".into(),
                json!(obj
                    .get("tool_call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")),
            );
            let content = tool_content(obj.get("content"), message["is_error"] == true)?;
            item.insert("content".into(), content);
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
                    let fn_def = call.get("function").unwrap_or(&Value::Null);
                    let name = fn_def
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if name.is_empty() {
                        continue;
                    }
                    native.push(history_call(
                        TRAE_HISTORY_FUNCTION,
                        call.get("id").and_then(Value::as_str).unwrap_or(""),
                        name,
                        fn_def.get("arguments"),
                    ));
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
    let Some(list) = calls.as_array() else {
        return fragments;
    };
    for call in list {
        let fn_def = call
            .get("function_call")
            .filter(|v| v.is_object())
            .or_else(|| call.get("function"))
            .unwrap_or(&Value::Null);
        let arguments = fn_def.get("arguments").or_else(|| fn_def.get("input"));
        fragments.push(ToolFragment {
            index: call.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            id: call
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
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
    (
        "claude-opus-5-5",
        &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"],
    ),
    (
        "claude-opus-5",
        &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"],
    ),
    ("claude-sonnet-5-5", &["glm-5.3", "glm-5", "glm"]),
    ("claude-sonnet-5", &["glm-5.3", "glm-5", "glm"]),
    ("claude-haiku-5-5", &["minimax-m4", "minimax"]),
    ("claude-haiku-5", &["minimax-m4", "minimax"]),
    (
        "claude-fable-5",
        &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"],
    ),
    ("opus", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
    ("sonnet", &["glm-5.3", "glm-5", "glm"]),
    ("haiku", &["minimax-m4", "minimax"]),
    ("fable", &["deepseek-v4.1-flash", "deepseek-v4", "deepseek"]),
];

pub(super) fn anthropic_family(requested: &str) -> Option<&'static [&'static str]> {
    let lowered = requested.to_ascii_lowercase();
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
    family
}

/// Resolve a Claude Code model id to a live upstream config name.
pub fn anthropic_alias(requested: &str, names: &[String]) -> String {
    let stripped = strip_context_suffix(requested);
    let Some(patterns) = anthropic_family(&stripped) else {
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

/// Join text and tool results without losing ToolSearch's structured matches.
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
                    // Neither upstream understands Anthropic tool_reference blocks.
                    // Keep each match in the result, never as a new tool or call.
                    Some("tool_reference") => {
                        if let Some(name) = block
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                        {
                            parts.push(format!("Available tool: {name}"));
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

/// Serialize the schema straight from the request instead of building and
/// cloning an intermediate OpenAI schema for every tool.
pub fn anthropic_tools(tools: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(list)) = tools else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|tool| {
            gateway_function(tool, tool.get("input_schema").filter(|v| v.is_object()))
        })
        .collect()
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

/// Translate an Anthropic Messages request into Trae's native format.
pub fn from_anthropic(body: &Value, names: &[String]) -> Result<AnthropicRequest, ApiError> {
    let tools = anthropic_tools(body.get("tools"));
    convert_anthropic(body, names, tools, TRAE_HISTORY_FUNCTION)
}

/// WorkBuddy expects OpenAI JSON schemas. Move them out of the request
/// before converting the common message history and generation parameters.
pub(super) fn workbuddy_from_anthropic(
    mut body: Value,
    names: &[String],
) -> Result<AnthropicRequest, ApiError> {
    let tools = body
        .get_mut("tools")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            let schema = tool
                .get_mut("input_schema")
                .filter(|schema| schema.is_object())
                .map(Value::take)
                .unwrap_or_else(|| json!({"type":"object"}));
            function_definition(tool, schema)
        })
        .collect();
    convert_anthropic(&body, names, tools, "function")
}

fn convert_anthropic(
    body: &Value,
    names: &[String],
    tools: Vec<Value>,
    history_function: &str,
) -> Result<AnthropicRequest, ApiError> {
    let requested = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let mut messages = Vec::new();
    match body.get("system") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            messages.push(json!({"role": "system", "content": [{"type": "text", "text": s}]}));
        }
        Some(inner @ Value::Array(_)) => {
            let text = anthropic_text(Some(inner));
            if !text.trim().is_empty() {
                messages
                    .push(json!({"role": "system", "content": [{"type": "text", "text": text}]}));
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
                    // Claude appends changing budget reminders after tool results.
                    // Hoisting them invalidates the cached prefix on every turn.
                    messages.push(
                        json!({"role": "system", "content": [{"type": "text", "text": text}]}),
                    );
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
            if role == "assistant" {
                let text = anthropic_text(content);
                let mut item = Map::new();
                item.insert("role".into(), json!("assistant"));
                if !text.trim().is_empty() {
                    item.insert("content".into(), json!([{"type": "text", "text": text}]));
                }
                let calls: Vec<Value> = blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                    .filter_map(|block| {
                        let name = block.get("name")?.as_str()?;
                        if name.is_empty() {
                            return None;
                        }
                        Some(history_call(
                            history_function,
                            block.get("id").and_then(Value::as_str).unwrap_or(""),
                            name,
                            block.get("input"),
                        ))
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
            for block in blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            {
                let mut result = json!({
                    "role": "tool",
                    "tool_call_id": block.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or(""),
                });
                result["content"] = tool_content(block.get("content"), block["is_error"] == true)?;
                messages.push(result);
            }
            // Only text and images belong on the user turn. Tool results have
            // already been emitted, so avoid copying them into a second buffer.
            if let Some(content) = to_gateway_content(content) {
                let mut message = Map::new();
                message.insert("role".into(), json!("user"));
                message.insert("content".into(), content);
                messages.push(Value::Object(message));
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
        stream: body
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        tools,
        tool_choice: anthropic_tool_choice(body.get("tool_choice")),
        generation_extra: generation_extra(body, "stop_sequences"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::gateway::build_chat_body;
    use serde_json::json;

    #[test]
    fn tool_catalog_has_stable_order_without_moving_cache_boundaries() {
        let a = json!({"type":"function","function":{"name":"a","parameters":{}}});
        let z = json!({"type":"function","function":{"name":"z","parameters":{}}});
        let body = json!({"tools":[z,a],"tool_choice":"z"});
        let (trae, _) = build_chat_body("m", "m", vec![], 1, tool_extra(&body));
        assert_eq!(trae["tools"], json!(gateway_tools(Some(&json!([a, z])))));
        let wb = crate::relay::workbuddy::normalize(body.clone());
        assert_eq!(wb["tools"], json!([a, z]));
        assert_eq!(wb["tool_choice"], "z");
        let mut marked = body;
        marked["tools"][0]["cache_control"] = json!({"type":"ephemeral"});
        assert_eq!(
            crate::relay::workbuddy::normalize(marked.clone())["tools"],
            marked["tools"]
        );
    }

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[test]
    fn trae_messages_keep_parallel_call_names_and_arguments_in_native_history() {
        let body = json!({
            "model":"demo",
            "tools":[{"name":"Lookup","input_schema":{"type":"object"}}],
            "messages":[
                {"role":"user","content":"Archive the confirmed record."},
                {"role":"assistant","content":[
                    {"type":"text","text":"Checking both."},
                    {"type":"tool_use","id":"a","name":"Lookup","input":{"code":"CA64W2"}},
                    {"type":"tool_use","id":"b","name":"Lookup","input":{"code":"L7HG63"}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"a","content":"pending"},
                    {"type":"tool_result","tool_use_id":"b","content":"confirmed"}
                ]}
            ]
        });
        let req = from_anthropic(&body, &[]).unwrap();
        let mut extra = req.generation_extra;
        extra.insert("tools".into(), Value::Array(req.tools));
        let (wire, _) = build_chat_body("demo", "demo", req.messages, 1, extra);
        assert_eq!(wire["tools"][0]["function"]["name"], "Lookup");
        assert_eq!(wire["messages"][1]["content"][0]["text"], "Checking both.");
        for (i, (id, code)) in [("a", "CA64W2"), ("b", "L7HG63")].iter().enumerate() {
            let call = &wire["messages"][1]["tool_calls"][i];
            assert_eq!(
                *call,
                json!({
                    "id":id,"type":"function",
                    "function_call":{"name":"Lookup","arguments":json!({"code":code}).to_string()}
                })
            );
            assert_eq!(wire["messages"][i + 2]["tool_call_id"], *id);
        }
    }

    #[test]
    fn trae_chat_completions_preserve_serialized_call_arguments() {
        let args = r#"{"file":"records_4z3b.json"}"#;
        let messages = json!([
            {"role":"user","content":"Read the downloaded file."},
            {"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"Download","arguments":args}}
            ]},
            {"role":"tool","tool_call_id":"a","content":"saved"}
        ]);
        let converted = to_trae_messages(Some(&messages)).unwrap();
        let (wire, _) = build_chat_body("demo", "demo", converted, 1, Map::new());
        assert_eq!(
            wire["messages"][1]["tool_calls"][0],
            json!({
                "id":"a","type":"function","function_call":{"name":"Download","arguments":args}
            })
        );
        assert_eq!(wire["messages"][2]["tool_call_id"], "a");
    }

    #[test]
    fn parallel_results_distinguish_failed_and_successful_tools() {
        let body = json!({"model":"demo","messages":[
            {"role":"user","content":"Read both bins."},
            {"role":"assistant","content":[
                {"type":"tool_use","id":"a","name":"read","input":{"bin":"A"}},
                {"type":"tool_use","id":"b","name":"read","input":{"bin":"B"}}
            ]},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"b","content":"none","is_error":false},
                {"type":"tool_result","tool_use_id":"a","content":[{"type":"text","text":"none"}],"is_error":true}
            ]}
        ]});
        for req in [
            from_anthropic(&body, &[]).unwrap(),
            workbuddy_from_anthropic(body, &[]).unwrap(),
        ] {
            assert_eq!(req.messages.len(), 4);
            assert_eq!(req.messages[2]["tool_call_id"], "b");
            assert_eq!(req.messages[2]["content"][0]["text"], "none");
            assert_eq!(req.messages[3]["tool_call_id"], "a");
            assert_eq!(req.messages[3]["content"][0]["text"], "[Tool error] none");
        }
    }

    #[test]
    fn tool_search_references_reach_both_providers_as_correlated_results() {
        let body = json!({
            "model":"demo", "stream":true,
            "tools":[
                {"name":"ToolSearch","input_schema":{"type":"object"}},
                {"name":"WebSearch","defer_loading":true,"input_schema":{"type":"object"}},
                {"name":"WebFetch","defer_loading":true,"input_schema":{"type":"object"}}
            ],
            "messages":[
                {"role":"user","content":"Find the reference."},
                {"role":"assistant","content":[
                    {"type":"tool_use","id":"a","name":"Status","input":{}},
                    {"type":"tool_use","id":"b","name":"ToolSearch","input":{}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"b","content":[
                        {"type":"tool_reference","tool_name":"WebSearch"},
                        {"type":"tool_reference","tool_name":"WebFetch"}
                    ]},
                    {"type":"tool_result","tool_use_id":"a","content":"ready"},
                    {"type":"text","text":"Tool loaded."}
                ]}
            ]
        });
        for req in [
            from_anthropic(&body, &[]).unwrap(),
            workbuddy_from_anthropic(body, &[]).unwrap(),
        ] {
            assert_eq!(req.tools.len(), 3);
            assert_eq!(req.messages.len(), 5);
            assert_eq!(req.messages[2]["role"], "tool");
            assert_eq!(req.messages[2]["tool_call_id"], "b");
            assert_eq!(
                req.messages[2]["content"][0]["text"],
                "Available tool: WebSearch\nAvailable tool: WebFetch"
            );
            assert_eq!(req.messages[3]["tool_call_id"], "a");
            assert_eq!(req.messages[3]["content"][0]["text"], "ready");
            assert_eq!(req.messages[4]["content"][0]["text"], "Tool loaded.");
        }
    }

    #[test]
    fn tool_search_mixed_result_preserves_order_without_registering_tools() {
        let body = json!({"model":"demo","messages":[
            {"role":"user","content":"lookup"},
            {"role":"assistant","content":[{"type":"tool_use","id":"s","name":"ToolSearch","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"s","content":[
                {"type":"text","text":"one"},
                {"type":"tool_reference","tool_name":"mcp__docs__read"},
                {"type":"tool_reference","tool_name":"  "},
                {"type":"tool_reference"},
                {"type":"text","text":"two"}
            ]}]}
        ]});
        let req = from_anthropic(&body, &[]).unwrap();
        assert!(req.tools.is_empty());
        assert_eq!(
            req.messages[2]["content"][0]["text"],
            "one\nAvailable tool: mcp__docs__read\ntwo"
        );
    }

    #[test]
    fn anthropic_tool_schema_is_serialized_exactly_once() {
        let schema = json!({"type":"object","properties":{"city":{"type":"string"}}});
        let request = json!({
            "model":"test",
            "messages":[{"role":"user","content":"hi"}],
            "tools":[
                {"name":" weather ", "description":"天气","input_schema":schema},
                {"name":"fallback", "input_schema":false},
                {"name":""}
            ]
        });
        let converted = from_anthropic(&request, &[]).unwrap();
        let openai = json!([
            {"function":{"name":"weather","description":"天气","parameters":schema}},
            {"function":{"name":"fallback"}}
        ]);
        assert_eq!(converted.tools, gateway_tools(Some(&openai)));
        assert_eq!(
            converted.tools[0]["function"]["parameters"],
            schema.to_string()
        );
    }

    #[test]
    fn appended_system_reminders_preserve_the_tool_history_prefix() {
        use crate::relay::workbuddy;

        let upstream = |body: &Value| {
            let req = workbuddy_from_anthropic(body.clone(), &[]).unwrap();
            let mut wb = workbuddy::normalize(workbuddy::chat_body("m", req.messages, Map::new()));
            let trae = from_anthropic(body, &[]).unwrap();
            let (mut gateway, _) = build_chat_body("m", "m", trae.messages, 1, Map::new());
            [wb["messages"].take(), gateway["messages"].take()]
        };
        let reminder =
            "<system-reminder><total_tokens>5400 tokens left</total_tokens></system-reminder>";
        let mut body = json!({"system":"instructions","messages":[
            {"role":"user","content":"lookup"},
            {"role":"system","content":reminder}
        ]});
        let before = upstream(&body);
        // Claude wraps the previous reminder in a text block on the next turn.
        body["messages"][1]["content"] = json!([{"type":"text","text":reminder}]);
        body["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"lookup","input":{}}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":"done"}]}),
            json!({"role":"system","content":"<total_tokens>5000 tokens left</total_tokens>"}),
        ]);
        for (previous, next) in before.iter().zip(upstream(&body)) {
            let messages = next.as_array().unwrap();
            assert!(messages.starts_with(previous.as_array().unwrap()));
            let roles: Vec<_> = messages
                .iter()
                .map(|m| m["role"].as_str().unwrap())
                .collect();
            assert_eq!(
                roles,
                ["system", "user", "system", "assistant", "tool", "system"]
            );
            assert_eq!(messages[0]["content"][0]["text"], "instructions");
            assert_eq!(messages[2]["content"][0]["text"], reminder);
            assert_eq!(messages[4]["tool_call_id"], "c1");
            assert_eq!(
                messages[5]["content"][0]["text"],
                body["messages"][4]["content"]
            );
        }
    }

    #[test]
    fn workbuddy_anthropic_tools_keep_object_schemas_and_history() {
        let schema = json!({"type":"object","properties":{"number":{"type":"integer"}},"required":["number"]});
        let body = json!({
            "model":"deepseek-v4.1-flash", "stream":true, "max_tokens":160,
            "tools":[{"name":"lookup","input_schema":schema}, {"name":"ping"}, {"name":""}],
            "tool_choice":{"type":"tool","name":"lookup"},
            "messages":[
                {"role":"user","content":"lookup"},
                {"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"lookup","input":{"number":42}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":"Z97"}]}
            ]
        });
        let req = workbuddy_from_anthropic(body, &[]).unwrap();
        assert_eq!(req.tools.len(), 2);
        assert_eq!(req.tools[0]["function"]["parameters"], schema);
        assert_eq!(
            req.tools[1]["function"]["parameters"],
            json!({"type":"object"})
        );
        assert_eq!(req.tool_choice.as_deref(), Some("lookup"));
        assert_eq!(req.messages[1]["tool_calls"][0]["id"], "c1");
        assert_eq!(
            req.messages[1]["tool_calls"][0]["function"],
            json!({
                "name":"lookup","arguments":r#"{"number":42}"#
            })
        );
        assert!(req.messages[1]["tool_calls"][0]
            .get("function_call")
            .is_none());
        assert_eq!(req.messages[2]["tool_call_id"], "c1");
        assert_eq!(req.generation_extra["max_tokens"], 160);
    }

    #[test]
    fn receipt_openai_extension_keeps_error_for_full_history() {
        let body = json!([
            {"role":"user","content":"lookup"},
            {"role":"tool","tool_call_id":"t","is_error":true,"content":"failed"}
        ]);
        let messages = to_trae_messages(Some(&body)).unwrap();
        assert_eq!(messages[1]["content"][0]["text"], "[Tool error] failed");
    }

    #[test]
    fn receipt_keeps_captions_next_to_each_image() {
        let parts = json!([
            {"type":"text","text":"first"},
            {"type":"image_url","image_url":{"url":"https://example.invalid/1"}},
            {"type":"text","text":"second"},
            {"type":"image_url","image_url":{"url":"https://example.invalid/2"}}
        ]);
        let body = json!({"model":"demo","messages":[
            {"role":"user","content":"lookup"},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":parts}]}
        ]});
        let converted = from_anthropic(&body, &[]).unwrap();
        assert_eq!(converted.messages[1]["content"], parts);
        let native = to_trae_messages(Some(&json!([
            {"role":"user","content":"lookup"},
            {"role":"tool","tool_call_id":"t","content":parts}
        ]))).unwrap();
        assert_eq!(native[1]["content"], parts);
    }

    #[test]
    fn receipt_broken_image_cannot_become_text_only_success() {
        for image in [json!({"type":"image"}), json!({"type":"image_url","image_url":""}),
            json!({"type":"image","source":{"type":"url","url":" "}})] {
            let body = json!({"model":"demo","messages":[
                {"role":"user","content":"lookup"},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"t",
                    "content":[{"type":"text","text":"ok"},image]}]}
            ]});
            assert!(from_anthropic(&body, &[]).is_err());
        }
    }

    #[test]
    fn nested_tool_images_stay_with_the_result_on_both_routes() {
        use crate::relay::workbuddy;
        let body = json!({"model":"demo","messages":[
            {"role":"user","content":"lookup"},
            {"role":"assistant","content":[
                {"type":"tool_use","id":"a","name":"lookup","input":{}},
                {"type":"tool_use","id":"b","name":"lookup","input":{}}
            ]},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"b","is_error":true,"content":[
                    {"type":"text","text":"preview"},
                    {"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG}}
                ]},
                {"type":"tool_result","tool_use_id":"a","content":[
                    {"type":"image","source":{"type":"url","url":"https://example.invalid/image.png"}}
                ]},
                {"type":"text","text":"continue"}
            ]}
        ]});
        let trae = from_anthropic(&body, &[]).unwrap();
        let wb = workbuddy_from_anthropic(body, &[]).unwrap();
        for wire in [
            build_chat_body("demo", "demo", trae.messages, 1, Map::new()).0,
            workbuddy::normalize(workbuddy::chat_body("demo", wb.messages, Map::new())),
        ] {
            let messages = wire["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 5);
            assert_eq!(messages[2]["tool_call_id"], "b");
            assert_eq!(messages[2]["content"][0]["text"], "[Tool error] preview");
            assert_eq!(
                messages[2]["content"][1]["image_url"]["url"],
                format!("data:image/png;base64,{PNG}")
            );
            assert_eq!(messages[3]["tool_call_id"], "a");
            assert_eq!(
                messages[3]["content"][1]["image_url"]["url"],
                "https://example.invalid/image.png"
            );
            assert_eq!(
                messages[4]["content"],
                json!([{"type":"text","text":"continue"}])
            );
        }
    }

    #[test]
    fn mixed_user_turn_keeps_tool_result_separate_from_text_and_images() {
        let body = json!({
            "model": "test",
            "messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_1",
                 "content": [{"type": "text", "text": "result"}]},
                {"type": "text", "text": "next"},
                {"type": "image", "source": {"type": "base64", "data": PNG}}
            ]}]
        });
        let req = from_anthropic(&body, &[]).unwrap();
        assert_eq!(req.messages.len(), 2);
        assert_eq!(req.messages[0]["tool_call_id"], "call_1");
        assert_eq!(req.messages[0]["content"][0]["text"], "result");
        assert_eq!(req.messages[1]["content"][0]["text"], "next");
        assert_eq!(req.messages[1]["content"][1]["type"], "image_url");
    }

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
            let messages = to_trae_messages(body.get("messages")).expect("conversion must succeed");
            let extra = openai_gateway_extra(&body);
            let (upstream, _) = build_chat_body("test-model", "test-model", messages, 1, extra);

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
        for key in [
            "max_tokens",
            "temperature",
            "top_p",
            "stop",
            "stop_sequences",
        ] {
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
        // The catalog now has a canonical order. Every other field must still match.
        expected["tools"]
            .as_array_mut()
            .unwrap()
            .sort_by_key(|t| t["function"]["name"].as_str().unwrap().to_owned());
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
        let content = out[0]["content"]
            .as_array()
            .expect("content must be an array");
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
        let content = out[0]["content"]
            .as_array()
            .expect("content must be an array");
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
        let content = req.messages[0]["content"]
            .as_array()
            .expect("content array");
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

#[cfg(test)]
mod openai_image_tests {
    use super::*;
    use crate::relay::convert::to_trae_messages;
    use serde_json::json;

const OPENAI_TEST_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// OpenAI clients send pictures as `image_url` parts; these used to be
/// dropped by `to_gateway_content`, which only knew Anthropic `image` blocks
/// and silently deleted the screenshot on the OpenAI endpoint.
#[test]
fn openai_image_url_parts_reach_the_gateway_in_object_form() {
    let messages = json!([{
        "role": "user",
        "content": [
            {"type": "text", "text": "这张图是什么颜色？"},
            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{OPENAI_TEST_PNG}")}},
            {"type": "image_url", "image_url": format!("data:image/png;base64,{OPENAI_TEST_PNG}")}
        ]
    }]);
    let out = to_trae_messages(Some(&messages)).expect("conversion must succeed");
    let content = out[0]["content"].as_array().expect("content array");
    assert_eq!(content.len(), 3, "text plus two image parts");
    assert_eq!(content[1]["type"], json!("image_url"));
    assert_eq!(content[1]["image_url"]["url"], json!(format!("data:image/png;base64,{OPENAI_TEST_PNG}")));
    // The bare-string form is normalized to the object form the gateway takes.
    assert_eq!(content[2]["image_url"]["url"], json!(format!("data:image/png;base64,{OPENAI_TEST_PNG}")));
}

#[test]
fn openai_image_only_turn_survives_and_keeps_detail() {
    let messages = json!([{
        "role": "user",
        "content": [
            {"type": "image_url", "image_url": {"url": "https://example.com/a.png", "detail": "high"}}
        ]
    }]);
    let out = to_trae_messages(Some(&messages)).expect("conversion must succeed");
    let content = out[0]["content"].as_array().expect("content array");
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], json!("image_url"));
    assert_eq!(content[0]["image_url"]["url"], json!("https://example.com/a.png"));
    assert_eq!(content[0]["image_url"]["detail"], json!("high"));
}

#[test]
fn empty_openai_image_url_is_dropped_not_forwarded() {
    let messages = json!([{
        "role": "user",
        "content": [
            {"type": "text", "text": "hi"},
            {"type": "image_url", "image_url": {"url": ""}}
        ]
    }]);
    let out = to_trae_messages(Some(&messages)).expect("conversion must succeed");
    let content = out[0]["content"].as_array().expect("content array");
    assert_eq!(content.len(), 1, "only the text survives");
}
}
