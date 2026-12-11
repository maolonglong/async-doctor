//! Sink-site aggregation for agent-facing reports.
//!
//! One fix group can fan out across thousands of entries while collapsing to a
//! handful of concrete sink lines. Ranking those sites by entry count tells an
//! agent which lines to fix first. When several sites share the exact same
//! entry set, they are marked so agents do not think fixing one clears them all.

use std::collections::BTreeSet;

use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};

use crate::report::{ChainStep, EntrySummary, Finding, GlobalChokePoint, SinkSiteSummary};

/// Return the `(index, step)` of the primary sink hop in `f.chain`.
///
/// For `with open(...) as f: f.write(...)`, `merge_file_io_findings` appends the
/// `read`/`write` step after the `open` step while `f.why` and `f.id` remain
/// anchored at the `open` hop. Prefer the step matching `f.why` when present so
/// `sinkSites`, `f.why`, and `async-doctor why` agree on the primary sink line.
pub fn primary_sink_step(f: &Finding) -> Option<(usize, &ChainStep)> {
    let last_idx = f.chain.len().checked_sub(1)?;
    if let Some((why_file, why_line)) = why_file_line(&f.why)
        && let Some((idx, step)) = f
            .chain
            .iter()
            .enumerate()
            .rfind(|(_, s)| s.line == why_line && s.file == why_file)
    {
        return Some((idx, step));
    }
    Some((last_idx, &f.chain[last_idx]))
}

fn why_file_line(why: &str) -> Option<(&str, u32)> {
    let rest = why.strip_prefix("async-doctor why ")?.trim();
    let valid_flag_tail =
        |tail: &str| tail.is_empty() || tail.starts_with("--path") || tail.starts_with("--python");
    let loc = if let Some(after_quote) = rest.strip_prefix('"') {
        let (quoted, tail) = after_quote.split_once('"')?;
        if !valid_flag_tail(tail.trim()) {
            return None;
        }
        quoted
    } else if let Some(after_quote) = rest.strip_prefix('\'') {
        let (quoted, tail) = after_quote.split_once('\'')?;
        if !valid_flag_tail(tail.trim()) {
            return None;
        }
        quoted
    } else {
        let without_path = rest
            .split_once(" --path ")
            .or_else(|| rest.split_once(" --path"))
            .map(|(l, _)| l.trim())
            .unwrap_or(rest);
        without_path
            .split_once(" --python ")
            .or_else(|| without_path.split_once(" --python"))
            .map(|(l, _)| l.trim())
            .unwrap_or(without_path)
    };
    let (file, line_str) = loc.rsplit_once(':')?;
    if file.is_empty() {
        return None;
    }
    let line = line_str.parse::<u32>().ok()?;
    Some((file, line))
}

/// Build an additive `sinkSites` summary from findings (largest sites first).
pub fn summarize(findings: &[Finding]) -> Vec<SinkSiteSummary> {
    summarize_with_project_hops(findings)
        .into_iter()
        .map(|(site, _)| site)
        .collect()
}

/// Build `sinkSites` together with each site's deepest first-party intermediate hop
/// (used during propagation to resolve sync-only callers for followed third-party sinks).
pub(crate) fn summarize_with_project_hops(
    findings: &[Finding],
) -> Vec<(SinkSiteSummary, Option<(String, u32)>)> {
    let mut sites: FxHashMap<(&str, &str, u32), SiteAcc<'_>> = FxHashMap::default();

    for (f_idx, f) in findings.iter().enumerate() {
        let Some((sink_idx, sink_step)) = primary_sink_step(f) else {
            continue;
        };
        let key = (
            f.fix.fix_group_id.as_str(),
            sink_step.file.as_str(),
            sink_step.line,
        );
        let acc = sites.entry(key).or_insert_with(|| SiteAcc {
            rule: f.rule.as_str(),
            fix_group_id: f.fix.fix_group_id.as_str(),
            file: sink_step.file.as_str(),
            line: sink_step.line,
            text: sink_step.text.as_str(),
            finding_count: 0,
            entries: BTreeSet::new(),
            intermediates: FxHashMap::default(),
            deepest_project_hop: None,
        });
        acc.finding_count += 1;
        acc.entries
            .insert((f.entry.file.as_str(), f.entry.name.as_str()));
        if sink_idx >= 1 {
            for step in &f.chain[..sink_idx] {
                let ikey = (step.file.as_str(), step.line, step.text.as_str());
                let entry = acc.intermediates.entry(ikey).or_insert((0, usize::MAX));
                if entry.1 != f_idx {
                    entry.0 += 1;
                    entry.1 = f_idx;
                }
            }
            if let Some(proj_step) = f.chain[..sink_idx].iter().rfind(|s| !s.third_party) {
                let candidate = (proj_step.file.as_str(), proj_step.line);
                acc.deepest_project_hop = Some(match acc.deepest_project_hop {
                    None => candidate,
                    Some(prev) => prev.min(candidate),
                });
            }
        }
    }

    // Within each fix group, count how many sites share each entry set.
    let mut set_counts: FxHashMap<(&str, String), u32> = FxHashMap::default();
    let mut site_set_ids: FxHashMap<(&str, &str, u32), String> = FxHashMap::default();
    for (&(gid, file, line), acc) in &sites {
        let set_id = entry_set_id(&acc.entries);
        *set_counts.entry((gid, set_id.clone())).or_default() += 1;
        site_set_ids.insert((gid, file, line), set_id);
    }

    let mut out: Vec<(SinkSiteSummary, Option<(String, u32)>)> = sites
        .into_iter()
        .map(|(key, acc)| {
            let set_id = site_set_ids.remove(&key).unwrap_or_default();
            let shared = set_counts
                .get(&(acc.fix_group_id, set_id.clone()))
                .copied()
                .unwrap_or(1);
            let choke = dominant_choke(&acc);
            let deepest = acc.deepest_project_hop.map(|(f, l)| (f.to_string(), l));
            (
                SinkSiteSummary {
                    rule: acc.rule.to_string(),
                    fix_group_id: acc.fix_group_id.to_string(),
                    file: acc.file.to_string(),
                    line: acc.line,
                    text: acc.text.to_string(),
                    finding_count: acc.finding_count,
                    entry_count: acc.entries.len() as u32,
                    entry_set_id: set_id,
                    shared_entry_site_count: shared,
                    choke_point_file: choke.as_ref().map(|c| c.0.to_string()).unwrap_or_default(),
                    choke_point_line: choke.as_ref().map(|c| c.1).unwrap_or(0),
                    choke_point_text: choke.as_ref().map(|c| c.2.to_string()).unwrap_or_default(),
                    choke_point_finding_count: choke.as_ref().map(|c| c.3).unwrap_or(0),
                    sync_caller_count: 0,
                    sample_sync_caller: None,
                },
                deepest,
            )
        })
        .collect();

    out.sort_by(|(a, _), (b, _)| {
        b.entry_count
            .cmp(&a.entry_count)
            .then(b.finding_count.cmp(&a.finding_count))
            .then(a.entry_set_id.cmp(&b.entry_set_id))
            .then(a.file.cmp(&b.file))
            .then(a.line.cmp(&b.line))
    });
    out
}

fn entry_set_id(entries: &BTreeSet<(&str, &str)>) -> String {
    let mut h = Sha256::new();
    for (f, n) in entries {
        h.update(f.as_bytes());
        h.update([0]);
        h.update(n.as_bytes());
        h.update([0]);
    }
    hex::encode(&h.finalize()[..8])
}

struct SiteAcc<'a> {
    rule: &'a str,
    fix_group_id: &'a str,
    file: &'a str,
    line: u32,
    text: &'a str,
    finding_count: u32,
    entries: BTreeSet<(&'a str, &'a str)>,
    intermediates: FxHashMap<(&'a str, u32, &'a str), (u32, usize)>,
    deepest_project_hop: Option<(&'a str, u32)>,
}

/// An intermediate hop dominates when it covers ≥50% of findings at the site
/// and at least 2 findings (avoid noise on tiny sites).
fn dominant_choke<'a>(acc: &SiteAcc<'a>) -> Option<(&'a str, u32, &'a str, u32)> {
    if acc.finding_count < 2 {
        return None;
    }
    let mut best: Option<(&'a str, u32, &'a str, u32)> = None;
    for (&(file, line, text), &(n, _)) in &acc.intermediates {
        let better = match best {
            None => true,
            Some((bf, bl, bt, bn)) => n > bn || (n == bn && (file, line, text) < (bf, bl, bt)),
        };
        if better {
            best = Some((file, line, text, n));
        }
    }
    let (file, line, text, n) = best?;
    if n >= 2 && n * 2 >= acc.finding_count {
        Some((file, line, text, n))
    } else {
        None
    }
}

/// Group-level choke point across all findings in a fix group.
pub fn group_choke_point(findings: &[&Finding]) -> Option<(String, u32, String, u32)> {
    if findings.len() < 2 {
        return None;
    }
    let mut counts: FxHashMap<(String, u32, String), u32> = FxHashMap::default();
    for f in findings {
        let Some((sink_idx, _)) = primary_sink_step(f) else {
            continue;
        };
        if sink_idx < 1 {
            continue;
        }
        for step in &f.chain[..sink_idx] {
            *counts
                .entry((step.file.clone(), step.line, step.text.clone()))
                .or_default() += 1;
        }
    }
    let total = findings.len() as u32;
    let mut best: Option<(String, u32, String, u32)> = None;
    for ((file, line, text), n) in counts {
        let better = match &best {
            None => true,
            Some((bf, bl, bt, bn)) => n > *bn || (n == *bn && (&file, &line, &text) < (bf, bl, bt)),
        };
        if better {
            best = Some((file, line, text, n));
        }
    }
    let (file, line, text, n) = best?;
    if n >= 2 && n * 2 >= total {
        Some((file, line, text, n))
    } else {
        None
    }
}

/// Group findings by the async entry that reaches them (largest entries first).
pub fn summarize_entries(findings: &[Finding]) -> Vec<EntrySummary> {
    struct EntryAcc<'a> {
        file: &'a str,
        line: u32,
        name: &'a str,
        label: crate::report::EntryLabel,
        finding_count: u32,
        sites: BTreeSet<(&'a str, &'a str, &'a str, u32)>,
        rules: BTreeSet<&'a str>,
    }

    let mut by_entry: FxHashMap<(&str, u32, &str), EntryAcc<'_>> = FxHashMap::default();
    for f in findings {
        let key = (f.entry.file.as_str(), f.entry.line, f.entry.name.as_str());
        let acc = by_entry.entry(key).or_insert_with(|| EntryAcc {
            file: f.entry.file.as_str(),
            line: f.entry.line,
            name: f.entry.name.as_str(),
            label: f.entry.label,
            finding_count: 0,
            sites: BTreeSet::new(),
            rules: BTreeSet::new(),
        });
        acc.finding_count += 1;
        acc.rules.insert(f.rule.as_str());
        if let Some((_, sink)) = primary_sink_step(f) {
            acc.sites.insert((
                f.rule.as_str(),
                f.fix.fix_group_id.as_str(),
                sink.file.as_str(),
                sink.line,
            ));
        }
    }

    let mut out: Vec<EntrySummary> = by_entry
        .into_values()
        .map(|acc| EntrySummary {
            file: acc.file.to_string(),
            line: acc.line,
            name: acc.name.to_string(),
            label: acc.label,
            finding_count: acc.finding_count,
            sink_site_count: acc.sites.len() as u32,
            rules: acc.rules.into_iter().map(str::to_string).collect(),
        })
        .collect();
    out.sort_by(|a, b| {
        b.finding_count
            .cmp(&a.finding_count)
            .then_with(|| b.sink_site_count.cmp(&a.sink_site_count))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// Strongest shared intermediate project hop across all findings (may span multiple groups).
pub fn global_choke_point(findings: &[Finding]) -> Option<GlobalChokePoint> {
    if findings.len() < 2 {
        return None;
    }
    struct HopAcc<'a> {
        findings: u32,
        entries: BTreeSet<(&'a str, &'a str)>,
        sites: BTreeSet<(&'a str, &'a str, &'a str, u32)>,
        groups: BTreeSet<&'a str>,
        last_f_idx: usize,
    }
    let mut hops: FxHashMap<(&str, u32, &str), HopAcc<'_>> = FxHashMap::default();
    for (f_idx, f) in findings.iter().enumerate() {
        let Some((sink_idx, sink_step)) = primary_sink_step(f) else {
            continue;
        };
        if sink_idx < 1 {
            continue;
        }
        for step in &f.chain[..sink_idx] {
            if step.third_party {
                continue;
            }
            let key = (step.file.as_str(), step.line, step.text.as_str());
            let acc = hops.entry(key).or_insert_with(|| HopAcc {
                findings: 0,
                entries: BTreeSet::new(),
                sites: BTreeSet::new(),
                groups: BTreeSet::new(),
                last_f_idx: usize::MAX,
            });
            if acc.last_f_idx != f_idx {
                acc.findings += 1;
                acc.last_f_idx = f_idx;
            }
            acc.entries
                .insert((f.entry.file.as_str(), f.entry.name.as_str()));
            acc.sites.insert((
                f.rule.as_str(),
                f.fix.fix_group_id.as_str(),
                sink_step.file.as_str(),
                sink_step.line,
            ));
            acc.groups.insert(f.fix.fix_group_id.as_str());
        }
    }

    let mut best: Option<((&str, u32, &str), HopAcc<'_>)> = None;
    for (key, acc) in hops {
        if acc.findings < 2 {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bkey, bacc)) => {
                acc.findings > bacc.findings
                    || (acc.findings == bacc.findings && acc.sites.len() > bacc.sites.len())
                    || (acc.findings == bacc.findings
                        && acc.sites.len() == bacc.sites.len()
                        && key < *bkey)
            }
        };
        if better {
            best = Some((key, acc));
        }
    }
    let ((file, line, text), acc) = best?;
    Some(GlobalChokePoint {
        file: file.to_string(),
        line,
        text: text.to_string(),
        finding_count: acc.findings,
        entry_count: acc.entries.len() as u32,
        site_count: acc.sites.len() as u32,
        group_count: acc.groups.len() as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{ChainStep, Entry, EntryLabel, Fix};

    fn finding(id: &str, entry: &str, hops: &[(&str, u32, &str)]) -> Finding {
        Finding {
            id: id.into(),
            rule: "blocking-file".into(),
            entry: Entry {
                file: format!("{entry}.py"),
                line: 1,
                name: entry.into(),
                label: EntryLabel::Other,
            },
            chain: hops
                .iter()
                .map(|(f, l, t)| ChainStep {
                    file: (*f).into(),
                    line: *l,
                    end_line: None,
                    text: (*t).into(),
                    third_party: false,
                    package: None,
                    resolution: String::new(),
                })
                .collect(),
            conditions: vec![],
            fix: Fix {
                hint: "fix".into(),
                fix_group_id: "blocking-file:open".into(),
            },
            why: String::new(),
            docs_anchor: String::new(),
            docs_url: String::new(),
        }
    }

    #[test]
    fn ranks_sink_sites_by_entry_count() {
        let findings = vec![
            finding(
                "1",
                "a",
                &[("mid.py", 1, "helper()"), ("sink.py", 10, "open()")],
            ),
            finding(
                "2",
                "b",
                &[("mid.py", 1, "helper()"), ("sink.py", 10, "open()")],
            ),
            finding(
                "3",
                "c",
                &[("other.py", 2, "x()"), ("sink.py", 20, "read()")],
            ),
        ];
        let sites = summarize(&findings);
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].line, 10);
        assert_eq!(sites[0].entry_count, 2);
        assert_eq!(sites[0].finding_count, 2);
        assert_eq!(sites[0].choke_point_file, "mid.py");
        assert_eq!(sites[0].choke_point_finding_count, 2);
        assert_eq!(sites[0].shared_entry_site_count, 1);
        assert_eq!(sites[1].line, 20);
        assert_eq!(sites[1].entry_count, 1);
    }

    #[test]
    fn marks_sites_that_share_the_same_entry_set() {
        // Same entries a,b reach two different sink lines — fixing one is not enough.
        let findings = vec![
            finding("1", "a", &[("sink.py", 10, "open()")]),
            finding("2", "b", &[("sink.py", 10, "open()")]),
            finding("3", "a", &[("sink.py", 20, "read()")]),
            finding("4", "b", &[("sink.py", 20, "read()")]),
            finding("5", "c", &[("other.py", 1, "unlink()")]),
        ];
        let sites = summarize(&findings);
        let shared: Vec<_> = sites
            .iter()
            .filter(|s| s.shared_entry_site_count > 1)
            .collect();
        assert_eq!(shared.len(), 2);
        assert!(shared.iter().all(|s| s.shared_entry_site_count == 2));
        assert_eq!(shared[0].entry_set_id, shared[1].entry_set_id);
        let uniq = sites.iter().find(|s| s.line == 1).unwrap();
        assert!(uniq.shared_entry_site_count <= 1);
    }

    #[test]
    fn group_choke_point_requires_at_least_two_shared_findings() {
        let f1 = finding(
            "1",
            "a",
            &[("api.py", 10, "open_db()"), ("db.py", 7, "exec()")],
        );
        let f2 = finding(
            "2",
            "a",
            &[("api.py", 12, "fetch_order()"), ("db.py", 14, "exec()")],
        );
        assert_eq!(group_choke_point(&[&f1, &f2]), None);

        let f3 = finding(
            "3",
            "b",
            &[("api.py", 10, "open_db()"), ("db.py", 7, "exec()")],
        );
        let choke = group_choke_point(&[&f1, &f3]).expect("shared choke point");
        assert_eq!(choke, ("api.py".into(), 10, "open_db()".into(), 2));
    }
}
