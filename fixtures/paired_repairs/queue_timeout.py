import asyncio
from queue import Queue


async def before(channels: dict[str, Queue], key: str):
    return channels[key].get(timeout=1)


async def after(channels: dict[str, asyncio.Queue], key: str):
    return await asyncio.wait_for(channels[key].get(), timeout=1)


async def control(channels: dict[str, Queue], key: str):
    return channels[key].get_nowait()
