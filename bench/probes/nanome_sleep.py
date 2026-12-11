"""Behavioral oracle for nanome-ai/nanome-lib#262. Run only on its pinned source."""

import asyncio
import logging
import runpy
import sys
import warnings


async def fail():
    raise ValueError('probe')


async def yields_during_error_handling(wrapper):
    checkpoint = asyncio.Event()
    asyncio.get_running_loop().call_soon(checkpoint.set)
    await wrapper(fail, (), {})
    return checkpoint.is_set()


if __name__ == '__main__':
    wrapper = runpy.run_path(sys.argv[1])['exception_wrapper']
    logging.disable(logging.CRITICAL)
    with warnings.catch_warnings(record=True) as seen:
        warnings.simplefilter('always', RuntimeWarning)
        yielded = asyncio.run(yields_during_error_handling(wrapper))
    for warning in seen:
        if issubclass(warning.category, RuntimeWarning) and 'was never awaited' in str(warning.message):
            sys.exit(str(warning.message))
    if not yielded:
        sys.exit('error handler returned without yielding to the event loop')
