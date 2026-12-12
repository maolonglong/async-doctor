---
name: async-doctor
description: >-
  Diagnoses Python event-loop stalls, blocking calls and coroutine protocol errors
  with async-doctor. Use for async audits, slow FastAPI or asyncio requests,
  hangs under concurrency, never-awaited warnings, or after editing async Python.
  Skip sync-only code and general lint or type checks.
version: "2.4.2"
---

# async-doctor

A finding proves a static path, not the cause of a stall. For a review, report evidence without editing.

For a symptom fix, reproduce the reported behavior under normal usage. Change only a cause that explains the reported trigger and timing. If the trigger works and a stall requires a different condition, report that separately without editing, even if you reproduced it. Verify assumptions about concurrency and resource lifetime against the user's report or the project's contract.

## Choose the first query

Run from the project root with its virtualenv active or pass `--python <venv>`. Use `uvx async-doctor` if the binary is missing. Include `--include-non-production` for entries in tests, scripts or examples.

- Known async entry or call site: run `async-doctor why FILE:LINE --path . --json`. It matches exact locations and exits 0 even without matches. If the symptom remains unexplained, widen to a full scan.
- Unknown path: run `async-doctor --json --fail-on none .` into a temporary file. Filter the full report by entry and chain before limiting output. `--max-findings` can hide the relevant candidate.
- Diff review: run `async-doctor --changed --json .`. This shows related paths, not necessarily new ones. `scope.status=skipped` means nothing ran; `full-fallback` means full results.
- Full audit or multi-file fix pass: run `async-doctor playbook`.

If the chain stops at a dynamic callback, run `why FILE:LINE --path . --json --show-unresolved` at the call site and trace the argument supplied by the caller.

Exit 2 means a tool error. Read the report on 0 and 1: findings or unused suppressions normally exit 1, but `--fail-on none` returns 0.

## Test the suspected mechanism

Inspect `findings`, `candidates` and `advice` on the target path. Candidates and advice need independent evidence. For `short-lock`, check whether callers share the lock and whether the holder suspends. Reproduce contention before changing synchronization.

Read `why`'s `rules` or run `async-doctor explain` with rule IDs from the report. An empty `fix.hint` leaves the repair open.

- `local-fix`: apply a nonempty hint only to the same object inside an existing `async def`.
- `guided-tradeoff`: check sync callers, framework execution, thread affinity and resource lifetime before changing APIs or offloading work.
- `report-only`: establish intent first. Awaiting background work changes latency, cancellation and error propagation.

After a fix, repeat the symptom test and the original query with the same binary, root and Python environment. Compare the affected chains, not the score. If lines moved, relocate the call. Add an inline ignore only for an approved exception.

## Report the path and the limits

Separate static evidence from observed behavior. Limit conclusions to the paths checked.

If the scan skipped work or has limits, include **Coverage: what was missed; impact on this path and why** in the final answer. Check `skipped`, `environment.limitedInferenceFiles`, `environment.followBudgetSkipped` and `environment.unresolvedThirdParty` even when `complete` is true. Give the unresolved module count from `unresolvedThirdParty`; the name list is capped. If relevance is unknown, say what remains unverified.
