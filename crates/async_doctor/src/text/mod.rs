//! Human-readable and agent-friendly text report output.
//!
//! - Interactive TTY (`--color auto` on a terminal outside CI/agent envs, or
//!   `--color always`): branded header, colored 0-100 score bar, crisp status
//!   icons, clickable OSC-8 rule doc links, and a single batched `Next:` footer.
//! - Piped / CI / coding-agent / `--no-color`: zero-ANSI, deterministic,
//!   high-density plain text with the score and environment up front and one
//!   batched `Next:` footer.

mod grouped;
pub mod style;

use std::collections::BTreeSet;
use std::io::Write;
use std::time::Duration;

use async_doctor_core::{
    Advice, Candidate, EntryLabel, EnvironmentKind, Finding, Report, ScanEnvironment,
};

use crate::args::ColorWhen;
use crate::paths::display_fs_path;
use style::Palette;

/// Default number of advice items shown before `--expand`.
pub(crate) const TOP_ADVICE_SHOWN: usize = 10;

const SCORE_BAR_WIDTH: usize = 20;

#[derive(Default)]
pub struct TextOptions {
    /// When true, print every finding with its full chain (JSON-parity volume).
    pub expand: bool,
    /// When true, print full environment paths (`prefix`, `interpreter`, `site-packages`).
    pub verbose: bool,
    /// Color / TTY richness override from `--color` / `--no-color`.
    pub color: ColorWhen,
    /// Findings suppressed by `--baseline`.
    pub suppressed_by_baseline: u32,
    /// Findings suppressed by inline `# async-doctor: ignore[...]`.
    pub suppressed_by_ignore: u32,
    /// Total wall-clock scan duration when invoked from the CLI.
    pub elapsed: Option<Duration>,
}

pub fn write_report(report: &Report, opts: TextOptions) -> anyhow::Result<()> {
    let pal = Palette::resolve(opts.color);
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::with_capacity(64 * 1024, stdout.lock());

    write_header(&mut out, report, &opts, &pal)?;

    if !report.complete {
        let warn = pal.rule_candidate;
        if report.skipped.is_empty() {
            writeln!(
                out,
                "{warn}warning: incomplete analysis (complete=false) — results may omit findings{warn:#}"
            )?;
        } else {
            writeln!(
                out,
                "{warn}warning: incomplete analysis (complete=false; {} skipped) — results may omit findings{warn:#}",
                report.skipped.len()
            )?;
        }
    }

    let mut collapsed = false;
    let mut top_why: Option<String> = None;
    let mut next_rules: Vec<String> = Vec::new();
    let mut seen_rules: BTreeSet<String> = BTreeSet::new();

    if let Some(msg) = &report.message {
        if pal.rich {
            let dim = pal.dim;
            writeln!(out, "\n  {dim}•{dim:#} {msg}")?;
        } else {
            writeln!(out, "{msg}")?;
        }
    } else if report.findings.is_empty() {
        write_clean_status(&mut out, report, &opts, &pal)?;
    } else if opts.expand {
        let b = pal.bold;
        let err = pal.crit;
        if pal.rich {
            writeln!(
                out,
                "  {err}✖{err:#} {b}Found {} finding(s):{b:#}\n",
                report.findings.len()
            )?;
        } else {
            writeln!(out, "Found {} finding(s):\n", report.findings.len())?;
        }
        for finding in &report.findings {
            if seen_rules.insert(finding.rule.clone()) {
                next_rules.push(finding.rule.clone());
            }
            if top_why.is_none() && !finding.why.is_empty() {
                top_why = Some(finding.why.clone());
            }
            write_finding_styled(&mut out, finding, &pal)?;
        }
    } else {
        let outcome = grouped::write_grouped(&mut out, report, &pal)?;
        collapsed |= outcome.collapsed;
        if top_why.is_none() {
            top_why = outcome.top_why;
        }
        for r in outcome.rules {
            if seen_rules.insert(r.clone()) {
                next_rules.push(r);
            }
        }
    }

    let advice_collapsed = write_advice_section(&mut out, report, opts.expand, &pal)?;
    collapsed |= advice_collapsed;
    for a in &report.advice {
        if seen_rules.insert(a.rule.clone()) {
            next_rules.push(a.rule.clone());
        }
        if top_why.is_none() && !a.why.is_empty() {
            top_why = Some(a.why.clone());
        }
    }

    let candidates_collapsed =
        grouped::write_candidates_section(&mut out, report, opts.expand, &pal)?;
    collapsed |= candidates_collapsed;
    for c in &report.candidates {
        if seen_rules.insert(c.rule.clone()) {
            next_rules.push(c.rule.clone());
        }
        if async_doctor_rules::candidate_reason_doc(&c.reason).is_some()
            && seen_rules.insert(c.reason.clone())
        {
            next_rules.push(c.reason.clone());
        }
        if top_why.is_none() && !c.why.is_empty() {
            top_why = Some(c.why.clone());
        }
    }

    let has_trailing_meta =
        report.omitted_non_production_entries > 0 || report.hidden_unresolved_candidates > 0;
    if (!report.advice.is_empty() || !report.candidates.is_empty()) && has_trailing_meta {
        writeln!(out)?;
    }
    if report.omitted_non_production_entries > 0 {
        let dim = pal.dim;
        writeln!(
            out,
            "{dim}(skipped {} non-production async entr{}, use --include-non-production to include){dim:#}",
            report.omitted_non_production_entries,
            if report.omitted_non_production_entries == 1 {
                "y"
            } else {
                "ies"
            }
        )?;
    }
    if report.hidden_unresolved_candidates > 0 {
        let dim = pal.dim;
        writeln!(
            out,
            "{dim}(hid {} unresolved candidate{}, use --show-unresolved to include){dim:#}",
            report.hidden_unresolved_candidates,
            if report.hidden_unresolved_candidates == 1 {
                ""
            } else {
                "s"
            }
        )?;
    }
    if !report.unresolved_summary.is_empty() {
        writeln!(out, "\nUnresolved patterns (by entries affected):")?;
        for pat in &report.unresolved_summary {
            writeln!(
                out,
                "  {} — {} entr{}, {} site{}",
                pat.pattern,
                pat.entries_affected,
                if pat.entries_affected == 1 {
                    "y"
                } else {
                    "ies"
                },
                pat.sites,
                if pat.sites == 1 { "" } else { "s" }
            )?;
        }
    }

    // Location-less unresolved-import aggregates are covered by `environment.note`
    // when present; avoid printing the same message twice in text.
    let note = &report.environment.note;
    let extras: Vec<_> = report
        .location_less_candidates
        .iter()
        .filter(|c| !(c.rule == "unresolved-import" && !note.is_empty()))
        .collect();
    if !extras.is_empty() {
        writeln!(out)?;
        for c in extras {
            writeln!(out, "[{}] {}", c.rule, c.reason)?;
            if !c.fix.hint.is_empty() {
                writeln!(out, "  fix: {}", c.fix.hint)?;
            }
        }
    }

    if !report.unused_suppressions.is_empty() {
        let warn = pal.warn;
        writeln!(
            out,
            "\n{warn}Unused suppressions ({}):{warn:#}",
            report.unused_suppressions.len()
        )?;
        for u in &report.unused_suppressions {
            writeln!(
                out,
                "  {}:{}  ignore[{}] — {}",
                u.file, u.line, u.rule, u.reason
            )?;
        }
    }

    if !note.is_empty() {
        let warn = pal.warn;
        if report.environment.unresolved_third_party_modules.is_empty() {
            writeln!(out, "\n{warn}note:{warn:#} {note}")?;
        } else {
            writeln!(
                out,
                "\n{warn}note:{warn:#} {note} (missing: {})",
                report.environment.unresolved_third_party_modules.join(", ")
            )?;
        }
    }
    let skipped = report.environment.follow_budget_skipped;
    if skipped > 0 {
        writeln!(
            out,
            "note: third-party follow budget reached ({skipped} callees not followed); \
             deep library call chains may be missed"
        )?;
    }

    if !next_rules.is_empty() || top_why.is_some() {
        write_next_steps(
            &mut out,
            &next_rules,
            top_why.as_deref(),
            collapsed && !opts.expand,
            &pal,
        )?;
    }

    if report.message.is_none() {
        write_scan_footer(&mut out, report, opts.elapsed, &pal)?;
    }
    out.flush()?;
    Ok(())
}

fn write_header(
    out: &mut impl Write,
    report: &Report,
    opts: &TextOptions,
    pal: &Palette,
) -> anyhow::Result<()> {
    let ver = env!("CARGO_PKG_VERSION");
    let compact_env = format_compact_env(&report.environment);
    let dim = pal.dim;
    let brand = pal.brand;

    let is_skipped = report.scope.status == async_doctor_core::ScopeStatus::Skipped;
    if pal.rich {
        if is_skipped {
            writeln!(out, "{brand}async-doctor{brand:#} {dim}v{ver}{dim:#}")?;
        } else {
            writeln!(
                out,
                "{brand}async-doctor{brand:#} {dim}v{ver} · {compact_env}{dim:#}"
            )?;
            if opts.verbose {
                writeln!(
                    out,
                    "{dim}Environment: {}{dim:#}",
                    format_verbose_env(&report.environment)
                )?;
            }
        }
        if report.message.is_none() {
            let score = report.score;
            let label = report.score_label();
            let sc = pal.score_style(score);
            let bar = pal.score_bar(score, SCORE_BAR_WIDTH);
            writeln!(out)?;
            writeln!(
                out,
                "  {sc}{score:>3}{sc:#}{dim} / 100{dim:#}  {sc}{label}{sc:#}  {bar}"
            )?;
        }
    } else {
        if report.message.is_none() {
            let files = report.file_count;
            let entries = report.async_entry_count;
            let file_s = if files == 1 { "" } else { "s" };
            let entry_s = if entries == 1 { "y" } else { "ies" };
            let score = report.score;
            let label = report.score_label();
            match opts.elapsed {
                Some(d) => writeln!(
                    out,
                    "async-doctor v{ver} · Score: {score}/100 ({label}) · Scanned {files} file{file_s} · {entries} async entr{entry_s} in {}ms",
                    d.as_millis()
                )?,
                None => writeln!(
                    out,
                    "async-doctor v{ver} · Score: {score}/100 ({label}) · Scanned {files} file{file_s} · {entries} async entr{entry_s}"
                )?,
            }
        } else {
            writeln!(out, "async-doctor v{ver}")?;
        }
        if !is_skipped {
            let env_str = if opts.verbose {
                format_verbose_env(&report.environment)
            } else {
                compact_env
            };
            writeln!(out, "Environment: {env_str}")?;
        }
    }
    Ok(())
}

fn write_clean_status(
    out: &mut impl Write,
    report: &Report,
    opts: &TextOptions,
    pal: &Palette,
) -> anyhow::Result<()> {
    let ok = pal.ok;
    let dim = pal.dim;
    let mut suppressed = Vec::new();
    if opts.suppressed_by_baseline > 0 {
        suppressed.push(format!(
            "{} suppressed by baseline",
            opts.suppressed_by_baseline
        ));
    }
    if opts.suppressed_by_ignore > 0 {
        suppressed.push(format!(
            "{} suppressed by inline ignore",
            opts.suppressed_by_ignore
        ));
    }
    let sup_suffix = if suppressed.is_empty() {
        String::new()
    } else {
        format!(" ({})", suppressed.join(", "))
    };

    if pal.rich {
        let files = report.file_count;
        let entries = report.async_entry_count;
        let file_s = if files == 1 { "" } else { "s" };
        let entry_s = if entries == 1 { "y" } else { "ies" };
        let elapsed_s = match opts.elapsed {
            Some(d) => format!(" in {}ms", d.as_millis()),
            None => String::new(),
        };
        writeln!(
            out,
            "  {ok}✔ No findings{ok:#}{sup_suffix} {dim}· {files} file{file_s} · {entries} async entr{entry_s}{elapsed_s}{dim:#}"
        )?;
    } else {
        writeln!(out, "No findings.{sup_suffix}")?;
    }
    Ok(())
}

fn write_next_steps(
    out: &mut impl Write,
    rules: &[String],
    top_why: Option<&str>,
    show_expand_hint: bool,
    pal: &Palette,
) -> anyhow::Result<()> {
    let dim = pal.dim;
    let b = pal.bold;
    writeln!(out, "\n{b}Next:{b:#}")?;
    if !rules.is_empty() {
        writeln!(
            out,
            "  {dim}explain:{dim:#} async-doctor explain {}",
            rules.join(" ")
        )?;
    }
    if let Some(why) = top_why {
        writeln!(out, "  {dim}why:{dim:#} {why}")?;
    }
    if show_expand_hint {
        writeln!(
            out,
            "  {dim}expand:{dim:#} pass --expand for every call chain"
        )?;
    }
    Ok(())
}

fn write_scan_footer(
    out: &mut impl Write,
    report: &Report,
    elapsed: Option<Duration>,
    pal: &Palette,
) -> anyhow::Result<()> {
    let dim = pal.dim;
    if report.omitted_findings + report.omitted_candidates + report.omitted_advice > 0 {
        writeln!(
            out,
            "{dim}omitted {} finding(s), {} candidate(s), {} advice (--max-findings){dim:#}",
            report.omitted_findings, report.omitted_candidates, report.omitted_advice
        )?;
    }
    if pal.rich && !report.findings.is_empty() {
        let files = report.file_count;
        let entries = report.async_entry_count;
        let file_s = if files == 1 { "" } else { "s" };
        let entry_s = if entries == 1 { "y" } else { "ies" };
        match elapsed {
            Some(d) => writeln!(
                out,
                "\n{dim}Scanned {files} file{file_s} · {entries} async entr{entry_s} in {}ms{dim:#}",
                d.as_millis()
            )?,
            None => writeln!(
                out,
                "\n{dim}Scanned {files} file{file_s} · {entries} async entr{entry_s}{dim:#}"
            )?,
        }
    }
    Ok(())
}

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
fn format_verbose_env(env: &ScanEnvironment) -> String {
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

/// Extract the canonical qualname from a sink/protocol step's `resolution`.
fn resolution_qualname(resolution: &str) -> Option<&str> {
    resolution
        .strip_prefix("blocking sink `")
        .or_else(|| resolution.strip_prefix("protocol error `"))
        .and_then(|r| r.split_once('`').map(|(qualname, _)| qualname))
}

/// Canonical sink qualname for group headers: `blocking sink \`X\`` (or
/// `protocol error \`X\``) on the primary sink hop. Falls back to the call text.
pub(crate) fn sink_label(f: &Finding) -> Option<&str> {
    async_doctor_core::primary_sink_step(f).map(|(_, s)| {
        resolution_qualname(&s.resolution).unwrap_or_else(|| {
            let t = s.text.trim();
            t.split('(').next().unwrap_or(t).trim()
        })
    })
}

/// All distinct sink labels in a finding's chain, preserving primary + merged
/// follow-up operations (e.g. `builtins.open` + `io.BufferedWriter.write`).
pub(crate) fn all_sink_labels(f: &Finding) -> Vec<&str> {
    let mut out = Vec::new();
    for step in &f.chain {
        if let Some(q) = resolution_qualname(&step.resolution)
            && !out.contains(&q)
        {
            out.push(q);
        }
    }
    if out.is_empty()
        && let Some(primary) = sink_label(f)
    {
        out.push(primary);
    }
    out
}

pub fn entry_headline(finding: &Finding) -> String {
    let kind = match finding.entry.label {
        EntryLabel::Other => String::new(),
        other => format!("{} ", other.as_str()),
    };
    format!(
        "{kind}async def {}  {}:{}",
        finding.entry.name, finding.entry.file, finding.entry.line
    )
}

pub fn write_finding(out: &mut impl Write, finding: &Finding) -> anyhow::Result<()> {
    write_finding_styled(out, finding, &Palette::stdout())
}

pub fn write_finding_styled(
    out: &mut impl Write,
    finding: &Finding,
    pal: &Palette,
) -> anyhow::Result<()> {
    let r = pal.rule_finding;
    let fx = pal.fix;
    let dim = pal.dim;
    let badge = pal.link(&finding.docs_url, &format!("[{}]", finding.rule));
    writeln!(out, "{r}{badge}{r:#} {}", entry_headline(finding))?;
    write_chain(out, &finding.chain, "  ", true, pal)?;
    if !finding.conditions.is_empty() {
        writeln!(
            out,
            "  {dim}conditions: {}{dim:#}",
            finding.conditions.join(", ")
        )?;
    }
    if !finding.fix.hint.is_empty() {
        writeln!(out, "  {fx}fix:{fx:#} {}", finding.fix.hint)?;
    }
    if !finding.why.is_empty() {
        writeln!(out, "  {dim}why: {}{dim:#}", finding.why)?;
    }
    writeln!(out)?;
    Ok(())
}

pub(crate) fn write_finding_indented(
    out: &mut impl Write,
    finding: &Finding,
    indent: &str,
    pal: &Palette,
) -> anyhow::Result<()> {
    let dim = pal.dim;
    writeln!(out, "{indent}{}", entry_headline(finding))?;
    write_chain(out, &finding.chain, indent, false, pal)?;
    if !finding.conditions.is_empty() {
        writeln!(
            out,
            "{indent}{dim}conditions: {}{dim:#}",
            finding.conditions.join(", ")
        )?;
    }
    Ok(())
}

fn write_advice_section(
    out: &mut impl Write,
    report: &Report,
    expand: bool,
    pal: &Palette,
) -> anyhow::Result<bool> {
    if report.advice.is_empty() {
        return Ok(false);
    }
    let total = report.advice.len();
    let b = pal.bold;
    let dim = pal.dim;
    let collapsed = !expand && total > TOP_ADVICE_SHOWN;
    writeln!(out)?;
    if !collapsed {
        writeln!(
            out,
            "{b}Advice ({total}){b:#} {dim}— does not fail the run:{dim:#}"
        )?;
        for a in &report.advice {
            write_advice_compact(out, a, pal)?;
        }
    } else {
        writeln!(
            out,
            "{b}Advice ({total}){b:#} {dim}— showing top {TOP_ADVICE_SHOWN} (pass --expand for all); does not fail the run:{dim:#}"
        )?;
        for a in report.advice.iter().take(TOP_ADVICE_SHOWN) {
            write_advice_compact(out, a, pal)?;
        }
    }
    Ok(collapsed)
}

fn advice_display_tag(advice: &Advice) -> &str {
    if advice.rule == async_doctor_rules::RULE_OFFLOAD_HAS_ASYNC_TWIN
        || (advice.category == async_doctor_core::AdviceCategory::Performance
            && advice.actionability == "report-only")
    {
        "report-only"
    } else {
        advice.category.as_str()
    }
}

fn write_advice_compact(
    out: &mut impl Write,
    advice: &Advice,
    pal: &Palette,
) -> anyhow::Result<()> {
    let r = pal.rule_advice;
    let fx = pal.fix;
    let dim = pal.dim;
    let badge = pal.link(&advice.docs_url, &format!("[advice:{}]", advice.rule));
    let prefix = if pal.rich {
        format!("  {r}⚠{r:#} ")
    } else {
        "  ".to_string()
    };
    writeln!(
        out,
        "{prefix}{r}{badge}{r:#} {dim}({}){dim:#}  async def {}  {}:{}",
        advice_display_tag(advice),
        advice.entry.name,
        advice.entry.file,
        advice.entry.line
    )?;
    write_chain(out, &advice.chain, "    ", true, pal)?;
    if !advice.fix.hint.is_empty() {
        writeln!(out, "    {fx}fix:{fx:#} {}", advice.fix.hint)?;
    }
    Ok(())
}

pub fn write_advice(out: &mut impl Write, advice: &Advice) -> anyhow::Result<()> {
    let pal = Palette::stdout();
    let r = pal.rule_advice;
    let fx = pal.fix;
    let dim = pal.dim;
    let badge = pal.link(&advice.docs_url, &format!("[advice:{}]", advice.rule));
    writeln!(
        out,
        "{r}{badge}{r:#} ({})  async def {}  {}:{}",
        advice_display_tag(advice),
        advice.entry.name,
        advice.entry.file,
        advice.entry.line
    )?;
    write_chain(out, &advice.chain, "  ", true, &pal)?;
    if !advice.fix.hint.is_empty() {
        writeln!(out, "  {fx}fix:{fx:#} {}", advice.fix.hint)?;
    }
    if !advice.why.is_empty() {
        writeln!(out, "  {dim}why: {}{dim:#}", advice.why)?;
    }
    writeln!(out)?;
    Ok(())
}

pub fn write_candidate(out: &mut impl Write, candidate: &Candidate) -> anyhow::Result<()> {
    let pal = Palette::stdout();
    let r = pal.rule_candidate;
    let fx = pal.fix;
    let dim = pal.dim;
    let badge = pal.link(&candidate.docs_url, &format!("[{}]", candidate.rule));
    writeln!(
        out,
        "{r}{badge}{r:#} candidate ({})  async def {}  {}:{}",
        candidate.reason, candidate.entry.name, candidate.entry.file, candidate.entry.line
    )?;
    write_chain(out, &candidate.chain, "  ", true, &pal)?;
    if !candidate.fix.hint.is_empty() {
        writeln!(out, "  {fx}fix:{fx:#} {}", candidate.fix.hint)?;
    }
    if !candidate.why.is_empty() {
        writeln!(out, "  {dim}why: {}{dim:#}", candidate.why)?;
    }
    writeln!(out)?;
    Ok(())
}

pub(super) fn write_chain(
    out: &mut impl Write,
    chain: &[async_doctor_core::ChainStep],
    indent: &str,
    show_resolution: bool,
    pal: &Palette,
) -> anyhow::Result<()> {
    let dim = pal.dim;
    let loc = pal.loc;
    for (i, step) in chain.iter().enumerate() {
        let pipe = if i + 1 == chain.len() {
            "└─"
        } else {
            "├─"
        };
        let mut suffix = String::new();
        if step.third_party {
            match &step.package {
                Some(pkg) => suffix.push_str(&format!("  [third-party:{pkg}]")),
                None => suffix.push_str("  [third-party]"),
            }
        }
        if show_resolution && !step.resolution.is_empty() {
            suffix.push_str(&format!("  ({})", step.resolution));
        }
        if suffix.is_empty() {
            writeln!(
                out,
                "{indent}{dim}{pipe}{dim:#} {loc}{}:{}{loc:#}  {}",
                step.file, step.line, step.text
            )?;
        } else {
            writeln!(
                out,
                "{indent}{dim}{pipe}{dim:#} {loc}{}:{}{loc:#}  {}{dim}{suffix}{dim:#}",
                step.file, step.line, step.text
            )?;
        }
    }
    Ok(())
}
