import asyncio
import subprocess


async def before(argv: list[str]):
    subprocess.run(argv, check=True)


async def after(argv: list[str]):
    child = await asyncio.create_subprocess_exec(*argv)
    status = await child.wait()
    if status:
        raise subprocess.CalledProcessError(status, argv)


async def control(child: subprocess.Popen):
    return child.poll()
