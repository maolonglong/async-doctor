# Agent triage guidance: scan scope, rule evidence, playbook

## Purpose

After this lands, an agent can tell a skipped `--changed` run from a clean
one, pin the scanner version from the JSON report, read each rule's evidence
boundary and pre-edit checks with `async-doctor explain`, and run a full triage
from `async-doctor playbook`. The product skill becomes a short router. See the
[decision](../../decisions/2026-12-05-agent-guidance-in-binary.md) and the
react-doctor comparison that motivated it (G1–G5 below).

## Progress

- [x] 2026-12-05T07:30Z: Plan and decision record written.
- [x] 2026-12-05T07:45Z: M1: `toolVersion` and `scope` in the report (G1, G2);
  skipped `--changed` runs say `Skipped:` and set `scope.status=skipped`.
- [x] 2026-12-05T07:45Z: M2: `RuleKind` evidence boundaries, per-rule `check`,
  `explain` listing, and `kind` / `evidenceBoundary` / `check` in
  `why --format json` rules (G3).
- [x] 2026-12-05T07:45Z: M3: `async-doctor playbook` and the SKILL.md router
  rewrite (G4).
- [x] 2026-12-05T07:55Z: G5: verified each vendor's skills docs. Claude Code
  loads `.claude/skills`; Codex, Cursor, and OpenCode load `.agents/skills`.
  The existing `install-skill` pair already covers all four, so no new install
  target; documented the matrix in `docs/cli.md` (Agent install).

## Surprises & Discoveries

- `async-doctor --changed --format json .` on a clean `main` printed
  `complete:true, score:100, fileCount:0`, exit 0: identical to a clean scan.
- With `--format json`, tool errors (exit 2) print only to stderr.
- Rust `\`-newline string continuations drop the next line's leading spaces,
  so wrapped bullet continuations lose their indent; per-rule `check` bullets
  stay one source line each.

## Decision log

- Decision: add `scope` and `toolVersion` as additive fields under
  `schemaVersion` 2 / Rationale: no existing field changes meaning / Date: 2026-12-05.
- Decision: keep exit 2 errors on stderr; do not add a JSON error envelope /
  Rationale: exit 2 already signals the error; no consumer asked for it / Date: 2026-12-05.
- Decision: ship the playbook and rule checks in the binary / Rationale:
  [decision record](../../decisions/2026-12-05-agent-guidance-in-binary.md) / Date: 2026-12-05.
- Decision: outcome vocabulary Confirmed / Withheld / Needs evidence /
  Rejected / Waived / Observation / Rationale: Withheld names the
  evidence-bounded "real problem, no established repair" case; Waived maps to
  the inline ignore; Rejected routes false positives upstream / Date: 2026-12-05.
- Decision: no new `install-skill` targets and no `--global` flag / Rationale:
  the two project paths already reach Claude Code, Codex, Cursor, and OpenCode;
  user-level install has no requester yet (YAGNI) / Date: 2026-12-05.

## Context

- Report type: `crates/async_doctor_core/src/report.rs` (`Report`).
- `--changed` short-circuit and filtering: `crates/async_doctor/src/main.rs`,
  `crates/async_doctor/src/changed.rs`, `crates/async_doctor/src/changed/git.rs`.
- Rule help: `crates/async_doctor_rules/src/docs.rs` (`RuleDoc`, `RULE_DOCS`),
  printed by `crates/async_doctor/src/help_cmd.rs`.
- Product skill: `skills/async-doctor/SKILL.md`, bundled by
  `crates/async_doctor/src/skill_cmd.rs`.

## Plan of work

1. **M1.** Add `Report::tool_version` and `Report::scope` (`mode` full or
   changed, `status` analyzed, skipped, or full-fallback, optional `base`).
   The skipped short-circuit sets a message saying nothing was analyzed. Docs:
   `docs/json-contract.md`, `docs/cli.md`.
2. **M2.** Split `docs.rs` into `docs/`; add `RuleKind` and a per-rule `check`.
   `explain` prints the evidence boundary and checks; `explain` with no rule
   lists rules.
3. **M3.** Add `crates/async_doctor/src/playbook.md` and the `playbook`
   subcommand; rewrite SKILL.md as a router; retarget the SKILL.md content test.

## Validation

- `async-doctor --changed --format json .` on a clean tree prints
  `"scope":{"mode":"changed","status":"skipped",...}` and a non-clean message.
- `async-doctor --format json fixtures/m1_multihop` includes `toolVersion`
  equal to `async-doctor --version` and `"scope":{"mode":"full","status":"analyzed"}`.
- `async-doctor explain blocking-db` prints "What this proves" and "Check
  before editing"; `async-doctor explain` lists all rules.
- `async-doctor playbook` prints the playbook.
- `cargo nextest run --workspace`, clippy, `./scripts/check_rust_file_length.sh`,
  `python3 scripts/check_docs.py` pass.

## Outcomes & Retrospective

Shipped in three commits: `e298eaa` (`toolVersion`, `scope`, skipped
`--changed` message), `100ff9d` (rule kinds, evidence boundaries, pre-edit
checks, `explain` listing), `91181b0` (`async-doctor playbook`, SKILL.md
router, decision record). G5 needed only documentation. Remaining debt copied
to [quality.md](../../quality.md): wrapped `fix` text loses its continuation
indent, and the playbook and skill routing are not agent-evaluated.
