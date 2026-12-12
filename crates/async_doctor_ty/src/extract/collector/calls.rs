//! Call / await / property / lambda / task edge recording.

mod arguments;
mod callbacks;
mod redis_ctx;

use async_doctor_core::{CallKind, CalleeRef, OffloadKind};
use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::Ranged;

use super::{CallCollector, CallEdgeDraft};
use crate::extract::constants::is_generator_consumer;
use crate::extract::helpers::{is_callable_ref, is_getattr_call, is_path_or_file_open_qual};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallWalkHint {
    Unknown,
    Skip,
    NotOffload,
    ProjectCall,
    Offload(OffloadKind),
}

impl CallWalkHint {
    pub(crate) fn offload_kind(self) -> Option<OffloadKind> {
        match self {
            Self::Offload(k) => Some(k),
            _ => None,
        }
    }
}

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn walk_call_children(&mut self, call: &'a ast::ExprCall, hint: CallWalkHint) {
        if hint == CallWalkHint::Skip {
            self.in_callee_position = true;
            self.visit_expr(&call.func);
            self.in_callee_position = false;
            for arg in &call.arguments.args {
                self.visit_expr(arg);
            }
            for kw in &call.arguments.keywords {
                self.visit_expr(&kw.value);
            }
            return;
        }
        let offload_kind = match hint {
            CallWalkHint::Offload(k) => Some(k),
            CallWalkHint::NotOffload | CallWalkHint::ProjectCall | CallWalkHint::Skip => None,
            CallWalkHint::Unknown => self.is_offload_callee(&call.func),
        };
        let skip_iter_adapter_check = matches!(hint, CallWalkHint::ProjectCall);
        let consumer = is_generator_consumer(&call.func);
        self.in_callee_position = true;
        self.visit_expr(&call.func);
        self.in_callee_position = false;

        if let Some(kind) = offload_kind {
            let callable_idx = kind.callable_arg_index();
            let shifts_via_ctx_run = call
                .arguments
                .args
                .get(callable_idx)
                .is_some_and(|arg| self.is_context_run_callable(arg));
            let actual_callable_idx = if shifts_via_ctx_run {
                callable_idx + 1
            } else {
                callable_idx
            };
            for (i, arg) in call.arguments.args.iter().enumerate() {
                if shifts_via_ctx_run && i == callable_idx {
                    if let Expr::Attribute(attr) = arg
                        && !matches!(attr.value.as_ref(), Expr::Name(_))
                    {
                        self.visit_eager_offload_expr(&attr.value, consumer);
                    }
                    continue;
                }
                if i == actual_callable_idx {
                    if let Expr::Call(inner) = arg
                        && self.is_partial_call_ctx(inner)
                    {
                        self.visit_partial_eager_args(inner, consumer);
                        continue;
                    }
                    if is_callable_ref(arg) {
                        continue;
                    }
                }
                // Non-callable (or non-target) args of an offload are evaluated on
                // the event loop before the offload runs — mark eager.
                self.visit_eager_offload_expr(arg, consumer);
            }
            for kw in &call.arguments.keywords {
                if let Expr::Call(inner) = &kw.value
                    && self.is_partial_call_ctx(inner)
                {
                    self.visit_partial_eager_args(inner, consumer);
                    continue;
                }
                let prev_eager = self.in_eager_offload_arg;
                if !is_callable_ref(&kw.value) {
                    self.in_eager_offload_arg = true;
                }
                self.visit_expr(&kw.value);
                self.in_eager_offload_arg = prev_eager;
            }
        } else if consumer {
            if let Some(first_arg) = call.arguments.args.first()
                && self.is_builtin_generator_consumer(&call.func)
            {
                let exhaustive = call.arguments.args.len() == 1
                    && call.arguments.keywords.is_empty()
                    && self.is_exhaustive_generator_consumer(&call.func);
                self.consume_named_generator(first_arg, exhaustive);
            }
            self.consuming_generator = true;
            for arg in &call.arguments.args {
                self.visit_expr(arg);
            }
            for kw in &call.arguments.keywords {
                self.visit_expr(&kw.value);
            }
            self.consuming_generator = false;
        } else if !call.arguments.args.is_empty() || !call.arguments.keywords.is_empty() {
            // A generator object passed to an ordinary callable is not consumed
            // on the loop by that pass (the callee may iterate it off-loop or
            // not at all) — the for/comprehension consumption context stops
            // here. Two exceptions: the argument evaluation itself consumes the
            // generator (`f(*gen())` unpacking, eager `itertools` constructors
            // like `product` that materialize their iterables at call time —
            // both consume even with no outer loop), and lazy iterator
            // adapters (`enumerate`, `zip`, `islice`, …) propagate the outer
            // consumption context into their argument.
            // First-party project calls and pure-sync external calls cannot be
            // stdlib `itertools.*` / `builtins.*` iterator adapters; skip `external_qualname`.
            let func_q = if skip_iter_adapter_check {
                None
            } else {
                self.external_qualname(&call.func)
            };
            // `product(gen(), repeat=0)` never advances its iterables.
            let repeat_zero = func_q.as_deref() == Some("itertools.product")
                && call.arguments.keywords.iter().any(|kw| {
                    kw.arg.as_ref().is_some_and(|a| a.id.as_str() == "repeat")
                        && matches!(
                            &kw.value,
                            Expr::NumberLiteral(n)
                                if n.value.as_int().is_some_and(|i| i.as_i64() == Some(0))
                        )
                });
            let eager = func_q.as_deref().is_some_and(is_eager_iter_consumer) && !repeat_zero;
            let lazy = func_q.as_deref().is_some_and(is_lazy_iter_adapter);
            let was_consuming = self.consuming_generator;
            for arg in &call.arguments.args {
                // `f(*gen())` iterates the starred value eagerly — but a
                // container literal (`f(*(gen(),))`) yields its elements, it
                // does not consume them. Nested `*gen()` elements still
                // consume recursively.
                match arg {
                    Expr::Starred(s) if is_container_literal(&s.value) => {
                        for elt in container_elements(&s.value) {
                            if matches!(elt, Expr::Starred(e) if !is_container_literal(&e.value))
                                || eager
                            {
                                self.consuming_generator = true;
                            } else if !lazy {
                                self.consuming_generator = false;
                            }
                            self.visit_expr(elt);
                            self.consuming_generator = was_consuming;
                        }
                    }
                    _ => {
                        if matches!(arg, Expr::Starred(_)) || eager {
                            self.consuming_generator = true;
                        } else if !lazy {
                            self.consuming_generator = false;
                        }
                        self.visit_expr(arg);
                        self.consuming_generator = was_consuming;
                    }
                }
            }
            for kw in &call.arguments.keywords {
                // `**` unpacking yields keys, never values — `f(**{'g': gen()})`
                // does not consume the generator.
                if eager {
                    self.consuming_generator = true;
                } else if !lazy {
                    self.consuming_generator = false;
                }
                self.visit_expr(&kw.value);
                self.consuming_generator = was_consuming;
            }
        }
    }

    fn visit_eager_offload_expr(&mut self, expr: &'a Expr, consumer: bool) {
        let prev_eager = self.in_eager_offload_arg;
        let prev_consuming = self.consuming_generator;
        self.in_eager_offload_arg = true;
        // Arguments evaluated eagerly on the loop are not consumed there either
        // unless the callee itself is an exhaustive generator consumer.
        self.consuming_generator = consumer;
        self.visit_expr(expr);
        self.consuming_generator = prev_consuming;
        self.in_eager_offload_arg = prev_eager;
    }

    /// `functools.partial(fn, a, k=b)` (or `partial(ctx.run, fn, a, k=b)`) passed
    /// to an offload defers the callable while evaluating bound args eagerly.
    fn visit_partial_eager_args(&mut self, inner: &'a ast::ExprCall, consumer: bool) {
        let starts_with_ctx_run = inner
            .arguments
            .args
            .first()
            .is_some_and(|a| self.is_context_run_callable(a));
        let target_idx = usize::from(starts_with_ctx_run);
        if starts_with_ctx_run
            && let Some(Expr::Attribute(attr)) = inner.arguments.args.first()
            && !matches!(attr.value.as_ref(), Expr::Name(_))
        {
            self.visit_eager_offload_expr(&attr.value, consumer);
        }
        if let Some(Expr::Call(nested)) = inner.arguments.args.get(target_idx)
            && self.is_partial_call_ctx(nested)
        {
            self.visit_partial_eager_args(nested, consumer);
        }
        for eager_arg in inner.arguments.args.iter().skip(target_idx + 1) {
            self.visit_eager_offload_expr(eager_arg, consumer);
        }
        for kw in &inner.arguments.keywords {
            self.visit_eager_offload_expr(&kw.value, consumer);
        }
    }

    /// Handle a call expression and return the resolved offload kind if any
    /// (`None` if skipped before callee classification).
    pub(crate) fn handle_call(
        &mut self,
        call: &'a ast::ExprCall,
        is_awaited: bool,
    ) -> CallWalkHint {
        let prev_awaited = self.in_awaited_call;
        self.in_awaited_call = is_awaited;
        let hint = self.handle_call_inner(call, is_awaited);
        self.in_awaited_call = prev_awaited;
        hint
    }

    fn handle_call_inner(&mut self, call: &'a ast::ExprCall, is_awaited: bool) -> CallWalkHint {
        // Module-level and function-level: task spawns + imperative routes.
        self.note_task_spawn(call);
        self.note_imperative_route(call);

        let Some(caller) = self.locals.current_fn else {
            return CallWalkHint::Skip;
        };
        if self.depths.dead > 0 || self.depths.off_loop_thread > 0 {
            return CallWalkHint::Skip;
        }
        if self.in_lambda {
            return CallWalkHint::Unknown;
        }

        // Lambda assigned to a local then called: `f = lambda: ...; f()`.
        if let Expr::Name(name) = call.func.as_ref()
            && let Some(lambda) = self.locals.lambdas.get(name.id.as_str()).copied()
        {
            self.analyze_lambda_body(lambda);
        }

        // Direct invocation of a `functools.partial` local alias or inline partial:
        // `fn = functools.partial(blocking_fn, ...); fn()` or `partial(blocking_fn, ...)()`.
        if let Some(hint) = self.maybe_handle_direct_partial_call(caller, call, is_awaited) {
            return hint;
        }

        // Completed Futures and nonpositive-timeout polls do not wait.
        // walk_call_children still evaluates their receiver and arguments.
        if self.call_is_nonblocking_future_wait(call) {
            return CallWalkHint::NotOffload;
        }

        self.maybe_record_asyncio_callback(caller, call);
        self.maybe_record_local_client_close(caller, call);

        let call_ptr = std::ptr::from_ref(call) as usize;

        // Fast path for first-party project function calls: skips external qualname
        // and stdlib buffer/archive/lock/offload checks.
        if let Some(fid) = self.resolve_project_function(&call.func) {
            let mut draft = self.build_call_draft(call, is_awaited);
            self.note_forwarded_enclosing_param(
                call,
                async_doctor_core::DecoratorRef::Function(fid),
            );
            let f = self.function(fid);
            let is_async = f.is_async;
            let is_generator = f.is_generator;
            let kind = if self.pending_with_enter {
                CallKind::WithEnter
            } else if self.consuming_generator && is_generator {
                CallKind::GeneratorConsume
            } else {
                CallKind::Call
            };
            draft.is_bound_call = self.expr_is_bound_method_call(&call.func, fid);
            if f.param_names.len() > call.arguments.len() + usize::from(draft.is_bound_call) {
                self.bind_literal_defaults(call, &mut draft);
            }
            draft.callee_is_coroutine = Some(is_async);
            self.push_edge(caller, CalleeRef::Project(fid), call.range(), kind, draft);
            if !is_async {
                self.memo.last_non_coro_call_ptr = Some(call_ptr);
            }
            self.memo.last_non_task_call_ptr = Some(call_ptr);
            return CallWalkHint::ProjectCall;
        }

        // Project class constructor (`Worker(...)`, `cls(...)`, inherited `__init__`,
        // `__new__`, `__post_init__`).
        let ctor_fids = self.resolve_project_constructors(&call.func);
        if !ctor_fids.is_empty() {
            let base_draft = self.build_call_draft(call, is_awaited);
            let kind = if self.pending_with_enter {
                CallKind::WithEnter
            } else {
                CallKind::Call
            };
            for (idx, fid) in ctor_fids.into_iter().enumerate() {
                let mut draft = base_draft.clone();
                draft.is_awaited = is_awaited && idx == 0;
                draft.is_bound_call = true;
                draft.callee_is_coroutine = Some(self.function(fid).is_async);
                self.push_edge(caller, CalleeRef::Project(fid), call.range(), kind, draft);
            }
            self.memo.last_non_coro_call_ptr = Some(call_ptr);
            self.memo.last_non_task_call_ptr = Some(call_ptr);
            return CallWalkHint::ProjectCall;
        }

        let func_ext_qual = self.external_qualname(&call.func);
        self.note_socket_mode_call(call, func_ext_qual.as_deref());
        self.note_fd_mode_call(call, func_ext_qual.as_deref());
        self.maybe_record_gather_shared_session(caller, call, func_ext_qual.as_deref());

        // Builtin 2-arg `iter(callable, sentinel)` invokes `callable()` repeatedly
        // whenever consumed (e.g. `for item in iter(send_queue.get, None):`).
        if func_ext_qual.as_deref() == Some("builtins.iter")
            && self.consuming_generator
            && call.arguments.args.len() == 2
            && call.arguments.keywords.is_empty()
        {
            self.record_iter_sentinel_callable(caller, &call.arguments.args[0], call.range());
        }

        // In-memory buffer args to open/Image.open: not blocking file IO — skip
        // the edge (and therefore follow into PIL internals that would open paths).
        if let Some(q) = func_ext_qual.as_deref()
            && is_path_or_file_open_qual(q)
            && self.first_arg_is_in_memory_buffer(call)
        {
            return CallWalkHint::NotOffload;
        }

        // zipfile/tarfile on BytesIO/StringIO (ctor or subsequent receiver ops).
        if self.call_is_in_memory_archive(call, func_ext_qual.as_deref()) {
            return CallWalkHint::NotOffload;
        }

        // Non-blocking lock/queue variants (`acquire(False)`, `join(timeout=0)`,
        // `put` on unbounded Queue, …) — skip the edge entirely.
        if let Some(q) = func_ext_qual.as_deref()
            && self.is_proven_nonblocking_lock_call(q, call)
        {
            return CallWalkHint::NotOffload;
        }

        // `logging.*FileHandler(..., delay=True)` defers opening the log file
        // until the first record is emitted, so construction itself does not open disk.
        if let Some(q) = func_ext_qual.as_deref()
            && q.starts_with("logging.")
            && q.contains("FileHandler")
            && call.arguments.keywords.iter().any(|kw| {
                kw.arg.as_ref().is_some_and(|a| a.as_str() == "delay")
                    && matches!(&kw.value, Expr::BooleanLiteral(b) if b.value)
            })
        {
            return CallWalkHint::NotOffload;
        }

        if let Some(kind) = func_ext_qual
            .as_deref()
            .and_then(Self::offload_kind_from_qualname)
        {
            let mut draft = self.build_call_draft(call, is_awaited);
            draft.positional_externals =
                self.resolve_positional_externals(call.arguments.args.as_ref());
            draft.positional_constructed_receivers =
                self.resolve_positional_constructed_receivers(call.arguments.args.as_ref());
            let callable_idx = kind.callable_arg_index();
            let effective =
                self.effective_offload_callable(call.arguments.args.as_ref(), callable_idx);
            // Passing a callable param into a real offload → this function is a wrapper.
            if let Some(Expr::Name(n)) = effective {
                if self.locals.param_names.iter().any(|p| p == n.id.as_str()) {
                    self.mark_offload_wrapper(caller);
                } else if let Some(owner) = self.enclosing_param_scope(n.id.as_str()) {
                    // `D(fn) -> wrapper` where the returned nested def offloads
                    // `fn` — the decorator factory is an offload wrapper.
                    self.mark_offload_wrapper(owner);
                }
            }
            // Align `callable_idx` slots with the unwrapped target (e.g. after `ctx.run`)
            // and handle coroutine-returning lambdas (`lambda: async_fn()`).
            let target_coro = if let Some(target) = effective {
                if let Some(lam) = self.resolve_lambda_expr(target) {
                    let (fid, is_coro) = self.resolve_lambda_callable_and_coro(lam);
                    if callable_idx < draft.positional_callables.len() {
                        draft.positional_callables[callable_idx] = fid;
                    }
                    if callable_idx < draft.positional_externals.len() {
                        draft.positional_externals[callable_idx] = None;
                    }
                    if callable_idx < draft.positional_constructed_receivers.len() {
                        draft.positional_constructed_receivers[callable_idx] = None;
                    }
                    Some(is_coro)
                } else {
                    let proj_fid = self.resolve_callable_project_fid(target);
                    if callable_idx < draft.positional_callables.len() {
                        draft.positional_callables[callable_idx] = proj_fid;
                    }
                    if callable_idx < draft.positional_externals.len() {
                        draft.positional_externals[callable_idx] = if proj_fid.is_some() {
                            None
                        } else {
                            self.external_qualname(target)
                        };
                    }
                    if callable_idx < draft.positional_constructed_receivers.len() {
                        draft.positional_constructed_receivers[callable_idx] =
                            self.constructed_root_receiver(target);
                    }
                    self.resolve_callee_is_coroutine(target)
                }
            } else {
                None
            };
            draft.is_offload_wrapper = true;
            draft.callee_is_coroutine = target_coro;
            self.push_edge(
                caller,
                CalleeRef::Offload(kind),
                call.range(),
                CallKind::Call,
                draft,
            );
            self.in_awaited_call = false;
            self.maybe_record_eager_offload_call(caller, call, kind, call.range());
            self.maybe_record_offload_stateful_session(caller, effective, kind, call.range());
            return CallWalkHint::Offload(kind);
        }

        // getattr / setattr dynamic dispatch → unresolved candidate
        if is_getattr_call(&call.func) {
            let draft = self.build_call_draft(call, is_awaited);
            self.push_edge(
                caller,
                CalleeRef::Unresolved {
                    reason: "unresolved".into(),
                },
                call.range(),
                CallKind::Call,
                draft,
            );
            return CallWalkHint::NotOffload;
        }

        if let Some(callee) = self.resolve_non_project_callee(&call.func, func_ext_qual) {
            let mut draft = match &callee {
                CalleeRef::External { qualname } => {
                    let is_followable = self.follow_targets.contains_key(qualname);
                    let need_literals = is_followable
                        || matches!(
                            qualname.as_str(),
                            "pathlib.Path.mkdir" | "os.makedirs" | "pathlib.Path.unlink"
                        );
                    let need_callables = is_followable
                        || !self.function(caller).is_async
                        || super::resolve::external_is_sink_or_special(qualname);
                    let mut d = CallEdgeDraft {
                        is_awaited,
                        ..CallEdgeDraft::default()
                    };
                    if need_literals {
                        d.positional_literals = call
                            .arguments
                            .args
                            .iter()
                            .map(|a| self.call_arg_literal(a))
                            .collect();
                        d.keyword_literals = self.call_keyword_literals(&call.arguments.keywords);
                    }
                    if need_callables {
                        d.positional_callables =
                            self.resolve_positional_callables(call.arguments.args.as_ref());
                        d.keyword_callables = self.resolve_keyword_callables(call);
                    }
                    d
                }
                _ => self.build_call_draft(call, is_awaited),
            };
            if let CalleeRef::External { qualname } = &callee {
                self.note_forwarded_enclosing_param(
                    call,
                    async_doctor_core::DecoratorRef::External(qualname.clone()),
                );
                // CPython `SelectorEventLoop.sock_sendto` passes `address` straight to
                // `sock.sendto` without `loop.getaddrinfo`, so a literal non-IP hostname
                // synchronously resolves DNS on the event loop.
                if (qualname.ends_with(".sock_sendto") || qualname == "sock_sendto")
                    && call
                        .arguments
                        .args
                        .get(2)
                        .is_some_and(super::nonblocking::addr_arg_has_literal_hostname)
                {
                    self.push_edge(
                        caller,
                        CalleeRef::External {
                            qualname: "socket.getaddrinfo".into(),
                        },
                        call.range(),
                        CallKind::Call,
                        CallEdgeDraft::non_coro(),
                    );
                }
            }
            if let CalleeRef::External { qualname } = &callee
                && qualname.starts_with("openai.")
            {
                draft.constructed_receiver = match call.func.as_ref() {
                    Expr::Attribute(_) => self.constructed_root_receiver(call.func.as_ref()),
                    _ => None,
                };
            }
            let kind = if self.pending_with_enter && !is_awaited {
                CallKind::WithEnter
            } else if self.consuming_generator && matches!(&callee, CalleeRef::External { .. }) {
                // External consume-only sinks (`listen()`).
                CallKind::GeneratorConsume
            } else {
                CallKind::Call
            };
            let is_coro = self.resolve_external_callee_is_coroutine(&call.func);
            if matches!(&callee, CalleeRef::External { .. }) {
                draft.is_bound_call = self.expr_is_external_bound_call(&call.func);
            }
            if is_coro == Some(false) {
                self.memo.last_non_coro_call_ptr = Some(call_ptr);
            }
            draft.callee_is_coroutine = is_coro;
            if let CalleeRef::External { qualname } = &callee
                && matches!(
                    qualname.as_str(),
                    "concurrent.futures.wait" | "concurrent.futures._base.wait"
                )
            {
                self.locals.wait_call = Some(call);
            }
            self.push_edge(caller, callee, call.range(), kind, draft);
        }
        CallWalkHint::NotOffload
    }

    fn maybe_handle_direct_partial_call(
        &mut self,
        caller: async_doctor_core::FunctionId,
        call: &'a ast::ExprCall,
        is_awaited: bool,
    ) -> Option<CallWalkHint> {
        let is_partial_callee = match call.func.as_ref() {
            Expr::Name(n) => self.locals.partials.contains_key(n.id.as_str()),
            Expr::Call(inner) => self.is_partial_call_ctx(inner),
            _ => false,
        };
        if !is_partial_callee {
            return None;
        }
        let target = self.unwrap_callable_expr(&call.func)?;
        if std::ptr::eq(target, call.func.as_ref()) {
            return None;
        }
        if let Some(lam) = self.resolve_lambda_expr(target) {
            self.analyze_lambda_body(lam);
            return Some(CallWalkHint::NotOffload);
        }
        if let Some(fid) = self.resolve_project_function(target) {
            let f = self.function(fid);
            let is_async = f.is_async;
            let is_generator = f.is_generator;
            let kind = if self.pending_with_enter {
                CallKind::WithEnter
            } else if self.consuming_generator && is_generator {
                CallKind::GeneratorConsume
            } else {
                CallKind::Call
            };
            let draft = CallEdgeDraft {
                is_awaited,
                is_bound_call: self.expr_is_bound_method_call(target, fid),
                callee_is_coroutine: Some(is_async),
                ..CallEdgeDraft::default()
            };
            self.push_edge(caller, CalleeRef::Project(fid), call.range(), kind, draft);
            return Some(CallWalkHint::ProjectCall);
        }
        let ctor_fids = self.resolve_project_constructors(target);
        if !ctor_fids.is_empty() {
            let kind = if self.pending_with_enter {
                CallKind::WithEnter
            } else {
                CallKind::Call
            };
            for (idx, fid) in ctor_fids.into_iter().enumerate() {
                let draft = CallEdgeDraft {
                    is_awaited: is_awaited && idx == 0,
                    is_bound_call: true,
                    callee_is_coroutine: Some(self.function(fid).is_async),
                    ..CallEdgeDraft::default()
                };
                self.push_edge(caller, CalleeRef::Project(fid), call.range(), kind, draft);
            }
            return Some(CallWalkHint::ProjectCall);
        }
        if let Some(q) = self.external_qualname(target) {
            let draft = CallEdgeDraft {
                is_awaited,
                is_bound_call: self.expr_is_external_bound_call(target),
                callee_is_coroutine: self.resolve_external_callee_is_coroutine(target),
                ..CallEdgeDraft::default()
            };
            self.push_edge(
                caller,
                CalleeRef::External { qualname: q },
                call.range(),
                CallKind::Call,
                draft,
            );
            return Some(CallWalkHint::NotOffload);
        }
        None
    }

    fn record_iter_sentinel_callable(
        &mut self,
        caller: async_doctor_core::FunctionId,
        callable: &'a Expr,
        site: ruff_text_size::TextRange,
    ) {
        let target = self.unwrap_callable_expr(callable).unwrap_or(callable);
        if let Some(lam) = self.resolve_lambda_expr(target) {
            self.analyze_lambda_body(lam);
            return;
        }
        if let Some(fid) = self.resolve_project_function(target) {
            let draft = CallEdgeDraft {
                is_bound_call: self.expr_is_bound_method_call(target, fid),
                callee_is_coroutine: Some(self.function(fid).is_async),
                ..CallEdgeDraft::default()
            };
            self.push_edge(caller, CalleeRef::Project(fid), site, CallKind::Call, draft);
            return;
        }
        if let Some(q) = self.external_qualname(target) {
            let draft = CallEdgeDraft {
                is_bound_call: self.expr_is_external_bound_call(target),
                callee_is_coroutine: self.resolve_external_callee_is_coroutine(target),
                ..CallEdgeDraft::default()
            };
            self.push_edge(
                caller,
                CalleeRef::External { qualname: q },
                site,
                CallKind::Call,
                draft,
            );
        }
    }

    fn build_call_draft(&mut self, call: &'a ast::ExprCall, is_awaited: bool) -> CallEdgeDraft {
        CallEdgeDraft {
            positional_literals: call
                .arguments
                .args
                .iter()
                .map(|a| self.call_arg_literal(a))
                .collect(),
            keyword_literals: self.call_keyword_literals(&call.arguments.keywords),
            positional_callables: self.resolve_positional_callables(call.arguments.args.as_ref()),
            keyword_callables: self.resolve_keyword_callables(call),
            is_awaited,
            ..CallEdgeDraft::default()
        }
    }
}

fn is_container_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Tuple(_) | Expr::List(_) | Expr::Set(_))
}

fn container_elements(expr: &Expr) -> &[Expr] {
    match expr {
        Expr::Tuple(t) => &t.elts,
        Expr::List(l) => &l.elts,
        Expr::Set(s) => &s.elts,
        _ => &[],
    }
}

/// Itertools constructors that materialize every iterable argument at call
/// time — `product`, `permutations`, `combinations` eagerly build pools/tuples,
/// so their arguments are consumed on the loop regardless of outer context.
fn is_eager_iter_consumer(qualname: &str) -> bool {
    matches!(
        qualname,
        "itertools.product"
            | "itertools.permutations"
            | "itertools.combinations"
            | "itertools.combinations_with_replacement"
    )
}

/// Lazy iterator adapters: the outer `for`/comprehension drives them, and they
/// pull from their argument on the loop — the consumption context propagates.
fn is_lazy_iter_adapter(qualname: &str) -> bool {
    matches!(
        qualname,
        "builtins.enumerate"
            | "builtins.zip"
            | "builtins.map"
            | "builtins.filter"
            | "builtins.iter"
            | "builtins.reversed"
            | "itertools.chain"
            | "itertools.chain.from_iterable"
            | "itertools.islice"
            | "itertools.takewhile"
            | "itertools.dropwhile"
            | "itertools.filterfalse"
            | "itertools.starmap"
            | "itertools.compress"
            | "itertools.zip_longest"
            | "itertools.accumulate"
            | "itertools.pairwise"
            | "itertools.batched"
            | "itertools.groupby"
            | "itertools.cycle"
            | "itertools.tee"
    )
}
