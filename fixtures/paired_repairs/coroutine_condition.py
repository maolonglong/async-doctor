import asyncio


async def before(flag: asyncio.Event):
    if flag.wait():
        return "started"


async def after(flag: asyncio.Event):
    if await flag.wait():
        return "started"


async def control(flag: asyncio.Event):
    if flag.is_set():
        return "started"
