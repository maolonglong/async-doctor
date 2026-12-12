# Paired repair holdout

Use `--check-fixtures` on every change. Use `--holdout` to score the 12 original holdout repositories and `--all` to [compare all 153 PRs](async-prs.md#compare-all-153-prs). **The first holdout run was blind. These cases now measure regressions.** Keep the next blind sample separate from both this set and the [141 development PRs](async-prs.md).

## CI checks each repair offline

```sh
cargo build --locked -p async_doctor
python3 scripts/pr_corpus.py --check-fixtures --binary target/debug/async-doctor
```

The 48 [original examples](../fixtures/paired_repairs) cover 11 rules: 40 findings, five candidates, one advice case and two negatives. Twelve take their labels from the [holdout](async-prs-holdout.jsonl). The other 36 come from a [selection of development PRs](async-prs-fixtures.csv). The scanner reads all examples in one cold scan with an empty Python environment. No upstream checkout, package installation or execution of the examples is required.

Keep the original label when reducing a PR to a small stdlib example. Three development PRs require review and have **fixture-only** expectations: `coroutine_condition` and `negated_check` supply a known coroutine in a boolean test, and `dual_context` implements both context manager protocols. Those examples do not relabel the original repositories.

Each file defines `before`, `after` and `control`. Only `before` may produce the labeled rule, and only at the specified tier. `after` and `control` must stay clean. A `negative` example must stay clean throughout. By default the check compares sets of entry, tier and rule per file, ignoring duplicate paths to the same operation, line numbers, IDs and wording. Losing one finding and adding another in a different entry fails even if totals stay flat.

[`token_lock`](../fixtures/paired_repairs/token_lock.py) also has the [exact short-lock expectation](async-prs.md#reproduce-a-pair). The checker reads the `before` definition and its single `with` expression from the fixture AST. It requires exactly one `blocking-lock` candidate there, with `reason: "short-lock"` and `fix.hint: ""`. A second ID for that operation fails.

## Full replay measures one changed site and one unchanged control per PR

Use a fresh output directory, Git, and Python 3.13. `--verify` also requires authenticated `gh`. The existing [single-PR replay](async-prs.md#reproduce-a-pair) works with either manifest.

```sh
python3 scripts/pr_corpus.py --verify 'SJK-py/backplaned-agents#117'
python3 -m venv --without-pip bench/.repos/empty
python3 scripts/pr_corpus.py --holdout --binary target/debug/async-doctor \
  --python bench/.repos/empty --out bench/.repos/holdout-1 > bench/.repos/run-1.jsonl
```

Each JSON line names a family, PR, status and errors. Compare runs by `family`, with the same Python environment. Inspect `<out>/<family>/{before,after}.json` for evidence. Full projects can have unrelated diagnostics, so only chain steps covering the labeled file and line count. `inFunction` is context, never a substitute for the labeled site.

- `match`: the target appears only at the expected tier before and disappears after. For `negative`, the target is absent on both sides. The control's forbidden rule must be absent at every tier on both sides.
- `mismatch`: a measured site violates that contract. Inspect resolution and attribution before calling it a scanner bug.
- `unmeasured`: a checkout, anchor or scan failed, a report was incomplete, or the target was excluded by Git, had limited inference, or the scan had no async entries. No credit for an absent alarm in these cases. A complete report alone cannot prove every import or entry resolved.

`--holdout` exits 0 for all matches, 1 for mismatches, 2 if any pair was unmeasured. The initial replay exits **2**. Pull requests run only the offline suite. Weekly and manual CI compare observations with the baseline, so a known miss does not continually fail CI.

## First observations: 10 matches, one miss, one excluded file

On 2026-12-12, the Linux x86-64 release build of the working tree based on `0fa4a8e` scanned both revisions with the same empty CPython 3.13.5 environment. All 12 pairs produced complete reports; every repository had unresolved imports. Of nine finding targets, seven matched before only, one missed and one was excluded. The candidate, advice and negative matched. No target remained after and no control fired among the eleven measured pairs. This purposive sample cannot estimate population accuracy.

| Family | Upstream PR | Before expectation | Full replay |
| --- | --- | --- | --- |
| [child_reap](../fixtures/paired_repairs/child_reap.py) | [verifiers#1816](https://github.com/PrimeIntellect-ai/verifiers/pull/1816) | `blocking-subprocess` on a waiting `waitpid` | match |
| [console_input](../fixtures/paired_repairs/console_input.py) | [AgentWatch#86](https://github.com/Shinraya-Tech-Labs/AgentWatch/pull/86) | `blocking-file` on a terminal prompt | match |
| [coroutine_stream](../fixtures/paired_repairs/coroutine_stream.py) | [backplaned-agents#117](https://github.com/SJK-py/backplaned-agents/pull/117) | `unawaited-coroutine` in `async for` | mismatch |
| [distribution_version](../fixtures/paired_repairs/distribution_version.py) | [givenergy-hass#166](https://github.com/dewet22/givenergy-hass/pull/166) | `blocking-file` on installed package metadata | match |
| [dns_lookup](../fixtures/paired_repairs/dns_lookup.py) | [taskmanager#297](https://github.com/brooksmcmillin/taskmanager/pull/297) | `blocking-socket` on synchronous DNS | match |
| [glob_consumption](../fixtures/paired_repairs/glob_consumption.py) | [beatify#526](https://github.com/mholzi/beatify/pull/526) | `blocking-file` on directory iteration | unmeasured |
| [memory_zip](../fixtures/paired_repairs/memory_zip.py) | [ge-spot#79](https://github.com/enoch85/ge-spot/pull/79) | negative: no `blocking-file` on `BytesIO` | match |
| [optional_unlink](../fixtures/paired_repairs/optional_unlink.py) | [wikimind#427](https://github.com/manavgup/wikimind/pull/427) | candidate: `blocking-file` with `missing_ok=True` | match |
| [pty_write](../fixtures/paired_repairs/pty_write.py) | [hermeshq#35](https://github.com/jpalmae/hermeshq/pull/35) | `blocking-file` on a PTY write | match |
| [smtp_closure](../fixtures/paired_repairs/smtp_closure.py) | [lnbits#3988](https://github.com/lnbits/lnbits/pull/3988) | `blocking-socket` on SMTP connection | match |
| [task_retention](../fixtures/paired_repairs/task_retention.py) | [khora#1208](https://github.com/DeytaHQ/khora/pull/1208) | advice: `dangling-task` on an unretained task | match |
| [thread_join](../fixtures/paired_repairs/thread_join.py) | [N.E.K.O#842](https://github.com/Project-N-E-K-O/N.E.K.O/pull/842) | `blocking-lock` on a timed join | match |

The offline examples all matched. They isolate the operation, so they do not test upstream discovery, framework wiring or every caller. In particular:

- The stream receiver comes from `state: Any`. Both [local](https://github.com/SJK-py/backplaned-agents/blob/51d140777d355464795ffbb3bf9abd707afc142e/bp_router/storage/local.py#L99-L113) and [S3](https://github.com/SJK-py/backplaned-agents/blob/51d140777d355464795ffbb3bf9abd707afc142e/bp_router/storage/s3.py#L268-L277) implementations return an iterator from a coroutine. The example supplies the receiver type. Do not infer the protocol from the method name alone.
- Beatify's [ignore rule](https://github.com/mholzi/beatify/blob/71449036649077f720c8c001ac9644b27c9210ab/.gitignore) excludes the tracked `custom_components/beatify/` directory. Both scans had zero async entries. Scanning the two pinned `playlist.py` files in isolation produced `blocking-file` at line 190 before only. That separate probe does not replace the full replay.

## Freeze new labels before running the scanner

1. Search merged Python PRs in a fresh time window (this set: January through June 2026). Search titles and bodies for operations and symptoms such as `thread.join`, `strong reference` and `missing await`. Select non-forks, one repository and one distinct repair family per case. A family identifies the operation and failure mechanism, not just `to_thread` or the rule ID. Exclude ports and backports. Check older unlabeled families manually.
2. Read the patch and both pinned sources. Choose one production operation in the same `async def` on both sides, plus a different unchanged call and a specific forbidden rule. Confirm the merge's first parent actually contains the problem. For example, [AgentWatch#92](https://github.com/Shinraya-Tech-Labs/AgentWatch/pull/92) already had the fix in its parent, so only #86 counts.
3. Record pins, side-specific anchors, rationale and tier in JSONL. Write a small original stdlib example named `<family>.py`. Keep the trigger and the nearest safe contrast. Document differences from upstream. Never vendor upstream code or snapshots of scanner output as labels.
4. Run `python3 scripts/pr_corpus.py --verify 'owner/repo#number'` per PR. Freeze labels and environment before the first scan. Record misses and exclusions alongside matches. Review new `--all` observations before adding the baseline rows, then run `python3 scripts/pr_corpus.py` to validate all pins offline. Once results inform a rule change, keep that case as a regression; use fresh repositories and repair families for the next blind measurement.
