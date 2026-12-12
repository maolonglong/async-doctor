//! Regression tests for multi-guard `ParamGuard` conjunction, `else` / early-return
//! guard inversion, `keyword_literals`, and `PackageCache` cold/warm parity.

use std::collections::BTreeSet;
use std::fs;

use super::helpers::{fresh_cache_dir, report_json_with_cache, temp_project};
use crate::scan_path;

#[test]
fn omitted_flags_prune_only_when_the_default_reaches_the_guard() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import time

def read_stream():
    time.sleep(1)

class Client:
    def get(self, url, *, stream: bool = False):
        if stream:
            read_stream()

def delegated(stream: bool = False):
    Client().get('url', stream=stream)

def rebound(stream: bool = False):
    stream = True
    if stream:
        read_stream()

async def ordinary(client: Client):
    client.get('url')
    delegated()

async def streaming(client: Client):
    client.get('url', stream=True)

async def mixed(client: Client):
    client.get('url')
    client.get('url', stream=True)

async def forwarded():
    delegated()
    delegated(True)

async def dynamic(client: Client, options):
    client.get('url', **options)

async def overridden():
    rebound()
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let entries: BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep")
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        entries,
        BTreeSet::from(["dynamic", "forwarded", "mixed", "overridden", "streaming"])
    );
    for f in &report.findings {
        if matches!(f.entry.name.as_str(), "mixed" | "forwarded") {
            assert!(f.chain[0].text.contains("True"), "{:?}", f.chain);
        }
    }
    assert!(
        !report
            .candidates
            .iter()
            .any(|c| c.entry.name == "ordinary" && c.rule == "blocking-sleep")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn forwarded_guards_keep_distinct_paths_and_prefer_proven_calls() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import time

def sink(flag: bool):
    if flag:
        time.sleep(1)

def relay(a: bool, b: bool):
    sink(a)
    sink(b)

async def first():
    relay(True, False)

async def second():
    relay(False, True)

async def neither():
    relay(False, False)

async def unknown_first(x: bool):
    sink(x)
    sink(True)

async def known_first(x: bool):
    sink(True)
    sink(x)

async def longer_proof(x: bool):
    sink(x)
    relay(True, True)

def helper(x: bool):
    sink(not x)
    sink(True)

async def through_helper(x: bool):
    helper(x)

async def unknown_only(x: bool):
    relay(x, False)

async def impossible(x: bool):
    if not x:
        sink(x)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);
    let paths: Vec<_> = report
        .findings
        .iter()
        .map(|f| {
            assert_eq!(f.rule, "blocking-sleep");
            (
                f.entry.name.as_str(),
                f.chain[f.chain.len() - 2].text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        paths,
        [
            ("first", "sink(a)"),
            ("second", "sink(b)"),
            ("unknown_first", "sink(True)"),
            ("known_first", "sink(True)"),
            ("longer_proof", "sink(a)"),
            ("through_helper", "sink(True)"),
        ]
    );
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.candidates[0].entry.name, "unknown_only");
    assert_eq!(report.candidates[0].reason, "conditional");
}

#[test]
fn recursive_forwarding_keeps_the_hop_that_changes_the_guard() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import time

def retry(ready: bool, enabled: bool):
    if ready:
        time.sleep(1)
    elif enabled:
        retry(enabled, enabled)

async def start():
    retry(False, True)

async def disabled():
    retry(False, False)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);
    assert!(report.candidates.is_empty());
    assert_eq!(report.findings.len(), 1);
    let chain: Vec<_> = report.findings[0]
        .chain
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(
        chain,
        [
            "retry(False, True)",
            "retry(enabled, enabled)",
            "time.sleep(1)"
        ]
    );
}

#[test]
fn opposite_guards_on_one_helper_choose_different_calls() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import time

def choose(flag=None):
    if flag:
        time.sleep(1)
    else:
        time.sleep(2)

async def both():
    choose()
    choose(True)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let calls: BTreeSet<_> = report
        .findings
        .iter()
        .map(|f| (f.chain[0].text.as_str(), f.chain[1].text.as_str()))
        .collect();
    assert_eq!(
        calls,
        BTreeSet::from([
            ("choose()", "time.sleep(2)"),
            ("choose(True)", "time.sleep(1)")
        ])
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn nested_and_boolean_and_param_guards_never_overwrite_outer_guard() {
    let dir = temp_project(&[(
        "app.py",
        "import time\n\n\
         def nested(sync: bool, verbose: bool) -> None:\n    \
             if sync:\n        \
                 if verbose:\n            \
                     time.sleep(1)\n\n\
         def conjunctive(sync: bool, verbose: bool) -> None:\n    \
             if sync and verbose:\n        \
                 time.sleep(1)\n\n\
         async def clean_false_outer():\n    \
             nested(False, True)\n    \
             conjunctive(False, True)\n\n\
         async def clean_false_inner():\n    \
             nested(True, False)\n    \
             conjunctive(True, False)\n\n\
         async def blocks_when_both_true():\n    \
             nested(True, True)\n    \
             conjunctive(True, True)\n",
    )]);

    let report = scan_path(&dir).unwrap();
    let finding_entries: BTreeSet<&str> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        finding_entries,
        BTreeSet::from(["blocks_when_both_true"]),
        "findings={:?} candidates={:?}",
        report.findings,
        report.candidates
    );
    assert_eq!(report.findings.len(), 2, "{:?}", report.findings);
    assert!(
        report.candidates.is_empty(),
        "f(False, True) and f(True, False) must prune as ProvablyFalse, got candidates: {:?}",
        report.candidates
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn else_branch_and_early_return_invert_param_guards() {
    let dir = temp_project(&[(
        "app.py",
        "import time\n\n\
         def via_else(async_mode: bool) -> int:\n    \
             if async_mode:\n        \
                 return 1\n    \
             else:\n        \
                 time.sleep(1)\n        \
                 return 2\n\n\
         def via_early_return(sync_mode: bool | None) -> int:\n    \
             if not sync_mode:\n        \
                 return 1\n    \
             time.sleep(1)\n    \
             return 2\n\n\
         async def clean_callers():\n    \
             via_else(True)\n    \
             via_early_return(False)\n    \
             via_early_return(None)\n\n\
         async def blocking_else():\n    \
             via_else(False)\n\n\
         async def blocking_early():\n    \
             via_early_return(True)\n",
    )]);

    let report = scan_path(&dir).unwrap();
    let finding_entries: BTreeSet<&str> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        finding_entries,
        BTreeSet::from(["blocking_early", "blocking_else"]),
        "findings={:?} candidates={:?}",
        report.findings,
        report.candidates
    );
    assert!(
        report.candidates.is_empty(),
        "provably-false else / early-return calls must not become candidates: {:?}",
        report.candidates
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn keyword_literals_and_multi_guards_preserve_package_cache_cold_warm_parity() {
    let make_tree = || {
        temp_project(&[
            (
                ".venv/pyvenv.cfg",
                "home = /usr\ninclude-system-site-packages = false\nversion = 3.12.3\n",
            ),
            (
                ".venv/lib/python3.12/site-packages/guardpkg-1.0.0.dist-info/METADATA",
                "Metadata-Version: 2.1\nName: guardpkg\nVersion: 1.0.0\n",
            ),
            (
                ".venv/lib/python3.12/site-packages/guardpkg-1.0.0.dist-info/RECORD",
                "guardpkg/__init__.py,,\nguardpkg/api.py,,\nguardpkg-1.0.0.dist-info/METADATA,,\n",
            ),
            (
                ".venv/lib/python3.12/site-packages/guardpkg/__init__.py",
                "import time\n\n\
                 def _sleep_now() -> None:\n    \
                     time.sleep(1)\n\n\
                 def fetch(url: str, *, sync_mode: bool = False, verbose: bool = False) -> None:\n    \
                     if sync_mode:\n        \
                         if verbose:\n            \
                             _sleep_now()\n\n\
                 def run_fallback(use_async: bool = True) -> str:\n    \
                     if use_async:\n        \
                         return 'ok'\n    \
                     else:\n        \
                         time.sleep(1)\n        \
                         return 'sync'\n",
            ),
            (
                ".venv/lib/python3.12/site-packages/guardpkg/api.py",
                "from . import fetch, run_fallback\n\n\
                 def forward(sync_mode: bool, verbose: bool) -> None:\n    \
                     fetch('https://example.com', sync_mode=sync_mode, verbose=verbose)\n\n\
                 def pkg_kw_clean() -> None:\n    \
                     forward(False, True)\n    \
                     run_fallback(use_async=True)\n\n\
                 def pkg_kw_blocks() -> None:\n    \
                     forward(True, True)\n",
            ),
            (
                "app.py",
                "from guardpkg import fetch, run_fallback\n\
                 from guardpkg.api import pkg_kw_blocks, pkg_kw_clean\n\n\
                 async def kw_clean():\n    \
                     fetch('https://example.com', sync_mode=False, verbose=True)\n    \
                     run_fallback(use_async=True)\n    \
                     pkg_kw_clean()\n\n\
                 async def kw_blocks_nested():\n    \
                     fetch('https://example.com', sync_mode=True, verbose=True)\n\n\
                 async def kw_blocks_via_pkg_edge():\n    \
                     pkg_kw_blocks()\n\n\
                 async def kw_else_candidate():\n    \
                     run_fallback(use_async=False)\n",
            ),
        ])
    };

    // Tree 1 populates `PackageCache` for `guardpkg` 1.0.0.
    // Tree 2 has a distinct scan_root (missing whole-scan cache) so it materializes
    // `guardpkg` from the on-disk `PackageCache` (exercising both `CachedEdge.param_guards`
    // and `CachedEdge.keyword_literals`).
    let tree_cold = make_tree();
    let tree_warm_pkg = make_tree();
    let cache = fresh_cache_dir("pkg-cache-param-guards");

    let json_cold = report_json_with_cache(&tree_cold, &cache);
    let json_warm_pkg = report_json_with_cache(&tree_warm_pkg, &cache);

    let mut cold: serde_json::Value = serde_json::from_str(&json_cold).unwrap();
    let mut warm: serde_json::Value = serde_json::from_str(&json_warm_pkg).unwrap();
    // Normalize scan-root-dependent environment paths before comparing full report JSON.
    cold["environment"]
        .as_object_mut()
        .unwrap()
        .remove("prefix");
    cold["environment"]
        .as_object_mut()
        .unwrap()
        .remove("sitePackages");
    warm["environment"]
        .as_object_mut()
        .unwrap()
        .remove("prefix");
    warm["environment"]
        .as_object_mut()
        .unwrap()
        .remove("sitePackages");
    assert_eq!(
        cold, warm,
        "PackageCache warm materialization must match cold extract bit-for-bit"
    );

    let finding_entries: BTreeSet<&str> = cold["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["entry"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        finding_entries,
        BTreeSet::from(["kw_blocks_nested", "kw_blocks_via_pkg_edge"]),
        "findings={}",
        cold["findings"]
    );
    // Installed third-party direct branch sink (`run_fallback` else) is a candidate when
    // `use_async=False`, while `use_async=True` in `kw_clean` is pruned as ProvablyFalse.
    let candidate_entries: BTreeSet<&str> = cold["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["entry"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        candidate_entries,
        BTreeSet::from(["kw_else_candidate"]),
        "candidates={}",
        cold["candidates"]
    );

    let _ = fs::remove_dir_all(&tree_cold);
    let _ = fs::remove_dir_all(&tree_warm_pkg);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn non_flag_data_param_early_return_keeps_finding_while_optional_stays_candidate() {
    let dir = temp_project(&[(
        "app.py",
        r#"from pathlib import Path
from typing import Sequence


def write_lines(lines: list[str]) -> None:
    if not lines:
        return
    Path("out.txt").write_text("\n".join(lines))


def write_seq(items: Sequence[str]) -> None:
    if items:
        Path("seq.txt").write_text("\n".join(items))


def write_text_optional(body: str | None) -> None:
    if not body:
        return
    Path("opt.txt").write_text(body)


def write_flag(enabled: bool) -> None:
    if not enabled:
        return
    Path("flag.txt").write_text("ok")


async def ingest_lines(rows: list[str]) -> None:
    write_lines(rows)


async def ingest_seq(rows: list[str]) -> None:
    write_seq(rows)


async def ingest_optional(text: str | None) -> None:
    write_text_optional(text)


async def ingest_flag(flag: bool) -> None:
    write_flag(flag)
"#,
    )]);

    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(&dir);

    let finding_entries: BTreeSet<&str> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        finding_entries,
        BTreeSet::from(["ingest_lines", "ingest_seq"]),
        "concrete collection early-return/truthy guards must stay findings, not candidates: findings={:?} candidates={:?}",
        report.findings,
        report.candidates
    );
    let candidate_entries: BTreeSet<&str> = report
        .candidates
        .iter()
        .map(|c| c.entry.name.as_str())
        .collect();
    assert_eq!(
        candidate_entries,
        BTreeSet::from(["ingest_flag", "ingest_optional"]),
        "bool and Optional[str] guards must remain conditional candidates: candidates={:?}",
        report.candidates
    );
}
