---
name: async-doctor
description: >-
  Async Python blocking-IO and coroutine-error checks with async-doctor. Use
  after editing async Python, for a full async audit or fix pass, or to
  explain an async-doctor finding.
version: "2.1.0"
---

# async-doctor

`async-doctor` reports sync/blocking IO and coroutine protocol errors
reachable from Python `async def`, each with an evidence chain. It never edits
code and reads no project config file.

## After editing async Python

1. Activate the project virtualenv (or set `VIRTUAL_ENV`) and run from the
   repository or package root, so third-party imports and cross-module callers
   resolve.
2. Run `uvx async-doctor --changed .` (or an `async-doctor` on `PATH`). It
   reports diagnostics touching your changed lines and the definitions they
   affect since the merge-base, including uncommitted and untracked files.
3. Read the result in this order:
   - `Skipped:` (`scope.status == "skipped"`): no Python or Python config/lock
     file changed. Report "skipped".
   - `complete=false`, or an `Environment:` note showing no virtualenv or
     unresolved packages: coverage is partial. Fix the environment and rerun,
     or report the gap.
   - Exit 1: findings or unused suppressions in scope. Run
     `async-doctor explain <rule1> <rule2> ...` once for the unique rules shown,
     then decide each group using the three-tier rules below (or
     `async-doctor playbook` for a full audit).
   - Exit 0, analyzed and complete: no findings in scope.

## Actionability tiers (avoid over-fixing)

Every rule in `async-doctor explain` declares an actionability tier and a
`Do not` guardrail list:

- **`local-fix`** (`sync-with-async-cm`, `sync-for-async-iterable` inside an
  existing `async def`): safe same-object protocol correction.
- **`guided-tradeoff`** (blocking IO, `blocking-cpu`, `dangling-task`,
  `ephemeral-async-client`): inspect callers, framework, ownership, and
  contracts before editing. Do not reflexively wrap everything in
  `asyncio.to_thread` or turn background tasks into inline `await`:
  - In FastAPI/Starlette, a pure-sync `async def` route is often cleaner as a
    plain `def` route (AnyIO threadpool) than stacked `to_thread` calls.
  - Never wrap `@lru_cache` / startup config reads in per-request `to_thread`;
    preload at startup or waive with `# async-doctor: ignore[rule]: <reason>`.
  - Never replace fire-and-forget `create_task(...)` with inline `await` unless
    blocking the response on that work is intended; prefer a retained task set,
    `BackgroundTasks`, or a lifespan `TaskGroup`.
  - Never hoist an `AsyncClient` / `ClientSession` with per-request `headers`,
    `cookies`, or `auth` into a shared global singleton.
- **`report-only`** (`nested-event-loop`, `offload-coroutine`,
  `eager-offload-call`, `unawaited-coroutine`, `shared-async-session`,
  `offload-stateful-session`, `useless-local-async-lock`,
  `offload-has-async-twin`, `unresolved-call`): proves a fact or observation,
  not intent. Establish ownership/intent first or withhold the edit.

## Full audit or fix pass

Run `async-doctor playbook` and follow its workflow. A reasoned
`# async-doctor: ignore[<rule>]: <reason>` (`Waived`) or an explicit `Withheld`
outcome is better than a speculative refactor that changes callers or runtime
contracts.

## Explaining a finding

- `async-doctor explain <rule1> [<rule2> ...]` prints each rule's kind,
  actionability tier, evidence boundary, pre-edit checks, and `Do not`
  guardrails in one call (`async-doctor explain` lists all rules).
- `async-doctor why <file:line> --path .` prints every chain touching that site
  (`--format json` for structured output, `--expand` past five chains; exits 0
  on valid queries, 2 on tool errors).

## Reading a report

- **findings** fail the run; **candidates** and **advice** never do. Unused
  `# async-doctor: ignore[...]` comments also fail it.
- Exit codes: scan returns `0` clean, `1` findings or unused suppressions, `2`
  tool error (`--fail-on none` forces `0`). `explain` and `why` exit `0` on
  valid queries (`2` on tool error).
- `fix.hint` is `""` unless the rule establishes a local correction; empty
  means no mechanical edit is prescribed, not a clean result.
- CI wiring (baseline, SARIF, Markdown summaries): `async-doctor --help`.
