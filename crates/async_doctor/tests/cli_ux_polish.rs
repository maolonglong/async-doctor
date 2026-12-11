//! Integration tests for P0/P1/P2 CLI UX polish, ergonomics, JSON contract, and multi-agent skills.

use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_async-doctor"));
    cmd.env_remove("VIRTUAL_ENV").env_remove("CONDA_PREFIX");
    let cache = std::env::temp_dir().join(format!(
        "async-doctor-ux-test-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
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
fn help_includes_examples_and_version_flags_print_version() {
    let help = bin().arg("--help").output().expect("run --help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Examples:"), "{help_text}");
    assert!(help_text.contains("--staged"), "{help_text}");
    assert!(help_text.contains("--json"), "{help_text}");
    assert!(help_text.contains("--color"), "{help_text}");

    let expected = format!("async-doctor {}", env!("CARGO_PKG_VERSION"));
    for flag in ["-v", "-V", "--version"] {
        let out = bin().arg(flag).output().expect("run version flag");
        assert!(out.status.success(), "{flag} failed");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
    }
}

#[test]
fn color_always_and_no_color_control_rich_tty_chrome_and_osc8_links() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("app.py"),
        concat!(
            "import time\n",
            "\n",
            "class OnlyAsyncCM:\n",
            "    async def __aenter__(self): return self\n",
            "    async def __aexit__(self, *args): return False\n",
            "\n",
            "async def handler():\n",
            "    time.sleep(1)\n",
            "    with OnlyAsyncCM():\n",
            "        pass\n",
        ),
    )
    .unwrap();

    // Rich mode via --color always emits ANSI escapes, score bar, icons, OSC-8 links,
    // and never duplicates `[sync-with-async-cm] sync-with-async-cm`.
    let rich = bin()
        .args(["--color", "always"])
        .arg(tmp.path())
        .output()
        .expect("run --color always");
    assert_eq!(rich.status.code(), Some(1));
    let rich_out = String::from_utf8_lossy(&rich.stdout);
    assert!(rich_out.contains("\x1b["), "expected ANSI escapes");
    assert!(
        rich_out.contains("\x1b]8;;https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md#blocking-sleep\x1b\\"),
        "expected OSC-8 hyperlink for rule docs:\n{rich_out}"
    );
    assert!(
        rich_out.contains('█') || rich_out.contains('░'),
        "expected score bar:\n{rich_out}"
    );
    assert!(rich_out.contains('✖'), "expected error icon:\n{rich_out}");
    assert!(
        !rich_out.contains("[sync-with-async-cm] sync-with-async-cm"),
        "rule header must not duplicate rule name:\n{rich_out}"
    );

    // --no-color overrides FORCE_COLOR=1 and CLICOLOR_FORCE=1.
    let plain = bin()
        .env("FORCE_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .arg("--no-color")
        .arg(tmp.path())
        .output()
        .expect("run --no-color");
    assert_eq!(plain.status.code(), Some(1));
    let plain_out = String::from_utf8_lossy(&plain.stdout);
    assert!(
        !plain_out.contains("\x1b["),
        "--no-color must emit zero ANSI escapes:\n{plain_out:?}"
    );
    assert!(
        !plain_out.contains("\x1b]8;;"),
        "--no-color must emit zero OSC-8 escapes:\n{plain_out:?}"
    );
    assert!(
        !plain_out.contains("site-packages "),
        "compact default environment must omit site-packages path wall:\n{plain_out}"
    );
    assert_eq!(
        plain_out
            .matches("  explain: async-doctor explain ")
            .count(),
        1,
        "explain command must appear once in Next footer:\n{plain_out}"
    );
    assert!(
        plain_out.contains("blocking-sleep") && plain_out.contains("sync-with-async-cm"),
        "batched Next explain must list all reported rules:\n{plain_out}"
    );

    // --verbose reveals full environment paths (`interpreter` / `site-packages`).
    let verbose = bin()
        .args(["--no-color", "--verbose"])
        .arg(tmp.path())
        .output()
        .expect("run --verbose");
    assert_eq!(verbose.status.code(), Some(1));
    let verbose_out = String::from_utf8_lossy(&verbose.stdout);
    assert!(
        verbose_out.contains("prefix ") || verbose_out.contains("interpreter "),
        "--verbose must include detailed environment paths:\n{verbose_out}"
    );
}

#[test]
fn clean_rich_output_shows_checkmark_and_full_score_bar() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("clean.py"),
        "async def ok():\n    return 1\n",
    )
    .unwrap();

    let rich = bin()
        .args(["--color", "always"])
        .arg(tmp.path())
        .output()
        .expect("run clean --color always");
    assert_eq!(rich.status.code(), Some(0));
    let out = String::from_utf8_lossy(&rich.stdout);
    assert!(out.contains("100") && out.contains("Great"), "{out}");
    assert!(out.contains("████████████████████"), "{out}");
    assert!(out.contains("✔ No findings"), "{out}");
}

#[test]
fn json_shorthand_explain_json_why_json_and_structured_json_errors() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("app.py"),
        "import time\n\nasync def handler():\n    time.sleep(1)\n",
    )
    .unwrap();

    // --json matches --format json.
    let short = bin().arg("--json").arg(tmp.path()).output().unwrap();
    let long = bin()
        .args(["--format", "json"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(short.status.code(), Some(1));
    assert_eq!(short.stdout, long.stdout);

    // explain --json (all rules) and batched explain --format json (deduplicated).
    let all_rules = bin().args(["explain", "--json"]).output().unwrap();
    assert_eq!(all_rules.status.code(), Some(0));
    let all_v: serde_json::Value = serde_json::from_slice(&all_rules.stdout).unwrap();
    assert_eq!(all_v["schemaVersion"], 2);
    assert!(all_v["rules"].as_array().unwrap().len() >= 15);

    let batch = bin()
        .args([
            "explain",
            "blocking-sleep",
            "dangling-task",
            "#blocking-sleep",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(batch.status.code(), Some(0));
    let batch_v: serde_json::Value = serde_json::from_slice(&batch.stdout).unwrap();
    let rules = batch_v["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["id"], "blocking-sleep");
    assert_eq!(rules[0]["actionability"], "guided-tradeoff");
    assert!(!rules[0]["doNot"].as_str().unwrap().is_empty());
    assert_eq!(rules[1]["id"], "dangling-task");

    // why --json shorthand.
    let why = bin()
        .args(["why", "app.py:4", "--json", "--path"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(why.status.code(), Some(0));
    let why_v: serde_json::Value = serde_json::from_slice(&why.stdout).unwrap();
    assert_eq!(why_v["findings"].as_array().unwrap().len(), 1);

    // Structured JSON error on invalid scan path and unknown explain rule.
    let bad_path = bin()
        .args(["--json", "/nonexistent/async-doctor-json-err-xyz"])
        .output()
        .unwrap();
    assert_eq!(bad_path.status.code(), Some(2));
    assert!(
        bad_path.stderr.is_empty(),
        "JSON error should go to stdout without raw stderr noise: {}",
        String::from_utf8_lossy(&bad_path.stderr)
    );
    let err_v: serde_json::Value = serde_json::from_slice(&bad_path.stdout).unwrap();
    assert_eq!(err_v["schemaVersion"], 2);
    assert!(err_v["error"].as_str().unwrap().contains("failed to scan"));

    let bad_rule = bin()
        .args(["explain", "no-such-rule", "--json"])
        .output()
        .unwrap();
    assert_eq!(bad_rule.status.code(), Some(2));
    let rule_err: serde_json::Value = serde_json::from_slice(&bad_rule.stdout).unwrap();
    assert!(rule_err["error"].as_str().unwrap().contains("unknown rule"));
}

#[test]
fn staged_flag_filters_only_cached_hunks_and_skips_when_nothing_staged() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "async-doctor@example.com"]);
    git(root, &["config", "user.name", "async-doctor"]);

    fs::write(
        root.join("legacy.py"),
        "import time\n\nasync def old_handler():\n    time.sleep(1)\n",
    )
    .unwrap();
    fs::write(root.join("clean.py"), "async def ok():\n    return 1\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);

    // Unstaged blocking edit only -> --staged skips because nothing is staged.
    fs::write(
        root.join("unstaged.py"),
        "import time\n\nasync def unstaged_fn():\n    time.sleep(1)\n",
    )
    .unwrap();
    let skipped = bin()
        .args(["--staged", "--json"])
        .arg(root)
        .output()
        .unwrap();
    assert_eq!(skipped.status.code(), Some(0));
    let skipped_v: serde_json::Value = serde_json::from_slice(&skipped.stdout).unwrap();
    assert_eq!(skipped_v["scope"]["status"], "skipped");
    assert_eq!(skipped_v["scope"]["base"], "staged");

    // Stage a new blocking file while keeping unstaged.py unstaged -> only staged file reported.
    fs::write(
        root.join("staged_file.py"),
        "import time\n\nasync def staged_fn():\n    time.sleep(2)\n",
    )
    .unwrap();
    git(root, &["add", "staged_file.py"]);

    let out = bin()
        .args(["--staged", "--json"])
        .arg(root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["scope"]["status"], "analyzed");
    let findings = v["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{v}");
    assert_eq!(findings[0]["entry"]["name"], "staged_fn");

    // --write-baseline + --staged must error (exit 2).
    let bl = root.join("bl.json");
    let bad = bin()
        .args(["--staged", "--write-baseline"])
        .arg(&bl)
        .arg(root)
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn multi_path_scans_shared_project_with_cross_module_resolution_and_disjoint_dirs() {
    // 1. Shared project: `a.py` calls helper in `helpers.py`; `c.py` is excluded.
    let shared = TempDir::new().unwrap();
    fs::write(
        shared.path().join("helpers.py"),
        "import time\n\ndef slow():\n    time.sleep(1)\n",
    )
    .unwrap();
    fs::write(
        shared.path().join("a.py"),
        "from helpers import slow\n\nasync def handler_a():\n    slow()\n",
    )
    .unwrap();
    fs::write(
        shared.path().join("b.py"),
        "import time\n\nasync def handler_b():\n    time.sleep(1)\n",
    )
    .unwrap();
    fs::write(
        shared.path().join("c.py"),
        "import time\n\nasync def handler_c():\n    time.sleep(1)\n",
    )
    .unwrap();

    let out = bin()
        .arg("--json")
        .arg(shared.path().join("a.py"))
        .arg(shared.path().join("b.py"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let entries: Vec<&str> = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["entry"]["name"].as_str().unwrap())
        .collect();
    assert!(
        entries.contains(&"handler_a"),
        "cross-module helper must resolve: {entries:?}"
    );
    assert!(entries.contains(&"handler_b"), "{entries:?}");
    assert!(
        !entries.contains(&"handler_c"),
        "unrequested c.py must be filtered out: {entries:?}"
    );

    // 2. Disjoint project directories under temp_dir: scanned separately and merged.
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    fs::write(
        dir_a.path().join("one.py"),
        "import time\n\nasync def from_one():\n    time.sleep(1)\n",
    )
    .unwrap();
    fs::write(
        dir_b.path().join("two.py"),
        "import time\n\nasync def from_two():\n    time.sleep(1)\n",
    )
    .unwrap();

    let merged = bin()
        .arg("--json")
        .arg(dir_a.path())
        .arg(dir_b.path())
        .output()
        .unwrap();
    assert_eq!(merged.status.code(), Some(1));
    let mv: serde_json::Value = serde_json::from_slice(&merged.stdout).unwrap();
    let m_entries: Vec<&str> = mv["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["entry"]["name"].as_str().unwrap())
        .collect();
    assert!(m_entries.contains(&"from_one"), "{m_entries:?}");
    assert!(m_entries.contains(&"from_two"), "{m_entries:?}");
    assert_eq!(mv["fileCount"], 2);
}

#[test]
fn install_skill_detects_existing_agent_directories_without_creating_unused_ones() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join(".cursor")).unwrap();
    fs::create_dir_all(tmp.path().join(".opencode")).unwrap();

    let out = bin()
        .args(["install-skill", "--path"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    assert!(
        tmp.path()
            .join(".agents/skills/async-doctor/SKILL.md")
            .is_file()
    );
    assert!(
        tmp.path()
            .join(".claude/skills/async-doctor/SKILL.md")
            .is_file()
    );
    assert!(
        tmp.path()
            .join(".cursor/skills/async-doctor/SKILL.md")
            .is_file()
    );
    assert!(
        tmp.path()
            .join(".opencode/skills/async-doctor/SKILL.md")
            .is_file()
    );
    // Must not create directories for undetected tools.
    assert!(!tmp.path().join(".windsurf").exists());
    assert!(!tmp.path().join(".codex").exists());

    #[cfg(unix)]
    {
        for dir in [".claude", ".cursor", ".opencode"] {
            let target = fs::read_link(tmp.path().join(dir).join("skills/async-doctor")).unwrap();
            assert_eq!(
                target,
                std::path::PathBuf::from("../../.agents/skills/async-doctor")
            );
        }
    }
}
