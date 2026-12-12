//! Parallel and per-file isolated first-party call-resolution (Pass 1 & Pass 2).
//!
//! Salsa `Storage` is `Send + !Sync`, so each worker gets an owned DB clone
//! created on the calling thread, then work-steals file indices from a shared
//! queue (per-file granularity). Shared def/qual tables are read through base
//! overlays so workers and batched serial runs never clone or partially mutate
//! shared tables per file.

mod merge;

pub(crate) use merge::{BaseFnPatch, Pass2FileResult, merge_pass2_results};

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_doctor_core::{FunctionFact, FunctionId, ProjectFacts};
use ruff_db::files::system_path_to_file;
use ruff_db::parsed::parsed_module;
use ruff_db::source::{line_index, source_text};
use ruff_db::system::SystemPathBuf;
use ruff_python_ast::visitor::Visitor;
use ty_python_semantic::SemanticModel;

use crate::db::AsyncDoctorDb;
use crate::sitepkgs::{FollowTarget, PackageMetaMemo};

use super::collector::CallCollector;
use super::constants::collect_module_constants;
use super::ctx::{DefKey, FileCtx, TaskTargets};
use super::functions::{Pass1FileOutcome, collect_functions_standalone};
use super::panic_util::panic_message;
use super::timeout::{FileWatchdog, is_salsa_cancelled};

/// Cap the default Pass-2 and third-party follow worker count. Override via
/// `ASYNC_DOCTOR_THREADS` for benchmarking.
const DEFAULT_MAX_PASS_THREADS: usize = 16;

/// Drain newly read paths and clear `ParsedModule` ASTs every N files per wave
/// so third-party `site-packages` ASTs loaded by `semantic_index` do not accumulate.
pub(crate) const PASS2_WAVE_AST_CLEAR_INTERVAL: usize = 200;

/// Maximum first-party files processed per shared `Arc<Zalsa>` wave in Pass 2.
/// Below this threshold (normal repos and the 400-file `db_resets` guardrail),
/// Pass 2 runs in a single wave with zero intermediate `fresh_empty()` resets
/// unless process RSS exceeds [`DEFAULT_PASS2_RSS_SOFT_LIMIT_BYTES`].
pub(crate) const PASS2_WAVE_FILES: usize = 2500;

/// Checkpoint granularity (files) for incremental result merging and RSS checks.
const PASS2_RSS_CHECK_CHUNK: usize = 500;

/// Soft RSS ceiling (1.4 GiB) that triggers an early coordinated Salsa wave
/// reset + allocator purge between checkpoints on heavy venvs.
const DEFAULT_PASS2_RSS_SOFT_LIMIT_BYTES: u64 = 1_400 * 1024 * 1024;

pub(crate) fn pass_thread_count(work_items: usize) -> usize {
    let cap = std::env::var("ASYNC_DOCTOR_THREADS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_PASS_THREADS);
    std::thread::available_parallelism()
        .map(|n| n.get().min(cap))
        .unwrap_or(1)
        .min(work_items)
        .max(1)
}

fn pass2_rss_soft_limit_bytes() -> Option<u64> {
    match std::env::var("ASYNC_DOCTOR_RSS_LIMIT_MB") {
        Ok(s) => match s.parse::<u64>() {
            Ok(0) => None,
            Ok(mb) => Some(mb.saturating_mul(1024 * 1024)),
            Err(_) => Some(DEFAULT_PASS2_RSS_SOFT_LIMIT_BYTES),
        },
        Err(_) => Some(DEFAULT_PASS2_RSS_SOFT_LIMIT_BYTES),
    }
}

pub(crate) fn should_roll_wave_for_rss() -> bool {
    let Some(limit) = pass2_rss_soft_limit_bytes() else {
        return false;
    };
    crate::memory::current_rss_bytes().is_some_and(|rss| rss >= limit)
}

/// Parse one file in Pass 1 and collect its function definitions via Salsa
/// (used for batched mode and non-UTF-8 / coding-cookie / syntax-error fallback).
pub(crate) fn extract_pass1_one_file(db: &AsyncDoctorDb, spec: &Pass2FileSpec) -> Pass1FileOutcome {
    let file = match system_path_to_file(db, &spec.system_path) {
        Ok(f) => f,
        Err(err) => {
            return Pass1FileOutcome::Skipped(format!("{}: {err}", spec.system_path.as_str()));
        }
    };
    let program = db.program();
    let program_file = program.program_file(db, file);
    let source = source_text(db, file);
    if let Some(err) = source.read_error() {
        return Pass1FileOutcome::Skipped(format!("{}: {err}", spec.rel));
    };
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    if parsed.has_invalid_syntax() {
        let detail = parsed
            .errors()
            .first()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "syntax error".to_string());
        parsed.module().clear();
        return Pass1FileOutcome::Skipped(format!("{}: {detail}", spec.rel));
    }
    let index = line_index(db, file);
    let mut out = collect_functions_standalone(&index, parsed.suite());
    out.mentions_boto = memchr::memmem::find(source.as_str().as_bytes(), b"boto").is_some();
    out.byte_len = source.as_str().len();
    parsed.module().clear();
    Pass1FileOutcome::Ok(out)
}

/// Pure-parser Pass 1 for plain UTF-8 files without BOM or PEP 263 coding cookies
/// (avoids Salsa lock contention and memo allocation during function discovery).
fn extract_pass1_fast_or_salsa(db: &AsyncDoctorDb, spec: &Pass2FileSpec) -> Pass1FileOutcome {
    let Ok(bytes) = std::fs::read(spec.system_path.as_std_path()) else {
        return extract_pass1_one_file(db, spec);
    };
    // Defer BOM, coding cookies, or non-UTF-8 sources to Salsa's decoder.
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) || has_coding_cookie_prefix(&bytes) {
        return extract_pass1_one_file(db, spec);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return extract_pass1_one_file(db, spec);
    };
    let Ok(parsed) = ruff_python_parser::parse_module(text) else {
        return extract_pass1_one_file(db, spec);
    };
    let index = ruff_source_file::LineIndex::from_source_text(text);
    let mut out = collect_functions_standalone(&index, parsed.suite());
    out.mentions_boto = memchr::memmem::find(&bytes, b"boto").is_some();
    out.byte_len = bytes.len();
    Pass1FileOutcome::Ok(out)
}

fn has_coding_cookie_prefix(bytes: &[u8]) -> bool {
    let mut newlines = 0u8;
    let mut end = bytes.len().min(512);
    for (i, &b) in bytes.iter().take(end).enumerate() {
        if b == b'\n' {
            newlines += 1;
            if newlines >= 2 {
                end = i + 1;
                break;
            }
        }
    }
    memchr::memmem::find(&bytes[..end], b"coding").is_some()
}

/// Run Pass 1 in parallel across all available cores without Salsa contention.
pub(crate) fn run_pass1_parallel(
    db: &AsyncDoctorDb,
    files: &[Pass2FileSpec],
) -> Vec<Pass1FileOutcome> {
    if files.is_empty() {
        return Vec::new();
    }
    let nthreads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(files.len())
        .max(1);
    let cursor = AtomicUsize::new(0);
    let mut indexed: Vec<(usize, Pass1FileOutcome)> = Vec::with_capacity(files.len());

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(nthreads);
        let cursor_ref = &cursor;
        for _ in 0..nthreads {
            let worker_db = db.clone();
            handles.push(scope.spawn(move || {
                let mut out = Vec::new();
                loop {
                    let i = cursor_ref.fetch_add(1, Ordering::Relaxed);
                    if i >= files.len() {
                        break;
                    }
                    let outcome = extract_pass1_fast_or_salsa(&worker_db, &files[i]);
                    out.push((i, outcome));
                }
                out
            }));
        }
        for h in handles {
            indexed.extend(h.join().expect("pass1 worker"));
        }
    });

    indexed.sort_by_key(|(i, _)| *i);
    indexed.into_iter().map(|(_, o)| o).collect()
}

/// Inputs shared read-only across Pass-2 workers and batched serial chunks.
pub(crate) struct Pass2Shared<'a> {
    pub functions: &'a [FunctionFact],
    pub def_map: &'a HashMap<DefKey, FunctionId>,
    pub qual_map: &'a HashMap<(String, String), FunctionId>,
    pub first_party_heads: &'a rustc_hash::FxHashSet<String>,
    pub first_party_modules: &'a rustc_hash::FxHashSet<String>,
    pub property_defs: &'a HashSet<FunctionId>,
    pub property_names: &'a rustc_hash::FxHashSet<String>,
    pub project_has_boto: bool,
    pub followable_extra_roots: &'a [PathBuf],
    pub package_meta: &'a PackageMetaMemo,
}

pub(crate) struct Pass2FileSpec {
    pub system_path: SystemPathBuf,
    pub rel: String,
    pub module: String,
    pub byte_len: usize,
}

/// Schedule nearby files together and merge fixed batches independently of Salsa resets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_pass2_parallel_merging(
    base_db: &mut AsyncDoctorDb,
    files: &[Pass2FileSpec],
    facts: &mut ProjectFacts,
    def_map: &mut HashMap<DefKey, FunctionId>,
    qual_map: &mut HashMap<(String, String), FunctionId>,
    first_party_heads: &rustc_hash::FxHashSet<String>,
    first_party_modules: &rustc_hash::FxHashSet<String>,
    property_defs: &HashSet<FunctionId>,
    property_names: &rustc_hash::FxHashSet<String>,
    project_has_boto: bool,
    followable_extra_roots: &[PathBuf],
    package_meta: &PackageMetaMemo,
    follow_targets: &mut HashMap<String, FollowTarget>,
    task_targets: &mut TaskTargets,
    progress: crate::scan::Progress<'_>,
) {
    if files.is_empty() {
        *base_db = base_db.fresh_empty();
        crate::memory::release_freed_memory();
        return;
    }
    progress(crate::ScanProgress::ResolvingCalls { total: files.len() });
    let nthreads = pass_thread_count(files.len());

    // The catalog is in path order. Bound largest-first scheduling to a wave-sized
    // window so unrelated heavy modules from across the project do not all load at once.
    let mut schedule: Vec<usize> = (0..files.len()).collect();
    for window in schedule.chunks_mut(PASS2_WAVE_FILES) {
        window.sort_unstable_by_key(|&i| (std::cmp::Reverse(files[i].byte_len), i));
    }

    let mut wave_files = 0;
    let mut batches = schedule.chunks(PASS2_RSS_CHECK_CHUNK);
    while let Some(batch) = batches.next() {
        let base_fn_len = facts.functions.len();
        let cursor = AtomicUsize::new(0);
        let completed = AtomicUsize::new(wave_files);

        let batch_results = {
            let shared = Pass2Shared {
                functions: &facts.functions,
                def_map,
                qual_map,
                first_party_heads,
                first_party_modules,
                property_defs,
                property_names,
                project_has_boto,
                followable_extra_roots,
                package_meta,
            };
            let cursor_ref = &cursor;
            let completed_ref = &completed;
            let shared_ref = &shared;
            let mut indexed: Vec<(usize, Pass2FileResult)> = Vec::with_capacity(batch.len());

            let worker_count = nthreads.min(batch.len());
            let watchdog = FileWatchdog::start(worker_count);
            let watchdog_ref = &watchdog;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(worker_count);
                for slot in 0..worker_count {
                    let mut worker_db = base_db.clone();
                    handles.push(scope.spawn(move || {
                        let mut out = Vec::new();
                        loop {
                            let pos = cursor_ref.fetch_add(1, Ordering::Relaxed);
                            let Some(&file_idx) = batch.get(pos) else {
                                break;
                            };
                            let token = watchdog_ref.arm(slot, &worker_db);
                            let outcome = catch_unwind(AssertUnwindSafe(|| {
                                extract_one_file(&worker_db, &files[file_idx], shared_ref)
                            }));
                            watchdog_ref.disarm(slot);
                            let result = match outcome {
                                Ok(r) => {
                                    if token.as_ref().is_some_and(|t| t.is_cancelled()) {
                                        worker_db = worker_db.clone();
                                    }
                                    r
                                }
                                Err(payload) if is_salsa_cancelled(&payload) => {
                                    worker_db = worker_db.clone();
                                    Pass2FileResult::skipped(
                                        &files[file_idx].rel,
                                        &format!(
                                            "type inference timed out after {}ms",
                                            watchdog_ref.timeout_ms()
                                        ),
                                    )
                                }
                                Err(payload) => {
                                    worker_db = worker_db.fresh_empty();
                                    Pass2FileResult::skipped(
                                        &files[file_idx].rel,
                                        &panic_message(&payload),
                                    )
                                }
                            };
                            out.push((file_idx, result));
                            progress(crate::ScanProgress::FileProcessed);
                            let done = completed_ref.fetch_add(1, Ordering::Relaxed) + 1;
                            if done.is_multiple_of(PASS2_WAVE_AST_CLEAR_INTERVAL) {
                                worker_db.clear_parsed_modules_only();
                            }
                        }
                        out
                    }));
                }
                for h in handles {
                    indexed.extend(h.join().expect("pass2 wave worker"));
                }
            });
            drop(watchdog);
            // Follow targets use first-writer precedence. Keep merge order independent
            // of worker completion and the RSS-triggered lifetime of the Salsa DB.
            indexed.sort_unstable_by_key(|(i, _)| *i);
            indexed.into_iter().map(|(_, result)| result).collect()
        };
        merge_pass2_results(
            facts,
            def_map,
            qual_map,
            follow_targets,
            task_targets,
            base_fn_len,
            batch_results,
        );
        wave_files += batch.len();
        if batches.len() > 0 && (wave_files >= PASS2_WAVE_FILES || should_roll_wave_for_rss()) {
            wave_files = 0;
            base_db.clear_parsed_modules_only();
            *base_db = base_db.fresh_empty();
            crate::memory::release_freed_memory();
        }
    }

    base_db.clear_parsed_modules_only();
    if follow_targets.is_empty() || should_roll_wave_for_rss() {
        *base_db = base_db.fresh_empty();
        crate::memory::release_freed_memory();
    }
}

/// Test/debug-only: panic when analysing a magic filename or when
/// `ASYNC_DOCTOR_TEST_PANIC_FILE` matches the relative path.
fn maybe_test_panic(rel: &str) {
    #[cfg(any(test, debug_assertions))]
    {
        const MAGIC: &str = "__async_doctor_panic__.py";
        let env_hit = std::env::var("ASYNC_DOCTOR_TEST_PANIC_FILE")
            .ok()
            .filter(|v| !v.is_empty())
            .is_some_and(|v| rel == v || rel.ends_with(&v));
        if env_hit || rel.ends_with(MAGIC) || rel == MAGIC {
            panic!("async-doctor test panic hook");
        }
    }
    let _ = rel;
}

pub(crate) fn extract_one_file(
    db: &AsyncDoctorDb,
    spec: &Pass2FileSpec,
    shared: &Pass2Shared,
) -> Pass2FileResult {
    maybe_test_panic(&spec.rel);
    let base_len = shared.functions.len();

    let file = match system_path_to_file(db, &spec.system_path) {
        Ok(f) => f,
        Err(_) => return Pass2FileResult::empty(),
    };
    let program = db.program();
    let program_file = program.program_file(db, file);
    let source = source_text(db, file);
    if let Some(err) = source.read_error() {
        return Pass2FileResult::skipped(&spec.rel, &err.to_string());
    }
    let index = line_index(db, file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    if parsed.has_invalid_syntax() {
        return Pass2FileResult::empty();
    }

    let mut facts = ProjectFacts {
        functions: Vec::with_capacity(8),
        complete: true,
        ..ProjectFacts::default()
    };
    let mut def_map: HashMap<DefKey, FunctionId> = HashMap::new();
    let mut qual_map: HashMap<(String, String), FunctionId> = HashMap::new();
    let mut follow_targets: HashMap<String, FollowTarget> = HashMap::new();
    let mut task_targets = TaskTargets::default();
    let mut package_meta = shared.package_meta.fork();

    let model = SemanticModel::new(db, program_file);
    let ctx = FileCtx {
        db,
        program_file,
        file,
        rel: spec.rel.clone(),
        module: spec.module.clone(),
        source,
        index,
    };
    let module_constants = collect_module_constants(parsed.suite());
    let collector_index = super::collector::CollectorProjectIndex {
        functions_base: Some(shared.functions),
        first_party_only_defs: true,
        def_map_base: Some(shared.def_map),
        qual_map_base: Some(shared.qual_map),
        property_names: Some(shared.property_names),
        project_has_boto: shared.project_has_boto,
        property_defs: shared.property_defs,
        followable_extra_roots: shared.followable_extra_roots,
        record_unresolved_imports: true,
        module_constants: &module_constants,
        first_party_heads: Some(shared.first_party_heads),
        first_party_modules: Some(shared.first_party_modules),
    };
    let mut visitor = CallCollector::new(
        &ctx,
        &model,
        collector_index,
        super::collector::CollectorOutputs {
            facts: &mut facts,
            def_map: &mut def_map,
            qual_map: &mut qual_map,
            task_targets: &mut task_targets,
            follow_targets: &mut follow_targets,
            package_meta: &mut package_meta,
        },
    );
    let limited_inference_file = visitor
        .guard_union_loops(parsed.suite())
        .then(|| spec.rel.clone());
    super::collector::loop_guards::collect_idle_loop_helpers(
        parsed.suite(),
        &mut visitor.idle_loop_helpers,
    );
    for stmt in parsed.suite() {
        visitor.visit_stmt(stmt);
    }

    let mut modified_base_ids: Vec<FunctionId> = visitor
        .base_offload_wrappers
        .iter()
        .chain(visitor.base_invokes_params.keys())
        .copied()
        .collect();
    modified_base_ids.sort_by_key(|id| id.0);
    modified_base_ids.dedup();
    let mut base_patches = Vec::with_capacity(modified_base_ids.len());
    for id in modified_base_ids {
        let base = &shared.functions[id.index()];
        let is_offload_wrapper =
            base.is_offload_wrapper || visitor.base_offload_wrappers.contains(&id);
        let invokes_params = visitor
            .base_invokes_params
            .remove(&id)
            .unwrap_or_else(|| base.invokes_params.clone());
        base_patches.push(BaseFnPatch {
            id,
            is_offload_wrapper,
            invokes_params,
        });
    }
    let route_ids = visitor.base_route_ids;
    let sync_route_ids = visitor.base_sync_route_ids;

    let new_functions = facts.functions;
    let mut new_def_keys = Vec::with_capacity(def_map.len());
    for (key, id) in &def_map {
        let idx = id.0 as usize;
        if idx >= base_len {
            new_def_keys.push((key.clone(), idx - base_len));
        }
    }

    parsed.module().clear();

    Pass2FileResult {
        new_functions,
        new_def_keys,
        edges: facts.edges,
        follow_targets,
        task_target_ids: task_targets.0,
        route_ids,
        sync_route_ids,
        base_patches,
        unresolved_imports: facts.unresolved_imports,
        unresolved_third_party_modules: facts.unresolved_third_party_modules,
        resolved_third_party_modules: facts.resolved_third_party_modules,
        decorator_refs: facts.decorator_refs,
        offload_wrapper_refs: facts.offload_wrapper_refs,
        limited_inference_file,
        skip_reason: None,
    }
}
