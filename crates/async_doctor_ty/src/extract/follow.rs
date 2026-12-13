//! Follow reachable third-party site-packages callees into the call graph.

mod extract_fn;
mod merge;

pub(crate) use extract_fn::third_party_module_and_rel;
#[cfg(test)]
pub(crate) use extract_fn::{reset_third_party_file_parse_count, third_party_file_parse_count};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use async_doctor_core::{CalleeRef, FunctionId, ProjectFacts, SinkTable};
use async_doctor_rules::{BuiltinSinkTable, is_async_counterpart};
use ruff_db::system::SystemPathBuf;

use crate::cache::effective_cache_root;
use crate::db::AsyncDoctorDb;
use crate::sitepkgs::{
    DeferredCallablePatch, FollowTarget, PackageCacheBatch, PackageMetaMemo,
    materialize_cached_functions_with_deferred,
};

use super::ctx::DefKey;
use super::pass2::{pass_thread_count, should_roll_wave_for_rss};
use extract_fn::{IsolatedFollowGroup, extract_third_party_file_group_isolated};
use merge::{
    collect_non_sink_external_edges, merge_isolated_follow_group,
    rewrite_external_to_project_indexed, upsert_cached_follow_item,
};

/// Build an adjacency index: caller → edge indices. O(E) once, O(degree) lookup after.
pub(crate) fn edges_by_caller(facts: &ProjectFacts) -> Vec<Vec<usize>> {
    let mut idx = vec![Vec::new(); facts.functions.len()];
    for (i, edge) in facts.edges.iter().enumerate() {
        let c = edge.caller.index();
        if c < idx.len() {
            idx[c].push(i);
        }
    }
    idx
}

/// Append newly added edges (and newly allocated function slots) into the index.
pub(crate) fn extend_edges_by_caller(
    facts: &ProjectFacts,
    idx: &mut Vec<Vec<usize>>,
    from_edge: usize,
) {
    if idx.len() < facts.functions.len() {
        idx.resize(facts.functions.len(), Vec::new());
    }
    for i in from_edge..facts.edges.len() {
        let c = facts.edges[i].caller.index();
        if c < idx.len() {
            idx[c].push(i);
        }
    }
}

/// Default budget for following calls into third-party code after the first wave.
pub(crate) const DEFAULT_FOLLOW_BUDGET: usize = 256;

const FOLLOW_DB_RESET_INTERVAL: usize = 512;

/// After first-party extraction, follow External callees into site-packages `.py` sources.
#[allow(clippy::too_many_arguments)]
pub(crate) fn follow_third_party(
    db: &mut AsyncDoctorDb,
    facts: &mut ProjectFacts,
    def_map: &mut HashMap<DefKey, FunctionId>,
    qual_map: &mut HashMap<(String, String), FunctionId>,
    follow_targets: &mut HashMap<String, FollowTarget>,
    package_meta: &mut PackageMetaMemo,
    followable_extra_roots: &[PathBuf],
    cache_dir: Option<&Path>,
    follow_budget: usize,
) {
    let mut uncached_since_reset = 0usize;
    let sinks = BuiltinSinkTable::new();
    let mut qual_to_id: BTreeMap<String, FunctionId> = BTreeMap::new();
    let mut id_to_external_key: HashMap<FunctionId, String> = HashMap::new();
    let mut deferred_callables: Vec<DeferredCallablePatch> = Vec::new();
    let mut cache_batch = PackageCacheBatch::new(effective_cache_root(cache_dir));
    let mut by_caller = edges_by_caller(facts);
    let mut pending_ext_edges: Vec<usize> = Vec::new();
    collect_non_sink_external_edges(facts, 0, &sinks, &mut pending_ext_edges);

    let mut reachable_fns: BTreeSet<FunctionId> = BTreeSet::new();
    let mut work: BTreeSet<FunctionId> = facts
        .functions
        .iter()
        .filter(|f| f.is_async && !f.is_sync_route)
        .map(|f| f.id)
        .collect();
    reachable_fns.extend(work.iter().copied());

    let mut pending_externals: BTreeSet<String> = BTreeSet::new();
    while let Some(&fid) = work.iter().next() {
        work.remove(&fid);
        let Some(edge_ids) = by_caller.get(fid.index()) else {
            continue;
        };
        for &ei in edge_ids {
            let edge = &facts.edges[ei];
            if edge.is_offload_wrapper {
                continue;
            }
            match &edge.callee {
                CalleeRef::Project(id) => {
                    if reachable_fns.insert(*id) {
                        work.insert(*id);
                    }
                }
                CalleeRef::External { qualname }
                    if !is_async_counterpart(qualname) && sinks.lookup(qualname).is_none() =>
                {
                    pending_externals.insert(qualname.clone());
                }
                _ => {}
            }
        }
    }

    let mut by_package: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
    let mut no_meta: Vec<String> = Vec::new();
    for q in &pending_externals {
        let Some(target) = follow_targets.get(q) else {
            continue;
        };
        match (
            &target.package_name,
            &target.package_version,
            &target.package_fingerprint,
        ) {
            (Some(n), Some(v), Some(fp)) => {
                by_package
                    .entry((n.clone(), v.clone(), fp.clone()))
                    .or_default()
                    .push(q.clone());
            }
            _ => no_meta.push(q.clone()),
        }
    }
    for wanted in by_package.values_mut() {
        wanted.sort();
        wanted.dedup();
    }
    no_meta.sort();
    no_meta.dedup();

    for ((pkg, ver, fp), wanted) in &by_package {
        let edge_before = facts.edges.len();
        let loaded = materialize_cached_functions_with_deferred(
            facts,
            &mut cache_batch,
            pkg,
            ver,
            fp,
            wanted,
            followable_extra_roots,
            def_map,
            &mut qual_to_id,
            &mut id_to_external_key,
            follow_targets,
            &mut deferred_callables,
        );
        extend_edges_by_caller(facts, &mut by_caller, edge_before);
        collect_non_sink_external_edges(facts, edge_before, &sinks, &mut pending_ext_edges);
        for q in &loaded {
            if let Some(id) = qual_to_id.get(q) {
                reachable_fns.insert(*id);
            }
        }
    }

    let wave0_uncached = by_package
        .values()
        .flat_map(|w| w.iter().cloned())
        .chain(no_meta);
    let wave0_groups = group_uncached_by_file(wave0_uncached, &qual_to_id, follow_targets);
    let wave0_edge_before = facts.edges.len();
    let _ = run_file_groups(
        db,
        facts,
        def_map,
        qual_map,
        &mut qual_to_id,
        &mut id_to_external_key,
        follow_targets,
        package_meta,
        followable_extra_roots,
        &mut cache_batch,
        &mut by_caller,
        &mut reachable_fns,
        &mut uncached_since_reset,
        &wave0_groups,
    );
    collect_non_sink_external_edges(facts, wave0_edge_before, &sinks, &mut pending_ext_edges);

    rewrite_external_to_project_indexed(
        facts,
        &mut pending_ext_edges,
        &qual_to_id,
        &deferred_callables,
    );

    let mut followed: usize = 0;
    let mut skipped_by_budget: BTreeSet<String> = BTreeSet::new();
    loop {
        let mut wave_candidates: BTreeMap<String, u32> = BTreeMap::new();
        for &fid in &reachable_fns {
            let Some(edge_ids) = by_caller.get(fid.index()) else {
                continue;
            };
            for &ei in edge_ids {
                let edge = &facts.edges[ei];
                if edge.is_offload_wrapper {
                    continue;
                }
                let CalleeRef::External { qualname } = &edge.callee else {
                    continue;
                };
                if is_followable_candidate(qualname, &qual_to_id, follow_targets, &sinks) {
                    *wave_candidates.entry(qualname.clone()).or_insert(0) += 1;
                }
            }
            if let Some(refs) = facts.offload_wrapper_refs.get(&fid) {
                for r in refs {
                    if let async_doctor_core::DecoratorRef::External(qualname) = r
                        && is_followable_candidate(qualname, &qual_to_id, follow_targets, &sinks)
                    {
                        *wave_candidates.entry(qualname.clone()).or_insert(0) += 1;
                    }
                }
            }
        }
        for patch in &deferred_callables {
            let Some(edge) = facts.edges.get(patch.edge_index) else {
                continue;
            };
            if !reachable_fns.contains(&edge.caller) {
                continue;
            }
            for q in patch
                .positional_quals
                .iter()
                .flatten()
                .chain(patch.keyword_quals.iter().map(|(_, q)| q))
            {
                if is_followable_candidate(q, &qual_to_id, follow_targets, &sinks) {
                    *wave_candidates.entry(q.clone()).or_insert(0) += 1;
                }
            }
        }
        if wave_candidates.is_empty() {
            break;
        }
        let mut ranked: Vec<(u32, String)> =
            wave_candidates.into_iter().map(|(q, n)| (n, q)).collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let remaining = follow_budget.saturating_sub(followed);
        if remaining == 0 {
            for (_, q) in ranked {
                skipped_by_budget.insert(q);
            }
            break;
        }
        if ranked.len() > remaining {
            for (_, q) in &ranked[remaining..] {
                skipped_by_budget.insert(q.clone());
            }
            ranked.truncate(remaining);
        }

        let mut progressed = false;
        let mut wave_by_pkg: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
        for (_count, q) in &ranked {
            let Some(target) = follow_targets.get(q) else {
                continue;
            };
            if let (Some(n), Some(v), Some(fp)) = (
                &target.package_name,
                &target.package_version,
                &target.package_fingerprint,
            ) {
                wave_by_pkg
                    .entry((n.clone(), v.clone(), fp.clone()))
                    .or_default()
                    .push(q.clone());
            }
        }
        for ((pkg, ver, fp), wanted) in &wave_by_pkg {
            let edge_before = facts.edges.len();
            let loaded = materialize_cached_functions_with_deferred(
                facts,
                &mut cache_batch,
                pkg,
                ver,
                fp,
                wanted,
                followable_extra_roots,
                def_map,
                &mut qual_to_id,
                &mut id_to_external_key,
                follow_targets,
                &mut deferred_callables,
            );
            if !loaded.is_empty() {
                progressed = true;
                extend_edges_by_caller(facts, &mut by_caller, edge_before);
                collect_non_sink_external_edges(facts, edge_before, &sinks, &mut pending_ext_edges);
                for q in &loaded {
                    if let Some(id) = qual_to_id.get(q) {
                        reachable_fns.insert(*id);
                    }
                    followed += 1;
                }
            }
        }

        let wave_groups = group_uncached_by_file(
            ranked.into_iter().map(|(_, q)| q),
            &qual_to_id,
            follow_targets,
        );
        let wave_edge_before = facts.edges.len();
        let extracted_count = run_file_groups(
            db,
            facts,
            def_map,
            qual_map,
            &mut qual_to_id,
            &mut id_to_external_key,
            follow_targets,
            package_meta,
            followable_extra_roots,
            &mut cache_batch,
            &mut by_caller,
            &mut reachable_fns,
            &mut uncached_since_reset,
            &wave_groups,
        );
        collect_non_sink_external_edges(facts, wave_edge_before, &sinks, &mut pending_ext_edges);
        if extracted_count > 0 {
            followed += extracted_count;
            progressed = true;
        }

        rewrite_external_to_project_indexed(
            facts,
            &mut pending_ext_edges,
            &qual_to_id,
            &deferred_callables,
        );
        if !progressed {
            break;
        }
    }

    cache_batch.flush();
    let budget_skipped = skipped_by_budget
        .iter()
        .filter(|q| !qual_to_id.contains_key(*q))
        .count();
    facts.environment.follow_budget_skipped = budget_skipped as u32;
}

fn is_followable_candidate(
    qualname: &str,
    qual_to_id: &BTreeMap<String, FunctionId>,
    follow_targets: &HashMap<String, FollowTarget>,
    sinks: &BuiltinSinkTable,
) -> bool {
    follow_targets.contains_key(qualname)
        && !qual_to_id.contains_key(qualname)
        && !is_async_counterpart(qualname)
        && sinks.lookup(qualname).is_none()
}

fn group_uncached_by_file(
    quals: impl IntoIterator<Item = String>,
    qual_to_id: &BTreeMap<String, FunctionId>,
    follow_targets: &HashMap<String, FollowTarget>,
) -> Vec<Vec<(String, FollowTarget)>> {
    let mut file_order: Vec<SystemPathBuf> = Vec::new();
    let mut by_file: HashMap<SystemPathBuf, Vec<(String, FollowTarget)>> = HashMap::new();
    let mut seen_quals: BTreeSet<String> = BTreeSet::new();
    for q in quals {
        if qual_to_id.contains_key(&q) || !seen_quals.insert(q.clone()) {
            continue;
        }
        let Some(target) = follow_targets.get(&q).cloned() else {
            continue;
        };
        let path = target.path.clone();
        by_file
            .entry(path.clone())
            .or_insert_with(|| {
                file_order.push(path);
                Vec::new()
            })
            .push((q, target));
    }
    file_order
        .into_iter()
        .filter_map(|p| by_file.remove(&p))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn run_file_groups(
    db: &mut AsyncDoctorDb,
    facts: &mut ProjectFacts,
    def_map: &mut HashMap<DefKey, FunctionId>,
    qual_map: &mut HashMap<(String, String), FunctionId>,
    qual_to_id: &mut BTreeMap<String, FunctionId>,
    id_to_external_key: &mut HashMap<FunctionId, String>,
    follow_targets: &mut HashMap<String, FollowTarget>,
    package_meta: &mut PackageMetaMemo,
    followable_extra_roots: &[PathBuf],
    cache_batch: &mut PackageCacheBatch,
    by_caller: &mut Vec<Vec<usize>>,
    reachable_fns: &mut BTreeSet<FunctionId>,
    uncached_since_reset: &mut usize,
    groups: &[Vec<(String, FollowTarget)>],
) -> usize {
    if groups.is_empty() {
        return 0;
    }

    let mut total_extracted = 0usize;
    for chunk in groups.chunks(FOLLOW_DB_RESET_INTERVAL) {
        if *uncached_since_reset >= FOLLOW_DB_RESET_INTERVAL || should_roll_wave_for_rss() {
            db.clear_parsed_modules_only();
            *db = db.fresh_empty();
            crate::memory::release_freed_memory();
            *uncached_since_reset = 0;
        }
        let base_fn_len = facts.functions.len();
        let indexed: Vec<(usize, IsolatedFollowGroup)> = if chunk.len() == 1 {
            let watchdog = super::timeout::FileWatchdog::start(1);
            let token = watchdog.arm(0, db);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                extract_third_party_file_group_isolated(
                    db,
                    &facts.functions,
                    def_map,
                    qual_map,
                    package_meta,
                    followable_extra_roots,
                    &chunk[0],
                )
            }));
            watchdog.disarm(0);
            let group_rel = chunk[0]
                .first()
                .map(|(_, t)| third_party_module_and_rel(&t.path, followable_extra_roots).1)
                .unwrap_or_else(|| "<third-party>".to_string());
            let res = match outcome {
                Ok(r) => {
                    if token.as_ref().is_some_and(|t| t.is_cancelled()) {
                        *db = db.clone();
                    }
                    r
                }
                Err(payload) if super::timeout::is_salsa_cancelled(&payload) => {
                    *db = db.clone();
                    IsolatedFollowGroup::skipped(
                        &group_rel,
                        &format!("type inference timed out after {}ms", watchdog.timeout_ms()),
                    )
                }
                Err(payload) => {
                    *db = db.fresh_empty();
                    IsolatedFollowGroup::skipped(
                        &group_rel,
                        &super::panic_util::panic_message(&payload),
                    )
                }
            };
            drop(watchdog);
            vec![(0, res)]
        } else {
            let nthreads = pass_thread_count(chunk.len());
            let watchdog = super::timeout::FileWatchdog::start(nthreads);
            let watchdog_ref = &watchdog;
            let queue =
                std::sync::Mutex::new((0..chunk.len()).collect::<std::collections::VecDeque<_>>());
            let mut out_indexed: Vec<(usize, IsolatedFollowGroup)> =
                Vec::with_capacity(chunk.len());
            let db_ref = &*db;
            let base_functions = &facts.functions;
            let base_def_map = &*def_map;
            let base_qual_map = &*qual_map;
            let pkg_meta_ref = &*package_meta;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(nthreads);
                let queue_ref = &queue;
                for slot in 0..nthreads {
                    let mut worker_db = db_ref.clone();
                    handles.push(scope.spawn(move || {
                        let mut out = Vec::new();
                        loop {
                            let Some(i) = queue_ref.lock().unwrap().pop_front() else {
                                break;
                            };
                            let token = watchdog_ref.arm(slot, &worker_db);
                            let outcome =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    extract_third_party_file_group_isolated(
                                        &worker_db,
                                        base_functions,
                                        base_def_map,
                                        base_qual_map,
                                        pkg_meta_ref,
                                        followable_extra_roots,
                                        &chunk[i],
                                    )
                                }));
                            watchdog_ref.disarm(slot);
                            let group_rel = chunk[i]
                                .first()
                                .map(|(_, t)| {
                                    third_party_module_and_rel(&t.path, followable_extra_roots).1
                                })
                                .unwrap_or_else(|| "<third-party>".to_string());
                            let res = match outcome {
                                Ok(r) => {
                                    if token.as_ref().is_some_and(|t| t.is_cancelled()) {
                                        worker_db = worker_db.clone();
                                    }
                                    r
                                }
                                Err(payload) if super::timeout::is_salsa_cancelled(&payload) => {
                                    worker_db = worker_db.clone();
                                    IsolatedFollowGroup::skipped(
                                        &group_rel,
                                        &format!(
                                            "type inference timed out after {}ms",
                                            watchdog_ref.timeout_ms()
                                        ),
                                    )
                                }
                                Err(payload) => {
                                    worker_db = worker_db.fresh_empty();
                                    IsolatedFollowGroup::skipped(
                                        &group_rel,
                                        &super::panic_util::panic_message(&payload),
                                    )
                                }
                            };
                            out.push((i, res));
                        }
                        drop(worker_db);
                        out
                    }));
                }
                for h in handles {
                    out_indexed.extend(h.join().expect("follow worker"));
                }
            });
            drop(watchdog);
            out_indexed.sort_by_key(|(i, _)| *i);
            out_indexed
        };

        for (_, group_out) in indexed {
            if let Some(reason) = group_out.skip_reason {
                facts.complete = false;
                facts.skipped.push(reason);
                continue;
            }
            #[cfg(test)]
            if group_out.parsed_file {
                extract_fn::record_third_party_file_parse();
            }
            let group_edge_before = facts.edges.len();
            let merged_items = merge_isolated_follow_group(
                facts,
                def_map,
                qual_map,
                qual_to_id,
                id_to_external_key,
                follow_targets,
                base_fn_len,
                group_out,
            );
            if merged_items.is_empty() {
                continue;
            }
            extend_edges_by_caller(facts, by_caller, group_edge_before);
            for item in merged_items {
                reachable_fns.insert(item.id);
                total_extracted += 1;
                if item.newly_extracted {
                    *uncached_since_reset += 1;
                }
                upsert_cached_follow_item(
                    facts,
                    &item,
                    id_to_external_key,
                    follow_targets,
                    cache_batch,
                );
            }
        }
    }
    total_extracted
}
