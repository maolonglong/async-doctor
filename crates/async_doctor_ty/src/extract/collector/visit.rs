//! AST visitor entry points for [`super::CallCollector`].

use async_doctor_core::FunctionId;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};

use super::CallCollector;
use super::concurrency_anti_patterns::nonlocal_or_global_names;
use super::loop_guards::collect_idle_loop_helpers;
use super::thread_guards::expr_attr_path;
use crate::extract::ctx::scope_qualname;

impl<'a, 'db> Visitor<'a> for CallCollector<'a, 'db> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.skip_lambda_body {
            return;
        }
        match stmt {
            Stmt::FunctionDef(func) => {
                self.invalidate_future_done_receiver(func.name.as_str());
                let qualname =
                    scope_qualname(&self.class_stack, &self.fn_stack, func.name.as_str());
                let fid = self.qual_get(&(self.ctx.module.clone(), qualname));
                let prev = self.current_fn;
                let prev_params = std::mem::take(&mut self.current_param_names);
                let prev_unmodified_params = std::mem::take(&mut self.unmodified_params);
                let prev_lambdas = std::mem::take(&mut self.local_lambdas);
                let prev_genexprs = std::mem::take(&mut self.local_genexprs);
                let prev_exhausted = std::mem::take(&mut self.exhausted_generators);
                let prev_idle_locals = std::mem::take(&mut self.idle_loop_locals);
                let prev_running_loop = std::mem::take(&mut self.running_loop_locals);
                let prev_event_loop = std::mem::take(&mut self.event_loop_locals);
                let prev_async_with = std::mem::take(&mut self.async_with_receivers);
                let prev_narrowed = std::mem::take(&mut self.narrowed_locals);
                let prev_future_done = std::mem::take(&mut self.future_done_receivers);
                let prev_ephemeral_clients = std::mem::take(&mut self.local_ephemeral_clients);
                let prev_nonlocal_globals = std::mem::replace(
                    &mut self.nonlocal_or_global_names,
                    nonlocal_or_global_names(&func.body),
                );
                let prev_stateful_sessions = std::mem::take(&mut self.local_stateful_sessions);
                let prev_partials = std::mem::take(&mut self.local_partials);
                let prev_unshared_locks = std::mem::take(&mut self.unshared_local_locks);
                // Module-level unbounded queues remain visible inside functions;
                // clone so local rebinds do not leak to sibling defs.
                let prev_queues = self.unbounded_queues.clone();
                let prev_boto = self.boto_receivers.clone();
                let prev_boto_session = self.boto_session_receivers.clone();
                let prev_aio_boto = self.aio_boto_receivers.clone();
                let prev_buffers = self.buffer_locals.clone();
                let prev_archives = self.in_memory_archive_receivers.clone();
                let prev_sqlite = self.in_memory_sqlite_vars.clone();
                let prev_sockets = self.nonblocking_socket_vars.clone();
                let prev_pipe_fds = self.pipe_fd_vars.clone();
                let prev_nonblocking_fds = self.nonblocking_fd_vars.clone();
                let prev_contexts = self.context_locals.clone();
                let mut ext_state_changed =
                    !prev_async_with.is_empty() || !prev_narrowed.is_empty();
                self.current_fn = fid;
                self.current_param_names = fid
                    .map(|id| self.function(id).param_names.clone())
                    .unwrap_or_default();
                self.unmodified_params =
                    compute_unmodified_params(&self.current_param_names, &func.body);
                // Parameters shadow module-level unbounded queue / boto bindings.
                for p in &self.current_param_names {
                    if !self.unbounded_queues.is_empty() {
                        self.unbounded_queues.remove(p);
                    }
                    if !self.boto_receivers.is_empty() && self.boto_receivers.remove(p) {
                        ext_state_changed = true;
                    }
                    if !self.boto_session_receivers.is_empty()
                        && self.boto_session_receivers.remove(p)
                    {
                        ext_state_changed = true;
                    }
                    if !self.aio_boto_receivers.is_empty() && self.aio_boto_receivers.remove(p) {
                        ext_state_changed = true;
                    }
                    if !self.buffer_locals.is_empty() {
                        self.buffer_locals.remove(p);
                    }
                    if !self.in_memory_archive_receivers.is_empty() {
                        self.in_memory_archive_receivers.remove(p);
                    }
                    if !self.in_memory_sqlite_vars.is_empty() {
                        self.in_memory_sqlite_vars.remove(p);
                    }
                    if !self.nonblocking_socket_vars.is_empty() {
                        self.nonblocking_socket_vars.remove(p);
                    }
                    if !self.pipe_fd_vars.is_empty() {
                        self.pipe_fd_vars.remove(p);
                    }
                    if !self.nonblocking_fd_vars.is_empty() {
                        self.nonblocking_fd_vars.remove(p);
                    }
                    if !self.context_locals.is_empty() {
                        self.context_locals.remove(p);
                    }
                }
                if ext_state_changed {
                    self.invalidate_ext_qual_cache();
                }
                self.fn_stack.push(func.name.as_str().to_string());
                self.fn_scopes.push(super::FnScope {
                    fid,
                    params: self.current_param_names.clone(),
                    returned: names_returned_by(&func.body),
                });
                if let Some(id) = fid {
                    self.note_decorator_refs(id, func);
                }
                // A def creates a callable; its body runs under the eventual
                // call site's conditions, not the definition site's guards.
                // Statically dead definitions still have no executable body.
                let depths = self.take_enclosing_depths();
                self.dead_depth = depths.0;
                let prev_guards = std::mem::take(&mut self.active_param_guards);
                if let Some(id) = fid {
                    self.note_function_dependencies(id, func);
                    self.unshared_local_locks = self.compute_unshared_local_async_locks(id, func);
                }
                self.visit_body_seq(&func.body);
                self.active_param_guards = prev_guards;
                self.restore_enclosing_depths(depths);
                self.fn_scopes.pop();
                self.fn_stack.pop();
                self.current_fn = prev;
                self.current_param_names = prev_params;
                self.unmodified_params = prev_unmodified_params;
                self.local_lambdas = prev_lambdas;
                self.local_genexprs = prev_genexprs;
                self.exhausted_generators = prev_exhausted;
                self.idle_loop_locals = prev_idle_locals;
                self.running_loop_locals = prev_running_loop;
                self.event_loop_locals = prev_event_loop;
                let ext_restore_changed = ext_state_changed
                    || !self.async_with_receivers.is_empty()
                    || !self.narrowed_locals.is_empty()
                    || self.boto_receivers != prev_boto
                    || self.boto_session_receivers != prev_boto_session
                    || self.aio_boto_receivers != prev_aio_boto;
                self.async_with_receivers = prev_async_with;
                self.narrowed_locals = prev_narrowed;
                self.future_done_receivers = prev_future_done;
                self.local_ephemeral_clients = prev_ephemeral_clients;
                self.nonlocal_or_global_names = prev_nonlocal_globals;
                self.local_stateful_sessions = prev_stateful_sessions;
                self.local_partials = prev_partials;
                self.unshared_local_locks = prev_unshared_locks;
                self.unbounded_queues = prev_queues;
                self.boto_receivers = prev_boto;
                self.boto_session_receivers = prev_boto_session;
                self.aio_boto_receivers = prev_aio_boto;
                self.buffer_locals = prev_buffers;
                self.in_memory_archive_receivers = prev_archives;
                self.in_memory_sqlite_vars = prev_sqlite;
                self.nonblocking_socket_vars = prev_sockets;
                self.pipe_fd_vars = prev_pipe_fds;
                self.nonblocking_fd_vars = prev_nonblocking_fds;
                self.context_locals = prev_contexts;
                if ext_restore_changed {
                    self.invalidate_ext_qual_cache();
                }
            }
            Stmt::ClassDef(class) => {
                // Pre-scan methods so later-defined idle helpers are visible to
                // earlier methods in the same class body.
                collect_idle_loop_helpers(&class.body, &mut self.idle_loop_helpers);
                self.class_stack.push(class.name.as_str().to_string());
                self.class_def_stack.push(class);
                self.visit_body_seq(&class.body);
                self.class_def_stack.pop();
                self.class_stack.pop();
            }
            Stmt::Assign(assign) => {
                // Class-body attributes are not lexical locals visible to methods in Python.
                if self.dead_depth == 0
                    && (self.current_fn.is_some() || self.class_stack.is_empty())
                {
                    self.note_local_assign(assign);
                }
                walk_stmt(self, stmt);
            }
            Stmt::AnnAssign(ann) => {
                if ann.value.is_none() {
                    // An annotation without a value does not replace the target.
                    self.visit_annotation(&ann.annotation);
                    match ann.target.as_ref() {
                        Expr::Attribute(a) => self.visit_expr(&a.value),
                        Expr::Subscript(s) => {
                            self.visit_expr(&s.value);
                            self.visit_expr(&s.slice);
                        }
                        _ => {}
                    }
                    return;
                }
                if self.dead_depth == 0
                    && (self.current_fn.is_some() || self.class_stack.is_empty())
                    && let (Expr::Name(n), Some(value)) = (ann.target.as_ref(), ann.value.as_ref())
                {
                    self.note_local_binding(n.id.as_str(), value);
                }
                walk_stmt(self, stmt);
            }
            Stmt::If(if_stmt) => self.visit_if(if_stmt),
            Stmt::For(for_stmt) => {
                self.visit_for(for_stmt);
            }
            Stmt::While(while_stmt) => {
                let before = self.future_done_receivers.clone();
                let before_guards = self.local_guards();
                self.invalidate_future_writes_in_body(&while_stmt.body);
                self.invalidate_local_guard_writes_in_body(&while_stmt.body);
                self.loop_depth += 1;
                self.visit_expr(&while_stmt.test);
                self.visit_body_seq(&while_stmt.body);
                self.loop_depth -= 1;
                // The body may never execute; body-only proofs cannot escape.
                self.future_done_receivers
                    .retain(|path| before.contains(path));
                self.retain_local_guards(&before_guards);
                let before_else = self.future_done_receivers.clone();
                let before_else_guards = self.local_guards();
                self.visit_body_seq(&while_stmt.orelse);
                self.future_done_receivers
                    .retain(|path| before_else.contains(path));
                self.retain_local_guards(&before_else_guards);
            }
            Stmt::With(with_stmt) => self.visit_with(with_stmt),
            Stmt::Try(try_stmt) => self.visit_try(try_stmt),
            Stmt::Match(match_stmt) => self.visit_match(match_stmt),
            Stmt::Import(_) | Stmt::ImportFrom(_) => {
                self.invalidate_future_writes_in_body(std::slice::from_ref(stmt));
                super::imports::note_if_import(self, stmt);
                walk_stmt(self, stmt);
            }
            Stmt::Expr(expr_stmt) => {
                self.last_non_coro_call_ptr = None;
                self.last_non_task_call_ptr = None;
                walk_stmt(self, stmt);
                let call_ptr = match expr_stmt.value.as_ref() {
                    Expr::Call(call) => Some(std::ptr::from_ref(call) as usize),
                    _ => None,
                };
                if call_ptr.is_none() || self.last_non_task_call_ptr != call_ptr {
                    self.maybe_record_dangling_task(expr_stmt);
                }
                if call_ptr.is_none() || self.last_non_coro_call_ptr != call_ptr {
                    self.maybe_record_unawaited_coroutine(expr_stmt);
                }
            }
            other => walk_stmt(self, other),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.skip_lambda_body {
            return;
        }
        let context = match expr {
            Expr::Name(n) => Some(n.ctx),
            Expr::Attribute(a) => Some(a.ctx),
            _ => None,
        };
        if context.is_some_and(|ctx| !matches!(ctx, ast::ExprContext::Load))
            && let Some(path) = expr_attr_path(expr)
        {
            self.invalidate_future_done_receiver(&path);
        }
        match expr {
            Expr::Lambda(lambda) => {
                // Deferred: only walk parameters unless later called / offloaded specially.
                if let Some(parameters) = &lambda.parameters {
                    self.visit_parameters(parameters);
                }
                // Do not walk lambda body by default (deferred execution).
            }
            Expr::Await(await_expr) => {
                // Only the Call that is the *direct* await operand is marked awaited;
                // nested calls in arguments (e.g. await send(open(p).read())) stay sync sinks.
                if let Expr::Call(call) = await_expr.value.as_ref() {
                    let hint = self.handle_call(call, true);
                    self.walk_call_children(call, hint);
                    self.note_offloaded_generator_consumption(call, hint.offload_kind());
                } else {
                    self.visit_expr(&await_expr.value);
                }
            }
            Expr::Call(call) => {
                let hint = self.handle_call(call, false);
                self.walk_call_children(call, hint);
            }
            // Continue `and` on true and `or` on false; every short-circuit
            // exit participates in the join so receiver writes cannot disappear.
            Expr::BoolOp(b) => {
                let truth = matches!(b.op, ast::BoolOp::And);
                let mut exits = Vec::new();
                for v in &b.values {
                    self.visit_expr(v);
                    let mut exit = self.future_done_receivers.clone();
                    exit.extend(self.futures_proven_done_in_test(v, !truth));
                    exits.push(exit);
                    self.future_done_receivers
                        .extend(self.futures_proven_done_in_test(v, truth));
                }
                for exit in exits {
                    self.future_done_receivers
                        .retain(|path| exit.contains(path));
                }
            }
            // Either polarity can establish completion, but the other branch
            // must start with its own receiver state.
            Expr::If(ifexp) => {
                self.visit_expr(&ifexp.test);
                let before = self.future_done_receivers.clone();
                self.future_done_receivers
                    .extend(self.futures_proven_done_in_test(&ifexp.test, true));
                self.visit_expr(&ifexp.body);
                let body = std::mem::replace(&mut self.future_done_receivers, before);
                self.future_done_receivers
                    .extend(self.futures_proven_done_in_test(&ifexp.test, false));
                self.visit_expr(&ifexp.orelse);
                self.future_done_receivers
                    .retain(|path| body.contains(path));
            }
            Expr::Attribute(attr) => {
                if !self.in_callee_position {
                    self.maybe_property_get(attr);
                }
                walk_expr(self, expr);
            }
            Expr::Name(name) => {
                // Consuming a locally-assigned genexpr by name.
                if self.consuming_generator {
                    self.expand_named_genexpr(name.id.as_str());
                }
                walk_expr(self, expr);
            }
            Expr::YieldFrom(yf) => {
                self.consume_named_generator(&yf.value, false);
                self.consuming_generator = true;
                self.visit_expr(&yf.value);
                self.consuming_generator = false;
            }
            Expr::ListComp(lc) => self.visit_comprehension_like(&lc.elt, None, &lc.generators),
            Expr::SetComp(sc) => self.visit_comprehension_like(&sc.elt, None, &sc.generators),
            // Bare genexpr is deferred — only walk when consumed.
            Expr::Generator(g) => {
                if self.consuming_generator {
                    self.expand_local_genexpr(g);
                }
            }
            Expr::DictComp(dc) => {
                self.visit_comprehension_like(&dc.value, dc.key.as_deref(), &dc.generators)
            }
            _ => walk_expr(self, expr),
        }
    }
}

/// Parameters in `params` that are never rebound, deleted, or shadowed inside
/// `body` (including comprehension targets, nested defs, imports, walrus ops).
pub(super) fn compute_unmodified_params(
    params: &[String],
    body: &[Stmt],
) -> rustc_hash::FxHashSet<String> {
    if params.is_empty() {
        return rustc_hash::FxHashSet::default();
    }
    struct ParamWriteScan<'p> {
        remaining: rustc_hash::FxHashSet<&'p str>,
    }
    impl<'p> ParamWriteScan<'p> {
        fn mark_written(&mut self, name: &str) {
            self.remaining.remove(name);
        }
        fn scan_target(&mut self, expr: &Expr) {
            match expr {
                Expr::Name(n) => self.mark_written(n.id.as_str()),
                Expr::Tuple(t) => {
                    for e in &t.elts {
                        self.scan_target(e);
                    }
                }
                Expr::List(l) => {
                    for e in &l.elts {
                        self.scan_target(e);
                    }
                }
                Expr::Starred(s) => self.scan_target(&s.value),
                _ => {}
            }
        }
    }
    impl<'a> Visitor<'a> for ParamWriteScan<'_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if self.remaining.is_empty() {
                return;
            }
            match stmt {
                Stmt::FunctionDef(f) => {
                    self.mark_written(f.name.as_str());
                    for d in &f.decorator_list {
                        self.visit_expr(&d.expression);
                    }
                    self.visit_parameters(&f.parameters);
                    // Nested def body has its own scope, except `nonlocal` writes
                    // or same-name shadowing would not affect outer scope; conservatively
                    // scan nested body too so any `nonlocal` / `:=` is caught.
                    self.visit_body(&f.body);
                }
                Stmt::ClassDef(c) => {
                    self.mark_written(c.name.as_str());
                    walk_stmt(self, stmt);
                }
                Stmt::Import(i) => {
                    for alias in &i.names {
                        let name = alias.asname.as_ref().map_or_else(
                            || alias.name.as_str().split('.').next().unwrap_or_default(),
                            |n| n.as_str(),
                        );
                        self.mark_written(name);
                    }
                }
                Stmt::ImportFrom(i) => {
                    for alias in &i.names {
                        let name = alias.asname.as_ref().unwrap_or(&alias.name);
                        self.mark_written(name.as_str());
                    }
                }
                Stmt::Delete(d) => {
                    for t in &d.targets {
                        self.scan_target(t);
                    }
                    walk_stmt(self, stmt);
                }
                Stmt::Global(g) => {
                    for n in &g.names {
                        self.mark_written(n.as_str());
                    }
                }
                Stmt::Nonlocal(nl) => {
                    for n in &nl.names {
                        self.mark_written(n.as_str());
                    }
                }
                _ => walk_stmt(self, stmt),
            }
        }
        fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
            let ast::ExceptHandler::ExceptHandler(h) = handler;
            if let Some(name) = &h.name {
                self.mark_written(name.as_str());
            }
            ruff_python_ast::visitor::walk_except_handler(self, handler);
        }
        fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
            match pattern {
                ast::Pattern::MatchAs(p) => {
                    if let Some(n) = &p.name {
                        self.mark_written(n.as_str());
                    }
                }
                ast::Pattern::MatchStar(p) => {
                    if let Some(n) = &p.name {
                        self.mark_written(n.as_str());
                    }
                }
                ast::Pattern::MatchMapping(p) => {
                    if let Some(n) = &p.rest {
                        self.mark_written(n.as_str());
                    }
                }
                _ => {}
            }
            ruff_python_ast::visitor::walk_pattern(self, pattern);
        }
        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.remaining.is_empty() {
                return;
            }
            if let Expr::Name(n) = expr
                && !matches!(n.ctx, ast::ExprContext::Load)
            {
                self.mark_written(n.id.as_str());
            }
            if let Expr::Lambda(lam) = expr
                && let Some(p) = &lam.parameters
            {
                for param in p.iter_non_variadic_params() {
                    self.mark_written(param.parameter.name.as_str());
                }
                if let Some(va) = &p.vararg {
                    self.mark_written(va.name.as_str());
                }
                if let Some(kw) = &p.kwarg {
                    self.mark_written(kw.name.as_str());
                }
            }
            walk_expr(self, expr);
        }
    }
    let mut scan = ParamWriteScan {
        remaining: params.iter().map(String::as_str).collect(),
    };
    scan.visit_body(body);
    scan.remaining.into_iter().map(str::to_string).collect()
}

/// Names `return`ed by a def body — recursive into if/for/while/with/try/match
/// bodies but never into nested defs, classes, or lambdas.
fn names_returned_by(body: &[Stmt]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    fn walk(stmts: &[Stmt], out: &mut std::collections::HashSet<String>) {
        for stmt in stmts {
            match stmt {
                Stmt::Return(r) => {
                    if let Some(Expr::Name(n)) = r.value.as_deref() {
                        out.insert(n.id.as_str().to_string());
                    }
                }
                Stmt::If(s) => {
                    walk(&s.body, out);
                    for c in &s.elif_else_clauses {
                        walk(&c.body, out);
                    }
                }
                Stmt::For(s) => {
                    walk(&s.body, out);
                    walk(&s.orelse, out);
                }
                Stmt::While(s) => {
                    walk(&s.body, out);
                    walk(&s.orelse, out);
                }
                Stmt::With(s) => walk(&s.body, out),
                Stmt::Try(s) => {
                    walk(&s.body, out);
                    for h in &s.handlers {
                        let ast::ExceptHandler::ExceptHandler(h) = h;
                        walk(&h.body, out);
                    }
                    walk(&s.orelse, out);
                    walk(&s.finalbody, out);
                }
                Stmt::Match(s) => {
                    for c in &s.cases {
                        walk(&c.body, out);
                    }
                }
                _ => {}
            }
        }
    }
    walk(body, &mut out);
    out
}

impl<'a, 'db> CallCollector<'a, 'db> {
    /// Record each decorator of `func` as a [`DecoratorRef`] on `fid` —
    /// offload classification is deferred until `is_offload_wrapper` is final.
    pub(crate) fn note_decorator_refs(&mut self, fid: FunctionId, func: &'a ast::StmtFunctionDef) {
        if func.decorator_list.is_empty() {
            return;
        }
        for deco in &func.decorator_list {
            let dexpr = match &deco.expression {
                Expr::Call(c) => c.func.as_ref(),
                e => e,
            };
            if let Some(dfid) = self.resolve_project_function(dexpr) {
                self.facts
                    .decorator_refs
                    .entry(fid)
                    .or_default()
                    .push(async_doctor_core::DecoratorRef::Function(dfid));
            } else if let Some(q) = self.external_qualname(dexpr) {
                self.facts
                    .decorator_refs
                    .entry(fid)
                    .or_default()
                    .push(async_doctor_core::DecoratorRef::External(q));
            }
        }
    }

    /// Expand the newest non-cyclic genexpr bound to `name`.
    ///
    /// On `out = (sleep…); out = (x for x in out)`, expanding the second
    /// genexpr visits `out` while the second is already in
    /// [`Self::expanding_genexprs`] — resolve to the previous binding instead.
    fn expand_named_genexpr(&mut self, name: &str) {
        let Some(stack) = self.local_genexprs.get(name) else {
            return;
        };
        // Newest → oldest; skip bindings already on the expand stack.
        let chosen = stack
            .iter()
            .rev()
            .copied()
            .find(|g| !self.expanding_genexprs.contains(&std::ptr::from_ref(*g)));
        if let Some(gexpr) = chosen {
            self.expand_local_genexpr(gexpr);
        }
    }

    /// Expand a genexpr under a consumer, guarding against self-referential
    /// reassignment cycles (`out = (x for x in out)`) and exponential fan-out
    /// (`g = (a for a in prev for b in prev)`).
    fn expand_local_genexpr(&mut self, gexpr: &'a ruff_python_ast::ExprGenerator) {
        if self.genexpr_expand_depth >= super::MAX_GENEXPR_EXPAND_DEPTH {
            return;
        }
        let outermost = self.genexpr_expand_depth == 0;
        if outermost {
            // Fresh memo/budget per top-level consume so a later `list(g)` (e.g.
            // in an else branch) still expands after an earlier offloaded consume.
            self.expanded_genexpr_memo.clear();
            self.genexpr_expand_visits = 0;
        }
        if self.genexpr_expand_visits >= super::MAX_GENEXPR_EXPAND_VISITS {
            return;
        }
        let ptr = std::ptr::from_ref(gexpr);
        // Already fully expanded under this consume — skip duplicate fan-out arms.
        if self.expanded_genexpr_memo.contains(&ptr) {
            return;
        }
        if !self.expanding_genexprs.insert(ptr) {
            return;
        }
        self.expanded_genexpr_memo.insert(ptr);
        self.genexpr_expand_visits += 1;
        self.genexpr_expand_depth += 1;
        self.visit_comprehension_like(&gexpr.elt, None, &gexpr.generators);
        self.genexpr_expand_depth -= 1;
        self.expanding_genexprs.remove(&ptr);
    }
}
