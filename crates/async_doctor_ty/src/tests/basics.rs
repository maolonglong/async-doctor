//! basics integration tests.

use async_doctor_core::AnalyzeOptions;
use async_doctor_core::EntryLabel;
use std::fs;

use super::helpers::temp_project;
use crate::{scan_path, scan_path_with_options};

#[test]
fn scan_progress_counts_only_first_party_python_work_on_cache_misses() {
    use crate::{ScanOptions, ScanProgress, scan_with_progress};
    use std::sync::Mutex;

    let dir = temp_project(&[
        (
            "app.py",
            "from helpers import wait\nasync def entry(): wait()\n",
        ),
        ("helpers.py", "import time\ndef wait(): time.sleep(1)\n"),
        ("__init__.py", ""),
        ("external.pyi", "def fetch() -> None: ...\n"),
    ]);
    let cache = super::helpers::fresh_cache_dir("scan-progress");
    let options = ScanOptions::default().with_cache_dir(&cache);
    let events = Mutex::new(Vec::new());
    let observe = |event| events.lock().unwrap().push(event);
    let cold = scan_with_progress(&dir, &options, observe).unwrap();
    assert_eq!(cold.findings.len(), 1);
    assert_eq!(cold.file_count, 3);
    assert_eq!(
        events.lock().unwrap().as_slice(),
        &[
            ScanProgress::DiscoveringFiles,
            ScanProgress::CheckingCache,
            ScanProgress::IndexingDefinitions,
            ScanProgress::ResolvingCalls { total: 3 },
            ScanProgress::FileProcessed,
            ScanProgress::FileProcessed,
            ScanProgress::FileProcessed,
            ScanProgress::FollowingDependencies,
            ScanProgress::AnalyzingPaths,
            ScanProgress::Finalizing,
        ]
    );
    events.lock().unwrap().clear();
    let warm = scan_with_progress(&dir, &options, observe).unwrap();
    assert_eq!(
        events.into_inner().unwrap(),
        [ScanProgress::DiscoveringFiles, ScanProgress::CheckingCache]
    );
    assert_eq!(
        serde_json::to_vec(&cold).unwrap(),
        serde_json::to_vec(&warm).unwrap()
    );
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(cache);
}

#[test]
fn reports_direct_time_sleep_in_async_def() {
    let dir = temp_project(&[(
        "pos.py",
        "import time\n\nasync def handler():\n    time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(report.complete, "skipped={:?}", report.skipped);
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    let f = &report.findings[0];
    assert_eq!(f.rule, "blocking-sleep");
    assert_eq!(f.entry.name, "handler");
    assert_eq!(f.entry.label, EntryLabel::Other);
    assert!(f.chain[0].text.contains("sleep"));
    assert_eq!(report.exit_code(), 1);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn ignores_sleep_in_sync_def() {
    let dir = temp_project(&[(
        "neg_sync.py",
        "import time\n\ndef sync_helper():\n    time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(report.findings.is_empty());
    assert_eq!(report.exit_code(), 0);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn ignores_sleep_under_type_checking() {
    let dir = temp_project(&[(
        "neg_tc.py",
        "import time\nfrom typing import TYPE_CHECKING\n\nasync def handler():\n    if TYPE_CHECKING:\n        time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(
        report.findings.is_empty(),
        "unexpected findings: {:?}",
        report.findings
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn ignores_sleep_under_if_false() {
    let dir = temp_project(&[(
        "dead.py",
        "import time\n\nasync def handler():\n    if False:\n        time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn multi_hop_cross_module_chain() {
    let dir = temp_project(&[
        (
            "helpers.py",
            "import time\n\ndef block():\n    time.sleep(1)\n",
        ),
        (
            "app.py",
            "from helpers import block\n\nasync def handler():\n    block()\n",
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].chain.len(), 2);
    assert!(report.findings[0].chain[0].text.contains("block"));
    assert!(report.findings[0].chain[1].text.contains("sleep"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn shadowing_does_not_false_match() {
    let dir = temp_project(&[(
        "shadow.py",
        "import time as t\n\ndef time():\n    return 0\n\nasync def handler():\n    time()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(
        report.findings.is_empty(),
        "shadowed time() must not match time.sleep: {:?}",
        report.findings
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn alias_import_resolves_sleep() {
    let dir = temp_project(&[(
        "alias.py",
        "import time as t\n\nasync def handler():\n    t.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn from_import_resolves_sleep() {
    let dir = temp_project(&[(
        "from_imp.py",
        "from time import sleep as nap\n\nasync def go():\n    nap(0.1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn hidden_count_includes_only_unresolved_callback_sites() {
    let dir = temp_project(&[(
        "app.py",
        r#"
async def unknown(on_start, on_finish):
    on_start()
    on_finish()

async def known(callback): callback()
def noop(): pass
async def caller(): await known(noop)
"#,
    )]);
    let hidden = scan_path(&dir).unwrap();
    let shown = scan_path_with_options(
        &dir,
        AnalyzeOptions {
            show_unresolved: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(hidden.candidates.is_empty());
    assert_eq!(hidden.hidden_unresolved_candidates, 2);
    let mut calls = Vec::new();
    for candidate in &shown.candidates {
        assert_eq!(candidate.entry.name, "unknown");
        assert_eq!(candidate.reason, "dynamic-callback");
        calls.push(candidate.chain.last().unwrap().text.as_str());
    }
    calls.sort_unstable();
    assert_eq!(calls, ["on_finish()", "on_start()"]);
    assert_ne!(shown.candidates[0].id, shown.candidates[1].id);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn getattr_is_candidate_unresolved() {
    let dir = temp_project(&[(
        "dyn.py",
        "import time\n\nasync def handler():\n    getattr(time, 'sleep')(1)\n",
    )]);
    let hidden = scan_path(&dir).unwrap();
    assert!(
        hidden.findings.is_empty(),
        "getattr must not be a finding: {:?}",
        hidden.findings
    );
    assert!(
        hidden.candidates.is_empty(),
        "unresolved candidates hidden by default: {:?}",
        hidden.candidates
    );
    assert!(hidden.hidden_unresolved_candidates >= 1);

    let report = scan_path_with_options(
        &dir,
        AnalyzeOptions {
            include_non_production: false,
            show_unresolved: true,
        },
    )
    .unwrap();
    assert!(
        report.candidates.iter().any(|c| c.reason == "unresolved"),
        "expected unresolved candidate with --show-unresolved: {:?}",
        report.candidates
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cycle_in_call_graph() {
    let dir = temp_project(&[(
        "cycle.py",
        "import time\n\ndef a():\n    b()\n\ndef b():\n    a()\n    time.sleep(1)\n\nasync def handler():\n    a()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn finding_ids_stable_when_lines_inserted() {
    let base = temp_project(&[(
        "stable.py",
        "import time\n\nasync def handler():\n    time.sleep(1)\n",
    )]);
    let moved = temp_project(&[(
        "stable.py",
        "# header\n# more\nimport time\n\nasync def handler():\n    time.sleep(1)\n",
    )]);
    let a = scan_path(&base).unwrap();
    let b = scan_path(&moved).unwrap();
    assert_eq!(a.findings.len(), 1);
    assert_eq!(b.findings.len(), 1);
    assert_eq!(
        a.findings[0].id, b.findings[0].id,
        "ids must ignore line shifts"
    );
    assert_ne!(a.findings[0].chain[0].line, b.findings[0].chain[0].line);
    let _ = fs::remove_dir_all(base);
    let _ = fs::remove_dir_all(moved);
}

#[test]
fn multiple_sleeps_get_distinct_ids() {
    let dir = temp_project(&[(
        "multi.py",
        "import time\n\nasync def handler():\n    time.sleep(1)\n    time.sleep(2)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 2);
    assert_ne!(report.findings[0].id, report.findings[1].id);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn subprocess_run_sink() {
    let dir = temp_project(&[(
        "sub.py",
        "import subprocess\n\nasync def handler():\n    subprocess.run(['true'])\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, "blocking-subprocess");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn platform_subprocesses_depend_on_runtime_and_cache() {
    let dir = temp_project(&[(
        "headers.py",
        r#"import asyncio
import platform
from functools import lru_cache
from platform import architecture as arch

def bitness():
    return arch()[0]

@lru_cache(maxsize=None)
def headers(version):
    return version, bitness()

class Client:
    @property
    def default_headers(self):
        return headers('v1')

    async def request(self):
        return self.default_headers

async def inspect_runtime(path):
    return arch(executable=path), platform.processor(), platform.platform()

async def no_probe():
    arch('')
    arch(executable='')
    arch(bits='64bit', executable=None)
    platform.system()
    platform.machine()
    platform.uname()
    await asyncio.to_thread(arch)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.candidates.len(), 4, "{:?}", report.candidates);
    for c in &report.candidates {
        assert_eq!(c.rule, "blocking-subprocess");
        assert!(c.fix.hint.is_empty());
        match c.entry.name.as_str() {
            "Client.request" => {
                assert_eq!(c.reason, "cache-miss-dependent");
                assert_eq!(c.chain.last().unwrap().text, "arch()");
            }
            "inspect_runtime" => assert_eq!(c.reason, "platform-probe"),
            _ => panic!("unexpected platform probe: {c:?}"),
        }
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn pathlib_read_text_sink() {
    let dir = temp_project(&[(
        "pathio.py",
        "from pathlib import Path\n\nasync def handler():\n    Path('x').read_text()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, "blocking-file");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn os_stat_is_candidate_metadata() {
    let dir = temp_project(&[(
        "meta.py",
        "import os\n\nasync def handler():\n    os.stat('.')\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert!(
        report.candidates.iter().any(|c| c.reason == "metadata"),
        "{:?}",
        report.candidates
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn open_builtin_sink() {
    let dir = temp_project(&[(
        "fopen.py",
        "async def handler():\n    f = open('x')\n    f.close()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(
        report.findings.iter().any(|f| f.rule == "blocking-file"),
        "{:?}",
        report.findings
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn typed_method_receiver() {
    let dir = temp_project(&[(
        "recv.py",
        "import time\n\nclass Worker:\n    def block(self):\n        time.sleep(1)\n\nasync def handler():\n    w = Worker()\n    w.block()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].chain.len(), 2);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn similarly_named_async_method_does_not_prescribe_a_repair() {
    let dir = temp_project(&[(
        "twin.py",
        "import time\n\nclass Client:\n    def fetch(self):\n        time.sleep(1)\n    async def afetch(self):\n        return 1\n\nasync def handler():\n    Client().fetch()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, "blocking-sleep");
    assert!(
        report.findings[0].fix.hint.is_empty(),
        "a similar name does not prove equivalent behavior: {}",
        report.findings[0].fix.hint
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn syntax_error_marks_incomplete() {
    let dir = temp_project(&[(
        "broken.py",
        "import time\n\nasync def handler(:\n    time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(!report.complete);
    assert!(report.skipped.iter().any(|s| s.contains("broken.py")));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn accepts_single_py_file_path() {
    let dir = temp_project(&[(
        "only.py",
        "import time\n\nasync def handler():\n    time.sleep(1)\n",
    )]);
    let file = dir.join("only.py");
    let report = scan_path(&file).unwrap();
    assert!(report.complete);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].entry.file, "only.py");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn threading_lock_acquire_sink() {
    let dir = temp_project(&[(
        "locks.py",
        "import threading\n\nlock = threading.Lock()\n\nasync def handler():\n    lock.acquire()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, "blocking-lock");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn context_managed_thread_lock_is_a_candidate_across_python_versions() {
    for version in ["3.11", "3.13"] {
        let dir = temp_project(&[
            (
                ".venv/pyvenv.cfg",
                &format!("home = /usr/bin\nversion = {version}.0\n"),
            ),
            (
                &format!(".venv/lib/python{version}/site-packages/.keep"),
                "",
            ),
            (
                "locks.py",
                r#"import asyncio
import threading

class Manager:
    def __init__(self):
        self.lock = threading.Lock()

    async def refresh(self):
        with self.lock:
            await asyncio.sleep(0)

async def safe(lock: asyncio.Lock):
    async with lock:
        await asyncio.sleep(0)
"#,
            ),
        ]);
        let report = scan_path(&dir).unwrap();
        assert!(report.complete);
        assert_eq!(report.exit_code(), 0);
        assert_eq!(
            report.candidates.len(),
            1,
            "Python {version}: {:?}",
            report.candidates
        );
        let candidate = &report.candidates[0];
        assert_eq!(candidate.entry.name, "Manager.refresh");
        assert_eq!(candidate.rule, "blocking-lock");
        assert_eq!(candidate.reason, "short-lock");
        assert_eq!(candidate.chain[0].text, "self.lock");
        assert!(candidate.fix.hint.is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn sqlite3_connect_sink() {
    let dir = temp_project(&[(
        "db.py",
        "import sqlite3\n\nasync def handler():\n    sqlite3.connect('app.db')\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, "blocking-db");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn urllib_urlopen_sink() {
    let dir = temp_project(&[(
        "http.py",
        "import urllib.request\n\nasync def handler():\n    urllib.request.urlopen('http://example.com')\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, "blocking-http");
    let last = report.findings[0].chain.last().unwrap();
    assert!(
        last.resolution.contains("urllib.request.urlopen"),
        "must label stdlib urlopen, not urllib3: {:?}",
        last.resolution
    );
    assert!(
        !last.resolution.contains("urllib3"),
        "{:?}",
        last.resolution
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn function_local_import_resolves() {
    let dir = temp_project(&[(
        "local_imp.py",
        "async def handler():\n    import time\n    time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn skips_test_path_entries_by_default() {
    let dir = temp_project(&[(
        "tests/test_handler.py",
        "import time\n\nasync def test_handler():\n    time.sleep(1)\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert!(report.omitted_non_production_entries >= 1);

    let included = scan_path_with_options(
        &dir,
        AnalyzeOptions {
            include_non_production: true,
            show_unresolved: false,
        },
    )
    .unwrap();
    assert_eq!(included.findings.len(), 1, "{:?}", included.findings);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn merges_open_and_read_same_entry() {
    let dir = temp_project(&[(
        "fileio.py",
        "async def handler():\n    f = open('x')\n    data = f.read()\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(
        report.findings.len(),
        1,
        "open+read should merge: {:?}",
        report.findings
    );
    let texts: Vec<_> = report.findings[0]
        .chain
        .iter()
        .map(|c| c.text.as_str())
        .collect();
    assert!(texts.iter().any(|t| t.contains("open")), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("read")), "{texts:?}");
    let _ = fs::remove_dir_all(dir);
}
