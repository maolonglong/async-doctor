import asyncio
import time


class Poller:
    async def pause(self, seconds: float):
        await asyncio.sleep(seconds)


async def before(milliseconds: int):
    time.sleep(milliseconds / 1000)


async def after(client: Poller, milliseconds: int):
    await client.pause(milliseconds / 1000)


async def control(client: Poller):
    return time.monotonic(), client.pause
