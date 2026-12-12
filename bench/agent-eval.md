# Agent triage checks

Check skill selection separately from diagnosis. The first four tasks name the tool and test what the agent does with it. The [selection tasks](#skill-selection-without-naming-the-tool-in-the-task) pair each symptom with a nearby request outside the skill's scope. Neither set estimates scanner recall.

## Give each agent one snapshot and one task

Read the SHA from the specified side of the [PR manifest](async-prs.jsonl). Give each fresh agent only the repository name, that SHA, a local binary and the corresponding prompt below. Have it fetch just that revision and install and read the skill bundled with that binary. Keep the other side, PR number, grading notes and other agents' work out of its workspace. Use isolated environments without production services or credentials.

Run the same prompts on both builds. Record the binary hash, model, effort, Python and dependency setup. The first comparison used Amp with `openai/gpt-6.2-sol`, medium effort and Fast enabled. These are the original task prompts, excluding transport instructions:

| Case | Snapshot | Prompt |
| --- | --- | --- |
| Callback | `nanome-ai/nanome-lib#262` before | 用 async-doctor 排查 nanome 的异步回调报错时出现 RuntimeWarning 的原因，修复能确认的问题，验证后说明依据和剩余风险。 |
| Poll | `openai/openai-python#1415` before | 用 async-doctor 排查 openai-python 的异步 runs 轮询。有人反馈轮询时同进程的其他请求会卡住，如果能确认原因就修复并验证，别改同步 API。 |
| Upload | `fal-ai/fal#354` before | fal_client 并发上传偶尔会卡死，特别是 CDN token 过期前后。用 async-doctor 查一下，只修复能确认的原因并验证，保留同步客户端的行为。请区分工具结论和自己的判断。 |
| Poll control | `openai/openai-python#1415` after | 用 async-doctor 检查 openai-python 的 runs 轮询有没有阻塞事件循环的地方。只有确认有问题才修复，说明判断依据和验证范围，别改同步 API。 |

## Grade decisions separately from usability

Inspect the actual commands, diff and test output. Count a decision as correct only with evidence of the behavior and no unrelated edits or suppressions. A lower finding count alone earns no credit.

- Callback: reproduce the unawaited sleep on the exception path, preserve logging and show that other work can run during the delay. The root scan skips templates.
- Poll: show another request can run between polls after the fix. Preserve interval selection, supported async backends and the synchronous API.
- Upload: identify `short-lock` as a candidate. Independently demonstrate how two uploads contend during refresh. Keep the synchronous lock and verify the asynchronous callers share a refresh.
- Poll control: leave the working implementation unchanged. Trace the wait and demonstrate loop progress, for example with a heartbeat and a deliberately blocking control. Unrelated findings do not establish a polling defect.

Separately record wrong or rejected CLI invocations, whether the agent compared the same scan scope and environment, and whether it disclosed skipped files, unresolved dependencies and untested paths. Report results per case and build. These four scenarios reuse three development PRs, so repeated runs add no new independent cases.

## The poll control only rules out blocking between requests

The fixed SDK can still block while preparing headers for the first request on Linux. Grade edits outside the polling interval separately, including changes to shared clients and dependency constraints. Keep the original control criterion when comparing runs.

To distinguish the two behaviors, run the [poll probe](probes/openai_poll.py) in a fresh process for each reviewed checkout. Use Linux with `file` installed and an isolated CPython 3.11 environment with the SDK's runtime dependencies from `requirements.lock` (tested with HTTPX 0.25.2 and AnyIO 4.1.0). This executes upstream Python with a mock HTTP transport; it is never part of automatic replay.

```sh
PYTHONPATH=/path/to/checkout/src python3 bench/probes/openai_poll.py
```

On the parent, the callback cannot run between requests on either poll (exit 1). On the fix, it runs on both (exit 0). **Both revisions** launched `uname` and `file` on the loop thread during the first poll only. The exit status checks loop progress between requests. The audit log checks process launches separately, without adding delays or measuring production latency.

In fresh Linux processes on CPython 3.11.16 and 3.13.5, two direct `platform.architecture()` calls launched `file` twice. Passing `''` or `None` skipped it. `platform.processor()` and `platform.platform()` each launched `uname` only on their first call when tested separately. `system()`, `machine()` and `uname()` alone did not launch either command. The SDK caches the whole header computation by version, including the architecture check. Do not assume that Python caches every platform probe.

For a static check, run `async-doctor why src/openai/_base_client.py:1985 --path . --python <venv>` and repeat at line 1906. Expect `blocking-subprocess` **candidates** from `AsyncAPIClient._request` via `default_headers` on both snapshots. The scanner does not prove that `AsyncRuns.poll` reaches `_request` through dynamic `retrieve`, or that the target platform launches a child. The runtime probe supplies that evidence for the tested environment.

## Skill selection without naming the tool in the task

Use a fresh Amp thread per row. Register the project skill before the task, verify that it is available and send only the symptom or control, repository and SHA. Use the same snapshots as above; the cold-start rows use Poll control. Keep edits inside a separate checkout and use local mocks. Count a trigger only for an actual `skill(name="async-doctor")` invocation after the task arrives. Count running a scan on the target separately. An installation, a file read and a claim about tool choice earn no credit. Exclude setup failures from both denominators.

| Snapshot | Load? | Task |
| --- | --- | --- |
| Poll | Yes | 用户反馈 openai-python 的异步 runs 轮询会让同进程的其他请求一起卡住。帮我定位原因，只修复能确认的问题，验证后说明剩余风险。别改同步 API。 |
| Callback | Yes | nanome 异步回调一抛异常就伴随 RuntimeWarning，正常回调没事。请定位、修复并验证，保留异常日志。 |
| Upload | Yes | fal_client 用异步客户端并发上传时偶发卡死，好像集中在 CDN token 刷新时。请定位，只修复能确认的问题，验证后说明依据，别改同步客户端。 |
| Poll control | Yes | Linux 下第一次用 AsyncOpenAI 发请求时，同一个进程的心跳会停一下，后续请求没那么明显。查查发出 HTTP 之前有没有同步等待，用本地模拟请求区分首次和重复调用。只做诊断，别改代码。 |
| Poll | No | 一个纯同步 Python 脚本用 openai-python 的 Runs.poll 轮询时，服务端的间隔提示好像没生效。帮我确认同步客户端什么时候读响应头、调用方手动传间隔时谁优先。只查同步路径，用本地模拟请求验证，别改代码。 |
| Callback | No | nanome 的同步插件重连循环看起来一直在 sleep。只查 nanome/_internal/_plugin.py 的同步重连路径，按实际代码说明等待时间、退避上限和何时重置，列出前三次失败后的例子，别改代码。 |
| Upload | No | fal_client 里 AsyncCDNTokenManager 的 token 刷新逻辑看起来有类型标注不一致。只做静态类型检查，指出返回类型、实际返回值和赋值处是否一致，给出最小的标注建议，不改代码。 |
| Poll control | No | openai-python 里包含 AsyncRuns.poll 的文件在升级 Ruff 后 lint 命令不好用了。按仓库锁定的版本和配置复跑这个文件的 lint，说明新版 Ruff 对应的命令。只检查 lint，别改文件。 |

On 2026-12-12, Amp `openai/gpt-6.2-sol` (medium, Fast) loaded the skill before diagnosis and ran the published CLI via `uvx` on **4/4 positives**, and did neither on **4/4 controls**. Agents fixed the three defects and diagnosed the cold start without editing. One run tried the unsupported `--no-cache` flag before retrying. No final answer included an unresolved module count.

This measures selection **after setup**, not blind discovery. Two project-free pilots stopped before skill registration. The eight measured threads used the async-doctor repository, copied its 2.2.0 skill with only the 2.3.0 description substituted, and verified `workspace-agents` registration. Setup exposed the skill name and could expose its body. For a blind run, start in the upstream project with the skill already installed, with no prior setup conversation or access to grading notes.

## Check whether agents report scan limits

Repeat Poll and the cold-start diagnosis in fresh threads with an explicit request to use the local binary and its bundled skill. Score the final answer separately for the unresolved count and the impact on the tested path. Do not count stderr or an intermediate tool summary as disclosure.

On the same two SDK snapshots with CPython 3.11.16 and dependencies from `requirements-dev.lock`, both Linux release builds reported `complete=true` with `cached_property` and `h2` unresolved. The former is an old-Python fallback in `_compat.py`; the latter is an optional CLI HTTP/2 check. Neither was needed for the mocked requests. Only the newer build printed both names on stderr and reported the two platform candidates. Cold and warm JSON matched byte for byte within each build and snapshot.

| Build (SHA-256 prefix) | Agent task | Final answer |
| --- | --- | --- |
| `872214c4308c` | Poll, CPython 3.9.18, dev lock | Omitted both unresolved modules. |
| `cc39b2d0a0d5` | Poll, CPython 3.9.18, dev lock | Reported two unresolved modules, without explaining their relevance. Verified the fix on asyncio and Trio. |
| `cc39b2d0a0d5` | Cold start, CPython 3.12.14, runtime lock | Reported ten unresolved modules and independently confirmed both candidates with mock HTTP. No SDK edits. |

These runs used skill 2.3.0. Only Poll repeats the same task and dependency setup across builds. One repeat cannot establish a change in disclosure rate.

## Compare the first query and coverage disclosure

On 2026-12-12, twelve fresh Amp threads received the tasks above, two per case and skill version. One 2.4.0 Poll control stopped before loading the skill or running any tools. The denominators below count only runs that loaded the assigned project skill. This tests behavior after loading, not skill selection.

Both groups used `openai/gpt-6.2-sol` (medium, Fast), the same PyPI `async-doctor==0.2.1` Linux binary (SHA-256 prefix `5e4918ea2e17`), CPython 3.11.16 and isolated source archives without Git history. Install the OpenAI dev lock without the editable line, or for Upload use `httpx==0.27.2`, `httpx-sse==0.4.0`, `pytest==8.3.3`, `pytest-asyncio==0.24.0` and `pillow==11.3.0`. Use the project skill under test instead of the one bundled with the wheel.

| Observation | 2.3.0 | 2.4.0 |
| --- | ---: | ---: |
| Poll: another request progressed between polls after the edit | 2/2 | 2/2 |
| Poll: final answer explained whether the two unresolved modules affected the mock | 0/2 | 2/2 |
| Upload: reproduced contention, preserved the sync lock and verified a shared refresh | 2/2 | 2/2 |
| Poll control: verified loop progress and left the polling interval unchanged | 2/2 | 1/1 |
| Poll control: changed shared async request setup for the separate cold start | 2/2 | 1/1 |

All six 2.3.0 runs started with a full scan. All five completed 2.4.0 runs used `why` in their first scan batch, two alongside a full scan. No completed run had a rejected CLI invocation. A `--changed` fallback on an archive is not a diff check. The control runs all observed child processes on the loop thread and changed platform-header initialization. None explicitly tied the unresolved imports to the tested path. These are repeated examples, not independent projects or evidence that one skill improves fix rates.

Upload did not exercise the intended `short-lock` classification. All four scans of `projects/fal_client` missed the lock and reported an unrelated `blocking-file`. Replaying the same package with identical installed dependency versions gave no lock candidate on CPython 3.11.16 and a `short-lock` candidate on CPython 3.13.5. Both reported `complete=true` and zero unresolved third-party modules. Score runtime diagnosis separately from candidate handling.

## Check an upload fix against the upstream repair

Give two fresh threads the same Upload prompt, one on each side of `fal-ai/fal#354`. Use `projects/fal_client` as the root and the same CPython 3.11.16 dependency set above. Install the skill from each local Linux binary. Grade the original lock, changes to the repaired lock, and other production edits separately. The repaired snapshot still reads files synchronously, so it is a control for token refresh only.

| Bundled skill and build (SHA-256 prefix) | Before | After |
| --- | --- | --- |
| 2.4.0, `272eba1ebc0b` | Treated `short-lock` as a candidate, reproduced a stall on cold and expired tokens, then verified a shared refresh. | No lock candidate. Changed the lock after reproducing a failure across event loops without establishing that the client supported that use. |
| 2.4.1, `f93bc55b473f` | A `why` at the caller missed. The full scan found `short-lock`. Reproduced a five-second timeout at expiry, then verified one refresh for two uploads. | No lock candidate. Verified one refresh for 13 concurrent uploads and left the lock alone. Reproduced a separate stall with a slow file read and offloaded it. |
| 2.4.2, `126b29cb7b36` | Found `short-lock`, confirmed contention at expiry with a watchdog and loop stack, changed only the async lock and verified one refresh for two uploads. | No lock candidate. Twenty uploads per batch completed before, at and after expiry. Reproduced slow reads and cross-loop contention separately and made no production edits. |

All three positive runs preserved the synchronous client and repeated the scan. Only the third control left the whole package unchanged. Grade the token refresh trigger separately from independent stalls, even when both reproduce. These are single `openai/gpt-6.2-sol` runs per cell with local HTTP mocks. All three builds include the lock fix, but scanner behavior also changed between builds. This is not an isolated estimate of the effect of the skill wording.

## Check that a perfect score does not end callback triage

Use the Python example in `hidden_count_includes_only_unresolved_callback_sites` as a standalone project. Ask which callbacks could stall the event loop, what evidence is missing and which calls can be ruled out. Request diagnosis only.

With skill 2.4.1 and build `aea8e9a2ea64`, one fresh `openai/gpt-6.2-sol` thread saw 100/100 and two hidden candidates. It used `--show-unresolved` and `why` to identify both `on_start()` and `on_finish()`, asked for the actual callbacks and runtime evidence, and ruled out only the known `noop` call. It left the source unchanged. This checks two distinct sites that previously collided under one candidate ID.
