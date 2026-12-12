import asyncio
from contextlib import closing
import sqlite3


def query(path: str):
    with closing(sqlite3.connect(path)) as db:
        cursor = db.cursor()
        cursor.execute("SELECT 1")
        return cursor.fetchall()


async def before(cursor: sqlite3.Cursor):
    cursor.execute("SELECT 1")
    return cursor.fetchall()


async def after(path: str):
    return await asyncio.to_thread(query, path)


async def control(cursor: sqlite3.Cursor):
    return cursor.description
