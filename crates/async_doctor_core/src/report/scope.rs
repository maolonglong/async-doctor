//! Which part of the project a report covers (`scope` in JSON).

use serde::{Deserialize, Serialize};

/// Requested reporting scope and what the run actually did with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanScope {
    pub mode: ScopeMode,
    pub status: ScopeStatus,
    /// Git ref or merge-base commit that `--changed` diffed against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScopeMode {
    #[default]
    Full,
    Changed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScopeStatus {
    /// The project was analyzed and reporting covers the requested scope.
    #[default]
    Analyzed,
    /// `--changed` found no Python or Python config/lock changes, so nothing
    /// was analyzed. Not a clean result.
    Skipped,
    /// `--changed` could not resolve a git base and reported the full project.
    FullFallback,
}

impl ScanScope {
    pub fn changed(status: ScopeStatus, base: Option<String>) -> Self {
        Self {
            mode: ScopeMode::Changed,
            status,
            base,
        }
    }
}
