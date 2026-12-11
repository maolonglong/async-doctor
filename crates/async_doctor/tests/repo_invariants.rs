//! Executable repository invariants (replacing prose rules and external doc/length scripts).
//!
//! Enforces:
//! - Hard 800-line ceiling on `crates/**/*.rs`
//! - Crate dependency boundaries (only `async_doctor_ty` depends on `ty_*`/`ruff_*`/`salsa`,
//!   all pinned with exact `=` versions sharing one release)
//! - Zero-config CLI surface (no `--config` file flag)
//! - `pyproject.toml` sdist packaging of `skills/async-doctor/SKILL.md`
//! - Markdown relative link / `#anchor` integrity and `AGENTS.md` size/path freshness

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_RUST_LINES: usize = 800;
const MAX_AGENTS_MD_LINES: usize = 100;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

#[test]
fn no_crate_rust_source_exceeds_800_lines() {
    let workspace_crates = repo_root().join("crates");
    let mut offenders = Vec::new();

    fn walk(dir: &Path, offenders: &mut Vec<(String, usize)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|s| s.to_str()) == Some("target") {
                    continue;
                }
                walk(&path, offenders);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let lines = text.lines().count();
                if lines > MAX_RUST_LINES {
                    offenders.push((path.display().to_string(), lines));
                }
            }
        }
    }

    assert!(
        workspace_crates.join("async_doctor_core").is_dir(),
        "expected workspace crates dir at {}",
        workspace_crates.display()
    );
    walk(&workspace_crates, &mut offenders);
    offenders.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(
        offenders.is_empty(),
        "Rust source files exceed {MAX_RUST_LINES} lines:\n{}",
        offenders
            .iter()
            .map(|(p, n)| format!("  {p}: {n} lines"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn parse_toml(path: &Path) -> toml::Value {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    toml::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

fn crate_dep_names(manifest: &toml::Value) -> BTreeSet<String> {
    let mut deps = BTreeSet::new();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(tbl) = manifest.get(section).and_then(toml::Value::as_table) {
            deps.extend(tbl.keys().cloned());
        }
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for cfg in targets.values() {
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(tbl) = cfg.get(section).and_then(toml::Value::as_table) {
                    deps.extend(tbl.keys().cloned());
                }
            }
        }
    }
    deps
}

#[test]
fn crate_dependency_boundaries_and_exact_ty_ruff_pins() {
    let root = repo_root();
    let workspace = parse_toml(&root.join("Cargo.toml"));
    let ws_deps = workspace
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .expect("[workspace.dependencies]");

    let mut astral_versions = BTreeSet::new();
    for (name, spec) in ws_deps {
        if name.starts_with("ty_") || name.starts_with("ruff_") {
            let ver = match spec {
                toml::Value::String(s) => s.as_str(),
                toml::Value::Table(t) => t
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_else(|| panic!("{name} missing version")),
                _ => panic!("unexpected dependency spec for {name}"),
            };
            assert!(
                ver.starts_with('='),
                "{name} must use an exact `=` version pin, got `{ver}`"
            );
            astral_versions.insert(ver.to_string());
        }
    }
    assert_eq!(
        astral_versions.len(),
        1,
        "all ty_*/ruff_* workspace deps must share one exact pin, found {astral_versions:?}"
    );

    let is_astral = |d: &str| d.starts_with("ty_") || d.starts_with("ruff_") || d == "salsa";

    for (crate_name, forbidden_internal) in [
        (
            "async_doctor_core",
            vec!["async_doctor_ty", "async_doctor_rules"],
        ),
        ("async_doctor_rules", vec!["async_doctor_ty"]),
        ("async_doctor", vec![]),
    ] {
        let manifest = parse_toml(&root.join("crates").join(crate_name).join("Cargo.toml"));
        let deps = crate_dep_names(&manifest);
        let astral_leaks: Vec<_> = deps.iter().filter(|d| is_astral(d)).collect();
        assert!(
            astral_leaks.is_empty(),
            "{crate_name} must not depend on ty_*/ruff_*/salsa (only async_doctor_ty may): {astral_leaks:?}"
        );
        for forbidden in forbidden_internal {
            assert!(
                !deps.contains(forbidden),
                "{crate_name} must not depend on {forbidden}"
            );
        }
    }
}

#[test]
fn cli_stays_zero_config() {
    let out = Command::new(env!("CARGO_BIN_EXE_async-doctor"))
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(
        !help.contains("--config"),
        "async-doctor must stay zero-config (no --config flag in --help):\n{help}"
    );
}

#[test]
fn packaging_includes_product_skill_in_sdist() {
    let root = repo_root();
    let pyproject = parse_toml(&root.join("pyproject.toml"));
    let maturin = pyproject
        .get("tool")
        .and_then(|t| t.get("maturin"))
        .and_then(toml::Value::as_table)
        .expect("[tool.maturin]");

    let includes = maturin
        .get("include")
        .and_then(toml::Value::as_array)
        .expect("[tool.maturin].include");
    let has_skill_sdist = includes.iter().any(|entry| {
        let Some(tbl) = entry.as_table() else {
            return false;
        };
        let path_ok =
            tbl.get("path").and_then(toml::Value::as_str) == Some("skills/async-doctor/SKILL.md");
        let fmt_ok = match tbl.get("format") {
            Some(toml::Value::String(s)) => s == "sdist",
            Some(toml::Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("sdist")),
            _ => false,
        };
        path_ok && fmt_ok
    });
    assert!(
        has_skill_sdist,
        "pyproject.toml [tool.maturin].include must bundle skills/async-doctor/SKILL.md in sdist"
    );

    if let Some(excludes) = maturin.get("exclude").and_then(toml::Value::as_array) {
        assert!(
            !excludes.iter().any(|v| v.as_str() == Some("skills/**")),
            "pyproject.toml must not exclude skills/**"
        );
    }
}

fn prose_lines(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut fenced = false;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if !fenced {
            out.push((idx + 1, line));
        }
    }
    out
}

fn strip_code_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
        } else if !in_code {
            out.push(ch);
        }
    }
    out
}

fn markdown_links(line: &str) -> Vec<String> {
    let clean = strip_code_spans(line);
    let bytes = clean.as_bytes();
    let mut links = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && (i == 0 || bytes[i - 1] != b'!')
            && let Some(close_bracket) = clean[i + 1..].find(']').map(|k| i + 1 + k)
            && bytes.get(close_bracket + 1) == Some(&b'(')
            && let Some(close_paren) = clean[close_bracket + 2..]
                .find(')')
                .map(|k| close_bracket + 2 + k)
        {
            let raw = clean[close_bracket + 2..close_paren].trim();
            let target = raw.split_whitespace().next().unwrap_or("");
            if !target.is_empty() {
                links.push(target.to_string());
            }
            i = close_paren + 1;
            continue;
        }
        i += 1;
    }
    links
}

fn heading_slug(heading: &str) -> String {
    let mut out = String::new();
    for ch in heading.trim().trim_end_matches('#').trim().chars() {
        if matches!(ch, '`' | '*' | '[' | ']' | '(' | ')') {
            continue;
        }
        let lower = ch.to_lowercase().to_string();
        for lc in lower.chars() {
            if lc.is_alphanumeric() || lc == '_' || lc == '-' {
                out.push(lc);
            } else if lc == ' ' {
                out.push('-');
            }
        }
    }
    out
}

fn anchors_of(path: &Path, cache: &mut BTreeMap<PathBuf, BTreeSet<String>>) -> BTreeSet<String> {
    if let Some(found) = cache.get(path) {
        return found.clone();
    }
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for (_, line) in prose_lines(&text) {
        let hashes = line.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
            let base = heading_slug(&line[hashes + 1..]);
            let count = seen.entry(base.clone()).or_insert(0);
            let anchor = if *count == 0 {
                base
            } else {
                format!("{base}-{count}")
            };
            *count += 1;
            out.insert(anchor);
        }
    }
    cache.insert(path.to_path_buf(), out.clone());
    out
}

fn tracked_files(root: &Path) -> Vec<PathBuf> {
    let out = Command::new("git")
        .args(["ls-files", "-co", "--exclude-standard"])
        .current_dir(root)
        .output()
        .expect("git ls-files");
    assert!(out.status.success(), "git ls-files failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .filter(|rel| {
            let p = root.join(rel);
            p.is_file() || p.is_symlink()
        })
        .collect()
}

#[test]
fn markdown_links_and_agents_paths_resolve() {
    let root = repo_root();
    let files = tracked_files(&root);
    let mut known_paths: BTreeSet<String> = BTreeSet::new();
    for rel in &files {
        known_paths.insert(rel.to_string_lossy().replace('\\', "/"));
        let mut cur = rel.parent();
        while let Some(p) = cur {
            if p.as_os_str().is_empty() {
                break;
            }
            known_paths.insert(p.to_string_lossy().replace('\\', "/"));
            cur = p.parent();
        }
    }

    let docs: Vec<&PathBuf> = files
        .iter()
        .filter(|rel| {
            if rel.extension().and_then(|s| s.to_str()) != Some("md") {
                return false;
            }
            let s = rel.to_string_lossy();
            if s.starts_with(".agents/skills/") || s.starts_with("fixtures/") {
                return false;
            }
            rel.components().count() == 1
                || s.starts_with("docs/")
                || s == "skills/async-doctor/SKILL.md"
        })
        .collect();

    let mut anchor_cache = BTreeMap::new();
    let mut errors = Vec::new();

    for rel in docs {
        let abs = root.join(rel);
        if abs.is_symlink() {
            continue;
        }
        let text = fs::read_to_string(&abs).unwrap();
        if rel == Path::new("AGENTS.md") {
            let lines = text.lines().count();
            if lines > MAX_AGENTS_MD_LINES {
                errors.push(format!(
                    "AGENTS.md has {lines} lines (limit {MAX_AGENTS_MD_LINES})"
                ));
            }
            for (line_no, line) in prose_lines(&text) {
                let mut rest = line;
                while let Some(start) = rest.find('`') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('`') else {
                        break;
                    };
                    let tok = after[..end].trim().trim_end_matches('/');
                    rest = &after[end + 1..];
                    if tok.is_empty()
                        || tok.starts_with(['-', '@', '~'])
                        || tok.chars().any(|c| " <>*$()=:{}|,'\"".contains(c))
                    {
                        continue;
                    }
                    let has_path_ext = matches!(
                        Path::new(tok).extension().and_then(|s| s.to_str()),
                        Some("md" | "py" | "rs" | "toml" | "json" | "yml" | "yaml" | "sh")
                    );
                    if !tok.contains('/') && !has_path_ext {
                        continue;
                    }
                    if !known_paths.contains(tok)
                        && !known_paths.iter().any(|k| k.ends_with(&format!("/{tok}")))
                    {
                        errors.push(format!(
                            "AGENTS.md:{line_no}: stale path `{tok}` does not exist"
                        ));
                    }
                }
            }
        }

        for (line_no, line) in prose_lines(&text) {
            for target in markdown_links(line) {
                if target.contains("://") || target.starts_with("mailto:") || target.contains('<') {
                    continue;
                }
                let (path_part, anchor) = match target.split_once('#') {
                    Some((p, a)) => (p, Some(a)),
                    None => (target.as_str(), None),
                };
                let dest = if path_part.is_empty() {
                    abs.clone()
                } else if let Some(stripped) = path_part.strip_prefix('/') {
                    root.join(stripped)
                } else {
                    abs.parent().unwrap().join(path_part)
                };
                if !dest.exists() {
                    errors.push(format!(
                        "{}:{line_no}: broken link `{target}`",
                        rel.display()
                    ));
                } else if let Some(anchor) = anchor
                    && dest.extension().and_then(|s| s.to_str()) == Some("md")
                {
                    let anchors = anchors_of(&dest, &mut anchor_cache);
                    if !anchors.contains(&anchor.to_lowercase()) {
                        errors.push(format!(
                            "{}:{line_no}: broken anchor `#{anchor}` in {}",
                            rel.display(),
                            dest.strip_prefix(&root).unwrap_or(&dest).display()
                        ));
                    }
                }
            }
        }
    }

    assert!(
        errors.is_empty(),
        "Markdown / AGENTS.md invariant failures:\n{}",
        errors.join("\n")
    );
}

#[test]
fn ci_toolchain_matches_rust_toolchain_toml() {
    let root = repo_root();
    let toolchain = parse_toml(&root.join("rust-toolchain.toml"));
    let channel = toolchain
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(toml::Value::as_str)
        .expect("rust-toolchain.toml [toolchain].channel");
    let expected = format!("RUST_TOOLCHAIN: {channel}");

    for rel in [".github/workflows/ci.yml", ".github/workflows/release.yml"] {
        let text = fs::read_to_string(root.join(rel)).expect(rel);
        assert!(
            text.contains(&expected),
            "{rel} must pin `{expected}` to match rust-toolchain.toml"
        );
    }
}
