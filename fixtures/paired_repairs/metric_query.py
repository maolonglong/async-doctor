import asyncio
import socket


def exchange(host: str):
    with socket.create_connection((host, 9000)) as channel:
        channel.sendall(b"count\n")
        return channel.recv(32)


def count(host: str):
    return int(exchange(host))


async def before(host: str):
    return count(host)


async def after(host: str):
    return await asyncio.get_running_loop().run_in_executor(None, count, host)


async def control(reader: asyncio.StreamReader):
    return int(await reader.read(32))
