import asyncio


class Base:
    async def start(self):
        await asyncio.sleep(0)


class Child(Base):
    def notify(self, message: str):
        self.message = message


async def before(child: Child):
    super(Child, child).start()


async def after(child: Child):
    await super(Child, child).start()


async def control(child: Child):
    child.notify("ready")
