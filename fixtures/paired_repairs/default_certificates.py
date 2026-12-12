import asyncio
import ssl


async def before():
    return ssl.create_default_context()


async def after():
    return await asyncio.get_running_loop().run_in_executor(None, ssl.create_default_context)


async def control():
    return ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
