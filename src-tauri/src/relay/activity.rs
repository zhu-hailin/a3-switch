//! In-memory request state for the desktop. Progress updates are throttled per request.

use super::history::{History, Trace};
use serde::Serialize;
use std::{collections::BTreeMap, time::Instant};
use tokio::sync::watch;

#[derive(Clone, Default, Serialize)]
struct Stats {
    switches: u64,
    directory: u64,
    success: u64,
    failed: u64,
    last: Option<Request>,
    error: Option<String>,
}

#[derive(Clone, Default, Serialize)]
pub struct Snapshot {
    revision: u64,
    requests: Vec<Request>,
    stats: BTreeMap<&'static str, Stats>,
}

#[derive(Clone, Serialize)]
struct Request {
    id: u64,
    provider: &'static str,
    model: String,
    effort: Option<&'static str>,
    streaming: bool,
    started: i64,
    source: &'static str,
    tokens: u64,
    estimated: bool,
    elapsed: u64,
    first_ms: Option<u64>,
    queue_since_ms: Option<u64>,
    queue_position: Option<u64>,
}

#[derive(Clone, Default)]
pub struct Activity {
    feed: watch::Sender<Snapshot>,
    pub history: History,
    pub(super) queues: super::queue::QueueHub,
}

impl Activity {
    pub fn with_dir(dir: &std::path::Path) -> Self {
        Self {
            feed: watch::Sender::default(),
            history: History::with_dir(dir),
            queues: super::queue::QueueHub::with_dir(dir),
        }
    }

    pub fn directory_changed(&self, provider: &'static str) {
        self.feed.send_modify(|s| {
            s.stats.entry(provider).or_default().directory += 1;
            s.revision += 1;
        });
    }

    pub fn account_switched(&self, provider: &'static str) {
        self.feed.send_modify(|s| {
            let stats = s.stats.entry(provider).or_default();
            stats.switches += 1;
            stats.error = None;
            s.revision += 1;
        });
    }

    pub fn is_busy(&self) -> bool {
        !self.feed.borrow().requests.is_empty()
    }

    /// Clear one provider's saved history and dismiss its last error badge.
    pub fn clear_history(&self, provider: &str) -> std::io::Result<()> {
        self.history.clear(provider)?;
        self.feed.send_if_modified(|s| {
            let Some(stats) = s.stats.get_mut(provider) else {
                return false;
            };
            if stats.error.take().is_some() {
                s.revision += 1;
                true
            } else {
                false
            }
        });
        Ok(())
    }

    pub async fn snapshot(&self, after: Option<u64>) -> Snapshot {
        let mut receiver = self.feed.subscribe();
        let snapshot = receiver
            .wait_for(|s| Some(s.revision) != after)
            .await
            .expect("the sender is borrowed for this call");
        snapshot.clone()
    }

    #[cfg(test)]
    pub(super) fn begin(&self, provider: &'static str, model: &str) -> Pending {
        self.start(provider, model, "未知客户端")
    }

    pub(super) fn start(
        &self,
        provider: &'static str,
        model: &str,
        source: &'static str,
    ) -> Pending {
        let id = self.history.allocate_id();
        self.feed.send_modify(|s| {
            s.revision += 1;
            s.requests.push(Request {
                id,
                provider,
                model: model.chars().take(96).collect(),
                effort: None,
                streaming: false,
                started: chrono::Utc::now().timestamp_millis(),
                source,
                tokens: 0,
                estimated: true,
                elapsed: 0,
                first_ms: None,
                queue_since_ms: None,
                queue_position: None,
            });
        });
        Pending {
            activity: self.clone(),
            id,
            trace: Trace::new(id, provider, model, source),
            started: Instant::now(),
            published: None,
            units: 0,
            exact: None,
            had_queue: false,
            tracker: super::queue::QueueTracker::default(),
            queue_text_enabled: true,
            queue_last_line_at: None,
            queue_think_open: false,
            queue_body_emitted: false,
            error: Some("请求中断或客户端取消".into()),
        }
    }
}

/// Owned by the handler, then by its SSE producer until completion or cancellation.
pub(super) struct Pending {
    activity: Activity,
    id: u64,
    pub(super) trace: Trace,
    started: Instant,
    published: Option<Instant>,
    units: u64,
    exact: Option<u64>,
    had_queue: bool,
    tracker: super::queue::QueueTracker,
    queue_text_enabled: bool,
    queue_last_line_at: Option<Instant>,
    queue_think_open: bool,
    queue_body_emitted: bool,
    error: Option<String>,
}

impl Pending {
    pub fn publish(&self) {
        self.activity.history.publish(&self.trace);
    }

    pub fn resolved(&mut self, model: &str, effort: Option<&'static str>) {
        self.trace.resolve(model, effort);
        self.activity.feed.send_if_modified(|s| {
            let Some(request) = s.requests.iter_mut().find(|r| r.id == self.id) else {
                return false;
            };
            if request.model == model && request.effort == effort {
                return false;
            }
            request.model = model.chars().take(96).collect();
            request.effort = effort;
            s.revision += 1;
            true
        });
    }

    pub fn set_queue_text_enabled(&mut self, enabled: bool) {
        self.queue_text_enabled = enabled;
    }

    /// Closing thinking line once a queue ends (or closes implicitly).
    pub fn take_queue_closing(&mut self) -> Option<String> {
        let allow = self.queue_text_enabled && self.trace.row.source != "模型测速";
        let out = if allow && !self.tracker.is_open() && self.queue_think_open {
            Some(super::queue::closing_thinking_line(
                self.tracker.total_queue_ms(),
            ))
        } else {
            None
        };
        self.queue_think_open = false;
        self.queue_last_line_at = None;
        self.queue_body_emitted = false;
        out
    }

    /// Record a Trae upstream queue lifecycle notification. Updates local
    /// status/trace and returns optional client-facing notice text/frames.
    pub fn queue(&mut self, event: super::gateway::QueueEvent) -> super::queue::QueueNotice {
        let before = self.trace.queue_state();
        let session_ms = self.trace.current_queue_session_ms();
        self.trace.queue(event);
        self.tracker.apply(event);
        let after = self.trace.queue_state();
        self.had_queue = after.0.is_some();
        if before != after {
            self.publish();
        }
        self.activity.queues.sync(
            self.id,
            &self.trace.row.provider,
            &self.trace.row.model,
            &self.tracker,
        );
        self.activity.feed.send_if_modified(|s| {
            let Some(request) = s.requests.iter_mut().find(|r| r.id == self.id) else {
                return false;
            };
            let changed = request.queue_since_ms != after.0
                || request.queue_position != after.1
                || (after.0.is_some() && request.streaming);
            request.queue_since_ms = after.0;
            request.queue_position = after.1;
            if after.0.is_some() {
                request.streaming = false;
            }
            request.elapsed = self.started.elapsed().as_millis() as u64;
            if changed {
                s.revision += 1;
            }
            changed
        });
        if before.0.is_none() && after.0.is_some() {
            super::log::write(&format!(
                "trae upstream queue begin id={} model={}",
                self.id, self.trace.row.model
            ));
        } else if before.0.is_some() && after.0.is_none() {
            self.log_queue_end(session_ms);
        }
        let queued = self.tracker.is_open();
        let payload = self.tracker.payload(
            queued,
            self.id,
            &self.trace.row.provider,
            &self.trace.row.model,
        );
        let allow_text = self.queue_text_enabled && self.trace.row.source != "模型测速";
        if !allow_text {
            self.queue_think_open = false;
            self.queue_last_line_at = None;
            self.queue_body_emitted = false;
            return super::queue::QueueNotice {
                payload,
                body_line: None,
                thinking_line: None,
            };
        }
        if !queued {
            let thinking_line = self.take_queue_closing();
            return super::queue::QueueNotice {
                payload,
                body_line: None,
                thinking_line,
            };
        }
        // One body sentence once remaining people is known (or after 1.5s if
        // position is missing); rolling detail lives in thinking every ~2s.
        let body_line = if !self.queue_body_emitted
            && (payload.position.is_some() || payload.waited_ms >= 1_500)
        {
            self.queue_body_emitted = true;
            Some(payload.body_queue_line())
        } else {
            None
        };
        let due = !self.queue_think_open
            || self
                .queue_last_line_at
                .map(|t| t.elapsed().as_millis() >= 2_000)
                .unwrap_or(true);
        // Hold thinking until the body sentence has been emitted (body goes
        // first) so the queue thinking block stays open and unsplit.
        let thinking_line = if !self.queue_body_emitted {
            None
        } else if due {
            self.queue_think_open = true;
            self.queue_last_line_at = Some(Instant::now());
            Some(payload.thinking_line())
        } else {
            None
        };
        super::queue::QueueNotice {
            payload,
            body_line,
            thinking_line,
        }
    }

    fn log_queue_end(&self, session_ms: u64) {
        super::log::write(&format!(
            "trae upstream queue end id={} model={} queue_ms={session_ms} start_position={}",
            self.id,
            self.trace.row.model,
            self.trace
                .queue_start_position()
                .map(|p| p.to_string())
                .unwrap_or_else(|| "?".into())
        ));
    }

    fn clear_queue(&mut self) {
        self.had_queue = false;
        let was_open = self.trace.queue_state().0.is_some();
        let session_ms = self.trace.current_queue_session_ms();
        self.trace.stop_queue();
        self.tracker.close_session();
        self.activity.queues.remove(self.id);
        if was_open {
            self.log_queue_end(session_ms);
        }
        self.activity.feed.send_if_modified(|s| {
            let Some(request) = s.requests.iter_mut().find(|r| r.id == self.id) else {
                return false;
            };
            if request.queue_since_ms.is_none() && request.queue_position.is_none() {
                return false;
            }
            request.queue_since_ms = None;
            request.queue_position = None;
            s.revision += 1;
            true
        });
    }

    pub fn progress(&mut self, units: u64) {
        self.units += units;
        if self.had_queue {
            self.clear_queue();
            self.publish();
        }
        if self
            .published
            .is_some_and(|t| t.elapsed().as_millis() < 300)
        {
            return;
        }
        self.published = Some(Instant::now());
        self.trace.row.tokens = self.units.div_ceil(4);
        self.publish();
        self.activity.feed.send_modify(|s| {
            if let Some(request) = s.requests.iter_mut().find(|r| r.id == self.id) {
                request.streaming = true;
                request.elapsed = self.started.elapsed().as_millis() as u64;
                request.first_ms.get_or_insert(request.elapsed);
                request.tokens = self.units.div_ceil(4);
                s.revision += 1;
            }
        });
    }

    pub fn complete(&mut self, tokens: Option<u64>) {
        self.exact = tokens;
        self.error = None;
    }

    /// Default reason recorded if the request is dropped before it completes.
    pub fn set_cancel_reason(&mut self, reason: &str) {
        self.error = Some(reason.to_string());
    }

    pub fn fail(&mut self, error: &super::ApiError) {
        // Do not copy upstream bodies, headers or prompts into the desktop feed.
        // WorkBuddy rate limits are the exception: the reset time and the
        // upstream's own short notice tell the user when it will recover.
        let reason: String = match error.status.as_u16() {
            _ if super::error::trae_diagnostic(&error.message).is_some() => error.message.clone(),
            _ if error.message.starts_with("未配置 WorkBuddy 凭据") => {
                "WorkBuddy 未配置登录凭据".into()
            }
            _ if error.message.starts_with("WorkBuddy 连接失败") => {
                "WorkBuddy 网关连接失败".into()
            }
            _ if error.message.starts_with("WorkBuddy HTTP 401:")
                || error.message.starts_with("WorkBuddy HTTP 403:") =>
            {
                "WorkBuddy 登录已过期或权限不足".into()
            }
            _ if error.message.starts_with("WorkBuddy HTTP 429:") => {
                let body = error
                    .message
                    .trim_start_matches("WorkBuddy HTTP 429:")
                    .trim();
                let base = "WorkBuddy 请求过于频繁或额度不足";
                match super::workbuddy::http_error_info(body).summary() {
                    Some(detail) => format!("{base}（{detail}）"),
                    None => base.into(),
                }
            }
            _ if error.message.starts_with("WorkBuddy access token") => {
                "WorkBuddy 登录已过期，请重新登录".into()
            }
            400 => "请求参数、模型或上下文不符合要求".into(),
            401 | 403 => "鉴权或权限检查失败".into(),
            404 => "上游模型或接口不存在".into(),
            413 => "请求内容过大".into(),
            429 => "请求过于频繁或额度不足".into(),
            503 => "供应商不可用".into(),
            504 => "上游响应超时".into(),
            _ => "上游请求或响应解析失败".into(),
        };
        self.error = Some(format!("{} · {reason}", error.status.as_u16()));
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.trace.row.tokens = self.units.div_ceil(4);
        if self.trace.queue_state().0.is_some() {
            let session_ms = self.trace.current_queue_session_ms();
            self.trace.stop_queue();
            self.log_queue_end(session_ms);
        }
        self.trace.finish(self.error.as_deref(), self.exact);
        self.tracker.close_session();
        self.activity.queues.remove(self.id);
        self.publish();
        self.activity.feed.send_modify(|s| {
            let Some(index) = s.requests.iter().position(|r| r.id == self.id) else {
                return;
            };
            let mut request = s.requests.remove(index);
            request.queue_since_ms = None;
            request.queue_position = None;
            request.tokens = self.exact.unwrap_or_else(|| self.units.div_ceil(4));
            request.estimated = self.exact.is_none();
            request.elapsed = self.started.elapsed().as_millis() as u64;
            let stats = s.stats.entry(request.provider).or_default();
            stats.last = Some(request);
            if let Some(error) = self.error.take() {
                stats.failed += 1;
                stats.error = Some(error);
            } else {
                stats.success += 1;
                // "最近错误" describes the latest completed request, not a
                // permanent badge: a later success clears it.
                stats.error = None;
            }
            s.revision += 1;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queue_lifecycle_updates_live_snapshot_without_marking_streaming() {
        use super::super::gateway::QueueEvent;
        let activity = Activity::default();
        let mut pending = activity.begin("trae", "kimi-k3.2-flash");
        pending.queue(QueueEvent::Start);
        pending.queue(QueueEvent::Update(Some(150)));
        let snap = activity.snapshot(None).await;
        assert_eq!(snap.requests.len(), 1);
        assert!(!snap.requests[0].streaming);
        assert_eq!(snap.requests[0].queue_position, Some(150));
        assert!(snap.requests[0].queue_since_ms.is_some());
        let wire = serde_json::to_value(&snap).unwrap();
        assert_eq!(wire["requests"][0]["queue_position"], 150);
        assert!(wire["requests"][0]["queue_since_ms"].is_number());
        assert_eq!(activity.history.list("trae")[0].phase, "上游排队");

        pending.queue(QueueEvent::End);
        let ended = activity.snapshot(Some(snap.revision)).await;
        assert_eq!(ended.requests[0].queue_position, None);
        assert_eq!(ended.requests[0].queue_since_ms, None);
        assert_eq!(activity.history.list("trae")[0].phase, "等待输出");

        pending.queue(QueueEvent::Update(Some(80)));
        pending.progress(4);
        let streaming = activity.snapshot(None).await;
        assert!(streaming.requests[0].streaming);
        assert_eq!(streaming.requests[0].queue_position, None);
        pending.complete(Some(1));
        drop(pending);
        let done = activity.snapshot(None).await;
        assert_eq!(done.stats["trae"].success, 1);
        assert!(done.stats["trae"].error.is_none());
        assert_eq!(done.stats["trae"].last.as_ref().unwrap().queue_position, None);
    }

    #[tokio::test]
    async fn concurrent_activity_tracks_each_request_and_only_the_first_fragment() {
        let activity = Activity::default();
        let mut first = activity.begin("trae", "first");
        let second = activity.begin("trae", "second");
        let wb = activity.begin("workbuddy", "other");
        assert!(activity.is_busy());
        let waiting = activity.snapshot(None).await;
        assert_eq!(waiting.requests.len(), 3);
        assert!(waiting.requests.iter().all(|r| !r.streaming));
        first.progress(4);
        first.progress(4);
        let next = activity.snapshot(Some(waiting.revision)).await;
        assert_eq!(next.revision, waiting.revision + 1);
        assert!(next.requests[0].streaming);
        assert!(!next.requests[1].streaming);
        drop(second);
        first.complete(Some(17));
        drop(first);
        let remaining = activity.snapshot(None).await;
        assert_eq!(remaining.requests.len(), 1);
        assert_eq!(remaining.requests[0].provider, "workbuddy");
        let stats = &remaining.stats["trae"];
        assert_eq!((stats.success, stats.failed), (1, 1));
        // The later success clears the error left by the dropped request.
        assert!(stats.error.is_none());
        assert_eq!(stats.last.as_ref().unwrap().tokens, 17);
        assert!(!stats.last.as_ref().unwrap().estimated);
        drop(wb);
        assert!(!activity.is_busy());
        assert!(activity.snapshot(None).await.requests.is_empty());
    }

    #[tokio::test]
    async fn workbuddy_rate_limit_keeps_reset_time_and_upstream_message() {
        let activity = Activity::default();
        let mut failed = activity.begin("workbuddy", "m");
        let error = super::super::ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "WorkBuddy HTTP 429: {\"code\":6004,\"msg\":\"您的使用量已超出频率限制，将在 2026-12-20 18:18:03 UTC+8 重置，您也可以切换其他模型继续使用。\",\"resetAt\":1797761883}",
        );
        failed.fail(&error);
        drop(failed);
        let snapshot = activity.snapshot(None).await;
        let shown = snapshot.stats["workbuddy"].error.as_deref().unwrap();
        assert!(shown.starts_with("429 · WorkBuddy 请求过于频繁或额度不足"));
        assert!(shown.contains("重置"));
        assert!(shown.contains("切换其他模型"));
    }

    #[tokio::test]
    async fn dropped_probe_uses_its_own_timeout_reason() {
        let activity = Activity::default();
        let mut pending = activity.start("trae", "m", "模型测速");
        pending.set_cancel_reason("测速超时或已停止");
        drop(pending);
        let snapshot = activity.snapshot(None).await;
        assert_eq!(
            snapshot.stats["trae"].error.as_deref(),
            Some("测速超时或已停止")
        );
    }

    #[tokio::test]
    async fn a_failure_shows_until_a_later_success_or_history_clear() {
        let activity = Activity::default();
        let mut failed = activity.begin("trae", "m");
        failed.fail(&super::super::ApiError::bad_request("bad"));
        drop(failed);
        let snapshot = activity.snapshot(None).await;
        assert!(snapshot.stats["trae"]
            .error
            .as_deref()
            .unwrap()
            .starts_with("400"));
        assert_eq!(activity.history.list("trae").len(), 1);

        activity.clear_history("trae").unwrap();
        let cleared = activity.snapshot(Some(snapshot.revision)).await;
        assert!(cleared.stats["trae"].error.is_none());
        assert!(activity.history.list("trae").is_empty());

        let mut failed = activity.begin("trae", "m");
        failed.fail(&super::super::ApiError::bad_request("bad"));
        drop(failed);
        let mut ok = activity.begin("trae", "m");
        ok.complete(Some(3));
        drop(ok);
        let recovered = activity.snapshot(None).await;
        assert!(recovered.stats["trae"].error.is_none());
        assert_eq!(recovered.stats["trae"].success, 1);
    }
}
