import asyncio
import os


def append(name: str, records: list[bytes]):
    fd = os.open(name, os.O_WRONLY | os.O_APPEND)
    with os.fdopen(fd, "ab") as stream:
        stream.writelines(records)


async def before(name: str, records: list[bytes]):
    append(name, records)


async def after(name: str, records: list[bytes]):
    await asyncio.to_thread(append, name, records)


async def control(records: list[bytes]):
    records.append(b"\n")
