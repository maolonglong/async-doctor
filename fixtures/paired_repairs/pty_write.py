import asyncio
import os


async def before(fd: int, payload: bytes):
    return os.write(fd, payload)


async def after(fd: int, payload: bytes):
    return await asyncio.to_thread(os.write, fd, payload)


async def control(fd: int):
    return await asyncio.to_thread(os.read, fd, 512)
