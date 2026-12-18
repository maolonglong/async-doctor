# async-doctor

**Your agent blocks the event loop. This catches it.**

Zero-config static analysis for Python: finds sync/blocking IO reachable from
`async def` code, and reports evidence an agent can act on. Inspired by
[react-doctor](https://github.com/millionco/react-doctor) (static-only: no
runtime probing, no autofix, no Trio-only or gevent/eventlet modelling).

## Install

```bash
uvx async-doctor .
pipx run async-doctor .
pip install async-doctor && async-doctor .

# From this repo (wheel):
maturin build --release
uvx --from ./target/wheels/async_doctor-*.whl async-doctor --version

# From source (Rust toolchain required):
cargo install --git https://github.com/maolonglong/async-doctor async_doctor
```

Activate the project venv (or set `VIRTUAL_ENV`) before scanning so third-party
imports resolve. `async-doctor` reports the interpreter it used and flags
coverage gaps even when the scan finds no problems. JSON scans and `why`
print this summary on stderr so filtering stdout keeps it visible.

In an interactive terminal, text scans and `why` show a temporary status line
on stderr after 200 ms. File counts track call resolution only. The final
text report puts the first `why` command next to its finding and the numeric
score in the footer. `--no-color` disables progress and styling. Pipes, CI,
recognized coding agents, `--score` and structured formats never show progress.

## Quick start

```bash
async-doctor .
async-doctor src/api.py src/db.py
async-doctor --python /path/to/.venv .
async-doctor --score .
async-doctor --json .
async-doctor --format markdown . >> "$GITHUB_STEP_SUMMARY"
async-doctor --format sarif . > async-doctor.sarif

async-doctor explain blocking-sleep --json
async-doctor why app.py:12 --path .
async-doctor why app.py:12 helpers.py:8 --context --path .
async-doctor playbook
async-doctor install-skill --path .

# CI / pre-commit / agent loops (full analysis; filtered reporting):
async-doctor --changed .
async-doctor --changed=origin/main .
async-doctor --staged .
async-doctor --write-baseline baseline.json .
async-doctor --baseline baseline.json .
```

`--staged` filters by index lines but analyzes the working tree. When a scan
is needed, stage or stash unstaged edits to tracked Python files, stubs,
configuration, and ignore rules that affect the scan, or the command exits 2.
Untracked files remain visible to the analyzer. For independent projects,
run separate commands if diagnostic IDs or paths collide, or if you need SARIF.

Every finding includes an evidence chain (`file:line` per hop), a stable rule
id, a `docsAnchor` into [docs/rules.md](docs/rules.md), and a runnable `why`
command. Diagnosis does not require a prescribed repair: `fix` always retains
its stable `fixGroupId`, while an empty `fix.hint` means **no recommended edit**,
not a clean result. Only sync use of a proven async-only context or iteration
protocol inside an already-async function may receive a local correction on
the same object; this is not permission to convert a containing API or a claim
of a globally optimal repair. No config file — flags and inline comments only.

```python
time.sleep(1)  # async-doctor: ignore[blocking-sleep]: brief sync boundary in CLI wrapper
```

By default `1` means findings or unused suppressions, `2` means a tool error,
and `0` means neither. A skipped or incomplete scan can still exit `0`.
Check `scope.status` and `complete` in the [JSON report](docs/json-contract.md)
before drawing conclusions. Candidates and advice never affect the exit code.

By default, entries under `tests/` / `docs/` / `examples/` / `scripts/` /
hidden dirs are skipped (`--include-non-production` to include).
Use `--show-unresolved` to inspect unresolved dynamic calls and project
imports. Check `environment.unresolvedThirdParty` for missing dependencies
even when `complete` is true.

## What it detects

- Sync/blocking IO reachable from `async def` (sleep, socket, file, subprocess,
  locks, smtplib/ftplib, zip/tar, glob/pathlib walks, `input`, futures waits)
  with prove-only conditions and entry labels
- Site-packages follow down to stdlib sinks; third-party hops marked in JSON
- Third-party rules: `requests`, sync `httpx`, redis, SQLAlchemy, psycopg,
  boto3 client/resource calls, sync OpenAI/Anthropic, and more — async twins
  never fire as findings
- Higher-order / offload: `asyncio.to_thread`, executors, inferred wrappers
  (without hiding their loop-side pre/postamble), typed asyncio callbacks,
  local generator consumption, and project context-manager methods
- **Advice** (`offload-has-async-twin`, `dangling-task`, `ephemeral-async-client`,
  `shared-async-session`, `offload-stateful-session`, `useless-local-async-lock`):
  same-package async-symbol availability behind offload cuts (not a
  recommendation to replace the offload or a measured performance claim),
  discarded `create_task` / `ensure_future` handles, per-request / per-loop HTTP
  client pools, shared non-concurrency-safe async DB sessions across `gather` /
  `TaskGroup`, offloaded bound sync DB session/cursor methods, and per-call
  unshared `asyncio.Lock` / `Semaphore` guards (non-blocking; SARIF `note`; text
  **Advice** section, capped unless `--expand`)
- **Errors:** `nested-event-loop` (`asyncio.run` / … from async without offload;
  loop-state guards like `if loop is None` / early-return `if loop is not None:
  return` are dropped), `offload-coroutine` (offload target is a coroutine
  function, not an async generator),
  `sync-with-async-cm` (sync `with` on an async-only context manager),
  `sync-for-async-iterable` (sync `for` or comprehension on an async-only
  iterable), `eager-offload-call` (`to_thread(fn(...))` where `fn(...)` runs on
  the loop and returns a non-callable), and `unawaited-coroutine` (discarded
  coroutine calls, or coroutine objects used directly as iteration/context
  protocols)

## GitHub Actions & pre-commit

Use the bundled composite GitHub Action (`action.yml`) for zero-config checks,
step summaries, and optional GitHub Code Scanning SARIF upload:

```yaml
name: async-doctor
on:
  push:
    branches: [main]
  pull_request:

jobs:
  scan:
    runs-on: ubuntu-latest
    permissions:
      security-events: write
      actions: read
      contents: read
    steps:
      - uses: actions/checkout@v6
        with:
          fetch-depth: 0
      - uses: astral-sh/setup-uv@v7
      - run: uv sync --frozen
      - uses: maolonglong/async-doctor@v0
        with:
          args: "--changed"
          sarif: "true"
```

Or run as a `pre-commit` hook. A local hook that installs the PyPI wheel is the
primary option — no Rust toolchain needed (pass `args: [--changed]` for
diff-scoped commits that short-circuit in `<20ms` when no Python or config
files changed):

```yaml
repos:
  - repo: local
    hooks:
      - id: async-doctor
        name: async-doctor
        entry: async-doctor
        language: python
        additional_dependencies: ["async-doctor==0.2.4"]
        types_or: [python, pyi]
        pass_filenames: false
        require_serial: true
```

Alternatively, the remote hook form builds from source and requires the Rust
toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml):

```yaml
repos:
  - repo: https://github.com/maolonglong/async-doctor
    rev: v0.2.4
    hooks:
      - id: async-doctor
```

## Large repositories / memory

On a 4-core Cloud VM (Linux x86_64), the `litellm/` package subdirectory
(**3009** `.py` files, with venv) cold-scans in about **8.40 s** at
**~1.11 GiB** peak RSS. Prefer a package subdirectory (`async-doctor path/to/pkg`)
when memory is tight, and `--max-findings N` when the JSON payload is what
matters (`score` and `sinkSites` stay full-report). Warm runs reuse the
whole-scan cache when inputs are unchanged.

## Benchmark

Reproduce cold/warm timings on pinned public asyncio corpora (`bench/repos.toml`)
with `./bench/run.sh` (set `BENCH_STRICT=1` to enforce complete reports and
cold/warm JSON parity).

For detection rather than timing, the [paired PR corpus](bench/async-prs.md)
locates one repair in each of 141 merged Python PRs. The separate
[holdout](bench/holdout.md) adds 12 new repositories. Each PR runs 48 offline
examples covering 11 rules on Python 3.11 and 3.13. Releases check 3.9 through
3.14. The same jobs compare 576 generated callback cases with actual `time.sleep`
calls on the event loop thread. A missed call, a finding on an inactive path,
or a signal for offloaded work fails the check. These focused cases do not
measure general recall. Weekly and manual CI runs replay all 153 pairs against
a per-site baseline.
The [agent triage checks](bench/agent-eval.md) separate skill selection,
repair decisions and disclosure of scan limits. A mock HTTP probe distinguishes
first-request platform detection from blocking between polls.

```sh
cargo build --locked -p async_doctor
python3 scripts/pr_corpus.py --check-fixtures --binary target/debug/async-doctor
python3 scripts/check_callbacks.py --binary target/debug/async-doctor
```

## Agent integrations

```bash
# Built-in zero-Node installer (writes .agents/skills/async-doctor/SKILL.md + .claude/skills symlink):
async-doctor install-skill --path .

# Or via Node skills CLI:
npx skills add maolonglong/async-doctor
```

The skill starts with `why FILE:LINE --json` for a known entry or call site
and a full JSON scan when the path is unknown or the symptom remains unexplained.
It uses `--changed` for diff reviews and `async-doctor playbook` for full audits.
After a fix, the agent repeats the original query and symptom test. The playbook and
rule guidance ship inside the binary, so they always match the scanner version.
`.agents/skills/async-doctor/SKILL.md` and the `.claude/skills/async-doctor`
symlink cover Claude Code, Codex, Cursor, and OpenCode.

For GitHub code scanning, see the SARIF workflow above.

## Development in orbs

Amp runs [`.agents/setup`](.agents/setup) when preparing an orb snapshot. It
installs native build prerequisites, the Rust toolchain and components from
`rust-toolchain.toml`, prebuilt `cargo-nextest`, and an isolated Maturin matching
`pyproject.toml`, then fetches dependencies from `Cargo.lock` without changing it.
Repeated setup reuses installed tools and caches. Compilation stays on demand
so the optimized ty/ruff dependencies do not delay orb startup.

[`.agents/resume`](.agents/resume) installs nothing: this CLI needs no services
or per-thread authentication, and installed tools and caches survive pauses.
The lifecycle scripts take effect for new orbs once pushed to the project's
base branch; an exact snapshot skips setup entirely.

## License

MIT. Bundled typeshed stubs (via `ty_vendored`) are Apache-2.0; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
