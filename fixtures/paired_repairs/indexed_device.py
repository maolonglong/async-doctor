import asyncio


class Device:
    def __init__(self, commands: asyncio.Queue[str]):
        self.commands = commands

    async def stop(self):
        await self.commands.put("stop")


async def before(devices: dict[str, Device], key: str):
    devices[key].stop()


async def after(devices: dict[str, Device], key: str):
    await devices[key].stop()


async def control(devices: dict[str, Device]):
    await asyncio.gather(*(device.stop() for device in devices.values()))
