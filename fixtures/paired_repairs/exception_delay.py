from asyncio import gather, sleep


async def before(text: str):
    try:
        return int(text)
    except ValueError:
        sleep(0.1)


async def after(text: str):
    try:
        return int(text)
    except ValueError:
        await sleep(0.1)


async def control():
    await gather(sleep(0.1), sleep(0.2))
