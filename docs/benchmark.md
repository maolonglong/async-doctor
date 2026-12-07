# Public benchmark

Cold/warm timings for `async-doctor` on pinned public asyncio corpora.
Numbers from this VM (Linux 6.12 x86_64, **4** cores, **15 GiB** RAM, release
binary, isolated `XDG_CACHE_HOME` per corpus, `VIRTUAL_ENV` pointed at each
clone’s `.venv`). Peak RSS for large corpora is sampled from `/proc/<pid>/status`
`VmHWM` during the scan; small corpora use the bench harness
`RUSAGE_CHILDREN` delta.

## Targets (calibrate against)

| Scenario | Target |
| --- | --- |
| ~1000 project files, first run with site-packages | under 10s |
| Second run (deps / whole-scan cached) | under 2s |
| `--changed` small diff | ~1s |

Public corpora used for calibration: full-stack-fastapi-template, open-webui,
litellm, langgraph, home-assistant core, plus small fixtures per rule/pattern.
Measured numbers below are the current baseline; regress carefully against both
targets and these tables.

## Results

| Corpus | Commit | Scan | Files | Findings | Candidates | Cold | Warm | Peak RSS | Identical |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| litellm | `5029d027a1b6` | `litellm/` | 3009 | 5227 | 7421 | 8.40s | 0.38s | 1.11 GiB | yes |
| open-webui | `f7ac7ee10962` | `backend/` | 290 | 33 | 31 | 4.55s | 0.09s | 1.00 GiB | yes |
| httpx | `b5addb64f016` | `httpx/` | 23 | 0 | 0 | 0.11s | 0.01s | 101 MiB | yes |
| starlette | `2745bbc5afa2` | `starlette/` | 36 | 2 | 0 | 0.11s | 0.01s | 108 MiB | yes |
| fastapi | `79cab5bed28b` | `fastapi/` | 52 | 0 | 3 | 0.54s | 0.01s | 182 MiB | yes |

### litellm history (parallel pass-2 + whole-scan warm)

| | Cold | Warm | Peak RSS | Findings | Candidates | Cold==Warm |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| **Before** (`f6f249e`) | 41.1s | 44.9s | 2.11 GiB | 4491 | 739 | yes |
| **Parallel pass-2** (`c503648`) | 15.3s | 0.14s | 2.13 GiB | 4915 | 352 | yes |
| **Recall + AST clear + waves** (current) | 8.40s | 0.38s | 1.11 GiB | 5227 | 7421 | yes |

Warm ≪ cold via the whole-scan report cache (content-hash keyed; skipped on
single-file targets). Default pass-2 caps workers at 16 (`ASYNC_DOCTOR_THREADS`
override), merges each 500-file batch before checking RSS,
clears `ParsedModule` ASTs after per-file visits and at wave-level 200-file
intervals, rolls coordinated Salsa waves at 2,500 files or 1,400 MiB process
RSS (`ASYNC_DOCTOR_RSS_LIMIT_MB` override; `0` disables the RSS trigger), drops
the completed wave's shared `Arc<Zalsa>` to refcount 0, and purges jemalloc
arenas (`arena.4096.purge`/`decay`) before starting the next wave (see
[notes/2026-11-salsa-fresh-empty-rss.md](notes/2026-11-salsa-fresh-empty-rss.md)).
Set `ASYNC_DOCTOR_PASS2_BATCH=N` or `locality` to override wave sizing with
serial batched resets.

### Where warm time went (package-cache-only warm)

`ASYNC_DOCTOR_TIMING=1` on litellm with only the package cache (before the
whole-scan report cache):

| Phase | Cold | Warm (package cache only) |
| --- | ---: | ---: |
| discovery | ~0.03s | ~0.03s |
| extract (ty + follow) | ~41s | ~44s |
| analyze | ~0.8s | ~0.8s |

Warm was not faster: the package cache only skips third-party re-parse;
first-party `SemanticModel` work dominated. After the whole-scan report cache,
warm is discovery + fingerprint + scan-cache load (~50 ms) plus JSON emit.

- **async-doctor:** `0.1.3` (`CACHE_SCHEMA_VERSION` **v22**, stripped release binary ~28.1 MiB on macOS arm64)
- **jemalloc:** non-MSVC builds link `tikv-jemallocator`; building the Python
  sdist/wheel that vendors the native binary needs a working `make` (jemalloc's
  autotools build).
- **Host:** Linux 6.12 x86_64 / macOS arm64 (multi-core for parallel numbers)
- **Measured:** wall clock via `time.perf_counter`; peak RSS via
  `resource.getrusage(RUSAGE_CHILDREN).ru_maxrss` (Linux KiB; macOS bytes scaled to KiB)
  for harness runs, or `/proc/<pid>/status` `VmHWM` for large monorepo samples
- **Cold:** empty first-party caches (package cache may be warm). **Warm:** same cache dir reused.
- **Identical:** `cmp -s` of cold vs warm `--format json` output (printed by
  `./bench/run.sh`).
- Pins and install commands: [`bench/repos.toml`](../bench/repos.toml)

Libraries such as httpx are already async, so zero findings is expected;
starlette surfaces two `concurrent.futures.Future.result()` calls inside
`testclient.py`; litellm exercises site-packages follow and third-party rules
under a real uv venv.

### Large monorepo memory (2 Nov 2026)

Default path (no `ASYNC_DOCTOR_PASS2_BATCH`) with `ParsedModule::clear` and
coordinated 1,000-file Pass-2 waves:

- **`litellm/` package subdirectory** (`5029d027a1b6`, harness walk **3009**
  `.py` files, with venv): **8.40 s** cold / **0.38 s** warm at **1.11 GiB**
  peak RSS (down from **2.30 GiB** before AST clearing and wave releases),
  **5227** findings / **7421** candidates, cold==warm.
- **`open-webui/` backend subdirectory** (`f7ac7ee10962`, harness walk **290**
  `.py` files, with venv): **4.55 s** cold / **0.09 s** warm at **1.00 GiB**
  peak RSS (down from **1.54 GiB**), **33** findings / **31** candidates,
  cold==warm.
- **`home-assistant/core`** (tip `586a6633`, walk **20,337** `.py` files, with
  venv): completes in **~38 s** cold (on `56e3fcf` the same corpus was
  OOM-killed above 8 GiB under uncoordinated per-worker Salsa rebuilds),
  reporting 5 findings. Prefer a package subdirectory when scanning monorepos
  if memory is tight.

### Audit remediation delta (11 Nov 2026, macOS arm64)

Same-host comparison before (`40bd0ba`) vs after audit remediation + v21 cache schema:

| Corpus | Cold (before → after) | Warm | Peak RSS | Findings (before → after) | Candidates | Identical |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `litellm/` | 11.27s → **10.12s** | 0.21s | 1.62 GiB | 3874 → **4524** (+650, 0 lost) | 7466 → 7614 | yes |
| `backend/` (`open-webui`) | 0.78s → **0.77s** | 0.01s | 326 MiB | 25 → **25** | 32 → 32 | yes |
| `httpx/` | 0.13s → **0.12s** | 0.01s | 97 → **89 MiB** | 0 → **0** | 0 → 0 | yes |
| `starlette/` | 0.13s → **0.16s** | 0.01s | 105 MiB | 2 → **2** | 0 → 0 | yes |
| `fastapi/` | 0.60s → **0.70s** | 0.01s | 178 MiB | 0 → **0** | 3 → 3 | yes |

All +650 newly recalled `litellm` findings trace to bound higher-order credential callbacks (`self._get_or_set_cached_credentials(..., lambda: ...)`) calling synchronous `boto3`/`botocore` STS, file `read()`, `httpx.Client`, and `Future.result()` sinks across 19 sink sites, with zero lost baseline `(entry, sink)` sites across all five corpora.

### Execution-semantics audit (14 Nov 2026, Linux arm64)

Compared release binaries from `37b664c` and the execution-semantics changes on
the three smaller pinned corpora above, using the manifest's editable installs
with Python 3.11 and isolated caches. Findings stayed HTTPX **0 → 0**,
Starlette **2 → 2**, and FastAPI **0 → 0**. Candidates and advice were unchanged;
each corpus retained one location-less missing-import candidate for uninstalled
optional modules. All reports were complete and untruncated, and candidate
cold/warm JSON was byte-identical. The full `BENCH_STRICT=1` runner passed for
this subset; this does not establish optional-dependency completeness.

Twelve existing execution-related fixture groups had no diagnostic changes.
The new `python_execution` fixture changed from **6 → 38** findings: 30 newly
followed blocking paths, two newly detected coroutine protocol errors, and
three incorrect protocol-rewrite diagnoses replaced by `unawaited-coroutine`.
No other findings, candidate, or advice payloads changed. See the
[completed plan](plans/completed/2026-11-14-python-execution-semantics.md).
This was a correctness audit, not a performance comparison; the historical
timing tables are unchanged. Large `litellm` / `open-webui` audits were not run.

### Pass-2 scheduling on macOS

Release builds of `3bb570b` and the windowed scheduler ran on an 18-core
Apple M5 Pro with 48 GiB RAM. Each value is the median of three sequential
cold scans per build with the run order reversed in the middle round. Each
cold scan used a fresh `XDG_CACHE_HOME`, the same corpus venv, and the default
worker and RSS limits. The OS file cache was left in place. macOS `/usr/bin/time -l`
measured wall time, cumulative user plus system CPU time, and peak process RSS.
File counts are from the JSON reports.

| Corpus | Files | Wall time (s), before → after | CPU time (s), before → after | Peak RSS (GiB), before → after |
| --- | ---: | ---: | ---: | ---: |
| Internal monorepo | 4,615 | 12.58 → 12.36 | 95.69 → 89.73 | 2.81 → 2.38 |
| LiteLLM | 2,399 | 3.48 → 3.91 | 28.11 → 28.15 | 1.50 → 1.41 |
| Open WebUI | 290 | 1.83 → 1.56 | 7.76 → 7.57 | 1.15 → 1.15 |

The new schedule cut median peak RSS by 15% on the monorepo. On LiteLLM
it saved 6% peak RSS and added 0.43 s of wall time. Open WebUI fits in a
single batch and showed little change in peak RSS. The three corpora above
and the pinned HTTPX, Starlette, and FastAPI corpora produced byte-identical
JSON across builds and on a subsequent whole-scan cache hit. All six reports
were complete and untruncated. On the two larger corpora, eight-worker runs
also matched the baseline both with the RSS trigger forced at every batch
and with the trigger disabled.

## Reproduce

```bash
cargo build -p async_doctor --release
./bench/run.sh
```

Requires `git`, `uv`, and a release `async-doctor` binary
(`ASYNC_DOCTOR_BIN=…` to override). Clones land under `bench/.repos/`
(gitignored) and are never committed.

Optional:

```bash
BENCH_ONLY=httpx,fastapi ./bench/run.sh   # subset
BENCH_FORCE_INSTALL=1 ./bench/run.sh      # re-run uv installs
BENCH_STRICT=1 ./bench/run.sh             # fail closed on validation/parity
ASYNC_DOCTOR_TIMING=1 …                  # phase spans on stderr
ASYNC_DOCTOR_THREADS=N …                 # override Pass-2/follow thread cap (default <=16)
ASYNC_DOCTOR_RSS_LIMIT_MB=N …            # Pass-2 RSS wave roll threshold in MiB (default 1400, 0=off)
ASYNC_DOCTOR_PASS2_BATCH=N|locality      # lower peak RSS (slower cold)
```

All modes reject empty, malformed, or non-report output rather than counting it
as zero diagnostics. Strict mode additionally re-runs dependency preparation
instead of trusting an install stamp, requires scan exit 0/1, a schema-2 report
envelope with `complete=true`, empty `skipped`, zero omitted diagnostic counts,
and byte-identical cold/warm output. An empty corpus selection fails too.
Envelope checks are not full JSON-schema or dependency-health validation.

For release corpus comparisons, `scripts/audit_compare.py run ... --strict`
or `diff <baseline-dir> <candidate-dir> --strict` also rejects missing reports
in either direction, duplicate labels/IDs, and changes to findings, candidates,
location-less candidates, or advice (including same-ID payload changes).
Array order alone is ignored. `run` checks process status, missing scans and
explicit venv directories, empty jobs, and stale reports; `diff` checks an
existing `.exit` sidecar but cannot recover an unrecorded process status.
Normal mode keeps manual comparison permissive for intentional differences.
Review those differences and update the baseline explicitly; strict mode has
no approval manifest. Script regressions run with
`python3 -m unittest discover -s scripts/tests -v`.
