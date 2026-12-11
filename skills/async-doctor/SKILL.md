---
name: async-doctor
description: >-
  Checks Python async code for blocking IO, stalled event loops, and coroutine
  protocol errors using async-doctor. Use after editing async Python, when
  debugging slow FastAPI/Starlette/asyncio endpoints or unawaited coroutines,
  or for an async audit. Not for sync-only Python code with no event loop or
  general lint/typecheck fixes.
version: "2.2.0"
---

# async-doctor

`async-doctor` proves sync/blocking calls and coroutine protocol errors reachable from Python `async def`, returning evidence chains without modifying code or reading project config.

## Quick check after editing async Python

1. Run from the repository or package root with the project virtualenv active (or pass `--python <venv>`), so third-party imports and cross-module callers resolve.
2. Run `async-doctor --changed .` (or `uvx async-doctor --changed .` when not on `PATH`). It checks diagnostics touching changed lines and affected definitions since the merge-base, including uncommitted and untracked files.
3. Act on the outcome:
   - `Skipped:` (`scope.status == "skipped"`): no Python or Python config/lock file changed; report skipped.
   - `complete=false` or an `Environment:` note showing missing packages: coverage is partial; fix the environment and rerun, or carry the gap into your report.
   - Exit 0 (analyzed and complete): no findings in scope.
   - Exit 1: findings or unused `# async-doctor: ignore[...]` comments in scope. Fetch rule boundaries in one call with `async-doctor explain <rule1> <rule2> ...`, then triage each group using its `Actionability`, `Check before editing`, and `Do not` sections.

For a multi-file audit or full fix pass, run `async-doctor playbook` and follow its triage workflow.

## Gotchas from real agent runs

- **`findings` fail CI; `candidates` and `advice` do not.** Treat `candidates` (such as `cache-miss-dependent`, `slow-kdf`, `metadata`, `unresolved-call`) and `advice` as observations unless code inspection confirms a real defect.
- **Read `Actionability` before editing.** Only `local-fix` rules (`sync-with-async-cm`, `sync-for-async-iterable` inside an existing `async def`) prescribe a same-object mechanical edit. `guided-tradeoff` rules require checking callers, framework threading, ownership, and contracts; `report-only` rules prove a pattern without establishing intent, so verify intent first or leave unchanged and ask.
- **Avoid reflexive `asyncio.to_thread` and hot-path `await`.** In FastAPI/Starlette, a pure-sync `async def` route is often cleaner as a plain `def` route than stacked `to_thread` wrappers; keep `@lru_cache` / startup config reads off per-request `to_thread`; keep fire-and-forget `create_task(...)` off request latency by retaining the task or using `BackgroundTasks` / a lifespan `TaskGroup`; keep per-request auth/cookie `AsyncClient` instances isolated.
- **Prefer `Waived` or `Withheld` over speculative refactors.** When a finding is intentional, add `# async-doctor: ignore[<rule>]: <reason>` with concrete evidence. When fixing requires an API signature, session-ownership, or cancellation-contract decision, leave the code unchanged and state the decision needed.

## Subcommands and exit codes

- `async-doctor explain <rule1> [<rule2> ...]`: prints each rule's kind, actionability tier, evidence boundary, pre-edit checks, and `Do not` guardrails in one call (`async-doctor explain` lists all rules).
- `async-doctor why <file:line> --path .`: prints every chain touching that site (`--format json` for structured output, `--expand` past five chains). Use only when a chain or suppression is still unclear from the scan output.
- Exit codes: scans return `0` clean, `1` findings or unused suppressions, `2` tool error (`--fail-on none` forces `0`). `explain`, `why`, and `playbook` exit `0` on valid queries and `2` on tool errors.
- Empty `fix.hint` (`""`) means no mechanical edit is established for that rule, not that the site is clean.
- Run `async-doctor --help` for CI options (baselines, SARIF, Markdown summaries).
