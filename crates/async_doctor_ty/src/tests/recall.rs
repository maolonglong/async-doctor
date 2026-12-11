//! Regression tests for recall gaps:
//! 1. Constructor calls (`__init__`, `__post_init__`, `__new__`, inherited `__init__`,
//!    `super().__init__`, `@classmethod` `cls(...)`, offloaded constructors) + `Path.mkdir`.
//! 2. `importlib.resources` / `importlib_resources` `Traversable` reads & metadata
//!    + `@functools.cache` / `@lru_cache` decorated sync helpers.
//! 3. `with open(...) as f: f.write(...)` primary sink-site attribution.

use std::fs;

use super::helpers::temp_project;
use crate::scan_path;

#[test]
fn constructor_init_follows_into_helpers_and_path_mkdir() {
    let dir = temp_project(&[(
        "worker.py",
        concat!(
            "from pathlib import Path\n",
            "\n",
            "def _read_head(repo: Path) -> str:\n",
            "    return (repo / \".git\" / \"HEAD\").read_text()\n",
            "\n",
            "class Worker:\n",
            "    def __init__(self, home: Path) -> None:\n",
            "        self.sha = _read_head(Path.cwd())\n",
            "        (home / \"logs\").mkdir(parents=True)\n",
            "\n",
            "async def main() -> None:\n",
            "    w = Worker(Path(\"/tmp\"))\n",
        ),
    )]);
    let report = scan_path(&dir).unwrap();
    let main_findings: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.entry.name == "main" && f.rule == "blocking-file")
        .collect();
    assert_eq!(
        main_findings.len(),
        2,
        "expected read_text and mkdir findings from Worker.__init__: {:?}",
        report.findings
    );
    assert!(
        main_findings.iter().any(|f| {
            f.chain.iter().any(|s| s.text.contains("Worker("))
                && f.chain.iter().any(|s| s.text.contains("_read_head"))
                && f.chain.iter().any(|s| s.text.contains("read_text"))
        }),
        "expected chain main -> Worker(...) -> _read_head -> read_text: {:?}",
        main_findings
    );
    assert!(
        main_findings.iter().any(|f| {
            f.chain.iter().any(|s| s.text.contains("Worker("))
                && f.chain.iter().any(|s| {
                    s.text.contains("mkdir") && s.resolution.contains("pathlib.Path.mkdir")
                })
        }),
        "expected chain main -> Worker(...) -> Path.mkdir: {:?}",
        main_findings
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn constructor_lifecycle_post_init_new_inheritance_super_classmethod_and_offload() {
    let dir = temp_project(&[
        (
            "base.py",
            concat!(
                "from pathlib import Path\n",
                "\n",
                "class BaseWorker:\n",
                "    def __init__(self, root: Path) -> None:\n",
                "        (root / \"state\").mkdir()\n",
            ),
        ),
        (
            "app.py",
            concat!(
                "import asyncio\n",
                "import time\n",
                "from dataclasses import dataclass\n",
                "from pathlib import Path\n",
                "from base import BaseWorker\n",
                "\n",
                "@dataclass\n",
                "class LoadedConfig:\n",
                "    path: Path\n",
                "    def __post_init__(self) -> None:\n",
                "        self.raw = self.path.read_text()\n",
                "\n",
                "class CustomNew:\n",
                "    def __new__(cls):\n",
                "        time.sleep(0.01)\n",
                "        return super().__new__(cls)\n",
                "\n",
                "class InheritedInit(BaseWorker):\n",
                "    pass\n",
                "\n",
                "class SuperInit(BaseWorker):\n",
                "    def __init__(self, root: Path) -> None:\n",
                "        super().__init__(root)\n",
                "\n",
                "class FactoryService:\n",
                "    def __init__(self, target: Path) -> None:\n",
                "        target.unlink()\n",
                "\n",
                "    @classmethod\n",
                "    def create(cls, target: Path) -> \"FactoryService\":\n",
                "        return cls(target)\n",
                "\n",
                "async def entry_post_init(p: Path) -> None:\n",
                "    LoadedConfig(p)\n",
                "\n",
                "async def entry_new() -> None:\n",
                "    CustomNew()\n",
                "\n",
                "async def entry_inherited(p: Path) -> None:\n",
                "    InheritedInit(p)\n",
                "\n",
                "async def entry_super(p: Path) -> None:\n",
                "    SuperInit(p)\n",
                "\n",
                "async def entry_factory(p: Path) -> None:\n",
                "    FactoryService.create(p)\n",
                "\n",
                "async def entry_offloaded(p: Path) -> None:\n",
                "    await asyncio.to_thread(LoadedConfig, p)\n",
                "    loop = asyncio.get_running_loop()\n",
                "    await loop.run_in_executor(None, SuperInit, p)\n",
            ),
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    let names: std::collections::BTreeSet<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in [
        "entry_post_init",
        "entry_new",
        "entry_inherited",
        "entry_super",
        "entry_factory",
    ] {
        assert!(
            names.contains(expected),
            "missing finding for {expected}; got names={names:?}, findings={:?}",
            report.findings
        );
    }
    assert!(
        !names.contains("entry_offloaded"),
        "offloaded constructor calls must not produce findings (including offload-coroutine): {:?}",
        report.findings
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn importlib_resources_traversable_and_functools_cache_helpers() {
    let dir = temp_project(&[
        (
            "helpers.py",
            concat!(
                "import functools\n",
                "from functools import cache, lru_cache\n",
                "from importlib.resources import files\n",
                "\n",
                "@cache\n",
                "def cached_skill(name: str) -> str:\n",
                "    return files(\"mypkg\").joinpath(\"skills\", name, \"SKILL.md\").read_text(encoding=\"utf-8\")\n",
                "\n",
                "@lru_cache(maxsize=16)\n",
                "def lru_bytes(name: str) -> bytes:\n",
                "    return files(\"mypkg\").joinpath(name).read_bytes()\n",
                "\n",
                "@functools.cache\n",
                "def mod_cached_open(name: str) -> str:\n",
                "    with (files(\"mypkg\") / name).open(\"r\", encoding=\"utf-8\") as f:\n",
                "        return f.read()\n",
            ),
        ),
        (
            "app.py",
            concat!(
                "from importlib.resources import files, read_text, is_resource\n",
                "import importlib_resources\n",
                "import helpers\n",
                "from helpers import cached_skill, lru_bytes\n",
                "\n",
                "async def load_direct(name: str) -> str:\n",
                "    return files(\"mypkg\").joinpath(\"skills\", name, \"SKILL.md\").read_text(encoding=\"utf-8\")\n",
                "\n",
                "async def load_functional() -> str:\n",
                "    return read_text(\"mypkg\", \"README.txt\")\n",
                "\n",
                "async def load_backport(name: str) -> str:\n",
                "    return importlib_resources.files(\"mypkg\").joinpath(name).read_text(encoding=\"utf-8\")\n",
                "\n",
                "async def load_via_cached(name: str) -> bytes:\n",
                "    _ = cached_skill(name)\n",
                "    _ = helpers.mod_cached_open(name)\n",
                "    return lru_bytes(name)\n",
                "\n",
                "async def check_metadata_only(name: str) -> bool:\n",
                "    a = files(\"mypkg\").joinpath(name).is_file()\n",
                "    b = files(\"mypkg\").joinpath(name).is_dir()\n",
                "    c = is_resource(\"mypkg\", name)\n",
                "    d = importlib_resources.files(\"mypkg\").joinpath(name).is_file()\n",
                "    return a or b or c or d\n",
            ),
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    let finding_entries: std::collections::BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-file")
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in ["load_direct", "load_functional", "load_backport"] {
        assert!(
            finding_entries.contains(expected),
            "expected blocking-file finding for {expected}; got {finding_entries:?}, findings={:?}",
            report.findings
        );
    }
    assert!(
        !finding_entries.contains("load_via_cached"),
        "@cache/@lru_cache helpers must route to cache-miss-dependent candidates, not findings: {:?}",
        report.findings
    );
    let cached_candidates: Vec<_> = report
        .candidates
        .iter()
        .filter(|c| c.entry.name == "load_via_cached" && c.reason == "cache-miss-dependent")
        .collect();
    assert_eq!(
        cached_candidates.len(),
        3,
        "all 3 @cache/@lru_cache helpers must be followed as cache-miss-dependent candidates: {:?}",
        report.candidates
    );
    assert!(
        cached_candidates
            .iter()
            .all(|c| c.conditions.iter().any(|t| t == "cache_miss_dependent")),
        "cached candidates must preserve cache_miss_dependent condition tag: {:?}",
        cached_candidates
    );
    assert!(
        !finding_entries.contains("check_metadata_only"),
        "Traversable.is_file/is_dir and is_resource must be metadata candidates, never findings: {:?}",
        report.findings
    );
    let metadata_candidates = report
        .candidates
        .iter()
        .filter(|c| c.entry.name == "check_metadata_only" && c.reason == "metadata")
        .count();
    assert!(
        metadata_candidates >= 3,
        "expected metadata candidates for Traversable.is_file/is_dir/is_resource, got {metadata_candidates}: {:?}",
        report.candidates
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn with_open_write_attributes_sink_site_to_open_line() {
    let dir = temp_project(&[(
        "io_mod.py",
        concat!(
            "from pathlib import Path\n",
            "\n",
            "async def save(p: Path, data: str) -> None:\n",
            "    with open(p, \"w\", encoding=\"utf-8\") as f:\n",
            "        f.write(data)\n",
        ),
    )]);
    let report = scan_path(&dir).unwrap();
    assert_eq!(
        report.findings.len(),
        1,
        "with open + f.write must merge into 1 finding: {:?}",
        report.findings
    );
    let f = &report.findings[0];
    assert_eq!(
        f.chain.len(),
        2,
        "merged chain must retain open and write steps: {:?}",
        f.chain
    );
    assert_eq!(f.chain[0].line, 4);
    assert_eq!(f.chain[1].line, 5);
    assert!(
        f.why.contains("io_mod.py:4"),
        "f.why must point to the open line (line 4), got: {}",
        f.why
    );
    assert_eq!(report.sink_sites.len(), 1);
    let site = &report.sink_sites[0];
    assert_eq!(
        site.line, 4,
        "sinkSites must attribute to the open line (line 4), not f.write (line 5): {:?}",
        site
    );
    assert!(
        site.text.contains("open("),
        "sinkSites text must show the open statement: {:?}",
        site
    );
    let _ = fs::remove_dir_all(dir);
}

/// `@functools.cached_property` getters are followed like `@property`.
#[test]
fn cached_property_getter_is_followed() {
    let dir = temp_project(&[(
        "cfg.py",
        concat!(
            "import functools\n",
            "from pathlib import Path\n",
            "\n",
            "class Cfg:\n",
            "    @functools.cached_property\n",
            "    def data(self):\n",
            "        return Path(\"x\").read_text()\n",
            "\n",
            "async def handler():\n",
            "    c = Cfg()\n",
            "    return c.data\n",
        ),
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "blocking-file" && f.entry.name == "handler"),
        "cached_property read_text must be a blocking-file finding: {:?}",
        report.findings
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn pure_constructors_produce_no_findings() {
    let dir = temp_project(&[(
        "app.py",
        concat!(
            "import time\n",
            "from dataclasses import dataclass\n",
            "\n",
            "class Plain:\n",
            "    def __init__(self, x):\n",
            "        self.x = x\n",
            "\n",
            "@dataclass\n",
            "class Holder:\n",
            "    x: int\n",
            "\n",
            "class MyErr(Exception):\n",
            "    def __init__(self, msg):\n",
            "        super().__init__(msg)\n",
            "\n",
            "async def via_plain():\n",
            "    Plain(1)\n",
            "\n",
            "async def via_dataclass():\n",
            "    Holder(1)\n",
            "\n",
            "async def via_exc():\n",
            "    MyErr(\"x\")\n",
        ),
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(
        report.findings.is_empty() && report.candidates.is_empty(),
        "pure constructors must not report: {:?} {:?}",
        report.findings.len(),
        report.candidates.len()
    );
}

#[test]
fn contextmanager_and_asynccontextmanager_follow_body_on_with_enter() {
    let dir = temp_project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\n"),
        (
            ".venv/lib/python3.12/site-packages/cm_pkg/__init__.py",
            concat!(
                "import time\n",
                "from contextlib import asynccontextmanager\n",
                "\n",
                "@asynccontextmanager\n",
                "async def third_party_acm():\n",
                "    time.sleep(1)\n",
                "    yield 'res'\n",
            ),
        ),
        (
            "tests/cm_helpers.py",
            concat!(
                "import contextlib\n",
                "import time\n",
                "\n",
                "@contextlib.asynccontextmanager\n",
                "async def project_acm():\n",
                "    time.sleep(1)\n",
                "    yield 'conn'\n",
            ),
        ),
        (
            "cm_app.py",
            r#"
from contextlib import contextmanager
import time
import cm_pkg
from tests.cm_helpers import project_acm

@contextmanager
def sync_cm():
    time.sleep(1)
    yield "lock"

def bare_gen():
    time.sleep(1)
    yield 1

async def via_sync_cm():
    with sync_cm():
        pass

async def via_third_party_acm():
    async with cm_pkg.third_party_acm():
        pass

async def via_project_acm():
    async with project_acm():
        pass

async def unconsumed_cm_and_gen_clean():
    _c = sync_cm()
    _g = bare_gen()
"#,
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);

    let entries: std::collections::BTreeSet<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        entries.contains("via_sync_cm"),
        "with sync_cm() must follow @contextmanager body: {entries:?} {:?}",
        report.findings
    );
    assert!(
        entries.contains("via_third_party_acm"),
        "async with cm_pkg.third_party_acm() must follow @asynccontextmanager body: {entries:?} {:?}",
        report.findings
    );
    assert!(
        entries.contains("via_project_acm"),
        "async with project_acm() must follow first-party @asynccontextmanager body: {entries:?} {:?}",
        report.findings
    );
    assert!(
        !entries.contains("unconsumed_cm_and_gen_clean"),
        "bare unconsumed generator/contextmanager call must not report: {:?}",
        report.findings
    );
}

#[test]
fn pyi_stub_package_follows_sibling_py_implementation() {
    let dir = temp_project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\n"),
        (
            ".venv/lib/python3.12/site-packages/stubpkg/__init__.pyi",
            "def run_sync_io() -> str: ...\n",
        ),
        (
            ".venv/lib/python3.12/site-packages/stubpkg/__init__.py",
            concat!(
                "# leading implementation comments shift byte offsets vs .pyi\n",
                "import time\n",
                "\n",
                "def run_sync_io() -> str:\n",
                "    time.sleep(1)\n",
                "    return 'done'\n",
            ),
        ),
        (
            ".venv/lib/python3.12/site-packages/stubpkg/client.pyi",
            concat!("class Client:\n", "    def fetch(self) -> bytes: ...\n",),
        ),
        (
            ".venv/lib/python3.12/site-packages/stubpkg/client.py",
            concat!(
                "# implementation module with extra helpers before Client\n",
                "import time\n",
                "\n",
                "def _noop() -> None:\n",
                "    return None\n",
                "\n",
                "class Client:\n",
                "    def fetch(self) -> bytes:\n",
                "        time.sleep(1)\n",
                "        return b'ok'\n",
            ),
        ),
        (
            "app.py",
            r#"
import stubpkg
from stubpkg.client import Client

async def via_stub_fn() -> str:
    return stubpkg.run_sync_io()

async def via_stub_method() -> bytes:
    return Client().fetch()
"#,
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);

    let entries: std::collections::BTreeSet<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        entries.contains("via_stub_fn"),
        ".pyi function must follow sibling .py implementation: {entries:?} {:?}",
        report.findings
    );
    assert!(
        entries.contains("via_stub_method"),
        ".pyi class method must follow sibling .py implementation: {entries:?} {:?}",
        report.findings
    );
}
