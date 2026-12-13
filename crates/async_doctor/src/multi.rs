//! Multi-path scan planning, target filtering, and disjoint report merging.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::bail;
use async_doctor_core::{
    Advice, Candidate, Finding, Report, ScanScope, ScopeMode, ScopeStatus, UnresolvedPattern,
};

use crate::changed;

/// How to execute a multi-path CLI invocation (`async-doctor a.py b.py`).
pub enum MultiScanPlan {
    /// All requested paths share a safe common ancestor directory: scan once
    /// for full cross-module resolution, then filter to items touching `targets`.
    SharedRoot {
        root: PathBuf,
        /// Non-canonical common root when all targets share a symlinked ancestor.
        display_root: PathBuf,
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
        let display_root = deepest_common_dir_nofollow(abs_paths)
            .filter(|p| dunce::canonicalize(p).map(|c| c == common).unwrap_or(false))
            .unwrap_or_else(|| common.clone());
        MultiScanPlan::SharedRoot {
            root: common,
            display_root,
            targets: abs_paths.to_vec(),
        }
    } else {
        MultiScanPlan::Separate(abs_paths.to_vec())
    }
}

fn target_dir_nofollow(path: &Path) -> PathBuf {
    if path.is_file() {
        path.parent().unwrap_or(path).to_path_buf()
    } else {
        path.to_path_buf()
    }
}

fn deepest_common_dir_nofollow(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut iter = paths.iter().map(|p| target_dir_nofollow(p));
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
    (!out.as_os_str().is_empty()).then_some(out)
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
    report
        .environment
        .limited_inference_files
        .retain(|f| matches_file(f));
    report.skipped.retain(|s| {
        let rel = s.split_once(": ").map(|(f, _)| f).unwrap_or(s.as_str());
        matches_file(rel)
    });
    if report.skipped.is_empty() {
        report.complete = true;
    }
    if !report.unresolved_summary.is_empty() {
        report.unresolved_summary = recompute_unresolved_summary(&report.candidates);
    }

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

/// True when `rel` (relative to `scan_root`) falls within any target file/directory.
pub fn file_in_targets(scan_root: &Path, targets: &[PathBuf], rel: &str) -> bool {
    let canon_root = dunce::canonicalize(scan_root).unwrap_or_else(|_| scan_root.to_path_buf());
    let joined = canon_root.join(rel);
    let abs = dunce::canonicalize(&joined).unwrap_or(joined);
    targets.iter().any(|t| {
        let c = dunce::canonicalize(t).unwrap_or_else(|_| t.clone());
        if c.is_dir() {
            abs.starts_with(&c)
        } else {
            abs == c
        }
    })
}

/// Recompute `unresolved_summary` strictly from retained unresolved `candidates`.
pub fn recompute_unresolved_summary(candidates: &[Candidate]) -> Vec<UnresolvedPattern> {
    type EntrySet<'a> = BTreeSet<(&'a str, &'a str)>;
    let mut agg: BTreeMap<String, (u32, EntrySet<'_>)> = BTreeMap::new();
    for c in candidates {
        let pattern = match c.rule.as_str() {
            "unresolved-call" => format!("unresolved-call:{}", c.reason),
            "unresolved-import" => format!("unresolved-import:{}", c.entry.name),
            _ => continue,
        };
        let slot = agg.entry(pattern).or_default();
        slot.0 += 1;
        slot.1
            .insert((c.entry.file.as_str(), c.entry.name.as_str()));
    }
    let mut summary: Vec<UnresolvedPattern> = agg
        .into_iter()
        .map(|(pattern, (sites, entries))| UnresolvedPattern {
            pattern,
            entries_affected: entries.len() as u32,
            sites,
        })
        .collect();
    summary.sort_by(|a, b| {
        b.entries_affected
            .cmp(&a.entries_affected)
            .then_with(|| b.sites.cmp(&a.sites))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    summary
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
        merged.scope = merge_scopes(&merged.scope, &r.scope);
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
        if merged.environment.note.is_empty() && !env.note.is_empty() {
            merged.environment.note = env.note;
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
        merge_unresolved_summaries(&mut merged.unresolved_summary, r.unresolved_summary);
        merged.item_spans.extend(r.item_spans);
        merged.findings.extend(r.findings);
        merged.candidates.extend(r.candidates);
        merged.advice.extend(r.advice);
        merged.sink_sites.extend(r.sink_sites);
        if merged.message.is_some() && r.message.is_none() {
            merged.message = None;
        }
    }
    if merged.scope.status != ScopeStatus::Skipped {
        merged.message = None;
    }
    Ok(merged)
}

fn merge_scopes(a: &ScanScope, b: &ScanScope) -> ScanScope {
    let mode = if a.mode == ScopeMode::Changed || b.mode == ScopeMode::Changed {
        ScopeMode::Changed
    } else {
        ScopeMode::Full
    };
    let status = if a.status == ScopeStatus::FullFallback || b.status == ScopeStatus::FullFallback {
        ScopeStatus::FullFallback
    } else if a.status == ScopeStatus::Analyzed || b.status == ScopeStatus::Analyzed {
        ScopeStatus::Analyzed
    } else {
        ScopeStatus::Skipped
    };
    let base = match status {
        ScopeStatus::FullFallback => None,
        ScopeStatus::Analyzed => match (a.status, b.status) {
            (ScopeStatus::Analyzed, ScopeStatus::Analyzed) => {
                if a.base == b.base {
                    a.base.clone()
                } else {
                    None
                }
            }
            (ScopeStatus::Analyzed, _) => a.base.clone(),
            (_, ScopeStatus::Analyzed) => b.base.clone(),
            _ => a.base.clone().or_else(|| b.base.clone()),
        },
        ScopeStatus::Skipped => {
            if a.base == b.base {
                a.base.clone()
            } else {
                a.base.clone().or_else(|| b.base.clone())
            }
        }
    };
    ScanScope { mode, status, base }
}

fn merge_unresolved_summaries(dst: &mut Vec<UnresolvedPattern>, incoming: Vec<UnresolvedPattern>) {
    if incoming.is_empty() {
        return;
    }
    let mut by_pat: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for p in dst.drain(..).chain(incoming) {
        let slot = by_pat.entry(p.pattern).or_default();
        slot.0 = slot.0.saturating_add(p.entries_affected);
        slot.1 = slot.1.saturating_add(p.sites);
    }
    *dst = by_pat
        .into_iter()
        .map(|(pattern, (entries_affected, sites))| UnresolvedPattern {
            pattern,
            entries_affected,
            sites,
        })
        .collect();
    dst.sort_by(|a, b| {
        b.entries_affected
            .cmp(&a.entries_affected)
            .then_with(|| b.sites.cmp(&a.sites))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
}
