//! Multi-path scan planning, target filtering, and disjoint report merging.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::bail;
use async_doctor_core::{Advice, Candidate, Finding, Report};

use crate::changed;

/// How to execute a multi-path CLI invocation (`async-doctor a.py b.py`).
pub enum MultiScanPlan {
    /// All requested paths share a safe common ancestor directory: scan once
    /// for full cross-module resolution, then filter to items touching `targets`.
    SharedRoot {
        root: PathBuf,
        targets: Vec<PathBuf>,
    },
    /// Targets are disjoint (e.g. separate projects or different drives): scan
    /// each independently and merge the resulting reports.
    Separate(Vec<PathBuf>),
}

/// Choose between one shared-root scan + target filter and separate scans.
pub fn plan_multi_scan(abs_paths: &[PathBuf]) -> MultiScanPlan {
    let Some(common) = deepest_common_dir(abs_paths) else {
        return MultiScanPlan::Separate(abs_paths.to_vec());
    };
    if is_safe_shared_root(&common, abs_paths) {
        MultiScanPlan::SharedRoot {
            root: common,
            targets: abs_paths.to_vec(),
        }
    } else {
        MultiScanPlan::Separate(abs_paths.to_vec())
    }
}

fn target_dir(path: &Path) -> PathBuf {
    let canon = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if canon.is_file() {
        canon.parent().unwrap_or(canon.as_path()).to_path_buf()
    } else {
        canon
    }
}

fn deepest_common_dir(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut iter = paths.iter().map(|p| target_dir(p));
    let first = iter.next()?;
    let mut common: Vec<Component<'_>> = first.components().collect();
    let others: Vec<PathBuf> = iter.collect();
    for other in &others {
        let comps: Vec<Component<'_>> = other.components().collect();
        let len = common
            .iter()
            .zip(comps.iter())
            .take_while(|(a, b)| a == b)
            .count();
        common.truncate(len);
        if common.is_empty() {
            return None;
        }
    }
    let out: PathBuf = common.into_iter().collect();
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn is_safe_shared_root(common: &Path, abs_paths: &[PathBuf]) -> bool {
    // Never scan a filesystem root, system temp directory, or user home directory.
    if common.parent().is_none() {
        return false;
    }
    let canon_common = dunce::canonicalize(common).unwrap_or_else(|_| common.to_path_buf());
    let temp = dunce::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    if canon_common == temp {
        return false;
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let canon_home = dunce::canonicalize(&home).unwrap_or(home);
        if canon_common == canon_home {
            return false;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let canon_cwd = dunce::canonicalize(&cwd).unwrap_or(cwd);
        if canon_common.starts_with(&canon_cwd) {
            return true;
        }
    }
    if let Ok(repo_root) = changed::repo_root_for(&canon_common) {
        let canon_repo = dunce::canonicalize(&repo_root).unwrap_or(repo_root);
        if canon_common.starts_with(&canon_repo) {
            return true;
        }
    }
    // Allow a project directory or tempdir subdirectory (e.g. `/tmp/.tmpXYZ`
    // containing `a.py` and `b.py`) when it looks like one project or directly
    // contains file targets, while rejecting `/tmp` (already excluded above).
    let normal_depth = canon_common
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_depth < 2 {
        return false;
    }
    abs_paths.iter().any(|p| p.is_file())
        || canon_common.join("pyproject.toml").is_file()
        || canon_common.join(".git").exists()
}

/// Keep items in `report` whose entry or chain touches any target file/directory.
pub fn filter_report_to_targets(
    mut report: Report,
    scan_root: &Path,
    targets: &[PathBuf],
) -> Report {
    let canon_root = dunce::canonicalize(scan_root).unwrap_or_else(|_| scan_root.to_path_buf());
    let canon_targets: Vec<(PathBuf, bool)> = targets
        .iter()
        .map(|t| {
            let c = dunce::canonicalize(t).unwrap_or_else(|_| t.clone());
            let is_dir = c.is_dir();
            (c, is_dir)
        })
        .collect();

    let matches_file = |rel: &str| -> bool {
        let joined = canon_root.join(rel);
        let abs = dunce::canonicalize(&joined).unwrap_or(joined);
        canon_targets.iter().any(|(target, is_dir)| {
            if *is_dir {
                abs.starts_with(target)
            } else {
                abs == *target
            }
        })
    };

    report
        .findings
        .retain(|f| finding_in_targets(f, &matches_file));
    report
        .candidates
        .retain(|c| candidate_in_targets(c, &matches_file));
    report
        .advice
        .retain(|a| advice_in_targets(a, &matches_file));
    report.unused_suppressions.retain(|u| matches_file(&u.file));

    let retained_ids: HashSet<String> = report
        .findings
        .iter()
        .map(|f| f.id.clone())
        .chain(report.candidates.iter().map(|c| c.id.clone()))
        .chain(report.advice.iter().map(|a| a.id.clone()))
        .collect();
    report.item_spans.retain(|id, _| retained_ids.contains(id));

    report
}

fn finding_in_targets(f: &Finding, matches_file: &impl Fn(&str) -> bool) -> bool {
    matches_file(&f.entry.file) || f.chain.iter().any(|s| matches_file(&s.file))
}

fn candidate_in_targets(c: &Candidate, matches_file: &impl Fn(&str) -> bool) -> bool {
    matches_file(&c.entry.file) || c.chain.iter().any(|s| matches_file(&s.file))
}

fn advice_in_targets(a: &Advice, matches_file: &impl Fn(&str) -> bool) -> bool {
    matches_file(&a.entry.file) || a.chain.iter().any(|s| matches_file(&s.file))
}

/// Merge reports produced by scanning disjoint paths independently.
pub fn merge_reports(reports: Vec<Report>) -> anyhow::Result<Report> {
    // `why` includes a root, but baselines use only the id and summaries
    // group by root-relative paths. Neither can disambiguate two projects.
    let mut ids = HashSet::new();
    let mut file_owners = HashMap::new();
    for (index, report) in reports.iter().enumerate() {
        let items = report
            .findings
            .iter()
            .map(|f| (&f.id, &f.entry, &f.chain))
            .chain(
                report
                    .candidates
                    .iter()
                    .chain(&report.location_less_candidates)
                    .map(|c| (&c.id, &c.entry, &c.chain)),
            )
            .chain(report.advice.iter().map(|a| (&a.id, &a.entry, &a.chain)));
        for (id, entry, _) in items.clone() {
            if !ids.insert(id) {
                let source = if entry.file.is_empty() {
                    &entry.name
                } else {
                    &entry.file
                };
                bail!(
                    "duplicate diagnostic id `{id}` for `{source}` across scan roots; scan these projects separately"
                );
            }
        }
        let files = items
            .flat_map(|(_, entry, chain)| {
                std::iter::once(&entry.file).chain(chain.iter().map(|s| &s.file))
            })
            .chain(&report.environment.limited_inference_files)
            .chain(report.unused_suppressions.iter().map(|s| &s.file));
        for file in files {
            if !file.is_empty()
                && file_owners
                    .insert(file, index)
                    .is_some_and(|owner| owner != index)
            {
                bail!("ambiguous path `{file}` across scan roots; scan these projects separately");
            }
        }
    }

    let mut iter = reports.into_iter();
    let Some(mut merged) = iter.next() else {
        return Ok(Report::empty_complete());
    };

    for r in iter {
        merged.complete &= r.complete;
        merged.file_count = merged.file_count.saturating_add(r.file_count);
        merged.async_entry_count = merged.async_entry_count.saturating_add(r.async_entry_count);
        merged.hidden_unresolved_candidates = merged
            .hidden_unresolved_candidates
            .saturating_add(r.hidden_unresolved_candidates);
        merged.omitted_non_production_entries = merged
            .omitted_non_production_entries
            .saturating_add(r.omitted_non_production_entries);
        // Only one root can have the unresolved-import aggregate (duplicate ID
        // check above). Keep its interpreter and counts together in the report.
        let mut env = r.environment;
        if env.unresolved_third_party > 0 {
            std::mem::swap(&mut merged.environment, &mut env);
        }
        merged.environment.follow_budget_skipped = merged
            .environment
            .follow_budget_skipped
            .saturating_add(env.follow_budget_skipped);
        merged
            .environment
            .limited_inference_files
            .extend(env.limited_inference_files);
        merged.skipped.extend(r.skipped);
        merged.unused_suppressions.extend(r.unused_suppressions);
        merged.suppressed_findings += r.suppressed_findings;
        merged.suppressed_candidates += r.suppressed_candidates;
        merged.suppressed_advice += r.suppressed_advice;
        merged
            .location_less_candidates
            .extend(r.location_less_candidates);
        merged.unresolved_summary.extend(r.unresolved_summary);
        merged.item_spans.extend(r.item_spans);
        merged.findings.extend(r.findings);
        merged.candidates.extend(r.candidates);
        merged.advice.extend(r.advice);
        merged.sink_sites.extend(r.sink_sites);
        if merged.message.is_some() && r.message.is_none() {
            merged.message = None;
        }
    }
    Ok(merged)
}
