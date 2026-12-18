//! async-doctor CLI — Your agent blocks the event loop. This catches it.

#[cfg(not(target_env = "msvc"))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

// Short page decay returns freed Salsa wave pages to the OS promptly between waves.
#[cfg(not(target_env = "msvc"))]
#[allow(non_upper_case_globals)]
#[unsafe(export_name = "_rjem_malloc_conf")]
pub static malloc_conf: Option<&'static u8> =
    Some(&b"dirty_decay_ms:1000,muzzy_decay_ms:1000\0"[0]);

mod args;
mod baseline;
mod cache_cmd;
mod changed;
mod help_cmd;
mod markdown;
mod multi;
mod paths;
mod progress;
mod sarif;
mod skill_cmd;
mod suppress;
mod text;
mod why_cmd;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, bail};
use async_doctor_core::{
    AnalyzeOptions, EXIT_ERROR, EXIT_OK, Report, SCHEMA_VERSION, ScanScope, ScopeStatus,
};
use clap::Parser;

use args::{Cli, Command, FailOn, Format, WhyFormat};
use changed::ChangedSet;
use multi::MultiScanPlan;
use paths::{cli_path_arg, resolve_cli_path};

#[cfg(not(target_env = "msvc"))]
fn purge_jemalloc_arenas() {
    // MALLCTL_ARENAS_ALL = 4096 in jemalloc 5.3: purge dirty and decay muzzy
    // pages across all arenas so dropped Salsa waves return RSS promptly.
    for key in [c"arena.4096.purge", c"arena.4096.decay"] {
        // SAFETY: `key` is a static NUL-terminated ASCII C string for a
        // void-argument jemalloc mallctl command; null old/new pointers with
        // newlen = 0 are valid per jemalloc(3).
        unsafe {
            let _ = tikv_jemalloc_sys::mallctl(
                key.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            );
        }
    }
}

fn main() -> ExitCode {
    #[cfg(not(target_env = "msvc"))]
    async_doctor_ty::register_memory_purge_hook(purge_jemalloc_arenas);

    let cli = Cli::parse();
    let json_errors = cli.wants_json_output();

    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            if err.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
            }) {
                return ExitCode::from(EXIT_OK as u8);
            }
            if json_errors {
                let doc = serde_json::json!({
                    "schemaVersion": SCHEMA_VERSION,
                    "error": format!("{err:#}"),
                });
                let _ = write_json_stdout(&doc);
            } else {
                eprintln!("error: {err:#}");
            }
            ExitCode::from(EXIT_ERROR as u8)
        }
    }
}

fn dispatch(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Some(Command::Explain {
            rules,
            format,
            json,
        }) => {
            let eff = if json { WhyFormat::Json } else { format };
            help_cmd::run_explain(&rules, eff)
        }
        Some(Command::Why {
            locations,
            path,
            python,
            format,
            json,
            expand,
            include_non_production,
            show_unresolved,
            context,
        }) => {
            let eff = if json { WhyFormat::Json } else { format };
            why_cmd::run_why(why_cmd::WhyRequest {
                locations: &locations,
                path: &path,
                python: python.as_deref(),
                format: eff,
                expand,
                include_non_production,
                show_unresolved,
                context,
            })
        }
        Some(Command::Playbook) => help_cmd::run_playbook(),
        Some(Command::InstallSkill { path, force }) => skill_cmd::run_install_skill(&path, force),
        Some(Command::Cache { action }) => cache_cmd::run_cache(action),
        None => run_scan(cli),
    }
}

struct ScannedRun {
    report: Report,
    /// Scan root and SARIF source root, only for a single shared coordinate system.
    sarif_roots: Option<(PathBuf, PathBuf)>,
    suppressed_by_ignore: u32,
    needs_sink_refresh: bool,
}

fn run_scan(cli: Cli) -> anyhow::Result<ExitCode> {
    let format = cli.effective_format();
    let wants_sarif = matches!(format, Format::Sarif) && !cli.score;
    let color = cli.effective_color();
    let interactive_text = format == Format::Text && !cli.score && progress::enabled(color);
    let raw_paths = cli.effective_paths();
    let diff_filtered = cli.changed.is_some() || cli.staged;

    if cli.write_baseline.is_some() && diff_filtered {
        bail!(
            "--write-baseline cannot be combined with --changed / --diff / --staged \
             (would write an incomplete baseline); omit the diff filter, or write \
             the baseline from a full scan first"
        );
    }

    let options = AnalyzeOptions {
        include_non_production: cli.include_non_production,
        show_unresolved: cli.show_unresolved,
    };
    let resolved_python = cli.python.as_deref().map(resolve_cli_path);
    let scan_opts = async_doctor_ty::ScanOptions {
        analyze: options,
        python: resolved_python,
        cache_dir: None,
    };
    let t_start = Instant::now();

    let abs_paths: Vec<PathBuf> = raw_paths
        .iter()
        .map(|p| {
            let abs = resolve_cli_path(p);
            std::fs::metadata(&abs)
                .with_context(|| format!("failed to scan `{}`", abs.display()))?;
            Ok(abs)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let mut run = if abs_paths.len() == 1 {
        scan_single_target(
            &raw_paths[0],
            &abs_paths[0],
            &scan_opts,
            cli.python.as_deref(),
            cli.changed.as_deref(),
            cli.staged,
            wants_sarif,
            interactive_text,
            None,
        )?
    } else {
        match multi::plan_multi_scan(&abs_paths) {
            MultiScanPlan::SharedRoot {
                root,
                display_root,
                targets,
            } => scan_single_target(
                &display_root,
                &root,
                &scan_opts,
                cli.python.as_deref(),
                cli.changed.as_deref(),
                cli.staged,
                wants_sarif,
                interactive_text,
                Some(&targets),
            )?,
            MultiScanPlan::Separate(targets) => {
                if wants_sarif {
                    bail!(
                        "SARIF output requires a shared scan root; scan these projects separately"
                    );
                }
                let mut reports = Vec::with_capacity(targets.len());
                let mut total_suppressed = 0u32;
                for (raw, abs) in raw_paths.iter().zip(&targets) {
                    let sub = scan_single_target(
                        raw,
                        abs,
                        &scan_opts,
                        cli.python.as_deref(),
                        cli.changed.as_deref(),
                        cli.staged,
                        false,
                        interactive_text,
                        None,
                    )?;
                    total_suppressed = total_suppressed.saturating_add(sub.suppressed_by_ignore);
                    reports.push(sub.report);
                }
                ScannedRun {
                    report: multi::merge_reports(reports)?,
                    sarif_roots: None,
                    suppressed_by_ignore: total_suppressed,
                    needs_sink_refresh: true,
                }
            }
        }
    };
    let elapsed = t_start.elapsed();

    let writing_baseline = cli.write_baseline.is_some();
    if let Some(path) = &cli.write_baseline {
        baseline::write_baseline(path, &run.report)?;
        eprintln!(
            "wrote baseline ({} id(s)) to {}",
            run.report.findings.len(),
            path.display()
        );
    }

    let mut suppressed_by_baseline = 0u32;
    if let Some(path) = &cli.baseline {
        let bl = baseline::read_baseline(path)?;
        let (filtered, n) = baseline::filter_report(run.report, &bl);
        run.report = filtered;
        suppressed_by_baseline = n;
    }

    if run.needs_sink_refresh
        || run.suppressed_by_ignore > 0
        || !run.report.unused_suppressions.is_empty()
        || diff_filtered
        || suppressed_by_baseline > 0
    {
        run.report.refresh_sink_sites();
    } else {
        run.report.refresh_score();
    }

    // Output-only cap: score, exit code and sinkSites stay full-report.
    let exit_code = run.report.exit_code();
    if let Some(n) = cli.max_findings {
        run.report.apply_max_findings(n);
    }

    if cli.score {
        println!("{}", run.report.score);
    } else {
        match format {
            Format::Text => text::write_report(
                &run.report,
                text::TextOptions {
                    expand: cli.expand,
                    verbose: cli.verbose,
                    color,
                    suppressed_by_baseline,
                    suppressed_by_ignore: run.suppressed_by_ignore,
                    elapsed: Some(elapsed),
                },
            )?,
            Format::Markdown => markdown::write_markdown(
                &run.report,
                markdown::MarkdownOptions {
                    expand: cli.expand,
                    suppressed_by_baseline,
                    suppressed_by_ignore: run.suppressed_by_ignore,
                    elapsed: Some(elapsed),
                },
            )?,
            Format::Json => {
                if let Some(gaps) = run.report.environment.coverage_gaps() {
                    eprintln!("note: scan coverage: {gaps}");
                }
                write_json_stdout(&run.report)?;
            }
            Format::Sarif => {
                let (scan_root, src_root) =
                    run.sarif_roots.as_ref().context("missing SARIF roots")?;
                let doc = sarif::report_to_sarif(&run.report, scan_root, src_root);
                let stdout = std::io::stdout();
                let mut out = std::io::BufWriter::with_capacity(64 * 1024, stdout.lock());
                serde_json::to_writer_pretty(&mut out, &doc)?;
                writeln!(out)?;
                out.flush()?;
            }
        }
    }

    if writing_baseline || matches!(cli.fail_on, FailOn::None) {
        return Ok(ExitCode::from(EXIT_OK as u8));
    }

    Ok(ExitCode::from(exit_code as u8))
}

#[allow(clippy::too_many_arguments)]
fn scan_single_target(
    raw_cli_path: &Path,
    abs_path: &Path,
    scan_opts: &async_doctor_ty::ScanOptions,
    raw_python: Option<&Path>,
    changed_ref: Option<&str>,
    staged: bool,
    wants_sarif: bool,
    interactive_text: bool,
    target_filters: Option<&[PathBuf]>,
) -> anyhow::Result<ScannedRun> {
    let scan_root = if abs_path.is_file() {
        abs_path.parent().unwrap_or(abs_path).to_path_buf()
    } else {
        abs_path.to_path_buf()
    };
    let scan_root = dunce::canonicalize(&scan_root).unwrap_or(scan_root);
    let single_file = abs_path.is_file().then_some(abs_path);

    let pre_changed = if staged {
        Some(changed::resolve_staged(abs_path))
    } else {
        changed_ref.map(|ref_spec| {
            let git_ref = if ref_spec.is_empty() || ref_spec == "AUTO" {
                None
            } else {
                Some(ref_spec)
            };
            changed::resolve_changed(abs_path, git_ref)
        })
    };

    let scope = match &pre_changed {
        Some(ChangedSet::Filter {
            base,
            files,
            repo_root,
            note,
        }) => {
            if let Some(note) = note {
                eprintln!("note: {note}");
            }
            let status = if changed::has_python_or_config_changes(files) {
                if staged {
                    changed::check_staged_worktree(repo_root, &scan_root)?;
                }
                ScopeStatus::Analyzed
            } else {
                ScopeStatus::Skipped
            };
            ScanScope::changed(status, Some(base.clone()))
        }
        Some(ChangedSet::FullScan { note }) => {
            eprintln!("note: {note}");
            ScanScope::changed(ScopeStatus::FullFallback, None)
        }
        None => ScanScope::default(),
    };

    let (mut report, suppressed_by_ignore, needs_sink_refresh) =
        if scope.status == ScopeStatus::Skipped {
            if let Some(py) = &scan_opts.python {
                std::fs::metadata(py)
                    .with_context(|| format!("invalid Python environment `{}`", py.display()))?;
            }
            let mut report = Report::empty_complete();
            report.message = Some(format!(
                "Skipped: no Python or Python config/lock files changed since `{}`; \
                 nothing was analyzed. This is not a clean scan.",
                scope.base.as_deref().unwrap_or("the base")
            ));
            (report, 0u32, false)
        } else {
            let mut report = progress::scan(abs_path, scan_opts, interactive_text)
                .with_context(|| format!("failed to scan `{}`", abs_path.display()))?;

            rewrite_why_commands(
                &mut report,
                raw_cli_path,
                raw_python,
                scan_opts.analyze.include_non_production,
            );

            let mut filtered = false;
            if let Some(targets) = target_filters {
                report = multi::filter_report_to_targets(report, &scan_root, targets);
                filtered = true;
            }

            if !report.complete {
                for skipped in &report.skipped {
                    eprintln!("warning: skipped {skipped}");
                }
                if !interactive_text {
                    eprintln!("warning: analysis incomplete (complete=false)");
                }
            }

            let changed_filter = match &pre_changed {
                Some(ChangedSet::Filter {
                    files, repo_root, ..
                }) => Some((files, repo_root)),
                _ => None,
            };
            let suppress_out = if let Some((files, repo_root)) = changed_filter {
                let pred = |entry_file: &str,
                            entry_line: u32,
                            chain: &[async_doctor_core::ChainStep],
                            id: &str,
                            spans: &std::collections::BTreeMap<String, Vec<(String, u32, u32)>>| {
                    changed::diagnostic_touches_changed(
                        (entry_file, entry_line),
                        chain,
                        id,
                        spans,
                        files,
                        &scan_root,
                        repo_root,
                    )
                };
                suppress::apply_scoped_counted(report, &scan_root, single_file, Some(&pred))?
            } else {
                suppress::apply_scoped(report, &scan_root, single_file)?
            };
            for m in &suppress_out.missing_reason {
                if target_filters
                    .is_some_and(|targets| !multi::file_in_targets(&scan_root, targets, &m.file))
                {
                    continue;
                }
                eprintln!(
                    "warning: {}:{}: `# async-doctor: ignore[{}]` requires a reason \
                     (`# async-doctor: ignore[{}]: <why>`)",
                    m.file, m.line, m.rule, m.rule
                );
            }
            let suppressed_by_ignore = suppress_out.suppressed_findings;
            let mut report = suppress_out.report;
            if let Some(targets) = target_filters {
                report
                    .unused_suppressions
                    .retain(|u| multi::file_in_targets(&scan_root, targets, &u.file));
            }
            if let Some((files, repo_root)) = changed_filter {
                report = changed::filter_report(report, files, &scan_root, repo_root);
                filtered = true;
            }
            (report, suppressed_by_ignore, filtered)
        };
    report.scope = scope;

    let sarif_roots = wants_sarif.then(|| {
        let src_root = match pre_changed {
            Some(ChangedSet::Filter { repo_root, .. }) => repo_root,
            _ => changed::repo_root_for(abs_path).unwrap_or_else(|_| scan_root.clone()),
        };
        (scan_root, src_root)
    });
    Ok(ScannedRun {
        report,
        sarif_roots,
        suppressed_by_ignore,
        needs_sink_refresh,
    })
}

pub(crate) fn write_json_stdout<T: serde::Serialize>(value: &T) -> anyhow::Result<()> {
    let stdout = std::io::stdout();
    let is_tty = stdout.is_terminal();
    let mut out = std::io::BufWriter::with_capacity(64 * 1024, stdout.lock());
    if is_tty {
        serde_json::to_writer_pretty(&mut out, value)?;
    } else {
        serde_json::to_writer(&mut out, value)?;
    }
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

pub(crate) fn extract_why_locator(why: &str) -> Option<&str> {
    let rest = why.strip_prefix("async-doctor why ")?.trim();
    let loc = rest.split_once(" --path ").map(|(l, _)| l).unwrap_or(rest);
    let loc = loc.split_once(" --python ").map(|(l, _)| l).unwrap_or(loc);
    let loc = loc
        .split_once(" --include-non-production")
        .map(|(l, _)| l)
        .unwrap_or(loc)
        .trim();
    let loc = loc
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| loc.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(loc);
    (!loc.is_empty() && loc.contains(':')).then_some(loc)
}

pub(crate) fn rewrite_why_commands(
    report: &mut Report,
    scan_path: &Path,
    python: Option<&Path>,
    include_non_production: bool,
) {
    let path_arg = cli_path_arg(scan_path);
    let python_arg = python.map(cli_path_arg);
    let rewrite = |why: &mut String, entry_file: &str| {
        let Some(loc) = extract_why_locator(why) else {
            return;
        };
        let loc_arg = if loc.chars().any(|c| c.is_whitespace()) {
            format!("\"{loc}\"")
        } else {
            loc.to_string()
        };
        let non_prod_flag = if include_non_production
            && async_doctor_core::is_non_production_entry_path(entry_file)
        {
            " --include-non-production"
        } else {
            ""
        };
        *why = match &python_arg {
            Some(py) => {
                format!("async-doctor why {loc_arg} --path {path_arg} --python {py}{non_prod_flag}")
            }
            None => format!("async-doctor why {loc_arg} --path {path_arg}{non_prod_flag}"),
        };
    };
    for f in &mut report.findings {
        rewrite(&mut f.why, &f.entry.file);
    }
    for c in &mut report.candidates {
        rewrite(&mut c.why, &c.entry.file);
    }
    // locationLessCandidates intentionally leave `why` empty (no file:line).
    for a in &mut report.advice {
        rewrite(&mut a.why, &a.entry.file);
    }
}
