import asyncio
import sqlite3


class History:
    def __init__(self, database: str):
        self.database = database

    def prune(self, age: int):
        db = sqlite3.connect(self.database)
        try:
            with db:
                db.execute("DELETE FROM entries WHERE age > ?", (age,))
        finally:
            db.close()


async def before(history: History):
    history.prune(7)


async def after(history: History):
    loop = asyncio.get_running_loop()
    await loop.run_in_executor(None, lambda: history.prune(7))


async def control(database: str):
    return History(database)
