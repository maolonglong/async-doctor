import asyncio
from pathlib import Path


async def before(previous: Path | None, current: Path):
    if previous is not None and previous != current:
        previous.unlink(missing_ok=True)


async def after(previous: Path | None, current: Path):
    if previous is not None and previous != current:
        await asyncio.to_thread(lambda: previous.unlink(missing_ok=True))


async def control(destination: Path, text: str):
    await asyncio.to_thread(destination.write_text, text)
