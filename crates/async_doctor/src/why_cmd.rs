//! `why` subcommand — single- and multi-location diagnostic & execution-context inspection.

mod context_text;

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, bail};
use async_doctor_core::{
    Advice, AnalyzeOptions, Candidate, ChainStep, EXIT_OK, Finding, Report, SCHEMA_VERSION,
    SiteContext, primary_sink_step,
};
use async_doctor_rules::rule_doc;
use serde_json::{Value, json};

use crate::args::WhyFormat;
use crate::help_cmd::{candidate_reason_json, rule_doc_json};
use crate::paths::{normalize_path, paths_equal, resolve_cli_path};
use crate::text::{write_advice, write_candidate, write_finding};

use context_text::write_site_context;

const WHY_GROUP_CAP_THRESHOLD: usize = 5;
const WHY_GROUP_SHOWN: usize = 3;

/// Options controlling `async-doctor why`.
pub struct WhyRequest<'a> {
    pub locations: &'a [String],
    pub path: &'a Path,
    pub python: Option<&'a Path>,
    pub format: WhyFormat,
    pub expand: bool,
    pub include_non_production: bool,
    pub show_unresolved: bool,
    pub context: bool,
}

pub fn run_why(req: WhyRequest<'_>) -> anyhow::Result<ExitCode> {
    if req.locations.is_empty() {
        bail!("at least one `file:line` location is required");
    }
    let batch_mode = req.locations.len() > 1;
    let mut parsed_locations: Vec<(String, u32)> = Vec::with_capacity(req.locations.len());
    for raw in req.locations {
        let parsed = parse_location(raw)
            .with_context(|| format!("invalid location `{raw}` (expected file:line)"))?;
        if !parsed_locations
            .iter()
            .any(|(f, l)| *l == parsed.1 && paths_equal(f, &parsed.0))
        {
            parsed_locations.push(parsed);
        }
    }

    let options = AnalyzeOptions {
        include_non_production: req.include_non_production,
        show_unresolved: req.show_unresolved,
    };
    let abs_path = resolve_cli_path(req.path);
    let resolved_python = req.python.map(resolve_cli_path);
    let scan_opts = async_doctor_ty::ScanOptions {
        analyze: options,
        python: resolved_python,
        cache_dir: None,
    };
    let show_progress =
        req.format == WhyFormat::Text && crate::progress::enabled(crate::args::ColorWhen::Auto);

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

    let (mut report, precomputed_unresolved, mut contexts) = if req.context {
        let res = crate::progress::scan_and_inspect_sites(
            &abs_path,
            &scan_opts,
            &parsed_locations,
            req.expand,
            show_progress,
        )
        .with_context(|| format!("failed to scan `{}`", abs_path.display()))?;
        (res.report, res.unresolved_report, Some(res.contexts))
    } else {
        let report = crate::progress::scan(&abs_path, &scan_opts, show_progress)
            .with_context(|| format!("failed to scan `{}`", abs_path.display()))?;
        (report, None, None)
    };

    // Same rewrite and inline-suppression pass the default scan applies.
    crate::rewrite_why_commands(
        &mut report,
        req.path,
        req.python,
        req.include_non_production,
    );
    let suppress_outcome = crate::suppress::apply_scoped(report, &scan_root, single_file)?;
    if let Some(ctxs) = contexts.as_mut() {
        for ((file, line), ctx) in parsed_locations.iter().zip(ctxs.iter_mut()) {
            let fn_line = ctx.function.as_ref().map(|f| f.line);
            ctx.suppressions = suppress_outcome.suppressions_covering(file, *line, fn_line);
        }
    }
    let mut report = suppress_outcome.report;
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

    // Prepare fallback unresolved report once (reused across all queried locations).
    let fallback_report = if !req.show_unresolved && report.hidden_unresolved_candidates > 0 {
        let raw_fallback = if let Some(rep) = precomputed_unresolved {
            Some(rep)
        } else {
            let fallback_opts = async_doctor_ty::ScanOptions {
                analyze: AnalyzeOptions {
                    include_non_production: req.include_non_production,
                    show_unresolved: true,
                },
                python: req.python.map(resolve_cli_path),
                cache_dir: None,
            };
            crate::progress::scan(&abs_path, &fallback_opts, show_progress).ok()
        };
        raw_fallback.and_then(|mut fb| {
            crate::rewrite_why_commands(&mut fb, req.path, req.python, req.include_non_production);
            crate::suppress::apply_scoped(fb, &scan_root, single_file)
                .ok()
                .map(|s| s.report)
        })
    } else {
        None
    };

    let mut site_views = Vec::with_capacity(parsed_locations.len());
    let mut ctx_iter = contexts.map(Vec::into_iter);
    for (file, line) in parsed_locations {
        let mut matches = findings_at(&report, &file, line);
        let mut surfaced_from_hidden_unresolved = false;
        if let Some(fb) = fallback_report.as_ref() {
            let fb_matches = findings_at(fb, &file, line);
            let existing_ids: HashSet<String> =
                matches.candidates.iter().map(|c| c.id.clone()).collect();
            for c in fb_matches.candidates {
                if !existing_ids.contains(&c.id) {
                    matches.candidates.push(c);
                    surfaced_from_hidden_unresolved = true;
                }
            }
        }
        let context = ctx_iter.as_mut().and_then(Iterator::next);
        site_views.push(SiteView {
            file,
            line,
            matches,
            surfaced_from_hidden_unresolved,
            context,
        });
    }

    if matches!(req.format, WhyFormat::Json) {
        let doc = if batch_mode {
            let locations_json: Vec<Value> = site_views.iter().map(site_entry_json).collect();
            json!({
                "schemaVersion": SCHEMA_VERSION,
                "complete": report.complete,
                "skipped": report.skipped,
                "environment": report.environment,
                "scope": report.scope,
                "locations": locations_json,
            })
        } else {
            let view = &site_views[0];
            let mut entry = site_entry_json(view);
            let map = entry.as_object_mut().expect("site JSON object");
            let mut doc = serde_json::Map::new();
            doc.insert("schemaVersion".to_string(), json!(SCHEMA_VERSION));
            doc.insert("complete".to_string(), json!(report.complete));
            doc.insert("skipped".to_string(), json!(report.skipped));
            doc.insert("environment".to_string(), json!(report.environment));
            doc.insert("scope".to_string(), json!(report.scope));
            for (k, v) in std::mem::take(map) {
                doc.insert(k, v);
            }
            Value::Object(doc)
        };
        crate::write_json_stdout(&doc)?;
        return Ok(ExitCode::from(EXIT_OK as u8));
    }

    let mut out = std::io::stdout().lock();
    for (idx, mut view) in site_views.into_iter().enumerate() {
        if idx > 0 {
            writeln!(out, "\n---\n")?;
        }
        write_site_text(
            &mut out,
            &mut view,
            &report,
            &scan_root,
            req.expand,
            req.include_non_production,
        )?;
    }

    Ok(ExitCode::from(EXIT_OK as u8))
}

struct SiteView {
    file: String,
    line: u32,
    matches: SiteMatches,
    surfaced_from_hidden_unresolved: bool,
    context: Option<SiteContext>,
}

fn collect_rule_metadata(
    matches: &SiteMatches,
) -> (
    BTreeMap<String, bool>,
    Vec<&'static async_doctor_rules::CandidateReasonDoc>,
) {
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
    (rule_corrections, distinct_reasons)
}

fn site_entry_json(view: &SiteView) -> Value {
    let (rule_corrections, distinct_reasons) = collect_rule_metadata(&view.matches);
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
        "location": {
            "file": view.file,
            "line": view.line,
        },
        "findings": view.matches.findings,
        "candidates": view.matches.candidates,
        "advice": view.matches.advice,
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
    if view.surfaced_from_hidden_unresolved {
        doc["surfacedFromHiddenUnresolved"] = json!(true);
    }
    if let Some(ctx) = &view.context {
        doc["context"] = json!(ctx);
    }
    doc
}

fn write_site_text(
    out: &mut impl Write,
    view: &mut SiteView,
    report: &Report,
    scan_root: &Path,
    expand: bool,
    include_non_production: bool,
) -> anyhow::Result<()> {
    let file = &view.file;
    let line = view.line;
    let (rule_corrections, distinct_reasons) = collect_rule_metadata(&view.matches);

    if view.matches.findings.is_empty()
        && view.matches.candidates.is_empty()
        && view.matches.advice.is_empty()
    {
        writeln!(
            out,
            "No findings, candidates, or advice touch {file}:{line} under {}.",
            scan_root.display()
        )?;
        let candidate_path = if Path::new(file).is_absolute() {
            Path::new(file).to_path_buf()
        } else {
            scan_root.join(file)
        };
        if !candidate_path.exists() {
            writeln!(
                out,
                "Hint: paths are reported relative to the scan root; try the path from JSON output."
            )?;
        }
        if !include_non_production
            && report.omitted_non_production_entries > 0
            && async_doctor_core::is_non_production_entry_path(file)
        {
            writeln!(
                out,
                "Note: {} non-production entry/entries (tests/docs/examples) were omitted; rerun with --include-non-production if this path is under tests.",
                report.omitted_non_production_entries
            )?;
        }
        if let Some(ctx) = &view.context {
            writeln!(out)?;
            write_site_context(out, file, line, ctx)?;
        }
        return Ok(());
    }

    // Suppress redundant self-referential `why: async-doctor why ...` lines inside `why` text output.
    for f in &mut view.matches.findings {
        f.why.clear();
    }
    for c in &mut view.matches.candidates {
        c.why.clear();
    }
    for a in &mut view.matches.advice {
        a.why.clear();
    }

    if view.surfaced_from_hidden_unresolved {
        writeln!(
            out,
            "Unresolved dynamic call at {file}:{line} ({} candidate(s), hidden from default scan — not proven safe; pass --show-unresolved on scan to list all):\n",
            view.matches.candidates.len()
        )?;
    } else {
        writeln!(
            out,
            "Evidence for {file}:{line} ({} finding(s), {} candidate(s), {} advice):\n",
            view.matches.findings.len(),
            view.matches.candidates.len(),
            view.matches.advice.len()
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

    for group in group_by_sink_and_rule(&view.matches.findings, finding_sink_key) {
        record_rule(&group[0].rule);
        let (_, sink_file, sink_line) = finding_sink_key(group[0]);
        let shown = if !expand && group.len() > WHY_GROUP_CAP_THRESHOLD {
            WHY_GROUP_SHOWN
        } else {
            group.len()
        };
        for f in group.iter().take(shown) {
            write_finding(out, f)?;
            write_hop_resolution(out, &f.chain)?;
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

    for group in group_by_sink_and_rule(&view.matches.candidates, candidate_sink_key) {
        record_rule(&group[0].rule);
        let shown = if !expand && group.len() > WHY_GROUP_CAP_THRESHOLD {
            WHY_GROUP_SHOWN
        } else {
            group.len()
        };
        for c in group.iter().take(shown) {
            write_candidate(out, c)?;
            write_hop_resolution(out, &c.chain)?;
        }
        if group.len() > shown {
            writeln!(
                out,
                "... and {} more entries (pass --expand to list all)\n",
                group.len() - shown
            )?;
        }
    }

    for group in group_by_sink_and_rule(&view.matches.advice, advice_sink_key) {
        record_rule(&group[0].rule);
        let shown = if !expand && group.len() > WHY_GROUP_CAP_THRESHOLD {
            WHY_GROUP_SHOWN
        } else {
            group.len()
        };
        for a in group.iter().take(shown) {
            write_advice(out, a)?;
            write_hop_resolution(out, &a.chain)?;
        }
        if group.len() > shown {
            writeln!(
                out,
                "... and {} more entries (pass --expand to list all)\n",
                group.len() - shown
            )?;
        }
    }

    if let Some(ctx) = &view.context {
        write_site_context(out, file, line, ctx)?;
        writeln!(out)?;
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

    Ok(())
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
