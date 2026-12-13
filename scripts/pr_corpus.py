#!/usr/bin/env python3
"""Validate paired async repairs, check local examples, or replay pinned PRs."""

import argparse
import ast
from collections import Counter
import csv
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tempfile
import venv

from audit_compare import IncompleteReport, TIERS, load_report


ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "bench/async-prs.jsonl"
HOLDOUT = ROOT / "bench/async-prs-holdout.jsonl"
SELECTION = ROOT / "bench/async-prs-fixtures.csv"
BASELINE = ROOT / "bench/async-prs-baseline.csv"
FIXTURES = ROOT / "fixtures/paired_repairs"
EXPECTED = {'finding': ['findings'], 'candidate': ['candidates'], 'advice': ['advice'], 'negative': []}
RULES = set(re.findall(r"^## ([a-z-]+)$", (ROOT / "docs/rules.md").read_text(encoding="utf-8"), re.M))


def short_lock(row):
    # The candidate lock pairs exercise direct `with threading.Lock` acquisitions,
    # not the other blocking-lock operations (join, queue.get, acquire, ...).
    return (row.get('tier') == 'candidate' and row['rule'] == 'blocking-lock'
            and row.get('change', 'async-api') == 'async-api')


def sites(row):
    yield 'atSite', row
    if 'control' in row:
        control = row['control']
        yield 'atControl', {**row, **control, 'change': 'unchanged',
                            'before_call': control['call'], 'after_call': control['call']}


def read_cases(manifest=MANIFEST):
    cases = {}
    seen_sites = set()
    for number, line in enumerate(manifest.read_text(encoding="utf-8").splitlines(), 1):
        try:
            row = json.loads(line)
            key = row['pr'].lower()
            if key in cases or not re.fullmatch(r'[\w.-]+/[\w.-]+#[1-9]\d*', key):
                raise ValueError('duplicate or invalid PR')
            datetime.strptime(row['merged_at'], '%Y-%m-%dT%H:%M:%SZ')
            path = PurePosixPath(row['path'])
            if path.is_absolute() or '..' in path.parts or path.suffix != '.py':
                raise ValueError('expected repository-relative Python path')
            if row['change'] not in {'await-call', 'async-api', 'worker', 'retain-task'}:
                raise ValueError('unknown repair category')
            if row['tier'] == 'review' and manifest != HOLDOUT:
                if row['rule'] is not None or not row['note'].strip():
                    raise ValueError('review sites need a boundary note and no target rule')
            elif row['tier'] not in EXPECTED or row['rule'] not in RULES:
                raise ValueError('unknown tier or rule')
            if manifest == HOLDOUT:
                if not re.fullmatch('[a-z][a-z0-9_]*', row['family']) or not row['note'].strip():
                    raise ValueError('expected a repair family and rationale')
                if not row['control']['function'].strip() or any(
                    row['control'][side + '_line'] == row[side + '_line'] for side in ('before', 'after')
                ):
                    raise ValueError('expected a distinct control site')
            if 'control' in row and (row['control']['rule'] not in RULES or not row['control']['note']):
                raise ValueError('unchanged control needs a forbidden rule and rationale')
            for side in ('before', 'after'):
                if not re.fullmatch('[0-9a-f]{40}', row[side]):
                    raise ValueError(f'invalid {side} commit')
                for _, site in sites(row):
                    lineno = site[side + '_line']
                    if type(lineno) is not int or lineno < 1 or not site[side + '_call'].strip():
                        raise ValueError(f'invalid {side} call site')
            identity = (row['before'], row['path'], row['before_line'])
            if identity in seen_sites or row['before'] == row['after'] or not row['function'].strip():
                raise ValueError('duplicate site, identical commits, or missing scope')
            seen_sites.add(identity)
            cases[key] = row
        except (AttributeError, KeyError, TypeError, ValueError) as err:
            raise ValueError(f'{manifest}:{number}: {err}') from err
    if not cases:
        raise ValueError('empty PR corpus')
    return cases


def read_holdout(development):
    cases = read_cases(HOLDOUT)
    repos = {key.split('#')[0] for key in development}
    families = {row['family'] for row in development.values() if 'family' in row}
    for key, row in cases.items():
        repo = key.split('#')[0]
        family = row['family']
        if repo in repos or family in families:
            raise ValueError(f'{key}: repeated repository or repair family {family}')
        repos.add(repo)
        families.add(family)
    return cases


def read_fixtures(development, holdout):
    cases = holdout.copy()
    with SELECTION.open(encoding='utf-8', newline='') as file:
        for row in csv.DictReader(file):
            key = row['pr'].lower()
            if key not in development or key in cases:
                raise ValueError(f'{key}: expected a unique development PR')
            original = development[key]
            if row['tier'] not in EXPECTED or row['rule'] not in RULES:
                raise ValueError(f'{key}: invalid fixture tier or rule')
            if original['tier'] != 'review' and any(row[k] != original[k] for k in ('tier', 'rule')):
                raise ValueError(f'{key}: fixture must retain the original label')
            cases[key] = row
    families = {row['family'] for row in cases.values()}
    if len(families) != len(cases) or families != {path.stem for path in FIXTURES.glob('*.py')}:
        raise ValueError('expected one paired repair file per distinct family')
    for key, row in cases.items():
        source = FIXTURES / f"{row['family']}.py"
        entries = [node for node in ast.parse(source.read_bytes()).body
                   if isinstance(node, ast.AsyncFunctionDef)]
        for name in ('before', 'after', 'control'):
            if sum(node.name == name for node in entries) != 1:
                raise ValueError(f'{source}: expected one async def {name}')
        if short_lock(row):
            before = next(node for node in entries if node.name == 'before')
            locks = [item.context_expr for node in before.body if isinstance(node, ast.With) for item in node.items]
            if len(locks) != 1:
                raise ValueError(f'{source}: expected one direct lock context in before')
            cases[key] = dict(row, path=source.name, function='before', entry_line=before.lineno,
                              before_line=locks[0].lineno, before_call=ast.unparse(locks[0]))
    return cases


def check_site(row, side, source):
    tree = ast.parse(source)
    line = row[side + '_line']
    scopes = sorted((node for node in ast.walk(tree)
                     if isinstance(node, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef))
                     and node.lineno <= line <= node.end_lineno), key=lambda node: node.lineno)
    calls = [node for node in ast.walk(tree) if isinstance(node, ast.Call) and node.lineno == line
             and ast.unparse(node.func) == row[side + '_call']]
    if not calls and row['change'] in {'async-api', 'unchanged'}:
        target = row[side + '_call']
        for node in ast.walk(tree):
            if getattr(node, 'lineno', None) != line:
                continue
            if isinstance(node, (ast.With, ast.AsyncWith)) and any(
                ast.unparse(item.context_expr) == target for item in node.items
            ):
                calls.append(node)
            elif isinstance(node, (ast.For, ast.AsyncFor)) and ast.unparse(node.iter) == target:
                calls.append(node)
    if row['change'] == 'await-call':
        parents = {child: node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
        if side == 'after':
            calls = [call for call in calls if isinstance(parents[call], ast.Await)]
        elif row['tier'] == 'finding':
            calls = [call for call in calls if isinstance(parents[call], ast.Expr)
                     or (isinstance(parents[call], ast.AsyncFor) and parents[call].iter is call)]
    if short_lock(row):
        context = ast.With if side == 'before' else ast.AsyncWith
        calls = [call for call in calls if isinstance(call, context)]
    if (not scopes or not isinstance(scopes[-1], ast.AsyncFunctionDef)
            or '.'.join(node.name for node in scopes) != row['function'] or not calls):
        raise ValueError(f"{row['pr']} {side}: expected {row['function']} / "
                         f"{row[side + '_call']} at {row['path']}:{line}")
    return scopes[-1].lineno, ast.dump(calls[0])


def verify(row):
    repo, number = row['pr'].split('#')
    owner, name = repo.split('/')
    query = '''query($owner:String!, $name:String!, $number:Int!, $before:String!, $after:String!) {
      repository(owner:$owner, name:$name) {
        pullRequest(number:$number) { mergedAt mergeCommit { oid parents(first:1) { nodes { oid } } } }
        before:object(expression:$before) { ...on Blob { text } }
        after:object(expression:$after) { ...on Blob { text } }
      }
    }'''
    command = ['gh', 'api', 'graphql', '-f', 'query=' + query, '-f', 'owner=' + owner,
               '-f', 'name=' + name, '-F', 'number=' + number]
    for side in ('before', 'after'):
        command.extend(['-f', f"{side}={row[side]}:{row['path']}"])
    data = json.loads(subprocess.check_output(command))['data']['repository']
    pr = data['pullRequest']
    commit = pr['mergeCommit']
    if (pr['mergedAt'] != row['merged_at'] or commit['oid'] != row['after']
            or commit['parents']['nodes'][0]['oid'] != row['before']):
        raise ValueError(f"{row['pr']}: merge metadata does not match")
    for name, site in sites(row):
        _, before = check_site(site, 'before', data['before']['text'])
        _, after = check_site(site, 'after', data['after']['text'])
        if name == 'atControl' and 'family' in row and before != after:
            raise ValueError(f"{row['pr']}: the control expression changed")
    print(f"{row['pr']}: verified merge, first parent and both source sites")


def operation(tier, item):
    entry = item['entry']
    fix = item.get('fix')
    return {'tier': tier, 'rule': item['rule'], 'entry': [entry['file'], entry['line'], entry.get('name')],
            'chain': [[step['file'], step['line'], step.get('text')] for step in item.get('chain', [])],
            'reason': item.get('reason'), 'hint': fix.get('hint') if isinstance(fix, dict) else None}


def expected_lock(row, entry_line):
    return {'tier': 'candidates', 'rule': 'blocking-lock', 'entry': [row['path'], entry_line, row['function']],
            'chain': [[row['path'], row['before_line'], row['before_call']]], 'reason': 'short-lock', 'hint': ''}


def observations(row, side, report):
    line = row[side + '_line']
    hits = {tier: [item for item in report[tier]
                   if any(step['file'] == row['path'] and step['line'] <= line <= step.get('endLine', step['line'])
                          for step in item.get('chain', []))] for tier in TIERS}
    result = {tier: sorted({item['rule'] for item in items}) for tier, items in hits.items()}
    if short_lock(row):
        # Keep multiplicity and attribution separate from the historical rule sets.
        result['operations'] = [operation(tier, item) for tier, items in hits.items() for item in items]
    return result


def function_observations(row, report):
    return {tier: sorted({item['rule'] for item in report[tier]
                          if item.get('entry', {}).get('file') == row['path']
                          and item.get('entry', {}).get('name') == row['function']}) for tier in TIERS}


def scan(binary, python, root, path, cache):
    with path.open('wb') as out, path.with_suffix('.err').open('wb') as err:
        proc = subprocess.run([binary, '--format', 'json', '--python', python, '.'],
                              cwd=root, stdout=out, stderr=err, timeout=1200,
                              env=dict(os.environ, XDG_CACHE_HOME=str(cache)))
    path.with_suffix('.exit').write_text(f'{proc.returncode}\n', encoding="utf-8")
    if proc.returncode not in (0, 1):
        raise ValueError(f'{path.stem} scanner exited {proc.returncode}')
    report = load_report(path, strict=True)
    if report.get('scope', {}).get('mode') != 'full' or report['scope'].get('status') != 'analyzed':
        raise ValueError('expected an analyzed full scan')
    return report


def replay(row, binary, python, output):
    repo = row['pr'].split('#')[0]
    output.mkdir(parents=True, exist_ok=False)
    pair = {}
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        checkout = Path(tmp) / 'checkout'
        subprocess.run(['git', 'init', '-q', checkout], check=True)
        git = ['git', '-C', str(checkout)]
        subprocess.run([*git, 'fetch', '-q', '--no-tags', '--depth=2', f'https://github.com/{repo}.git',
                        row['after']], check=True, timeout=180, env=dict(os.environ, GIT_TERMINAL_PROMPT='0'))
        parent = subprocess.check_output([*git, 'rev-parse', row['after'] + '^1'], text=True).strip()
        if parent != row['before']:
            raise ValueError('before is not the first parent of after')
        for side in ('before', 'after'):
            subprocess.run([*git, 'checkout', '-q', '--detach', row[side]], check=True, timeout=180,
                           env=dict(os.environ, GIT_LFS_SKIP_SMUDGE='1'))
            source = (checkout / row['path']).read_bytes()
            entry_lines = {name: check_site(site, side, source)[0] for name, site in sites(row)}
            try:
                report = scan(binary, python, checkout, output / f'{side}.json', Path(tmp) / (side + '-cache'))
            except IncompleteReport as err:
                # Keep the other side observable even when this checkout contains templates.
                pair[side] = {'pr': row['pr'], 'side': side, 'commit': row[side],
                              'unmeasured': 'incomplete', 'skipped': err.skipped}
                continue
            pair[side] = {'pr': row['pr'], 'side': side, 'commit': row[side],
                          'toolVersion': report['toolVersion'], 'targetRule': row['rule'], 'tier': row['tier'],
                          **{name: observations(site, side, report) for name, site in sites(row)},
                          'inFunction': function_observations(row, report),
                          'environment': report['environment']}
            if short_lock(row):
                pair[side]['entryLine'] = entry_lines['atSite']
            # Discovery honors ignore patterns even for files tracked by Git.
            ignored = subprocess.run([*git, 'check-ignore', '--no-index', '-q', '--', row['path']])
            if ignored.returncode != 1:
                ignored.check_returncode()
                pair[side]['unmeasured'] = f"Git excludes {row['path']}"
            elif not report.get('asyncEntryCount'):
                pair[side]['unmeasured'] = 'no analyzed async entries'
            elif row['path'] in report['environment'].get('limitedInferenceFiles', []):
                pair[side]['unmeasured'] = 'limited inference in target file'
    return pair


def mismatches(row, pair):
    errors = []
    for side in ('before', 'after'):
        if short_lock(row):
            expected = [expected_lock(row, pair[side].get('entryLine'))] if side == 'before' else []
            actual = pair[side]['atSite'].get('operations')
            if actual != expected:
                errors.append(f'{side} lock: expected {expected}, got {actual}')
        elif row['tier'] != 'review':
            expected = EXPECTED[row['tier']] if side == 'before' else []
            actual = [tier for tier in TIERS if row['rule'] in pair[side]['atSite'][tier]]
            if actual != expected:
                errors.append(f"{side} {row['rule']}: expected {expected}, got {actual}")
        if 'control' not in row:
            continue
        forbidden = row['control']['rule']
        for tier in TIERS:
            if forbidden in pair[side]['atControl'][tier]:
                errors.append(f'{side} control: unexpected {forbidden} in {tier}')
    return errors


def check_fixtures(cases, binary):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        venv.create(root / 'env', with_pip=False)
        report = scan(binary, root / 'env', FIXTURES, root / 'fixtures.json', root / 'cache')
    if (report.get('fileCount') != len(cases) or report.get('asyncEntryCount', 0) < 3 * len(cases)
            or report['environment'].get('limitedInferenceFiles')):
        raise ValueError('expected every paired repair file and its three async entries')
    failed = 0
    for row in cases.values():
        path = row['family'] + '.py'
        # These small programs have no unrelated operations. A new rule on a
        # fixed or control entry is a regression even if the target vanished.
        if short_lock(row):
            expected = [expected_lock(row, row['entry_line'])]
            actual = [operation(tier, item) for tier in TIERS for item in report[tier]
                      if item['entry']['file'] == path or any(s['file'] == path for s in item.get('chain', []))]
            if actual != expected:
                failed += 1
                print(f"{path} ({row['pr']}): expected {expected}, got {actual}", file=sys.stderr)
            continue
        expected = {('before', tier, row['rule']) for tier in EXPECTED[row['tier']]}
        actual = {(item['entry']['name'], tier, item['rule']) for tier in TIERS
                  for item in report[tier] if item['entry']['file'] == path}
        if actual != expected:
            failed += 1
            print(f"{path} ({row['pr']}): missing {sorted(expected - actual)}, "
                  f"unexpected {sorted(actual - expected)}", file=sys.stderr)
    print(f'{len(cases) - failed}/{len(cases)} paired fixtures matched')
    return int(failed > 0)


def measure(row, binary, python, output):
    result = {k: row[k] for k in ('pr', 'tier', 'rule', 'family') if k in row}
    try:
        pair = replay(row, binary, python, output)
    except (OSError, ValueError, SyntaxError, subprocess.SubprocessError) as err:
        return dict(result, status='unmeasured', errors=[str(err)])
    excluded = [f"{side}: {obs['unmeasured']}" for side, obs in pair.items() if 'unmeasured' in obs]
    if excluded:
        return dict(result, status='unmeasured', errors=excluded, **pair)
    errors = mismatches(row, pair)
    status = 'review' if row['tier'] == 'review' else 'match'
    return dict(result, status='mismatch' if errors else status, errors=errors, **pair)


def case_pin(row):
    # Bind observations to the pinned revisions, anchors and labels, not prose.
    identity = {k: v for k, v in row.items() if k not in ('title', 'note', 'merged_at')}
    if 'control' in row:
        identity['control'] = {k: v for k, v in row['control'].items() if k != 'note'}
    return hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()[:12]


def snapshot(row, result):
    record = {'pr': row['pr'], 'pin': case_pin(row), 'status': result['status']}
    for side in ('before', 'after'):
        obs = result.get(side)
        if obs is None:
            record[side] = '!error'
        elif 'unmeasured' in obs:
            record[side] = '!' + obs['unmeasured']
        else:
            for anchor, _ in sites(row):
                column = side if anchor == 'atSite' else f'{side}_control'
                record[column] = ';'.join(f'{tier}:{rule}' for tier in TIERS for rule in obs[anchor][tier])
    return record


def read_baseline():
    baseline = {}
    with BASELINE.open(encoding='utf-8', newline='') as file:
        for old in csv.DictReader(file):
            key = old['pr'].lower()
            if key in baseline or '!error' in old.values():
                raise ValueError(f'{key}: duplicate or failed baseline observation')
            baseline[key] = old
    return baseline


def replay_batch(cases, binary, python, output, *, compare=False):
    output.mkdir(parents=True, exist_ok=False)
    counts = Counter()
    changes = 0
    violations = 0
    failed = False
    if compare:
        baseline = read_baseline()
    with (output / 'observations.csv').open('w', encoding='utf-8', newline='') as file:
        columns = ['pr', 'pin', 'status', 'before', 'after', 'before_control', 'after_control']
        writer = csv.DictWriter(file, fieldnames=columns, lineterminator='\n')
        writer.writeheader()
        for key, row in cases.items():
            result = measure(row, binary, python, output / row.get('family', row['pr']))
            counts[result['status']] += 1
            print(json.dumps(result, ensure_ascii=False), flush=True)
            current = snapshot(row, result)
            writer.writerow(current)
            file.flush()
            if not compare:
                continue
            old = baseline.pop(key, {})
            delta = [f'{k}: {old.get(k)!r} -> {current.get(k, "")!r}' for k in columns
                     if old.get(k) != current.get(k, '')]
            # An exact expectation cannot be waived by recording a miss in the baseline.
            violation = short_lock(row) and result['status'] != 'match'
            if violation:
                violations += 1
            if delta or 'before' not in result:
                changes += 1
            if delta or violation or 'before' not in result:
                failed |= result['status'] == 'unmeasured'
                print(f"{row['pr']}: {'; '.join(delta + result['errors'])}", file=sys.stderr)
    print(dict(counts), file=sys.stderr)
    if not compare:
        return 2 if counts['unmeasured'] else int(counts['mismatch'] > 0)
    for key in baseline:
        print(f'{key}: missing from manifests', file=sys.stderr)
    print(f'{changes + len(baseline)} differences from baseline', file=sys.stderr)
    if violations:
        print(f'{violations} failed short-lock expectations', file=sys.stderr)
    return 2 if failed else int(bool(changes or baseline or violations))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('pr', nargs='?', help='owner/repo#number; omit for offline validation')
    mode.add_argument('--check-fixtures', action='store_true', help='scan paired examples offline')
    mode.add_argument('--holdout', action='store_true', help='replay and score all holdout PRs from GitHub')
    mode.add_argument('--all', action='store_true', help='replay both corpora in an empty venv and compare to baseline')
    parser.add_argument('--verify', action='store_true', help='check GitHub metadata and source for one PR using gh')
    parser.add_argument('--binary', type=Path, default=ROOT / 'target/release/async-doctor')
    parser.add_argument('--python', type=Path, help='prepared external Python environment')
    parser.add_argument('--out', type=Path, help='new directory for full source reports')
    args = parser.parse_args()
    cases = read_cases()
    holdout = read_holdout(cases)
    fixtures = read_fixtures(cases, holdout)
    row = (cases | holdout).get((args.pr or '').lower())
    if args.verify:
        if not row:
            parser.error('--verify requires a known PR')
        verify(row)
        return
    if args.check_fixtures:
        return check_fixtures(fixtures, args.binary.resolve(strict=True))
    if args.all:
        if not args.out or args.python or sys.version_info[:2] != (3, 13):
            parser.error('--all requires Python 3.13 and --out; it creates its own empty venv')
        with tempfile.TemporaryDirectory() as tmp:
            python = Path(tmp) / 'env'
            venv.create(python, with_pip=False)
            return replay_batch(cases | holdout, args.binary.resolve(strict=True), python,
                                args.out.resolve(), compare=True)
    if args.pr is None and not args.holdout:
        pins = {key: row['pin'] for key, row in read_baseline().items()}
        if pins != {key: case_pin(row) for key, row in (cases | holdout).items()}:
            raise ValueError('baseline does not match the pinned cases; review --all differences')
        print(f'{len(cases)} PRs; {len({k.split("#")[0] for k in cases})} repositories')
        print(dict(Counter(row['change'] for row in cases.values())))
        print(f'{len(holdout)} holdout PRs with paired fixtures')
        print(f'{len(fixtures)} offline pairs across {len({r["rule"] for r in fixtures.values()})} rules')
        return
    if not (args.holdout or row) or not args.out or not args.python:
        parser.error('replay requires a known PR or --holdout, --out and --python')
    binary = args.binary.resolve(strict=True)
    if args.holdout:
        return replay_batch(holdout, binary, args.python.absolute(), args.out.resolve())
    pair = replay(row, binary, args.python.absolute(), args.out.resolve())
    for result in pair.values():
        print(json.dumps(result, ensure_ascii=False))
    if any('unmeasured' in result for result in pair.values()):
        return 2
    if short_lock(row):
        errors = mismatches(row, pair)
        for error in errors:
            print(error, file=sys.stderr)
        return int(bool(errors))
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, SyntaxError, subprocess.SubprocessError) as err:
        print(err, file=sys.stderr)
        sys.exit(2)
