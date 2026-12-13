//! `explain` and `why` subcommands — agent-facing long-form help.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, bail};
use async_doctor_core::{
    Advice, AnalyzeOptions, Candidate, ChainStep, EXIT_OK, Finding, Report, SCHEMA_VERSION,
    primary_sink_step,
};
use async_doctor_rules::rule_doc;
use serde_json::json;

use crate::args::WhyFormat;
use crate::paths::{normalize_path, paths_equal, resolve_cli_path};
use crate::text::{write_advice, write_candidate, write_finding};

const WHY_GROUP_CAP_THRESHOLD: usize = 5;
const WHY_GROUP_SHOWN: usize = 3;

/// Triage workflow printed by `async-doctor playbook`; versioned with the scanner.
const PLAYBOOK_MD: &str = include_str!("playbook.md");

pub fn run_playbook() -> anyhow::Result<ExitCode> {
    write!(std::io::stdout().lock(), "{PLAYBOOK_MD}")?;
    Ok(ExitCode::from(EXIT_OK as u8))
}

pub fn run_explain(rules: &[String], format: WhyFormat) -> anyhow::Result<ExitCode> {
    if rules.is_empty() {
        if matches!(format, WhyFormat::Json) {
            let docs: Vec<_> = async_doctor_rules::RULE_DOCS
                .iter()
                .map(|doc| rule_doc_json(doc, !doc.fix.is_empty()))
                .collect();
            let reasons: Vec<_> = async_doctor_rules::CANDIDATE_REASON_DOCS
                .iter()
                .map(candidate_reason_json)
                .collect();
            let doc = json!({
                "schemaVersion": SCHEMA_VERSION,
                "rules": docs,
                "candidateReasons": reasons,
            });
            crate::write_json_stdout(&doc)?;
            return Ok(ExitCode::from(EXIT_OK as u8));
        }
        let mut out = std::io::stdout().lock();
        for doc in async_doctor_rules::RULE_DOCS {
            writeln!(
                out,
                "{:<26} {:<9} {:<16} {}",
                doc.id,
                doc.kind.label(),
                doc.actionability.label(),
                doc.summary
            )?;
        }
        writeln!(out, "\nCandidate reasons:")?;
        for r in async_doctor_rules::CANDIDATE_REASON_DOCS {
            writeln!(
                out,
                "{:<26} {:<16} {}",
                r.reason, "candidate-reason", r.summary
            )?;
        }
        return Ok(ExitCode::from(EXIT_OK as u8));
    }
    enum ExplainEntry {
        Rule(&'static async_doctor_rules::RuleDoc),
        Reason(&'static async_doctor_rules::CandidateReasonDoc),
    }

    let mut resolved = Vec::with_capacity(rules.len());
    let mut seen_rules: HashSet<&'static str> = HashSet::new();
    let mut seen_reasons: HashSet<&'static str> = HashSet::new();
    for rule in rules {
        if let Some(doc) = rule_doc(rule) {
            if seen_rules.insert(doc.id) {
                resolved.push(ExplainEntry::Rule(doc));
            }
        } else if let Some(reason_doc) = async_doctor_rules::candidate_reason_doc(rule) {
            if seen_reasons.insert(reason_doc.reason) {
                resolved.push(ExplainEntry::Reason(reason_doc));
            }
        } else {
            let known: Vec<&str> = async_doctor_rules::RULE_DOCS.iter().map(|r| r.id).collect();
            let reasons: Vec<&str> = async_doctor_rules::CANDIDATE_REASON_DOCS
                .iter()
                .map(|r| r.reason)
                .collect();
            bail!(
                "unknown rule `{rule}`.\nKnown rules: {}\nCandidate reasons: {}",
                known.join(", "),
                reasons.join(", ")
            );
        }
    }
    if matches!(format, WhyFormat::Json) {
        let mut rule_docs = Vec::new();
        let mut reason_docs = Vec::new();
        for entry in &resolved {
            match entry {
                ExplainEntry::Rule(doc) => rule_docs.push(rule_doc_json(doc, !doc.fix.is_empty())),
                ExplainEntry::Reason(r) => reason_docs.push(candidate_reason_json(r)),
            }
        }
        let mut doc = json!({
            "schemaVersion": SCHEMA_VERSION,
            "rules": rule_docs,
        });
        if !reason_docs.is_empty() {
            doc["candidateReasons"] = json!(reason_docs);
        }
        crate::write_json_stdout(&doc)?;
        return Ok(ExitCode::from(EXIT_OK as u8));
    }
    let mut out = std::io::stdout().lock();
    for (idx, entry) in resolved.iter().enumerate() {
        if idx > 0 {
            writeln!(out, "\n---\n")?;
        }
        match entry {
            ExplainEntry::Rule(doc) => write!(out, "{}", doc.explain_text())?,
            ExplainEntry::Reason(r) => write!(out, "{}", r.explain_text())?,
        }
    }
    Ok(ExitCode::from(EXIT_OK as u8))
}

fn candidate_reason_json(r: &async_doctor_rules::CandidateReasonDoc) -> serde_json::Value {
    json!({
        "reason": r.reason,
        "title": r.title,
        "rules": r.rules,
        "summary": r.summary,
        "body": r.body,
    })
}

fn rule_doc_json(doc: &async_doctor_rules::RuleDoc, include_fix: bool) -> serde_json::Value {
    json!({
        "id": doc.id,
        "kind": doc.kind.label(),
        "actionability": doc.actionability.label(),
        "title": doc.title,
        "summary": doc.summary,
        "body": doc.body,
        "evidenceBoundary": doc.kind.evidence_boundary(),
        "check": doc.check,
        "guardrails": doc.guardrails,
        "fix": if include_fix { doc.fix } else { "" },
        "docsAnchor": doc.docs_anchor(),
        "docsUrl": doc.docs_url(),
    })
}

pub fn run_why(
    location: &str,
    path: &Path,
    python: Option<&Path>,
    format: WhyFormat,
    expand: bool,
    include_non_production: bool,
    show_unresolved: bool,
) -> anyhow::Result<ExitCode> {
    let (file, line) = parse_location(location)
        .with_context(|| format!("invalid location `{location}` (expected file:line)"))?;

    let options = AnalyzeOptions {
        include_non_production,
        show_unresolved,
    };
    let abs_path = resolve_cli_path(path);
    let resolved_python = python.map(resolve_cli_path);
    let scan_opts = async_doctor_ty::ScanOptions {
        analyze: options,
        python: resolved_python,
        cache_dir: None,
    };
    let show_progress =
        format == WhyFormat::Text && crate::progress::enabled(crate::args::ColorWhen::Auto);
    let mut report = crate::progress::scan(&abs_path, &scan_opts, show_progress)
        .with_context(|| format!("failed to scan `{}`", abs_path.display()))?;
    // Same rewrite and inline-suppression pass the default scan applies.
    crate::rewrite_why_commands(&mut report, path, python, include_non_production);
    let scan_root = if abs_path.is_file() {
        abs_path
            .parent()
            .unwrap_or(abs_path.as_path())
            .to_path_buf()
    } else {
        abs_path.clone()
    };
    let scan_root = dunce::canonicalize(&scan_root).unwrap_or(scan_root);
    let single_file = abs_path.is_file().then_some(abs_path.as_path());
    let mut report = crate::suppress::apply_scoped(report, &scan_root, single_file)?.report;
    report.refresh_sink_sites();
    if !report.complete {
        eprintln!(
            "warning: analysis incomplete (complete=false); skipped: {}",
            report.skipped.join(", ")
        );
    }
    if let Some(gaps) = report.environment.coverage_gaps() {
        eprintln!("note: scan coverage: {gaps}");
    }

    let mut matches = findings_at(&report, &file, line);
    let mut surfaced_from_hidden_unresolved = false;
    if !show_unresolved && report.hidden_unresolved_candidates > 0 {
        let fallback_opts = async_doctor_ty::ScanOptions {
            analyze: AnalyzeOptions {
                include_non_production,
                show_unresolved: true,
            },
            python: python.map(resolve_cli_path),
            cache_dir: None,
        };
        if let Ok(mut fallback_report) =
            crate::progress::scan(&abs_path, &fallback_opts, show_progress)
        {
            crate::rewrite_why_commands(&mut fallback_report, path, python, include_non_production);
            if let Ok(suppressed) =
                crate::suppress::apply_scoped(fallback_report, &scan_root, single_file)
            {
                let fallback_matches = findings_at(&suppressed.report, &file, line);
                let existing_ids: HashSet<String> =
                    matches.candidates.iter().map(|c| c.id.clone()).collect();
                for c in fallback_matches.candidates {
                    if !existing_ids.contains(&c.id) {
                        matches.candidates.push(c);
                        surfaced_from_hidden_unresolved = true;
                    }
                }
            }
        }
    }

    let mut rule_corrections: BTreeMap<String, bool> = BTreeMap::new();
    for (rule, fix) in matches
        .findings
        .iter()
        .map(|f| (&f.rule, &f.fix))
        .chain(matches.candidates.iter().map(|c| (&c.rule, &c.fix)))
        .chain(matches.advice.iter().map(|a| (&a.rule, &a.fix)))
    {
        *rule_corrections.entry(rule.clone()).or_insert(false) |= !fix.hint.is_empty();
    }

    let mut distinct_reasons: Vec<&'static async_doctor_rules::CandidateReasonDoc> = Vec::new();
    let mut seen_reason_ids: HashSet<&'static str> = HashSet::new();
    for c in &matches.candidates {
        if let Some(doc) = async_doctor_rules::candidate_reason_doc(&c.reason)
            && seen_reason_ids.insert(doc.reason)
        {
            distinct_reasons.push(doc);
        }
    }

    if matches!(format, WhyFormat::Json) {
        let rules: Vec<_> = rule_corrections
            .iter()
            .map(|(id, has_correction)| {
                if let Some(doc) = rule_doc(id) {
                    rule_doc_json(doc, *has_correction)
                } else {
                    json!({
                        "id": id,
                        "docsAnchor": format!("#{id}"),
                    })
                }
            })
            .collect();
        let mut doc = json!({
            "schemaVersion": SCHEMA_VERSION,
            "complete": report.complete,
            "skipped": report.skipped,
            "environment": report.environment,
            "scope": report.scope,
            "location": {
                "file": file,
                "line": line,
            },
            "findings": matches.findings,
            "candidates": matches.candidates,
            "advice": matches.advice,
            "rules": rules,
        });
        if !distinct_reasons.is_empty() {
            doc["candidateReasons"] = json!(
                distinct_reasons
                    .iter()
                    .copied()
                    .map(candidate_reason_json)
                    .collect::<Vec<_>>()
            );
        }
        if surfaced_from_hidden_unresolved {
            doc["surfacedFromHiddenUnresolved"] = json!(true);
        }
        crate::write_json_stdout(&doc)?;
        return Ok(ExitCode::from(EXIT_OK as u8));
    }

    let mut out = std::io::stdout().lock();
    if matches.findings.is_empty() && matches.candidates.is_empty() && matches.advice.is_empty() {
        writeln!(
            out,
            "No findings, candidates, or advice touch {file}:{line} under {}.",
            scan_root.display()
        )?;
        let candidate_path = if Path::new(&file).is_absolute() {
            Path::new(&file).to_path_buf()
        } else {
            scan_root.join(&file)
        };
        if !candidate_path.exists() {
            writeln!(
                out,
                "Hint: paths are reported relative to the scan root; try the path from JSON output."
            )?;
        }
        if !include_non_production
            && report.omitted_non_production_entries > 0
            && async_doctor_core::is_non_production_entry_path(&file)
        {
            writeln!(
                out,
                "Note: {} non-production entry/entries (tests/docs/examples) were omitted; rerun with --include-non-production if this path is under tests.",
                report.omitted_non_production_entries
            )?;
        }
        return Ok(ExitCode::from(EXIT_OK as u8));
    }

    // Suppress redundant self-referential `why: async-doctor why ...` lines inside `why` text output.
    for f in &mut matches.findings {
        f.why.clear();
    }
    for c in &mut matches.candidates {
        c.why.clear();
    }
    for a in &mut matches.advice {
        a.why.clear();
    }

    if surfaced_from_hidden_unresolved {
        writeln!(
            out,
            "Unresolved dynamic call at {file}:{line} ({} candidate(s), hidden from default scan — not proven safe; pass --show-unresolved on scan to list all):\n",
            matches.candidates.len()
        )?;
    } else {
        writeln!(
            out,
            "Evidence for {file}:{line} ({} finding(s), {} candidate(s), {} advice):\n",
            matches.findings.len(),
            matches.candidates.len(),
            matches.advice.len()
        )?;
    }

    let mut distinct_docs = Vec::new();
    let mut seen_rule_ids: HashSet<&'static str> = HashSet::new();
    let mut record_rule = |r: &str| {
        if let Some(doc) = rule_doc(r)
            && seen_rule_ids.insert(doc.id)
        {
            let mut doc = *doc;
            if !rule_corrections[doc.id] {
                doc.fix = "";
            }
            distinct_docs.push(doc);
        }
    };

    for group in group_by_sink_and_rule(&matches.findings, finding_sink_key) {
        record_rule(&group[0].rule);
        let (_, sink_file, sink_line) = finding_sink_key(group[0]);
        let shown = if !expand && group.len() > WHY_GROUP_CAP_THRESHOLD {
            WHY_GROUP_SHOWN
        } else {
            group.len()
        };
        for f in group.iter().take(shown) {
            write_finding(&mut out, f)?;
            write_hop_resolution(&mut out, &f.chain)?;
        }
        if group.len() > shown {
            writeln!(
                out,
                "... and {} more entries (pass --expand to list all)\n",
                group.len() - shown
            )?;
        }
        if let Some(site) = report.sink_sites.iter().find(|s| {
            s.fix_group_id == group[0].fix.fix_group_id
                && s.file == sink_file
                && s.line == sink_line
        }) && site.sync_caller_count > 0
        {
            let caller_s = if site.sync_caller_count == 1 { "" } else { "s" };
            let reach_verb = if site.sync_caller_count == 1 {
                "reaches"
            } else {
                "reach"
            };
            match site.sample_sync_caller.as_deref() {
                Some(sample) if !sample.is_empty() => writeln!(
                    out,
                    "Sync callers: {} observed sync caller{caller_s} also {reach_verb} this helper (e.g. {sample}).\n",
                    site.sync_caller_count
                )?,
                _ => writeln!(
                    out,
                    "Sync callers: {} observed sync caller{caller_s} also {reach_verb} this helper.\n",
                    site.sync_caller_count
                )?,
            }
        }
    }

    for group in group_by_sink_and_rule(&matches.candidates, candidate_sink_key) {
        record_rule(&group[0].rule);
        let shown = if !expand && group.len() > WHY_GROUP_CAP_THRESHOLD {
            WHY_GROUP_SHOWN
        } else {
            group.len()
        };
        for c in group.iter().take(shown) {
            write_candidate(&mut out, c)?;
            write_hop_resolution(&mut out, &c.chain)?;
        }
        if group.len() > shown {
            writeln!(
                out,
                "... and {} more entries (pass --expand to list all)\n",
                group.len() - shown
            )?;
        }
    }

    for group in group_by_sink_and_rule(&matches.advice, advice_sink_key) {
        record_rule(&group[0].rule);
        let shown = if !expand && group.len() > WHY_GROUP_CAP_THRESHOLD {
            WHY_GROUP_SHOWN
        } else {
            group.len()
        };
        for a in group.iter().take(shown) {
            write_advice(&mut out, a)?;
            write_hop_resolution(&mut out, &a.chain)?;
        }
        if group.len() > shown {
            writeln!(
                out,
                "... and {} more entries (pass --expand to list all)\n",
                group.len() - shown
            )?;
        }
    }

    for reason_doc in distinct_reasons {
        writeln!(
            out,
            "Candidate reason `{}` — {}\n  {}\n  {}\n",
            reason_doc.reason, reason_doc.title, reason_doc.summary, reason_doc.body
        )?;
    }

    for doc in distinct_docs {
        writeln!(out, "{}", doc.explain_text())?;
    }

    Ok(ExitCode::from(EXIT_OK as u8))
}

fn write_hop_resolution(out: &mut impl Write, chain: &[ChainStep]) -> anyhow::Result<()> {
    writeln!(out, "Hop resolution:")?;
    for (i, step) in chain.iter().enumerate() {
        let res = if step.resolution.is_empty() {
            "(unspecified)"
        } else {
            step.resolution.as_str()
        };
        writeln!(out, "  {}. {}:{} — {res}", i + 1, step.file, step.line)?;
    }
    writeln!(out)?;
    Ok(())
}

fn finding_sink_key(f: &Finding) -> (&str, &str, u32) {
    let (file, line) = primary_sink_step(f)
        .map(|(_, s)| (s.file.as_str(), s.line))
        .unwrap_or((f.entry.file.as_str(), f.entry.line));
    (f.rule.as_str(), file, line)
}

fn candidate_sink_key(c: &Candidate) -> (&str, &str, u32) {
    let (file, line) = c
        .chain
        .last()
        .map(|s| (s.file.as_str(), s.line))
        .unwrap_or((c.entry.file.as_str(), c.entry.line));
    (c.rule.as_str(), file, line)
}

fn advice_sink_key(a: &Advice) -> (&str, &str, u32) {
    let (file, line) = a
        .chain
        .last()
        .map(|s| (s.file.as_str(), s.line))
        .unwrap_or((a.entry.file.as_str(), a.entry.line));
    (a.rule.as_str(), file, line)
}

fn group_by_sink_and_rule<'a, T>(
    items: &'a [T],
    key_fn: fn(&'a T) -> (&'a str, &'a str, u32),
) -> Vec<Vec<&'a T>> {
    let mut keys: Vec<(&'a str, &'a str, u32)> = Vec::new();
    let mut groups: Vec<Vec<&'a T>> = Vec::new();
    for item in items {
        let key = key_fn(item);
        if let Some(pos) = keys.iter().position(|k| *k == key) {
            groups[pos].push(item);
        } else {
            keys.push(key);
            groups.push(vec![item]);
        }
    }
    groups
}

struct SiteMatches {
    findings: Vec<Finding>,
    candidates: Vec<Candidate>,
    advice: Vec<Advice>,
}

fn findings_at(report: &Report, file: &str, line: u32) -> SiteMatches {
    let file_norm = normalize_path(file);
    let touch = |f: &str, l: u32| l == line && paths_equal(f, &file_norm);
    let touch_step = |s: &ChainStep| {
        let end = s.end_line.unwrap_or(s.line).max(s.line);
        line >= s.line && line <= end && paths_equal(&s.file, &file_norm)
    };

    let findings = report
        .findings
        .iter()
        .filter(|f| {
            touch(&f.entry.file, f.entry.line)
                || f.chain.iter().any(touch_step)
                || why_matches(&f.why, &file_norm, line)
        })
        .cloned()
        .collect();
    let candidates = report
        .candidates
        .iter()
        .filter(|c| {
            touch(&c.entry.file, c.entry.line)
                || c.chain.iter().any(touch_step)
                || why_matches(&c.why, &file_norm, line)
        })
        .cloned()
        .collect();
    let advice = report
        .advice
        .iter()
        .filter(|a| {
            touch(&a.entry.file, a.entry.line)
                || a.chain.iter().any(touch_step)
                || why_matches(&a.why, &file_norm, line)
        })
        .cloned()
        .collect();
    SiteMatches {
        findings,
        candidates,
        advice,
    }
}

fn why_matches(why: &str, file: &str, line: u32) -> bool {
    let Some(loc) = crate::extract_why_locator(why) else {
        return false;
    };
    parse_location(loc)
        .map(|(f, l)| l == line && paths_equal(&f, file))
        .unwrap_or(false)
}

fn parse_location(location: &str) -> anyhow::Result<(String, u32)> {
    let location = location.trim();
    // Allow accidental `--path …` or `--python …` suffix if the user pasted the full why line.
    let location = location
        .split_once(" --path ")
        .map(|(l, _)| l)
        .unwrap_or(location);
    let location = location
        .split_once(" --python ")
        .map(|(l, _)| l)
        .unwrap_or(location);
    let location = location
        .split_once(" --include-non-production")
        .map(|(l, _)| l)
        .unwrap_or(location)
        .trim();
    let location = location
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            location
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(location)
        .trim();
    let Some((file, line_s)) = location.rsplit_once(':') else {
        bail!("missing :line");
    };
    let line: u32 = line_s.parse().context("line must be an integer")?;
    if file.is_empty() || line == 0 {
        bail!("file and line must be non-empty / positive");
    }
    Ok((normalize_path(file), line))
}
