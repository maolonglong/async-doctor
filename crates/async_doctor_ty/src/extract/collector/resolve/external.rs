//! Receiver instance typing and external callee qualname synthesis.

use async_doctor_rules::aws_op_method_name;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::Expr;
use rustc_hash::FxHashSet;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::types::{DynamicType, Type, TypeDefinition};
use ty_python_semantic::{
    ImportAliasResolution, SemanticModel, definitions_for_attribute, definitions_for_name,
};

use super::CallCollector;
use crate::extract::helpers::{
    is_asyncio_redis_type, is_redis_commands_mixin, is_sync_redis_type,
    normalize_asyncio_redis_type,
};

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn type_instance_qualname(&self, expr: &Expr) -> Option<String> {
        // Cheap branch narrowing: isinstance / is not None on a local name.
        if let Expr::Name(n) = expr
            && let Some(fact) = self.locals.narrowed_locals.get(n.id.as_str())
        {
            match fact {
                crate::extract::helpers::NarrowFact::IsInstance(ty) => {
                    return Some(ty.clone());
                }
                crate::extract::helpers::NarrowFact::NotNone => {
                    // Fall through to ty, then drop None-ish union members below.
                }
            }
        }
        let ty = self.inferred_type_cached(expr)?;
        let env = self.model.program_environment();
        let mut name = self.type_to_instance_qualname(ty, &env)?;
        if let Expr::Name(n) = expr
            && matches!(
                self.locals.narrowed_locals.get(n.id.as_str()),
                Some(crate::extract::helpers::NarrowFact::NotNone)
            )
            && (name.ends_with("None") || name.contains("None |") || name.contains("| None"))
        {
            // Defensive: if display still mentions None, prefer ty union filter.
            if let Some(union) = ty.as_union() {
                let env = self.model.program_environment();
                for elem in union.elements(self.model.db()).iter() {
                    if let Some(n) = self.type_to_instance_qualname(*elem, &env)
                        && !n.ends_with("None")
                        && n != "None"
                    {
                        name = n;
                        break;
                    }
                }
            }
        }
        Some(name)
    }

    /// Like [`Self::type_instance_qualname`], but rejects class objects,
    /// `type[T]`, and generic aliases so bare class attributes / class literals
    /// are never mistaken for constructed instances.
    pub(crate) fn type_nominal_instance_qualname(&self, expr: &Expr) -> Option<String> {
        if let Some(ty) = self.inferred_type_cached(expr)
            && type_has_non_instance_class_literal(self.model.db(), ty)
        {
            return None;
        }
        self.type_instance_qualname(expr)
    }

    /// Resolve a concrete instance qualname, including union receivers.
    ///
    /// For `Pipeline | ClusterPipeline` (all asyncio redis) → asyncio Pipeline.
    /// Mixed asyncio/sync redis → `None` (caller must not fall back to a sync
    /// mixin sink; prefer unresolved/candidate).
    pub(crate) fn type_to_instance_qualname(
        &self,
        ty: Type<'db>,
        env: &ty_python_semantic::ProgramEnvironment<'db>,
    ) -> Option<String> {
        if let Some(union) = ty.as_union() {
            let mut names: Vec<String> = Vec::new();
            for elem in union.elements(self.model.db()).iter() {
                // Skip trivial None/Never noise in Optional unions and gradual
                // `Unknown` arms injected by `ty` on unannotated class methods;
                // explicit `Any` or conflicting concrete classes still abort.
                if matches!(elem, Type::Never | Type::Dynamic(DynamicType::Unknown))
                    || elem.is_none(self.model.db())
                {
                    continue;
                }
                names.push(self.type_to_instance_qualname(*elem, env)?);
            }
            names.sort();
            names.dedup();
            if names.is_empty() {
                return None;
            }
            let all_asyncio = names.iter().all(|n| is_asyncio_redis_type(n));
            let any_asyncio = names.iter().any(|n| is_asyncio_redis_type(n));
            let any_sync_redis = names.iter().any(|n| is_sync_redis_type(n));
            if all_asyncio {
                // Prefer Pipeline when any member is a Pipeline.
                if names.iter().any(|n| n.contains("Pipeline")) {
                    return Some("redis.asyncio.client.Pipeline".to_string());
                }
                return Some("redis.asyncio.client.Redis".to_string());
            }
            if any_asyncio && any_sync_redis {
                // Mixed → do not pick a sync sink; signal via None so callers
                // avoid mixin→Redis normalization (emit unresolved instead).
                return None;
            }
            if names.len() == 1 {
                return names.into_iter().next();
            }
            // Only collapse multi-arm unions across proven IO-equivalent
            // platform/cluster/disk-stream variants — never unrelated classes
            // that merely share a top-level package (`FileIO | StringIO`,
            // `asyncio.Lock | asyncio.Runner`, `httpx.Client | httpx.Headers`).
            if names.iter().all(|n| is_concrete_os_path_qual(n)) {
                return Some("pathlib.Path".to_string());
            }
            if names
                .iter()
                .all(|n| is_sync_redis_type(n) && !n.contains("Pipeline"))
            {
                return Some("redis.client.Redis".to_string());
            }
            if names.iter().all(|n| is_sync_valkey_client_qual(n)) {
                return Some("valkey.client.Valkey".to_string());
            }
            if names.iter().all(|n| is_concrete_disk_io_qual(n)) {
                return names.into_iter().next();
            }
            return None;
        }

        let def = ty.definition(self.model.db(), env)?;
        match def {
            TypeDefinition::StaticClass(definition) | TypeDefinition::DynamicClass(definition) => {
                let name = definition.name(self.model.db())?;
                let module = self.module_of_def(definition)?;
                Some(format!("{module}.{name}"))
            }
            TypeDefinition::Function(_) => None,
            TypeDefinition::Module(module) => {
                Some(module.name(self.model.db()).as_str().to_string())
            }
            _ => None,
        }
    }

    pub(crate) fn external_qualname(&mut self, func: &Expr) -> Option<String> {
        let key = (func as *const Expr as usize, self.in_awaited_call);
        if let Some(cached) = self.memo.ext_qual.get(&key) {
            return cached.clone();
        }
        let result = self.compute_external_qualname(func);
        self.memo.ext_qual.insert(key, result.clone());
        result
    }

    fn compute_external_qualname(&mut self, func: &Expr) -> Option<String> {
        // For attributes, ALWAYS prefer `{receiver_type}.{attr}` over the
        // defining class. Mixin-inherited methods (e.g. redis CoreCommands.set
        // on a Pipeline instance) must key off the *receiver* so Pipeline
        // buffering is not mistaken for Redis IO.
        if let Expr::Attribute(attr) = func {
            // Future completion guards and sink identity must use the same
            // actual method, including inherited methods on project subclasses.
            if matches!(attr.attr.as_str(), "result" | "exception")
                && self.is_concurrent_future_method(attr)
            {
                return Some(format!("concurrent.futures.Future.{}", attr.attr.as_str()));
            }
            // Prefer bindings from `async with r.pipeline() as pipe`.
            if let Expr::Name(n) = attr.value.as_ref()
                && let Some(recv) = self.locals.async_with_receivers.get(n.id.as_str())
            {
                return Some(format!("{recv}.{}", attr.attr.as_str()));
            }
            // Explicit `isinstance(x, Cls)` branch narrowing overrides wider
            // union inference on `x`.
            if let Expr::Name(n) = attr.value.as_ref()
                && let Some(crate::extract::helpers::NarrowFact::IsInstance(recv)) =
                    self.locals.narrowed_locals.get(n.id.as_str()).cloned()
            {
                let recv = if is_asyncio_redis_type(&recv) {
                    normalize_asyncio_redis_type(&recv)
                } else {
                    recv
                };
                return Some(format!("{recv}.{}", attr.attr.as_str()));
            }
            // Union receivers (Pipeline | ClusterPipeline, Redis | RedisCluster).
            let val_ty = self.inferred_type_cached(&attr.value);
            if let Some(ty) = val_ty {
                let env = self.model.program_environment();
                if ty.as_union().is_some() {
                    match self.type_to_instance_qualname(ty, &env) {
                        Some(recv) => {
                            let recv = if is_asyncio_redis_type(&recv) {
                                normalize_asyncio_redis_type(&recv)
                            } else {
                                recv
                            };
                            return Some(format!("{recv}.{}", attr.attr.as_str()));
                        }
                        None => {
                            // Mixed asyncio|sync (or unnameable union): never fall
                            // through to CoreCommands → sync Redis.
                            if self.expr_looks_like_asyncio_redis(&attr.value) {
                                return Some(format!(
                                    "redis.asyncio.client.Pipeline.{}",
                                    attr.attr.as_str()
                                ));
                            }
                            return None;
                        }
                    }
                }
            }
            // boto3 clients are dynamically typed (stubs often return `object`).
            // Prefer syntactic receivers before weak typed `{object}.get_object`.
            // Never synthesize sync botocore ops for aioboto3/aiobotocore receivers
            // (incl. `async with session.client(...) as x` / awaited calls on them).
            if self.index.project_has_boto
                && aws_op_method_name(attr.attr.as_str())
                && !self.expr_is_aio_boto_receiver(&attr.value)
                && !(self.in_awaited_call && self.expr_binds_aio_boto(&attr.value))
                && self.expr_is_boto_factory_or_receiver(&attr.value)
            {
                return Some(format!("botocore.client.BaseClient.{}", attr.attr.as_str()));
            }
            let recv_opt = if let Some(ty) = val_ty {
                let env = self.model.program_environment();
                self.type_to_instance_qualname(ty, &env)
            } else {
                None
            };
            if let Some(recv) = recv_opt {
                let recv = if is_asyncio_redis_type(&recv) {
                    normalize_asyncio_redis_type(&recv)
                } else {
                    recv
                };
                // Known redis receivers (Redis / Pipeline / asyncio): prefer
                // receiver over mixin defining class.
                if is_asyncio_redis_type(&recv) || is_sync_redis_type(&recv) {
                    return Some(format!("{recv}.{}", attr.attr.as_str()));
                }
                // Project subclass / `super()` inside an override: map through
                // the MRO defining class so sync-sink status is inherited;
                // async defs stay on the asyncio key. Stdlib/vendored types
                // (e.g. `builtins.str`, `logging.Logger`, `pathlib.Path`) never
                // subclass `redis.commands.core.CoreCommands`.
                let receiver_is_vendored = !self.expr_is_super(&attr.value)
                    && val_ty.is_some_and(|ty| {
                        let env = self.model.program_environment();
                        match ty.definition(self.model.db(), &env) {
                            Some(
                                TypeDefinition::StaticClass(def)
                                | TypeDefinition::DynamicClass(def),
                            ) => matches!(
                                def.file(self.model.db()).path(self.model.db()),
                                ruff_db::files::FilePath::Vendored(_)
                            ),
                            Some(TypeDefinition::Module(m)) => {
                                m.file(self.model.db()).is_some_and(|f| {
                                    matches!(
                                        f.path(self.model.db()),
                                        ruff_db::files::FilePath::Vendored(_)
                                    )
                                })
                            }
                            _ => false,
                        }
                    });
                if !receiver_is_vendored && let Some(mapped) = self.attribute_redis_mixin_sink(attr)
                {
                    return Some(mapped);
                }
                // `super` is a proxy. Fall through to the defining method below;
                // a shared `builtins.super.__init__` key aliases unrelated bases.
                if recv != "builtins.super" {
                    return Some(format!("{recv}.{}", attr.attr.as_str()));
                }
            }
            // dist-packages / weak typing: still recognize asyncio redis receivers.
            if self.expr_looks_like_asyncio_redis(&attr.value) {
                return Some(format!("redis.asyncio.client.Redis.{}", attr.attr.as_str()));
            }
            // SQLAlchemy `Base = declarative_base()` is annotated `-> Any`, so
            // `Base.metadata` loses its `MetaData` type in ty. Prove that the
            // receiver is `<Base>.metadata` on a SQLAlchemy declarative base.
            if matches!(attr.attr.as_str(), "create_all" | "drop_all" | "reflect")
                && let Expr::Attribute(meta_attr) = attr.value.as_ref()
                && meta_attr.attr.as_str() == "metadata"
                && self.expr_is_sqlalchemy_declarative_base(&meta_attr.value)
            {
                return Some(format!("sqlalchemy.schema.MetaData.{}", attr.attr.as_str()));
            }
            // Do not map bare CoreCommands without a typed non-redis receiver:
            // untyped Pipeline shares that mixin and must stay non-sink.
        }

        // Prefer definitions_for_* → file_to_module + name + enclosing class.
        let resolved = self.resolved_defs_cached(func);

        for def in resolved.into_iter().flatten() {
            if let Some(q) = self.qualname_from_def(def) {
                // Bare redis mixin defs (no Attribute receiver context) are not
                // sync-IO evidence — Pipeline buffering shares those mixins.
                if is_redis_commands_mixin(&q) {
                    continue;
                }
                return Some(q);
            }
        }

        if let Some(q) = self.resolve_uninstalled_resource_qualname(func) {
            return Some(q);
        }

        let ty = self.inferred_type_cached(func)?;
        let env = self.model.program_environment();
        match ty.definition(self.model.db(), &env)? {
            TypeDefinition::Function(def) => {
                let q = self.qualname_from_def(def)?;
                if is_redis_commands_mixin(&q) {
                    return None;
                }
                Some(q)
            }
            TypeDefinition::Module(module) => {
                Some(module.name(self.model.db()).as_str().to_string())
            }
            TypeDefinition::StaticClass(def) | TypeDefinition::DynamicClass(def) => {
                let name = def.name(self.model.db())?;
                let module = self.module_of_def(def)?;
                Some(format!("{module}.{name}"))
            }
            _ => None,
        }
    }

    /// Cheap pre-filter using `definitions_for_name` ONLY (never `inferred_type` /
    /// `infer_complete_scope_types`). Returns `false` when `func` is provably
    /// bound to a definition outside `allowed_roots` (top-level module names).
    pub(crate) fn call_func_may_belong_to_roots(
        &self,
        func: &Expr,
        allowed_roots: &[&str],
    ) -> bool {
        let matches_root = |module: &str| {
            let root = module.split('.').next().unwrap_or(module);
            allowed_roots.iter().any(|&a| root == a || module == a)
        };
        match func {
            Expr::Name(_) => {
                let resolved = self.resolved_defs_cached(func);
                if resolved.is_empty() {
                    return true;
                }
                let db = self.model.db();
                let mut saw_concrete = false;
                for def in resolved.into_iter().flatten() {
                    match def.kind(db) {
                        ty_python_core::definition::DefinitionKind::Function(_)
                        | ty_python_core::definition::DefinitionKind::Class(_) => {
                            let Some(module) = self.module_of_def(def) else {
                                return true;
                            };
                            if matches_root(&module) {
                                return true;
                            }
                            saw_concrete = true;
                        }
                        _ => return true,
                    }
                }
                !saw_concrete
            }
            Expr::Attribute(attr) => {
                // Only inspect the root `Name` via `definitions_for_name` — NEVER
                // call `definitions_for_attribute` here (that invokes `inferred_type`
                // on `attr.value` and triggers `infer_complete_scope_types`).
                let Expr::Name(_) = attr.value.as_ref() else {
                    return true;
                };
                let resolved = self.resolved_defs_cached(&attr.value);
                if resolved.is_empty() {
                    return true;
                }
                let db = self.model.db();
                let mut saw_concrete = false;
                for def in resolved.into_iter().flatten() {
                    match def.kind(db) {
                        ty_python_core::definition::DefinitionKind::Class(_)
                        | ty_python_core::definition::DefinitionKind::Function(_) => {
                            let Some(module) = self.module_of_def(def) else {
                                return true;
                            };
                            if matches_root(&module) {
                                return true;
                            }
                            saw_concrete = true;
                        }
                        ty_python_core::definition::DefinitionKind::Import(imp) => {
                            let parsed =
                                ruff_db::parsed::parsed_module(db, def.python_file(db)).load(db);
                            let alias = imp.alias(&parsed);
                            let mod_name = alias.name.as_str();
                            if matches_root(mod_name) {
                                return true;
                            }
                            // Only trust non-first-party modules directly (a first-party
                            // module could re-export a stdlib symbol like `io.BytesIO`).
                            let head = mod_name.split('.').next().unwrap_or(mod_name);
                            if self.is_first_party_head(head) {
                                return true;
                            }
                            saw_concrete = true;
                        }
                        _ => return true,
                    }
                }
                !saw_concrete
            }
            _ => true,
        }
    }

    fn expr_is_sqlalchemy_declarative_base(&self, expr: &Expr) -> bool {
        let mut visited = FxHashSet::default();
        self.expr_is_sqlalchemy_declarative_base_in(self.model, expr, &mut visited, 0)
    }

    fn expr_is_sqlalchemy_declarative_base_in(
        &self,
        model: &SemanticModel<'db>,
        expr: &Expr,
        visited: &mut FxHashSet<Definition<'db>>,
        depth: usize,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        let resolved = match expr {
            Expr::Name(name) => definitions_for_name(
                model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => definitions_for_attribute(model, attr),
            _ => Vec::new(),
        };
        if resolved.is_empty() {
            return false;
        }
        for r in &resolved {
            let Some(def) = r.definition() else {
                return false;
            };
            if !self.def_is_sqlalchemy_declarative_base(def, visited, depth) {
                return false;
            }
        }
        true
    }

    fn def_is_sqlalchemy_declarative_base(
        &self,
        def: Definition<'db>,
        visited: &mut FxHashSet<Definition<'db>>,
        depth: usize,
    ) -> bool {
        if depth > 8 || !visited.insert(def) {
            return false;
        }
        let db = self.model.db();
        if let Some(name) = def.name(db)
            && name == "DeclarativeBase"
            && let Some(module) = self.module_of_def(def)
            && (module == "sqlalchemy.orm" || module.starts_with("sqlalchemy.orm."))
        {
            return true;
        }
        let parsed = parsed_module(db, def.python_file(db)).load(db);
        let def_model = SemanticModel::new(db, def.program_file(db));
        match def.kind(db) {
            DefinitionKind::Assignment(a) if a.unpack().is_none() => {
                let Expr::Call(call) = a.value(&parsed) else {
                    return false;
                };
                self.call_is_sqlalchemy_declarative_base_factory(&def_model, call)
            }
            DefinitionKind::AnnotatedAssignment(a) => {
                let Some(Expr::Call(call)) = a.value(&parsed) else {
                    return false;
                };
                self.call_is_sqlalchemy_declarative_base_factory(&def_model, call)
            }
            DefinitionKind::Class(cdef) => {
                let class_node = cdef.node(&parsed);
                class_node.bases().iter().any(|base| {
                    let target = match base {
                        Expr::Subscript(sub) => sub.value.as_ref(),
                        other => other,
                    };
                    self.expr_is_sqlalchemy_declarative_base_in(
                        &def_model,
                        target,
                        visited,
                        depth + 1,
                    )
                })
            }
            _ => false,
        }
    }

    fn call_is_sqlalchemy_declarative_base_factory(
        &self,
        model: &SemanticModel<'db>,
        call: &ruff_python_ast::ExprCall,
    ) -> bool {
        let db = model.db();
        let resolved = match call.func.as_ref() {
            Expr::Name(name) => definitions_for_name(
                model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => definitions_for_attribute(model, attr),
            _ => Vec::new(),
        };
        if !resolved.is_empty() {
            return resolved.iter().all(|r| {
                let Some(def) = r.definition() else {
                    return false;
                };
                match def.kind(db) {
                    DefinitionKind::Function(_) => {
                        let Some(name) = def.name(db) else {
                            return false;
                        };
                        let Some(module) = self.module_of_def(def) else {
                            return false;
                        };
                        (module == "sqlalchemy" || module.starts_with("sqlalchemy."))
                            && matches!(name.as_str(), "declarative_base" | "generate_base")
                    }
                    DefinitionKind::ImportFrom(imp) => {
                        let parsed = parsed_module(db, def.python_file(db)).load(db);
                        let node = imp.import(&parsed);
                        let alias = imp.alias(&parsed);
                        let module = node.module.as_ref().map(|m| m.as_str()).unwrap_or("");
                        (module == "sqlalchemy" || module.starts_with("sqlalchemy."))
                            && alias.name.as_str() == "declarative_base"
                    }
                    _ => false,
                }
            });
        }
        // Fallback when sqlalchemy is not installed and accessed as module attribute
        // (`sqlalchemy.orm.declarative_base()`).
        if let Expr::Attribute(attr) = call.func.as_ref()
            && attr.attr.as_str() == "declarative_base"
        {
            return self.expr_is_sqlalchemy_module(model, &attr.value);
        }
        false
    }

    fn expr_is_sqlalchemy_module(&self, model: &SemanticModel<'db>, expr: &Expr) -> bool {
        match expr {
            Expr::Name(name) => {
                let resolved = definitions_for_name(
                    model,
                    name.id.as_str(),
                    name.into(),
                    ImportAliasResolution::PreserveAliases,
                );
                let db = model.db();
                !resolved.is_empty()
                    && resolved.iter().all(|r| {
                        let Some(def) = r.definition() else {
                            return false;
                        };
                        let parsed = parsed_module(db, def.python_file(db)).load(db);
                        match def.kind(db) {
                            DefinitionKind::Import(imp) => {
                                let m = imp.alias(&parsed).name.as_str();
                                m == "sqlalchemy" || m.starts_with("sqlalchemy.")
                            }
                            DefinitionKind::ImportFrom(imp) => {
                                let m = imp
                                    .import(&parsed)
                                    .module
                                    .as_ref()
                                    .map(|s| s.as_str())
                                    .unwrap_or("");
                                m == "sqlalchemy" || m.starts_with("sqlalchemy.")
                            }
                            _ => false,
                        }
                    })
            }
            Expr::Attribute(attr) => self.expr_is_sqlalchemy_module(model, &attr.value),
            _ => false,
        }
    }
}

fn type_has_non_instance_class_literal<'db>(
    db: &'db dyn ty_python_semantic::Db,
    ty: Type<'db>,
) -> bool {
    if matches!(
        ty,
        Type::ClassLiteral(_) | Type::SubclassOf(_) | Type::GenericAlias(_)
    ) {
        return true;
    }
    if let Some(union) = ty.as_union() {
        return union
            .elements(db)
            .iter()
            .any(|elem| type_has_non_instance_class_literal(db, *elem));
    }
    false
}

fn is_concrete_os_path_qual(q: &str) -> bool {
    matches!(
        q,
        "pathlib.Path"
            | "pathlib.PosixPath"
            | "pathlib.WindowsPath"
            | "pathlib._local.Path"
            | "pathlib._local.PosixPath"
            | "pathlib._local.WindowsPath"
    )
}

fn is_sync_valkey_client_qual(q: &str) -> bool {
    q.starts_with("valkey.")
        && !q.contains("asyncio")
        && !q.contains("Async")
        && !q.contains("Pipeline")
        && (q.ends_with(".Valkey") || q.ends_with(".ValkeyCluster"))
}

fn is_concrete_disk_io_qual(q: &str) -> bool {
    matches!(
        q,
        "io.FileIO"
            | "_io.FileIO"
            | "io.BufferedReader"
            | "_io.BufferedReader"
            | "io.BufferedWriter"
            | "_io.BufferedWriter"
            | "io.BufferedRandom"
            | "_io.BufferedRandom"
            | "io.TextIOWrapper"
            | "_io.TextIOWrapper"
    )
}
