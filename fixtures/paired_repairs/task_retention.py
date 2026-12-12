import asyncio


async def before():
    loop = asyncio.get_running_loop()
    loop.create_task(asyncio.sleep(1))


async def after(pending: set[asyncio.Task]):
    loop = asyncio.get_running_loop()
    job = loop.create_task(asyncio.sleep(1))
    pending.add(job)
    job.add_done_callback(pending.discard)


async def control(owner):
    loop = asyncio.get_running_loop()
    owner.timer = loop.create_task(asyncio.sleep(1))
