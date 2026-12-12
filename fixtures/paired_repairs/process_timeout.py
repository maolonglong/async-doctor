import asyncio
from functools import partial
import subprocess


async def before(args: list[str]):
    return subprocess.run(args, timeout=2, check=True)


async def after(args: list[str]):
    return await asyncio.to_thread(subprocess.run, args, timeout=2, check=True)


async def control(args: list[str]):
    job = partial(subprocess.run, args, timeout=2, check=True)
    return await asyncio.get_running_loop().run_in_executor(None, job)
