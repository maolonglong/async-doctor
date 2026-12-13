//! Per-scan package-cache batch and warm materialization.

mod materialize;

#[cfg(test)]
pub(crate) use materialize::materialize_cached_functions;
pub(crate) use materialize::{DeferredCallablePatch, materialize_cached_functions_with_deferred};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use async_doctor_core::{CallEdge, CalleeRef, FunctionFact, FunctionId};

use crate::cache::{
    CachedCallee, CachedEdge, CachedFollowTarget, CachedFunction, PackageCache, load_package_cache,
    save_package_cache,
};

use super::FollowTarget;

/// Internal test hook (debug builds only). Set via `Command::env` on child
/// scanners — never documented as user config. Inert when unset; compiled out
/// of the pause paths under `not(debug_assertions)`.
#[cfg(debug_assertions)]
const TEST_CACHE_RACE_ENV: &str = "__AD_TEST_CACHE_RACE";

#[cfg(debug_assertions)]
fn test_cache_race_enabled() -> bool {
    std::env::var_os(TEST_CACHE_RACE_ENV).is_some_and(|v| !v.is_empty())
}

/// After each on-disk package write, pause so a peer can observe a partial set.
#[cfg(debug_assertions)]
fn race_gap_after_package_write() {
    if !test_cache_race_enabled() {
        return;
    }
    std::thread::sleep(std::time::Duration::from_millis(40));
}

/// After a from-disk materialize sees unresolved cross-package probes, wait
/// until those package files exist on disk — but leave sticky misses in place.
/// Widens the miss→materialize window so a peer flush can land mid-check.
#[cfg(debug_assertions)]
pub(super) fn race_hold_sticky_miss_until_peer_files(
    root: &Path,
    unresolved: &[(String, String, String)],
) {
    if !test_cache_race_enabled() || unresolved.is_empty() {
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    for (pn, pv, pfp) in unresolved {
        while std::time::Instant::now() < deadline {
            if load_package_cache(root, pn, pv, pfp).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

#[cfg(not(debug_assertions))]
fn race_gap_after_package_write() {}

#[cfg(not(debug_assertions))]
pub(super) fn race_hold_sticky_miss_until_peer_files(
    _root: &Path,
    _unresolved: &[(String, String, String)],
) {
}

pub(super) fn for_each_edge_target_qual<'a>(edge: &'a CachedEdge, mut f: impl FnMut(&'a str)) {
    if let Some(q) = edge.callee.target_qualname() {
        f(q);
    }
    for q in edge.positional_callable_quals.iter().flatten() {
        f(q);
    }
    for (_, q) in &edge.keyword_callable_quals {
        f(q);
    }
    for q in edge.positional_externals.iter().flatten() {
        f(q);
    }
}

type PackageCacheKey = (String, String, String);

/// Per-scan package-cache index: each on-disk hit is parsed once and reused.
/// Negative probes are sticky for speed, but [`Self::reprobe`] clears a miss
/// when snapshot consistency would otherwise force an extract fallback (a peer
/// may have written the file mid-scan). Flush only packages dirtied by upserts.
pub struct PackageCacheBatch {
    pub(super) root: PathBuf,
    caches: BTreeMap<PackageCacheKey, PackageCache>,
    from_disk: BTreeSet<PackageCacheKey>,
    probed_miss: BTreeSet<PackageCacheKey>,
    dirty: BTreeSet<PackageCacheKey>,
}

impl PackageCacheBatch {
    pub fn new(cache_root: PathBuf) -> Self {
        Self {
            root: cache_root,
            caches: BTreeMap::new(),
            from_disk: BTreeSet::new(),
            probed_miss: BTreeSet::new(),
            dirty: BTreeSet::new(),
        }
    }

    fn key(package: &str, version: &str, fingerprint: &str) -> PackageCacheKey {
        (
            package.to_string(),
            version.to_string(),
            fingerprint.to_string(),
        )
    }

    /// Load this package's on-disk cache into the per-scan index on first probe.
    pub fn ensure_loaded(&mut self, package: &str, version: &str, fingerprint: &str) {
        let key = Self::key(package, version, fingerprint);
        if self.caches.contains_key(&key) || self.probed_miss.contains(&key) {
            return;
        }
        if let Some(cache) = load_package_cache(&self.root, package, version, fingerprint) {
            self.caches.insert(key.clone(), cache);
            self.from_disk.insert(key);
        } else {
            self.probed_miss.insert(key);
        }
    }

    /// Clear a sticky miss and read disk again (peer may have created the file).
    pub fn reprobe(&mut self, package: &str, version: &str, fingerprint: &str) {
        let key = Self::key(package, version, fingerprint);
        if self.caches.contains_key(&key) {
            return;
        }
        self.probed_miss.remove(&key);
        self.ensure_loaded(package, version, fingerprint);
    }

    /// True when a compatible on-disk (or already-loaded) cache exists for this key.
    pub fn has(&self, package: &str, version: &str, fingerprint: &str) -> bool {
        self.caches
            .contains_key(&Self::key(package, version, fingerprint))
    }

    pub fn is_from_disk(&self, package: &str, version: &str, fingerprint: &str) -> bool {
        self.from_disk
            .contains(&Self::key(package, version, fingerprint))
    }

    pub fn get(&self, package: &str, version: &str, fingerprint: &str) -> Option<&PackageCache> {
        self.caches.get(&Self::key(package, version, fingerprint))
    }

    fn cache_mut(&mut self, package: &str, version: &str, fingerprint: &str) -> &mut PackageCache {
        let key = Self::key(package, version, fingerprint);
        self.dirty.insert(key.clone());
        self.probed_miss.remove(&key);
        if !self.caches.contains_key(&key) {
            match load_package_cache(&self.root, package, version, fingerprint) {
                Some(cache) => {
                    self.caches.insert(key.clone(), cache);
                    self.from_disk.insert(key.clone());
                }
                None => {
                    self.caches
                        .insert(key.clone(), PackageCache::new(package, version));
                }
            }
        }
        self.caches.get_mut(&key).expect("cache just inserted")
    }

    /// Record one analyzed third-party function under its External qualname key.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_function(
        &mut self,
        package: &str,
        version: &str,
        fingerprint: &str,
        external_key: &str,
        name_start: u32,
        func: &FunctionFact,
        edges: &[CallEdge],
        id_to_external_key: &HashMap<FunctionId, String>,
        follow_targets: &HashMap<String, FollowTarget>,
        decorator_quals: Vec<String>,
    ) {
        self.upsert_function_with_helpers(
            package,
            version,
            fingerprint,
            external_key,
            name_start,
            func,
            edges,
            id_to_external_key,
            follow_targets,
            decorator_quals,
            Vec::new(),
            &[],
        );
    }

    /// Record one analyzed third-party function along with any synthetic
    /// lambdas / nested defs and forwarded offload-wrapper refs created inside it.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_function_with_helpers(
        &mut self,
        package: &str,
        version: &str,
        fingerprint: &str,
        external_key: &str,
        name_start: u32,
        func: &FunctionFact,
        edges: &[CallEdge],
        id_to_external_key: &HashMap<FunctionId, String>,
        follow_targets: &HashMap<String, FollowTarget>,
        decorator_quals: Vec<String>,
        offload_wrapper_quals: Vec<String>,
        helpers: &[(&FunctionFact, u32, Vec<String>, Vec<String>)],
    ) {
        let cache = self.cache_mut(package, version, fingerprint);
        let mut cached_helpers = Vec::with_capacity(helpers.len());
        for (hfunc, hstart, hdecos, hoffloads) in helpers {
            let hkey = id_to_external_key
                .get(&hfunc.id)
                .cloned()
                .unwrap_or_else(|| format!("{}::__syn_{hstart}", hfunc.module));
            cached_helpers.push(build_cached_fn(
                &hkey,
                *hstart,
                hfunc,
                edges,
                id_to_external_key,
                follow_targets,
                &mut cache.follow_targets,
                hdecos.clone(),
                hoffloads.clone(),
                Vec::new(),
            ));
        }
        let main_fn = build_cached_fn(
            external_key,
            name_start,
            func,
            edges,
            id_to_external_key,
            follow_targets,
            &mut cache.follow_targets,
            decorator_quals,
            offload_wrapper_quals,
            cached_helpers,
        );
        cache.functions.insert(external_key.to_string(), main_fn);
    }

    /// Atomically write every dirty package cache once, unioning any compatible
    /// functions concurrently flushed by a peer scanner before pruning unreferenced
    /// `follow_targets`.
    pub fn flush(&self) {
        if self.dirty.is_empty() {
            return;
        }
        for key in &self.dirty {
            let Some(cache) = self.caches.get(key) else {
                continue;
            };
            let mut to_save = cache.clone();
            if let Some(disk) = load_package_cache(&self.root, &key.0, &key.1, &key.2) {
                for (fk, fv) in disk.functions {
                    to_save.functions.entry(fk).or_insert(fv);
                }
                for (tk, tv) in disk.follow_targets {
                    to_save.follow_targets.entry(tk).or_insert(tv);
                }
            }
            let mut referenced: BTreeSet<String> = BTreeSet::new();
            for f in to_save.functions.values() {
                for e in f
                    .edges
                    .iter()
                    .chain(f.helpers.iter().flat_map(|h| &h.edges))
                {
                    for_each_edge_target_qual(e, |q| {
                        referenced.insert(q.to_string());
                    });
                }
            }
            to_save.follow_targets.retain(|q, _| referenced.contains(q));
            let _ = save_package_cache(&self.root, &to_save, &key.2);
            race_gap_after_package_write();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_cached_fn(
    external_key: &str,
    name_start: u32,
    func: &FunctionFact,
    edges: &[CallEdge],
    id_to_external_key: &HashMap<FunctionId, String>,
    follow_targets: &HashMap<String, FollowTarget>,
    cached_follow_targets: &mut BTreeMap<String, CachedFollowTarget>,
    decorator_quals: Vec<String>,
    offload_wrapper_quals: Vec<String>,
    helpers: Vec<CachedFunction>,
) -> CachedFunction {
    let mut cached_edges: Vec<CachedEdge> = edges
        .iter()
        .filter(|e| e.caller == func.id)
        .map(|e| edge_to_cached(e, id_to_external_key))
        .collect();
    cached_edges.sort_by(|a, b| {
        (a.line, a.occurrence, a.callee.sort_key(), a.text.as_str()).cmp(&(
            b.line,
            b.occurrence,
            b.callee.sort_key(),
            b.text.as_str(),
        ))
    });
    for e in &cached_edges {
        for_each_edge_target_qual(e, |qual| {
            if let Some(t) = follow_targets.get(qual) {
                cached_follow_targets.insert(
                    qual.to_string(),
                    CachedFollowTarget {
                        qualname: t.qualname.clone(),
                        path: t.path.as_str().to_string(),
                        name_start: t.name_start,
                        package_name: t.package_name.clone(),
                        package_version: t.package_version.clone(),
                        package_fingerprint: t.package_fingerprint.clone(),
                    },
                );
            }
        });
    }
    CachedFunction {
        key: external_key.to_string(),
        qualname: func.qualname.clone(),
        module: func.module.clone(),
        file: func.file.clone(),
        name_start,
        line: func.line,
        is_async: func.is_async,
        is_generator: func.is_generator,
        param_names: func.param_names.clone(),
        invokes_params: func.invokes_params.clone(),
        is_offload_wrapper: func.is_offload_wrapper,
        decorator_quals,
        offload_wrapper_quals,
        helpers,
        edges: cached_edges,
    }
}

fn edge_to_cached(e: &CallEdge, id_to_external_key: &HashMap<FunctionId, String>) -> CachedEdge {
    let callee = match &e.callee {
        CalleeRef::External { qualname } => CachedCallee::External {
            qualname: qualname.clone(),
        },
        CalleeRef::Offload(offload) => CachedCallee::Offload { offload: *offload },
        CalleeRef::Unresolved { reason } => CachedCallee::Unresolved {
            reason: reason.clone(),
        },
        CalleeRef::Project(id) => match id_to_external_key.get(id) {
            Some(qualname) => CachedCallee::ThirdParty {
                qualname: qualname.clone(),
            },
            None => CachedCallee::Unresolved {
                reason: format!("unresolved:project:{}", id.0),
            },
        },
        CalleeRef::ParamInvoke { index } => CachedCallee::ParamInvoke { index: *index },
        CalleeRef::AntiPattern(site) => CachedCallee::AntiPattern { site: site.clone() },
    };
    let positional_callable_quals = e
        .positional_callables
        .iter()
        .map(|opt| opt.and_then(|fid| id_to_external_key.get(&fid).cloned()))
        .collect();
    let keyword_callable_quals = e
        .keyword_callables
        .iter()
        .filter_map(|(k, fid)| id_to_external_key.get(fid).cloned().map(|q| (k.clone(), q)))
        .collect();
    CachedEdge {
        callee,
        is_offload_wrapper: e.is_offload_wrapper,
        kind: e.kind,
        file: e.file.clone(),
        line: e.line,
        end_line: e.end_line,
        text: e.text.clone(),
        conditions: e.conditions.clone(),
        occurrence: e.occurrence,
        positional_literals: e.positional_literals.clone(),
        keyword_literals: e.keyword_literals.clone(),
        positional_callable_quals,
        positional_externals: e.positional_externals.clone(),
        positional_constructed_receivers: e.positional_constructed_receivers.clone(),
        keyword_callable_quals,
        param_guards: e.param_guards.clone(),
        is_awaited: e.is_awaited,
        callee_is_coroutine: e.callee_is_coroutine,
        is_eager_offload_arg: e.is_eager_offload_arg,
        is_bound_call: e.is_bound_call,
        constructed_receiver: e.constructed_receiver.clone(),
    }
}
