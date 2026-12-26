//! The account-scoped actions available to interactive clients. Runner-only
//! operations (e.g. claiming a scheduled job) never go through the UI bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Drive,
    Automations,
}

impl Service {
    pub const fn root(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::Automations => "automations",
        }
    }

    pub const fn actions(self) -> &'static [&'static str] {
        match self {
            Self::Drive => &["list", "search", "read", "write", "mkdir", "move", "delete"],
            Self::Automations => &[
                "list",
                "get",
                "create",
                "update",
                "pause",
                "resume",
                "rotate_webhook",
                "delete",
                "run",
                "runs",
                "cancel",
            ],
        }
    }

    pub fn accepts(self, action: &str) -> bool {
        self.actions().contains(&action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_client_operations_have_a_route() {
        assert!(Service::Drive.accepts("read"));
        assert!(Service::Automations.accepts("rotate_webhook"));
        assert!(!Service::Drive.accepts("run"));
        for service in [Service::Drive, Service::Automations] {
            for action in ["", "../list", "claim", "report", "run?x", "list/other"] {
                assert!(!service.accepts(action));
            }
        }
    }
}
