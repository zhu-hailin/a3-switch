//! Bounded per-provider previews, separate from the always-on activity feed.
use super::convert::ToolFragment;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::Instant,
};

const BLOCK: usize = 16 * 1024;
const TOTAL: usize = 128 * 1024;
const HISTORY_PREFIX: &str = "interactions-";
const HISTORY_SUFFIX: &str = ".jsonl";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub id: u64,
    pub provider: String,
    pub source: String,
    pub model: String,
    pub started: i64,
    pub elapsed: u64,
    pub done: bool,
    pub error: Option<String>,
    pub calls: usize,
    pub tokens: u64,
    pub exact: bool,
    pub phase: String,
    pub revision: u64,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Part {
    pub kind: String,
    pub at: u64,
    pub name: String,
    pub id: String,
    pub text: String,
    pub clipped: bool,
    pub index: u32,
    pub failed: bool,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Detail {
    pub row: Row,
    pub protocol: String,
    pub requested: String,
    pub effort: Option<String>,
    pub stream: bool,
    pub bytes: usize,
    pub messages: usize,
    pub tools: usize,
    pub converted: Option<u64>,
    pub sent: Option<u64>,
    pub upstream: Option<usize>,
    pub headers: Option<u64>,
    pub first: Option<u64>,
    pub thinking: Option<u64>,
    pub thought_ms: u64,
    /// Completed time spent in upstream queue sessions, in milliseconds.
    pub queue_ms: u64,
    /// Live queue position while currently queued.
    pub queue_position: Option<u64>,
    /// First queue position reported during this turn.
    pub queue_start_position: Option<u64>,
    /// Milliseconds from request start when the current queue session began.
    pub queue_since_ms: Option<u64>,
    pub fragments: usize,
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub credit: Option<f64>,
    /// Native v5 often returns zero/missing cache counters while billing
    /// may still use cache rates; null counters must not read as confirmed zero.
    #[serde(default)]
    pub cache_unknown: bool,
    pub raw: Option<String>,
    pub finish: Option<String>,
    pub parts: Vec<Part>,
    pub clipped: bool,
    pub dropped: bool,
    pub links: Vec<Link>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Link {
    id: String,
    request: u64,
    result: Part,
}

pub(super) fn redact(text: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:[\w-]*(?:token|password|passwd|secret|api[_-]?key|authorization|cookie|private[_-]?key|access[_-]?key|credential|密钥|密码)["']?\s*[:=]\s*|(?:bearer|basic)\s+|\bsk-|gh[pousr]_|github_pat_|data:image/)[^\r\n]*"#).unwrap()
    });
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<system-reminder>.*?(?:</system-reminder>|$)|-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)").unwrap()
    });
    static DATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-zA-Z0-9+/=_-]{160,}").unwrap());
    let text = HIDDEN.replace_all(text, "[已隐藏]");
    DATA.replace_all(&SECRET.replace_all(&text, "[已隐藏]"), "[已隐藏]")
        .into_owned()
}
fn small(s: &str) -> String {
    redact(&s.chars().take(128).collect::<String>())
}

pub(super) struct Trace {
    pub row: Row,
    detail: Detail,
    start: Instant,
    used: usize,
}
impl Trace {
    pub fn new(id: u64, provider: &'static str, model: &str, source: &'static str) -> Self {
        Self {
            row: Row {
                id,
                provider: provider.to_string(),
                model: small(model),
                source: source.to_string(),
                started: chrono::Utc::now().timestamp_millis(),
                phase: "接收请求".to_string(),
                ..Default::default()
            },
            detail: Detail::default(),
            start: Instant::now(),
            used: 0,
        }
    }
    fn ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn append(&mut self, idx: usize, text: &str) {
        let part = &mut self.detail.parts[idx];
        if part.clipped {
            return;
        }
        let mut n = text
            .len()
            .min(BLOCK - part.text.len())
            .min(TOTAL - self.used);
        while !text.is_char_boundary(n) {
            n -= 1
        }
        part.text.push_str(&text[..n]);
        self.used += n;
        part.clipped |= n < text.len();
    }
    fn add(&mut self, kind: &'static str, id: &str, index: u32) -> Option<usize> {
        if self.detail.parts.len() >= 128 || self.used >= TOTAL {
            self.detail.clipped = true;
            return None;
        }
        let idx = self.detail.parts.len();
        self.detail.parts.push(Part {
            kind: kind.to_string(),
            id: small(id),
            index,
            at: self.ms(),
            ..Default::default()
        });
        Some(idx)
    }
    fn capture(&mut self, kind: &'static str, id: &str, value: &Value, failed: bool) {
        let Some(i) = self.add(kind, id, 0) else {
            return;
        };
        self.detail.parts[i].failed = failed;
        if let Some(s) = value.as_str() {
            self.append(i, s)
        }
        if let Some(blocks) = value.as_array() {
            for b in blocks {
                if self.detail.parts[i].clipped {
                    break;
                }
                let text = match b["type"].as_str() {
                    Some("text") => b["text"].as_str().unwrap_or(""),
                    Some("image" | "image_url") => "[图片]",
                    Some("tool_reference") => b["tool_name"].as_str().unwrap_or(""),
                    _ => continue,
                };
                if !self.detail.parts[i].text.is_empty() {
                    self.append(i, "\n")
                }
                self.append(i, text)
            }
        }
        self.detail.parts[i].text = redact(&self.detail.parts[i].text);
    }
    pub fn request(&mut self, body: &Value, bytes: usize, requested: &str, anthropic: bool) {
        self.detail.bytes = bytes;
        self.detail.requested = small(requested);
        self.detail.protocol = if anthropic {
            "Messages".to_string()
        } else {
            "Chat Completions".to_string()
        };
        self.detail.stream = body["stream"] == true;
        self.detail.tools = body["tools"].as_array().map_or(0, Vec::len);
        let Some(messages) = body["messages"].as_array() else {
            return;
        };
        self.detail.messages = messages.len();
        let mut results = Vec::new();
        for m in messages.iter().rev() {
            match m["role"].as_str() {
                Some("system" | "developer") => continue,
                Some("tool") => {
                    results.push(m);
                    if results.len() == 128 {
                        self.detail.clipped = true;
                        break;
                    }
                }
                Some("user") if results.is_empty() => {
                    let c = &m["content"];
                    if let Some(blocks) = c.as_array() {
                        for b in blocks {
                            match b["type"].as_str() {
                                Some("tool_result") => self.capture(
                                    "result",
                                    b["tool_use_id"].as_str().unwrap_or(""),
                                    &b["content"],
                                    b["is_error"] == true,
                                ),
                                Some("text") => self.capture("input", "", &b["text"], false),
                                Some("image" | "image_url") => self.capture(
                                    "input",
                                    "",
                                    &Value::String("[图片]".into()),
                                    false,
                                ),
                                _ => continue,
                            }
                            if self.detail.clipped {
                                break;
                            }
                        }
                    } else {
                        self.capture("input", "", c, false)
                    }
                    break;
                }
                _ => break,
            }
        }
        for m in results.into_iter().rev() {
            self.capture(
                "result",
                m["tool_call_id"].as_str().unwrap_or(""),
                &m["content"],
                false,
            )
        }
    }
    pub fn resolve(&mut self, model: &str, effort: Option<&'static str>) {
        self.row.model = small(model);
        self.detail.effort = effort.map(str::to_owned);
    }
    pub fn converted(&mut self) {
        self.detail.converted = Some(self.ms());
        self.row.phase = "准备上游请求".to_string()
    }
    pub fn sending(&mut self) {
        self.detail.sent = Some(self.ms());
        self.row.phase = "等待上游".to_string()
    }
    pub fn headers(&mut self, bytes: usize, sent: Instant) {
        self.detail.sent = Some(sent.saturating_duration_since(self.start).as_millis() as u64);
        self.detail.upstream = Some(bytes);
        self.detail.headers = Some(self.ms());
        self.row.phase = "等待输出".to_string();
    }
    fn stop_thinking(&mut self) {
        if self.row.phase == "思考中" {
            self.detail.thought_ms = self.ms() - self.detail.thinking.unwrap_or_default()
        }
    }
    pub(super) fn queue_state(&self) -> (Option<u64>, Option<u64>) {
        (self.detail.queue_since_ms, self.detail.queue_position)
    }
    pub(super) fn current_queue_session_ms(&self) -> u64 {
        self.detail
            .queue_since_ms
            .map(|s| self.ms().saturating_sub(s))
            .unwrap_or(0)
    }
    pub(super) fn queue_start_position(&self) -> Option<u64> {
        self.detail.queue_start_position
    }
    #[cfg(test)]
    pub(super) fn detail_for_test(&self) -> &Detail {
        &self.detail
    }
    pub(super) fn stop_queue(&mut self) {
        if let Some(since) = self.detail.queue_since_ms.take() {
            self.detail.queue_ms = self
                .detail
                .queue_ms
                .saturating_add(self.ms().saturating_sub(since));
        }
        self.detail.queue_position = None;
    }
    pub fn queue(&mut self, event: super::gateway::QueueEvent) {
        use super::gateway::QueueEvent;
        match event {
            QueueEvent::Start => {
                if self.detail.queue_since_ms.is_none() {
                    self.detail.queue_since_ms = Some(self.ms());
                }
            }
            QueueEvent::Update(position) => {
                // `Update(None)` deliberately keeps the previous position to
                // avoid flickering back to a position-less label.
                if self.detail.queue_since_ms.is_none() {
                    self.detail.queue_since_ms = Some(self.ms());
                }
                if let Some(p) = position {
                    self.detail.queue_start_position.get_or_insert(p);
                    self.detail.queue_position = Some(p);
                }
            }
            QueueEvent::End => self.stop_queue(),
        }
        if self.detail.queue_since_ms.is_some() {
            self.row.phase = "上游排队".to_string();
        } else if self.row.phase == "上游排队" {
            self.row.phase = "等待输出".to_string();
        }
    }
    pub fn thought(&mut self) {
        self.stop_queue();
        let at = self.ms();
        self.detail.thinking.get_or_insert(at);
        self.detail.fragments += 1;
        self.row.phase = "思考中".to_string();
        self.detail.thought_ms = at - self.detail.thinking.unwrap();
    }
    pub fn text(&mut self, text: &str) {
        self.stop_queue();
        self.stop_thinking();
        self.row.phase = "返回正文".to_string();
        let at = self.ms();
        self.detail.first.get_or_insert(at);
        let i = if self.detail.parts.last().is_some_and(|p| p.kind == "text") {
            self.detail.parts.len() - 1
        } else if let Some(i) = self.add("text", "", 0) {
            i
        } else {
            return;
        };
        self.append(i, text)
    }
    pub fn tool(&mut self, f: &ToolFragment) {
        self.stop_queue();
        self.stop_thinking();
        self.row.phase = "调用工具".to_string();
        let i = if let Some(i) = self
            .detail
            .parts
            .iter()
            .position(|p| p.kind == "call" && p.index == f.index)
        {
            i
        } else if let Some(i) = self.add("call", &f.id, f.index) {
            i
        } else {
            return;
        };
        let part = &mut self.detail.parts[i];
        if part.id.is_empty() {
            part.id = small(&f.id)
        }
        if part.name.is_empty() && !f.name.is_empty() {
            part.name = small(&f.name);
            self.row.calls += 1
        }
        self.append(i, &f.arguments)
    }
    pub fn cost(&mut self, (read, write): (Option<u64>, Option<u64>), credit: Option<f64>) {
        self.detail.credit = credit;
        self.detail.cache_read = read;
        self.detail.cache_write = write;
    }
    pub(super) fn cache_unknown(&mut self, unknown: bool) {
        self.detail.cache_unknown = unknown;
    }
    pub fn outcome(&mut self, input: Option<u64>, raw: Option<&str>) {
        self.detail.input = input;
        self.detail.raw = raw.map(small);
        self.detail.dropped = self
            .detail
            .parts
            .iter()
            .any(|p| p.kind == "call" && p.name.is_empty())
    }
    pub fn generated_id(&mut self, index: u32, id: &str) {
        if let Some(part) = self
            .detail
            .parts
            .iter_mut()
            .find(|p| p.kind == "call" && p.index == index)
        {
            part.id = small(id);
        }
    }
    pub fn aggregated_ids(&mut self, calls: &[Value]) {
        for (p, c) in self
            .detail
            .parts
            .iter_mut()
            .filter(|p| p.kind == "call" && !p.name.is_empty())
            .zip(calls)
        {
            if let Some(id) = c["id"].as_str() {
                p.id = small(id)
            }
        }
    }
    pub fn client(&mut self, reason: &str) {
        self.detail.finish = Some(small(reason))
    }
    pub fn finish(&mut self, error: Option<&str>, exact: Option<u64>) {
        self.stop_queue();
        self.stop_thinking();
        if self.row.phase == "上游排队" {
            self.row.phase = if error.is_some() {
                "排队中断".to_string()
            } else {
                "等待输出".to_string()
            };
        }
        self.row.done = true;
        self.row.error = error.map(str::to_owned);
        if let Some(n) = exact {
            self.row.tokens = n;
            self.row.exact = true
        }
    }
}

#[derive(Clone)]
pub struct History {
    records: Arc<Mutex<BTreeMap<u64, Detail>>>,
    dir: Option<PathBuf>,
    next_id: Arc<AtomicU64>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            records: Arc::new(Mutex::new(BTreeMap::new())),
            dir: None,
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl History {
    /// Local history backed by append-only per-provider JSONL files. Every
    /// completed request is kept without a count cap; clearing a provider
    /// removes its file.
    pub fn with_dir(dir: &Path) -> Self {
        let mut records = BTreeMap::new();
        let mut max_id = 0u64;
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if !name.starts_with(HISTORY_PREFIX) || !name.ends_with(HISTORY_SUFFIX) {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(detail) = serde_json::from_str::<Detail>(line) else {
                        continue;
                    };
                    max_id = max_id.max(detail.row.id);
                    records.insert(detail.row.id, detail);
                }
            }
        }
        Self {
            records: Arc::new(Mutex::new(records)),
            dir: Some(dir.to_path_buf()),
            next_id: Arc::new(AtomicU64::new(max_id.saturating_add(1))),
        }
    }

    pub(super) fn allocate_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn history_path(&self, provider: &str) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        let safe: String = provider
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
            .collect();
        if safe.is_empty() {
            return None;
        }
        Some(dir.join(format!("{HISTORY_PREFIX}{safe}{HISTORY_SUFFIX}")))
    }

    fn persist_detail(&self, detail: &Detail) {
        let Some(path) = self.history_path(&detail.row.provider) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(line) = serde_json::to_string(detail) else {
            return;
        };
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{line}");
        }
    }

    pub(super) fn publish(&self, t: &Trace) {
        // Mask after combining fragments so credentials split across SSE events stay hidden.
        let mut data = t.detail.clone();
        data.row = t.row.clone();
        data.row.elapsed = t.ms();
        for p in &mut data.parts {
            if matches!(p.kind.as_str(), "call" | "text") {
                p.text = redact(&p.text)
            }
        }
        let mut all = self.records.lock().unwrap();
        let id = data.row.id;
        let was_done = all.get(&id).is_some_and(|d| d.row.done);
        data.row.revision = all.get(&id).map_or(1, |d| d.row.revision + 1);
        if t.row.done && !was_done {
            self.persist_detail(&data);
        }
        all.insert(id, data);
    }
    pub fn list(&self, provider: &str) -> Vec<Row> {
        self.records
            .lock()
            .unwrap()
            .values()
            .rev()
            .filter(|d| d.row.provider == provider)
            .map(|d| d.row.clone())
            .collect()
    }
    pub fn clear(&self, provider: &str) {
        self.records
            .lock()
            .unwrap()
            .retain(|_, d| !d.row.done || d.row.provider != provider);
        if let Some(path) = self.history_path(provider) {
            let _ = fs::remove_file(path);
        }
    }
    pub(super) fn with_details<R>(&self, provider: &str, f: impl FnOnce(&[&Detail]) -> R) -> R {
        let all = self.records.lock().unwrap();
        let mut details: Vec<&Detail> = all
            .values()
            .filter(|d| d.row.provider == provider)
            .collect();
        details.sort_by_key(|d| (d.row.started, d.row.id));
        f(&details)
    }
    pub fn detail(&self, provider: &str, id: u64) -> Option<Detail> {
        let all = self.records.lock().unwrap();
        let mut d = all.get(&id).filter(|d| d.row.provider == provider)?.clone();
        let mut remaining = TOTAL;
        for call in d.parts.iter().filter(|p| {
            p.kind == "call" && !p.id.is_empty() && !p.name.is_empty() && !p.id.contains("[已隐藏]")
        }) {
            let mut matches = all
                .values()
                .filter(|r| r.row.provider == provider && r.row.source == d.row.source)
                .flat_map(|r| r.parts.iter().map(move |p| (r.row.id, p)))
                .filter(|(_, p)| p.id == call.id && matches!(p.kind.as_str(), "result" | "call"));
            if let (Some((original, _)), Some((request, result)), None) =
                (matches.next(), matches.next(), matches.next())
            {
                if original == id
                    && request > id
                    && result.kind == "result"
                    && result.text.len() <= remaining
                {
                    remaining -= result.text.len();
                    d.links.push(Link {
                        id: call.id.clone(),
                        request,
                        result: result.clone(),
                    })
                }
            }
        }
        Some(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn previews_exclude_history_secrets_and_images() {
        let mut t = Trace::new(1, "trae", "demo", "cc");
        t.request(&json!({"system":"private","messages":[{"role":"user","content":"private"},{"role":"assistant","content":"private"},{"role":"user","content":[{"type":"text","text":"hello"},{"type":"tool_result","tool_use_id":"x","content":[{"type":"image","data":"private"},{"type":"text","text":"password=private"}]}]}]}),10,"demo",true);
        t.text("Bearer ");
        t.text("private");
        let h = History::default();
        h.publish(&t);
        let s = serde_json::to_string(&h.detail("trae", 1)).unwrap();
        assert!(!s.contains("private") && s.contains("hello") && s.contains("[图片]"));
        assert!(!redact(r#"{"api_key":"private"}"#).contains("private"));
    }
    #[test]
    fn blocks_and_total_are_bounded_on_unicode_boundaries() {
        let mut t = Trace::new(1, "trae", "m", "cc");
        for _ in 0..20 {
            t.capture("input", "", &json!("字".repeat(BLOCK)), false)
        }
        assert!(
            t.used <= TOTAL
                && t.detail
                    .parts
                    .iter()
                    .all(|p| p.clipped && p.text.len() <= BLOCK)
        );
    }
    #[test]
    fn history_isolated_and_active_survives_clear() {
        let h = History::default();
        for i in 0..53 {
            let mut t = Trace::new(i, "trae", "m", "cc");
            if i != 1 {
                t.finish(None, None)
            }
            h.publish(&t)
        }
        h.publish(&Trace::new(54, "workbuddy", "m", "cc"));
        assert_eq!(h.list("trae").len(), 53);
        assert!(h.detail("trae", 0).is_some());
        h.clear("trae");
        assert_eq!(h.list("trae").len(), 1);
        assert_eq!(h.list("workbuddy").len(), 1);
    }
    #[test]
    fn split_calls_keep_their_ids_and_mask_sensitive_content() {
        let mut t = Trace::new(1, "trae", "demo", "cc");
        for (index, id, name, args) in [
            (0, "a", "", "{\"token\":\""),
            (1, "b", "Other", "{}"),
            (0, "", "Read", "private\"}"),
        ] {
            t.tool(&ToolFragment {
                id: id.into(),
                name: name.into(),
                index,
                arguments: args.into(),
            });
        }
        t.thought();
        t.text("sample");
        t.outcome(Some(0), Some("stop"));
        t.client("tool_use");
        t.finish(None, Some(0));
        let h = History::default();
        h.publish(&t);
        let d = h.detail("trae", 1).unwrap();
        assert_eq!(d.parts[0].id, "a");
        assert_eq!(d.parts[0].name, "Read");
        assert_eq!(d.row.calls, 2);
        assert!(d.row.exact && !d.dropped);
        assert_eq!(d.input, Some(0));
        assert!(!serde_json::to_string(&d).unwrap().contains("private"));
        assert!(!redact("<system-reminder>private\nabc</system-reminder>").contains("private"));
    }

    #[test]
    fn history_persists_unlimited_records_locally_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let h = History::with_dir(dir.path());
        for i in 1..=70u64 {
            let mut t = Trace::new(i, "trae", "m", "cc");
            t.text(&format!("line {i}"));
            t.finish(None, Some(i));
            h.publish(&t);
        }
        assert_eq!(h.list("trae").len(), 70);
        let reopened = History::with_dir(dir.path());
        assert_eq!(reopened.list("trae").len(), 70);
        assert_eq!(reopened.allocate_id(), 71);
        assert_eq!(reopened.detail("trae", 1).unwrap().row.id, 1);
        assert!(reopened.detail("trae", 70).is_some());
        reopened.clear("trae");
        assert!(reopened.list("trae").is_empty());
        assert!(!dir.path().join("interactions-trae.jsonl").exists());
        let cleared = History::with_dir(dir.path());
        assert!(cleared.list("trae").is_empty());
    }

    #[test]
    fn only_unique_tool_results_link() {
        let h = History::default();
        let mut t = Trace::new(1, "trae", "m", "cc");
        t.tool(&ToolFragment {
            id: "abc".into(),
            name: "Read".into(),
            index: 0,
            arguments: "{}".into(),
        });
        h.publish(&t);
        for i in 2..=3 {
            let mut r = Trace::new(i, "trae", "m", "cc");
            r.capture("result", "abc", &json!("ok"), false);
            h.publish(&r);
            assert_eq!(
                h.detail("trae", 1).unwrap().links.len(),
                if i == 2 { 1 } else { 0 }
            );
        }
    }
}
