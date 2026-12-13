//! `async-doctor install-skill` subcommand.
//!
//! Installs the bundled `skills/async-doctor/SKILL.md` into a target project's
//! `.agents/skills/async-doctor/SKILL.md`, creates a relative symlink at
//! `.claude/skills/async-doctor -> ../../.agents/skills/async-doctor` (Unix;
//! directory copy on Windows), and mirrors the link into any detected project
//! agent directories (`.cursor/`, `.windsurf/`, `.opencode/`, `.codex/`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use async_doctor_core::EXIT_OK;

const BUNDLED_SKILL_MD: &str = include_str!("../../../skills/async-doctor/SKILL.md");
const REL_SYMLINK_TARGET: &str = "../../.agents/skills/async-doctor";

/// Optional project-level agent directories that receive a skill link when the
/// parent tool directory already exists in the project.
const OPTIONAL_AGENT_DIRS: &[(&str, &str)] = &[
    ("Cursor", ".cursor"),
    ("Windsurf", ".windsurf"),
    ("OpenCode", ".opencode"),
    ("Codex", ".codex"),
];

struct SkillTarget {
    label: &'static str,
    skills_dir: PathBuf,
    link_path: PathBuf,
}

enum LinkOutcome {
    Linked,
    UpdatedCopy,
    SkippedUserDir,
}

pub fn run_install_skill(target_root: &Path, force: bool) -> anyhow::Result<ExitCode> {
    let agents_skill_dir = target_root.join(".agents/skills/async-doctor");
    let skill_file = agents_skill_dir.join("SKILL.md");
    let targets = discover_skill_targets(target_root);

    let skill_meta = std::fs::symlink_metadata(&skill_file).ok();
    let skill_is_symlink = skill_meta
        .as_ref()
        .is_some_and(|m| m.file_type().is_symlink());
    let skill_exists = skill_meta.is_some();
    let skill_differs = skill_is_symlink
        || (skill_exists
            && std::fs::read_to_string(&skill_file)
                .map(|existing| existing != BUNDLED_SKILL_MD)
                .unwrap_or(true));
    let conflicting_targets: Vec<&SkillTarget> = targets
        .iter()
        .filter(|t| link_path_conflicts(&t.link_path))
        .collect();

    if !force && (skill_differs || !conflicting_targets.is_empty()) {
        if skill_differs {
            println!(
                "skip: `{}` already exists and differs from the bundled skill; re-run with --force to overwrite",
                skill_file.display()
            );
        }
        for target in conflicting_targets {
            println!(
                "skip: `{}` already exists and is not the expected skill link; re-run with --force to replace (a real directory is never deleted — move it aside first)",
                target.link_path.display()
            );
        }
        return Ok(ExitCode::from(EXIT_OK as u8));
    }

    ensure_no_symlink_ancestors(target_root, Path::new(".agents/skills/async-doctor"))?;
    std::fs::create_dir_all(&agents_skill_dir)
        .with_context(|| format!("failed to create `{}`", agents_skill_dir.display()))?;
    if skill_is_symlink {
        remove_replaceable_link_path(&skill_file)?;
    }
    std::fs::write(&skill_file, BUNDLED_SKILL_MD)
        .with_context(|| format!("failed to write `{}`", skill_file.display()))?;

    let mut linked_notes = Vec::new();
    let mut skipped_notes = Vec::new();

    for target in &targets {
        match install_target_link(target, &agents_skill_dir)? {
            LinkOutcome::Linked => {
                linked_notes.push(format!("{}", target.link_path.display()));
            }
            LinkOutcome::UpdatedCopy => {
                linked_notes.push(format!(
                    "updated {} skill copy at {}",
                    target.label,
                    target.link_path.display()
                ));
            }
            LinkOutcome::SkippedUserDir => {
                skipped_notes.push(format!(
                    "skipped {} link because `{}` is a real directory with user content (move it aside and re-run to create the symlink — install-skill never deletes unrelated user files)",
                    target.label,
                    target.link_path.display()
                ));
            }
        }
    }

    if !skipped_notes.is_empty() {
        println!(
            "installed skill: {}; {}",
            skill_file.display(),
            skipped_notes.join("; ")
        );
    } else if linked_notes.len() == 1 && linked_notes[0].starts_with("updated ") {
        println!(
            "installed skill: {} ({})",
            skill_file.display(),
            linked_notes[0]
        );
    } else {
        println!(
            "installed skill: {} (linked from {})",
            skill_file.display(),
            linked_notes.join(", ")
        );
    }

    Ok(ExitCode::from(EXIT_OK as u8))
}

fn discover_skill_targets(target_root: &Path) -> Vec<SkillTarget> {
    let mut targets = vec![SkillTarget {
        label: "Claude",
        skills_dir: target_root.join(".claude/skills"),
        link_path: target_root.join(".claude/skills/async-doctor"),
    }];
    for &(label, dir) in OPTIONAL_AGENT_DIRS {
        let root_dir = target_root.join(dir);
        if root_dir.is_dir() {
            let skills_dir = root_dir.join("skills");
            let link_path = skills_dir.join("async-doctor");
            targets.push(SkillTarget {
                label,
                skills_dir,
                link_path,
            });
        }
    }
    targets
}

fn install_target_link(
    target: &SkillTarget,
    agents_skill_dir: &Path,
) -> anyhow::Result<LinkOutcome> {
    if let Some(target_root) = agents_skill_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        && let Ok(rel) = target.skills_dir.strip_prefix(target_root)
    {
        ensure_no_symlink_ancestors(target_root, rel)?;
    }
    std::fs::create_dir_all(&target.skills_dir)
        .with_context(|| format!("failed to create `{}`", target.skills_dir.display()))?;

    if is_real_directory(&target.link_path) {
        if is_managed_skill_copy(&target.link_path) {
            update_managed_skill_copy(&target.link_path, agents_skill_dir)?;
            return Ok(LinkOutcome::UpdatedCopy);
        }
        return Ok(LinkOutcome::SkippedUserDir);
    }

    remove_replaceable_link_path(&target.link_path)?;
    create_skill_link(&target.link_path, agents_skill_dir)?;
    Ok(LinkOutcome::Linked)
}

fn is_real_directory(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.is_dir() && !meta.file_type().is_symlink()
}

/// A skill directory we previously installed as a directory copy: contains
/// only `SKILL.md` (no extra user files). Safe to update in place.
fn is_managed_skill_copy(path: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    let mut saw_skill = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == *"SKILL.md" && entry.file_type().is_ok_and(|ft| ft.is_file()) {
            saw_skill = true;
            continue;
        }
        return false;
    }
    saw_skill
}

fn update_managed_skill_copy(link_path: &Path, agents_skill_dir: &Path) -> anyhow::Result<()> {
    std::fs::copy(
        agents_skill_dir.join("SKILL.md"),
        link_path.join("SKILL.md"),
    )
    .with_context(|| {
        format!(
            "failed to update SKILL.md in managed skill copy `{}`",
            link_path.display()
        )
    })?;
    Ok(())
}

/// True when a target skill link exists and is not already the expected
/// relative symlink (Unix) or an up-to-date managed directory copy (Windows).
fn link_path_conflicts(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return std::fs::read_link(path)
            .map(|target| target != Path::new(REL_SYMLINK_TARGET))
            .unwrap_or(true);
    }
    if meta.is_file() || !meta.is_dir() {
        return true;
    }
    if is_managed_skill_copy(path) {
        let existing = path.join("SKILL.md");
        return std::fs::read_to_string(existing)
            .map(|c| c != BUNDLED_SKILL_MD)
            .unwrap_or(true);
    }
    true
}

/// Remove a symlink or plain file at a skill link path. Never deletes a real
/// directory tree (user files).
fn remove_replaceable_link_path(path: &Path) -> anyhow::Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        std::fs::remove_file(path)
            .with_context(|| format!("failed to remove existing `{}`", path.display()))?;
    } else if meta.is_dir() {
        anyhow::bail!(
            "`{}` is a real directory; move or remove it manually before installing",
            path.display()
        );
    }
    Ok(())
}

#[cfg(unix)]
fn create_skill_link(link_path: &Path, _agents_skill_dir: &Path) -> anyhow::Result<()> {
    std::os::unix::fs::symlink(REL_SYMLINK_TARGET, link_path).with_context(|| {
        format!(
            "failed to symlink `{}` -> `{REL_SYMLINK_TARGET}`",
            link_path.display()
        )
    })
}

#[cfg(not(unix))]
fn create_skill_link(link_path: &Path, agents_skill_dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(link_path)
        .with_context(|| format!("failed to create `{}`", link_path.display()))?;
    std::fs::copy(
        agents_skill_dir.join("SKILL.md"),
        link_path.join("SKILL.md"),
    )
    .with_context(|| format!("failed to copy SKILL.md into `{}`", link_path.display()))?;
    Ok(())
}

fn ensure_no_symlink_ancestors(base: &Path, rel: &Path) -> anyhow::Result<()> {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            anyhow::bail!(
                "refusing to traverse symlink directory `{}` during skill install",
                cur.display()
            );
        }
    }
    Ok(())
}
