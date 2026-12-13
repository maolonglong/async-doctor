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
                let fid = self
                    .qual_get(&(self.ctx.module.clone(), qualname.clone()))
                    .or_else(|| {
                        (!self.index.first_party_only_defs && self.locals.current_fn.is_some())
                            .then(|| self.ensure_nested_followed_fn_fact(func, qualname))
                    });
                let prev_locals = std::mem::take(&mut self.locals);
                self.locals.callback_sources = prev_locals.callback_sources.clone();
                let prev_inherited = self.inherited.clone();
                let mut ext_state_changed = !prev_locals.async_with_receivers.is_empty()
                    || !prev_locals.narrowed_locals.is_empty();
                self.locals.current_fn = fid;
                self.locals.param_names = fid
                    .map(|id| self.function(id).param_names.clone())
                    .unwrap_or_default();
                self.locals.unmodified_params =
                    compute_unmodified_params(&self.locals.param_names, &func.body);
                self.locals.nonlocal_or_global_names = nonlocal_or_global_names(&func.body);
                self.locals.loaded_names =
                    super::async_anti_patterns::collect_loaded_names(&func.body);
                self.locals.disable_ty_inference = self.is_union_scope(&func.body);
                // Parameters shadow module-level unbounded queue / boto bindings.
                if self.inherited.shadow_params(&self.locals.param_names) {
                    ext_state_changed = true;
                }
                if ext_state_changed {
                    self.invalidate_ext_qual_cache();
                }
                self.fn_stack.push(func.name.as_str().to_string());
                self.fn_scopes.push(super::FnScope {
                    fid,
                    params: self.locals.param_names.clone(),
                    returned: names_returned_by(&func.body),
                });
                if let Some(id) = fid {
                    self.note_decorator_refs(id, func);
                }
                // A def creates a callable; its body runs under the eventual
                // call site's conditions, not the definition site's guards.
                // Statically dead definitions still have no executable body.
                let prev_depths = std::mem::take(&mut self.depths);
                self.depths.dead = prev_depths.dead;
                if let Some(id) = fid {
                    self.note_function_dependencies(id, func);
                    self.locals.unshared_locks = self.compute_unshared_local_async_locks(id, func);
                }
                self.visit_body_seq(&func.body);
                self.depths = prev_depths;
                self.fn_scopes.pop();
                self.fn_stack.pop();
                let ext_restore_changed = ext_state_changed
                    || !self.locals.async_with_receivers.is_empty()
                    || !self.locals.narrowed_locals.is_empty()
                    || self.inherited.boto_differs(&prev_inherited);
                self.locals = prev_locals;
                self.inherited = prev_inherited;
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
                if self.depths.dead == 0
                    && (self.locals.current_fn.is_some() || self.class_stack.is_empty())
                {
                    self.note_local_assign(assign);
                }
                walk_stmt(self, stmt);
                if assign.targets.len() == 1
                    && let Expr::Name(target) = &assign.targets[0]
                {
                    self.maybe_record_unused_assigned_task(target.id.as_str(), &assign.value);
                }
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
                if self.depths.dead == 0
                    && (self.locals.current_fn.is_some() || self.class_stack.is_empty())
                    && let (Expr::Name(n), Some(value)) = (ann.target.as_ref(), ann.value.as_ref())
                {
                    self.note_local_binding(n.id.as_str(), value);
                }
                walk_stmt(self, stmt);
                if let (Expr::Name(target), Some(value)) = (ann.target.as_ref(), ann.value.as_ref())
                {
                    self.maybe_record_unused_assigned_task(target.id.as_str(), value);
                }
            }
            Stmt::If(if_stmt) => self.visit_if(if_stmt),
            Stmt::For(for_stmt) => {
                self.visit_for(for_stmt);
            }
            Stmt::While(while_stmt) => {
                let before = self.locals.future_done_receivers.clone();
                let before_guards = self.local_guards();
                self.invalidate_future_writes_in_body(&while_stmt.body);
                self.invalidate_local_guard_writes_in_body(&while_stmt.body);
                self.depths.loop_ += 1;
                self.maybe_record_unawaited_coroutine_in_bool_test(&while_stmt.test);
                self.visit_expr(&while_stmt.test);
                self.visit_body_seq(&while_stmt.body);
                self.depths.loop_ -= 1;
                // The body may never execute; body-only proofs cannot escape.
                self.locals
                    .future_done_receivers
                    .retain(|path| before.contains(path));
                self.retain_local_guards(&before_guards);
                let before_else = self.locals.future_done_receivers.clone();
                let before_else_guards = self.local_guards();
                self.visit_body_seq(&while_stmt.orelse);
                self.locals
                    .future_done_receivers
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
                self.memo.last_non_coro_call_ptr = None;
                self.memo.last_non_task_call_ptr = None;
                walk_stmt(self, stmt);
                let call_ptr = match expr_stmt.value.as_ref() {
                    Expr::Call(call) => Some(std::ptr::from_ref(call) as usize),
                    _ => None,
                };
                if call_ptr.is_none() || self.memo.last_non_task_call_ptr != call_ptr {
                    self.maybe_record_dangling_task(expr_stmt);
                }
                if call_ptr.is_none() || self.memo.last_non_coro_call_ptr != call_ptr {
                    self.maybe_record_unawaited_coroutine(expr_stmt);
                }
            }
            Stmt::Assert(assert_stmt) => {
                self.maybe_record_unawaited_coroutine_in_bool_test(&assert_stmt.test);
                walk_stmt(self, stmt);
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
                self.maybe_record_unawaited_coroutine_in_bool_call(call);
                let hint = self.handle_call(call, false);
                self.walk_call_children(call, hint);
            }
            Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::Not) => {
                self.maybe_record_unawaited_coroutine_in_bool_test(&u.operand);
                walk_expr(self, expr);
            }
            Expr::Compare(cmp) => {
                self.maybe_record_unawaited_coroutine_in_compare(cmp);
                walk_expr(self, expr);
            }
            // Continue `and` on true and `or` on false; every short-circuit
            // exit participates in the join so receiver writes cannot disappear.
            // Operands after index 0 only run when earlier operands do not
            // short-circuit, so mark them as conditional (`async-branch`).
            Expr::BoolOp(b) => {
                let truth = matches!(b.op, ast::BoolOp::And);
                let mut exits = Vec::new();
                for (idx, v) in self.evaluated_operands(b).iter().enumerate() {
                    if idx > 0 {
                        self.depths.branch += 1;
                    }
                    self.visit_expr(v);
                    if idx > 0 {
                        self.depths.branch -= 1;
                    }
                    let mut exit = self.locals.future_done_receivers.clone();
                    exit.extend(self.futures_proven_done_in_test(v, !truth));
                    exits.push(exit);
                    self.locals
                        .future_done_receivers
                        .extend(self.futures_proven_done_in_test(v, truth));
                }
                for exit in exits {
                    self.locals
                        .future_done_receivers
                        .retain(|path| exit.contains(path));
                }
            }
            // Either polarity can establish completion, but the other branch
            // must start with its own receiver state. Runtime tests execute only
            // one arm, so mark both arms as conditional (`async-branch`).
            Expr::If(ifexp) => {
                let dead = self.is_dead_branch_test(&ifexp.test);
                let always = self.is_always_truthy(&ifexp.test);
                self.maybe_record_unawaited_coroutine_in_bool_test(&ifexp.test);
                self.visit_expr(&ifexp.test);
                let before = self.locals.future_done_receivers.clone();
                let before_guards = self.local_guards();
                self.locals
                    .future_done_receivers
                    .extend(self.futures_proven_done_in_test(&ifexp.test, true));
                if dead {
                    self.depths.dead += 1;
                } else if !always {
                    self.depths.branch += 1;
                }
                self.visit_expr(&ifexp.body);
                if dead {
                    self.depths.dead -= 1;
                } else if !always {
                    self.depths.branch -= 1;
                }
                let body = std::mem::replace(&mut self.locals.future_done_receivers, before);
                let body_guards = self.local_guards();
                self.restore_local_guards(before_guards);
                self.locals
                    .future_done_receivers
                    .extend(self.futures_proven_done_in_test(&ifexp.test, false));
                if always {
                    self.depths.dead += 1;
                } else if !dead {
                    self.depths.branch += 1;
                }
                self.visit_expr(&ifexp.orelse);
                if always {
                    self.depths.dead -= 1;
                } else if !dead {
                    self.depths.branch -= 1;
                }
                if dead {
                    // Only `orelse` ran; keep its receiver and local-guard state.
                } else if always {
                    self.locals.future_done_receivers = body;
                    self.restore_local_guards(body_guards);
                } else {
                    self.locals
                        .future_done_receivers
                        .retain(|path| body.contains(path));
                    let orelse_guards = self.local_guards();
                    let mut joined = body_guards;
                    joined.intersect(&orelse_guards);
                    self.restore_local_guards(joined);
                }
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
pub(super) fn names_returned_by(body: &[Stmt]) -> std::collections::HashSet<String> {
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
        let Some(stack) = self.locals.genexprs.get(name) else {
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
