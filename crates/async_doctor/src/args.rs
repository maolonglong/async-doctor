//! Clap surface for the default scan and help subcommands.

use std::path::PathBuf;

use clap::{ArgAction, Parser, Subcommand, ValueEnum};

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
    /// SARIF 2.1.0 (GitHub code scanning). Requires a shared scan root.
    Sarif,
    /// GitHub-Flavored Markdown (step summaries / PR comments).
    Markdown,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum ColorWhen {
    /// Use rich colored output on interactive terminals; plain text when piped or in CI/agents.
    #[default]
    Auto,
    /// Always emit ANSI colors and hyperlinks. Progress still requires a terminal.
    Always,
    /// Disable ANSI styling and decorations.
    Never,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum FailOn {
    /// Exit 1 when findings or unused suppressions remain (default).
    #[default]
    Findings,
    /// Exit 0 even when findings remain (tool errors still exit 2).
    None,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum WhyFormat {
    #[default]
    Text,
    Json,
}

const AFTER_HELP: &str = "\
Examples:
  async-doctor .                         Scan the current project
  async-doctor src/api.py src/db.py      Scan specific files or directories
  async-doctor --changed .               Scan findings touching branch changes
  async-doctor --staged .                Scan findings touching staged changes (pre-commit)
  async-doctor --json .                  Machine-readable JSON output
  async-doctor explain blocking-db       Inspect a rule's evidence boundary and guardrails
  async-doctor why app.py:42 --path .    Inspect diagnostics touching a file:line
  async-doctor why a.py:12 b.py:8 --context --path .  Inspect execution context across sites";

#[derive(Parser, Debug)]
#[command(
    name = "async-doctor",
    version,
    disable_version_flag = true,
    about = "Find blocking calls and coroutine protocol errors in Python async code.",
    long_about = "Find blocking calls and coroutine protocol errors reachable from Python async def code.\n\
                  Zero-config: point at a project directory and run.\n\n\
                  Default scan exit codes:\n\
                    0 = no findings or unused suppressions in scope (also returned for skipped scans)\n\
                    1 = findings present (or unused suppressions)\n\
                    2 = tool error\n\
                  Candidates and advice do not affect the exit code. Check scope.status and complete in --json;\n\
                  incomplete analysis sets complete=false and can still exit 0 or 1.",
    after_help = AFTER_HELP,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub struct Cli {
    /// Print version
    #[arg(
        short = 'v',
        short_alias = 'V',
        long = "version",
        action = ArgAction::Version
    )]
    _version: Option<bool>,

    #[command(subcommand)]
    pub command: Option<Command>,

    /// Project directories or `.py` files to scan (default: current directory).
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Python interpreter or virtualenv prefix to use for module and async-twin resolution.
    #[arg(long, value_name = "PATH")]
    pub python: Option<PathBuf>,

    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Text, conflicts_with = "json")]
    pub format: Format,

    /// Shorthand for `--format json`.
    #[arg(long, conflicts_with = "format")]
    pub json: bool,

    /// Control colored terminal output (`auto`, `always`, `never`).
    #[arg(
        long,
        value_enum,
        default_value_t = ColorWhen::Auto,
        value_name = "WHEN",
        conflicts_with = "no_color"
    )]
    pub color: ColorWhen,

    /// Shorthand for `--color never`.
    #[arg(long, conflicts_with = "color")]
    pub no_color: bool,

    /// Include full environment paths (prefix, interpreter, site-packages) in text output.
    #[arg(long)]
    pub verbose: bool,

    /// Include entries under tests/, docs/, examples/, scripts/, and hidden dirs.
    #[arg(long)]
    pub include_non_production: bool,

    /// Include unresolved dynamic calls and project imports (hidden by default).
    #[arg(long)]
    pub show_unresolved: bool,

    /// Print every finding with its full chain (default human output is grouped).
    #[arg(long)]
    pub expand: bool,

    /// Print only the 0-100 health score on stdout (exit code still reflects findings).
    #[arg(long)]
    pub score: bool,

    /// Report only findings whose call chain touches lines changed vs GIT_REF (or whole untracked/new files).
    ///
    /// Use `--changed` (or `--diff`) for the merge-base with the default branch plus
    /// uncommitted changes, or `--changed=GIT_REF` / `--diff=GIT_REF` for an explicit
    /// ref (`=` is required so `GIT_REF` is not parsed as `PATH`). Analysis still
    /// covers the whole project; only reporting is filtered to entries/hops
    /// overlapping changed hunks (untouched functions in a modified file are
    /// omitted; run without `--changed` for a full-file check).
    ///
    /// Base detection order: `GITHUB_BASE_REF`, branch upstream, `origin/HEAD`,
    /// `origin/main|master`, local `main|master`. When HEAD is on/at that base,
    /// reporting filters to uncommitted + untracked changes only. Outside a git
    /// repo — or when no base can be resolved (shallow detached CI without the
    /// PR base) — prints a note and falls back to the full report.
    #[arg(
        long,
        visible_alias = "diff",
        num_args = 0..=1,
        default_missing_value = "AUTO",
        require_equals = true,
        value_name = "GIT_REF",
        conflicts_with = "staged"
    )]
    pub changed: Option<String>,

    /// Report only findings whose call chain touches git staged (`--cached`) lines (or whole newly staged files).
    ///
    /// Analysis reads the working tree, not an index snapshot. Stage or stash
    /// unstaged edits to tracked Python or configuration files affecting the
    /// scan first (otherwise exits 2). Only reporting is filtered to staged hunks.
    #[arg(long, conflicts_with = "changed")]
    pub staged: bool,

    /// Exit-code policy when findings or unused suppressions remain.
    #[arg(long, value_enum, default_value_t = FailOn::Findings, value_name = "LEVEL")]
    pub fail_on: FailOn,

    /// Suppress findings whose stable ids appear in this baseline file.
    /// New findings and unused suppressions still exit 1 by default.
    #[arg(long, value_name = "FILE")]
    pub baseline: Option<PathBuf>,

    /// Write current findings' stable ids to FILE (after suppressions; before
    /// `--baseline` filtering). Exits 0 on success even with findings.
    /// Incompatible with `--changed` or `--staged` (would write a partial set).
    #[arg(long, value_name = "FILE")]
    pub write_baseline: Option<PathBuf>,

    /// Cap findings, candidates and advice each to N in the rendered output.
    /// Output-only: score, exit code and sinkSites still reflect the full
    /// report. Every sink site keeps an example while N >= site count.
    #[arg(long, value_name = "N")]
    pub max_findings: Option<usize>,
}

impl Cli {
    pub fn effective_format(&self) -> Format {
        if self.json { Format::Json } else { self.format }
    }

    pub fn effective_color(&self) -> ColorWhen {
        if self.no_color {
            ColorWhen::Never
        } else {
            self.color
        }
    }

    pub fn effective_paths(&self) -> Vec<PathBuf> {
        if self.paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            self.paths.clone()
        }
    }

    pub fn wants_json_output(&self) -> bool {
        match &self.command {
            None => matches!(self.effective_format(), Format::Json),
            Some(Command::Explain { format, json, .. }) => {
                *json || matches!(format, WhyFormat::Json)
            }
            Some(Command::Why { format, json, .. }) => *json || matches!(format, WhyFormat::Json),
            _ => false,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Explain rules and candidate reasons, or list them when no ID is given.
    Explain {
        /// Rule ids, docs anchors, badge labels, or candidate reasons (`blocking-sleep`, `#blocking-sleep`, `candidate:blocking-cpu`, `short-lock`, `cheap-path-op`).
        rules: Vec<String>,
        /// Output format (`text` or `json`).
        #[arg(long, value_enum, default_value_t = WhyFormat::Text, conflicts_with = "json")]
        format: WhyFormat,
        /// Shorthand for `--format json`.
        #[arg(long, conflicts_with = "format")]
        json: bool,
    },
    /// Re-scan for findings, candidates and advice touching one or more `file:line` sites.
    Why {
        /// One or more locations as `file:line` (matches the `why` field on findings).
        #[arg(required = true, num_args = 1.., value_name = "FILE:LINE")]
        locations: Vec<String>,
        /// Project directory or `.py` file to scan (default: current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Python interpreter or virtualenv prefix to use while locating the site.
        #[arg(long, value_name = "PATH")]
        python: Option<PathBuf>,
        /// Output format (`text` or `json`).
        #[arg(long, value_enum, default_value_t = WhyFormat::Text, conflicts_with = "json")]
        format: WhyFormat,
        /// Shorthand for `--format json`.
        #[arg(long, conflicts_with = "format")]
        json: bool,
        /// Show every matching chain when >5 entries share a sink/rule.
        #[arg(long)]
        expand: bool,
        /// Include non-production entries while locating the site.
        #[arg(long)]
        include_non_production: bool,
        /// Include unresolved candidates while locating the site.
        #[arg(long)]
        show_unresolved: bool,
        /// Include execution context (enclosing function, event-loop/offload reachability,
        /// enclosing loops and suspension points, resolved calls, and coverage limits).
        #[arg(long)]
        context: bool,
    },
    /// Print the agent triage playbook bundled with this binary (Markdown).
    Playbook,
    /// Install the bundled async-doctor agent skill (.agents/skills + detected agent dirs).
    InstallSkill {
        /// Target project directory (default: current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Overwrite an existing SKILL.md that differs from the bundled copy,
        /// and replace a stale Claude skill symlink/file. Never deletes a real
        /// directory of user files under `.claude/skills/async-doctor`.
        #[arg(long)]
        force: bool,
    },
    /// Manage the on-disk analysis cache (`clean`, `dir`).
    Cache {
        #[command(subcommand)]
        action: CacheCommand,
    },
}

#[derive(Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheCommand {
    /// Remove all cached whole-scan reports and third-party package summaries.
    Clean,
    /// Print the resolved cache directory path.
    Dir,
}
