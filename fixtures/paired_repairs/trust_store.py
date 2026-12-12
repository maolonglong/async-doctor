import asyncio
import ssl


async def before(context: ssl.SSLContext, certificate: str):
    context.load_verify_locations(cafile=certificate)


async def after(context: ssl.SSLContext, certificate: str):
    await asyncio.to_thread(context.load_verify_locations, cafile=certificate)


async def control(context: ssl.SSLContext):
    return context.get_ca_certs()
