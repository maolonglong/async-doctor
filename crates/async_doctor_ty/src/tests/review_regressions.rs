//! Regression tests for deep-review cache parity, Prove-only precision,
//! third-party follow helpers, union/ClassLiteral resolution, and scan fingerprints.

use std::fs;

use async_doctor_core::AnalyzeOptions;

use super::helpers::{fresh_cache_dir, temp_project};
use crate::extract::FOLLOW_BUDGET_DEFAULT;
use crate::extract::follow::{reset_third_party_file_parse_count, third_party_file_parse_count};
use crate::scan_cache::scan_input_fingerprint;
use crate::{scan_path, scan_path_with_cache};

#[test]
fn package_cache_lambda_conditional_and_nested_offload_helpers_cold_warm_identical() {
    let dir = temp_project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\nversion = 3.12.4\n"),
        (
            ".venv/lib/python3.12/site-packages/mypkg/__init__.py",
            concat!(
                "import asyncio, time\n",
                "async def _run_in_pool(fn, *a, **kw):\n",
                "    return await asyncio.to_thread(fn, *a, **kw)\n",
                "def make_runner(fn):\n",
                "    def wrapped(*a, **kw):\n",
                "        return _run_in_pool(fn, *a, **kw)\n",
                "    return wrapped\n",
                "def schedule():\n",
                "    asyncio.get_running_loop().call_soon(lambda: time.sleep(0.1))\n",
                "def schedule_cond(flag: bool):\n",
                "    asyncio.get_running_loop().call_soon(\n",
                "        lambda: time.sleep(0.1) if flag else None\n",
                "    )\n",
                "async def run_offloaded():\n",
                "    def in_thread(fn):\n",
                "        async def wrapped(*a, **kw):\n",
                "            return await asyncio.to_thread(fn, *a, **kw)\n",
                "        return wrapped\n",
                "    @in_thread\n",
                "    def job():\n",
                "        time.sleep(0.1)\n",
                "    await job()\n",
                "    await make_runner(lambda: time.sleep(0.1))()\n",
            ),
        ),
        (
            ".venv/lib/python3.12/site-packages/mypkg-1.0.dist-info/METADATA",
            "Name: mypkg\nVersion: 1.0\n",
        ),
        (
            ".venv/lib/python3.12/site-packages/mypkg-1.0.dist-info/RECORD",
            "mypkg/__init__.py,,\n",
        ),
    ]);
    let app_src = concat!(
        "import mypkg\n",
        "async def h_uncond():\n",
        "    mypkg.schedule()\n",
        "async def h_cond(flag: bool):\n",
        "    mypkg.schedule_cond(flag)\n",
        "async def h_offloaded():\n",
        "    await mypkg.run_offloaded()\n",
    );
    let a_py = dir.join("a.py");
    let b_py = dir.join("b.py");
    fs::write(&a_py, app_src).unwrap();
    fs::write(&b_py, app_src).unwrap();

    let shared_cache = fresh_cache_dir("rev-pkg-lambda-shared");
    let cold_cache = fresh_cache_dir("rev-pkg-lambda-cold");

    let _seed = scan_path_with_cache(&a_py, Some(&shared_cache)).unwrap();
    reset_third_party_file_parse_count();
    let warm = scan_path_with_cache(&b_py, Some(&shared_cache)).unwrap();
    assert_eq!(
        third_party_file_parse_count(),
        0,
        "warm PackageCache hit must not re-parse mypkg/__init__.py"
    );
    let cold = scan_path_with_cache(&b_py, Some(&cold_cache)).unwrap();

    let warm_json = serde_json::to_string(&warm).unwrap();
    let cold_json = serde_json::to_string(&cold).unwrap();
    assert_eq!(warm_json, cold_json, "cold/warm JSON parity broke");

    let finding_entries: Vec<&str> = warm
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(finding_entries, vec!["h_uncond"]);
    assert!(
        warm.candidates.iter().any(|c| c.entry.name == "h_cond"),
        "third-party conditional lambda must grade as candidate, not finding: {:?}",
        warm.candidates
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&shared_cache);
    let _ = fs::remove_dir_all(&cold_cache);
}

#[test]
fn package_cache_inherited_classmethod_alias_seed_order_cold_warm_identical() {
    let dir = temp_project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\n"),
        (
            ".venv/lib/python3.12/site-packages/models/__init__.py",
            concat!(
                "class Base:\n",
                "    @classmethod\n",
                "    def validate(cls, fn):\n",
                "        return fn()\n",
                "class SubA(Base):\n",
                "    pass\n",
                "class SubB(Base):\n",
                "    pass\n",
            ),
        ),
        (
            ".venv/lib/python3.12/site-packages/models-1.0.dist-info/METADATA",
            "Name: models\nVersion: 1.0\n",
        ),
        (
            ".venv/lib/python3.12/site-packages/models-1.0.dist-info/RECORD",
            "models/__init__.py,,\n",
        ),
        (
            "seed_ba.py",
            concat!(
                "import time\n",
                "from models import SubA, SubB\n",
                "def via_a():\n",
                "    SubA.validate(lambda: time.sleep(0.1))\n",
                "async def entry():\n",
                "    SubB.validate(lambda: time.sleep(0.1))\n",
                "    via_a()\n",
            ),
        ),
        (
            "use_a.py",
            "import time\nfrom models import SubA\nasync def entry():\n    SubA.validate(lambda: time.sleep(0.1))\n",
        ),
    ]);
    let shared_cache = fresh_cache_dir("rev-alias-order-shared");
    let cold_cache = fresh_cache_dir("rev-alias-order-cold");

    // Wave 0 extracts `SubB.validate` first; Wave 1 aliases `SubA.validate` to the
    // already-extracted `Base.validate` FunctionId and persists both in PackageCache.
    let _ = scan_path_with_cache(&dir.join("seed_ba.py"), Some(&shared_cache)).unwrap();
    reset_third_party_file_parse_count();
    let warm = scan_path_with_cache(&dir.join("use_a.py"), Some(&shared_cache)).unwrap();
    assert_eq!(third_party_file_parse_count(), 0);
    let cold = scan_path_with_cache(&dir.join("use_a.py"), Some(&cold_cache)).unwrap();

    assert_eq!(
        serde_json::to_string(&warm).unwrap(),
        serde_json::to_string(&cold).unwrap(),
        "seeding SubB before SubA must not change SubA's warm finding ID or resolution"
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&shared_cache);
    let _ = fs::remove_dir_all(&cold_cache);
}

#[test]
fn prove_only_unwrapped_partials_callbacks_iter_sentinel_and_flow_sensitive_rebindings() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import asyncio, concurrent.futures, functools, io, logging, os, pathlib, queue, sqlite3, threading, time

def lazy_gen():
    time.sleep(1)
    yield 1

def make_gen(f):
    return f()

def guarded_worker(sync: bool = False):
    if sync:
        time.sleep(1)

def guarded_gen(sync: bool = False):
    if sync:
        time.sleep(1)
    yield 1

async def clean_cases(
    lock: threading.Lock,
    q: queue.Queue,
    fut: concurrent.futures.Future,
    p: pathlib.Path,
    abort: bool,
):
    functools.partial(lock.acquire, False)()
    functools.partial(q.get, block=False)()
    functools.partial(fut.result, 0)()
    functools.partial(open, io.BytesIO(b"x"))()
    functools.partial(os.waitpid, 1, os.WNOHANG)()
    functools.partial(logging.FileHandler, "a.log", delay=True)()
    functools.partial(p.mkdir, exist_ok=True)()
    loop = asyncio.get_running_loop()
    loop.call_soon(lock.acquire, False)
    loop.call_soon(guarded_worker)
    conn = sqlite3.connect(":memory:")
    cur = conn.cursor()
    list(iter(cur.fetchone, None))
    for _g in iter(lazy_gen, None):
        break
    make_gen(lazy_gen)
    g = guarded_gen()
    list(g)
    fn = lambda: None
    if abort:
        fn = functools.partial(time.sleep, 1)
        return
    fn()
    cb = functools.partial(time.sleep, 1)
    def cb():
        return None
    cb()
    cb2 = functools.partial(time.sleep, 1)
    (cb2 := (lambda: None))()

async def real_blocking():
    cb = functools.partial(time.sleep, 1)
    cb()
"#,
    )]);

    let report = scan_path(&dir.join("app.py")).unwrap();
    let _ = fs::remove_dir_all(&dir);

    let finding_entries: Vec<&str> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        finding_entries,
        vec!["real_blocking"],
        "unexpected findings: {:?}",
        report.findings
    );
    assert!(
        report.candidates.iter().any(|c| {
            c.entry.name == "clean_cases"
                && c.rule == "blocking-file"
                && c.reason == "cheap-path-op"
        }),
        "partial(p.mkdir, exist_ok=True)() must keep cheap-path-op candidate: {:?}",
        report.candidates
    );
}

#[test]
fn union_class_literal_decorated_class_offload_redis_lock_cm_and_stdlib_env_count() {
    let stdlib_dir = temp_project(&[(
        "only_stdlib.py",
        r#"
import asyncio, importlib.metadata, io, json, pathlib, time

def add_call(cls):
    cls.__call__ = lambda self: time.sleep(0.01)
    return cls

@add_call
class Job:
    pass

async def clean(
    cm: asyncio.Lock | asyncio.Runner,
    stream: io.FileIO | io.StringIO,
):
    with cm:
        pass
    stream.read()
    _ = importlib.metadata.Distribution.version
    _ = (json.dumps({}), pathlib.PurePath("a"))
    await asyncio.to_thread(Job())
"#,
    )]);
    let stdlib_report = crate::hermetic_env::with_clean_venv_env(|| {
        scan_path(&stdlib_dir.join("only_stdlib.py")).unwrap()
    });
    let _ = fs::remove_dir_all(&stdlib_dir);

    assert!(
        stdlib_report.findings.is_empty(),
        "expected 0 findings on ambiguous unions / ClassLiteral: {:?}",
        stdlib_report.findings
    );
    assert!(
        stdlib_report.advice.is_empty(),
        "decorated class instance must not trigger eager-offload-call: {:?}",
        stdlib_report.advice
    );
    assert_eq!(
        stdlib_report.environment.resolved_third_party, 0,
        "stdlib modules must not inflate resolved_third_party: {:?}",
        stdlib_report.environment
    );

    let redis_dir = temp_project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\n"),
        (
            ".venv/lib/python3.12/site-packages/redis/__init__.py",
            concat!(
                "class Lock:\n",
                "    def __enter__(self):\n",
                "        return self\n",
                "    def __exit__(self, *a):\n",
                "        pass\n",
                "class Redis:\n",
                "    def lock(self, name: str):\n",
                "        return Lock()\n",
            ),
        ),
        (
            "app.py",
            concat!(
                "import redis\n",
                "async def enter_lock(c: redis.Redis):\n",
                "    with c.lock('k'):\n",
                "        pass\n",
                "async def factory_only(c: redis.Redis):\n",
                "    c.lock('k')\n",
            ),
        ),
    ]);
    let redis_report = scan_path(&redis_dir.join("app.py")).unwrap();
    let _ = fs::remove_dir_all(&redis_dir);

    let entries: Vec<(&str, &str)> = redis_report
        .findings
        .iter()
        .map(|f| (f.entry.name.as_str(), f.rule.as_str()))
        .collect();
    assert_eq!(entries, vec![("enter_lock", "blocking-db")]);
}

#[test]
fn scan_cache_fingerprint_invalidates_on_pyvenv_cfg_pth_target_and_unpackaged_site_packages() {
    let outer = temp_project(&[
        ("ext_lib/extmod.py", "def ping():\n    return 1\n"),
        ("pkg/__init__.py", "X = 1\n"),
        ("pkg/sub/__init__.py", ""),
        (
            "pkg/sub/.venv/pyvenv.cfg",
            "home = /usr/bin\nversion = 3.12.1\n",
        ),
        (
            "pkg/sub/.venv/lib/python3.12/site-packages/rawmod/__init__.py",
            "Y = 1\n",
        ),
        ("pkg/sub/app.py", "async def h():\n    return 1\n"),
    ]);
    let ext_canon = outer.join("ext_lib").canonicalize().unwrap();
    let sp = outer.join("pkg/sub/.venv/lib/python3.12/site-packages");
    fs::write(sp.join("ext.pth"), format!("{}\n", ext_canon.display())).unwrap();

    let scan_root = outer.join("pkg/sub");
    let files = [scan_root.join("app.py"), scan_root.join("__init__.py")];
    let compute_fp = || {
        crate::hermetic_env::with_clean_venv_env(|| {
            scan_input_fingerprint(
                &scan_root,
                &files,
                AnalyzeOptions::default(),
                FOLLOW_BUDGET_DEFAULT,
            )
        })
    };
    let fp0 = compute_fp();

    // 1. pyvenv.cfg version bump invalidates even when no dist-info changed.
    fs::write(
        scan_root.join(".venv/pyvenv.cfg"),
        "home = /usr/bin\nversion = 3.13.0\n",
    )
    .unwrap();
    let fp1 = compute_fp();
    assert_ne!(fp0, fp1, "pyvenv.cfg change must invalidate ScanCacheKey");

    // 2. External .pth target edit invalidates.
    fs::write(
        outer.join("ext_lib/extmod.py"),
        "def ping():\n    return 2\n",
    )
    .unwrap();
    let fp2 = compute_fp();
    assert_ne!(
        fp1, fp2,
        "external .pth target edit must invalidate ScanCacheKey"
    );

    // 3. Unpackaged site-packages directory edit (without .dist-info) invalidates.
    fs::write(sp.join("rawmod/__init__.py"), "Y = 2\n").unwrap();
    let fp3 = compute_fp();
    assert_ne!(
        fp2, fp3,
        "unpackaged site-packages edit must invalidate ScanCacheKey"
    );

    // 4. Parent package __init__.py edit invalidates subpackage scan root.
    fs::write(outer.join("pkg/__init__.py"), "X = 2\n").unwrap();
    let fp4 = compute_fp();
    assert_ne!(
        fp3, fp4,
        "parent package edit must invalidate subpackage ScanCacheKey"
    );

    let _ = fs::remove_dir_all(&outer);
}

#[test]
fn ephemeral_async_client_ignores_except_rollback_and_preserves_normal_closes() {
    let dir = temp_project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\nversion = 3.12.4\n"),
        (
            ".venv/lib/python3.12/site-packages/httpx/__init__.py",
            concat!(
                "class AsyncClient:\n",
                "    def __init__(self, **kwargs):\n",
                "        pass\n",
                "    async def __aenter__(self):\n",
                "        return self\n",
                "    async def __aexit__(self, *args):\n",
                "        return False\n",
                "    async def get(self, url: str):\n",
                "        return None\n",
                "    async def aclose(self):\n",
                "        return None\n",
            ),
        ),
        (
            "app.py",
            r#"
import asyncio
import httpx

class App:
    def get(self, path: str):
        def deco(fn):
            return fn
        return deco

app = App()

class Wrapper:
    def __init__(self, *, http_client):
        self.http_client = http_client

class LazyHolder:
    def __init__(self):
        self._client = None
        self._fallback = None
        self._lock = asyncio.Lock()

    async def get_try_rollback(self):
        async with self._lock:
            if self._client is not None:
                return self._client
            http = None
            try:
                http = httpx.AsyncClient(trust_env=False)
                self._client = Wrapper(http_client=http)
                return self._client
            except Exception:
                if http is not None:
                    await http.aclose()
                return None

    async def get_ctor_before_try_rollback(self):
        http = httpx.AsyncClient(trust_env=False)
        try:
            self._client = Wrapper(http_client=http)
            return self._client
        except Exception:
            await http.aclose()
            raise

    async def get_nested_except_rollback(self):
        try:
            raise RuntimeError("primary")
        except RuntimeError:
            http = None
            try:
                http = httpx.AsyncClient(trust_env=False)
                self._fallback = Wrapper(http_client=http)
                return self._fallback
            except ValueError:
                if http is not None:
                    await http.aclose()
                raise

async def loop_lazy_try_except_rollback(holder: LazyHolder, items: list[int]):
    for _ in items:
        await holder.get_try_rollback()

async def loop_ctor_before_try_except_rollback(holder: LazyHolder, items: list[int]):
    for _ in items:
        await holder.get_ctor_before_try_rollback()

async def loop_nested_except_rollback(holder: LazyHolder, items: list[int]):
    for _ in items:
        await holder.get_nested_except_rollback()

async def loop_try_finally_guarded_close(urls: list[str]):
    for url in urls:
        c = None
        try:
            c = httpx.AsyncClient()
            await c.get(url)
        finally:
            if c is not None:
                await c.aclose()

async def loop_except_then_normal_close(urls: list[str]):
    for url in urls:
        c = httpx.AsyncClient()
        try:
            await c.get(url)
        except RuntimeError:
            await c.aclose()
            raise
        await c.aclose()

async def loop_except_and_else_close(urls: list[str]):
    for url in urls:
        c = httpx.AsyncClient()
        try:
            await c.get(url)
        except RuntimeError:
            await c.aclose()
            raise
        else:
            await c.aclose()

@app.get("/fallback")
async def route_self_contained_in_except():
    try:
        raise RuntimeError("primary")
    except RuntimeError:
        c = httpx.AsyncClient()
        await c.get("https://example.com")
        await c.aclose()
"#,
        ),
    ]);
    let cache = fresh_cache_dir("ephemeral_rollback");
    let cold = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let warm = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    assert_eq!(
        serde_json::to_string(&cold).unwrap(),
        serde_json::to_string(&warm).unwrap(),
        "cold and warm reports must be byte-identical"
    );

    let ephemeral: std::collections::BTreeSet<&str> = cold
        .advice
        .iter()
        .filter(|a| a.rule == "ephemeral-async-client")
        .map(|a| a.entry.name.as_str())
        .collect();

    for banned in [
        "loop_lazy_try_except_rollback",
        "loop_ctor_before_try_except_rollback",
        "loop_nested_except_rollback",
    ] {
        assert!(
            !ephemeral.contains(banned),
            "exception-rollback close must not emit ephemeral-async-client for {banned}: {ephemeral:?}"
        );
    }
    for expected in [
        "loop_try_finally_guarded_close",
        "loop_except_then_normal_close",
        "loop_except_and_else_close",
        "route_self_contained_in_except",
    ] {
        assert!(
            ephemeral.contains(expected),
            "normal teardown must still emit ephemeral-async-client for {expected}: {ephemeral:?}"
        );
    }

    let _ = fs::remove_dir_all(&cache);
    let _ = fs::remove_dir_all(&dir);
}
