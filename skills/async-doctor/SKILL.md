---
name: async-doctor
description: >-
  Diagnoses Python event-loop stalls, blocking calls and coroutine protocol errors
  with async-doctor. Use for async audits, slow FastAPI or asyncio requests,
  hangs under concurrency, never-awaited warnings, or after editing async Python.
  Skip sync-only code and general lint or type checks.
version: "2.3.0"
---

# async-doctor

## Pick the scope before scanning

Run from the project root with its virtualenv active or pass `--python <venv>`. If the binary is missing, use `uvx async-doctor` for the same commands.

- Existing symptom: run `async-doctor --json .` before editing. `--changed` can hide the failing path on a clean checkout.
- After an edit: run `async-doctor --changed .` for a diff check. To verify a fix, also repeat the original scan with the same binary, root and Python environment.
- Full audit or multi-file fix pass: run `async-doctor playbook` for the triage workflow.

## Read the evidence, including on exit 0

By default a scan exits `1` for findings or unused suppressions and `0` otherwise. `--fail-on none` makes both exit `0`. Exit `2` is a tool error. A score of 100 can still include candidates.

- Check `scope.status`: `skipped` means nothing ran; `full-fallback` means the diff was unavailable and the scan covered the full root. Confirm the target is in scope. Tests, scripts and other non-production entries need `--include-non-production`.
- If `complete` is false, inspect `skipped`. Check `environment` for `unresolvedThirdParty`, `limitedInferenceFiles` and `followBudgetSkipped` even on complete scans. Rerun with missing project dependencies when available.
- Inspect `findings`, `candidates` and `advice` along the symptom's call path. Candidates and advice need independent evidence. For example, a `short-lock` candidate warrants checking who shares the lock and whether the holder suspends.

## Decide what to change

Copy `rule` from the report, e.g. `async-doctor explain blocking-lock short-lock`. Include only `reason` IDs listed by `async-doctor explain` without arguments. For an unclear chain, run its `why` command with the same root and environment. `why` applies inline suppressions and exits `0` even for no matches.

- `local-fix`: follow a nonempty `fix.hint` only on the same object inside an existing `async def`. An empty hint leaves the repair decision open.
- `guided-tradeoff`: check sync callers, framework execution, thread affinity and resource lifetime before changing APIs or offloading work.
- `report-only`: establish intent first. Awaiting background work changes latency, cancellation and error propagation.

For a review, report the evidence without editing. For a fix, test the symptom and preserve safe callers. Leave uncertain cases visible and state the decision needed. Add an inline ignore only for an approved exception.

Report the affected path, what the scan showed and what the test demonstrated. Include remaining coverage gaps (such as the unresolved module count) and whether they affect that path. A narrower scan cannot clear the whole project.
