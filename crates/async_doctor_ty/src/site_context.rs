//! On-demand site context inspection (`async-doctor why --context`).
//!
//! Combines cross-file call-graph reachability from [`async_doctor_core::SiteContextIndex`]
//! with single-file AST loop/yield facts parsed via `ruff_python_parser`, without
//! touching default scan output or the whole-scan cache schema.

mod control_flow;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_doctor_core::{
    AnalyzeOptions, Report, SiteContext, SiteContextIndex, SiteFileStatus, analyze_with_options,
    paths_match,
};
use async_doctor_rules::BuiltinSinkTable;
use ruff_python_ast as ast;
use ruff_python_parser::parse_module;
use ruff_source_file::LineIndex;

use crate::encoding::decode_python_source_owned;
use crate::extract::{
    DEFAULT_FOLLOW_BUDGET, absolute_utf8, discover_python_files,
    extract_discovered_files_with_drop, extract_path_with_cache_budget,
};
use crate::scan::{ScanOptions, ScanProgress};

use control_flow::extract_local_control_flow;

/// Combined output of [`scan_and_inspect_sites`].
pub struct SiteInspectResult {
    /// Standard scan report for the target path (prior to inline suppressions).
    pub report: Report,
    /// Optional report re-analyzed in memory with `show_unresolved = true` when
    /// hidden unresolved candidates existed and the caller omitted `--show-unresolved`.
    pub unresolved_report: Option<Report>,
    /// One [`SiteContext`] per requested `(file, line)` in input order.
    pub contexts: Vec<SiteContext>,
}

/// Extract project facts once, inspect every requested `(file, line)` site,
/// and return the full [`Report`] alongside per-site [`SiteContext`] records.
pub fn scan_and_inspect_sites(
    path: &Path,
    options: &ScanOptions,
    sites: &[(String, u32)],
    expand: bool,
    progress: impl Fn(ScanProgress) + Sync,
) -> anyhow::Result<SiteInspectResult> {
    progress(ScanProgress::DiscoveringFiles);
    let abs = absolute_utf8(path)?;
    let (scan_root, discovered_files, facts, drop_db) = if abs.as_std_path().is_file() {
        let single = abs.as_std_path().to_path_buf();
        let root = single.parent().unwrap_or(abs.as_std_path()).to_path_buf();
        let facts = extract_path_with_cache_budget(
            path,
            options.python.as_deref(),
            options.cache_dir.as_deref(),
            DEFAULT_FOLLOW_BUDGET,
            &progress,
        )?;
        (root, vec![single], facts, None)
    } else {
        let root = abs.as_std_path().to_path_buf();
        let py_files = discover_python_files(&root)?;
        let (facts, drop_db) = extract_discovered_files_with_drop(
            &abs,
            py_files.clone(),
            options.python.as_deref(),
            options.cache_dir.as_deref(),
            DEFAULT_FOLLOW_BUDGET,
            &progress,
        )?;
        (root, py_files, facts, drop_db)
    };

    let rel_files: Vec<(String, PathBuf)> = discovered_files
        .into_iter()
        .map(|abs_file| {
            let rel = abs_file
                .strip_prefix(&scan_root)
                .unwrap_or(&abs_file)
                .to_string_lossy()
                .replace('\\', "/");
            (rel, abs_file)
        })
        .collect();

    progress(ScanProgress::AnalyzingPaths);
    let sinks = BuiltinSinkTable::new();
    let report = analyze_with_options(&facts, &sinks, options.analyze);
    let unresolved_report =
        if !options.analyze.show_unresolved && report.hidden_unresolved_candidates > 0 {
            Some(analyze_with_options(
                &facts,
                &sinks,
                AnalyzeOptions {
                    include_non_production: options.analyze.include_non_production,
                    show_unresolved: true,
                },
            ))
        } else {
            None
        };

    let ctx_index = SiteContextIndex::new(&facts, options.analyze);
    let mut parsed_cache: HashMap<PathBuf, Option<ParsedFile>> = HashMap::new();
    let mut contexts = Vec::with_capacity(sites.len());

    for (file, line) in sites {
        let resolved = resolve_site_file(&scan_root, &rel_files, file);
        let file_in_scan = resolved.is_some();
        let mut ctx = ctx_index.inspect(file, *line, file_in_scan, expand);
        match resolved {
            ResolvedFile::Unique(abs_file) if ctx.file_status == SiteFileStatus::Analyzed => {
                let parsed = parsed_cache
                    .entry(abs_file.clone())
                    .or_insert_with(|| ParsedFile::load(&abs_file));
                if let Some(pf) = parsed {
                    let (cf, extra_calls) = extract_local_control_flow(
                        &pf.source,
                        &pf.index,
                        &pf.module,
                        *line,
                        &ctx.calls_at_line,
                    );
                    ctx.control_flow = Some(cf);
                    if !extra_calls.is_empty() {
                        ctx.calls_at_line.extend(extra_calls);
                        ctx.calls_at_line.sort_by(|a, b| {
                            (a.line, a.end_line, &a.text, &a.resolution).cmp(&(
                                b.line,
                                b.end_line,
                                &b.text,
                                &b.resolution,
                            ))
                        });
                    }
                }
            }
            ResolvedFile::Ambiguous(candidates) => {
                ctx.unknowns.push(format!(
                    "path `{file}` matched multiple files in scan ({}); pass a more specific relative path",
                    candidates.join(", ")
                ));
            }
            _ => {}
        }
        contexts.push(ctx);
    }

    progress(ScanProgress::Finalizing);
    if let Some(h) = drop_db {
        let _ = h.join();
    }

    Ok(SiteInspectResult {
        report,
        unresolved_report,
        contexts,
    })
}

enum ResolvedFile {
    Unique(PathBuf),
    Ambiguous(Vec<String>),
    Missing,
}

impl ResolvedFile {
    fn is_some(&self) -> bool {
        !matches!(self, Self::Missing)
    }
}

fn resolve_site_file(
    scan_root: &Path,
    rel_files: &[(String, PathBuf)],
    query: &str,
) -> ResolvedFile {
    let norm_query = query.replace('\\', "/");
    let trimmed = norm_query.trim_start_matches("./");
    if let Some((_, abs)) = rel_files.iter().find(|(rel, _)| rel == trimmed) {
        return ResolvedFile::Unique(abs.clone());
    }
    let q_path = Path::new(query);
    if q_path.is_absolute()
        && let Some((_, abs)) = rel_files.iter().find(|(_, abs)| abs == q_path)
    {
        return ResolvedFile::Unique(abs.clone());
    }
    let joined = scan_root.join(trimmed);
    if let Some((_, abs)) = rel_files.iter().find(|(_, abs)| abs == &joined) {
        return ResolvedFile::Unique(abs.clone());
    }
    let matches: Vec<&(String, PathBuf)> = rel_files
        .iter()
        .filter(|(rel, _)| paths_match(rel, trimmed))
        .collect();
    match matches.len() {
        0 => ResolvedFile::Missing,
        1 => ResolvedFile::Unique(matches[0].1.clone()),
        _ => {
            let mut names: Vec<String> = matches.iter().map(|(r, _)| r.clone()).collect();
            names.sort();
            names.truncate(4);
            ResolvedFile::Ambiguous(names)
        }
    }
}

struct ParsedFile {
    source: String,
    index: LineIndex,
    module: ast::ModModule,
}

impl ParsedFile {
    fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let source = decode_python_source_owned(bytes).ok()?;
        let parsed = parse_module(&source).ok()?;
        let index = LineIndex::from_source_text(&source);
        Some(Self {
            source,
            index,
            module: parsed.into_syntax(),
        })
    }
}
