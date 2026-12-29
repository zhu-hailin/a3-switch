//! Content-addressed references only. Never store prompts, tool payloads or credentials.
use super::{agent_v5::V5Continuation, convert::ToolFragment, gateway::NativeRequest};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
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
    hash(&(
        uid,
        &req.session_seed,
        &req.requested_model,
        req.effort,
        &req.tools,
        &req.choice,
        &req.messages[..end],
    ))
}

fn argument(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.into()))
}

fn assistant(msg: &Value) -> Option<DigestKey> {
    let mut calls = vec![];
    if let Some(items) = msg.get("tool_calls") {
        for c in items.as_array()? {
            let f = c.get("function_call").or_else(|| c.get("function"))?;
            calls.push((
                c["id"].as_str()?,
                f["name"].as_str()?,
                argument(f["arguments"].as_str()?),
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

impl History {
    pub fn resume(&self, req: &NativeRequest, uid: &str) -> Option<Resume> {
        if uid.is_empty() {
            return None;
        }
        let i = req
            .messages
            .iter()
            .rposition(|m| m["role"] == "assistant")?;
        let prev = &req.messages[i];
        let tail = &req.messages[i + 1..];
        let request = prefix(req, uid, i);
        let answer = assistant(prev)?;
        let ids = self
            .0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|s| {
                s.request == request
                    && s.answer == answer
                    && s.created.elapsed() < Duration::from_secs(1800)
            })?
            .ids
            .clone();
        let results = if let Some(calls) = prev["tool_calls"].as_array().filter(|a| !a.is_empty()) {
            if tail.len() != calls.len()
                || tail.iter().any(|m| m["role"] != "tool")
                || super::agent_native::contains_images(tail)
            {
                return None;
            }
            let mut results = vec![];
            for call in calls {
                let id = call["id"].as_str()?;
                let result = tail.iter().find(|m| m["tool_call_id"] == id)?;
                let content = super::agent_v5::text_of(result.get("content"));
                if content.starts_with("[Tool error]") || content.is_empty() {
                    return None;
                }
                results.push(json!({"tool_call_id":id,"tool_name":"DeferExecuteTool",
                    "status":"success","content":content,
                    "is_truncated":false}));
            }
            Some(Value::Array(results))
        } else {
            if tail.len() != 1 || tail[0]["role"] != "user" {
                return None;
            }
            None
        };
        Some(Resume {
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
            || continuation.context_id.is_empty()
            || continuation.history_ids.is_empty()
            || (text.is_empty() && parts.is_empty())
            || continuation.history_ids.len() > 2048
        {
            return;
        }
        let calls = parts
            .iter()
            .map(|p| (&p.id, &p.name, argument(&p.arguments)))
            .collect::<Vec<_>>();
        let answer = hash(&(text, calls));
        let mut rows = self.0.lock().unwrap();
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

    #[test]
    fn tool_resume_requires_matching_successful_results() {
        let history = History::default();
        let mut req = NativeRequest {
            requested_model: "m".into(),
            messages: vec![json!({"role":"user","content":"lookup"})],
            tools: vec![],
            choice: None,
            effort: crate::relay::effort::Effort::Auto,
            session_seed: "s".into(),
        };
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
