//! A socket created and immediately configured in `__init__` can keep its
//! mode across methods only if the class never replaces or exposes it.

use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, ExprAttribute, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::scope::NodeWithScopeKind;

use super::{CallCollector, sets_nonblocking, socket_io_method};

impl CallCollector<'_, '_> {
    pub(super) fn nonblocking_socket_field(&self, field: &ExprAttribute) -> bool {
        if !matches!(&*field.value, Expr::Name(n) if n.id == "self")
            || self.locals.param_names.first().map(String::as_str) != Some("self")
            || !self.locals.unmodified_params.contains("self")
        {
            return false;
        }
        // Following a dependency starts directly in the method body, without
        // visiting the class statement first.
        let db = self.model.db();
        let parsed = parsed_module(db, self.model.python_file()).load(db);
        let Some(class) = self.class_def_stack.last().copied().or_else(|| {
            parsed.suite().iter().find_map(|stmt| match stmt {
                Stmt::ClassDef(c) if c.range().contains(field.start()) => Some(c),
                _ => None,
            })
        }) else {
            return false;
        };
        let Some(scope) = self.model.scope(field.into()) else {
            return false;
        };
        let scope = scope.to_scope_id(db, self.model.program_file());
        let NodeWithScopeKind::Function(method) = scope.node(db) else {
            return false;
        };
        let method = method.node(&parsed);
        if !method.decorator_list.is_empty()
            || !class.body.iter().any(|s| s.range() == method.range())
        {
            return false;
        }
        let mut inits = class.body.iter().filter_map(|stmt| match stmt {
            Stmt::FunctionDef(f) if f.name.as_str() == "__init__" => Some(f),
            _ => None,
        });
        let Some(init) = inits.next() else {
            return false;
        };
        if inits.next().is_some()
            || !init.decorator_list.is_empty()
            || !init
                .parameters
                .iter_non_variadic_params()
                .next()
                .is_some_and(|p| p.parameter.name.as_str() == "self")
        {
            return false;
        }
        let name = field.attr.as_str();
        for pair in init.body.windows(2) {
            let [Stmt::Assign(assign), Stmt::Expr(mode)] = pair else {
                continue;
            };
            let Expr::Call(setter) = &*mode.value else {
                continue;
            };
            let Expr::Attribute(method) = &*setter.func else {
                continue;
            };
            if !is_field(&method.value, name) || !sets_nonblocking(method.attr.as_str(), setter) {
                continue;
            }
            let Expr::Call(factory) = &*assign.value else {
                return false;
            };
            let (target, factory_name) = match assign.targets.as_slice() {
                [target] if is_field(target, name) => (target, "socket.socket"),
                [Expr::Tuple(t)] if t.elts.len() == 2 => {
                    let Some(target) = t.elts.iter().find(|e| is_field(e, name)) else {
                        return false;
                    };
                    (target, "socket.socketpair")
                }
                _ => return false,
            };
            let defs = self.resolved_defs_cached(&factory.func);
            if defs.is_empty()
                || !defs.iter().all(|def| {
                    def.and_then(|d| self.qualname_from_def(d)).as_deref() == Some(factory_name)
                })
            {
                return false;
            }
            let mut uses = FieldUses {
                name,
                owner: class.range(),
                target: target.range(),
                setter: setter.range(),
                stable: true,
            };
            uses.visit_body(parsed.suite());
            return uses.stable;
        }
        false
    }
}

fn is_field(expr: &Expr, name: &str) -> bool {
    matches!(expr, Expr::Attribute(a) if a.attr.as_str() == name && matches!(&*a.value, Expr::Name(n) if n.id == "self"))
}

struct FieldUses<'a> {
    name: &'a str,
    owner: TextRange,
    target: TextRange,
    setter: TextRange,
    stable: bool,
}

impl<'a> Visitor<'a> for FieldUses<'_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if !self.stable || expr.range() == self.target || expr.range() == self.setter {
            return;
        }
        if let Expr::Call(call) = expr
            && let Expr::Attribute(method) = &*call.func
            && is_field(&method.value, self.name)
            && (socket_io_method(method.attr.as_str())
                || matches!(method.attr.as_str(), "close" | "setsockopt"))
        {
            self.visit_arguments(&call.arguments);
            return;
        }
        // A caller can mutate obj.sock outside the class. Ignore self.sock
        // on unrelated classes, but invalidate on other possible aliases.
        if matches!(expr, Expr::Attribute(attr) if attr.attr.as_str() == self.name)
            && (self.owner.contains(expr.start()) || !is_field(expr, self.name))
        {
            self.stable = false;
            return;
        }
        walk_expr(self, expr);
    }
}
