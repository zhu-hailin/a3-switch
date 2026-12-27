//! Trae CN's native SOLO agent task transport.
//!
//! The desktop client speaks `/api/agent/v3/create_agent_task` with a sealed
//! body, registers client tools as an MCP server, and books usage under the
//! task's own `session_id`. This module owns the wire format; the gateway owns
//! HTTP and the server maps its events onto the relay's existing stream types.
//!
//! Protocol reference: MIT-licensed `magpie-community/plugins`
//! (`packages/trae/agentv3.mjs`) and the matching wire notes in
//! `iJetLi/dsh-providers-hub`. The constants below are the public desktop
//! client's transport values, not account credentials.

use aes_gcm::aead::{rand_core::RngCore, Aead, OsRng, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use axum::http::HeaderMap;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::ApiError;

pub const NATIVE_TASK_PATH: &str = "/api/agent/v3/create_agent_task";
pub const NATIVE_USAGE_PATH: &str = "/api/v1/commercial/get_session_usage";
/// The task is addressed as the base model; `__max`/`__dev` are Raw Chat wire ids.
pub const NATIVE_CLIENT_VERSION: &str = "3.4.38";
pub const NATIVE_CLIENT_VERSION_CODE: &str = "20261124";
pub const DEFAULT_NATIVE_GATEWAY: &str = "https://api5-normal.mchost.guru";
pub const NATIVE_APP_ID: &str = "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8";

// The desktop client's request sealing key, stored like the reference:
// each byte is XOR-masked before base64. This is a shared protocol constant,
// not a secret or a security boundary.
const ROOT_KEY_MASKED: &str = "aqWnNjsQ2faX20BFHGG9AYrIBU4IUnNrnFKlqksq2NM=";

#[derive(Clone, Debug)]
pub struct SealedRequest {
    pub body: String,
    pub pin: String,
    pub at: String,
    pub at_ms: String,
}

pub(super) fn reveal_root_key() -> Result<[u8; 32], ApiError> {
    let mut bytes = BASE64
        .decode(ROOT_KEY_MASKED)
        .map_err(|e| ApiError::bad_request(format!("原生客户端协议常量无效: {e}")))?;
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte ^= ((i * 37 + 11) & 0xff) as u8;
    }
    bytes
        .try_into()
        .map_err(|_| ApiError::bad_request("原生客户端密钥长度无效。"))
}

fn secret_key(salt: &[u8; 8], root: &[u8; 32]) -> [u8; 32] {
    let mut key = *root;
    for i in 0..8 {
        key[i] ^= salt[i];
    }
    key
}

fn seal_with(
    plain: &str,
    root: &[u8; 32],
    salt: &[u8; 8],
    nonce_bytes: &[u8; 12],
    at: i64,
) -> Result<SealedRequest, ApiError> {
    let key = secret_key(salt, root);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::bad_request("无法初始化请求加密。"))?;
    let at_text = at.to_string();
    let nonce = Nonce::from_slice(nonce_bytes);
    let encrypted = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plain.as_bytes(),
                aad: at_text.as_bytes(),
            },
        )
        .map_err(|_| ApiError::bad_request("无法加密原生任务请求。"))?;
    let mut packed = Vec::with_capacity(12 + encrypted.len());
    packed.extend_from_slice(nonce_bytes);
    packed.extend_from_slice(&encrypted);
    Ok(SealedRequest {
        body: BASE64.encode(packed),
        pin: hex_encode(salt),
        at: at_text,
        at_ms: at.saturating_mul(1000).to_string(),
    })
}

#[cfg(test)]
fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn unseal_with(
    sealed: &SealedRequest,
    root: &[u8; 32],
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    if sealed.pin.len() != 16 {
        return Err("invalid salt length".into());
    }
    let mut salt = [0u8; 8];
    let pin = sealed.pin.as_bytes();
    for (i, slot) in salt.iter_mut().enumerate() {
        *slot = (hex_value(pin[i * 2]).ok_or("invalid salt")? << 4)
            | hex_value(pin[i * 2 + 1]).ok_or("invalid salt")?;
    }
    let key = secret_key(&salt, root);
    let packed = BASE64.decode(&sealed.body)?;
    if packed.len() < 12 + 16 {
        return Err("sealed body is too short".into());
    }
    let (nonce, rest) = packed.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(&key)?;
    let plain = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: rest,
                aad: sealed.at.as_bytes(),
            },
        )
        .map_err(|_| "sealed body authentication failed")?;
    Ok(String::from_utf8(plain)?)
}

/// Seal one native task JSON value with fresh salt and nonce.
pub fn seal_value(value: &Value) -> Result<SealedRequest, ApiError> {
    let plain = serde_json::to_string(value)
        .map_err(|e| ApiError::bad_request(format!("无法序列化原生任务请求: {e}")))?;
    let root = reveal_root_key()?;
    let mut salt = [0u8; 8];
    let mut nonce = [0u8; 12];
    let mut rng = OsRng;
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut nonce);
    seal_with(&plain, &root, &salt, &nonce, Utc::now().timestamp())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn sha256_hex(text: &str) -> String {
    hex_encode(&Sha256::digest(text.as_bytes()))
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    hex_encode(&buf)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `chatDevice` from the captured client: the old 16-digit device/32-hex
/// machine pair is mapped to one stable 15-digit device and 64-hex machine per
/// account. A value already in the new shapes is kept.
pub fn chat_device(stored_device: &str, stored_machine: &str, uid: &str) -> (String, String) {
    let stored_device = stored_device.trim();
    let uid = uid.trim();
    let device = if is_digits(stored_device) && stored_device.len() == 15 {
        stored_device.to_string()
    } else if stored_device.is_empty() && uid.is_empty() {
        String::new()
    } else {
        let digest = sha256_hex(&format!("trae-cn-device\0{stored_device}\0{uid}"));
        let prefix = &digest[..30];
        let n = u128::from_str_radix(prefix, 16).unwrap_or(0);
        format!(
            "{:015}",
            100_000_000_000_000u128 + (n % 900_000_000_000_000u128)
        )
    };
    let stored_machine = stored_machine.trim();
    let machine = if is_hex(stored_machine, 64) {
        stored_machine.to_ascii_lowercase()
    } else {
        sha256_hex(&format!("trae-cn-machine\0{stored_machine}\0{uid}"))
    };
    (device, machine)
}

/// Stable UUID for one logical conversation. The task `session_id` is a
/// different, per-turn booking id and must not be substituted for this.
pub fn conversation_id(seed: &str) -> String {
    let h = sha256_hex(&format!("trae-agent-task-conv\0{seed}"));
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn text_blocks(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                if part.get("type").and_then(Value::as_str) == Some("text")
                    || (part.get("type").is_none() && part.get("text").is_some())
                {
                    part.get("text").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                }
            })
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Pick a stable cache lineage for a client. Explicit conversation/session
/// hints win; otherwise use the first user message, which stays fixed as a
/// conversation grows. The server never logs the returned source text.
pub fn session_seed(body: &Value, headers: &HeaderMap) -> String {
    for name in [
        "x-session-id",
        "session-id",
        "x-conversation-id",
        "conversation-id",
        "x-claude-code-session-id",
        "x-codex-session-id",
        "x-cache-key",
    ] {
        if let Some(value) = header_text(headers, name) {
            return format!("header:{value}");
        }
    }
    for name in [
        "conversation_id",
        "session_id",
        "prompt_cache_key",
        "cache_key",
    ] {
        if let Some(value) = body.get(name).and_then(Value::as_str).map(str::trim) {
            if !value.is_empty() {
                return format!("body:{value}");
            }
        }
    }
    if let Some(meta) = body.get("metadata") {
        for name in ["conversation_id", "session_id", "prompt_cache_key"] {
            if let Some(value) = meta.get(name).and_then(Value::as_str).map(str::trim) {
                if !value.is_empty() {
                    return format!("meta:{value}");
                }
            }
        }
        if let Some(user) = meta.get("user_id").and_then(Value::as_str).map(str::trim) {
            if !user.is_empty() {
                let session = user
                    .find("_session_")
                    .map(|at| &user[at + "_session_".len()..])
                    .unwrap_or(user);
                return format!("meta-user:{session}");
            }
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        let first = messages
            .iter()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
            .or_else(|| messages.first());
        if let Some(message) = first {
            let text = text_blocks(message.get("content"));
            let canonical = if text.is_empty() {
                message.to_string()
            } else {
                text
            };
            return format!(
                "lineage:{}",
                sha256_hex(&format!("a3-trea-lineage\0{canonical}"))
            );
        }
    }
    format!("fresh:{}", random_hex(16))
}

/// Image turns need resource uploads that the native task does not accept
/// inline. Keep those requests on Raw Chat.
pub fn contains_images(messages: &[Value]) -> bool {
    messages.iter().any(|message| {
        message
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks.iter().any(|b| {
                    matches!(
                        b.get("type").and_then(Value::as_str),
                        Some("image" | "image_url" | "input_image")
                    )
                })
            })
    })
}

#[derive(Clone, Debug)]
pub struct TaskInput {
    pub config_name: String,
    pub wire_name: String,
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub tool_choice: Option<String>,
    pub effort: Option<String>,
    pub max_tokens: Option<u64>,
    pub session_seed: String,
}

impl TaskInput {
    pub fn from_gateway_parts(
        config_name: &str,
        wire_name: &str,
        messages: Vec<Value>,
        extra: &Map<String, Value>,
        seed: &str,
    ) -> Self {
        Self {
            config_name: config_name.to_string(),
            wire_name: wire_name.to_string(),
            messages,
            tools: extra
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            tool_choice: extra
                .get("tool_choice")
                .and_then(Value::as_str)
                .map(str::to_string),
            effort: extra
                .get("reasoning_effort_level")
                .and_then(Value::as_str)
                .map(str::to_string),
            max_tokens: extra.get("max_tokens").and_then(Value::as_u64),
            session_seed: seed.to_string(),
        }
    }

    pub fn base_model(&self) -> &str {
        self.config_name
            .split_once("__")
            .map(|(base, _)| base)
            .unwrap_or(&self.config_name)
    }

    pub fn tool_names(&self) -> Vec<String> {
        offer_tools(&self.tools, self.tool_choice.as_deref())
            .into_iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct TaskPlan {
    pub body: Value,
    pub conversation_id: String,
    pub task_session_id: String,
}

fn normalize_schema(parameters: Option<&Value>) -> String {
    let mut schema = match parameters {
        Some(Value::String(raw)) => {
            serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({}))
        }
        Some(v @ Value::Object(_)) => v.clone(),
        _ => json!({}),
    };
    if let Some(map) = schema.as_object_mut() {
        if map.get("type").and_then(Value::as_str) != Some("object") {
            map.insert("type".into(), json!("object"));
        }
        if !map.get("properties").is_some_and(Value::is_object) {
            map.insert("properties".into(), json!({}));
        }
        schema
    } else {
        json!({"type": "object", "properties": {}})
    }
    .to_string()
}

fn offer_tools(tools: &[Value], choice: Option<&str>) -> Vec<Value> {
    let choice = choice.unwrap_or("").trim();
    if choice == "none" {
        return Vec::new();
    }
    let only = if !matches!(choice, "" | "auto" | "required" | "any") {
        Some(choice)
    } else {
        None
    };
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for tool in tools {
        let func = tool.get("function").unwrap_or(tool);
        let Some(name) = func.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() || seen.contains(name) || only.is_some_and(|wanted| wanted != name) {
            continue;
        }
        seen.insert(name.to_string());
        let schema = normalize_schema(func.get("parameters"));
        out.push(json!({
            "name": name,
            "full_label": format!("client_{name}"),
            "description": func.get("description").and_then(Value::as_str).unwrap_or(""),
            "input_schema": schema,
        }));
    }
    out
}

#[derive(Debug, Default)]
struct FlatTask {
    prompt: String,
    system: String,
}

fn flatten_task(messages: &[Value]) -> Option<FlatTask> {
    if messages.is_empty() {
        return None;
    }
    let mut leading_system = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let role = messages[index]
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("");
        if role != "system" && role != "developer" {
            break;
        }
        let text = text_blocks(messages[index].get("content"))
            .trim()
            .to_string();
        if !text.is_empty() {
            leading_system.push(text);
        }
        index += 1;
    }
    let mut names = std::collections::BTreeMap::new();
    for message in messages {
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                let function = call.get("function").or_else(|| call.get("function_call"));
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !id.is_empty() && !name.is_empty() {
                    names.insert(id.to_string(), name.to_string());
                }
            }
        }
    }
    let mut blocks = Vec::new();
    for message in &messages[index..] {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let text = text_blocks(message.get("content")).trim().to_string();
        match role.as_str() {
            "system" | "developer" => {
                if !text.is_empty() {
                    // A contextual reminder belongs at its historical position.
                    // Moving updated reminders to the front invalidates the prefix.
                    blocks.push(format!("System: {text}"));
                }
            }
            "user" => blocks.push(format!("User: {text}")),
            "assistant" => {
                let mut out = if text.is_empty() {
                    "Assistant:".to_string()
                } else {
                    format!("Assistant: {text}")
                };
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let function = call.get("function").or_else(|| call.get("function_call"));
                        let name = function
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .or_else(|| call.get("name").and_then(Value::as_str))
                            .unwrap_or("")
                            .trim();
                        let args = function
                            .and_then(|f| f.get("arguments"))
                            .or_else(|| call.get("function_call").and_then(|f| f.get("arguments")))
                            .map(|a| match a {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default();
                        let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                        out.push_str(&format!(
                            "\n[Assistant called tool {name} (call_id={id}) with arguments: {args}]"
                        ));
                    }
                }
                blocks.push(out);
            }
            "tool" | "function" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let name = message
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .or_else(|| names.get(id).cloned())
                    .unwrap_or_default();
                let label = if name.is_empty() {
                    format!("call_id={id}")
                } else {
                    format!("call_id={id}, name={name}")
                };
                blocks.push(format!("Tool result ({label}):\n{text}"));
            }
            _ => {
                if !text.is_empty() {
                    blocks.push(format!("{role}: {text}"));
                }
            }
        }
    }
    if blocks.is_empty() {
        return None;
    }
    Some(FlatTask {
        prompt: blocks.join("\n\n"),
        system: leading_system.join("\n\n"),
    })
}

fn tool_note(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    format!(
        "Available tools: {}.\nOnly these can be run in this conversation. Call one through run_mcp, with server_name \"client\" and tool_name exactly as written here. A call to any other name fails, even if an earlier turn made one.",
        names.join(", ")
    )
}

fn budget_note(max_tokens: Option<u64>) -> String {
    match max_tokens {
        Some(n) if n > 0 => format!(
            "[System] Keep your final answer concise (target output budget: ~{n} tokens) unless the user explicitly asks for more detail."
        ),
        _ => String::new(),
    }
}

fn render_variables(
    model: &str,
    prompt: &str,
    system: &str,
    device_id: &str,
    now: DateTime<Utc>,
) -> Value {
    // Asia/Shanghai has no daylight saving; a fixed offset avoids a tzdb dependency.
    let local = now + chrono::Duration::hours(8);
    let date = format!(
        "{:04}-{:02}-{:02}",
        local.year(),
        local.month(),
        local.day()
    );
    let stamp = format!(
        "{:04}{:02}{:02} {:02}:{:02}:{:02}, {}",
        local.year(),
        local.month(),
        local.day(),
        local.hour(),
        local.minute(),
        local.second(),
        local.format("%A")
    );
    json!({
        "agent_name": "Agent", "agent_type": "solo_agent", "is_solo_mode": true,
        "is_in_chat_mode": false, "is_in_plan_v2": true, "finish_tool_name": "finish",
        "response_can_be_text": true, "native_function_call": true, "is_auto_mode": false,
        "powered_by": model, "date": date, "current_time": stamp,
        "user_timezone": "Asia/Shanghai", "workspace_folder": "", "workspace_folders": "",
        "workspace_rule": "", "global_rule": "", "left_turns": null,
        "enable_multi_agent_reader": false, "sub_agents": null, "parent_agent_instruction": null,
        "user_auto_run_prompt": null, "custom_agent_prompt": if system.is_empty() { Value::Null } else { json!(system) },
        "system_type": "Windows", "locale": "zh-cn", "language_settings": "zh-cn",
        "environment_context": "", "os_version": "Windows 11 Pro", "available_commands": null,
        "actived_environments": "", "supported_environments": "", "init_env_enabled": "true",
        "has_terminal_info": true, "max_terminals_count": 5, "available_terminals_count": 0,
        "available_terminals": "<available_terminal>\nNo available terminals. Running command will automatically create a new terminal.\n</available_terminal>",
        "terminal_shell_type": "powershell7+", "memory_info": null,
        "project_chat_memory_folder": "", "chat_memory_folder": "",
        "project_id_for_chat_memory": "", "enable_chat_memory_with_history": false,
        "enable_todo_list": true, "empty_todo_list": true, "current_filename": "",
        "brand": "Trae", "hash_workspace": false, "hash_code": 0, "hash_file": 0,
        "hash_folder": 0, "is_command": false, "identifier": "", "is_inline_chat": false,
        "badge_clickable": true, "workspace_path": "", "file_path": null,
        "is_workspace_folder_changed": false, "is_worktree": false, "home_dir": "",
        "unique_user_id": device_id, "workspace_id": "", "user_data_dir": "",
        "skills_dir": null, "vm_session_base_dir": null, "work_dir": null, "upload_dir": null,
        "design_libraries_dir": null, "enable_terminal_tool": null, "enable_plan_mode": null,
        "language": "", "raw_input": prompt, "input": prompt, "doc_type": "",
        "sandbox_mode_enabled": "true", "sandbox_filesystem_config": "",
        "sandbox_network_config": null, "ralph_loop_context": null,
        "is_scheduled_task": null
    })
}

/// Build one native task. `token` is placed only in the encrypted body's
/// `extra.auth_token`, as the captured client does. Tool instructions and the
/// budget note live in the stable leading instructions, never the growing tail:
/// this keeps the previous turn's rendered prompt a byte prefix of the next.
pub fn build_task(
    input: &TaskInput,
    token: &str,
    uid: &str,
    stored_device: &str,
    now: DateTime<Utc>,
) -> Result<TaskPlan, ApiError> {
    let flat = flatten_task(&input.messages)
        .ok_or_else(|| ApiError::bad_request("原生任务没有可发送的消息内容。"))?;
    let model = input.base_model();
    let offered = offer_tools(&input.tools, input.tool_choice.as_deref());
    let names: Vec<String> = offered
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let (device, _) = chat_device(stored_device, "", uid);
    let mut instructions = vec![flat.system];
    instructions.push(tool_note(&names));
    instructions.push(budget_note(input.max_tokens));
    let instructions = instructions
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let prompt = flat.prompt;
    let conversation = conversation_id(&input.session_seed);
    let session = random_hex(12);
    let input_id = random_hex(12);
    let query_value = json!([{"type": "text", "data": {"content": prompt}}]);
    let query = serde_json::to_string(&query_value).unwrap_or_default();
    let tools_map = if offered.is_empty() {
        json!({})
    } else {
        json!({"client": names})
    };
    let mcp_tools = if offered.is_empty() {
        json!([])
    } else {
        json!([{"server_name": "client", "defer_loading_server_name": "client", "tools": offered}])
    };
    let rules = if instructions.is_empty() {
        json!([])
    } else {
        json!([{"file_path": "SYSTEM_INSTRUCTIONS.md", "content": instructions, "rule_type": "always_apply"}])
    };
    let variables = render_variables(model, &prompt, &instructions, &device, now);
    let mut body = json!({
        "agent_id": null, "tunnel_id": null, "is_custom_model": false, "provider": "",
        "conversation_id": conversation, "session_id": session,
        "user_id": uid, "device_id": device,
        "ide_version": NATIVE_CLIENT_VERSION, "plugin_channel": "stable_cn",
        "agent_type": "solo_agent", "function": "solo_agent",
        "config_name": model, "model_name": model, "config_source": 1,
        "agent_version": "v3", "mode_type": 2, "is_solo_mode": true,
        "session_type": "side_chat", "permission_profile_id": "auto_approval",
        "extra": {"auth_token": token, "user_scope": "marscode"},
        "query": query,
        "user_input": {
            "id": input_id,
            "messages": [{"type": "text", "text_content": prompt}],
            "query": query,
        },
        "history_id_list": [], "missing_history": null, "available_tool_list": [],
        "mcp_tool_list": mcp_tools, "mcp_tool_name": tools_map,
        "render_context": {"variables": variables.to_string(), "references": {}},
        "request_seq": 1, "queue_id": null, "custom_agent_list": [],
        "custom_subagent_info": {},
        "extra_config": {
            "disable_parallel_agent": true, "enable_todo_list": true,
            "enable_core_memory": false, "enable_ask_user_question_tool_user_config": true,
            "enable_init_command_user_config": false, "enable_chat_memory_user_config": false,
            "enable_cloud_memory_client_config": false, "disable_exit_plan_mode_tool": true,
            "visible_session_ids": null, "hooks_configured": false,
        },
        "skill_list": [], "skill_list_changed": false, "access_type": 0,
        "is_remote_req": false, "mcp_folder_base_path": "",
        "enable_decouple_model_extra_config": true, "history_message_limit": 600,
        "raw_rules": rules,
    });
    if let Some(effort) = input.effort.as_deref().filter(|v| !v.trim().is_empty()) {
        body["reasoning_effort_level"] = json!(effort.trim());
    }
    if let Some(max_tokens) = input.max_tokens.filter(|n| *n > 0) {
        body["max_tokens"] = json!(max_tokens);
    }
    Ok(TaskPlan {
        body,
        conversation_id: conversation,
        task_session_id: session,
    })
}

/// Desktop `create_agent_task` request headers.
pub fn native_headers(
    token: &str,
    uid: &str,
    stored_device: &str,
    stored_machine: &str,
    sealed: &SealedRequest,
) -> Vec<(String, String)> {
    let (device, machine) = chat_device(stored_device, stored_machine, uid);
    let trace = random_hex(16);
    let span = random_hex(8);
    vec![
        ("Content-Type".into(), "application/json".into()),
        ("Accept".into(), "text/event-stream".into()),
        ("User-Agent".into(), "TraeClient/TTNet".into()),
        ("Authorization".into(), format!("Cloud-IDE-JWT {token}")),
        ("X-Cloudide-Token".into(), token.into()),
        ("X-Ide-Token".into(), token.into()),
        ("X-Uid".into(), uid.into()),
        ("X-App-Id".into(), NATIVE_APP_ID.into()),
        ("App-Version".into(), NATIVE_CLIENT_VERSION.into()),
        ("X-App-Version".into(), NATIVE_CLIENT_VERSION.into()),
        ("X-Ide-Version".into(), NATIVE_CLIENT_VERSION.into()),
        (
            "X-Ide-Version-Code".into(),
            NATIVE_CLIENT_VERSION_CODE.into(),
        ),
        (
            "X-App-Version-Code".into(),
            NATIVE_CLIENT_VERSION_CODE.into(),
        ),
        ("X-Ide-Version-Type".into(), "stable".into()),
        ("X-Plugin-Channel".into(), "stable_cn".into()),
        ("Package-Type".into(), "stable_cn".into()),
        ("X-Device-Id".into(), device),
        ("X-Machine-Id".into(), machine),
        ("X-Device-Type".into(), "windows".into()),
        ("X-Device-Cpu".into(), "Intel".into()),
        ("X-OS-Version".into(), "Windows 11 Pro".into()),
        ("X-Device-Brand".into(), "All%20Series".into()),
        ("Request-Traffic-Type".into(), "prod".into()),
        ("X-User-Region".into(), "CN".into()),
        ("X-Harness".into(), "1".into()),
        ("X-Bridge-Transport".into(), "aha".into()),
        ("X-Agent-Host-Type".into(), "0".into()),
        ("X-Lgw-Req-Sdk-Type".into(), "3".into()),
        // Trae CN's agent gate rejects create_agent_task with HTTP 403
        // `4011 access_rejected [U002]` unless both SDK trace headers are present.
        ("X-Helios".into(), format!("1:{trace}:{span}")),
        ("X-Medusa".into(), format!("m{span}")),
        ("X-Custom-Trace-Id".into(), trace.clone()),
        ("Traceparent".into(), format!("00-{trace}-{span}-01")),
        ("X-Flow-Traceparent".into(), format!("04-{trace}-{span}-01")),
        (
            "X-Request-Id".into(),
            format!("req_{}", uuid::Uuid::new_v4()),
        ),
        ("X-Trae-Request-Id".into(), uuid::Uuid::new_v4().to_string()),
        ("X-Request-Pin".into(), sealed.pin.clone()),
        ("X-Requested-At".into(), sealed.at.clone()),
        ("X-Requested-At-Ms".into(), sealed.at_ms.clone()),
    ]
}

fn value_num(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn first_num(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| value_num(value.get(*k)))
}

fn first_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    first_num(value, keys).and_then(|n| (n >= 0.0).then_some(n.round() as u64))
}

/// Recover the task's booking session from task lifecycle events. It is not
/// necessarily the request's `session_id`.
pub fn event_task_session(data: &Value) -> Option<String> {
    for container in [
        Some(data),
        data.get("data"),
        data.get("task"),
        data.get("result"),
    ] {
        let Some(value) = container else { continue };
        for key in ["session_id", "task_session_id"] {
            if let Some(s) = value.get(key).and_then(Value::as_str).map(str::trim) {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

pub fn error_message(data: &Value) -> String {
    let nested = data.get("error").filter(|v| v.is_object());
    let text = data
        .get("message")
        .or_else(|| data.get("msg"))
        .and_then(Value::as_str)
        .or_else(|| {
            nested
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
        })
        .or_else(|| data.as_str())
        .unwrap_or("Trae 原生任务返回错误");
    let code = data
        .get("code")
        .or_else(|| nested.and_then(|e| e.get("code")));
    match code {
        Some(c) if !c.is_null() => format!(
            "{text} (code={})",
            c.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| c.to_string())
        ),
        _ => text.to_string(),
    }
}

/// Normalize one `token_usage` sample. Counts are optional: absent cache
/// counters mean unknown, not a confirmed zero read.
pub fn normalize_usage(raw: &Value) -> Option<Value> {
    if !raw.is_object() {
        return None;
    }
    let prompt = first_u64(
        raw,
        &[
            "prompt_tokens",
            "input_tokens",
            "promptTokens",
            "inputTokens",
        ],
    )?;
    let completion = first_u64(
        raw,
        &[
            "completion_tokens",
            "output_tokens",
            "completionTokens",
            "outputTokens",
        ],
    )
    .unwrap_or(0);
    let total = first_u64(raw, &["total_tokens", "totalTokens"])
        .unwrap_or(prompt.saturating_add(completion));
    let mut out = Map::new();
    out.insert("prompt_tokens".into(), json!(prompt));
    out.insert("completion_tokens".into(), json!(completion));
    out.insert("total_tokens".into(), json!(total));
    let mut read: Option<u64> = None;
    for (container, key) in [
        (raw.get("prompt_tokens_details"), "cached_tokens"),
        (raw.get("input_tokens_details"), "cached_tokens"),
    ] {
        if let Some(v) = container.and_then(|v| first_u64(v, &[key])) {
            read = Some(read.unwrap_or(0).max(v));
        }
    }
    for key in [
        "prompt_cache_hit_tokens",
        "cached_tokens",
        "cache_read_input_tokens",
        "cacheReadInputTokens",
    ] {
        if let Some(v) = first_u64(raw, &[key]) {
            read = Some(read.unwrap_or(0).max(v));
        }
    }
    if let Some(v) = read {
        out.insert("cache_read_input_tokens".into(), json!(v));
    }
    let write = first_u64(
        raw,
        &["cache_creation_input_tokens", "cache_write_input_tokens"],
    );
    if let Some(v) = write {
        out.insert("cache_creation_input_tokens".into(), json!(v));
    }
    let mut thought = first_u64(raw, &["reasoning_tokens"]);
    if let Some(details) = raw.get("completion_tokens_details") {
        if let Some(v) = first_u64(details, &["reasoning_tokens"]) {
            thought = Some(thought.unwrap_or(0).max(v));
        }
    }
    if let Some(v) = thought {
        out.insert("reasoning_tokens".into(), json!(v));
    }
    Some(Value::Object(out))
}

/// A native turn can make several model calls. The first prompt is the turn's
/// prompt; completion and reasoning counts are summed across distinct calls.
pub fn combine_native_usage(samples: &[Value]) -> Option<Value> {
    let each: Vec<&Value> = samples
        .iter()
        .enumerate()
        .filter(|(i, sample)| {
            let next = samples.get(i + 1).and_then(|v| v.get("prompt_tokens"));
            sample.get("prompt_tokens") != next
        })
        .map(|(_, sample)| sample)
        .collect();
    if each.is_empty() {
        return None;
    }
    if each.len() == 1 {
        return Some(each[0].clone());
    }
    let mut out = each[0].as_object()?.clone();
    let sum = |key: &str| -> u64 {
        each.iter()
            .filter_map(|u| u.get(key).and_then(Value::as_u64))
            .sum()
    };
    let completion = sum("completion_tokens");
    let thought = sum("reasoning_tokens");
    let prompt = out
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    out.insert("completion_tokens".into(), json!(completion));
    out.insert(
        "total_tokens".into(),
        json!(prompt.saturating_add(completion)),
    );
    if thought > 0 {
        out.insert("reasoning_tokens".into(), json!(thought));
    } else {
        out.remove("reasoning_tokens");
    }
    if let Some(read) = each
        .iter()
        .filter_map(|u| u.get("cache_read_input_tokens").and_then(Value::as_u64))
        .max()
    {
        out.insert("cache_read_input_tokens".into(), json!(read.min(prompt)));
    }
    Some(Value::Object(out))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionUsage {
    pub credits: Option<f64>,
    pub cache_read: Option<u64>,
    pub input: Option<u64>,
    pub output: Option<u64>,
}

/// Parse a commercial `get_session_usage` answer. `None` means the record is
/// not written yet (or carries no recognised settled fields), so polling must
/// continue. This is not the same as a confirmed zero read.
pub fn parse_session_usage(payload: &Value) -> Option<SessionUsage> {
    let data = payload
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(payload);
    if let Some(code) = data.get("code").or_else(|| payload.get("code")) {
        let ok = code.as_i64() == Some(0) || code.as_str().map(str::trim) == Some("0");
        if !ok {
            return None;
        }
    }
    let bill = data
        .get("user_usage_group_by_session")
        .or_else(|| data.get("userUsageGroupBySession"))
        .unwrap_or(data);
    let info = bill
        .get("extra_info")
        .or_else(|| bill.get("extraInfo"))
        .unwrap_or(&Value::Null);
    let credits = match bill
        .get("credits_by_source")
        .or_else(|| bill.get("creditsBySource"))
    {
        Some(Value::Object(sources)) => {
            let vals: Vec<f64> = sources
                .values()
                .filter_map(|v| value_num(Some(v)).filter(|n| *n >= 0.0))
                .collect();
            if vals.is_empty() {
                None
            } else {
                Some(vals.into_iter().sum())
            }
        }
        _ => None,
    }
    .or_else(|| {
        first_num(
            bill,
            &[
                "credits_float",
                "creditsFloat",
                "credits_consumed",
                "consumed_credits",
                "credit_cost",
                "credits_cost",
                "amount_float",
                "amountFloat",
                "credits",
            ],
        )
        .filter(|n| *n >= 0.0)
    });
    let cache_read = first_u64(info, &["cache_read_token", "cacheReadToken"]);
    let input = first_u64(info, &["input_token", "inputToken"]);
    let output = first_u64(info, &["output_token", "outputToken"]);
    let usage = SessionUsage {
        credits,
        cache_read,
        input,
        output,
    };
    let has_any = usage.credits.unwrap_or(0.0) > 0.0
        || usage.cache_read.unwrap_or(0) > 0
        || usage.input.unwrap_or(0) > 0
        || usage.output.unwrap_or(0) > 0
        || usage.credits.is_some()
        || usage.cache_read.is_some();
    has_any.then_some(usage)
}

// --- tool-call fragments delivered at the end of a native turn ------------

#[derive(Default)]
struct ArgAccum {
    text: String,
    raw: Option<Value>,
    is_text: bool,
}

fn merge_arguments(pieces: &[Value]) -> Map<String, Value> {
    let mut keys: Vec<(String, ArgAccum)> = Vec::new();
    for piece in pieces {
        let owned;
        let object = match piece {
            Value::Object(_) => piece,
            Value::String(text) => match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(obj)) => {
                    owned = Value::Object(obj);
                    &owned
                }
                _ => continue,
            },
            _ => continue,
        };
        let Some(obj) = object.as_object() else {
            continue;
        };
        for (key, value) in obj {
            let pos = match keys.iter().position(|(k, _)| k == key) {
                Some(pos) => pos,
                None => {
                    keys.push((key.clone(), ArgAccum::default()));
                    keys.len() - 1
                }
            };
            let acc = &mut keys[pos].1;
            if let Value::String(s) = value {
                if s.is_empty() {
                    continue;
                }
                acc.is_text = true;
                if !acc.text.is_empty() && s.starts_with(&acc.text) {
                    acc.text = s.clone();
                } else {
                    acc.text.push_str(s);
                }
            } else {
                acc.raw = Some(value.clone());
            }
        }
    }
    let mut out = Map::new();
    for (key, acc) in keys {
        if acc.is_text {
            out.insert(key, Value::String(acc.text));
        } else if let Some(raw) = acc.raw {
            out.insert(key, raw);
        }
    }
    out
}

pub struct NativeCall {
    pub id: String,
    pub name: String,
    pub pieces: Vec<Value>,
}

fn plain_name(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '_' | '-' | '.' | ' ') && !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Unwrap `run_mcp` to the declared client tool, including its complete
/// argument object. Unknown names pass through so a mismatch is visible.
pub fn unwrap_call(name: &str, args: &Map<String, Value>, declared: &[String]) -> (String, Value) {
    if name != "run_mcp" {
        return (name.to_string(), Value::Object(args.clone()));
    }
    let mut inner = args
        .get("tool_name")
        .or_else(|| args.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if inner.is_empty() {
        return (name.to_string(), Value::Object(args.clone()));
    }
    if !declared.iter().any(|d| d == &inner) {
        if let Some(stripped) = inner.strip_prefix("client_") {
            if declared.iter().any(|d| d == stripped) {
                inner = stripped.to_string();
            }
        }
    }
    let raw_args = args.get("args").or_else(|| args.get("arguments")).cloned();
    let value = match raw_args {
        Some(Value::String(text)) => {
            serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({"arguments": text}))
        }
        Some(other) => other,
        None => json!({}),
    };
    let canonical = declared
        .iter()
        .find(|d| plain_name(d) == plain_name(&inner))
        .cloned()
        .unwrap_or(inner);
    let args = match value {
        Value::Object(obj) => Value::Object(obj),
        _ => json!({}),
    };
    (canonical, args)
}

/// Finish pending native tool calls into `{id,name,arguments}` records.
pub fn finish_calls(calls: Vec<NativeCall>, declared: &[String]) -> Vec<Value> {
    calls
        .into_iter()
        .filter(|c| !c.name.trim().is_empty())
        .map(|call| {
            let merged = merge_arguments(&call.pieces);
            let (name, args) = unwrap_call(call.name.trim(), &merged, declared);
            json!({
                "id": if call.id.is_empty() { format!("call_{}", random_hex(12)) } else { call.id },
                "name": name,
                "arguments": args.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task_input(messages: Vec<Value>, tools: Vec<Value>) -> TaskInput {
        TaskInput {
            config_name: "deepseek-v4.1-flash-1214".into(),
            wire_name: "deepseek-v4.1-flash-1214__max".into(),
            messages,
            tools,
            tool_choice: Some("auto".into()),
            effort: Some("high".into()),
            max_tokens: Some(64),
            session_seed: "a3-test-session".into(),
        }
    }

    fn conversation() -> Vec<Value> {
        vec![
            json!({"role":"system","content":[{"type":"text","text":"stable system"}]}),
            json!({"role":"user","content":[{"type":"text","text":"Hello"}]}),
        ]
    }

    #[test]
    fn seal_matches_the_independent_javascript_reference_vector() {
        let root = reveal_root_key().unwrap();
        assert_eq!(
            hex_encode(&root),
            "6195f24ca4d430f8a4833de7db8dac37d148a084e7464a351ffa68585c16b955"
        );
        let sealed = seal_with(
            r#"{"probe":"a3"}"#,
            &root,
            &[1, 2, 3, 4, 5, 6, 7, 8],
            &[
                0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c,
            ],
            1766817600,
        )
        .unwrap();
        assert_eq!(sealed.pin, "0102030405060708");
        assert_eq!(sealed.at, "1766817600");
        assert_eq!(sealed.at_ms, "1766817600000");
        assert_eq!(
            sealed.body,
            "ERITFBUWFxgZGhscgo1Fo4S7oZMTPf16W0gzegIjoJ+0tnVJTChz/Pix"
        );
        assert_eq!(unseal_with(&sealed, &root).unwrap(), r#"{"probe":"a3"}"#);
        let tampered = SealedRequest {
            at: "1766817601".into(),
            ..sealed.clone()
        };
        assert!(unseal_with(&tampered, &root).is_err());
        let changed = SealedRequest {
            body: sealed.body.replacen('E', "A", 1),
            ..sealed
        };
        assert!(unseal_with(&changed, &root).is_err());
    }

    #[test]
    fn seal_uses_fresh_random_values_and_round_trips_unicode() {
        let a = seal_value(&json!({"messages": "你好 Trae", "n": 42})).unwrap();
        let b = seal_value(&json!({"messages": "你好 Trae", "n": 42})).unwrap();
        assert_ne!(a.pin, b.pin);
        assert_ne!(a.body, b.body);
        let root = reveal_root_key().unwrap();
        let plain: Value = serde_json::from_str(&unseal_with(&a, &root).unwrap()).unwrap();
        assert_eq!(plain["messages"], "你好 Trae");
        assert_eq!(plain["n"], 42);
    }

    #[test]
    fn device_ids_are_stable_and_legal_shapes() {
        let old = "0123456789abcdef0123456789abcdef";
        let (device, machine) = chat_device("1234567890123456", old, "alice");
        assert_eq!(device.len(), 15);
        assert!(device.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(machine.len(), 64);
        assert!(machine.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            (device.clone(), machine.clone()),
            chat_device("1234567890123456", old, "alice")
        );
        assert_ne!(device, chat_device("1234567890123456", old, "bob").0);
        assert_eq!(
            chat_device("123456789012345", "ignored", "u"),
            (
                "123456789012345".into(),
                sha256_hex("trae-cn-machine\0ignored\0u")
            )
        );
        let (_, existing_machine) = chat_device("123456789012345", &"a".repeat(64), "u");
        assert_eq!(existing_machine, "a".repeat(64));
    }

    #[test]
    fn session_seeds_follow_explicit_hints_and_first_user_message() {
        let mut headers = HeaderMap::new();
        headers.insert("x-session-id", "conv-1".parse().unwrap());
        let body = json!({"metadata": {"user_id": "user_abc_account_x_session_ignored"}, "messages": conversation()});
        assert_eq!(session_seed(&body, &headers), "header:conv-1");
        headers.remove("x-session-id");
        assert_eq!(session_seed(&body, &headers), "meta-user:ignored");
        let a = json!({"messages":[{"role":"user","content":"first question"}]});
        let b = json!({"messages":[{"role":"user","content":[{"type":"text","text":"first question"}]}]});
        let c = json!({"messages":[{"role":"user","content":[{"type":"text","text":"first question"}]},{"role":"assistant","content":"answer"}]});
        let empty = HeaderMap::new();
        assert_eq!(session_seed(&a, &empty), session_seed(&b, &empty));
        assert_eq!(session_seed(&a, &empty), session_seed(&c, &empty));
        assert_ne!(
            session_seed(&a, &empty),
            session_seed(
                &json!({"messages":[{"role":"user","content":"other"}]}),
                &empty
            )
        );
        assert_eq!(conversation_id(&session_seed(&a, &empty)).len(), 36);
    }

    #[test]
    fn task_body_uses_base_model_and_registers_client_tools_as_a_map() {
        let tools = vec![
            json!({"type":"function","function":{"name":"ReadFile","description":"Read","parameters":"{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"}}}"}}),
        ];
        let input = task_input(conversation(), tools);
        let plan = build_task(
            &input,
            "test-token",
            "uid-1",
            "1234567890123456",
            Utc::now(),
        )
        .unwrap();
        let b = &plan.body;
        assert_eq!(b["config_name"], "deepseek-v4.1-flash-1214");
        assert_eq!(b["model_name"], "deepseek-v4.1-flash-1214");
        assert_ne!(b["model_name"], input.wire_name);
        assert_eq!(b["agent_type"], "solo_agent");
        assert_eq!(b["function"], "solo_agent");
        assert_eq!(b["session_id"], plan.task_session_id);
        assert_eq!(b["session_id"].as_str().unwrap().len(), 24);
        assert_eq!(b["conversation_id"], plan.conversation_id);
        assert_eq!(b["reasoning_effort_level"], "high");
        assert_eq!(b["mcp_tool_name"]["client"], json!(["ReadFile"]));
        let upstream = &b["mcp_tool_list"][0]["tools"][0];
        assert_eq!(upstream["full_label"], "client_ReadFile");
        let schema: Value =
            serde_json::from_str(upstream["input_schema"].as_str().unwrap()).unwrap();
        assert_eq!(schema["type"], "object");
        assert!(schema["properties"]["path"].is_object());
        assert_eq!(b["raw_rules"][0]["rule_type"], "always_apply");
        let rule = b["raw_rules"][0]["content"].as_str().unwrap();
        assert!(rule.contains("stable system"));
        assert!(rule.contains("run_mcp"));
        let prompt = b["user_input"]["messages"][0]["text_content"]
            .as_str()
            .unwrap();
        assert_eq!(prompt, "User: Hello");
        assert_eq!(b["user_input"]["query"], b["query"]);
        let vars: Value =
            serde_json::from_str(b["render_context"]["variables"].as_str().unwrap()).unwrap();
        assert_eq!(vars["unique_user_id"].as_str().unwrap().len(), 15);
        assert_eq!(vars["raw_input"], prompt);
        assert_eq!(b["extra"]["auth_token"], "test-token");
        let sealed = seal_value(&plan.body).unwrap();
        assert!(BASE64.decode(&sealed.body).is_ok());
    }

    #[test]
    fn task_schema_handles_empty_missing_properties_and_tool_choice() {
        let tools = vec![
            json!({"type":"function","function":{"name":"b","parameters":{"type":"string"}}}),
            json!({"type":"function","function":{"name":"a","parameters":{"properties":{"x":{"type":"integer"}}}}}),
            json!({"type":"function","function":{"name":"b","parameters":{}}}),
        ];
        let mut input = task_input(conversation(), tools);
        let plan = build_task(&input, "t", "u", "d", Utc::now()).unwrap();
        assert_eq!(plan.body["mcp_tool_name"]["client"], json!(["b", "a"]));
        for tool in plan.body["mcp_tool_list"][0]["tools"].as_array().unwrap() {
            let schema: Value =
                serde_json::from_str(tool["input_schema"].as_str().unwrap()).unwrap();
            assert_eq!(schema["type"], "object");
            assert!(schema["properties"].is_object());
        }
        input.tool_choice = Some("none".into());
        let none = build_task(&input, "t", "u", "d", Utc::now()).unwrap();
        assert_eq!(none.body["mcp_tool_list"], json!([]));
        assert_eq!(none.body["mcp_tool_name"], json!({}));
        input.tool_choice = Some("a".into());
        let one = build_task(&input, "t", "u", "d", Utc::now()).unwrap();
        assert_eq!(one.body["mcp_tool_name"]["client"], json!(["a"]));
    }

    #[test]
    fn appended_history_keeps_the_exact_rendered_prompt_and_conversation() {
        let mut history = conversation();
        let tools = vec![
            json!({"type":"function","function":{"name":"ping","description":"P","parameters":{"type":"object","properties":{}}}}),
        ];
        let mut input = task_input(history.clone(), tools.clone());
        let now = Utc::now();
        let a = build_task(&input, "t", "uid", "d", now).unwrap();
        let p1 = a.body["user_input"]["messages"][0]["text_content"]
            .as_str()
            .unwrap()
            .to_string();
        history.push(json!({"role":"assistant","content":[{"type":"text","text":"Calling ping"}],"tool_calls":[{"id":"c1","type":"function","function_call":{"name":"ping","arguments":"{\"x\":1}"}}]}));
        history.push(
            json!({"role":"tool","tool_call_id":"c1","content":[{"type":"text","text":"pong"}]}),
        );
        history.push(
            json!({"role":"system","content":[{"type":"text","text":"remaining budget: 100"}]}),
        );
        history.push(json!({"role":"user","content":[{"type":"text","text":"Now summarize."}]}));
        input.messages = history;
        let b = build_task(&input, "different-per-request-token", "uid", "d", now).unwrap();
        let p2 = b.body["user_input"]["messages"][0]["text_content"]
            .as_str()
            .unwrap();
        assert!(
            p2.starts_with(&p1),
            "previous rendered prompt must be a byte prefix: {p1:?} vs {p2:?}"
        );
        assert!(p2.contains("Assistant called tool ping (call_id=c1) with arguments: {\"x\":1}"));
        assert!(p2.contains("Tool result (call_id=c1, name=ping):\npong"));
        let reminder_at = p2.find("System: remaining budget: 100").unwrap();
        assert!(
            reminder_at > p2.find("pong").unwrap()
                && reminder_at < p2.find("Now summarize.").unwrap()
        );
        assert_eq!(a.conversation_id, b.conversation_id);
        assert_ne!(a.task_session_id, b.task_session_id);
        assert_eq!(
            a.body["raw_rules"][0]["content"],
            b.body["raw_rules"][0]["content"]
        );
        assert_eq!(a.body["mcp_tool_list"], b.body["mcp_tool_list"]);
    }

    #[test]
    fn native_calls_unwrap_run_mcp_and_merge_argument_pieces() {
        let declared = vec!["ReadFile".to_string(), "WriteFile".to_string()];
        let calls = vec![
            NativeCall {
                id: "c1".into(),
                name: "run_mcp".into(),
                pieces: vec![
                    json!({"tool_name":"client_ReadFile","args":{"path":"C:\\"},"n":1}),
                    json!({"args":{"path":"C:\\work\\a.txt"},"n":1}),
                ],
            },
            NativeCall {
                id: "".into(),
                name: "run_mcp".into(),
                pieces: vec![json!(
                    r#"{"tool_name":"read_file","args":"{\"path\":\"x\"}"}"#
                )],
            },
            NativeCall {
                id: "c3".into(),
                name: "other_tool".into(),
                pieces: vec![json!({"a":1}), json!({"a":2})],
            },
        ];
        let out = finish_calls(calls, &declared);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["id"], "c1");
        assert_eq!(out[0]["name"], "ReadFile");
        let args: Value = serde_json::from_str(out[0]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["path"], "C:\\work\\a.txt");
        // `n` is the sibling of run_mcp's inner `args`, not a tool argument.
        assert_eq!(args["n"], Value::Null);
        assert_eq!(out[1]["name"], "ReadFile");
        let args: Value = serde_json::from_str(out[1]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["path"], "x");
        assert!(out[1]["id"].as_str().unwrap().starts_with("call_"));
        assert_eq!(out[2]["name"], "other_tool");
        let args: Value = serde_json::from_str(out[2]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["a"], 2);
    }

    #[test]
    fn usage_normalizes_aliases_and_combines_multi_call_turns() {
        let first = normalize_usage(&json!({"prompt_tokens":1000,"completion_tokens":200,"cache_read_input_tokens":900,"reasoning_tokens":150})).unwrap();
        assert_eq!(first["cache_read_input_tokens"], 900);
        let second = normalize_usage(&json!({"prompt_tokens":1210,"completion_tokens":50,"cache_read_input_tokens":1200,"completion_tokens_details":{"reasoning_tokens":10}})).unwrap();
        let combined = combine_native_usage(&[first.clone(), second.clone(), second]).unwrap();
        assert_eq!(combined["prompt_tokens"], 1000);
        assert_eq!(combined["completion_tokens"], 250);
        assert_eq!(combined["total_tokens"], 1250);
        assert_eq!(combined["reasoning_tokens"], 160);
        assert_eq!(combined["cache_read_input_tokens"], 1000);
        let single = combine_native_usage(&[first.clone(), first]).unwrap();
        assert_eq!(single["completion_tokens"], 200);
        let alias = normalize_usage(&json!({"input_tokens": 20, "output_tokens": 3})).unwrap();
        assert_eq!(alias["prompt_tokens"], 20);
        assert_eq!(alias["completion_tokens"], 3);
        assert!(alias.get("cache_read_input_tokens").is_none());
        assert!(normalize_usage(&json!({"note":"no counts"})).is_none());
    }

    #[test]
    fn session_usage_prefers_credits_by_source_and_waits_for_settlement() {
        let payload = json!({"code":0,"data":{"user_usage_group_by_session":{
            "session_id":"task-1","credits_float":0.019,
            "credits_by_source":{"trae":"0.02000","promo":"0.00100"},
            "extra_info":{"cache_read_token":8064,"input_token":8092,"output_token":3}
        }}});
        let usage = parse_session_usage(&payload).unwrap();
        assert_eq!(usage.credits, Some(0.021));
        assert_eq!(usage.cache_read, Some(8064));
        assert_eq!(usage.input, Some(8092));
        assert_eq!(usage.output, Some(3));
        let fresh = json!({"data":{"user_usage_group_by_session":{"credits_float":0,"extra_info":{"cache_read_token":0,"input_token":100,"output_token":2}}}});
        let waiting = parse_session_usage(&fresh).unwrap();
        assert_eq!(waiting.credits, Some(0.0));
        assert_eq!(waiting.cache_read, Some(0));
        let settled = parse_session_usage(&json!({"data":{"user_usage_group_by_session":{"credits_float":0.02,"extra_info":{"cache_read_token":8064,"input_token":8092,"output_token":3}}}})).unwrap();
        assert_eq!(settled.cache_read, Some(8064));
        assert!(parse_session_usage(&json!({"code":401,"data":{}})).is_none());
        assert!(parse_session_usage(&json!({"data":{"user_usage_group_by_session":{}}})).is_none());
    }

    #[test]
    fn native_events_expose_task_session_and_error_codes() {
        let d = json!({"session_id":"booked-task","task":{"session_id":"inner"}});
        assert_eq!(event_task_session(&d).as_deref(), Some("booked-task"));
        assert_eq!(
            event_task_session(&json!({"data":{"session_id":"nested"}})).as_deref(),
            Some("nested")
        );
        assert_eq!(
            error_message(&json!({"code":4011,"message":"limited"})),
            "limited (code=4011)"
        );
        assert_eq!(
            error_message(&json!({"error":{"message":"bad param","code":4001}})),
            "bad param (code=4001)"
        );
    }
}

#[cfg(test)]
mod relay_native_usage_tests {
    use super::*;

    #[test]
    fn unknown_cache_counters_are_not_filled_as_zero() {
        let raw = json!({"prompt_tokens":1200,"completion_tokens":16});
        let usage = normalize_usage(&raw).unwrap();
        assert_eq!(usage["prompt_tokens"], 1200);
        assert!(usage.get("cache_read_input_tokens").is_none());
        assert!(usage.get("cache_creation_input_tokens").is_none());
        let explicit = normalize_usage(
            &json!({"prompt_tokens":1200,"completion_tokens":16,"cache_read_input_tokens":1100}),
        )
        .unwrap();
        assert_eq!(explicit["cache_read_input_tokens"], 1100);
    }
}
