//! `useless-local-async-lock` seed detection for `CallCollector`.

use async_doctor_core::{CallKind, CalleeRef, FunctionId};
use ruff_python_ast::visitor::{
    Visitor, walk_arguments, walk_except_handler, walk_expr, walk_stmt,
};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::Ranged;
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::CallCollector;
use crate::extract::constants::body_has_yield;

/// Collect variable names that could possibly be looked up in
/// `unshared_local_locks` inside `body` (`async with name:` or
/// `async with call(...) as name:`), stopping at nested `def`/`class` scopes.
fn collect_async_with_lock_candidates<'a>(body: &'a [Stmt], out: &mut FxHashSet<&'a str>) {
    for stmt in body {
        match stmt {
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
            Stmt::With(w) => {
                if w.is_async {
                    for item in &w.items {
                        match (&item.context_expr, item.optional_vars.as_deref()) {
                            (Expr::Name(n), None) => {
                                out.insert(n.id.as_str());
                            }
                            (Expr::Call(_), Some(Expr::Name(n))) => {
                                out.insert(n.id.as_str());
                            }
                            _ => {}
                        }
                    }
                }
                collect_async_with_lock_candidates(&w.body, out);
            }
            Stmt::If(s) => {
                collect_async_with_lock_candidates(&s.body, out);
                for c in &s.elif_else_clauses {
                    collect_async_with_lock_candidates(&c.body, out);
                }
            }
            Stmt::For(s) => {
                collect_async_with_lock_candidates(&s.body, out);
                collect_async_with_lock_candidates(&s.orelse, out);
            }
            Stmt::While(s) => {
                collect_async_with_lock_candidates(&s.body, out);
                collect_async_with_lock_candidates(&s.orelse, out);
            }
            Stmt::Try(s) => {
                collect_async_with_lock_candidates(&s.body, out);
                for h in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(h) = h;
                    collect_async_with_lock_candidates(&h.body, out);
                }
                collect_async_with_lock_candidates(&s.orelse, out);
                collect_async_with_lock_candidates(&s.finalbody, out);
            }
            Stmt::Match(s) => {
                for c in &s.cases {
                    collect_async_with_lock_candidates(&c.body, out);
                }
            }
            _ => {}
        }
    }
}

fn canonical_async_lock_ctor(qualname: &str) -> Option<&'static str> {
    match qualname {
        "asyncio.Lock" | "asyncio.locks.Lock" => Some("asyncio.Lock"),
        "asyncio.Semaphore" | "asyncio.locks.Semaphore" => Some("asyncio.Semaphore"),
        "asyncio.BoundedSemaphore" | "asyncio.locks.BoundedSemaphore" => {
            Some("asyncio.BoundedSemaphore")
        }
        "anyio.Lock" => Some("anyio.Lock"),
        "anyio.Semaphore" => Some("anyio.Semaphore"),
        "anyio.CapacityLimiter" => Some("anyio.CapacityLimiter"),
        _ => None,
    }
}

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn fresh_async_lock_kind(&mut self, call: &ast::ExprCall) -> Option<&'static str> {
        let q = self.external_qualname(&call.func)?;
        canonical_async_lock_ctor(&q)
    }

    /// Pre-compute function-local `Lock` / `Semaphore` bindings inside `func`
    /// that never escape to nested closures, call arguments, attributes, or returns.
    pub(crate) fn compute_unshared_local_async_locks(
        &mut self,
        fid: FunctionId,
        func: &'a ast::StmtFunctionDef,
    ) -> FxHashMap<String, &'static str> {
        let f = self.function(fid);
        if !func.is_async
            || f.is_generator
            || f.is_installed_third_party()
            || body_has_yield(&func.body)
        {
            return FxHashMap::default();
        }

        // Fast O(AST) pre-check: `unshared_local_locks` is only queried on
        // `async with <name>:` or `async with <call> as <name>:`.
        let mut candidates = FxHashSet::default();
        collect_async_with_lock_candidates(&func.body, &mut candidates);
        if candidates.is_empty() {
            return FxHashMap::default();
        }

        let mut scanner = LockEscapeScanner {
            collector: self,
            candidates: &candidates,
            in_nested_scope: false,
            lock_bindings: FxHashMap::default(),
            binding_counts: FxHashMap::default(),
            escaped_names: FxHashSet::default(),
            saw_frame_introspection: false,
        };
        scanner.visit_body(&func.body);
        if scanner.saw_frame_introspection {
            return FxHashMap::default();
        }

        let LockEscapeScanner {
            lock_bindings,
            binding_counts,
            escaped_names,
            ..
        } = scanner;

        let mut out = FxHashMap::default();
        for (name, kind) in lock_bindings {
            if binding_counts.get(name).copied().unwrap_or(0) == 1
                && !escaped_names.contains(name)
                && !self.current_param_names.iter().any(|p| p == name)
                && !self.nonlocal_or_global_names.contains(name)
            {
                out.insert(name.to_string(), kind);
            }
        }
        out
    }

    pub(crate) fn maybe_record_useless_local_async_lock(
        &mut self,
        caller: FunctionId,
        item: &ast::WithItem,
    ) {
        if self.dead_depth > 0 || self.in_lambda || self.off_loop_thread_depth > 0 {
            return;
        }
        let f = self.function(caller);
        if !f.is_async || f.is_generator || f.is_installed_third_party() {
            return;
        }
        let lock_kind = match &item.context_expr {
            Expr::Call(call) => {
                let Some(kind) = self.fresh_async_lock_kind(call) else {
                    return;
                };
                match item.optional_vars.as_deref() {
                    None => kind,
                    Some(Expr::Name(n))
                        if self.unshared_local_locks.contains_key(n.id.as_str()) =>
                    {
                        kind
                    }
                    _ => return,
                }
            }
            Expr::Name(n) if item.optional_vars.is_none() => {
                let Some(&kind) = self.unshared_local_locks.get(n.id.as_str()) else {
                    return;
                };
                kind
            }
            _ => return,
        };
        self.clear_pending_call_args();
        self.push_edge(
            caller,
            CalleeRef::AntiPattern(async_doctor_core::AntiPatternSite::UselessLocalAsyncLock {
                lock_kind: lock_kind.to_string(),
            }),
            item.context_expr.range(),
            CallKind::WithEnter,
            false,
            Some(false),
        );
    }
}

struct LockEscapeScanner<'c, 'a, 'db> {
    collector: &'c mut CallCollector<'a, 'db>,
    candidates: &'c FxHashSet<&'a str>,
    in_nested_scope: bool,
    lock_bindings: FxHashMap<&'a str, &'static str>,
    binding_counts: FxHashMap<&'a str, u32>,
    escaped_names: FxHashSet<&'a str>,
    saw_frame_introspection: bool,
}

impl<'a> LockEscapeScanner<'_, 'a, '_> {
    fn note_target(&mut self, target: &'a Expr) {
        match target {
            Expr::Name(n) => {
                let s = n.id.as_str();
                if self.candidates.contains(s) {
                    *self.binding_counts.entry(s).or_default() += 1;
                }
            }
            Expr::Tuple(t) => {
                for e in &t.elts {
                    self.note_target(e);
                }
            }
            Expr::List(l) => {
                for e in &l.elts {
                    self.note_target(e);
                }
            }
            Expr::Starred(s) => self.note_target(&s.value),
            other => self.visit_expr(other),
        }
    }
}

impl<'a> Visitor<'a> for LockEscapeScanner<'_, 'a, '_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => {
                let s = f.name.as_str();
                if self.candidates.contains(s) {
                    *self.binding_counts.entry(s).or_default() += 1;
                }
                for d in &f.decorator_list {
                    self.visit_expr(&d.expression);
                }
                let prev = std::mem::replace(&mut self.in_nested_scope, true);
                self.visit_body(&f.body);
                self.in_nested_scope = prev;
            }
            Stmt::ClassDef(c) => {
                let s = c.name.as_str();
                if self.candidates.contains(s) {
                    *self.binding_counts.entry(s).or_default() += 1;
                }
                for d in &c.decorator_list {
                    self.visit_expr(&d.expression);
                }
                let prev = std::mem::replace(&mut self.in_nested_scope, true);
                self.visit_body(&c.body);
                self.in_nested_scope = prev;
            }
            Stmt::Assign(a) => {
                if !self.in_nested_scope
                    && a.targets.len() == 1
                    && let Expr::Name(n) = &a.targets[0]
                {
                    let s = n.id.as_str();
                    if self.candidates.contains(s) {
                        *self.binding_counts.entry(s).or_default() += 1;
                        if let Expr::Call(call) = a.value.as_ref()
                            && let Some(kind) = self.collector.fresh_async_lock_kind(call)
                        {
                            self.lock_bindings.insert(s, kind);
                            walk_arguments(self, &call.arguments);
                            return;
                        }
                    }
                    self.visit_expr(&a.value);
                    return;
                }
                for t in &a.targets {
                    self.note_target(t);
                }
                self.visit_expr(&a.value);
            }
            Stmt::AnnAssign(ann) => {
                if !self.in_nested_scope
                    && let Expr::Name(n) = ann.target.as_ref()
                    && let Some(val) = ann.value.as_deref()
                {
                    let s = n.id.as_str();
                    if self.candidates.contains(s) {
                        *self.binding_counts.entry(s).or_default() += 1;
                        if let Expr::Call(call) = val
                            && let Some(kind) = self.collector.fresh_async_lock_kind(call)
                        {
                            self.lock_bindings.insert(s, kind);
                            walk_arguments(self, &call.arguments);
                            return;
                        }
                    }
                    self.visit_expr(val);
                    return;
                }
                self.note_target(&ann.target);
                if let Some(val) = ann.value.as_deref() {
                    self.visit_expr(val);
                }
            }
            Stmt::AugAssign(aug) => {
                self.note_target(&aug.target);
                self.visit_expr(&aug.value);
            }
            Stmt::For(f) => {
                self.note_target(&f.target);
                self.visit_expr(&f.iter);
                self.visit_body(&f.body);
                self.visit_body(&f.orelse);
            }
            Stmt::With(w) => {
                for item in &w.items {
                    if !self.in_nested_scope
                        && w.is_async
                        && matches!(&item.context_expr, Expr::Name(_))
                        && item.optional_vars.is_none()
                    {
                        continue;
                    }
                    if !self.in_nested_scope
                        && w.is_async
                        && let (Some(Expr::Name(n)), Expr::Call(call)) =
                            (item.optional_vars.as_deref(), &item.context_expr)
                    {
                        let s = n.id.as_str();
                        if self.candidates.contains(s)
                            && let Some(kind) = self.collector.fresh_async_lock_kind(call)
                        {
                            *self.binding_counts.entry(s).or_default() += 1;
                            self.lock_bindings.insert(s, kind);
                            walk_arguments(self, &call.arguments);
                            continue;
                        }
                    }
                    self.visit_expr(&item.context_expr);
                    if let Some(vars) = item.optional_vars.as_deref() {
                        self.note_target(vars);
                    }
                }
                self.visit_body(&w.body);
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_except_handler(&mut self, except_handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(h) = except_handler;
        if let Some(name) = &h.name {
            let s = name.as_str();
            if self.candidates.contains(s) {
                *self.binding_counts.entry(s).or_default() += 1;
            }
        }
        walk_except_handler(self, except_handler);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) => {
                let s = n.id.as_str();
                if self.candidates.contains(s) {
                    self.escaped_names.insert(s);
                }
            }
            Expr::Lambda(lam) => {
                let prev = std::mem::replace(&mut self.in_nested_scope, true);
                if let Some(params) = &lam.parameters {
                    self.visit_parameters(params);
                }
                self.visit_expr(&lam.body);
                self.in_nested_scope = prev;
            }
            Expr::Call(c) => {
                if let Expr::Name(n) = c.func.as_ref()
                    && matches!(n.id.as_str(), "locals" | "vars" | "eval")
                {
                    self.saw_frame_introspection = true;
                }
                walk_expr(self, expr);
            }
            _ => walk_expr(self, expr),
        }
    }
}
