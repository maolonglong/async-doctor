//! Orchestrate multi-pass extraction over first-party Python files.
//!
//! `ASYNC_DOCTOR_PASS2_BATCH` controls salsa resets during pass 2:
//! - unset / `0` (default): parallel per-file salsa clones with work-stealing;
//!   one shared `Storage` per worker for the whole pass (no periodic rebuilds)
//! - `locality`: reset between top-level package groups (lower peak RSS, slower)
//! - `N>0`: reset every N files (lower peak RSS, slower cold)

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use async_doctor_core::{CalleeRef, EntryLabel, FunctionId, ProjectFacts};
use ruff_db::system::{SystemPath, SystemPathBuf};

use crate::db::AsyncDoctorDb;
use crate::sitepkgs::{FollowTarget, PackageMetaMemo};

use super::ctx::{DefKey, TaskTargets};
use super::follow::follow_third_party;
use super::functions::{Pass1FileOutcome, merge_pass1_file_data};
use super::panic_util::panic_message;
use super::pass2::{
    PASS2_WAVE_AST_CLEAR_INTERVAL, Pass2FileResult, Pass2FileSpec, Pass2Shared, extract_one_file,
    extract_pass1_one_file, merge_pass2_results, run_pass1_parallel, run_pass2_parallel_merging,
};
use super::path::{module_name_from_relative, relative_display};
use super::timeout::{FileWatchdog, is_salsa_cancelled};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass2BatchMode {
    None,
    Fixed(usize),
    Locality,
}

fn pass2_batch_mode() -> Pass2BatchMode {
    match std::env::var("ASYNC_DOCTOR_PASS2_BATCH") {
        Ok(s) if s.eq_ignore_ascii_case("locality") => Pass2BatchMode::Locality,
        Ok(s) => s
            .parse::<usize>()
            .ok()
            .map(|n| {
                if n == 0 {
                    Pass2BatchMode::None
                } else {
                    Pass2BatchMode::Fixed(n)
                }
            })
            .unwrap_or(Pass2BatchMode::None),
        Err(_) => Pass2BatchMode::None,
    }
}

struct FileRef {
    system_path: SystemPathBuf,
    rel: String,
    module: String,
}

pub(crate) fn extract_files_with_drop(
    project_root: &SystemPath,
    files: Vec<PathBuf>,
    python: Option<&Path>,
    cache_dir: Option<&Path>,
    follow_budget: usize,
) -> anyhow::Result<(ProjectFacts, Option<std::thread::JoinHandle<()>>)> {
    let mut facts = ProjectFacts {
        complete: true,
        ..ProjectFacts::default()
    };

    let mut catalog: Vec<FileRef> = Vec::with_capacity(files.len());
    for path in files {
        let system_path = match SystemPathBuf::from_path_buf(path) {
            Ok(p) => p,
            Err(p) => {
                facts.complete = false;
                facts
                    .skipped
                    .push(format!("{}: path is not valid UTF-8", p.display()));
                continue;
            }
        };
        if crate::cache::path_str_is_third_party_python(system_path.as_str()) {
            continue;
        }
        let rel = relative_display(project_root, &system_path);
        let module = module_name_from_relative(&rel);
        catalog.push(FileRef {
            system_path,
            rel,
            module,
        });
    }
    catalog.sort_by(|a, b| a.rel.cmp(&b.rel));

    let mut def_map: HashMap<DefKey, FunctionId> = HashMap::new();
    let mut qual_map: HashMap<(String, String), FunctionId> = HashMap::new();
    let mut property_defs: HashSet<FunctionId> = HashSet::new();

    let mut timing = crate::timing::PhaseTiming::from_env();
    let t_open = std::time::Instant::now();
    let sys_python = python
        .map(crate::env_discovery::absolute_python_path)
        .transpose()?;
    let mut db = AsyncDoctorDb::open(project_root, sys_python.as_deref())?;
    timing.span("extract.db_open", t_open);
    facts.environment = db.scan_environment().clone();
    let mut package_meta = PackageMetaMemo::for_site_packages(&facts.environment.site_packages);
    let followable_extra_roots: Vec<PathBuf> = db
        .followable_extra_roots()
        .iter()
        .map(|p| PathBuf::from(p.as_str()))
        .collect();
    let first_party_heads =
        build_first_party_heads(project_root.as_std_path(), db.extra_src_roots());
    let first_party_modules = build_first_party_modules(&catalog);

    let batch_mode = pass2_batch_mode();
    let mut task_targets = TaskTargets::default();
    let mut follow_targets: HashMap<String, FollowTarget> = HashMap::new();
    let mut project_has_boto = site_packages_has_boto(&facts.environment.site_packages);

    if matches!(batch_mode, Pass2BatchMode::None) {
        let t_p1 = std::time::Instant::now();
        let pass1_specs: Vec<Pass2FileSpec> = catalog
            .iter()
            .map(|e| Pass2FileSpec {
                system_path: e.system_path.clone(),
                rel: e.rel.clone(),
                module: e.module.clone(),
                byte_len: 0,
            })
            .collect();
        let outcomes = run_pass1_parallel(&db, &pass1_specs);
        let mut kept_specs: Vec<Pass2FileSpec> = Vec::with_capacity(pass1_specs.len());
        for (mut spec, outcome) in pass1_specs.into_iter().zip(outcomes) {
            match outcome {
                Pass1FileOutcome::Skipped(msg) => {
                    facts.complete = false;
                    facts.skipped.push(msg);
                }
                Pass1FileOutcome::Ok(data) => {
                    if data.mentions_boto {
                        project_has_boto = true;
                    }
                    spec.byte_len = data.byte_len;
                    merge_pass1_file_data(
                        &spec.rel,
                        &spec.module,
                        data,
                        &mut facts,
                        &mut def_map,
                        &mut qual_map,
                        &mut property_defs,
                    );
                    kept_specs.push(spec);
                }
            }
        }
        timing.span("extract.pass1", t_p1);

        let t_p2 = std::time::Instant::now();
        if !kept_specs.is_empty() {
            let property_names = build_property_names(&facts.functions, &property_defs);
            run_pass2_parallel_merging(
                &mut db,
                &kept_specs,
                &mut facts,
                &mut def_map,
                &mut qual_map,
                &first_party_heads,
                &first_party_modules,
                &property_defs,
                &property_names,
                project_has_boto,
                &followable_extra_roots,
                &package_meta,
                &mut follow_targets,
                &mut task_targets,
            );
        } else {
            db = db.fresh_empty();
            crate::memory::release_freed_memory();
        }
        timing.span("extract.pass2", t_p2);
    } else {
        // Batched / locality mode: sequential Pass 1 + batched Pass 2.
        const PASS1_RESET_INTERVAL: usize = 512;
        let mut kept: Vec<FileRef> = Vec::with_capacity(catalog.len());
        let mut since_reset = 0usize;
        for entry in catalog {
            if since_reset >= PASS1_RESET_INTERVAL {
                db = db.fresh_empty();
                since_reset = 0;
            }
            let spec = Pass2FileSpec {
                system_path: entry.system_path.clone(),
                rel: entry.rel.clone(),
                module: entry.module.clone(),
                byte_len: 0,
            };
            match extract_pass1_one_file(&db, &spec) {
                Pass1FileOutcome::Skipped(msg) => {
                    facts.complete = false;
                    facts.skipped.push(msg);
                }
                Pass1FileOutcome::Ok(data) => {
                    if data.mentions_boto {
                        project_has_boto = true;
                    }
                    merge_pass1_file_data(
                        &entry.rel,
                        &entry.module,
                        data,
                        &mut facts,
                        &mut def_map,
                        &mut qual_map,
                        &mut property_defs,
                    );
                    kept.push(entry);
                    since_reset += 1;
                }
            }
        }
        db = db.fresh_empty();

        let property_names = build_property_names(&facts.functions, &property_defs);
        let entries: Vec<&FileRef> = kept.iter().collect();
        run_pass2_batched(
            &mut db,
            &entries,
            batch_mode,
            &mut facts,
            &mut def_map,
            &mut qual_map,
            &first_party_heads,
            &first_party_modules,
            &property_defs,
            &property_names,
            project_has_boto,
            &mut task_targets,
            &mut follow_targets,
            &mut package_meta,
            &followable_extra_roots,
        );
        db = db.fresh_empty();
    }

    for &fid in &task_targets.0 {
        let f = &mut facts.functions[fid.index()];
        if f.label == EntryLabel::Other {
            f.label = EntryLabel::Task;
        }
    }

    // Overlap twin symbol discovery with `follow_third_party` (pure filesystem
    // inspection; independent of `db` and `facts`).
    let twin_root = project_root.as_std_path().to_path_buf();
    let twin_python = python.map(Path::to_path_buf);
    let twins_handle = std::thread::spawn(move || {
        crate::twin_resolve::collect_resolved_twin_symbols_with_python(
            &twin_root,
            twin_python.as_deref(),
        )
    });

    let t_follow = std::time::Instant::now();
    follow_third_party(
        &mut db,
        &mut facts,
        &mut def_map,
        &mut qual_map,
        &mut follow_targets,
        &mut package_meta,
        &followable_extra_roots,
        cache_dir,
        follow_budget,
    );
    timing.span("extract.follow", t_follow);
    let t_tail = std::time::Instant::now();
    let drop_db = std::thread::spawn(move || {
        drop(db);
    });

    facts.resolved_symbols = twins_handle.join().expect("twin symbol discovery worker");
    timing.span("extract.twins", t_tail);
    let t_stab = std::time::Instant::now();
    stabilize_facts(&mut facts);
    timing.span("extract.stabilize", t_stab);
    timing.finish("extract_detail");
    Ok((facts, Some(drop_db)))
}

pub(crate) fn extract_files(
    project_root: &SystemPath,
    files: Vec<PathBuf>,
    python: Option<&Path>,
    cache_dir: Option<&Path>,
    follow_budget: usize,
) -> anyhow::Result<ProjectFacts> {
    let (facts, drop_db) =
        extract_files_with_drop(project_root, files, python, cache_dir, follow_budget)?;
    if let Some(h) = drop_db {
        let _ = h.join();
    }
    Ok(facts)
}

fn build_first_party_heads(
    project: &Path,
    extra_src_roots: &[SystemPathBuf],
) -> rustc_hash::FxHashSet<String> {
    let mut heads = rustc_hash::FxHashSet::default();
    let mut collect_dir = |dir: &Path| {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for ent in entries.flatten() {
                let fname = ent.file_name();
                let Some(name) = fname.to_str() else {
                    continue;
                };
                if let Some(stem) = name.strip_suffix(".py") {
                    if !stem.is_empty()
                        && ent
                            .file_type()
                            .is_ok_and(|ft| ft.is_file() || ft.is_symlink())
                    {
                        heads.insert(stem.to_string());
                    }
                } else if ent.path().is_dir() {
                    heads.insert(name.to_string());
                }
            }
        }
    };
    collect_dir(project);
    let src_dir = project.join("src");
    if src_dir.is_dir() {
        collect_dir(&src_dir);
    }
    for root in extra_src_roots {
        collect_dir(Path::new(root.as_str()));
    }
    if project.join("__init__.py").is_file()
        && let Some(name) = project.file_name().and_then(|s| s.to_str())
    {
        heads.insert(name.to_string());
    }
    heads
}

fn build_first_party_modules(catalog: &[FileRef]) -> rustc_hash::FxHashSet<String> {
    let mut mods = rustc_hash::FxHashSet::default();
    for entry in catalog {
        if entry.module.is_empty() {
            continue;
        }
        mods.insert(entry.module.clone());
        let mut cur = entry.module.as_str();
        while let Some((parent, _)) = cur.rsplit_once('.') {
            if !mods.insert(parent.to_string()) {
                break;
            }
            cur = parent;
        }
    }
    mods
}

fn build_property_names(
    functions: &[async_doctor_core::FunctionFact],
    property_defs: &HashSet<FunctionId>,
) -> rustc_hash::FxHashSet<String> {
    property_defs
        .iter()
        .filter_map(|fid| functions.get(fid.index()))
        .map(|f| {
            f.qualname
                .rsplit('.')
                .next()
                .unwrap_or(f.qualname.as_str())
                .to_string()
        })
        .collect()
}

fn site_packages_has_boto(site_packages: &[String]) -> bool {
    site_packages.iter().any(|sp| {
        std::fs::read_dir(sp).ok().is_some_and(|entries| {
            entries.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.contains("boto") || n.contains("Boto"))
            })
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn run_pass2_batched(
    db: &mut AsyncDoctorDb,
    entries: &[&FileRef],
    batch_mode: Pass2BatchMode,
    facts: &mut ProjectFacts,
    def_map: &mut HashMap<DefKey, FunctionId>,
    qual_map: &mut HashMap<(String, String), FunctionId>,
    first_party_heads: &rustc_hash::FxHashSet<String>,
    first_party_modules: &rustc_hash::FxHashSet<String>,
    property_defs: &HashSet<FunctionId>,
    property_names: &rustc_hash::FxHashSet<String>,
    project_has_boto: bool,
    task_targets: &mut TaskTargets,
    follow_targets: &mut HashMap<String, FollowTarget>,
    package_meta: &mut PackageMetaMemo,
    followable_extra_roots: &[PathBuf],
) {
    if entries.is_empty() {
        return;
    }
    let chunks = pass2_chunks(entries, batch_mode);
    if matches!(
        batch_mode,
        Pass2BatchMode::Fixed(_) | Pass2BatchMode::Locality
    ) {
        *db = db.fresh_empty();
    }
    let base_fn_len = facts.functions.len();
    let results = {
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
        let watchdog = FileWatchdog::start(1);
        let mut out = Vec::with_capacity(entries.len());
        for (batch_idx, chunk) in chunks.iter().enumerate() {
            if batch_idx > 0 {
                db.clear_parsed_modules_only();
                *db = db.fresh_empty();
            }
            for (in_chunk, entry) in chunk.iter().enumerate() {
                let spec = Pass2FileSpec {
                    system_path: entry.system_path.clone(),
                    rel: entry.rel.clone(),
                    module: entry.module.clone(),
                    byte_len: 0,
                };
                let token = watchdog.arm(0, db);
                let outcome =
                    catch_unwind(AssertUnwindSafe(|| extract_one_file(db, &spec, &shared)));
                watchdog.disarm(0);
                let result = match outcome {
                    Ok(r) => {
                        if token.as_ref().is_some_and(|t| t.is_cancelled()) {
                            *db = db.clone();
                        }
                        r
                    }
                    Err(payload) if is_salsa_cancelled(&payload) => {
                        *db = db.clone();
                        Pass2FileResult::skipped(
                            &entry.rel,
                            &format!("type inference timed out after {}ms", watchdog.timeout_ms()),
                        )
                    }
                    Err(payload) => {
                        *db = db.fresh_empty();
                        Pass2FileResult::skipped(&entry.rel, &panic_message(&payload))
                    }
                };
                out.push(result);
                if (in_chunk + 1).is_multiple_of(PASS2_WAVE_AST_CLEAR_INTERVAL) {
                    db.clear_parsed_modules_only();
                }
            }
        }
        drop(watchdog);
        out
    };
    merge_pass2_results(
        facts,
        def_map,
        qual_map,
        follow_targets,
        task_targets,
        base_fn_len,
        results,
    );
}

fn pass2_chunks<'a>(entries: &[&'a FileRef], mode: Pass2BatchMode) -> Vec<Vec<&'a FileRef>> {
    if entries.is_empty() {
        return Vec::new();
    }
    match mode {
        Pass2BatchMode::None => vec![entries.to_vec()],
        Pass2BatchMode::Fixed(n) => entries.chunks(n.max(1)).map(|c| c.to_vec()).collect(),
        Pass2BatchMode::Locality => {
            let mut out: Vec<Vec<&FileRef>> = Vec::new();
            let mut cur: Vec<&FileRef> = Vec::new();
            let mut cur_key: Option<&str> = None;
            for entry in entries {
                let key = locality_key(&entry.rel);
                if cur_key.is_some_and(|k| k != key) && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur_key = Some(key);
                cur.push(entry);
            }
            if !cur.is_empty() {
                out.push(cur);
            }
            out
        }
    }
}

fn locality_key(rel: &str) -> &str {
    rel.split(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(rel)
}

fn stabilize_facts(facts: &mut ProjectFacts) {
    facts
        .unresolved_imports
        .sort_by(|a, b| (&a.file, &a.module, a.line).cmp(&(&b.file, &b.module, b.line)));
    facts.unresolved_third_party_modules.sort();
    facts.unresolved_third_party_modules.dedup();
    facts.resolved_third_party_modules.sort();
    facts.resolved_third_party_modules.dedup();

    let functions = &facts.functions;
    let cmp_callee = |ca: &CalleeRef, cb: &CalleeRef| -> std::cmp::Ordering {
        let tag = |c: &CalleeRef| -> u8 {
            match c {
                CalleeRef::AntiPattern(_) => b'A',
                CalleeRef::External { .. } => b'E',
                CalleeRef::ParamInvoke { .. } => b'I',
                CalleeRef::Offload(_) => b'O',
                CalleeRef::Project(_) => b'P',
                CalleeRef::Unresolved { .. } => b'U',
            }
        };
        tag(ca).cmp(&tag(cb)).then_with(|| match (ca, cb) {
            (CalleeRef::AntiPattern(sa), CalleeRef::AntiPattern(sb)) => sa.cmp(sb),
            (CalleeRef::External { qualname: qa }, CalleeRef::External { qualname: qb }) => {
                qa.as_str().cmp(qb.as_str())
            }
            (CalleeRef::ParamInvoke { index: ia }, CalleeRef::ParamInvoke { index: ib }) => {
                cmp_u32_decimal_lex(*ia, *ib)
            }
            (CalleeRef::Offload(ka), CalleeRef::Offload(kb)) => ka.as_str().cmp(kb.as_str()),
            (CalleeRef::Project(ida), CalleeRef::Project(idb)) => {
                if ida == idb {
                    return std::cmp::Ordering::Equal;
                }
                let fa = functions.get(ida.index());
                let fb = functions.get(idb.index());
                match (fa, fb) {
                    (Some(fa), Some(fb)) => fa
                        .module
                        .as_str()
                        .cmp(fb.module.as_str())
                        .then_with(|| fa.qualname.as_str().cmp(fb.qualname.as_str())),
                    (Some(_), None) => std::cmp::Ordering::Greater,
                    (None, Some(_)) => std::cmp::Ordering::Less,
                    (None, None) => std::cmp::Ordering::Equal,
                }
            }
            (CalleeRef::Unresolved { reason: ra }, CalleeRef::Unresolved { reason: rb }) => {
                ra.as_str().cmp(rb.as_str())
            }
            _ => std::cmp::Ordering::Equal,
        })
    };
    facts.edges.sort_by(|a, b| {
        (a.file.as_str(), a.line, a.occurrence, a.text.as_str())
            .cmp(&(b.file.as_str(), b.line, b.occurrence, b.text.as_str()))
            .then_with(|| cmp_callee(&a.callee, &b.callee))
            .then_with(|| a.caller.0.cmp(&b.caller.0))
    });
}

#[inline]
fn cmp_u32_decimal_lex(a: u32, b: u32) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    let mut ba = [0u8; 10];
    let mut bb = [0u8; 10];
    let sa = fmt_u32(a, &mut ba);
    let sb = fmt_u32(b, &mut bb);
    sa.cmp(sb)
}

#[inline]
fn fmt_u32(mut n: u32, buf: &mut [u8; 10]) -> &[u8] {
    if n == 0 {
        buf[9] = b'0';
        return &buf[9..];
    }
    let mut i = 10;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[i..]
}
