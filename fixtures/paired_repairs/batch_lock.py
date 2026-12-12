import asyncio
import threading


async def before(lock: threading.Lock, pending: set[int]):
    lock.acquire()
    try:
        pending.clear()
    finally:
        lock.release()


async def after(lock: asyncio.Lock, pending: set[int]):
    await lock.acquire()
    try:
        pending.clear()
    finally:
        lock.release()


async def control(lock: threading.Lock):
    if lock.acquire(blocking=False):
        lock.release()
