class Span:
    def __enter__(self):
        return self

    def __exit__(self, *errors):
        return False

    async def __aenter__(self):
        return self

    async def __aexit__(self, *errors):
        return False


class ChildSpan(Span):
    pass


async def before():
    with Span() as span:
        return span


async def after():
    async with Span() as span:
        return span


async def control():
    with ChildSpan() as span:
        return span
