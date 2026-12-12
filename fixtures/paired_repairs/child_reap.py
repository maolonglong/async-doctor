import asyncio
import os


async def before(pid: int):
    return os.waitpid(pid, 0)


async def after(pid: int):
    def reap():
        return os.waitpid(pid, 0)

    loop = asyncio.get_running_loop()
    return await loop.run_in_executor(None, reap)


async def control(port: int):
    _, writer = await asyncio.open_connection("localhost", port)
    writer.close()
    await writer.wait_closed()
