//! End-to-end tests for first-class `httpx2` support across blocking sinks,
//! async counterparts, async-twin advice, protocol misuse, ephemeral clients,
//! and eager-offload detection.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::helpers::fresh_cache_dir;
use crate::scan_path_with_cache;

fn install_httpx2_stub(root: &Path) {
    let sp = root.join(".venv/lib/python3.12/site-packages");
    let pkg = sp.join("httpx2");
    fs::create_dir_all(pkg.join("websockets")).unwrap();
    fs::create_dir_all(sp.join("fastapi")).unwrap();

    fs::write(
        sp.join("fastapi/__init__.py"),
        concat!(
            "class FastAPI:\n",
            "    def get(self, path):\n",
            "        def deco(fn):\n",
            "            return fn\n",
            "        return deco\n",
        ),
    )
    .unwrap();

    fs::write(
        pkg.join("__init__.py"),
        concat!(
            "from ._alias import alias_httpx\n",
            "from ._api import (\n",
            "    delete, get, head, options, patch, post, put, query, request, stream, websocket,\n",
            ")\n",
            "from ._client import AsyncClient, Client\n",
            "from ._config import create_ssl_context\n",
            "from ._models import Request, Response\n",
            "from ._sse import EventSource, ServerSentEvent\n",
        ),
    )
    .unwrap();
    fs::write(pkg.join("_alias.py"), "def alias_httpx() -> None: ...\n").unwrap();
    fs::write(pkg.join("_config.py"), "def create_ssl_context(): ...\n").unwrap();
    fs::write(
        pkg.join("_models.py"),
        concat!(
            "from collections.abc import AsyncIterator, Iterator\n",
            "class Request: pass\n",
            "class Response:\n",
            "    def read(self) -> bytes: ...\n",
            "    async def aread(self) -> bytes: ...\n",
            "    def iter_bytes(self) -> Iterator[bytes]: ...\n",
            "    async def aiter_bytes(self) -> AsyncIterator[bytes]:\n",
            "        yield b''\n",
            "    async def aiter_text(self) -> AsyncIterator[str]:\n",
            "        yield ''\n",
            "    async def aiter_lines(self) -> AsyncIterator[str]:\n",
            "        yield ''\n",
            "    async def aiter_raw(self) -> AsyncIterator[bytes]:\n",
            "        yield b''\n",
        ),
    )
    .unwrap();
    fs::write(
        pkg.join("_sse.py"),
        concat!(
            "from collections.abc import AsyncIterator, Iterator\n",
            "class ServerSentEvent: pass\n",
            "class EventSource:\n",
            "    def __iter__(self) -> Iterator[ServerSentEvent]:\n",
            "        yield ServerSentEvent()\n",
            "    async def __aiter__(self) -> AsyncIterator[ServerSentEvent]:\n",
            "        yield ServerSentEvent()\n",
        ),
    )
    .unwrap();
    fs::write(
        pkg.join("_api.py"),
        concat!(
            "from contextlib import contextmanager\n",
            "from ._models import Response\n",
            "from .websockets._api import WebSocketSession\n",
            "def request(method: str, url: str) -> Response: ...\n",
            "def get(url: str) -> Response: ...\n",
            "def post(url: str) -> Response: ...\n",
            "def put(url: str) -> Response: ...\n",
            "def patch(url: str) -> Response: ...\n",
            "def delete(url: str) -> Response: ...\n",
            "def head(url: str) -> Response: ...\n",
            "def options(url: str) -> Response: ...\n",
            "def query(url: str) -> Response: ...\n",
            "@contextmanager\n",
            "def stream(method: str, url: str):\n",
            "    yield Response()\n",
            "@contextmanager\n",
            "def websocket(url: str):\n",
            "    yield WebSocketSession()\n",
        ),
    )
    .unwrap();
    fs::write(
        pkg.join("_client.py"),
        concat!(
            "from contextlib import asynccontextmanager, contextmanager\n",
            "from ._models import Request, Response\n",
            "from ._sse import EventSource\n",
            "from .websockets._api import AsyncWebSocketSession, WebSocketSession\n",
            "class BaseClient:\n",
            "    def build_request(self, method: str, url: str) -> Request: ...\n",
            "class Client(BaseClient):\n",
            "    def __init__(self, **kwargs): pass\n",
            "    def get(self, url: str) -> Response: ...\n",
            "    def post(self, url: str) -> Response: ...\n",
            "    def query(self, url: str) -> Response: ...\n",
            "    def request(self, method: str, url: str) -> Response: ...\n",
            "    def send(self, req: Request) -> Response: ...\n",
            "    def close(self) -> None: ...\n",
            "    @contextmanager\n",
            "    def stream(self, method: str, url: str):\n",
            "        yield Response()\n",
            "    @contextmanager\n",
            "    def sse(self, url: str):\n",
            "        yield EventSource()\n",
            "    @contextmanager\n",
            "    def websocket(self, url: str):\n",
            "        yield WebSocketSession()\n",
            "class AsyncClient(BaseClient):\n",
            "    def __init__(self, **kwargs): pass\n",
            "    async def __aenter__(self): return self\n",
            "    async def __aexit__(self, *args): pass\n",
            "    async def get(self, url: str) -> Response: ...\n",
            "    async def query(self, url: str) -> Response: ...\n",
            "    async def aclose(self) -> None: ...\n",
            "    @asynccontextmanager\n",
            "    async def stream(self, method: str, url: str):\n",
            "        yield Response()\n",
            "    @asynccontextmanager\n",
            "    async def sse(self, url: str):\n",
            "        yield EventSource()\n",
            "    @asynccontextmanager\n",
            "    async def websocket(self, url: str):\n",
            "        yield AsyncWebSocketSession()\n",
        ),
    )
    .unwrap();
    fs::write(
        pkg.join("websockets/__init__.py"),
        concat!(
            "from ._api import (\n",
            "    AsyncWebSocketClient,\n",
            "    AsyncWebSocketSession,\n",
            "    WebSocketClient,\n",
            "    WebSocketSession,\n",
            ")\n",
        ),
    )
    .unwrap();
    fs::write(
        pkg.join("websockets/_api.py"),
        concat!(
            "from contextlib import asynccontextmanager, contextmanager\n",
            "class WebSocketSession:\n",
            "    def ping(self): ...\n",
            "    def send_text(self, data: str) -> None: ...\n",
            "    def receive_text(self) -> str: ...\n",
            "    def close(self) -> None: ...\n",
            "class AsyncWebSocketSession:\n",
            "    async def __aenter__(self): return self\n",
            "    async def __aexit__(self, *args): pass\n",
            "    async def send_text(self, data: str) -> None: ...\n",
            "    async def receive_text(self) -> str: ...\n",
            "    async def close(self) -> None: ...\n",
            "class WebSocketClient:\n",
            "    @contextmanager\n",
            "    def connect(self, url: str):\n",
            "        yield WebSocketSession()\n",
            "class AsyncWebSocketClient:\n",
            "    @asynccontextmanager\n",
            "    async def connect(self, url: str):\n",
            "        yield AsyncWebSocketSession()\n",
            "@contextmanager\n",
            "def connect_ws(url: str):\n",
            "    yield WebSocketSession()\n",
            "@asynccontextmanager\n",
            "async def aconnect_ws(url: str):\n",
            "    yield AsyncWebSocketSession()\n",
        ),
    )
    .unwrap();
}

#[test]
fn httpx2_sync_findings_and_async_clean() {
    let dir = TempDir::new().unwrap();
    install_httpx2_stub(dir.path());
    fs::write(
        dir.path().join("app.py"),
        concat!(
            "import httpx2\n",
            "from httpx2.websockets import AsyncWebSocketClient, WebSocketClient\n",
            "from httpx2.websockets._api import aconnect_ws, connect_ws\n",
            "\n",
            "async def bad_module_get():\n",
            "    return httpx2.get('https://example.com')\n",
            "\n",
            "async def bad_module_query():\n",
            "    return httpx2.query('https://example.com')\n",
            "\n",
            "async def bad_module_ws():\n",
            "    with httpx2.websocket('wss://example.com') as ws:\n",
            "        return ws\n",
            "\n",
            "async def bad_client_sse(c: httpx2.Client):\n",
            "    with c.sse('https://example.com/events') as src:\n",
            "        return src\n",
            "\n",
            "async def bad_ws_client(wc: WebSocketClient):\n",
            "    with wc.connect('wss://example.com') as ws:\n",
            "        return ws.receive_text()\n",
            "\n",
            "async def bad_connect_ws():\n",
            "    with connect_ws('wss://example.com') as ws:\n",
            "        return ws\n",
            "\n",
            "async def good_async_client(c: httpx2.AsyncClient):\n",
            "    r = await c.get('https://example.com')\n",
            "    list(r.iter_bytes())\n",
            "    q = await c.query('https://example.com')\n",
            "    async with c.sse('https://example.com/events') as src:\n",
            "        async for _ev in src:\n",
            "            pass\n",
            "    async with c.websocket('wss://example.com') as ws:\n",
            "        await ws.receive_text()\n",
            "    return r, q\n",
            "\n",
            "async def good_async_ws(wc: AsyncWebSocketClient):\n",
            "    async with wc.connect('wss://example.com') as ws:\n",
            "        await ws.send_text('hi')\n",
            "    async with aconnect_ws('wss://example.com') as ws2:\n",
            "        await ws2.receive_text()\n",
            "\n",
            "async def good_non_io(c: httpx2.Client, src: httpx2.EventSource):\n",
            "    req = c.build_request('GET', 'https://example.com')\n",
            "    httpx2.alias_httpx()\n",
            "    ctx = httpx2.create_ssl_context()\n",
            "    # EventSource implements both __iter__ and __aiter__; sync iteration is valid\n",
            "    # when paired with a sync stream (no sync-for-async-iterable FP).\n",
            "    for _ev in src:\n",
            "        pass\n",
            "    return req, ctx\n",
        ),
    )
    .unwrap();

    let cache = fresh_cache_dir("httpx2-sync-async");
    let report = scan_path_with_cache(dir.path(), Some(&cache)).unwrap();
    let entries: Vec<(&str, &str)> = report
        .findings
        .iter()
        .map(|f| (f.entry.name.as_str(), f.rule.as_str()))
        .collect();

    for expected in [
        "bad_module_get",
        "bad_module_query",
        "bad_module_ws",
        "bad_client_sse",
        "bad_ws_client",
        "bad_connect_ws",
    ] {
        assert!(
            entries
                .iter()
                .any(|(fn_name, rule)| *fn_name == expected && *rule == "blocking-http"),
            "expected blocking-http finding for {expected}, got: {entries:?}"
        );
    }
    for clean in ["good_async_client", "good_async_ws", "good_non_io"] {
        assert!(
            !entries.iter().any(|(fn_name, _)| *fn_name == clean),
            "unexpected finding for {clean}: {entries:?}"
        );
    }
    assert!(
        report
            .candidates
            .iter()
            .any(|c| c.entry.name == "good_async_client"
                && c.reason == "possibly-buffered-response"
                && c.rule == "blocking-http")
    );
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn httpx2_protocol_misuse_twins_ephemeral_and_eager_offload() {
    let dir = TempDir::new().unwrap();
    install_httpx2_stub(dir.path());
    fs::write(
        dir.path().join("app.py"),
        concat!(
            "import asyncio\n",
            "from fastapi import FastAPI\n",
            "import httpx2\n",
            "from httpx2.websockets._api import connect_ws\n",
            "\n",
            "app = FastAPI()\n",
            "\n",
            "def make_response() -> httpx2.Response:\n",
            "    return httpx2.Response()\n",
            "\n",
            "async def bad_sync_with_client():\n",
            "    with httpx2.AsyncClient() as c:\n",
            "        return c\n",
            "\n",
            "async def bad_sync_with_sse(c: httpx2.AsyncClient):\n",
            "    with c.sse('https://example.com/events') as src:\n",
            "        return src\n",
            "\n",
            "async def bad_sync_for_aiter(resp: httpx2.Response):\n",
            "    for chunk in resp.aiter_bytes():\n",
            "        pass\n",
            "\n",
            "async def bad_eager_offload():\n",
            "    return await asyncio.to_thread(make_response())\n",
            "\n",
            "async def offloaded_http():\n",
            "    return await asyncio.to_thread(httpx2.get, 'https://example.com')\n",
            "\n",
            "async def offloaded_ws():\n",
            "    return await asyncio.to_thread(connect_ws, 'wss://example.com')\n",
            "\n",
            "@app.get('/items')\n",
            "async def ephemeral_route():\n",
            "    async with httpx2.AsyncClient() as c:\n",
            "        return await c.get('https://example.com')\n",
            "\n",
            "@app.get('/mocked')\n",
            "async def mocked_route():\n",
            "    async with httpx2.AsyncClient(transport='mock') as c:\n",
            "        return await c.get('https://example.com')\n",
        ),
    )
    .unwrap();

    let cache = fresh_cache_dir("httpx2-anti-patterns");
    let report = scan_path_with_cache(dir.path(), Some(&cache)).unwrap();

    let finding_pairs: Vec<(&str, &str)> = report
        .findings
        .iter()
        .map(|f| (f.entry.name.as_str(), f.rule.as_str()))
        .collect();
    assert!(
        finding_pairs.contains(&("bad_sync_with_client", "sync-with-async-cm")),
        "expected sync-with-async-cm on httpx2.AsyncClient, got: {finding_pairs:?}"
    );
    assert!(
        finding_pairs.contains(&("bad_sync_with_sse", "sync-with-async-cm")),
        "expected sync-with-async-cm on httpx2.AsyncClient.sse, got: {finding_pairs:?}"
    );
    assert!(
        finding_pairs.contains(&("bad_sync_for_aiter", "sync-for-async-iterable")),
        "expected sync-for-async-iterable on httpx2.Response.aiter_bytes, got: {finding_pairs:?}"
    );
    assert!(
        finding_pairs.contains(&("bad_eager_offload", "eager-offload-call")),
        "expected eager-offload-call on httpx2.Response return, got: {finding_pairs:?}"
    );

    let advice_summary: Vec<(&str, &str, String)> = report
        .advice
        .iter()
        .map(|a| {
            let resolution = a
                .chain
                .iter()
                .map(|s| s.resolution.as_str())
                .collect::<Vec<_>>()
                .join(" | ");
            (a.entry.name.as_str(), a.rule.as_str(), resolution)
        })
        .collect();
    assert!(
        advice_summary.iter().any(|(fn_name, rule, detail)| {
            *fn_name == "offloaded_http"
                && *rule == "offload-has-async-twin"
                && detail.contains("httpx2.AsyncClient")
        }),
        "expected httpx2.AsyncClient twin advice, got: {advice_summary:?}"
    );
    assert!(
        advice_summary.iter().any(|(fn_name, rule, detail)| {
            *fn_name == "offloaded_ws"
                && *rule == "offload-has-async-twin"
                && detail.contains("httpx2.websockets.AsyncWebSocketClient")
        }),
        "expected httpx2.websockets.AsyncWebSocketClient twin advice, got: {advice_summary:?}"
    );
    assert!(
        advice_summary.iter().any(|(fn_name, rule, _)| {
            *fn_name == "ephemeral_route" && *rule == "ephemeral-async-client"
        }),
        "expected ephemeral-async-client on ephemeral_route, got: {advice_summary:?}"
    );
    assert!(
        !advice_summary
            .iter()
            .any(|(fn_name, _, _)| *fn_name == "mocked_route"),
        "transport= wrapper must not emit ephemeral-async-client: {advice_summary:?}"
    );

    let warm = scan_path_with_cache(dir.path(), Some(&cache)).unwrap();
    assert_eq!(
        serde_json::to_string(&report).unwrap(),
        serde_json::to_string(&warm).unwrap(),
        "cold and warm httpx2 reports must be byte-identical"
    );
    let _ = fs::remove_dir_all(&cache);
}
