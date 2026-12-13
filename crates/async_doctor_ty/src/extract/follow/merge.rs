//! Deterministic merge and edge-rewriting helpers for third-party follow waves.

use std::collections::{BTreeMap, HashMap};

use async_doctor_core::{CalleeRef, DecoratorRef, FunctionId, ProjectFacts, SinkTable};
use async_doctor_rules::BuiltinSinkTable;

use crate::sitepkgs::{DeferredCallablePatch, FollowTarget, PackageCacheBatch};

use super::super::ctx::DefKey;
use super::extract_fn::{ExtractedGroupFn, IsolatedFollowGroup};

pub(super) fn upsert_cached_follow_item(
    facts: &ProjectFacts,
    item: &ExtractedGroupFn,
    id_to_external_key: &HashMap<FunctionId, String>,
    follow_targets: &HashMap<String, FollowTarget>,
    cache_batch: &mut PackageCacheBatch,
) {
    if let (Some(pn), Some(pv), Some(pfp)) = (
        facts.functions[item.id.index()].package_name.clone(),
        facts.functions[item.id.index()].package_version.clone(),
        item.target.package_fingerprint.clone(),
    ) {
        let edges_slice = match item.edge_range {
            Some((start, end)) => &facts.edges[start..end],
            None => &facts.edges[..],
        };
        let helpers: Vec<_> = item
            .helper_defs
            .iter()
            .map(|&(hid, hstart)| {
                (
                    &facts.functions[hid.index()],
                    hstart,
                    decorator_quals_for(facts, hid),
                    offload_wrapper_quals_for(facts, hid),
                )
            })
            .collect();
        cache_batch.upsert_function_with_helpers(
            &pn,
            &pv,
            &pfp,
            &item.qualname,
            item.target.name_start,
            &facts.functions[item.id.index()],
            edges_slice,
            id_to_external_key,
            follow_targets,
            decorator_quals_for(facts, item.id),
            offload_wrapper_quals_for(facts, item.id),
            &helpers,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_isolated_follow_group(
    facts: &mut ProjectFacts,
    def_map: &mut HashMap<DefKey, FunctionId>,
    qual_map: &mut HashMap<(String, String), FunctionId>,
    qual_to_id: &mut BTreeMap<String, FunctionId>,
    id_to_external_key: &mut HashMap<FunctionId, String>,
    follow_targets: &mut HashMap<String, FollowTarget>,
    base_fn_len: usize,
    group: IsolatedFollowGroup,
) -> Vec<ExtractedGroupFn> {
    let mut remap: HashMap<FunctionId, FunctionId> = HashMap::new();
    for (i, mut f) in group.new_functions.into_iter().enumerate() {
        let provisional = FunctionId((base_fn_len + i) as u32);
        let new_id = FunctionId(facts.functions.len() as u32);
        remap.insert(provisional, new_id);
        f.id = new_id;
        qual_map.insert((f.module.clone(), f.qualname.clone()), new_id);
        facts.functions.push(f);
    }
    for (key, local_idx) in group.new_def_keys {
        let provisional = FunctionId((base_fn_len + local_idx) as u32);
        if let Some(&new_id) = remap.get(&provisional) {
            def_map.insert(key, new_id);
        }
    }
    for (key, existing_id) in group.alias_def_keys {
        def_map.insert(key, existing_id);
    }
    let remap_ref = |r: DecoratorRef| match r {
        DecoratorRef::Function(id) => DecoratorRef::Function(remap.get(&id).copied().unwrap_or(id)),
        other => other,
    };
    for (fid, refs) in group.decorator_refs {
        let fid = remap.get(&fid).copied().unwrap_or(fid);
        facts
            .decorator_refs
            .entry(fid)
            .or_default()
            .extend(refs.into_iter().map(remap_ref));
    }
    for (fid, refs) in group.offload_wrapper_refs {
        let fid = remap.get(&fid).copied().unwrap_or(fid);
        facts
            .offload_wrapper_refs
            .entry(fid)
            .or_default()
            .extend(refs.into_iter().map(remap_ref));
    }
    for fid in group.base_offload_wrappers {
        if let Some(f) = facts.functions.get_mut(fid.index()) {
            f.is_offload_wrapper = true;
        }
    }
    for (fid, idxs) in group.base_invokes_params {
        if let Some(f) = facts.functions.get_mut(fid.index()) {
            for idx in idxs {
                if !f.invokes_params.contains(&idx) {
                    f.invokes_params.push(idx);
                }
            }
        }
    }
    let edge_offset = facts.edges.len();
    for mut edge in group.edges {
        if let Some(&id) = remap.get(&edge.caller) {
            edge.caller = id;
        }
        if let CalleeRef::Project(id) = &mut edge.callee
            && let Some(&nid) = remap.get(id)
        {
            *id = nid;
        }
        for slot in &mut edge.positional_callables {
            if let Some(id) = slot.as_mut()
                && let Some(&nid) = remap.get(id)
            {
                *id = nid;
            }
        }
        for (_, id) in &mut edge.keyword_callables {
            if let Some(&nid) = remap.get(id) {
                *id = nid;
            }
        }
        if let Some(id) = edge.context_from_caller.as_mut()
            && let Some(&nid) = remap.get(id)
        {
            *id = nid;
        }
        facts.edges.push(edge);
    }
    for (q, t) in group.follow_targets {
        follow_targets.entry(q).or_insert(t);
    }
    facts
        .unresolved_third_party_modules
        .extend(group.unresolved_third_party_modules);
    facts
        .resolved_third_party_modules
        .extend(group.resolved_third_party_modules);

    let mut out = Vec::with_capacity(group.items.len());
    for mut item in group.items {
        let final_id = remap.get(&item.id).copied().unwrap_or(item.id);
        item.id = final_id;
        item.edge_range = item
            .edge_range
            .map(|(s, e)| (s + edge_offset, e + edge_offset));
        for (hid, hstart) in &mut item.helper_defs {
            *hid = remap.get(hid).copied().unwrap_or(*hid);
            let hmod = &facts.functions[hid.index()].module;
            let hkey = format!("{hmod}::__syn_{hstart}");
            qual_to_id.insert(hkey.clone(), *hid);
            id_to_external_key.insert(*hid, hkey);
        }
        qual_to_id.insert(item.qualname.clone(), final_id);
        if item.newly_extracted {
            id_to_external_key.insert(final_id, item.qualname.clone());
        } else {
            id_to_external_key
                .entry(final_id)
                .or_insert_with(|| item.qualname.clone());
        }
        out.push(item);
    }
    out
}

pub(super) fn collect_non_sink_external_edges(
    facts: &ProjectFacts,
    from_edge: usize,
    sinks: &BuiltinSinkTable,
    out: &mut Vec<usize>,
) {
    for (idx, edge) in facts.edges.iter().enumerate().skip(from_edge) {
        if let CalleeRef::External { qualname } = &edge.callee
            && sinks.lookup(qualname).is_none()
        {
            out.push(idx);
        }
    }
}

pub(super) fn rewrite_external_to_project_indexed(
    facts: &mut ProjectFacts,
    pending_ext_edges: &mut Vec<usize>,
    qual_to_id: &BTreeMap<String, FunctionId>,
    deferred_callables: &[DeferredCallablePatch],
) {
    pending_ext_edges.retain(|&idx| {
        let edge = &mut facts.edges[idx];
        let CalleeRef::External { qualname } = &edge.callee else {
            return false;
        };
        if let Some(&id) = qual_to_id.get(qualname) {
            edge.callee = CalleeRef::Project(id);
            false
        } else {
            true
        }
    });
    patch_deferred_callables(facts, qual_to_id, deferred_callables);
}

fn patch_deferred_callables(
    facts: &mut ProjectFacts,
    qual_to_id: &BTreeMap<String, FunctionId>,
    deferred_callables: &[DeferredCallablePatch],
) {
    for patch in deferred_callables {
        let Some(edge) = facts.edges.get_mut(patch.edge_index) else {
            continue;
        };
        for (slot, maybe_q) in edge
            .positional_callables
            .iter_mut()
            .zip(&patch.positional_quals)
        {
            if slot.is_none()
                && let Some(q) = maybe_q
                && let Some(&fid) = qual_to_id.get(q)
            {
                *slot = Some(fid);
            }
        }
        if !patch.keyword_quals.is_empty() {
            edge.keyword_callables = patch
                .keyword_quals
                .iter()
                .filter_map(|(k, q)| qual_to_id.get(q).map(|&id| (k.clone(), id)))
                .collect();
        }
    }
}

fn decorator_quals_for(facts: &ProjectFacts, id: FunctionId) -> Vec<String> {
    refs_to_quals(facts, facts.decorator_refs.get(&id))
}

fn offload_wrapper_quals_for(facts: &ProjectFacts, id: FunctionId) -> Vec<String> {
    refs_to_quals(facts, facts.offload_wrapper_refs.get(&id))
}

fn refs_to_quals(facts: &ProjectFacts, refs: Option<&Vec<DecoratorRef>>) -> Vec<String> {
    refs.map(|refs| {
        refs.iter()
            .map(|r| match r {
                DecoratorRef::External(q) => q.clone(),
                DecoratorRef::Function(dfid) => {
                    let f = &facts.functions[dfid.index()];
                    if f.module.is_empty() {
                        f.qualname.clone()
                    } else {
                        format!("{}.{}", f.module, f.qualname)
                    }
                }
            })
            .collect()
    })
    .unwrap_or_default()
}
