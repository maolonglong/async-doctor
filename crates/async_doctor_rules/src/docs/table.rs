//! The built-in [`RuleDoc`] table.

use super::{Actionability, RuleDoc, RuleKind};

/// Built-in rules that agents and `explain` can look up.
pub static RULE_DOCS: &[RuleDoc] = &[
    RuleDoc {
        id: "blocking-sleep",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking sleep on the event loop",
        summary: "`time.sleep` (and similar) freezes every task sharing the loop.",
        body: "\
While `time.sleep` runs, the asyncio event loop cannot schedule other coroutines,\n\
so other tasks sharing that thread are delayed for the duration of the sleep.\n\
This can increase latency and cause timeouts in otherwise unrelated work.",
        fix: "",
        check: "\
- Why the sleep exists: backoff, rate limit, polling interval, or a deliberate stall.\n\
- Which sync and async callers share the containing function (`sampleSyncCaller`, plus external and dynamic callers).",
        do_not: "\
- Do not convert a helper with synchronous callers to `async def` without migrating every sync caller.\n\
- Do not delete an intentional backoff or rate-limit delay without checking caller retry semantics.",
    },
    RuleDoc {
        id: "blocking-socket",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking socket / DNS / SSL",
        summary: "Sync socket, DNS, `SSLContext.wrap_socket` / `SSLSocket`, or `smtplib` / `ftplib` stalls the loop.",
        body: "\
BSD sockets, blocking DNS, TLS handshakes/reads/writes, and sync `smtplib` /\n\
`ftplib` clients perform their waits on the calling thread. When reached on the\n\
event-loop thread, those waits prevent it from scheduling other tasks until\n\
the synchronous call returns.",
        fix: "",
        check: "\
- Who creates and owns the socket / SSL object, and its timeout settings.\n\
- Whether sync code or other threads share that object.",
        do_not: "\
- Do not pass a stateful socket or TLS connection across threads when another task or thread can read/write it concurrently.\n\
- Do not convert a helper with synchronous callers to `async def` without updating its sync callers.",
    },
    RuleDoc {
        id: "blocking-http",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking HTTP / RPC / cloud client",
        summary: "Sync HTTP, RPC, messaging, and cloud/AI/vector SDKs (`urllib`, `http.client`, `requests`, sync `httpx` / `httpx2`, `boto3`, `openai`, `anthropic`, `groq`, `ollama`, `qdrant_client`, `elasticsearch`, `kafka`, `confluent_kafka`, sync `grpc`) block the loop.",
        body: "\
Network and service round-trips are often tens to hundreds of milliseconds. Sync\n\
HTTP clients, RPC stubs, and cloud/AI/search/vector/messaging SDKs hold the event\n\
loop for the duration of a blocking wait when called on its thread. Other tasks\n\
cannot make progress on that loop during the wait.",
        fix: "",
        check: "\
- The client object's lifetime (per call, module global, injected) and its timeout and retry settings.\n\
- Which sync callers share the client or the containing function.\n\
- In FastAPI/Starlette, whether a pure-sync `async def` route should simply be a plain `def` route (run in AnyIO's threadpool).\n\
- What the installed SDK version documents about its async client, if it has one.",
        do_not: "\
- Do not convert a shared sync helper to `async def` and break synchronous callers.\n\
- Do not swap a sync SDK client for an async twin without verifying event hooks, auth, retries, timeouts, and shutdown lifecycle.",
    },
    RuleDoc {
        id: "blocking-subprocess",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking subprocess",
        summary: "`subprocess.run` / `Popen.wait` / `os.system` / `os.waitpid` block until exit.",
        body: "\
Waiting on a child process from the event-loop thread prevents other tasks from\n\
running for the duration of that blocking wait. The delay depends on the child's\n\
state and the operation being performed.",
        fix: "",
        check: "\
- Expected child duration and output volume.\n\
- What cancelling the async entry should do to the child: kill, wait, or detach.",
        do_not: "\
- Do not blindly wrap long-running child processes in `asyncio.to_thread` if cancelling the request must terminate the child (`to_thread` cannot cancel a running `subprocess.run` and holds a worker thread until exit).",
    },
    RuleDoc {
        id: "blocking-file",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking file / path IO",
        summary: "`open`, `io` / `os` file IO, `pathlib.Path`, `importlib.resources`, `shutil`, walks, archives, and `input` block on IO.",
        body: "\
Disk IO (including `io.BufferedReader` / `FileIO`, `os.read` / `write` / `fsync`,\n\
`pathlib.Path` reads/writes/walks/mutations, `importlib.resources` `Traversable`\n\
reads, `shutil` copies/archives, `glob`, `zipfile` / `tarfile`, and blocking\n\
`input()`) can stall under load or on network filesystems. When performed on\n\
the event-loop thread, these operations delay every task sharing that loop\n\
until the synchronous call returns.",
        fix: "",
        check: "\
- File size, filesystem (local, network, container overlay), and whether the IO runs once at startup, on a rare cache miss, or per request.\n\
- Whether a file handle opened in one thread is used in another.",
        do_not: "\
- Do not wrap `@functools.lru_cache` / `@functools.cache` or one-time startup config reads in per-request `asyncio.to_thread` (that turns a nanosecond cache hit into threadpool overhead on every request; prefer startup preloading or a reasoned `# async-doctor: ignore[blocking-file]: <reason>`).\n\
- Do not pass an open file handle across threads concurrently.",
    },
    RuleDoc {
        id: "blocking-lock",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking thread lock / queue / future",
        summary: "Threading locks, queues, `Future.result`/`exception`, and `Executor.map`/`wait`.",
        body: "\
A contended lock, blocking queue get, `concurrent.futures.Future.result()` or\n\
`exception()`, `Executor.map` consumption, or `wait()` on the event-loop thread\n\
freezes every task sharing the loop while the wait lasts. Actual delay depends\n\
on contention, queue state, and whether the awaited thread work is complete.\n\
Completed Future reads and literal nonpositive-timeout polls do not wait for\n\
completion; this does not make their receiver or argument evaluation safe.",
        fix: "",
        check: "\
- Which threads contend on the lock, queue, or future, and whether the awaited work can still be running when the loop reaches this call.",
        do_not: "\
- Do not replace a `threading.Lock` shared with OS worker threads by `asyncio.Lock` (an `asyncio.Lock` does not synchronize across threads).",
    },
    RuleDoc {
        id: "blocking-db",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking database / cache driver",
        summary: "Sync SQL, document, and KV database drivers (`sqlite3`, `psycopg`, `pymysql`, `pymongo`, sync `redis` / `RedisCluster`, sync `valkey`, sync `sqlalchemy` / `sqlmodel`) block on queries.",
        body: "\
Sync SQL, MongoDB, and Redis/Valkey drivers perform wire or disk IO on the calling\n\
thread. When reached on the event-loop thread, that work prevents other tasks\n\
from running for its duration. Stateful sessions and connections also carry\n\
transaction state and thread or task ownership constraints; the blocking\n\
diagnosis does not establish a safe driver, ownership, or transaction change.",
        fix: "",
        check: "\
- The session / connection path from creation through commit or rollback and close.\n\
- Transaction scope, thread or task affinity, and every caller that shares the handle.\n\
- In FastAPI/Starlette, whether a pure-sync `async def` route should simply become a plain `def` route (run in AnyIO's threadpool).\n\
- What the installed driver version documents about cross-thread use and its async API.",
        do_not: "\
- Do not pass a main-thread `sqlite3.Connection` or `sqlalchemy.orm.Session` across a worker-thread boundary (open, query, commit/rollback, and close must stay on one thread, or use an async driver/session).\n\
- Do not convert a shared sync DB helper to `async def` without migrating every sync caller.",
    },
    RuleDoc {
        id: "blocking-cpu",
        kind: RuleKind::Candidate,
        actionability: Actionability::GuidedTradeoff,
        title: "Slow CPU-bound password KDF (candidate only)",
        summary: "Password KDFs (`bcrypt`, `argon2`, `hashlib.pbkdf2_hmac`, `hashlib.scrypt`) are intentionally slow; reported as candidates.",
        body: "\
Password hashing functions are tuned to burn tens to hundreds of milliseconds of\n\
CPU per call while holding or contending on the event-loop thread. Because cost\n\
parameters and call frequency vary by environment, async-doctor reports them\n\
strictly as `slow-kdf` candidates — never findings, and never failing the exit\n\
code by default.",
        fix: "",
        check: "\
- Configured cost parameters (rounds, memory) and how often the hot path calls it.\n\
- Whether the underlying implementation releases the GIL (OpenSSL `pbkdf2_hmac`/`scrypt`, C `bcrypt`/`argon2` do; pure-Python CPU loops do not).",
        do_not: "\
- Do not assume `asyncio.to_thread` unblocks pure-Python CPU work (threads only help GIL-releasing extensions; pure-Python CPU needs a process pool or separate worker).",
    },
    RuleDoc {
        id: "unresolved-call",
        kind: RuleKind::Candidate,
        actionability: Actionability::ReportOnly,
        title: "Unresolved call (candidate only)",
        summary: "Dynamic dispatch could not be proven; reported as a candidate.",
        body: "\
When the callee cannot be resolved statically, async-doctor does not invent a\n\
finding. Candidates need human or agent judgment and never fail the exit code\n\
by themselves.",
        fix: "",
        check: "\
- `environment.unresolvedThirdPartyModules`: rerun with the project venv active when packages are missing.\n\
- The dispatch site: which concrete callee runs, read from the code.",
        do_not: "\
- Do not wrap an unresolved dynamic call in `asyncio.to_thread` before confirming what callee runs at runtime.",
    },
    RuleDoc {
        id: "offload-has-async-twin",
        kind: RuleKind::Advice,
        actionability: Actionability::ReportOnly,
        title: "Offload has an async twin (advice)",
        summary: "Offloaded sync client work has a same-package async twin available.",
        body: "\
The call is already behind an offload cut, so this rule does not report blocking\n\
work on the loop at that site. Every unconditionally reached sink has a\n\
high-confidence same-package async twin available in the scanned venv, with\n\
its dependency requirements resolved. This records API availability, not\n\
semantic equivalence or a recommendation to change clients or remove the\n\
offload. It is advice only and never fails the exit code.",
        fix: "",
        check: "\
- The offload already keeps this work off the loop. Compare the async API's timeouts, retries, event hooks, connection pooling, and error types before treating availability as a reason to change.",
        do_not: "\
- Do not rewrite a working, already-offloaded sync client solely to clear this advice, especially when sync hooks, custom transports, or sync callers depend on it.",
    },
    RuleDoc {
        id: "nested-event-loop",
        kind: RuleKind::Protocol,
        actionability: Actionability::ReportOnly,
        title: "Nested event loop",
        summary: "`asyncio.run` / `run_until_complete` / `anyio.run` / `trio.run` inside async code.",
        body: "\
These APIs expect to own the event loop. Calling them from a running loop raises\n\
`RuntimeError` at runtime. Offloaded (thread) calls are not reported.\n\
\n\
Sites under a proven \"no running loop\" guard are dropped (not even candidates):\n\
`if loop is None`, early-return `if loop is not None: return`, `except RuntimeError` after `get_running_loop` / `get_event_loop`,\n\
`not loop.is_running()`, and similar helpers. Other conditional nested-loop sites\n\
remain findings with normal branch conditions.",
        fix: "",
        check: "\
- Whether production reaches the function with a running loop, or only from a CLI, script, or worker thread.\n\
- Who should own the event loop for this call.",
        do_not: "\
- Do not reach for `nest_asyncio` monkey-patching as a band-aid in application code without explicit architectural approval.",
    },
    RuleDoc {
        id: "offload-coroutine",
        kind: RuleKind::Protocol,
        actionability: Actionability::ReportOnly,
        title: "Offload of a coroutine function",
        summary: "Offload target creates a coroutine object instead of executing its body in the worker.",
        body: "\
`to_thread` / `run_in_executor` / similar APIs invoke a sync callable in a worker.\n\
Passing a coroutine function (`async def` without `yield`) only creates a coroutine\n\
object; the offload does not await it. Async-generator functions are excluded:\n\
they create async iterators whose bodies execute during later async iteration,\n\
not during offload.",
        fix: "",
        check: "\
- Whether the target's work belongs on the loop (awaited) or in a sync function for the worker, across every caller of the target.",
        do_not: "\
- Do not wrap the coroutine in `asyncio.run(...)` inside a worker thread unless a separate loop is explicitly intended; check whether simply awaiting the coroutine on the current loop is right.",
    },
    RuleDoc {
        id: "sync-with-async-cm",
        kind: RuleKind::Protocol,
        actionability: Actionability::LocalFix,
        title: "Sync with on an async-only context manager",
        summary: "Sync `with` enters an async-only context manager (`__aenter__` without `__enter__`).",
        body: "\
Async-only context managers (`httpx.AsyncClient`, `httpx2.AsyncClient`, `aiohttp.ClientSession`,\n\
`asyncio.Lock` / `Semaphore` / `TaskGroup` / `timeout`, `AsyncSession`, or classes\n\
that implement `__aenter__` without `__enter__`) do not implement the synchronous\n\
context protocol and raise `TypeError` at runtime when entered with `with`.\n\
A coroutine object is not a context manager; those sites report\n\
`unawaited-coroutine`, not this async-only protocol rule.",
        fix: "\
- Where async syntax is already legal, use `async with ...:` on the same object\n\
  to invoke its supported async context protocol. This addresses only the\n\
  protocol mismatch; it does not authorize converting the containing API or\n\
  establish the surrounding resource lifetime or control flow.",
        check: "\
- The object at the `with` is the async-only type named in the chain.\n\
- The containing function is already `async def`; otherwise the local correction does not apply.",
        do_not: "\
- Do not convert a sync `def` helper to `async def` solely to apply `async with` without checking all synchronous callers.",
    },
    RuleDoc {
        id: "sync-for-async-iterable",
        kind: RuleKind::Protocol,
        actionability: Actionability::LocalFix,
        title: "Sync iteration over an async-only iterable",
        summary: "Sync `for` or comprehension iterates over an async-only iterable (`__aiter__` without `__iter__`).",
        body: "\
Async generators (`async def` with `yield`), async streams (`httpx.Response.aiter_*`,\n\
`httpx2.Response.aiter_*`, `redis.asyncio.Redis.scan_iter`, `aiohttp.StreamReader`, `aiokafka.AIOKafkaConsumer`),\n\
and classes implementing `__aiter__` without `__iter__` or `__getitem__` cannot be\n\
iterated synchronously and raise `TypeError` at runtime. Coroutine objects do\n\
not implement either iteration protocol; those sites report `unawaited-coroutine`.",
        fix: "\
- Where async syntax is already legal, use `async for ... in ...:` or an async\n\
  comprehension (`[... async for ... in ...]`) on the same object to invoke its\n\
  supported async iteration protocol. This addresses only the protocol mismatch;\n\
  it does not authorize converting the containing API or establish control flow.",
        check: "\
- The iterated object is the async-only type named in the chain.\n\
- The containing function is already `async def`; otherwise the local correction does not apply.",
        do_not: "\
- Do not convert a sync `def` helper to `async def` solely to apply `async for` without checking all synchronous callers.",
    },
    RuleDoc {
        id: "eager-offload-call",
        kind: RuleKind::Protocol,
        actionability: Actionability::ReportOnly,
        title: "Eager call inside offload boundary",
        summary: "Offload receives `fn(...)` instead of `fn`, running `fn` on the loop and passing a non-callable result.",
        body: "\
`asyncio.to_thread`, `loop.run_in_executor`, `anyio.to_thread.run_sync`,\n\
`run_in_threadpool`, and `sync_to_async` evaluate their arguments before dispatching\n\
to a worker thread. Writing `to_thread(fn(x))` runs `fn(x)` synchronously on the\n\
event loop and then passes its non-callable return value to the worker, raising\n\
`TypeError` at runtime.",
        fix: "",
        check: "\
- Whether the call returns the callable intended for the worker (a factory), or the call itself was meant to run in the worker.",
        do_not: "\
- Do not rewrite `to_thread(factory(x))` into `to_thread(factory, x)` if `factory(x)` was intended to return a callable.",
    },
    RuleDoc {
        id: "unawaited-coroutine",
        kind: RuleKind::Protocol,
        actionability: Actionability::ReportOnly,
        title: "Unawaited coroutine object",
        summary: "A coroutine is discarded or used directly as an iteration/context protocol without awaiting its result.",
        body: "\
Calling an `async def` coroutine function as a standalone statement only constructs\n\
a coroutine object and immediately drops it. The body never executes, and Python\n\
emits `RuntimeWarning: coroutine '...' was never awaited` when garbage-collected.\n\
Using that object directly in a loop, comprehension, or `with` raises `TypeError`.\n\
`async for` / `async with` do not implicitly await a coroutine to obtain an\n\
iterable or context manager. The diagnostic does not establish the intended\n\
scheduling or resource lifetime.",
        fix: "",
        check: "\
- The discarded object is the coroutine from the resolved `async def`.\n\
- From the callers: whether its work should be awaited, scheduled with an owner, or not started.",
        do_not: "\
- Do not blindly add `await` without checking whether the coroutine was meant to run concurrently or whether an exception should fail the caller.",
    },
    RuleDoc {
        id: "dangling-task",
        kind: RuleKind::Advice,
        actionability: Actionability::GuidedTradeoff,
        title: "Fire-and-forget task without a stored reference (advice)",
        summary: "Bare `asyncio.create_task` / `ensure_future` discards the returned `Task`.",
        body: "\
The asyncio event loop only holds weak references to scheduled tasks. A task\n\
created via a bare `asyncio.create_task(coro())` statement with no variable\n\
reference can be garbage-collected mid-execution, and unhandled task exceptions\n\
can go unobserved. The discarded handle does not establish the intended\n\
background-task ownership or lifetime. This is correctness advice and never\n\
fails the exit code.",
        fix: "",
        check: "\
- Who should own the task's lifetime and exceptions (a retained task set with `add_done_callback(discard)`, FastAPI `BackgroundTasks`, a lifespan `TaskGroup`, or the caller), and whether shutdown must wait for it.",
        do_not: "\
- Do not blindly replace a fire-and-forget `create_task(...)` with inline `await ...` on a request hot path unless callers accept coupling the background task's latency and failures into the response.",
    },
    RuleDoc {
        id: "ephemeral-async-client",
        kind: RuleKind::Advice,
        actionability: Actionability::GuidedTradeoff,
        title: "Per-request or per-iteration async HTTP client (advice)",
        summary: "`httpx.AsyncClient` / `httpx2.AsyncClient` / `aiohttp.ClientSession` is created and torn down per route call or loop turn.",
        body: "\
Opening and closing a fresh `httpx.AsyncClient`, `httpx2.AsyncClient`, or\n\
`aiohttp.ClientSession` on every route invocation or loop iteration prevents reuse\n\
of that client's connection pool across those calls. Repeated connections can add\n\
TCP/TLS handshake work and port pressure under load. The scan does not measure\n\
connection reuse or establish the appropriate client lifetime. This is performance\n\
advice and never fails the exit code.",
        fix: "",
        check: "\
- Whether a long-lived client already exists (app state, lifespan, dependency injection), and whether per-request settings (auth headers, cookies, base URL, proxies) require isolation.",
        do_not: "\
- Do not hoist an `AsyncClient` / `ClientSession` with per-request `headers`, `cookies`, `auth`, or tenant proxies into a shared singleton (`httpx.AsyncClient` and `aiohttp.ClientSession` maintain shared cookie jars that leak across users).",
    },
    RuleDoc {
        id: "shared-async-session",
        kind: RuleKind::Advice,
        actionability: Actionability::ReportOnly,
        title: "Concurrent sharing of a stateful async DB session (advice)",
        summary: "A single `AsyncSession` or async DB connection is passed to multiple concurrent tasks.",
        body: "\
`sqlalchemy.ext.asyncio.AsyncSession`, `AsyncConnection`, `asyncpg.Connection`, and\n\
`psycopg.AsyncConnection` hold mutable transaction and protocol state on a single\n\
connection and are not safe for concurrent use across `asyncio.gather` or\n\
`TaskGroup` tasks (raising `InvalidRequestError` or corrupting protocol state at\n\
runtime). This is correctness advice and never fails the exit code.",
        fix: "",
        check: "\
- That the same session object reaches concurrently running tasks, and its transaction scope (whether each concurrent task needs its own session from `async_sessionmaker` / pool or must run sequentially).",
        do_not: "\
- Do not add a single `asyncio.Lock` around one shared `AsyncSession` without checking transaction rollback and interleaving semantics.",
    },
    RuleDoc {
        id: "offload-stateful-session",
        kind: RuleKind::Advice,
        actionability: Actionability::ReportOnly,
        title: "Offload of a bound stateful sync DB session or connection method (advice)",
        summary: "A bound method of `sqlalchemy.orm.Session`, `sqlmodel.Session`, or `sqlite3.Connection` / `Cursor` is dispatched directly to a worker thread.",
        body: "\
Sync `sqlalchemy.orm.Session` and `sqlmodel.Session` instances hold mutable\n\
identity-map and transaction state that is not thread-safe across pool threads,\n\
and `sqlite3.Connection` / `sqlite3.Cursor` default to `check_same_thread=True`\n\
(raising `ProgrammingError` when used on a different thread than the one that\n\
opened the connection). Dispatching `asyncio.to_thread(session.execute, ...)`\n\
passes an existing handle across a thread boundary. That call does not establish\n\
the handle's origin thread, overlapping use, or intended transaction ownership.\n\
This is correctness advice and never fails the exit code.",
        fix: "",
        check: "\
- Which thread created the session / connection, and what the installed driver documents about cross-thread use.",
        do_not: "\
- Do not silence `sqlite3` thread errors by blindly setting `check_same_thread=False` while sharing one connection concurrently across threads.",
    },
    RuleDoc {
        id: "useless-local-async-lock",
        kind: RuleKind::Advice,
        actionability: Actionability::ReportOnly,
        title: "Unshared per-call async lock or semaphore (advice)",
        summary: "`asyncio.Lock` / `Semaphore` is freshly constructed per call inside `async def` without sharing across tasks or closures.",
        body: "\
Constructing `asyncio.Lock()`, `asyncio.Semaphore(...)`, `asyncio.BoundedSemaphore(...)`,\n\
or `anyio.Lock()` / `Semaphore(...)` / `CapacityLimiter(...)` inside an `async def`\n\
and only entering it locally (`async with asyncio.Lock():` or an unescaped local\n\
`lock = asyncio.Lock(); async with lock:`) creates a distinct primitive on every\n\
call. No concurrent caller can contend on that instance, so mutual exclusion or\n\
concurrency limiting is a no-op. Locks shared with nested closures or passed to\n\
helper tasks are excluded. This is correctness advice and never fails the exit code.",
        fix: "",
        check: "\
- What the lock was meant to protect, and which concurrent callers must share one instance.",
        do_not: "\
- Do not merely delete the lock without verifying whether a shared lock on the owning instance, key, or app state was actually required for correctness.",
    },
];
