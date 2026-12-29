//! Trae CN's current native agent-v5 generation channel.
//!
//! The v3 task route was refused with `4011 access_rejected [U002]` by Trae's
//! gateway from 2026-12-26 (public report plugins#2998, superseded by the v5
//! bridge in plugins#3031). This module ports the observed v5 request layout:
//! AES-256-GCM sealed JSON, one flattened prompt in `user_message`, deferred
//! client tools over `mcp_tools`, and in-band ToolSearch / DeferExecuteTool
//! rounds inside a single native agent run.
//!
//! Native v5 streams token counts. Cache_read/cache_creation counters are
//! used only when actually present; absent counters stay unknown. Credits
//! are not present in this native receipt and are not filled in by this module.

use chrono::{Datelike, Timelike, Utc};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use super::agent_native::SealedRequest;
use super::ApiError;

pub const V5_PATH: &str = "/api/agent/v5/generate";
pub const V5_VERSION: &str = "3.4.44";
pub const V5_VERSION_CODE: &str = "20261222";
pub const V5_TEMPLATE_JSON: &str = r##"{"run_context": {"agent": {"agent_type": "solo_agent", "agent_id": "solo_agent", "agent_name": "Agent", "model_name": "PLACEHOLDER_MODEL", "config_name": "PLACEHOLDER_MODEL", "function": "solo_agent", "is_custom_model": false, "provider": "", "mode_type": 0, "config_source": 1, "access_type": 0}, "capabilities": {"available_tool_list": [], "mcp_tool_names": {}, "mcp_tools": [], "sub_session_agent_groups": {}, "skills": [], "available_plugins": [], "connectors": [], "authorization_service_mode": "connector", "supports_server_skills": true, "mcp_folder_base_path": ""}, "base_render_context": {"render_context": {"variables": "{\"agent_type\":\"solo_agent\",\"approvals_reviewer\":\"user\",\"assistant_onboarding_first_user_input\":false,\"assistant_onboarding_messages\":\"\",\"available_terminals\":\"\",\"available_terminals_count\":5,\"badge_clickable\":true,\"blacklist_commands\":\"rm, unlink, shred, del, erase, rd, rmdir, ri, Remove-Item, /find\\\\s.*(-delete|(-exec|-execdir|-ok)\\\\s+(rm|rmdir|unlink|shred|del))\\\\b/i, /\\\\[System\\\\.IO\\\\.\\\\w+\\\\]::Delete\\\\(.*\\\\)/i, /git\\\\s.*(-f|--hard|--fd|--force|-D|-d|--delete)\\\\b/i, /git\\\\s.*(filter-branch|filter-repo|rebase|restore|checkout|clean|stash\\\\s+(drop|clear))\\\\b/i, /(mysql[_\\\\-A-Za-z0-9]*|mariadb[_\\\\-A-Za-z0-9]*|psql|pg_[_\\\\-A-Za-z0-9]*|sqlplus|sqlcmd|mssql-cli|mongo[_\\\\-A-Za-z0-9]*|redis-cli|hbase|cqlsh)\\\\s+.*(alter|delete|drop|truncate|remove|del|destroy|purge|clear|flush|unlink|flushdb|flushall|hdel|srem|zrem).*/i, dd, truncate, mv, copy, xcopy, cpi, copy-item, mi, move, move-item, Set-Content, Out-File, kill, chmod, /mkfs.\\\\w+\\\\b/, /curl\\\\s.*\\\\|\\\\s*(bash|sh|zsh)/i, /wget\\\\s.*\\\\|\\\\s*(bash|sh|zsh)/i, /sudo\\\\s+(rm|chmod|chown|mkfs|dd|shred)/i, killall, pkill, chown\",\"chat_memory_folder\":\"\",\"computer_use_exec_version\":1,\"conversation_name\":\"New chat\",\"current_time\":\"20261227 03:34:46, Sunday, UTC+0\",\"date\":\"2026-12-27\",\"disable_prompt_selected_code\":false,\"empty_todo_list\":true,\"enable_dynamic_ui\":true,\"enable_dynamic_ui_with_user_preference\":true,\"enable_todo_list\":true,\"environment_context\":\"\",\"external_memory_context\":\"{\\\"schemaVersion\\\": 1, \\\"requestId\\\": \\\"4f629197d7d935318c9ac87a\\\", \\\"settingsRevision\\\": 0, \\\"enabled\\\": false, \\\"status\\\": \\\"disabled\\\", \\\"text\\\": \\\"\\\"}\",\"finish_tool_name\":\"finish\",\"global_rule\":\"\",\"has_terminal_info\":true,\"home_dir\":\"/root\",\"input\":\"PLACEHOLDER_PROMPT\",\"is_command\":false,\"is_git_sandbox\":false,\"is_inline_chat\":false,\"is_remote_req\":false,\"is_solo_mode\":true,\"is_use_npmmirror\":\"false\",\"is_workspace_folder_changed\":false,\"is_worktree\":false,\"language_settings\":\"zh-cn\",\"locale\":\"en\",\"max_terminals_count\":5,\"os_version\":\"Windows 11 Pro for Workstations\",\"project_assistant_onboarding_first_user_input\":false,\"project_chat_memory_folder\":\"\",\"project_id_for_chat_memory\":\"\",\"project_name\":\"\",\"raw_input\":\"PLACEHOLDER_PROMPT\",\"response_can_be_text\":false,\"runtime_environment_context\":\"\",\"sandbox_mode_enabled\":\"false\",\"system_type\":\"Windows\",\"terminal_shell_type\":\"powershell5\",\"text_to_image_url\":\"https://trae-api-cn.mchost.guru/api/ide/v1/text_to_image\",\"unique_user_id\":\"PLACEHOLDER_UID\",\"upload_dir\":\"\",\"user_data_dir\":\"\",\"user_timezone\":\"Asia/Shanghai\",\"workspace_folder\":\"\",\"workspace_folders\":\"\",\"workspace_id\":\"\",\"workspace_path\":\"\",\"workspace_rule\":\"\"}"}, "extra_config": {"enable_todo_list": true, "enable_core_memory": false, "enable_ask_user_question_tool_user_config": true, "enable_init_command_user_config": false, "enable_chat_memory_user_config": true, "hooks_configured": false, "enable_cloud_memory_client_config": false}}, "observation": {"session_type": "side_chat"}, "history_message_limit": 1000}, "history_id_list": [], "input": {"user_message": {"messages": [{"type": "text", "text_content": "PLACEHOLDER_PROMPT"}], "materials": {"references": {"current_file": null, "hash_files": null, "hash_codes": null, "hash_folder_paths": null, "hash_code_browser_selections": null, "hash_log_messages": null, "workspace_contexts": null, "selected_code_snippets": null, "terminal_selections": null, "unit_test_target": null, "user_interaction_contexts": null, "document_contexts": null, "search_reference_data": null, "code_language_environment": null, "file_changes_summary": null, "hash_folder_ls_paths": null, "lint_errors": null, "hash_rules": null, "file_changes_context": null, "resolved_slash_commands": null, "chat_memory_context": null, "user_uploaded_files": null, "user_comment_text_data": null, "user_comment_sheet_data": null, "hooks": null, "scheduled_task_context": null, "artifact_refs": null, "lark_doc_refs": null, "lark_contact_refs": null, "conversation_selections": null, "message_references": null}, "chat_memory_context": {"user_profile": null, "project_memory": null, "recent_topics": []}, "goal": {"reason": 4}, "session_initial_items": null}, "skill_list_changed": false}}, "turn_context": {"todo_list": [], "explicit_skill_names": [], "is_user_retry": false, "todo_list_source": "todo"}, "options": {"reasoning_effort_level": "high"}, "render_state": {"current_mode": "", "plan_mode_activated": false, "notify_user_status": ""}, "turn": {"user_message_id": "4f629197d7d935318c9ac87a", "conversation_id": "021b800da43b4c2f9274dc48276048a5", "agent_run_id": "arun_3af57498cbacc44b0b0a"}, "biz_context": {"repo_urls": null, "window_type": "Agent"}, "compaction_capabilities": {"recovery": true, "precompute": true, "finish_idle_precompute": true, "sync_wait_async": true}, "output_length_recovery_supported": true, "trustlayer_context": {}}"##;
/// Function/effort/vision mapping derived from the account catalogs fetched
/// on 2026-12-27. Models not listed here stay on Raw Chat unless explicitly
/// known to exist in the native `solo_agent` scope.
const V5_MODELS_JSON: &str = r##"[{"name":"doubao-seed-2.2-turbo","fn":"solo_agent","efforts":["low","high"],"default":"high","vision":true,"display":"Seed-2.2-Turbo"},{"name":"Doubao-Seed-2.1-Turbo","fn":"solo_agent","efforts":["low","high"],"default":"high","vision":true,"display":"Seed-2.1-Turbo"},{"name":"Doubao-Seed-Code","fn":"solo_agent","efforts":["low","high"],"default":"high","vision":true,"display":"Seed-Code"},{"name":"Kuka-T","fn":"solo_agent","efforts":[],"default":null,"vision":true,"display":"Coze-2.2-Turbo"},{"name":"deepseek-v4.1-flash-1214","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"DeepSeek-V4.1-Flash-1214"},{"name":"kimi-k3.2-flash","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Kimi-K3.2-Flash"},{"name":"glm-5.4","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"GLM-5.4"},{"name":"glm-5.3-flash","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"GLM-5.3-Flash"},{"name":"glm-5.3-flashx","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"GLM-5.3-FlashX"},{"name":"glm-5.3","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":false,"display":"GLM-5.3"},{"name":"minimax-m4-highspeed","fn":"solo_agent","efforts":["low","high","max"],"default":"max","vision":true,"display":"MiniMax-M4-Highspeed"},{"name":"minimax-m4","fn":"solo_agent","efforts":["low","high","max"],"default":"max","vision":true,"display":"MiniMax-M4"},{"name":"deepseek-v4.1-flash","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"DeepSeek-V4.1-Flash"},{"name":"DeepSeek-V4-Pro-Official","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":false,"display":"DeepSeek-V4-Pro"},{"name":"kimi-k3.1-pro-highspeed","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Kimi-K3.1-Pro-Highspeed"},{"name":"kimi-k3.1-pro","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Kimi-K3.1-Pro"},{"name":"kimi-k3","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Kimi-K3"},{"name":"mimo-v2.6-flash","fn":"solo_agent","efforts":[],"default":null,"vision":true,"display":"MiMo-V2.6-Flash"},{"name":"mimo-v2.6-pro","fn":"solo_agent","efforts":[],"default":null,"vision":true,"display":"MiMo-V2.6-Pro"},{"name":"minimax-m3.1-flash","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"MiniMax-M3.1-Flash"},{"name":"minimax-m3","fn":"solo_agent","efforts":[],"default":null,"vision":true,"display":"MiniMax-M3"},{"name":"step-5-preview","fn":"solo_agent","efforts":["low","high"],"default":"high","vision":true,"display":"Step-5"},{"name":"qwen4-max","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Qwen4-Max"},{"name":"qwen3.8-flash","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Qwen3.8-Flash"},{"name":"qwen3.8-max","fn":"solo_agent","efforts":["low","high","max"],"default":"high","vision":true,"display":"Qwen3.8-Max"},{"name":"Doubao-Seed-2.0-Code","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":true,"display":"Doubao-Seed-2.0-Code"},{"name":"glm-5.1","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":false,"display":"GLM-5.1"},{"name":"glm-5v-turbo","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":true,"display":"GLM-5V-Turbo"},{"name":"glm-5","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":false,"display":"GLM-5"},{"name":"DeepSeek-V4-Flash","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":false,"display":"DeepSeek-V4-Flash"},{"name":"DeepSeek-V4-Pro","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":false,"display":"DeepSeek-V4-Pro"},{"name":"kimi-k2.6","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":true,"display":"Kimi-K2.6"},{"name":"kimi-k2.5","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":true,"display":"Kimi-K2.5"},{"name":"minimax-m2.7","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":false,"display":"MiniMax-M2.7"},{"name":"qwen-3.6-plus","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":true,"display":"Qwen3.6-Plus"},{"name":"qwen-3.5","fn":"solo_coder","efforts":["low","medium","high"],"default":null,"vision":true,"display":"Qwen3.5-Plus"}]"##;

const MAX_DISCOVERY_ROUNDS: usize = 8;
/// v5 flattens without server-side history. Public probes found compaction
/// refuses a flattened prompt above ~190k tokens; keep a conservative budget.
const INPUT_BUDGET: usize = 150_000;

#[derive(Clone, Debug)]
struct ModelCap {
    name: String,
    function: String,
    efforts: Vec<String>,
    default_effort: Option<String>,
    vision: bool,
}

fn model_caps() -> Vec<ModelCap> {
    serde_json::from_str::<Vec<Value>>(V5_MODELS_JSON)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            Some(ModelCap {
                name: v.get("name")?.as_str()?.to_string(),
                function: v.get("fn")?.as_str()?.to_string(),
                efforts: v
                    .get("efforts")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                default_effort: v.get("default").and_then(Value::as_str).map(str::to_string),
                vision: v.get("vision").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

/// v5 lists two hidden names under the visible Seed-Code config.
pub fn canonical_model(raw: &str) -> String {
    let bare = raw.trim().strip_prefix("trae-cn/").unwrap_or(raw.trim());
    match bare {
        "Doubao_1_6" | "doubao-for-auto" => "Doubao-Seed-Code".to_string(),
        _ => bare.to_string(),
    }
}

/// Native v5 routing details for a requested config name.
#[derive(Clone, Debug)]
pub struct V5Model {
    pub config_name: String,
    pub function: String,
    pub level: String,
    pub vision: bool,
    pub listed: bool,
}

pub fn resolve_model(requested: &str, effort: super::effort::Effort) -> Option<V5Model> {
    let name = canonical_model(requested);
    if name.is_empty() {
        return None;
    }
    let caps = model_caps();
    let cap = caps.iter().find(|c| c.name.eq_ignore_ascii_case(&name))?;
    // Map the user's selected public effort to the level this catalog entry
    // accepts, preferring the nearer cheaper tier if exact tier isn't listed.
    let wanted = match effort {
        super::effort::Effort::Auto => {
            if cap.default_effort.as_deref() == Some("max") {
                "max"
            } else {
                "high"
            }
        }
        super::effort::Effort::None
        | super::effort::Effort::Minimal
        | super::effort::Effort::Low => "low",
        super::effort::Effort::Medium | super::effort::Effort::High => "high",
        super::effort::Effort::Xhigh | super::effort::Effort::Max => "max",
    };
    let level = if cap.efforts.is_empty() {
        // Kuka-T / MiMo / MiniMax-M3 list no reasoning options: omit rather
        // than force a level they may reject. Reference falls back to high.
        cap.default_effort
            .clone()
            .unwrap_or_else(|| "high".to_string())
    } else if cap.efforts.iter().any(|e| e == wanted) {
        wanted.to_string()
    } else if wanted == "max" {
        if cap.efforts.iter().any(|e| e == "high") {
            "high".to_string()
        } else {
            cap.efforts[0].clone()
        }
    } else if wanted == "low" {
        if cap.efforts.iter().any(|e| e == "low") {
            "low".to_string()
        } else {
            "high".to_string()
        }
    } else {
        cap.efforts
            .iter()
            .any(|e| e == "low")
            .then(|| "low".to_string())
            .unwrap_or_else(|| cap.efforts[0].clone())
    };
    Some(V5Model {
        config_name: cap.name.clone(),
        function: cap.function.clone(),
        level,
        vision: cap.vision,
        listed: true,
    })
}

/// Native v5 request headers, including the encrypted-body pin/time. The
/// device identity is the account's bound device (see
/// `gateway::DeviceIdentity`), so `x-device-id` / `x-machine-id` /
/// `x-device-brand` / `x-device-cpu` / `x-device-type` / `x-os-version`
/// match the device the account was logged in under.
pub fn v5_headers(
    token: &str,
    ide_version: &str,
    device: &super::gateway::DeviceIdentity,
    sealed: &SealedRequest,
) -> Vec<(String, String)> {
    let trace = random_hex(16);
    let span = random_hex(8);
    let device_type = if device.device_type.trim().is_empty() {
        "windows".to_string()
    } else {
        device.device_type.clone()
    };
    vec![
        ("Content-Type".into(), "application/json".into()),
        ("Accept".into(), "*/*".into()),
        ("User-Agent".into(), "TraeClient/TTNet".into()),
        ("Authorization".into(), format!("Cloud-IDE-JWT {token}")),
        ("x-ide-token".into(), token.into()),
        ("app-version".into(), V5_VERSION.into()),
        ("package-type".into(), "stable_cn".into()),
        ("x-app-id".into(), super::agent_native::NATIVE_APP_ID.into()),
        ("x-app-version".into(), V5_VERSION.into()),
        ("x-app-version-code".into(), V5_VERSION_CODE.into()),
        // Generation validates the IDE version separately from the app version.
        ("x-ide-version".into(), ide_version.into()),
        ("x-ide-version-code".into(), V5_VERSION_CODE.into()),
        ("x-ide-version-type".into(), "stable".into()),
        ("x-device-id".into(), device.device_id.clone()),
        ("x-device-brand".into(), device.brand.clone()),
        ("x-device-cpu".into(), device.cpu.clone()),
        ("x-device-type".into(), device_type.clone()),
        ("x-machine-id".into(), device.machine_id.clone()),
        ("x-os-version".into(), device.os_version.clone()),
        ("x-user-region".into(), "CN".into()),
        ("x-harness".into(), "1".into()),
        ("x-bridge-transport".into(), "aha".into()),
        ("x-agent-host-type".into(), "0".into()),
        ("x-lgw-req-sdk-type".into(), "3".into()),
        (
            "x-trae-exec-review-capability".into(),
            "exec_review_v1".into(),
        ),
        ("x-custom-trace-id".into(), trace.clone()),
        ("traceparent".into(), format!("00-{trace}-{span}-01")),
        ("x-flow-traceparent".into(), format!("04-{trace}-{span}-01")),
        (
            "x-request-id".into(),
            format!("req_{}", uuid::Uuid::new_v4()),
        ),
        (
            "x-trae-request-id".into(),
            format!("req_{}", random_hex(12)),
        ),
        ("x-lscbd-aid".into(), "787976".into()),
        ("x-ss-dp".into(), "787976".into()),
        ("x-lscbd-platform".into(), device_type),
        ("x-ahanet-timeout".into(), "86400".into()),
        (
            "x-tt-trace-id".into(),
            format!("00-{trace}{span}-{trace}{}-01", &span[..6]),
        ),
        (
            "referer".into(),
            "https://trae-api-cn.mchost.guru/api/agent/v5/generate".into(),
        ),
        ("x-request-pin".into(), sealed.pin.clone()),
        ("x-requested-at".into(), sealed.at.clone()),
        ("x-requested-at-ms".into(), sealed.at_ms.clone()),
    ]
}

/// Plain-JSON headers for the multimodal resource endpoints
/// (`get_resource_upload_url`, `commit_resource_upload_result`). Same client
/// identity as v5 minus the sealed-body pin/time, which those calls do not carry.
pub fn upload_headers(token: &str, device: &super::gateway::DeviceIdentity) -> Vec<(String, String)> {
    let trace = random_hex(16);
    let span = random_hex(8);
    let device_type = if device.device_type.trim().is_empty() {
        "windows".to_string()
    } else {
        device.device_type.clone()
    };
    vec![
        ("Content-Type".into(), "application/json".into()),
        ("Accept".into(), "application/json".into()),
        ("User-Agent".into(), "TraeClient/TTNet".into()),
        ("Authorization".into(), format!("Cloud-IDE-JWT {token}")),
        ("x-ide-token".into(), token.into()),
        ("app-version".into(), V5_VERSION.into()),
        ("package-type".into(), "stable_cn".into()),
        ("x-app-id".into(), super::agent_native::NATIVE_APP_ID.into()),
        ("x-app-version".into(), V5_VERSION.into()),
        ("x-app-version-code".into(), V5_VERSION_CODE.into()),
        ("x-ide-version".into(), V5_VERSION.into()),
        ("x-ide-version-code".into(), V5_VERSION_CODE.into()),
        ("x-ide-version-type".into(), "stable".into()),
        ("x-device-id".into(), device.device_id.clone()),
        ("x-device-brand".into(), device.brand.clone()),
        ("x-device-cpu".into(), device.cpu.clone()),
        ("x-device-type".into(), device_type.clone()),
        ("x-machine-id".into(), device.machine_id.clone()),
        ("x-os-version".into(), device.os_version.clone()),
        ("x-user-region".into(), "CN".into()),
        ("x-harness".into(), "1".into()),
        ("x-bridge-transport".into(), "aha".into()),
        ("x-agent-host-type".into(), "0".into()),
        ("x-lgw-req-sdk-type".into(), "3".into()),
        ("x-custom-trace-id".into(), trace.clone()),
        ("traceparent".into(), format!("00-{trace}-{span}-01")),
        ("x-flow-traceparent".into(), format!("04-{trace}-{span}-01")),
        ("x-request-id".into(), format!("req_{}", uuid::Uuid::new_v4())),
        ("x-trae-request-id".into(), format!("req_{}", random_hex(12))),
        ("x-lscbd-aid".into(), "787976".into()),
        ("x-ss-dp".into(), "787976".into()),
        ("x-lscbd-platform".into(), device_type),
    ]
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    use aes_gcm::aead::rand_core::{OsRng, RngCore};
    OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| match p {
                Value::String(s) => Some(s.clone()),
                Value::Object(_)
                    if p.get("type").and_then(Value::as_str) == Some("text")
                        || p.get("type").is_none() =>
                {
                    p.get("text").and_then(Value::as_str).map(str::to_string)
                }
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Simplified upstream `flatten`: one text prompt with roles encoded, leading
/// system/developer prompts lifted to `system`. Later system reminders are not
/// hoisted so appended history keeps the previous prompt as a prefix.
#[cfg(test)]
fn flatten_messages(messages: &[Value]) -> (String, String) {
    let (prompt, system, _ids) = flatten_messages_for(messages, None, false);
    (prompt, system)
}

/// One picture reference encountered while reading the conversation: the
/// SHA-256 of its decoded bytes (the upload cache key) or `None` for a link or
/// unsupported kind that cannot be uploaded.
fn picture_sha(part: &Value) -> Option<String> {
    let url = super::media::inline_image(part)?;
    let text = url.as_str()?;
    super::media::parse_data_url(text).map(|image| image.sha256)
}

/// Resolve all ids in prompt order, or mark the entire turn unseen.
fn ordered_picture_ids(messages: &[Value], image_ids: &BTreeMap<String, String>) -> Option<Vec<String>> {
    let mut ids = Vec::new();
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if !matches!(role, "user" | "tool" | "function") {
            continue;
        }
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            let Some(kind) = block.get("type").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(kind, "image" | "image_url" | "input_image") {
                continue;
            }
            ids.push(image_ids.get(&picture_sha(block)?)?.clone());
        }
    }
    Some(ids)
}

fn user_text_with_pictures(
    content: Option<&Value>,
    count: &mut usize,
    sees: bool,
) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(s) => Some(s.clone()),
                Value::Object(_) => {
                    let kind = part.get("type").and_then(Value::as_str);
                    match kind {
                        Some("image") | Some("image_url") | Some("input_image") => {
                            if sees {
                                *count += 1;
                                Some(format!("[Image #{}]", *count))
                            } else {
                                Some(super::media::UNSEEN_IMAGE_MARKER.to_string())
                            }
                        }
                        Some("text") | None => {
                            part.get("text").and_then(Value::as_str).map(str::to_string)
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `flatten_messages` with optional pictures. When `image_ids` is `Some` and
/// `sees` is true and every picture has an uploaded id, each picture in a user
/// turn becomes `[Image #N]` (N numbered by appearance across the turn) and
/// `ids` lists the N-th picture's upload id; otherwise pictures are described
/// to the model as unseen and `ids` stays empty — a picture is never silently
/// missing. Returns `(prompt, system, ids)`.
fn flatten_messages_for(
    messages: &[Value],
    image_ids: Option<&BTreeMap<String, String>>,
    sees: bool,
) -> (String, String, Vec<String>) {
    let ids = image_ids.filter(|_| sees)
        .and_then(|map| ordered_picture_ids(messages, map))
        .unwrap_or_default();
    let mut picture_count = 0;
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
        let text = text_of(messages[index].get("content")).trim().to_string();
        if !text.is_empty() {
            leading_system.push(text);
        }
        index += 1;
    }
    let mut names: BTreeMap<&str, &str> = BTreeMap::new();
    for m in messages {
        for call in m
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = call.get("id").and_then(Value::as_str).unwrap_or("");
            let func = call.get("function").or_else(|| call.get("function_call"));
            let name = func
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !id.is_empty() && !name.is_empty() {
                names.insert(id, name);
            }
        }
    }
    let mut blocks: Vec<String> = Vec::new();
    for m in &messages[index.min(messages.len())..] {
        let role = m
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        // User turns and tool results can carry pictures the model is asked
        // about; both get the `[Image #N]` placeholder and count toward the
        // picture parts. Assistant/system content is text only.
        let with_pictures = matches!(role.as_str(), "user" | "tool" | "function");
        let text = if with_pictures {
            user_text_with_pictures(m.get("content"), &mut picture_count, !ids.is_empty())
                .trim()
                .to_string()
        } else {
            text_of(m.get("content")).trim().to_string()
        };
        match role.as_str() {
            "system" | "developer" => blocks.push(format!("System: {text}")),
            "user" => {
                if !text.is_empty() {
                    blocks.push(format!("User: {text}"));
                }
            }
            "assistant" => {
                let mut out = if text.is_empty() {
                    "Assistant:".to_string()
                } else {
                    format!("Assistant: {text}")
                };
                for call in m
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let func = call
                        .get("function")
                        .or_else(|| call.get("function_call"))
                        .or_else(|| Some(call));
                    let name = func
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let args = func
                        .and_then(|f| f.get("arguments"))
                        .map(|a| match a {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                    if !name.is_empty() {
                        out.push_str(&format!("\n[Assistant called tool {name} (call_id={id}) with arguments: {args}]"));
                    }
                }
                blocks.push(out);
            }
            "tool" | "function" => {
                let id = m.get("tool_call_id").and_then(Value::as_str).unwrap_or("");
                let name = m
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| names.get(id).map(|s| s.to_string()))
                    .unwrap_or_default();
                let label = format!("call_id={id}, name={name}");
                blocks.push(format!("Tool result ({label}):\n{text}"));
            }
            _ => {
                if !text.is_empty() {
                    blocks.push(format!("{role}: {text}"));
                }
            }
        }
    }
    (blocks.join("\n\n"), leading_system.join("\n\n"), ids)
}

fn char_boundary_suffix(text: &str, count: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars[chars.len().saturating_sub(count)..].iter().collect()
}

fn fit_prompt(system: &str, prompt: &str, tool_overhead: usize) -> (String, String, bool) {
    let budget = INPUT_BUDGET.saturating_sub(tool_overhead).max(4096);
    // One token per Unicode scalar is a conservative upper bound for both
    // ASCII and CJK. Counted this way the budget cannot exceed the server's
    // flatten-without-history compaction limit, regardless of script.
    if system.chars().count() + prompt.chars().count() <= budget {
        return (system.to_string(), prompt.to_string(), false);
    }
    // Keep a fixed system prompt only if it takes at most half the budget.
    let sys_out = if system.chars().count() <= budget / 2 {
        system.to_string()
    } else {
        String::new()
    };
    let remaining = budget.saturating_sub(sys_out.chars().count());
    let marker = "[The start of this message was omitted.]\n";
    let tail_source = if sys_out.is_empty() && !system.is_empty() {
        format!("{system}\n\n{prompt}")
    } else {
        prompt.to_string()
    };
    let keep = remaining.saturating_sub(marker.chars().count());
    let tail = if keep > 0 {
        char_boundary_suffix(&tail_source, keep)
    } else {
        String::new()
    };
    (sys_out, format!("{marker}{tail}"), true)
}

#[derive(Clone, Debug)]
pub struct ToolDecl {
    pub name: String,
    pub description: String,
    pub schema: String,
    pub schema_value: Value,
}

fn normalize_schema(parameters: Option<&Value>) -> (String, Value) {
    let mut value = match parameters {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
        Some(other) => other.clone(),
        None => json!({}),
    };
    if value.as_object().is_none() {
        value = json!({});
    }
    let map = value.as_object_mut().unwrap();
    if map.get("type").and_then(Value::as_str) != Some("object") {
        map.insert("type".into(), json!("object"));
    }
    if !map.get("properties").is_some_and(Value::is_object) {
        map.insert("properties".into(), json!({}));
    }
    (value.to_string(), value)
}

/// Offered client functions in stable name order, independent of the order
/// the client listed them. `tool_choice: none`
/// suppresses tools; a named function or `required` limits to what applies.
pub fn declared_tools(tools: &[Value], choice: Option<&Value>) -> Vec<ToolDecl> {
    let (choice_kind, choice_name) = match choice {
        Some(Value::String(s)) => (s.as_str(), None),
        Some(Value::Object(m)) => {
            let kind = m.get("type").and_then(Value::as_str).unwrap_or("auto");
            let name = m
                .get("function")
                .and_then(|f| f.get("name"))
                .or_else(|| m.get("name"))
                .and_then(Value::as_str);
            (kind, name)
        }
        _ => ("auto", None),
    };
    if matches!(choice_kind, "none" | "NONE") {
        return Vec::new();
    }
    let only: Option<String> = if matches!(
        choice_kind,
        "" | "auto" | "AUTO" | "required" | "any" | "tool"
    ) {
        None
    } else {
        // OpenAI wire sends {"type":"function","function":{"name":"x"}}.
        // Anthropic is normalized to a bare function name by the relay.
        choice_name
            .filter(|name| !matches!(*name, "auto" | "AUTO" | "required" | "any"))
            .map(str::to_string)
            .or_else(|| (!matches!(choice_kind, "function")).then(|| choice_kind.to_string()))
    };
    let mut out: Vec<ToolDecl> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for tool in tools {
        let f = tool.get("function").unwrap_or(tool);
        let Some(name) = f
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if seen.contains(name) || only.as_deref().is_some_and(|wanted| wanted != name) {
            continue;
        }
        seen.insert(name.to_string());
        let (schema, schema_value) = normalize_schema(f.get("parameters"));
        out.push(ToolDecl {
            name: name.to_string(),
            description: f
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            schema,
            schema_value,
        });
    }
    // Native v5 carries every declared tool in one prompt prefix. Clients
    // (and their MCP servers) can list the same tools in a different order
    // between turns; sorting keeps tools[]/mcp_tool_names byte-stable and
    // lets the provider reuse the cached prefix. The Raw Chat path already
    // sorts tool names in the same way.
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Resolve a native tool name to a declared client function. Loose matching
/// is only for schema discovery; execution prefers the exact/case-insensitive
/// declared name and never substitutes a different tool.
pub fn resolve_declared<'a>(tools: &'a [ToolDecl], raw: &str, loose: bool) -> Option<&'a ToolDecl> {
    let key = raw.trim();
    if key.is_empty() {
        return None;
    }
    if let Some(t) = tools.iter().find(|t| t.name == key) {
        return Some(t);
    }
    let lower = key.to_ascii_lowercase();
    if let Some(t) = tools.iter().find(|t| t.name.to_ascii_lowercase() == lower) {
        return Some(t);
    }
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let n = norm(key);
    if n.is_empty() {
        return None;
    }
    if let Some(t) = tools.iter().find(|t| norm(&t.name) == n) {
        return Some(t);
    }
    if loose && n.len() >= 2 {
        let near: Vec<&ToolDecl> = tools
            .iter()
            .filter(|t| {
                let tn = norm(&t.name);
                tn.contains(&n) || n.contains(&tn)
            })
            .collect();
        if near.len() == 1 {
            return Some(near[0]);
        }
    }
    None
}

fn tool_search_text(names: &[String], tools: &[ToolDecl]) -> String {
    let mut items = Vec::new();
    let mut seen = BTreeMap::<String, bool>::new();
    for name in names {
        let Some(t) = resolve_declared(tools, name, true) else {
            continue;
        };
        if seen.insert(t.name.clone(), true).is_some() {
            continue;
        }
        let pretty =
            serde_json::to_string_pretty(&t.schema_value).unwrap_or_else(|_| t.schema.clone());
        items.push(format!(
            "## {}\n{}\n\nParameters:\n```json\n{}\n```",
            t.name, t.description, pretty
        ));
    }
    if items.is_empty() {
        for t in tools.iter().take(40) {
            let pretty =
                serde_json::to_string_pretty(&t.schema_value).unwrap_or_else(|_| t.schema.clone());
            items.push(format!(
                "## {}\n{}\n\nParameters:\n```json\n{}\n```",
                t.name, t.description, pretty
            ));
        }
    }
    if items.is_empty() {
        return "No tools are available to this client.".into();
    }
    format!(
        "Found {} tool(s). Use DeferExecuteTool to invoke them.\n\n{}",
        items.len(),
        items.join("\n\n")
    )
}

fn beijing_clock(now: chrono::DateTime<Utc>) -> (String, String) {
    let local = now + chrono::Duration::hours(8);
    let date = format!(
        "{:04}-{:02}-{:02}",
        local.year(),
        local.month(),
        local.day()
    );
    let weekday = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ][local.weekday().num_days_from_monday() as usize];
    let stamp = format!(
        "{:04}{:02}{:02} {:02}:{:02}:{:02}, {}",
        local.year(),
        local.month(),
        local.day(),
        local.hour(),
        local.minute(),
        local.second(),
        weekday
    );
    (date, stamp)
}

/// Build and seal the first v5 native request.
///
/// Returns the template object, sealed envelope and the normalized model
/// routing. The envelope carries the token only as the auth header; the
/// payload is standard client JSON inside AES-GCM.
fn build_v5_request_inner(
    requested_model: &str,
    messages: &[Value],
    tools: &[Value],
    choice: Option<&Value>,
    effort: super::effort::Effort,
    uid: &str,
    fixed_conversation_id: Option<&str>,
    now: chrono::DateTime<Utc>,
    image_ids: Option<&BTreeMap<String, String>>,
) -> Result<(Value, SealedRequest, V5Model, Vec<ToolDecl>), ApiError> {
    let resolved = resolve_model(requested_model, effort).ok_or_else(|| {
        ApiError::bad_request(format!(
            "模型 {} 暂无 v5 原生配置；请使用原有通道或更新模型目录。",
            canonical_model(requested_model)
        ))
    })?;
    let declared = declared_tools(tools, choice);
    let (mut prompt, system, mut sent_ids) = flatten_messages_for(messages, image_ids, true);
    if prompt.trim().is_empty() && system.trim().is_empty() && sent_ids.is_empty() {
        return Err(ApiError::bad_request("原生 v5 请求没有可发送的消息内容。"));
    }
    let with_sys = |sys: &str, p: &str| {
        if sys.is_empty() {
            p.to_string()
        } else {
            format!("{sys}\n\n{p}")
        }
    };
    let tool_overhead: usize = declared
        .iter()
        .map(|t| t.schema.len() + t.description.len() + 80)
        .sum();
    let (full_system, full_prompt, _trimmed) = fit_prompt(&system, &prompt, tool_overhead);
    let whole = with_sys(&full_system, &full_prompt);
    if whole.trim().is_empty() {
        return Err(ApiError::bad_request("原生 v5 请求裁剪后没有内容。"));
    }
    prompt = whole;
    if prompt.trim().is_empty() && sent_ids.is_empty() {
        return Err(ApiError::bad_request("原生 v5 请求裁剪后没有内容。"));
    }
    // A prompt that was cut from the front keeps its newest tail; a picture
    // that is not referenced in the kept text is still sent as its own part,
    // so the model still sees it. No sent id is dropped by the cut.
    let mut user_parts: Vec<Value> = Vec::new();
    if !prompt.trim().is_empty() {
        user_parts.push(json!({"type": "text", "text_content": prompt}));
    }
    for image_id in sent_ids.drain(..) {
        user_parts.push(json!({"type": "image", "image_id": image_id}));
    }
    let mut template: Value = serde_json::from_str(V5_TEMPLATE_JSON)
        .map_err(|e| ApiError::internal(format!("内置 v5 模板损坏: {e}")))?;
    let user_message_id = random_hex(12);
    let conversation_id = fixed_conversation_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let agent_run_id = format!("arun_{}", random_hex(10));
    template["turn"] = json!({
        "user_message_id": user_message_id,
        "conversation_id": conversation_id,
        "agent_run_id": agent_run_id,
    });
    let fn_name = resolved.function.clone();
    {
        let agent = &mut template["run_context"]["agent"];
        agent["model_name"] = json!(resolved.config_name);
        agent["config_name"] = json!(resolved.config_name);
        agent["agent_type"] = json!(fn_name);
        agent["agent_id"] = json!(fn_name);
        agent["function"] = json!(fn_name);
        agent["agent_name"] = json!(if fn_name == "solo_agent" {
            "Agent"
        } else {
            fn_name.as_str()
        });
    }
    template["options"]["reasoning_effort_level"] = json!(resolved.level);
    {
        let um = &mut template["input"]["user_message"];
        // Text leads, then one image part per uploaded picture, in the order
        // their `[Image #N]` placeholders appear in the prompt. The client's
        // own v5 message carries the pictures exactly this way.
        um["messages"] = Value::Array(user_parts);
        um["skill_list_changed"] = json!(false);
        um["materials"]["chat_memory_context"] = json!({
            "user_profile": null, "project_memory": null, "recent_topics": []
        });
        um["materials"]["session_initial_items"] = Value::Null;
        um["materials"]["goal"] = json!({"reason": 4});
    }
    template["history_id_list"] = json!([]);
    {
        let variables_text = template["run_context"]["base_render_context"]["render_context"]
            ["variables"]
            .as_str()
            .unwrap_or("{}")
            .to_string();
        let mut vars: Map<String, Value> =
            serde_json::from_str(&variables_text).unwrap_or_default();
        let (date, stamp) = beijing_clock(now);
        for (key, value) in [
            ("input", prompt.clone()),
            ("raw_input", prompt.clone()),
            ("conversation_name", "New chat".to_string()),
            ("date", date),
            ("current_time", stamp),
            ("unique_user_id", uid.to_string()),
            ("workspace_folder", String::new()),
            ("workspace_folders", String::new()),
            ("workspace_path", String::new()),
            ("workspace_id", String::new()),
            ("project_name", String::new()),
            ("project_id_for_chat_memory", String::new()),
            ("project_chat_memory_folder", String::new()),
            ("chat_memory_folder", String::new()),
            ("user_data_dir", String::new()),
            ("upload_dir", String::new()),
            ("home_dir", "/root".into()),
            ("global_rule", String::new()),
            ("workspace_rule", String::new()),
            ("environment_context", String::new()),
            ("runtime_environment_context", String::new()),
        ] {
            vars.insert(key.into(), json!(value));
        }
        vars.insert("external_memory_context".into(), json!(serde_json::to_string(&json!({
            "schemaVersion": 1, "requestId": user_message_id, "settingsRevision": 0, "enabled": false, "status": "disabled", "text": ""
        })).unwrap_or_default()));
        template["run_context"]["base_render_context"]["render_context"]["variables"] =
            Value::String(Value::Object(vars).to_string());
    }
    let cap = &mut template["run_context"]["capabilities"];
    if declared.is_empty() {
        cap["available_tool_list"] = json!([]);
        cap["mcp_tool_names"] = json!({});
        cap["mcp_tools"] = json!([]);
    } else {
        let names: Vec<String> = declared.iter().map(|t| t.name.clone()).collect();
        cap["available_tool_list"] = json!(["ToolSearch", "DeferExecuteTool"]);
        cap["mcp_tool_names"] = json!({"client": names});
        cap["mcp_tools"] = json!([{
            "server_name": "client", "server_label": null, "description": null,
            "defer_loading_server_name": "client",
            "tools": declared.iter().map(|t| json!({
                "name": t.name, "label": null, "full_label": t.name,
                "description": t.description, "input_schema": t.schema,
            })).collect::<Vec<_>>(),
        }]);
    }
    let sealed = super::agent_native::seal_value(&template)?;
    Ok((template, sealed, resolved, declared))
}

// --- native v5 stream and internal agent loop -------------------------------

#[cfg(test)]
pub fn build_v5_request(
    requested_model: &str,
    messages: &[Value],
    tools: &[Value],
    choice: Option<&Value>,
    effort: super::effort::Effort,
    uid: &str,
    now: chrono::DateTime<Utc>,
) -> Result<(Value, SealedRequest, V5Model, Vec<ToolDecl>), ApiError> {
    build_v5_request_inner(
        requested_model,
        messages,
        tools,
        choice,
        effort,
        uid,
        None,
        now,
        None,
    )
}

/// Like `build_v5_request`, with the uploaded ids of the conversation's
/// inline pictures keyed by the SHA-256 of their bytes. When every picture
/// has an id the user message carries `[Image #N]` placeholders and one
/// `{type: "image", image_id}` part per picture; otherwise the text marks
/// each picture as unseen and no image part is sent.
#[cfg(test)]
pub fn build_v5_request_with_images(
    requested_model: &str,
    messages: &[Value],
    tools: &[Value],
    choice: Option<&Value>,
    effort: super::effort::Effort,
    uid: &str,
    now: chrono::DateTime<Utc>,
    image_ids: &BTreeMap<String, String>,
) -> Result<(Value, SealedRequest, V5Model, Vec<ToolDecl>), ApiError> {
    build_v5_request_inner(
        requested_model,
        messages,
        tools,
        choice,
        effort,
        uid,
        None,
        now,
        Some(image_ids),
    )
}

pub fn build_v5_request_sticky(
    requested_model: &str,
    messages: &[Value],
    tools: &[Value],
    choice: Option<&Value>,
    effort: super::effort::Effort,
    uid: &str,
    session_seed: &str,
    now: chrono::DateTime<Utc>,
) -> Result<(Value, SealedRequest, V5Model, Vec<ToolDecl>), ApiError> {
    build_v5_request_sticky_with_images(
        requested_model,
        messages,
        tools,
        choice,
        effort,
        uid,
        session_seed,
        now,
        None,
    )
}

/// `build_v5_request_sticky` with uploaded picture ids (see
/// `build_v5_request_with_images`).
pub fn build_v5_request_sticky_with_images(
    requested_model: &str,
    messages: &[Value],
    tools: &[Value],
    choice: Option<&Value>,
    effort: super::effort::Effort,
    uid: &str,
    session_seed: &str,
    now: chrono::DateTime<Utc>,
    image_ids: Option<&BTreeMap<String, String>>,
) -> Result<(Value, SealedRequest, V5Model, Vec<ToolDecl>), ApiError> {
    // Stable conversation identifier per client lineage, 32 lowercase hex
    // characters as in the desktop client's turn.conversation_id.
    let digest = <sha2::Sha256 as sha2::Digest>::digest(
        format!("a3-trea-v5-conversation\0{session_seed}").as_bytes(),
    );
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    build_v5_request_inner(
        requested_model,
        messages,
        tools,
        choice,
        effort,
        uid,
        Some(&hex[..32]),
        now,
        image_ids,
    )
}

fn merge_arg_delta(dst: &mut Value, delta: &Value) {
    match (dst, delta) {
        (Value::Object(current), Value::Object(fields)) => {
            for (key, value) in fields {
                merge_arg_delta(current.entry(key).or_insert(Value::Null), value);
            }
        }
        // Trae sends positional patches such as [{}, {}, {"status":"pending"}].
        // Earlier items and fields omitted from this delta must survive.
        (Value::Array(current), Value::Array(items)) => {
            for (index, value) in items.iter().enumerate() {
                if let Some(slot) = current.get_mut(index) {
                    if !value.is_null() {
                        merge_arg_delta(slot, value);
                    }
                } else {
                    current.push(value.clone());
                }
            }
        }
        (Value::String(current), Value::String(piece)) => {
            if piece.starts_with(current.as_str()) {
                current.clone_from(piece);
            } else {
                current.push_str(piece);
            }
        }
        (slot, value) => *slot = value.clone(),
    }
}

/// Merge `DeferExecuteTool` argument pieces. Nested strings are split across
/// pieces, so a top-level-only merge would replace part of a parameter.
pub fn merge_arguments(pieces: &[Value]) -> Map<String, Value> {
    let joined = pieces
        .iter()
        .map(|p| match p {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("");
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&joined) {
        return obj;
    }
    let mut out = Map::new();
    for piece in pieces {
        let owned;
        let value = match piece {
            Value::String(s) => match serde_json::from_str::<Value>(s) {
                Ok(v) => {
                    owned = v;
                    &owned
                }
                Err(_) => continue,
            },
            other => other,
        };
        if let Value::Object(obj) = value {
            for (key, delta) in obj {
                merge_arg_delta(out.entry(key).or_insert(Value::Null), delta);
            }
        }
    }
    out
}

#[derive(Debug, Default)]
pub struct PendingCall {
    pub id: String,
    pub name: String,
    pub target: String,
    /// Zero-based position the upstream reported for this call. Used to attach
    /// id-less fragments and tool_call_done events to the right call.
    pub index: Option<u64>,
    /// Set from tool_call_done.status. Attached by tool_call_id first, index second.
    pub done_status: Option<String>,
    /// True only after `tool_call_done {status:"completed"}`; other terminal
    /// statuses or a missing done event leave this false.
    pub completed: bool,
    /// Non-empty when `tool_call_done.status` was not `completed`.
    pub bad_status: Option<String>,
    pieces: Vec<Value>,
}

fn parse_u64_field(d: &Value, key: &str) -> Option<u64> {
    let v = d.get(key)?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(n) = v.as_i64() {
        return (n >= 0).then_some(n as u64);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<u64>().ok();
    }
    None
}

/// Non-empty `tool_call_id` (or `id`) from a native tool event. An empty or
/// non-string value is treated as absent, never stringified into an id.
fn native_call_id(d: &Value) -> String {
    for key in ["tool_call_id", "id"] {
        if let Some(s) = d.get(key).and_then(Value::as_str) {
            let s = s.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

/// Locate the PendingCall a tool_call_delta / tool_call_done refers to.
/// Resolution order: exact tool_call_id, then index; an id-less, index-less
/// fragment is only safe when exactly one call is still open.
fn native_call_slot(calls: &mut Vec<PendingCall>, id: &str, index: Option<u64>) -> Result<usize, ApiError> {
    if !id.is_empty() {
        if let Some(pos) = calls.iter().position(|c| c.id == id) {
            if index.is_some_and(|idx| {
                calls[pos].index.is_some_and(|old| old != idx)
                    || calls.iter().enumerate().any(|(i, c)| i != pos && c.index == Some(idx))
            }) {
                return Err(ApiError::upstream("Trae 并行工具调用的 ID 与索引冲突。"));
            }
            return Ok(pos);
        }
    }
    if let Some(idx) = index {
        if let Some(pos) = calls.iter().position(|c| c.index == Some(idx)) {
            if !id.is_empty() && !calls[pos].id.is_empty() && id != calls[pos].id {
                return Err(ApiError::upstream("Trae 并行工具调用的 ID 与索引冲突。"));
            }
            if !id.is_empty() && calls[pos].id.is_empty() {
                calls[pos].id = id.to_string();
            }
            return Ok(pos);
        }
    }
    if id.is_empty() && index.is_none() {
        let mut open = calls.iter().enumerate().filter(|(_, c)| c.done_status.is_none());
        if let Some((pos, _)) = open.next() {
            if open.next().is_some() {
                return Err(ApiError::upstream("Trae 并行工具参数缺少 ID 和索引，无法确认归属。"));
            }
            return Ok(pos);
        }
    }
    let mut call = PendingCall::default();
    call.id = id.to_string();
    call.index = index;
    calls.push(call);
    Ok(calls.len() - 1)
}

/// Output from one native v5 HTTP turn, independent of the relay's API shape.
pub enum V5StreamEvent {
    Text(String),
    Reasoning(String),
    ToolCalls(Vec<super::convert::ToolFragment>),
    Usage(Value),
    Done {
        finish_reason: Option<String>,
        tool_calls: bool,
    },
    /// Settled commercial report for the single native user message.
    Settlement(Option<super::gateway::SettledUsage>),
    /// Upstream queue notification, shown locally but not sent to clients.
    Queue(super::gateway::QueueEvent),
}

/// Followed native context for `ToolSearch` and `DeferExecuteTool` rounds.
#[derive(Clone)]
pub struct V5Continuation {
    pub(super) added_history: usize,
    pub(super) can_resume: bool,
    pub context_id: String,
    /// Native turn id (`turn.user_message_id`), the key Trae books usage under.
    pub user_message_id: String,
    pub history_ids: Vec<String>,
    pub turn: Value,
    pub turn_context: Value,
    pub options: Value,
    pub render_state: Value,
    pub biz_context: Value,
    pub compaction: Value,
}

impl V5Continuation {
    fn apply_history(&mut self, event: &Value) {
        let Some(id) = event["history"]["history_id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let replaced = event["replaces_history_ids"].as_array();
        let removed = |old: &String| replaced.is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(old)));
        let at = self.history_ids.iter().position(removed);
        self.history_ids.retain(|old| !removed(old));
        if !self.history_ids.iter().any(|v| v == id) {
            self.history_ids.insert(at.unwrap_or(self.history_ids.len()), id.to_owned());
            self.added_history += 1;
        }
    }

    pub fn from_template(template: &Value, context_id: String, history_ids: Vec<String>) -> Self {
        Self {
            added_history: 0,
            can_resume: true,
            context_id,
            user_message_id: template["turn"]["user_message_id"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            history_ids,
            turn: template["turn"].clone(),
            turn_context: template["turn_context"].clone(),
            options: template["options"].clone(),
            render_state: template["render_state"].clone(),
            biz_context: template["biz_context"].clone(),
            compaction: template["compaction_capabilities"].clone(),
        }
    }
}

/// Sealed request body for the next native round with tool results. This
/// follows the native `ToolSearch`/`DeferExecuteTool` loop under one agent
/// run; it never re-sends the client's conversation as another user prompt.
pub fn build_continuation(
    continuation: &V5Continuation,
    results: Value,
) -> Result<SealedRequest, ApiError> {
    if continuation.context_id.trim().is_empty() {
        return Err(ApiError::upstream(
            "Trae 原生 v5 流未返回 context_id，无法继续工具轮次。",
        ));
    }
    let payload = json!({
        "context_id": continuation.context_id,
        "history_id_list": continuation.history_ids,
        "input": {"tool_results": {"results": results, "materials": {"goal": {"reason": 4}, "session_initial_items": null}}},
        "turn_context": continuation.turn_context,
        "options": continuation.options,
        "render_state": continuation.render_state,
        "turn": continuation.turn,
        "biz_context": continuation.biz_context,
        "compaction_capabilities": continuation.compaction,
        "output_length_recovery_supported": true,
        "trustlayer_context": {},
    });
    super::agent_native::seal_value(&payload)
}

/// Accumulate native v5 `token_usage` events over the discovery/tool loop.
/// Observed native v5 sends plain counters per model call (for example
/// prompt=2683, completion=11 with `*_total=0` and cluster normal_context).
/// Add the plain values once per event; never also add the telemetry copies.
pub fn sum_usage(acc: &mut Option<Value>, sample: &Value) {
    let Some(raw) = sample.as_object() else {
        return;
    };
    let number = |key: &str| -> Option<u64> {
        raw.get(key).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str()?.trim().parse::<u64>().ok())
        })
    };
    let prompt = number("prompt_tokens").unwrap_or(0);
    let completion = number("completion_tokens").unwrap_or(0);
    let reasoning = number("reasoning_tokens").unwrap_or(0);
    let read = number("cache_read_input_tokens");
    let write = number("cache_creation_input_tokens");
    if prompt == 0
        && completion == 0
        && reasoning == 0
        && read.unwrap_or(0) == 0
        && write.unwrap_or(0) == 0
    {
        return;
    }
    let out = acc.get_or_insert_with(|| json!({}));
    let Some(out) = out.as_object_mut() else {
        return;
    };
    let add = |out: &mut Map<String, Value>, key: &str, delta: u64| {
        let old = out.get(key).and_then(Value::as_u64).unwrap_or(0);
        out.insert(key.into(), json!(old.saturating_add(delta)));
    };
    add(out, "prompt_tokens", prompt);
    add(out, "completion_tokens", completion);
    add(out, "total_tokens", prompt.saturating_add(completion));
    add(out, "reasoning_tokens", reasoning);
    if let Some(n) = read {
        let old = out
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.insert(
            "cache_read_input_tokens".into(),
            json!(old.saturating_add(n)),
        );
    }
    if let Some(n) = write {
        let old = out
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.insert(
            "cache_creation_input_tokens".into(),
            json!(old.saturating_add(n)),
        );
    }
}

/// Apply settled commercial totals to native stream token totals. Trae's
/// billed `input_token` is the cumulative prompt over all calls in a task;
/// for multi-call turns preserve the billed cache share in that same basis so
/// the returned `cached_tokens` never exceeds the returned `prompt_tokens`.
pub fn reconcile_billed_tokens(
    acc: &mut Value,
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
) {
    let Some(out) = acc.as_object_mut() else {
        return;
    };
    if let Some(inp) = input.filter(|n| *n > 0) {
        let completion = out
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.insert("prompt_tokens".into(), json!(inp));
        out.insert("total_tokens".into(), json!(inp.saturating_add(completion)));
        if let Some(cached) = cache_read {
            out.insert("cache_read_input_tokens".into(), json!(cached.min(inp)));
        }
    }
    if let Some(o) = output.filter(|n| *n > 0) {
        let p = out
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.insert("completion_tokens".into(), json!(o));
        out.insert("total_tokens".into(), json!(p.saturating_add(o)));
    }
}

fn effective_usage(raw: &Value) -> Option<Value> {
    let norm = super::agent_native::normalize_usage(raw)?;
    // v5 omits zero-valued cache counters in the public bridge; keep only
    // present upstream fields. The relay's missing fields still mean unknown.
    let mut out = Map::new();
    for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
        if let Some(v) = norm.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    let mut cache_known = false;
    for key in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
        if let Some(v) = raw.get(key).and_then(Value::as_u64) {
            if v > 0 {
                out.insert(key.into(), json!(v));
                cache_known = true;
            }
        }
    }
    if !cache_known {
        // Mirrors the public client's extension flag: Trae often emits zeros
        // or omits cache counters while still billing at cache rates. Do not
        // interpret these zeros as a confirmed cache miss.
        out.insert("magpie_cache_unknown".into(), json!(true));
    }
    if let Some(v) = raw.get("reasoning_tokens").and_then(Value::as_u64) {
        if v > 0 {
            out.insert("reasoning_tokens".into(), json!(v));
        }
    }
    Some(Value::Object(out))
}

pub struct V5Seen {
    missing_history: bool,
    pub calls: Vec<super::convert::ToolFragment>,
    pub pending: Vec<PendingCall>,
    pub finish: String,
    pub error: Option<String>,
    pub stalled: bool,
    pub usage: Option<Value>,
}

async fn read_one_round(
    response: reqwest::Response,
    agg: &mut Option<Value>,
    cont: &mut Option<V5Continuation>,
    template: &Value,
    emit: &mut impl FnMut(V5StreamEvent),
    declared: &[ToolDecl],
) -> Result<V5Seen, ApiError> {
    use futures_util::StreamExt as _;
    let stream = response.bytes_stream();
    tokio::pin!(stream);
    let mut reader = super::gateway::SseReader::new();
    let mut calls: Vec<PendingCall> = Vec::new();
    let mut finished = false;
    let mut queue_open = false;
    let mut progress = std::time::Instant::now();
    let idle_limit = std::time::Duration::from_secs(240);
    let mut seen = V5Seen {
        missing_history: false,
        calls: Vec::new(),
        pending: Vec::new(),
        finish: String::new(),
        error: None,
        stalled: false,
        usage: None,
    };
    while !finished {
        let chunk =
            match tokio::time::timeout(std::time::Duration::from_secs(240), stream.next()).await {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(Some(Err(e))) => {
                    if queue_open {
                        emit(V5StreamEvent::Queue(super::gateway::QueueEvent::End));
                    }
                    return Err(ApiError::upstream(format!("读取 Trae v5 流失败: {e}")));
                }
                Ok(None) => {
                    finished = true;
                    axum::body::Bytes::new()
                }
                Err(_) => {
                    if queue_open {
                        emit(V5StreamEvent::Queue(super::gateway::QueueEvent::End));
                    }
                    seen.stalled = true;
                    return Ok(seen);
                }
            };
        let events = if finished {
            reader.finish()
        } else {
            reader.push(&chunk)
        };
        for ev in events {
            let name = ev.event.as_str();
            let d = &ev.data;
            if let Some(queue) = super::gateway::queue_event(name, d) {
                progress = std::time::Instant::now();
                match queue {
                    super::gateway::QueueEvent::Start | super::gateway::QueueEvent::Update(_) => {
                        queue_open = true
                    }
                    super::gateway::QueueEvent::End => queue_open = false,
                }
                emit(V5StreamEvent::Queue(queue));
                continue;
            }
            if queue_open
                && matches!(
                    name,
                    "reasoning_delta" | "output_text_delta" | "tool_call_delta" | "request_completion" | "error"
                )
            {
                queue_open = false;
                emit(V5StreamEvent::Queue(super::gateway::QueueEvent::End));
            }
            match name {
                "error" => {
                    // Preserve native error code/message and fields such as
                    // extra/plan so callers can distinguish auth, quota, and
                    // model availability. Never include request/response text.
                    let err = super::agent_native::error_message(d);
                    let detail = d.to_string();
                    let detail: String = detail.chars().take(700).collect();
                    seen.error = Some(format!("{err} [{detail}]"));
                    return Ok(seen);
                }
                "context_config" => {
                    let ctx = d
                        .get("context_id")
                        .map(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| v.to_string())
                        })
                        .unwrap_or_default();
                    if !ctx.is_empty() {
                        match cont.as_mut() {
                            Some(c) => c.context_id = ctx,
                            None => {
                                *cont =
                                    Some(V5Continuation::from_template(template, ctx, Vec::new()))
                            }
                        }
                    } else if cont.is_none() {
                        *cont = Some(V5Continuation::from_template(
                            template,
                            String::new(),
                            Vec::new(),
                        ));
                    }
                }
                "history" => {
                    if let Some(c) = cont.as_mut() {
                        c.apply_history(d);
                    }
                }
                "missing_history" => {
                    if queue_open {
                        emit(V5StreamEvent::Queue(super::gateway::QueueEvent::End));
                    }
                    seen.missing_history = true;
                    return Ok(seen);
                }
                "reasoning_delta" => {
                    if let Some(delta) = d
                        .get("delta")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        progress = std::time::Instant::now();
                        emit(V5StreamEvent::Reasoning(delta.to_string()));
                    }
                }
                "output_text_delta" => {
                    if let Some(delta) = d
                        .get("delta")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        progress = std::time::Instant::now();
                        emit(V5StreamEvent::Text(delta.to_string()));
                    }
                }
                "tool_call_delta" => {
                    // Native v5 sends tool_call_id, tool_name, index,
                    // arguments_delta and execution_target on every delta.
                    // tool_call_id is the primary key; index is the fallback;
                    // anonymous continuations require one unambiguous open call.
                    let id = native_call_id(d);
                    let index = parse_u64_field(d, "index");
                    let tool_name = d
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let piece = d.get("arguments_delta").filter(|v| !v.is_null());
                    let target = d.get("execution_target").and_then(Value::as_str);
                    let useful = piece.is_some_and(|p| p.as_str() != Some(""));
                    if !id.is_empty() || index.is_some() || tool_name.is_some() || useful {
                        let slot = native_call_slot(&mut calls, &id, index)?;
                        if id.is_empty() && index.is_none() && calls[slot].name.is_empty() && tool_name.is_none() {
                            return Err(ApiError::upstream("Trae 工具参数没有对应的未完成调用。"));
                        }
                        if calls[slot].index.is_none() {
                            calls[slot].index = index;
                        }
                        if let Some(t) = target {
                            calls[slot].target = t.to_string();
                        }
                        if let Some(name) = tool_name {
                            if calls[slot].name.is_empty() {
                                calls[slot].name = name.to_string();
                            }
                        }
                        if let Some(piece) = piece.filter(|p| p.as_str() != Some("")) {
                            calls[slot].pieces.push(piece.clone());
                        }
                        progress = std::time::Instant::now();
                    }
                }
                "tool_call_done" => {
                    // Terminal marker for one call: {tool_call_id, index, status}.
                    // Attach it to the collected call (or create the slot so a
                    // later delta can fill it). Only "completed" succeeds.
                    let id = native_call_id(d);
                    let index = parse_u64_field(d, "index");
                    let status = d.get("status").and_then(Value::as_str).unwrap_or("");
                    if (!id.is_empty() || index.is_some()) && !status.is_empty() {
                        let slot = native_call_slot(&mut calls, &id, index)?;
                        calls[slot].done_status = Some(status.to_string());
                        if status == "completed" {
                            calls[slot].completed = true;
                        } else {
                            calls[slot].bad_status = Some(status.to_string());
                        }
                        progress = std::time::Instant::now();
                    }
                }
                "token_usage" => {
                    sum_usage(agg, d);
                    seen.usage = agg.clone();
                    progress = std::time::Instant::now();
                }
                "request_completion" => {
                    let status = d
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("completed");
                    let finish = d
                        .get("finish_reason")
                        .or_else(|| d.get("stop_reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    seen.finish = if finish.is_empty() && status == "completed" {
                        "stop".to_string()
                    } else {
                        finish
                    };
                    if status != "completed" && seen.error.is_none() && status != "stop" {
                        seen.error = Some(format!("Trae v5 turn ended with status {status}"));
                    }
                    break;
                }
                _ => {}
            }
        }
        if !finished && progress.elapsed() > idle_limit {
            seen.stalled = true;
            return Ok(seen);
        }
    }
    if queue_open {
        emit(V5StreamEvent::Queue(super::gateway::QueueEvent::End));
    }
    // Native tool calls are materialized only once the turn completes. A
    // declared direct call, or a DeferExecuteTool call unwrapped to a declared
    // client function, is returned; ToolSearch stays internal to the loop.
    //
    // Slots with neither id/index, name, pieces, done marker nor a failed done
    // status are ghosts (for example an event with no usable field) and are not
    // calls.
    let calls: Vec<PendingCall> = calls
        .into_iter()
        .filter(|c| {
            c.bad_status.is_some()
                || !c.id.is_empty()
                || c.index.is_some()
                || !c.name.is_empty()
                || c.done_status.is_some()
                || !c.pieces.is_empty()
        })
        .collect();
    // tool_call_done is the native completion marker. Only "completed" closes a
    // call successfully; a terminal non-completed status is reported explicitly
    // with metadata only (id, index, tool name, status; never arguments).
    if let Some(bad) = calls.iter().find(|c| c.bad_status.is_some()) {
        super::log::write(&format!(
            "trae native v5 tool call not completed id={:?} index={:?} name={:?} status={}",
            bad.id,
            bad.index,
            bad.name,
            bad.bad_status.as_deref().unwrap_or("")
        ));
        return Err(ApiError::upstream(format!(
            "Trae 原生 v5 工具调用未完成: {} status={}",
            if bad.name.is_empty() { &bad.id } else { &bad.name },
            bad.bad_status.as_deref().unwrap_or("")
        )));
    }
    let named_count = calls.iter().filter(|c| !c.name.is_empty()).count();
    let nameless: Vec<String> = calls
        .iter()
        .filter(|c| c.name.is_empty())
        .map(|c| {
            format!(
                "{}#{:?}:{}{}",
                if c.id.is_empty() { "<no-id>" } else { &c.id },
                c.index,
                c.pieces.len(),
                c.done_status
                    .as_deref()
                    .map(|s| format!(":{s}"))
                    .unwrap_or_default()
            )
        })
        .collect();
    // A tool_calls finish with no named call at all (no delta accepted, only
    // done markers, or only nameless fragments) stays an explicit retryable
    // error; it must never degrade into a silent stop.
    if seen.finish == "tool_calls" && named_count == 0 {
        super::log::write(&format!(
            "trae native v5 incomplete tool_calls: no named tool call (nameless={} detail=[{}])",
            nameless.len(),
            nameless.join(",")
        ));
        return Err(ApiError::upstream(
            "Trae 返回了 tool_calls，但缺少完整的工具调用。请重试本轮。",
        ));
    }
    // At least one named call exists beside malformed nameless slots: keep the
    // named calls (partial-success behavior), and record only metadata about
    // what was dropped.
    if named_count > 0 && !nameless.is_empty() {
        super::log::write(&format!(
            "trae native v5 dropped nameless tool calls count={} named={} finish={} detail=[{}]",
            nameless.len(),
            named_count,
            seen.finish,
            nameless.join(",")
        ));
    }
    let pending: Vec<PendingCall> = calls.into_iter().filter(|c| !c.name.is_empty()).collect();
    // A named, non-ToolSearch call implies a tool round even when the finish
    // token was missing or not exactly "tool_calls" (missing finish_reason,
    // "ToolCalls", "function_call", "call"). ToolSearch-only stays internal.
    if seen.finish != "tool_calls" && pending.iter().any(|c| c.name != "ToolSearch") {
        seen.finish = "tool_calls".to_string();
    }
    seen.pending = pending;
    if seen.pending.iter().any(|c| c.name != "ToolSearch") {
        let mut out = Vec::new();
        for call in seen.pending.iter().filter(|c| c.name != "ToolSearch") {
            if call.name == "ToolSearch" {
                continue;
            }
            let id = if call.id.is_empty() {
                format!("call_{}", random_hex(8))
            } else {
                call.id.clone()
            };
            let merged = merge_arguments(&call.pieces);
            let (name, args) = if call.name == "DeferExecuteTool" {
                let tn = merged
                    .get("toolName")
                    .or_else(|| merged.get("tool_name"))
                    .or_else(|| merged.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let params = merged
                    .get("params")
                    .or_else(|| merged.get("arguments"))
                    .or_else(|| merged.get("input"))
                    .or_else(|| merged.get("args"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let params = match params {
                    Value::String(raw) => serde_json::from_str::<Value>(&raw)
                        .unwrap_or_else(|_| json!({"input": raw})),
                    other => other,
                };
                let params = if params.is_object() {
                    params
                } else {
                    json!({})
                };
                let Some(decl) = resolve_declared(declared, &tn, false) else {
                    return Err(ApiError::upstream(format!(
                        "Trae 原生 v5 请求执行了未声明的客户端工具: {tn}"
                    )));
                };
                (decl.name.clone(), params)
            } else {
                let Some(decl) = resolve_declared(declared, &call.name, false) else {
                    continue;
                };
                (decl.name.clone(), Value::Object(merged))
            };
            out.push(super::convert::ToolFragment {
                index: out.len() as u32,
                id,
                name,
                arguments: args.to_string(),
            });
        }
        seen.calls = out;
    }
    Ok(seen)
}

fn internal_search_names(call: &PendingCall) -> Vec<String> {
    let args = merge_arguments(&call.pieces);
    if let Some(arr) = args
        .get("tool_names")
        .or_else(|| args.get("names"))
        .and_then(Value::as_array)
    {
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    } else if let Some(one) = args
        .get("tool_name")
        .or_else(|| args.get("query"))
        .and_then(Value::as_str)
    {
        vec![one.to_string()]
    } else {
        Vec::new()
    }
}

/// Drive native v5 stream and its internal tool discovery rounds; emits only
/// client-facing events. A continuation sender re-seals each round for the
/// same account and sends it to the same v5 endpoint.
pub async fn run_v5_stream(
    first: (
        reqwest::Response,
        super::gateway::NativeReceipt,
        Vec<ToolDecl>,
    ),
    send_continuation: impl for<'a> Fn(
        SealedRequest,
        &'a str,
        &'a str,
        &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<reqwest::Response, ApiError>,
    >,
    settle_usage: impl FnOnce() -> futures_util::future::BoxFuture<
        'static,
        Result<Option<super::gateway::SettledUsage>, String>,
    >,
    mut emit: impl FnMut(V5StreamEvent) -> Result<(), ApiError>,
) -> Result<V5Continuation, ApiError> {
    let (mut response, mut receipt, declared) = first;
    let mut template = receipt.template.clone();
    let mut cont = Some(receipt.continuation.clone());
    let token = receipt.token.clone();
    let uid = receipt.uid.clone();
    let base_url = receipt.base_url.clone();
    let mut agg: Option<Value> = None;
    let mut settle_usage = Some(settle_usage);
    let mut output_started = false;
    for _round in 0..MAX_DISCOVERY_ROUNDS {
        let mut emit_error: Option<ApiError> = None;
        let seen = {
            let sink = &mut emit;
            let mut forward = |ev: V5StreamEvent| {
                if !matches!(&ev, V5StreamEvent::Queue(_)) {
                    output_started = true;
                }
                if emit_error.is_none() {
                    if let Err(e) = sink(ev) {
                        emit_error = Some(e);
                    }
                }
            };
            read_one_round(
                response,
                &mut agg,
                &mut cont,
                &template,
                &mut forward,
                &declared,
            )
            .await?
        };
        if let Some(e) = emit_error {
            return Err(e);
        }
        if seen.missing_history {
            let missing = || ApiError::upstream("Trae 历史引用失效，请重试本轮。");
            let backup = receipt.recovery.take().ok_or_else(missing)?;
            backup.history.forget(&receipt.continuation.history_ids);
            if output_started || _round != 0 || agg.is_some() {
                return Err(missing());
            }
            let req = backup.request;
            let (mut full, _, _, _) = build_v5_request_sticky_with_images(
                &req.requested_model, &req.messages, &req.tools, req.choice.as_ref(),
                req.effort, &uid, &req.session_seed, Utc::now(), backup.images.as_ref(),
            )?;
            full["turn"] = template["turn"].clone();
            template = full;
            cont = Some(V5Continuation::from_template(&template, String::new(), vec![]));
            super::log::write("trae v5 missing_history: resending full input before output");
            response = send_continuation(super::agent_native::seal_value(&template)?, &token, &uid, &base_url).await?;
            continue;
        }
        if seen.stalled {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "Trae 原生 v5 长时间没有输出进度。",
            ));
        }
        if let Some(err) = seen.error {
            return Err(ApiError::upstream(format!("Trae v5 原生错误: {err}")));
        }
        if seen.finish.is_empty() {
            return Err(ApiError::upstream("Trae 原生 v5 在回合完成前中断。"));
        }
        if !seen.calls.is_empty() {
            let settled = match settle_usage.take() {
                Some(settle) => settle().await,
                None => Ok(None),
            };
            match settled {
                Ok(Some(bill)) => {
                    if let Some(raw) = agg.as_mut() {
                        reconcile_billed_tokens(
                            raw,
                            bill.input_tokens,
                            bill.output_tokens,
                            bill.cache_read,
                        );
                        if raw
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                            == 0
                        {
                            if let Some(w) = bill.cache_write {
                                raw["cache_creation_input_tokens"] = json!(w);
                            }
                        }
                    }
                    emit(V5StreamEvent::Settlement(Some(bill)))?;
                }
                Ok(None) => emit(V5StreamEvent::Settlement(None))?,
                Err(_) => emit(V5StreamEvent::Settlement(None))?,
            }
            if let Some(effective) = agg.as_ref().and_then(effective_usage) {
                emit(V5StreamEvent::Usage(effective))?;
            }
            let finish = seen.finish;
            // Only confirmed native DeferExecuteTool IDs can be referenced by
            // the next input.tool_results. Synthetic IDs require full replay.
            if !seen.calls.iter().all(|out| seen.pending.iter().any(|p|
                p.id == out.id && p.name == "DeferExecuteTool"
            )) {
                if let Some(c) = cont.as_mut() {
                    c.can_resume = false;
                }
            }
            emit(V5StreamEvent::ToolCalls(seen.calls))?;
            emit(V5StreamEvent::Done {
                finish_reason: Some(finish),
                tool_calls: true,
            })?;
            return cont.ok_or_else(|| ApiError::upstream("Trae 缺少本轮上下文"));
        }
        let searches: Vec<&PendingCall> = seen
            .pending
            .iter()
            .filter(|c| c.name == "ToolSearch")
            .collect();
        let deferred: Vec<&PendingCall> = seen
            .pending
            .iter()
            .filter(|c| c.name == "DeferExecuteTool")
            .collect();
        if seen.finish == "tool_calls" && !searches.is_empty() && deferred.is_empty() {
            let ctx = cont
                .as_mut()
                .ok_or_else(|| ApiError::upstream("Trae 原生 v5 缺少工具轮次上下文。"))?;
            if ctx.context_id.trim().is_empty() {
                return Err(ApiError::upstream(
                    "Trae 原生 v5 流未返回 context_id，无法继续工具发现。",
                ));
            }
            let mut results = Vec::new();
            for call in searches {
                results.push(json!({
                    "tool_call_id": if call.id.is_empty() { format!("call_{}", random_hex(8)) } else { call.id.clone() },
                    "tool_name": "ToolSearch", "status": "success",
                    "content": tool_search_text(&internal_search_names(call), &declared), "is_truncated": false,
                }));
            }
            let sealed = build_continuation(ctx, Value::Array(results))?;
            response = send_continuation(sealed, &token, &uid, &base_url).await?;
            continue;
        }
        if seen.finish == "tool_calls" && !seen.pending.is_empty() {
            // Any tool call not mapped to a declared client tool is explicit.
            let names = seen
                .pending
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ApiError::upstream(format!(
                "Trae 原生 v5 调用了当前客户端未声明的工具: {names}"
            )));
        }
        if seen.pending.iter().any(|c| c.name == "ToolSearch") {
            return Err(ApiError::upstream("Trae 原生 v5 的工具发现未完成。"));
        }
        let settled = match settle_usage.take() {
            Some(settle) => settle().await,
            None => Ok(None),
        };
        match settled {
            Ok(Some(bill)) => {
                if let Some(raw) = agg.as_mut() {
                    reconcile_billed_tokens(
                        raw,
                        bill.input_tokens,
                        bill.output_tokens,
                        bill.cache_read,
                    );
                    if let Some(w) = bill.cache_write {
                        if raw
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                            == 0
                        {
                            raw["cache_creation_input_tokens"] = json!(w);
                        }
                    }
                }
                emit(V5StreamEvent::Settlement(Some(bill)))?;
            }
            Ok(None) => emit(V5StreamEvent::Settlement(None))?,
            Err(_) => emit(V5StreamEvent::Settlement(None))?,
        }
        if let Some(effective) = agg.as_ref().and_then(effective_usage) {
            emit(V5StreamEvent::Usage(effective))?;
        }
        emit(V5StreamEvent::Done {
            finish_reason: Some(seen.finish),
            tool_calls: false,
        })?;
        return cont.ok_or_else(|| ApiError::upstream("Trae 缺少本轮上下文"));
    }
    Err(ApiError::upstream("Trae 原生 v5 的工具发现轮次超过上限。"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::effort::Effort;

    fn decode(value: &SealedRequest) -> Value {
        let root = super::super::agent_native::reveal_root_key().unwrap();
        let plain = super::super::agent_native::unseal_with(value, &root).unwrap();
        serde_json::from_str(&plain).unwrap()
    }

    #[test]
    fn v5_request_uses_official_template_and_base_model() {
        let messages = vec![
            json!({"role":"system","content":"Follow project rules."}),
            json!({"role":"user","content":[{"type":"text","text":"Reply OK"}]}),
        ];
        let tools = vec![
            json!({"type":"function","function":{"name":"echo","description":"Echo text","parameters":{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}}}),
        ];
        let now = Utc::now();
        let (t, sealed, model, declared) = build_v5_request(
            "deepseek-v4.1-flash-1214",
            &messages,
            &tools,
            None,
            Effort::Auto,
            "123456789012345",
            now,
        )
        .unwrap();
        let plain = decode(&sealed);
        assert_eq!(
            plain["run_context"]["agent"]["model_name"],
            "deepseek-v4.1-flash-1214"
        );
        assert_eq!(
            plain["run_context"]["agent"]["config_name"],
            "deepseek-v4.1-flash-1214"
        );
        assert_eq!(plain["run_context"]["agent"]["function"], "solo_agent");
        assert_eq!(plain["options"]["reasoning_effort_level"], "high");
        assert_eq!(plain["history_id_list"], json!([]));
        assert_eq!(
            plain["input"]["user_message"]["messages"][0]["type"],
            "text"
        );
        assert_eq!(
            plain["input"]["user_message"]["messages"][0]["text_content"],
            "Follow project rules.\n\nUser: Reply OK"
        );
        assert_eq!(
            plain["run_context"]["capabilities"]["mcp_tool_names"],
            json!({"client": ["echo"]})
        );
        assert_eq!(
            plain["run_context"]["capabilities"]["available_tool_list"],
            json!(["ToolSearch", "DeferExecuteTool"])
        );
        let upstream = &plain["run_context"]["capabilities"]["mcp_tools"][0];
        assert_eq!(upstream["defer_loading_server_name"], "client");
        assert_eq!(upstream["tools"][0]["full_label"], "echo");
        assert_eq!(
            upstream["tools"][0]["input_schema"],
            r#"{"properties":{"value":{"type":"string"}},"required":["value"],"type":"object"}"#
        );
        assert_eq!(declared.len(), 1);
        assert_eq!(model.level, "high");
        let vars: Value = serde_json::from_str(
            plain["run_context"]["base_render_context"]["render_context"]["variables"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(vars["unique_user_id"], "123456789012345");
        assert_eq!(vars["raw_input"], "Follow project rules.\n\nUser: Reply OK");
        assert_eq!(t["turn"]["conversation_id"].as_str().unwrap().len(), 32);
        let device = crate::relay::gateway::DeviceIdentity {
            device_id: "123456789012345".into(),
            machine_id: "mid".into(),
            brand: "83DG".into(),
            cpu: "Intel".into(),
            device_type: "windows".into(),
            os_version: "Windows 11".into(),
        };
        let headers = v5_headers("secret-tok", "1.107.1", &device, &sealed);
        let header = |n: &str| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.as_str())
                .unwrap()
        };
        assert_eq!(header("x-ide-version"), "1.107.1");
        assert_eq!(header("x-app-version"), V5_VERSION);
        assert_eq!(header("app-version"), V5_VERSION);
        assert_eq!(header("x-ide-version-code"), "20261222");
        assert_eq!(header("x-request-pin"), sealed.pin);
        assert_eq!(header("x-requested-at"), sealed.at);
        assert_eq!(header("authorization"), "Cloud-IDE-JWT secret-tok");
        assert_eq!(header("x-device-id"), "123456789012345");
        assert_eq!(header("x-machine-id"), "mid");
        assert!(!headers
            .iter()
            .any(|(k, _)| k.to_ascii_lowercase().contains("helios")
                || k.to_ascii_lowercase().contains("medusa")));
        // The sealed body does not expose bearer token in clear base64 text.
        assert!(!sealed.body.contains("secret-tok"));
        assert!(
            t["input"]["user_message"]["materials"]["chat_memory_context"]["recent_topics"]
                .is_array()
        );
    }

    fn picture_url(payload: &str) -> String {
        format!("data:image/png;base64,{payload}")
    }

    fn picture_sha(url: &str) -> String {
        super::super::media::parse_data_url(url).unwrap().sha256
    }

    #[test]
    fn v5_image_parts_follow_the_text_and_use_image_ids_in_order() {
        let a = picture_url("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=");
        let b = picture_url("AAAA");
        let messages = vec![
            json!({"role":"system","content":"Be brief."}),
            json!({"role":"user","content":[
                {"type":"text","text":"what is this?"},
                {"type":"image_url","image_url":{"url":a}},
                {"type":"image_url","image_url":{"url":b}}
            ]}),
        ];
        let mut ids = BTreeMap::new();
        ids.insert(picture_sha(&a), "store/a.png".to_string());
        ids.insert(picture_sha(&b), "override/b".to_string());
        let now = Utc::now();
        let (_, sealed, _, _) = build_v5_request_with_images(
            "deepseek-v4.1-flash-1214",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            now,
            &ids,
        )
        .unwrap();
        let plain = decode(&sealed);
        let parts = plain["input"]["user_message"]["messages"].as_array().unwrap();
        assert_eq!(parts.len(), 3, "one text part then one image part per picture");
        assert_eq!(parts[0]["type"], "text");
        let text = parts[0]["text_content"].as_str().unwrap();
        assert!(text.contains("what is this?"), "prompt keeps the question: {text}");
        assert!(text.contains("[Image #1]") && text.contains("[Image #2]"), "placeholders in order: {text}");
        assert_eq!(parts[1]["type"], "image");
        assert_eq!(parts[1]["image_id"], "store/a.png");
        assert_eq!(parts[2]["type"], "image");
        assert_eq!(parts[2]["image_id"], "override/b");
        // No raw base64 of the pictures leaks into the prompt text.
        assert!(!text.contains("iVBORw0KGgo"));
    }

    #[test]
    fn v5_image_only_turn_sends_image_part_and_no_empty_text() {
        let a = picture_url("AAAA");
        let messages = vec![json!({"role":"user","content":[
            {"type":"image_url","image_url":{"url":a}}
        ]})];
        let mut ids = BTreeMap::new();
        ids.insert(picture_sha(&a), "store/only.png".to_string());
        let (_, sealed, _, _) = build_v5_request_with_images(
            "deepseek-v4.1-flash-1214",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            Utc::now(),
            &ids,
        )
        .unwrap();
        let plain = decode(&sealed);
        let parts = plain["input"]["user_message"]["messages"].as_array().unwrap();
        // The placeholder line "User: [Image #1]" stays in the text part; the
        // image part follows it. This matches the client's own message list.
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text_content"], "User: [Image #1]");
        assert_eq!(parts[1]["type"], "image");
        assert_eq!(parts[1]["image_id"], "store/only.png");
    }

    #[test]
    fn v5_missing_image_id_marks_unseen_and_sends_no_image_part() {
        let a = picture_url("AAAA");
        let b = picture_url("BBBB");
        let messages = vec![json!({"role":"user","content":[
            {"type":"text","text":"compare"},
            {"type":"image_url","image_url":{"url":a}},
            {"type":"image_url","image_url":{"url":b}}
        ]})];
        // Only one of the two pictures has an upload id: the whole turn goes
        // text-only with both marked unseen, never one picture silently gone.
        let mut ids = BTreeMap::new();
        ids.insert(picture_sha(&a), "store/a.png".to_string());
        let (_, sealed, _, _) = build_v5_request_with_images(
            "deepseek-v4.1-flash-1214",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            Utc::now(),
            &ids,
        )
        .unwrap();
        let plain = decode(&sealed);
        let parts = plain["input"]["user_message"]["messages"].as_array().unwrap();
        assert_eq!(parts.len(), 1, "text only, no image part");
        let text = parts[0]["text_content"].as_str().unwrap();
        assert!(!text.contains("[Image #"));
        assert_eq!(text.matches(super::super::media::UNSEEN_IMAGE_MARKER).count(), 2);
        assert!(text.contains("compare"));
    }

    #[test]
    fn v5_remote_link_image_is_marked_unseen_not_uploaded() {
        let messages = vec![json!({"role":"user","content":[
            {"type":"text","text":"look"},
            {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
        ]})];
        let ids = BTreeMap::new();
        let (_, sealed, _, _) = build_v5_request_with_images(
            "deepseek-v4.1-flash-1214",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            Utc::now(),
            &ids,
        )
        .unwrap();
        let plain = decode(&sealed);
        let parts = plain["input"]["user_message"]["messages"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        let text = parts[0]["text_content"].as_str().unwrap();
        assert!(text.contains(super::super::media::UNSEEN_IMAGE_MARKER));
        assert!(!text.contains("https://example.com/a.png"));
    }

    #[test]
    fn v5_text_only_request_is_unchanged_by_the_image_feature() {
        let messages = vec![json!({"role":"user","content":"hi"})];
        let (plain, _, _, _) = build_v5_request(
            "deepseek-v4.1-flash-1214",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            Utc::now(),
        )
        .unwrap();
        let parts = plain["input"]["user_message"]["messages"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text_content"], "User: hi");
    }

    #[test]
    fn v5_picture_in_a_tool_result_is_uploaded_and_visible() {
        let a = picture_url("AAAA");
        let messages = vec![
            json!({"role":"user","content":"read the screenshot"}),
            json!({"role":"assistant","content":"reading","tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{\"path\":\"shot.png\"}"}}]}),
            json!({"role":"tool","tool_call_id":"c1","name":"read","content":[
                {"type":"text","text":"Read image"},
                {"type":"image_url","image_url":{"url":a}}
            ]}),
        ];
        let mut ids = BTreeMap::new();
        ids.insert(picture_sha(&a), "store/tool-shot.png".to_string());
        let (_, sealed, _, _) = build_v5_request_with_images(
            "deepseek-v4.1-flash-1214",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            Utc::now(),
            &ids,
        )
        .unwrap();
        let plain = decode(&sealed);
        let parts = plain["input"]["user_message"]["messages"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "text plus the tool picture");
        let text = parts[0]["text_content"].as_str().unwrap();
        assert!(text.contains("read the screenshot"));
        assert!(text.contains("Tool result (call_id=c1, name=read):"));
        assert!(text.contains("[Image #1]"), "tool picture placeholder: {text}");
        assert_eq!(parts[1]["type"], "image");
        assert_eq!(parts[1]["image_id"], "store/tool-shot.png");
    }

    #[test]
    fn tool_choice_none_and_named_tools_filter_declarations() {
        let tools = vec![
            json!({"type":"function","function":{"name":"alpha","parameters":{}}}),
            json!({"type":"function","function":{"name":"beta","parameters":{"type":"object"}}}),
        ];
        let one = declared_tools(&tools, Some(&json!("beta")));
        assert_eq!(
            one.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["beta"]
        );
        assert!(declared_tools(&tools, Some(&json!("none"))).is_empty());
        assert_eq!(declared_tools(&tools, Some(&json!("auto"))).len(), 2);
        // Same tools in a different client order must produce the identical
        // declarations and prompt prefix so the provider can reuse its cache.
        let reversed = vec![tools[1].clone(), tools[0].clone()];
        let ordered = declared_tools(&tools, None);
        let reordered = declared_tools(&reversed, None);
        assert_eq!(
            ordered.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
        assert_eq!(
            reordered.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
        let (first, first_sealed, _, _) = build_v5_request(
            "deepseek-v4.1-flash-1214",
            &[json!({"role":"user","content":"Hello"})],
            &tools,
            None,
            Effort::Low,
            "123456789012345",
            Utc::now(),
        )
        .unwrap();
        let (second, second_sealed, _, _) = build_v5_request(
            "deepseek-v4.1-flash-1214",
            &[json!({"role":"user","content":"Hello"})],
            &reversed,
            None,
            Effort::Low,
            "123456789012345",
            Utc::now(),
        )
        .unwrap();
        let a = decode(&first_sealed);
        let b = decode(&second_sealed);
        assert_eq!(
            a["run_context"]["capabilities"]["mcp_tool_names"],
            b["run_context"]["capabilities"]["mcp_tool_names"]
        );
        assert_eq!(
            a["input"]["user_message"]["messages"],
            b["input"]["user_message"]["messages"]
        );
        assert_eq!(
            first["run_context"]["capabilities"]["mcp_tools"][0]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            vec!["alpha".to_string(), "beta".to_string()]
        );
        let _ = second;
        let messages = vec![json!({"role":"user","content":"Hello"})];
        let (_, _, _, declared) = build_v5_request(
            "glm-5.3-flash",
            &messages,
            &tools,
            Some(&json!("none")),
            Effort::Low,
            "123456789012345",
            Utc::now(),
        )
        .unwrap();
        assert!(declared.is_empty());
    }

    #[test]
    fn v5_meta_model_alias_and_function_families_are_mapped() {
        assert_eq!(canonical_model("Doubao_1_6"), "Doubao-Seed-Code");
        assert_eq!(canonical_model("doubao-for-auto"), "Doubao-Seed-Code");
        let glm = resolve_model("glm-5.3-flash", Effort::Auto).unwrap();
        assert_eq!(glm.function, "solo_agent");
        assert_eq!(glm.level, "high");
        let deep_effort = resolve_model("deepseek-v4.1-flash-1214", Effort::Xhigh).unwrap();
        assert_eq!(deep_effort.level, "max");
        let max_on_two_tier = resolve_model("doubao-seed-2.2-turbo", Effort::Max).unwrap();
        assert_eq!(max_on_two_tier.level, "high");
        let glm5 = resolve_model("glm-5", Effort::Max).unwrap();
        assert_eq!(glm5.function, "solo_coder");
        assert_eq!(glm5.level, "high");
        assert!(resolve_model("no-such-model", Effort::Auto).is_none());
    }

    #[test]
    fn native_mcp_search_schema_and_execution_unwrapping_are_declared_only() {
        let tools = declared_tools(
            &[
                json!({"type":"function","function":{"name":"read_file","description":"Read a file","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}),
            ],
            None,
        );
        let text = tool_search_text(&["read_file".to_string()], &tools);
        assert!(text.starts_with("Found 1 tool(s)."));
        assert!(text.contains("Parameters:\n```json"));
        assert!(resolve_declared(&tools, "read_file", false).is_some());
        assert!(resolve_declared(&tools, "write_file", false).is_none());
        assert!(resolve_declared(&tools, "readfile", true).is_some());
        let args = merge_arguments(&[
            json!({"toolName":"read_file","params":{"command":"echo "}}),
            json!({"params":{"nested":{"x":"ab"}}}),
            json!({"params":{"nested":{"x":"cd"}}}),
        ]);
        assert_eq!(args["toolName"], "read_file");
        let params = &args["params"];
        assert_eq!(params["command"], "echo ");
        assert_eq!(params["nested"]["x"], "abcd");
        let pieces = vec![
            json!({"toolName":"read_file","params":{"path":"first"}}),
            json!({"params":{"path":"first-and-more"}}),
        ];
        let merged = merge_arguments(&pieces);
        assert_eq!(merged["params"]["path"], "first-and-more");
    }

    #[tokio::test]
    async fn v5_plan_array_deltas_keep_all_items_and_fields() {
        let mut wire = String::new();
        for delta in [
            json!({"toolName":"update_plan"}),
            json!({"params":{"items":[{"content":""}]}}),
            json!({"params":{"items":[{"content":"alpha","status":"pending"},{}]}}),
            json!({"params":{"items":[{},{"content":"beta","status":"pending"}]}}),
            json!({"params":{"items":[{},{},{"content":"gam","status":""}]}}),
            json!({"params":{"items":[{},{},{"content":"ma","status":"pending"}]}}),
        ] {
            let data = json!({"tool_name":"DeferExecuteTool","tool_call_id":"p1",
                "arguments_delta":delta.to_string()});
            wire.push_str(&format!("event: tool_call_delta\ndata: {data}\n\n"));
        }
        let end = "event: request_completion\ndata: {\"finish_reason\":\"tool_calls\"}\n\n";
        wire.push_str(end);
        let declared = declared_tools(&[json!({"type":"function","function":{"name":"update_plan"}})], None);
        let response = axum::http::Response::new(wire).into();
        let seen = read_one_round(response, &mut None, &mut None, &json!({}), &mut |_| {}, &declared)
            .await.unwrap();
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["items"], json!([
            {"content":"alpha","status":"pending"},
            {"content":"beta","status":"pending"},
            {"content":"gamma","status":"pending"}
        ]));
        let response = axum::http::Response::new(end).into();
        assert!(read_one_round(response, &mut None, &mut None, &json!({}), &mut |_| {}, &declared)
            .await.is_err());
    }

    // ---- native v5 tool_call_delta / tool_call_done materialization ----------
    // Mock SSE sequences follow the observed native v5 event shapes:
    // tool_call_delta {tool_call_id, tool_name, index, execution_target,
    // arguments_delta} and tool_call_done {tool_call_id, index, status}, closed
    // by request_completion {finish_reason, status}.

    fn tc_wire(events: &[(&str, Value)]) -> String {
        let mut wire = String::new();
        for (name, data) in events {
            wire.push_str(&format!("event: {name}\ndata: {data}\n\n"));
        }
        wire
    }

    fn tc_delta(id: &str, index: u64, name: &str, args: &str) -> (&'static str, Value) {
        ("tool_call_delta", json!({
            "tool_call_id": id, "tool_name": name, "index": index,
            "execution_target": "client", "arguments_delta": args,
        }))
    }

    fn tc_done(id: &str, index: u64, status: &str) -> (&'static str, Value) {
        ("tool_call_done", json!({"tool_call_id": id, "index": index, "status": status}))
    }

    fn tc_completion(finish: &str) -> (&'static str, Value) {
        ("request_completion", json!({"finish_reason": finish, "status": "completed"}))
    }

    fn tc_decls() -> Vec<ToolDecl> {
        declared_tools(
            &[
                json!({"type":"function","function":{"name":"Bash","description":"Run a shell command","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}}),
                json!({"type":"function","function":{"name":"Read","description":"Read a file","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}),
            ],
            None,
        )
    }

    async fn tc_round(wire: &str, declared: &[ToolDecl]) -> Result<V5Seen, ApiError> {
        let response = axum::http::Response::new(wire.to_string()).into();
        read_one_round(response, &mut None, &mut None, &json!({}), &mut |_| {}, declared).await
    }

    #[test]
    fn history_replaces_in_order_without_duplicate_ids() {
        let mut c = V5Continuation::from_template(&json!({}), "ctx".into(),
            vec!["a".into(), "b".into(), "c".into()]);
        let event = json!({"history":{"history_id":"compact"},"replaces_history_ids":["a","b"]});
        c.apply_history(&event);
        c.apply_history(&event);
        assert_eq!(c.history_ids, ["compact","c"]);
        assert_eq!(c.added_history, 1);
    }

    #[test]
    fn anonymous_delta_requires_one_open_call() {
        let mut calls = vec![];
        native_call_slot(&mut calls, "a", Some(0)).unwrap();
        native_call_slot(&mut calls, "b", Some(1)).unwrap();
        assert!(native_call_slot(&mut calls, "", None).is_err());
        assert!(native_call_slot(&mut calls, "c", Some(1)).is_err());
        assert!(native_call_slot(&mut calls, "a", Some(1)).is_err());
        calls[1].done_status = Some("completed".into());
        assert_eq!(native_call_slot(&mut calls, "", None).unwrap(), 0);
    }

    #[tokio::test]
    async fn v5_two_defer_deltas_with_done_complete_one_bash_call() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            ("reasoning_done", json!({})),
            tc_delta("call_00_A", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\","),
            tc_delta("call_00_A", 0, "DeferExecuteTool", "\"params\":{\"command\":\"echo 1\"}}"),
            ("token_usage", json!({"prompt_tokens":100,"completion_tokens":5,"total_tokens":105})),
            tc_done("call_00_A", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.pending[0].id, "call_00_A");
        assert_eq!(seen.pending[0].index, Some(0));
        assert_eq!(seen.pending[0].done_status.as_deref(), Some("completed"));
        assert!(seen.pending[0].completed);
        assert!(seen.pending[0].bad_status.is_none());
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
        assert_eq!(seen.calls[0].id, "call_00_A");
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["command"], "echo 1");
    }

    #[tokio::test]
    async fn v5_fragment_without_id_or_name_merges_by_index() {
        let declared = tc_decls();
        // First delta is complete; the follow-up carries only index, target and
        // arguments (no tool_call_id, no tool_name). 0.1.23 used to 502 here.
        let wire = tc_wire(&[
            tc_delta("call_00_F4", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\","),
            ("tool_call_delta", json!({"index":0,"execution_target":"client","arguments_delta":"\"params\":{\"command\":\"echo 1\"}}"})),
            tc_done("call_00_F4", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.pending[0].id, "call_00_F4");
        assert_eq!(seen.pending[0].pieces.len(), 2, "both pieces must be kept");
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["command"], "echo 1");
    }

    #[tokio::test]
    async fn v5_done_only_with_tool_calls_finish_is_explicit_502() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            tc_done("call_00_F5", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let err = tc_round(&wire, &declared).await.err().expect("must be an explicit error");
        assert_eq!(err.status, axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(err.message, "Trae 返回了 tool_calls，但缺少完整的工具调用。请重试本轮。");
    }

    #[tokio::test]
    async fn v5_empty_tool_name_string_with_tool_calls_finish_is_explicit_502() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            ("tool_call_delta", json!({
                "tool_call_id": "call_00_F11", "tool_name": "", "index": 0,
                "arguments_delta": "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}",
            })),
            tc_done("call_00_F11", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let err = tc_round(&wire, &declared).await.err().expect("must be an explicit error");
        assert_eq!(err.status, axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(err.message, "Trae 返回了 tool_calls，但缺少完整的工具调用。请重试本轮。");
    }

    #[tokio::test]
    async fn v5_done_status_not_completed_is_error_not_success() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            tc_delta("call_00_F6", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}"),
            tc_done("call_00_F6", 0, "cancelled"),
            tc_completion("tool_calls"),
        ]);
        let err = tc_round(&wire, &declared).await.err().expect("cancelled call must not run");
        assert_eq!(err.status, axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(err.message, "Trae 原生 v5 工具调用未完成: DeferExecuteTool status=cancelled");
    }

    #[tokio::test]
    async fn v5_done_only_not_completed_reports_id_and_status() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            tc_done("call_00_F6B", 0, "failed"),
            tc_completion("tool_calls"),
        ]);
        let err = tc_round(&wire, &declared).await.err().expect("failed call must be reported");
        assert_eq!(err.message, "Trae 原生 v5 工具调用未完成: call_00_F6B status=failed");
    }

    #[tokio::test]
    async fn v5_named_call_without_finish_reason_infers_tool_calls() {
        let declared = tc_decls();
        // request_completion carries status=completed but omits finish_reason;
        // 0.1.23 turned this into finish="stop" and silently dropped the call.
        let wire = tc_wire(&[
            tc_delta("call_00_FA", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}"),
            tc_done("call_00_FA", 0, "completed"),
            ("request_completion", json!({"status": "completed"})),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.finish, "tool_calls");
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["command"], "echo 1");
    }

    #[tokio::test]
    async fn v5_unknown_finish_token_with_named_call_infers_tool_calls() {
        let declared = tc_decls();
        for finish in ["ToolCalls", "function_call", "call"] {
            let wire = tc_wire(&[
                tc_delta("call_00_FM", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}"),
                tc_done("call_00_FM", 0, "completed"),
                tc_completion(finish),
            ]);
            let seen = tc_round(&wire, &declared).await.unwrap();
            assert_eq!(seen.finish, "tool_calls", "finish={finish}");
            assert_eq!(seen.calls.len(), 1, "finish={finish}");
            assert_eq!(seen.calls[0].name, "Bash", "finish={finish}");
        }
    }

    #[tokio::test]
    async fn v5_tool_search_only_round_is_not_inferred_as_tool_calls() {
        let declared = tc_decls();
        // ToolSearch-only without a finish token stays internal (no inference);
        // with finish=tool_calls it still reaches the discovery loop.
        let wire = tc_wire(&[
            tc_delta("s1", 0, "ToolSearch", "{\"tool_names\":[\"Bash\"]}"),
            tc_done("s1", 0, "completed"),
            ("request_completion", json!({"status": "completed"})),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.finish, "stop");
        assert!(seen.calls.is_empty());
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.pending[0].name, "ToolSearch");
    }

    #[tokio::test]
    async fn v5_parallel_two_calls_with_two_dones_return_two_calls() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            tc_delta("call_00_7A", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo A\"}}"),
            tc_delta("call_00_7B", 1, "DeferExecuteTool", "{\"toolName\":\"Read\",\"params\":{\"path\":\"a\"}}"),
            tc_done("call_00_7A", 0, "completed"),
            tc_done("call_00_7B", 1, "completed"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 2);
        assert_eq!(seen.pending[0].id, "call_00_7A");
        assert_eq!(seen.pending[1].id, "call_00_7B");
        assert!(seen.pending.iter().all(|c| c.completed));
        assert_eq!(seen.calls.len(), 2);
        assert_eq!(seen.calls[0].name, "Bash");
        assert_eq!(seen.calls[1].name, "Read");
        let a0: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        let a1: Value = serde_json::from_str(&seen.calls[1].arguments).unwrap();
        assert_eq!(a0["command"], "echo A");
        assert_eq!(a1["path"], "a");
    }

    #[tokio::test]
    async fn v5_done_before_delta_same_id_still_resolves() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            tc_done("call_00_F8", 0, "completed"),
            tc_delta("call_00_F8", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.pending[0].id, "call_00_F8");
        assert!(seen.pending[0].completed);
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["command"], "echo 1");
    }

    #[tokio::test]
    async fn v5_only_completion_tool_calls_without_delta_is_explicit_502() {
        let declared = tc_decls();
        let wire = tc_wire(&[tc_completion("tool_calls")]);
        let err = tc_round(&wire, &declared).await.err().expect("must be an explicit error");
        assert_eq!(err.status, axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(err.message, "Trae 返回了 tool_calls，但缺少完整的工具调用。请重试本轮。");
    }

    #[tokio::test]
    async fn v5_named_call_with_malformed_sibling_keeps_named_and_logs_drop() {
        let declared = tc_decls();
        // index=1 opens a nameless slot; the named Bash call at index=0 must
        // still run, and only the nameless slot is dropped.
        let wire = tc_wire(&[
            ("tool_call_delta", json!({"index":1,"arguments_delta":"{\"command\":\"echo orphan\"}"})),
            tc_delta("call_00_7C", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}"),
            tc_done("call_00_7C", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.pending[0].id, "call_00_7C");
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["command"], "echo 1");
    }

    #[tokio::test]
    async fn v5_nameless_ghost_with_no_fields_is_not_a_call() {
        let declared = tc_decls();
        // A tool_call_delta with no id, index, name or arguments has no usable
        // field and must not turn a valid named call into a 502.
        let wire = tc_wire(&[
            ("tool_call_delta", json!({})),
            tc_delta("call_00_G", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\",\"params\":{\"command\":\"echo 1\"}}"),
            tc_done("call_00_G", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
    }

    #[tokio::test]
    async fn v5_later_delta_without_name_same_id_keeps_arguments() {
        let declared = tc_decls();
        let wire = tc_wire(&[
            tc_delta("call_00_F3", 0, "DeferExecuteTool", "{\"toolName\":\"Bash\","),
            ("tool_call_delta", json!({"tool_call_id":"call_00_F3","index":0,"arguments_delta":"\"params\":{\"command\":\"echo 1\"}}"})),
            tc_done("call_00_F3", 0, "completed"),
            tc_completion("tool_calls"),
        ]);
        let seen = tc_round(&wire, &declared).await.unwrap();
        assert_eq!(seen.pending.len(), 1);
        assert_eq!(seen.pending[0].name, "DeferExecuteTool");
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].name, "Bash");
        let args: Value = serde_json::from_str(&seen.calls[0].arguments).unwrap();
        assert_eq!(args["command"], "echo 1");
    }

    #[test]
    fn v5_usage_sums_loop_calls_and_marks_placeholders_unknown() {
        let mut agg = None;
        sum_usage(
            &mut agg,
            &json!({"prompt_tokens":1000,"completion_tokens":200,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"reasoning_tokens":150}),
        );
        sum_usage(
            &mut agg,
            &json!({"prompt_tokens":1210,"completion_tokens":50,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"reasoning_tokens":10}),
        );
        let value = agg.unwrap();
        // Native plain counters are per-call values. Two calls add once each,
        // not take the last prompt and not sum the zero *_total telemetry.
        assert_eq!(value["prompt_tokens"], 2210);
        assert_eq!(value["completion_tokens"], 250);
        assert_eq!(value["total_tokens"], 2460);
        assert_eq!(value["reasoning_tokens"], 160);
        let eff = effective_usage(&value).unwrap();
        assert!(eff.get("cache_read_input_tokens").is_none());
        assert_eq!(eff["magpie_cache_unknown"], true);
        assert_eq!(eff["prompt_tokens"], 2210);
        assert_eq!(eff["completion_tokens"], 250);
        // Real raw captures contain zero *_total fields beside nonzero plain
        // counters. They are telemetry placeholders, not zero usage.
        let mut observed = None;
        sum_usage(
            &mut observed,
            &json!({"prompt_tokens":2683,"completion_tokens":18,"reasoning_tokens":16,"total_tokens":2701,"prompt_tokens_total":0,"completion_tokens_total":0,"reasoning_tokens_total":0,"total_tokens_total":0,"cache_read_input_tokens":0,"cache_read_input_tokens_total":0,"cache_creation_input_tokens":0,"cache_creation_input_tokens_total":0,"cluster":"normal_context"}),
        );
        let observed = observed.unwrap();
        assert_eq!(observed["prompt_tokens"], 2683);
        assert_eq!(observed["completion_tokens"], 18);
        assert_eq!(observed["reasoning_tokens"], 16);
        assert_eq!(observed["total_tokens"], 2701);
        // Bill-total reconciliation turns a native multi-call sum into totals
        // on an additive basis. Never let cached exceed prompt or mutate raw
        // input stream counts when billing is absent.
        let mut raw = observed.clone();
        reconcile_billed_tokens(&mut raw, Some(4096), Some(32), Some(3000));
        assert_eq!(raw["prompt_tokens"], 4096);
        assert_eq!(raw["completion_tokens"], 32);
        assert_eq!(raw["total_tokens"], 4128);
        assert_eq!(raw["cache_read_input_tokens"], 3000);
        let before = raw.clone();
        reconcile_billed_tokens(&mut raw, None, None, None);
        assert_eq!(raw, before);
        let mut zero = observed;
        reconcile_billed_tokens(&mut zero, Some(2683), Some(18), Some(0));
        assert_eq!(zero["cache_read_input_tokens"], 0);
        let mut real = None;
        sum_usage(
            &mut real,
            &json!({"prompt_tokens":100,"completion_tokens":5,"cache_read_input_tokens":95,"cache_creation_input_tokens":3}),
        );
        let eff = effective_usage(&real.unwrap()).unwrap();
        assert_eq!(eff["cache_read_input_tokens"], 95);
        assert_eq!(eff["cache_creation_input_tokens"], 3);
        assert!(eff.get("magpie_cache_unknown").is_none());
        // A zero token accounting heartbeat is not a real call.
        let mut none = None;
        sum_usage(&mut none, &json!({"prompt_tokens":0,"completion_tokens":0}));
        assert!(none.is_none());
    }

    #[test]
    fn v5_long_prompt_is_trimmed_with_explicit_marker_and_valid_unicode() {
        let huge = "你".repeat(INPUT_BUDGET + 5000);
        let messages = vec![json!({"role":"user","content":huge})];
        let (_, _, _, _) = build_v5_request(
            "glm-5.3-flash",
            &messages,
            &[],
            None,
            Effort::Auto,
            "123456789012345",
            Utc::now(),
        )
        .unwrap();
        let (system, prompt) = flatten_messages(&messages);
        let (sys, trimmed, cut) = fit_prompt(&system, &prompt, 0);
        assert!(cut);
        assert!(sys.is_empty());
        assert!(trimmed.starts_with("[The start of this message was omitted.]\n"));
        assert!(trimmed.chars().count() <= INPUT_BUDGET + 1);
    }

    #[test]
    fn v5_continuation_carries_context_history_and_tool_result() {
        let (template, _, _, _) = build_v5_request(
            "glm-5.3-flash",
            &[json!({"role":"user","content":"Hello"})],
            &[],
            None,
            Effort::Auto,
            "1234",
            Utc::now(),
        )
        .unwrap();
        let cont = V5Continuation::from_template(
            &template,
            "ctx_test".into(),
            vec!["hist_one".into(), "hist_two".into()],
        );
        let sealed = build_continuation(&cont, json!([{"tool_call_id":"c1","tool_name":"ToolSearch","status":"success","content":"schema","is_truncated":false}])).unwrap();
        let body = decode(&sealed);
        assert_eq!(body["context_id"], "ctx_test");
        assert_eq!(body["history_id_list"], json!(["hist_one", "hist_two"]));
        assert_eq!(
            body["turn"]["agent_run_id"],
            template["turn"]["agent_run_id"]
        );
        assert_eq!(
            body["turn"]["conversation_id"],
            template["turn"]["conversation_id"]
        );
        assert_eq!(
            body["input"]["tool_results"]["results"][0]["tool_name"],
            "ToolSearch"
        );
        assert_eq!(
            body["input"]["tool_results"]["materials"]["goal"]["reason"],
            4
        );
        assert_eq!(body["options"]["reasoning_effort_level"], "high");
        assert!(body.get("run_context").is_none());
    }

    #[tokio::test]
    async fn v5_queue_events_are_forwarded_to_local_status() {
        use super::super::gateway::QueueEvent;
        let wire = concat!(
            "event: queue_begin\ndata: {\"is_async\":false,\"queue_type\":1}\n\n",
            "event: request_wait_in_queue\ndata: {\"position\":155,\"message\":\"Too many current requests\"}\n\n",
            "event: queue_end\ndata: {}\n\n",
            "event: output_text_delta\ndata: {\"delta\":\"OK\"}\n\n",
            "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"stop\"}\n\n"
        );
        let response = axum::http::Response::new(wire).into();
        let template: Value = serde_json::from_str(V5_TEMPLATE_JSON).unwrap();
        let mut events = Vec::new();
        let mut agg = None;
        let mut cont = None;
        let seen = read_one_round(
            response,
            &mut agg,
            &mut cont,
            &template,
            &mut |ev| events.push(ev),
            &[],
        )
        .await
        .unwrap();
        let queue_events: Vec<QueueEvent> = events
            .iter()
            .filter_map(|ev| match ev {
                V5StreamEvent::Queue(q) => Some(*q),
                _ => None,
            })
            .collect();
        assert_eq!(
            queue_events,
            vec![QueueEvent::Start, QueueEvent::Update(Some(155)), QueueEvent::End]
        );
        assert_eq!(seen.finish, "stop");
        assert!(seen.error.is_none());
    }

    #[tokio::test]
    async fn v5_queue_without_end_closes_before_tool_and_text_progress() {
        let template: Value = serde_json::from_str(V5_TEMPLATE_JSON).unwrap();
        let cases = [
            concat!(
                "event: queue_begin\ndata: {}\n\n",
                "event: request_wait_in_queue\ndata: {\"position\":12}\n\n",
                "event: tool_call_delta\ndata: {\"tool_call_id\":\"t1\",\"tool_name\":\"ToolSearch\",\"arguments_delta\":\"{}\"}\n\n",
                "event: request_completion\ndata: {\"status\":\"completed\",\"finish_reason\":\"tool_calls\"}\n\n"
            ),
            concat!(
                "event: queue_begin\ndata: {}\n\n",
                "event: request_wait_in_queue\ndata: {\"position\":12}\n\n",
                "event: request_completion\ndata: {\"status\":\"completed\"}\n\n"
            ),
        ];
        for wire in cases {
            let response = axum::http::Response::new(wire).into();
            let mut sequence: Vec<String> = Vec::new();
            let mut agg = None;
            let mut cont = None;
            let seen = read_one_round(
                response,
                &mut agg,
                &mut cont,
                &template,
                &mut |ev| match ev {
                    V5StreamEvent::Queue(q) => sequence.push(format!("q:{q:?}")),
                    V5StreamEvent::Text(t) => sequence.push(format!("text:{t}")),
                    _ => {}
                },
                &[],
            )
            .await
            .unwrap();
            let q_names: Vec<&str> = sequence
                .iter()
                .map(|s| {
                    if s.starts_with("q:Start") { "start" }
                    else if s.starts_with("q:Update") { "update" }
                    else if s.starts_with("q:End") { "end" }
                    else { "other" }
                })
                .collect();
            assert_eq!(q_names, vec!["start", "update", "end"]);
            let end_pos = sequence.iter().position(|s| s.starts_with("q:End")).unwrap();
            for (i, item) in sequence.iter().enumerate() {
                if item.starts_with("text:") {
                    assert!(i > end_pos, "text must arrive after queue end: {sequence:?}");
                }
            }
            assert!(seen.error.is_none());
        }
    }
}
