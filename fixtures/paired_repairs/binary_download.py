import asyncio
from io import BytesIO


def store(name: str, data: bytes):
    with open(name, "wb") as stream:
        stream.write(data)


async def before(name: str, data: bytes):
    with open(name, "wb") as stream:
        stream.write(data)


async def after(name: str, data: bytes):
    await asyncio.get_running_loop().run_in_executor(None, store, name, data)


async def control(data: bytes):
    with BytesIO() as stream:
        return stream.write(data)
