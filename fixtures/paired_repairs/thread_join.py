import asyncio
from threading import Thread


async def before(worker: Thread):
    if worker.is_alive():
        worker.join(timeout=0.25)


async def after(worker: Thread):
    if worker.is_alive():
        await asyncio.to_thread(worker.join, 0.25)


async def control():
    await asyncio.sleep(0.25)
