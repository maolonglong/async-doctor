import asyncio
from io import StringIO
import json


async def before(path: str):
    with open(path) as source:
        return json.load(source)


async def after(path: str):
    def load():
        with open(path) as source:
            return json.load(source)

    return await asyncio.to_thread(load)


async def control(payload: str):
    return json.load(StringIO(payload))
