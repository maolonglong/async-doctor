//! Path matching helpers — component-aware, never bare string suffix.

use std::path::{Component, Path, PathBuf};

/// Resolve a CLI path to an absolute path.
///
/// Bare relative names like `good.py` have parent `""`, which breaks directory
/// walks for suppressions. Absolute form makes `parent()` a real directory.
/// Does not resolve symlinks (so a scan root that is a symlink stays that path
/// for `why --path` rewriting).
pub fn resolve_cli_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Normalize separators and drop a leading `./`, preserving a single leading `/`
/// for absolute Unix paths (never producing `//home/...`).
pub fn normalize_path(p: &str) -> String {
    let p = p.replace('\\', "/");
    let trimmed = p.trim_start_matches("./");
    let mut has_root = false;
    let mut parts = Vec::new();
    for c in PathBuf::from(trimmed).components() {
        match c {
            Component::RootDir => has_root = true,
            Component::CurDir => {}
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    let joined = parts.join("/");
    if has_root {
        format!("/{joined}")
    } else {
        joined
    }
}

/// True when `a` and `b` name the same file, allowing a longer path to end with
/// the shorter path **on full path components** (`pkg/a.py` ≡ `src/pkg/a.py`),
/// but never `a.py` ≡ `data.py`.
pub fn paths_equal(a: &str, b: &str) -> bool {
    let a = normalize_path(a);
    let b = normalize_path(b);
    if a == b {
        return true;
    }
    let a_comps: Vec<&str> = a.split('/').filter(|s| !s.is_empty()).collect();
    let b_comps: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    if a_comps.is_empty() || b_comps.is_empty() {
        return false;
    }
    if a_comps.len() <= b_comps.len() {
        b_comps[b_comps.len() - a_comps.len()..] == a_comps[..]
    } else {
        a_comps[a_comps.len() - b_comps.len()..] == b_comps[..]
    }
}

/// Format a scan path for embedding in a runnable `why` command.
///
/// Prefer a path relative to the process cwd (or the path as given) — never an
/// absolute machine path, so JSON/`why` stays portable across agents/CI.
///
/// When the only relative form would climb out of cwd with a long `../` chain
/// (common when scanning an absolute symlink from a nested cwd), prefer the
/// original relative CLI path when available, otherwise a short leaf-preserving
/// relative form that still names the scan target.
pub fn cli_path_arg(path: &Path) -> String {
    let display = relative_to_cwd(path);
    let s = if display.as_os_str().is_empty() {
        ".".to_string()
    } else {
        display.display().to_string().replace('\\', "/")
    };
    let s = if s.starts_with("..") {
        // Prefer a compact, runnable relative form: basename of the scan
        // target when that collapses the climb (symlink leaf / project dir).
        shorten_climbing_relative(path, &s)
    } else {
        s
    };
    if s.chars().any(|c| c.is_whitespace()) {
        format!("\"{s}\"")
    } else {
        s
    }
}

/// When `relative` climbs out of cwd, try a shorter relative spelling.
fn shorten_climbing_relative(path: &Path, relative: &str) -> String {
    // If the user (or resolve_cli_path) left a symlink leaf, prefer that leaf
    // name when cwd is the symlink's parent — `link` instead of `../tmp/x/link`.
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent_abs = dunce_canonicalize_or_absolute(parent);
        if let Ok(cwd) = std::env::current_dir() {
            let cwd = dunce_canonicalize_or_absolute(&cwd);
            if parent_abs == cwd {
                return name.to_string_lossy().replace('\\', "/");
            }
            // cwd is a child of the symlink's parent: produce a short relative
            // from cwd up to parent then down to the leaf.
            let via_parent = relative_from(&parent_abs.join(name), &cwd);
            let via = via_parent.display().to_string().replace('\\', "/");
            if via.matches("..").count() < relative.matches("..").count() {
                return via;
            }
        }
    }
    relative.to_string()
}

/// Relativize `path` against the current working directory when possible.
///
/// Absolute paths canonicalize the *parent* only so a venv's `bin/python`
/// symlink is not resolved to the base interpreter. Symlinked scan roots keep
/// their leaf name so `why --path` does not rewrite to the real target.
pub fn relative_to_cwd(path: &Path) -> PathBuf {
    // Prefer the user-supplied relative path as-is (already portable).
    if !path.is_absolute() {
        if path.as_os_str().is_empty() {
            return PathBuf::from(".");
        }
        return path.to_path_buf();
    }
    let abs = absolute_keep_leaf(path);
    let Ok(cwd) = std::env::current_dir() else {
        return abs;
    };
    let cwd = dunce_canonicalize_or_absolute(&cwd);
    relative_from(&abs, &cwd)
}

/// Make `path` absolute without resolving the leaf symlink.
fn absolute_keep_leaf(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            let parent_abs = dunce_canonicalize_or_absolute(parent);
            match path.file_name() {
                Some(name) => parent_abs.join(name),
                None => parent_abs,
            }
        }
        _ => absolute_nofollow(path),
    }
}

fn dunce_canonicalize_or_absolute(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| absolute_nofollow(path))
}

fn absolute_nofollow(path: &Path) -> PathBuf {
    if path.is_absolute() {
        // Strip Windows verbatim prefixes when present without resolving.
        dunce::simplified(path).to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Compute a relative path from `base` to `path` (both absolute).
///
/// When two absolute paths share only the filesystem root (for example `/tmp/x`
/// scanned from `/home/user/workspace`), keep the clean absolute path rather
/// than climbing to `/` with `../../../tmp/x`, which breaks as soon as the
/// command is copied into another working directory.
fn relative_from(path: &Path, base: &Path) -> PathBuf {
    let path_comps: Vec<_> = path.components().collect();
    let base_comps: Vec<_> = base.components().collect();
    let common = path_comps
        .iter()
        .zip(base_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let has_shared_dir = path_comps
        .iter()
        .take(common)
        .any(|c| matches!(c, Component::Normal(_)));
    if !has_shared_dir {
        return path.to_path_buf();
    }
    let mut out = PathBuf::new();
    for _ in common..base_comps.len() {
        out.push("..");
    }
    for c in &path_comps[common..] {
        out.push(*c);
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Relativize an absolute filesystem path for human display when under cwd.
///
/// Paths that would climb out of cwd (e.g. system `/usr/...`) stay absolute so
/// the environment banner does not print awkward `../usr` forms. The leaf
/// component is never symlink-resolved (venv `bin/python` stays as such).
pub fn display_fs_path(path: &str) -> String {
    let p = Path::new(path);
    let rel = relative_to_cwd(p);
    let s = rel.display().to_string().replace('\\', "/");
    if s.starts_with("..") {
        absolute_keep_leaf(p)
            .display()
            .to_string()
            .replace('\\', "/")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_py_does_not_match_data_py() {
        assert!(!paths_equal("a.py", "data.py"));
        assert!(!paths_equal("data.py", "a.py"));
    }

    #[test]
    fn normalize_path_preserves_single_leading_slash() {
        assert_eq!(normalize_path("/home/user/app.py"), "/home/user/app.py");
        assert_eq!(normalize_path("./app/mod.py"), "app/mod.py");
    }

    #[cfg(unix)]
    #[test]
    fn relative_from_keeps_absolute_when_only_root_is_shared() {
        assert_eq!(
            relative_from(Path::new("/tmp/case25"), Path::new("/home/user/workspace")),
            PathBuf::from("/tmp/case25")
        );
        assert_eq!(
            relative_from(
                Path::new("/home/user/repo/fixtures/m1"),
                Path::new("/home/user/repo/crates/async_doctor")
            ),
            PathBuf::from("../../fixtures/m1")
        );
    }

    #[test]
    fn component_suffix_match() {
        assert!(paths_equal("pkg/a.py", "src/pkg/a.py"));
        assert!(paths_equal("src/pkg/a.py", "pkg/a.py"));
        assert!(paths_equal("a.py", "a.py"));
        assert!(!paths_equal("a.py", "pkg/data.py"));
    }

    #[test]
    fn cli_path_arg_prefers_relative() {
        let cwd = std::env::current_dir().unwrap();
        let abs = cwd.join("fixtures").join("m1_multihop");
        let arg = cli_path_arg(&abs);
        assert!(
            !arg.starts_with('/') && !arg.starts_with("\\\\?\\"),
            "why --path must not be absolute/verbatim: {arg}"
        );
        assert!(
            arg.contains("m1_multihop"),
            "expected fixtures/m1_multihop-style relative path, got {arg}"
        );
    }

    #[test]
    fn cli_path_arg_symlink_leaf_from_parent_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("real_project");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("app.py"), "async def h():\n    return 1\n").unwrap();
        let link = tmp.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(not(unix))]
        {
            // No symlink privilege required: just check absolute under parent.
            std::fs::create_dir_all(&link).unwrap();
            std::fs::write(link.join("app.py"), "async def h():\n    return 1\n").unwrap();
        }

        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(tmp.path()).unwrap();
        let arg = cli_path_arg(&std::path::absolute(&link).unwrap());
        std::env::set_current_dir(&prev).unwrap();
        assert_eq!(
            arg, "link",
            "from the symlink parent, why --path should be the leaf name, got {arg}"
        );
    }

    #[test]
    fn display_fs_path_keeps_venv_python_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let venv_bin = tmp.path().join("bin");
        std::fs::create_dir_all(&venv_bin).unwrap();
        let link = venv_bin.join("python");
        // Point at a real file so is_file/symlink_metadata work.
        let target = tmp.path().join("real-python");
        std::fs::write(&target, b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&target, &link).unwrap();

        let shown = display_fs_path(link.to_str().unwrap());
        assert!(
            shown.contains("bin/python") || shown.ends_with("python"),
            "must keep venv leaf, not resolve to real-python: {shown}"
        );
        assert!(
            !shown.contains("real-python"),
            "must not follow symlink: {shown}"
        );
    }
}
