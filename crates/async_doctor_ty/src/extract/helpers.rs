//! Small call-shape and type-name helpers shared by extraction passes.

use ruff_db::files::FilePath;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::{self as ast, Expr};
use ty_python_core::definition::DefinitionKind;
use ty_python_core::semantic_index;
use ty_python_semantic::SemanticModel;

use crate::cache::third_party_module_path;
use crate::extract::path::module_name_from_relative;

pub(crate) fn is_sync_redis_type(ty: &str) -> bool {
    (ty.contains("redis.") || ty.contains(".redis"))
        && !is_asyncio_redis_type(ty)
        && (ty.contains("Redis") || ty.contains("Pipeline") || ty.contains("StrictRedis"))
}

pub(crate) fn is_redis_commands_mixin(q: &str) -> bool {
    q.contains("redis.commands.core.CoreCommands")
        || q.contains("redis.commands.core.AsyncCoreCommands")
        || q.contains("redis.commands.cluster.")
}

/// True when `q` is a redis commands-core method, including the class-stripped
/// form ty sometimes yields (`redis.commands.core.get`).
pub(crate) fn is_redis_commands_core_method(q: &str) -> bool {
    if q.contains("redis.commands.cluster.") {
        return false;
    }
    is_redis_commands_mixin(q)
        || q.strip_prefix("redis.commands.core.")
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('.'))
}

/// Sync vs asyncio redis client family (from the *receiver* MRO, not the
/// commands-mixin defining class — mixins are shared plain `def`s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedisClientFamily {
    Sync,
    Async,
}

/// Map a redis commands-mixin defining-class qualname to the canonical
/// receiver sink key so project subclasses inherit sync/async status.
///
/// Family must come from the receiver type's MRO (`redis.asyncio.Redis` ⇒
/// async), never from whether the mixin method is `async def`.
pub(crate) fn map_redis_mixin_to_canonical_sink(
    q: &str,
    family: RedisClientFamily,
) -> Option<String> {
    if !is_redis_commands_core_method(q) {
        return None;
    }
    let method = q.rsplit('.').next().filter(|m| !m.is_empty())?;
    match family {
        RedisClientFamily::Async => Some(format!("redis.asyncio.Redis.{method}")),
        RedisClientFamily::Sync => Some(format!("redis.Redis.{method}")),
    }
}

pub(crate) fn qualname_from_definition<'db>(
    model: &SemanticModel<'db>,
    def: ty_python_core::definition::Definition<'db>,
) -> Option<String> {
    let module = module_of_definition(model, def)?;
    qualname_from_definition_with_module(model, def, &module)
}

pub(crate) fn qualname_from_definition_with_module<'db>(
    model: &SemanticModel<'db>,
    def: ty_python_core::definition::Definition<'db>,
    module: &str,
) -> Option<String> {
    let db = model.db();
    let kind = def.kind(db);
    let DefinitionKind::Function(fdef) = kind else {
        // Could be an import binding pointing at a function — use def.name.
        let name = def.name(db)?;
        return Some(format!("{module}.{name}"));
    };
    let parsed = parsed_module(db, def.python_file(db)).load(db);
    let node = fdef.node(&parsed);
    let func_name = node.name.as_str();

    // Enclosing class via scope chain (starting at `def.file_scope(db)`, which
    // for a method is the `class` body scope itself).
    let index = semantic_index(db, def.program_file(db));
    let mut cur = Some(def.file_scope(db));
    let mut class_parts: Vec<&str> = Vec::new();
    while let Some(scope_id) = cur {
        let scope = index.scope(scope_id);
        if let Some(class_ref) = scope.node().as_class() {
            let class_node = class_ref.node(&parsed);
            class_parts.push(class_node.name.as_str());
        }
        cur = index.parent_scope_id(scope_id);
    }
    class_parts.reverse();
    if class_parts.is_empty() {
        Some(format!("{module}.{func_name}"))
    } else {
        Some(format!("{module}.{}.{}", class_parts.join("."), func_name))
    }
}

pub(crate) fn module_of_definition<'db>(
    model: &SemanticModel<'db>,
    def: ty_python_core::definition::Definition<'db>,
) -> Option<String> {
    let db = model.db();
    module_of_file(db, def.file(db))
}

pub(crate) fn module_of_file(
    db: &dyn ty_python_semantic::Db,
    file: ruff_db::files::File,
) -> Option<String> {
    match file.path(db) {
        FilePath::System(sys) => {
            let raw = sys.as_str();
            let owned;
            let s = if raw.contains('\\') {
                owned = raw.replace('\\', "/");
                owned.as_str()
            } else {
                raw
            };
            if let Some(rest) = third_party_module_path(s) {
                let rest = rest.strip_suffix(".pyi").unwrap_or(rest);
                return Some(module_name_from_relative(rest));
            }
            // Best-effort: file stem when we cannot recover the package path.
            let fname = sys.file_name().unwrap_or(raw);
            let fname = fname.strip_suffix(".pyi").unwrap_or(fname);
            Some(module_name_from_relative(fname))
        }
        FilePath::Vendored(vendored) => {
            let raw = vendored.as_str();
            let owned;
            let s = if raw.contains('\\') {
                owned = raw.replace('\\', "/");
                owned.as_str()
            } else {
                raw
            };
            // typeshed: stdlib/time.pyi, stdlib/pathlib/__init__.pyi
            let rest = s
                .strip_prefix("stdlib/")
                .or_else(|| {
                    // stubs/requests/requests/... → skip first component
                    s.strip_prefix("stubs/")
                        .and_then(|r| r.split_once('/').map(|(_, rest)| rest))
                })
                .unwrap_or(s);
            let rest = rest
                .strip_suffix(".pyi")
                .or_else(|| rest.strip_suffix(".py"))
                .unwrap_or(rest);
            Some(module_name_from_relative(rest))
        }
        FilePath::SystemVirtual(_) => None,
    }
}

pub(crate) fn is_callable_ref(expr: &Expr) -> bool {
    match expr {
        Expr::Name(_) | Expr::Attribute(_) | Expr::Lambda(_) => true,
        Expr::Call(call) => is_partial_call(call),
        _ => false,
    }
}

pub(crate) fn is_partial_call(call: &ast::ExprCall) -> bool {
    match call.func.as_ref() {
        Expr::Name(n) if n.id.as_str() == "partial" => true,
        Expr::Attribute(a) if a.attr.as_str() == "partial" => true,
        _ => false,
    }
}

/// Extract the route handler expression from imperative FastAPI/Starlette registration.
pub(crate) fn route_handler_arg(call: &ast::ExprCall) -> Option<&Expr> {
    let attr_name = match call.func.as_ref() {
        Expr::Attribute(a) => Some(a.attr.as_str()),
        Expr::Name(n) => Some(n.id.as_str()),
        _ => None,
    };
    let name = attr_name?;

    match name {
        "add_api_route" | "add_route" => {
            // add_api_route(path, endpoint, ...) — handler at index 1, or endpoint=
            if let Some(arg) = call.arguments.args.get(1) {
                return Some(arg);
            }
            call.arguments
                .keywords
                .iter()
                .find(|k| k.arg.as_ref().is_some_and(|a| a.as_str() == "endpoint"))
                .map(|k| &k.value)
        }
        "Route" | "WebSocketRoute" => {
            // Route(path, endpoint) or Route(path, endpoint=...)
            if let Some(arg) = call.arguments.args.get(1) {
                return Some(arg);
            }
            if let Some(arg) = call.arguments.args.first() {
                // Rare: Route(endpoint) — only if single positional and not a string.
                if !matches!(arg, Expr::StringLiteral(_)) {
                    return Some(arg);
                }
            }
            call.arguments
                .keywords
                .iter()
                .find(|k| {
                    k.arg
                        .as_ref()
                        .is_some_and(|a| matches!(a.as_str(), "endpoint" | "app"))
                })
                .map(|k| &k.value)
        }
        _ => None,
    }
}

pub(crate) fn is_getattr_call(func: &Expr) -> bool {
    match func {
        Expr::Name(n) => n.id.as_str() == "getattr",
        Expr::Attribute(a) => a.attr.as_str() == "getattr",
        _ => false,
    }
}

/// True for redis.asyncio types (client, pipeline, connection, …).
pub(crate) fn is_asyncio_redis_type(ty: &str) -> bool {
    ty.contains("redis.asyncio") || ty.contains("asyncio.client.Pipeline")
}

/// Canonicalize asyncio-redis type strings so site- and dist-packages agree.
pub(crate) fn normalize_asyncio_redis_type(ty: &str) -> String {
    if ty.contains("Pipeline") {
        return "redis.asyncio.client.Pipeline".to_string();
    }
    if ty.contains("Redis") || ty.ends_with(".StrictRedis") {
        return "redis.asyncio.client.Redis".to_string();
    }
    if let Some(rest) = ty.strip_prefix("redis.asyncio.") {
        return format!("redis.asyncio.{rest}");
    }
    ty.to_string()
}

pub(crate) fn is_task_spawn_callee(func: &Expr) -> bool {
    match func {
        Expr::Attribute(attr) => matches!(
            attr.attr.as_str(),
            "create_task" | "ensure_future" | "gather" | "start_soon" | "start" | "add_task"
        ),
        Expr::Name(name) => matches!(name.id.as_str(), "create_task" | "ensure_future" | "gather"),
        _ => false,
    }
}

/// In-memory buffer / byte-stream types that are not blocking file IO.
pub(crate) fn is_in_memory_buffer_type(ty: &str) -> bool {
    let t = ty;
    t.contains("BytesIO")
        || t.contains("StringIO")
        || t.ends_with("bytearray")
        || t.ends_with(".memoryview")
        || t == "memoryview"
        || t.contains("io.BytesIO")
        || t.contains("io.StringIO")
        || t.contains("_io.BytesIO")
        || t.contains("_io.StringIO")
}

/// Qualnames whose first argument is a path/file and may be an in-memory buffer instead.
/// Normalize a typed client root used to override shared `*.resources.*` twin keys.
///
/// Real `AzureOpenAI().chat.completions.create` resolves to
/// `openai.resources...Completions.create` (AsyncOpenAI twin); the constructed
/// class lets advice prefer `AsyncAzureOpenAI` instead.
pub(crate) fn twin_relevant_client_root(ty: &str) -> Option<String> {
    if ty.contains("Async") {
        return None;
    }
    match ty.rsplit('.').next().unwrap_or(ty) {
        "AzureOpenAI" => Some("openai.AzureOpenAI".to_string()),
        "OpenAI" => Some("openai.OpenAI".to_string()),
        "Anthropic" => Some("anthropic.Anthropic".to_string()),
        _ => None,
    }
}

pub(crate) fn is_path_or_file_open_qual(q: &str) -> bool {
    matches!(
        q,
        "builtins.open"
            | "io.open"
            | "hashlib.file_digest"
            | "_hashlib.file_digest"
            | "pathlib.Path.open"
            | "pathlib.Path.read_text"
            | "pathlib.Path.read_bytes"
            | "pathlib.Path.write_text"
            | "pathlib.Path.write_bytes"
    ) || q.ends_with(".Image.open")
        || q.ends_with(".Image.save")
        || q.ends_with("PIL.Image.open")
        || q.ends_with("PIL.Image.save")
}

pub(crate) fn is_archive_ctor_qual(q: &str) -> bool {
    matches!(
        q,
        "zipfile.ZipFile"
            | "tarfile.TarFile"
            | "tarfile.open"
            | "tarfile.TarFile.open"
            | "gzip.open"
            | "gzip.GzipFile"
            | "bz2.open"
            | "bz2.BZ2File"
            | "lzma.open"
            | "lzma.LZMAFile"
    ) || q.ends_with(".ZipFile")
        || q.ends_with(".TarFile")
        || q.ends_with(".GzipFile")
        || q.ends_with(".BZ2File")
        || q.ends_with(".LZMAFile")
        || q.ends_with("tarfile.open")
        || q.ends_with("gzip.open")
        || q.ends_with("bz2.open")
        || q.ends_with("lzma.open")
}

/// Buffer-only archive/compressed-stream ops — safe to skip on BytesIO/StringIO receivers.
pub(crate) fn is_pure_in_memory_archive_method(method: &str) -> bool {
    matches!(
        method,
        "open"
            | "read"
            | "readline"
            | "readlines"
            | "writestr"
            | "writelines"
            | "flush"
            | "getinfo"
            | "infolist"
            | "namelist"
            | "getmembers"
            | "extractfile"
            | "close"
    )
}

/// Archive ops that touch the filesystem even when the archive itself is in memory.
pub(crate) fn is_disk_touching_archive_method(method: &str) -> bool {
    matches!(method, "write" | "extract" | "extractall" | "add")
}

pub(crate) fn is_archive_method_qual(q: &str) -> bool {
    q.starts_with("zipfile.ZipFile.")
        || q.starts_with("tarfile.TarFile.")
        || q.starts_with("tarfile.TarInfo.")
        || q.starts_with("gzip.GzipFile.")
        || q.starts_with("bz2.BZ2File.")
        || q.starts_with("lzma.LZMAFile.")
        || q.starts_with("io.TextIOWrapper.")
        || q.starts_with("_io.TextIOWrapper.")
}

/// Cheap narrowing facts from `isinstance(x, T)` / `x is not None`.
#[derive(Debug, Clone)]
pub(crate) enum NarrowFact {
    /// `isinstance(name, T)` → use this instance qualname for `name`.
    IsInstance(String),
    /// `name is not None` → drop None from unions when resolving `name`.
    NotNone,
}

/// Extract a single cheap narrowing from an `if` test (no `and`/`or` explosion).
pub(crate) fn narrow_from_test(test: &Expr) -> Option<(String, NarrowFact)> {
    match test {
        Expr::Compare(cmp) if cmp.ops.len() == 1 && cmp.operands.len() == 2 => {
            let op = cmp.ops[0];
            let left = &cmp.operands[0];
            let right = &cmp.operands[1];
            // `x is not None` / `x != None`
            if matches!(op, ast::CmpOp::IsNot | ast::CmpOp::NotEq)
                && matches!(right, Expr::NoneLiteral(_))
                && let Expr::Name(n) = left
            {
                return Some((n.id.to_string(), NarrowFact::NotNone));
            }
            None
        }
        Expr::Call(call) => {
            let is_isinstance = match call.func.as_ref() {
                Expr::Name(n) => n.id.as_str() == "isinstance",
                Expr::Attribute(a) => a.attr.as_str() == "isinstance",
                _ => false,
            };
            if !is_isinstance || call.arguments.args.len() < 2 {
                return None;
            }
            let Expr::Name(n) = &call.arguments.args[0] else {
                return None;
            };
            let type_expr = &call.arguments.args[1];
            let ty_name = match type_expr {
                Expr::Name(tn) => tn.id.to_string(),
                Expr::Attribute(attr) => format_attr_path(attr),
                _ => return None,
            };
            Some((n.id.to_string(), NarrowFact::IsInstance(ty_name)))
        }
        _ => None,
    }
}

fn format_attr_path(attr: &ast::ExprAttribute) -> String {
    let mut parts = vec![attr.attr.as_str().to_string()];
    let mut cur = attr.value.as_ref();
    loop {
        match cur {
            Expr::Attribute(a) => {
                parts.push(a.attr.as_str().to_string());
                cur = a.value.as_ref();
            }
            Expr::Name(n) => {
                parts.push(n.id.to_string());
                break;
            }
            _ => break,
        }
    }
    parts.reverse();
    parts.join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_mixin_maps_to_canonical_sinks() {
        assert_eq!(
            map_redis_mixin_to_canonical_sink(
                "redis.commands.core.CoreCommands.get",
                RedisClientFamily::Sync
            )
            .as_deref(),
            Some("redis.Redis.get")
        );
        assert_eq!(
            map_redis_mixin_to_canonical_sink("redis.commands.core.get", RedisClientFamily::Async)
                .as_deref(),
            Some("redis.asyncio.Redis.get")
        );
        assert_eq!(
            map_redis_mixin_to_canonical_sink("redis.commands.core.get", RedisClientFamily::Sync)
                .as_deref(),
            Some("redis.Redis.get")
        );
        assert!(
            map_redis_mixin_to_canonical_sink(
                "redis.commands.cluster.RedisClusterCommands.get",
                RedisClientFamily::Sync
            )
            .is_none()
        );
        assert!(
            map_redis_mixin_to_canonical_sink("redis.Redis.get", RedisClientFamily::Sync).is_none()
        );
    }
}
