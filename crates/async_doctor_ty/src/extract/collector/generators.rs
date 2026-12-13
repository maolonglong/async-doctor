//! Deferred local generator calls, resolved through ty's reaching definitions.

use async_doctor_core::{CallKind, CalleeRef, OffloadKind};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::definition::DefinitionKind;

use super::CallCollector;
use super::async_anti_patterns::decorator_preserves_coroutine;
use crate::extract::constants::is_generator_consumer;

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(super) fn is_builtin_generator_consumer(&mut self, func: &Expr) -> bool {
        is_generator_consumer(func)
            && self.external_qualname(func).is_some_and(|q| {
                matches!(
                    q.as_str(),
                    "builtins.list"
                        | "builtins.tuple"
                        | "builtins.set"
                        | "builtins.frozenset"
                        | "builtins.sorted"
                        | "builtins.next"
                        | "builtins.sum"
                        | "builtins.any"
                        | "builtins.all"
                        | "builtins.min"
                        | "builtins.max"
                        | "builtins.dict"
                        | "builtins.str.join"
                        | "builtins.bytes.join"
                        | "builtins.bytearray.join"
                )
            })
    }

    pub(super) fn is_exhaustive_generator_consumer(&mut self, func: &Expr) -> bool {
        is_generator_consumer(func)
            && self.external_qualname(func).is_some_and(|q| {
                matches!(
                    q.as_str(),
                    "builtins.list"
                        | "builtins.tuple"
                        | "builtins.set"
                        | "builtins.frozenset"
                        | "builtins.sorted"
                )
            })
    }

    /// Do not replay creation arguments: they already ran at the assignment.
    /// Reaching definitions handle aliases, rebinding, and ambiguous branches;
    /// inline `await to_thread(sync_gen, ...)` is also followed because the
    /// offload only constructed the generator object, not its iteration steps.
    pub(super) fn consume_named_generator(&mut self, expr: &Expr, exhausts: bool) {
        if !matches!(expr, Expr::Name(_) | Expr::Await(_) | Expr::Attribute(_))
            || self.locals.current_fn.is_none()
            || self.depths.dead > 0
            || self.in_lambda
            || self.depths.off_loop_thread > 0
        {
            return;
        }
        if let Expr::Attribute(attr) = expr {
            self.consume_self_attr_generator(attr);
            return;
        }
        if let Some(source) = self.follow_generator_source(expr, expr.range(), 8, true)
            && exhausts
            && self.depths.branch == 0
            && self.depths.loop_ == 0
        {
            self.locals.exhausted_generators.insert(source);
        }
    }

    /// Resolve `self.<attr>` (e.g. `self._gen = sync_gen(...)` in `__init__`,
    /// consumed by `next(self._gen)` inside `async def __anext__`). Prove-only:
    /// every non-`None` assignment to `self.<attr>` in the enclosing class must
    /// produce a sync project generator.
    fn consume_self_attr_generator(&mut self, attr: &ast::ExprAttribute) {
        let Expr::Name(recv) = attr.value.as_ref() else {
            return;
        };
        let Some(first_param) = self.locals.param_names.first().map(String::as_str) else {
            return;
        };
        if recv.id.as_str() != first_param || !matches!(first_param, "self" | "cls") {
            return;
        }
        let Some(&class_def) = self.class_def_stack.last() else {
            return;
        };
        let attr_name = attr.attr.as_str();
        let mut rhs_exprs: Vec<&'a Expr> = Vec::new();
        for stmt in &class_def.body {
            if let ast::Stmt::FunctionDef(method) = stmt {
                collect_self_attr_assigns(&method.body, first_param, attr_name, &mut rhs_exprs);
            }
        }
        let non_none: Vec<&'a Expr> = rhs_exprs
            .into_iter()
            .filter(|e| !matches!(e, Expr::NoneLiteral(_)))
            .collect();
        if non_none.is_empty() {
            return;
        }
        // Prove-only: every non-None assignment to `self.<attr>` in this class
        // must resolve to a sync project generator before recording any edge.
        if !non_none.iter().all(|rhs| {
            self.follow_generator_source(rhs, attr.range(), 8, false)
                .is_some()
        }) {
            return;
        }
        for rhs in non_none {
            let _ = self.follow_generator_source(rhs, attr.range(), 8, true);
        }
    }

    /// Awaiting `to_thread(list, rows)` exhausts rows on the worker. A later
    /// loop-side `list(rows)` cannot execute that generator body again.
    pub(super) fn note_offloaded_generator_consumption(
        &mut self,
        call: &ast::ExprCall,
        kind: Option<OffloadKind>,
    ) {
        let Some(kind) = kind else { return };
        if self.depths.branch > 0 || self.depths.loop_ > 0 {
            return;
        }
        let args = &call.arguments.args;
        let mut index = kind.callable_arg_index();
        if args
            .get(index)
            .is_some_and(|a| self.is_context_run_callable(a))
        {
            index += 1;
        }
        if args.len() != index + 2 || !call.arguments.keywords.is_empty() {
            return;
        }
        if self.is_exhaustive_generator_consumer(&args[index])
            && let Some(source) =
                self.follow_generator_source(&args[index + 1], call.range(), 8, false)
        {
            self.locals.exhausted_generators.insert(source);
        }
    }

    fn follow_generator_source(
        &mut self,
        expr: &Expr,
        site: TextRange,
        remaining: u8,
        record_edge: bool,
    ) -> Option<TextRange> {
        if remaining == 0 {
            return None;
        }
        if let Expr::Name(name) = expr {
            if self
                .locals
                .nonlocal_or_global_names
                .contains(name.id.as_str())
            {
                return None;
            }
            let def = self.local_definition_at_use(name)?;
            let db = self.model.db();
            let parsed = parsed_module(db, def.python_file(db)).load(db);
            let value = match def.kind(db) {
                DefinitionKind::Assignment(a) if a.unpack().is_none() => a.value(&parsed),
                DefinitionKind::AnnotatedAssignment(a) => a.value(&parsed)?,
                _ => return None,
            };
            return self.follow_generator_source(value, site, remaining - 1, record_edge);
        }

        let (func, arguments, offset) = match expr {
            Expr::Call(call) => (call.func.as_ref(), &call.arguments, 0),
            Expr::Await(a) => {
                let Expr::Call(call) = a.value.as_ref() else {
                    return None;
                };
                let kind = self.is_offload_callee(&call.func)?;
                let mut index = kind.callable_arg_index();
                if self.is_context_run_callable(call.arguments.args.get(index)?) {
                    index += 1;
                }
                (call.arguments.args.get(index)?, &call.arguments, index + 1)
            }
            _ => return None,
        };
        let fid = self.resolve_project_function(func)?;
        let function = self.function(fid);
        if !function.is_generator
            || function.is_async
            || self.locals.exhausted_generators.contains(&expr.range())
        {
            return None;
        }
        // A return-changing decorator can turn a generator into a context
        // manager or an arbitrary value; never infer consumption through it.
        for def in self.resolve_callee_function_defs(func)? {
            let DefinitionKind::Function(fdef) = def.kind(self.model.db()) else {
                return None;
            };
            let parsed = parsed_module(self.model.db(), def.python_file(self.model.db()))
                .load(self.model.db());
            if !fdef
                .node(&parsed)
                .decorator_list
                .iter()
                .all(|d| decorator_preserves_coroutine(&d.expression))
            {
                return None;
            }
        }
        if record_edge {
            let caller = self.locals.current_fn?;
            let mut draft = super::CallEdgeDraft {
                positional_literals: arguments
                    .args
                    .iter()
                    .skip(offset)
                    .map(|a| self.call_arg_literal(a))
                    .collect(),
                keyword_literals: self.call_keyword_literals(&arguments.keywords),
                positional_callables: arguments
                    .args
                    .iter()
                    .skip(offset)
                    .map(|a| self.resolve_project_function(a))
                    .collect(),
                keyword_callables: arguments
                    .keywords
                    .iter()
                    .filter_map(|kw| {
                        Some((
                            kw.arg.as_ref()?.as_str().to_string(),
                            self.resolve_project_function(&kw.value)?,
                        ))
                    })
                    .collect(),
                is_bound_call: self.expr_is_bound_method_call(func, fid),
                callee_is_coroutine: Some(false),
                ..Default::default()
            };
            let param_len = self.function(fid).param_names.len();
            if param_len
                > arguments.args.len().saturating_sub(offset) + usize::from(draft.is_bound_call)
            {
                self.bind_literal_defaults_with_offset(func, arguments, offset, &mut draft);
            }
            self.push_edge(
                caller,
                CalleeRef::Project(fid),
                site,
                CallKind::GeneratorConsume,
                draft,
            );
        }
        Some(expr.range())
    }
}

fn collect_self_attr_assigns<'a>(
    stmts: &'a [ast::Stmt],
    recv_name: &str,
    attr_name: &str,
    out: &mut Vec<&'a Expr>,
) {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Assign(a) => {
                for t in &a.targets {
                    if matches!(
                        t,
                        Expr::Attribute(at)
                            if at.attr.as_str() == attr_name
                                && matches!(at.value.as_ref(), Expr::Name(n) if n.id.as_str() == recv_name)
                    ) {
                        out.push(a.value.as_ref());
                    }
                }
            }
            ast::Stmt::AnnAssign(a) => {
                if let Some(val) = a.value.as_deref()
                    && matches!(
                        a.target.as_ref(),
                        Expr::Attribute(at)
                            if at.attr.as_str() == attr_name
                                && matches!(at.value.as_ref(), Expr::Name(n) if n.id.as_str() == recv_name)
                    )
                {
                    out.push(val);
                }
            }
            ast::Stmt::If(s) => {
                collect_self_attr_assigns(&s.body, recv_name, attr_name, out);
                for c in &s.elif_else_clauses {
                    collect_self_attr_assigns(&c.body, recv_name, attr_name, out);
                }
            }
            ast::Stmt::With(s) => collect_self_attr_assigns(&s.body, recv_name, attr_name, out),
            ast::Stmt::Try(s) => {
                collect_self_attr_assigns(&s.body, recv_name, attr_name, out);
                for h in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(h) = h;
                    collect_self_attr_assigns(&h.body, recv_name, attr_name, out);
                }
                collect_self_attr_assigns(&s.orelse, recv_name, attr_name, out);
                collect_self_attr_assigns(&s.finalbody, recv_name, attr_name, out);
            }
            _ => {}
        }
    }
}
