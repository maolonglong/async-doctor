//! Local variable binding tracking and inline/synthetic lambda helpers for [`super::CallCollector`].

use async_doctor_core::{EntryLabel, FunctionFact, FunctionId};
use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::{self as ast, Expr};

use super::{CallCollector, LocalGuards};
use crate::extract::constants::expr_has_yield;
use crate::extract::ctx::DefKey;

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn note_local_assign(&mut self, assign: &'a ast::StmtAssign) {
        if assign.targets.len() == 1
            && let Expr::Name(n) = &assign.targets[0]
        {
            self.note_local_binding(n.id.as_str(), &assign.value);
            return;
        }
        // `r, w = os.pipe()` / `os.pipe2(flags)` binds a pipe fd pair; other
        // unpacked or chained targets (`sock, addr = srv.accept()`, `a = b = x`)
        // invalidate stale proven-safe local bindings on every bound name.
        let pipe_kind = if assign.targets.len() == 1 && matches!(&assign.targets[0], Expr::Tuple(_))
        {
            self.pipe_call_kind(&assign.value)
        } else {
            None
        };
        for target in &assign.targets {
            self.invalidate_unpacked_target(target);
        }
        if let Some(nonblocking) = pipe_kind
            && let Expr::Tuple(t) = &assign.targets[0]
        {
            for elt in &t.elts {
                if let Expr::Name(n) = elt {
                    self.pipe_fd_vars.insert(n.id.as_str().to_string());
                    if nonblocking {
                        self.nonblocking_fd_vars.insert(n.id.as_str().to_string());
                    }
                }
            }
        }
    }

    fn clear_tracked_bindings(&mut self, name: &str, keep_loop_handles: bool) {
        let mut ext_changed = false;
        if !self.async_with_receivers.is_empty() && self.async_with_receivers.remove(name).is_some()
        {
            ext_changed = true;
        }
        if !self.narrowed_locals.is_empty() && self.narrowed_locals.remove(name).is_some() {
            ext_changed = true;
        }
        if !self.boto_receivers.is_empty() && self.boto_receivers.remove(name) {
            ext_changed = true;
        }
        if !self.boto_session_receivers.is_empty() && self.boto_session_receivers.remove(name) {
            ext_changed = true;
        }
        if !self.aio_boto_receivers.is_empty() && self.aio_boto_receivers.remove(name) {
            ext_changed = true;
        }
        if ext_changed {
            self.invalidate_ext_qual_cache();
        }
        if !self.idle_loop_locals.is_empty() {
            self.idle_loop_locals.remove(name);
        }
        if !self.unbounded_queues.is_empty() {
            self.unbounded_queues.remove(name);
        }
        if !keep_loop_handles {
            if !self.running_loop_locals.is_empty() {
                self.running_loop_locals.remove(name);
            }
            if !self.event_loop_locals.is_empty() {
                self.event_loop_locals.remove(name);
            }
        }
        if !self.buffer_locals.is_empty() {
            self.buffer_locals.remove(name);
        }
        if !self.in_memory_archive_receivers.is_empty() {
            self.in_memory_archive_receivers.remove(name);
        }
        if !self.local_ephemeral_clients.is_empty() {
            self.local_ephemeral_clients.remove(name);
        }
        if !self.local_stateful_sessions.is_empty() {
            self.local_stateful_sessions.remove(name);
        }
        if !self.in_memory_sqlite_vars.is_empty() {
            self.in_memory_sqlite_vars.remove(name);
        }
        if !self.nonblocking_socket_vars.is_empty() {
            self.nonblocking_socket_vars.remove(name);
        }
        if !self.pipe_fd_vars.is_empty() {
            self.pipe_fd_vars.remove(name);
        }
        if !self.nonblocking_fd_vars.is_empty() {
            self.nonblocking_fd_vars.remove(name);
        }
        if !self.local_partials.is_empty() {
            self.local_partials.remove(name);
        }
        if !self.context_locals.is_empty() {
            self.context_locals.remove(name);
        }
    }

    fn invalidate_unpacked_target(&mut self, target: &Expr) {
        match target {
            Expr::Name(n) => {
                let name = n.id.as_str();
                if !self.local_lambdas.is_empty() {
                    self.local_lambdas.remove(name);
                }
                if !self.local_genexprs.is_empty() {
                    self.local_genexprs.remove(name);
                }
                self.clear_tracked_bindings(name, false);
            }
            Expr::Tuple(t) => {
                for elt in &t.elts {
                    self.invalidate_unpacked_target(elt);
                }
            }
            Expr::List(l) => {
                for elt in &l.elts {
                    self.invalidate_unpacked_target(elt);
                }
            }
            Expr::Starred(s) => self.invalidate_unpacked_target(&s.value),
            _ => {}
        }
    }

    pub(crate) fn note_local_binding(&mut self, name: &str, value: &'a Expr) {
        // Rebind invalidates branch narrowings and prior `async with` receiver
        // types. Future proofs are invalidated at the actual Store expression,
        // after the RHS has been evaluated, including non-local/attribute writes.
        let mut ext_changed = false;
        if !self.async_with_receivers.is_empty() && self.async_with_receivers.remove(name).is_some()
        {
            ext_changed = true;
        }
        if !self.narrowed_locals.is_empty() && self.narrowed_locals.remove(name).is_some() {
            ext_changed = true;
        }
        if ext_changed {
            self.invalidate_ext_qual_cache();
        }
        match value {
            Expr::Lambda(lam) => {
                self.local_lambdas.insert(name.to_string(), lam);
                self.clear_tracked_bindings(name, false);
            }
            Expr::Generator(gexpr) => {
                self.local_genexprs
                    .entry(name.to_string())
                    .or_default()
                    .push(gexpr);
                self.clear_tracked_bindings(name, false);
            }
            // Trivial literals, containers, comprehensions, comparisons, and unary
            // ops can never bind a queue/boto/buffer/archive/client/session/sqlite/
            // socket/fd/context/partial/loop handle. (`None` preserves prior
            // `get_running_loop` provenance for `except RuntimeError: loop = None`.)
            Expr::NoneLiteral(_) => {
                if !self.local_lambdas.is_empty() {
                    self.local_lambdas.remove(name);
                }
                if !self.local_genexprs.is_empty() {
                    self.local_genexprs.remove(name);
                }
                self.clear_tracked_bindings(name, true);
            }
            Expr::NumberLiteral(_)
            | Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::EllipsisLiteral(_)
            | Expr::FString(_)
            | Expr::List(_)
            | Expr::Tuple(_)
            | Expr::Dict(_)
            | Expr::Set(_)
            | Expr::ListComp(_)
            | Expr::SetComp(_)
            | Expr::DictComp(_)
            | Expr::Compare(_)
            | Expr::UnaryOp(_)
            | Expr::BinOp(_)
            | Expr::Subscript(_)
            | Expr::Slice(_) => {
                if !self.local_lambdas.is_empty() {
                    self.local_lambdas.remove(name);
                }
                if !self.local_genexprs.is_empty() {
                    self.local_genexprs.remove(name);
                }
                self.clear_tracked_bindings(name, false);
            }
            other => {
                if !self.local_lambdas.is_empty() {
                    self.local_lambdas.remove(name);
                }
                if !self.local_genexprs.is_empty() {
                    self.local_genexprs.remove(name);
                }
                if super::loop_guards::value_is_idle_loop_binding(other, &self.idle_loop_helpers) {
                    self.idle_loop_locals.insert(name.to_string());
                } else if !self.idle_loop_locals.is_empty() {
                    self.idle_loop_locals.remove(name);
                }
                self.note_queue_binding(name, other);
                self.note_boto_binding(name, other);
                self.note_loop_handle_binding(name, other);
                self.note_buffer_binding(name, other);
                self.note_archive_binding(name, other);
                self.note_ephemeral_client_binding(name, other);
                self.note_stateful_session_binding(name, other);
                self.note_sqlite_binding(name, other);
                self.note_socket_binding(name, other);
                self.note_fd_binding(name, other);
                self.note_context_binding(name, other);
                // `local_partials` is cleared on entering every `FunctionDef` and
                // never inherited from module scope.
                if self.current_fn.is_some() {
                    self.note_partial_binding(name, other);
                }
            }
        }
    }

    fn note_loop_handle_binding(&mut self, name: &str, value: &Expr) {
        use super::loop_guards::{expr_is_get_event_loop, expr_is_get_running_loop};
        if expr_is_get_running_loop(value) {
            self.running_loop_locals.insert(name.to_string());
            self.event_loop_locals.remove(name);
            return;
        }
        if expr_is_get_event_loop(value) {
            self.event_loop_locals.insert(name.to_string());
            self.running_loop_locals.remove(name);
            return;
        }
        // `except RuntimeError: loop = None` keeps get_running_loop provenance.
        if matches!(value, Expr::NoneLiteral(_)) {
            return;
        }
        self.running_loop_locals.remove(name);
        self.event_loop_locals.remove(name);
    }

    /// Analyze a local lambda called directly at the current call site (`f()`).
    ///
    /// Unlike [`Self::ensure_lambda_fact`] (which emits edges from a separate
    /// synthetic `FunctionFact`), inline expansion emits edges directly from
    /// `self.current_fn`, so the call site's enclosing branch/loop/no-loop
    /// guards must remain active.
    pub(crate) fn analyze_lambda_body(&mut self, lambda: &'a ast::ExprLambda) {
        let prev_in = self.in_lambda;
        let prev_done = self.future_done_receivers.clone();
        // This body executes at the call site, so captured receivers keep their
        // proofs. Lambda parameters instead name new, potentially pending values.
        if let Some(parameters) = &lambda.parameters {
            for param in parameters.iter_non_variadic_params() {
                self.invalidate_future_done_receiver(param.parameter.name.as_str());
            }
        }
        self.in_lambda = false;
        self.visit_expr(&lambda.body);
        self.in_lambda = prev_in;
        self.future_done_receivers = prev_done;
    }

    pub(crate) fn ensure_lambda_fact(&mut self, lam: &'a ast::ExprLambda) -> FunctionId {
        let key = DefKey {
            file: self.ctx.rel.clone(),
            name_start: u32::from(lam.range.start()),
        };
        if let Some(id) = self.def_get(&key) {
            return id;
        }
        let id = self.next_function_id();
        let qualname = format!("<lambda@{}>", self.ctx.line_of(lam.range.start()));
        let param_names: Vec<String> = lam
            .parameters
            .as_ref()
            .map(|p| {
                p.iter_non_variadic_params()
                    .map(|a| a.parameter.name.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default();
        self.def_map.insert(key, id);
        self.qual_map
            .insert((self.ctx.module.clone(), qualname.clone()), id);
        self.facts.functions.push(FunctionFact {
            id,
            file: self.ctx.rel.clone(),
            line: self.ctx.line_of(lam.range.start()),
            end_line: self.ctx.line_of(lam.range.end()),
            module: self.ctx.module.clone(),
            qualname,
            is_async: false,
            is_generator: expr_has_yield(&lam.body),
            label: EntryLabel::Other,
            is_sync_route: false,
            param_names,
            is_third_party: false,
            package_name: None,
            package_version: None,
            invokes_params: Vec::new(),
            is_offload_wrapper: false,
            offload_decorator: None,
        });
        // Analyze lambda body as edges from the synthetic function.
        // Judge body edges relative to the lambda itself — enclosing try/if/loop
        // tags on the offload site must not make lambda sinks look conditional.
        let prev = self.current_fn;
        let prev_params = std::mem::take(&mut self.current_param_names);
        let prev_unmodified = std::mem::take(&mut self.unmodified_params);
        let prev_in = self.in_lambda;
        let prev_done = std::mem::take(&mut self.future_done_receivers);
        let depths = self.take_enclosing_depths();
        let prev_guards = std::mem::take(&mut self.active_param_guards);
        self.current_fn = Some(id);
        self.current_param_names = self.function(id).param_names.clone();
        self.in_lambda = false;
        self.visit_expr(&lam.body);
        self.in_lambda = prev_in;
        self.current_fn = prev;
        self.current_param_names = prev_params;
        self.unmodified_params = prev_unmodified;
        self.future_done_receivers = prev_done;
        self.active_param_guards = prev_guards;
        self.restore_enclosing_depths(depths);
        id
    }

    /// Snapshot + clear branch/loop depths so nested callable bodies are graded
    /// relative to themselves (not the enclosing offload site's try/if/loop).
    pub(super) fn take_enclosing_depths(&mut self) -> (u32, u32, u32, u32, u32, u32) {
        let depths = (
            self.dead_depth,
            self.loop_depth,
            self.branch_depth,
            self.cache_miss_depth,
            self.no_running_loop_depth,
            self.off_loop_thread_depth,
        );
        self.dead_depth = 0;
        self.loop_depth = 0;
        self.branch_depth = 0;
        self.cache_miss_depth = 0;
        self.no_running_loop_depth = 0;
        self.off_loop_thread_depth = 0;
        depths
    }

    pub(super) fn restore_enclosing_depths(&mut self, depths: (u32, u32, u32, u32, u32, u32)) {
        self.dead_depth = depths.0;
        self.loop_depth = depths.1;
        self.branch_depth = depths.2;
        self.cache_miss_depth = depths.3;
        self.no_running_loop_depth = depths.4;
        self.off_loop_thread_depth = depths.5;
    }
}

impl<'a, 'db> CallCollector<'a, 'db> {
    /// Snapshot the name-local "proven non-blocking" guard sets.
    pub(super) fn local_guards(&self) -> LocalGuards {
        LocalGuards {
            sqlite: self.in_memory_sqlite_vars.clone(),
            socket: self.nonblocking_socket_vars.clone(),
            archive: self.in_memory_archive_receivers.clone(),
            pipe_fd: self.pipe_fd_vars.clone(),
            nonblocking_fd: self.nonblocking_fd_vars.clone(),
        }
    }

    /// Restore a [`LocalGuards`] snapshot wholesale (branch resets).
    pub(super) fn restore_local_guards(&mut self, guards: LocalGuards) {
        self.in_memory_sqlite_vars = guards.sqlite;
        self.nonblocking_socket_vars = guards.socket;
        self.in_memory_archive_receivers = guards.archive;
        self.pipe_fd_vars = guards.pipe_fd;
        self.nonblocking_fd_vars = guards.nonblocking_fd;
    }

    /// Keep only proofs already present in `before`: a possibly-skipped suite
    /// (loop body, try body, else suite) cannot leak additions, while
    /// removals made inside it persist.
    pub(super) fn retain_local_guards(&mut self, before: &LocalGuards) {
        let mut current = self.local_guards();
        current.retain_from(before);
        self.restore_local_guards(current);
    }

    /// Drop only the "currently non-blocking" proofs bound to `name` — a
    /// mode call changes blocking state, never fd/socket identity.
    pub(super) fn drop_local_mode_guard(&mut self, name: &str) {
        self.nonblocking_socket_vars.remove(name);
        self.nonblocking_fd_vars.remove(name);
    }

    /// Drop every local-guard proof bound to `name` (e.g. `except ... as name`).
    pub(super) fn drop_local_guard(&mut self, name: &str) {
        self.in_memory_sqlite_vars.remove(name);
        self.nonblocking_socket_vars.remove(name);
        self.in_memory_archive_receivers.remove(name);
        self.pipe_fd_vars.remove(name);
        self.nonblocking_fd_vars.remove(name);
    }
}
