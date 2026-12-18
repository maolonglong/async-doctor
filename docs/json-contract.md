# JSON report contract (`schemaVersion` 2)

Machine-readable output from `async-doctor --format json` (pretty-printed on
TTYs; compact single-line JSON when stdout is piped or redirected). See
`async-doctor --help` for CLI flags and [rules.md](rules.md) for rule IDs.

| Field | Meaning |
| --- | --- |
| `schemaVersion` | integer; bump on breaking changes (currently **2**) |
| `toolVersion` | async-doctor release that produced the report (same as `async-doctor --version`); use one version for a scan and its rescans |
| `complete` | false on timeout / parse failure; attach `skipped` |
| `scope` | `{ mode, status, base? }`. `mode`: `full` or `changed`. `status`: `analyzed`; `skipped` when `--changed` or `--staged` saw no Python or Python config/lock changes, so nothing was analyzed and empty arrays are **not** a clean result (`message` says so); `full-fallback` when the diff could not be resolved and the tool reported the full project. `base` is the explicit ref or merge-base commit for `--changed`, or `staged` for an index diff |
| `score` | deterministic `0..=100` health score (`100` when clean; `>= 85` ("Great") iff zero findings and zero unused suppressions; see **Health score** below) |
| `environment` | interpreter/venv/site-packages used; `frameworks` when async frameworks/runtimes (FastAPI, Starlette, Django, aiohttp, anyio, Trio, … — not client libs like httpx/redis) are detected in `site-packages`; `unresolvedThirdPartyModules` (up to 10 sorted top-level missing third-party package names); `note` when degraded (ratio-aware when a venv is active). `environment.note`, `environment.frameworks`, and `environment.unresolvedThirdPartyModules` are omitted from JSON when empty (`skip_serializing_if`); `environment.followBudgetSkipped` counts third-party callees not followed because the follow budget was reached — omitted when 0, and it never flips `complete` |
| `environment.limitedInferenceFiles` | first-party files with scopes where the scanner limited type inference to avoid exponential work on loop-built type unions. Calls may be missed in those scopes. Omitted when empty; unlike a skipped file this does not flip `complete` |
| `findings[]` / `candidates[]` / `advice[]` | always emitted (even empty); candidates have `reason` (e.g. `conditional`, `cache-miss-dependent`, `possibly-buffered-response`, `metadata`, `short-lock`, `cheap-path-op`, `unresolved`); advice is non-blocking (SARIF `note`) |
| `locationLessCandidates[]` | always emitted; missing-third-party aggregate lives here with empty `entry.file`/`chain` and empty `why` |
| `skipped[]` / `sinkSites[]` / `unusedSuppressions[]` / `unresolvedSummary[]` | always emitted (even empty); `sinkSites[]` attributes merged `open` + `read`/`write` chains to the primary `open` hop, and includes optional `syncCallerCount` (omitted when 0) and `sampleSyncCaller` (`file:line`, omitted when absent); see **Reachability summaries** below |
| `fileCount` | first-party `.py` files indexed, including empty modules and files without functions. Excludes `.pyi` stubs and files skipped during indexing. |
| `hiddenUnresolvedCandidates` | unresolved candidates hidden by default, including calls through callback parameters with no resolved target. Use `--show-unresolved` to inspect them. |
| `omittedNonProductionEntries` / `asyncEntryCount` / `omittedFindings` / `omittedCandidates` / `omittedAdvice` | always emitted, including `0` — the last three count entries cut by `--max-findings` (0 without the flag) |
| `id` | stable sha256 (16-byte hex) of **rule + entry qualname + sink qualname + chain qualnames + occurrence**; **not** file/line/column |
| `rule` | e.g. `blocking-sleep`, `blocking-http` |
| `reason` | candidates only. `async-doctor explain` lists accepted IDs, including `dynamic-callable` and `dynamic-callback`. For `unresolved-import`, the reason is descriptive text; pass only the rule ID. |
| `category` | advice only; `performance` or `correctness`, informational and unchanged by the presence or absence of a repair hint |
| `entry` | async def location + label (`route` / `lifecycle` / `task` / `async_def`) |
| `chain[]` | shortest evidence chain (`file`, `line`, `text`) |
| `conditions[]` | prove-only tags (see below) |
| `fix` | always-present object with string `hint` and stable `fixGroupId`; `hint: ""` means no recommended edit; grouping remains available even without a recommendation |
| `why` | runnable `async-doctor why file:line --path <cwd-relative>` (locations with spaces are quoted); empty on location-less entries. Running `async-doctor why <file:line> --format json` emits `{ schemaVersion, complete, skipped, environment, scope, location: { file, line }, findings, candidates, advice, rules }` after applying inline suppressions (and automatically surfaces matching hidden unresolved dynamic calls with `surfacedFromHiddenUnresolved: true`) and exits `0` on valid queries (`2` on tool errors); each `rules[]` entry carries `id`, `kind` (`blocking` / `protocol` / `advice` / `candidate`), `actionability` (`local-fix` / `guided-tradeoff` / `report-only`), `title`, `summary`, `body`, `evidenceBoundary`, `check`, `guardrails`, `fix`, `docsAnchor`, `docsUrl`. Passing multiple `file:line` locations reuses one scan, deduplicates locations in input order, and emits `locations[]` (each entry carrying `{ location, findings, candidates, advice, rules, … }`). Passing `--context` attaches factual `context` (`fileStatus`, `function`, `execution`, `controlFlow`, `callsAtLine`, `suppressions`, `unknowns`) per location without adding findings, candidates, or advice |

JSON scans and `why` also summarize unresolved third-party modules (up to five
names), limited inference and the follow budget on **stderr** when any apply.
These limits describe the scan, not necessarily the selected location. They
can apply even with `complete=true`, no `environment.note` and exit `0`.
Read stdout alone as JSON. Text and Markdown scans show the summary up front.

If a staged scan detects conflicting unstaged edits to tracked analysis inputs,
or independent scan roots would produce duplicate IDs or ambiguous diagnostic
paths, the command exits 2 with an error instead of emitting a merged report.
Merged reports combine inference and follow limits. The interpreter and import
counts describe the root with unresolved third-party modules, or the first
root when none are unresolved. Scan separately for each environment's details.

## Diagnosis and repair hints

`schemaVersion` remains **2**. Every finding, candidate, and advice item,
including a location-less candidate, keeps `fix`, its string `hint`, and its
stable `fixGroupId`. An empty hint is `""`, not `null` or an omitted field. It
means the scan recommends no edit; the diagnosis, evidence, tier, ids, and
exit-code semantics remain intact. A shared `fixGroupId` groups diagnostics,
not a proven repair that resolves them all.

Non-empty repair hints are limited to `sync-with-async-cm` and
`sync-for-async-iterable`: a local correction selects the supported async-only
protocol on the same object, only inside an already-async function. A sync
helper reached from an async entry still receives the diagnosis, but no hint
requiring an API conversion. This is not a claim of a globally optimal repair.

`why` limits rule-level repair text to corrections present in the selected
diagnostics. Its `rules[].fix` remains a string, empty when no selected
diagnostic establishes a correction for that rule.

`offload-has-async-twin` records same-package async-symbol availability in the
scanned environment. Its `performance` category remains for compatibility,
not as a measured performance result or a recommendation to replace a safe
offload. Its repair hint is empty.

## Reachability summaries

`sinkSites[].findingCount` and `entryCount` count the analyzed finding chains
and async entries reaching a site. Optional `chokePoint*` fields identify a
shared intermediate hop in those chains. These are reachability summaries,
not predictions of how many findings an edit will clear.

`syncCallerCount` counts distinct sync-only project callers reaching the site's
sync helper in the analyzed graph, directly or through sync helpers.
`sampleSyncCaller` is one observed call location, not a complete caller list.
Zero or omitted counts do not prove that no synchronous callers exist:
external, dynamic, or otherwise unresolved callers may be absent from the
graph. Neither these counts nor `complete=true` establish complete caller
coverage or permission to convert an API to async.

## Condition tags

Emitted only when proven. `unconditional` / `all-paths` never accompany
`if`/`else`/`try`/`match` guards, early-exit guards, or comprehension `if`
filters on the same hop. Literal-constant conditions prune dead branches
(`if False`, `if TYPE_CHECKING`).

| Tag | Meaning |
| --- | --- |
| `unconditional` | No branch/try/match guard on the hop |
| `all-paths` | Reached on every path through the function (when proven) |
| `loop` | Under a loop |
| `async-branch` | Under an `if`/`else`/`try`/`match` (or similar) guard |
| `cache_miss_dependent` | Behind a module/global/nonlocal cache check, an attribute, subscript or `get_cache` check with a matching fill on the miss path, or inside a `functools.cache` / `lru_cache` helper (blocking sinks with this tag route to `candidates` with `reason: "cache-miss-dependent"`) |
| `no_running_loop_guard` | Under a proven “no running event loop” guard (nested-event-loop seeds with this tag are dropped) |
| `sync_entry` | FastAPI/Starlette sync `def` route (threadpool) — presentation only |

## Exit codes

Home for exit-code semantics (elsewhere link here):

| Code | Meaning |
| --- | --- |
| `0` | No findings and no unused suppressions (or `--fail-on none`) |
| `1` | Findings present (even if analysis is incomplete) and/or unused suppressions |
| `2` | Tool error only |

Incomplete analysis sets `complete=false` plus `skipped` / a stderr warning —
**not** exit 2. Candidates and advice never affect the exit code. `--fail-on none`
forces exit `0` on findings/unused suppressions while keeping exit `2` for tool
errors. `async-doctor why file:line` (both text and `--format json`) is an
inspection query: it applies inline suppressions first, exits `0` on valid
queries regardless of whether findings matched, and exits `2` on tool errors.

**Environment note policy:** no project venv and zero unresolved third-party →
silent. No project venv with unresolved third-party → activate/`VIRTUAL_ENV`
note. Active venv with ≥ 25% of third-party modules unresolved → “install
project deps/extras” note (does not tell the user to set `VIRTUAL_ENV` again).

## Health score

`score` is a deterministic `0..=100` summary computed by `Report::compute_score`
(`crates/async_doctor_core/src/report/score.rs`):

- `85..=100` (`Great`): only when `findings` and `unusedSuppressions` are empty (`100` when clean or when only performance/API-availability advice exists).
- `60..=84` (`Needs work`) and `0..=59` (`Critical`): weighted by unique `sinkSites`, affected-entry spread, unused suppressions, and capped correctness-advice penalty (performance advice never deducts from `score`).
