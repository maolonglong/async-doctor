import asyncio


class Connection:
    def __init__(self, writer: asyncio.StreamWriter):
        self.writer = writer

    async def close(self):
        self.writer.close()
        await self.writer.wait_closed()


async def before(conn: Connection):
    try:
        await conn.writer.drain()
    finally:
        conn.close()


async def after(conn: Connection):
    try:
        await conn.writer.drain()
    finally:
        await conn.close()


async def control(conn: Connection):
    conn.writer.close()
