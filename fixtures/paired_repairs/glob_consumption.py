import asyncio
from pathlib import Path
from shutil import copyfile


async def before(root: Path):
    paths = []
    for path in root.glob("**/*.txt"):
        paths.append(path)
    return paths


async def after(root: Path):
    loop = asyncio.get_running_loop()
    return await loop.run_in_executor(None, lambda: list(root.glob("**/*.txt")))


async def control(source: Path, dest: Path):
    loop = asyncio.get_running_loop()
    await loop.run_in_executor(None, copyfile, source, dest)
