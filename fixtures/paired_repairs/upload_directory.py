import asyncio
from pathlib import Path


async def before(base: Path):
    dest = base / "incoming"
    dest.mkdir(parents=True, exist_ok=True)


async def after(base: Path):
    dest = base / "incoming"
    await asyncio.to_thread(dest.mkdir, parents=True, exist_ok=True)


async def control(base: Path):
    await asyncio.to_thread(base.mkdir, parents=True)
