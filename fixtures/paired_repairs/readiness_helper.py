import asyncio
import subprocess


def probe(argv: list[str]):
    return subprocess.run(argv, capture_output=True).returncode == 0


async def before(argv: list[str]):
    return probe(argv)


async def after(argv: list[str]):
    return await asyncio.to_thread(probe, argv)


async def control(argv: list[str]):
    return await asyncio.get_running_loop().run_in_executor(None, probe, argv)
