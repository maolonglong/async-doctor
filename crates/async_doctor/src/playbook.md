# async-doctor triage playbook

Use this for a full audit or fix pass over async-doctor diagnostics. Keep the
user's existing working-tree changes intact: edit and undo only agent-owned
hunks. Do not run `git restore`, `git checkout --`, or `git reset` on a dirty
tree.

## 1. Baseline in one pass

1. Pin one scanner binary (`async-doctor --version`) and keep it for rescans.
2. Activate the project virtualenv (or pass `--python <venv>`) from the
   repository or package root.
3. Run one JSON scan (`--fail-on none`) and record `toolVersion`, `complete`,
   `scope.status`, `environment.note`, and pre-existing repo test/lint results:
   `async-doctor --format json --fail-on none [--changed] .`
   - If `scope.status == "skipped"`, report skipped and stop unless the user
     wants a full scan.
   - If `complete == false` or `environment.note` reports missing packages, fix
     the environment first or carry the coverage gap into the final report.
4. Fetch all rule guardrails in **one** batched command for the unique rules in
   `findings`, `advice`, and `candidates`:
   `async-doctor explain <rule1> <rule2> ...`
   Call `async-doctor why <file:line> --path . --format json` only for sites
   where the chain or suppression behavior is still ambiguous (`why` exits 0 on
   valid queries).

## 2. Group and prioritize work items

- One work item per `fix.fixGroupId` among `findings`. Use `sinkSites`
  (`chokePointFile` / `chokePointLine` and `syncCallerCount`) to pick where to
  read first.
- Order: protocol errors (`local-fix` then `report-only`) before blocking IO.
- `candidates` and `advice` never fail exit code. Treat them as **Observation**
  unless code inspection proves a real correctness defect or measured problem.

## 3. Decide every work item against its actionability tier

Check the code for operation intent, sync + async callers (including exported
APIs, CLIs, and tests beyond `syncCallerCount`), resource/transaction lifetime,
cancellation policy, and the installed library's contract.

Follow every `Do not` guardrail from `async-doctor explain`:

- **No reflexive `asyncio.to_thread`**:
  - In FastAPI/Starlette, check whether a pure-sync `async def` route should be
    a plain `def` route (AnyIO threadpool) before wrapping calls in `to_thread`.
  - Never wrap `@functools.lru_cache` / `@functools.cache` or one-time startup
    config reads in per-request `asyncio.to_thread`; preload at startup or
    waive with `# async-doctor: ignore[blocking-file]: <reason>`.
  - Never pass a main-thread `sqlite3.Connection` or `sqlalchemy.orm.Session`
    across threads; keep open/query/commit/close on one thread or use an async
    driver/session.
  - Do not assume `to_thread` unblocks pure-Python CPU work (GIL) or kills a
    long-running subprocess on cancellation.
- **No silent behavioral regressions**:
  - Do not replace fire-and-forget `asyncio.create_task(...)` (`dangling-task`)
    with inline `await` on a request hot path unless coupling that latency and
    failure into the response is intended; prefer a retained task set,
    `BackgroundTasks`, or a lifespan `TaskGroup`.
  - Do not hoist an `AsyncClient` / `ClientSession` with per-request `headers`,
    `cookies`, `auth`, or proxies into a shared singleton (cookie jars leak
    across users).
  - Do not rewrite a working, already-offloaded sync client solely to clear
    `offload-has-async-twin`.

Assign each work item **one** explicit outcome with file:line evidence:

- **Confirmed**: proven problem and a behavior-preserving repair fits callers,
  ownership, and contracts.
- **Waived**: real behavior that is intentional (e.g., one-time startup/cached
  read or bounded legacy call). Add `# async-doctor: ignore[<rule>]: <reason>`
  naming the concrete evidence.
- **Withheld**: real problem, but fixing it requires an architectural or
  product decision (API signature change, cancellation contract, session
  ownership, dependency migration). Leave code unchanged and state the decision
  needed.
- **Needs evidence**: a concrete unknown remains; name it.
- **Rejected**: false positive in async-doctor; leave code unchanged and note a
  minimal repro for https://github.com/maolonglong/async-doctor/issues.
- **Observation**: candidate or advice recorded without claiming a defect.

## 4. Edit, verify, and report

1. Apply the smallest root-cause edit for each **Confirmed** item and inline
   ignore for each **Waived** item. If converting `def` to `async def`, verify
   every caller.
2. Rescan with the same executable and scope, plus a whole-project scan to
   confirm no new findings were introduced elsewhere.
3. Run focused tests and the repository's existing test/lint suite; mark any
   unrun check as **not run**.
4. Report: scanner version, scope and coverage, work items grouped by outcome
   (**Confirmed**, **Waived**, **Withheld**, **Needs evidence**, **Rejected**,
   **Observation**) with evidence, changed files, checks run, and remaining
   findings.
