import asyncio
import socket


async def before(host: str):
    return socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM)


async def after(host: str):
    return await asyncio.to_thread(socket.getaddrinfo, host, 443, type=socket.SOCK_STREAM)


class Resolver:
    async def get(self, host: str):
        return await asyncio.get_running_loop().getaddrinfo(host, 443)


async def control(client: Resolver, host: str):
    return await client.get(host)
