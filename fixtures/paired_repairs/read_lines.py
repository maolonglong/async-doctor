import asyncio
from pathlib import Path


async def before(path: Path):
    return [line for line in path.read_text(encoding="utf8").splitlines() if line]


async def after(path: Path):
    text = await asyncio.to_thread(path.read_text, encoding="utf8")
    return [line for line in text.splitlines() if line]


async def control(path: Path):
    return path.read_text
