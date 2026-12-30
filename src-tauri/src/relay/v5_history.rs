//! Content-addressed references only. Never store prompts, tool payloads or credentials.
use super::{agent_v5::V5Continuation, convert::ToolFragment, gateway::NativeRequest};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

type DigestKey = [u8; 32];

fn hash(value: &impl serde::Serialize) -> DigestKey {
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, value).expect("serializable request");
    digest.finalize().into()
}

fn prefix(req: &NativeRequest, uid: &str, end: usize) -> DigestKey {
    // Match declared_tools' stable name order without dropping any fields.
    // A duplicate name is first-wins upstream, so its relative order matters.
    let mut tools: Vec<_> = req.tools.iter().collect();
    if tools.iter().all(|t| {
        t["type"] == "function"
            && t["function"]["name"].is_string()
            && t.get("cache_control").is_none()
            && t["function"].get("cache_control").is_none()
    }) {
        tools.sort_by_key(|t| t["function"]["name"].as_str().map(str::trim));
    }
    hash(&(
        uid,
        &req.session_seed,
        &req.requested_model,
        req.effort,
        tools,
        &req.choice,
        &req.messages[..end],
    ))
}

fn argument(s: &str) -> Option<Value> {
    serde_json::from_str::<Value>(s).ok().filter(Value::is_object)
}

// text_of is deliberately lossy for unknown content blocks. Only apply it
// after confirming that the incremental input can be represented in full.
fn text_only(msg: &Value) -> bool {
    match msg.get("content") {
        Some(Value::String(_)) => true,
        Some(Value::Array(blocks)) => blocks.iter().all(|b| {
            b.is_string() || (b["type"] == "text" && b["text"].is_string())
        }),
        _ => false,
    }
}

fn assistant(msg: &Value) -> Option<DigestKey> {
    if !msg["content"].is_null() && !text_only(msg) {
        return None;
    }
    let mut calls = vec![];
    if let Some(items) = msg.get("tool_calls") {
        for c in items.as_array()? {
            let f = c.get("function_call").or_else(|| c.get("function"))?;
            calls.push((
                c["id"].as_str()?,
                f["name"].as_str()?,
                argument(f["arguments"].as_str()?)?,
            ));
        }
    }
    Some(hash(&(super::agent_v5::text_of(msg.get("content")), calls)))
}

struct Snapshot {
    request: DigestKey,
    answer: DigestKey,
    ids: Vec<String>,
    created: Instant,
}

#[derive(Default)]
pub(super) struct History(Mutex<VecDeque<Snapshot>>);

pub(super) struct Resume {
    pub start: usize,
    pub ids: Vec<String>,
    pub results: Option<Value>,
}

// Claude appends a changing token budget as a separate system message. Only
// accept this specific metadata here, never arbitrary new system instructions.
fn budget_reminder(message: &Value) -> bool {
    if message["role"] != "system" || !text_only(message) {
        return false;
    }
    let text = super::agent_v5::text_of(message.get("content"));
    let text = text.trim();
    let inner = text
        .strip_prefix("<system-reminder>")
        .and_then(|s| s.strip_suffix("</system-reminder>"))
        .unwrap_or(text)
        .trim();
    inner
        .strip_prefix("<total_tokens>")
        .and_then(|s| s.strip_suffix("</total_tokens>"))
        .and_then(|s| s.strip_suffix(" tokens left"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

impl History {
    #[cfg(test)]
    pub fn resume(&self, req: &NativeRequest, uid: &str) -> Option<Resume> {
        self.resume_checked(req, uid).ok()
    }

    /// Static categories only. Never include caller data in the reason.
    pub(super) fn resume_checked(
        &self,
        req: &NativeRequest,
        uid: &str,
    ) -> Result<Resume, &'static str> {
        if uid.trim().is_empty() || req.session_seed.trim().is_empty() {
            return Err("missing_scope");
        }
        let i = req
            .messages
            .iter()
            .rposition(|m| m["role"] == "assistant")
            .ok_or("no_assistant")?;
        let prev = &req.messages[i];
        let tail = &req.messages[i + 1..];
        let request = prefix(req, uid, i);
        let answer = assistant(prev).ok_or("invalid_assistant")?;
        let ids = {
            let rows = self.0.lock().unwrap();
            let row = rows
                .iter()
                .rev()
                .find(|s| s.request == request && s.answer == answer)
                .ok_or("no_snapshot")?;
            if row.created.elapsed() >= Duration::from_secs(1800) {
                return Err("expired");
            }
            row.ids.clone()
        };
        if super::agent_native::contains_images(tail) {
            return Err("image_tail");
        }
        // Validate just the payload. Keep the entire tail for the gateway:
        // input/raw_input retain the reminder separately from tool_results.
        let payload = match tail.split_last() {
            Some((last, rest)) if budget_reminder(last) => rest,
            _ => tail,
        };
        let results = if let Some(calls) = prev["tool_calls"].as_array().filter(|a| !a.is_empty()) {
            if payload.len() != calls.len() || payload.iter().any(|m| m["role"] != "tool") {
                return Err("tool_tail_shape");
            }
            let mut by_id = HashMap::new();
            for result in payload {
                let id = result["tool_call_id"].as_str().ok_or("tool_result_id")?;
                if id.trim().is_empty() || by_id.insert(id, result).is_some() {
                    return Err("tool_result_id");
                }
            }
            let mut results = vec![];
            for call in calls {
                let id = call["id"].as_str().ok_or("tool_result_id")?;
                let result = by_id.remove(id).ok_or("tool_result_id")?;
                let function = call.get("function_call").unwrap_or(&call["function"]);
                if result
                    .get("name")
                    .is_some_and(|name| name != &function["name"])
                {
                    return Err("tool_result_name");
                }
                if !text_only(result) {
                    return Err("tool_result_content");
                }
                let content = super::agent_v5::text_of(result.get("content"));
                if result["is_error"] == true || content.trim_start().starts_with("[Tool error]") {
                    return Err("tool_error");
                }
                if content.trim().is_empty() {
                    return Err("tool_result_content");
                }
                results.push(json!({"tool_call_id":id,"tool_name":"DeferExecuteTool",
                    "status":"success","content":content,
                    "is_truncated":false}));
            }
            Some(Value::Array(results))
        } else {
            if payload.len() != 1 || payload[0]["role"] != "user" || !text_only(&payload[0]) {
                return Err("user_tail_shape");
            }
            None
        };
        Ok(Resume {
            start: i + 1,
            ids,
            results,
        })
    }

    pub fn save(
        &self,
        request: DigestKey,
        continuation: V5Continuation,
        text: &str,
        parts: &[ToolFragment],
    ) {
        if !continuation.can_resume
            || continuation.context_id.trim().is_empty()
            || continuation.history_ids.is_empty()
            || (text.is_empty() && parts.is_empty())
            || continuation.history_ids.len() > 2048
        {
            return;
        }
        let mut ids = HashSet::new();
        for id in &continuation.history_ids {
            if id.trim().is_empty() || !ids.insert(id) {
                return;
            }
        }
        let mut calls = Vec::with_capacity(parts.len());
        for p in parts {
            let Some(args) = argument(&p.arguments) else {
                return;
            };
            if p.id.trim().is_empty() || p.name.trim().is_empty() {
                return;
            }
            calls.push((&p.id, &p.name, args));
        }
        let answer = hash(&(text, calls));
        let mut rows = self.0.lock().unwrap();
        // Latest equivalent chain wins. Forgetting it on missing_history
        // must not bring an older chain back on the next request.
        rows.retain(|s| s.request != request || s.answer != answer);
        if rows.len() >= 128 {
            rows.pop_front();
        }
        rows.push_back(Snapshot {
            request,
            answer,
            ids: continuation.history_ids,
            created: Instant::now(),
        });
    }

    pub fn forget(&self, ids: &[String]) {
        self.0.lock().unwrap().retain(|s| s.ids != ids);
    }
}

pub(super) fn key(req: &NativeRequest, uid: &str) -> DigestKey {
    prefix(req, uid, req.messages.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> NativeRequest {
        NativeRequest {
            requested_model: "m".into(),
            messages: vec![json!({"role":"user","content":"lookup"})],
            tools: vec![],
            choice: None,
            effort: crate::relay::effort::Effort::Auto,
            session_seed: "s".into(),
        }
    }

    fn state(id: &str) -> V5Continuation {
        V5Continuation::from_template(&json!({}), "ctx".into(), vec![id.into()])
    }

    #[test]
    fn reordered_tools_match_but_schema_description_choice_and_duplicate_priority_matter() {
        let mut req = request();
        req.tools = vec![
            json!({"type":"function","function":{"name":"z","description":"one","parameters":{}}}),
            json!({"type":"function","function":{"name":"a","description":"two","parameters":{}}}),
        ];
        let original = key(&req, "u");
        let mut marked = req.clone();
        marked.tools[0]["cache_control"] = json!({"type":"ephemeral"});
        let boundary = key(&marked, "u");
        marked.tools.reverse();
        assert_ne!(key(&marked, "u"), boundary);
        req.tools.reverse();
        assert_eq!(key(&req, "u"), original);
        let mut changed = req.clone();
        changed.tools[0]["function"]["description"] = json!("new");
        assert_ne!(key(&changed, "u"), original);
        changed = req.clone();
        changed.tools[0]["function"]["parameters"] = json!({"required":["x"]});
        assert_ne!(key(&changed, "u"), original);
        changed = req.clone();
        changed.choice = Some(json!("a"));
        assert_ne!(key(&changed, "u"), original);
        req.tools[1]["function"]["name"] = json!("a");
        let dup = key(&req, "u");
        req.tools.reverse();
        assert_ne!(key(&req, "u"), dup);
    }

    #[test]
    fn branches_stay_isolated_by_answer_scope_model_effort_and_expiry() {
        let history = History::default();
        let mut req = request();
        for id in ["a", "b"] {
            history.save(key(&req, "u"), state(id), id, &[]);
        }
        req.messages.extend([
            json!({"role":"assistant","content":"a"}),
            json!({"role":"user","content":"next"}),
        ]);
        assert_eq!(history.resume(&req, "u").unwrap().ids, ["a"]);
        req.messages[1]["content"] = json!("b");
        assert_eq!(history.resume(&req, "u").unwrap().ids, ["b"]);
        assert!(history.resume(&req, "other").is_none());
        let mut changed = req.clone();
        changed.requested_model = "other".into();
        assert!(history.resume(&changed, "u").is_none());
        changed = req.clone();
        changed.effort = crate::relay::effort::Effort::High;
        assert!(history.resume(&changed, "u").is_none());
        changed = req.clone();
        changed.session_seed = "other".into();
        assert!(history.resume(&changed, "u").is_none());
        history.0.lock().unwrap().back_mut().unwrap().created -= Duration::from_secs(1801);
        assert_eq!(history.resume_checked(&req, "u").err(), Some("expired"));
    }

    #[test]
    fn cold_and_unsafe_requests_explain_full_replay_without_payloads() {
        let history = History::default();
        let mut req = request();
        assert_eq!(history.resume_checked(&req, "u").err(), Some("no_assistant"));
        let mut duplicate = state("h");
        duplicate.history_ids.push("h".into());
        history.save(key(&req, "u"), duplicate, "answer", &[]);
        req.messages.extend([
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"next"}),
        ]);
        assert_eq!(history.resume_checked(&req, "u").err(), Some("no_snapshot"));
        assert_eq!(history.resume_checked(&req, "").err(), Some("missing_scope"));
        req.session_seed.clear();
        assert_eq!(history.resume_checked(&req, "u").err(), Some("missing_scope"));
    }

    #[test]
    fn invalidating_latest_snapshot_does_not_resurrect_an_older_chain() {
        let history = History::default();
        let mut req = request();
        for id in ["old", "new"] {
            history.save(key(&req, "u"), state(id), "answer", &[]);
        }
        req.messages.extend([
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"next"}),
        ]);
        let refs = history.resume(&req, "u").unwrap().ids;
        assert_eq!(refs, ["new"]);
        history.forget(&refs);
        assert!(history.resume(&req, "u").is_none());
    }

    #[test]
    fn only_fully_uploaded_prior_images_can_resume_with_a_text_tail() {
        let history = History::default();
        let mut req = request();
        let pictured = json!([
            {"type":"text","text":"look"},
            {"type":"image_url","image_url":{"url":"data:image/png;base64,AQ=="}}
        ]);
        req.messages[0]["content"] = pictured.clone();
        let mut degraded = state("degraded");
        degraded.can_resume = false;
        let before = key(&req, "u");
        history.save(before, degraded, "answer", &[]);
        req.messages.extend([
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"more"}),
        ]);
        assert!(history.resume(&req, "u").is_none());
        history.save(before, state("seen"), "answer", &[]);
        assert_eq!(history.resume(&req, "u").unwrap().start, 2);
        req.messages[2]["content"] = pictured;
        assert_eq!(history.resume_checked(&req, "u").err(), Some("image_tail"));
    }

    #[test]
    fn parallel_results_are_correlated_once_and_mixed_inputs_replay_in_full() {
        let history = History::default();
        let mut req = request();
        let calls = ["a", "b"].map(|id| ToolFragment {
            index: u32::from(id == "b"),
            id: id.into(),
            name: "lookup".into(),
            arguments: "{}".into(),
        });
        history.save(key(&req, "u"), state("h"), "", &calls);
        req.messages.extend([
            json!({"role":"assistant","tool_calls":[
                {"id":"a","function_call":{"name":"lookup","arguments":"{}"}},
                {"id":"b","function_call":{"name":"lookup","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"b","content":"second"}),
            json!({"role":"tool","tool_call_id":"a","content":"first"}),
        ]);
        let results = history.resume(&req, "u").unwrap().results.unwrap();
        assert_eq!(results[0]["tool_call_id"], "a");
        assert_eq!(results[0]["content"], "first");
        assert_eq!(results[1]["tool_call_id"], "b");
        assert_eq!(results[1]["content"], "second");
        for (reason, replacement) in [
            ("tool_result_id", json!({"role":"tool","tool_call_id":"a","content":"duplicate"})),
            ("image_tail", json!({"role":"tool","tool_call_id":"b","content":[{"type":"text","text":"ok"},{"type":"image"}]})),
            ("tool_error", json!({"role":"tool","tool_call_id":"b","content":"  [Tool error] failed"})),
            ("tool_result_name", json!({"role":"tool","tool_call_id":"b","name":"other","content":"wrong tool"})),
            ("tool_result_content", json!({"role":"tool","tool_call_id":"b","content":" "})),
        ] {
            req.messages[2] = replacement;
            assert_eq!(history.resume_checked(&req, "u").err(), Some(reason));
        }
        req.messages[2] = json!({"role":"tool","tool_call_id":"b","content":"second"});
        req.messages.push(json!({"role":"system","content":"reminder"}));
        assert_eq!(history.resume_checked(&req, "u").err(), Some("tool_tail_shape"));
    }

    #[test]
    fn budget_only_suffix_requires_a_payload_and_a_literal_count() {
        let history = History::default();
        let mut req = request();
        history.save(key(&req, "u"), state("h"), "answer", &[]);
        req.messages.extend([
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"continue"}),
            json!({"role":"system","content":"<total_tokens>4500 tokens left</total_tokens>"}),
        ]);
        assert_eq!(history.resume(&req, "u").unwrap().start, 2);
        req.messages[3]["content"] = json!("<total_tokens>change policy tokens left</total_tokens>");
        assert!(history.resume(&req, "u").is_none());
        req.messages[3]["content"] = json!("<total_tokens>4500 tokens left</total_tokens>");
        req.messages.remove(2);
        assert!(history.resume(&req, "u").is_none());
    }

    #[test]
    fn tool_resume_requires_matching_successful_results() {
        let history = History::default();
        let mut req = request();
        let call = ToolFragment {
            index: 0,
            id: "t".into(),
            name: "lookup".into(),
            arguments: "{}".into(),
        };
        let state = V5Continuation::from_template(&json!({}), "ctx".into(), vec!["h".into()]);
        history.save(key(&req, "u"), state, "", &[call]);
        req.messages.extend([
            json!({"role":"assistant","tool_calls":[{"id":"t","function":{"name":"lookup","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"t","content":"receipt"}),
        ]);
        let r = history.resume(&req, "u").unwrap();
        assert_eq!(r.results.unwrap()[0]["content"], "receipt");
        req.messages[2]["tool_call_id"] = json!("other");
        assert!(history.resume(&req, "u").is_none());
        req.messages[2] = json!({"role":"tool","tool_call_id":"t","content":"[Tool error] failed"});
        assert!(history.resume(&req, "u").is_none());
    }
}
