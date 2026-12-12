use std::fs;

use super::helpers::temp_project;
use crate::scan_path;

#[test]
fn asyncio_callbacks_follow_saved_schedulers_and_partial_arguments() {
    let dir = temp_project(&[(
        "app.py",
        r#"
import asyncio, concurrent.futures, functools, time
from functools import partial as bind

def pause():
    time.sleep(0.01)

def guarded(enabled, unused=None):
    if enabled:
        pause()

async def saved_method():
    enqueue = asyncio.get_running_loop().call_soon
    enqueue(pause)

async def saved_partial():
    cb = functools.partial(pause)
    asyncio.get_running_loop().call_soon(cb)

async def saved_both():
    loop = asyncio.get_running_loop()
    enqueue = loop.call_later
    submit = enqueue
    enqueue = None
    cb = bind(guarded, True)
    alias = cb
    cb = bind(guarded, False)
    submit(0, alias, False, context=None)

async def saved_keywords():
    enqueue = asyncio.get_running_loop().call_at
    cb = bind(guarded, enabled=False)
    cb = bind(cb, enabled=True)
    enqueue(when=0, callback=cb)

async def saved_done(future: asyncio.Future):
    register = future.add_done_callback
    cb = bind(guarded, True)
    register(cb)

async def saved_external():
    enqueue = asyncio.get_running_loop().call_soon_threadsafe
    cb = bind(time.sleep, 0.01)
    enqueue(callback=cb)

def forward(enabled):
    cb = bind(guarded, enabled)
    enabled = False
    asyncio.get_running_loop().call_soon(cb)

async def forwarded(): forward(True)
async def forwarded_false(): forward(False)

async def saved_lambda():
    fn = lambda: pause()
    cb = bind(fn)
    fn = lambda: None
    asyncio.get_running_loop().call_soon(cb)

def invoke(fn): fn()

async def saved_callable():
    fn = lambda: pause()
    cb = bind(invoke, fn=fn)
    fn = lambda: None
    asyncio.get_running_loop().call_soon(cb)

async def later_rebind():
    fn = lambda: None
    cb = bind(invoke, fn)
    fn = lambda: pause()
    asyncio.get_running_loop().call_soon(cb)

async def changed_keywords():
    cb = bind(guarded, enabled=True)
    alias = cb
    alias.keywords["enabled"] = False
    asyncio.get_running_loop().call_soon(cb)

async def changed_before_execution():
    cb = bind(guarded, enabled=True)
    asyncio.get_running_loop().call_soon(cb)
    cb.keywords.update(enabled=False)

async def disabled():
    enqueue = asyncio.get_running_loop().call_soon
    enqueue(guarded, False)
    cb = bind(guarded, enabled=True)
    enqueue(bind(cb, enabled=False))
    cb = bind(guarded, False)
    enqueue(cb)

async def rebound():
    enqueue = asyncio.get_running_loop().call_soon
    enqueue = lambda fn: None
    enqueue(pause)
    cb = bind(pause)
    cb = lambda: None
    asyncio.get_running_loop().call_soon(cb)

async def ambiguous(flag):
    enqueue = lambda fn: None
    cb = lambda: None
    if flag:
        enqueue = asyncio.get_running_loop().call_soon
        cb = bind(pause)
    enqueue(pause)
    asyncio.get_running_loop().call_soon(cb)

async def shadowed(callbacks, schedulers):
    enqueue = asyncio.get_running_loop().call_soon
    cb = bind(pause)
    for enqueue in schedulers:
        enqueue(pause)
    for cb in callbacks:
        asyncio.get_running_loop().call_soon(cb)

class Other:
    def call_soon(self, cb): pass

async def unrelated(other: Other, future: concurrent.futures.Future, factory):
    enqueue = other.call_soon
    enqueue(pause)
    register = future.add_done_callback
    register(bind(guarded, True))
    cb = factory.partial(pause)
    asyncio.get_running_loop().call_soon(cb)

async def unknown_shape(args, kwargs):
    enqueue = asyncio.get_running_loop().call_soon
    cb = bind(guarded, *args)
    enqueue(cb)
    enqueue(pause, **kwargs)
    enqueue(pause, unsupported=True)

async def coro(): pause()
def gen(): yield pause()

async def deferred():
    enqueue = asyncio.get_running_loop().call_soon
    cb = bind(coro)
    enqueue(cb)
    cb = bind(gen)
    enqueue(cb)
    cb = bind(pause)
    await asyncio.to_thread(cb)
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let _ = fs::remove_dir_all(dir);
    let mut names: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-sleep")
        .map(|f| f.entry.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "coro",
            "forwarded",
            "saved_both",
            "saved_callable",
            "saved_done",
            "saved_external",
            "saved_keywords",
            "saved_lambda",
            "saved_method",
            "saved_partial",
        ]
    );
}
