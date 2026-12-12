# async-doctor triage playbook

For a review, report the evidence without editing. For a fix pass, change only confirmed problems in scope and preserve existing edits.

## 1. Baseline in one pass

1. Run `async-doctor --json --fail-on none .` at the project root with its virtualenv active or pass `--python <venv>`. Read the JSON: this command exits 0 even with findings. Exit 2 means the scan failed.
2. Use `--changed` only for a diff review. Check `scope.status`: `skipped` means no analysis, `full-fallback` means the results cover the full root. For an existing symptom, scan without a diff filter.
3. Record `toolVersion`, scope and coverage. Inspect `skipped` if `complete` is false. Check `environment` for missing imports, `limitedInferenceFiles` and `followBudgetSkipped` even when `complete` is true. Resolve relevant gaps or report them. If `omittedFindings`, `omittedCandidates` or `omittedAdvice` is positive, rerun without `--max-findings` before judging absence.
4. Copy the relevant `rule` IDs into one `async-doctor explain` call. Include only `reason` IDs listed by `async-doctor explain` without arguments. Use a diagnostic's `why` command for an unclear chain. It re-scans with inline suppressions applied and exits 0 even when nothing matches.

## 2. Group and prioritize

- Group `findings` by `fix.fixGroupId`. Use `sinkSites` (`chokePointFile`, `chokePointLine`, `syncCallerCount`, `sampleSyncCaller`) to choose where to inspect first. A shared group does not prove a shared fix. An empty `fix.hint` leaves the edit open.
- Triage protocol errors (`local-fix`, then `report-only`) before blocking IO (`guided-tradeoff`).
- `candidates` and `advice` never fail the exit code. Record them as **Observation** unless code inspection confirms a real correctness bug or measured cost.

## 3. Decide every work item

Inspect the code around each group for operation intent, all sync and async callers (including exported APIs, CLIs, and tests beyond `syncCallerCount`), framework execution model (such as FastAPI sync `def` vs `async def` routes), resource/transaction lifetime, and cancellation behavior. Follow the `Actionability`, `Check before editing`, and `Guardrails` sections returned by `async-doctor explain`.

Assign each work item **one** explicit outcome with `file:line` evidence:

- **Confirmed**: proven defect and a behavior-preserving edit fits callers, ownership, and contracts.
- **Waived**: intentional behavior covered by an approved exception. Document the reason. Add `# async-doctor: ignore[<rule>]: <reason>` only if suppression is authorized.
- **Withheld**: real defect whose fix requires an API signature, cancellation-contract, session-ownership, or dependency-migration decision. Leave code unchanged and state the decision needed.
- **Needs evidence**: a concrete runtime or contract unknown blocks a safe decision; name what is unknown.
- **Rejected**: false positive in `async-doctor`; leave code unchanged and note a minimal repro for `https://github.com/maolonglong/async-doctor/issues`.
- **Observation**: candidate or advice recorded without claiming a defect or changing code.

## 4. Edit, verify, and report

1. For a fix, reproduce the symptom, make the smallest **Confirmed** edit, and test the same behavior again. Verify both sync and async callers if a signature changes.
2. Repeat the original scan with the same binary, scope and environment. Compare the affected chains, not only totals. If the original scan was filtered, check the whole project for related issues too.
3. Report the scanner version, scope, remaining coverage gaps (including unresolved module counts), outcomes with `file:line` evidence and remaining findings. Separate observed runtime behavior from static evidence and name any checks you could not run.
