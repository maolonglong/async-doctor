# Architecture & Design

`async-doctor` is a zero-config Rust static analyzer that proves whether synchronous or blocking IO (and async protocol misuse) is reachable from Python `async def` entry points.

## Workspace & Dependency Boundaries

Four workspace crates enforce a strict directed acyclic dependency graph, verified automatically by [`crates/async_doctor/tests/repo_invariants.rs`](crates/async_doctor/tests/repo_invariants.rs):

```text
async_doctor (CLI binary, formatting, --changed, inline suppressions)
  ├── async_doctor_ty (ty/ruff/salsa adapter, extraction, third-party follow, caches)
  │     ├── async_doctor_rules (builtin sink table, async-twin catalog, rule metadata)
  │     │     └── async_doctor_core
  │     └── async_doctor_core (typed call graph, propagation, grading, report schema)
  ├── async_doctor_rules
  └── async_doctor_core
```

- **`async_doctor_core`**: Pure domain logic with zero parser/type-checker dependencies. Owns `ProjectFacts`, `FunctionFact`, `CallEdge`, `CalleeRef`, `AntiPatternSite`, `RuleId`, graph propagation, grading, and `Report` serialization.
- **`async_doctor_rules`**: Pure data and lookup tables (`BuiltinSinkTable`, async twin recommendations, `RuleId`-derived rule constants). Depends only on `async_doctor_core`.
- **`async_doctor_ty`**: The only crate allowed to depend on Astral's `ty_*`, `ruff_*`, and `salsa` crates (all pinned to one exact `=` version in the workspace `Cargo.toml`). Owns Python environment/venv discovery, two-pass AST/type extraction, bounded third-party `site-packages` following, memory budgeting, and on-disk caches. Exposes [`scan`](crates/async_doctor_ty/src/scan.rs) and [`ScanOptions`](crates/async_doctor_ty/src/scan.rs) as the primary library entry point.
- **`async_doctor`**: Thin CLI front-end (`clap`), output renderers (human, JSON, SARIF, GitHub annotations), git-diff scoping (`--changed`), inline suppression lexer (`# async-doctor: ignore[rule]: <reason>`), and `cache` / `explain` subcommands.

## End-to-End Analysis Pipeline

1. **Environment & File Discovery**: Resolve the Python environment (explicit `--python`, `.venv`/`venv`, PDM/Poetry/Pipenv, editable `.pth`/finder hooks) and collect first-party `.py`/`.pyi` files.
2. **Whole-Scan Cache Probe**: Compute an input fingerprint over all discovered first-party files, interpreter/site-packages layout, and analysis options. On a hit, return the cached `Report` directly.
3. **Pass 1 (Function Discovery)**: Parse first-party files in parallel (using `ruff_python_parser` directly for plain UTF-8 sources to avoid Salsa lock contention, falling back to Salsa for BOM/coding-cookie/invalid files) to build the global `FunctionFact` table, `def_map`, `qual_map`, and `@property` indexes.
4. **Pass 2 (Wave-Bounded Semantic Extraction)**: Walk each first-party AST with `ty_python_semantic::SemanticModel` inside `CallCollector` to resolve call targets, constructors/MRO, dunders (`__enter__`, `__exit__`, `__iter__`), offload boundaries (`asyncio.to_thread`, `run_in_executor`, `anyio.to_thread.run_sync`), guards (`isinstance`, `Future.done()`, non-blocking sockets/fds, `:memory:` SQLite, in-memory buffers/archives), and async anti-pattern sites.
5. **Bounded Third-Party Following**: Follow unresolved external callees into installed `site-packages` and outside-root editable packages up to a fixed per-scan budget, grouping functions per file and caching extracted package summaries on disk.
6. **Propagation & Grading (`async_doctor_core::analyze_owned`)**: Traverse `ProjectFacts` from proven async entry points (`Route`, `Task`, `Lifecycle`, `AsyncDef`), propagate parameter literals/callables and execution conditions (`Unconditional`, `AsyncBranch`, `Loop`, `CacheMissDependent`, `NoRunningLoopGuard`), cut proven offload wrappers, and partition results into `findings`, `candidates`, and `advice`.
7. **Post-Processing (`async_doctor`)**: Rewrite `--why` command hints, apply inline `# async-doctor: ignore[rule]: <reason>` suppressions, filter by `--changed` if requested, and emit the selected output format.

## Typed Cross-Crate Domain Model

Cross-crate communication uses typed Rust enums instead of delimiter-encoded strings:

- **`RuleId`** ([`crates/async_doctor_core/src/rule.rs`](crates/async_doctor_core/src/rule.rs)): Single canonical enum of all diagnostic, candidate, and advice rules, with `as_str`, `parse`, `Display`, and severity weights. `async_doctor_rules::RULE_*` constants derive directly from `RuleId::as_str()`.
- **`CalleeRef` & `AntiPatternSite`** ([`crates/async_doctor_core/src/graph.rs`](crates/async_doctor_core/src/graph.rs)): Call edges carry explicit `Project(FunctionId)`, `External { qualname }`, `Offload(OffloadKind)`, `ParamInvoke { index }`, `Unresolved { reason }`, or `AntiPattern(AntiPatternSite)` variants (covering `EagerOffloadCall`, `EphemeralAsyncClient`, `SharedAsyncSession`, `OffloadStatefulSession`, `UselessLocalAsyncLock`, `UnawaitedCoroutine`, `DanglingTask`, and protocol misuses).
- **`CallCollector` State Partitioning** ([`crates/async_doctor_ty/src/extract/collector/state.rs`](crates/async_doctor_ty/src/extract/collector/state.rs)): Collector state is split into `CollectorProjectIndex` (read-only pass-1 tables), `CollectorOutputs` (mutable per-file output buffers), `SemanticMemo` (per-file type/def caches), `ControlDepths` (copyable guard/branch nesting), `InheritedBindings` (module-visible bindings cloned per `def`), `FnLocalState` (swapped atomically at every `def` boundary), and explicit `CallEdgeDraft` values passed to `push_edge`.

## Memory Management & Salsa Lifecycle

Large Python monorepos can cause Salsa's memo tables to retain ASTs and inferred types across thousands of files. `async_doctor_ty` bounds peak RSS through:

- **Wave-based Pass 2 & follow execution**: Files execute in bounded parallel waves; when `current_rss_bytes()` (measured via `/proc/self/status` `VmRSS:` on Linux and Mach `task_info(..., MACH_TASK_BASIC_INFO, ...)` on macOS, with a fixed wave-count ceiling fallback on other targets) crosses the soft limit (`ASYNC_DOCTOR_RSS_LIMIT_MB`), the database resets between waves and invokes the allocator purge hook (`jemalloc` dirty-page purge on supported targets).
- **Parsed-module clearing**: Individual parsed modules are cleared as soon as extraction finishes for a file.

## Caching & Cold/Warm Parity

Two complementary caches live under the platform cache root (`XDG_CACHE_HOME` / `HOME/.cache` on Unix, `LOCALAPPDATA` / `USERPROFILE` on Windows):

- **Whole-scan report cache** (`crates/async_doctor_ty/src/scan_cache.rs`): Keyed by a fingerprint of first-party file contents, environment layout, and options.
- **Per-package follow cache** (`crates/async_doctor_ty/src/cache.rs`): Stores typed `CachedEdge` records (directly serializing `CachedCallee`, `CallKind`, `ConditionTag`, `LiteralArg`, `ParamGuard`, `OffloadKind`, and `AntiPatternSite`) plus synthetic helper functions, keyed by package identity/content fingerprint, `TOOL_VERSION`, and `CACHE_SCHEMA_VERSION`.

Both caches enforce strict **cold/warm byte-identical JSON parity**. Any change to extraction semantics or cached edge structure must bump `CACHE_SCHEMA_VERSION` in `crates/async_doctor_ty/src/cache.rs`.

## Core Invariants

- **Prove-only findings**: Emit a finding (non-zero exit code) only when blocking IO or an async protocol error is proven; route uncertain sinks to `candidates` and non-blocking anti-patterns to `advice`.
- **Evidence-bounded repairs**: Emit `fix.hint` only for same-object local protocol rewrites (`sync-with-async-cm`, `sync-for-async-iterable`) inside already-async functions; keep `fix.hint` empty everywhere else.
- **Zero-config & executable guardrails**: No config file flag; `cargo nextest`, `cargo clippy -- -D warnings`, `cargo doc` (`RUSTDOCFLAGS="-D warnings"`), `cargo deny`, and `repo_invariants.rs` (800-line file ceiling, dependency boundaries, exact `ty_*/ruff_*` pin alignment, toolchain parity, and Markdown link integrity) run in CI.
