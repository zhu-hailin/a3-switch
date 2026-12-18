//! In-memory request state for the desktop. Progress updates are throttled per request.

use serde::Serialize;
use super::history::{History, Trace};
use std::{collections::BTreeMap, time::Instant};
use tokio::sync::watch;

#[derive(Clone, Default, Serialize)]
struct Stats {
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
}

#[derive(Clone, Default)]
pub struct Activity {
    feed: watch::Sender<Snapshot>,
    pub history: History,
}

impl Activity {
    pub fn with_dir(dir: &std::path::Path) -> Self {
        Self {
            feed: watch::Sender::default(),
            history: History::with_dir(dir),
        }
    }

    pub fn is_busy(&self) -> bool {
        !self.feed.borrow().requests.is_empty()
    }

    /// Clear one provider's saved history and dismiss its last error badge.
    pub fn clear_history(&self, provider: &str) {
        self.history.clear(provider);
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

    pub fn progress(&mut self, units: u64) {
        self.units += units;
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

    pub fn fail(&mut self, error: &super::ApiError) {
        // Do not copy upstream bodies, headers or prompts into the desktop feed.
        let reason = match error.status.as_u16() {
            _ if error.message.starts_with("未配置 WorkBuddy 凭据") => {
                "WorkBuddy 未配置登录凭据"
            }
            _ if error.message.starts_with("WorkBuddy 连接失败") => "WorkBuddy 网关连接失败",
            _ if error.message.starts_with("WorkBuddy HTTP 401:")
                || error.message.starts_with("WorkBuddy HTTP 403:") =>
            {
                "WorkBuddy 登录已过期或权限不足"
            }
            _ if error.message.starts_with("WorkBuddy HTTP 429:") => {
                "WorkBuddy 请求过于频繁或额度不足"
            }
            _ if error.message.starts_with("WorkBuddy access token") => {
                "WorkBuddy 登录已过期，请重新登录"
            }
            400 => "请求参数、模型或上下文不符合要求",
            401 | 403 => "鉴权或权限检查失败",
            404 => "上游模型或接口不存在",
            413 => "请求内容过大",
            429 => "请求过于频繁或额度不足",
            503 => "供应商不可用",
            504 => "上游响应超时",
            _ => "上游请求或响应解析失败",
        };
        self.error = Some(format!("{} · {reason}", error.status.as_u16()));
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.trace.row.tokens = self.units.div_ceil(4);
        self.trace.finish(self.error.as_deref(), self.exact);
        self.publish();
        self.activity.feed.send_modify(|s| {
            let Some(index) = s.requests.iter().position(|r| r.id == self.id) else {
                return;
            };
            let mut request = s.requests.remove(index);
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
    async fn a_failure_shows_until_a_later_success_or_history_clear() {
        let activity = Activity::default();
        let mut failed = activity.begin("trae", "m");
        failed.fail(&super::super::ApiError::bad_request("bad"));
        drop(failed);
        let snapshot = activity.snapshot(None).await;
        assert!(snapshot.stats["trae"].error.as_deref().unwrap().starts_with("400"));
        assert_eq!(activity.history.list("trae").len(), 1);

        activity.clear_history("trae");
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
