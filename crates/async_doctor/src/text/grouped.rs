//! Sink-site-first human grouping for the default text report.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use async_doctor_core::{
    Candidate, EntrySummary, Finding, GlobalChokePoint, Report, SinkSiteSummary,
    global_choke_point, group_choke_point, summarize_entries, summarize_sink_sites,
};

use super::style::Palette;
use super::{all_sink_labels, write_chain, write_finding_indented};

const TOP_CLUSTERS_SHOWN: usize = 8;
const TOP_GROUPS_SHOWN: usize = 10;
const TOP_ENTRIES_SHOWN: usize = 5;
const TOP_CANDIDATES_SHOWN: usize = 5;

pub(super) struct GroupedOutcome {
    pub collapsed: bool,
    pub top_why: Option<String>,
    pub rules: Vec<String>,
}

pub(super) fn write_grouped(
    out: &mut impl Write,
    report: &Report,
    pal: &Palette,
) -> anyhow::Result<GroupedOutcome> {
    let findings = &report.findings;
    let computed_sites;
    let sites: &[SinkSiteSummary] = if !report.sink_sites.is_empty() {
        &report.sink_sites
    } else {
        computed_sites = summarize_sink_sites(findings);
        &computed_sites
    };

    let mut groups: BTreeMap<&str, Vec<&Finding>> = BTreeMap::new();
    let mut all_group_ids: BTreeSet<&str> = sites.iter().map(|s| s.fix_group_id.as_str()).collect();
    let mut entries: BTreeSet<(&str, &str)> = BTreeSet::new();
    for f in findings {
        groups
            .entry(f.fix.fix_group_id.as_str())
            .or_default()
            .push(f);
        all_group_ids.insert(f.fix.fix_group_id.as_str());
        entries.insert((f.entry.file.as_str(), f.entry.name.as_str()));
    }

    let unique_sites = sites.len();
    let total_findings = findings.len() + report.omitted_findings as usize;
    let max_site_entries = sites
        .iter()
        .map(|s| s.entry_count as usize)
        .max()
        .unwrap_or(0);
    let total_entries = entries.len().max(max_site_entries);
    let total_groups = all_group_ids.len();

    let b = pal.bold;
    let dim = pal.dim;
    let ck = pal.choke;
    let err = pal.crit;

    let entry_s = if total_entries == 1 { "y" } else { "ies" };
    let site_s = if unique_sites == 1 { "" } else { "s" };
    let finding_s = if total_findings == 1 { "" } else { "s" };
    let group_s = if total_groups == 1 { "" } else { "s" };

    if !pal.rich {
        writeln!(
            out,
            "Found {unique_sites} sink site{site_s} · {total_findings} finding{finding_s} · {total_entries} entr{entry_s} · {total_groups} diagnostic group{group_s}"
        )?;
    }

    let top_global_choke = global_choke_point(findings);
    let top_site = sites.first().filter(|s| s.finding_count > 1);
    let prefer_global_choke = top_global_choke.as_ref().is_some_and(|gc| {
        gc.group_count > 1 || top_site.is_none_or(|s| gc.finding_count > s.finding_count)
    });
    if prefer_global_choke && let Some(gc) = &top_global_choke {
        write_global_choke_callout(out, gc, total_findings, pal)?;
    } else if let Some(top) = top_site {
        write_top_site_callout(out, top, pal)?;
    }
    if !pal.rich && total_groups > 1 && total_entries < total_findings {
        let computed_entries;
        let entry_summaries: &[EntrySummary] = if !report.entry_summaries.is_empty() {
            &report.entry_summaries
        } else {
            computed_entries = summarize_entries(findings);
            &computed_entries
        };
        if !entry_summaries.is_empty() {
            write_entry_summary(out, entry_summaries, pal)?;
        }
    }
    writeln!(out)?;

    let mut sites_by_group: BTreeMap<&str, Vec<&SinkSiteSummary>> = BTreeMap::new();
    for s in sites {
        sites_by_group
            .entry(s.fix_group_id.as_str())
            .or_default()
            .push(s);
    }

    let mut ordered: Vec<_> = groups.into_iter().collect();
    ordered.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));

    let omitted_groups = ordered.len().saturating_sub(TOP_GROUPS_SHOWN);
    let omitted_group_findings: usize = if omitted_groups > 0 {
        ordered[TOP_GROUPS_SHOWN..]
            .iter()
            .map(|(_, g)| g.len())
            .sum()
    } else {
        0
    };

    let r = pal.rule_finding;
    let fx = pal.fix;
    let mut collapsed = omitted_groups > 0;
    let mut top_why: Option<String> = None;
    let mut rules: Vec<String> = Vec::new();
    let mut seen_rules: BTreeSet<&str> = BTreeSet::new();

    let shown_groups: Vec<_> = ordered.into_iter().take(TOP_GROUPS_SHOWN).collect();
    let last_idx = shown_groups.len().saturating_sub(1);
    for (idx, (gid, group)) in shown_groups.into_iter().enumerate() {
        let rep = group[0];
        if seen_rules.insert(rep.rule.as_str()) {
            rules.push(rep.rule.clone());
        }
        let group_sites = sites_by_group.remove(gid).unwrap_or_default();
        let mut group_entries: BTreeSet<&str> = BTreeSet::new();
        let mut group_sink_labels: BTreeSet<&str> = BTreeSet::new();
        for f in &group {
            group_entries.insert(f.entry.name.as_str());
            for s in all_sink_labels(f) {
                group_sink_labels.insert(s);
            }
        }
        let sink_summary = group_sink_labels
            .iter()
            .copied()
            .take(3)
            .collect::<Vec<_>>();
        let sink_extra = group_sink_labels.len().saturating_sub(sink_summary.len());
        let sink_text = if sink_extra > 0 {
            format!("{} (+{sink_extra} more)", sink_summary.join(", "))
        } else {
            sink_summary.join(", ")
        };

        let badge = pal.link(&rep.docs_url, &format!("[{}]", rep.rule));
        let prefix = if pal.rich {
            format!("{err}✖{err:#} ")
        } else {
            String::new()
        };
        let label_part = if sink_text.is_empty() || sink_text == rep.rule {
            String::new()
        } else {
            format!(" {b}{sink_text}{b:#}")
        };

        let single_site_single_finding = group.len() == 1 && group_sites.len() <= 1;
        let single_sync_note = if single_site_single_finding {
            group_sites
                .first()
                .map(|s| format_sync_callers_note(s))
                .unwrap_or_default()
        } else {
            String::new()
        };

        let f_s = if group.len() == 1 { "" } else { "s" };
        let e_s = if group_entries.len() == 1 { "y" } else { "ies" };
        if pal.rich && (single_site_single_finding || report.omitted_findings > 0) {
            writeln!(
                out,
                "{prefix}{r}{badge}{r:#}{label_part}{dim}{single_sync_note}{dim:#}"
            )?;
        } else if group_sites.len() > 1 {
            writeln!(
                out,
                "{prefix}{r}{badge}{r:#}{label_part} {dim}— {} finding{f_s}, {} entr{e_s}, {} sink sites{dim:#}",
                group.len(),
                group_entries.len(),
                group_sites.len(),
            )?;
        } else {
            writeln!(
                out,
                "{prefix}{r}{badge}{r:#}{label_part} {dim}— {} finding{f_s}, {} entr{e_s}{single_sync_note}{dim:#}",
                group.len(),
                group_entries.len(),
            )?;
        }

        if !rep.fix.hint.is_empty() {
            writeln!(out, "  {fx}fix:{fx:#} {}", rep.fix.hint)?;
        }

        if let Some((file, line, text, n)) = group_choke_point(&group) {
            let short = truncate_call(&text, 72);
            writeln!(
                out,
                "  {ck}choke point:{ck:#} {file}:{line}  {short}  {dim}(in {n}/{} findings){dim:#}",
                group.len()
            )?;
        }

        // Representative chain: prefer a finding that hits the top sink site.
        let example = group_sites
            .first()
            .and_then(|top| {
                group.iter().find(|f| {
                    async_doctor_core::primary_sink_step(f)
                        .is_some_and(|(_, s)| s.file == top.file && s.line == top.line)
                })
            })
            .copied()
            .unwrap_or(rep);

        if top_why.is_none() && !example.why.is_empty() {
            top_why = Some(example.why.clone());
        }

        if !pal.rich && group_sites.len() > 1 {
            write_top_sink_clusters(out, &group_sites, pal)?;
            writeln!(out, "  {dim}example:{dim:#}")?;
            write_finding_indented(out, example, "    ", pal)?;
        } else {
            if group.len() > 1
                && let [site] = group_sites.as_slice()
                && site.sync_caller_count > 0
            {
                let note = format_sync_callers_note(site);
                writeln!(
                    out,
                    "  {dim}sync callers: {}{dim:#}",
                    note.trim_start_matches("; ")
                )?;
            }
            write_finding_indented(out, example, "  ", pal)?;
        }

        if pal.rich && idx == 0 && !example.why.is_empty() {
            writeln!(out, "  {dim}why:{dim:#} {}", example.why)?;
        }
        if pal.rich && group_sites.len() > 1 && report.omitted_findings == 0 {
            write_top_sink_clusters(out, &group_sites, pal)?;
        }
        if group.len() > 1 {
            collapsed = true;
            writeln!(
                out,
                "  {dim}(+{} more; pass --expand to list all){dim:#}",
                group.len() - 1
            )?;
        }
        if idx < last_idx || omitted_groups > 0 {
            writeln!(out)?;
        }
    }

    if omitted_groups > 0 {
        writeln!(
            out,
            "{dim}… and {omitted_groups} more diagnostic group(s) ({omitted_group_findings} finding(s)); pass --expand to list all{dim:#}"
        )?;
    }

    Ok(GroupedOutcome {
        collapsed,
        top_why,
        rules,
    })
}

fn format_sync_callers_note(site: &SinkSiteSummary) -> String {
    if site.sync_caller_count == 0 {
        return String::new();
    }
    let caller_s = if site.sync_caller_count == 1 { "" } else { "s" };
    match site.sample_sync_caller.as_deref() {
        Some(sample) if !sample.is_empty() => {
            format!(
                "; {} sync caller{caller_s}, e.g. {sample}",
                site.sync_caller_count
            )
        }
        _ => format!("; {} sync caller{caller_s}", site.sync_caller_count),
    }
}

fn write_global_choke_callout(
    out: &mut impl Write,
    gc: &GlobalChokePoint,
    total_findings: usize,
    pal: &Palette,
) -> anyhow::Result<()> {
    let ck = pal.choke;
    let dim = pal.dim;
    let prefix = if pal.rich {
        format!("  {ck}●{ck:#} ")
    } else {
        String::new()
    };
    let entry_s = if gc.entry_count == 1 { "y" } else { "ies" };
    let site_s = if gc.site_count == 1 { "" } else { "s" };
    let call = truncate_call(&gc.text, 52);
    writeln!(
        out,
        "{prefix}{ck}Top choke:{ck:#} {}:{}  {call}  {dim}(in {}/{total_findings} findings across {} entr{entry_s}, {} sink site{site_s}){dim:#}",
        gc.file, gc.line, gc.finding_count, gc.entry_count, gc.site_count,
    )?;
    Ok(())
}

fn write_entry_summary(
    out: &mut impl Write,
    entries: &[EntrySummary],
    pal: &Palette,
) -> anyhow::Result<()> {
    let dim = pal.dim;
    let loc = pal.loc;
    writeln!(out, "  {dim}by entry:{dim:#}")?;
    for entry in entries.iter().take(TOP_ENTRIES_SHOWN) {
        let kind = match entry.label {
            async_doctor_core::EntryLabel::Other => String::new(),
            other => format!("{} ", other.as_str()),
        };
        let f_s = if entry.finding_count == 1 { "" } else { "s" };
        let s_s = if entry.sink_site_count == 1 { "" } else { "s" };
        writeln!(
            out,
            "    {loc}{}:{}{loc:#}  {kind}async def {}  {dim}— {} finding{f_s}, {} sink site{s_s} ({}){dim:#}",
            entry.file,
            entry.line,
            entry.name,
            entry.finding_count,
            entry.sink_site_count,
            entry.rules.join(", "),
        )?;
    }
    if entries.len() > TOP_ENTRIES_SHOWN {
        writeln!(
            out,
            "    {dim}… {} more entry/entries{dim:#}",
            entries.len() - TOP_ENTRIES_SHOWN
        )?;
    }
    Ok(())
}

fn write_top_site_callout(
    out: &mut impl Write,
    top: &SinkSiteSummary,
    pal: &Palette,
) -> anyhow::Result<()> {
    let ck = pal.choke;
    let dim = pal.dim;
    let prefix = if pal.rich {
        format!("  {ck}●{ck:#} ")
    } else {
        String::new()
    };
    let entry_s = if top.entry_count == 1 { "y" } else { "ies" };
    let sync_note = format_sync_callers_note(top);
    let detail = if pal.rich { "\n    " } else { "  " };
    if top.choke_point_finding_count > 1 && !top.choke_point_file.is_empty() {
        let choke_call = truncate_call(&top.choke_point_text, 48);
        if top.choke_point_finding_count == top.finding_count {
            writeln!(
                out,
                "{prefix}{ck}Top site:{ck:#} {}:{}  {choke_call} → {}:{}{detail}{dim}(reached by {} findings across {} entr{entry_s}{sync_note}){dim:#}",
                top.choke_point_file,
                top.choke_point_line,
                top.file,
                top.line,
                top.finding_count,
                top.entry_count,
            )?;
        } else {
            writeln!(
                out,
                "{prefix}{ck}Top site:{ck:#} {}:{}  {}{detail}{dim}(reached by {} findings across {} entr{entry_s}; choke {}:{} in {}{sync_note}){dim:#}",
                top.file,
                top.line,
                truncate_call(&top.text, 48),
                top.finding_count,
                top.entry_count,
                top.choke_point_file,
                top.choke_point_line,
                top.choke_point_finding_count,
            )?;
        }
    } else {
        let call = truncate_call(&top.text, 56);
        writeln!(
            out,
            "{prefix}{ck}Top site:{ck:#} {}:{}  {call}{detail}{dim}(reached by {} findings across {} entr{entry_s}{sync_note}){dim:#}",
            top.file, top.line, top.finding_count, top.entry_count,
        )?;
    }
    Ok(())
}

/// Emit sink sites, clustering those that share an identical entry set.
fn write_top_sink_clusters(
    out: &mut impl Write,
    group_sites: &[&SinkSiteSummary],
    pal: &Palette,
) -> anyhow::Result<()> {
    let dim = pal.dim;
    let loc = pal.loc;
    writeln!(out, "  {dim}top sinks:{dim:#}")?;

    let mut emitted_set_ids = BTreeSet::new();
    let mut clusters_shown = 0usize;
    let mut sites_covered = 0usize;

    for site in group_sites {
        if clusters_shown >= TOP_CLUSTERS_SHOWN {
            break;
        }
        if site.shared_entry_site_count > 1 && !site.entry_set_id.is_empty() {
            if !emitted_set_ids.insert(site.entry_set_id.as_str()) {
                continue;
            }
            let cluster: Vec<&SinkSiteSummary> = group_sites
                .iter()
                .copied()
                .filter(|s| s.entry_set_id == site.entry_set_id)
                .collect();
            sites_covered += cluster.len();
            clusters_shown += 1;
            let entries = site.entry_count;
            let findings_n: u32 = cluster.iter().map(|s| s.finding_count).sum();
            let e_s = if entries == 1 { "y" } else { "ies" };
            writeln!(
                out,
                "    {clusters_shown}. {} sites — same {entries} entr{e_s} {dim}(clearing one site leaves the others reported){dim:#}:",
                cluster.len(),
            )?;
            for s in &cluster {
                let short = truncate_call(&s.text, 64);
                let sync_note = format_sync_callers_note(s);
                let f_s = if s.finding_count == 1 { "" } else { "s" };
                writeln!(
                    out,
                    "        {loc}{}:{}{loc:#}  {short}  {dim}— {} finding{f_s}{sync_note}{dim:#}",
                    s.file, s.line, s.finding_count
                )?;
            }
            writeln!(
                out,
                "      {dim}→ together: {findings_n} finding(s), {entries} entr{e_s}{dim:#}",
            )?;
        } else {
            sites_covered += 1;
            clusters_shown += 1;
            let short = truncate_call(&site.text, 64);
            let sync_note = format_sync_callers_note(site);
            let f_s = if site.finding_count == 1 { "" } else { "s" };
            let e_s = if site.entry_count == 1 { "y" } else { "ies" };
            writeln!(
                out,
                "    {clusters_shown}. {loc}{}:{}{loc:#}  {short}  {dim}— {} finding{f_s}, {} entr{e_s}{sync_note}{dim:#}",
                site.file, site.line, site.finding_count, site.entry_count,
            )?;
        }
    }

    if sites_covered < group_sites.len() {
        writeln!(
            out,
            "    {dim}… {} more sink site(s){dim:#}",
            group_sites.len() - sites_covered
        )?;
    }
    Ok(())
}

fn truncate_call(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let mut s: String = one_line.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

pub(super) fn write_candidates_section(
    out: &mut impl Write,
    report: &Report,
    expand: bool,
    pal: &Palette,
) -> anyhow::Result<bool> {
    if report.candidates.is_empty() {
        return Ok(false);
    }
    let total = report.candidates.len();
    let b = pal.bold;
    let dim = pal.dim;
    let collapsed = !expand && total > TOP_CANDIDATES_SHOWN;
    writeln!(out)?;
    if !collapsed {
        writeln!(
            out,
            "{b}Candidates ({total}){b:#} {dim}— omitted from exit status:{dim:#}"
        )?;
        for c in &report.candidates {
            write_candidate_compact(out, c, expand, pal)?;
        }
    } else {
        writeln!(
            out,
            "{b}Candidates ({total}){b:#} {dim}— showing top {TOP_CANDIDATES_SHOWN} (pass --expand for all); omitted from exit status:{dim:#}"
        )?;
        for c in report.candidates.iter().take(TOP_CANDIDATES_SHOWN) {
            write_candidate_compact(out, c, false, pal)?;
        }
    }
    Ok(collapsed)
}

fn write_candidate_compact(
    out: &mut impl Write,
    candidate: &Candidate,
    expand: bool,
    pal: &Palette,
) -> anyhow::Result<()> {
    let r = pal.rule_candidate;
    let dim = pal.dim;
    let loc = pal.loc;
    let badge = pal.link(
        &candidate.docs_url,
        &format!("[candidate:{}]", candidate.rule),
    );
    let prefix = if pal.rich {
        format!("  {r}?{r:#} ")
    } else {
        "  ".to_string()
    };
    let entry = if pal.rich { "\n    " } else { "  " };
    writeln!(
        out,
        "{prefix}{r}{badge}{r:#} {dim}({}){dim:#}{entry}async def {}  {}:{}",
        candidate.reason, candidate.entry.name, candidate.entry.file, candidate.entry.line
    )?;
    if expand {
        write_chain(out, &candidate.chain, "    ", true, pal)?;
    } else if let Some(last) = candidate.chain.last() {
        // Show the first editable call hop when multi-hop so the user sees the
        // project call site without having to pass --expand or run `why`.
        if candidate.chain.len() > 1 {
            let first = &candidate.chain[0];
            let first_call = truncate_call(&first.text, 64);
            writeln!(
                out,
                "    {dim}├─ {dim:#}{loc}{}:{}{loc:#}  {first_call}",
                first.file, first.line
            )?;
        }
        let hops = if candidate.chain.len() > 2 {
            "… → "
        } else {
            ""
        };
        let call = truncate_call(&last.text, 64);
        let res = if last.resolution.is_empty() {
            String::new()
        } else {
            format!("  ({})", last.resolution)
        };
        writeln!(
            out,
            "    {dim}└─ {hops}{dim:#}{loc}{}:{}{loc:#}  {call}{dim}{res}{dim:#}",
            last.file, last.line
        )?;
    }
    Ok(())
}
