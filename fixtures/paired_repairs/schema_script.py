import asyncio
from contextlib import closing
import sqlite3


def initialize(path: str, schema: str):
    with closing(sqlite3.connect(path)) as db:
        db.executescript(schema)


async def before(db: sqlite3.Connection, schema: str):
    db.executescript(schema)


async def after(path: str, schema: str):
    await asyncio.to_thread(initialize, path, schema)


async def control(schema: str):
    return sqlite3.complete_statement(schema)
