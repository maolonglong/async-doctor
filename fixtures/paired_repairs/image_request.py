import asyncio
from urllib.parse import urljoin
from urllib.request import urlopen


def download(url: str):
    with urlopen(url, timeout=5) as response:
        return response.read()


async def before(url: str):
    with urlopen(url, timeout=5) as response:
        return response.read()


async def after(url: str):
    return await asyncio.to_thread(download, url)


async def control(base: str):
    return urljoin(base, "avatar.png")
