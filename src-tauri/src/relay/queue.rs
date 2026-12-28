//! Shared upstream-queue metrics and local status feed for agents.
//!
//! In-stream queue frames carry `QueuePayload` under `a3_queue` (Anthropic
//! `ping` and OpenAI empty-`choices` chunks), while local bridges (Pi extension,
//! Claude Code status line, scripts) read the live status endpoint or
//! `queue-status.json`. Neither path modifies model conversation content.

use serde::Serialize;
use serde_json::{json, Value};

/// Prefix of every queue sentence streamed to clients. Historical assistant
/// text carrying this prefix is stripped before forwarding to model upstreams,
/// so users see live status while model context stays clean.
pub const QUEUE_LINE_PREFIX: &str = "【A3Switch】";

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::gateway::QueueEvent;

/// Cap on samples kept per queue session for rate estimation.
const SAMPLE_WINDOW_MS: u64 = 20_000;
/// Minimum observation span before estimating a remaining-time rate.
const MIN_RATE_SPAN_MS: u64 = 3_000;

#[derive(Clone, Debug, Serialize)]
pub struct QueuePayload {
    pub version: u32,
    pub state: &'static str,
    pub provider: String,
    pub model: String,
    pub request_id: u64,
    pub position: Option<u64>,
    pub first_position: Option<u64>,
    pub waited_ms: u64,
    pub queue_ms: u64,
    pub rate_per_sec: Option<f64>,
    pub eta_ms: Option<u64>,
    pub session_started_at: i64,
    pub updated_at: i64,
    pub text: String,
}

pub struct QueueNotice {
    pub payload: QueuePayload,
    pub body_line: Option<String>,
    pub thinking_line: Option<String>,
}

impl QueuePayload {
    /// Detail line placed in thinking / reasoning output (position, waited, ETA).
    pub fn thinking_line(&self) -> String {
        let mut line = format!("{QUEUE_LINE_PREFIX}上游排队中");
        if let Some(p) = self.position {
            line.push_str(&format!(" · 当前第 {p} 位"));
        }
        let waited_s = (self.waited_ms + 500) / 1_000;
        line.push_str(&format!(" · 已等 {waited_s}s"));
        match self.eta_ms {
            Some(ms) => line.push_str(&format!(" · 预计还需约 {}s", ((ms + 500) / 1_000).max(1))),
            None if self.position.is_some() => line.push_str(" · 预计剩余待定"),
            None => {}
        }
        line.push('\n');
        line
    }
}

impl QueuePayload {
    /// Visible body sentence with current remaining queue size.
    pub fn body_queue_line(&self) -> String {
        match self.position {
            Some(p) => format!("{QUEUE_LINE_PREFIX}正在排队中，还剩 {p} 人……\n"),
            None => format!("{QUEUE_LINE_PREFIX}正在排队中，请稍候……\n"),
        }
    }
}

pub fn closing_thinking_line(queue_ms: u64) -> String {
    let s = (queue_ms + 500) / 1_000;
    format!("{QUEUE_LINE_PREFIX}排队结束（共等 {s}s），开始生成。\n")
}

fn strip_lines(text: &str) -> (String, usize) {
    let mut removed = 0usize;
    let mut kept: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        if line.trim_start().starts_with(QUEUE_LINE_PREFIX) {
            removed += 1;
        } else {
            kept.push(line);
        }
    }
    if removed == 0 {
        return (text.to_string(), 0);
    }
    let joined = kept.join("\n");
    let trimmed = joined.trim_start_matches('\n').to_string();
    (trimmed, removed)
}

/// Remove A3's own queue status lines from historical `assistant` messages so
/// streamed notices shown to the user never reach the model on later turns.
/// Assistant messages left with no content are removed entirely.
pub fn strip_queue_lines_from_messages(body: &mut Value) -> usize {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut total = 0usize;
    let mut cleaned = Vec::with_capacity(messages.len());
    for mut msg in std::mem::take(messages) {
        let is_assistant = msg.get("role").and_then(Value::as_str) == Some("assistant");
        if is_assistant {
            for field in ["reasoning_content"] {
                let mut drop_field = false;
                if let Some(Value::String(s)) = msg.get_mut(field) {
                    let (next, n) = strip_lines(s);
                    total += n;
                    *s = next;
                    drop_field = n > 0 && s.trim().is_empty();
                }
                if drop_field {
                    msg.as_object_mut().map(|o| o.remove(field));
                }
            }
            match msg.get_mut("content") {
                Some(Value::String(s)) => {
                    let (next, n) = strip_lines(s);
                    total += n;
                    *s = next;
                    if n > 0 && s.trim().is_empty() {
                        continue;
                    }
                }
                Some(Value::Array(blocks)) => {
                    blocks.retain_mut(|block| {
                        let kind = block.get("type").and_then(Value::as_str);
                        let key = match kind {
                            Some("text") => "text",
                            Some("thinking") => "thinking",
                            _ => return true,
                        };
                        if let Some(Value::String(s)) = block.get_mut(key) {
                            let (next, n) = strip_lines(s);
                            total += n;
                            *s = next;
                            // Drop thinking blocks that only held A3 notices so
                            // their synthetic signatures are removed as well.
                            return !(n > 0 && s.trim().is_empty());
                        }
                        true
                    });
                    if blocks.is_empty() {
                        continue;
                    }
                }
                _ => {}
            }
        }
        cleaned.push(msg);
    }
    *messages = cleaned;
    total
}

/// Per-request queue session tracker. `Instant` clone preserves elapsed time,
/// so snapshots computed from a stored clone always reflect current progress.
#[derive(Clone, Default)]
pub struct QueueTracker {
    session_since: Option<Instant>,
    session_started_at: i64,
    position: Option<u64>,
    first_position: Option<u64>,
    completed_ms: u64,
    samples: VecDeque<(u64, u64)>,
}

impl QueueTracker {
    pub fn is_open(&self) -> bool {
        self.session_since.is_some()
    }

    pub fn apply(&mut self, event: QueueEvent) {
        match event {
            QueueEvent::Start => {
                if !self.is_open() {
                    self.begin_session();
                }
            }
            QueueEvent::Update(position) => {
                if !self.is_open() {
                    self.begin_session();
                }
                if let Some(p) = position {
                    self.first_position.get_or_insert(p);
                    self.position = Some(p);
                    self.record_sample(p);
                }
            }
            QueueEvent::End => self.close_session(),
        }
    }

    pub fn close_session(&mut self) {
        if let Some(since) = self.session_since.take() {
            let ms = since.elapsed().as_millis() as u64;
            self.completed_ms = self.completed_ms.saturating_add(ms);
            self.samples.clear();
            self.position = None;
        }
    }

    fn begin_session(&mut self) {
        self.session_since = Some(Instant::now());
        self.session_started_at = now_epoch_ms();
        self.position = None;
        self.first_position = None;
        self.samples.clear();
    }

    fn record_sample(&mut self, position: u64) {
        let at = self.session_waited_ms();
        if let Some(last) = self.samples.back_mut() {
            if last.0 == at {
                last.1 = position;
            } else {
                self.samples.push_back((at, position));
            }
        } else {
            self.samples.push_back((at, position));
        }
        while self
            .samples
            .front()
            .is_some_and(|(t, _)| at.saturating_sub(*t) > SAMPLE_WINDOW_MS)
        {
            self.samples.pop_front();
        }
    }

    pub fn session_waited_ms(&self) -> u64 {
        self.session_since
            .map(|s| s.elapsed().as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn total_queue_ms(&self) -> u64 {
        self.completed_ms.saturating_add(self.session_waited_ms())
    }

    /// Positions cleared per second, estimated only when observed positions
    /// are actually advancing over at least `MIN_RATE_SPAN_MS`. A flat or
    /// backwards-moving queue returns `None` instead of a made-up countdown.
    pub fn rate_per_sec(&self) -> Option<f64> {
        let (t0, p0) = *self.samples.front()?;
        let (t1, p1) = *self.samples.back()?;
        let dt = t1.saturating_sub(t0);
        if dt < MIN_RATE_SPAN_MS {
            return None;
        }
        let advanced = p0.checked_sub(p1)?;
        if advanced == 0 {
            return None;
        }
        let rate = advanced as f64 / (dt as f64 / 1_000.0);
        (rate.is_finite() && rate > 0.01).then_some(rate)
    }

    pub fn eta_ms(&self) -> Option<u64> {
        if !self.is_open() {
            return None;
        }
        let pos = self.position?;
        if pos == 0 {
            return Some(0);
        }
        let rate = self.rate_per_sec()?;
        let ms = pos as f64 / rate * 1_000.0;
        (ms.is_finite() && ms >= 0.0).then(|| ms.clamp(1_000.0, 1_800_000.0) as u64)
    }

    pub fn payload(
        &self,
        queued: bool,
        request_id: u64,
        provider: &str,
        model: &str,
    ) -> QueuePayload {
        let state = if queued { "queued" } else { "dequeued" };
        let rate = if queued { self.rate_per_sec() } else { None };
        let eta = if queued { self.eta_ms() } else { None };
        let text = if queued {
            let mut parts = vec!["上游排队中".to_string()];
            if let Some(p) = self.position {
                parts.push(format!("第 {p} 位"));
            }
            let waited_s = (self.session_waited_ms() + 500) / 1_000;
            parts.push(format!("已等 {waited_s}s"));
            match eta {
                Some(ms) => {
                    let s = ((ms + 500) / 1_000).max(1);
                    parts.push(format!("预计还需约 {s}s"));
                }
                None => parts.push("预计剩余待定".to_string()),
            }
            parts.join(" · ")
        } else {
            let total_s = (self.total_queue_ms() + 500) / 1_000;
            format!("上游排队结束（累计等待 {total_s}s），开始生成")
        };
        QueuePayload {
            version: 1,
            state,
            provider: provider.to_string(),
            model: model.to_string(),
            request_id,
            position: if queued { self.position } else { None },
            first_position: self.first_position,
            waited_ms: self.session_waited_ms(),
            queue_ms: self.total_queue_ms(),
            rate_per_sec: rate,
            eta_ms: eta,
            session_started_at: self.session_started_at,
            updated_at: now_epoch_ms(),
            text,
        }
    }
}

struct QueueEntry {
    tracker: QueueTracker,
    provider: String,
    model: String,
}

#[derive(Default)]
struct HubInner {
    entries: BTreeMap<u64, QueueEntry>,
    dir: Option<PathBuf>,
    last_write: Option<Instant>,
}

/// Active upstream queue registry shared by all requests on one relay.
#[derive(Clone, Default)]
pub struct QueueHub {
    inner: Arc<Mutex<HubInner>>,
}

impl QueueHub {
    pub fn with_dir(dir: &Path) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                entries: BTreeMap::new(),
                dir: Some(dir.to_path_buf()),
                last_write: None,
            })),
        }
    }

    pub fn sync(&self, id: u64, provider: &str, model: &str, tracker: &QueueTracker) {
        let mut inner = self.inner.lock().unwrap();
        if tracker.is_open() {
            inner.entries.insert(
                id,
                QueueEntry {
                    tracker: tracker.clone(),
                    provider: provider.to_string(),
                    model: model.to_string(),
                },
            );
        } else {
            inner.entries.remove(&id);
        }
        write_status_file(&mut inner);
    }

    pub fn remove(&self, id: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.entries.remove(&id).is_some() {
            write_status_file(&mut inner);
        }
    }

    pub fn snapshot(&self) -> Vec<QueuePayload> {
        let inner = self.inner.lock().unwrap();
        inner
            .entries
            .iter()
            .map(|(id, entry)| {
                entry
                    .tracker
                    .payload(true, *id, &entry.provider, &entry.model)
            })
            .collect()
    }

    pub fn file_path(dir: &Path) -> PathBuf {
        dir.join("queue-status.json")
    }
}

fn now_epoch_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn write_status_file(inner: &mut HubInner) {
    let Some(dir) = inner.dir.as_ref() else {
        return;
    };
    let queues: Vec<QueuePayload> = inner
        .entries
        .iter()
        .map(|(id, entry)| {
            entry
                .tracker
                .payload(true, *id, &entry.provider, &entry.model)
        })
        .collect();
    let doc = json!({
        "version": 1,
        "updated_at": now_epoch_ms(),
        "queues": queues,
    });
    let Ok(text) = serde_json::to_string(&doc) else {
        return;
    };
    let path = QueueHub::file_path(dir);
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text.as_bytes()).is_ok() {
        if std::fs::rename(&tmp, &path).is_ok() {
            inner.last_write = Some(Instant::now());
            return;
        }
    }
    let _ = std::fs::write(&path, text.as_bytes());
    inner.last_write = Some(Instant::now());
}

/// Build an OpenAI-compatible queue chunk: plain `data:` (no `event:` header),
/// valid chunk fields, empty `choices`, and `a3_queue` metadata. Never carries
/// `usage` or `error` so SDKs neither overwrite usage nor raise `APIError`.
pub fn openai_queue_frame(request_id: &str, model: &str, payload: &QueuePayload) -> Value {
    json!({
        "id": request_id,
        "object": "chat.completion.chunk",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [],
        "a3_queue": payload,
    })
}

/// Standard Anthropic `ping` frame body (`event` and `type` both `ping`).
/// SDKs skip `ping` before JSON parsing; raw SSE readers can read `a3_queue`.
pub fn anthropic_ping_frame(payload: &QueuePayload) -> Value {
    json!({
        "type": "ping",
        "a3_queue": payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_and_eta_only_appear_with_real_progress() {
        let mut t = QueueTracker::default();
        t.apply(QueueEvent::Update(Some(200)));
        assert_eq!(t.position, Some(200));
        assert_eq!(t.rate_per_sec(), None, "no rate before 3s of samples");
        assert_eq!(t.eta_ms(), None);
        assert!(t.payload(true, 1, "trae", "kimi").text.contains("预计剩余待定"));

        // Simulate samples spanning 5s of observed progress: 200 -> 150.
        t.apply(QueueEvent::Update(Some(150)));
        t.samples.clear();
        t.samples.push_back((0, 200));
        t.samples.push_back((5_000, 150));
        let rate = t.rate_per_sec().unwrap();
        assert!((rate - 10.0).abs() < 0.01);
        assert_eq!(t.eta_ms(), Some(15_000));

        // Flat queue position yields no fake ETA.
        t.samples.clear();
        t.samples.push_back((0, 150));
        t.samples.push_back((6_000, 150));
        assert_eq!(t.rate_per_sec(), None);
        assert_eq!(t.eta_ms(), None);

        // Two sessions accumulate queue_ms and clear position on End.
        t.apply(QueueEvent::End);
        assert!(!t.is_open());
        assert_eq!(t.position, None);
        assert_eq!(t.payload(false, 1, "trae", "kimi").state, "dequeued");
    }

    #[test]
    fn hub_publishes_and_removes_active_entries_with_file_snapshot() {
        let dir = std::env::temp_dir().join(format!("a3-queue-hub-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = QueueHub::with_dir(&dir);
        let mut t = QueueTracker::default();
        t.apply(QueueEvent::Update(Some(42)));
        hub.sync(7, "trae", "kimi-k3.2-flash", &t);
        let snap = hub.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].position, Some(42));

        let path = QueueHub::file_path(&dir);
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["queues"].as_array().unwrap().len(), 1);
        assert_eq!(doc["queues"][0]["position"], 42);

        t.apply(QueueEvent::End);
        hub.sync(7, "trae", "kimi-k3.2-flash", &t);
        assert!(hub.snapshot().is_empty());
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["queues"].as_array().unwrap().len(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn history_stripping_removes_only_a3_queue_lines_from_assistant_messages() {
        let mut body = json!({
            "messages": [
                {"role": "user", "content": "【A3Switch】这不是我的标记"},
                {"role": "assistant", "content": format!("{QUEUE_LINE_PREFIX}上游排队中 · 第 50 位\n{QUEUE_LINE_PREFIX}排队结束（共等 20s），开始生成：\n\nOK")},
                {"role": "assistant", "content": [
                    {"type": "text", "text": format!("{QUEUE_LINE_PREFIX}上游排队中\n")},
                    {"type": "tool_use", "id": "t1", "name": "Read", "input": {"path": "a.txt"}}
                ]},
                {"role": "assistant", "content": format!("{QUEUE_LINE_PREFIX}上游排队中\n")},
                {"role": "assistant", "content": "真实回复【A3排队】同行保留"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": format!("{QUEUE_LINE_PREFIX}当前第 9 位\n"), "signature": "synthetic"},
                    {"type": "thinking", "thinking": "模型自己的真实思考", "signature": "real-sig"}
                ], "reasoning_content": format!("{QUEUE_LINE_PREFIX}已等 2s\n")},
            ]
        });
        let removed = strip_queue_lines_from_messages(&mut body);
        assert_eq!(removed, 6);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 5, "pure queue-only assistant message removed: {body}");
        assert_eq!(msgs[0]["content"], "【A3Switch】这不是我的标记", "user text untouched");
        assert_eq!(msgs[1]["content"], "OK");
        assert_eq!(msgs[2]["content"].as_array().unwrap().len(), 1, "empty text block dropped, tool_use kept");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[3]["content"], "真实回复【A3排队】同行保留");
        let last_blocks = msgs[4]["content"].as_array().unwrap();
        assert_eq!(last_blocks.len(), 1, "queue-only thinking block removed with its signature");
        assert_eq!(last_blocks[0]["thinking"], "模型自己的真实思考");
        assert_eq!(last_blocks[0]["signature"], "real-sig");
        assert!(msgs[4].get("reasoning_content").is_none(), "empty stripped reasoning_content removed");
    }

    #[test]
    fn client_frames_have_protocol_safe_shapes() {
        let t = QueueTracker::default();
        let p = t.payload(true, 3, "trae", "kimi");
        let openai = openai_queue_frame("c1", "kimi", &p);
        assert_eq!(openai["choices"], json!([]));
        assert!(openai.get("usage").is_none());
        assert!(openai.get("error").is_none());
        assert_eq!(openai["a3_queue"]["position"], json!(p.position));

        let ping = anthropic_ping_frame(&p);
        assert_eq!(ping["type"], "ping");
        assert!(ping.get("error").is_none());
        let mut with_pos = QueueTracker::default();
        with_pos.apply(QueueEvent::Update(Some(138)));
        let p2 = with_pos.payload(true, 1, "trae", "kimi");
        assert_eq!(p2.body_queue_line(), "【A3Switch】正在排队中，还剩 138 人……\n");
    }
}
