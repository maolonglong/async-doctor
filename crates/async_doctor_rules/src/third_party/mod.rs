//! Built-in third-party blocking sinks (type-based matching).
//!
//! Used both as a shortcut (skip following into known libraries) and for C
//! extensions without source. Async counterparts must never match.

mod families;
mod sinks;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::sync::OnceLock;

use async_doctor_core::{AsyncTwinHit, SinkHit, SinkTable};
use rustc_hash::FxHashMap;

use crate::async_twin::async_twin_for_sink;
use crate::{BuiltinSink, StdlibSinkTable};

pub use families::{
    aws_op_method_name, is_aioboto_package_qual, is_boto_client_or_resource_api_qual,
    is_sync_boto_factory_qualname, is_sync_boto_package_qual, normalize_stubs_package_root,
};
use families::{is_redis_pipeline_buffering, match_family, normalize_stubs_package_root_cow};
use sinks::THIRD_PARTY_ALIASES;
pub use sinks::THIRD_PARTY_SINKS;

/// Combined stdlib + third-party sink table.
#[derive(Debug, Default, Clone)]
pub struct BuiltinSinkTable {
    stdlib: StdlibSinkTable,
}

impl BuiltinSinkTable {
    pub fn new() -> Self {
        Self {
            stdlib: StdlibSinkTable::new(),
        }
    }
}

impl SinkTable for BuiltinSinkTable {
    fn lookup(&self, qualname: &str) -> Option<SinkHit> {
        let normalized = normalize_third_party(qualname);
        if is_async_counterpart_with_norm(qualname, &normalized) {
            return None;
        }
        if let Some(hit) = lookup_third_party_with_norm(qualname, &normalized) {
            return Some(hit);
        }
        self.stdlib.lookup(qualname)
    }

    fn async_twin(&self, qualname: &str) -> Option<AsyncTwinHit> {
        async_twin_for_sink(qualname)
    }
}

pub(super) fn hit(sink: &BuiltinSink) -> SinkHit {
    sink.hit()
}

pub fn is_async_counterpart(qualname: &str) -> bool {
    let normalized = normalize_third_party(qualname);
    is_async_counterpart_with_norm(qualname, &normalized)
}

fn is_async_counterpart_with_norm(qualname: &str, normalized: &str) -> bool {
    // Normalize stub/runtime layouts (`httpx._client.AsyncClient` → `httpx.AsyncClient`)
    // before matching — follow and lookup must agree, and definition-qualified
    // paths from ty must not slip past the public-type checks.
    if is_async_counterpart_raw(qualname) {
        return true;
    }
    normalized != qualname && is_async_counterpart_raw(normalized)
}

fn is_async_counterpart_raw(q: &str) -> bool {
    let head = q.split('.').next().unwrap_or(q);
    match head {
        "httpx" => {
            return q == "httpx.AsyncClient"
                || q.starts_with("httpx.AsyncClient.")
                || q.split('.').any(|s| s == "AsyncClient");
        }
        "httpx2" => {
            return q == "httpx2.AsyncClient"
                || q.starts_with("httpx2.AsyncClient.")
                || q.split('.').any(|s| {
                    matches!(
                        s,
                        "AsyncClient"
                            | "AsyncWebSocketClient"
                            | "AsyncWebSocketSession"
                            | "aconnect_ws"
                    )
                });
        }
        "aiohttp" | "asyncpg" | "motor" | "aiomysql" | "asyncmy" | "aiosqlite" | "aiokafka"
        | "aiosmtplib" | "aiofiles" => return true,
        "aioboto3" | "aiobotocore" => return is_aioboto_package_qual(q),
        "redis" => {
            return q == "redis.asyncio"
                || q.starts_with("redis.asyncio.")
                || q.contains(".asyncio.");
        }
        "valkey" => {
            return q == "valkey.asyncio"
                || q.starts_with("valkey.asyncio.")
                || q.contains(".asyncio.");
        }
        "sqlalchemy" => {
            if q.starts_with("sqlalchemy.ext.asyncio.") {
                return true;
            }
        }
        "sqlmodel" => {
            if q.starts_with("sqlmodel.ext.asyncio.") {
                return true;
            }
        }
        "pymongo" => {
            return q.starts_with("pymongo.asynchronous.")
                || q == "pymongo.AsyncMongoClient"
                || q.starts_with("pymongo.AsyncMongoClient.")
                || q.split('.').any(|s| s.starts_with("Async"));
        }
        "openai" => {
            return q.starts_with("openai.AsyncOpenAI")
                || q.starts_with("openai.AsyncAzureOpenAI")
                || q.contains("AsyncOpenAI");
        }
        "anthropic" => {
            return q.starts_with("anthropic.AsyncAnthropic")
                || q.starts_with("anthropic.AsyncAnthropicBedrock")
                || q.starts_with("anthropic.AsyncAnthropicVertex")
                || q.contains("AsyncAnthropic");
        }
        "groq" => {
            return q == "groq.AsyncGroq"
                || q.starts_with("groq.AsyncGroq.")
                || q.split('.').any(|s| s.starts_with("Async"));
        }
        "ollama" => {
            return q == "ollama.AsyncClient"
                || q.starts_with("ollama.AsyncClient.")
                || q.split('.').any(|s| s.starts_with("Async"));
        }
        "qdrant_client" => {
            return q == "qdrant_client.AsyncQdrantClient"
                || q.starts_with("qdrant_client.AsyncQdrantClient.")
                || q.starts_with("qdrant_client.async_qdrant_client.")
                || q.split('.').any(|s| s.starts_with("Async"));
        }
        "confluent_kafka" => {
            return q.contains(".aio.") || q.split('.').any(|s| s.starts_with("AIO"));
        }
        "elasticsearch" => {
            return q.starts_with("elasticsearch.AsyncElasticsearch")
                || q.starts_with("elasticsearch.Async")
                || q.starts_with("elasticsearch._async.")
                || q.contains("._async.")
                || q.split('.').any(|s| s.starts_with("Async"));
        }
        "grpc" if q.contains("grpc.aio") => return true,
        "psycopg"
            if q.starts_with("psycopg.AsyncConnection") || q.starts_with("psycopg.AsyncCursor") =>
        {
            return true;
        }
        "psycopg_pool" if q.starts_with("psycopg_pool.AsyncConnectionPool") => return true,
        _ => {}
    }
    // Cross-package substring guards (e.g. wrappers / re-exports naming AsyncSession,
    // AsyncOpenAI, grpc.aio, etc.).
    if q.contains("Async") {
        return q.contains("AsyncSession")
            || q.contains("AsyncEngine")
            || q.contains("AsyncConnection")
            || q.contains("AsyncOpenAI")
            || q.contains("AsyncAnthropic")
            || q.contains("AsyncCursor");
    }
    q.contains("grpc.aio")
}

fn third_party_sink_map() -> &'static FxHashMap<&'static str, SinkHit> {
    static MAP: OnceLock<FxHashMap<&'static str, SinkHit>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = FxHashMap::default();
        for sink in THIRD_PARTY_SINKS {
            map.insert(sink.qualname, hit(sink));
        }
        for &(alias, canonical) in THIRD_PARTY_ALIASES {
            if let Some(&h) = map.get(canonical) {
                map.entry(alias).or_insert(h);
            }
        }
        map
    })
}

fn lookup_third_party_with_norm(qualname: &str, normalized: &str) -> Option<SinkHit> {
    // Pipeline buffering methods are never sinks (even if aliased to Redis.* / Valkey.*).
    if is_redis_pipeline_buffering(qualname) {
        return None;
    }
    if normalized != qualname && is_redis_pipeline_buffering(normalized) {
        return None;
    }
    let map = third_party_sink_map();
    if let Some(&h) = map.get(normalized) {
        return Some(h);
    }
    if normalized != qualname
        && let Some(&h) = map.get(qualname)
    {
        return Some(h);
    }
    // Prefix / suffix heuristics for method families on known sync types.
    if let Some(hit) = match_family(normalized) {
        return Some(hit);
    }
    None
}

fn normalize_third_party(qualname: &str) -> Cow<'_, str> {
    // `boto3-stubs.session.*` → `boto3.session.*` (and aioboto3-stubs → aioboto3).
    let mut q = normalize_stubs_package_root_cow(qualname);
    // Dispatch on the first dotted segment so non-matching quals do O(1) work
    // instead of scanning all 28 prefix replacements.
    let head = q.split('.').next().unwrap_or("");
    let replacements: &[(&str, &str)] = match head {
        "requests" => &[
            ("requests.sessions.Session.", "requests.Session."),
            ("requests.api.", "requests."),
            ("requests.models.", "requests."),
        ],
        "urllib3" => &[
            ("urllib3._request_methods.", "urllib3."),
            ("urllib3.connectionpool.", "urllib3."),
        ],
        "httpx" => &[
            ("httpx._client.", "httpx."),
            ("httpx._api.", "httpx."),
            ("httpx._models.", "httpx."),
        ],
        "httpx2" => &[
            ("httpx2._client.", "httpx2."),
            ("httpx2._api.", "httpx2."),
            ("httpx2._models.", "httpx2."),
            ("httpx2.websockets._api.", "httpx2.websockets."),
        ],
        "redis" => &[("redis.client.", "redis.")],
        "valkey" => &[("valkey.client.", "valkey.")],
        "sqlalchemy" => &[
            ("sqlalchemy.engine.base.", "sqlalchemy.engine."),
            ("sqlalchemy.orm.session.", "sqlalchemy.orm."),
            ("sqlalchemy.orm.query.", "sqlalchemy.orm."),
            ("sqlalchemy.sql.schema.", "sqlalchemy.schema."),
        ],
        "sqlmodel" => &[("sqlmodel.orm.session.", "sqlmodel.")],
        "boto3" => &[("boto3.resources.factory.", "boto3.")],
        "kafka" => &[
            ("kafka.producer.kafka.", "kafka."),
            ("kafka.consumer.group.", "kafka."),
        ],
        "confluent_kafka" => &[("confluent_kafka.cimpl.", "confluent_kafka.")],
        "groq" => &[("groq._client.", "groq.")],
        "ollama" => &[("ollama._client.", "ollama.")],
        "qdrant_client" => &[
            ("qdrant_client.qdrant_client.", "qdrant_client."),
            ("qdrant_client.async_qdrant_client.", "qdrant_client."),
        ],
        "bcrypt" => &[("bcrypt._bcrypt.", "bcrypt.")],
        "argon2" => &[("argon2._password_hasher.", "argon2.")],
        "elasticsearch" => &[("elasticsearch.client.", "elasticsearch.")],
        "pymongo" => &[
            ("pymongo.collection.", "pymongo."),
            ("pymongo.database.", "pymongo."),
            ("pymongo.mongo_client.", "pymongo."),
        ],
        "psycopg2" => &[("psycopg2._psycopg.", "psycopg2.")],
        "psycopg" => &[
            ("psycopg.connection.", "psycopg."),
            ("psycopg.cursor.", "psycopg."),
        ],
        "pymysql" => &[
            ("pymysql.connections.", "pymysql."),
            ("pymysql.cursors.", "pymysql."),
        ],
        "grpc" => &[("grpc._channel.", "grpc.")],
        _ => return q,
    };
    for &(from, to) in replacements {
        if let Some(rest) = q.strip_prefix(from) {
            q = Cow::Owned(format!("{to}{rest}"));
        }
    }
    q
}
