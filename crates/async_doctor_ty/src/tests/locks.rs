//! Sync context manager candidates and blocking versus polling method calls.

use std::fs;

use super::helpers::temp_project;
use crate::scan_path;

#[test]
fn shared_thread_primitives_are_only_short_lock_candidates() {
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
                r#"import asyncio, threading
from threading import Lock as NewLock

lock = threading.Lock()
rlock = threading.RLock()
sem = threading.Semaphore(1)
bounded = threading.BoundedSemaphore(1)
condition = threading.Condition(lock)

def shared() -> threading.Lock:
    return lock

def fresh() -> threading.Lock:
    return NewLock()

async def via_call():
    with shared(): await asyncio.sleep(0)
async def via_local():
    temp = shared()
    with temp: pass
async def reentrant():
    with rlock: pass
async def semaphore():
    with sem: pass
async def bounded_semaphore():
    with bounded: pass
async def cond():
    with condition: pass

async def unshared():
    with threading.Lock(): pass
    with NewLock(): pass
    with threading.RLock(): pass
    with threading.Semaphore(1): pass
    with threading.BoundedSemaphore(1): pass
    with threading.Condition(): pass
    with fresh(): pass
async def safe(a: asyncio.Lock, b: asyncio.Semaphore, c: asyncio.Condition):
    async with a, b, c: pass
"#,
            ),
        ]);
        let report = scan_path(&dir).unwrap();
        let _ = fs::remove_dir_all(dir);
        assert!(report.complete);
        assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
        let mut sites = Vec::new();
        for candidate in &report.candidates {
            assert_eq!(candidate.rule, "blocking-lock");
            assert_eq!(candidate.reason, "short-lock");
            assert!(candidate.fix.hint.is_empty());
            sites.push((
                candidate.entry.name.as_str(),
                candidate.chain[0].text.as_str(),
            ));
        }
        sites.sort_unstable();
        assert_eq!(
            sites,
            [
                ("bounded_semaphore", "bounded"),
                ("cond", "condition"),
                ("reentrant", "rlock"),
                ("semaphore", "sem"),
                ("via_call", "shared()"),
                ("via_local", "temp"),
            ],
            "Python {version}"
        );
    }
}

#[test]
fn lock_and_queue_polls_respect_argument_positions() {
    let dir = temp_project(&[(
        "polls.py",
        r#"import asyncio, queue, threading, time

async def lock_polls(lock: threading.Lock, sem: threading.Semaphore):
    lock.acquire(True, 0)
    lock.acquire(timeout=0)
    lock.acquire(blocking=True, timeout=0.0)
    lock.acquire(False)
    sem.acquire(True, 0.0)
    sem.acquire(blocking=False)

async def event_polls(event: threading.Event):
    event.wait(0)
    event.wait(timeout=0)
    threading.Event.wait(event, 0.0)

async def queue_polls(q: queue.Queue, s: queue.SimpleQueue):
    q.get(True, 0)
    q.get(block=True, timeout=0.0)
    q.put(1, True, 0)
    q.put(item=1, block=True, timeout=0)
    queue.Queue.get(q, True, 0)
    s.get(True, 0)
    s.get(timeout=0.0)
    s.get(block=False)
    s.get_nowait()
    s.put(1)

async def async_controls(q: asyncio.Queue, lock: asyncio.Lock, s: queue.SimpleQueue):
    await lock.acquire()
    await q.get()
    await asyncio.to_thread(s.get)
    await asyncio.Event().wait()

async def event_timed(event: threading.Event): event.wait(0.02)
async def event_timed_kw(event: threading.Event): event.wait(timeout=0.02)
async def event_default(event: threading.Event): event.wait()
async def lock_timed(lock: threading.Lock): lock.acquire(True, 0.02)
async def lock_indefinite(lock: threading.Lock): lock.acquire(True, -1)
async def queue_timed(q: queue.Queue): q.get(True, 0.02)
async def queue_dynamic(q: queue.Queue, timeout: float): q.get(True, timeout)
async def bounded_put(q: queue.Queue): q.put(0, True, 0.02)
async def unbound_put(q: queue.Queue): queue.Queue.put(q, 0, True, 0.02)
async def simple_get(s: queue.SimpleQueue): s.get()
async def simple_timed(s: queue.SimpleQueue): s.get(True, 0.02)
async def simple_new(): queue.SimpleQueue().get(timeout=0.02)
async def argument(q: queue.Queue): q.put(time.sleep(1), True, 0)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);
    assert!(report.complete);
    assert!(report.candidates.is_empty(), "{:?}", report.candidates);
    let mut findings = Vec::new();
    for finding in &report.findings {
        assert!(finding.fix.hint.is_empty());
        if finding.entry.name.starts_with("simple_") {
            assert!(
                finding.chain[0]
                    .resolution
                    .contains("queue.SimpleQueue.get")
            );
        }
        findings.push((finding.entry.name.as_str(), finding.rule.as_str()));
    }
    findings.sort_unstable();
    assert_eq!(
        findings,
        [
            ("argument", "blocking-sleep"),
            ("bounded_put", "blocking-lock"),
            ("event_default", "blocking-lock"),
            ("event_timed", "blocking-lock"),
            ("event_timed_kw", "blocking-lock"),
            ("lock_indefinite", "blocking-lock"),
            ("lock_timed", "blocking-lock"),
            ("queue_dynamic", "blocking-lock"),
            ("queue_timed", "blocking-lock"),
            ("simple_get", "blocking-lock"),
            ("simple_new", "blocking-lock"),
            ("simple_timed", "blocking-lock"),
            ("unbound_put", "blocking-lock"),
        ]
    );
}
