//! Typed built-in diagnostic rule identifiers shared across crates.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Canonical identifier for every built-in `async-doctor` diagnostic rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleId {
    BlockingSleep,
    BlockingSocket,
    BlockingHttp,
    BlockingSubprocess,
    BlockingFile,
    BlockingLock,
    BlockingDb,
    BlockingCpu,
    NestedEventLoop,
    OffloadCoroutine,
    SyncWithAsyncCm,
    SyncForAsyncIterable,
    EagerOffloadCall,
    UnawaitedCoroutine,
    OffloadHasAsyncTwin,
    DanglingTask,
    EphemeralAsyncClient,
    SharedAsyncSession,
    OffloadStatefulSession,
    UselessLocalAsyncLock,
    UnresolvedImport,
}

impl RuleId {
    /// Canonical kebab-case wire name used in reports, SARIF, CLI flags, and docs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BlockingSleep => "blocking-sleep",
            Self::BlockingSocket => "blocking-socket",
            Self::BlockingHttp => "blocking-http",
            Self::BlockingSubprocess => "blocking-subprocess",
            Self::BlockingFile => "blocking-file",
            Self::BlockingLock => "blocking-lock",
            Self::BlockingDb => "blocking-db",
            Self::BlockingCpu => "blocking-cpu",
            Self::NestedEventLoop => "nested-event-loop",
            Self::OffloadCoroutine => "offload-coroutine",
            Self::SyncWithAsyncCm => "sync-with-async-cm",
            Self::SyncForAsyncIterable => "sync-for-async-iterable",
            Self::EagerOffloadCall => "eager-offload-call",
            Self::UnawaitedCoroutine => "unawaited-coroutine",
            Self::OffloadHasAsyncTwin => "offload-has-async-twin",
            Self::DanglingTask => "dangling-task",
            Self::EphemeralAsyncClient => "ephemeral-async-client",
            Self::SharedAsyncSession => "shared-async-session",
            Self::OffloadStatefulSession => "offload-stateful-session",
            Self::UselessLocalAsyncLock => "useless-local-async-lock",
            Self::UnresolvedImport => "unresolved-import",
        }
    }

    /// Parse a canonical kebab-case rule name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "blocking-sleep" => Some(Self::BlockingSleep),
            "blocking-socket" => Some(Self::BlockingSocket),
            "blocking-http" => Some(Self::BlockingHttp),
            "blocking-subprocess" => Some(Self::BlockingSubprocess),
            "blocking-file" => Some(Self::BlockingFile),
            "blocking-lock" => Some(Self::BlockingLock),
            "blocking-db" => Some(Self::BlockingDb),
            "blocking-cpu" => Some(Self::BlockingCpu),
            "nested-event-loop" => Some(Self::NestedEventLoop),
            "offload-coroutine" => Some(Self::OffloadCoroutine),
            "sync-with-async-cm" => Some(Self::SyncWithAsyncCm),
            "sync-for-async-iterable" => Some(Self::SyncForAsyncIterable),
            "eager-offload-call" => Some(Self::EagerOffloadCall),
            "unawaited-coroutine" => Some(Self::UnawaitedCoroutine),
            "offload-has-async-twin" => Some(Self::OffloadHasAsyncTwin),
            "dangling-task" => Some(Self::DanglingTask),
            "ephemeral-async-client" => Some(Self::EphemeralAsyncClient),
            "shared-async-session" => Some(Self::SharedAsyncSession),
            "offload-stateful-session" => Some(Self::OffloadStatefulSession),
            "useless-local-async-lock" => Some(Self::UselessLocalAsyncLock),
            "unresolved-import" => Some(Self::UnresolvedImport),
            _ => None,
        }
    }

    /// Relative severity weight used by [`crate::Report::compute_score`].
    pub const fn severity_weight(self) -> f64 {
        match self {
            Self::NestedEventLoop
            | Self::SyncWithAsyncCm
            | Self::SyncForAsyncIterable
            | Self::EagerOffloadCall
            | Self::UnawaitedCoroutine
            | Self::OffloadCoroutine => 1.5,
            Self::BlockingSleep | Self::BlockingSubprocess => 1.35,
            Self::BlockingHttp | Self::BlockingDb | Self::BlockingSocket => 1.2,
            Self::BlockingLock => 1.1,
            Self::BlockingFile => 0.85,
            Self::BlockingCpu
            | Self::OffloadHasAsyncTwin
            | Self::DanglingTask
            | Self::EphemeralAsyncClient
            | Self::SharedAsyncSession
            | Self::OffloadStatefulSession
            | Self::UselessLocalAsyncLock
            | Self::UnresolvedImport => 1.0,
        }
    }

    /// Agent actionability tier label (`local-fix`, `guided-tradeoff`, or `report-only`).
    pub const fn actionability_label(self) -> &'static str {
        match self {
            Self::SyncWithAsyncCm | Self::SyncForAsyncIterable => "local-fix",
            Self::BlockingSleep
            | Self::BlockingSocket
            | Self::BlockingHttp
            | Self::BlockingSubprocess
            | Self::BlockingFile
            | Self::BlockingLock
            | Self::BlockingDb
            | Self::BlockingCpu
            | Self::DanglingTask
            | Self::EphemeralAsyncClient => "guided-tradeoff",
            Self::NestedEventLoop
            | Self::OffloadCoroutine
            | Self::EagerOffloadCall
            | Self::UnawaitedCoroutine
            | Self::OffloadHasAsyncTwin
            | Self::SharedAsyncSession
            | Self::OffloadStatefulSession
            | Self::UselessLocalAsyncLock
            | Self::UnresolvedImport => "report-only",
        }
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RuleId {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_id_roundtrips_display_and_serde() {
        let all = [
            RuleId::BlockingSleep,
            RuleId::BlockingSocket,
            RuleId::BlockingHttp,
            RuleId::BlockingSubprocess,
            RuleId::BlockingFile,
            RuleId::BlockingLock,
            RuleId::BlockingDb,
            RuleId::BlockingCpu,
            RuleId::NestedEventLoop,
            RuleId::OffloadCoroutine,
            RuleId::SyncWithAsyncCm,
            RuleId::SyncForAsyncIterable,
            RuleId::EagerOffloadCall,
            RuleId::UnawaitedCoroutine,
            RuleId::OffloadHasAsyncTwin,
            RuleId::DanglingTask,
            RuleId::EphemeralAsyncClient,
            RuleId::SharedAsyncSession,
            RuleId::OffloadStatefulSession,
            RuleId::UselessLocalAsyncLock,
            RuleId::UnresolvedImport,
        ];
        for rule in all {
            assert_eq!(RuleId::parse(rule.as_str()), Some(rule));
            assert_eq!(rule.as_str().parse::<RuleId>(), Ok(rule));
            assert_eq!(rule.to_string(), rule.as_str());
        }
        assert_eq!(RuleId::parse("not-a-rule"), None);
    }
}
