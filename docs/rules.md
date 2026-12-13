# async-doctor rules

Stable rule ids for findings, candidates, and advice. This page owns detection
scope. `async-doctor explain <rule-id...>` owns the agent-facing guidance: the
rule's kind, actionability tier (`local-fix` / `guided-tradeoff` / `report-only`),
what its diagnosis proves and does not prove, pre-edit checks, and `Guardrails`
(source: `crates/async_doctor_rules/src/docs/table.rs`).
`async-doctor explain` lists every rule. Inline suppressions:
`# async-doctor: ignore[<rule-id>]: <reason>`.

**Diagnosis and repair:** a proven problem remains reportable without a
prescribed repair. An empty `fix.hint` means no recommended edit, not an absent
diagnosis; the stable `fixGroupId`, evidence, tier, and exit-code behaviour
remain intact. Only `sync-with-async-cm` and `sync-for-async-iterable` may suggest
a local correction to the supported async-only protocol on the same object.
This does not establish a globally optimal repair or justify changing callers,
offload boundaries, clients, drivers, transactions, or scheduling. Field
contract: [json-contract.md](json-contract.md).

**Execution model:** findings follow where Python executes a body, not merely
where it creates a callable or deferred object.

- An inferred offload wrapper still runs its own pre/postamble on the loop;
  only its worker target is cut. Offload-decorated function bodies stay cut.
  A cut does not prove that cancelling an await stops a running worker.
- Guards check each forwarded `True`, `False`, or `None` separately, including
  defaults on directly resolved, undecorated project functions without `*args`
  or argument unpacking. Prefer the shortest proven path over any unknown path.
- After `loop = probe()` and `if loop is not None: return`, skip the fallback
  if the same-file, undecorated sync probe directly returns
  `asyncio.get_running_loop()` inside a `try` without `finally`.
- For sync generators, unambiguous local assignments, aliases, and inline
  `await to_thread(sync_gen, ...)` expressions are followed at sync
  loop/comprehension, `yield from`, or proven builtin (`list`, `tuple`, `set`,
  `frozenset`, `sorted`, `next`, `sum`, `any`, `all`, `min`, `max`, `dict`,
  `str.join`) consumption. Creating the generator on a worker does not offload
  later iteration. An unconditional, awaited worker exhaustion prevents
  replaying the body in a later loop-side consumption; partial consumption does
  not. Ambiguous origins, global/nonlocal values, and arbitrary consumer methods
  are not inferred.
- Typed asyncio loop `call_soon`, `call_later`, `call_at`, and
  `call_soon_threadsafe`, plus asyncio Future/Task `add_done_callback`, run
  callbacks on the loop. `threadsafe` describes submission, not offloading.
  Project callbacks, lambdas, bound methods, and `functools.partial` bindings
  are followed, including local aliases of schedulers and partials with a
  single reaching assignment. Ambiguous bindings and unrelated same-name
  methods are not guessed. A plain callback invocation does not run a
  coroutine or generator body.
- Project `__enter__` / `__exit__` and `__aenter__` / `__aexit__` bodies are
  followed through the resolved type's method resolution order. Instance
  assignments do not replace implicit special-method lookup.

## blocking-sleep

`time.sleep` (and similar) freezes every task sharing the asyncio event loop.

## blocking-socket

Sync socket IO (`recv*`, `send*`, `sendfile`), `select.select` on sockets or
pipe fds, blocking DNS (`getaddrinfo`, `gethostbyname*`, `gethostbyaddr`,
`getnameinfo`, `getfqdn`), `SSLContext.wrap_socket` / `SSLSocket` handshakes
and reads/writes, or sync `smtplib` / `imaplib` / `poplib` / `ftplib` clients
on the loop thread (0-arg `ftplib.FTP()` without a host stays clean).
The scanner recognizes non-blocking socket operations on local variables
and stable instance fields created with `socket()` or `socketpair()` and
immediately set to `setblocking(False)` or `settimeout(0)` in `__init__`.
Reassignment, mode changes, and aliases in the class invalidate this proof.
`FTP.mlsd()` returns a generator: `list(ftp.mlsd())` consumes it on the loop,
while `await asyncio.to_thread(list, ftp.mlsd())` consumes it on a worker. Passing a
literal non-IP hostname tuple (e.g. `("localhost", port)`) to non-blocking
`sock.sendto` / `connect` or `loop.sock_sendto` also reports because CPython
resolves it synchronously on the event loop.

## blocking-http

Sync HTTP, RPC, messaging, and cloud/AI/vector SDKs (`urllib`, `http.client`,
`requests`, sync `httpx` / `httpx2` / `urllib3`, `boto3` / `botocore`, `openai`,
`anthropic` / `AnthropicBedrock` / `AnthropicVertex`, `groq`, `ollama`,
`qdrant_client`, `elasticsearch`, `kafka`, `confluent_kafka`, sync `grpc`).

**Notes:**

- Consuming a synchronous `httpx` / `httpx2` or `requests` response iterator
  (`iter_bytes`, `iter_content`, `iter_lines`, etc.) yields a candidate with
  reason `possibly-buffered-response`: the response type alone cannot establish
  a network read. Sync requests and `Client.stream` are checked separately.
- Non-IO client methods do not report: `httpx.Client.build_request` /
  `httpx2.Client.build_request` only build a `Request` object,
  `httpx.Client.mount` / `httpx2.Client.mount` register transports,
  `httpx2.alias_httpx` / `httpx2.create_ssl_context` perform no network IO, and
  `requests.Session.mount` / `requests.Session.get_adapter` are
  adapter-registry lookups. Sync `httpx2.Client.{sse,websocket,query}`,
  module-level `httpx2.{query,websocket}`, and
  `httpx2.websockets.{connect_ws,WebSocketClient.connect,WebSocketSession.*}`
  report under `blocking-http`; `httpx2.AsyncClient` and
  `httpx2.websockets.{AsyncWebSocketClient,AsyncWebSocketSession,aconnect_ws}`
  stay clean.
- `openai` / `anthropic` (including Bedrock/Vertex) / `groq` `with_options` and
  `copy` return new clients — no request. `qdrant_client.models.*` and
  `ollama.Message` data models do not report. `grpc` credential constructors
  (`ssl_channel_credentials`, etc.) and `.future(...)` calls are not blocking RPCs.
- Sync `boto3` / `botocore` client/resource API calls, `Waiter.wait`, and
  `botocore.response.StreamingBody.{read, iter_lines, iter_chunks}` report under
  `blocking-http`. Meta helpers
  (`get_paginator`, `get_waiter`, `can_paginate`, `generate_presigned_url`,
  `generate_presigned_post`, `meta`) are not IO and stay clean. `aioboto3.*` /
  `aiobotocore.*` qualnames are classified as async counterparts (never findings).
  Sync `boto3-stubs.*` / `botocore-stubs.*` package roots normalize to `boto3` / `botocore`.
- `kafka-python` consumer local-state mutators (`pause`/`resume`/`seek`/
  `assignment`/`subscription`/`paused`/`metrics`/`bootstrap_connected`) and
  `confluent_kafka.Producer.produce` (local C buffer enqueue) do not report;
  `confluent_kafka` `Producer.flush` and `Consumer.{poll, consume}` report.

## blocking-subprocess

`subprocess.run` / `Popen.wait` / `Popen.communicate` / `os.system` /
`os.waitpid` wait on the event-loop thread (`subprocess.Popen(...)`
construction itself is not a finding).

**Notes:**

- `platform-probe` candidates: on Linux, CPython can run `file` on each `platform.architecture()` call (unless `executable` is falsy) or `uname` on a cold `platform.processor()` / `platform.platform()` call. Check the target OS and compare cold and warm requests.
- `os.waitpid` whose options argument resolves to `os.WNOHANG` /
  `posix.WNOHANG` (including `from os import WNOHANG` and flags inside a `|`
  mask, positional or `options=`) polls instead of waiting and stays clean.
  Every definition the name can resolve to must be the flag — a merged
  alternative binding (`else: F = 0`) — as well as unknown variables and bare
  integer literals, stays a finding.

## blocking-file

`open`, `io.BufferedReader` / `io.BufferedWriter` / `io.FileIO` (including
concrete stream `.flush()`), raw fd ops (`os.open` / `read` / `write` / `pread`
/ `pwrite` / `fsync` / `fdatasync`), path read/write/mutation
(`pathlib.Path.read_text` / `write_text` / `mkdir` / `unlink` / `rename` /
`replace` / `walk` / `touch`, `os.replace`), `configparser.ConfigParser.read`,
`hashlib.file_digest` (non-`BytesIO`), `logging.FileHandler` /
`logging.handlers.*FileHandler` (excluding `delay=True`), `importlib.resources`
`Traversable` reads, `importlib.metadata` disk scans (`distributions` /
`version` / `entry_points` / …; `importlib.import_module` is an
`import-cold-load` candidate), `shutil` file and archive helpers (`shutil.which`
is a `metadata` candidate), directory walks (`os.listdir` /
`pathlib.Path.iterdir` / `glob`), archives and compressed file streams
(`zipfile` / `tarfile` / `gzip` / `bz2` / `lzma`), TLS certificate loading
(`ssl.create_default_context`, `SSLContext.load_default_certs` /
`load_verify_locations` / `load_cert_chain`), `zoneinfo.ZoneInfo.from_file` /
`no_cache` (plus `zoneinfo.ZoneInfo` as a `tzdata-cold-load` candidate), and
blocking `input()` on the loop.

**Notes:**

- Abstract typing protocols (`typing.IO` / `BinaryIO` / `TextIO`) and `tempfile`
  constructors are never findings because callers may bind in-memory buffers or
  cheap handles.
- Cheap idempotent path ops are `cheap-path-op` candidates, not findings:
  `Path.mkdir(exist_ok=True)`, `os.makedirs(exist_ok=True)`,
  `Path.unlink(missing_ok=True)` (flag must be a literal `True`, keyword or its
  stdlib positional slot) and `Path.touch()`. Plain `mkdir` / `makedirs` /
  `unlink`, `rename` / `replace`, and `os.remove` / `os.unlink` stay findings.
- `open(p).read()` in one expression is one finding (the `open(...)` hop),
  like `with open(p) as f: f.read()`.
- Paths through a `functools.cache` / `functools.lru_cache` decorated helper
  carry `cache_miss_dependent` (the body runs only on a cache miss); blocking
  paths with `cache_miss_dependent` route to candidates
  (`reason: "cache-miss-dependent"`) rather than exit-1 findings.
  An attribute or subscript check alone does not imply caching. Outside
  module/global/nonlocal storage, the miss path must fill the same slot,
  including the tested key for membership checks. For a local assigned
  from `store.get_cache(key)`, an immediate `if value is not None: return value`
  counts as a hit check when the miss path calls `store.set_cache` on the same
  store and key. The write can be guarded by a successful fetch.
- Project class instantiation (`Cls(...)`, `@dataclass` `__post_init__`,
  `__new__`, inherited `__init__`, `super().__init__`, and `@classmethod`
  `cls(...)` factories), `@property` / `@functools.cached_property` getters,
  and `@functools.cache` / `@lru_cache` sync helpers are followed into their
  bodies; `await asyncio.to_thread(Cls, ...)` /
  `run_in_executor(None, Cls, ...)` cuts the constructor call as offloaded.
- In-memory buffers (`io.BytesIO` / `StringIO`, including locals bound to them)
  are not file IO: `open`/`Image.open` and `zipfile`/`tarfile`/`gzip`/`bz2`/`lzma`
  opened on those buffers stay clean for pure in-memory ops
  (`writestr`/`read`/`write` on compressed streams/`namelist`/…). Disk-touching
  methods on a buffer-backed archive (`ZipFile.write(path)`, `extractall`, `add`, …)
  still report.
- `open`/`ZipFile` plus later `read`/`write`/`writestr` on the same call-path
  prefix merge into one finding whose `sinkSites` entry and `why` locator point
  at the `open` hop while retaining both hops in `chain[]` (so `async-doctor why`
  matches either line); `SMTP(...).sendmail(...)` on one line likewise.
- `os.read` / `os.write` stay clean only on pipe/PTY fds proven non-blocking:
  names tuple-unpacked from `os.pipe2(..., os.O_NONBLOCK)` (flag may sit inside
  a `|` mask or come via `from os import O_NONBLOCK`), or `os.pipe()` /
  `pty.openpty()` fds after `os.set_blocking(fd, False)`. `os.set_blocking(fd, True)`, rebinding,
  aliasing (`alias = r` drops the proof on both names), proofs gained only
  inside a possibly-skipped suite (a `for`/`while`/`try` body or an `else`
  clause), branch paths where non-blocking was not proven, `os.open` fds, and
  non-pipe fds all keep the finding — regular files block regardless of
  `O_NONBLOCK`.
- `shutil.copyfileobj` between two proven in-memory buffers
  (`io.BytesIO` / `io.StringIO` values or locals bound to them, positional or
  `fsrc=` / `fdst=`) performs no disk IO and stays clean; a real file or
  unknown object on either side keeps the finding.

## blocking-lock

Threading locks, `queue.Queue`, `queue.SimpleQueue.get`, `threading.Thread.join`,
`Thread.start` (`thread-start-wait` candidate), `multiprocessing` (`Process.join`, `Pipe`
`Connection.{send*,recv*,poll(timeout>0)}`, `Queue`/`SimpleQueue`/`JoinableQueue`,
`Pool.{apply,map,starmap,join,__exit__}`), blocking `concurrent.futures.Future.result` /
`exception`, `Executor.{map,shutdown(wait=True),__exit__}`, `as_completed`, and `concurrent.futures.wait` on the loop.

- `with` on `threading.Lock` (also `_thread.LockType`), `RLock`, `Semaphore`, `BoundedSemaphore` or
  `Condition` yields a `short-lock` candidate, not proof of contention. This includes typed accessors
  (`with shared():`), not `with threading.Lock():`. Holding a lock across `await` risks deadlock.
  `RLock` allows same-thread reentry; `asyncio.Lock` only protects tasks on one loop.
- `lock.acquire(True, 0)`, `threading.Event.wait(0)`, `q.get(True, 0)`, `q.put(item, True, 0)` and
  equivalent `timeout=0` calls are polls, as are `blocking=False` (locks) and `block=False` (queues).
  `queue.SimpleQueue.put` never waits for space. Receivers and arguments are still analyzed.
- An unconditional `wait` with `ALL_COMPLETED` and no timeout proves completion for literal collections
  passed directly or assigned immediately before it; intervening code can remove or rebind a future.
  Futures yielded by `as_completed` are also complete.
- Off-loop guards include `threading.get_ident() != loop_thread_id` (also `hass.loop_thread_id`),
  `current_thread() is not main_thread()` and the complementary `else` of an on-loop test.
  Arbitrary `owner != get_ident()` comparisons do not prove off-loop execution.
- Completion guards require the actual `concurrent.futures.Future.done` and
  `result` / `exception` methods, including inherited methods, not custom
  same-name methods.
  They track the same name/attribute path in `if`/`elif`/`else`, short-circuit
  `and`/`or`, and ternaries, including `if not future.done(): return`.
  Explicit receiver replacement invalidates the proof; deferred functions
  cannot inherit it, and only shared proofs survive continuing branches.
- Future `result` and `exception` poll on literal nonpositive timeouts (signed numeric zero,
  negatives or `False`, positional or keyword, bound or unbound). Dynamic values remain unproven.
  Receiver and argument evaluation are still analyzed. Custom methods and asyncio Futures do not
  inherit the concurrent Future sink/exemption by name. Negative-timeout polling is specific to
  Futures; `Lock.acquire(timeout=-1)` can wait forever.
- Completion analysis is local and structural, not a general heap/alias or
  arbitrary-call mutation model. It does not establish completion from
  cross-coroutine channel/portal coordination. A concurrent Future is not
  directly awaitable; a reported wait does not establish a safe replacement.

## blocking-db

Sync SQL, document, and KV database drivers (`sqlite3`, `psycopg` / `psycopg2`,
`pymysql`, `pymongo`, sync `redis` / `RedisCluster`, sync `valkey`, sync
`sqlalchemy` / `sqlmodel`).

**Notes:**

- `sqlite3.Connection` defaults to `check_same_thread=True` and raises
  `ProgrammingError` when used from another thread. SQLAlchemy/SQLModel sync
  `Session` instances hold non-thread-safe identity-map and transaction state.
- `sqlite3.connect(":memory:")` / `uri=True` with `mode=memory` connections,
  cursors derived from them, and `for row in ...` iteration over those
  connections/cursors (`sqlite3.Cursor.__iter__`) stay clean; file-backed
  connections still report on `connect`, `execute`, `close`, and iteration.
  Sync `sqlalchemy.engine.Engine.dispose` and DDL calls
  (`MetaData.create_all` / `drop_all` / `reflect`, `Table.create` / `drop`) also report.
- `AsyncSession.run_sync` runs sync work on a greenlet in the event-loop thread
  — it is **not** a thread offload and is not treated as one.
- Pure helpers and handle getters do not report: `pymysql.err.*` /
  `pymysql.constants.*` / `pymysql.converters.*` / `escape_string` / `Binary`,
  `sqlalchemy` / `sqlmodel` identity-map mutators (`add`, `expunge`, `expire`),
  sync `redis` / `valkey` `Pipeline` / `ClusterPipeline` command buffering (only
  `.execute()` does IO), and `pymongo` database/collection handle getters
  (`get_database`, `get_collection`, `with_options`, `codec_options`,
  `read_preference`, `write_concern`, `read_concern`).

## blocking-cpu

**Candidate (`slow-kdf`)** — never fails the exit code by default.

Password hashing and key-derivation functions (`bcrypt.hashpw` / `checkpw`,
`argon2.PasswordHasher.hash` / `verify`, `hashlib.pbkdf2_hmac` / `scrypt`) are
tuned to burn tens to hundreds of milliseconds of CPU per call. Because cost
parameters vary by caller, they report strictly as candidates.

## unresolved-call

Use `--show-unresolved` to inspect dynamic calls. Trace `dynamic-callable` to
the assigned implementation and `dynamic-callback` to the argument supplied
by the caller. An unresolved target does not prove blocking IO.

## unresolved-import

Check the scan root and `--python`. Missing project imports appear with
`--show-unresolved`; missing third-party modules appear in `locationLessCandidates`.
Both indicate coverage gaps, even when `complete` is true.

## offload-has-async-twin

**Advice (`performance` category)** — never fails the exit code.

An offload boundary (`asyncio.to_thread`, `run_in_executor`,
`anyio.to_thread.run_sync`, `starlette.concurrency.run_in_threadpool`,
`asgiref.sync.sync_to_async`, `channels.db.database_sync_to_async`, inferred
wrappers) cuts a sync call whose unconditionally reached sinks all map to
same-package async symbols available in the scanned environment
(`httpx.AsyncClient` including module-level
`httpx.get`/`post`/`put`/`patch`/`delete`/`head`/`options`/`request`/`stream`,
`httpx2.AsyncClient` including module-level
`httpx2.get`/`post`/`put`/`patch`/`delete`/`head`/`options`/`query`/`request`/`stream`/`websocket`
and `httpx2.websockets.AsyncWebSocketClient` / `AsyncWebSocketSession`,
`redis.asyncio` including `RedisCluster` and distributed locks,
`valkey.asyncio.Valkey`, `openai.AsyncOpenAI`, `openai.AsyncAzureOpenAI`,
`anthropic.AsyncAnthropic` / `AsyncAnthropicBedrock` / `AsyncAnthropicVertex`,
`groq.AsyncGroq`, `ollama.AsyncClient`, `qdrant_client.AsyncQdrantClient`,
`elasticsearch.AsyncElasticsearch` needing `aiohttp`,
`psycopg.AsyncConnection`, `grpc.aio`, and `sqlalchemy.ext.asyncio.AsyncSession` /
`AsyncEngine` or `sqlmodel.ext.asyncio.session.AsyncSession` when `greenlet`
plus an async SQL driver such as `asyncpg`, `psycopg`, `aiosqlite`, `aiomysql`,
or `asyncmy` are installed). The twin and its `needs` / `any_needs` must resolve
in the scanned venv. The offload site's own try/if/loop conditions do not
suppress advice. Skipped when the offloaded function is also called from
sync-only code in the analyzed graph, or when any reached sink is excluded
(`pymongo`, `requests`, `boto3`, `sqlite3`, `confluent_kafka`, file IO,
subprocess, CPU/KDF work).

**Evidence:** this is same-package symbol and dependency availability, not a
recommendation to replace an already-cut offload. The `performance` category
is retained for compatibility; the scan measures no performance benefit and
does not establish migration suitability, equivalent cancellation, or matching
resource lifetimes.

**Notes:**

- Decorator offloads count as boundaries too: a function decorated with
  `@sync_to_async` / `@database_sync_to_async` (bare or called form), or with
  a project decorator whose returned nested def passes the wrapped callable
  into an offload primitive / inferred wrapper, runs its body on a worker —
  calls to it never reach its body on the caller's loop. Unknown or
  non-offloading decorators stay transparent.
- Named nested function bodies, like lambda bodies, are analyzed relative to
  their own execution: guards surrounding the definition do not make the
  body's sinks conditional. Conditions inside the body still apply, and
  statically dead definitions stay excluded.
- A wrapper that offloads a local closure capturing an enclosing callable
  parameter is not necessarily inferred as an offload wrapper. Missing advice
  on that shape does not prove there is no async alternative.

## nested-event-loop

Calling `asyncio.run`, `asyncio.Runner.run`, `loop.run_until_complete` /
`run_forever`, `anyio.run`, or `trio.run` from async code without an offload
raises `RuntimeError` at runtime (loop already running). Behind an offload
boundary this is not reported.

Sites under a proven “no running loop” guard are dropped entirely:
`if loop is None`, early-return `if loop is not None: return` (rest of the
function), `except RuntimeError` when the `try` only probes asyncio with
`get_running_loop()` or `get_event_loop()`,
`not loop.is_running()`, and similar helpers. Other conditional nested-loop
sites stay findings (with normal branch conditions).

## offload-coroutine

An offload target resolves to a coroutine function (`async def` without
`yield`). Offload APIs expect a sync callable; passing a coroutine function
only builds a coroutine object rather than executing its body on the worker.
Async-generator functions are excluded: calling one creates an async iterator,
whose body executes during later async iteration, not during the offload.

## sync-with-async-cm

A synchronous `with` statement enters an async-only context manager
(`httpx.AsyncClient`, `httpx2.AsyncClient` and its `stream`/`sse`/`websocket`
context managers, `httpx2.websockets.AsyncWebSocketClient.connect` /
`AsyncWebSocketSession` / `aconnect_ws`, `aiohttp.ClientSession`, `asyncio.Lock` / `Semaphore` /
`Condition` / `TaskGroup` / `timeout`, `anyio.Lock` / `Semaphore` /
`Condition` / `CapacityLimiter` / `create_task_group`,
`sqlalchemy.ext.asyncio.AsyncSession` / `AsyncEngine.begin`,
`aioboto3.Session.client`, `redis.asyncio.Redis.pipeline`, or a class that
defines or inherits awaitable `__aenter__` and `__aexit__` without `__enter__`
across a resolved base chain). Unknown class decorators and custom metaclasses
can change the protocol, so the scanner skips those proofs. Entering an async-only context
manager with sync `with` raises `TypeError` at runtime. Sync anyio timeouts
(`fail_after`, `move_on_after`) are not flagged — they expose `__enter__` and
`with` is correct.

**Local correction:** where async syntax is legal, `async with ...:` selects
the supported context protocol on the same object (split compound `with a, b:`
statements so sync context managers stay in `with`). This is not permission to
change a containing function's API.

## sync-for-async-iterable

A synchronous `for` loop or sync comprehension iterates over an async-only
iterable (`async def` generator call, known async stream such as
`httpx.Response.aiter_*`, `httpx2.Response.aiter_*`, `redis.asyncio.Redis.scan_iter`,
`redis.asyncio.PubSub.listen`, `aiohttp.StreamReader`, `asyncpg.Connection.cursor`,
`AsyncResult`, or a class defining or inheriting `__aiter__` without `__iter__`
or `__getitem__` across a resolved base chain). For project classes, the scanner
recognizes an async-generator `__aiter__` or a synchronous `__aiter__` returning
the receiver with an awaitable `__anext__`. Sync iteration raises `TypeError` at runtime.
Coroutine objects instead report `unawaited-coroutine`; a coroutine object is
not its result and implements neither iteration protocol.

**Local correction:** where async syntax is legal, `async for x in ...:` (or
`[x async for x in ...]`) selects the supported iteration protocol on the same
object. This is not permission to change a containing function's API.

## eager-offload-call

An offload helper (`asyncio.to_thread`, `loop.run_in_executor`,
`anyio.to_thread.run_sync`, `run_in_threadpool`, `sync_to_async`) receives a
call expression `fn(...)` in its callable slot (excluding `functools.partial`)
whose return value is provably not callable (`None`, literal/builtin scalar or
collection, coroutine/generator, or non-callable project class). Python
evaluates `fn(...)` eagerly on the event loop before the offload helper is
entered and then raises `TypeError` on the worker thread. Reported alongside
`blocking-*` findings when the eagerly evaluated inner call also blocks, since
it causes both an event-loop stall and a runtime `TypeError`.

## unawaited-coroutine

A proven coroutine object is discarded by a bare call statement, tested for
boolean truthiness (`if`/`elif`/`while`/`not`/`bool()`/`assert`/ternary/filter),
or used directly in `in`/`not in` membership or as the iterable/context manager
of a sync or async loop, comprehension, or `with` statement. Bare calls and
truthiness checks never execute the body (coroutines are always truthy and emit
`RuntimeWarning: coroutine '...' was never awaited`); membership and protocol
uses raise `TypeError`. `async for` and `async with` do not implicitly await a
coroutine to obtain its result. An `async def` implementation that returns an
`AsyncIterator` without yielding still creates a coroutine. Boolean checks
only inspect operands before and including a proven short circuit.
Excludes walrus bindings, `is None`
checks, async generators (`yield`), `@asynccontextmanager`, and custom
decorators that may alter call semantics.

## dangling-task

**Advice (correctness)** — never fails the exit code.

A bare `asyncio.create_task(...)`, `loop.create_task(...)`, or
`asyncio.ensure_future(...)` expression statement—or a local assignment whose
variable is never read anywhere in the function—discards the returned `Task`.
Because the event loop only holds weak references to scheduled tasks, an
unreferenced task may be garbage-collected mid-execution and any unhandled
exception goes unobserved. Read/awaited/returned/retained tasks and
`asyncio.TaskGroup.create_task` calls are not reported.

## ephemeral-async-client

**Advice (performance)** — never fails the exit code.

`httpx.AsyncClient(...)`, `httpx2.AsyncClient(...)`, `aiohttp.ClientSession(...)`, `openai.AsyncOpenAI(...)`, or `anthropic.AsyncAnthropic(...)` is constructed and closed (`async with` or local `.aclose()` / `.close()`) per `Route` invocation or inside a loop, discarding connection pools and repeating DNS + TLS handshakes on every call. Lifespan entries, one-shot non-route scripts without loops, lazy singletons, and custom `transport=` / `mounts=` / `app=` / `connector=` / `connector_owner=` / `http_client=` wrappers are excluded.

## shared-async-session

**Advice (correctness)** — never fails the exit code.

A single stateful async database session or connection
(`sqlalchemy.ext.asyncio.AsyncSession` / `AsyncConnection`,
`sqlmodel.ext.asyncio.session.AsyncSession`, `asyncpg.Connection`,
`psycopg.AsyncConnection` / `AsyncCursor`) is shared across multiple concurrent
tasks in `asyncio.gather(...)` or `asyncio.TaskGroup` /
`anyio.create_task_group()`. Concurrent operations on one stateful session or
connection are not safe and fail with `InvalidRequestError` or protocol errors.
Concurrency-safe factories and pools (`AsyncEngine`, `async_sessionmaker`,
`asyncpg.Pool`, `AsyncConnectionPool`) and distinct per-task sessions are not
reported.

## offload-stateful-session

**Advice (correctness)** — never fails the exit code.

A bound method of a stateful synchronous database handle
(`sqlalchemy.orm.Session`, `sqlmodel.Session`, `sqlite3.Connection`, or
`sqlite3.Cursor`) is passed to an offload boundary—directly (`asyncio.to_thread(session.execute, ...)`)
or inside a capturing `lambda` (`asyncio.to_thread(lambda: session.execute(...).scalar_one())`).
Sync `Session` objects hold non-thread-safe identity-map and transaction state,
and `sqlite3` handles enforce `check_same_thread=True` by default
(`ProgrammingError` across pool threads). Offloading a self-contained sync
function or thread-safe `Engine` / `scoped_session` is not reported.

## useless-local-async-lock

**Advice (correctness)** — never fails the exit code.

`asyncio.Lock()`, `asyncio.Semaphore(...)`, `asyncio.BoundedSemaphore(...)`, or
`anyio.Lock()` / `Semaphore(...)` / `CapacityLimiter(...)` is freshly constructed
inside an `async def` and entered via `async with` without escaping to any
nested closure, task argument, attribute, return value, or global/module binding.
Every call allocates a private lock instance that no other coroutine can see, so
mutual exclusion or concurrency limiting is a no-op.

## swallowed-cancelled-error

**Withdrawn** (no longer emitted; not in `async-doctor explain`).

This advice rule shipped through 0.1.5 and was removed in 0.1.6 because common
`except CancelledError` / bare-`except` patterns produced too much noise for a
zero-FP product. Scans no longer seed or report it. `# async-doctor:
ignore[swallowed-cancelled-error]: …` comments become unused suppressions and
fail the run until removed. Revisit only with a precision design that meets the
false-positive bar.
