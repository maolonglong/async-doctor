from collections.abc import AsyncIterator


class Feed:
    async def open(self) -> AsyncIterator[int]:
        async def numbers():
            yield 42

        return numbers()


async def before(feed: Feed):
    async for value in feed.open():
        return value


async def after(feed: Feed):
    stream = await feed.open()
    async for value in stream:
        return value


async def control():
    return await after(Feed())
