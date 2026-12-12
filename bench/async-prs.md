# Paired Python async repairs

[The manifest](async-prs.jsonl) contains **141 merged PRs from 130 repositories**, dated September 2019 through December 2025. Each row points to one changed production Python call or context/iteration expression in the same `async def` before and after the fix. Use it to ask whether a particular diagnostic distinguishes the two versions. It is not a list of 141 findings or 141 reproduced runtime failures.

Keep this development corpus separate from the [2026 holdout and offline regression suite](holdout.md). Only the [full comparison](#compare-all-153-prs) combines both manifests. The selection and historical smoke results describe development PRs alone.

| Repair in the merged code | PRs | What the pair distinguishes |
| --- | ---: | --- |
| Await an existing call | 74 | Discarding a coroutine vs awaiting it; using an awaitable as a value is tracked separately. |
| Move work to a worker | 35 | Executing the operation on the loop vs passing a callable to an executor. |
| Use an async API | 32 | Blocking sleep, disk, database, HTTP, subprocess, lock/queue, nested `asyncio.run`, or sync `with` on an async context manager vs an async/yielding implementation. Adding `await` as part of switching clients is not a pre-existing missing `await`. |

## How the sample was selected

Three benchmarks informed different decisions. [BugsInPy](https://dl.acm.org/doi/10.1145/3368089.3417943) isolates a real fix and a triggering test. [SWE-bench](https://arxiv.org/html/2310.06770) separates PR retrieval from execution filtering and tests the same behavior on both revisions. We keep those evidence levels separate: a source-confirmed pair can be useful for static analysis without a passing installation or a timing probe. [NIST SATE](https://doi.org/10.6028/NIST.SP.500-326) measures whether a detector distinguishes a bad site from its good counterpart. That is why this corpus identifies calls and control sites rather than comparing whole-repository scores.

1. **Discover.** On 2026-12-11, search GitHub PRs with `is:pr is:merged language:Python in:title merged:<2026-01-01`. Use the quoted phrases below as separate searches. Fetch a bounded first page (15–70 results, fewer when GitHub times out), before inspecting scanner output. Search results are mutable; the manifest is the frozen sample.
2. **Filter.** The 22 searches returned 771 hits, 719 distinct URLs. Exclude forks, PRs touching more than 30 files, explicit backports/cherry-picks and unavailable merge commits. Within each query prefer higher-starred repositories and take at most four PRs per repository. Inspect the merge-commit patches of the remaining 621 candidates. Propose a removed call and an added awaited/async call in the same changed hunk of a non-test `.py` file. Reject missing/truncated evidence, examples and docs; parse both full files and require the same enclosing async function and call location on both sides. This yielded 217 proposed pairs.
3. **Adjudicate.** Read the call expressions, surrounding code, repair and PR intent. Check that the two calls address the same operation. Reject unrelated edits, intentionally scheduled coroutines misidentified as discarded, and repeated fixes on release branches. Keep one site per PR, even if the patch repairs several chains. Cross-check the 132 selected keys against the earlier five-round evaluation: no overlap with its 36 upstream PR keys. Its issue-derived and composite fixtures are not counted here.
4. **Verify.** For every retained PR, check GitHub's `merged_at` and `merge_commit_sha`, the commit's first parent, and the removed/added source lines in the PR's own changed-file patch. Check both pinned blobs, function scopes and call expressions independently of the scanner. Bare-coroutine finding labels require an expression statement on the old side and an `await` on the new side. This confirms the source change, not the latency or behavior of an unresolved dependency.

Search terms (each semicolon separates queries):

- Symptoms: `"blocking sleep"`; `"blocking I/O"`; `"blocking io"`; `"blocking calls"`; `"blocking the event loop"`; `"blocking requests"`; `"blocking file"`; `"blocking subprocess"`; `"blocking" "database"`; `"blocking" "dns"`; `"blocking" "SSL"`; `"blocking" "sqlite"`.
- Repairs/protocols: `"time.sleep" "asyncio.sleep"`; `"run_in_executor"`; `"asyncio.to_thread"`; `"missing await"`; `"unawaited coroutine"`; `"subprocess" "asyncio"`.
- Additional strata: `"blocking call" repo:home-assistant/core`; `"missing await"` with merge dates 2020–2022 and 2023–2024 separately; `"event loop" "block"` with merge dates 2020–2024. The date strata replace the default date filter.

## What the labels mean

`pr` is the case-insensitive `owner/repo#number` key; its PR URL is `https://github.com/owner/repo/pull/number`. `title` and `merged_at` identify the upstream decision. `before` is the **first parent of the recorded merge commit**; `after` is that commit. For rebases this may isolate the last integrated commit rather than the entire topic branch. Include such a pair only when that actual delta contains the selected repair. Never substitute today's base branch, the PR head or a closing issue number.

`path` is relative to the repository root, `function` includes enclosing classes/functions, and each `*_line` is the 1-based start line of `*_call` on that side. Open `https://github.com/owner/repo/blob/SHA/path#Lline` to inspect a site. The call may be a helper leading to the sink. `change` labels the repair; `tier` and `rule` describe **what to evaluate before the fix**, not what a particular binary emitted:

| Before tier | Sites | Evaluation contract |
| --- | ---: | --- |
| `finding` | 92 | Target the specified blocking/protocol rule if the environment resolves the evidence chain. On the fixed side that operation should no longer produce that finding on the loop. |
| `candidate` | 6 | Two metadata checks, one `mkdir(exist_ok=True)`, and three context-managed `with threading.Lock()` acquisitions (`short-lock`). Inspect candidates and their reasons. A hard finding would overstate the evidence. |
| `review` | 43 | A real repair without a hard-rule oracle. Examples include a coroutine used as a condition, nested awaitables returned to callers, a dual sync/async context manager (`httpcore.Trace`), and a synchronous SDK whose implementation is unresolved. `rule` is null; exclude from finding recall and check `note`. |

Ten rows also contain an unchanged `control` in the same file, with its own function, call or context expression, line on each side, forbidden finding rule and rationale. They cover an awaited retry sleep, an offloaded blocking queue poll, an inherited `get_nowait`, an in-memory `BytesIO`, a YAML helper already passed to an executor, an `anyio.Lock` / `asyncio.Lock` entered with `async with`, an `httpx.AsyncClient` context, an `async with Trace(...)`, and an awaited `asyncio.gather(...)`. These are local pass-to-pass controls. Neither an entire fixed checkout nor an unreported dynamic call is a labeled negative. `advice` is a separate diagnostic tier, never a successful finding match.

## Reproduce a pair

From the async-doctor repository root, use Python 3.13 (the version used to parse these pinned sources). Offline validation runs in the existing `scripts/tests` suite. `--verify` needs an authenticated `gh` with public repository read access; replay needs Git and a scanner binary, but does not install or import upstream packages.

```sh
python3 scripts/pr_corpus.py
python3 scripts/pr_corpus.py --verify 'Lightning-AI/LitServe#633'
cargo build --locked -p async_doctor
python3 -m venv --without-pip bench/.repos/pr-env
python3 scripts/pr_corpus.py 'Lightning-AI/LitServe#633' \
  --binary target/debug/async-doctor --python bench/.repos/pr-env \
  --out bench/.repos/litserve-633
```

Use a **new output directory** for each pair. Replay fetches the pinned trees, checks the first-parent relation and anchors, and uses a separate cold cache per side. It writes `before.json`, `after.json`, stderr and scanner exit codes. The `atSite`/optional `atControl` output groups rules by diagnostic tier when a chain step touches the exact file and side-specific line. Replay accepts scanner exit 0 or 1 and requires complete, untruncated, full-scope reports via `scripts/audit_compare.py`; command success alone does **not** mean the expected rule matched. Inspect the chain for multiline calls, worker boundaries and `open`/read/write findings attributed to the earlier `open`. An exact-line miss is not automatically a false negative.

**Exact short-lock expectation.** The three candidate `blocking-lock` API repairs (`fal-ai/fal#354`, `modelcontextprotocol/python-sdk#1151`, `natekspencer/pylitterbot#182`) replace `with` with `async with`. Before the change, `atSite.operations` must contain exactly one `blocking-lock` candidate with `reason: "short-lock"` and `fix.hint: ""`. Its entry must match the pinned file, qualified function and source definition line (`entryLine`), and its single chain step must match the file, line and lock expression. IDs do not matter. No diagnostic may touch the fixed anchor. Unrelated operations elsewhere are not scored; the usual control checks still apply. Single-PR replay of these cases exits 1 on a mismatch and 2 if unmeasured.

For a dependency-aware evaluation, supply a prepared, external environment for that project and record Python version, OS, dependency lock and scanner revision. If the repair changes dependencies, establish a compatible environment for both sides or document separate pins and the resulting confound. Treat absent dependencies, skipped files, timeouts and interrupted scans as unknown. To compare two scanner versions, keep the source side and environment fixed and run `python3 scripts/audit_compare.py diff old/before.json new/before.json --strict` (and separately for `after`). To measure timing or cold/warm parity, use `bench/run.sh` and `bench/repos.toml`; this corpus does not change that benchmark.

## Compare all 153 PRs

Weekly and manual CI replay 141 development PRs and 12 holdout PRs in an empty CPython 3.13.5 environment. To reproduce on Linux, use a new output directory and the release binary:

```sh
cargo build --locked --release -p async_doctor
mkdir -p bench/.repos
python3 scripts/pr_corpus.py --all --out bench/.repos/replay-1 > bench/.repos/replay-1.jsonl
diff -u bench/async-prs-baseline.csv bench/.repos/replay-1/observations.csv
```

The [baseline](async-prs-baseline.csv) records observations, **not expected behavior**. Each PR has a fingerprint of its pins, labels and anchors. The comparison checks all rule/tier sets at each changed site and available control on both sides. It does not compare unrelated sites, messages, counts or full chains. A blank measured cell means no diagnostic at that anchor; a blank control cell may also mean the manifest has no control. `!` denotes an unmeasured side. The JSONL retains the reason and skipped files.

`--all` exits 0 for unchanged observations, 1 for changes (including improvements), or 2 for newly unmeasured cases or execution failures. It also enforces the short-lock expectations independently: even an identical baseline cannot waive a mismatch (1) or an unmeasured lock pair (2). A failed fetch, lost anchor, invalid report or scanner process failure cannot be accepted as a baseline. Inspect the CI artifact `pr-replay`, reproduce differences individually, and update only reviewed rows. Keep the labels independent of scanner output. Offline validation checks the baseline fingerprints against both manifests.

The first Linux x86-64 release run on 2026-12-12 produced **72 matches, 34 mismatches, 42 review cases and 5 unmeasured pairs**. Among 97 measured finding targets, 63 matched the expected tier alone, 31 lacked the target at the old anchor and three had both a finding and a candidate for the same rule there. All seven candidates, one advice case and one negative matched. No measured fixed anchor or unchanged control had diagnostics. Both sides of all 148 measured pairs had unresolved third-party imports. These counts measure changes in this environment, not general accuracy.

Four pairs had incomplete reports (`Azure/azure-sdk-for-python#24370` and `#43606`, `nanome-ai/nanome-lib#262`, `Zeus-Eternal/AI-Karen#592`). Git ignored the target in `mholzi/beatify#526`. They receive no credit. A `review` row still participates in the comparison without assigning credit for a specific rule.

## Historical smoke observations

[The smoke observations](async-prs-smoke.csv) are separate from the labels. On Linux x86-64 with CPython 3.13.5, we built async-doctor 0.1.10 (refreshed through `a5f09dd` from the initial `615bdbd` snapshot) using the locked dev profile. Both sides used the same empty `venv --without-pip`, with no upstream dependency installation, and full-repository scans. We selected the original 106 PRs whose repository size in the GitHub API was at most 150,000 KiB at collection time plus the 9 blind-spot expansion PRs (115 attempted rows total; the remaining 26 large-repo rows stay `not-run`). `paired` means both reports passed strict validation. Every completed pair had unresolved third-party imports on at least one side; the CSV records counts per side. A blank diagnostic column in a paired row means no chain matched that tier at the anchor. In an unpaired row it means **no measurement**.

- **114 pairs completed.** Among the 73 completed `finding` pairs, the target rule matched the old anchor only in **49** (up from 41/68 at `615bdbd`, adding `heimgewebe/chronik#111`, `sustainet-guardian/aletheia-probe#153`, `vaamb/gaia#150`, `NVIDIA-AI-Blueprints/vulnerability-analysis#143`, `pablovin/Shrecknet#391`, `snowby666/poe-api-wrapper#201`, `weaviate/weaviate-python-client#1270`, and `Powder-03/DocuLearn_AI#11`) and neither anchor in 24. All **4/4** completed `candidate` pairs produced their target rule as a candidate only before the fix (one `blocking-file` metadata check and three `blocking-lock` `short-lock` `with threading.Lock()` pairs: `fal-ai/fal#354`, `modelcontextprotocol/python-sdk#1151`, and `natekspencer/pylitterbot#182`). The other 37 completed pairs are `review`: four boolean-condition coroutine pairs (`idoneam/Canary#638`, `ms-jpq/chadtree#324`, `RedHatInsights/vulnerability-engine#1630`, `tnoff/discord-bot#95`; plus `home-assistant/supervisor#3844` verified separately) now hit `unawaited-coroutine` before-only since `09d2fe0`, `NVIDIA/NeMo-Agent-Toolkit#935` now completes both sides cleanly in ~1.1s since `a5f09dd`, and dual-CM `encode/httpcore#849` stays clean on both sides. No forbidden finding appeared on either side of the ten unchanged controls. These are observations in this environment, not population precision or dependency-complete recall.
- **Dependency-aware subset ([async-prs-deps.csv](async-prs-deps.csv)).** We replayed 17 of the same `finding` pairs with their target libraries installed (`requests`, `openai`, `sqlalchemy`, `redis`, `pyyaml`, `aiohttp`, `websockets`, `python-telegram-bot`, `discord.py`, `disnake`, `google-api-python-client`, `httpx`, `async-timeout`). Eleven matched at the exact anchor before the fix and none after. `Powder-03/DocuLearn_AI#11` also matched in the refreshed empty environment, so installing dependencies recovered **10 of the 16 misses** in this subset, including `Harmony-Libs/aioharmony#55`.
- **Six exact-anchor misses with dependencies.** `SpanPanel/span#85` (`yaml.dump` inside `with open(...)`) matched `blocking-file` on the enclosing `open(...)` line inside the same function (`inFunction`, cleared after the fix). The remaining five misses are two framework/version typing limits (`grillazz/fastapi-sqlalchemy-asyncpg#25`, `Eixix/sili-telegram-bot#92`) and three untyped/dynamic boundaries (`GIRBot#25`, `captain_webhook#86`, `sequel#28`).
- **One attempt is unscored.** `nanome-ai/nanome-lib#262` contains non-parseable Python templates in the old tree and does not yield a complete pair. The remaining 26 PRs have source verification only in this smoke snapshot.
- **One behavioral reproduction.** For [nanome-lib#262](https://github.com/nanome-ai/nanome-lib/pull/262), run `python3 -I bench/probes/nanome_sleep.py /path/to/pinned/nanome/util/asyncio.py` on each revision. This reviewed stdlib-only upstream module catches a callback exception. The parent emits `coroutine 'sleep' was never awaited` and the probe exits 1. The fix lets another event-loop callback run before the handler returns, emits no such warning and exits 0. This is a local probe of the upstream code, not an upstream test suite result. Do not execute arbitrary downloaded PR code with this probe.

## Additional dependencies recover four of the other eight misses

Replaying the same 114 pairs with the published Linux x86-64 v0.2.0 binary reproduced the 49/73 empty-environment result and 11/17 with the target libraries. For the eight misses outside that subset, these additional `--python` environments yielded four more before-only matches. None matched after. They are static resolution probes using wheels installed with `--no-deps`, not runnable upstream environments.

| Additional environment | Target finding before only | Neither anchor |
| --- | --- | --- |
| CPython 3.13.5 | `alandtse/tesla#1030`, `tadasdanielius/daikin_altherma#18`, `zlalvani/discord-sound-streamer#46` | `bdeland/TowerIQ#8`, `dbt-labs/dbt-mcp#466`, `defog-ai/introspect#34`, `localstack/localstack#6123` |
| CPython 3.11.16 | `Injabie3/lui-cogs-v3#4` | None |

The 3.13 environment contained `aiohttp==3.14.5`, `async-timeout==5.0.1`, `dbt-sl-sdk==0.13.0`, `defog==0.63.0`, `fastapi==0.115.14`, `homeassistant==2024.8.1`, `lavaplay.py==1.0.12a0`, `pyaltherma==0.0.13`, `pydantic==2.14.4`, `requests==2.34.2`, and `werkzeug==3.1.3`. The 3.11 environment contained `red-discordbot==3.5.25` and `discord.py==2.7.1`; an empty 3.11 control also missed both anchors. `defog-ai/introspect#34` produced file and HTTP candidates, not the target `blocking-db` finding.

Across the two subsets, **14 of the 24 empty-environment misses** became before-only matches. The resulting 63 distinct matches out of 73 combine environments selected after inspecting misses. Do not report that union as single-environment recall or a scanner improvement.

For future measurements, count one decision per labeled pair. Report before hits, fixed-side alarms and pairs distinguished, with denominators for evaluable sites; report candidates, advice, unknowns and exclusions separately. Review unexplained alarms outside the labeled sites before calling them false positives. Title search and small, same-function patches favor explicit fixes and miss callback registration, cancellation, multi-file data flow and fixes described only in issues. Split future development and holdout sets by repository and repair family (including ports/backports), not by warning or random line. Expand by linked issues and historical date strata before drawing conclusions about tool-wide accuracy.
