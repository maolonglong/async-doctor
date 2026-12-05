---
name: async-doctor
description: >-
  Async Python blocking-IO and coroutine-error checks with async-doctor. Use
  after editing async Python, for a full async audit or fix pass, or to
  explain an async-doctor finding.
version: "2.0.0"
---

# async-doctor

`async-doctor` reports sync/blocking IO and coroutine protocol errors
reachable from Python `async def`, each with an evidence chain. It never edits
code and reads no project config file.

## After editing async Python

1. Activate the project virtualenv (or set `VIRTUAL_ENV`) and run from the
   repository or package root, so third-party imports and cross-module callers
   resolve.
2. Run `uvx async-doctor --changed .` (an `async-doctor` on `PATH` works the
   same). It reports diagnostics touching your changed lines and the
   definitions they affect since the merge-base, including uncommitted and
   untracked files.
3. Read the result in this order:
   - `Skipped:` (JSON `scope.status` is `skipped`): no Python or Python
     config/lock file changed, so nothing was analyzed. Report "skipped".
   - `complete=false`, or an `Environment:` line showing no virtualenv or
     unresolved packages: coverage is partial. Fix the environment and rerun,
     or report the gap.
   - Exit 1: findings or unused suppressions in the changed scope. Decide each
     one with steps 4–6 of `async-doctor playbook`.
   - Exit 0, analyzed and complete: no findings in the changed scope.

**Done when** the run is reported as skipped, partial, or analyzed, and every
finding it listed has an outcome from the playbook.

## Full audit or fix pass

Run `async-doctor playbook` and follow every step. It prints the triage
workflow that matches the installed scanner: pin, baseline, work items,
decide, edit, verify, report.

## Explaining a finding

- `async-doctor why <file:line> --path .` prints every chain through that
  site (`--format json` for agents, `--expand` past five chains).
- `async-doctor explain <rule>` prints what the diagnosis proves and does not
  prove, and the checks to make before editing. `async-doctor explain` lists
  every rule with its kind.

## Reading a report

- **findings** fail the run; **candidates** and **advice** never do. Unused
  `# async-doctor: ignore[...]` comments also fail it.
- Exit codes: `0` clean, `1` findings or unused suppressions, `2` tool error.
  `--fail-on none` forces `0` for advisory runs.
- `fix.hint` is `""` unless the rule establishes a local correction; empty
  means no recommended edit, not a clean result.
- CI wiring (baseline, SARIF, Markdown summaries): `async-doctor --help`.
