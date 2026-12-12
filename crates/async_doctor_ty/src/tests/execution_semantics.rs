//! Public scan contracts for Python execution, not just callable syntax.

use std::collections::BTreeSet;

use super::helpers::{fixtures_dir, temp_project};
use crate::scan_path;

#[test]
fn nested_run_is_guarded_only_when_the_loop_probe_is_the_only_failure_source() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import asyncio
from asyncio import get_running_loop as probe

async def safe():
    try:
        loop = probe()
    except RuntimeError:
        asyncio.run(asyncio.sleep(0))

async def later_failure():
    try:
        asyncio.get_running_loop()
        raise RuntimeError('other failure')
    except RuntimeError:
        asyncio.run(asyncio.sleep(0))

async def wrapped():
    try:
        raise RuntimeError(asyncio.get_running_loop())
    except RuntimeError:
        asyncio.run(asyncio.sleep(0))

async def unrelated():
    def get_running_loop(): raise RuntimeError()
    try:
        get_running_loop()
    except RuntimeError:
        asyncio.run(asyncio.sleep(0))
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = std::fs::remove_dir_all(dir);
    let entries: BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "nested-event-loop")
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        entries,
        BTreeSet::from(["later_failure", "wrapped", "unrelated"])
    );
}

#[test]
fn coroutine_protocol_use_diagnoses_without_an_async_protocol_rewrite() {
    let report = scan_path(&fixtures_dir().join("python_execution")).unwrap();
    for name in [
        "coroutine_sync_for",
        "coroutine_async_for",
        "coroutine_named_for",
        "coroutine_sync_with",
        "coroutine_async_with",
    ] {
        let findings: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.entry.name == name)
            .collect();
        assert_eq!(findings.len(), 1, "{name}: {findings:?}");
        assert_eq!(findings[0].rule, "unawaited-coroutine", "{name}");
        assert!(
            findings[0].fix.hint.is_empty(),
            "{name}: {:?}",
            findings[0].fix
        );
    }
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.entry.name == "coroutine_awaited_ok"),
        "awaiting the returned list/context manager is valid: {:?}",
        report.findings
    );
    assert!(
        report.findings.iter().any(|f| {
            f.entry.name == "coroutine_nested_generator_lambda" && f.rule == "offload-coroutine"
        }),
        "yield in a nested lambda does not turn its enclosing coroutine into an async generator"
    );
}

#[test]
fn offload_wrappers_preserve_their_own_event_loop_work() {
    let report = scan_path(&fixtures_dir().join("python_execution")).unwrap();
    let names: BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep" && f.entry.name.starts_with("wrapper_"))
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["wrapper_preamble", "wrapper_postamble"]),
        "wrapper code runs on the loop; only its target runs on a worker"
    );
}

#[test]
fn named_generator_bodies_run_on_consumption_not_creation() {
    let report = scan_path(&fixtures_dir().join("python_execution")).unwrap();
    let names: BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep" && f.entry.name.starts_with("generator_"))
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "generator_alias",
            "generator_alias_after_rebind",
            "generator_created_offloop",
            "generator_for",
            "generator_forwarded_true",
            "generator_named",
            "generator_partial_worker_consumption",
        ]),
        "track deferred bodies and literal guards without treating creation as execution"
    );
}

#[test]
fn asyncio_callbacks_execute_on_the_event_loop_including_threadsafe_submission() {
    let report = scan_path(&fixtures_dir().join("python_execution")).unwrap();
    let names: BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep" && f.entry.name.starts_with("callback_"))
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "callback_argument_true",
            "callback_at",
            "callback_bound_method",
            "callback_external",
            "callback_future",
            "callback_future_partial",
            "callback_keyword",
            "callback_lambda_argument_true",
            "callback_later_partial",
            "callback_partial_argument_true",
            "callback_partial_keyword_true",
            "callback_rebound_parameter",
            "callback_soon",
            "callback_task",
            "callback_threadsafe",
        ]),
        "only typed asyncio scheduling invokes callbacks; forward callback arguments"
    );
}

#[test]
fn implicit_context_protocols_follow_local_and_inherited_method_bodies() {
    let report = scan_path(&fixtures_dir().join("python_execution")).unwrap();
    let names: BTreeSet<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep" && f.entry.name.starts_with("context_"))
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "context_async_enter",
            "context_enter_inherited",
            "context_enter_inline",
            "context_enter_named",
            "context_exit_inline",
            "context_exit_named",
        ]),
        "with invokes type-level __enter__/__exit__, unless the whole use is offloaded"
    );
}

#[test]
fn generator_arg_to_async_for_callee_is_not_consumed_on_loop() {
    let dir = super::helpers::temp_project(&[(
        "app.py",
        r#"
import itertools
import time

def sync_chunks():
    with open("big.bin", "rb") as f:
        while chunk := f.read(65536):
            yield chunk

async def external_iter_arg_not_consumed():
    async for chunk in missing_iterate_in_threadpool(sync_chunks()):
        pass

async def project_iter_arg_not_consumed():
    for chunk in plain_wrapper(sync_chunks()):
        pass

def plain_wrapper(it):
    return it

async def adapter_enumerate_consumes():
    for i, c in enumerate(sync_chunks()):
        pass

async def adapter_zip_consumes():
    for a, b in zip(sync_chunks(), range(3)):
        pass

async def adapter_islice_consumes():
    for c in itertools.islice(sync_chunks(), 2):
        pass

async def adapter_nested_consumes():
    for i, (a, b) in enumerate(zip(sync_chunks(), range(3))):
        pass

async def adapter_comprehension_map_consumes():
    return [len(c) for c in map(bytes, sync_chunks())]

def wrap_starred(*args):
    return list(args)

async def product_arg_consumes():
    for item in itertools.product(sync_chunks()):
        pass

async def starred_arg_consumes_in_for():
    for item in wrap_starred(*sync_chunks()):
        pass

async def starred_arg_consumes_bare():
    wrap_starred(*sync_chunks())

async def starred_tuple_literal_not_consumed():
    wrap_starred(*(sync_chunks(),))

async def starred_list_literal_not_consumed():
    wrap_starred(*[sync_chunks()])

async def starred_set_literal_not_consumed():
    wrap_starred(*{sync_chunks()})

async def starred_nested_starred_consumes():
    wrap_starred(*[*sync_chunks()])

def kw_wrap(**kwargs):
    return kwargs

async def doublestar_dict_literal_not_consumed():
    kw_wrap(**{"g": sync_chunks()})

async def doublestar_mapping_not_consumed():
    m = {"g": sync_chunks()}
    kw_wrap(**m)

async def product_repeat_zero_not_consumed():
    for item in itertools.product(sync_chunks(), repeat=0):
        pass

async def product_repeat_zero_bare():
    itertools.product(sync_chunks(), repeat=0)

async def product_repeat_two_consumes():
    for item in itertools.product(sync_chunks(), repeat=2):
        pass

async def sync_for_still_consumes():
    for chunk in sync_chunks():
        pass

async def list_still_consumes():
    return list(sync_chunks())
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let names: BTreeSet<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for clean in [
        "external_iter_arg_not_consumed",
        "project_iter_arg_not_consumed",
        "starred_tuple_literal_not_consumed",
        "starred_list_literal_not_consumed",
        "starred_set_literal_not_consumed",
        "doublestar_dict_literal_not_consumed",
        "doublestar_mapping_not_consumed",
        "product_repeat_zero_not_consumed",
        "product_repeat_zero_bare",
    ] {
        assert!(
            !names.contains(clean),
            "{clean} passes the generator to a callable; the pass itself must not consume it on the loop: {:?}",
            report.findings
        );
    }
    for blocked in [
        "product_arg_consumes",
        "product_repeat_two_consumes",
        "starred_nested_starred_consumes",
        "starred_arg_consumes_in_for",
        "starred_arg_consumes_bare",
        "adapter_enumerate_consumes",
        "adapter_zip_consumes",
        "adapter_islice_consumes",
        "adapter_nested_consumes",
        "adapter_comprehension_map_consumes",
        "sync_for_still_consumes",
        "list_still_consumes",
    ] {
        assert!(
            names.contains(blocked),
            "{blocked} consumes the generator on the loop and must report: {names:?}"
        );
    }
}

#[test]
fn body_only_proofs_do_not_escape_loops_try_or_aliases() {
    let dir = super::helpers::temp_project(&[(
        "leak.py",
        r#"
import os
import socket
import sqlite3

async def fd_nonblocking_only_in_loop_blocks(items: list):
    r, w = os.pipe()
    for _ in items:
        os.set_blocking(r, False)
    os.read(r, 1)

async def fd_nonblocking_only_in_try_blocks():
    r, w = os.pipe()
    try:
        os.set_blocking(r, False)
    except Exception:
        pass
    os.read(r, 1)

async def fd_nonblocking_only_in_else_blocks(items: list):
    r, w = os.pipe()
    for _ in items:
        pass
    else:
        os.set_blocking(r, False)
    os.read(r, 1)

async def fd_alias_drops_proof_blocks():
    r, w = os.pipe2(os.O_NONBLOCK)
    alias = r
    os.set_blocking(alias, True)
    os.read(r, 1)

async def sock_nonblocking_only_in_loop_blocks(items: list):
    sock = socket.socket()
    for _ in items:
        sock.setblocking(False)
    sock.recv(1)

async def sqlite_mem_only_in_loop_blocks(items: list):
    conn = sqlite3.connect("app.db")
    for _ in items:
        conn = sqlite3.connect(":memory:")
    conn.execute("SELECT 1")

async def fd_nonblocking_before_loop_stays_clean(items: list):
    r, w = os.pipe()
    os.set_blocking(r, False)
    for _ in items:
        os.read(r, 1024)

async def fd_reblocking_in_try_body_except_blocks():
    r, w = os.pipe2(os.O_NONBLOCK)
    try:
        os.set_blocking(r, True)
        x()
    except Exception:
        os.read(r, 1)

async def fd_reblocking_in_try_body_finally_blocks():
    r, w = os.pipe2(os.O_NONBLOCK)
    try:
        os.set_blocking(r, True)
        x()
    except Exception:
        pass
    finally:
        os.read(r, 1)

async def sock_reblocking_in_try_body_blocks():
    sock = socket.socket()
    sock.setblocking(False)
    try:
        sock.settimeout(1.0)
        x()
    except Exception:
        sock.recv(1)

async def fd_nonblocking_survives_clean_try_ok():
    r, w = os.pipe2(os.O_NONBLOCK)
    try:
        x()
    except Exception:
        os.read(r, 1)

async def fd_setblocking_read_in_loop_ok(items: list):
    r, w = os.pipe()
    for _ in items:
        os.set_blocking(r, False)
        os.read(r, 1)

async def fd_mode_call_in_nested_def_ok():
    r, w = os.pipe2(os.O_NONBLOCK)
    try:
        def helper():
            os.set_blocking(r, True)
        x()
    except Exception:
        os.read(r, 1)

async def fd_mode_call_in_class_body_blocks():
    r, w = os.pipe2(os.O_NONBLOCK)
    try:
        class C:
            os.set_blocking(r, True)
        x()
    except Exception:
        os.read(r, 1)

async def fd_other_obj_set_blocking_ok():
    r, w = os.pipe2(os.O_NONBLOCK)
    try:
        other.set_blocking(r, True)
        x()
    except Exception:
        os.read(r, 1)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let names: std::collections::BTreeSet<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for clean in [
        "fd_setblocking_read_in_loop_ok",
        "fd_mode_call_in_nested_def_ok",
        "fd_other_obj_set_blocking_ok",
    ] {
        assert!(
            !names.contains(clean),
            "{clean}: the proof must not be undone: {names:?}"
        );
    }
    assert!(
        !names.contains("fd_nonblocking_survives_clean_try_ok"),
        "a proof valid before the try must hold inside the handler: {:?}",
        report.findings
    );
    assert!(
        !names.contains("fd_nonblocking_before_loop_stays_clean"),
        "proof established before the loop must apply inside it: {:?}",
        report.findings
    );
    for blocked in [
        "fd_nonblocking_only_in_loop_blocks",
        "fd_nonblocking_only_in_try_blocks",
        "fd_nonblocking_only_in_else_blocks",
        "fd_alias_drops_proof_blocks",
        "fd_mode_call_in_class_body_blocks",
        "fd_reblocking_in_try_body_except_blocks",
        "fd_reblocking_in_try_body_finally_blocks",
        "sock_reblocking_in_try_body_blocks",
        "sock_nonblocking_only_in_loop_blocks",
        "sqlite_mem_only_in_loop_blocks",
    ] {
        assert!(
            names.contains(blocked),
            "{blocked}: a body-only or aliased-away proof must not survive: {names:?}"
        );
    }
}

#[test]
fn round3_eval_blind_spots_inline_offload_gen_udp_dns_lazy_metadata_db_close_and_unused_task() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import asyncio
import importlib.metadata
import socket
import sqlite3
import time

def blocking_gen(n: int):
    for i in range(n):
        time.sleep(0.01)
        yield i

async def inline_offload_gen_for():
    for x in await asyncio.to_thread(blocking_gen, 3):
        pass

async def inline_offload_gen_next():
    return next(await asyncio.to_thread(blocking_gen, 3))

async def proper_offloaded_gen_step():
    gen = await asyncio.to_thread(blocking_gen, 3)
    return await asyncio.to_thread(next, gen)

async def nonblocking_udp_hostname_blocks():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setblocking(False)
    sock.sendto(b"hi", ("localhost", 7000))

async def loop_sock_sendto_hostname_blocks():
    loop = asyncio.get_running_loop()
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setblocking(False)
    await loop.sock_sendto(sock, b"hi", ("localhost", 7000))

async def nonblocking_udp_numeric_ip_clean():
    loop = asyncio.get_running_loop()
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setblocking(False)
    sock.sendto(b"hi", ("127.0.0.1", 7000))
    await loop.sock_sendto(sock, b"hi", ("127.0.0.1", 7000))

async def lazy_dist_metadata(dist: importlib.metadata.Distribution):
    return dist.metadata["Name"]

async def disk_sqlite_close_and_try_finally(db: str):
    conn = sqlite3.connect(db)
    try:
        return conn.execute("SELECT 1").fetchall()
    finally:
        conn.close()

async def mem_sqlite_close_clean():
    conn = sqlite3.connect(":memory:")
    conn.close()

async def bg():
    await asyncio.sleep(0)

async def unused_local_task():
    task = asyncio.create_task(bg())

async def retained_local_task(tasks: set):
    task = asyncio.create_task(bg())
    tasks.add(task)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let by_entry_rule: std::collections::BTreeSet<(&str, &str)> = report
        .findings
        .iter()
        .map(|f| (f.entry.name.as_str(), f.rule.as_str()))
        .collect();

    assert!(by_entry_rule.contains(&("inline_offload_gen_for", "blocking-sleep")));
    assert!(by_entry_rule.contains(&("inline_offload_gen_next", "blocking-sleep")));
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.entry.name == "proper_offloaded_gen_step"),
        "offloaded next() must stay clean: {:?}",
        report.findings
    );

    assert!(by_entry_rule.contains(&("nonblocking_udp_hostname_blocks", "blocking-socket")));
    assert!(by_entry_rule.contains(&("loop_sock_sendto_hostname_blocks", "blocking-socket")));
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.entry.name == "nonblocking_udp_numeric_ip_clean"),
        "numeric IP non-blocking UDP must stay clean: {:?}",
        report.findings
    );

    assert!(by_entry_rule.contains(&("lazy_dist_metadata", "blocking-file")));
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.entry.name == "mem_sqlite_close_clean"),
        "in-memory sqlite close must stay clean: {:?}",
        report.findings
    );

    // Pure `try: ... finally: ...` runs unconditionally (not `async-branch`) and flags `conn.close()`.
    let sqlite_findings: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.entry.name == "disk_sqlite_close_and_try_finally")
        .collect();
    assert!(
        sqlite_findings
            .iter()
            .any(|f| f.chain.iter().any(|s| s.text.contains("conn.close()"))),
        "sqlite3.Connection.close must be flagged: {sqlite_findings:?}"
    );
    assert!(
        sqlite_findings
            .iter()
            .all(|f| !f.conditions.iter().any(|c| c == "async-branch")),
        "try/finally body without except handlers must stay unconditional: {sqlite_findings:?}"
    );

    // Unused local `task = asyncio.create_task(bg())` triggers `dangling-task`; retained stays clean.
    let dangling: Vec<&str> = report
        .advice
        .iter()
        .filter(|a| a.rule == "dangling-task")
        .map(|a| a.entry.name.as_str())
        .collect();
    assert!(dangling.contains(&"unused_local_task"), "got: {dangling:?}");
    assert!(
        !dangling.contains(&"retained_local_task"),
        "got: {dangling:?}"
    );
}

#[test]
fn round4_eval_sinks_configparser_hashlib_logging_which_flush_and_tar_getmembers() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import configparser
import functools
import hashlib
import io
import logging
import logging.handlers
import shutil
import tarfile
import tempfile

class Store:
    def __init__(self, cfg: str):
        self.cfg = cfg

    @functools.cached_property
    def settings(self) -> dict:
        p = configparser.ConfigParser()
        p.read(self.cfg)
        return dict(p["main"])

async def read_ini_via_cached_property(store: Store):
    return store.settings

async def read_ini_from_string_clean(raw: str):
    p = configparser.ConfigParser()
    p.read_string(raw)
    return dict(p["main"])

async def digest_disk_file(fh: io.BufferedReader):
    return hashlib.file_digest(fh, "sha256").hexdigest()

async def digest_bytesio_clean(data: bytes):
    return hashlib.file_digest(io.BytesIO(data), "sha256").hexdigest()

async def open_file_loggers(p: str):
    h1 = logging.FileHandler(p)
    h2 = logging.handlers.RotatingFileHandler(p)
    return h1, h2

async def delayed_file_logger_clean(p: str):
    return logging.FileHandler(p, delay=True)

async def lookup_binary_in_path(name: str):
    return shutil.which(name)

async def flush_disk_handles(fh: io.BufferedWriter):
    fh.flush()
    with tempfile.NamedTemporaryFile() as tmp:
        tmp.flush()

async def flush_bytesio_clean():
    buf = io.BytesIO(b"abc")
    buf.flush()

async def tar_getmembers_disk(p: str):
    with tarfile.open(p, "r") as tf:
        return tf.getmembers()

async def tar_getmembers_bytesio_clean(raw: bytes):
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r") as tf:
        return tf.getmembers()
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let finding_entries: BTreeSet<&str> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    let candidate_pairs: BTreeSet<(&str, &str)> = report
        .candidates
        .iter()
        .map(|c| (c.entry.name.as_str(), c.reason.as_str()))
        .collect();

    for expected in [
        "read_ini_via_cached_property",
        "digest_disk_file",
        "open_file_loggers",
        "flush_disk_handles",
        "tar_getmembers_disk",
    ] {
        assert!(
            finding_entries.contains(expected),
            "expected finding on {expected}; got findings={finding_entries:?}"
        );
    }
    assert!(
        candidate_pairs.contains(&("lookup_binary_in_path", "metadata")),
        "shutil.which must emit metadata candidate: {candidate_pairs:?}"
    );
    for clean in [
        "read_ini_from_string_clean",
        "digest_bytesio_clean",
        "delayed_file_logger_clean",
        "flush_bytesio_clean",
        "tar_getmembers_bytesio_clean",
    ] {
        assert!(
            !finding_entries.contains(clean),
            "clean control {clean} must not emit findings: {:?}",
            report.findings
        );
    }
}
