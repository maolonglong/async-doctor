//! Control-flow-aware body walking for call collection.

mod loops_and_with;

use std::collections::HashSet;

use async_doctor_core::ConditionTag;
use ruff_python_ast::comparable::ComparableExpr;
use ruff_python_ast::visitor::Visitor;
use ruff_python_ast::{self as ast, Expr, Stmt};
use ty_python_core::definition::DefinitionKind;
use ty_python_semantic::{ImportAliasResolution, definitions_for_name};

use super::CallCollector;
use super::thread_guards::{is_off_loop_thread_test, is_on_loop_thread_test};
use crate::extract::constants::{
    EarlyExitKind, ModuleConst, body_always_exits, cache_hit_storage_operand,
    cache_miss_storage_operand, param_guards_from_test,
};
use crate::extract::helpers::narrow_from_test;

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn conditions_now(&self) -> Vec<ConditionTag> {
        let mut tags = Vec::new();
        if self.depths.loop_ > 0 {
            tags.push(ConditionTag::Loop);
        }
        // Prove-only: never emit unconditional/all-paths under any guard.
        if self.depths.no_running_loop > 0 {
            tags.push(ConditionTag::NoRunningLoopGuard);
        } else if self.depths.cache_miss > 0 {
            tags.push(ConditionTag::CacheMissDependent);
        } else if self.depths.branch > 0 {
            tags.push(ConditionTag::AsyncBranch);
        } else if self.depths.loop_ == 0 {
            tags.push(ConditionTag::Unconditional);
            tags.push(ConditionTag::AllPaths);
        }
        tags
    }

    /// Walk a statement suite, applying early-exit effects to subsequent stmts.
    pub(crate) fn visit_body_seq(&mut self, body: &'a [Stmt]) {
        let mut after_branch = 0u32;
        let mut after_cache = 0u32;
        let mut after_no_loop = 0u32;
        let mut after_dead = 0u32;
        let saved_off_loop = self.depths.off_loop_thread;
        let saved_guard_len = self.locals.active_param_guards.len();
        for (i, stmt) in body.iter().enumerate() {
            let previous = body[..i].last();
            if let Stmt::If(if_stmt) = stmt {
                self.visit_if(if_stmt);
                if after_dead == 0 {
                    if let Some(kind) = self.classify_early_exit(if_stmt, previous, &body[i + 1..])
                    {
                        match kind {
                            EarlyExitKind::UnreachableRest => {
                                after_dead += 1;
                                self.depths.dead += 1;
                            }
                            EarlyExitKind::Conditional {
                                cache_miss,
                                no_running_loop,
                            } => {
                                after_branch += 1;
                                self.depths.branch += 1;
                                if cache_miss {
                                    after_cache += 1;
                                    self.depths.cache_miss += 1;
                                }
                                if no_running_loop {
                                    after_no_loop += 1;
                                    self.depths.no_running_loop += 1;
                                }
                                if self.exits_on_running_loop(&if_stmt.test, previous) {
                                    self.depths.off_loop_thread += 1;
                                }
                            }
                        }
                    }
                    self.push_early_exit_param_guards(if_stmt);
                }
            } else {
                self.visit_stmt(stmt);
                if let Some(wait) = self.locals.wait_call.take() {
                    self.note_wait_completed_futures(wait, stmt, previous);
                }
            }
        }
        self.locals.active_param_guards.truncate(saved_guard_len);
        self.depths.branch -= after_branch;
        self.depths.cache_miss -= after_cache;
        self.depths.no_running_loop -= after_no_loop;
        self.depths.dead -= after_dead;
        self.depths.off_loop_thread = saved_off_loop;
    }

    fn push_unique_param_guard(&mut self, guard: async_doctor_core::ParamGuard) {
        if !self.locals.active_param_guards.contains(&guard) {
            self.locals.active_param_guards.push(guard);
        }
    }

    /// Record inverted parameter guards after `if <exact-param-test>: return/raise/...`
    /// (and contiguous `elif` branches that also always exit).
    fn push_early_exit_param_guards(&mut self, if_stmt: &ast::StmtIf) {
        if !body_always_exits(&if_stmt.body) {
            return;
        }
        if !self.is_dead_branch_test(&if_stmt.test) {
            let (guards, exact) = self.active_param_guards_from_test(&if_stmt.test);
            if exact && guards.len() == 1 {
                self.push_unique_param_guard(guards[0].inverted());
            }
        }
        for clause in &if_stmt.elif_else_clauses {
            let Some(test) = &clause.test else {
                break;
            };
            if !body_always_exits(&clause.body) {
                break;
            }
            if !self.is_dead_branch_test(test) {
                let (guards, exact) = self.active_param_guards_from_test(test);
                if exact && guards.len() == 1 {
                    self.push_unique_param_guard(guards[0].inverted());
                }
            }
        }
    }

    /// Extract parameter guards from `test`, excluding parameters whose static
    /// type is a concrete non-optional data/collection payload (`list`, `dict`,
    /// `set`, `tuple`, `str`, `bytes`, `Sequence`, `Mapping`, ...).
    ///
    /// Guards like `if not lines: return` on `lines: list[str]` are defensive
    /// empty-input checks, not boolean/optional mode toggles; `LiteralArg` can
    /// never prune them as `False`/`None`, so recording a `ParamGuard` only
    /// demotes real blocking findings into conditional candidates.
    fn active_param_guards_from_test(
        &self,
        test: &Expr,
    ) -> (Vec<async_doctor_core::ParamGuard>, bool) {
        let (mut guards, exact) = param_guards_from_test(test, &self.locals.param_names);
        if guards.is_empty() {
            return (guards, false);
        }
        let orig_len = guards.len();
        guards.retain(|g| self.is_flag_parameter(test, g.index));
        let is_exact = exact && orig_len == 1 && guards.len() == 1;
        (guards, is_exact)
    }

    fn is_flag_parameter(&self, test: &Expr, param_index: u32) -> bool {
        let Some(name) = self.locals.param_names.get(param_index as usize) else {
            return false;
        };
        let Some(name_expr) = find_param_name_expr_in_test(test, name) else {
            return false;
        };
        // A local rebind supersedes both caller literals and omitted defaults.
        if self.call_arg_literal(name_expr).is_none() {
            return false;
        }
        let Some(ty) = self.inferred_type_cached(name_expr) else {
            return true;
        };
        let env = self.model.program_environment();
        !self.type_is_non_flag_data(ty, &env)
    }

    fn type_is_non_flag_data(
        &self,
        ty: ty_python_semantic::types::Type<'db>,
        env: &ty_python_semantic::ProgramEnvironment<'db>,
    ) -> bool {
        if let Some(union) = ty.as_union() {
            let mut saw_live = false;
            for elem in union.elements(self.model.db()).iter() {
                if matches!(elem, ty_python_semantic::types::Type::Never) {
                    continue;
                }
                saw_live = true;
                if !self.type_is_non_flag_data(*elem, env) {
                    return false;
                }
            }
            return saw_live;
        }
        if ty.is_none(self.model.db()) {
            return false;
        }
        let Some(q) = self.type_to_instance_qualname(ty, env) else {
            return false;
        };
        matches!(
            q.as_str(),
            "builtins.list"
                | "builtins.tuple"
                | "builtins.set"
                | "builtins.frozenset"
                | "builtins.dict"
                | "builtins.str"
                | "builtins.bytes"
                | "builtins.bytearray"
                | "builtins.memoryview"
                | "collections.deque"
                | "collections.abc.Sequence"
                | "collections.abc.MutableSequence"
                | "collections.abc.Mapping"
                | "collections.abc.MutableMapping"
                | "collections.abc.Set"
                | "collections.abc.MutableSet"
                | "collections.abc.Collection"
                | "collections.abc.Iterable"
                | "collections.abc.Sized"
                | "typing.List"
                | "typing.Tuple"
                | "typing.Set"
                | "typing.FrozenSet"
                | "typing.Dict"
                | "typing.Sequence"
                | "typing.MutableSequence"
                | "typing.Mapping"
                | "typing.MutableMapping"
                | "typing.AbstractSet"
                | "typing.MutableSet"
                | "typing.Collection"
                | "typing.Iterable"
                | "typing.Sized"
        )
    }

    fn classify_early_exit(
        &self,
        if_stmt: &ast::StmtIf,
        previous: Option<&Stmt>,
        rest: &[Stmt],
    ) -> Option<EarlyExitKind> {
        if !body_always_exits(&if_stmt.body) {
            return None;
        }
        // Skip complex elif chains for cheap classification — still mark conditional.
        let has_elif = if_stmt.elif_else_clauses.iter().any(|c| c.test.is_some());
        if self.is_dead_branch_test(&if_stmt.test) {
            // `if False: return` — does not constrain subsequent code.
            return None;
        }
        if self.is_always_truthy(&if_stmt.test) {
            // No live else that continues: rest is unreachable.
            let else_continues = if_stmt
                .elif_else_clauses
                .iter()
                .any(|c| c.test.is_none() && !body_always_exits(&c.body) && !c.body.is_empty());
            if else_continues {
                return Some(EarlyExitKind::Conditional {
                    cache_miss: false,
                    no_running_loop: false,
                });
            }
            return Some(EarlyExitKind::UnreachableRest);
        }
        // `if loop is not None: return …` / `if loop.is_running(): return …`
        // → subsequent statements only run with no running event loop.
        let no_running_loop = self.is_running_loop_present_test_ctx(&if_stmt.test);
        if has_elif {
            return Some(EarlyExitKind::Conditional {
                cache_miss: false,
                no_running_loop,
            });
        }
        // Loop-state early returns must not be mis-tagged as cache-miss
        // (`is_cache_hit_test` also matches `x is not None`).
        let cache_miss = !no_running_loop
            && cache_hit_storage_operand(&if_stmt.test).is_some_and(|s| {
                self.is_cache_storage_expr(s, &if_stmt.test, rest)
                    || self.returns_cached_lookup(s, if_stmt, previous, rest)
            });
        Some(EarlyExitKind::Conditional {
            cache_miss,
            no_running_loop,
        })
    }

    /// A local can hold a cache hit. Require the preceding lookup, return of
    /// that value, and a matching write, possibly guarded by request success.
    fn returns_cached_lookup(
        &self,
        storage: &Expr,
        branch: &ast::StmtIf,
        previous: Option<&Stmt>,
        rest: &[Stmt],
    ) -> bool {
        let (Expr::Name(local), Some(Stmt::Assign(assign)), [Stmt::Return(ret)]) =
            (storage, previous, branch.body.as_slice())
        else {
            return false;
        };
        if !matches!(branch.test.as_ref(), Expr::Compare(cmp) if cmp.ops[0] == ast::CmpOp::IsNot)
            || !matches!(assign.targets.as_slice(), [Expr::Name(n)] if n.id == local.id)
            || !matches!(ret.value.as_deref(), Some(Expr::Name(n)) if n.id == local.id)
        {
            return false;
        }
        fn slot<'a>(expr: &'a Expr, method: &str) -> Option<(&'a str, &'a Expr)> {
            let call = expr.as_call_expr()?;
            let attr = call.func.as_attribute_expr()?;
            if attr.attr.as_str() != method {
                return None;
            }
            let store = attr.value.as_name_expr()?.id.as_str();
            let key = call.arguments.find_argument("key", 0)?.value();
            Some((store, key))
        }
        let Some((store, key)) = slot(&assign.value, "get_cache") else {
            return false;
        };
        if store == local.id.as_str() {
            return false;
        }
        let mut names = vec![store.to_owned()];
        match key {
            Expr::Name(n) if n.id != local.id => names.push(n.id.to_string()),
            Expr::StringLiteral(_) => {}
            _ => return false,
        }
        if super::visit::compute_unmodified_params(&names, rest).len() != names.len() {
            return false;
        }
        let is_fill = |stmt: &Stmt| {
            stmt.as_expr_stmt()
                .and_then(|e| slot(&e.value, "set_cache"))
                .is_some_and(|(target, k)| {
                    target == store && ComparableExpr::from(k) == ComparableExpr::from(key)
                })
        };
        let before_exit = |s: &&Stmt| !matches!(s, Stmt::Return(_) | Stmt::Raise(_));
        rest.iter().take_while(before_exit).any(|stmt| match stmt {
            Stmt::If(i) if !self.is_dead_branch_test(&i.test) => {
                i.body.iter().take_while(before_exit).any(is_fill)
            }
            _ => is_fill(stmt),
        })
    }

    fn is_cache_miss_test_ctx(&self, test: &Expr, body: &[Stmt]) -> bool {
        cache_miss_storage_operand(test).is_some_and(|s| self.is_cache_storage_expr(s, test, body))
    }

    /// Request fields and dictionary lookups alone don't establish persistent
    /// storage. Require a fill of the tested slot on the miss path, or a
    /// lookup in a module/global/nonlocal binding.
    fn is_cache_storage_expr(&self, storage: &Expr, test: &Expr, body: &[Stmt]) -> bool {
        let root = match storage {
            Expr::Subscript(s) => &*s.value,
            _ => storage,
        };
        if let Expr::Name(name_expr) = root {
            let name = name_expr.id.as_str();
            if !self.locals.param_names.iter().any(|p| p == name) {
                if self.locals.nonlocal_or_global_names.contains(name) {
                    return true;
                }
                let resolved = definitions_for_name(
                    self.model,
                    name,
                    name_expr.into(),
                    ImportAliasResolution::ResolveAliases,
                );
                if !resolved.is_empty()
                    && resolved.iter().all(|r| {
                        r.definition()
                            .is_some_and(|def| def.file_scope(self.model.db()).is_global())
                    })
                {
                    return true;
                }
            }
        }
        if matches!(storage, Expr::Name(_)) {
            return false;
        }
        let fills_slot = |target: &Expr| {
            if let Expr::Compare(cmp) = test
                && matches!(cmp.ops[0], ast::CmpOp::In | ast::CmpOp::NotIn)
            {
                matches!(target, Expr::Subscript(s) if ComparableExpr::from(&s.value) == ComparableExpr::from(storage)
                    && ComparableExpr::from(&s.slice) == ComparableExpr::from(&cmp.operands[0]))
            } else {
                ComparableExpr::from(target) == ComparableExpr::from(storage)
            }
        };
        body.iter()
            .take_while(|stmt| !matches!(stmt, Stmt::Return(_) | Stmt::Raise(_)))
            .any(|stmt| match stmt {
                Stmt::Assign(a) => a.targets.iter().any(fills_slot),
                Stmt::AnnAssign(a) => a.value.is_some() && fills_slot(&a.target),
                _ => false,
            })
    }

    /// Confirm `name` binds to a once-assigned module-level constant via ty.
    /// Returns `None` when unsure (local/param/global/import/other file).
    pub(crate) fn binds_to_module_const(&self, name_expr: &ast::ExprName) -> Option<ModuleConst> {
        let name = name_expr.id.as_str();
        let expected = *self.index.module_constants.get(name)?;
        if self.locals.param_names.iter().any(|p| p == name) {
            return None;
        }
        let resolved = definitions_for_name(
            self.model,
            name,
            name_expr.into(),
            ImportAliasResolution::ResolveAliases,
        );
        if resolved.is_empty() {
            return None;
        }
        for r in &resolved {
            let def = r.definition()?;
            if !def.file_scope(self.model.db()).is_global() {
                return None;
            }
            match def.kind(self.model.db()) {
                DefinitionKind::Assignment(_) | DefinitionKind::AnnotatedAssignment(_) => {}
                _ => return None,
            }
            if def.file(self.model.db()) != self.ctx.file {
                return None;
            }
        }
        Some(expected)
    }

    pub(crate) fn is_dead_branch_test(&self, test: &Expr) -> bool {
        match test {
            Expr::BooleanLiteral(b) => !b.value,
            Expr::Name(n) if n.id.as_str() == "TYPE_CHECKING" => true,
            Expr::Name(n) => matches!(
                self.binds_to_module_const(n),
                Some(ModuleConst::False | ModuleConst::Empty)
            ),
            Expr::Attribute(a) if a.attr.as_str() == "TYPE_CHECKING" => true,
            Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::Not) => {
                self.is_always_truthy(&u.operand)
            }
            Expr::BoolOp(b) => match b.op {
                ast::BoolOp::And => b.values.iter().any(|v| self.is_dead_branch_test(v)),
                ast::BoolOp::Or => b.values.iter().all(|v| self.is_dead_branch_test(v)),
            },
            _ => false,
        }
    }

    pub(crate) fn is_always_truthy(&self, test: &Expr) -> bool {
        match test {
            Expr::BooleanLiteral(b) => b.value,
            Expr::Name(n) => matches!(self.binds_to_module_const(n), Some(ModuleConst::True)),
            Expr::BoolOp(b) => match b.op {
                ast::BoolOp::And => b.values.iter().all(|v| self.is_always_truthy(v)),
                ast::BoolOp::Or => b.values.iter().any(|v| self.is_always_truthy(v)),
            },
            Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::Not) => {
                self.is_dead_branch_test(&u.operand)
            }
            _ => false,
        }
    }

    pub(super) fn evaluated_operands<'b>(&self, op: &'b ast::ExprBoolOp) -> &'b [Expr] {
        let stop = op.values.iter().position(|v| match op.op {
            ast::BoolOp::And => self.is_dead_branch_test(v),
            ast::BoolOp::Or => self.is_always_truthy(v),
        });
        &op.values[..stop.map_or(op.values.len(), |i| i + 1)]
    }

    pub(crate) fn visit_if(&mut self, if_stmt: &'a ast::StmtIf) {
        let pre_local_guards = self.local_guards();
        let mut live_fallthrough_guards: Vec<super::LocalGuards> = Vec::new();
        let mut live_future_proofs = Vec::new();
        let mut has_else = false;

        let dead = self.is_dead_branch_test(&if_stmt.test);
        let always = self.is_always_truthy(&if_stmt.test);
        let cache_miss = !dead && self.is_cache_miss_test_ctx(&if_stmt.test, &if_stmt.body);
        let no_loop = !dead
            && (self.is_no_running_loop_test_ctx(&if_stmt.test)
                || self.is_idle_loop_local_guard(&if_stmt.test));
        let off_loop = !dead && is_off_loop_thread_test(&if_stmt.test);
        let on_loop_thread = !dead && is_on_loop_thread_test(&if_stmt.test);
        let mut saw_running_loop_test = !dead && self.is_running_loop_test_ctx(&if_stmt.test);
        let mut saw_on_loop_thread_test = on_loop_thread;
        let done_names = if dead {
            HashSet::new()
        } else {
            self.futures_proven_done_in_test(&if_stmt.test, true)
        };
        let (if_guards, if_exact) = if dead {
            (Vec::new(), false)
        } else {
            self.active_param_guards_from_test(&if_stmt.test)
        };

        // Even a provably false test can evaluate a prefix with side effects.
        self.maybe_record_unawaited_coroutine_in_bool_test(&if_stmt.test);
        self.visit_expr(&if_stmt.test);
        if dead {
            self.depths.dead += 1;
        }
        let after_test_proofs = self.locals.future_done_receivers.clone();
        let mut remaining_future_proofs = after_test_proofs.clone();
        remaining_future_proofs.extend(self.futures_proven_done_in_test(&if_stmt.test, false));
        self.locals.future_done_receivers.extend(done_names);
        if !dead {
            self.depths.branch += 1;
            if cache_miss {
                self.depths.cache_miss += 1;
            }
            if no_loop {
                self.depths.no_running_loop += 1;
            }
            if off_loop {
                self.depths.off_loop_thread += 1;
            }
        }
        let saved_guard_len = self.locals.active_param_guards.len();
        for g in &if_guards {
            self.push_unique_param_guard(*g);
        }
        let pushed_narrow = if !dead {
            self.push_narrowing(&if_stmt.test)
        } else {
            None
        };
        self.visit_body_seq(&if_stmt.body);
        self.pop_narrowing(pushed_narrow);
        self.locals.active_param_guards.truncate(saved_guard_len);
        let mut negated_prior: Vec<async_doctor_core::ParamGuard> = Vec::new();
        if !dead && if_exact && if_guards.len() == 1 {
            negated_prior.push(if_guards[0].inverted());
        }
        if !dead {
            if off_loop {
                self.depths.off_loop_thread -= 1;
            }
            if no_loop {
                self.depths.no_running_loop -= 1;
            }
            if cache_miss {
                self.depths.cache_miss -= 1;
            }
            self.depths.branch -= 1;
        }
        if dead {
            self.depths.dead -= 1;
        } else if !body_always_exits(&if_stmt.body) {
            live_future_proofs.push(self.locals.future_done_receivers.clone());
            live_fallthrough_guards.push(self.local_guards());
        }

        let mut taken = always;
        for clause in &if_stmt.elif_else_clauses {
            self.locals
                .future_done_receivers
                .clone_from(&remaining_future_proofs);
            self.restore_local_guards(pre_local_guards.clone());
            let is_else = clause.test.is_none();
            if is_else {
                has_else = true;
            }
            let elif_dead = taken
                || clause
                    .test
                    .as_ref()
                    .is_some_and(|t| self.is_dead_branch_test(t));
            let elif_cache = clause
                .test
                .as_ref()
                .is_some_and(|t| !elif_dead && self.is_cache_miss_test_ctx(t, &clause.body));
            let elif_no_loop = if elif_dead {
                false
            } else if is_else {
                // `else` after a positive `loop.is_running()` / helper test means
                // no running loop. Do *not* treat else of bare `loop is None` as
                // a no-loop guard (that branch still has a loop).
                saw_running_loop_test
            } else if let Some(t) = clause.test.as_ref() {
                if self.is_running_loop_test_ctx(t) {
                    saw_running_loop_test = true;
                }
                self.is_no_running_loop_test_ctx(t) || self.is_idle_loop_local_guard(t)
            } else {
                false
            };
            let elif_off_loop = if elif_dead {
                false
            } else if is_else {
                // else of `current_thread() is main_thread()` → off-loop body.
                saw_on_loop_thread_test
            } else if let Some(t) = clause.test.as_ref() {
                if is_on_loop_thread_test(t) {
                    saw_on_loop_thread_test = true;
                }
                is_off_loop_thread_test(t)
            } else {
                false
            };
            let elif_done = if elif_dead {
                HashSet::new()
            } else {
                clause
                    .test
                    .as_ref()
                    .map(|t| self.futures_proven_done_in_test(t, true))
                    .unwrap_or_default()
            };
            let (elif_guards, elif_exact) = match clause.test.as_ref() {
                Some(t) if !elif_dead => self.active_param_guards_from_test(t),
                _ => (Vec::new(), false),
            };
            if !taken && let Some(test) = &clause.test {
                taken = self.is_always_truthy(test);
                self.maybe_record_unawaited_coroutine_in_bool_test(test);
                self.visit_expr(test);
                remaining_future_proofs = self.locals.future_done_receivers.clone();
                remaining_future_proofs.extend(self.futures_proven_done_in_test(test, false));
            }
            if elif_dead {
                self.depths.dead += 1;
            }
            self.locals.future_done_receivers.extend(elif_done);
            // else / elif always counts as a branch when live — never unconditional.
            if !elif_dead {
                self.depths.branch += 1;
                if elif_cache {
                    self.depths.cache_miss += 1;
                }
                if elif_no_loop {
                    self.depths.no_running_loop += 1;
                }
                if elif_off_loop {
                    self.depths.off_loop_thread += 1;
                }
            }
            let clause_guard_len = self.locals.active_param_guards.len();
            if !elif_dead {
                for g in &negated_prior {
                    self.push_unique_param_guard(*g);
                }
                for g in &elif_guards {
                    self.push_unique_param_guard(*g);
                }
            }
            let pushed_narrow = if !elif_dead {
                clause.test.as_ref().and_then(|t| self.push_narrowing(t))
            } else {
                None
            };
            self.visit_body_seq(&clause.body);
            self.pop_narrowing(pushed_narrow);
            self.locals.active_param_guards.truncate(clause_guard_len);
            if !elif_dead && elif_exact && elif_guards.len() == 1 {
                negated_prior.push(elif_guards[0].inverted());
            }
            if !elif_dead {
                if elif_off_loop {
                    self.depths.off_loop_thread -= 1;
                }
                if elif_no_loop {
                    self.depths.no_running_loop -= 1;
                }
                if elif_cache {
                    self.depths.cache_miss -= 1;
                }
                self.depths.branch -= 1;
            }
            if elif_dead {
                self.depths.dead -= 1;
            } else if !body_always_exits(&clause.body) {
                live_future_proofs.push(self.locals.future_done_receivers.clone());
                live_fallthrough_guards.push(self.local_guards());
            }
        }

        if !has_else && !always {
            live_future_proofs.push(remaining_future_proofs);
            live_fallthrough_guards.push(pre_local_guards.clone());
        }
        self.locals.future_done_receivers = if let Some(mut proven) = live_future_proofs.pop() {
            for branch in live_future_proofs {
                proven.retain(|path| branch.contains(path));
            }
            proven
        } else {
            after_test_proofs
        };
        if let Some(mut merged) = live_fallthrough_guards.pop() {
            for other in &live_fallthrough_guards {
                merged.intersect(other);
            }
            self.restore_local_guards(merged);
        } else {
            self.restore_local_guards(pre_local_guards);
        }
    }

    /// Apply one cheap narrowing for the duration of a branch body, returning
    /// the shadowed previous fact (if any) so `pop_narrowing` restores it.
    fn push_narrowing(
        &mut self,
        test: &Expr,
    ) -> Option<(String, Option<crate::extract::helpers::NarrowFact>)> {
        let (name, mut fact) = narrow_from_test(test)?;
        // Don't overwrite a tighter isinstance with NotNone.
        if matches!(
            (&fact, self.locals.narrowed_locals.get(&name)),
            (
                crate::extract::helpers::NarrowFact::NotNone,
                Some(crate::extract::helpers::NarrowFact::IsInstance(_))
            )
        ) {
            return None;
        }
        // Resolve `isinstance(x, Redis)` / `isinstance(x, redis.Redis)` to a
        // stable instance qualname when ty can name the class.
        if let crate::extract::helpers::NarrowFact::IsInstance(_) = &fact
            && let Expr::Call(call) = test
            && let Some(type_expr) = call.arguments.args.get(1)
            && let Some(q) = self
                .type_instance_qualname(type_expr)
                .or_else(|| self.external_qualname(type_expr))
        {
            fact = crate::extract::helpers::NarrowFact::IsInstance(q);
        }
        let prev = self.locals.narrowed_locals.insert(name.clone(), fact);
        self.invalidate_ext_qual_cache();
        Some((name, prev))
    }

    fn pop_narrowing(
        &mut self,
        pushed: Option<(String, Option<crate::extract::helpers::NarrowFact>)>,
    ) {
        if let Some((key, prev)) = pushed {
            match prev {
                Some(old) => {
                    self.locals.narrowed_locals.insert(key, old);
                }
                None => {
                    self.locals.narrowed_locals.remove(&key);
                }
            }
            self.invalidate_ext_qual_cache();
        }
    }
}

fn find_param_name_expr_in_test<'a>(test: &'a Expr, target: &str) -> Option<&'a Expr> {
    match test {
        Expr::Name(n) if n.id.as_str() == target => Some(test),
        Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::Not) => {
            find_param_name_expr_in_test(&u.operand, target)
        }
        Expr::BoolOp(b) if matches!(b.op, ast::BoolOp::And) => b
            .values
            .iter()
            .find_map(|v| find_param_name_expr_in_test(v, target)),
        _ => None,
    }
}
