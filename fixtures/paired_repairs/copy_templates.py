import asyncio
import os
from pathlib import Path


def install(source: Path, dest: Path):
    for name in os.listdir(source):
        (dest / name).write_text((source / name).read_text())


async def before(source: Path, dest: Path):
    install(source, dest)


async def after(source: Path, dest: Path):
    await asyncio.get_running_loop().run_in_executor(None, install, source, dest)


async def control(source: Path, dest: Path):
    return [dest / part for part in source.parts]
