# CLI reference

User-facing commands and flags. Exact option text comes from `--help`; this
page is the behavioural contract agents should preserve. JSON shape:
[json-contract.md](json-contract.md). Rules: [rules.md](rules.md).

## Commands

```bash
async-doctor [OPTIONS] [PATH]                        # scan project dir or single .py file
async-doctor explain [rule-id]                       # rule kind, evidence boundary, pre-edit checks; no id lists rules
async-doctor why file:line --path DIR [--python PATH] [--format json] [--expand]
async-doctor playbook                                # print the agent triage playbook bundled with this binary
async-doctor install-skill [--force] --path DIR      # install .agents/skills/async-doctor + .claude/skills symlink
async-doctor cache dir                               # print resolved on-disk cache directory
async-doctor cache clean                             # remove all cached scan reports and package summaries
```

## Reporting and filters

| Flag / behaviour | Contract |
| --- | --- |
| Default format | Human text (environment + prominent warning if `complete=false`, sink-site summary + `Top site:` callout with `reached by N` counts + sync-caller fan-in annotations, capped diagnostic groups/advice + scan summary footer with 0–100 score; TTY-styled via `anstyle`/`anstream`, respects `NO_COLOR` and `CLICOLOR_FORCE`/`FORCE_COLOR`) |
| `--python <PATH>` | Explicit Python interpreter executable or virtual environment root for third-party resolution, whole-scan cache fingerprinting, and async-twin checks (supported on both `async-doctor` and `async-doctor why`) |
| `--format json` | Schema in [json-contract.md](json-contract.md); pretty-printed on TTYs, compact single-line JSON on pipes/non-TTYs |
| `--format sarif` | SARIF 2.1.0 for code scanning (canonical `driver.rules` + `ruleIndex` + RFC 3986 percent-encoded URIs) |
| `--format markdown` | GitHub-Flavored Markdown for `$GITHUB_STEP_SUMMARY` and PR comments (caps advice/groups unless `--expand`; surfaces `complete=false` warning) |
| `--score` | Print only the 0–100 health score on stdout (exit code still reflects findings unless `--fail-on none`) |
| `--fail-on <findings\|none>` | Exit-code policy: `findings` (default) exits 1 on findings or unused suppressions; `none` exits 0 for advisory CI / preview runs (tool errors still exit 2) |
| `--expand` | Show every finding chain, diagnostic group, and advice item (also supported on `why` when >5 entries share a sink/rule) |
| `--show-unresolved` | Surface `reason=unresolved` candidates (else hidden / aggregated) |
| `--include-non-production` | Include entries under tests/docs/examples/scripts/hidden dirs |
| `--changed[=base]` / `--diff[=base]` | Short-circuits (`<20ms`) when git diff touches zero Python or Python config/lock files: the report says `Skipped:` and JSON sets `scope.status=skipped` (nothing analyzed; not a clean result). Otherwise runs full analysis and retains items touching NEW-side changed lines, cross-file `def` → `async def` target definitions (`unawaited-coroutine`, `offload-coroutine`, `sync-with-async-cm`, `sync-for-async-iterable`), or overlapping intermediate/sink function and `Class.__init__` body spans. Run a full scan or `--baseline` before merge |
| `--baseline` / `--write-baseline` | CI / agent loops; `--write-baseline` cannot combine with `--changed` / `--diff` |
| `--max-findings N` | Cap `findings`/`candidates`/`advice` each to N (output-only; score, exit code, `sinkSites` and `--write-baseline` use the full report). Findings are picked round-robin over `sinkSites` so every site keeps an example while N >= site count; grouped text, Markdown, and the `omitted*` JSON fields preserve full pre-cap `sinkSites` counts |

## Interpreting diagnostics

`Top site:` and `reached by N findings across M entries` describe observed
reachability, not a repair that will clear N findings. Fix groups retain their
stable grouping ids even when no edit is recommended. Sync-caller counts and
samples are evidence within the analyzed graph, not complete coverage of
external or dynamic callers or permission to convert a helper to async. See
[Reachability summaries](json-contract.md#reachability-summaries).

Diagnostics remain visible when `fix.hint` is empty (no recommended edit);
human-readable reports omit the empty repair block. `explain` and `why` retain
the diagnosis without a default offload, migration, or scheduling recipe. Only
the two async-only protocol rules may suggest a local correction on the same
object where async syntax is already legal. `why` also omits rule-level repair
text when none of the selected diagnostics establishes a correction; `explain`
describes the rule's context-independent applicability. Details are in
[rules.md](rules.md).

## Suppressions

Inline only (zero-config): `# async-doctor: ignore[<rule-id>]: <reason>` or
comma-separated `# async-doctor: ignore[<rule-a>, <rule-b>]: <reason>`. Reason
is required. Can be stacked after `# type: ignore[...]` or `# noqa: ...` on the
same line. Trailing inline comments apply strictly to their own statement
(including the start line of a multi-line call), never bleeding to `line + 1`;
standalone comments on their own line cover `line + 1` (including above stacked
`@decorator` lines on an `async def`). Comment detection is token-based (Ruff
parser tokens), so `#` inside any string literal — including PEP 701 nested
same-quote f-strings, format specs, and t-strings — is never a comment, while a
real trailing comment after such a literal still applies. Unused suppressions
are tracked per rule
and fail the run (exit 1 unless `--fail-on none`). On single-file scans, unused
suppressions are checked strictly in that target file. Same syntax covers advice
rules.

## GitHub Action & pre-commit

- Composite GitHub Action (`action.yml`): `uses: maolonglong/async-doctor@v0`
  with optional `path`, `version`, `args`, `sarif`, `sarif-file`, and `summary`
  inputs.
- Pre-commit: the primary setup is a local hook installing the PyPI wheel —
  `repo: local` with `entry: async-doctor`, `language: python`,
  `additional_dependencies: ["async-doctor==0.1.10"]`, `types_or: [python, pyi]`,
  `pass_filenames: false`, `require_serial: true` (see the README for the full
  snippet). Alternatively `.pre-commit-hooks.yaml` provides hook id
  `async-doctor` via `repo: https://github.com/maolonglong/async-doctor`; that
  form builds from source and requires the Rust toolchain pinned in
  `rust-toolchain.toml`. Both run zero-config `async-doctor` over the repo root
  and accept optional `args`, e.g. `args: [--changed]`.

## Environment

`async-doctor` resolves environments in order: explicit `--python <PATH>`
(interpreter executable or venv root), `VIRTUAL_ENV`, ancestor `.venv` / `venv`,
PDM PEP 582 `__pypackages__`, external Poetry and Pipenv virtualenvs (resolved
statically without running Python), `CONDA_PREFIX`, and `PATH` `python3` /
`python` (filtering ephemeral `uvx` / `pipx` tool venvs). Without a matching
project environment, results degrade and `environment.note` plus
`environment.unresolvedThirdPartyModules` report which packages did not resolve.
An explicit venv `bin/python` / `Scripts/python.exe` retains its `pyvenv.cfg`
environment even when the executable links to a base interpreter. Ordinary
interpreter aliases without that marker still resolve their target. This
selection is shared by cold/warm scans, cache fingerprints, and twin checks.
Optional debug/perf env vars (`ASYNC_DOCTOR_TIMING`, `ASYNC_DOCTOR_PASS2_BATCH`)
are documented in [benchmark.md](benchmark.md).

## Agent install

```bash
async-doctor install-skill --path .
async-doctor install-skill --force --path .   # overwrite a divergent SKILL.md / stale symlink
# or via Node skills CLI:
npx skills add maolonglong/async-doctor
```

Writes `.agents/skills/async-doctor/SKILL.md` and links
`.claude/skills/async-doctor` → `../../.agents/skills/async-doctor` (Unix). On
Windows the Claude path is a directory copy of `SKILL.md`.

These two project paths cover the agents react-doctor's installer targets
(checked against each vendor's skills docs on 2026-12-05):

| Agent | Project skill paths it loads |
| --- | --- |
| Codex | `.agents/skills` (CWD up to the repo root) |
| Cursor | `.agents/skills`, `.cursor/skills` (also `.claude/skills`) |
| OpenCode | `.opencode/skills`, plus `.claude/skills` and `.agents/skills` |
| Claude Code | `.claude/skills` only (hence the symlink) |

If `SKILL.md`
already exists and differs from the bundled copy, or if the Claude path exists
and is not the expected link/copy, the command skips and prints a clear
message; pass `--force` to overwrite the skill file and replace a stale
symlink/file, or to refresh a managed Windows directory copy in place. A real
directory at `.claude/skills/async-doctor` that contains user files is never
deleted; move it aside and re-run to create the symlink.

Product skill path: `skills/async-doctor/SKILL.md`. No editor stop hook
([decisions/2026-10-31-no-stop-hook.md](decisions/2026-10-31-no-stop-hook.md)).

## Cache

On-disk caches (whole-scan reports and third-party package summaries) live under
`$XDG_CACHE_HOME/async-doctor` (defaulting to `~/.cache/async-doctor`):

```bash
async-doctor cache dir     # print resolved cache directory path
async-doctor cache clean   # remove the cache directory and report freed space
```

`cache clean` exits `0` when the cache directory does not exist yet (printing a
no-op message) and refuses to delete a symlink or non-directory path (exit `2`).
