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
        guardrails: "\
- Keep a shared sync helper synchronous when sync callers depend on it; offload at the async call site or migrate every caller together.\n\
- Preserve intentional backoff or rate-limit delays when replacing the wait mechanism; do not delete the delay.\n\
- Offloading a sync generator function only creates the generator object; iterate or call `next()` inside the worker so each blocking step stays off the loop.",
    },
    RuleDoc {
        id: "blocking-socket",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking socket / DNS / SSL",
        summary: "Sync socket, `select.select`, DNS, `SSLContext.wrap_socket` / `SSLSocket`, or `smtplib` / `imaplib` / `ftplib` stalls the loop.",
        body: "\
BSD sockets, `select.select` on sockets or pipe file descriptors, blocking DNS,\n\
TLS handshakes/reads/writes, and sync `smtplib` / `imaplib` / `poplib` /\n\
`ftplib` clients perform their waits on the calling thread. When reached on the\n\
event-loop thread, those waits prevent it from scheduling other tasks until\n\
the synchronous call returns. Note that `sock.setblocking(False)` and\n\
`loop.sock_sendto` still perform synchronous DNS resolution on the event-loop\n\
thread when given a hostname instead of a numeric IP.",
        fix: "",
        check: "\
- Who creates and owns the socket / fd / SSL / mail client object, and its timeout settings.\n\
- Whether sync code or other threads share that object.\n\
- For pipe or socket readiness waits (`select.select`), whether `loop.add_reader` / `loop.add_writer` or `asyncio.to_thread` fits the lifetime.\n\
- For UDP `sendto` / `loop.sock_sendto`, whether hostnames are resolved asynchronously (`loop.getaddrinfo`) before sending.",
        guardrails: "\
- Keep a stateful socket or TLS connection confined to one owning task or thread; do not dispatch concurrent reads/writes on the same handle across worker threads.\n\
- Keep a shared sync helper synchronous when sync callers depend on it; migrate every caller together if changing its signature.",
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
        guardrails: "\
- Keep a shared sync helper synchronous when sync callers depend on it; offload at the async call site or migrate every caller together.\n\
- Verify event hooks, auth, retries, timeouts, and shutdown lifecycle before swapping a sync SDK client for an async twin.\n\
- When a one-time startup or lifecycle request is intentionally blocking, waive that site with `# async-doctor: ignore[blocking-http]: <reason>` instead of rewriting the client.",
    },
    RuleDoc {
        id: "blocking-subprocess",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking subprocess",
        summary: "`subprocess.run` / `Popen.wait` / `Popen.communicate` / `os.system` / `os.waitpid` block until exit.",
        body: "\
Waiting on a child process from the event-loop thread prevents other tasks from\n\
running for the duration of that blocking wait. The delay depends on the child's\n\
state and the operation being performed. `platform.architecture`, `platform.processor`\n\
and `platform.platform` are candidates only: the OS, arguments and cache state\n\
determine whether Python runs `file` or `uname`. See `async-doctor explain platform-probe`.",
        fix: "",
        check: "\
- Expected child duration and output volume.\n\
- What cancelling the async entry should do to the child: kill, wait, or detach.\n\
- If `subprocess.Popen(...)` is created separately from `communicate()`/`wait()`, move process launch and waiting together (spawning also blocks synchronously during fork/exec).",
        guardrails: "\
- When cancelling the async caller must terminate a long-running child process, use `asyncio.create_subprocess_exec` (or AnyIO `open_process`) instead of `asyncio.to_thread(subprocess.run, ...)`, which cannot cancel the child and holds a worker thread until exit.",
    },
    RuleDoc {
        id: "blocking-file",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking file / path IO",
        summary: "`open`, `io` / `os` file IO, `pathlib.Path`, `configparser`, `hashlib.file_digest`, `logging.FileHandler`, `importlib.resources` / `importlib.metadata`, `shutil`, walks, archives/compression, `ssl` cert loading, `zoneinfo` tzdata, and `input` block on IO.",
        body: "\
Disk IO (including `io.BufferedReader` / `FileIO` / `.flush()`, `os.open` / `read` /\n\
`write` / `replace` / `fsync`, `pathlib.Path` reads/writes/walks/mutations,\n\
`configparser.ConfigParser.read`, `hashlib.file_digest`, `logging.FileHandler`,\n\
`importlib.resources` `Traversable` reads, `importlib.metadata` distribution\n\
scans, `shutil` copies/archives, `glob`, `zipfile` / `tarfile` / `gzip` / `bz2` /\n\
`lzma`, TLS certificate loading via `ssl.create_default_context` /\n\
`SSLContext.load_*`, `zoneinfo.ZoneInfo` tzdata reads, and blocking `input()`) can stall\n\
under load or on network filesystems. When performed on the event-loop thread, these\n\
operations delay every task sharing that loop until the synchronous call returns.",
        fix: "",
        check: "\
- File size, filesystem (local, network, container overlay), and whether the IO runs once at startup, on a rare cache miss, or per request.\n\
- Whether a file handle opened in one thread is used in another.\n\
- For raw `os.read` / `os.write` on a pipe or PTY fd, whether the fd is switched to non-blocking (`os.set_blocking(fd, False)`) and driven via loop readiness (`loop.add_reader` / `add_writer`).",
        guardrails: "\
- Keep `@functools.lru_cache` / `@functools.cache` and one-time startup config reads off per-request `asyncio.to_thread` (wrapping turns a nanosecond cache hit into threadpool overhead on every call; preload at startup or waive with `# async-doctor: ignore[blocking-file]: <reason>`).\n\
- Keep an open file or archive handle (`open`, `tempfile`, `gzip`/`bz2`/`lzma`) on one thread; open, read/write, and close/flush inside the same worker if offloading.\n\
- Candidate reasons (`metadata`, `cheap-path-op`, `import-cold-load`, `tzdata-cold-load`, `cache-miss-dependent`) are omitted from exit status; run `async-doctor explain <reason>` for details.",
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
Completed Future reads and Future polls with literal nonpositive timeouts do\n\
not wait. A literal zero timeout also makes lock acquisition, `threading.Event.wait`,\n\
`queue.Queue` get/put and `queue.SimpleQueue.get` immediate polls, whether passed\n\
by position or keyword. Receiver and argument evaluation can still block.\n\
Context-managed thread locks, semaphores and conditions (`short-lock`) and\n\
`Thread.start()` (`thread-start-wait`) are candidates, not findings.",
        fix: "",
        check: "\
- Which threads contend on the lock, queue, or future, and whether the awaited work can still be running when the loop reaches this call.",
        guardrails: "\
- Keep thread synchronization on `threading` primitives when OS worker threads contend on the same lock; `asyncio.Lock` only coordinates coroutines on one event loop.\n\
- Candidate reasons (`short-lock`, `thread-start-wait`) are omitted from exit status; run `async-doctor explain <reason>` for details.",
    },
    RuleDoc {
        id: "blocking-db",
        kind: RuleKind::Blocking,
        actionability: Actionability::GuidedTradeoff,
        title: "Blocking database / cache driver",
        summary: "Sync SQL, document, and KV database drivers (`sqlite3`, `psycopg`, `pymysql`, `pymongo`, sync `redis` / `RedisCluster`, sync `valkey`, sync `sqlalchemy` / `sqlmodel` queries and DDL) block the loop.",
        body: "\
Sync SQL, MongoDB, and Redis/Valkey drivers perform wire or disk IO on the calling\n\
thread (including sync SQLAlchemy DDL such as `MetaData.create_all` / `drop_all` /\n\
`reflect` and `Table.create` / `drop`). When reached on the event-loop thread, that\n\
work prevents other tasks from running for its duration. Stateful sessions and\n\
connections also carry transaction state and thread or task ownership constraints;\n\
the blocking diagnosis does not establish a safe driver, ownership, or transaction change.",
        fix: "",
        check: "\
- The session / connection path from creation through commit or rollback and close.\n\
- Transaction scope, thread or task affinity, and every caller that shares the handle.\n\
- For sync SQLAlchemy DDL (`MetaData.create_all` / `drop_all` / `reflect`, `Table.create` / `drop`), whether the app uses a sync engine (worker offload during lifecycle/startup) or an async engine (`await conn.run_sync(...)`).\n\
- In FastAPI/Starlette, whether a pure-sync `async def` route should simply become a plain `def` route (run in AnyIO's threadpool).\n\
- What the installed driver version documents about cross-thread use and its async API.",
        guardrails: "\
- Keep a `sqlite3.Connection` or `sqlalchemy.orm.Session` on its creating thread from open through commit/rollback and close; create the handle inside the worker or use an async driver/session.\n\
- Keep a shared sync DB helper synchronous when sync callers depend on it; migrate every caller together if changing its signature.",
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
        guardrails: "\
- Offload pure-Python CPU work to a process pool or separate worker rather than `asyncio.to_thread`; worker threads only unblock GIL-releasing C/OpenSSL extensions.",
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
        guardrails: "\
- Identify the concrete runtime callee before wrapping an unresolved dynamic call in `asyncio.to_thread` or changing its callers.",
    },
    RuleDoc {
        id: "unresolved-import",
        kind: RuleKind::Candidate,
        actionability: Actionability::ReportOnly,
        title: "Missing module",
        summary: "The scanner could not resolve a module in the selected Python environment.",
        body: "Use `--show-unresolved` for project import sites. Missing third-party modules are grouped under `locationLessCandidates`, even when `complete` is true.",
        fix: "",
        check: "Check the project root, `--python` and installed extras. Trace whether the missing module participates in the affected call chain.",
        guardrails: "Report coverage gaps that remain. A missing import alone proves neither blocking nor a runtime import failure.",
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
        guardrails: "\
- Leave a working, already-offloaded sync client unchanged when sync hooks, custom transports, or sync callers depend on it; clearing this advice is optional.",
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
`if loop is None`, early-return `if loop is not None: return`, `except RuntimeError` when the `try` only probes asyncio with `get_running_loop()` / `get_event_loop()`,\n\
`not loop.is_running()`, and similar helpers. Other conditional nested-loop sites\n\
remain findings with normal branch conditions.",
        fix: "",
        check: "\
- Whether production reaches the function with a running loop, or only from a CLI, script, or worker thread.\n\
- Who should own the event loop for this call.",
        guardrails: "\
- Resolve event-loop ownership directly (await on the current loop or separate the CLI/worker entry) instead of monkey-patching with `nest_asyncio`.",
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
        guardrails: "\
- Await the coroutine on the current loop (or move sync work to a sync helper) instead of wrapping it in `asyncio.run(...)` inside a worker thread unless a separate loop is explicitly intended.",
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
  to invoke its supported async context protocol. If it appears inside a compound\n\
  `with a, b:`, split it so synchronous context managers stay in `with` and only\n\
  the async-only item uses `async with`. This addresses only the protocol mismatch;\n\
  it does not authorize converting the containing API or establish control flow.",
        check: "\
- The object at the `with` is the async-only type named in the chain.\n\
- The containing function is already `async def`; otherwise the local correction does not apply.",
        guardrails: "\
- Keep a sync `def` helper synchronous unless every synchronous caller is migrated together; do not convert `def` to `async def` solely to write `async with`.",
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
        guardrails: "\
- Keep a sync `def` helper synchronous unless every synchronous caller is migrated together; do not convert `def` to `async def` solely to write `async for`.",
    },
    RuleDoc {
        id: "eager-offload-call",
        kind: RuleKind::Protocol,
        actionability: Actionability::ReportOnly,
        title: "Eager call inside offload boundary",
        summary: "Offload receives `fn(...)` instead of `fn`, running `fn` on the loop and raising `TypeError` if the result is non-callable.",
        body: "\
`asyncio.to_thread`, `loop.run_in_executor`, `anyio.to_thread.run_sync`,\n\
`run_in_threadpool`, and `sync_to_async` evaluate their arguments before dispatching\n\
to a worker thread. Writing `to_thread(fn(x))` runs `fn(x)` synchronously on the\n\
event loop and then passes its non-callable return value to the worker, raising\n\
`TypeError` at runtime.",
        fix: "",
        check: "\
- Whether the call returns the callable intended for the worker (a factory), or the call itself was meant to run in the worker.",
        guardrails: "\
- Leave `to_thread(factory(x))` intact when `factory(x)` intentionally returns the callable to run in the worker.",
    },
    RuleDoc {
        id: "unawaited-coroutine",
        kind: RuleKind::Protocol,
        actionability: Actionability::ReportOnly,
        title: "Unawaited coroutine object",
        summary: "A coroutine is discarded, tested for truthiness, or used as an iteration/membership/context protocol without awaiting it.",
        body: "\
Calling an `async def` coroutine function as a standalone statement, inside a\n\
boolean test (`if coro():`, `while coro():`, `not coro()`, `bool(coro())`,\n\
`assert coro()`), or as the container of `in`/`not in`, a loop, comprehension,\n\
or `with` statement constructs a coroutine without awaiting it. Bare calls and\n\
truthiness checks never execute the body (coroutine objects are always truthy\n\
and emit `RuntimeWarning: coroutine '...' was never awaited`); membership and\n\
iteration/context protocol uses raise `TypeError`. `async for` / `async with`\n\
do not implicitly await a coroutine to obtain an iterable or context manager.\n\
The diagnostic does not establish the intended scheduling or resource lifetime.",
        fix: "",
        check: "\
- The discarded object is the coroutine from the resolved `async def`.\n\
- From the callers: whether its work should be awaited, scheduled with an owner, or not started.",
        guardrails: "\
- Verify whether the coroutine belongs inline (`await`) or in a managed background task before editing; adding `await` couples its latency and errors into the caller.",
    },
    RuleDoc {
        id: "dangling-task",
        kind: RuleKind::CorrectnessAdvice,
        actionability: Actionability::GuidedTradeoff,
        title: "Fire-and-forget task without a retained reference (advice)",
        summary: "Unretained `asyncio.create_task` / `ensure_future` (bare statement or unread local) discards the returned `Task`.",
        body: "\
The asyncio event loop only holds weak references to scheduled tasks. A task\n\
created via a bare `asyncio.create_task(coro())` statement—or assigned to a\n\
local variable that is never read anywhere in the function—can be\n\
garbage-collected mid-execution, and unhandled task exceptions can go\n\
unobserved. The discarded handle does not establish the intended\n\
background-task ownership or lifetime. This is correctness advice and never\n\
fails the exit code.",
        fix: "",
        check: "\
- Who owns the task's lifetime and exceptions: when this class/module owns background work, retain strong references in a set (`tasks.add(task); task.add_done_callback(tasks.discard)`), use FastAPI `BackgroundTasks`, or run under a lifespan `TaskGroup`.\n\
- If `create_task(coro)` can raise (for example no running loop or custom task factory failure), close `coro` on failure so it does not leak unawaited.",
        guardrails: "\
- Retain a strong reference to scheduled background tasks (`tasks.add(task); task.add_done_callback(...)`) and log or handle task exceptions in the done callback instead of waiving when no external supervisor holds the `Task` handle.\n\
- Keep fire-and-forget work off the request hot path unless callers accept coupling its latency and failures into the response; prefer a retained task set, FastAPI `BackgroundTasks`, or a lifespan `TaskGroup` over replacing `create_task(...)` with inline `await`.",
    },
    RuleDoc {
        id: "ephemeral-async-client",
        kind: RuleKind::Advice,
        actionability: Actionability::GuidedTradeoff,
        title: "Per-request or per-iteration async HTTP client (advice)",
        summary: "`httpx.AsyncClient` / `httpx2.AsyncClient` / `aiohttp.ClientSession` / `openai.AsyncOpenAI` / `anthropic.AsyncAnthropic` is created and torn down per route call or loop turn.",
        body: "\
Opening and closing a fresh `httpx.AsyncClient`, `httpx2.AsyncClient`,\n\
`aiohttp.ClientSession`, `openai.AsyncOpenAI`, or `anthropic.AsyncAnthropic` on every\n\
route invocation or loop iteration prevents reuse of that client's connection pool\n\
across those calls (unless wrapping a shared `http_client=` / `transport=` / `connector=`).\n\
Repeated construction also triggers repeated TCP/TLS handshakes and, for\n\
`httpx.AsyncClient(verify=True)`, synchronous CA certificate loading\n\
(`ssl.create_default_context`) on the loop. The scan does not measure connection\n\
reuse or establish the appropriate client lifetime. This is performance advice and\n\
never fails the exit code.",
        fix: "",
        check: "\
- Whether a long-lived client already exists (app state, lifespan, dependency injection), and whether per-request settings (auth headers, cookies, base URL, proxies) require isolation.",
        guardrails: "\
- Keep clients with per-request `headers`, `cookies`, `auth`, or tenant proxies isolated per request (`httpx.AsyncClient` and `aiohttp.ClientSession` maintain shared cookie jars that leak across users); hoist into app lifespan state only when configuration is safe to share.",
    },
    RuleDoc {
        id: "shared-async-session",
        kind: RuleKind::CorrectnessAdvice,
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
        guardrails: "\
- Give each concurrent task its own session from `async_sessionmaker`/pool or run queries sequentially instead of wrapping one shared `AsyncSession` in an `asyncio.Lock` without checking transaction rollback and interleaving semantics.",
    },
    RuleDoc {
        id: "offload-stateful-session",
        kind: RuleKind::CorrectnessAdvice,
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
        guardrails: "\
- Keep connection open/use/close on one thread (or use an async driver/session) instead of silencing `sqlite3` errors with `check_same_thread=False` on a handle shared across threads.",
    },
    RuleDoc {
        id: "useless-local-async-lock",
        kind: RuleKind::CorrectnessAdvice,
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
        guardrails: "\
- Verify whether a shared lock on the owning instance, key, or app state is required for correctness before deleting the local lock.",
    },
];
