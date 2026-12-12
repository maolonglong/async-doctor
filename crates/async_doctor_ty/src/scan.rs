//! Public scan entry: extract facts, then grade with the builtin sink table.
//!
//! Warm path: when the whole-scan input fingerprint matches a cached report,
//! skip ty extract/analyze and return the prior [`Report`] unchanged.

use std::path::{Path, PathBuf};
use std::time::Instant;

use async_doctor_core::{AnalyzeOptions, Report, analyze_owned};
use async_doctor_rules::BuiltinSinkTable;

use crate::cache::effective_cache_root;
use crate::extract::{
    DEFAULT_FOLLOW_BUDGET, absolute_utf8, discover_python_and_stub_files,
    extract_discovered_files_with_drop, extract_path_with_cache_budget,
};
use crate::scan_cache::{load_scan_report, save_scan_report, scan_input_fingerprint_with_python};
use crate::timing::PhaseTiming;

/// Work actually performed by a scan. A whole-scan cache hit stops at `CheckingCache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanProgress {
    DiscoveringFiles,
    CheckingCache,
    IndexingDefinitions,
    ResolvingCalls {
        total: usize,
    },
    /// One first-party file finished call resolution, including skipped attempts.
    FileProcessed,
    FollowingDependencies,
    AnalyzingPaths,
    Finalizing,
}

pub(crate) type Progress<'a> = &'a (dyn Fn(ScanProgress) + Sync);

/// Runtime options for scanning a Python file or project directory.
#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub analyze: AnalyzeOptions,
    /// Explicit Python interpreter or environment prefix (`--python <PATH>`).
    pub python: Option<PathBuf>,
    /// Explicit third-party and whole-scan cache directory override.
    pub cache_dir: Option<PathBuf>,
}

impl ScanOptions {
    /// Set grading and reporting options.
    pub fn with_analyze(mut self, analyze: AnalyzeOptions) -> Self {
        self.analyze = analyze;
        self
    }

    /// Set an explicit Python interpreter or virtual-environment prefix.
    pub fn with_python(mut self, python: impl Into<PathBuf>) -> Self {
        self.python = Some(python.into());
        self
    }

    /// Set an explicit cache directory override.
    pub fn with_cache_dir(mut self, cache_dir: impl Into<PathBuf>) -> Self {
        self.cache_dir = Some(cache_dir.into());
        self
    }
}

/// Scan a project directory or a single `.py` file with explicit [`ScanOptions`].
pub fn scan(path: &Path, options: &ScanOptions) -> anyhow::Result<Report> {
    scan_with_progress(path, options, |_| {})
}

/// Like [`scan`], notifying the caller of phase changes and file completions.
/// File notifications may run concurrently on extraction workers.
pub fn scan_with_progress(
    path: &Path,
    options: &ScanOptions,
    progress: impl Fn(ScanProgress) + Sync,
) -> anyhow::Result<Report> {
    scan_path_with_options_cache_budget(
        path,
        options.analyze,
        options.python.as_deref(),
        options.cache_dir.as_deref(),
        DEFAULT_FOLLOW_BUDGET,
        &progress,
    )
}

/// Scan a project directory or a single `.py` file with default [`ScanOptions`].
pub fn scan_path(path: &Path) -> anyhow::Result<Report> {
    scan(path, &ScanOptions::default())
}

/// Test helper: scan with explicit grading/reporting options.
#[cfg(test)]
pub(crate) fn scan_path_with_options(
    path: &Path,
    options: AnalyzeOptions,
) -> anyhow::Result<Report> {
    scan(path, &ScanOptions::default().with_analyze(options))
}

/// Test helper: scan with an isolated cache directory instead of mutating
/// process-wide `XDG_CACHE_HOME` under parallel `cargo test`.
#[cfg(test)]
pub(crate) fn scan_path_with_cache(
    path: &Path,
    cache_dir: Option<&Path>,
) -> anyhow::Result<Report> {
    let mut opts = ScanOptions::default();
    if let Some(dir) = cache_dir {
        opts = opts.with_cache_dir(dir);
    }
    scan(path, &opts)
}

/// Scan with an explicit cache directory and injectable follow budget.
///
/// Test seam only — production callers use [`scan`] (default budget).
/// Avoids process-global env mutation under parallel `cargo test`.
#[cfg(test)]
pub(crate) fn scan_path_with_cache_budget(
    path: &Path,
    cache_dir: Option<&Path>,
    follow_budget: usize,
) -> anyhow::Result<Report> {
    scan_path_with_options_cache_budget(
        path,
        AnalyzeOptions::default(),
        None,
        cache_dir,
        follow_budget,
        &|_| {},
    )
}

/// Test seam: count `fresh_empty` calls for one scan under the hermetic env
/// lock so parallel `cargo test` threads cannot race the process-global
/// counter.
#[cfg(test)]
pub(crate) fn scan_path_counting_fresh_empty(path: &Path) -> anyhow::Result<(Report, usize)> {
    crate::hermetic_env::with_clean_venv_env(|| {
        crate::db::AsyncDoctorDb::reset_fresh_empty_count();
        let report = scan_path_with_options_cache_budget_inner(
            path,
            AnalyzeOptions::default(),
            None,
            None,
            DEFAULT_FOLLOW_BUDGET,
            &|_| {},
        )?;
        Ok((report, crate::db::AsyncDoctorDb::fresh_empty_count()))
    })
}

fn scan_path_with_options_cache_budget(
    path: &Path,
    options: AnalyzeOptions,
    python: Option<&Path>,
    cache_dir: Option<&Path>,
    follow_budget: usize,
    progress: Progress<'_>,
) -> anyhow::Result<Report> {
    #[cfg(test)]
    {
        crate::hermetic_env::with_clean_venv_env(|| {
            scan_path_with_options_cache_budget_inner(
                path,
                options,
                python,
                cache_dir,
                follow_budget,
                progress,
            )
        })
    }
    #[cfg(not(test))]
    {
        scan_path_with_options_cache_budget_inner(
            path,
            options,
            python,
            cache_dir,
            follow_budget,
            progress,
        )
    }
}

fn scan_path_with_options_cache_budget_inner(
    path: &Path,
    options: AnalyzeOptions,
    python: Option<&Path>,
    cache_dir: Option<&Path>,
    follow_budget: usize,
    progress: Progress<'_>,
) -> anyhow::Result<Report> {
    let mut timing = PhaseTiming::from_env();
    let cache_root = effective_cache_root(cache_dir);

    progress(ScanProgress::DiscoveringFiles);
    let t_disc = Instant::now();
    let abs = absolute_utf8(path)?;
    if abs.as_std_path().is_file() {
        timing.span("discovery", t_disc);
        let t_extract = Instant::now();
        let facts =
            extract_path_with_cache_budget(path, python, cache_dir, follow_budget, progress)?;
        timing.span("extract", t_extract);
        progress(ScanProgress::AnalyzingPaths);
        let t_analyze = Instant::now();
        let report = analyze_owned(facts, &BuiltinSinkTable::new(), options);
        timing.span("analyze", t_analyze);
        timing.finish("scan_cache=bypass_single_file");
        return Ok(report);
    }

    let fingerprint_root = abs.as_std_path().to_path_buf();
    // Fingerprint .py and .pyi in a single walk (same ignore rules).
    // Extract still walks only .py; stubs affect ty resolution via the filesystem.
    let fingerprint_files = discover_python_and_stub_files(&fingerprint_root)?;
    timing.span("discovery", t_disc);

    progress(ScanProgress::CheckingCache);
    let t_fp = Instant::now();
    let fp = scan_input_fingerprint_with_python(
        &fingerprint_root,
        &fingerprint_files,
        options,
        follow_budget,
        python,
    );
    timing.span("fingerprint", t_fp);

    let t_load = Instant::now();
    if let Some(mut report) = load_scan_report(&cache_root, &fp.key) {
        timing.span("scan_cache_load", t_load);
        // Recompute live origin/prefix/interpreter so VIRTUAL_ENV vs local
        // `.venv` is not sticky from a prior cache write; keep third-party
        // counts from the cached analysis and refresh the advisory note.
        refresh_environment_on_cache_hit(&mut report, &fingerprint_root, python)?;
        report.ignore_candidate_files = Some(fp.ignore_candidate_files);
        timing.finish("scan_cache=hit");
        return Ok(report);
    }
    timing.span("scan_cache_miss", t_load);

    let t_extract = Instant::now();
    let py_files: Vec<std::path::PathBuf> = fingerprint_files
        .into_iter()
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("py"))
        .collect();
    let (facts, drop_db) = extract_discovered_files_with_drop(
        &abs,
        py_files,
        python,
        cache_dir,
        follow_budget,
        progress,
    )?;
    timing.span("extract", t_extract);

    progress(ScanProgress::AnalyzingPaths);
    let t_analyze = Instant::now();
    let mut report = analyze_owned(facts, &BuiltinSinkTable::new(), options);
    timing.span("analyze", t_analyze);

    progress(ScanProgress::Finalizing);
    if report.complete {
        let t_save = Instant::now();
        let _ = save_scan_report(&cache_root, &fp.key, &report);
        timing.span("scan_cache_save", t_save);
    }
    if let Some(h) = drop_db {
        let t_drop = Instant::now();
        let _ = h.join();
        timing.span("db_drop_wait", t_drop);
    }
    report.ignore_candidate_files = Some(fp.ignore_candidate_files);
    timing.finish("scan_cache=miss");
    Ok(report)
}

fn refresh_environment_on_cache_hit(
    report: &mut Report,
    scan_root: &Path,
    python: Option<&Path>,
) -> anyhow::Result<()> {
    let Ok(root) = ruff_db::system::SystemPathBuf::from_path_buf(scan_root.to_path_buf()) else {
        return Ok(());
    };
    let sys_python = python
        .map(crate::env_discovery::absolute_python_path)
        .transpose()?;
    let live_res =
        crate::env_info::discover_scan_environment_with_python(&root, sys_python.as_deref());
    let mut live = match live_res {
        Ok(live) => live,
        Err(err) if python.is_some() => return Err(err),
        Err(_) => return Ok(()),
    };
    live.unresolved_third_party = report.environment.unresolved_third_party;
    live.resolved_third_party = report.environment.resolved_third_party;
    live.unresolved_third_party_modules = report.environment.unresolved_third_party_modules.clone();
    live.follow_budget_skipped = report.environment.follow_budget_skipped;
    live.limited_inference_files = std::mem::take(&mut report.environment.limited_inference_files);
    live.refresh_note();
    report.environment = live;
    Ok(())
}
