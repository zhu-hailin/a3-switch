//! Shared model metadata for the desktop, HTTP discovery and plan checks.
use super::gateway::{MembershipInfo, ModelAccess, ModelInfo};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub(super) type Session = (String, [u8; 32]);

pub struct Directory {
    pub models: Vec<ModelInfo>,
    pub membership: MembershipInfo,
    pub access: HashMap<String, ModelAccess>,
    pub max_profiles: HashSet<String>,
    pub warning: Option<String>,
}

impl Directory {
    pub(super) fn new(
        models: Vec<ModelInfo>,
        membership: MembershipInfo,
        access: impl Fn(&ModelInfo, &MembershipInfo) -> ModelAccess,
        warning: Option<String>,
    ) -> Self {
        let access = models
            .iter()
            .map(|m| (m.config_name.clone(), access(m, &membership)))
            .collect();
        Self {
            models,
            membership,
            access,
            max_profiles: HashSet::new(),
            warning,
        }
    }
}

/// Readers queued behind a failed fetch share its error. A later manual
/// refresh may retry immediately. Never replay errors across login sessions.
pub(super) struct FailedRead<K, E> {
    pub key: K,
    pub error: E,
    pub at: Instant,
}

impl<K: Eq, E: Clone> FailedRead<K, E> {
    pub fn shared(&self, key: &K, started: Instant, force: bool) -> Option<E> {
        (self.key == *key
            && (started <= self.at || (!force && self.at.elapsed() < Duration::from_secs(5))))
        .then(|| self.error.clone())
    }
}

// One plan cache per provider, shared by discovery and request gating.
// A failed lookup must never inherit another login's plan.
struct CachedPlan<K> {
    session: K,
    info: MembershipInfo,
    fetched: Instant,
    ttl: Duration,
}

#[derive(Default)]
pub(super) struct Plans<K>(Mutex<Option<CachedPlan<K>>>);

impl<K: Eq> Plans<K> {
    pub async fn get<E: std::fmt::Display>(
        &self,
        session: K,
        ttl: Duration,
        force: bool,
        fetch: impl std::future::Future<Output = Result<MembershipInfo, E>>,
    ) -> MembershipInfo {
        let started = Instant::now();
        let mut cache = self.0.lock().await;
        if let Some(entry) = cache.as_ref() {
            if entry.session == session
                && entry.fetched.elapsed() < entry.ttl
                && (!force || entry.fetched >= started)
            {
                return entry.info.clone();
            }
        }
        let (info, ttl) = match fetch.await {
            Ok(info) => (info, ttl),
            Err(error) => {
                super::log::write(&format!("membership lookup failed: {error}"));
                (MembershipInfo::unknown(), Duration::from_secs(10))
            }
        };
        *cache = Some(CachedPlan {
            session,
            info: info.clone(),
            fetched: Instant::now(),
            ttl,
        });
        info
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn failed_lookup_never_reuses_another_session() {
        let cache = Plans::default();
        let mut paid = MembershipInfo::unknown();
        paid.is_paid = true;
        let ttl = Duration::from_secs(60);
        for other in [("a", 2), ("b", 1)] {
            let first = cache
                .get(("a", 1), ttl, false, async { Ok::<_, &str>(paid.clone()) })
                .await;
            assert!(first.is_paid);
            let next = cache.get(other, ttl, false, async { Err("offline") }).await;
            assert_eq!(next, MembershipInfo::unknown());
        }
    }
}
