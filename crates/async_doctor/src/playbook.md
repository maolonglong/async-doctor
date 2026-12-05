# async-doctor triage playbook

Use this for a full audit or fix pass over async-doctor diagnostics. Work the
steps in order; each ends on a **Done when** line that must hold before the
next step starts. Throughout, the user's existing working-tree changes stay as
they are: you edit and undo only agent-owned hunks.

## 1. Pin the scanner and scope

- Run `async-doctor --version`. Use that one executable, or
  `uvx async-doctor@<version>`, for every scan, `why`, `explain`, and rescan
  in this run.
- Activate the project virtualenv (or pass `--python <venv>`) and work from the
  repository or package root, so third-party imports and cross-module callers
  resolve. A single-file scan diagnoses one site; it does not audit callers.
- Choose the scope: the whole project (`.`), or the user's change
  (`--changed`, or `--changed=<ref>` for an explicit base).
- Record the files `git status --porcelain` already lists as changed.

**Done when** the version, scope, and pre-existing changed files are recorded.

## 2. Establish the baseline

- Save the initial report in a fresh directory:
  `RUN_DIR="$(mktemp -d)"; async-doctor --format json --fail-on none [--changed] . > "$RUN_DIR/initial.json"`.
  Exit 2 is a tool error printed on stderr: stop and report it.
- Confirm `toolVersion` matches step 1 and `schemaVersion` is `2`.
- Name the coverage from the report:
  - **skipped**: `scope.status` is `skipped`. Nothing was analyzed. Report
    "skipped" and stop unless the user wants a whole-project scan.
  - **partial**: `complete` is false, or `environment.note` /
    `environment.unresolvedThirdPartyModules` is present. Fix the environment
    and rescan when you can; otherwise carry the gap into the report.
  - **full-fallback**: `scope.status` is `full-fallback`; no git base
    resolved, so the whole project was reported.
  - **complete**: none of the above.
- Run the repository's own test, type, and lint commands once and record
  their failures, so a later failure can be attributed to your edit or not.

**Done when** `initial.json` is saved, its coverage is named with the reason,
and pre-existing check failures are recorded.

## 3. Build work items

- One work item per `fix.fixGroupId` among `findings`. Use `sinkSites`
  (`chokePointFile` / `chokePointLine`) to choose where to read first; their
  counts describe reachability, not how many findings one edit clears.
- Order: protocol rules (runtime errors) first, then blocking rules. List the
  kinds with `async-doctor explain`.
- `candidates` and `advice` never fail the run. Record them as observations
  unless inspection in step 4 establishes a defect.

**Done when** every finding belongs to exactly one ordered work item.

## 4. Decide each work item

1. Read the evidence: `async-doctor why <file:line> --path . --format json`
   for the chains, and `async-doctor explain <rule>` for **What this proves**
   and **Check before editing**.
2. Establish every check from code you read:
   - the operation's intent;
   - its sync and async callers, including exported APIs, CLI entrypoints,
     background threads, and dynamic integrations (`syncCallerCount` and
     `sampleSyncCaller` cover only the analyzed graph);
   - resource ownership, transaction scope, thread and loop affinity,
     cancellation, and timeouts. For a call such as `session.execute`, trace
     where the handle is created, committed or rolled back, and closed;
   - the installed library's contract, read from its source or docs in the
     scanned site-packages.
3. Record one outcome with its evidence (files and lines read, commands run):
   - **Confirmed**: the checks establish the problem, and a repair fits the
     intent, callers, ownership, and contracts you inspected.
   - **Withheld**: the problem is real, but no repair is established. Name the
     missing evidence.
   - **Needs evidence**: a named fact is still unknown. Say whether this run
     can collect it.
   - **Rejected**: the diagnosis does not hold for this code. False positives
     are async-doctor bugs: keep the code and draft an issue for the user to
     file at https://github.com/maolonglong/async-doctor/issues, with the
     `why --format json` output and a minimal reproduction.
   - **Waived**: the problem is real and intentional. Add
     `# async-doctor: ignore[<rule>]: <reason>` on that statement, with a
     reason that names the evidence.
   - **Observation**: advice or a candidate, recorded without claiming a defect.

A repair is justified per work item. Thread offload (`asyncio.to_thread`,
executors) and async client or driver migration are both repairs that need the
step-2 evidence; neither is a default. A non-empty `fix.hint` appears only on
`sync-with-async-cm` and `sync-for-async-iterable`, as a correction on the same
object inside an already-async function.

**Done when** every work item has one outcome and its evidence.

## 5. Edit

- For each **Confirmed** item, make the smallest change that resolves the root
  cause for the whole work item, keeping public interfaces and caller
  contracts.
- Converting `def` to `async def` changes every caller: update or verify each.
- Undo by reversing your own hunks. On a dirty tree, `git restore`,
  `git checkout --`, and `git reset` would discard user work; leave them out.

**Done when** every Confirmed item has its edit and the diff contains only
agent-owned hunks.

## 6. Verify

- Rescan with the same executable and scope: each Confirmed item's diagnostic
  is gone.
- Scan the whole project from the root: no new finding appeared elsewhere,
  such as a blocking call moved into another async path.
- Run focused tests for the changed behaviour and the step-2 repository
  checks; a failure counts against the edit only when it is new.
- Mark any check that could not run as **not run**.

**Done when** both scans and every check have a recorded result.

## 7. Report

- Scanner version, scope and base, coverage.
- Work items grouped by outcome, each with `file:line` and evidence; missing
  facts for Withheld and Needs evidence.
- Changed files, checks run, checks not run, findings that remain.

A skipped or partial scan, or a withheld repair, is reported as exactly that.

## Stop conditions

- Uncertainty about one work item makes it **Needs evidence**; continue with
  the others.
- Stop the whole run when coverage cannot be established (tool error, an
  environment you cannot fix) or when an edit would overlap the user's
  uncommitted changes. Report what was done up to that point.
