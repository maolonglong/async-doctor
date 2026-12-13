//! End-to-end CLI regressions from deep audit: multi-repo `--changed` scope,
//! git option-injection & 0-hunk rename handling, `SharedRoot` symlink display
//! and sibling suppression isolation, `why` hidden unresolved candidates on
//! finding lines, and `install-skill` symlink hardening.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use tempfile::TempDir;

static CACHE_SEQ: AtomicU64 = AtomicU64::new(0);

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_async-doctor"));
    cmd.env("NO_COLOR", "1");
    cmd.env_remove("VIRTUAL_ENV").env_remove("CONDA_PREFIX");
    let seq = CACHE_SEQ.fetch_add(1, Ordering::Relaxed);
    let cache = std::env::temp_dir().join(format!(
        "async-doctor-cli-rev-cache-{}-{seq}",
        std::process::id(),
    ));
    let _ = fs::create_dir_all(&cache);
    cmd.env("XDG_CACHE_HOME", cache);
    cmd
}

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "async-doctor")
        .env("GIT_AUTHOR_EMAIL", "async-doctor@users.noreply.github.com")
        .env("GIT_COMMITTER_NAME", "async-doctor")
        .env(
            "GIT_COMMITTER_EMAIL",
            "async-doctor@users.noreply.github.com",
        )
        .status()
        .expect("run git");
    assert!(st.success(), "git {args:?} failed");
}

#[test]
fn multi_repo_changed_merges_scope_blocks_option_injection_and_detects_zero_hunk_rename() {
    let tmp = TempDir::new().unwrap();
    let repo_clean = tmp.path().join("repo_clean");
    let repo_dirty = tmp.path().join("repo_dirty");
    for repo in [&repo_clean, &repo_dirty] {
        fs::create_dir_all(repo).unwrap();
        git(repo, &["init", "-b", "main"]);
        fs::write(
            repo.join("app.py"),
            "import time\nasync def legacy():\n    time.sleep(1)\n",
        )
        .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "init"]);
    }
    fs::write(
        repo_dirty.join("fresh.py"),
        "import time\nasync def dirty_entry():\n    time.sleep(1)\n",
    )
    .unwrap();

    // 1. Disjoint multi-repo --changed merges Skipped + Analyzed -> Analyzed.
    let multi = bin()
        .args(["--json", "--changed"])
        .arg(&repo_clean)
        .arg(&repo_dirty)
        .output()
        .expect("run multi --changed");
    assert_eq!(multi.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&multi.stdout).unwrap();
    assert_eq!(v["scope"]["status"].as_str(), Some("analyzed"));
    let findings = v["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["entry"]["name"].as_str(), Some("dirty_entry"));

    // 2. Leading `-` ref (`--changed=--output=...`) is rejected before invoking git diff.
    let evil_out = tmp.path().join("must_not_exist_diff_output");
    let inj = bin()
        .arg("--json")
        .arg(format!("--changed=--output={}", evil_out.display()))
        .arg(&repo_clean)
        .output()
        .expect("run option injection attempt");
    assert!(
        !evil_out.exists(),
        "--changed=-... must never execute git diff option"
    );
    let stderr = String::from_utf8_lossy(&inj.stderr);
    assert!(
        stderr.contains("ref must not start with `-`"),
        "stderr: {stderr}"
    );
    let vinj: Value = serde_json::from_slice(&inj.stdout).unwrap();
    assert_eq!(vinj["scope"]["status"].as_str(), Some("full-fallback"));

    // 3. 100% pure `git mv` rename (0 hunks) is still treated as changed.
    git(&repo_clean, &["mv", "app.py", "renamed.py"]);
    let mv_out = bin()
        .args(["--json", "--changed"])
        .arg(&repo_clean)
        .output()
        .expect("run --changed after git mv");
    assert_eq!(mv_out.status.code(), Some(1));
    let vmv: Value = serde_json::from_slice(&mv_out.stdout).unwrap();
    assert_eq!(vmv["scope"]["status"].as_str(), Some("analyzed"));
    assert_eq!(vmv["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        vmv["findings"][0]["entry"]["file"].as_str(),
        Some("renamed.py")
    );
}

#[test]
fn why_surfaces_hidden_unresolved_candidate_on_same_line_as_finding() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("app.py"),
        concat!(
            "import time\n",
            "async def handler(reg: dict, key: str):\n",
            "    time.sleep(1); reg[key]()\n",
        ),
    )
    .unwrap();

    let out = bin()
        .args(["why", "app.py:3", "--json", "--path"])
        .arg(tmp.path())
        .output()
        .expect("run why --json");
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["findings"].as_array().unwrap().len(),
        1,
        "expected blocking-sleep finding on line 3: {v}"
    );
    assert_eq!(
        v["candidates"].as_array().unwrap().len(),
        1,
        "why must also surface hidden unresolved candidate on line 3 without --show-unresolved: {v}"
    );
}

#[cfg(unix)]
#[test]
fn shared_root_preserves_symlink_path_and_isolates_sibling_suppressions() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let real_proj = tmp.path().join("real_proj");
    fs::create_dir_all(&real_proj).unwrap();
    fs::write(
        real_proj.join("a.py"),
        "import time\nasync def fa():\n    time.sleep(1)\n",
    )
    .unwrap();
    fs::write(real_proj.join("b.py"), "async def fb():\n    return 1\n").unwrap();
    fs::write(
        real_proj.join("sibling.py"),
        concat!(
            "async def fsib():\n",
            "    return 1  # async-doctor: ignore[blocking-sleep]: unused sibling\n",
            "    # async-doctor: ignore[blocking-http]\n",
        ),
    )
    .unwrap();

    let sym_proj = tmp.path().join("sym_proj");
    symlink(&real_proj, &sym_proj).unwrap();

    let text_out = bin()
        .arg("--no-color")
        .arg(sym_proj.join("a.py"))
        .arg(sym_proj.join("b.py"))
        .output()
        .expect("run text SharedRoot");
    assert_eq!(text_out.status.code(), Some(1));
    let expected_sym = tmp.path().canonicalize().unwrap().join("sym_proj");
    let stdout = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        stdout.contains(&format!("--path {}", expected_sym.display())),
        "SharedRoot why hint must preserve symlink root:\n{stdout}"
    );
    let stderr = String::from_utf8_lossy(&text_out.stderr);
    assert!(
        !stderr.contains("sibling.py"),
        "unrequested sibling missing-reason pragma must not warn: {stderr}"
    );

    let json_out = bin()
        .arg("--json")
        .arg(sym_proj.join("a.py"))
        .arg(sym_proj.join("b.py"))
        .output()
        .expect("run json SharedRoot");
    let v: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(
        v["unusedSuppressions"].as_array().unwrap().len(),
        0,
        "unrequested sibling unused suppression must not leak into SharedRoot report: {v}"
    );
}

#[cfg(unix)]
#[test]
fn install_skill_refuses_symlinks_without_following_targets_and_rejects_symlink_ancestors() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();

    // 1. Dangling symlink at SKILL.md: skipped without --force, unlinked (not followed) with --force.
    let ws1 = tmp.path().join("ws_dangling");
    let skill_dir1 = ws1.join(".agents/skills/async-doctor");
    fs::create_dir_all(&skill_dir1).unwrap();
    let dangling_target = tmp.path().join("dangling_target.md");
    let skill_md1 = skill_dir1.join("SKILL.md");
    symlink(&dangling_target, &skill_md1).unwrap();

    let no_force = bin()
        .current_dir(&ws1)
        .arg("install-skill")
        .output()
        .expect("install-skill dangling without --force");
    assert_eq!(no_force.status.code(), Some(0));
    assert!(
        !dangling_target.exists(),
        "must not write through dangling symlink"
    );
    assert!(
        skill_md1
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );

    let forced = bin()
        .current_dir(&ws1)
        .args(["install-skill", "--force"])
        .output()
        .expect("install-skill dangling with --force");
    assert_eq!(forced.status.code(), Some(0));
    assert!(
        !dangling_target.exists(),
        "--force must unlink symlink before writing rather than following it"
    );
    assert!(skill_md1.symlink_metadata().unwrap().file_type().is_file());

    // 2. Existing symlink to outside sentinel file: sentinel never overwritten even with --force.
    let ws2 = tmp.path().join("ws_existing_sym");
    let skill_dir2 = ws2.join(".agents/skills/async-doctor");
    fs::create_dir_all(&skill_dir2).unwrap();
    let sentinel = tmp.path().join("outside_sentinel.txt");
    fs::write(&sentinel, b"DO_NOT_OVERWRITE").unwrap();
    symlink(&sentinel, skill_dir2.join("SKILL.md")).unwrap();

    let forced2 = bin()
        .current_dir(&ws2)
        .args(["install-skill", "--force"])
        .output()
        .expect("install-skill existing symlink with --force");
    assert_eq!(forced2.status.code(), Some(0));
    assert_eq!(fs::read(&sentinel).unwrap(), b"DO_NOT_OVERWRITE");

    // 3. Symlinked ancestor directory under target root is rejected with exit 2.
    let ws3 = tmp.path().join("ws_sym_ancestor");
    fs::create_dir_all(ws3.join(".agents")).unwrap();
    let outside_dir = tmp.path().join("outside_skills_dir");
    fs::create_dir_all(&outside_dir).unwrap();
    symlink(&outside_dir, ws3.join(".agents/skills")).unwrap();

    let anc = bin()
        .current_dir(&ws3)
        .args(["install-skill", "--force"])
        .output()
        .expect("install-skill symlink ancestor");
    assert_eq!(anc.status.code(), Some(2));
    assert!(!outside_dir.join("async-doctor").exists());
}
