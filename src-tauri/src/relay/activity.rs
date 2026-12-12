//! In-memory request state for the desktop. Only phase changes wake the UI.

use serde::Serialize;
use tokio::sync::watch;

#[derive(Clone, Default, Serialize)]
pub struct Snapshot {
    revision: u64,
    requests: Vec<Request>,
}

#[derive(Clone, Serialize)]
struct Request {
    id: u64,
    provider: &'static str,
    model: String,
    effort: Option<&'static str>,
    streaming: bool,
}

#[derive(Clone, Default)]
pub struct Activity(watch::Sender<Snapshot>);

impl Activity {
    pub async fn snapshot(&self, after: Option<u64>) -> Snapshot {
        let mut receiver = self.0.subscribe();
        let snapshot = receiver
            .wait_for(|s| Some(s.revision) != after)
            .await
            .expect("the sender is borrowed for this call");
        snapshot.clone()
    }

    pub(super) fn begin(&self, provider: &'static str, model: &str) -> Pending {
        let mut id = 0;
        self.0.send_modify(|s| {
            s.revision += 1;
            id = s.revision;
            s.requests.push(Request {
                id,
                provider,
                model: model.chars().take(96).collect(),
                effort: None,
                streaming: false,
            });
        });
        Pending {
            activity: self.clone(),
            id,
            streaming: false,
        }
    }
}

/// Owned by the handler, then by its SSE producer until completion or cancellation.
pub(super) struct Pending {
    activity: Activity,
    id: u64,
    streaming: bool,
}

impl Pending {
    pub fn resolved(&self, model: &str, effort: Option<&'static str>) {
        self.activity.0.send_if_modified(|s| {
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

    pub fn first_output(&mut self) {
        if self.streaming {
            return;
        }
        self.streaming = true;
        self.activity.0.send_modify(|s| {
            if let Some(request) = s.requests.iter_mut().find(|r| r.id == self.id) {
                request.streaming = true;
                s.revision += 1;
            }
        });
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.activity.0.send_modify(|s| {
            s.requests.retain(|r| r.id != self.id);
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
        let waiting = activity.snapshot(None).await;
        assert_eq!(waiting.requests.len(), 3);
        assert!(waiting.requests.iter().all(|r| !r.streaming));
        first.first_output();
        first.first_output();
        let next = activity.snapshot(Some(waiting.revision)).await;
        assert_eq!(next.revision, waiting.revision + 1);
        assert!(next.requests[0].streaming);
        assert!(!next.requests[1].streaming);
        drop(second);
        drop(first);
        let remaining = activity.snapshot(None).await;
        assert_eq!(remaining.requests.len(), 1);
        assert_eq!(remaining.requests[0].provider, "workbuddy");
        drop(wb);
        assert!(activity.snapshot(None).await.requests.is_empty());
    }
}
