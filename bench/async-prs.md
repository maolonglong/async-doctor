# Paired Python async repairs

[The manifest](async-prs.jsonl) contains **132 merged PRs from 122 repositories**, dated September 2019 through December 2025. Each row points to one changed production Python call in the same `async def` before and after the fix. Use it to ask whether a particular diagnostic distinguishes the two versions. It is not a list of 132 findings or 132 reproduced runtime failures.

| Repair in the merged code | PRs | What the pair distinguishes |
| --- | ---: | --- |
| Await an existing call | 74 | Discarding a coroutine vs awaiting it; using an awaitable as a value is tracked separately. |
| Move work to a worker | 35 | Executing the operation on the loop vs passing a callable to an executor. |
| Use an async API | 23 | Blocking sleep, disk, database, HTTP or subprocess work vs a yielding implementation. Adding `await` as part of switching clients is not a pre-existing missing `await`. |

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
| `finding` | 87 | Target the specified blocking/protocol rule if the environment resolves the evidence chain. On the fixed side that operation should no longer produce that finding on the loop. |
| `candidate` | 3 | Two metadata checks and one `mkdir(exist_ok=True)`. Inspect `blocking-file` candidates and their reasons. A hard finding would overstate the evidence. |
| `review` | 42 | A real repair without a hard-rule oracle. Examples include a coroutine used as a condition, nested awaitables returned to callers, and a synchronous SDK whose implementation is unresolved. `rule` is null; exclude from finding recall and check `note`. |

Five rows also contain an unchanged `control` in the same file, with its own function, call, line on each side, forbidden finding rule and rationale. They cover an awaited retry sleep, an offloaded blocking queue poll, an inherited `get_nowait`, an in-memory `BytesIO` and a YAML helper already passed to an executor. These are local pass-to-pass controls. Neither an entire fixed checkout nor an unreported dynamic call is a labeled negative. `advice` is a separate diagnostic tier, never a successful finding match.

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

For a dependency-aware evaluation, supply a prepared, external environment for that project and record Python version, OS, dependency lock and scanner revision. If the repair changes dependencies, establish a compatible environment for both sides or document separate pins and the resulting confound. Treat absent dependencies, skipped files, timeouts and interrupted scans as unknown. To compare two scanner versions, keep the source side and environment fixed and run `python3 scripts/audit_compare.py diff old/before.json new/before.json --strict` (and separately for `after`). To measure timing or cold/warm parity, use `bench/run.sh` and `bench/repos.toml`; this corpus does not change that benchmark.

## What was actually exercised

[The smoke observations](async-prs-smoke.csv) are separate from the labels. On Linux x86-64 with CPython 3.13.5, we built async-doctor 0.1.10 at `846229c` using the locked dev profile (refreshed from the initial `615bdbd` snapshot). Both sides used the same empty `venv --without-pip`, with no upstream dependency installation, and full-repository scans. We selected the 106 PRs whose repository size in the GitHub API was at most 150,000 KiB at collection time; the CSV fixes that selection for replay. `paired` means both reports passed strict validation. Every completed pair had unresolved third-party imports on at least one side; the CSV records counts per side. A blank diagnostic column in a paired row means no chain matched that tier at the anchor. In an unpaired row it means **no measurement**.

- **105 pairs completed.** Among the 68 completed `finding` pairs, the target rule matched the old anchor only in **44** (up from 41 at `615bdbd`, adding `heimgewebe/chronik#111`, `sustainet-guardian/aletheia-probe#153`, and `vaamb/gaia#150`) and neither anchor in 24. The completed `candidate` pair produced `blocking-file` as a candidate only before the fix. The other 36 completed pairs are `review` (including `NVIDIA/NeMo-Agent-Toolkit#935`, which previously hit the 135 CPU-second budget on `nat/plugins/mcp/utils.py`'s PEP 604 loop-`|` union blowup in `ty` and now completes both sides cleanly in ~1.1s). No forbidden finding appeared on either side of the five unchanged controls. These are observations in this environment, not population precision or dependency-complete recall.
- **Dependency-aware subset ([async-prs-deps.csv](async-prs-deps.csv)).** To separate missing third-party packages from scanner gaps, we replayed 16 of the remaining 24 empty-venv `finding` misses at `846229c` using a prepared venv containing their target libraries (`requests`, `openai`, `sqlalchemy`, `redis`, `pyyaml`, `aiohttp`, `websockets`, `python-telegram-bot`, `discord.py`, `disnake`, `google-api-python-client`, `httpx`). Nine turned green at the exact anchor (`before` only, zero `after` alarms), and `SpanPanel/span#85` (`yaml.dump` inside `with open(...)`) matched `blocking-file` on the enclosing `open(...)` line inside the same function (`inFunction`, cleared after the fix). The remaining 6 misses separate cleanly into one real rule gap (`Powder-03/DocuLearn_AI#11` calling `sqlalchemy` `Base.metadata.create_all`), two framework/version typing limits (`grillazz/fastapi-sqlalchemy-asyncpg#25`, `Eixix/sili-telegram-bot#92`), and three untyped/dynamic boundaries (`GIRBot#25`, `captain_webhook#86`, `sequel#28`).
- **One attempt is unscored.** `nanome-ai/nanome-lib#262` contains non-parseable Python templates in the old tree and does not yield a complete pair. The remaining 26 PRs have source verification only in this smoke snapshot.
- **One behavioral reproduction.** For [nanome-lib#262](https://github.com/nanome-ai/nanome-lib/pull/262), run `python3 -I bench/probes/nanome_sleep.py /path/to/pinned/nanome/util/asyncio.py` on each revision. This reviewed stdlib-only upstream module catches a callback exception. The parent emits `coroutine 'sleep' was never awaited` and the probe exits 1. The fix lets another event-loop callback run before the handler returns, emits no such warning and exits 0. This is a local probe of the upstream code, not an upstream test suite result. Do not execute arbitrary downloaded PR code with this probe.

For future measurements, count one decision per labeled pair. Report before hits, fixed-side alarms and pairs distinguished, with denominators for evaluable sites; report candidates, advice, unknowns and exclusions separately. Review unexplained alarms outside the labeled sites before calling them false positives. Title search and small, same-function patches favor explicit fixes and miss callback registration, cancellation, multi-file data flow and fixes described only in issues. Split future development and holdout sets by repository and repair family (including ports/backports), not by warning or random line. Expand by linked issues and historical date strata before drawing conclusions about tool-wide accuracy.
