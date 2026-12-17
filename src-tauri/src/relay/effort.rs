//! Translate a client or desktop preference after resolving the actual model.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    #[default]
    Auto,
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub(super) fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "disabled" => Some(Self::None),
            "minimal" => Some(Self::Minimal),
            "low" | "light" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "extra_high" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    pub(super) fn requested(self, body: &Value) -> Self {
        if self != Self::Auto {
            return self;
        }
        let thinking = &body["thinking"];
        if thinking["type"] == "disabled" || thinking == false {
            return Self::None;
        }
        for level in [
            &body["output_config"]["effort"],
            &body["reasoning_effort"],
            &body["reasoning"]["effort"],
            &body["reasoning_effort_level"],
        ] {
            if let Some(effort) = level.as_str().and_then(Self::parse) {
                return effort;
            }
        }
        // Older Messages clients only send a budget. Use pi-ai's budget
        // breakpoints without modifying the request's output token limit.
        if thinking["type"] == "enabled" {
            return match thinking["budget_tokens"].as_u64() {
                Some(0) => Self::None,
                Some(1..=1024) => Self::Minimal,
                Some(1025..=2048) => Self::Low,
                Some(2049..=8192) => Self::Medium,
                Some(8193..=16384) | None => Self::High,
                Some(16385..=32768) => Self::Xhigh,
                Some(_) => Self::Max,
            };
        }
        Self::Auto
    }

    /// Prefer a supported level at or below the request. Never turn off
    /// reasoning just because the lowest enabled level is higher.
    pub(super) fn fit(self, options: &[Self]) -> Option<Self> {
        if self == Self::Auto {
            return None;
        }
        if self == Self::None && options.contains(&Self::None) {
            return Some(Self::None);
        }
        let levels = options.iter().copied().filter(|e| *e > Self::None);
        levels
            .clone()
            .filter(|e| *e <= self)
            .max()
            .or_else(|| levels.min())
    }

    pub(super) fn trae(self, options: &[Self]) -> Option<&'static str> {
        // Trae's light mode may skip reasoning entirely.
        let target = if self == Self::Medium && !options.contains(&Self::Medium) {
            Self::High
        } else {
            self
        };
        target.fit(options).map(|level| match level {
            Self::Low => "light",
            Self::Xhigh => "extra_high",
            other => other.name(),
        })
    }

    pub(super) fn workbuddy(self, options: Option<&[Self]>) -> Option<&'static str> {
        match options {
            Some(levels) => self.fit(levels).map(Self::name),
            None if self == Self::Auto => None,
            None if self == Self::Minimal => Some("low"),
            None => Some(self.name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Effort::*;
    use serde_json::json;

    #[test]
    fn desktop_override_and_client_efforts_cover_every_level() {
        let levels = [None, Minimal, Low, Medium, High, Xhigh, Max];
        for level in levels {
            let value = level.name();
            assert_eq!(
                Auto.requested(&json!({"output_config":{"effort":value}})),
                level
            );
            assert_eq!(Auto.requested(&json!({"reasoning_effort":value})), level);
            assert_eq!(
                Auto.requested(&json!({"reasoning":{"effort":value}})),
                level
            );
            assert_eq!(
                level.requested(&json!({"thinking":{"type":"disabled"}})),
                level
            );
            assert_eq!(level.workbuddy(Some(&levels)), Some(value));
        }
        assert_eq!(
            Auto.requested(&json!({"thinking":{"type":"disabled"}})),
            None
        );
        assert_eq!(
            Auto.requested(&json!({"thinking":{"type":"adaptive"}})),
            Auto
        );
        for (budget, level) in [
            (1024, Minimal),
            (2048, Low),
            (8192, Medium),
            (16384, High),
            (32000, Xhigh),
            (64000, Max),
        ] {
            assert_eq!(
                Auto.requested(&json!({"thinking":{"type":"enabled","budget_tokens":budget}})),
                level
            );
        }
    }

    #[test]
    fn only_supported_effort_levels_are_sent() {
        assert_eq!(Medium.trae(&[Low, High, Xhigh]), Some("high"));
        assert_eq!(Max.trae(&[Low, High]), Some("high"));
        assert_eq!(Low.trae(&[]), Option::None);
        assert_eq!(Minimal.workbuddy(Some(&[None, High, Xhigh])), Some("high"));
        assert_eq!(Max.workbuddy(Some(&[None, High, Xhigh])), Some("xhigh"));
        assert_eq!(Auto.workbuddy(Some(&[High])), Option::None);
        assert_eq!(High.workbuddy(Some(&[])), Option::None);
    }
}
