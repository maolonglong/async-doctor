//! Asyncio-Redis `async with` / `async for` receiver tracking for [`super::CallCollector`].

use ruff_db::files::FilePath;
use ruff_python_ast::{self as ast, Expr};
use ty_python_semantic::{ImportAliasResolution, definitions_for_attribute, definitions_for_name};

use super::CallCollector;
use crate::extract::helpers::{
    is_asyncio_redis_type, normalize_asyncio_redis_type, qualname_from_definition,
};

impl<'a, 'db> CallCollector<'a, 'db> {
    /// Bind `async with <asyncio redis pipeline()> as name` for receiver-type lookups.
    pub(crate) fn note_async_with_receiver(&mut self, item: &ast::WithItem) {
        let Some(vars) = &item.optional_vars else {
            return;
        };
        let Expr::Name(name) = vars.as_ref() else {
            return;
        };
        if let Some(recv) = self.asyncio_redis_pipeline_receiver(&item.context_expr) {
            self.locals
                .async_with_receivers
                .insert(name.id.as_str().to_string(), recv);
            self.invalidate_ext_qual_cache();
        }
    }

    pub(crate) fn note_async_for_receivers(&mut self, for_stmt: &ast::StmtFor) {
        // `async for k in client.scan_iter(...)`: bind the iterator receiver when it
        // is an asyncio-redis client so later uses of bound names stay async-keyed.
        // The interesting type is on the method receiver (`client`), not the loop var.
        let _ = for_stmt.target;
        if let Some(recv) = self.asyncio_redis_iter_receiver(&for_stmt.iter)
            && let Expr::Call(call) = for_stmt.iter.as_ref()
            && let Expr::Attribute(attr) = call.func.as_ref()
            && let Expr::Name(n) = attr.value.as_ref()
        {
            self.locals
                .async_with_receivers
                .insert(n.id.as_str().to_string(), recv);
            self.invalidate_ext_qual_cache();
        }
    }

    /// Resolve an asyncio-redis client/Pipeline type for `r.pipeline()` contexts.
    pub(crate) fn asyncio_redis_pipeline_receiver(&mut self, expr: &Expr) -> Option<String> {
        if let Some(ty) = self.type_instance_qualname(expr)
            && is_asyncio_redis_type(&ty)
        {
            return Some(normalize_asyncio_redis_type(&ty));
        }
        if let Expr::Call(call) = expr {
            // Bare Pipeline(...) or client.pipeline()
            if let Expr::Attribute(attr) = call.func.as_ref()
                && attr.attr.as_str() == "pipeline"
            {
                if let Some(recv) = self.type_instance_qualname(&attr.value)
                    && is_asyncio_redis_type(&recv)
                {
                    if recv.contains("Pipeline") {
                        return Some(normalize_asyncio_redis_type(&recv));
                    }
                    return Some("redis.asyncio.client.Pipeline".to_string());
                }
                if self.expr_looks_like_asyncio_redis(&attr.value) {
                    return Some("redis.asyncio.client.Pipeline".to_string());
                }
            }
            if let Some(q) = self.external_qualname(&call.func)
                && is_asyncio_redis_type(&q)
                && q.contains("Pipeline")
            {
                return Some(normalize_asyncio_redis_type(&q));
            }
        }
        None
    }

    /// Receiver type for `client.scan_iter(...)` / similar asyncio-redis iterators.
    pub(crate) fn asyncio_redis_iter_receiver(&self, expr: &Expr) -> Option<String> {
        let Expr::Call(call) = expr else {
            return None;
        };
        let Expr::Attribute(attr) = call.func.as_ref() else {
            return None;
        };
        if let Some(recv) = self.type_instance_qualname(&attr.value)
            && is_asyncio_redis_type(&recv)
        {
            return Some(normalize_asyncio_redis_type(&recv));
        }
        if self.expr_looks_like_asyncio_redis(&attr.value) {
            return Some("redis.asyncio.client.Redis".to_string());
        }
        None
    }

    /// True when an expression is known (via ty or import heuristics) to be asyncio redis.
    pub(crate) fn expr_looks_like_asyncio_redis(&self, expr: &Expr) -> bool {
        if let Some(ty) = self.type_instance_qualname(expr)
            && is_asyncio_redis_type(&ty)
        {
            return true;
        }
        let resolved = match expr {
            Expr::Name(name) => definitions_for_name(
                self.model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => definitions_for_attribute(self.model, attr),
            _ => Vec::new(),
        };
        for r in &resolved {
            if let Some(def) = r.definition() {
                let file = def.file(self.model.db());
                if let FilePath::System(sys) = file.path(self.model.db()) {
                    let s = sys.as_str().replace('\\', "/");
                    if s.contains("/redis/asyncio/") || s.contains("/redis/asyncio.py") {
                        return true;
                    }
                }
                if let Some(q) = qualname_from_definition(self.model, def)
                    && is_asyncio_redis_type(&q)
                {
                    return true;
                }
            }
        }
        false
    }
}
