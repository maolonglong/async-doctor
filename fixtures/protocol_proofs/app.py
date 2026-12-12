"""Only the complete, unshadowed protocols support a same-object correction."""

from typing import final as typing_final


class Enter:
    async def __aenter__(self):
        return self


class Partial(Enter):
    pass


class Exit:
    async def __aexit__(self, *exc):
        pass


class Complete(Enter, Exit):
    pass


@typing_final
class FinalManager(Complete):
    pass


class Shadowed(Complete):
    __aexit__ = None


class SyncEnter(Complete):
    def __aenter__(self):
        return self


class GeneratorExit(Complete):
    async def __aexit__(self, *exc):
        yield None


class WrongSignature(Complete):
    async def __aexit__(self):
        pass


def final(cls):
    cls.__enter__ = lambda self: self
    cls.__exit__ = lambda self, *exc: None
    return cls


@final
class Dual(Complete):
    pass


class ChildDual(Dual):
    pass


async def incomplete_cm(obj: Enter | Exit):
    with Partial(): pass
    with Exit(): pass
    with obj: pass


async def overridden_cm():
    with Shadowed(): pass
    with SyncEnter(): pass
    with GeneratorExit(): pass
    with WrongSignature(): pass


async def decorated_cm():
    with ChildDual(): pass


async def complete():
    with FinalManager(): pass


class BaseIter:
    async def __aiter__(self):
        yield 1


class GeneratorChild(BaseIter):
    pass


def adapt_iter(cls):
    cls.__iter__ = lambda self: iter([1])
    return cls


@adapt_iter
class DualIter(BaseIter):
    pass


class PartialIter:
    def __aiter__(self):
        return self


class CompleteIter(PartialIter):
    async def __anext__(self):
        raise StopAsyncIteration


class GeneratorOverride(PartialIter):
    async def __aiter__(self):
        yield 1


class SelfOverride(BaseIter):
    def __aiter__(self):
        return self


class WrongNext(CompleteIter):
    def __anext__(self):
        return 1


class WrongIter(CompleteIter):
    def __aiter__(self):
        return iter([1])


class CoroutineIter(CompleteIter):
    async def __aiter__(self):
        return self


class ShadowedIter(BaseIter):
    __aiter__ = None


async def decorated_iter():
    return [i for i in DualIter()]


async def incomplete_iter():
    for _ in PartialIter(): pass
    for _ in SelfOverride(): pass
    for _ in WrongNext(): pass
    for _ in WrongIter(): pass
    for _ in CoroutineIter(): pass
    for _ in ShadowedIter(): pass


async def generator():
    return [i for i in GeneratorChild()]


async def generator_override():
    for _ in GeneratorOverride(): pass


async def iterator():
    it = CompleteIter()
    for _ in it: pass
