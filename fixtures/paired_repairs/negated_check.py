import asyncio


class Jobs(asyncio.Queue[bool]):
    async def accepted(self) -> bool:
        return await self.get()


async def before(jobs: Jobs):
    if not jobs.accepted():
        return "rejected"


async def after(jobs: Jobs):
    if not await jobs.accepted():
        return "rejected"


async def control(jobs: Jobs):
    if not jobs.get_nowait():
        return "rejected"
