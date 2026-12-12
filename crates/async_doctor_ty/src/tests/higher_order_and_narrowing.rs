//! Higher-order kwargs, type narrowing, and in-memory IO tests.

use std::fs;

use super::helpers::{clone_fixture, fixtures_dir, fresh_cache_dir, temp_project};
use crate::scan_path;
use crate::scan_path_with_cache;

#[test]
fn asyncio_callbacks_follow_saved_schedulers_and_partial_arguments() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import asyncio, concurrent.futures, functools, time
from functools import partial as bind

def pause():
    time.sleep(0.01)

def guarded(enabled, unused=None):
    if enabled:
        pause()

async def saved_method():
    enqueue = asyncio.get_running_loop().call_soon
    enqueue(pause)

async def saved_partial():
    cb = functools.partial(pause)
    asyncio.get_running_loop().call_soon(cb)

async def saved_both():
    loop = asyncio.get_running_loop()
    enqueue = loop.call_later
    submit = enqueue
    enqueue = None
    cb = bind(guarded, True)
    alias = cb
    cb = bind(guarded, False)
    submit(0, alias, False, context=None)

async def saved_keywords():
    enqueue = asyncio.get_running_loop().call_at
    cb = bind(guarded, enabled=False)
    cb = bind(cb, enabled=True)
    enqueue(when=0, callback=cb)

async def saved_done(future: asyncio.Future):
    register = future.add_done_callback
    cb = bind(guarded, True)
    register(cb)

async def saved_external():
    enqueue = asyncio.get_running_loop().call_soon_threadsafe
    cb = bind(time.sleep, 0.01)
    enqueue(callback=cb)

def forward(enabled):
    cb = bind(guarded, enabled)
    enabled = False
    asyncio.get_running_loop().call_soon(cb)

async def forwarded(): forward(True)
async def forwarded_false(): forward(False)

async def saved_lambda():
    fn = lambda: pause()
    cb = bind(fn)
    fn = lambda: None
    asyncio.get_running_loop().call_soon(cb)

def invoke(fn): fn()

async def saved_callable():
    fn = lambda: pause()
    cb = bind(invoke, fn=fn)
    fn = lambda: None
    asyncio.get_running_loop().call_soon(cb)

async def later_rebind():
    fn = lambda: None
    cb = bind(invoke, fn)
    fn = lambda: pause()
    asyncio.get_running_loop().call_soon(cb)

async def changed_keywords():
    cb = bind(guarded, enabled=True)
    alias = cb
    alias.keywords["enabled"] = False
    asyncio.get_running_loop().call_soon(cb)

async def changed_before_execution():
    cb = bind(guarded, enabled=True)
    asyncio.get_running_loop().call_soon(cb)
    cb.keywords.update(enabled=False)

async def disabled():
    enqueue = asyncio.get_running_loop().call_soon
    enqueue(guarded, False)
    cb = bind(guarded, enabled=True)
    enqueue(bind(cb, enabled=False))
    cb = bind(guarded, False)
    enqueue(cb)

async def rebound():
    enqueue = asyncio.get_running_loop().call_soon
    enqueue = lambda fn: None
    enqueue(pause)
    cb = bind(pause)
    cb = lambda: None
    asyncio.get_running_loop().call_soon(cb)

async def ambiguous(flag):
    enqueue = lambda fn: None
    cb = lambda: None
    if flag:
        enqueue = asyncio.get_running_loop().call_soon
        cb = bind(pause)
    enqueue(pause)
    asyncio.get_running_loop().call_soon(cb)

async def shadowed(callbacks, schedulers):
    enqueue = asyncio.get_running_loop().call_soon
    cb = bind(pause)
    for enqueue in schedulers:
        enqueue(pause)
    for cb in callbacks:
        asyncio.get_running_loop().call_soon(cb)

class Other:
    def call_soon(self, cb): pass

async def unrelated(other: Other, future: concurrent.futures.Future, factory):
    enqueue = other.call_soon
    enqueue(pause)
    register = future.add_done_callback
    register(bind(guarded, True))
    cb = factory.partial(pause)
    asyncio.get_running_loop().call_soon(cb)

async def unknown_shape(args, kwargs):
    enqueue = asyncio.get_running_loop().call_soon
    cb = bind(guarded, *args)
    enqueue(cb)
    enqueue(pause, **kwargs)
    enqueue(pause, unsupported=True)

async def coro(): pause()
def gen(): yield pause()

async def deferred():
    enqueue = asyncio.get_running_loop().call_soon
    cb = bind(coro)
    enqueue(cb)
    cb = bind(gen)
    enqueue(cb)
    cb = bind(pause)
    await asyncio.to_thread(cb)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);
    let mut names: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep")
        .map(|f| f.entry.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "coro",
            "forwarded",
            "saved_both",
            "saved_callable",
            "saved_done",
            "saved_external",
            "saved_keywords",
            "saved_lambda",
            "saved_method",
            "saved_partial",
        ]
    );
}

#[test]
fn m3a_higher_order_kwargs_partial_bound() {
    let src = fs::read_to_string(fixtures_dir().join("m3a_higher_order_kwargs.py")).unwrap();
    let dir = temp_project(&[("app.py", &src)]);
    let report = scan_path(&dir).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in [
        "positional_ok",
        "keyword_fn",
        "keyword_partial",
        "bound_method_positional",
        "bound_method_keyword",
    ] {
        assert!(
            names.contains(&expected),
            "missing {expected}: findings={names:?}"
        );
    }
    assert!(
        !names.contains(&"safe_no_call"),
        "non-blocking lambda must stay clean: {names:?}"
    );
    // Async receiver of a kwargs callback: finding attaches to `async_apply`,
    // and the chain must still show the binding call site.
    let async_recv = report
        .findings
        .iter()
        .find(|f| f.entry.name == "async_apply")
        .expect("async_apply receiver must be a finding");
    let texts: Vec<_> = async_recv.chain.iter().map(|s| s.text.as_str()).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("async_apply") && t.contains("fn=")),
        "async receiver finding must include binding hop: {texts:?}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn m3a_type_narrowing_isinstance_and_not_none() {
    let src = fs::read_to_string(fixtures_dir().join("m3a_type_narrowing.py")).unwrap();
    let dir = temp_project(&[("app.py", &src)]);
    let report = scan_path(&dir).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in ["narrowed_not_none", "narrowed_isinstance"] {
        assert!(
            names.contains(&expected),
            "missing {expected}: findings={names:?}"
        );
    }
    for banned in ["not_narrowed_ok", "none_branch_ok"] {
        assert!(
            !names.contains(&banned),
            "{banned} must stay clean: {names:?}"
        );
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn m3a_inmemory_buffer_not_file_io() {
    let dir = clone_fixture("m3a_inmemory_io");
    let cache = fresh_cache_dir("m3a-inmem");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let finding_names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for banned in ["image_open_bytesio_ok", "image_save_bytesio_ok"] {
        assert!(
            !finding_names.contains(&banned),
            "{banned} must not be a finding: {finding_names:?}"
        );
    }
    // No blocking-file candidates either for proven in-memory buffers.
    for c in &report.candidates {
        if matches!(
            c.entry.name.as_str(),
            "image_open_bytesio_ok" | "image_save_bytesio_ok"
        ) {
            assert_ne!(
                c.rule, "blocking-file",
                "in-memory must not be blocking-file candidate: {c:?}"
            );
        }
    }
    for expected in ["open_path_blocks", "path_read_blocks"] {
        assert!(
            finding_names.contains(&expected),
            "path IO must still fire ({expected}): {finding_names:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn round5_eval_futures_imap_mp_partial_self_gen_and_disk_readers() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import asyncio
import concurrent.futures
import csv
import ftplib
import functools
import http.client
import imaplib
import io
import json
import multiprocessing as mp
import queue
import smtplib
import time
import tomllib


def _work(x: int) -> int:
    time.sleep(0.01)
    return x


def _sync_gen():
    time.sleep(0.01)
    yield 1


async def futures_lifecycle_and_done_proofs() -> list[int]:
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as ex:
        f1 = ex.submit(_work, 1)
        f2 = ex.submit(_work, 2)
        futs = [f1, f2] if f2 is not None else [f1]
        concurrent.futures.wait(futs)
        a = f1.result()
        b = f2.result()
    out = [a, b]
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as ex2:
        fs = [ex2.submit(_work, i) for i in (3, 4)]
        for fut in concurrent.futures.as_completed(fs):
            out.append(fut.result())
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=1)
    pool.shutdown(wait=True)
    return out


async def futures_nonblocking_shutdown_clean() -> None:
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=1)
    pool.shutdown(wait=False)


async def rebound(f: concurrent.futures.Future, other: concurrent.futures.Future):
    fs = [f]
    f = other
    concurrent.futures.wait(fs)
    return f.result()


async def removed(f: concurrent.futures.Future, other: concurrent.futures.Future):
    fs = [f, other]
    fs.remove(f)
    concurrent.futures.wait(fs)
    return f.result()


async def skipped_wait(f: concurrent.futures.Future, flag: bool):
    flag and concurrent.futures.wait([f])
    return f.result()


async def imap_smtp_and_short_circuit_branch(flag: bool) -> bool:
    def _imap() -> bool:
        with imaplib.IMAP4("127.0.0.1", 143) as c:
            c.noop()
            return True

    def _smtp() -> bool:
        with smtplib.SMTP("127.0.0.1", 25) as c:
            c.noop()
            return True

    return (not _imap()) or (not _smtp())


async def ftp_zero_arg_clean() -> ftplib.FTP:
    return ftplib.FTP()


async def ftp_deferred(ftp: ftplib.FTP):
    return await asyncio.to_thread(list, ftp.mlsd())


async def ftp_consumed(ftp: ftplib.FTP):
    return list(ftp.mlsd())


async def http_response_read_blocks(resp: http.client.HTTPResponse) -> bytes:
    return resp.read()


async def mp_and_iter_sentinel_block(q: queue.Queue[int | None]) -> list[int]:
    p1, p2 = mp.Pipe()
    mq: mp.Queue[int] = mp.Queue()
    proc = mp.Process(target=_work, args=(1,))
    p1.send(1)
    _ = p1.poll(0.05)
    _ = mq.get(timeout=1.0)
    proc.join(timeout=1.0)
    p1.close()
    p2.close()
    return [x for x in iter(q.get, None)]


async def mp_nonblocking_controls_clean(q: queue.Queue[int]) -> None:
    p1, p2 = mp.Pipe()
    proc = mp.Process(target=_work, args=(1,))
    _ = p1.poll()
    _ = p1.poll(0)
    proc.join(0)
    try:
        q.get_nowait()
    except queue.Empty:
        pass
    p1.close()
    p2.close()


async def partial_direct_call_blocks() -> int:
    fn = functools.partial(_work, 1)
    return fn()


async def partial_to_thread_clean() -> int:
    fn = functools.partial(_work, 1)
    return await asyncio.to_thread(fn)


class StreamBridge:
    def __init__(self) -> None:
        self._gen = _sync_gen()

    async def __anext__(self) -> int:
        return next(self._gen)


async def disk_stream_readers_block(
    tf: io.TextIOWrapper, bf: io.BufferedReader
) -> tuple[object, object, list[list[str]], list[str]]:
    a = json.load(tf)
    b = tomllib.load(bf)
    c = list(csv.reader(tf))
    d = [line.strip() for line in tf]
    return a, b, c, d


async def in_memory_readers_clean() -> tuple[object, object, list[list[str]], list[list[str]]]:
    a = json.load(io.StringIO("{}"))
    b = tomllib.load(io.BytesIO(b"x = 1\n"))
    c = list(csv.reader(io.StringIO("a,b\n1,2\n")))
    d = list(csv.reader(["a,b", "1,2"]))
    return a, b, c, d
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(&dir);

    let sinks_for = |entry: &str| -> Vec<&str> {
        report
            .findings
            .iter()
            .filter(|f| f.entry.name == entry)
            .filter_map(|f| f.chain.last().map(|s| s.resolution.as_str()))
            .collect()
    };

    // 1. concurrent.futures: __exit__, as_completed, wait, shutdown(wait=True) fire;
    // post-wait / post-as_completed .result() and shutdown(wait=False) stay clean.
    let fut_sinks = sinks_for("futures_lifecycle_and_done_proofs");
    for expected in [
        "concurrent.futures.ThreadPoolExecutor.__exit__",
        "concurrent.futures.as_completed",
        "concurrent.futures.wait",
        "concurrent.futures.ThreadPoolExecutor.shutdown",
    ] {
        assert!(
            fut_sinks.iter().any(|s| s.contains(expected)),
            "expected {expected} in {fut_sinks:?}"
        );
    }
    assert!(
        !fut_sinks
            .iter()
            .any(|s| s.contains("concurrent.futures.Future.result")),
        "post-wait / post-as_completed Future.result must not fire: {fut_sinks:?}"
    );
    for entry in ["rebound", "removed", "skipped_wait"] {
        assert!(
            sinks_for(entry).iter().any(|s| s.contains("Future.result")),
            "{entry}: {:?}",
            sinks_for(entry)
        );
    }
    assert!(
        sinks_for("futures_nonblocking_shutdown_clean").is_empty(),
        "shutdown(wait=False) must stay clean: {:?}",
        sinks_for("futures_nonblocking_shutdown_clean")
    );

    // 2. imaplib + smtplib + short-circuit RHS conditional + 0-arg ftplib.FTP() clean + HTTPResponse.read.
    let mail_findings: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.entry.name == "imap_smtp_and_short_circuit_branch")
        .collect();
    assert!(
        mail_findings.iter().any(|f| {
            f.chain
                .last()
                .is_some_and(|s| s.resolution.contains("imaplib.IMAP4`"))
        }),
        "expected imaplib.IMAP4: {mail_findings:?}"
    );
    assert!(
        mail_findings.iter().any(|f| {
            f.chain
                .last()
                .is_some_and(|s| s.resolution.contains("imaplib.IMAP4.noop"))
        }),
        "expected imaplib.IMAP4.noop: {mail_findings:?}"
    );
    let smtp_finding = mail_findings
        .iter()
        .find(|f| {
            f.chain
                .last()
                .is_some_and(|s| s.resolution.contains("smtplib.SMTP`"))
        })
        .expect("smtplib.SMTP finding");
    assert!(
        smtp_finding.conditions.iter().any(|c| c == "async-branch")
            && !smtp_finding.conditions.iter().any(|c| c == "all-paths"),
        "short-circuit RHS must be async-branch, not all-paths: {:?}",
        smtp_finding.conditions
    );
    assert!(
        sinks_for("ftp_zero_arg_clean").is_empty(),
        "0-arg ftplib.FTP() must stay clean: {:?}",
        sinks_for("ftp_zero_arg_clean")
    );
    assert!(sinks_for("ftp_deferred").is_empty());
    assert!(
        sinks_for("ftp_consumed")
            .iter()
            .any(|s| s.contains("ftplib.FTP.mlsd"))
    );
    assert!(
        sinks_for("http_response_read_blocks")
            .iter()
            .any(|s| s.contains("http.client.HTTPResponse.read")),
        "HTTPResponse.read must fire: {:?}",
        sinks_for("http_response_read_blocks")
    );

    // 3. multiprocessing + 2-arg iter(q.get, None), with non-blocking controls clean.
    let mp_sinks = sinks_for("mp_and_iter_sentinel_block");
    for expected in [
        "multiprocessing.process.BaseProcess.join",
        "multiprocessing.connection.Connection.send",
        "multiprocessing.connection.Connection.poll",
        "multiprocessing.queues.Queue.get",
        "queue.Queue.get",
    ] {
        assert!(
            mp_sinks.iter().any(|s| s.contains(expected)),
            "expected {expected} in {mp_sinks:?}"
        );
    }
    assert!(
        sinks_for("mp_nonblocking_controls_clean").is_empty(),
        "nonblocking mp/queue controls must stay clean: {:?}",
        sinks_for("mp_nonblocking_controls_clean")
    );

    // 4. functools.partial direct call fires while to_thread(partial) stays clean.
    assert!(
        sinks_for("partial_direct_call_blocks")
            .iter()
            .any(|s| s.contains("time.sleep")),
        "direct partial call must trace to time.sleep: {:?}",
        sinks_for("partial_direct_call_blocks")
    );
    assert!(
        sinks_for("partial_to_thread_clean").is_empty(),
        "to_thread(partial) must stay clean: {:?}",
        sinks_for("partial_to_thread_clean")
    );

    // 5. self._gen sync generator consumed in async __anext__.
    assert!(
        sinks_for("StreamBridge.__anext__")
            .iter()
            .any(|s| s.contains("time.sleep")),
        "next(self._gen) must trace into _sync_gen: {:?}",
        sinks_for("StreamBridge.__anext__")
    );

    // 6. Disk stream readers fire while in-memory readers stay clean.
    let reader_sinks = sinks_for("disk_stream_readers_block");
    for expected in [
        "json.load",
        "tomllib.load",
        "csv.reader",
        "io.TextIOWrapper.__iter__",
    ] {
        assert!(
            reader_sinks.iter().any(|s| s.contains(expected)),
            "expected {expected} in {reader_sinks:?}"
        );
    }
    assert!(
        sinks_for("in_memory_readers_clean").is_empty(),
        "in-memory StringIO/BytesIO/list readers must stay clean: {:?}",
        sinks_for("in_memory_readers_clean")
    );
}

#[test]
fn unawaited_coroutine_on_annotated_self_attr_with_unknown_base_respects_prove_only() {
    let dir = temp_project(&[
        (
            "eco.py",
            r#"class Ecosystem:
    async def turn_actuator(self) -> None:
        pass


class SyncEcosystem:
    def turn_actuator(self) -> None:
        pass
"#,
        ),
        (
            "app.py",
            r#"from typing import Any
from missing_framework import AsyncEventHandler
from eco import Ecosystem, SyncEcosystem


class Events(AsyncEventHandler):
    def __init__(
        self,
        ecosystems: dict[str, Ecosystem],
        maybe_ecos: dict[str, Ecosystem | None],
        mixed_ecos: dict[str, Ecosystem | SyncEcosystem],
        any_ecos: dict[str, Any],
        unannotated_ecos,
    ) -> None:
        self.ecosystems: dict[str, Ecosystem] = ecosystems
        self.maybe_ecos: dict[str, Ecosystem | None] = maybe_ecos
        self.mixed_ecos: dict[str, Ecosystem | SyncEcosystem] = mixed_ecos
        self.any_ecos: dict[str, Any] = any_ecos
        self.unannotated_ecos = unannotated_ecos

    async def bad_annotated_self_subscript(self, uid: str) -> None:
        self.ecosystems[uid].turn_actuator()

    async def clean_awaited_self_subscript(self, uid: str) -> None:
        await self.ecosystems[uid].turn_actuator()

    async def clean_optional_element(self, uid: str) -> None:
        self.maybe_ecos[uid].turn_actuator()

    async def clean_mixed_sync_async_element(self, uid: str) -> None:
        self.mixed_ecos[uid].turn_actuator()

    async def clean_explicit_any_element(self, uid: str) -> None:
        self.any_ecos[uid].turn_actuator()

    async def clean_unannotated_self_attr(self, uid: str) -> None:
        self.unannotated_ecos[uid].turn_actuator()
"#,
        ),
    ]);

    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(&dir);

    let entries: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.rule == "unawaited-coroutine")
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(
        entries,
        vec!["Events.bad_annotated_self_subscript"],
        "only annotated non-optional Ecosystem attr with unknown base should fire: {:?}",
        report.findings
    );
}

#[test]
fn unawaited_coroutine_in_bool_tests_and_membership_respects_guards() {
    let dir = temp_project(&[(
        "app.py",
        r#"from typing import Any


async def is_ready() -> bool:
    return True


async def get_tags() -> list[str]:
    return ["a"]


def sync_check() -> bool:
    return True


async def bad_if() -> None:
    if is_ready():
        pass


async def bad_if_not() -> None:
    if not is_ready():
        pass


async def bad_and_rhs(flag: bool) -> None:
    if flag and is_ready():
        pass


async def bad_and_not_rhs(flag: bool) -> None:
    if flag and not is_ready():
        pass


async def evaluated_prefix() -> None:
    if is_ready() and False:
        pass
    elif is_ready() and False:
        pass


async def bad_while() -> None:
    while is_ready():
        break


async def bad_assert() -> None:
    assert is_ready()


async def bad_bool_call() -> bool:
    return bool(is_ready())


async def bad_if_bool_call() -> None:
    if bool(is_ready()):
        pass


async def bad_ternary() -> int:
    return 1 if is_ready() else 0


async def bad_comp_filter(xs: list[int]) -> list[int]:
    return [x for x in xs if is_ready()]


async def bad_membership() -> bool:
    return "ALL" not in get_tags()


async def clean_controls(flag: bool, fallback: Any) -> Any:
    if True or is_ready():
        pass
    if False and not is_ready():
        pass
    if await is_ready():
        pass
    if "ALL" not in await get_tags():
        pass
    if sync_check():
        pass
    if is_ready() is not None:
        pass
    if (c := is_ready()):
        await c
    pending = is_ready()
    if pending:
        await pending
    chosen = fallback or is_ready()
    await chosen
    if False:
        if is_ready():
            pass
    return True
"#,
    )]);

    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(&dir);

    let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for f in &report.findings {
        if f.rule == "unawaited-coroutine" {
            *counts.entry(f.entry.name.as_str()).or_insert(0) += 1;
        }
    }
    let expected: std::collections::BTreeMap<&str, usize> = [
        ("bad_and_not_rhs", 1),
        ("bad_and_rhs", 1),
        ("bad_assert", 1),
        ("bad_bool_call", 1),
        ("bad_comp_filter", 1),
        ("bad_if", 1),
        ("bad_if_bool_call", 1),
        ("bad_if_not", 1),
        ("bad_membership", 1),
        ("bad_ternary", 1),
        ("bad_while", 1),
        ("evaluated_prefix", 2),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        counts, expected,
        "each boolean/membership coroutine test must emit exactly 1 finding and controls must stay clean: {:?}",
        report.findings
    );
    // Verify `if flag and is_ready():` marks RHS as async-branch.
    let and_rhs = report
        .findings
        .iter()
        .find(|f| f.entry.name == "bad_and_rhs")
        .unwrap();
    assert!(
        and_rhs.conditions.iter().any(|c| c == "async-branch"),
        "short-circuit RHS coroutine test should be async-branch: {:?}",
        and_rhs.conditions
    );
}
