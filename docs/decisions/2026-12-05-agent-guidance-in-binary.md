# Ship agent triage guidance inside the binary

Status: accepted

## Problem

Agents fixing async-doctor diagnostics need more than a finding list: a triage
workflow (scope, baseline, evidence, outcome, verification) and per-rule
evidence boundaries. The product skill `skills/async-doctor/SKILL.md` carried
the repair decision tree, a rule catalogue, and command reference in one file,
so the common regression-check path loaded material only a full triage needs.
The installed skill is also a copy that can lag the binary an agent runs
(`uvx async-doctor` resolves the latest release).

react-doctor solves the same problem by fetching a canonical playbook and
per-rule prompts from a website at run time. Its own playbook then has to treat
"route exists" and "matches the detector version" as separate facts and handle
network failure.

## Decision

- `async-doctor playbook` prints the triage playbook bundled into the binary
  from `crates/async_doctor/src/playbook.md`. The playbook is the single
  source of the full triage workflow: scope, version pinning, coverage states,
  outcome vocabulary, safe edits, verification, and the delivery summary.
- `async-doctor explain <rule>` prints, beside the existing explanation, the
  rule's evidence boundary (what the diagnosis proves and does not prove, by
  rule kind) and the rule-specific checks to make before editing. `explain`
  without a rule lists every rule with its kind. These fields live in
  `crates/async_doctor_rules/src/docs/`; `docs/rules.md` keeps detection scope.
- `skills/async-doctor/SKILL.md` is a router: a short regression-check
  procedure plus pointers to `playbook`, `explain`, and `why`.
- The JSON report carries `toolVersion` and a `scope` object so an agent can
  pin the scanner and tell an analyzed changed scope from a skipped one.
- A suspected false positive is reported upstream with a `why --format json`
  reproduction. There is no project file listing accepted false positives.

## Alternatives considered

- **Fetch the playbook and rule prompts from a URL (react-doctor's shape).**
  Rejected: guidance can drift from the detector version, needs network
  access, and needs failure handling in every agent run. The binary already
  carries the matching detector, so bundling gives version parity for free.
- **Install the playbook as a reference file next to SKILL.md.** Rejected: an
  installed copy lags `uvx async-doctor` the same way SKILL.md does.
- **Keep everything in SKILL.md.** Rejected: the regression-check branch, which
  runs after every edit, would keep loading triage-only material.
- **A project `false-positives` file.** Rejected: it is project configuration
  ([zero-config](2026-10-30-zero-config.md)), and false positives are bugs to
  fix in the tool ([advice tier](2026-10-31-advice-tier.md)).

## Consequences

Agents get guidance that matches the scanner they ran, without network access.
Changing the playbook or a rule's checks requires a release. SKILL.md changes
less often, so a stale installed skill does less damage. The repair policy in
[evidence-bounded repair guidance](2026-11-14-evidence-bounded-repair-guidance.md)
is unchanged; the playbook and `explain` checks restate how to apply it.
