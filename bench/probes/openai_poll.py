"""Probe the two pinned openai-python#1415 revisions in separate Linux processes."""

import asyncio
import sys
import threading

import httpx
import openai


async def probe():
    loop = asyncio.get_running_loop()
    loop_thread = threading.get_ident()
    probes = []
    progress = []
    tick = asyncio.Event()

    def audit(event, args):
        if event == 'subprocess.Popen' and args[0] in ('file', 'uname'):
            thread = 'loop' if threading.get_ident() == loop_thread else 'worker'
            probes.append(f'{args[0]}:{thread}')

    def respond(request):
        if len(progress) % 2 == 0:
            tick.clear()
            loop.call_soon(tick.set)
            status = 'queued'
        else:
            status = 'completed'
        progress.append(tick.is_set())
        return httpx.Response(200, json={'id': 'run_test', 'status': status})

    http = httpx.AsyncClient(transport=httpx.MockTransport(respond))
    async with openai.AsyncOpenAI(api_key='test', http_client=http) as client:
        sys.addaudithook(audit)
        for phase in ('cold', 'warm'):
            probes.clear()
            await client.beta.threads.runs.poll('run_test', thread_id='thread_test', poll_interval_ms=50)
            print(f'{phase}: platform probes={probes}, tick between requests={progress[-1]}')
            await asyncio.sleep(0)
    return progress == [False, True, False, True]


if __name__ == '__main__':
    if not asyncio.run(probe()):
        sys.exit('poll did not yield between requests')
