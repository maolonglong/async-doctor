//! Argument resolution, property access, imperative routes, and task spawns.

use async_doctor_core::{CallKind, CalleeRef, FunctionId, LiteralArg};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::Ranged;
use ty_python_core::definition::DefinitionKind;

use super::{CallCollector, CallEdgeDraft};
use crate::extract::helpers::{
    is_partial_call, is_task_spawn_callee, route_handler_arg, twin_relevant_client_root,
};

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(in crate::extract::collector) fn call_arg_literal(
        &self,
        expr: &Expr,
    ) -> Option<LiteralArg> {
        match expr {
            Expr::BooleanLiteral(b) => {
                return Some(if b.value {
                    LiteralArg::True
                } else {
                    LiteralArg::False
                });
            }
            Expr::NoneLiteral(_) => return Some(LiteralArg::None),
            _ => {}
        }
        let Expr::Name(name) = expr else { return None };
        let index = self
            .locals
            .param_names
            .iter()
            .position(|p| p == name.id.as_str())?;
        // Fast path: if this parameter is never written or shadowed in the
        // enclosing function body (including comprehensions), any reference to
        // it reaches the parameter definition without needing Salsa use-def queries.
        if self.locals.unmodified_params.contains(name.id.as_str()) {
            return Some(LiteralArg::Param(index as u32));
        }
        let def = self.local_definition_at_use(name)?;
        matches!(
            def.kind(self.model.db()),
            DefinitionKind::Parameter(_) | DefinitionKind::LambdaParameter(_)
        )
        .then_some(LiteralArg::Param(index as u32))
    }

    pub(in crate::extract::collector) fn call_keyword_literals(
        &self,
        keywords: &[ast::Keyword],
    ) -> Vec<(String, Option<LiteralArg>)> {
        keywords
            .iter()
            .filter_map(|kw| {
                Some((
                    kw.arg.as_ref()?.as_str().to_string(),
                    self.call_arg_literal(&kw.value),
                ))
            })
            .collect()
    }

    pub(in crate::extract::collector) fn call_keyword_literals_refs(
        &self,
        keywords: &[&ast::Keyword],
    ) -> Vec<(String, Option<LiteralArg>)> {
        keywords
            .iter()
            .filter_map(|kw| {
                Some((
                    kw.arg.as_ref()?.as_str().to_string(),
                    self.call_arg_literal(&kw.value),
                ))
            })
            .collect()
    }

    /// Bind omitted flags by name so ordinary and forwarded guards see the
    /// same literal as an explicit argument. Unpacking can override defaults.
    pub(super) fn bind_literal_defaults(&self, call: &ast::ExprCall, draft: &mut CallEdgeDraft) {
        self.bind_literal_defaults_for_call_like(call, 0, draft);
    }

    pub(in crate::extract::collector) fn bind_literal_defaults_with_offset(
        &self,
        func: &Expr,
        args: &ast::Arguments,
        arg_offset: usize,
        draft: &mut CallEdgeDraft,
    ) {
        let arg_refs: Vec<&Expr> = args.args.iter().collect();
        let kw_refs: Vec<&ast::Keyword> = args.keywords.iter().collect();
        let view = crate::extract::collector::state::UnwrappedCall {
            func,
            args: &arg_refs,
            keywords: &kw_refs,
        };
        self.bind_literal_defaults_for_call_like(&view, arg_offset, draft);
    }

    pub(in crate::extract::collector) fn bind_literal_defaults_for_call_like(
        &self,
        call: &impl crate::extract::collector::state::CallLike,
        arg_offset: usize,
        draft: &mut CallEdgeDraft,
    ) {
        if call.has_kw_unpack() || call.has_star_arg_from(arg_offset) {
            return;
        }
        let defs = self.resolved_defs_cached(call.func_expr());
        let [Some(def)] = defs.as_slice() else { return };
        let db = self.model.db();
        let DefinitionKind::Function(f) = def.kind(db) else {
            return;
        };
        let parsed = parsed_module(db, def.python_file(db)).load(db);
        let node = f.node(&parsed);
        if !node.decorator_list.is_empty() || node.parameters.vararg.is_some() {
            return;
        }
        let supplied = call.arg_len().saturating_sub(arg_offset) + usize::from(draft.is_bound_call);
        for param in node.parameters.iter_non_variadic_params().skip(supplied) {
            let Some(value @ (Expr::BooleanLiteral(_) | Expr::NoneLiteral(_))) =
                param.default.as_deref()
            else {
                continue;
            };
            let name = param.parameter.name.as_str();
            if call.find_kw_value(name).is_none()
                && !draft.keyword_literals.iter().any(|(k, _)| k == name)
            {
                draft
                    .keyword_literals
                    .push((name.to_owned(), self.call_arg_literal(value)));
            }
        }
    }

    pub(crate) fn note_context_binding(&mut self, name: &str, value: &'a Expr) {
        let is_ctx = match value {
            Expr::Call(c) => self.is_copy_context_or_context_ctor(c),
            Expr::Name(src) => self.inherited.context_locals.contains(src.id.as_str()),
            _ => false,
        };
        if is_ctx {
            self.inherited.context_locals.insert(name.to_string());
        } else {
            self.inherited.context_locals.remove(name);
        }
    }

    pub(crate) fn note_partial_binding(&mut self, name: &str, value: &'a Expr) {
        let unwrapped = match value {
            Expr::Call(c) if self.is_partial_call_ctx(c) => self.unwrap_callable_expr(value),
            Expr::Name(src) => self.locals.partials.get(src.id.as_str()).copied(),
            _ => None,
        };
        if let Some(target) = unwrapped {
            self.locals.partials.insert(name.to_string(), target);
        } else {
            self.locals.partials.remove(name);
        }
    }

    pub(crate) fn is_copy_context_or_context_ctor(&mut self, call: &ast::ExprCall) -> bool {
        if !call.arguments.args.is_empty() || !call.arguments.keywords.is_empty() {
            return false;
        }
        if !self.call_func_may_belong_to_roots(&call.func, &["contextvars", "_contextvars"]) {
            return false;
        }
        let candidate = if let Some(q) = self.external_qualname(&call.func) {
            matches!(
                q.as_str(),
                "contextvars.copy_context"
                    | "_contextvars.copy_context"
                    | "contextvars.Context"
                    | "_contextvars.Context"
            )
        } else {
            match call.func.as_ref() {
                Expr::Name(n) => n.id.as_str() == "copy_context",
                Expr::Attribute(a) => {
                    matches!(a.attr.as_str(), "copy_context" | "Context")
                        && matches!(
                            a.value.as_ref(),
                            Expr::Name(n) if matches!(n.id.as_str(), "contextvars" | "_contextvars")
                        )
                }
                _ => false,
            }
        };
        if !candidate {
            return false;
        }
        self.resolve_project_function(&call.func).is_none()
            && self.resolve_project_constructors(&call.func).is_empty()
    }

    pub(crate) fn is_context_run_callable(&mut self, expr: &Expr) -> bool {
        let Expr::Attribute(attr) = expr else {
            return false;
        };
        if attr.attr.as_str() != "run" || self.resolve_project_function(expr).is_some() {
            return false;
        }
        if let Some(q) = self.external_qualname(expr)
            && matches!(
                q.as_str(),
                "contextvars.Context.run" | "_contextvars.Context.run"
            )
        {
            return true;
        }
        if let Some(ty) = self.type_instance_qualname(&attr.value)
            && matches!(ty.as_str(), "contextvars.Context" | "_contextvars.Context")
        {
            return true;
        }
        match attr.value.as_ref() {
            Expr::Name(n) => self.inherited.context_locals.contains(n.id.as_str()),
            Expr::Call(c) => self.is_copy_context_or_context_ctor(c),
            _ => false,
        }
    }

    pub(crate) fn is_partial_call_ctx(&mut self, call: &ast::ExprCall) -> bool {
        if call.arguments.args.is_empty() {
            return false;
        }
        if !self.call_func_may_belong_to_roots(&call.func, &["functools", "_functools"]) {
            return false;
        }
        let candidate = if let Some(q) = self.external_qualname(&call.func) {
            matches!(q.as_str(), "functools.partial" | "_functools.partial")
        } else {
            is_partial_call(call)
        };
        if !candidate {
            return false;
        }
        self.resolve_project_function(&call.func).is_none()
            && self.resolve_project_constructors(&call.func).is_empty()
    }

    /// Unwrap `functools.partial(...)` (including `partial(ctx.run, fn, ...)`)
    /// and unambiguous single-reaching-assignment aliases down to the underlying callable.
    pub(crate) fn unwrap_callable_expr(&mut self, mut expr: &'a Expr) -> Option<&'a Expr> {
        for _ in 0..8 {
            match expr {
                Expr::Name(_) => {
                    if let Some(source) = self.saved_callback(expr)
                        && !matches!(source, Expr::Attribute(_))
                    {
                        if matches!(source, Expr::Call(_)) && self.partial_keywords_exposed(source)
                        {
                            return None;
                        }
                        expr = source;
                        continue;
                    }
                    return Some(expr);
                }
                Expr::Call(c) if self.is_partial_call_ctx(c) => {
                    let first = c.arguments.args.first()?;
                    expr = if self.is_context_run_callable(first) {
                        c.arguments.args.get(1)?
                    } else {
                        first
                    };
                }
                _ => return Some(expr),
            }
        }
        Some(expr)
    }

    /// Resolve the effective offloaded callable at `callable_idx`, shifting by +1
    /// when `args[callable_idx]` is `contextvars.Context.run` / `copy_context().run`.
    pub(crate) fn effective_offload_callable(
        &mut self,
        args: &'a [Expr],
        callable_idx: usize,
    ) -> Option<&'a Expr> {
        let first = args.get(callable_idx)?;
        let raw = if self.is_context_run_callable(first) {
            args.get(callable_idx + 1)?
        } else {
            first
        };
        self.unwrap_callable_expr(raw)
    }

    /// Inspect an inline or unambiguously-bound local lambda expression.
    pub(crate) fn resolve_lambda_expr(&self, expr: &'a Expr) -> Option<&'a ast::ExprLambda> {
        match expr {
            Expr::Lambda(lam) => Some(lam),
            Expr::Name(_) => match self.saved_callback(expr) {
                Some(Expr::Lambda(lam)) => Some(lam),
                _ => None,
            },
            _ => None,
        }
    }

    /// Resolve callable `FunctionId` and coroutine status for a lambda expression.
    ///
    /// Keeps synthetic `<lambda@...>` `FunctionFact::is_async == false` so
    /// `report.async_entry_count` is never inflated, while returning `(async_fid, true)`
    /// when the lambda's body call returns a proven coroutine.
    pub(crate) fn resolve_lambda_callable_and_coro(
        &mut self,
        lam: &'a ast::ExprLambda,
    ) -> (Option<FunctionId>, bool) {
        let lam_fid = self.ensure_lambda_fact(lam);
        if let Expr::Call(body_call) = lam.body.as_ref()
            && self.call_returns_proven_coroutine(body_call)
        {
            let async_fid = self
                .resolve_project_function(&body_call.func)
                .filter(|&id| self.function(id).is_async);
            return (async_fid, true);
        }
        (Some(lam_fid), false)
    }

    pub(crate) fn resolve_callable_project_fid(&mut self, expr: &'a Expr) -> Option<FunctionId> {
        let target = self.unwrap_callable_expr(expr)?;
        if let Some(lam) = self.resolve_lambda_expr(target) {
            return self.resolve_lambda_callable_and_coro(lam).0;
        }
        if !matches!(target, Expr::Name(_) | Expr::Attribute(_)) {
            return None;
        }
        // Fast path: `self` inside a method where `self` is never rebound is an
        // instance receiver, never a project function or class constructor.
        if let Expr::Name(name) = target
            && name.id.as_str() == "self"
            && self.locals.param_names.first().map(String::as_str) == Some("self")
            && !self.class_stack.is_empty()
            && self.locals.unmodified_params.contains("self")
        {
            return None;
        }
        // Single-pass resolution for argument expressions: most arguments are
        // data variables (`int`/`str`/instances), not functions or classes.
        // Avoid calling `definitions_for_*` and `inferred_type` twice (once in
        // `resolve_project_function` and again in `resolve_project_constructors`).
        if let Expr::Name(name) = target
            && name.id.as_str() == "cls"
            && self.locals.param_names.first().map(String::as_str) == Some("cls")
            && !self.class_stack.is_empty()
        {
            return self
                .resolve_constructors_for_class_target(
                    crate::extract::collector::constructors::ClassTarget::Enclosing,
                )
                .into_iter()
                .next();
        }

        let resolved = self.resolved_defs_cached(target);

        let mut fids: Vec<FunctionId> = Vec::new();
        let mut class_def = None;
        let db = self.model.db();
        for def in resolved.iter().copied().flatten() {
            match def.kind(db) {
                ty_python_core::definition::DefinitionKind::Function(_) => {
                    if let Some(fid) = self.def_from_definition(def)
                        && !fids.contains(&fid)
                    {
                        fids.push(fid);
                    }
                }
                ty_python_core::definition::DefinitionKind::Class(_) if class_def.is_none() => {
                    class_def = Some(def);
                }
                _ => {}
            }
        }
        if let Expr::Attribute(attr) = target
            && let Expr::Name(n) = attr.value.as_ref()
            && let Some(crate::extract::helpers::NarrowFact::IsInstance(narrowed)) =
                self.locals.narrowed_locals.get(n.id.as_str())
        {
            let expected = format!("{narrowed}.{}", attr.attr.as_str());
            let short = narrowed.rsplit('.').next().unwrap_or(narrowed.as_str());
            let expected_short = format!("{short}.{}", attr.attr.as_str());
            for &fid in &fids {
                let f = self.function(fid);
                let full_dot = if f.module.is_empty() {
                    f.qualname.clone()
                } else {
                    format!("{}.{}", f.module, f.qualname)
                };
                if full_dot == expected || f.qualname == expected_short {
                    return Some(fid);
                }
            }
            if let Some(fid) = self.qual_get(&(self.ctx.module.clone(), expected_short)) {
                return Some(fid);
            }
        }
        if fids.len() == 1 {
            return Some(fids[0]);
        }
        if fids.len() > 1 {
            // Multiple distinct project targets on an unnarrowed union:
            // check class constructor fallback only if a class def was seen.
            return class_def.and_then(|def| {
                self.resolve_constructors_for_class_target(
                    crate::extract::collector::constructors::ClassTarget::Def(def),
                )
                .into_iter()
                .next()
            });
        }
        if let Expr::Attribute(attr) = target
            && resolved.is_empty()
            && let Some(fid) = self.resolve_inherited_or_super_method(attr)
        {
            return Some(fid);
        }
        if let Some(def) = class_def
            && let Some(fid) = self
                .resolve_constructors_for_class_target(
                    crate::extract::collector::constructors::ClassTarget::Def(def),
                )
                .into_iter()
                .next()
        {
            return Some(fid);
        }

        let ty = self.inferred_type_cached(target)?;
        match ty {
            ty_python_semantic::types::Type::ClassLiteral(_)
            | ty_python_semantic::types::Type::SubclassOf(_)
            | ty_python_semantic::types::Type::GenericAlias(_) => {
                let env = self.model.program_environment();
                match ty.definition(db, &env)? {
                    ty_python_semantic::types::TypeDefinition::StaticClass(def)
                    | ty_python_semantic::types::TypeDefinition::DynamicClass(def) => self
                        .resolve_constructors_for_class_target(
                            crate::extract::collector::constructors::ClassTarget::Def(def),
                        )
                        .into_iter()
                        .next(),
                    _ => None,
                }
            }
            ty_python_semantic::types::Type::FunctionLiteral(_)
            | ty_python_semantic::types::Type::BoundMethod(_) => {
                let env = self.model.program_environment();
                if let Some(ty_python_semantic::types::TypeDefinition::Function(def)) =
                    ty.definition(db, &env)
                {
                    return self.def_from_definition(def);
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn resolve_keyword_callables(
        &mut self,
        call: &'a ast::ExprCall,
    ) -> Vec<(String, FunctionId)> {
        let mut out = Vec::new();
        for kw in &call.arguments.keywords {
            let Some(name) = kw.arg.as_ref() else {
                continue;
            };
            if let Some(fid) = self.resolve_callable_project_fid(&kw.value) {
                out.push((name.as_str().to_string(), fid));
            }
        }
        out
    }

    pub(crate) fn maybe_property_get(&mut self, attr: &ast::ExprAttribute) {
        let Some(caller) = self.locals.current_fn else {
            return;
        };
        if self.depths.dead > 0 {
            return;
        }
        // Lazy disk-reading properties on `importlib.metadata.Distribution` / `PathDistribution`.
        if matches!(
            attr.attr.as_str(),
            "metadata" | "version" | "requires" | "files" | "entry_points"
        ) && let Some(recv_ty) = self.type_nominal_instance_qualname(&attr.value)
            && (recv_ty.starts_with("importlib.metadata.")
                || recv_ty.starts_with("importlib_metadata."))
            && recv_ty.ends_with("Distribution")
        {
            self.push_edge(
                caller,
                CalleeRef::External {
                    qualname: format!("importlib.metadata.Distribution.{}", attr.attr.as_str()),
                },
                attr.range(),
                CallKind::PropertyGet,
                super::super::CallEdgeDraft::non_coro(),
            );
            return;
        }
        if self.index.property_defs.is_empty() {
            return;
        }
        if self
            .index
            .property_names
            .is_some_and(|names| !names.contains(attr.attr.as_str()))
        {
            return;
        }
        let resolved = self.definitions_for_attr(attr);
        let mut fid = None;
        for r in &resolved {
            if let Some(def) = r.definition()
                && let Some(id) = self.def_from_definition(def)
            {
                fid = Some(id);
                break;
            }
        }
        let Some(fid) = fid else {
            return;
        };
        if !self.index.property_defs.contains(&fid) {
            return;
        }
        let is_async = self.function(fid).is_async;
        self.push_edge(
            caller,
            CalleeRef::Project(fid),
            attr.range(),
            CallKind::PropertyGet,
            super::super::CallEdgeDraft {
                is_bound_call: true,
                callee_is_coroutine: Some(is_async),
                ..Default::default()
            },
        );
    }

    pub(crate) fn note_imperative_route(&mut self, call: &ast::ExprCall) {
        let Some(handler) = route_handler_arg(call) else {
            return;
        };
        let Some(fid) = self.resolve_project_function(handler) else {
            return;
        };
        self.mark_imperative_route(fid);
    }

    pub(crate) fn note_task_spawn(&mut self, call: &ast::ExprCall) {
        if !is_task_spawn_callee(&call.func) {
            return;
        }
        for arg in call.arguments.args.iter() {
            // create_task(coro()) — the func of the inner call is the target.
            let target_expr = match arg {
                Expr::Call(inner) => inner.func.as_ref(),
                other => other,
            };
            if let Some(fid) = self.resolve_project_function(target_expr) {
                self.task_targets.0.insert(fid);
            }
        }
    }

    pub(crate) fn resolve_positional_callables(
        &mut self,
        args: &'a [Expr],
    ) -> Vec<Option<FunctionId>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            out.push(self.resolve_callable_project_fid(arg));
        }
        out
    }

    /// External qualnames for positional args (offload of typed third-party methods).
    pub(crate) fn resolve_positional_externals(&mut self, args: &'a [Expr]) -> Vec<Option<String>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            let Some(target) = self.unwrap_callable_expr(arg) else {
                out.push(None);
                continue;
            };
            if self.resolve_lambda_expr(target).is_some()
                || self.resolve_project_function(target).is_some()
                || !self.resolve_project_constructors(target).is_empty()
            {
                out.push(None);
                continue;
            }
            out.push(self.external_qualname(target));
        }
        out
    }

    /// Root constructed client class for positional callable args (Azure vs OpenAI).
    pub(crate) fn resolve_positional_constructed_receivers(
        &mut self,
        args: &'a [Expr],
    ) -> Vec<Option<String>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            let Some(target) = self.unwrap_callable_expr(arg) else {
                out.push(None);
                continue;
            };
            if self.resolve_lambda_expr(target).is_some() {
                out.push(None);
                continue;
            }
            out.push(self.constructed_root_receiver(target));
        }
        out
    }

    /// Walk an attribute chain to the root expression and name its constructed type
    /// when it is a known sync client that affects async-twin selection.
    pub(crate) fn constructed_root_receiver(&mut self, expr: &Expr) -> Option<String> {
        let mut cur = expr;
        while let Expr::Attribute(attr) = cur {
            cur = attr.value.as_ref();
        }
        let ty = self.type_instance_qualname(cur)?;
        twin_relevant_client_root(&ty)
    }
}
