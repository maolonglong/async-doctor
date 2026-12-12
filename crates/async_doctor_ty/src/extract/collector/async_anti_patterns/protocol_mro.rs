//! MRO-aware prove-only classification for `sync-with-async-cm` and
//! `sync-for-async-iterable`.
//!
//! A class is proven async-only only when:
//! 1. Neither the class nor any ancestor defines the sync protocol dunder
//!    (`__enter__` for context managers; `__iter__` or `__getitem__` for
//!    iterables),
//! 2. Every base class in the hierarchy resolves cleanly (unknown/unresolved
//!    or unverified `.pyi` bases abort the proof conservatively), and
//! 3. At least one class in the resolved hierarchy defines or is known to
//!    provide the async protocol (`__aenter__` or `__aiter__`).

use ruff_db::files::FilePath;
use ruff_db::parsed::parsed_module;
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

const MAX_MRO_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AsyncProtocolKind {
    ContextManager,
    Iterable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClassProtocolProof {
    AsyncOnly,
    Neutral,
    HasSyncOrUnknown,
}

struct BodyProtocolScan {
    has_async: bool,
    has_sync: bool,
}

fn is_sync_dunder(name: &str, kind: AsyncProtocolKind) -> bool {
    match kind {
        AsyncProtocolKind::ContextManager => name == "__enter__",
        AsyncProtocolKind::Iterable => matches!(name, "__iter__" | "__getitem__"),
    }
}

fn is_async_dunder(name: &str, kind: AsyncProtocolKind) -> bool {
    match kind {
        AsyncProtocolKind::ContextManager => name == "__aenter__",
        AsyncProtocolKind::Iterable => name == "__aiter__",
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
        return Some(ClassProtocolProof::Neutral);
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
                return Some(ClassProtocolProof::AsyncOnly);
            }
        }
        AsyncProtocolKind::Iterable => {
            if is_known_async_only_iterable_type_qual(qual) {
                return Some(ClassProtocolProof::AsyncOnly);
            }
        }
    }
    None
}

fn stmt_body_defines_sync_dunder(stmts: &[Stmt], kind: AsyncProtocolKind) -> bool {
    for stmt in stmts {
        match stmt {
            Stmt::FunctionDef(f) if is_sync_dunder(f.name.as_str(), kind) => return true,
            Stmt::Assign(a)
                if a.targets
                    .iter()
                    .any(|t| matches!(t, Expr::Name(n) if is_sync_dunder(n.id.as_str(), kind))) =>
            {
                return true;
            }
            Stmt::AnnAssign(a) if matches!(a.target.as_ref(), Expr::Name(n) if is_sync_dunder(n.id.as_str(), kind)) =>
            {
                return true;
            }
            Stmt::If(s) => {
                if stmt_body_defines_sync_dunder(&s.body, kind)
                    || s.elif_else_clauses
                        .iter()
                        .any(|c| stmt_body_defines_sync_dunder(&c.body, kind))
                {
                    return true;
                }
            }
            Stmt::Try(s) => {
                if stmt_body_defines_sync_dunder(&s.body, kind)
                    || s.handlers.iter().any(|h| {
                        let ast::ExceptHandler::ExceptHandler(h) = h;
                        stmt_body_defines_sync_dunder(&h.body, kind)
                    })
                    || stmt_body_defines_sync_dunder(&s.orelse, kind)
                    || stmt_body_defines_sync_dunder(&s.finalbody, kind)
                {
                    return true;
                }
            }
            Stmt::Match(s)
                if s.cases
                    .iter()
                    .any(|c| stmt_body_defines_sync_dunder(&c.body, kind)) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn scan_class_body_protocol(body: &[Stmt], kind: AsyncProtocolKind) -> BodyProtocolScan {
    let has_sync = stmt_body_defines_sync_dunder(body, kind);
    let mut has_async = false;
    for stmt in body {
        if let Stmt::FunctionDef(f) = stmt
            && is_async_dunder(f.name.as_str(), kind)
        {
            has_async = true;
            break;
        }
    }
    BodyProtocolScan {
        has_async,
        has_sync,
    }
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
            if self.classify_class_def(def, kind, &mut memo, 0) != ClassProtocolProof::AsyncOnly {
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
            return self.classify_class_def(def, kind, &mut memo, 0)
                == ClassProtocolProof::AsyncOnly;
        }
        false
    }

    fn classify_class_def(
        &self,
        def: Definition<'db>,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> ClassProtocolProof {
        if depth > MAX_MRO_DEPTH {
            return ClassProtocolProof::HasSyncOrUnknown;
        }
        if let Some(&cached) = memo.get(&def) {
            return cached.unwrap_or(ClassProtocolProof::HasSyncOrUnknown);
        }
        memo.insert(def, None);
        let result = self.classify_class_def_inner(def, kind, memo, depth);
        memo.insert(def, Some(result));
        result
    }

    fn classify_class_def_inner(
        &self,
        def: Definition<'db>,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> ClassProtocolProof {
        let db = self.model.db();
        if let Some(name) = def.name(db)
            && let Some(module) = self.module_of_def(def)
        {
            let qual = format!("{module}.{name}");
            if let Some(known) = known_base_protocol_proof(&qual, kind) {
                return known;
            }
        }

        let file = def.file(db);
        let FilePath::System(sys) = file.path(db) else {
            return ClassProtocolProof::HasSyncOrUnknown;
        };
        if sys.extension() == Some("pyi") {
            return ClassProtocolProof::HasSyncOrUnknown;
        }
        let DefinitionKind::Class(cdef) = def.kind(db) else {
            return ClassProtocolProof::HasSyncOrUnknown;
        };

        let parsed = parsed_module(db, def.python_file(db)).load(db);
        let class_node = cdef.node(&parsed);
        let scan = scan_class_body_protocol(&class_node.body, kind);
        if scan.has_sync {
            return ClassProtocolProof::HasSyncOrUnknown;
        }

        let mut has_async = scan.has_async;
        if !class_node.bases().is_empty() {
            let class_model = SemanticModel::new(db, def.program_file(db));
            for base in class_node.bases() {
                match self.classify_base_expr(&class_model, base, kind, memo, depth + 1) {
                    ClassProtocolProof::AsyncOnly => has_async = true,
                    ClassProtocolProof::Neutral => {}
                    ClassProtocolProof::HasSyncOrUnknown => {
                        return ClassProtocolProof::HasSyncOrUnknown;
                    }
                }
            }
        }

        if has_async {
            ClassProtocolProof::AsyncOnly
        } else {
            ClassProtocolProof::Neutral
        }
    }

    fn classify_base_expr(
        &self,
        model: &SemanticModel<'db>,
        base: &Expr,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> ClassProtocolProof {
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

        if !resolved.is_empty() {
            let mut all_async = true;
            for r in &resolved {
                let Some(bdef) = r.definition() else {
                    return ClassProtocolProof::HasSyncOrUnknown;
                };
                if let Some(name) = definition_symbol_name(db, bdef)
                    && let Some(module) = self.module_of_def(bdef)
                {
                    let qual = format!("{module}.{name}");
                    if let Some(known) = known_base_protocol_proof(&qual, kind) {
                        if known != ClassProtocolProof::AsyncOnly {
                            all_async = false;
                        }
                        continue;
                    }
                }
                let proof = if matches!(bdef.kind(db), DefinitionKind::Class(_)) {
                    self.classify_class_def(bdef, kind, memo, depth)
                } else {
                    return self.classify_base_by_inferred_type(model, target, kind, memo, depth);
                };
                match proof {
                    ClassProtocolProof::AsyncOnly => {}
                    ClassProtocolProof::Neutral => all_async = false,
                    ClassProtocolProof::HasSyncOrUnknown => {
                        return ClassProtocolProof::HasSyncOrUnknown;
                    }
                }
            }
            return if all_async {
                ClassProtocolProof::AsyncOnly
            } else {
                ClassProtocolProof::Neutral
            };
        }

        self.classify_base_by_inferred_type(model, target, kind, memo, depth)
    }

    fn classify_base_by_inferred_type(
        &self,
        model: &SemanticModel<'db>,
        target: &Expr,
        kind: AsyncProtocolKind,
        memo: &mut FxHashMap<Definition<'db>, Option<ClassProtocolProof>>,
        depth: usize,
    ) -> ClassProtocolProof {
        let Some(ty) = target.inferred_type(model) else {
            return ClassProtocolProof::HasSyncOrUnknown;
        };
        let env = model.program_environment();
        match ty.definition(model.db(), &env) {
            Some(TypeDefinition::StaticClass(def) | TypeDefinition::DynamicClass(def)) => {
                self.classify_class_def(def, kind, memo, depth)
            }
            _ => ClassProtocolProof::HasSyncOrUnknown,
        }
    }
}
