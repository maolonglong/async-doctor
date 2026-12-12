import asyncio
from queue import Queue
import time


async def before(ready: asyncio.Event):
    while not ready.is_set():
        time.sleep(0.01)


async def after(ready: asyncio.Event):
    while not ready.is_set():
        await asyncio.sleep(0.01)


async def control(work: Queue):
    return await asyncio.to_thread(work.get, timeout=0.01)
