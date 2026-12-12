import asyncio


async def before():
    return input("City: ").strip()


async def after():
    answer = await asyncio.to_thread(input, "City: ")
    return answer.strip()


async def control(answer: asyncio.Future[str]):
    return await asyncio.wait_for(answer, timeout=30)
