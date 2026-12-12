//! Third-party sink table unit tests.

mod gaps;

use async_doctor_core::SinkTable;

use super::BuiltinSinkTable;
use crate::{RULE_BLOCKING_DB, RULE_BLOCKING_HTTP};

#[test]
fn requests_matches_without_prescribing_another_client() {
    let t = BuiltinSinkTable::new();
    let hit = t.lookup("requests.get").unwrap();
    assert_eq!(hit.rule, RULE_BLOCKING_HTTP);
    assert_eq!(hit.sink_qualname, "requests.get");
    assert!(hit.fix_hint.is_empty());
    assert!(t.async_twin("requests.get").is_none());
}

#[test]
fn family_matchers_keep_diagnoses_without_repair_hints() {
    let t = BuiltinSinkTable::new();
    for (q, rule) in [
        ("requests.Session.close", RULE_BLOCKING_HTTP),
        ("httpx.Client.close", RULE_BLOCKING_HTTP),
        ("urllib3.util.retry.Retry.increment", RULE_BLOCKING_HTTP),
        ("kafka.KafkaConsumer.commit", RULE_BLOCKING_HTTP),
        (
            "confluent_kafka.SerializingProducer.flush",
            RULE_BLOCKING_HTTP,
        ),
        ("elasticsearch.Elasticsearch.delete", RULE_BLOCKING_HTTP),
        (
            "grpc._channel._UnaryUnaryMultiCallable.with_call",
            RULE_BLOCKING_HTTP,
        ),
        ("openai.lib.azure.AzureOpenAI.complete", RULE_BLOCKING_HTTP),
        (
            "anthropic.resources.messages.Messages.create",
            RULE_BLOCKING_HTTP,
        ),
        ("groq.resources.models.Models.list", RULE_BLOCKING_HTTP),
        ("ollama.show", RULE_BLOCKING_HTTP),
        (
            "qdrant_client.QdrantClient.query_points",
            RULE_BLOCKING_HTTP,
        ),
        ("boto3.session.Session.resource", RULE_BLOCKING_HTTP),
        ("botocore.waiter.S3Waiter.wait", RULE_BLOCKING_HTTP),
        ("botocore.client.BaseClient.get_object", RULE_BLOCKING_HTTP),
        ("psycopg.Cursor.fetchall", RULE_BLOCKING_DB),
        ("pymysql.Connection.cursor", RULE_BLOCKING_DB),
        (
            "pymongo.collection.Collection.create_index",
            RULE_BLOCKING_DB,
        ),
        ("sqlmodel.Session.refresh", RULE_BLOCKING_DB),
        ("sqlalchemy.orm.Session.scalar_one", RULE_BLOCKING_DB),
        ("sqlalchemy.orm.Query.all", RULE_BLOCKING_DB),
        (
            "sqlalchemy.engine.Connection.exec_driver_sql",
            RULE_BLOCKING_DB,
        ),
        ("redis.Redis.hget", RULE_BLOCKING_DB),
        ("redis.cluster.RedisCluster.hget", RULE_BLOCKING_DB),
        ("valkey.Valkey.hget", RULE_BLOCKING_DB),
        ("redis.Pipeline.immediate_execute_command", RULE_BLOCKING_DB),
        (
            "redis.cluster.ClusterPipeline.immediate_execute_command",
            RULE_BLOCKING_DB,
        ),
        (
            "valkey.Pipeline.immediate_execute_command",
            RULE_BLOCKING_DB,
        ),
        ("redis.Lock.__enter__", RULE_BLOCKING_DB),
        ("valkey.Lock.__enter__", RULE_BLOCKING_DB),
        ("redis.PubSub.subscribe", RULE_BLOCKING_DB),
        ("valkey.PubSub.subscribe", RULE_BLOCKING_DB),
    ] {
        let hit = t
            .lookup(q)
            .unwrap_or_else(|| panic!("expected sink for {q}"));
        assert_eq!(hit.rule, rule, "{q}");
        assert!(!hit.candidate_only, "{q} must stay a finding");
        assert_eq!(hit.candidate_reason, None, "{q}");
        assert!(hit.fix_hint.is_empty(), "{q}: {}", hit.fix_hint);
    }

    let begin = t
        .lookup("sqlalchemy.engine.base.Engine.begin.__enter__")
        .unwrap();
    assert_eq!(begin.sink_qualname, "sqlalchemy.engine.Engine.begin");
    assert!(begin.with_only);
    assert!(begin.fix_hint.is_empty());
    let listen = t.lookup("valkey.client.PubSub.listen").unwrap();
    assert_eq!(listen.sink_qualname, "valkey.PubSub.listen");
    assert!(listen.consume_only);
    assert!(listen.fix_hint.is_empty());
}

#[test]
fn httpx_async_client_never_fires() {
    let t = BuiltinSinkTable::new();
    assert!(t.lookup("httpx.AsyncClient.get").is_none());
    assert!(t.lookup("httpx.Client.get").is_some());
}

#[test]
fn redis_asyncio_never_fires() {
    let t = BuiltinSinkTable::new();
    assert!(t.lookup("redis.asyncio.Redis.get").is_none());
    assert!(t.lookup("redis.Redis.get").is_some());
}

#[test]
fn redis_pipeline_buffering_never_fires_execute_does() {
    let t = BuiltinSinkTable::new();
    // Receiver-type Pipeline keys (post receiver-preferring extraction).
    assert!(t.lookup("redis.client.Pipeline.set").is_none());
    assert!(t.lookup("redis.client.Pipeline.get").is_none());
    assert!(t.lookup("redis.client.Pipeline.delete").is_none());
    assert!(t.lookup("redis.Redis.pipeline").is_none());
    assert!(t.lookup("redis.Pipeline.set").is_none());
    assert!(t.lookup("redis.client.Pipeline.execute").is_some());
    assert!(t.lookup("redis.Pipeline.execute").is_some());
    assert!(t.lookup("redis.Redis.get").is_some());
    // Mixin defining-class alone still looks like Redis IO — extraction must
    // emit receiver-based keys instead. Async Pipeline.execute must never fire.
    assert!(t.lookup("redis.asyncio.client.Pipeline.execute").is_none());
    assert!(t.lookup("redis.asyncio.Pipeline.execute").is_none());
}

#[test]
fn sqlalchemy_async_session_never_fires() {
    let t = BuiltinSinkTable::new();
    assert!(
        t.lookup("sqlalchemy.ext.asyncio.AsyncSession.execute")
            .is_none()
    );
    assert!(t.lookup("sqlalchemy.orm.Session.execute").is_some());
}

#[test]
fn sqlalchemy_non_io_session_methods_never_fire() {
    let t = BuiltinSinkTable::new();
    for q in [
        "sqlalchemy.orm.Session.add",
        "sqlalchemy.orm.Session.add_all",
        "sqlalchemy.orm.Session.expunge",
        "sqlalchemy.orm.Session.expunge_all",
        "sqlalchemy.orm.Session.expire",
        "sqlalchemy.orm.Session._is_clean",
        "sqlalchemy.orm.Session._expunge_states",
    ] {
        assert!(t.lookup(q).is_none(), "{q} must not be a sink");
    }
    let commit = t.lookup("sqlalchemy.orm.Session.commit").unwrap();
    assert_eq!(commit.sink_qualname, "sqlalchemy.orm.Session.commit");
    let get = t.lookup("sqlalchemy.orm.Session.get").unwrap();
    assert_eq!(get.sink_qualname, "sqlalchemy.orm.Session.get");
    assert!(
        t.lookup("sqlalchemy.orm.Session.bulk_save_objects")
            .is_some()
    );
    assert!(
        t.lookup("sqlalchemy.orm.Session.bulk_insert_mappings")
            .is_some()
    );
    assert!(
        t.lookup("sqlalchemy.orm.Session.bulk_update_mappings")
            .is_some()
    );
    let qiter = t.lookup("sqlalchemy.orm.Query.__iter__").unwrap();
    assert_eq!(qiter.sink_qualname, "sqlalchemy.orm.Query.__iter__");
    assert!(t.lookup("redis.Redis.lock").is_none());
}

#[test]
fn sqlalchemy_sync_ddl_sinks_match_without_async_twin_or_fix_hint() {
    let t = BuiltinSinkTable::new();
    for (input, canonical) in [
        (
            "sqlalchemy.sql.schema.MetaData.create_all",
            "sqlalchemy.schema.MetaData.create_all",
        ),
        (
            "sqlalchemy.schema.MetaData.create_all",
            "sqlalchemy.schema.MetaData.create_all",
        ),
        (
            "sqlalchemy.MetaData.create_all",
            "sqlalchemy.schema.MetaData.create_all",
        ),
        (
            "sqlalchemy.sql.schema.MetaData.drop_all",
            "sqlalchemy.schema.MetaData.drop_all",
        ),
        (
            "sqlalchemy.sql.schema.MetaData.reflect",
            "sqlalchemy.schema.MetaData.reflect",
        ),
        (
            "sqlalchemy.sql.schema.Table.create",
            "sqlalchemy.schema.Table.create",
        ),
        ("sqlalchemy.Table.drop", "sqlalchemy.schema.Table.drop"),
    ] {
        let hit = t
            .lookup(input)
            .unwrap_or_else(|| panic!("{input} must match"));
        assert_eq!(hit.rule, RULE_BLOCKING_DB);
        assert_eq!(hit.sink_qualname, canonical);
        assert!(hit.fix_hint.is_empty(), "{input} must keep empty fix_hint");
        assert!(
            crate::async_twin_for_sink(canonical).is_none(),
            "{canonical} has no async twin (use run_sync)"
        );
    }
    for non_io in [
        "sqlalchemy.sql.schema.MetaData.clear",
        "sqlalchemy.schema.MetaData.remove",
        "sqlalchemy.schema.MetaData.sorted_tables",
        "sqlalchemy.sql.schema.Table.select",
        "sqlalchemy.schema.Table.insert",
    ] {
        assert!(t.lookup(non_io).is_none(), "{non_io} must not be a sink");
    }
}

#[test]
fn redis_factory_and_command_labels() {
    let t = BuiltinSinkTable::new();
    assert!(t.lookup("redis.Redis.from_url").is_none());
    assert!(t.lookup("redis.Redis.from_pool").is_none());
    let get = t.lookup("redis.Redis.get").unwrap();
    assert_eq!(get.sink_qualname, "redis.Redis.get");
    let hget = t.lookup("redis.Redis.hget").unwrap();
    assert_eq!(hget.sink_qualname, "redis.Redis.hget");
}

#[test]
fn urllib_request_urlopen_not_urllib3() {
    let t = BuiltinSinkTable::new();
    let hit = t.lookup("urllib.request.urlopen").unwrap();
    assert_eq!(hit.sink_qualname, "urllib.request.urlopen");
    assert_eq!(hit.rule, RULE_BLOCKING_HTTP);
    let u3 = t.lookup("urllib3.HTTPConnectionPool.urlopen").unwrap();
    assert_eq!(u3.rule, RULE_BLOCKING_HTTP);
    // Family catch-all still labels as urllib3.request for non-exact rows.
    let family = t
        .lookup("urllib3.connectionpool.HTTPConnectionPool.urlopen")
        .unwrap();
    assert!(
        family.sink_qualname.contains("urllib3"),
        "{}",
        family.sink_qualname
    );
}

#[test]
fn openai_async_never_fires() {
    let t = BuiltinSinkTable::new();
    assert!(
        t.lookup("openai.AsyncOpenAI.chat.completions.create")
            .is_none()
    );
    assert!(t.lookup("openai.OpenAI").is_some());
    assert!(t.lookup("openai.OpenAI.chat.completions.create").is_some());
    // Helpers under openai.lib that merely contain "completions" must not match.
    assert!(
        t.lookup("openai.lib._parsing._completions._materialize_input_tools")
            .is_none()
    );
    assert!(
        t.lookup("openai.resources.chat.completions.AsyncCompletions.create")
            .is_none()
    );
}

#[test]
fn stdlib_still_resolves() {
    let t = BuiltinSinkTable::new();
    assert!(t.lookup("time.sleep").is_some());
}

#[test]
fn module_path_async_client_is_counterpart() {
    assert!(crate::is_async_counterpart("httpx.AsyncClient.get"));
    assert!(crate::is_async_counterpart("httpx._client.AsyncClient.get"));
    assert!(crate::is_async_counterpart(
        "elasticsearch.AsyncElasticsearch.search"
    ));
    assert!(crate::is_async_counterpart(
        "elasticsearch._async.client.AsyncElasticsearch.search"
    ));
    // Sync must stay false.
    assert!(!crate::is_async_counterpart("httpx.Client.get"));
    assert!(!crate::is_async_counterpart("httpx._client.Client.get"));
}

#[test]
fn azure_openai_is_blocking_sink() {
    let t = BuiltinSinkTable::new();
    let hit = t.lookup("openai.lib.azure.AzureOpenAI.complete");
    assert!(hit.is_some(), "azure method must be a sink");
    let twin = t
        .async_twin("openai.lib.azure.AzureOpenAI.complete")
        .unwrap();
    assert_eq!(twin.symbol, "openai.AsyncAzureOpenAI");
}

#[test]
fn boto_dynamic_client_methods_match_without_client_substitution_advice() {
    let t = BuiltinSinkTable::new();
    let hit = t
        .lookup("botocore.client.BaseClient.get_object")
        .expect("get_object");
    assert_eq!(hit.rule, RULE_BLOCKING_HTTP);
    assert_eq!(
        hit.sink_qualname,
        "botocore.client.BaseClient._make_api_call"
    );
    assert!(hit.fix_hint.is_empty());
    assert!(t.lookup("botocore.client.BaseClient.meta").is_none());
    assert!(
        t.lookup("botocore.client.BaseClient.get_paginator")
            .is_none()
    );
    assert!(t.lookup("botocore.client.BaseClient.get_waiter").is_none());
    assert!(
        t.lookup("botocore.client.BaseClient.can_paginate")
            .is_none()
    );
    assert!(
        t.lookup("botocore.client.BaseClient.generate_presigned_url")
            .is_none()
    );
    assert!(
        t.lookup("boto3.session.Session.get_available_regions")
            .is_none(),
        "get_available_regions is local metadata, not IO"
    );
    // Session / ComponentLocator internals must never match the AWS-op heuristic.
    for q in [
        "botocore.session.get_session",
        "botocore.session.Session.get_service_model",
        "botocore.session.Session.get_available_regions",
        "botocore.session.Session._get_internal_component",
        "botocore.session.Session.get_component",
        "botocore.session.ComponentLocator.get_component",
        "boto3.session.Session.get_component",
    ] {
        assert!(
            t.lookup(q).is_none(),
            "botocore session/internal {q} must not be a sink"
        );
    }
    assert!(
        t.lookup("botocore.client.BaseClient.describe_db_instances")
            .is_some(),
        "real client describe_* must stay a sink"
    );
    assert!(t.lookup("boto3.client").is_some());
}

#[test]
fn boto_aws_op_heuristic_only_on_client_or_resource() {
    use super::is_boto_client_or_resource_api_qual;

    assert!(is_boto_client_or_resource_api_qual(
        "botocore.client.BaseClient.get_object"
    ));
    assert!(is_boto_client_or_resource_api_qual(
        "botocore.client.S3.get_object"
    ));
    assert!(is_boto_client_or_resource_api_qual(
        "boto3.resources.factory.dynamodb.Table.get_item"
    ));
    assert!(!is_boto_client_or_resource_api_qual(
        "botocore.session.Session.get_service_model"
    ));
    assert!(!is_boto_client_or_resource_api_qual(
        "botocore.session.ComponentLocator.get_component"
    ));
    assert!(!is_boto_client_or_resource_api_qual(
        "botocore.session.get_session"
    ));
    assert!(!is_boto_client_or_resource_api_qual(
        "aiobotocore.client.AioBaseClient.get_object"
    ));
}

#[test]
fn boto3_stubs_package_root_normalizes_to_sync_boto() {
    use super::{
        is_aioboto_package_qual, is_async_counterpart, is_sync_boto_factory_qualname,
        normalize_stubs_package_root,
    };

    assert_eq!(
        normalize_stubs_package_root("boto3-stubs.session.Session.client"),
        "boto3.session.Session.client"
    );
    assert_eq!(
        normalize_stubs_package_root("aioboto3-stubs.session.Session.client"),
        "aioboto3.session.Session.client"
    );
    assert!(is_sync_boto_factory_qualname(
        "boto3-stubs.session.Session.client"
    ));
    assert!(is_sync_boto_factory_qualname(
        "boto3-stubs.session.Session.resource"
    ));
    assert!(!is_sync_boto_factory_qualname(
        "aioboto3-stubs.session.Session.client"
    ));
    assert!(is_aioboto_package_qual(
        "aioboto3-stubs.session.Session.client"
    ));
    assert!(is_async_counterpart(
        "aioboto3-stubs.session.Session.client"
    ));
    let t = BuiltinSinkTable::new();
    assert!(
        t.lookup("boto3-stubs.session.Session.client").is_some(),
        "stubs Session.client must match sync boto factory family"
    );
    assert!(
        t.lookup("aioboto3-stubs.session.Session.client").is_none(),
        "aioboto3-stubs must stay async counterpart"
    );
}

#[test]
fn stdlib_p1_sinks_resolve() {
    let t = BuiltinSinkTable::new();
    for q in [
        "smtplib.SMTP.sendmail",
        "ftplib.FTP.login",
        "zipfile.ZipFile.extractall",
        "tarfile.open",
        "glob.glob",
        "pathlib.Path.iterdir",
        "builtins.input",
        "concurrent.futures._base.Future.result",
        "concurrent.futures.ThreadPoolExecutor.map",
        "concurrent.futures.wait",
    ] {
        assert!(t.lookup(q).is_some(), "missing sink for {q}");
    }
    // asyncio Future must not match concurrent.futures normalization.
    assert!(t.lookup("asyncio.futures.Future.result").is_none());
    assert!(t.lookup("asyncio.Future.result").is_none());
}

#[test]
fn non_io_client_methods_never_fire() {
    let t = BuiltinSinkTable::new();
    for q in [
        "httpx.Client.build_request",
        "httpx.Client.__init__",
        "httpx.Client.__enter__",
        "httpx.Client.__exit__",
        "httpx2.Client.__init__",
        "httpx2.Client.__enter__",
        "httpx2.Client.__exit__",
        "requests.Session.mount",
        "requests.Session.get_adapter",
        "requests.Session.__init__",
        "requests.Session.__enter__",
        "requests.Session.__exit__",
    ] {
        assert!(t.lookup(q).is_none(), "{q} must not be a sink");
    }
    // Neighboring methods still fire.
    for q in [
        "httpx.Client.request",
        "httpx.Client.get",
        "httpx.Client.send",
        "httpx.Client.close",
        "requests.Session.get",
        "requests.Session.send",
        "requests.Session.request",
        "requests.Session.prepare_request",
        "requests.Session.merge_environment_settings",
        "requests.Session.close",
        "requests.Session.mount_for",
    ] {
        assert!(t.lookup(q).is_some(), "{q} must remain a sink");
    }
}

#[test]
fn m2_non_io_client_and_namespace_exclusions() {
    let t = BuiltinSinkTable::new();
    for q in [
        "httpx.Client.mount",
        "pymysql.err.ProgrammingError",
        "pymysql.constants.CLIENT",
        "pymysql.converters.escape_str",
        "kafka.KafkaConsumer.pause",
        "kafka.consumer.group.KafkaConsumer.assignment",
        "kafka.KafkaConsumer.bootstrap_connected",
        "kafka.consumer.KafkaConsumer.subscription",
        "kafka.producer.kafka.KafkaProducer.metrics",
        "openai.OpenAI.with_options",
        "openai.AzureOpenAI.copy",
        "openai.lib.azure.AzureOpenAI.with_options",
        "anthropic.Anthropic.copy",
        "pymysql.Binary",
        "pymysql.escape_string",
        "pymysql.install_as_MySQLdb",
        "pymysql.get_client_info",
        "pymysql.connections.Connection.escape",
        "pymysql.connections.Connection.literal",
        "grpc.ChannelCredentials",
        "grpc.ChannelConnectivity",
        "grpc.ssl_channel_credentials",
        "grpc._channel._UnaryUnaryMultiCallable.future",
        "pymongo.MongoClient.get_database",
        "pymongo.MongoClient.get_default_database",
    ] {
        assert!(t.lookup(q).is_none(), "{q} must not be a sink");
    }
    // Neighbours still fire.
    for q in [
        "httpx.Client.request",
        "pymysql.connect",
        "pymysql.connections.Connection.cursor",
        "pymongo.collection.Collection.find",
        "pymongo.mongo_client.MongoClient",
        "grpc.insecure_channel",
        "grpc._channel._UnaryUnaryMultiCallable.__call__",
        "kafka.KafkaConsumer.poll",
        "kafka.consumer.group.KafkaConsumer.commit",
        "kafka.KafkaProducer.send",
        "openai.OpenAI.close",
        "openai.resources.chat.completions.Completions.create",
        "anthropic.Anthropic.messages",
    ] {
        assert!(t.lookup(q).is_some(), "{q} must remain a sink");
    }
}
