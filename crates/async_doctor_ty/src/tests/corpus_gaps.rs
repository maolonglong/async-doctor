//! Corpus recall and precision regression tests.

use std::fs;

use super::helpers::{clone_fixture, fixtures_dir, fresh_cache_dir, temp_project};
use crate::scan_path;
use crate::scan_path_with_cache;

#[test]
fn m3a_redis_await_gather_watch_attr() {
    let dir = clone_fixture("m3a_corpus_gaps");
    let cache = fresh_cache_dir("m3a-redis");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in [
        "redis_sync_await",
        "redis_sync_gather",
        "redis_watch",
        "redis_attr_client",
    ] {
        assert!(
            names.contains(&expected),
            "missing {expected}: findings={names:?}"
        );
    }
    assert!(
        !names.contains(&"redis_asyncio_await_ok"),
        "asyncio redis await must not fire: {names:?}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_begin_entered() {
    let dir = clone_fixture("m3a_corpus_gaps");
    let cache = fresh_cache_dir("m3a-begin");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        names.contains(&"begin_entered"),
        "with Engine.begin() must fire: {names:?}"
    );
    assert!(
        !names.contains(&"begin_not_entered_ok"),
        "bare begin() must not fire: {names:?}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_listen_consumed_and_comprehension() {
    let dir = clone_fixture("m3a_corpus_gaps");
    let cache = fresh_cache_dir("m3a-listen");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in ["listen_consumed", "listen_comprehension"] {
        assert!(
            names.contains(&expected),
            "missing {expected}: findings={names:?}"
        );
    }
    assert!(
        !names.contains(&"listen_bare_ok"),
        "bare listen() must not fire: {names:?}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_unsafe_async_mutation_out_of_scope() {
    let dir = clone_fixture("m3a_corpus_gaps");
    let cache = fresh_cache_dir("m3a-mutation");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        !names.contains(&"unsafe_async_mutation"),
        "shared-state mutation without blocking IO is out of scope: {names:?}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_eager_offload_reports_evaluation_without_prescribing_a_repair() {
    // Copy into an isolated project dir (scanning the fixtures/ tree as a
    // single-file project root can pull sibling .venv noise under parallel tests).
    let src = fs::read_to_string(fixtures_dir().join("m3a_eager_offload.py")).unwrap();
    let dir = temp_project(&[("m3a_eager_offload.py", &src)]);
    let report = scan_path(&dir).unwrap();
    let by_entry: Vec<_> = report
        .findings
        .iter()
        .map(|f| (f.entry.name.as_str(), f))
        .collect();
    for expected in ["eager_to_thread", "eager_run_in_executor"] {
        let hit = by_entry.iter().find(|(n, _)| *n == expected);
        assert!(hit.is_some(), "missing {expected}: {by_entry:?}");
        let finding = hit.unwrap().1;
        assert!(finding.fix.hint.is_empty(), "{expected}: {:?}", finding.fix);
        assert!(
            finding.chain.iter().any(|step| {
                step.resolution
                    .contains("argument evaluated on the event loop before offload")
            }),
            "{expected} must retain eager-evaluation evidence: {:?}",
            finding.chain
        );
    }
    let names: Vec<_> = by_entry.iter().map(|(n, _)| *n).collect();
    for banned in ["passed_to_thread_ok", "passed_run_in_executor_ok"] {
        assert!(
            !names.contains(&banned),
            "{banned} must stay clean: {names:?}"
        );
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn m3a_awaited_async_http_clients_never_fire() {
    let dir = clone_fixture("m3a_async_clients_ok");
    let cache = fresh_cache_dir("m3a-async-http");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        names.is_empty(),
        "awaited AsyncClient / AsyncElasticsearch must stay clean: {names:?} findings={:?}",
        report.findings
    );
    assert!(
        report.candidates.iter().all(|c| c.rule != "blocking-http"),
        "no blocking-http candidates either: {:?}",
        report.candidates
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_structural_async_subclass_wrapper_openai_stream() {
    let dir = clone_fixture("m3a_async_structural_ok");
    let cache = fresh_cache_dir("m3a-struct-async");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for banned in [
        "neg_subclass",
        "neg_non_async_named_wrapper",
        "neg_async_openai_stream",
    ] {
        assert!(
            !names.contains(&banned),
            "{banned} must stay clean (structural async / narrow openai): {names:?} findings={:?}",
            report.findings
        );
    }
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_asyncio_pipeline_execute_still_clean() {
    // Regression: awaited asyncio pipe.execute must not become a sync sink
    // after removing the blanket is_awaited skip.
    let dir = clone_fixture("m2_redis_pipeline_real");
    let cache = fresh_cache_dir("m3a-pipe-neg");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for banned in [
        "sync_pipeline_set_ok",
        "asyncio_pipeline_execute_ok",
        "asyncio_pipeline_set_ok",
        "asyncio_redis_subclass_get_ok",
        "asyncio_redis_from_import_subclass_ok",
        "asyncio_redis_alias_subclass_get_set_ok",
        "asyncio_redis_subclass_super_get_ok",
    ] {
        assert!(
            !names.contains(&banned),
            "{banned} must not fire: {names:?}"
        );
    }
    assert!(
        names.contains(&"sync_pipeline_execute_blocks"),
        "sync pipe.execute must still fire: {names:?}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_sync_redis_subclass_inherits_sink() {
    // Subclasses of sync redis.Redis must fire; asyncio subclasses must not.
    let dir = clone_fixture("m2_redis_pipeline_real");
    let cache = fresh_cache_dir("m3a-redis-sub");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in [
        "sync_redis_subclass_get_blocks",
        "sync_redis_subclass_override_get_blocks",
        "sync_redis_get_blocks",
    ] {
        assert!(
            names.contains(&expected),
            "missing {expected}: findings={names:?}"
        );
    }
    assert!(
        !names.contains(&"asyncio_redis_subclass_get_ok"),
        "asyncio Redis subclass must stay clean: {names:?}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_asyncio_redis_subclass_variants_never_fire() {
    // Receiver-MRO family: asyncio subclasses must stay 0 even when ty resolves
    // get/set to the shared plain-def commands mixin.
    let dir = clone_fixture("m2_redis_pipeline_real");
    let cache = fresh_cache_dir("m3a-asyncio-sub");
    let report = scan_path_with_cache(&dir, Some(&cache)).unwrap();
    let names: Vec<_> = report
        .findings
        .iter()
        .map(|f| f.entry.name.as_str())
        .collect();
    for banned in [
        "asyncio_redis_subclass_get_ok",
        "asyncio_redis_from_import_subclass_ok",
        "asyncio_redis_alias_subclass_get_set_ok",
        "asyncio_redis_subclass_super_get_ok",
    ] {
        assert!(
            !names.contains(&banned),
            "{banned} must stay clean (asyncio subclass MRO): {names:?} findings={:?}",
            report.findings
        );
    }
    // Sync counterparts on the same fixture must still fire.
    for expected in [
        "sync_redis_subclass_get_blocks",
        "sync_redis_subclass_override_get_blocks",
    ] {
        assert!(
            names.contains(&expected),
            "missing sync {expected}: findings={names:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn m3a_eager_inline_fixture() {
    let dir = temp_project(&[(
        "eager.py",
        "import asyncio\nimport time\n\ndef work():\n    time.sleep(1)\n    return 1\n\nasync def handler():\n    await asyncio.to_thread(work())\n",
    )]);
    let report = scan_path(&dir).unwrap();
    assert!(!report.findings.is_empty(), "eager must report");
    assert!(
        report.findings.iter().any(|f| f.chain.iter().any(|step| {
            step.resolution
                .contains("argument evaluated on the event loop before offload")
        })),
        "eager evaluation must remain diagnostic evidence: {:?}",
        report.findings
    );
    assert!(report.findings.iter().all(|f| f.fix.hint.is_empty()));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn inherited_async_cm_and_iterable_protocols_respect_mro_and_prove_only() {
    let dir = temp_project(&[(
        "proto.py",
        r#"
import abc
import asyncio
import contextlib
from typing import Generic, TypeVar
from missing_third_party import UnknownBase

T = TypeVar("T")

class AsyncBaseCM:
    async def __aenter__(self):
        return self
    async def __aexit__(self, *args):
        return None

class ChildCM(AsyncBaseCM):
    pass

class GenericChildCM(AsyncBaseCM, Generic[T]):
    pass

class CustomTimeout(asyncio.Timeout):
    def __init__(self, when: float | None) -> None:
        super().__init__(when)

def make_timeout() -> CustomTimeout:
    return CustomTimeout(None)

class AbstractChildCM(contextlib.AbstractAsyncContextManager):
    async def __aexit__(self, *args):
        return None

class DualOverAsyncCM(AsyncBaseCM):
    def __enter__(self):
        return self
    def __exit__(self, *args):
        return None

class DualBaseCM:
    def __enter__(self):
        return self
    def __exit__(self, *args):
        return None
    async def __aenter__(self):
        return self
    async def __aexit__(self, *args):
        return None

class ChildDualCM(DualBaseCM):
    pass

class SyncMixin:
    def __enter__(self):
        return self
    def __exit__(self, *args):
        return None

class MixedCM(AsyncBaseCM, SyncMixin):
    pass

class UnknownBaseCM(UnknownBase):
    async def __aenter__(self):
        return self
    async def __aexit__(self, *args):
        return None

class NeutralABC(abc.ABC):
    pass

class AsyncBaseIter:
    def __aiter__(self):
        return self
    async def __anext__(self):
        raise StopAsyncIteration

class ChildIter(AsyncBaseIter):
    pass

class DualIter(AsyncBaseIter):
    def __iter__(self):
        return iter(())

class SeqIter(AsyncBaseIter):
    def __getitem__(self, idx):
        return idx

class UnknownBaseIter(UnknownBase):
    def __aiter__(self):
        return self

async def bad_child_cm():
    with ChildCM():
        pass

async def bad_generic_cm():
    with GenericChildCM():
        pass

async def bad_timeout_subclass():
    with make_timeout():
        pass

async def bad_abstract_cm():
    with AbstractChildCM():
        pass

async def ok_dual_override():
    with DualOverAsyncCM():
        pass

async def ok_dual_inherited():
    with ChildDualCM():
        pass

async def ok_mixed_mixin():
    with MixedCM():
        pass

async def ok_unknown_base_cm():
    with UnknownBaseCM():
        pass

async def ok_neutral_abc():
    with NeutralABC():
        pass

async def bad_child_iter():
    for _ in ChildIter():
        pass

async def ok_dual_iter():
    for _ in DualIter():
        pass

async def ok_seq_iter():
    for _ in SeqIter():
        pass

async def ok_unknown_base_iter():
    for _ in UnknownBaseIter():
        pass
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let cm_entries: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.rule == "sync-with-async-cm")
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in [
        "bad_child_cm",
        "bad_generic_cm",
        "bad_timeout_subclass",
        "bad_abstract_cm",
    ] {
        assert!(
            cm_entries.contains(&expected),
            "missing sync-with-async-cm for {expected}: {cm_entries:?}"
        );
    }
    for clean in [
        "ok_dual_override",
        "ok_dual_inherited",
        "ok_mixed_mixin",
        "ok_unknown_base_cm",
        "ok_neutral_abc",
    ] {
        assert!(
            !cm_entries.contains(&clean),
            "unexpected sync-with-async-cm for {clean}: {cm_entries:?}"
        );
    }

    let iter_entries: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.rule == "sync-for-async-iterable")
        .map(|f| f.entry.name.as_str())
        .collect();
    assert_eq!(iter_entries, vec!["bad_child_iter"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn protocol_corrections_require_complete_methods_after_overrides() {
    let report = scan_path(&fixtures_dir().join("protocol_proofs")).unwrap();
    let mut entries = Vec::new();
    for finding in &report.findings {
        if finding.entry.name == "complete" {
            assert_eq!(finding.rule, "sync-with-async-cm");
            assert!(finding.fix.hint.contains("async with"));
        } else {
            assert_eq!(finding.rule, "sync-for-async-iterable");
            assert!(finding.fix.hint.contains("async for"));
        }
        entries.push(finding.entry.name.as_str());
    }
    entries.sort_unstable();
    assert_eq!(
        entries,
        ["complete", "generator", "generator_override", "iterator"]
    );
}

#[test]
fn async_iterator_annotations_do_not_turn_coroutine_factories_into_generators() {
    let dir = temp_project(&[
        (
            "external.pyi",
            "from collections.abc import AsyncIterator\nasync def external_stream() -> AsyncIterator[int]: ...\n",
        ),
        (
            "streams.py",
            r#"
from collections.abc import AsyncIterator
from external import external_stream

async def stream() -> AsyncIterator[int]:
    yield 1

async def open_stream() -> AsyncIterator[int]:
    return stream()

async def placeholder() -> AsyncIterator[int]: ...

async def direct_async_for():
    async for _ in open_stream(): pass

async def direct_for():
    for _ in open_stream(): pass

async def named_async_for():
    it = open_stream()
    async for _ in it: pass

async def discarded():
    open_stream()

async def valid():
    async for _ in await open_stream(): pass
    async for _ in stream(): pass
    async for _ in external_stream(): pass
    async for _ in placeholder(): pass

async def direct_gen_for():
    for _ in stream(): pass
"#,
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    let mut entries = Vec::new();
    for finding in &report.findings {
        if finding.entry.name == "direct_gen_for" {
            assert_eq!(finding.rule, "sync-for-async-iterable");
            assert!(finding.fix.hint.contains("async for"));
        } else {
            assert_eq!(finding.rule, "unawaited-coroutine");
            assert!(finding.fix.hint.is_empty());
        }
        entries.push(finding.entry.name.as_str());
    }
    entries.sort_unstable();
    assert_eq!(
        entries,
        [
            "direct_async_for",
            "direct_for",
            "direct_gen_for",
            "discarded",
            "named_async_for",
        ]
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn sqlalchemy_declarative_base_and_metadata_ddl_report_blocking_db() {
    let dir = temp_project(&[
        (
            "models.py",
            r#"
from sqlalchemy.ext.declarative import declarative_base

Base = declarative_base()

class User(Base):
    pass

def fake_base():
    return object()

FakeBase = fake_base()
"#,
        ),
        (
            "app.py",
            r#"
import asyncio
from models import Base, User, FakeBase

async def bad_base_create_all(engine):
    Base.metadata.create_all(bind=engine)

async def bad_base_drop_all(engine):
    Base.metadata.drop_all(bind=engine)

async def bad_model_reflect(engine):
    User.metadata.reflect(bind=engine)

async def ok_offloaded_create_all(engine):
    await asyncio.to_thread(Base.metadata.create_all, bind=engine)

async def ok_run_sync(conn):
    await conn.run_sync(Base.metadata.create_all)

async def ok_fake_base(engine):
    FakeBase.metadata.create_all(bind=engine)
"#,
        ),
    ]);
    let report = scan_path(&dir).unwrap();
    let db_entries: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.rule == "blocking-db")
        .map(|f| f.entry.name.as_str())
        .collect();
    for expected in [
        "bad_base_create_all",
        "bad_base_drop_all",
        "bad_model_reflect",
    ] {
        assert!(
            db_entries.contains(&expected),
            "missing blocking-db for {expected}: {db_entries:?}"
        );
    }
    for clean in ["ok_offloaded_create_all", "ok_run_sync", "ok_fake_base"] {
        assert!(
            !db_entries.contains(&clean),
            "unexpected blocking-db for {clean}: {db_entries:?}"
        );
    }
    assert!(
        report
            .findings
            .iter()
            .filter(|f| f.rule == "blocking-db")
            .all(|f| f.fix.hint.is_empty()),
        "blocking-db DDL findings must keep empty fix.hint"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn overloaded_async_generator_is_not_flagged_as_unawaited_coroutine() {
    let dir = temp_project(&[(
        "stream_fn.py",
        r#"
from collections.abc import AsyncGenerator
import typing
from typing import TypeVar

T = TypeVar("T")

class Function:
    @typing.overload
    async def astream(self, value: int) -> AsyncGenerator[int]:
        ...

    @typing.overload
    async def astream(self, value: int, to_type: type[T]) -> AsyncGenerator[T]:
        ...

    @typing.final
    async def astream(self, value: int, to_type: type | None = None):
        yield value

    @typing.overload
    async def ainvoke(self, value: int) -> int:
        ...

    @typing.overload
    async def ainvoke(self, value: str) -> str:
        ...

    @typing.final
    async def ainvoke(self, value: int | str) -> int | str:
        return value

    async def ok_stream_call(self) -> list[int]:
        out = []
        async for x in self.astream(1):
            out.append(x)
        return out

    async def bad_sync_for_stream(self) -> list[int]:
        out = []
        for x in self.astream(1):
            out.append(x)
        return out

    async def bad_unawaited_overloaded_coro(self) -> None:
        if self.ainvoke(1):
            pass

    async def bad_async_for_overloaded_coro(self) -> None:
        async for _ in self.ainvoke(1):
            pass
"#,
    )]);
    let report = scan_path(&dir).unwrap();
    let unawaited: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.rule == "unawaited-coroutine")
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        !unawaited.contains(&"Function.ok_stream_call"),
        "overloaded async generator in async for must not fire unawaited-coroutine: {unawaited:?}"
    );
    assert!(
        unawaited.contains(&"Function.bad_unawaited_overloaded_coro"),
        "overloaded coroutine in bool test must still fire unawaited-coroutine: {unawaited:?}"
    );
    assert!(
        unawaited.contains(&"Function.bad_async_for_overloaded_coro"),
        "overloaded coroutine in async for must still fire unawaited-coroutine: {unawaited:?}"
    );
    let sync_for: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.rule == "sync-for-async-iterable")
        .map(|f| f.entry.name.as_str())
        .collect();
    assert!(
        sync_for.contains(&"Function.bad_sync_for_stream"),
        "sync for over overloaded async generator must still fire sync-for-async-iterable: {sync_for:?}"
    );
    let _ = fs::remove_dir_all(dir);
}
