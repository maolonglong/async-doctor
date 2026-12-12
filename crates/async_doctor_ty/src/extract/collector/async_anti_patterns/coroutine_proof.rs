//! Coroutine-return proofs, class protocol checks, and `dangling-task` detection.

use async_doctor_core::{AntiPatternSite, CallKind, CalleeRef, FunctionId};
use ruff_db::files::FilePath;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::helpers::{body_without_leading_docstring, is_stub_body};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::Ranged;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::types::{DynamicType, Type, TypeDefinition};
use ty_python_semantic::{ImportAliasResolution, definitions_for_attribute, definitions_for_name};

use super::super::CallCollector;
use super::super::loop_guards::{expr_is_get_event_loop, expr_is_get_running_loop};
use super::{decorator_preserves_coroutine, return_annotation_mentions_async_iter};
use crate::extract::constants::body_has_yield;

/// In an implementation, `async def ... -> AsyncIterator` without a yield is
/// a coroutine *returning* an iterator. Only declarations can hide a yield.
fn may_be_generator(
    db: &dyn ty_python_semantic::Db,
    def: Definition<'_>,
    node: &ast::StmtFunctionDef,
) -> bool {
    let body = body_without_leading_docstring(&node.body);
    if body_has_yield(body) {
        return true;
    }
    if node.returns.is_none() {
        return false;
    }
    let declaration = def.file(db).is_stub(db)
        || body.is_empty()
        || is_stub_body(body)
        || node.decorator_list.iter().any(|d| match &d.expression {
            Expr::Name(n) => matches!(n.id.as_str(), "overload" | "abstractmethod"),
            Expr::Attribute(a) => matches!(a.attr.as_str(), "overload" | "abstractmethod"),
            _ => false,
        });
    declaration
        && return_annotation_mentions_async_iter(source_text(db, def.file(db)).as_str(), node)
}

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(super) fn expr_is_proven_coroutine(&self, expr: &Expr) -> bool {
        if let Expr::Call(call) = expr {
            if self.call_returns_proven_coroutine(call) {
                return true;
            }
            // Do not let ty's `Coroutine[..., AsyncGenerator[...]]` inference on
            // `@overload async def ... -> AsyncGenerator[...]: ...` stubs or
            // async-generator implementations override AST evidence.
            if self.call_resolves_to_async_generator(call) {
                return false;
            }
        }
        self.inferred_type_cached(expr)
            .is_some_and(|ty| self.type_is_proven_coroutine(ty))
    }

    fn call_resolves_to_async_generator(&self, call: &ast::ExprCall) -> bool {
        let defs = match self.resolve_callee_function_defs(&call.func) {
            Some(defs) if !defs.is_empty() => defs,
            _ => match call.func.as_ref() {
                Expr::Attribute(attr) => {
                    let Some(defs) = self.resolve_unknown_base_annotated_self_method_defs(attr)
                    else {
                        return false;
                    };
                    defs
                }
                _ => return false,
            },
        };
        let db = self.model.db();
        for def in defs {
            let DefinitionKind::Function(fdef) = def.kind(db) else {
                continue;
            };
            let parsed = parsed_module(db, def.python_file(db)).load(db);
            if may_be_generator(db, def, fdef.node(&parsed)) {
                return true;
            }
        }
        false
    }

    fn type_is_proven_coroutine(&self, ty: Type<'db>) -> bool {
        if let Some(union) = ty.as_union() {
            let elements = union.elements(self.model.db());
            let mut live = elements
                .iter()
                .copied()
                .filter(|ty| !matches!(ty, Type::Never))
                .peekable();
            return live.peek().is_some() && live.all(|ty| self.type_is_proven_coroutine(ty));
        }
        if matches!(
            ty,
            Type::ClassLiteral(_) | Type::SubclassOf(_) | Type::GenericAlias(_)
        ) {
            return false;
        }
        let env = self.model.program_environment();
        self.type_to_instance_qualname(ty, &env).is_some_and(|q| {
            matches!(
                q.as_str(),
                "builtins.coroutine"
                    | "types.CoroutineType"
                    | "typing.Coroutine"
                    | "collections.abc.Coroutine"
                    | "_collections_abc.Coroutine"
            )
        })
    }

    /// True when `call` is proven to return a coroutine object (not an async
    /// generator, not `@asynccontextmanager`, not `@async_to_sync`).
    pub(crate) fn call_returns_proven_coroutine(&self, call: &ast::ExprCall) -> bool {
        if !self.resolve_project_constructors(&call.func).is_empty() {
            return false;
        }
        if let Expr::Attribute(attr) = call.func.as_ref()
            && let Some(recv_ty) = self.inferred_type_cached(&attr.value)
            && let Some(union) = recv_ty.as_union()
        {
            let env = self.model.program_environment();
            for elem in union.elements(self.model.db()).iter() {
                if matches!(elem, Type::Never) {
                    continue;
                }
                if elem.is_none(self.model.db()) || elem.definition(self.model.db(), &env).is_none()
                {
                    return false;
                }
            }
        }
        let defs = match self.resolve_callee_function_defs(&call.func) {
            Some(defs) if !defs.is_empty() => defs,
            _ => match call.func.as_ref() {
                Expr::Attribute(attr) => {
                    let Some(defs) = self.resolve_unknown_base_annotated_self_method_defs(attr)
                    else {
                        return false;
                    };
                    defs
                }
                _ => return false,
            },
        };
        if defs.is_empty() {
            return false;
        }
        for def in defs {
            let DefinitionKind::Function(fdef) = def.kind(self.model.db()) else {
                return false;
            };
            let py_file = def.python_file(self.model.db());
            let parsed = parsed_module(self.model.db(), py_file).load(self.model.db());
            let node = fdef.node(&parsed);
            if !node.is_async || may_be_generator(self.model.db(), def, node) {
                return false;
            }
            if !node
                .decorator_list
                .iter()
                .all(|d| decorator_preserves_coroutine(&d.expression))
            {
                return false;
            }
        }
        if let Some(call_ty) = self.inferred_type_expr(&Expr::Call(call.clone())) {
            let env = self.model.program_environment();
            if let Some(q) = self.type_to_instance_qualname(call_ty, &env)
                && matches!(
                    q.as_str(),
                    "builtins.async_generator"
                        | "types.AsyncGeneratorType"
                        | "typing.AsyncIterator"
                        | "typing.AsyncIterable"
                        | "typing.AsyncGenerator"
                        | "collections.abc.AsyncIterator"
                        | "collections.abc.AsyncIterable"
                        | "collections.abc.AsyncGenerator"
                        | "_collections_abc.AsyncIterator"
                        | "_collections_abc.AsyncIterable"
                        | "_collections_abc.AsyncGenerator"
                )
            {
                return false;
            }
        }
        true
    }

    pub(in crate::extract::collector) fn resolve_callee_function_defs(
        &self,
        func: &Expr,
    ) -> Option<Vec<Definition<'db>>> {
        let resolved = self.resolved_defs_cached(func);
        let mut defs = Vec::new();
        for opt_def in resolved {
            let def = opt_def?;
            if !matches!(def.kind(self.model.db()), DefinitionKind::Function(_)) {
                return None;
            }
            defs.push(def);
        }
        if !defs.is_empty() {
            return Some(defs);
        }
        let ty = self.inferred_type_cached(func)?;
        let env = self.model.program_environment();
        if let Some(union) = ty.as_union() {
            for elem in union.elements(self.model.db()).iter() {
                if matches!(elem, Type::Never) {
                    continue;
                }
                let TypeDefinition::Function(def) = elem.definition(self.model.db(), &env)? else {
                    return None;
                };
                defs.push(def);
            }
            return (!defs.is_empty()).then_some(defs);
        }
        let TypeDefinition::Function(def) = ty.definition(self.model.db(), &env)? else {
            return None;
        };
        Some(vec![def])
    }

    /// Fallback for `self.<attr>.<method>(...)` or `self.<attr>[k].<method>(...)`
    /// when `ty` collapses the receiver to `DynamicType::Unknown` solely because
    /// the enclosing class inherits from an unresolved external base (for example,
    /// an uninstalled framework mixin like `AsyncEventHandler` or `commands.Cog`).
    ///
    /// Resolves the method strictly from an explicit class/initializer annotation
    /// (`self.ecosystems: dict[str, Ecosystem]` or `self.client: Client`),
    /// rejecting `Any`, `Optional`, unions, and unannotated attributes.
    fn resolve_unknown_base_annotated_self_method_defs(
        &self,
        attr: &ast::ExprAttribute,
    ) -> Option<Vec<Definition<'db>>> {
        let recv_ty = self.inferred_type_cached(&attr.value)?;
        if !matches!(recv_ty, Type::Dynamic(DynamicType::Unknown)) {
            return None;
        }
        let (attr_name, subscripted) = match attr.value.as_ref() {
            Expr::Subscript(sub) => {
                let Expr::Attribute(root) = sub.value.as_ref() else {
                    return None;
                };
                let Expr::Name(recv) = root.value.as_ref() else {
                    return None;
                };
                if !matches!(recv.id.as_str(), "self" | "cls") {
                    return None;
                }
                (root.attr.as_str(), true)
            }
            Expr::Attribute(root) => {
                let Expr::Name(recv) = root.value.as_ref() else {
                    return None;
                };
                if !matches!(recv.id.as_str(), "self" | "cls") {
                    return None;
                }
                (root.attr.as_str(), false)
            }
            _ => return None,
        };
        let &class_def = self.class_def_stack.last()?;
        let has_unknown_base = class_def.bases().iter().any(|base| {
            self.inferred_type_cached(base)
                .is_some_and(|ty| matches!(ty, Type::Dynamic(DynamicType::Unknown)))
        });
        if !has_unknown_base {
            return None;
        }
        let mut annotations = Vec::new();
        collect_explicit_attr_annotations(class_def, attr_name, &mut annotations);
        if annotations.len() != 1 {
            return None;
        }
        let class_defs =
            self.resolve_annotated_value_classes(self.model, annotations[0], subscripted)?;
        let mut method_defs = Vec::new();
        for cdef in class_defs {
            let fn_def = self.resolve_method_def_on_class(cdef, attr.attr.as_str(), 0)?;
            method_defs.push(fn_def);
        }
        (!method_defs.is_empty()).then_some(method_defs)
    }

    fn resolve_annotated_value_classes(
        &self,
        model: &ty_python_semantic::SemanticModel<'db>,
        ann: &Expr,
        subscripted: bool,
    ) -> Option<Vec<Definition<'db>>> {
        if let Expr::StringLiteral(s) = ann {
            let (parsed_sub, sub_model) = model.enter_string_annotation(s)?;
            return self.resolve_annotated_value_classes(
                &sub_model,
                &parsed_sub.syntax().body,
                subscripted,
            );
        }
        let target = if subscripted {
            extract_container_value_annotation(ann)?
        } else {
            ann
        };
        if let Expr::StringLiteral(s) = target {
            let (parsed_sub, sub_model) = model.enter_string_annotation(s)?;
            return self.resolve_annotated_value_classes(
                &sub_model,
                &parsed_sub.syntax().body,
                false,
            );
        }
        let resolved = match target {
            Expr::Name(name) => definitions_for_name(
                model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => definitions_for_attribute(model, attr),
            _ => return None,
        };
        if resolved.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        for r in resolved {
            let def = r.definition()?;
            if !matches!(def.kind(self.model.db()), DefinitionKind::Class(_)) {
                return None;
            }
            out.push(def);
        }
        Some(out)
    }

    fn resolve_method_def_on_class(
        &self,
        class_def: Definition<'db>,
        method_name: &str,
        depth: u8,
    ) -> Option<Definition<'db>> {
        if depth > 6 {
            return None;
        }
        let db = self.model.db();
        let DefinitionKind::Class(cdef) = class_def.kind(db) else {
            return None;
        };
        let py_file = class_def.python_file(db);
        let parsed = parsed_module(db, py_file).load(db);
        let class_node = cdef.node(&parsed);
        let class_model = ty_python_semantic::SemanticModel::new(db, class_def.program_file(db));
        for stmt in &class_node.body {
            if let Stmt::FunctionDef(f) = stmt
                && f.name.as_str() == method_name
            {
                let defs = definitions_for_name(
                    &class_model,
                    f.name.as_str(),
                    f.into(),
                    ImportAliasResolution::ResolveAliases,
                );
                for r in defs {
                    if let Some(def) = r.definition()
                        && matches!(def.kind(db), DefinitionKind::Function(_))
                    {
                        return Some(def);
                    }
                }
            }
        }
        for base in class_node.bases() {
            let resolved = match base {
                Expr::Name(n) => definitions_for_name(
                    &class_model,
                    n.id.as_str(),
                    n.into(),
                    ImportAliasResolution::ResolveAliases,
                ),
                Expr::Attribute(a) => definitions_for_attribute(&class_model, a),
                _ => Vec::new(),
            };
            for r in resolved {
                if let Some(base_def) = r.definition()
                    && matches!(base_def.kind(db), DefinitionKind::Class(_))
                    && let Some(found) =
                        self.resolve_method_def_on_class(base_def, method_name, depth + 1)
                {
                    return Some(found);
                }
            }
        }
        None
    }

    pub(in crate::extract::collector) fn expr_resolves_to_project_class_matching(
        &self,
        expr: &Expr,
        pred: impl Fn(&ast::StmtClassDef) -> bool + Copy,
    ) -> bool {
        let resolved = match expr {
            Expr::Name(name) => definitions_for_name(
                self.model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => self.definitions_for_attr(attr),
            _ => Vec::new(),
        };
        if resolved.is_empty() {
            return false;
        }
        for r in &resolved {
            let Some(def) = r.definition() else {
                return false;
            };
            if !self.class_def_matches(def, pred) {
                return false;
            }
        }
        true
    }

    pub(in crate::extract::collector) fn class_def_matches(
        &self,
        def: Definition<'db>,
        pred: impl Fn(&ast::StmtClassDef) -> bool,
    ) -> bool {
        let file = def.file(self.model.db());
        let FilePath::System(sys) = file.path(self.model.db()) else {
            return false;
        };
        if sys.extension() == Some("pyi") {
            return false;
        }
        let DefinitionKind::Class(cdef) = def.kind(self.model.db()) else {
            return false;
        };
        let parsed =
            parsed_module(self.model.db(), def.python_file(self.model.db())).load(self.model.db());
        let class_node = cdef.node(&parsed);
        pred(class_node)
    }

    pub(super) fn async_protocol_target_fids(&self, expr: &Expr) -> Vec<FunctionId> {
        let mut out = Vec::new();
        if let Expr::Call(call) = expr {
            if let Some(defs) = self.resolve_callee_function_defs(&call.func) {
                for def in defs {
                    if let Some(fid) = self.def_from_definition(def)
                        && !out.contains(&fid)
                    {
                        out.push(fid);
                    }
                }
            }
            let resolved = match call.func.as_ref() {
                Expr::Name(name) => definitions_for_name(
                    self.model,
                    name.id.as_str(),
                    name.into(),
                    ImportAliasResolution::ResolveAliases,
                ),
                Expr::Attribute(attr) => definitions_for_attribute(self.model, attr),
                _ => Vec::new(),
            };
            for r in &resolved {
                if let Some(def) = r.definition() {
                    self.collect_class_protocol_fids(def, &mut out);
                }
            }
        }
        if let Some(ty) = self.inferred_type_expr(expr) {
            let env = self.model.program_environment();
            self.collect_type_protocol_fids(ty, &env, &mut out);
        }
        out
    }

    fn collect_type_protocol_fids(
        &self,
        ty: Type<'db>,
        env: &ty_python_semantic::ProgramEnvironment<'db>,
        out: &mut Vec<FunctionId>,
    ) {
        if let Some(union) = ty.as_union() {
            for elem in union.elements(self.model.db()).iter() {
                if !matches!(elem, Type::Never) {
                    self.collect_type_protocol_fids(*elem, env, out);
                }
            }
            return;
        }
        match ty.definition(self.model.db(), env) {
            Some(TypeDefinition::Function(def)) => {
                if let Some(fid) = self.def_from_definition(def)
                    && !out.contains(&fid)
                {
                    out.push(fid);
                }
            }
            Some(TypeDefinition::StaticClass(def) | TypeDefinition::DynamicClass(def)) => {
                self.collect_class_protocol_fids(def, out);
            }
            _ => {}
        }
    }

    fn collect_class_protocol_fids(&self, def: Definition<'db>, out: &mut Vec<FunctionId>) {
        let db = self.model.db();
        let file = def.file(db);
        let FilePath::System(sys) = file.path(db) else {
            return;
        };
        if sys.extension() == Some("pyi") {
            return;
        }
        let DefinitionKind::Class(cdef) = def.kind(db) else {
            return;
        };
        let rel = if self.index.first_party_only_defs {
            let Some(rel) = self.def_file_project_rel(file) else {
                return;
            };
            rel
        } else {
            self.def_file_project_rel(file).unwrap_or_else(|| {
                crate::extract::path::relative_display(self.ctx.db.project_root(), sys)
            })
        };
        let parsed = parsed_module(db, def.python_file(db)).load(db);
        let class_node = cdef.node(&parsed);
        for stmt in &class_node.body {
            if let Stmt::FunctionDef(f) = stmt
                && matches!(
                    f.name.as_str(),
                    "__aenter__" | "__aexit__" | "__aiter__" | "__anext__" | "__init__"
                )
            {
                let key = crate::extract::ctx::DefKey {
                    file: rel.clone(),
                    name_start: u32::from(f.name.range.start()),
                };
                if let Some(fid) = self.def_get(&key)
                    && !out.contains(&fid)
                {
                    out.push(fid);
                }
            }
        }
    }

    pub(crate) fn maybe_record_dangling_task(&mut self, expr_stmt: &ast::StmtExpr) {
        let Some(caller) = self.locals.current_fn else {
            return;
        };
        if self.depths.dead > 0 || self.in_lambda || self.depths.off_loop_thread > 0 {
            return;
        }
        let Expr::Call(call) = expr_stmt.value.as_ref() else {
            return;
        };
        if !self.is_dangling_task_call(call) {
            return;
        }
        self.push_edge(
            caller,
            CalleeRef::AntiPattern(AntiPatternSite::DanglingTask),
            call.range(),
            CallKind::Call,
            super::super::CallEdgeDraft::non_coro(),
        );
    }

    /// Record `dangling-task` when `task = asyncio.create_task(...)` assigns to a
    /// local variable that is never read anywhere in the enclosing function body.
    pub(crate) fn maybe_record_unused_assigned_task(&mut self, target_name: &str, value: &Expr) {
        let Some(caller) = self.locals.current_fn else {
            return;
        };
        if self.depths.dead > 0
            || self.in_lambda
            || self.depths.off_loop_thread > 0
            || self.locals.loaded_names.contains(target_name)
            || self.locals.nonlocal_or_global_names.contains(target_name)
        {
            return;
        }
        let Expr::Call(call) = value else {
            return;
        };
        if !self.is_dangling_task_call(call) {
            return;
        }
        self.push_edge(
            caller,
            CalleeRef::AntiPattern(AntiPatternSite::DanglingTask),
            call.range(),
            CallKind::Call,
            super::super::CallEdgeDraft::non_coro(),
        );
    }

    fn is_dangling_task_call(&mut self, call: &ast::ExprCall) -> bool {
        if let Some(q) = self.external_qualname(&call.func) {
            if matches!(
                q.as_str(),
                "asyncio.create_task"
                    | "asyncio.tasks.create_task"
                    | "asyncio.ensure_future"
                    | "asyncio.tasks.ensure_future"
                    | "asyncio.events.AbstractEventLoop.create_task"
                    | "asyncio.base_events.BaseEventLoop.create_task"
            ) {
                return true;
            }
            if q.ends_with(".create_task")
                && !q.contains("TaskGroup")
                && !q.contains("task_group")
                && q.starts_with("asyncio.")
            {
                return true;
            }
        }

        if let Expr::Attribute(attr) = call.func.as_ref()
            && attr.attr.as_str() == "create_task"
        {
            match attr.value.as_ref() {
                Expr::Name(n) => {
                    let id = n.id.as_str();
                    if self.locals.running_loop_locals.contains(id)
                        || self.locals.event_loop_locals.contains(id)
                    {
                        return true;
                    }
                }
                other => {
                    if expr_is_get_running_loop(other) || expr_is_get_event_loop(other) {
                        return true;
                    }
                }
            }
        }

        false
    }
}

/// Collect explicit annotation expressions for `attr_name` in `class_def`'s
/// body (`attr: T`) or in `__init__` / `__post_init__` / `__new__`
/// (`self.attr: T`).
fn collect_explicit_attr_annotations<'a>(
    class_def: &'a ast::StmtClassDef,
    attr_name: &str,
    out: &mut Vec<&'a Expr>,
) {
    for stmt in &class_def.body {
        match stmt {
            Stmt::AnnAssign(ann) => {
                if let Expr::Name(n) = ann.target.as_ref()
                    && n.id.as_str() == attr_name
                {
                    out.push(ann.annotation.as_ref());
                }
            }
            Stmt::FunctionDef(f)
                if matches!(f.name.as_str(), "__init__" | "__post_init__" | "__new__") =>
            {
                collect_self_attr_annotations_in_stmts(&f.body, attr_name, out);
            }
            _ => {}
        }
    }
}

fn collect_self_attr_annotations_in_stmts<'a>(
    stmts: &'a [Stmt],
    attr_name: &str,
    out: &mut Vec<&'a Expr>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::AnnAssign(ann) => {
                if let Expr::Attribute(attr) = ann.target.as_ref()
                    && attr.attr.as_str() == attr_name
                    && let Expr::Name(n) = attr.value.as_ref()
                    && matches!(n.id.as_str(), "self" | "cls")
                {
                    out.push(ann.annotation.as_ref());
                }
            }
            Stmt::If(s) => {
                collect_self_attr_annotations_in_stmts(&s.body, attr_name, out);
                for c in &s.elif_else_clauses {
                    collect_self_attr_annotations_in_stmts(&c.body, attr_name, out);
                }
            }
            Stmt::With(s) => collect_self_attr_annotations_in_stmts(&s.body, attr_name, out),
            Stmt::Try(s) => {
                collect_self_attr_annotations_in_stmts(&s.body, attr_name, out);
                for h in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    collect_self_attr_annotations_in_stmts(&eh.body, attr_name, out);
                }
                collect_self_attr_annotations_in_stmts(&s.orelse, attr_name, out);
                collect_self_attr_annotations_in_stmts(&s.finalbody, attr_name, out);
            }
            _ => {}
        }
    }
}

/// Extract the value type expression from a subscriptable container annotation:
/// `dict[K, V]` / `Mapping[K, V]` / `MutableMapping[K, V]` / `defaultdict[K, V]` → `V`;
/// `list[V]` / `Sequence[V]` / `MutableSequence[V]` / `tuple[V, ...]` → `V`.
fn extract_container_value_annotation(ann: &Expr) -> Option<&Expr> {
    let Expr::Subscript(sub) = ann else {
        return None;
    };
    let head_name = match sub.value.as_ref() {
        Expr::Name(n) => n.id.as_str(),
        Expr::Attribute(a) => a.attr.as_str(),
        _ => return None,
    };
    match head_name {
        "dict" | "Dict" | "Mapping" | "MutableMapping" | "defaultdict" | "DefaultDict"
        | "OrderedDict" => {
            let Expr::Tuple(tup) = sub.slice.as_ref() else {
                return None;
            };
            (tup.elts.len() == 2).then(|| &tup.elts[1])
        }
        "list" | "List" | "Sequence" | "MutableSequence" | "deque" | "Deque" => {
            Some(sub.slice.as_ref())
        }
        "tuple" | "Tuple" => {
            let Expr::Tuple(tup) = sub.slice.as_ref() else {
                return None;
            };
            if tup.elts.len() == 2 && matches!(tup.elts[1], Expr::EllipsisLiteral(_)) {
                Some(&tup.elts[0])
            } else {
                None
            }
        }
        _ => None,
    }
}
