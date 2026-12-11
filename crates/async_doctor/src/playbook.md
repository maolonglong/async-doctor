# async-doctor triage playbook

Use this workflow for a full audit or multi-file fix pass over `async-doctor` diagnostics. Leave pre-existing working-tree edits intact: edit and undo only your own hunks, and keep `git restore`, `git checkout --`, and `git reset` off a dirty tree.

## 1. Baseline in one pass

1. Pin one binary (`async-doctor --version`) and keep it for every rescan.
2. Run from the repository or package root with the project virtualenv active (or pass `--python <venv>`).
3. Run one JSON scan and record `toolVersion`, `complete`, `scope.status`, `environment.note`, and pre-existing repo test/lint status: `async-doctor --format json --fail-on none [--changed] .`
   - If `scope.status == "skipped"`, report skipped and stop unless a full scan was requested.
   - If `complete == false` or `environment.note` reports missing packages, fix the environment and rerun, or carry the coverage gap into the final report.
4. Fetch rule boundaries for all unique rules across `findings`, `advice`, and `candidates` in **one** batched command: `async-doctor explain <rule1> <rule2> ...`
   - Call `async-doctor why <file:line> --path . --format json` only for sites where the chain or suppression behavior is still unclear from the JSON scan (`why` exits `0` on valid queries).

## 2. Group and prioritize

- Group `findings` by `fix.fixGroupId`. Use `sinkSites` (`chokePointFile`, `chokePointLine`, `syncCallerCount`, `sampleSyncCaller`) to choose where to inspect first.
- Triage protocol errors (`local-fix`, then `report-only`) before blocking IO (`guided-tradeoff`).
- `candidates` and `advice` never fail the exit code. Record them as **Observation** unless code inspection confirms a real correctness bug or measured cost.

## 3. Decide every work item

Inspect the code around each group for operation intent, all sync and async callers (including exported APIs, CLIs, and tests beyond `syncCallerCount`), framework execution model (such as FastAPI sync `def` vs `async def` routes), resource/transaction lifetime, and cancellation behavior. Follow the `Actionability`, `Check before editing`, and `Guardrails` sections returned by `async-doctor explain`.

Assign each work item **one** explicit outcome with `file:line` evidence:

- **Confirmed**: proven defect and a behavior-preserving edit fits callers, ownership, and contracts.
- **Waived**: real behavior that is intentional (such as a one-time startup read or bounded legacy call). Add `# async-doctor: ignore[<rule>]: <reason>` stating the concrete reason.
- **Withheld**: real defect whose fix requires an API signature, cancellation-contract, session-ownership, or dependency-migration decision. Leave code unchanged and state the decision needed.
- **Needs evidence**: a concrete runtime or contract unknown blocks a safe decision; name what is unknown.
- **Rejected**: false positive in `async-doctor`; leave code unchanged and note a minimal repro for `https://github.com/maolonglong/async-doctor/issues`.
- **Observation**: candidate or advice recorded without claiming a defect or changing code.

## 4. Edit, verify, and report

1. Apply the smallest root-cause edit for each **Confirmed** item and inline ignore for each **Waived** item. Whenever a signature changes between `def` and `async def`, verify every caller.
2. Rescan with the same binary and scope, plus a whole-project scan to confirm no new findings were introduced elsewhere.
3. Run targeted tests and the repository's test/lint suite; mark any check that did not run as **not run**.
4. Report the scanner version, scope and coverage, work items grouped by outcome with `file:line` evidence, changed files, checks run, and any remaining findings.
