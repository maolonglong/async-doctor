import asyncio
from pathlib import Path


SOCKET = Path("bus.sock")


async def before():
    if not SOCKET.exists():
        return "offline"


async def after():
    loop = asyncio.get_running_loop()
    if not await loop.run_in_executor(None, SOCKET.exists):
        return "offline"


async def control():
    return SOCKET.is_absolute()
