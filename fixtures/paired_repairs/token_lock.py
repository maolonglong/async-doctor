import asyncio
import threading


class Cache:
    def __init__(self):
        self.sync_lock = threading.Lock()
        self.async_lock = asyncio.Lock()


async def before(cache: Cache, tokens: asyncio.Queue):
    with cache.sync_lock:
        return await tokens.get()


async def after(cache: Cache, tokens: asyncio.Queue):
    async with cache.async_lock:
        return await tokens.get()


async def control(cache: Cache):
    return cache.sync_lock.locked()
