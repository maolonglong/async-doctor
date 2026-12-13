//! Execution edges for callbacks proven to be scheduled by asyncio.

use async_doctor_core::{CallKind, CalleeRef, FunctionId};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::any_over_body;
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::definition::DefinitionKind;
use ty_python_core::scope::NodeWithScopeKind;
use ty_python_semantic::types::{Type, TypeDefinition};

use super::super::{CallCollector, CallEdgeDraft};
use super::CallWalkHint;
use crate::extract::collector::resolve::external_is_sink_or_special;
use crate::extract::helpers::is_path_or_file_open_qual;

/// Required arguments up to the callback. `add_done_callback` takes its
/// callback positionally and supplies the Future when invoking it.
fn scheduler_args(method: &str) -> Option<(&'static [&'static str], bool)> {
    match method {
        "call_soon" | "call_soon_threadsafe" => Some((&["callback"], false)),
        "call_later" => Some((&["delay", "callback"], false)),
        "call_at" => Some((&["when", "callback"], false)),
        "add_done_callback" => Some((&["callback"], true)),
        _ => None,
    }
}

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(in crate::extract::collector) fn note_callback_source(
        &mut self,
        name: &str,
        value: &'a Expr,
    ) {
        let candidate = match value {
            Expr::Attribute(a) => scheduler_args(a.attr.as_str()).is_some(),
            Expr::Call(_) => self.locals.partials.contains_key(name),
            Expr::Lambda(_) => true,
            _ => false,
        };
        if candidate {
            self.locals.callback_sources.insert(value.range(), value);
        }
    }

    /// Follow only a single reaching assignment, at each alias's *own* use site.
    /// The original nodes retain argument bindings without replaying eager work.
    pub(in crate::extract::collector) fn saved_callback(&self, expr: &Expr) -> Option<&'a Expr> {
        let Expr::Name(name) = expr else { return None };
        if self.locals.callback_sources.is_empty() {
            return None;
        }
        let db = self.model.db();
        let parsed = parsed_module(db, self.model.python_file()).load(db);
        let mut current = name;
        for _ in 0..8 {
            if self
                .locals
                .nonlocal_or_global_names
                .contains(current.id.as_str())
            {
                return None;
            }
            let def = self.reaching_callback_definition_at_use(current)?;
            let value = match def.kind(db) {
                DefinitionKind::Assignment(a) if a.unpack().is_none() => a.value(&parsed),
                DefinitionKind::AnnotatedAssignment(a) => a.value(&parsed)?,
                _ => return None,
            };
            let Expr::Name(alias) = value else {
                return self.locals.callback_sources.get(&value.range()).copied();
            };
            current = alias;
        }
        None
    }

    /// `partial.keywords` is a mutable dictionary. Even code after registration
    /// can change it before the event loop actually invokes the callback.
    pub(in crate::extract::collector) fn partial_keywords_exposed(&self, source: &Expr) -> bool {
        let db = self.model.db();
        let Some(scope) = self.model.scope(source.into()) else {
            return true;
        };
        let scope = scope.to_scope_id(db, self.model.program_file());
        let NodeWithScopeKind::Function(f) = scope.node(db) else {
            return true;
        };
        let parsed = parsed_module(db, self.model.python_file()).load(db);
        any_over_body(&f.node(&parsed).body, |expr| {
            matches!(expr, Expr::Attribute(a) if a.attr.as_str() == "keywords"
                && self.saved_callback(&a.value).is_some_and(|v| v.range() == source.range()))
        })
    }

    fn callback_arg_callable(&mut self, arg: &'a Expr) -> Option<FunctionId> {
        let value = self.saved_callback(arg).unwrap_or(arg);
        // A later assignment to a lambda/partial must not replace a callable
        // already captured in a partial's positional or keyword arguments.
        if matches!(value, Expr::Name(_)) {
            return self.resolve_project_function(value);
        }
        self.resolve_callable_project_fid(value)
    }

    // Unlike syntactic partial hints used for traversal, an execution edge
    // requires the constructor itself to resolve to functools.partial.
    fn is_callback_partial(&self, func: &Expr) -> bool {
        let Some(ty @ Type::ClassLiteral(_)) = self.inferred_type_cached(func) else {
            return false;
        };
        let Some(TypeDefinition::StaticClass(def)) =
            ty.definition(self.model.db(), &self.model.program_environment())
        else {
            return false;
        };
        matches!(
            self.qualname_from_def(def).as_deref(),
            Some("functools.partial" | "_functools.partial")
        )
    }

    pub(super) fn maybe_record_asyncio_callback(
        &mut self,
        caller: FunctionId,
        call: &'a ast::ExprCall,
    ) {
        let scheduler = self.saved_callback(&call.func).unwrap_or(&call.func);
        let Expr::Attribute(attr) = scheduler else {
            return;
        };
        let Some((required, future_arg)) = scheduler_args(attr.attr.as_str()) else {
            return;
        };
        // The same method names on arbitrary objects (especially concurrent
        // futures) say nothing about where their callback will execute.
        let definitions = self.resolved_defs_cached(scheduler);
        if definitions.is_empty()
            || !matches!(
                self.inferred_type_cached(scheduler),
                Some(Type::BoundMethod(_))
            )
        {
            return;
        }
        for def in definitions {
            let Some(q) = def.and_then(|d| self.qualname_from_def(d)) else {
                return;
            };
            let Some((class, method)) = q.rsplit_once('.') else {
                return;
            };
            let expected = if future_arg {
                matches!(
                    class,
                    "_asyncio.Future"
                        | "_asyncio.Task"
                        | "asyncio.futures.Future"
                        | "asyncio.tasks.Task"
                )
            } else {
                matches!(
                    class,
                    "asyncio.events.AbstractEventLoop" | "asyncio.base_events.BaseEventLoop"
                )
            };
            if !expected || method != attr.attr.as_str() {
                return;
            }
        }
        let supplied = &call.arguments;
        let missing = required.get(supplied.args.len()..).unwrap_or_default();
        if supplied.args.iter().any(Expr::is_starred_expr)
            || (future_arg && supplied.args.len() != 1)
            || missing
                .iter()
                .any(|name| supplied.find_keyword(name).is_none())
            || supplied.keywords.iter().any(|kw| {
                kw.arg.as_ref().is_none_or(|name| {
                    name.as_str() != "context" && !missing.contains(&name.as_str())
                })
            })
        {
            return;
        }
        let Some(mut target) = supplied.find_argument_value("callback", required.len() - 1) else {
            return;
        };
        let mut args = Vec::new();
        let mut keywords = Vec::new();
        for _ in 0..8 {
            if let Some(source) = self.saved_callback(target) {
                if matches!(source, Expr::Call(_)) && self.partial_keywords_exposed(source) {
                    return;
                }
                target = source;
            }
            let Expr::Call(partial) = target else { break };
            if !self.is_callback_partial(&partial.func) {
                return;
            }
            let Some(first) = partial.arguments.args.first() else {
                return;
            };
            args.splice(0..0, partial.arguments.args.iter().skip(1));
            keywords.splice(0..0, partial.arguments.keywords.iter());
            target = first;
        }
        args.extend(supplied.args.iter().skip(required.len()));
        if !matches!(target, Expr::Lambda(_) | Expr::Name(_) | Expr::Attribute(_))
            || args.iter().any(|a| matches!(a, Expr::Starred(_)))
            || keywords.iter().any(|k| k.arg.is_none())
        {
            return;
        }
        let _ = self.emit_unwrapped_callable_invocation(
            caller,
            target,
            &args,
            &keywords,
            call.range(),
            false,
            false,
            true,
            future_arg,
        );
    }

    /// Handle `fn = functools.partial(...); fn(...)` and `partial(...)(...)`
    /// using flow-sensitive `saved_callback`, preserving bound arguments and
    /// running all non-blocking sink proofs.
    pub(super) fn maybe_handle_direct_partial_call_verified(
        &mut self,
        caller: FunctionId,
        call: &'a ast::ExprCall,
        is_awaited: bool,
    ) -> Option<CallWalkHint> {
        let mut target = call.func.as_ref();
        let mut args: Vec<&'a Expr> = Vec::new();
        let mut keywords: Vec<&'a ast::Keyword> = Vec::new();
        let mut unwrapped_partial = false;
        for _ in 0..8 {
            if let Some(source) = self.saved_callback(target) {
                if matches!(source, Expr::Attribute(_)) {
                    break;
                }
                if matches!(source, Expr::Call(_)) && self.partial_keywords_exposed(source) {
                    return None;
                }
                target = source;
            }
            let Expr::Call(partial) = target else { break };
            if !self.is_callback_partial(&partial.func) && !self.is_partial_call_ctx(partial) {
                break;
            }
            let first = partial.arguments.args.first()?;
            if self.is_context_run_callable(first) {
                let real = partial.arguments.args.get(1)?;
                args.splice(0..0, partial.arguments.args.iter().skip(2));
                keywords.splice(0..0, partial.arguments.keywords.iter());
                target = real;
            } else {
                args.splice(0..0, partial.arguments.args.iter().skip(1));
                keywords.splice(0..0, partial.arguments.keywords.iter());
                target = first;
            }
            unwrapped_partial = true;
        }
        if !unwrapped_partial {
            return None;
        }
        args.extend(call.arguments.args.iter());
        keywords.extend(call.arguments.keywords.iter());
        self.emit_unwrapped_callable_invocation(
            caller,
            target,
            &args,
            &keywords,
            call.range(),
            is_awaited,
            true,
            false,
            false,
        )
    }

    /// Handle `for item in iter(callable, sentinel):` where `callable()` is
    /// invoked with 0 extra arguments on each iteration, without consuming any
    /// generator or coroutine returned by `callable()`.
    pub(super) fn record_iter_sentinel_callable_verified(
        &mut self,
        caller: FunctionId,
        callable: &'a Expr,
        site: TextRange,
    ) {
        let mut target = callable;
        let mut args: Vec<&'a Expr> = Vec::new();
        let mut keywords: Vec<&'a ast::Keyword> = Vec::new();
        for _ in 0..8 {
            if let Some(source) = self.saved_callback(target) {
                if matches!(source, Expr::Attribute(_)) {
                    break;
                }
                if matches!(source, Expr::Call(_)) && self.partial_keywords_exposed(source) {
                    return;
                }
                target = source;
            }
            let Expr::Call(partial) = target else { break };
            if !self.is_callback_partial(&partial.func) && !self.is_partial_call_ctx(partial) {
                break;
            }
            let Some(first) = partial.arguments.args.first() else {
                return;
            };
            if self.is_context_run_callable(first) {
                let Some(real) = partial.arguments.args.get(1) else {
                    return;
                };
                args.splice(0..0, partial.arguments.args.iter().skip(2));
                keywords.splice(0..0, partial.arguments.keywords.iter());
                target = real;
            } else {
                args.splice(0..0, partial.arguments.args.iter().skip(1));
                keywords.splice(0..0, partial.arguments.keywords.iter());
                target = first;
            }
        }
        let _ = self.emit_unwrapped_callable_invocation(
            caller, target, &args, &keywords, site, false, false, false, false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_unwrapped_callable_invocation(
        &mut self,
        caller: FunctionId,
        target: &'a Expr,
        args: &[&'a Expr],
        keywords: &[&'a ast::Keyword],
        site: TextRange,
        is_awaited: bool,
        direct_call: bool,
        use_lambda_fact: bool,
        future_arg: bool,
    ) -> Option<CallWalkHint> {
        // Merge duplicate keyword bindings so later/call-site keywords win
        // without cloning AST nodes (preserving genuine `NodeIndex` identity).
        let mut merged_kws: Vec<&'a ast::Keyword> = Vec::with_capacity(keywords.len());
        let mut has_unpack_kw = false;
        for &kw in keywords {
            if let Some(name) = &kw.arg {
                merged_kws.retain(|existing| {
                    existing
                        .arg
                        .as_ref()
                        .is_none_or(|en| en.as_str() != name.as_str())
                });
            } else {
                has_unpack_kw = true;
            }
            merged_kws.push(kw);
        }
        let has_star_arg = args.iter().any(|a| matches!(a, Expr::Starred(_)));

        if let Some(lambda) = self.resolve_lambda_expr(target) {
            if use_lambda_fact {
                let fid = self.ensure_lambda_fact(lambda);
                let f = self.function(fid);
                if f.is_async || f.is_generator {
                    return Some(CallWalkHint::NotOffload);
                }
                let draft = self.build_unwrapped_draft(
                    args,
                    &merged_kws,
                    is_awaited,
                    false,
                    Some(false),
                    future_arg,
                );
                self.push_edge(caller, CalleeRef::Project(fid), site, CallKind::Call, draft);
            } else {
                self.analyze_lambda_body(lambda);
            }
            return Some(CallWalkHint::NotOffload);
        }

        let unwrapped = crate::extract::collector::state::UnwrappedCall {
            func: target,
            args,
            keywords: &merged_kws,
        };

        if let Some(fid) = self.resolve_project_function(target) {
            let f = self.function(fid);
            let is_async = f.is_async;
            let is_generator = f.is_generator;
            let param_len = f.param_names.len();
            if !direct_call && (is_async || is_generator) {
                return Some(CallWalkHint::NotOffload);
            }
            let kind = if direct_call && self.pending_with_enter {
                CallKind::WithEnter
            } else if direct_call && self.consuming_generator && is_generator {
                CallKind::GeneratorConsume
            } else {
                CallKind::Call
            };
            let is_bound = self.expr_is_bound_method_call(target, fid);
            let mut draft = self.build_unwrapped_draft(
                args,
                &merged_kws,
                is_awaited,
                is_bound,
                Some(is_async),
                future_arg,
            );
            let supplied = args.len() + usize::from(future_arg) + usize::from(draft.is_bound_call);
            if !has_star_arg && !has_unpack_kw && param_len > supplied {
                self.bind_literal_defaults_for_call_like(&unwrapped, 0, &mut draft);
            }
            let prev_consuming = self.consuming_generator;
            if !direct_call {
                self.consuming_generator = false;
            }
            self.push_edge(caller, CalleeRef::Project(fid), site, kind, draft);
            self.consuming_generator = prev_consuming;
            return Some(CallWalkHint::ProjectCall);
        }

        if direct_call {
            let ctor_fids = self.resolve_project_constructors(target);
            if !ctor_fids.is_empty() {
                let kind = if self.pending_with_enter {
                    CallKind::WithEnter
                } else {
                    CallKind::Call
                };
                let base_draft = self.build_unwrapped_draft(
                    args,
                    &merged_kws,
                    is_awaited,
                    true,
                    Some(false),
                    false,
                );
                for (idx, fid) in ctor_fids.into_iter().enumerate() {
                    let mut draft = base_draft.clone();
                    draft.is_awaited = is_awaited && idx == 0;
                    draft.callee_is_coroutine = Some(self.function(fid).is_async);
                    self.push_edge(caller, CalleeRef::Project(fid), site, kind, draft);
                }
                return Some(CallWalkHint::ProjectCall);
            }
        }

        if let Some(qualname) = self.external_qualname(target) {
            if !direct_call && self.resolve_callee_is_coroutine(target) == Some(true) {
                return Some(CallWalkHint::NotOffload);
            }
            if !has_star_arg && !has_unpack_kw {
                if self.call_is_nonblocking_future_wait(&unwrapped) {
                    return Some(CallWalkHint::NotOffload);
                }
                if is_path_or_file_open_qual(&qualname)
                    && self.first_arg_is_in_memory_buffer(&unwrapped)
                {
                    return Some(CallWalkHint::NotOffload);
                }
                if self.call_is_in_memory_archive(&unwrapped, Some(&qualname)) {
                    return Some(CallWalkHint::NotOffload);
                }
                if self.is_proven_nonblocking_lock_call(&qualname, &unwrapped) {
                    return Some(CallWalkHint::NotOffload);
                }
                if qualname.starts_with("logging.")
                    && qualname.contains("FileHandler")
                    && merged_kws.iter().any(|kw| {
                        kw.arg.as_ref().is_some_and(|a| a.as_str() == "delay")
                            && matches!(&kw.value, Expr::BooleanLiteral(b) if b.value)
                    })
                {
                    return Some(CallWalkHint::NotOffload);
                }
            }
            let is_followable = self.follow_targets.contains_key(&qualname);
            let need_literals = is_followable
                || matches!(
                    qualname.as_str(),
                    "pathlib.Path.mkdir" | "os.makedirs" | "pathlib.Path.unlink"
                );
            let need_callables = is_followable
                || !self.function(caller).is_async
                || external_is_sink_or_special(&qualname);
            let is_coro = if direct_call {
                self.resolve_external_callee_is_coroutine(target)
            } else {
                Some(false)
            };
            let mut draft = CallEdgeDraft {
                is_awaited,
                is_bound_call: self.expr_is_external_bound_call(target),
                callee_is_coroutine: is_coro,
                ..CallEdgeDraft::default()
            };
            if need_literals {
                draft.positional_literals = args.iter().map(|a| self.call_arg_literal(a)).collect();
                if future_arg {
                    draft.positional_literals.push(None);
                }
                draft.keyword_literals = self.call_keyword_literals_refs(&merged_kws);
            }
            if need_callables {
                draft.positional_callables =
                    args.iter().map(|a| self.callback_arg_callable(a)).collect();
                if future_arg {
                    draft.positional_callables.push(None);
                }
                for kw in &merged_kws {
                    if let Some(name) = &kw.arg
                        && let Some(id) = self.callback_arg_callable(&kw.value)
                    {
                        draft
                            .keyword_callables
                            .push((name.as_str().to_string(), id));
                    }
                }
            }
            let kind = if direct_call && self.pending_with_enter && !is_awaited {
                CallKind::WithEnter
            } else if direct_call && self.consuming_generator {
                CallKind::GeneratorConsume
            } else {
                CallKind::Call
            };
            let prev_consuming = self.consuming_generator;
            if !direct_call {
                self.consuming_generator = false;
            }
            self.push_edge(caller, CalleeRef::External { qualname }, site, kind, draft);
            self.consuming_generator = prev_consuming;
            return Some(CallWalkHint::NotOffload);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn build_unwrapped_draft(
        &mut self,
        args: &[&'a Expr],
        merged_kws: &[&'a ast::Keyword],
        is_awaited: bool,
        is_bound_call: bool,
        callee_is_coroutine: Option<bool>,
        future_arg: bool,
    ) -> CallEdgeDraft {
        let mut positional_literals: Vec<_> =
            args.iter().map(|a| self.call_arg_literal(a)).collect();
        let mut positional_callables: Vec<_> =
            args.iter().map(|a| self.callback_arg_callable(a)).collect();
        if future_arg {
            positional_literals.push(None);
            positional_callables.push(None);
        }
        let keyword_literals = self.call_keyword_literals_refs(merged_kws);
        let mut keyword_callables = Vec::new();
        for kw in merged_kws {
            if let Some(name) = &kw.arg
                && let Some(id) = self.callback_arg_callable(&kw.value)
            {
                keyword_callables.push((name.as_str().to_string(), id));
            }
        }
        CallEdgeDraft {
            positional_literals,
            keyword_literals,
            positional_callables,
            keyword_callables,
            is_awaited,
            is_bound_call,
            callee_is_coroutine,
            ..CallEdgeDraft::default()
        }
    }
}
