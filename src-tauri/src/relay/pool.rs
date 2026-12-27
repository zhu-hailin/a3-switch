use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Health {
    Ready,
    Empty,
    Invalid,
    Unauthorized,
    Limited,
    Network,
    Unknown,
    Removed,
    /// The account passed auth and quota checks, but a real chat request was refused.
    Rejected,
}

impl Health {
    pub fn balance(value: Option<f64>) -> Self {
        match value {
            Some(n) if n.is_finite() && n > 0.0 => Self::Ready,
            Some(0.0) => Self::Empty,
            _ => Self::Unknown,
        }
    }

    pub fn http(status: u16) -> Self {
        match status {
            401 | 403 => Self::Unauthorized,
            429 => Self::Limited,
            _ => Self::Unknown,
        }
    }

    /// States that make the active account unsuitable for the next request.
    /// Limited is included so an account pool can move away from a rate-limited
    /// account, but it is never a reason to remove or clean up a login.
    pub fn needs_switch(self) -> bool {
        matches!(
            self,
            Self::Empty | Self::Invalid | Self::Limited | Self::Rejected
        )
    }
}

/// Classify a failed real-chat liveness probe. The HTTP status and the
/// upstream body are both inspected because both providers return business
/// codes inside HTTP 200 streams or 400/429 responses.
pub fn chat_failure(status: Option<u16>, body: &str) -> Health {
    let lower = body.to_ascii_lowercase();
    let compact: String = lower.chars().filter(|ch| !ch.is_whitespace()).collect();
    let limited = status == Some(429)
        || compact.contains("\"code\":429")
        || compact.contains("\"code\":14003")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("model busy")
        || body.contains("限流")
        || body.contains("频率限制")
        || body.contains("请求过于频繁")
        || body.contains("繁忙")
        || body.contains("饱和");
    if limited {
        return Health::Limited;
    }
    let empty = lower.contains("insufficient quota")
        || lower.contains("insufficient_quota")
        || lower.contains("insufficient credit")
        || lower.contains("insufficient balance")
        || lower.contains("quota exceeded")
        || lower.contains("credits exhausted")
        || lower.contains("out of credits")
        || lower.contains("balance is not enough")
        || body.contains("额度不足")
        || body.contains("余额不足")
        || body.contains("积分不足")
        || body.contains("额度已用尽")
        || body.contains("额度耗尽");
    if empty {
        return Health::Empty;
    }
    let unauthorized = status == Some(401)
        || compact.contains("\"code\":401")
        || compact.contains("\"code\":4011")
        || lower.contains("unauthorized")
        || lower.contains("invalid token")
        || lower.contains("token expired")
        || body.contains("未授权");
    if unauthorized {
        return Health::Unauthorized;
    }
    if status == Some(403)
        || status.is_some_and(|code| (400..500).contains(&code))
        || lower.contains("forbidden")
        || lower.contains("request rejected")
        || lower.contains("risk control")
        || body.contains("拒绝")
        || body.contains("风控")
    {
        return Health::Rejected;
    }
    Health::Unknown
}

/// A temporary per-account (optionally per-model) rate limit or empty quota.
/// Stored inside the encrypted account vault so a restart does not forget a
/// limit whose reset time is still in the future.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountLimit {
    /// `None` means the whole account is blocked; `Some(model)` is scoped to
    /// that upstream model id.
    pub model: Option<String>,
    /// Unix seconds when the account/model becomes available again.
    pub until: i64,
    pub reason: String,
}

impl AccountLimit {
    pub fn is_active_for(&self, model: Option<&str>, now: i64) -> bool {
        if self.until <= now {
            return false;
        }
        match (self.model.as_deref(), model) {
            (None, _) => true,
            (Some(limited), Some(wanted)) => limited.eq_ignore_ascii_case(wanted),
            // With no requested model, any active limit is relevant.
            (Some(_), None) => true,
        }
    }
}

pub fn prune_limits(limits: &mut Vec<AccountLimit>, now: i64) {
    limits.retain(|limit| limit.until > now);
}

pub fn active_limits(limits: &[AccountLimit], now: i64) -> Vec<AccountLimit> {
    limits
        .iter()
        .filter(|limit| limit.until > now)
        .cloned()
        .collect()
}

pub fn is_limited(limits: &[AccountLimit], model: Option<&str>, now: i64) -> bool {
    limits.iter().any(|limit| limit.is_active_for(model, now))
}

pub fn record_limit(
    limits: &mut Vec<AccountLimit>,
    model: Option<&str>,
    until: i64,
    reason: &str,
    now: i64,
) {
    prune_limits(limits, now);
    let model = model.map(str::trim).filter(|value| !value.is_empty());
    let reason = reason.trim().chars().take(600).collect::<String>();
    if let Some(existing) = limits
        .iter_mut()
        .find(|limit| match (limit.model.as_deref(), model) {
            (None, None) => true,
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        })
    {
        existing.until = existing.until.max(until);
        if !reason.is_empty() {
            existing.reason = reason;
        }
    } else {
        limits.push(AccountLimit {
            model: model.map(str::to_string),
            until,
            reason,
        });
    }
}

pub fn clear_limit(limits: &mut Vec<AccountLimit>, model: &str, now: i64) {
    prune_limits(limits, now);
    // A chat success for one model also proves the account itself is usable,
    // so drop an account-wide limit as well as the matching model entry.
    limits.retain(|limit| {
        limit
            .model
            .as_deref()
            .is_some_and(|value| !value.eq_ignore_ascii_case(model))
    });
}

#[cfg(test)]
mod tests {
    use super::{chat_failure, clear_limit, is_limited, record_limit, AccountLimit, Health};

    #[test]
    fn ambiguous_failures_never_trigger_cleanup_but_limits_can_switch() {
        for state in [
            Health::balance(None),
            Health::balance(Some(-1.0)),
            Health::Network,
            Health::http(401),
            Health::http(403),
            Health::http(503),
            Health::Unknown,
        ] {
            assert!(!state.needs_switch());
            assert_ne!(state, Health::Ready);
        }
        assert_eq!(Health::http(429), Health::Limited);
        assert!(Health::Limited.needs_switch());
        assert_eq!(Health::balance(Some(0.5)), Health::Ready);
        assert!(Health::balance(Some(0.0)).needs_switch());
        assert!(Health::Invalid.needs_switch());
        assert!(Health::Rejected.needs_switch());
    }

    #[test]
    fn chat_failures_distinguish_limit_quota_auth_and_rejection() {
        assert_eq!(chat_failure(Some(429), ""), Health::Limited);
        assert_eq!(
            chat_failure(Some(400), r#"{"code":14003,"msg":"too many requests"}"#),
            Health::Limited
        );
        assert_eq!(chat_failure(None, "模型繁忙，请稍后再试"), Health::Limited);
        assert_eq!(
            chat_failure(Some(403), r#"{"message":"insufficient quota"}"#),
            Health::Empty
        );
        assert_eq!(chat_failure(None, "当前额度不足"), Health::Empty);
        assert_eq!(chat_failure(Some(401), ""), Health::Unauthorized);
        assert_eq!(
            chat_failure(Some(200), r#"{"code":4011,"message":"unknown device"}"#),
            Health::Unauthorized
        );
        assert_eq!(chat_failure(Some(403), "forbidden"), Health::Rejected);
        assert_eq!(
            chat_failure(Some(400), "request rejected by risk control"),
            Health::Rejected
        );
        assert_eq!(
            chat_failure(Some(200), r#"{"error":"会话被拒绝"}"#),
            Health::Rejected
        );
        assert_eq!(
            chat_failure(Some(503), "upstream unavailable"),
            Health::Unknown
        );
        assert_eq!(chat_failure(Some(200), "unexpected end"), Health::Unknown);
    }

    #[test]
    fn model_limits_are_scoped_and_expire() {
        let mut limits = Vec::new();
        record_limit(&mut limits, Some("model-a"), 200, "rate limited", 100);
        assert!(is_limited(&limits, Some("model-a"), 150));
        assert!(!is_limited(&limits, Some("model-b"), 150));
        assert!(is_limited(&limits, None, 150));
        assert!(!is_limited(&limits, Some("model-a"), 200));
        clear_limit(&mut limits, "model-b", 150);
        assert!(is_limited(&limits, Some("model-a"), 150));
        clear_limit(&mut limits, "model-a", 150);
        assert!(!is_limited(&limits, None, 150));

        record_limit(&mut limits, None, 300, "empty", 100);
        assert!(is_limited(&limits, Some("anything"), 150));
        clear_limit(&mut limits, "anything", 150);
        assert!(!is_limited(&limits, Some("anything"), 150));
        assert!(limits
            .iter()
            .all(|limit: &AccountLimit| limit.until > 150 || limit.until == 300));
    }
}
