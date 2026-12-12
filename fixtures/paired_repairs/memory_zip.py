import asyncio
from io import BytesIO
from zipfile import ZipFile


def preview(payload: bytes) -> bytes:
    with ZipFile(BytesIO(payload)) as archive:
        with archive.open("header.txt") as member:
            return member.read(80)


async def before(payload: bytes):
    return preview(payload)


async def after(payload: bytes):
    loop = asyncio.get_running_loop()
    return await loop.run_in_executor(None, preview, payload)


async def control(stream: asyncio.StreamReader):
    return await stream.read()
