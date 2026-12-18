//! Ephemeral stderr feedback for interactive text scans only.

use std::io::{self, IsTerminal};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use async_doctor_core::Report;
use async_doctor_ty::{ScanOptions, ScanProgress, SiteInspectResult};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressState, ProgressStyle};

use crate::args::ColorWhen;
use crate::text::style::{Palette, is_ci_or_agent_env};

pub fn enabled(color: ColorWhen) -> bool {
    io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && !is_ci_or_agent_env()
        && Palette::resolve(color).rich
        && !std::env::var_os("ASYNC_DOCTOR_TIMING").is_some_and(|v| !v.is_empty())
}

pub fn scan(path: &Path, options: &ScanOptions, show: bool) -> anyhow::Result<Report> {
    if !show {
        return async_doctor_ty::scan(path, options);
    }
    with_progress(|cb| async_doctor_ty::scan_with_progress(path, options, cb))
}

pub fn scan_and_inspect_sites(
    path: &Path,
    options: &ScanOptions,
    sites: &[(String, u32)],
    expand: bool,
    show: bool,
) -> anyhow::Result<SiteInspectResult> {
    if !show {
        return async_doctor_ty::scan_and_inspect_sites(path, options, sites, expand, |_| {});
    }
    with_progress(|cb| async_doctor_ty::scan_and_inspect_sites(path, options, sites, expand, cb))
}

fn with_progress<T>(
    run: impl FnOnce(&(dyn Fn(ScanProgress) + Sync)) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let style = ProgressStyle::with_template("{spinner:.cyan} {wide_msg} {files}{time:.dim}")?
        .with_key(
            "files",
            |s: &ProgressState, out: &mut dyn std::fmt::Write| {
                if let Some(total) = s.len() {
                    let noun = if total == 1 { "file" } else { "files" };
                    let _ = write!(out, "{}/{total} {noun}  ", s.pos());
                }
            },
        )
        .with_key(
            "time",
            |s: &ProgressState, out: &mut dyn std::fmt::Write| {
                let _ = write!(out, "{:.1}s", s.elapsed().as_secs_f64());
            },
        );
    let bar = ProgressBar::hidden().with_style(style);
    let processed = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        // Disconnecting wakes the ticker immediately, including on scan errors.
        let (stop, done) = mpsc::channel::<()>();
        let tick = || bar.update(|state| state.set_pos(processed.load(Ordering::Relaxed) as u64));
        let ticker = &bar;
        scope.spawn(move || {
            if done.recv_timeout(Duration::from_millis(200)) == Err(RecvTimeoutError::Timeout) {
                ticker.set_draw_target(ProgressDrawTarget::stderr());
                tick();
                while done.recv_timeout(Duration::from_millis(100))
                    == Err(RecvTimeoutError::Timeout)
                {
                    tick();
                }
                ticker.finish_and_clear();
            }
        });
        let cb = |event: ScanProgress| match event {
            ScanProgress::DiscoveringFiles => bar.set_message("Discovering files"),
            ScanProgress::CheckingCache => bar.set_message("Checking cache"),
            ScanProgress::IndexingDefinitions => bar.set_message("Indexing definitions"),
            ScanProgress::ResolvingCalls { total } => {
                bar.set_message("Resolving calls");
                bar.set_length(total as u64);
            }
            ScanProgress::FileProcessed => {
                processed.fetch_add(1, Ordering::Relaxed);
            }
            ScanProgress::FollowingDependencies => {
                bar.unset_length();
                bar.set_message("Following dependencies");
            }
            ScanProgress::AnalyzingPaths => bar.set_message("Analyzing paths"),
            ScanProgress::Finalizing => bar.set_message("Finalizing report"),
        };
        let result = run(&cb);
        drop(stop);
        result
    })
}
