//! MRO-aware prove-only classification for `sync-with-async-cm` and
//! `sync-for-async-iterable`.
//!
//! A class is proven async-only only when:
//! 1. Neither the class nor any ancestor defines the sync protocol dunder
//!    (`__enter__` for context managers; `__iter__` or `__getitem__` for
//!    iterables),
//! 2. All bases resolve and the hierarchy has no dynamic protocol bindings, and
//! 3. The effective methods support both steps of the requested protocol.

use ruff_db::files::FilePath;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::body_without_leading_docstring;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use rustc_hash::FxHashMap;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::types::{Type, TypeDefinition};
use ty_python_semantic::{
    HasType, ImportAliasResolution, ProgramEnvironment, SemanticModel, definitions_for_attribute,
    definitions_for_name,
};

use super::super::CallCollector;
use super::{is_known_async_only_cm_qual, is_known_async_only_iterable_type_qual};
use crate::extract::constants::body_has_yield;

const MAX_MRO_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AsyncProtocolKind {
    ContextManager,
    Iterable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryMethod {
    /// `__aenter__` needs `__aexit__`; `__aiter__` returning self needs `__anext__`.
    NeedsCompanion,
    /// An async-generator `__aiter__` supplies its own iterator.
    ReturnsIterator,
}

/// Keep partial proofs while traversing bases: different classes can supply
/// the two methods. `None` instead of a proof means sync support or uncertainty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ClassProtocolProof {
    entry: Option<EntryMethod>,
    companion: bool,
}

impl ClassProtocolProof {
    fn complete(self) -> bool {
        match self.entry {
            Some(EntryMethod::NeedsCompanion) => self.companion,
            Some(EntryMethod::ReturnsIterator) => true,
            None => false,
        }
    }
}

fn is_async_dunder(name: &str, kind: AsyncProtocolKind) -> bool {
    match kind {
        AsyncProtocolKind::ContextManager => matches!(name, "__aenter__" | "__aexit__"),
        AsyncProtocolKind::Iterable => matches!(name, "__aiter__" | "__anext__"),
    }
}

fn definition_symbol_name(db: &dyn ty_python_semantic::Db, def: Definition<'_>) -> Option<String> {
    if let Some(name) = def.name(db) {
        return Some(name.to_string());
    }
    let parsed = parsed_module(db, def.python_file(db)).load(db);
    match def.kind(db) {
        DefinitionKind::AnnotatedAssignment(a) => match a.target(&parsed) {
            Expr::Name(n) => Some(n.id.to_string()),
            _ => None,
        },
        DefinitionKind::Assignment(a) if a.unpack().is_none() => match a.target(&parsed) {
            Expr::Name(n) => Some(n.id.to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn known_base_protocol_proof(qual: &str, kind: AsyncProtocolKind) -> Option<ClassProtocolProof> {
    if matches!(
        qual,
        "builtins.object"
            | "typing.Generic"
            | "typing_extensions.Generic"
            | "abc.ABC"
            | "typing.Protocol"
            | "typing_extensions.Protocol"
    ) {
        return Some(ClassProtocolProof::default());
    }
    match kind {
        AsyncProtocolKind::ContextManager => {
            if is_known_async_only_cm_qual(qual)
                || matches!(
                    qual,
                    "contextlib.AbstractAsyncContextManager"
                        | "typing.AsyncContextManager"
                        | "collections.abc.AsyncContextManager"
                        | "_collections_abc.AsyncContextManager"
                )
            {
                return Some(ClassProtocolProof {
                    entry: Some(EntryMethod::NeedsCompanion),
                    companion: true,
                });
            }
        }
        AsyncProtocolKind::Iterable => {
            if is_known_async_only_iterable_type_qual(qual) {
                return Some(ClassProtocolProof {
                    entry: Some(EntryMethod::ReturnsIterator),
                    companion: false,
                });
            }
        }
    }
    None
}

/// Outside unconditional method definitions, a class-scope binding can add
/// sync support or shadow an inherited async method. Don't visit nested scopes.
struct ProtocolBindings {
    kind: AsyncProtocolKind,
    found: bool,
}

impl ProtocolBindings {
    fn check(&mut self, name: &str) {
        self.found |= is_async_dunder(name, self.kind)
            || match self.kind {
                AsyncProtocolKind::ContextManager => name == "__enter__",
                AsyncProtocolKind::Iterable => matches!(name, "__iter__" | "__getitem__"),
            };
    }
}

impl<'a> Visitor<'a> for ProtocolBindings {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => self.check(f.name.as_str()),
            Stmt::ClassDef(c) => self.check(c.name.as_str()),
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) if n.ctx != ast::ExprContext::Load => self.check(n.id.as_str()),
            _ => walk_expr(self, expr),
        }
    }

    fn visit_alias(&mut self, alias: &'a ast::Alias) {
        self.check(alias.asname.as_ref().unwrap_or(&alias.name).as_str());
    }
}

fn scan_class_body_protocol(body: &[Stmt], kind: AsyncProtocolKind) -> Option<ClassProtocolProof> {
    let mut proof = ClassProtocolProof::default();
    let mut bindings = ProtocolBindings { kind, found: false };
    for stmt in body {
        let f = match stmt {
            Stmt::FunctionDef(f) if is_async_dunder(f.name.as_str(), kind) => f,
            _ => {
                bindings.visit_stmt(stmt);
                if bindings.found {
                    return None;
                }
                continue;
            }
        };

        // Python passes the receiver and, for __aexit__, the exception triple.
        let args = &f.parameters;
        let arity = if f.name.as_str() == "__aexit__" { 4 } else { 1 };
        let mut positional = args.posonlyargs.iter().chain(&args.args);
        if !f.decorator_list.is_empty()
            || (args.vararg.is_none() && args.posonlyargs.len() + args.args.len() < arity)
            || positional
                .clone()
                .skip(arity)
                .chain(&args.kwonlyargs)
                .any(|p| p.default.is_none())
        {
            return None;
        }

        let yields = body_has_yield(&f.body);
        match f.name.as_str() {
            "__aenter__" if f.is_async && !yields => {
                proof.entry = Some(EntryMethod::NeedsCompanion)
            }
            "__aexit__" | "__anext__" if f.is_async && !yields => proof.companion = true,
            "__aiter__" if f.is_async && yields => proof.entry = Some(EntryMethod::ReturnsIterator),
            "__aiter__" if !f.is_async => {
                let [Stmt::Return(ret)] = body_without_leading_docstring(&f.body) else {
                    return None;
                };
                let receiver = positional.next()?.name();
                if !matches!(ret.value.as_deref(), Some(Expr::Name(n)) if n.id.as_str() == receiver.as_str())
                {
                    return None;
                }
                proof.entry = Some(EntryMethod::NeedsCompanion);
            }
            _ => return None,
        }
    }
    Some(proof)
}

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(super) fn expr_resolves_to_async_only_class(
        &self,
        expr: &Expr,
        kind: AsyncProtocolKind,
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
        let mut memo = FxHashMap::default();
        for r in &resolved {
            let Some(def) = r.definition() else {
                return false;
            };
            if !self
                .classify_class_def(def, kind, &mut memo, 0)
                .is_some_and(ClassProtocolProof::complete)
            {
                return false;
            }
        }
        true
    }

    pub(super) fn type_is_async_only_protocol(
        &self,
        ty: Type<'db>,
        env: &ProgramEnvironment<'db>,
        kind: AsyncProtocolKind,
    ) -> bool {
        if matches!(
            ty,
            Type::ClassLiteral(_) | Type::SubclassOf(_) | Type::GenericAlias(_)
        ) {
            return false;
        }
        if let Some(union) = ty.as_union() {
            let mut saw_arm = false;
            for elem in union.elements(self.model.db()).iter() {
                if matches!(elem, Type::Never) {
                    continue;
                }
                saw_arm = true;
                if !self.type_is_async_only_protocol(*elem, env, kind) {
                    return false;
                }
            }
            return saw_arm;
        }
        if let Some(TypeDefinition::StaticClass(def) | TypeDefinition::DynamicClass(def)) =
            ty.definition(self.model.db(), env)
        {
            let mut memo = FxHashMap::default();
            return self
                .classify_class_def(def, kind, &mut memo, 0)
                .is_some_and(ClassProtocolProof::complete);
        }
        false
    }

    fn classify_class_def(
        &self,
        def: Definition<'db>,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> Option<ClassProtocolProof> {
        if depth > MAX_MRO_DEPTH {
            return None;
        }
        if let Some(&cached) = memo.get(&def) {
            return cached;
        }
        memo.insert(def, None);
        let result = self.classify_class_def_inner(def, kind, memo, depth);
        memo.insert(def, result);
        result
    }

    fn classify_class_def_inner(
        &self,
        def: Definition<'db>,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> Option<ClassProtocolProof> {
        let db = self.model.db();
        if let Some(name) = def.name(db)
            && let Some(module) = self.module_of_def(def)
        {
            let qual = format!("{module}.{name}");
            if let Some(known) = known_base_protocol_proof(&qual, kind) {
                return Some(known);
            }
        }

        let file = def.file(db);
        let FilePath::System(sys) = file.path(db) else {
            return None;
        };
        if sys.extension() == Some("pyi") {
            return None;
        }
        let DefinitionKind::Class(cdef) = def.kind(db) else {
            return None;
        };

        let parsed = parsed_module(db, def.python_file(db)).load(db);
        let class_node = cdef.node(&parsed);
        if !class_node.keywords().is_empty() {
            return None;
        }
        let class_model = SemanticModel::new(db, def.program_file(db));
        // `typing.final` preserves the class (e.g. async_timeout.Timeout).
        // A user decorator with the same spelling can install sync methods.
        for decorator in &class_node.decorator_list {
            let resolved = match &decorator.expression {
                Expr::Name(n) => definitions_for_name(
                    &class_model,
                    n.id.as_str(),
                    n.into(),
                    ImportAliasResolution::ResolveAliases,
                ),
                Expr::Attribute(a) => definitions_for_attribute(&class_model, a),
                _ => return None,
            };
            if resolved.is_empty()
                || !resolved.iter().all(|r| {
                    matches!(
                        r.definition()
                            .and_then(|d| self.qualname_from_def(d))
                            .as_deref(),
                        Some("typing.final" | "typing_extensions.final")
                    )
                })
            {
                return None;
            }
        }

        let mut proof = scan_class_body_protocol(&class_node.body, kind)?;
        let mut inherited_entry = None;
        if !class_node.bases().is_empty() {
            for base in class_node.bases() {
                let parent = self.classify_base_expr(&class_model, base, kind, memo, depth + 1)?;
                proof.companion |= parent.companion;
                // For competing inherited __aiter__ forms, require both to work.
                if inherited_entry.is_none() || parent.entry == Some(EntryMethod::NeedsCompanion) {
                    inherited_entry = parent.entry;
                }
            }
        }
        proof.entry = proof.entry.or(inherited_entry);
        Some(proof)
    }

    fn classify_base_expr(
        &self,
        model: &SemanticModel<'db>,
        base: &Expr,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> Option<ClassProtocolProof> {
        let db = model.db();
        let target = match base {
            Expr::Subscript(sub) => sub.value.as_ref(),
            other => other,
        };
        let resolved = match target {
            Expr::Name(name) => definitions_for_name(
                model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => definitions_for_attribute(model, attr),
            _ => Vec::new(),
        };

        if resolved.is_empty() {
            return self.classify_base_by_inferred_type(model, target, kind, memo, depth);
        }
        let mut common = None;
        for r in &resolved {
            let bdef = r.definition()?;
            let proof = if matches!(bdef.kind(db), DefinitionKind::Class(_)) {
                self.classify_class_def(bdef, kind, memo, depth)?
            } else if let Some(name) = definition_symbol_name(db, bdef)
                && let Some(module) = self.module_of_def(bdef)
                && let Some(known) = known_base_protocol_proof(&format!("{module}.{name}"), kind)
            {
                known
            } else if resolved.len() == 1 {
                return self.classify_base_by_inferred_type(model, target, kind, memo, depth);
            } else {
                return None;
            };
            // Alternative definitions of one base are not simultaneous bases.
            if common.is_some_and(|seen| seen != proof) {
                return None;
            }
            common = Some(proof);
        }
        common
    }

    fn classify_base_by_inferred_type(
        &self,
        model: &SemanticModel<'db>,
        target: &Expr,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> Option<ClassProtocolProof> {
        let ty = target.inferred_type(model)?;
        let env = model.program_environment();
        match ty.definition(model.db(), &env) {
            Some(TypeDefinition::StaticClass(def) | TypeDefinition::DynamicClass(def)) => {
                self.classify_class_def(def, kind, memo, depth)
            }
            _ => None,
        }
    }
}
