import asyncio


async def before(ready: asyncio.Event):
    while not ready.is_set():
        asyncio.sleep(0.5)


async def after(ready: asyncio.Event):
    while not ready.is_set():
        await asyncio.sleep(0.5)


async def control(ready: asyncio.Event):
    await asyncio.wait_for(ready.wait(), 0.5)
