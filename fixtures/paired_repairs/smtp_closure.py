import asyncio
import smtplib


async def before(host: str):
    with smtplib.SMTP(host) as mail:
        return mail.noop()


async def after(host: str):
    def probe():
        with smtplib.SMTP(host) as mail:
            return mail.noop()

    return await asyncio.to_thread(probe)


async def control(host: str):
    return await after(host)
