#!/usr/bin/env python3
"""Compare CLI evidence with calls executed on the asyncio thread in generated code."""

import argparse
import asyncio
from itertools import product
from pathlib import Path
import sys
import tempfile
import time
import venv

from pr_corpus import scan


RELAYS = {
    'forward': 'sink(a)', 'kw': 'sink(flag=a)', 'second': 'sink(b)',
    'both': 'sink(a); sink(b)', 'reverse': 'sink(b); sink(a)',
    'guard': 'if a: sink(b)', 'early': 'if not a: return\n    sink(b)',
    'invert': 'sink(not a)', 'rebind': 'a = b; sink(a)',
    'alias': 'run = sink; run(a)', 'constant': 'sink(True)', 'never': 'sink(False)',
}
CALLS = {
    'direct': '{f}({a}, {b})', 'keyword': '{f}(b={b}, a={a})',
    'alias': 'cb = {f}; cb({a}, {b})',
    'local': 'functools.partial({f}, {a}, {b})()',
    'saved': 'cb = functools.partial({f}, {a}, {b}); cb()',
    'soon': 'loop.call_soon({f}, {a}, {b})',
    'later': 'loop.call_later(0, {f}, {a}, {b})',
    'bound': 'enqueue = loop.call_soon; enqueue({f}, {a}, {b})',
    'partial': 'loop.call_soon(functools.partial({f}, {a}, {b}))',
    'stored': 'cb = functools.partial({f}, {a}, {b}); loop.call_soon(cb)',
    'lambda': 'loop.call_soon(lambda: {f}({a}, {b}))',
    'worker': 'await asyncio.to_thread({f}, {a}, {b})',
}


def generate():
    source = ['''import asyncio, functools, time

def sink(flag: bool = False):
    if flag:
        time.sleep(0.001)
''']
    entries = {}
    for relay, body in RELAYS.items():
        source.append(f'def route_{relay}(a: bool = False, b: bool = False):\n    {body}\n')
        for style, call in CALLS.items():
            for a, b in product((False, True), repeat=2):
                name = f'case_{style}_{relay}_{int(a)}{int(b)}'
                entries[name] = (style, relay)
                expr = call.format(f='route_' + relay, a=a, b=b)
                source.append(f'async def {name}():\n    loop = asyncio.get_running_loop()\n    {expr}\n')
    return '\n'.join(source), entries


async def observe(module, entries):
    observed = set()
    sink = module['sink'].__code__

    def trace(frame, event, arg):
        if event == 'c_call' and arg is time.sleep and frame.f_code is sink:
            observed.add(name)

    # setprofile is thread-local: to_thread calls must not count as loop work.
    loop = asyncio.get_running_loop()
    sys.setprofile(trace)
    try:
        for name in entries:
            await module[name]()
            # Queue the barrier after both call_soon and zero-delay timers.
            barrier = loop.create_future()
            loop.call_later(0, barrier.set_result, None)
            await barrier
    finally:
        sys.setprofile(None)
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    args = parser.parse_args()
    source, entries = generate()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        project = root / 'project'
        project.mkdir()
        path = project / 'cases.py'
        path.write_text(source, encoding='utf-8')
        module = {}
        exec(compile(source, str(path), 'exec'), module)
        observed = asyncio.run(observe(module, entries))
        venv.create(root / 'env', with_pip=False)
        report = scan(args.binary.resolve(), root / 'env', project, root / 'report.json', root / 'cache')

    if len(entries) != 576 or len(observed) != 264:
        raise ValueError(f'unexpected runtime coverage: {len(observed)} of {len(entries)}')
    if (report['asyncEntryCount'] != len(entries) or report['environment']['unresolvedThirdParty']
            or report['environment'].get('limitedInferenceFiles')):
        raise ValueError('incomplete callback coverage')
    findings, candidates = ({item['entry']['name'] for item in report[tier] if item['rule'] == 'blocking-sleep'}
                            for tier in ('findings', 'candidates'))
    # Literal guards must retain their tier, not just some signal. Reassigned
    # parameters and directly invoked partials may still need human review.
    exact = {name for name, (style, relay) in entries.items()
             if style not in ('local', 'saved') and relay not in ('invert', 'rebind')}
    workers = {name for name, (style, _) in entries.items() if style == 'worker'}
    errors = {'silent': observed - findings - candidates, 'false finding': findings - observed,
              'unexpected candidate': exact & candidates, 'offloaded': workers & (candidates | observed)}
    print(f'Python {sys.version.split()[0]}: {len(entries)} entries, {len(observed)} loop sleeps, '
          f'{len(findings & observed)} findings, {len((candidates & observed) - findings)} candidate only')
    for reason, names in errors.items():
        if names:
            print(f'{len(names)} {reason}: {", ".join(sorted(names))}', file=sys.stderr)
    return int(any(errors.values()))


if __name__ == '__main__':
    sys.exit(main())
