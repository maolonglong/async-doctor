//! Propagation for LLM async correctness advice rules:
//! - `offload-stateful-session`
//! - `useless-local-async-lock`
//!
//! `swallowed-cancelled-error` was withdrawn in 0.1.6 for high noise on
//! legitimate `except asyncio.CancelledError` / `BaseException` handlers.

use crate::graph::{AntiPatternSite, CalleeRef, is_non_production_entry_path};
use crate::id::{FindingIdParts, fix_group_id};
use crate::report::{Advice, AdviceCategory, Entry, Fix};
use crate::rule::RuleId;

use super::super::grade::{
    collect_item_spans, shortest_paths_to_async_entries, unique_site_finding_id,
};
use super::{AntiPatternAdviceCtx, build_advice_chain};

pub(super) fn collect_llm_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    collect_offload_stateful_session_advice(ctx);
    collect_useless_local_async_lock_advice(ctx);
}

fn collect_offload_stateful_session_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    let facts = ctx.facts;
    let rule = RuleId::OffloadStatefulSession.as_str();
    for edge in &facts.edges {
        let CalleeRef::AntiPattern(AntiPatternSite::OffloadStatefulSession {
            offload,
            handle_name,
        }) = &edge.callee
        else {
            continue;
        };
        if facts.function(edge.caller).is_installed_third_party() {
            continue;
        }
        let offload_name = offload.as_str();
        let paths = shortest_paths_to_async_entries(facts, ctx.reverse, edge.caller);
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
                    "bound `{handle_name}` method dispatched across thread boundary via `{offload_name}`"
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
                actionability: RuleId::OffloadStatefulSession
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
                    fix_group_id: fix_group_id(rule, handle_name),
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

fn collect_useless_local_async_lock_advice(ctx: &mut AntiPatternAdviceCtx<'_>) {
    let facts = ctx.facts;
    let rule = RuleId::UselessLocalAsyncLock.as_str();
    for edge in &facts.edges {
        let CalleeRef::AntiPattern(AntiPatternSite::UselessLocalAsyncLock { lock_kind }) =
            &edge.callee
        else {
            continue;
        };
        if facts.function(edge.caller).is_installed_third_party() {
            continue;
        }
        let paths = shortest_paths_to_async_entries(facts, ctx.reverse, edge.caller);
        for path in paths {
            let entry_id = path.entry;
            let entry = facts.function(entry_id);
            if entry.is_sync_route || !entry.is_async || entry.is_third_party {
                continue;
            }
            if !ctx.include_non_production && is_non_production_entry_path(&entry.file) {
                continue;
            }

            let sink_key = format!("{rule}:{lock_kind}");
            let (chain_steps, chain_qualnames) = build_advice_chain(
                facts,
                &path,
                edge,
                format!("unshared `{lock_kind}` constructed per call (no cross-call contention)"),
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
                actionability: RuleId::UselessLocalAsyncLock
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
                    fix_group_id: fix_group_id(rule, lock_kind),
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
