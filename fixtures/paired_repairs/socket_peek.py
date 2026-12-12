import asyncio
import socket


def peek(conn: socket.socket):
    return conn.recv(1, socket.MSG_PEEK)


async def before(conn: socket.socket):
    return peek(conn)


async def after(conn: socket.socket):
    return await asyncio.to_thread(peek, conn)


async def control(conn: socket.socket):
    conn.setblocking(False)
    return await asyncio.get_running_loop().sock_recv(conn, 1)
