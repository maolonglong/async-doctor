//! First-party async anti-pattern advice rules:
//! - `dangling-task` (correctness)
//! - `ephemeral-async-client` (performance)
//! - `shared-async-session` (correctness)
//! - `offload-stateful-session` / `useless-local-async-lock` (see `llm_rules`)

mod llm_rules;

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::{
    AntiPatternSite, CalleeRef, ConditionTag, FunctionId, ProjectFacts,
    is_non_production_entry_path,
};
use crate::id::{FindingIdParts, fix_group_id};
use crate::report::{Advice, AdviceCategory, ChainStep, Entry, EntryLabel, Fix};
use crate::rule::RuleId;

use super::grade::{
    ClassInitIndex, EmittedSet, EmittedSitesMap, ItemSpanMap, PathToEntry, chain_step_for,
    collect_item_spans, resolution_for_edge, shortest_paths_to_async_entries,
    unique_site_finding_id,
};

pub(super) struct AntiPatternAdviceCtx<'a> {
    pub facts: &'a ProjectFacts,
    pub reverse: &'a [Vec<usize>],
    pub include_non_production: bool,
    pub class_inits: &'a ClassInitIndex<'a>,
    pub item_spans: &'a mut ItemSpanMap,
    pub advice: &'a mut Vec<Advice>,
    pub emitted_sites: &'a mut EmittedSitesMap,
    pub emitted: &'a mut EmittedSet,
}

pub(super) fn collect_anti_pattern_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    collect_dangling_task_advice(ctx);
    collect_ephemeral_async_client_advice(ctx);
    collect_shared_async_session_advice(ctx);
    llm_rules::collect_llm_advice(ctx);
}

fn collect_dangling_task_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    let facts = ctx.facts;
    let rule = RuleId::DanglingTask.as_str();
    for edge in &facts.edges {
        if !matches!(
            edge.callee,
            CalleeRef::AntiPattern(AntiPatternSite::DanglingTask)
        ) {
            continue;
        }
        if facts.function(edge.caller).is_installed_third_party() {
            continue;
        }
        let paths = shortest_paths_to_async_entries(facts, ctx.reverse, edge);
        for path in paths {
            let entry_id = path.entry;
            let entry = facts.function(entry_id);
            if entry.is_sync_route || !entry.is_async || entry.is_third_party {
                continue;
            }
            if !ctx.include_non_production && is_non_production_entry_path(&entry.file) {
                continue;
            }

            let (chain_steps, chain_qualnames) = build_advice_chain(
                facts,
                &path,
                edge,
                "fire-and-forget task (`Task` reference discarded or never read)".to_string(),
                rule.to_string(),
            );
            let chain_refs: Vec<&str> = chain_qualnames.iter().map(String::as_str).collect();
            let Some(id) = unique_site_finding_id(
                FindingIdParts {
                    rule,
                    entry_qualname: &entry.full_qualname(),
                    sink_qualname: rule,
                    chain_qualnames: &chain_refs,
                    occurrence: edge.occurrence,
                },
                entry_id,
                (&edge.file, edge.line),
                ctx.emitted_sites,
                ctx.emitted,
            ) else {
                continue;
            };
            ctx.item_spans.insert(
                id.clone(),
                collect_item_spans(facts, ctx.class_inits, &path, edge),
            );
            ctx.advice.push(Advice {
                id,
                rule: rule.to_string(),
                category: AdviceCategory::Correctness,
                actionability: RuleId::DanglingTask.actionability_label().to_string(),
                entry: Entry {
                    file: entry.file.clone(),
                    line: entry.line,
                    name: entry.qualname.clone(),
                    label: entry.label,
                },
                chain: chain_steps,
                fix: Fix {
                    hint: String::new(),
                    fix_group_id: fix_group_id(rule, rule),
                },
                why: format!("async-doctor why {}:{}", edge.file, edge.line),
                docs_anchor: format!("#{rule}"),
                docs_url: format!(
                    "https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md#{rule}"
                ),
            });
        }
    }
}

fn collect_ephemeral_async_client_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    let facts = ctx.facts;
    let rule = RuleId::EphemeralAsyncClient.as_str();
    for edge in &facts.edges {
        let CalleeRef::AntiPattern(AntiPatternSite::EphemeralAsyncClient { client_name }) =
            &edge.callee
        else {
            continue;
        };
        if facts.function(edge.caller).is_installed_third_party() {
            continue;
        }
        let seed_has_loop = edge.conditions.contains(&ConditionTag::Loop);
        let paths =
            shortest_paths_to_route_or_loop_entries(facts, ctx.reverse, edge.caller, seed_has_loop);
        for path in paths {
            let entry_id = path.entry;
            let entry = facts.function(entry_id);
            if entry.is_sync_route
                || !entry.is_async
                || entry.is_third_party
                || entry.label == EntryLabel::Lifecycle
            {
                continue;
            }
            if !ctx.include_non_production && is_non_production_entry_path(&entry.file) {
                continue;
            }

            let sink_key = format!("{rule}:{client_name}");
            let (chain_steps, chain_qualnames) = build_advice_chain(
                facts,
                &path,
                edge,
                format!("short-lived `{client_name}` created and closed per call/iteration"),
                sink_key.clone(),
            );
            let chain_refs: Vec<&str> = chain_qualnames.iter().map(String::as_str).collect();
            let Some(id) = unique_site_finding_id(
                FindingIdParts {
                    rule,
                    entry_qualname: &entry.full_qualname(),
                    sink_qualname: &sink_key,
                    chain_qualnames: &chain_refs,
                    occurrence: edge.occurrence,
                },
                entry_id,
                (&edge.file, edge.line),
                ctx.emitted_sites,
                ctx.emitted,
            ) else {
                continue;
            };
            ctx.item_spans.insert(
                id.clone(),
                collect_item_spans(facts, ctx.class_inits, &path, edge),
            );
            ctx.advice.push(Advice {
                id,
                rule: rule.to_string(),
                category: AdviceCategory::Performance,
                actionability: RuleId::EphemeralAsyncClient
                    .actionability_label()
                    .to_string(),
                entry: Entry {
                    file: entry.file.clone(),
                    line: entry.line,
                    name: entry.qualname.clone(),
                    label: entry.label,
                },
                chain: chain_steps,
                fix: Fix {
                    hint: String::new(),
                    fix_group_id: fix_group_id(rule, client_name),
                },
                why: format!("async-doctor why {}:{}", edge.file, edge.line),
                docs_anchor: format!("#{rule}"),
                docs_url: format!(
                    "https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md#{rule}"
                ),
            });
        }
    }
}

fn collect_shared_async_session_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    let facts = ctx.facts;
    let rule = RuleId::SharedAsyncSession.as_str();
    for edge in &facts.edges {
        let CalleeRef::AntiPattern(AntiPatternSite::SharedAsyncSession { handle_name }) =
            &edge.callee
        else {
            continue;
        };
        if facts.function(edge.caller).is_installed_third_party() {
            continue;
        }
        let paths = shortest_paths_to_async_entries(facts, ctx.reverse, edge);
        for path in paths {
            let entry_id = path.entry;
            let entry = facts.function(entry_id);
            if entry.is_sync_route || !entry.is_async || entry.is_third_party {
                continue;
            }
            if !ctx.include_non_production && is_non_production_entry_path(&entry.file) {
                continue;
            }

            let sink_key = format!("{rule}:{handle_name}");
            let (chain_steps, chain_qualnames) = build_advice_chain(
                facts,
                &path,
                edge,
                format!(
                    "stateful session/connection `{handle_name}` shared across concurrent tasks"
                ),
                sink_key.clone(),
            );
            let chain_refs: Vec<&str> = chain_qualnames.iter().map(String::as_str).collect();
            let Some(id) = unique_site_finding_id(
                FindingIdParts {
                    rule,
                    entry_qualname: &entry.full_qualname(),
                    sink_qualname: &sink_key,
                    chain_qualnames: &chain_refs,
                    occurrence: edge.occurrence,
                },
                entry_id,
                (&edge.file, edge.line),
                ctx.emitted_sites,
                ctx.emitted,
            ) else {
                continue;
            };
            ctx.item_spans.insert(
                id.clone(),
                collect_item_spans(facts, ctx.class_inits, &path, edge),
            );
            ctx.advice.push(Advice {
                id,
                rule: rule.to_string(),
                category: AdviceCategory::Correctness,
                actionability: RuleId::SharedAsyncSession.actionability_label().to_string(),
                entry: Entry {
                    file: entry.file.clone(),
                    line: entry.line,
                    name: entry.qualname.clone(),
                    label: entry.label,
                },
                chain: chain_steps,
                fix: Fix {
                    hint: String::new(),
                    fix_group_id: fix_group_id(rule, rule),
                },
                why: format!("async-doctor why {}:{}", edge.file, edge.line),
                docs_anchor: format!("#{rule}"),
                docs_url: format!(
                    "https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md#{rule}"
                ),
            });
        }
    }
}

pub(super) fn build_advice_chain(
    facts: &ProjectFacts,
    path: &PathToEntry,
    edge: &crate::graph::CallEdge,
    terminal_resolution: String,
    terminal_qualname: String,
) -> (Vec<ChainStep>, Vec<String>) {
    let mut chain_steps = Vec::new();
    let mut chain_qualnames = Vec::new();
    for &eidx in &path.edges {
        let e = &facts.edges[eidx];
        let caller_fn = facts.function(e.caller);
        chain_steps.push(chain_step_for(
            caller_fn,
            e.file.clone(),
            e.line,
            e.end_line,
            e.text.clone(),
            resolution_for_edge(facts, e),
        ));
        if let CalleeRef::Project(fid) = e.callee {
            chain_qualnames.push(facts.function(fid).full_qualname());
        }
    }
    let caller_fn = facts.function(edge.caller);
    chain_steps.push(chain_step_for(
        caller_fn,
        edge.file.clone(),
        edge.line,
        edge.end_line,
        edge.text.clone(),
        terminal_resolution,
    ));
    chain_qualnames.push(terminal_qualname);
    (chain_steps, chain_qualnames)
}

/// Find reverse paths for `ephemeral-async-client`:
/// - Never crosses `EntryLabel::Lifecycle` or installed third-party async.
/// - Emits when reaching a `Route` async entry, or any non-`Lifecycle` async
///   entry once `ConditionTag::Loop` has been seen along the path.
/// - Walks *through* intermediate `EntryLabel::Other` / `Task` async helpers
///   when no loop has been seen yet so `route -> helper -> AsyncClient()` still
///   attributes to `route` while `main -> helper -> AsyncClient()` stays silent.
fn shortest_paths_to_route_or_loop_entries(
    facts: &ProjectFacts,
    reverse: &[Vec<usize>],
    seed_caller: FunctionId,
    seed_has_loop: bool,
) -> Vec<PathToEntry> {
    let mut entries = Vec::new();
    let seed_fn = facts.function(seed_caller);
    if seed_fn.label == EntryLabel::Lifecycle {
        return entries;
    }
    if seed_fn.is_async
        && !seed_fn.is_sync_route
        && !seed_fn.is_third_party
        && (seed_fn.label == EntryLabel::Route || seed_has_loop)
    {
        entries.push(PathToEntry {
            entry: seed_caller,
            edges: vec![],
            conditional: false,
        });
        if !is_non_production_entry_path(&seed_fn.file) {
            return entries;
        }
    }

    type State = (FunctionId, bool);
    let mut via: FxHashMap<State, (State, usize)> = FxHashMap::default();
    let mut visited: FxHashSet<State> = FxHashSet::default();
    let mut queue: VecDeque<State> = VecDeque::new();
    let seed_state: State = (seed_caller, seed_has_loop);
    queue.push_back(seed_state);
    visited.insert(seed_state);

    while let Some((node, has_loop)) = queue.pop_front() {
        let Some(preds) = reverse.get(node.index()) else {
            continue;
        };
        for &edge_idx in preds {
            let edge = &facts.edges[edge_idx];
            let pred = edge.caller;
            let pred_fn = facts.function(pred);
            if pred_fn.label == EntryLabel::Lifecycle
                || (pred_fn.is_installed_third_party() && pred_fn.is_async)
            {
                continue;
            }
            let next_loop = has_loop || edge.conditions.contains(&ConditionTag::Loop);
            let pred_state: State = (pred, next_loop);
            if !visited.insert(pred_state) {
                continue;
            }
            via.insert(pred_state, ((node, has_loop), edge_idx));
            if pred_fn.is_async
                && !pred_fn.is_sync_route
                && !pred_fn.is_third_party
                && (pred_fn.label == EntryLabel::Route || next_loop)
            {
                let mut edges = Vec::new();
                let mut cur = pred_state;
                while cur != seed_state {
                    let Some(&(child, eidx)) = via.get(&cur) else {
                        break;
                    };
                    edges.push(eidx);
                    cur = child;
                }
                entries.push(PathToEntry {
                    entry: pred,
                    edges,
                    conditional: false,
                });
                if is_non_production_entry_path(&pred_fn.file) {
                    queue.push_back(pred_state);
                }
            } else {
                queue.push_back(pred_state);
            }
        }
    }

    entries
}
