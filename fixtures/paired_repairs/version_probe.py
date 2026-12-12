import asyncio
from subprocess import check_output


async def before(program: str):
    return check_output([program, "--version"]).strip()


async def after(program: str):
    output = await asyncio.to_thread(check_output, [program, "--version"])
    return output.strip()


async def control(program: str):
    return check_output, [program, "--version"]
