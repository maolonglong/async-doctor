//! CLI integration tests for `async-doctor why` multi-location batching and `--context`.

use std::process::Command;

fn bin_with_cache(cache: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_async-doctor"));
    cmd.env_remove("VIRTUAL_ENV").env_remove("CONDA_PREFIX");
    cmd.env("XDG_CACHE_HOME", cache);
    cmd
}

fn bin() -> Command {
    let cache = std::env::temp_dir().join(format!(
        "async-doctor-why-ctx-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&cache);
    bin_with_cache(&cache)
}

#[test]
fn why_context_explains_sync_loops_lazy_generators_and_preserves_default_scan() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sample.py"),
        concat!(
            "import json\n",                                                                // 1
            "import time\n",                                                                // 2
            "\n",                                                                           // 3
            "async def match(users, rows):\n",                                              // 4
            "    return [row for user in users for row in rows if row.owner == user.id]\n", // 5
            "\n",                                                                           // 6
            "async def collect(pages):\n",                                                  // 7
            "    records = []\n",                                                           // 8
            "    async for page in pages:\n",                                               // 9
            "        records.extend(json.loads(raw) for raw in page)\n",                    // 10
            "    return records\n",                                                         // 11
            "\n",                                                                           // 12
            "async def lazy_gen(items):\n",                                                 // 13
            "    return (x * 2 for x in items)\n",                                          // 14
            "\n",                                                                           // 15
            "def custom_sink(it):\n",                                                       // 16
            "    return it\n",                                                              // 17
            "\n",                                                                           // 18
            "async def unknown_gen_consumer(items):\n",                                     // 19
            "    return custom_sink(x * 2 for x in items)\n",                               // 20
            "\n",                                                                           // 21
            "async def yielding_loop(items, step):\n",                                      // 22
            "    for item in items:\n",                                                     // 23
            "        await step(item)\n",                                                   // 24
            "\n",                                                                           // 25
            "async def control():\n",                                                       // 26
            "    time.sleep(1)\n",                                                          // 27
        ),
    )
    .unwrap();

    // Default scan cold vs warm parity: only `blocking-sleep` at line 27.
    let cold = bin_with_cache(cache.path())
        .args(["--json"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(cold.status.code(), Some(1));
    let warm = bin_with_cache(cache.path())
        .args(["--json"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(warm.status.code(), Some(1));
    assert_eq!(cold.stdout, warm.stdout, "cold/warm JSON parity broken");
    let scan_v: serde_json::Value = serde_json::from_slice(&cold.stdout).unwrap();
    assert_eq!(scan_v["findings"].as_array().unwrap().len(), 1);
    assert_eq!(scan_v["candidates"].as_array().unwrap().len(), 0);
    assert_eq!(scan_v["advice"].as_array().unwrap().len(), 0);

    // Default single-location `why` without `--context` keeps legacy JSON shape.
    let plain = bin()
        .args(["why", "sample.py:5", "--json", "--path"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(plain.status.code(), Some(0));
    let plain_v: serde_json::Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert!(plain_v.get("location").is_some());
    assert!(plain_v.get("locations").is_none());
    assert!(plain_v.get("context").is_none());

    // Batch `why --context --json` across all lines in one scan.
    let batch = bin()
        .args([
            "why",
            "sample.py:5",
            "sample.py:10",
            "sample.py:14",
            "sample.py:20",
            "sample.py:24",
            "sample.py:27",
            "sample.py:5", // duplicate should be deduplicated
            "--context",
            "--json",
            "--path",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        batch.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&batch.stderr)
    );
    let bv: serde_json::Value = serde_json::from_slice(&batch.stdout).unwrap();
    let locs = bv["locations"].as_array().unwrap();
    assert_eq!(locs.len(), 6, "duplicate location must be deduped: {bv}");

    // Line 5: nested list comprehension -> 2 sync loops, no suspension point.
    let l5 = &locs[0];
    assert_eq!(l5["location"]["line"], 5);
    assert_eq!(l5["findings"].as_array().unwrap().len(), 0);
    assert_eq!(l5["context"]["function"]["name"], "match");
    assert_eq!(l5["context"]["execution"]["kind"], "event-loop");
    assert_eq!(l5["context"]["controlFlow"]["inSyncNoYieldLoop"], true);
    let l5_loops = l5["context"]["controlFlow"]["loops"].as_array().unwrap();
    assert_eq!(l5_loops.len(), 2);
    assert_eq!(l5_loops[0]["kind"], "list-comp");
    assert_eq!(l5_loops[0]["iterable"], "users");
    assert_eq!(l5_loops[1]["iterable"], "rows");
    assert_eq!(l5_loops[0]["hasSuspensionPoint"], false);
    assert_eq!(l5_loops[1]["hasSuspensionPoint"], false);

    // Line 10: async for + eager generator expression consumed by list.extend.
    let l10 = &locs[1];
    assert_eq!(l10["location"]["line"], 10);
    assert_eq!(l10["context"]["controlFlow"]["inSyncNoYieldLoop"], true);
    let l10_loops = l10["context"]["controlFlow"]["loops"].as_array().unwrap();
    assert_eq!(l10_loops.len(), 2);
    assert_eq!(l10_loops[0]["kind"], "async-for");
    assert_eq!(l10_loops[0]["hasSuspensionPoint"], true);
    assert_eq!(l10_loops[1]["kind"], "generator-exp");
    assert_eq!(l10_loops[1]["hasSuspensionPoint"], false);
    assert_eq!(l10_loops[1]["evaluation"], "eager");
    let l10_calls = l10["context"]["callsAtLine"].as_array().unwrap();
    assert!(
        l10_calls
            .iter()
            .any(|c| c["resolution"] == "typed external → `builtins.list.extend`"),
        "expected builtins.list.extend call: {l10_calls:?}"
    );
    assert!(
        l10_calls.iter().any(|c| c["text"] == "json.loads(raw)"),
        "expected untraced generator-exp call to be visible: {l10_calls:?}"
    );

    // Line 14: returned generator expression -> lazy, NOT an active sync loop.
    let l14 = &locs[2];
    assert_eq!(
        l14["context"]["controlFlow"]["inSyncNoYieldLoop"],
        serde_json::Value::Null
    );
    let l14_loops = l14["context"]["controlFlow"]["loops"].as_array().unwrap();
    assert_eq!(l14_loops.len(), 1);
    assert_eq!(l14_loops[0]["evaluation"], "lazy");

    // Line 20: generator passed to custom function -> evaluation unknown.
    let l20 = &locs[3];
    let l20_loops = l20["context"]["controlFlow"]["loops"].as_array().unwrap();
    assert_eq!(l20_loops[0]["evaluation"], "unknown");

    // Line 24: sync for loop WITH await inside -> hasSuspensionPoint=true, inSyncNoYieldLoop omitted/false.
    let l24 = &locs[4];
    let l24_loops = l24["context"]["controlFlow"]["loops"].as_array().unwrap();
    assert_eq!(l24_loops[0]["kind"], "for");
    assert_eq!(l24_loops[0]["hasSuspensionPoint"], true);
    assert_eq!(l24["context"]["controlFlow"]["lineHasAwait"], true);
    assert!(
        l24["context"]["controlFlow"]
            .get("inSyncNoYieldLoop")
            .is_none(),
        "loop with await must not set inSyncNoYieldLoop: {l24}"
    );

    // Line 27: control blocking-sleep still reported once alongside context.
    let l27 = &locs[5];
    assert_eq!(l27["findings"].as_array().unwrap().len(), 1);
    assert_eq!(l27["findings"][0]["rule"], "blocking-sleep");
    assert_eq!(l27["context"]["function"]["name"], "control");
}

#[test]
fn why_context_distinguishes_direct_offloaded_mixed_and_sync_only_helpers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("helpers.py"),
        concat!(
            "def only_direct(xs):\n",           // 1
            "    return [x + 1 for x in xs]\n", // 2
            "\n",                               // 3
            "def only_offloaded(xs):\n",        // 4
            "    return [x + 1 for x in xs]\n", // 5
            "\n",                               // 6
            "def mixed_helper(xs):\n",          // 7
            "    return [x + 1 for x in xs]\n", // 8
            "\n",                               // 9
            "def sync_only(xs):\n",             // 10
            "    return len(xs)\n",             // 11
            "\n",                               // 12
            "def cli_main(xs):\n",              // 13
            "    return sync_only(xs)\n",       // 14
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app.py"),
        concat!(
            "import asyncio\n",
            "from helpers import only_direct, only_offloaded, mixed_helper\n\n",
            "async def ep_direct(xs):\n",
            "    return only_direct(xs)\n\n",
            "async def ep_offload(xs):\n",
            "    return await asyncio.to_thread(only_offloaded, xs)\n\n",
            "async def ep_mixed_direct(xs):\n",
            "    return mixed_helper(xs)\n\n",
            "async def ep_mixed_offload(xs):\n",
            "    return await asyncio.to_thread(mixed_helper, xs)\n",
        ),
    )
    .unwrap();

    let out = bin()
        .args([
            "why",
            "helpers.py:2",
            "helpers.py:5",
            "helpers.py:8",
            "helpers.py:11",
            "--context",
            "--json",
            "--path",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let locs = v["locations"].as_array().unwrap();

    // only_direct -> event-loop-via-sync-helper
    assert_eq!(
        locs[0]["context"]["execution"]["kind"],
        "event-loop-via-sync-helper"
    );
    assert_eq!(
        locs[0]["context"]["execution"]["eventLoopPaths"][0]["entry"]["name"],
        "ep_direct"
    );

    // only_offloaded -> offloaded
    assert_eq!(locs[1]["context"]["execution"]["kind"], "offloaded");
    assert_eq!(
        locs[1]["context"]["execution"]["offloadPaths"][0]["kind"],
        "asyncio.to_thread"
    );
    assert_eq!(
        locs[1]["context"]["execution"]["offloadPaths"][0]["entry"]["name"],
        "ep_offload"
    );

    // mixed_helper -> mixed-event-loop-and-offload with BOTH paths populated
    assert_eq!(
        locs[2]["context"]["execution"]["kind"],
        "mixed-event-loop-and-offload"
    );
    assert_eq!(
        locs[2]["context"]["execution"]["eventLoopPaths"][0]["entry"]["name"],
        "ep_mixed_direct"
    );
    assert_eq!(
        locs[2]["context"]["execution"]["offloadPaths"][0]["entry"]["name"],
        "ep_mixed_offload"
    );

    // sync_only -> no-observed-async-caller with syncCallerCount=1
    assert_eq!(
        locs[3]["context"]["execution"]["kind"],
        "no-observed-async-caller"
    );
    assert_eq!(locs[3]["context"]["execution"]["syncCallerCount"], 1);
    assert!(
        locs[3]["context"]["execution"]["sampleSyncCaller"]
            .as_str()
            .unwrap()
            .contains("helpers.py:14")
    );
    assert!(
        locs[3]["context"]["unknowns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str().unwrap().contains("dynamic or external")),
        "expected unknown note for sync-only helper: {}",
        locs[3]
    );
}

#[test]
fn why_context_reports_suppressions_missing_files_and_order_independence() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("app.py"),
        concat!(
            "import time\n",                                                          // 1
            "TOP = 1\n",                                                              // 2
            "async def handler():\n",                                                 // 3
            "    time.sleep(0.1)  # async-doctor: ignore[blocking-sleep]: startup\n", // 4
            "    fn = lambda xs: [x for x in xs]\n",                                  // 5
            "    return fn\n",                                                        // 6
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tests/test_sample.py"),
        "async def test_case():\n    return 1\n",
    )
    .unwrap();

    // Forward order vs reverse order produce identical site records.
    let fwd = bin()
        .args([
            "why",
            "app.py:4",
            "app.py:5",
            "app.py:2",
            "missing.py:9",
            "tests/test_sample.py:2",
            "--context",
            "--json",
            "--path",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    let rev = bin()
        .args([
            "why",
            "tests/test_sample.py:2",
            "missing.py:9",
            "app.py:2",
            "app.py:5",
            "app.py:4",
            "--context",
            "--json",
            "--path",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(fwd.status.code(), Some(0));
    assert_eq!(rev.status.code(), Some(0));

    let fv: serde_json::Value = serde_json::from_slice(&fwd.stdout).unwrap();
    let rv: serde_json::Value = serde_json::from_slice(&rev.stdout).unwrap();
    let fl = fv["locations"].as_array().unwrap();
    let rl = rv["locations"].as_array().unwrap();
    assert_eq!(fl.len(), 5);
    for (i, item) in fl.iter().enumerate() {
        assert_eq!(
            item,
            &rl[fl.len() - 1 - i],
            "result for site must be order-independent"
        );
    }

    // app.py:4 -> suppressed finding surfaced in context.suppressions
    assert_eq!(fl[0]["findings"].as_array().unwrap().len(), 0);
    let sups = fl[0]["context"]["suppressions"].as_array().unwrap();
    assert_eq!(sups.len(), 1);
    assert_eq!(sups[0]["rule"], "blocking-sleep");
    assert_eq!(sups[0]["reason"], "startup");

    // app.py:5 -> insideLambda=true, not flagged as active sync no-yield loop
    assert_eq!(fl[1]["context"]["controlFlow"]["insideLambda"], true);
    assert!(
        fl[1]["context"]["controlFlow"]
            .get("inSyncNoYieldLoop")
            .is_none()
    );

    // app.py:2 -> module scope
    assert_eq!(fl[2]["context"]["execution"]["kind"], "module-scope");
    assert!(fl[2]["context"].get("function").is_none());

    // missing.py:9 -> not-in-scan
    assert_eq!(fl[3]["context"]["fileStatus"], "not-in-scan");
    assert_eq!(fl[3]["context"]["execution"]["kind"], "unknown");

    // tests/test_sample.py:2 -> non-production omission noted
    assert_eq!(
        fl[4]["context"]["execution"]["omittedNonProductionEntries"],
        true
    );

    // Text mode with multiple sites prints divider and context sections cleanly.
    let txt = bin()
        .args(["why", "app.py:4", "app.py:2", "--context", "--path"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(txt.status.code(), Some(0));
    let stdout = String::from_utf8(txt.stdout).unwrap();
    assert!(
        stdout.contains("Execution context for app.py:4:"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ignore[blocking-sleep]: startup"),
        "{stdout}"
    );
    assert!(stdout.contains("\n---\n"), "{stdout}");
    assert!(
        stdout.contains("Execution context for app.py:2:"),
        "{stdout}"
    );
    assert!(stdout.contains("module scope"), "{stdout}");
}

#[test]
fn why_context_handles_shadowed_builtins_indirect_offload_callbacks_and_skipped_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("edge.py"),
        concat!(
            "import asyncio\n",                                    // 1
            "\n",                                                  // 2
            "def list(it):\n",                                     // 3
            "    return it\n",                                     // 4
            "\n",                                                  // 5
            "async def shadowed_list(items):\n",                   // 6
            "    return list(x for x in items)\n",                 // 7
            "\n",                                                  // 8
            "def inner_work(x):\n",                                // 9
            "    return x + 1\n",                                  // 10
            "\n",                                                  // 11
            "def outer_work(x):\n",                                // 12
            "    return inner_work(x)\n",                          // 13
            "\n",                                                  // 14
            "async def offload_outer(x):\n",                       // 15
            "    return await asyncio.to_thread(outer_work, x)\n", // 16
            "\n",                                                  // 17
            "def cb_target(x):\n",                                 // 18
            "    return x * 3\n",                                  // 19
            "\n",                                                  // 20
            "def cb_other(x):\n",                                  // 21
            "    return x * 5\n",                                  // 22
            "\n",                                                  // 23
            "def apply(fn, x):\n",                                 // 24
            "    return fn(x)\n",                                  // 25
            "\n",                                                  // 26
            "async def caller_a(x):\n",                            // 27
            "    return apply(cb_target, x)\n",                    // 28
            "\n",                                                  // 29
            "async def caller_b(x):\n",                            // 30
            "    return apply(cb_other, x)\n",                     // 31
        ),
    )
    .unwrap();
    std::fs::write(dir.path().join("broken.py"), "def broken(:\n    pass\n").unwrap();

    let out = bin()
        .args([
            "why",
            "edge.py:7",
            "edge.py:10",
            "edge.py:19",
            "broken.py:1",
            "--context",
            "--json",
            "--path",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["complete"], false);
    let locs = v["locations"].as_array().unwrap();

    // Shadowed `list(...)` resolves to project function `edge:list`, not builtins.list -> unknown evaluation.
    assert_eq!(
        locs[0]["context"]["controlFlow"]["loops"][0]["evaluation"], "unknown",
        "shadowed list() must not be treated as builtin eager consumer: {}",
        locs[0]
    );

    // Indirect offload: inner_work reached only through outer_work via asyncio.to_thread.
    assert_eq!(locs[1]["context"]["execution"]["kind"], "offloaded");
    let off = &locs[1]["context"]["execution"]["offloadPaths"][0];
    assert_eq!(off["kind"], "asyncio.to_thread");
    assert_eq!(off["entry"]["name"], "offload_outer");
    assert!(
        off["chain"].as_array().unwrap().len() >= 2,
        "expected offload hop + outer->inner hop: {off}"
    );

    // Higher-order callback isolation: cb_target reached by caller_a only, not caller_b.
    let cb_paths = locs[2]["context"]["execution"]["eventLoopPaths"]
        .as_array()
        .unwrap();
    let cb_entries: Vec<&str> = cb_paths
        .iter()
        .map(|p| p["entry"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(cb_entries, vec!["caller_a"], "{}", locs[2]);

    // Syntax error file -> fileStatus = skipped.
    assert_eq!(locs[3]["context"]["fileStatus"], "skipped");
    assert_eq!(locs[3]["context"]["execution"]["kind"], "unknown");
    assert!(
        locs[3]["context"]["unknowns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str().unwrap().contains("skipped")),
        "{}",
        locs[3]
    );
}
