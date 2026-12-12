import asyncio
import importlib.metadata
from pathlib import Path


def installed(name: str) -> str:
    return importlib.metadata.version(name)


async def before(name: str):
    return importlib.metadata.version(name)


async def after(name: str):
    loop = asyncio.get_running_loop()
    return await loop.run_in_executor(None, installed, name)


async def control(folder: Path):
    loop = asyncio.get_running_loop()
    await loop.run_in_executor(None, lambda: folder.mkdir(exist_ok=True))
