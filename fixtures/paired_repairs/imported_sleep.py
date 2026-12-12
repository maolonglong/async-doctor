import asyncio
from time import sleep


async def before(delay: float):
    sleep(delay)


async def after(delay: float):
    await asyncio.sleep(delay)


async def control(delay: float):
    await asyncio.to_thread(sleep, delay)
