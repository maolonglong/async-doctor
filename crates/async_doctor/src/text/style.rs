//! TTY-aware ANSI styling, CI/agent detection, score bars, and OSC-8 links.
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
    "CI",
    "GITHUB_ACTIONS",
    "CLAUDECODE",
    "CODEX_CI",
    "CURSOR_AGENT",
    "OPENCODE",
    "AMP_THREAD_ID",
];

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// True when ANSI styling, Unicode badges/bars, and OSC-8 links are enabled.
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

    pub fn score_style(&self, score: u32) -> Style {
        if score >= 85 {
            self.ok
        } else if score >= 60 {
            self.warn
        } else {
            self.crit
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

    /// Render a colored 0-100 score progress bar (only intended for rich TTY).
    pub fn score_bar(&self, score: u32, width: usize) -> String {
        let filled = ((score.min(100) as usize * width) + 50) / 100;
        let empty = width.saturating_sub(filled);
        let sc = self.score_style(score);
        let dim = self.dim;
        let mut out = String::new();
        if filled > 0 {
            out.push_str(&format!("{sc}{}{sc:#}", "█".repeat(filled)));
        }
        if empty > 0 {
            out.push_str(&format!("{dim}{}{dim:#}", "░".repeat(empty)));
        }
        out
    }
}

fn env_is_truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0" && v != "false")
}

fn is_ci_or_agent_env() -> bool {
    if std::env::var("TERM").is_ok_and(|t| t == "dumb") {
        return true;
    }
    CI_OR_AGENT_ENV_VARS.iter().any(|k| env_is_truthy(k))
}
