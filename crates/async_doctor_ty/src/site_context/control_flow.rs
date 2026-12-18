//! Single-file AST local control-flow extraction for `async-doctor why --context`.

use async_doctor_core::{
    EnclosingLoop, EnclosingLoopKind, LineCall, LocalControlFlow, LoopEvaluation,
};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_source_file::LineIndex;
use ruff_text_size::{Ranged, TextRange};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenParent {
    Other,
    LazyBind,
    EagerConsume,
}

pub(super) fn extract_local_control_flow(
    source: &str,
    index: &LineIndex,
    module: &ast::ModModule,
    line: u32,
    calls_at_line: &[LineCall],
) -> (LocalControlFlow, Vec<LineCall>) {
    let mut walker = LocalFlowWalker {
        source,
        index,
        target_line: line,
        calls_at_line,
        loops: Vec::new(),
        extra_calls: Vec::new(),
        inside_lambda: false,
        in_generator_exp: false,
        inside_generator: false,
        line_has_await: false,
    };
    walker.walk_suite(&module.body);
    let in_sync_no_yield_loop = !walker.inside_lambda
        && walker
            .loops
            .iter()
            .any(|l| !l.has_suspension_point && l.evaluation != LoopEvaluation::Lazy);
    (
        LocalControlFlow {
            loops: walker.loops,
            inside_lambda: walker.inside_lambda,
            inside_generator: walker.inside_generator,
            in_sync_no_yield_loop,
            line_has_await: walker.line_has_await,
        },
        walker.extra_calls,
    )
}

struct LocalFlowWalker<'a> {
    source: &'a str,
    index: &'a LineIndex,
    target_line: u32,
    calls_at_line: &'a [LineCall],
    loops: Vec<EnclosingLoop>,
    extra_calls: Vec<LineCall>,
    inside_lambda: bool,
    in_generator_exp: bool,
    inside_generator: bool,
    line_has_await: bool,
}

impl<'a> LocalFlowWalker<'a> {
    fn line_span(&self, range: TextRange) -> (u32, u32) {
        let start = self.index.line_index(range.start()).get() as u32;
        let end = self.index.line_index(range.end()).get() as u32;
        (start, end.max(start))
    }

    fn covers_target(&self, range: TextRange) -> bool {
        let (start, end) = self.line_span(range);
        self.target_line >= start && self.target_line <= end
    }

    fn snippet(&self, range: TextRange) -> String {
        let start = usize::from(range.start());
        let end = usize::from(range.end()).min(self.source.len());
        let raw = self.source.get(start..end).unwrap_or("").trim();
        collapse_snippet(raw, 64)
    }

    fn walk_suite(&mut self, suite: &[Stmt]) {
        for stmt in suite {
            if self.covers_target(stmt.range()) {
                self.walk_stmt(stmt);
            }
        }
    }

    fn walk_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::FunctionDef(func) => {
                let in_decorator = func
                    .decorator_list
                    .iter()
                    .any(|d| self.covers_target(d.range()));
                if in_decorator {
                    for d in &func.decorator_list {
                        if self.covers_target(d.range()) {
                            self.walk_expr(&d.expression, GenParent::Other);
                        }
                    }
                    return;
                }
                self.loops.clear();
                self.inside_lambda = false;
                self.inside_generator = crate::extract::body_has_yield(&func.body);
                self.walk_suite(&func.body);
            }
            Stmt::ClassDef(class) => {
                for d in &class.decorator_list {
                    if self.covers_target(d.range()) {
                        self.walk_expr(&d.expression, GenParent::Other);
                    }
                }
                self.walk_suite(&class.body);
            }
            Stmt::For(f) => {
                let in_orelse = f.orelse.iter().any(|s| self.covers_target(s.range()));
                let in_body = f.body.iter().any(|s| self.covers_target(s.range()));
                if in_orelse && !in_body {
                    self.walk_suite(&f.orelse);
                    return;
                }
                let (start, end) = self.line_span(f.range());
                let iter_parent = if f.is_async {
                    GenParent::Other
                } else {
                    GenParent::EagerConsume
                };
                if self.covers_target(f.iter.range()) && !in_body && start != end {
                    let (_, iter_end) = self.line_span(f.iter.range());
                    let body_start = f
                        .body
                        .first()
                        .map(|s| self.line_span(s.range()).0)
                        .unwrap_or(end);
                    if self.target_line <= iter_end && self.target_line < body_start {
                        self.walk_expr(&f.iter, iter_parent);
                        return;
                    }
                }
                let has_suspension_point = f.is_async || body_has_suspension_point(&f.body);
                self.loops.push(EnclosingLoop {
                    kind: if f.is_async {
                        EnclosingLoopKind::AsyncFor
                    } else {
                        EnclosingLoopKind::For
                    },
                    line: start,
                    end_line: end,
                    iterable: Some(self.snippet(f.iter.range())),
                    has_suspension_point,
                    evaluation: LoopEvaluation::Eager,
                });
                if self.covers_target(f.iter.range()) {
                    self.walk_expr(&f.iter, iter_parent);
                }
                self.walk_suite(&f.body);
            }
            Stmt::While(w) => {
                let in_orelse = w.orelse.iter().any(|s| self.covers_target(s.range()));
                let in_body = w.body.iter().any(|s| self.covers_target(s.range()));
                if in_orelse && !in_body {
                    self.walk_suite(&w.orelse);
                    return;
                }
                let (start, end) = self.line_span(w.range());
                let has_suspension_point =
                    expr_has_suspension_point(&w.test) || body_has_suspension_point(&w.body);
                self.loops.push(EnclosingLoop {
                    kind: EnclosingLoopKind::While,
                    line: start,
                    end_line: end,
                    iterable: None,
                    has_suspension_point,
                    evaluation: LoopEvaluation::Eager,
                });
                if self.covers_target(w.test.range()) {
                    self.walk_expr(&w.test, GenParent::Other);
                }
                self.walk_suite(&w.body);
            }
            Stmt::With(w) => {
                for item in &w.items {
                    if self.covers_target(item.context_expr.range()) {
                        self.walk_expr(&item.context_expr, GenParent::Other);
                    }
                }
                self.walk_suite(&w.body);
            }
            Stmt::If(if_stmt) => {
                if self.covers_target(if_stmt.test.range()) {
                    self.walk_expr(&if_stmt.test, GenParent::Other);
                }
                self.walk_suite(&if_stmt.body);
                for clause in &if_stmt.elif_else_clauses {
                    if self.covers_target(clause.range()) {
                        if let Some(test) = &clause.test
                            && self.covers_target(test.range())
                        {
                            self.walk_expr(test, GenParent::Other);
                        }
                        self.walk_suite(&clause.body);
                    }
                }
            }
            Stmt::Try(t) => {
                self.walk_suite(&t.body);
                for h in &t.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    if self.covers_target(eh.range()) {
                        self.walk_suite(&eh.body);
                    }
                }
                self.walk_suite(&t.orelse);
                self.walk_suite(&t.finalbody);
            }
            Stmt::Match(m) => {
                if self.covers_target(m.subject.range()) {
                    self.walk_expr(&m.subject, GenParent::Other);
                }
                for case in &m.cases {
                    if let Some(guard) = &case.guard
                        && self.covers_target(guard.range())
                    {
                        self.walk_expr(guard, GenParent::Other);
                    }
                    self.walk_suite(&case.body);
                }
            }
            Stmt::Return(r) => {
                if let Some(val) = &r.value
                    && self.covers_target(val.range())
                {
                    self.walk_expr(val, GenParent::LazyBind);
                }
            }
            Stmt::Assign(a) => {
                if self.covers_target(a.value.range()) {
                    self.walk_expr(&a.value, GenParent::LazyBind);
                }
            }
            Stmt::AnnAssign(a) => {
                if let Some(val) = &a.value
                    && self.covers_target(val.range())
                {
                    self.walk_expr(val, GenParent::LazyBind);
                }
            }
            Stmt::AugAssign(a) => {
                if self.covers_target(a.value.range()) {
                    self.walk_expr(&a.value, GenParent::Other);
                }
            }
            Stmt::Expr(e) => {
                if self.covers_target(e.value.range()) {
                    self.walk_expr(&e.value, GenParent::Other);
                }
            }
            Stmt::Assert(a) => {
                if self.covers_target(a.test.range()) {
                    self.walk_expr(&a.test, GenParent::Other);
                }
                if let Some(msg) = &a.msg
                    && self.covers_target(msg.range())
                {
                    self.walk_expr(msg, GenParent::Other);
                }
            }
            Stmt::Raise(r) => {
                if let Some(exc) = &r.exc
                    && self.covers_target(exc.range())
                {
                    self.walk_expr(exc, GenParent::Other);
                }
                if let Some(cause) = &r.cause
                    && self.covers_target(cause.range())
                {
                    self.walk_expr(cause, GenParent::Other);
                }
            }
            _ => {}
        }
    }

    fn walk_expr(&mut self, expr: &Expr, parent: GenParent) {
        if !self.covers_target(expr.range()) {
            return;
        }
        match expr {
            Expr::Await(aw) => {
                self.line_has_await = true;
                if let Expr::Call(call) = aw.value.as_ref() {
                    self.record_untraced_deferred_call(call, true);
                }
                self.walk_expr(&aw.value, GenParent::Other);
            }
            Expr::Lambda(lam) => {
                self.inside_lambda = true;
                self.walk_expr(&lam.body, GenParent::Other);
            }
            Expr::Yield(y) => {
                if let Some(val) = &y.value {
                    self.walk_expr(val, GenParent::LazyBind);
                }
            }
            Expr::YieldFrom(yf) => self.walk_expr(&yf.value, GenParent::EagerConsume),
            Expr::Call(call) => {
                self.record_untraced_deferred_call(call, false);
                self.walk_expr(&call.func, GenParent::Other);
                let arg_parent = if self.call_eagerly_consumes_generator(call) {
                    GenParent::EagerConsume
                } else {
                    GenParent::Other
                };
                for (i, arg) in call.arguments.args.iter().enumerate() {
                    let p = if i == 0 { arg_parent } else { GenParent::Other };
                    self.walk_expr(arg, p);
                }
                for kw in &call.arguments.keywords {
                    self.walk_expr(&kw.value, GenParent::Other);
                }
            }
            Expr::ListComp(c) => self.walk_comp(
                EnclosingLoopKind::ListComp,
                c.range(),
                &c.generators,
                Some(&c.elt),
                None,
                LoopEvaluation::Eager,
            ),
            Expr::SetComp(c) => self.walk_comp(
                EnclosingLoopKind::SetComp,
                c.range(),
                &c.generators,
                Some(&c.elt),
                None,
                LoopEvaluation::Eager,
            ),
            Expr::DictComp(c) => self.walk_comp(
                EnclosingLoopKind::DictComp,
                c.range(),
                &c.generators,
                c.key.as_deref(),
                Some(&c.value),
                LoopEvaluation::Eager,
            ),
            Expr::Generator(c) => {
                let eval = match parent {
                    GenParent::EagerConsume => LoopEvaluation::Eager,
                    GenParent::LazyBind => LoopEvaluation::Lazy,
                    GenParent::Other => LoopEvaluation::Unknown,
                };
                let prev = self.in_generator_exp;
                self.in_generator_exp = true;
                self.walk_comp(
                    EnclosingLoopKind::GeneratorExp,
                    c.range(),
                    &c.generators,
                    Some(&c.elt),
                    None,
                    eval,
                );
                self.in_generator_exp = prev;
            }
            Expr::BoolOp(b) => {
                for v in &b.values {
                    self.walk_expr(v, GenParent::Other);
                }
            }
            Expr::BinOp(b) => {
                self.walk_expr(&b.left, GenParent::Other);
                self.walk_expr(&b.right, GenParent::Other);
            }
            Expr::UnaryOp(u) => self.walk_expr(&u.operand, GenParent::Other),
            Expr::If(i) => {
                self.walk_expr(&i.test, GenParent::Other);
                self.walk_expr(&i.body, GenParent::Other);
                self.walk_expr(&i.orelse, GenParent::Other);
            }
            Expr::Compare(c) => {
                for op in &c.operands {
                    self.walk_expr(op, GenParent::Other);
                }
            }
            Expr::Named(n) => self.walk_expr(&n.value, GenParent::LazyBind),
            Expr::Attribute(a) => self.walk_expr(&a.value, GenParent::Other),
            Expr::Subscript(s) => {
                self.walk_expr(&s.value, GenParent::Other);
                self.walk_expr(&s.slice, GenParent::Other);
            }
            Expr::Starred(s) => self.walk_expr(&s.value, GenParent::EagerConsume),
            Expr::List(l) => {
                for e in &l.elts {
                    self.walk_expr(e, GenParent::Other);
                }
            }
            Expr::Tuple(t) => {
                for e in &t.elts {
                    self.walk_expr(e, GenParent::Other);
                }
            }
            Expr::Set(s) => {
                for e in &s.elts {
                    self.walk_expr(e, GenParent::Other);
                }
            }
            Expr::Dict(d) => {
                for item in &d.items {
                    if let Some(k) = &item.key {
                        self.walk_expr(k, GenParent::Other);
                    }
                    self.walk_expr(&item.value, GenParent::Other);
                }
            }
            Expr::FString(f) => {
                for part in &f.value {
                    if let ast::FStringPartRef::FString(fs) = part {
                        for elem in &fs.elements {
                            if let ast::InterpolatedStringElement::Interpolation(interp) = elem {
                                self.walk_expr(&interp.expression, GenParent::Other);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn walk_comp(
        &mut self,
        kind: EnclosingLoopKind,
        comp_range: TextRange,
        generators: &[ast::Comprehension],
        elt_or_key: Option<&Expr>,
        dict_val: Option<&Expr>,
        evaluation: LoopEvaluation,
    ) {
        let (comp_start, comp_end) = self.line_span(comp_range);
        let elt_covers = elt_or_key.is_some_and(|e| self.covers_target(e.range()))
            || dict_val.is_some_and(|e| self.covers_target(e.range()));

        for (i, comp) in generators.iter().enumerate() {
            let later_covers = generators[i + 1..]
                .iter()
                .any(|g| self.covers_target(g.range()))
                || comp.ifs.iter().any(|c| self.covers_target(c.range()));
            if self.covers_target(comp.iter.range())
                && !elt_covers
                && !later_covers
                && comp_start != comp_end
            {
                let parent = if comp.is_async {
                    GenParent::Other
                } else {
                    GenParent::EagerConsume
                };
                self.walk_expr(&comp.iter, parent);
                return;
            }
            let (g_start, g_end) = self.line_span(comp.range());
            let tail_suspends = comp.is_async
                || generators[i + 1..].iter().any(|g| {
                    g.is_async
                        || expr_has_suspension_point(&g.iter)
                        || g.ifs.iter().any(expr_has_suspension_point)
                })
                || comp.ifs.iter().any(expr_has_suspension_point)
                || elt_or_key.is_some_and(expr_has_suspension_point)
                || dict_val.is_some_and(expr_has_suspension_point);
            self.loops.push(EnclosingLoop {
                kind,
                line: g_start,
                end_line: g_end.max(comp_end),
                iterable: Some(self.snippet(comp.iter.range())),
                has_suspension_point: tail_suspends,
                evaluation,
            });
            if self.covers_target(comp.iter.range()) {
                let parent = if comp.is_async {
                    GenParent::Other
                } else {
                    GenParent::EagerConsume
                };
                self.walk_expr(&comp.iter, parent);
            }
            for cond in &comp.ifs {
                if self.covers_target(cond.range()) {
                    self.walk_expr(cond, GenParent::Other);
                }
            }
        }
        if let Some(e) = elt_or_key {
            self.walk_expr(e, GenParent::Other);
        }
        if let Some(v) = dict_val {
            self.walk_expr(v, GenParent::Other);
        }
    }

    fn record_untraced_deferred_call(&mut self, call: &ast::ExprCall, is_awaited: bool) {
        if !self.inside_lambda && !self.in_generator_exp {
            return;
        }
        let (start, end) = self.line_span(call.range());
        if self.target_line < start || self.target_line > end {
            return;
        }
        let text = collapse_snippet(
            self.source
                .get(usize::from(call.range().start())..usize::from(call.range().end()))
                .unwrap_or("")
                .trim(),
            96,
        );
        if self
            .calls_at_line
            .iter()
            .chain(self.extra_calls.iter())
            .any(|c| c.line == start && c.text == text)
        {
            return;
        }
        let reason = if self.inside_lambda {
            "not traced in call graph (inside lambda)"
        } else {
            "not traced in call graph (inside generator expression)"
        };
        self.extra_calls.push(LineCall {
            line: start,
            end_line: (end > start).then_some(end),
            text,
            resolution: reason.to_string(),
            is_awaited,
            is_offload: false,
            is_unresolved: false,
        });
    }

    fn call_eagerly_consumes_generator(&self, call: &ast::ExprCall) -> bool {
        let (call_line, _) = self.line_span(call.range());
        let call_text = collapse_snippet(
            self.source
                .get(usize::from(call.range().start())..usize::from(call.range().end()))
                .unwrap_or("")
                .trim(),
            96,
        );
        let matching_call = self
            .calls_at_line
            .iter()
            .find(|c| c.line == call_line && c.text == call_text);
        if let Some(lc) = matching_call {
            return is_proven_eager_consumer_resolution(&lc.resolution);
        }
        if let Expr::Name(n) = call.func.as_ref() {
            return matches!(
                n.id.as_str(),
                "list"
                    | "tuple"
                    | "set"
                    | "frozenset"
                    | "dict"
                    | "sum"
                    | "any"
                    | "all"
                    | "min"
                    | "max"
                    | "sorted"
            );
        }
        false
    }
}

fn is_proven_eager_consumer_resolution(resolution: &str) -> bool {
    let Some(qual) = resolution
        .strip_prefix("typed external → `")
        .and_then(|s| s.strip_suffix('`'))
    else {
        return false;
    };
    matches!(
        qual,
        "builtins.list"
            | "builtins.tuple"
            | "builtins.set"
            | "builtins.frozenset"
            | "builtins.dict"
            | "builtins.sum"
            | "builtins.any"
            | "builtins.all"
            | "builtins.min"
            | "builtins.max"
            | "builtins.sorted"
            | "builtins.list.extend"
            | "builtins.set.update"
            | "builtins.dict.update"
            | "builtins.str.join"
            | "builtins.bytes.join"
            | "collections.deque.extend"
            | "collections.deque.extendleft"
    )
}

fn body_has_suspension_point(body: &[Stmt]) -> bool {
    let mut finder = SuspensionFinder { found: false };
    for stmt in body {
        finder.visit_stmt(stmt);
        if finder.found {
            return true;
        }
    }
    false
}

fn expr_has_suspension_point(expr: &Expr) -> bool {
    let mut finder = SuspensionFinder { found: false };
    finder.visit_expr(expr);
    finder.found
}

struct SuspensionFinder {
    found: bool,
}

impl<'a> Visitor<'a> for SuspensionFinder {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.found {
            return;
        }
        match stmt {
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
            Stmt::For(f) if f.is_async => self.found = true,
            Stmt::With(w) if w.is_async => self.found = true,
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.found {
            return;
        }
        match expr {
            Expr::Lambda(_) => {}
            Expr::Await(_) => self.found = true,
            Expr::ListComp(c) if c.generators.iter().any(|g| g.is_async) => self.found = true,
            Expr::SetComp(c) if c.generators.iter().any(|g| g.is_async) => self.found = true,
            Expr::DictComp(c) if c.generators.iter().any(|g| g.is_async) => self.found = true,
            Expr::Generator(c) if c.generators.iter().any(|g| g.is_async) => self.found = true,
            _ => walk_expr(self, expr),
        }
    }
}

fn collapse_snippet(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
        if out.chars().count() > max_chars {
            let mut truncated: String = out.chars().take(max_chars.saturating_sub(1)).collect();
            truncated.push('…');
            return truncated;
        }
    }
    out
}
