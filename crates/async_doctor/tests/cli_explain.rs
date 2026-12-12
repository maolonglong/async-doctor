//! CLI integration: `explain` / `why`, chain + docsAnchor in JSON, exit codes.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_async-doctor"));
    cmd.env_remove("VIRTUAL_ENV").env_remove("CONDA_PREFIX");
    // Isolated cache: caller XDG_CACHE_HOME / prior runs must not affect results.
    let cache = std::env::temp_dir().join(format!(
        "async-doctor-test-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&cache);
    cmd.env("XDG_CACHE_HOME", cache);
    cmd
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures")
        .join(name)
        .canonicalize()
        .expect("fixture path")
}

#[test]
fn why_keeps_the_scan_root_symlink_from_its_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let link = tmp.path().join("link");
    #[cfg(unix)]
    {
        let target = tmp.path().join("real_project");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(target, &link).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::create_dir(&link).unwrap();
    std::fs::write(
        link.join("app.py"),
        "import time\nasync def h(): time.sleep(1)\n",
    )
    .unwrap();

    let out = bin()
        .current_dir(tmp.path())
        .arg("--json")
        .arg(link)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{:?}", out);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let why = report["findings"][0]["why"].as_str().unwrap();
    let mut args = why.split_whitespace().skip_while(|arg| *arg != "--path");
    assert_eq!(args.nth(1), Some("link"), "{why}");
}

#[test]
fn explain_blocking_sleep_describes_problem_without_prescribing_a_repair() {
    let out = bin()
        .args(["explain", "blocking-sleep"])
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("blocking-sleep"));
    assert!(stdout.contains("time.sleep"));
    assert!(!stdout.contains("How to fix"), "{stdout}");
    assert!(!stdout.contains("to_thread"), "{stdout}");
    assert!(stdout.contains("#blocking-sleep"));
    assert!(stdout.contains(
        "https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md#blocking-sleep"
    ));
}

#[test]
fn explain_unknown_rule_exits_2() {
    let out = bin()
        .args(["explain", "not-a-real-rule"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown rule"), "{stderr}");
}

#[test]
fn explain_accepts_hash_anchor() {
    let out = bin()
        .args(["explain", "#blocking-http"])
        .output()
        .expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("blocking-http"));
    assert!(stdout.contains("HTTP"));
    assert!(!stdout.contains("How to fix"), "{stdout}");
}

#[test]
fn explain_states_evidence_boundary_and_pre_edit_checks() {
    let out = bin()
        .args(["explain", "blocking-db"])
        .output()
        .expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[blocking]"), "{stdout}");
    assert!(stdout.contains("What this proves"), "{stdout}");
    assert!(stdout.contains("Does not prove"), "{stdout}");
    assert!(stdout.contains("Check before editing"), "{stdout}");
    assert!(stdout.contains("commit or rollback"), "{stdout}");
    assert!(!stdout.contains("How to fix"), "{stdout}");
}

#[test]
fn explain_without_rule_lists_every_rule_with_its_kind() {
    let out = bin().arg("explain").output().expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Rules table + blank line + "Candidate reasons:" header + every candidate reason doc.
    assert_eq!(
        stdout.lines().count(),
        async_doctor_rules::RULE_DOCS.len() + 2 + async_doctor_rules::CANDIDATE_REASON_DOCS.len(),
        "{stdout}"
    );
    for (id, kind) in [
        ("blocking-sleep", "blocking"),
        ("unawaited-coroutine", "protocol"),
        ("dangling-task", "advice"),
        ("unresolved-call", "candidate"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|l| l.split_whitespace().take(2).eq([id, kind])),
            "{id} {kind}: {stdout}"
        );
    }
    for reason in [
        "cheap-path-op",
        "thread-start-wait",
        "tzdata-cold-load",
        "short-lock",
    ] {
        assert!(
            stdout.lines().any(|l| l
                .split_whitespace()
                .take(2)
                .eq([reason, "candidate-reason"])),
            "missing candidate reason {reason}: {stdout}"
        );
    }
    let json_out = bin().args(["explain", "--json"]).output().expect("json");
    assert!(json_out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(
        v["candidateReasons"].as_array().unwrap().len(),
        async_doctor_rules::CANDIDATE_REASON_DOCS.len()
    );
}

#[test]
fn json_includes_docs_url_chain_resolution_and_runnable_why() {
    let dir = fixture("m1_multihop");
    let out = bin()
        .args(["--format", "json"])
        .arg(&dir)
        .output()
        .expect("run");
    assert_eq!(
        out.status.code(),
        Some(1),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(v["schemaVersion"], 2);
    assert!(v.get("environment").is_some(), "missing environment: {v}");
    assert!(
        v["advice"].is_array()
            && v["skipped"].is_array()
            && v["sinkSites"].is_array()
            && v["locationLessCandidates"].is_array()
            && v["unusedSuppressions"].is_array()
            && v["unresolvedSummary"].is_array()
            && v.get("hiddenUnresolvedCandidates").is_some()
            && v.get("omittedNonProductionEntries").is_some(),
        "stable top-level arrays/counts required: {v}"
    );
    let finding = &v["findings"][0];
    assert_eq!(finding["rule"], "blocking-sleep");
    assert_eq!(finding["fix"]["hint"], "");
    assert!(
        finding["fix"]["fixGroupId"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(finding["docsAnchor"], "#blocking-sleep");
    assert!(
        finding["docsUrl"]
            .as_str()
            .unwrap()
            .starts_with("https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md#"),
        "{}",
        finding["docsUrl"]
    );
    let chain = finding["chain"].as_array().expect("chain");
    assert!(chain.len() >= 2, "expected multi-hop chain, got {chain:?}");
    assert!(
        chain.iter().any(|s| s["resolution"]
            .as_str()
            .map(|r| !r.is_empty())
            .unwrap_or(false)),
        "expected resolution on at least one hop: {chain:?}"
    );
    let why = finding["why"].as_str().expect("why");
    assert!(why.starts_with("async-doctor why "), "{why}");
    assert!(why.contains(" --path "), "why must include --path: {why}");
    let path_arg = why.split(" --path ").nth(1).unwrap_or("");
    assert!(
        !path_arg.is_empty() && !path_arg.starts_with('/'),
        "why must use a relative --path, got {why}"
    );
    // Plain async def entries serialize as async_def, never opaque "other".
    assert_ne!(finding["entry"]["label"], "other");
    let label = finding["entry"]["label"].as_str().unwrap_or("");
    assert!(
        label == "async_def" || label == "route" || label == "lifecycle" || label == "task",
        "unexpected label {label}"
    );
}

#[test]
fn text_default_is_grouped_expand_lists_all() {
    let dir = fixture("m1_multihop");
    let grouped = bin().arg(&dir).output().expect("run");
    assert_eq!(grouped.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&grouped.stdout);
    assert!(
        stdout.contains("Environment:"),
        "must report interpreter/venv: {stdout}"
    );
    assert!(
        (stdout.contains("sink site") || stdout.contains("sink sites"))
            && (stdout.contains("finding") || stdout.contains("findings")),
        "summary must lead with sink sites then findings: {stdout}"
    );
    // Sink sites come before findings in the lead line.
    let lead = stdout.lines().find(|l| l.starts_with("Found ")).unwrap();
    let sink_pos = lead.find("sink site").unwrap();
    let finding_pos = lead.find("finding").unwrap();
    assert!(
        sink_pos < finding_pos,
        "sink sites must precede findings: {lead}"
    );
    assert!(
        stdout.contains("diagnostic group") || stdout.contains("sink site"),
        "{stdout}"
    );
    assert!(stdout.contains("async def handler"));
    assert!(!stdout.contains("fix:"), "{stdout}");
    assert!(!stdout.contains("Top fix:"), "{stdout}");
    assert!(!stdout.contains("clears "), "{stdout}");
    // Single-site groups stay concise: no redundant `top sinks` wrapper or repeated per-group `docs:` URLs.
    assert!(!stdout.contains("top sinks"), "{stdout}");
    assert!(!stdout.contains("  docs: https://"), "{stdout}");
    assert!(
        stdout.contains("explain: async-doctor explain blocking-sleep"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("other  handler"),
        "entry kind 'other' must not print: {stdout}"
    );

    let expanded = bin().args(["--expand"]).arg(&dir).output().expect("run");
    let exp = String::from_utf8_lossy(&expanded.stdout);
    assert!(exp.contains("why: async-doctor why "));
    assert!(exp.contains(" --path "));
    assert!(exp.contains("explain: async-doctor explain blocking-sleep"));
    assert!(!exp.contains("fix:"), "{exp}");
}

#[test]
fn why_locates_multihop_sink_with_resolution() {
    let dir = fixture("m1_multihop");
    let json = bin()
        .args(["--format", "json"])
        .arg(&dir)
        .output()
        .expect("run");
    let v: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let why = v["findings"][0]["why"].as_str().unwrap();
    // `async-doctor why helpers.py:5 --path /abs`
    let rest = why.strip_prefix("async-doctor why ").unwrap();
    let location = rest.split_whitespace().next().unwrap();

    let out = bin()
        .args(["why", location, "--path"])
        .arg(&dir)
        .output()
        .expect("run");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Evidence for "));
    assert!(stdout.contains("blocking-sleep"));
    assert!(stdout.contains("Hop resolution:"));
    assert!(
        stdout.contains("blocking sink") || stdout.contains("resolved call"),
        "{stdout}"
    );
    assert!(!stdout.contains("How to fix"), "{stdout}");

    let json = bin()
        .args(["why", location, "--format", "json", "--path"])
        .arg(&dir)
        .output()
        .expect("run why json");
    assert_eq!(json.status.code(), Some(0));
    let why_json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(why_json["findings"][0]["fix"]["hint"], "");
    assert_eq!(why_json["rules"][0]["fix"], "");
    assert_eq!(why_json["rules"][0]["actionability"], "guided-tradeoff");
    assert!(
        !why_json["rules"][0]["guardrails"]
            .as_str()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn why_path_components_not_string_suffix() {
    // Create a tiny project where `a.py:3` must not match a finding in `data.py`.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("data.py"),
        "import time\n\nasync def handler():\n    time.sleep(1)\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("a.py"),
        "async def other():\n    return 1\n",
    )
    .unwrap();

    let out = bin()
        .args(["why", "a.py:3", "--path"])
        .arg(tmp.path())
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("No findings"), "{stdout}");
}

#[test]
fn why_miss_exits_0() {
    let dir = fixture("m1_multihop");
    let out = bin()
        .args(["why", "nope.py:999", "--path"])
        .arg(&dir)
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("No findings"));
}

#[test]
fn clean_fixture_exits_0() {
    let file = fixture("negative_sync.py");
    let out = bin().arg(&file).output().expect("run");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn invalid_path_exits_2() {
    let out = bin()
        .arg("/nonexistent/async-doctor-path-xyz")
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn protocol_corrections_do_not_require_converting_a_sync_api() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("app.py"),
        r#"class OnlyAsyncCM:
    async def __aenter__(self): return self
    async def __aexit__(self, *args): return False

async def rows():
    yield 7

def sync_api():
    with OnlyAsyncCM():
        pass
    for row in rows():
        pass

async def direct():
    with OnlyAsyncCM():
        pass
    for row in rows():
        pass

async def via_sync_api():
    sync_api()
"#,
    )
    .unwrap();
    let out = bin()
        .args(["--format", "json"])
        .arg(dir.path())
        .output()
        .expect("run protocol boundaries");
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["complete"], true);
    let findings = report["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 4, "{report}");
    for finding in findings {
        let hint = finding["fix"]["hint"].as_str().unwrap();
        match finding["entry"]["name"].as_str().unwrap() {
            "direct" => assert!(!hint.is_empty(), "{finding}"),
            "via_sync_api" => assert!(hint.is_empty(), "{finding}"),
            entry => panic!("unexpected entry {entry}: {finding}"),
        }
    }

    for (location, has_correction) in [
        ("app.py:9", false),
        ("app.py:11", false),
        ("app.py:15", true),
        ("app.py:17", true),
    ] {
        let out = bin()
            .args(["why", location, "--format", "json", "--path"])
            .arg(dir.path())
            .output()
            .expect("run contextual why json");
        assert_eq!(out.status.code(), Some(0), "{location}");
        let why: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(why["findings"].as_array().unwrap().len(), 1, "{why}");
        assert_eq!(why["rules"].as_array().unwrap().len(), 1, "{why}");
        assert_eq!(
            !why["rules"][0]["fix"].as_str().unwrap().is_empty(),
            has_correction,
            "{location}: {why}"
        );

        let out = bin()
            .args(["why", location, "--path"])
            .arg(dir.path())
            .output()
            .expect("run contextual why text");
        assert_eq!(out.status.code(), Some(0), "{location}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("Hop resolution:"), "{text}");
        assert_eq!(text.contains("How to fix"), has_correction, "{text}");
    }
}

#[test]
fn explain_supports_multiple_rules_deduplicated_and_grouped_text_shows_agent_commands() {
    let out = bin()
        .args([
            "explain",
            "blocking-sleep",
            "dangling-task",
            "#blocking-sleep",
        ])
        .output()
        .expect("run batched explain");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.matches("blocking-sleep — ").count(), 1, "{stdout}");
    assert_eq!(stdout.matches("dangling-task — ").count(), 1, "{stdout}");
    assert!(stdout.contains("[guided-tradeoff]"), "{stdout}");
    assert!(stdout.contains("Guardrails"), "{stdout}");
    assert!(!stdout.contains("\nDo not\n"), "{stdout}");

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("app.py"),
        "import time\n\nasync def handler(flag: bool):\n    if flag:\n        time.sleep(1)\n",
    )
    .unwrap();
    let grouped = bin().arg(dir.path()).output().expect("run grouped text");
    assert_eq!(grouped.status.code(), Some(1));
    let text = String::from_utf8_lossy(&grouped.stdout);
    assert!(
        text.contains("explain: async-doctor explain blocking-sleep"),
        "grouped text must show explain command:\n{text}"
    );
    assert!(
        text.contains("why: async-doctor why app.py:5"),
        "grouped text must show why command:\n{text}"
    );
    assert!(
        text.contains("conditions: async-branch"),
        "grouped text must show example conditions:\n{text}"
    );
}

#[test]
fn round3_cli_explain_reasons_why_fixes_and_grouped_text_clarity() {
    // 1. `explain <candidate-reason>`, `#reason`, and badge prefixes (`candidate:` / `advice:`) work.
    let reason_txt = bin()
        .args([
            "explain",
            "import-cold-load",
            "cheap-path-op",
            "thread-start-wait",
            "tzdata-cold-load",
            "#metadata",
            "candidate:blocking-cpu",
            "advice:dangling-task",
        ])
        .output()
        .expect("explain reason text");
    assert_eq!(reason_txt.status.code(), Some(0));
    let txt = String::from_utf8_lossy(&reason_txt.stdout);
    for needle in [
        "import-cold-load",
        "cheap-path-op",
        "thread-start-wait",
        "tzdata-cold-load",
        "metadata —",
        "blocking-cpu —",
        "dangling-task —",
        "[candidate-reason]",
    ] {
        assert!(txt.contains(needle), "missing `{needle}` in:\n{txt}");
    }

    let reason_json = bin()
        .args(["explain", "import-cold-load", "--json"])
        .output()
        .expect("explain reason json");
    assert_eq!(reason_json.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&reason_json.stdout).unwrap();
    assert_eq!(v["candidateReasons"][0]["reason"], "import-cold-load");

    // 2. Project with: missing third-party module, multiline offload, two sinks on one line,
    //    multi-hop candidate, and a test file (non-production entry).
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("app.py"),
        concat!(
            "import asyncio\n",
            "import importlib\n",
            "import sqlite3\n",
            "import nonexistent_pkg_r3\n\n",
            "def load_mod(name: str):\n",
            "    return importlib.import_module(name)\n\n",
            "def query_db(path: str):\n",
            "    conn = sqlite3.connect(path)\n",
            "    return conn.execute('SELECT 1').fetchall()\n\n",
            "async def handler(path: str, name: str):\n",
            "    rows = query_db(path)\n",
            "    mod = load_mod(name)\n",
            "    return rows, mod\n\n",
            "async def multiline_block(path: str):\n",
            "    return query_db(\n",
            "        path,\n",
            "    )\n",
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tests/test_app.py"),
        "import time\n\nasync def test_helper():\n    time.sleep(0.01)\n",
    )
    .unwrap();

    // Default output: missing module name shown, first hop of candidate shown, consistent sink counts.
    let scan = bin().arg(dir.path()).output().expect("scan");
    assert_eq!(scan.status.code(), Some(1));
    let out = String::from_utf8_lossy(&scan.stdout);
    assert!(
        out.contains("nonexistent_pkg_r3"),
        "default output must name missing third-party module:\n{out}"
    );
    assert!(
        out.contains("app.py:15  load_mod(name)"),
        "default candidate output must show editable first hop:\n{out}"
    );
    assert!(
        out.contains("explain: async-doctor explain blocking-db blocking-file import-cold-load"),
        "Next: explain must include candidate reason ids:\n{out}"
    );
    // Top choke, header, and by-entry all agree on 3 sink sites (connect, execute, fetchall).
    assert!(
        out.contains("Found 3 sink sites")
            && out.contains("3 findings, 3 sink sites")
            && out.contains("3 sink sites)"),
        "sink site counts must agree across header, by-entry, and Top choke:\n{out}"
    );

    // `why` matches interior line of a multiline call (`query_db(\n    path,\n)` on lines 19-21).
    let why_multiline = bin()
        .args(["why", "app.py:20", "--path"])
        .arg(dir.path())
        .output()
        .expect("why multiline");
    assert_eq!(why_multiline.status.code(), Some(0));
    let why_ml_txt = String::from_utf8_lossy(&why_multiline.stdout);
    assert!(
        why_ml_txt.contains("multiline_block") && why_ml_txt.contains("query_db(path,)"),
        "why must match interior line of multiline call and show collapsed snippet:\n{why_ml_txt}"
    );

    // `why` on a candidate site includes the candidate reason explanation in both text and JSON.
    let why_cand_txt = bin()
        .args(["why", "app.py:7", "--path"])
        .arg(dir.path())
        .output()
        .expect("why candidate text");
    assert_eq!(why_cand_txt.status.code(), Some(0));
    let wc_txt = String::from_utf8_lossy(&why_cand_txt.stdout);
    assert!(
        wc_txt.contains("Candidate reason `import-cold-load`"),
        "why text must explain candidate reason inline:\n{wc_txt}"
    );
    let why_cand_json = bin()
        .args(["why", "app.py:7", "--json", "--path"])
        .arg(dir.path())
        .output()
        .expect("why candidate json");
    assert_eq!(why_cand_json.status.code(), Some(0));
    let wcv: serde_json::Value = serde_json::from_slice(&why_cand_json.stdout).unwrap();
    assert_eq!(wcv["candidateReasons"][0]["reason"], "import-cold-load");

    // `why` on clean production file: no misleading path Hint AND no noisy `--include-non-production` note.
    let why_clean = bin()
        .args(["why", "app.py:1", "--path"])
        .arg(dir.path())
        .output()
        .expect("why clean");
    assert_eq!(why_clean.status.code(), Some(0));
    let why_txt = String::from_utf8_lossy(&why_clean.stdout);
    assert!(
        !why_txt.contains("Hint: paths are reported relative"),
        "must not print path hint when file exists:\n{why_txt}"
    );
    assert!(
        !why_txt.contains("--include-non-production"),
        "must not print non-production note for production path app.py:\n{why_txt}"
    );

    // `why` on a non-production test file DOES suggest `--include-non-production` (never `--include-tests`).
    let why_test_miss = bin()
        .args(["why", "tests/test_app.py:4", "--path"])
        .arg(dir.path())
        .output()
        .expect("why test miss");
    assert_eq!(why_test_miss.status.code(), Some(0));
    let wt_txt = String::from_utf8_lossy(&why_test_miss.stdout);
    assert!(
        wt_txt.contains("--include-non-production") && !wt_txt.contains("--include-tests"),
        "must suggest --include-non-production on test path, never --include-tests:\n{wt_txt}"
    );

    let why_json = bin()
        .args(["why", "app.py:11", "--json", "--path"])
        .arg(dir.path())
        .output()
        .expect("why json");
    assert_eq!(why_json.status.code(), Some(0));
    let wv: serde_json::Value = serde_json::from_slice(&why_json.stdout).unwrap();
    assert_eq!(wv["complete"], true);
    assert!(wv["scope"].is_object());

    // `why` text output omits redundant self-referential `why:` line.
    let why_hit = bin()
        .args(["why", "app.py:11", "--path"])
        .arg(dir.path())
        .output()
        .expect("why hit");
    assert_eq!(why_hit.status.code(), Some(0));
    let hit_txt = String::from_utf8_lossy(&why_hit.stdout);
    assert!(
        !hit_txt.contains("  why: async-doctor why "),
        "why text must not repeat self-referential why line:\n{hit_txt}"
    );

    // `--include-non-production` embeds `--include-non-production` in test entry `why` commands.
    let non_prod = bin()
        .args(["--include-non-production", "--json"])
        .arg(dir.path())
        .output()
        .expect("scan non-prod");
    let npv: serde_json::Value = serde_json::from_slice(&non_prod.stdout).unwrap();
    let test_finding = npv["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["entry"]["file"] == "tests/test_app.py")
        .expect("test finding");
    assert!(
        test_finding["why"]
            .as_str()
            .unwrap()
            .contains("--include-non-production"),
        "test entry why command must carry --include-non-production: {}",
        test_finding["why"]
    );

    // Round-5 CLI ergonomics: `explain candidate:<reason>` works alongside `#<reason>` and `advice:<rule>`.
    let exp_combo = bin()
        .args([
            "explain",
            "#short-lock",
            "candidate:metadata",
            "advice:dangling-task",
            "unresolved-import",
            "dynamic-callable",
            "dynamic-callback",
            "--format",
            "json",
        ])
        .output()
        .expect("explain combo");
    assert_eq!(
        exp_combo.status.code(),
        Some(0),
        "explain candidate:metadata must succeed: {}",
        String::from_utf8_lossy(&exp_combo.stderr)
    );
    let combo_json: serde_json::Value = serde_json::from_slice(&exp_combo.stdout).unwrap();
    let reason_ids: Vec<&str> = combo_json["candidateReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["reason"].as_str())
        .collect();
    assert!(reason_ids.contains(&"short-lock") && reason_ids.contains(&"metadata"));
    assert!(reason_ids.contains(&"dynamic-callable") && reason_ids.contains(&"dynamic-callback"));
    assert_eq!(combo_json["rules"][1]["id"], "unresolved-import");

    // Updated docs mention select.select / imaplib (blocking-socket) and to_thread vs ProcessPoolExecutor (slow-kdf).
    let exp_docs = bin()
        .args(["explain", "blocking-socket", "slow-kdf"])
        .output()
        .expect("explain docs");
    assert_eq!(exp_docs.status.code(), Some(0));
    let docs_txt = String::from_utf8_lossy(&exp_docs.stdout);
    assert!(docs_txt.contains("select.select") && docs_txt.contains("imaplib"));
    assert!(docs_txt.contains("asyncio.to_thread") && docs_txt.contains("ProcessPoolExecutor"));

    // Display badges with square brackets (`[blocking-db]`, `[short-lock]`, etc.) resolve cleanly.
    let exp_badges = bin()
        .args([
            "explain",
            "[blocking-db]",
            "[candidate:blocking-cpu]",
            "[advice:dangling-task]",
            "[short-lock]",
            "sync-with-async-cm",
        ])
        .output()
        .expect("explain bracketed badges");
    assert_eq!(
        exp_badges.status.code(),
        Some(0),
        "bracketed badges must resolve: stderr={}",
        String::from_utf8_lossy(&exp_badges.stderr)
    );
    let badge_txt = String::from_utf8_lossy(&exp_badges.stdout);
    assert!(badge_txt.contains("MetaData.create_all") && badge_txt.contains("run_sync"));
    assert!(badge_txt.contains("compound") && badge_txt.contains("`with a, b:`"));
    assert!(badge_txt.contains("short-lock"));
}
