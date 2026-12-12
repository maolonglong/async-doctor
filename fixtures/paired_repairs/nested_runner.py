import asyncio


async def before():
    async def step():
        return await asyncio.gather(asyncio.sleep(0))

    return asyncio.run(step())


async def after():
    async def step():
        return await asyncio.gather(asyncio.sleep(0))

    return await step()


async def control():
    return await asyncio.to_thread(lambda: asyncio.run(asyncio.sleep(0)))
