import asyncio
from contextlib import suppress


async def before(ready: asyncio.Event):
    with suppress(TimeoutError), asyncio.timeout(1):
        await ready.wait()


async def after(ready: asyncio.Event):
    with suppress(TimeoutError):
        async with asyncio.timeout(1):
            await ready.wait()


async def control(lock: asyncio.Lock):
    async with lock:
        return lock.locked()
