import asyncio
import os


async def before(root: str):
    return os.path.isdir(os.path.join(root, "backup"))


async def after(root: str):
    return await asyncio.to_thread(os.path.isdir, os.path.join(root, "backup"))


async def control(root: str):
    return os.path.dirname(os.path.join(root, "backup"))
