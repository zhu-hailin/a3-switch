use serde::Serialize;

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

    pub fn needs_switch(self) -> bool {
        matches!(self, Self::Empty | Self::Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::Health;

    #[test]
    fn ambiguous_failures_never_trigger_switch_or_cleanup() {
        for state in [
            Health::balance(None),
            Health::balance(Some(-1.0)),
            Health::Network,
            Health::http(401),
            Health::http(403),
            Health::http(429),
            Health::http(503),
        ] {
            assert!(!state.needs_switch());
            assert_ne!(state, Health::Ready);
        }
        assert_eq!(Health::http(429), Health::Limited);
        assert_eq!(Health::balance(Some(0.5)), Health::Ready);
        assert!(Health::balance(Some(0.0)).needs_switch());
        assert!(Health::Invalid.needs_switch());
    }
}
