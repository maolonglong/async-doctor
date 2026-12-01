//! Project path discovery and module-name helpers.

use std::path::{Path, PathBuf};

use anyhow::Context;
use ignore::WalkBuilder;
use ruff_db::system::{SystemPath, SystemPathBuf};

pub(crate) fn absolute_utf8(path: &Path) -> anyhow::Result<SystemPathBuf> {
    // Prefer filesystem canonicalize so `../` segments (common in test
    // fixtures built from `CARGO_MANIFEST_DIR/../..`) collapse. Lexical
    // `absolute` alone can leave `..` in the project root string, which
    // breaks first-party import resolution against on-disk paths.
    //
    // Use `dunce::canonicalize` so Windows does not emit `\\?\C:\...`
    // verbatim paths (we ship Windows wheels without Windows CI).
    let path = dunce::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .with_context(|| format!("cannot resolve path `{}`", path.display()))?;
    SystemPathBuf::from_path_buf(path)
        .map_err(|p| anyhow::anyhow!("`{}` is not valid UTF-8", p.display()))
}

/// Discover first-party `.py` files under `root`, honoring `.gitignore` /
/// git excludes and skipping venv / cache / VCS trees.
///
/// Shared by extraction and CLI suppressions so ignored trees are never
/// walked twice with divergent rules.
pub fn discover_python_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    discover_first_party_files(root, &["py"])
}

/// Discover first-party `.py` and `.pyi` files in a single walk.
pub(crate) fn discover_python_and_stub_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    discover_first_party_files(root, &["py", "pyi"])
}

fn discover_first_party_files(root: &Path, extensions: &[&str]) -> anyhow::Result<Vec<PathBuf>> {
    use std::sync::Mutex;

    use ignore::{ParallelVisitor, ParallelVisitorBuilder, WalkState};

    fn is_skipped_name(name: Option<&str>) -> bool {
        matches!(
            name,
            Some(".venv" | "venv" | "site-packages" | "__pycache__" | ".git" | "target")
        )
    }

    let nthreads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);

    let shared_paths: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let shared_err: Mutex<Option<ignore::Error>> = Mutex::new(None);

    struct CollectorBuilder<'a> {
        extensions: &'a [&'a str],
        shared_paths: &'a Mutex<Vec<PathBuf>>,
        shared_err: &'a Mutex<Option<ignore::Error>>,
    }

    struct LocalCollector<'a> {
        extensions: &'a [&'a str],
        local_paths: Vec<PathBuf>,
        shared_paths: &'a Mutex<Vec<PathBuf>>,
        shared_err: &'a Mutex<Option<ignore::Error>>,
    }

    impl<'s, 'a> ParallelVisitorBuilder<'s> for CollectorBuilder<'a>
    where
        'a: 's,
    {
        fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
            Box::new(LocalCollector {
                extensions: self.extensions,
                local_paths: Vec::new(),
                shared_paths: self.shared_paths,
                shared_err: self.shared_err,
            })
        }
    }

    impl ParallelVisitor for LocalCollector<'_> {
        fn visit(&mut self, entry: Result<ignore::DirEntry, ignore::Error>) -> WalkState {
            let entry = match entry {
                Ok(e) => e,
                Err(err) => {
                    let mut slot = self.shared_err.lock().unwrap();
                    if slot.is_none() {
                        *slot = Some(err);
                    }
                    return WalkState::Quit;
                }
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return WalkState::Continue;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !self.extensions.contains(&ext) {
                return WalkState::Continue;
            }
            // Note: `filter_entry` already prunes skipped directory names below
            // `root`; also guard against `root` itself residing inside a skipped
            // segment (matching prior `path.components()` semantics).
            if path
                .components()
                .any(|c| is_skipped_name(c.as_os_str().to_str()))
            {
                return WalkState::Continue;
            }
            self.local_paths.push(entry.into_path());
            WalkState::Continue
        }
    }

    impl Drop for LocalCollector<'_> {
        fn drop(&mut self) {
            if !self.local_paths.is_empty() {
                self.shared_paths
                    .lock()
                    .unwrap()
                    .append(&mut self.local_paths);
            }
        }
    }

    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .threads(nthreads)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            !is_skipped_name(entry.file_name().to_str())
        })
        .build_parallel();

    let mut builder = CollectorBuilder {
        extensions,
        shared_paths: &shared_paths,
        shared_err: &shared_err,
    };
    walker.visit(&mut builder);

    if let Some(err) = shared_err.into_inner().unwrap() {
        return Err(err).context("directory walk failed");
    }

    let mut paths = shared_paths.into_inner().unwrap();
    paths.sort();
    Ok(paths)
}

pub(crate) fn relative_display(root: &SystemPath, path: &SystemPath) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        return normalize_slashes(rel.as_str());
    }
    if crate::cache::path_str_is_third_party_python(path.as_str()) {
        return normalize_slashes(path.as_str());
    }
    if let (Ok(canon_root), Ok(canon_path)) = (
        dunce::canonicalize(root.as_std_path()),
        dunce::canonicalize(path.as_std_path()),
    ) && let Ok(rel) = canon_path.strip_prefix(&canon_root)
    {
        return normalize_slashes(&rel.to_string_lossy());
    }
    normalize_slashes(path.as_str())
}

/// Relative display path if `path` resides under `root`, else `None`.
///
/// Avoids filesystem `canonicalize` syscalls for paths already matching `root`
/// or known to live under third-party `site-packages`/`dist-packages`.
pub(crate) fn relative_if_under_root(root: &SystemPath, path: &SystemPath) -> Option<String> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(normalize_slashes(rel.as_str()));
    }
    if crate::cache::path_str_is_third_party_python(path.as_str()) {
        return None;
    }
    if let (Ok(canon_root), Ok(canon_path)) = (
        dunce::canonicalize(root.as_std_path()),
        dunce::canonicalize(path.as_std_path()),
    ) && let Ok(rel) = canon_path.strip_prefix(&canon_root)
    {
        return Some(normalize_slashes(&rel.to_string_lossy()));
    }
    None
}

#[inline]
fn normalize_slashes(s: &str) -> String {
    if s.contains('\\') {
        s.replace('\\', "/")
    } else {
        s.to_string()
    }
}

pub(crate) fn module_name_from_relative(rel: &str) -> String {
    let owned;
    let mut path = if rel.contains('\\') {
        owned = rel.replace('\\', "/");
        owned.as_str()
    } else {
        rel
    };
    if let Some(stripped) = path.strip_suffix(".py") {
        path = stripped;
    }
    if let Some(stripped) = path.strip_suffix("/__init__") {
        path = stripped;
    }
    if path == "__init__" || path.is_empty() {
        return String::new();
    }
    path.replace('/', ".")
}
