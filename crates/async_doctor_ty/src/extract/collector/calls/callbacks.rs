//! Execution edges for callbacks proven to be scheduled by asyncio.

use async_doctor_core::{CallKind, CalleeRef, FunctionId};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::any_over_body;
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::Ranged;
use ty_python_core::definition::DefinitionKind;
use ty_python_core::scope::NodeWithScopeKind;
use ty_python_semantic::types::{Type, TypeDefinition};

use super::CallCollector;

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
    fn saved_callback(&self, expr: &Expr) -> Option<&'a Expr> {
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
            let def = self.local_definition_at_use(current)?;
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
    fn partial_keywords_exposed(&self, source: &Expr) -> bool {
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
        let fid = if let Expr::Lambda(lambda) = target {
            Some(self.ensure_lambda_fact(lambda))
        } else {
            self.resolve_project_function(target)
        };
        if fid.is_some_and(|id| {
            let f = self.function(id);
            f.is_async || f.is_generator
        }) || self.resolve_callee_is_coroutine(target) == Some(true)
        {
            // Calling these only constructs a deferred object, never its body.
            return;
        }
        let callee = if let Some(fid) = fid {
            CalleeRef::Project(fid)
        } else if let Some(qualname) = self.external_qualname(target) {
            CalleeRef::External { qualname }
        } else {
            return;
        };
        let mut draft = super::super::CallEdgeDraft {
            positional_literals: args.iter().map(|a| self.call_arg_literal(a)).collect(),
            positional_callables: args.iter().map(|a| self.callback_arg_callable(a)).collect(),
            is_bound_call: fid.is_some_and(|id| self.expr_is_bound_method_call(target, id)),
            ..Default::default()
        };
        if future_arg {
            // Future/Task supplies itself after any partial-bound arguments.
            draft.positional_literals.push(None);
            draft.positional_callables.push(None);
        }
        for kw in keywords {
            let name = kw.arg.as_ref().unwrap().as_str().to_string();
            draft.keyword_literals.retain(|(k, _)| k != &name);
            let value = self.call_arg_literal(&kw.value);
            draft.keyword_literals.push((name.clone(), value));
            draft.keyword_callables.retain(|(k, _)| k != &name);
            if let Some(id) = self.callback_arg_callable(&kw.value) {
                draft.keyword_callables.push((name, id));
            }
        }
        draft.callee_is_coroutine = Some(false);
        self.push_edge(caller, callee, call.range(), CallKind::Call, draft);
    }
}
