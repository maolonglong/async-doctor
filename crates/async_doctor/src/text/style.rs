//! TTY-aware ANSI styling, CI/agent detection, and OSC-8 links.
//!
//! When color is disabled (piped stdout, CI/coding-agent environments under
//! `--color auto`, `NO_COLOR`, or `--no-color` / `--color never`), every
//! [`anstyle::Style`] in [`Palette`] is empty and `rich` is `false`, so output
//! contains zero escape bytes.

use anstream::{AutoStream, ColorChoice};
use anstyle::{AnsiColor, Color, Style};

use crate::args::ColorWhen;

/// Environment variables that indicate CI or a headless coding agent reading
/// stdout directly, where plain deterministic text is cleaner than TTY chrome.
const CI_OR_AGENT_ENV_VARS: &[&str] = &[
    // CI runners
    "CI",
    "GITHUB_ACTIONS",
    // Cross-agent standard (agentsmd/agents.md#136)
    "AI_AGENT",
    // Agent-specific markers for harnesses without AI_AGENT, older releases, or PTY modes
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CODEX_CI",
    "CODEX_THREAD_ID",
    "CODEX_SANDBOX",
    "CURSOR_AGENT",
    "OPENCODE",
    "AMP_THREAD_ID",
    "AMP_CURRENT_THREAD_ID",
    "ANTIGRAVITY_AGENT",
    "GEMINI_CLI",
    "COPILOT_CLI",
    "COPILOT_AGENT",
    "PI_CODING_AGENT",
    "PI_TOOL_CALL_ID",
    "HERMES_AGENT",
    "CLINE_ACTIVE",
    "ROO_ACTIVE",
    "GOOSE_TERMINAL",
    "WINDSURF_CASCADE_TERMINAL",
    "AUGMENT_AGENT",
    "QWEN_CODE",
];

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// True when ANSI styling, Unicode badges, and OSC-8 links are enabled.
    pub rich: bool,
    pub brand: Style,
    pub bold: Style,
    pub rule_finding: Style,
    pub rule_candidate: Style,
    pub rule_advice: Style,
    pub ok: Style,
    pub warn: Style,
    pub crit: Style,
    pub fix: Style,
    pub choke: Style,
    pub loc: Style,
    pub dim: Style,
}

impl Palette {
    /// Resolve terminal styling from CLI `--color`/`--no-color` and environment.
    pub fn resolve(when: ColorWhen) -> Self {
        match when {
            ColorWhen::Never => Self::plain(),
            ColorWhen::Always => Self::ansi(),
            ColorWhen::Auto => Self::stdout(),
        }
    }

    /// Detect terminal styling for stdout (`NO_COLOR` > `CLICOLOR_FORCE`/`FORCE_COLOR` > TTY & !CI/agent).
    pub fn stdout() -> Self {
        if std::env::var_os("NO_COLOR").is_some() {
            return Self::plain();
        }
        if env_is_truthy("FORCE_COLOR") || env_is_truthy("CLICOLOR_FORCE") {
            return Self::ansi();
        }
        if is_ci_or_agent_env() {
            return Self::plain();
        }
        if AutoStream::choice(&std::io::stdout()) != ColorChoice::Never {
            Self::ansi()
        } else {
            Self::plain()
        }
    }

    pub const fn plain() -> Self {
        Self {
            rich: false,
            brand: Style::new(),
            bold: Style::new(),
            rule_finding: Style::new(),
            rule_candidate: Style::new(),
            rule_advice: Style::new(),
            ok: Style::new(),
            warn: Style::new(),
            crit: Style::new(),
            fix: Style::new(),
            choke: Style::new(),
            loc: Style::new(),
            dim: Style::new(),
        }
    }

    pub const fn ansi() -> Self {
        Self {
            rich: true,
            brand: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Cyan))),
            bold: Style::new().bold(),
            rule_finding: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Red))),
            rule_candidate: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
            rule_advice: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Cyan))),
            ok: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Green))),
            warn: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
            crit: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Red))),
            fix: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green))),
            choke: Style::new()
                .bold()
                .fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
            loc: Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan))),
            dim: Style::new().dimmed(),
        }
    }

    /// Wrap `label` in an OSC-8 terminal hyperlink when rich output is enabled.
    pub fn link(&self, url: &str, label: &str) -> String {
        if self.rich && !url.is_empty() {
            format!("\x1b]8;;{url}\x1b\\{label}\x1b]8;;\x1b\\")
        } else {
            label.to_string()
        }
    }
}

fn is_truthy(value: &str) -> bool {
    let v = value.trim();
    !v.is_empty()
        && !v.eq_ignore_ascii_case("0")
        && !v.eq_ignore_ascii_case("false")
        && !v.eq_ignore_ascii_case("no")
        && !v.eq_ignore_ascii_case("off")
}

fn env_is_truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| is_truthy(&v))
}

fn is_ci_or_agent_env_with<F>(lookup: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    if lookup("TERM").is_some_and(|t| t == "dumb") {
        return true;
    }
    // OpenClaw sets `OPENCLAW_SHELL=exec` for agent tool calls and `tui-local`
    // for human `!` commands, so require an exact match.
    if lookup("OPENCLAW_SHELL").is_some_and(|v| v == "exec") {
        return true;
    }
    CI_OR_AGENT_ENV_VARS
        .iter()
        .any(|k| lookup(k).is_some_and(|v| is_truthy(&v)))
}

pub(crate) fn is_ci_or_agent_env() -> bool {
    is_ci_or_agent_env_with(|k| std::env::var(k).ok())
}

#[cfg(test)]
mod tests {
    use super::{is_ci_or_agent_env_with, is_truthy};

    fn lookup_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find_map(|(k, v)| (*k == key).then(|| (*v).to_string()))
        }
    }

    #[test]
    fn clean_and_interactive_terminal_env_is_not_agent() {
        assert!(!is_ci_or_agent_env_with(lookup_from(&[])));
        assert!(!is_ci_or_agent_env_with(lookup_from(&[(
            "TERM",
            "xterm-256color",
        )])));
        assert!(is_ci_or_agent_env_with(lookup_from(&[("TERM", "dumb")])));
    }

    #[test]
    fn falsy_and_blank_values_are_not_treated_as_active() {
        for falsy in ["", "   ", "0", "false", "FALSE", "no", "NO", "off", "Off"] {
            assert!(!is_truthy(falsy), "expected falsy: {falsy:?}");
            assert!(
                !is_ci_or_agent_env_with(lookup_from(&[("AI_AGENT", falsy)])),
                "AI_AGENT={falsy:?} must not trigger agent mode"
            );
            assert!(
                !is_ci_or_agent_env_with(lookup_from(&[("CI", falsy)])),
                "CI={falsy:?} must not trigger agent mode"
            );
        }
    }

    #[test]
    fn ai_agent_standard_values_trigger_detection() {
        for value in [
            "amp",
            "fx",
            "pi",
            "hermes-agent",
            "opencode",
            "claude-code_2-1-337_agent",
            "github_copilot_vscode_agent",
            "devin@1",
        ] {
            assert!(
                is_ci_or_agent_env_with(lookup_from(&[("AI_AGENT", value)])),
                "AI_AGENT={value:?} should trigger agent mode"
            );
        }
    }

    #[test]
    fn openclaw_shell_matches_exec_only() {
        assert!(is_ci_or_agent_env_with(lookup_from(&[(
            "OPENCLAW_SHELL",
            "exec",
        )])));
        for non_agent in ["tui-local", "acp-client", "1", "EXEC", ""] {
            assert!(
                !is_ci_or_agent_env_with(lookup_from(&[("OPENCLAW_SHELL", non_agent)])),
                "OPENCLAW_SHELL={non_agent:?} must not trigger agent mode"
            );
        }
    }

    #[test]
    fn generic_agent_var_is_not_blindly_matched() {
        assert!(!is_ci_or_agent_env_with(lookup_from(&[(
            "AGENT",
            "build-worker-01",
        )])));
    }

    #[test]
    fn agent_specific_markers_cover_pty_harnesses() {
        for (key, value) in [
            ("CLAUDE_CODE_CHILD_SESSION", "1"),
            ("CODEX_SANDBOX", "seatbelt"),
            ("ANTIGRAVITY_AGENT", "1"),
            ("GEMINI_CLI", "1"),
            ("COPILOT_CLI", "1"),
            ("COPILOT_AGENT", "1"),
            ("PI_CODING_AGENT", "true"),
            ("PI_TOOL_CALL_ID", "tool_123"),
            ("HERMES_AGENT", "true"),
            ("CLINE_ACTIVE", "true"),
            ("ROO_ACTIVE", "true"),
            ("GOOSE_TERMINAL", "1"),
            ("WINDSURF_CASCADE_TERMINAL", "1"),
            ("AUGMENT_AGENT", "1"),
            ("QWEN_CODE", "1"),
        ] {
            assert!(
                is_ci_or_agent_env_with(lookup_from(&[(key, value)])),
                "{key}={value:?} should trigger agent mode"
            );
        }
    }
}
