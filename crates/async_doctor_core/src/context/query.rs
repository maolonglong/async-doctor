//! Graph reachability and offload boundary queries over [`ProjectFacts`].

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};

use rustc_hash::FxHashSet;

use crate::graph::{
    AnalyzeOptions, CalleeRef, FunctionFact, FunctionId, ProjectFacts, is_non_production_entry_path,
};
use crate::propagate::grade::{chain_step_for, label_rank, resolution_for_edge, truncate_hop_text};
use crate::propagate::higher_order::materialize_higher_order;
use crate::propagate::sync_callers::SyncCallerIndex;
use crate::report::{ChainStep, Entry};

use super::{
    ExecutionKind, ExecutionReachability, FunctionContext, LineCall, OffloadPath, ReachabilityPath,
    SiteContext, SiteFileStatus, paths_match,
};

const DEFAULT_PATH_CAP: usize = 5;

/// Reusable index over [`ProjectFacts`] for querying one or many `file:line` sites.
pub struct SiteContextIndex<'a> {
    facts: Cow<'a, ProjectFacts>,
    reverse_direct: Vec<Vec<usize>>,
    reverse_offload: Vec<Vec<usize>>,
    sync_callers: SyncCallerIndex,
    options: AnalyzeOptions,
}

impl<'a> SiteContextIndex<'a> {
    /// Build a reusable site-context index from extracted [`ProjectFacts`].
    pub fn new(facts: &'a ProjectFacts, options: AnalyzeOptions) -> Self {
        let materialized = materialize_higher_order(facts);
        let n = materialized.functions.len();
        let mut reverse_direct = vec![Vec::new(); n];
        let mut reverse_offload = vec![Vec::new(); n];
        for (idx, edge) in materialized.edges.iter().enumerate() {
            if edge.is_offload_wrapper {
                if let CalleeRef::Offload(kind) = edge.callee {
                    let slot = kind.callable_arg_index();
                    let target = edge
                        .positional_callables
                        .get(slot)
                        .copied()
                        .flatten()
                        .or_else(|| edge.positional_callables.first().copied().flatten());
                    if let Some(target_id) = target
                        && target_id.index() < n
                    {
                        reverse_offload[target_id.index()].push(idx);
                    }
                }
                continue;
            }
            if let CalleeRef::Project(callee) = edge.callee
                && callee.index() < n
            {
                reverse_direct[callee.index()].push(idx);
            }
        }
        let sync_callers = SyncCallerIndex::new(&materialized, options.include_non_production);
        Self {
            facts: materialized,
            reverse_direct,
            reverse_offload,
            sync_callers,
            options,
        }
    }

    /// Inspect one `file:line` site using the precomputed graph index.
    pub fn inspect(&self, file: &str, line: u32, file_in_scan: bool, expand: bool) -> SiteContext {
        let facts = self.facts.as_ref();
        let skipped = facts
            .skipped
            .iter()
            .any(|s| skipped_entry_matches_file(s, file));
        let file_status = if skipped {
            SiteFileStatus::Skipped
        } else if file_in_scan || self.file_known_in_facts(file) {
            SiteFileStatus::Analyzed
        } else {
            SiteFileStatus::NotInScan
        };

        let mut unknowns = Vec::new();
        if file_status == SiteFileStatus::Skipped {
            unknowns.push("file was skipped during analysis".to_string());
        } else if file_status == SiteFileStatus::NotInScan {
            unknowns.push(
                "file was not discovered under the scan root (missing, ignored, or non-.py)"
                    .to_string(),
            );
            return SiteContext {
                file_status,
                function: None,
                execution: empty_execution(ExecutionKind::Unknown),
                control_flow: None,
                calls_at_line: Vec::new(),
                suppressions: Vec::new(),
                unknowns,
            };
        }

        let func_opt = self.enclosing_function(file, line);
        let function = func_opt.map(function_context);
        let execution = match (file_status, func_opt) {
            (SiteFileStatus::Skipped, None) => empty_execution(ExecutionKind::Unknown),
            (_, None) => empty_execution(ExecutionKind::ModuleScope),
            (_, Some(func)) => self.execution_for_function(func, expand),
        };

        let calls_at_line = self.calls_at_line(file, line);
        for call in &calls_at_line {
            if call.is_unresolved {
                unknowns.push(format!(
                    "unresolved call at line {}: `{}` ({})",
                    call.line, call.text, call.resolution
                ));
            }
        }
        for imp in &facts.unresolved_imports {
            if paths_match(&imp.file, file) {
                unknowns.push(format!(
                    "unresolved import `{}` at line {}",
                    imp.module, imp.line
                ));
            }
        }
        if facts
            .environment
            .limited_inference_files
            .iter()
            .any(|f| paths_match(f, file))
        {
            unknowns.push(
                "type inference was limited in this file; some calls may be unresolved".to_string(),
            );
        }
        if facts.environment.follow_budget_skipped > 0 {
            unknowns.push(format!(
                "third-party follow budget reached ({} callee(s) skipped)",
                facts.environment.follow_budget_skipped
            ));
        }
        if execution.omitted_non_production_entries
            || (!self.options.include_non_production && is_non_production_entry_path(file))
        {
            unknowns.push(
                "non-production entries under this path are omitted by default; rerun with --include-non-production"
                    .to_string(),
            );
        }
        if execution.kind == ExecutionKind::NoObservedAsyncCaller {
            unknowns.push(
                "no async entry reached this function in the analyzed graph (dynamic or external callers are not ruled out)"
                    .to_string(),
            );
        }

        SiteContext {
            file_status,
            function,
            execution,
            control_flow: None,
            calls_at_line,
            suppressions: Vec::new(),
            unknowns,
        }
    }

    fn file_known_in_facts(&self, file: &str) -> bool {
        self.facts
            .functions
            .iter()
            .any(|f| !f.is_third_party && paths_match(&f.file, file))
            || self.facts.edges.iter().any(|e| paths_match(&e.file, file))
    }

    fn enclosing_function(&self, file: &str, line: u32) -> Option<&FunctionFact> {
        self.facts
            .functions
            .iter()
            .filter(|f| {
                !f.is_third_party
                    && paths_match(&f.file, file)
                    && f.line <= line
                    && line <= f.end_line.max(f.line)
            })
            .min_by_key(|f| {
                (
                    f.end_line.max(f.line).saturating_sub(f.line),
                    std::cmp::Reverse(f.line),
                    f.id,
                )
            })
    }

    fn calls_at_line(&self, file: &str, line: u32) -> Vec<LineCall> {
        let mut calls = Vec::new();
        let mut seen = FxHashSet::default();
        for edge in &self.facts.edges {
            if !paths_match(&edge.file, file) {
                continue;
            }
            let end = edge.end_line.max(edge.line);
            if line < edge.line || line > end {
                continue;
            }
            let text = truncate_hop_text(&edge.text);
            let resolution = resolution_for_edge(&self.facts, edge);
            let is_offload =
                edge.is_offload_wrapper || matches!(edge.callee, CalleeRef::Offload(_));
            let is_unresolved = matches!(edge.callee, CalleeRef::Unresolved { .. });
            let end_line = (end > edge.line).then_some(end);
            let key = (
                edge.line,
                end_line,
                text.clone(),
                resolution.clone(),
                edge.is_awaited,
                is_offload,
            );
            if !seen.insert(key) {
                continue;
            }
            calls.push(LineCall {
                line: edge.line,
                end_line,
                text,
                resolution,
                is_awaited: edge.is_awaited,
                is_offload,
                is_unresolved,
            });
        }
        calls.sort_by(|a, b| {
            (a.line, a.end_line, &a.text, &a.resolution).cmp(&(
                b.line,
                b.end_line,
                &b.text,
                &b.resolution,
            ))
        });
        calls
    }

    fn execution_for_function(&self, func: &FunctionFact, expand: bool) -> ExecutionReachability {
        if func.is_async && !func.is_sync_route {
            if !self.options.include_non_production && is_non_production_entry_path(&func.file) {
                let (paths, _offloads, omitted) = self.trace_callers(func.id);
                let total_entries = paths.len() as u32;
                let capped = if expand {
                    paths
                } else {
                    paths.into_iter().take(DEFAULT_PATH_CAP).collect()
                };
                return ExecutionReachability {
                    kind: ExecutionKind::EventLoop,
                    event_loop_paths: capped,
                    total_event_loop_entries: total_entries,
                    offload_paths: Vec::new(),
                    total_offload_paths: 0,
                    sync_caller_count: 0,
                    sample_sync_caller: None,
                    omitted_non_production_entries: omitted || total_entries == 0,
                };
            }
            return ExecutionReachability {
                kind: ExecutionKind::EventLoop,
                event_loop_paths: Vec::new(),
                total_event_loop_entries: 1,
                offload_paths: Vec::new(),
                total_offload_paths: 0,
                sync_caller_count: 0,
                sample_sync_caller: None,
                omitted_non_production_entries: false,
            };
        }

        let (direct_paths, mut offload_paths, omitted_non_prod) = self.trace_callers(func.id);

        if func.is_sync_route {
            offload_paths.push(OffloadPath {
                kind: "sync_route".to_string(),
                file: func.file.clone(),
                line: func.line,
                text: format!("def {}", func.qualname),
                entry: None,
                chain: Vec::new(),
            });
        }
        if let Some(kind) = func.offload_decorator
            && offload_paths.is_empty()
        {
            offload_paths.push(OffloadPath {
                kind: kind.as_str().to_string(),
                file: func.file.clone(),
                line: func.line,
                text: format!("@{} def {}", kind.as_str(), func.qualname),
                entry: None,
                chain: Vec::new(),
            });
        }

        sort_and_dedup_offload_paths(&mut offload_paths);
        let total_event_loop_entries = direct_paths.len() as u32;
        let total_offload_paths = offload_paths.len() as u32;
        let event_loop_paths = if expand {
            direct_paths
        } else {
            direct_paths.into_iter().take(DEFAULT_PATH_CAP).collect()
        };
        let offload_paths = if expand {
            offload_paths
        } else {
            offload_paths.into_iter().take(DEFAULT_PATH_CAP).collect()
        };

        let (sync_caller_count, sample_sync_caller) =
            self.sync_callers
                .sync_caller_summary(&self.facts, func.id, None);

        let kind = match (total_event_loop_entries > 0, total_offload_paths > 0) {
            (true, true) => ExecutionKind::MixedEventLoopAndOffload,
            (true, false) => ExecutionKind::EventLoopViaSyncHelper,
            (false, true) => ExecutionKind::Offloaded,
            (false, false) => ExecutionKind::NoObservedAsyncCaller,
        };

        ExecutionReachability {
            kind,
            event_loop_paths,
            total_event_loop_entries,
            offload_paths,
            total_offload_paths,
            sync_caller_count,
            sample_sync_caller,
            omitted_non_production_entries: omitted_non_prod,
        }
    }

    fn trace_callers(
        &self,
        target_id: FunctionId,
    ) -> (Vec<ReachabilityPath>, Vec<OffloadPath>, bool) {
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum RequiredPred {
            Any,
            Edge(usize),
            Caller(FunctionId),
        }

        let facts = self.facts.as_ref();
        let mut omitted_non_prod = false;
        let mut direct_by_entry: BTreeMap<FunctionId, ReachabilityPath> = BTreeMap::new();
        let mut offloads: Vec<OffloadPath> = Vec::new();

        let mut visited: FxHashSet<(FunctionId, RequiredPred)> = FxHashSet::default();
        let mut queue: VecDeque<(FunctionId, RequiredPred, Vec<usize>)> = VecDeque::new();
        visited.insert((target_id, RequiredPred::Any));
        queue.push_back((target_id, RequiredPred::Any, Vec::new()));

        while let Some((cur, required, path_to_target)) = queue.pop_front() {
            let cur_fn = facts.function(cur);
            if cur != target_id && cur_fn.is_sync_route {
                offloads.push(OffloadPath {
                    kind: "sync_route".to_string(),
                    file: cur_fn.file.clone(),
                    line: cur_fn.line,
                    text: format!("def {}", cur_fn.qualname),
                    entry: None,
                    chain: self.edges_to_chain(&path_to_target),
                });
                continue;
            }

            if matches!(required, RequiredPred::Any) {
                for &off_idx in &self.reverse_offload[cur.index()] {
                    let off_edge = &facts.edges[off_idx];
                    let kind = match off_edge.callee {
                        CalleeRef::Offload(k) => k.as_str(),
                        _ => continue,
                    };
                    let (entry, prefix_edges, off_omitted) =
                        self.nearest_async_entry_for_caller(off_edge.caller);
                    omitted_non_prod |= off_omitted;
                    if entry.is_none() && off_omitted {
                        continue;
                    }
                    let mut full_edges = prefix_edges;
                    full_edges.push(off_idx);
                    full_edges.extend_from_slice(&path_to_target);
                    offloads.push(OffloadPath {
                        kind: kind.to_string(),
                        file: off_edge.file.clone(),
                        line: off_edge.line,
                        text: truncate_hop_text(&off_edge.text),
                        entry,
                        chain: self.edges_to_chain(&full_edges),
                    });
                }
            }

            let preds: &[usize] = match required {
                RequiredPred::Edge(ref idx) => {
                    let Some(edge) = facts.edges.get(*idx) else {
                        continue;
                    };
                    if edge.is_offload_wrapper || edge.callee != CalleeRef::Project(cur) {
                        continue;
                    }
                    std::slice::from_ref(idx)
                }
                _ => &self.reverse_direct[cur.index()],
            };

            for &edge_idx in preds {
                let edge = &facts.edges[edge_idx];
                if let RequiredPred::Caller(req_caller) = required
                    && edge.caller != req_caller
                {
                    continue;
                }
                let next_required = match (edge.context_from_edge, edge.context_from_caller) {
                    (Some(e), _) => RequiredPred::Edge(e),
                    (None, Some(c)) => RequiredPred::Caller(c),
                    (None, None) => RequiredPred::Any,
                };
                let caller_id = edge.caller;
                let caller_fn = facts.function(caller_id);
                let mut next_edges = Vec::with_capacity(path_to_target.len() + 1);
                next_edges.push(edge_idx);
                next_edges.extend_from_slice(&path_to_target);

                if caller_fn.is_async && !caller_fn.is_sync_route && !caller_fn.is_third_party {
                    if !self.options.include_non_production
                        && is_non_production_entry_path(&caller_fn.file)
                    {
                        omitted_non_prod = true;
                        if visited.insert((caller_id, next_required)) {
                            queue.push_back((caller_id, next_required, next_edges));
                        }
                        continue;
                    }
                    direct_by_entry
                        .entry(caller_id)
                        .or_insert_with(|| ReachabilityPath {
                            entry: entry_for(caller_fn),
                            chain: self.edges_to_chain(&next_edges),
                        });
                    continue;
                }

                if visited.insert((caller_id, next_required)) {
                    queue.push_back((caller_id, next_required, next_edges));
                }
            }
        }

        let mut direct: Vec<ReachabilityPath> = direct_by_entry.into_values().collect();
        direct.sort_by(|a, b| {
            (
                label_rank(a.entry.label),
                &a.entry.file,
                a.entry.line,
                &a.entry.name,
            )
                .cmp(&(
                    label_rank(b.entry.label),
                    &b.entry.file,
                    b.entry.line,
                    &b.entry.name,
                ))
        });
        (direct, offloads, omitted_non_prod)
    }

    fn nearest_async_entry_for_caller(
        &self,
        start: FunctionId,
    ) -> (Option<Entry>, Vec<usize>, bool) {
        let facts = self.facts.as_ref();
        let start_fn = facts.function(start);
        if start_fn.is_async && !start_fn.is_sync_route && !start_fn.is_third_party {
            if !self.options.include_non_production && is_non_production_entry_path(&start_fn.file)
            {
                return (None, Vec::new(), true);
            }
            return (Some(entry_for(start_fn)), Vec::new(), false);
        }
        let mut omitted = false;
        let mut visited: FxHashSet<FunctionId> = FxHashSet::default();
        let mut queue: VecDeque<(FunctionId, Vec<usize>)> = VecDeque::new();
        visited.insert(start);
        queue.push_back((start, Vec::new()));

        while let Some((cur, edges)) = queue.pop_front() {
            for &edge_idx in &self.reverse_direct[cur.index()] {
                let edge = &facts.edges[edge_idx];
                let caller_id = edge.caller;
                let caller_fn = facts.function(caller_id);
                let mut next = Vec::with_capacity(edges.len() + 1);
                next.push(edge_idx);
                next.extend_from_slice(&edges);
                if caller_fn.is_async && !caller_fn.is_sync_route && !caller_fn.is_third_party {
                    if !self.options.include_non_production
                        && is_non_production_entry_path(&caller_fn.file)
                    {
                        omitted = true;
                        continue;
                    }
                    return (Some(entry_for(caller_fn)), next, omitted);
                }
                if !caller_fn.is_sync_route && visited.insert(caller_id) {
                    queue.push_back((caller_id, next));
                }
            }
        }
        (None, Vec::new(), omitted)
    }

    fn edges_to_chain(&self, edge_indices: &[usize]) -> Vec<ChainStep> {
        edge_indices
            .iter()
            .map(|&idx| {
                let edge = &self.facts.edges[idx];
                let caller = self.facts.function(edge.caller);
                chain_step_for(
                    caller,
                    edge.file.clone(),
                    edge.line,
                    edge.end_line,
                    edge.text.clone(),
                    resolution_for_edge(&self.facts, edge),
                )
            })
            .collect()
    }
}

fn skipped_entry_matches_file(skipped: &str, file: &str) -> bool {
    let head = skipped
        .split_once(" (")
        .or_else(|| skipped.split_once(": "))
        .map(|(p, _)| p)
        .unwrap_or(skipped)
        .trim();
    paths_match(head, file)
}

fn empty_execution(kind: ExecutionKind) -> ExecutionReachability {
    ExecutionReachability {
        kind,
        event_loop_paths: Vec::new(),
        total_event_loop_entries: 0,
        offload_paths: Vec::new(),
        total_offload_paths: 0,
        sync_caller_count: 0,
        sample_sync_caller: None,
        omitted_non_production_entries: false,
    }
}

fn entry_for(f: &FunctionFact) -> Entry {
    Entry {
        file: f.file.clone(),
        line: f.line,
        name: f.qualname.clone(),
        label: f.label,
    }
}

fn function_context(f: &FunctionFact) -> FunctionContext {
    FunctionContext {
        name: f.qualname.clone(),
        full_qualname: f.full_qualname(),
        file: f.file.clone(),
        line: f.line,
        end_line: f.end_line.max(f.line),
        is_async: f.is_async,
        is_generator: f.is_generator,
        label: f.label,
        is_sync_route: f.is_sync_route,
        offload_decorator: f.offload_decorator.map(|k| k.as_str().to_string()),
    }
}

fn sort_and_dedup_offload_paths(paths: &mut Vec<OffloadPath>) {
    paths.sort_by(|a, b| {
        (
            &a.file,
            a.line,
            &a.kind,
            a.entry.as_ref().map(|e| (&e.file, e.line, &e.name)),
        )
            .cmp(&(
                &b.file,
                b.line,
                &b.kind,
                b.entry.as_ref().map(|e| (&e.file, e.line, &e.name)),
            ))
    });
    paths.dedup_by(|a, b| {
        a.file == b.file && a.line == b.line && a.kind == b.kind && a.entry == b.entry
    });
}
