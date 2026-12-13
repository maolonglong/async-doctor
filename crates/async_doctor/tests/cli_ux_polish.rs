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
    fs::create_dir_all(tmp.path().join(".venv/lib/python3.12/site-packages")).unwrap();
    fs::write(tmp.path().join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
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

    // Rich mode via --color always emits ANSI escapes, icons, OSC-8 links,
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
    assert!(!rich_out.contains(['█', '░']), "{rich_out}");
    assert!(
        rich_out.contains("2 findings at 2 sink sites"),
        "{rich_out}"
    );
    assert_eq!(
        rich_out.matches("async-doctor why ").count(),
        1,
        "{rich_out}"
    );
    assert!(rich_out.find("async-doctor why ").unwrap() < rich_out.find("Next:").unwrap());
    assert!(
        rich_out.lines().last().unwrap().contains("Score "),
        "{rich_out}"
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
fn clean_rich_output_shows_checkmark_and_numeric_score_in_footer() {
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
    let footer = out.lines().last().unwrap();
    assert!(
        footer.contains("Scanned 1 file · 1 async entry in "),
        "{out}"
    );
    assert!(footer.contains("Score 100/100"), "{out}");
    assert!(!out.contains(['█', '░']), "{out}");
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
    assert!(!rules[0]["guardrails"].as_str().unwrap().is_empty());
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
fn staged_rejects_unstaged_analysis_inputs_but_not_unrelated_edits() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let svc = root.join("svc");
    fs::create_dir(&svc).unwrap();
    git(root, &["init", "-b", "main"]);
    let app = svc.join("app.py");
    let clean = "import time\nasync def main():\n    pass\n";
    let blocking = "import time\nasync def main():\n    time.sleep(1)\n";
    fs::write(&app, clean).unwrap();
    fs::write(
        svc.join("helper.py"),
        "import time\ndef slow(): time.sleep(1)\n",
    )
    .unwrap();
    fs::write(root.join("pyproject.toml"), "[project]\nname = 'svc'\n").unwrap();
    fs::write(root.join(".gitignore"), "").unwrap();
    fs::write(root.join("other.py"), clean).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);

    // Even a dirty tracked Python file must not block a docs-only commit.
    fs::write(&app, blocking).unwrap();
    fs::write(svc.join("README.md"), "staged docs\n").unwrap();
    git(root, &["add", "svc/README.md"]);
    let skipped = bin()
        .args(["--staged", "--json"])
        .arg(&svc)
        .output()
        .unwrap();
    assert_eq!(skipped.status.code(), Some(0));
    let doc: serde_json::Value = serde_json::from_slice(&skipped.stdout).unwrap();
    assert_eq!(doc["scope"]["status"], "skipped");

    // The index contains a finding, but the working tree matches HEAD.
    git(root, &["add", "svc/app.py"]);
    fs::write(&app, clean).unwrap();
    let dirty = bin()
        .args(["--staged", "--json", "--fail-on", "none"])
        .arg(&app)
        .output()
        .unwrap();
    assert_eq!(dirty.status.code(), Some(2));
    assert!(dirty.stderr.is_empty());
    let doc: serde_json::Value = serde_json::from_slice(&dirty.stdout).unwrap();
    let error = doc["error"].as_str().unwrap();
    assert!(
        error.contains("--staged") && error.contains("unstaged"),
        "{doc}"
    );
    assert!(
        error.contains("svc/app.py") && error.contains("stash"),
        "{doc}"
    );

    // Neither docs nor Python files outside the scan root affect this scan.
    fs::write(&app, blocking).unwrap();
    fs::write(svc.join("README.md"), "more docs\n").unwrap();
    fs::write(root.join("other.py"), blocking).unwrap();
    let out = bin()
        .args(["--staged", "--json"])
        .arg(&svc)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["findings"][0]["rule"], "blocking-sleep");

    // Analysis also reads imported helpers and ancestor project configuration.
    fs::write(&app, "from helper import slow\nasync def main(): slow()\n").unwrap();
    git(root, &["add", "svc/app.py"]);
    for file in ["svc/helper.py", "pyproject.toml", ".gitignore"] {
        if file == ".gitignore" {
            fs::write(root.join(file), "svc/app.py\n").unwrap();
        } else {
            fs::remove_file(root.join(file)).unwrap();
        }
        let out = bin().arg("--staged").arg(&svc).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains("unstaged") && error.contains(file),
            "{error}"
        );
        git(root, &["checkout", "--", file]);
    }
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
    let sarif = bin()
        .args(["--format", "sarif"])
        .arg(shared.path().join("a.py"))
        .arg(shared.path().join("b.py"))
        .output()
        .unwrap();
    assert_eq!(sarif.status.code(), Some(1));
    let doc: serde_json::Value = serde_json::from_slice(&sarif.stdout).unwrap();
    assert_eq!(doc["runs"][0]["results"].as_array().unwrap().len(), 2);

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
        concat!(
            "import missing_from_second_root\n",
            "import time\n\nasync def from_two():\n    time.sleep(1)\n",
            "def schema():\n    acc = object\n    for t in (int, str, bytes, bool):\n        acc |= t\n",
        ),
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
    assert_eq!(
        mv["environment"]["limitedInferenceFiles"],
        serde_json::json!(["two.py"])
    );
    assert_eq!(mv["environment"]["unresolvedThirdParty"], 1);
    let coverage = String::from_utf8_lossy(&merged.stderr);
    assert!(coverage.contains("missing_from_second_root"), "{coverage}");
    assert!(
        coverage.contains("files with limited inference: 1"),
        "{coverage}"
    );
    assert_eq!(mv["sinkSites"].as_array().unwrap().len(), 2);
    assert_eq!(mv["entrySummaries"].as_array().unwrap().len(), 2);

    // Even when ids and paths are distinct, one SARIF source root cannot cover both.
    let sarif = bin()
        .args(["--format", "sarif"])
        .arg(dir_a.path())
        .arg(dir_b.path())
        .output()
        .unwrap();
    assert_eq!(sarif.status.code(), Some(2));
    assert!(sarif.stdout.is_empty());
    let error = String::from_utf8_lossy(&sarif.stderr);
    assert!(
        error.contains("SARIF") && error.contains("separately"),
        "{error}"
    );
}

#[test]
fn disjoint_scans_reject_duplicate_ids_and_ambiguous_sink_paths_before_baselining() {
    let left = TempDir::new().unwrap();
    let right = TempDir::new().unwrap();
    let baseline = left.path().join("baseline.json");
    fs::write(
        left.path().join("app.py"),
        "import time\nasync def fetch(): time.sleep(1)\n",
    )
    .unwrap();

    // Changing only the entry name avoids the id collision, but the two
    // unrelated app.py:2 sinks would still collapse to one summary.
    for (name, reason) in [
        ("fetch", "duplicate diagnostic id"),
        ("other", "ambiguous path"),
    ] {
        fs::write(
            right.path().join("app.py"),
            format!("import time\nasync def {name}(): time.sleep(1)\n"),
        )
        .unwrap();
        let mut cmd = bin();
        cmd.arg("--json").arg(left.path()).arg(right.path());
        if name == "fetch" {
            cmd.arg("--write-baseline").arg(&baseline);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(!baseline.exists());
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let error = doc["error"].as_str().unwrap();
        assert!(error.contains(reason), "{doc}");
        assert!(
            error.contains("app.py") && error.contains("separately"),
            "{doc}"
        );
    }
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

#[test]
fn ssl_zoneinfo_protocol_label_why_unresolved_and_grouped_summaries() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("app.py"),
        "\
import asyncio
import sqlite3
import ssl
import threading
from zoneinfo import ZoneInfo

class AsyncGate:
    async def __aenter__(self):
        return self
    async def __aexit__(self, *args):
        return False

def query_db(path: str):
    conn = sqlite3.connect(path)
    cur = conn.cursor()
    cur.execute('SELECT 1')
    return cur.fetchone()

def write_blob(path: str, data: bytes):
    with open(path, 'wb') as f:
        f.write(data)

async def route_a(cb):
    query_db('a.db')
    cb()

async def route_b():
    query_db('a.db')
    write_blob('out.bin', b'hi')
    ssl.create_default_context()
    ZoneInfo('UTC')
    t = threading.Thread(target=lambda: None)
    t.start()
    with AsyncGate():
        pass
    asyncio.create_task(asyncio.sleep(0))  # async-doctor: ignore[dangling-task]: intentional test waiver
",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("tests")).unwrap();
    fs::write(
        tmp.path().join("tests/test_app.py"),
        "from app import query_db\n\ndef test_query():\n    query_db('x.db')\n",
    )
    .unwrap();

    // 1. JSON scan checks: ssl finding, ZoneInfo + Thread.start candidates, protocol label,
    //    entrySummaries, suppressedAdvice, and test-only sync callers excluded.
    let json_out = bin().args(["--json"]).arg(tmp.path()).output().unwrap();
    assert_eq!(json_out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    let findings = v["findings"].as_array().unwrap();
    let candidates = v["candidates"].as_array().unwrap();
    assert!(
        findings.iter().any(|f| f["rule"] == "blocking-file"
            && f["chain"].to_string().contains("create_default_context")),
        "expected ssl.create_default_context finding: {findings:?}"
    );
    assert!(
        candidates
            .iter()
            .any(|c| c["rule"] == "blocking-file" && c["reason"] == "tzdata-cold-load"),
        "expected ZoneInfo candidate: {candidates:?}"
    );
    assert!(
        candidates
            .iter()
            .any(|c| c["rule"] == "blocking-lock" && c["reason"] == "thread-start-wait"),
        "expected Thread.start candidate: {candidates:?}"
    );
    let proto = findings
        .iter()
        .find(|f| f["rule"] == "sync-with-async-cm")
        .expect("sync-with-async-cm finding");
    let proto_res = proto["chain"].as_array().unwrap().last().unwrap()["resolution"]
        .as_str()
        .unwrap();
    assert!(
        proto_res.starts_with("protocol error ") && !proto_res.contains("blocking sink"),
        "protocol finding must not be labeled blocking sink: {proto_res}"
    );
    assert_eq!(
        v["suppressedAdvice"], 1,
        "suppressed advice count must appear in JSON: {v}"
    );
    let entries = v["entrySummaries"].as_array().unwrap();
    assert!(
        entries.len() >= 2,
        "expected entrySummaries for route_a and route_b: {entries:?}"
    );
    // Test-only sync caller in tests/test_app.py must not be counted as a production sync caller.
    for site in v["sinkSites"].as_array().unwrap() {
        assert!(
            site.get("syncCallerCount").is_none(),
            "test-only sync caller leaked into production syncCallerCount: {site}"
        );
    }

    // 2. Grouped text output checks: Top choke, by entry summary, merged open+write labels.
    let txt_out = bin().arg(tmp.path()).output().unwrap();
    assert_eq!(txt_out.status.code(), Some(1));
    let txt = String::from_utf8_lossy(&txt_out.stdout);
    assert!(
        txt.contains("Top choke:"),
        "expected cross-group Top choke:\n{txt}"
    );
    assert!(
        txt.contains("by entry:"),
        "expected by entry summary:\n{txt}"
    );
    assert!(
        txt.contains("builtins.open") && txt.contains("io.BufferedWriter.write"),
        "expected merged open+write labels in grouped header:\n{txt}"
    );
    assert!(
        txt.contains("Candidates (")
            && txt.contains("[candidate:blocking-file] (tzdata-cold-load)")
            && txt.contains("[candidate:blocking-lock] (thread-start-wait)"),
        "expected compact candidate preview in default grouped text:\n{txt}"
    );

    // 2b. `explain blocking-file` clarifies async-branch evidence boundary.
    let exp_out = bin().args(["explain", "blocking-file"]).output().unwrap();
    assert_eq!(exp_out.status.code(), Some(0));
    let exp_s = String::from_utf8_lossy(&exp_out.stdout);
    assert!(
        exp_s.contains("async-branch") && exp_s.contains("os.set_blocking"),
        "explain blocking-file should clarify async-branch and non-blocking pipe/PTY fds:\n{exp_s}"
    );

    // 3. `why` on unresolved dynamic callback `cb()` (line 25) surfaces it transparently!
    let why_txt = bin()
        .args(["why", "app.py:25", "--path"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(why_txt.status.code(), Some(0));
    let why_s = String::from_utf8_lossy(&why_txt.stdout);
    assert!(
        why_s.contains("Unresolved dynamic call") && why_s.contains("not proven safe"),
        "why on dynamic callback must explain unresolved call:\n{why_s}"
    );

    let why_json_out = bin()
        .args(["why", "app.py:25", "--json", "--path"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert_eq!(why_json_out.status.code(), Some(0));
    let why_j: serde_json::Value = serde_json::from_slice(&why_json_out.stdout).unwrap();
    assert_eq!(why_j["surfacedFromHiddenUnresolved"], true);
    assert!(
        !why_j["candidates"].as_array().unwrap().is_empty(),
        "why --json must include surfaced unresolved candidate: {why_j}"
    );
}
