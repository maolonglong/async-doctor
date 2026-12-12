from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from script_test_support import ROOT, diagnostic, executable, report, run_script, scanner

sys.path.insert(0, str(ROOT / "scripts"))
try:
    import pr_corpus
finally:
    sys.path.pop(0)


class PRCorpusTests(unittest.TestCase):
    def test_shipped_manifest_validates_without_network_or_scanner(self):
        result = run_script(sys.executable, ROOT / "scripts/pr_corpus.py")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertGreaterEqual(int(result.stdout.split()[0]), 100)
        self.assertIn("holdout PRs with paired fixtures", result.stdout)

    def test_holdout_keeps_repositories_and_repair_families_separate(self):
        cases = pr_corpus.read_holdout(pr_corpus.read_cases())
        key, row = next(iter(cases.items()))
        with self.assertRaises(ValueError):
            pr_corpus.read_holdout({key.split("#")[0] + "#9999": {}})
        with self.assertRaises(ValueError):
            pr_corpus.read_holdout({"other/project#1": {"family": row["family"]}})

    def test_batch_detects_swapped_sites_and_distinguishes_unmeasured_from_clean(self):
        cases = {key: {"pr": key, "tier": "review", "rule": None} for key in ("o/r#1", "o/r#2")}
        clean = {"atSite": {tier: [] for tier in pr_corpus.TIERS}}
        hit = {"atSite": {**clean["atSite"], "findings": ["blocking-file"]}}
        first = {"before": hit, "after": clean}
        second = {"before": clean, "after": clean}
        skipped = {"before": {"unmeasured": "incomplete", "skipped": ["template.py"]}, "after": clean}

        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(StringIO()), redirect_stderr(StringIO()) as log:
            root = Path(tmp)

            def run(name, pairs, *, compare=True):
                with patch.object(pr_corpus, "replay", side_effect=pairs):
                    return pr_corpus.replay_batch(cases, None, None, root / name, compare=compare)

            self.assertEqual(run("base", [first, second], compare=False), 0)
            with patch.object(pr_corpus, "BASELINE", root / "base/observations.csv"):
                self.assertEqual(run("same", [first, second]), 0)
                self.assertEqual(run("swap", [second, first]), 1)
                self.assertIn("2 differences from baseline", log.getvalue())
                self.assertEqual(run("lost", [first, skipped]), 2)
            with patch.object(pr_corpus, "BASELINE", root / "lost/observations.csv"):
                self.assertEqual(run("known", [first, skipped]), 0)
                self.assertEqual(run("recovered", [first, second]), 1)
                self.assertEqual(run("error", [first, OSError("fetch failed")]), 2)

    def test_pair_checks_exact_tier_fixed_site_and_both_controls(self):
        row = {"tier": "candidate", "rule": "blocking-file", "control": {"rule": "dangling-task"}}
        pair = {side: {key: {tier: [] for tier in pr_corpus.TIERS} for key in ("atSite", "atControl")}
                for side in ("before", "after")}
        self.assertEqual(pr_corpus.mismatches(dict(row, tier="negative"), pair), [])
        self.assertTrue(pr_corpus.mismatches(row, pair))
        pair["before"]["atSite"]["candidates"].append("blocking-file")
        self.assertEqual(pr_corpus.mismatches(row, pair), [])
        self.assertTrue(pr_corpus.mismatches(dict(row, tier="negative"), pair))
        for side, anchor, tier, rule in (
            ("before", "atSite", "findings", "blocking-file"),
            ("after", "atSite", "candidates", "blocking-file"),
            ("after", "atSite", "findings", "blocking-file"),
            ("before", "atControl", "advice", "dangling-task"),
            ("after", "atControl", "advice", "dangling-task"),
        ):
            with self.subTest(side=side, anchor=anchor, tier=tier):
                pair[side][anchor][tier].append(rule)
                self.assertTrue(pr_corpus.mismatches(row, pair))
                pair[side][anchor][tier].clear()

    def lock_cases(self, row, entry_line):
        entry = {"file": row["path"], "line": entry_line, "name": row["function"]}
        step = {"file": row["path"], "line": row["before_line"], "text": row["before_call"]}
        item = dict(diagnostic(), rule="blocking-lock", reason="short-lock", fix={"hint": ""},
                    entry=entry, chain=[step])
        yield "valid", [item]
        yield "missing", []
        yield "wrong entry", [dict(item, entry=dict(entry, name="other"))]
        yield "wrong entry file", [dict(item, entry=dict(entry, file="other.py"))]
        yield "wrong entry line", [dict(item, entry=dict(entry, line=entry_line + 1))]
        yield "wrong operation", [dict(item, chain=[dict(step, text="self.other")])]
        yield "wrong reason", [dict(item, reason="thread-start-wait")]
        yield "unsafe hint", [dict(item, fix={"hint": "use async with"})]
        yield "missing hint", [dict(item, fix={})]
        yield "duplicate operation", [item, dict(item, id="id-2")]

    def test_token_lock_requires_one_direct_candidate_and_clean_fixed_and_control_entries(self):
        development = pr_corpus.read_cases()
        key = "fal-ai/fal#354"
        row = pr_corpus.read_fixtures(development, pr_corpus.read_holdout(development))[key]
        with patch.object(pr_corpus, "scan") as scan, redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            for case, items in self.lock_cases(row, row["entry_line"]):
                with self.subTest(case=case):
                    scan.return_value = report(candidates=items, asyncEntryCount=3)
                    self.assertEqual(pr_corpus.check_fixtures({key: row}, None), int(case != "valid"))
                if case == "valid":
                    for name in ("after", "control"):
                        with self.subTest(name=name):
                            item = dict(diagnostic("extra"), entry={"name": name, "file": row["path"], "line": 1})
                            scan.return_value = report(candidates=items, findings=[item], asyncEntryCount=3)
                            self.assertEqual(pr_corpus.check_fixtures({key: row}, None), 1)

    def test_real_lock_anchors_check_attribution_not_just_rule_sets(self):
        development = pr_corpus.read_cases()
        for key, entry_line in (("fal-ai/fal#354", 112), ("modelcontextprotocol/python-sdk#1151", 82),
                                ("natekspencer/pylitterbot#182", 78)):
            row = development[key]
            for case, items in self.lock_cases(row, entry_line):
                with self.subTest(key=key, case=case):
                    pair = {}
                    for side in ("before", "after"):
                        data = report(candidates=items if side == "before" else [], findings=[diagnostic("other")])
                        pair[side] = {name: pr_corpus.observations(site, side, data)
                                      for name, site in pr_corpus.sites(row)}
                    pair["before"]["entryLine"] = entry_line
                    self.assertEqual(bool(pr_corpus.mismatches(row, pair)), case != "valid")
                    if case == "valid":
                        step = {"file": row["path"], "line": row["after_line"]}
                        bad = dict(items[0], rule="blocking-file", chain=[step])
                        pair["after"]["atSite"] = pr_corpus.observations(row, "after", report(findings=[bad]))
                        self.assertTrue(pr_corpus.mismatches(row, pair))

    def test_baselining_an_incorrect_lock_observation_does_not_waive_the_expectation(self):
        key = "fal-ai/fal#354"
        row = pr_corpus.read_cases()[key]
        pair = {side: {name: pr_corpus.observations(site, side, report()) for name, site in pr_corpus.sites(row)}
                for side in ("before", "after")}
        pair["before"]["entryLine"] = 112
        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(StringIO()), redirect_stderr(StringIO()) as log:
            root = Path(tmp)
            with patch.object(pr_corpus, "replay", return_value=pair):
                self.assertEqual(pr_corpus.replay_batch({key: row}, None, None, root / "base"), 1)
                with patch.object(pr_corpus, "BASELINE", root / "base/observations.csv"):
                    self.assertEqual(pr_corpus.replay_batch({key: row}, None, None, root / "again", compare=True), 1)
            self.assertIn("0 differences from baseline", log.getvalue())
            self.assertIn("1 failed short-lock expectations", log.getvalue())

    def test_check_site_accepts_with_and_for_protocol_expressions(self):
        row = {
            "pr": "o/r#1",
            "path": "a.py",
            "function": "run",
            "before_line": 2,
            "before_call": "self._lock",
            "after_line": 2,
            "after_call": "self._lock",
            "change": "async-api",
            "tier": "candidate",
            "rule": "blocking-lock",
        }
        pr_corpus.check_site(row, "before", "async def run(self):\n    with self._lock:\n        pass\n")
        pr_corpus.check_site(row, "after", "async def run(self):\n    async with self._lock:\n        pass\n")
        with self.assertRaises(ValueError):
            pr_corpus.check_site(row, "before", "async def run(self):\n    with self._other:\n        pass\n")
        with self.assertRaises(ValueError):
            pr_corpus.check_site(row, "after", "async def run(self):\n    with self._lock:\n        pass\n")

        row.update(change="await-call", tier="finding", rule="unawaited-coroutine",
                   before_call="stream", after_call="stream")
        pr_corpus.check_site(row, "before", "async def run():\n    async for n in stream(): pass\n")
        pr_corpus.check_site(row, "after", "async def run():\n    it = await stream()\n")
        with self.assertRaises(ValueError):
            pr_corpus.check_site(row, "before", "async def run():\n    it = stream()\n")


class HarnessTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.output = self.root / "report.json"

    def run_harness(self, stdout, *, strict=False, exit_code=0):
        binary = scanner(self.root / "scanner", stdout, exit_code)
        return run_script(
            sys.executable, ROOT / "bench/harness.py", "run", binary,
            self.root, self.output, self.root / ".venv",
            env={"BENCH_STRICT": "1" if strict else "0"},
        )

    def test_zero_findings_is_a_success_for_exit_zero_or_one(self):
        for strict in (False, True):
            for exit_code in (0, 1):
                with self.subTest(strict=strict, exit_code=exit_code):
                    result = self.run_harness(json.dumps(report()), strict=strict, exit_code=exit_code)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip().split("|")[2:], ["0", "0"])

    def test_empty_invalid_and_non_report_output_never_becomes_zero_findings(self):
        for payload in ("", " \n", "{", "not json", "null", "[]", "{}", '{"findings": {}}'):
            for strict in (False, True):
                for exit_code in (0, 1):
                    with self.subTest(payload=payload, strict=strict, exit_code=exit_code):
                        result = self.run_harness(payload, strict=strict, exit_code=exit_code)
                        self.assertNotEqual(result.returncode, 0, result.stdout)
                        self.assertEqual(result.stdout, "")
                        self.assertEqual(self.output.read_text(), payload)

    def test_true_is_not_a_scanner(self):
        result = run_script(
            sys.executable, ROOT / "bench/harness.py", "run", "/usr/bin/true",
            self.root, self.output, self.root / ".venv",
        )
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(result.stdout, "")

    def test_scan_error_cannot_be_hidden_by_valid_json(self):
        result = self.run_harness(json.dumps(report()), strict=True, exit_code=2)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("exited 2", result.stderr)

    def test_strict_rejects_incomplete_omitted_and_missing_envelope(self):
        variants = [report(complete=False), report(skipped=["parse failure"])]
        for key in ("omittedFindings", "omittedCandidates", "omittedAdvice"):
            for value in (1, "0", False, -1):
                variants.append(report(**{key: value}))
        for key in (
            "complete", "schemaVersion", "environment", "omittedFindings",
            "candidates", "advice", "locationLessCandidates", "skipped",
            "sinkSites", "unusedSuppressions", "unresolvedSummary",
        ):
            data = report()
            del data[key]
            variants.append(data)
        variants.extend((
            report(schemaVersion=99), report(schemaVersion=2.0),
            report(environment=[]), report(complete=1),
        ))
        for data in variants:
            with self.subTest(data=data):
                result = self.run_harness(json.dumps(data), strict=True)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertEqual(result.stdout, "")

    def test_normal_mode_can_time_a_partial_report(self):
        result = self.run_harness(json.dumps(report(complete=False, omittedFindings=2)))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_normal_mode_accepts_the_legacy_minimal_count_envelope(self):
        result = self.run_harness('{"findings": [], "candidates": []}')
        self.assertEqual(result.returncode, 0, result.stderr)


class BenchRunnerTests(unittest.TestCase):
    """Run the real shell script without network, uv, or a Rust build."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        (self.root / "bench").mkdir()
        for name in ("run.sh", "harness.py"):
            shutil.copy2(ROOT / "bench" / name, self.root / "bench" / name)
        self.commit = "a" * 40
        self.manifest = self.root / "bench/repos.toml"
        self.manifest.write_text(
            '[[repo]]\nname = "demo"\nurl = "unused"\n'
            f'commit = "{self.commit}"\nscan = "pkg"\n'
            'install = ["pip", "install", "."]\n'
        )
        self.tools = self.root / "tools"
        self.tools.mkdir()
        executable(
            self.tools / "git",
            "import sys\nfrom pathlib import Path\n"
            "if sys.argv[1] == 'clone':\n"
            "    dest = Path(sys.argv[-1])\n"
            "    (dest / '.git').mkdir(parents=True)\n"
            "    (dest / 'pkg').mkdir()\n"
            "    (dest / 'pkg/app.py').write_text('async def main(): pass\\n')\n"
            f"elif sys.argv[-2:] == ['rev-parse', 'HEAD']: print({self.commit!r})\n",
        )
        executable(
            self.tools / "uv",
            "import os, sys\nfrom pathlib import Path\n"
            "if sys.argv[1] == 'venv':\n"
            "    dest = Path(sys.argv[2])\n"
            "    (dest / 'bin').mkdir(parents=True)\n"
            "    if os.environ.get('NO_ACTIVATE') != '1':\n"
            "        (dest / 'bin/activate').write_text(':\\n')\n"
            "elif os.environ.get('UV_FAIL') == '1':\n"
            "    sys.stderr.write('simulated install failure\\n')\n"
            "    raise SystemExit(7)\n",
        )
        self.state = self.root / "scan-count"
        binary = executable(
            self.root / "scanner",
            "import json, os\nfrom pathlib import Path\n"
            "state = Path(os.environ['SCAN_STATE'])\n"
            "count = int(state.read_text()) if state.exists() else 0\n"
            "state.write_text(str(count + 1))\n"
            f"data = json.loads({json.dumps(report(findings=[diagnostic()]))!r})\n"
            "if count and os.environ.get('PARITY_FAIL') == '1': data['score'] = 99\n"
            "print(json.dumps(data))\nraise SystemExit(1)\n",
        )
        self.env = {
            "PATH": str(self.tools) + os.pathsep + os.environ["PATH"],
            "ASYNC_DOCTOR_BIN": str(binary),
            "PYTHON_BIN": sys.executable,
            "BENCH_ONLY": "",
            "BENCH_FORCE_INSTALL": "",
            "UV_FAIL": "0",
            "NO_ACTIVATE": "0",
            "PARITY_FAIL": "0",
            "SCAN_STATE": str(self.state),
        }

    def run_bench(self, *, strict=False, **updates):
        self.state.unlink(missing_ok=True)
        env = dict(self.env, BENCH_STRICT="1" if strict else "0", **updates)
        return run_script("bash", self.root / "bench/run.sh", env=env)

    def test_strict_accepts_complete_identical_scans_with_findings_exit_one(self):
        result = self.run_bench(strict=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("identical=yes", result.stderr)
        rows = json.loads((self.root / "bench/.repos/results.json").read_text())
        self.assertEqual(rows[0]["findings"], 1)

    def test_install_failure_is_only_fatal_in_strict_mode(self):
        normal = self.run_bench(UV_FAIL="1")
        self.assertEqual(normal.returncode, 0, normal.stderr)
        self.assertIn("continuing", normal.stderr)
        strict = self.run_bench(strict=True, UV_FAIL="1")
        self.assertNotEqual(strict.returncode, 0, strict.stdout)
        self.assertFalse(self.state.exists(), "strict mode must not scan after failed dependency setup")

    def test_strict_does_not_trust_a_stale_install_stamp(self):
        self.assertEqual(self.run_bench().returncode, 0)
        strict = self.run_bench(strict=True, UV_FAIL="1")
        self.assertNotEqual(strict.returncode, 0, strict.stdout)
        self.assertFalse(self.state.exists())

    def test_activation_failure_is_dependency_setup_failure(self):
        strict = self.run_bench(strict=True, NO_ACTIVATE="1")
        self.assertNotEqual(strict.returncode, 0, strict.stdout)
        self.assertFalse(self.state.exists())

    def test_parity_difference_is_only_fatal_in_strict_mode(self):
        for strict in (False, True):
            with self.subTest(strict=strict):
                result = self.run_bench(strict=strict, PARITY_FAIL="1")
                self.assertIn("identical=no", result.stderr)
                self.assertEqual(result.returncode == 0, not strict, result.stdout)

    def test_strict_rejects_an_empty_selection(self):
        normal = self.run_bench(BENCH_ONLY="unknown")
        self.assertEqual(normal.returncode, 0, normal.stderr)
        strict = self.run_bench(strict=True, BENCH_ONLY="unknown")
        self.assertNotEqual(strict.returncode, 0, strict.stdout)

    def test_manifest_parse_failure_is_not_a_successful_empty_benchmark(self):
        self.manifest.write_text('[[repo]]\nname = "broken"\n')
        result = self.run_bench(strict=True)
        self.assertNotEqual(result.returncode, 0, result.stdout)


if __name__ == "__main__":
    unittest.main()
