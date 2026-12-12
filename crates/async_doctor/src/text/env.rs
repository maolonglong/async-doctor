//! Environment summary formatting for compact and `--verbose` CLI headers.

use async_doctor_core::{EnvironmentKind, ScanEnvironment};

use crate::paths::display_fs_path;

/// Concise single-line environment summary (no long filesystem paths).
pub(crate) fn format_compact_env(env: &ScanEnvironment) -> String {
    match env.kind {
        EnvironmentKind::None => "none (no interpreter/venv found)".to_string(),
        EnvironmentKind::Venv | EnvironmentKind::System => {
            let mut parts = vec![format!("{} ({})", env.kind.as_str(), env.origin)];
            if let Some(py_ver) = extract_python_version(env) {
                parts.push(format!("Python {py_ver}"));
            }
            if !env.frameworks.is_empty() {
                let shown: Vec<&str> = env.frameworks.iter().take(4).map(String::as_str).collect();
                let extra = env.frameworks.len().saturating_sub(shown.len());
                if extra > 0 {
                    parts.push(format!("{} (+{extra} more)", shown.join(", ")));
                } else {
                    parts.push(shown.join(", "));
                }
            }
            parts.join(" · ")
        }
    }
}

/// Full environment paths for `--verbose`.
pub(super) fn format_verbose_env(env: &ScanEnvironment) -> String {
    match env.kind {
        EnvironmentKind::None => "none (no interpreter/venv found)".to_string(),
        EnvironmentKind::Venv | EnvironmentKind::System => {
            let mut parts = vec![format!("{} ({})", env.kind.as_str(), env.origin)];
            if let Some(prefix) = &env.prefix {
                parts.push(format!("prefix {}", display_fs_path(prefix)));
            }
            if let Some(interp) = &env.interpreter {
                parts.push(format!("interpreter {}", display_fs_path(interp)));
            }
            if let Some(sp) = env.site_packages.first() {
                let extra = env.site_packages.len().saturating_sub(1);
                if extra > 0 {
                    parts.push(format!(
                        "site-packages {} (+{extra} more)",
                        display_fs_path(sp)
                    ));
                } else {
                    parts.push(format!("site-packages {}", display_fs_path(sp)));
                }
            }
            if !env.frameworks.is_empty() {
                parts.push(format!("frameworks {}", env.frameworks.join(", ")));
            }
            parts.join(" · ")
        }
    }
}

/// Extract `3.X` version string from `site_packages` or `interpreter` path when present.
fn extract_python_version(env: &ScanEnvironment) -> Option<String> {
    let candidates = env
        .site_packages
        .iter()
        .map(String::as_str)
        .chain(env.interpreter.as_deref());
    for raw in candidates {
        for seg in raw.split(['/', '\\']) {
            let lower = seg.to_ascii_lowercase();
            let Some(rest) = lower.strip_prefix("python") else {
                continue;
            };
            let trimmed = rest.trim_end_matches(".exe");
            let mut parts = trimmed.split('.');
            if let (Some(maj), Some(min)) = (parts.next(), parts.next())
                && maj.chars().all(|c| c.is_ascii_digit())
                && !maj.is_empty()
                && min.chars().all(|c| c.is_ascii_digit())
                && !min.is_empty()
                && parts.next().is_none()
            {
                return Some(format!("{maj}.{min}"));
            }
        }
    }
    None
}
