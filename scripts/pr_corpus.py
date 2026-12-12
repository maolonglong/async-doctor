#!/usr/bin/env python3
"""Validate the paired PR corpus offline, or replay one pair on full source trees."""

import argparse
import ast
from collections import Counter
from datetime import datetime
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tempfile

from audit_compare import TIERS, load_report


ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "bench/async-prs.jsonl"


def sites(row):
    yield 'atSite', row
    if 'control' in row:
        control = row['control']
        yield 'atControl', {**row, **control, 'change': 'unchanged',
                            'before_call': control['call'], 'after_call': control['call']}


def read_cases():
    cases = {}
    seen_sites = set()
    rules = set(re.findall(r"^## ([a-z-]+)$", (ROOT / "docs/rules.md").read_text(), re.M))
    for number, line in enumerate(MANIFEST.read_text(encoding="utf-8").splitlines(), 1):
        try:
            row = json.loads(line)
            key = row['pr'].lower()
            if key in cases or not re.fullmatch(r'[\w.-]+/[\w.-]+#[1-9]\d*', key):
                raise ValueError('duplicate or invalid PR')
            datetime.strptime(row['merged_at'], '%Y-%m-%dT%H:%M:%SZ')
            path = PurePosixPath(row['path'])
            if path.is_absolute() or '..' in path.parts or path.suffix != '.py':
                raise ValueError('expected repository-relative Python path')
            if row['change'] not in {'await-call', 'async-api', 'worker'}:
                raise ValueError('unknown repair category')
            if row['tier'] == 'review':
                if row['rule'] is not None or not row['note'].strip():
                    raise ValueError('review sites need a boundary note and no target rule')
            elif row['tier'] not in {'finding', 'candidate'} or row['rule'] not in rules:
                raise ValueError('unknown tier or rule')
            if 'control' in row and (row['control']['rule'] not in rules or not row['control']['note']):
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
        except (KeyError, TypeError, ValueError) as err:
            raise ValueError(f'{MANIFEST}:{number}: {err}') from err
    if not cases:
        raise ValueError('empty PR corpus')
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
            calls = [call for call in calls if isinstance(parents[call], ast.Expr)]
    if (not scopes or not isinstance(scopes[-1], ast.AsyncFunctionDef)
            or '.'.join(node.name for node in scopes) != row['function'] or not calls):
        raise ValueError(f"{row['pr']} {side}: expected {row['function']} / "
                         f"{row[side + '_call']} at {row['path']}:{line}")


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
    for side in ('before', 'after'):
        for _, site in sites(row):
            check_site(site, side, data[side]['text'])
    print(f"{row['pr']}: verified merge, first parent and both source sites")


def observations(row, side, report):
    if report.get('scope', {}).get('mode') != 'full' or report['scope'].get('status') != 'analyzed':
        raise ValueError('expected an analyzed full scan')
    line = row[side + '_line']
    return {tier: sorted({item['rule'] for item in report[tier]
                          if any(step['file'] == row['path']
                                 and step['line'] <= line <= step.get('endLine', step['line'])
                                 for step in item.get('chain', []))}) for tier in TIERS}


def function_observations(row, report):
    return {tier: sorted({item['rule'] for item in report[tier]
                          if item.get('entry', {}).get('file') == row['path']
                          and item.get('entry', {}).get('name') == row['function']}) for tier in TIERS}


def replay(row, binary, python, output):
    repo = row['pr'].split('#')[0]
    output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        checkout = Path(tmp) / 'checkout'
        subprocess.run(['git', 'init', '-q', checkout], check=True)
        git = ['git', '-C', str(checkout)]
        subprocess.run([*git, 'fetch', '-q', '--depth=2', f'https://github.com/{repo}.git',
                        row['after']], check=True)
        parent = subprocess.check_output([*git, 'rev-parse', row['after'] + '^1'], text=True).strip()
        if parent != row['before']:
            raise ValueError('before is not the first parent of after')
        for side in ('before', 'after'):
            subprocess.run([*git, 'checkout', '-q', '--detach', row[side]], check=True)
            source = (checkout / row['path']).read_bytes()
            for _, site in sites(row):
                check_site(site, side, source)
            path = output / f'{side}.json'
            with path.open('wb') as out, (output / f'{side}.err').open('wb') as err:
                proc = subprocess.run([binary, '--format', 'json', '--python', python, '.'],
                                      cwd=checkout, stdout=out, stderr=err,
                                      env=dict(os.environ, XDG_CACHE_HOME=str(Path(tmp) / (side + '-cache'))))
            (output / f'{side}.exit').write_text(f'{proc.returncode}\n')
            if proc.returncode not in (0, 1):
                raise ValueError(f'{side} scanner exited {proc.returncode}')
            report = load_report(path, strict=True)
            print(json.dumps({'pr': row['pr'], 'side': side, 'commit': row[side],
                              'toolVersion': report['toolVersion'], 'targetRule': row['rule'], 'tier': row['tier'],
                              **{name: observations(site, side, report) for name, site in sites(row)},
                              'inFunction': function_observations(row, report),
                              'environment': report['environment']}, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('pr', nargs='?', help='owner/repo#number; omit for offline validation')
    parser.add_argument('--verify', action='store_true', help='check GitHub metadata and source for one PR using gh')
    parser.add_argument('--binary', type=Path, default=ROOT / 'target/release/async-doctor')
    parser.add_argument('--python', type=Path, help='prepared external Python environment')
    parser.add_argument('--out', type=Path, help='new directory for the two complete reports')
    args = parser.parse_args()
    cases = read_cases()
    if args.verify:
        if not args.pr or args.pr.lower() not in cases:
            parser.error('--verify requires a known PR')
        verify(cases[args.pr.lower()])
        return
    if args.pr is None:
        print(f'{len(cases)} PRs; {len({k.split("#")[0] for k in cases})} repositories')
        print(dict(Counter(row['change'] for row in cases.values())))
        return
    if args.pr.lower() not in cases or not args.out or not args.python:
        parser.error('replay requires a known PR, --out and --python')
    replay(cases[args.pr.lower()], args.binary.resolve(strict=True),
           args.python.absolute(), args.out.resolve())


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as err:
        sys.exit(str(err))
