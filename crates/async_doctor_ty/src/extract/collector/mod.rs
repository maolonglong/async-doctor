//! Call-graph edge collection over a single Python file.

mod async_anti_patterns;
mod boto;
mod buffers;
mod calls;
mod concurrency_anti_patterns;
mod constructors;
mod control_flow;
mod depends;
mod eager_offload;
mod future_guards;
mod generators;
mod imports;
mod llm_advice;
mod locals;
pub(crate) mod loop_guards;
mod nonblocking;
mod redis_mro;
mod resolve;
mod state;
mod thread_guards;
mod visit;

use std::collections::{HashMap, HashSet};

use async_doctor_core::{FunctionId, ProjectFacts};
use ruff_db::files::{File, FilePath};
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::{Ranged, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_python_semantic::SemanticModel;

use crate::sitepkgs::{FollowTarget, PackageMetaMemo};

use super::ctx::{DefKey, FileCtx, TaskTargets};

use state::{CallEdgeDraft, ControlDepths, FnLocalState, InheritedBindings, SemanticMemo};
pub(crate) use state::{CollectorOutputs, CollectorProjectIndex};

pub(crate) struct CallCollector<'a, 'db> {
    // Injected refs & read-only project index — set via [`CallCollector::new`].
    ctx: &'a FileCtx<'db>,
    model: &'a SemanticModel<'db>,
    pub(super) facts: &'a mut ProjectFacts,
    index: CollectorProjectIndex<'a>,
    def_map: &'a mut HashMap<DefKey, FunctionId>,
    qual_map: &'a mut HashMap<(String, String), FunctionId>,
    task_targets: &'a mut TaskTargets,
    follow_targets: &'a mut HashMap<String, FollowTarget>,
    package_meta: &'a mut PackageMetaMemo,
    memo: SemanticMemo<'db>,
    depths: ControlDepths,
    inherited: InheritedBindings,
    locals: FnLocalState<'a>,
    class_stack: Vec<String>,
    class_def_stack: Vec<&'a ast::StmtClassDef>,
    fn_stack: Vec<String>,
    /// True while visiting an expression that consumes a generator.
    consuming_generator: bool,
    in_lambda: bool,
    /// When true, the enclosing lambda was passed to an offload boundary.
    skip_lambda_body: bool,
    /// True while visiting `call.func` — suppress PropertyGet on that Attribute.
    in_callee_position: bool,
    /// True while `handle_call` is resolving the direct operand of `await` /
    /// `async with` (consulted by `external_qualname` for aio-boto checks).
    in_awaited_call: bool,
    /// When true, the next Call edge is a `with` context Call (e.g. `Engine.begin()`).
    pending_with_enter: bool,
    /// True while visiting an eagerly-evaluated offload argument (`to_thread(f())`).
    in_eager_offload_arg: bool,
    occurrence_counter: FxHashMap<(FunctionId, String), u32>,
    /// Genexprs currently being expanded while consuming (cycle guard for
    /// `out = (x for x in out)` then `tuple(out)`).
    expanding_genexprs: FxHashSet<*const ast::ExprGenerator>,
    /// Nesting depth of genexpr expansions (hard cap beyond the pointer set).
    genexpr_expand_depth: u32,
    /// Genexprs already expanded under the *current* top-level consume
    /// (cleared when `genexpr_expand_depth` returns to 0). Dedupes fan-out
    /// like `g = (a for a in prev for b in prev)` so expansion stays linear.
    expanded_genexpr_memo: FxHashSet<*const ast::ExprGenerator>,
    /// Genexpr body visits under the current top-level consume (hard budget).
    genexpr_expand_visits: u32,
    /// Function/method names whose body returns a loop only when it is not running.
    pub(super) idle_loop_helpers: HashSet<String>,
    /// Base functions marked as offload wrappers while visiting with `functions_base`.
    pub(super) base_offload_wrappers: HashSet<FunctionId>,
    /// Base functions that invoke a positional parameter while visiting with `functions_base`.
    pub(super) base_invokes_params: HashMap<FunctionId, Vec<u32>>,
    /// Base functions labeled as routes while visiting with `functions_base`.
    pub(super) base_route_ids: HashSet<FunctionId>,
    /// Base sync functions labeled as routes while visiting with `functions_base`.
    pub(super) base_sync_route_ids: HashSet<FunctionId>,
    /// Function scopes enclosing the current def (index-aligned with
    /// `fn_stack`): used to detect decorator factories `D(fn)` whose returned
    /// nested def forwards `fn` into an offload boundary.
    fn_scopes: Vec<FnScope>,
    /// True if the current file's source mentions `boto` (fast pre-filter for boto synthesis).
    file_mentions_boto: bool,
    /// First statement of each scope building a loop-carried PEP 604 union.
    union_scopes: FxHashSet<TextSize>,
}

/// One enclosing `def` scope for nested-def offload-wrapper detection.
/// Snapshot of the name-local "proven non-blocking" guard sets
/// (`in_memory_sqlite_vars`, `nonblocking_socket_vars`,
/// `in_memory_archive_receivers`, `pipe_fd_vars`, `nonblocking_fd_vars`).
/// Suites that may not run — loop bodies, try bodies, else suites — only keep
/// proofs that existed before them; removals made inside persist via retain.
#[derive(Clone, Debug, Default)]
pub(super) struct LocalGuards {
    pub sqlite: FxHashSet<String>,
    pub socket: FxHashSet<String>,
    pub archive: FxHashSet<String>,
    pub pipe_fd: FxHashSet<String>,
    pub nonblocking_fd: FxHashSet<String>,
}

impl LocalGuards {
    /// Drop proofs absent from `before` (body-only additions cannot escape).
    fn retain_from(&mut self, before: &Self) {
        self.sqlite.retain(|v| before.sqlite.contains(v));
        self.socket.retain(|v| before.socket.contains(v));
        self.archive.retain(|v| before.archive.contains(v));
        self.pipe_fd.retain(|v| before.pipe_fd.contains(v));
        self.nonblocking_fd
            .retain(|v| before.nonblocking_fd.contains(v));
    }

    /// Branch join: keep only proofs also present in `other`.
    fn intersect(&mut self, other: &Self) {
        self.retain_from(other);
    }
}

pub(super) struct FnScope {
    /// The enclosing function's id (None for defs outside the qual map).
    pub fid: Option<FunctionId>,
    /// Its parameter names — a nested def forwarding one of these is the
    /// decorator-factory shape `D(fn) -> wrapper`.
    pub params: Vec<String>,
    /// Names this function returns directly (`return wrapper`), including
    /// returns inside if/try/with bodies but not inside nested defs/classes.
    pub returned: std::collections::HashSet<String>,
}

/// Hard cap on nested local-genexpr expansions (belt alongside the pointer set).
pub(super) const MAX_GENEXPR_EXPAND_DEPTH: u32 = 64;
/// Hard cap on total genexpr expansions per file (fan-out safety).
pub(super) const MAX_GENEXPR_EXPAND_VISITS: u32 = 4096;

impl<'a, 'db> CallCollector<'a, 'db> {
    /// Build a collector with empty visit state. Callers override `locals` via
    /// [`Self::reset_for_followed_fn`] when following into a known function body.
    pub(crate) fn new(
        ctx: &'a FileCtx<'db>,
        model: &'a SemanticModel<'db>,
        index: CollectorProjectIndex<'a>,
        outputs: CollectorOutputs<'a>,
    ) -> Self {
        Self {
            ctx,
            model,
            facts: outputs.facts,
            index,
            def_map: outputs.def_map,
            qual_map: outputs.qual_map,
            task_targets: outputs.task_targets,
            follow_targets: outputs.follow_targets,
            package_meta: outputs.package_meta,
            memo: SemanticMemo::default(),
            depths: ControlDepths::default(),
            inherited: InheritedBindings::default(),
            locals: FnLocalState::default(),
            class_stack: Vec::new(),
            class_def_stack: Vec::new(),
            fn_stack: Vec::new(),
            consuming_generator: false,
            in_lambda: false,
            skip_lambda_body: false,
            in_callee_position: false,
            in_awaited_call: false,
            pending_with_enter: false,
            in_eager_offload_arg: false,
            occurrence_counter: FxHashMap::default(),
            expanding_genexprs: FxHashSet::default(),
            genexpr_expand_depth: 0,
            expanded_genexpr_memo: FxHashSet::default(),
            genexpr_expand_visits: 0,
            idle_loop_helpers: HashSet::new(),
            base_offload_wrappers: HashSet::new(),
            base_invokes_params: HashMap::new(),
            base_route_ids: HashSet::new(),
            base_sync_route_ids: HashSet::new(),
            fn_scopes: Vec::new(),
            file_mentions_boto: memchr::memmem::find(ctx.source.as_str().as_bytes(), b"boto")
                .is_some(),
            union_scopes: FxHashSet::default(),
        }
    }

    #[inline]
    pub(super) fn is_first_party_head(&self, head: &str) -> bool {
        if let Some(heads) = self.index.first_party_heads {
            heads.contains(head)
        } else {
            self.head_exists_as_first_party_fs(head)
        }
    }

    /// Reset per-function visit state between followed functions in the same
    /// third-party file while keeping per-file type/def/path caches warm.
    pub(crate) fn reset_for_followed_fn(
        &mut self,
        id: FunctionId,
        param_names: Vec<String>,
        func: &'a ast::StmtFunctionDef,
        enclosing_classes: &[&'a ast::StmtClassDef],
    ) {
        let body = &func.body;
        let returned = visit::names_returned_by(body);
        self.locals = FnLocalState {
            current_fn: Some(id),
            unmodified_params: visit::compute_unmodified_params(&param_names, body),
            nonlocal_or_global_names: concurrency_anti_patterns::nonlocal_or_global_names(body),
            loaded_names: async_anti_patterns::collect_loaded_names(body),
            param_names: param_names.clone(),
            disable_ty_inference: self.is_union_scope(body),
            ..FnLocalState::default()
        };
        self.depths = ControlDepths::default();
        self.inherited = InheritedBindings::default();
        self.class_stack = enclosing_classes
            .iter()
            .map(|c| c.name.as_str().to_string())
            .collect();
        self.class_def_stack = enclosing_classes.to_vec();
        self.fn_stack.clear();
        self.fn_stack.push(func.name.as_str().to_string());
        self.fn_scopes.clear();
        self.fn_scopes.push(FnScope {
            fid: Some(id),
            params: param_names,
            returned,
        });
        self.in_callee_position = false;
        self.in_lambda = false;
        self.skip_lambda_body = false;
        self.consuming_generator = false;
        self.in_eager_offload_arg = false;
        self.pending_with_enter = false;
        self.in_awaited_call = false;
        self.expanding_genexprs.clear();
        self.genexpr_expand_depth = 0;
        self.expanded_genexpr_memo.clear();
        self.genexpr_expand_visits = 0;
        self.occurrence_counter.clear();
        self.memo.reset_per_function();
    }

    pub(crate) fn def_map(
        &self,
    ) -> &std::collections::HashMap<crate::extract::ctx::DefKey, FunctionId> {
        self.def_map
    }

    pub(crate) fn guard_union_loops(&mut self, body: &[ast::Stmt]) -> bool {
        if self.ctx.source.as_str().contains('|') {
            self.union_scopes = crate::extract::timeout::loop_union_scopes(body);
            self.locals.disable_ty_inference = self.is_union_scope(body);
        }
        !self.union_scopes.is_empty()
    }

    fn is_union_scope(&self, body: &[ast::Stmt]) -> bool {
        body.first()
            .is_some_and(|first| self.union_scopes.contains(&first.start()))
    }

    #[inline]
    pub(super) fn inferred_type_cached(
        &self,
        expr: &Expr,
    ) -> Option<ty_python_semantic::types::Type<'db>> {
        if self.locals.disable_ty_inference {
            return None;
        }
        let key = expr as *const Expr as usize;
        if let Some(&cached) = self.memo.inferred_type.borrow().get(&key) {
            return cached;
        }
        let ty = ty_python_semantic::HasType::inferred_type(expr, self.model);
        self.memo.inferred_type.borrow_mut().insert(key, ty);
        ty
    }

    #[inline]
    pub(super) fn inferred_type_expr<T: ty_python_semantic::HasType>(
        &self,
        node: &T,
    ) -> Option<ty_python_semantic::types::Type<'db>> {
        if self.locals.disable_ty_inference {
            return None;
        }
        node.inferred_type(self.model)
    }

    #[inline]
    pub(super) fn definitions_for_attr(
        &self,
        attr: &ast::ExprAttribute,
    ) -> Vec<ty_python_semantic::ResolvedDefinition<'db>> {
        if self.locals.disable_ty_inference {
            return Vec::new();
        }
        ty_python_semantic::definitions_for_attribute(self.model, attr)
    }

    /// Cached `definitions_for_name` (`ResolveAliases`) / `definitions_for_attribute`
    /// for AST-borrowed `&Expr` nodes. Never pass stack-allocated synthetic nodes.
    pub(super) fn resolved_defs_cached(
        &self,
        expr: &Expr,
    ) -> Vec<Option<ty_python_core::definition::Definition<'db>>> {
        if !matches!(expr, Expr::Name(_) | Expr::Attribute(_)) {
            return Vec::new();
        }
        if matches!(expr, Expr::Attribute(_)) && self.locals.disable_ty_inference {
            return Vec::new();
        }
        let key = expr as *const Expr as usize;
        if let Some(cached) = self.memo.resolved_defs.borrow().get(&key) {
            return cached.clone();
        }
        let resolved = match expr {
            Expr::Name(name) => ty_python_semantic::definitions_for_name(
                self.model,
                name.id.as_str(),
                name.into(),
                ty_python_semantic::ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => self.definitions_for_attr(attr),
            _ => Vec::new(),
        };
        let defs: Vec<Option<ty_python_core::definition::Definition<'db>>> =
            resolved.into_iter().map(|r| r.definition()).collect();
        self.memo
            .resolved_defs
            .borrow_mut()
            .insert(key, defs.clone());
        defs
    }

    #[inline]
    pub(super) fn invalidate_ext_qual_cache(&mut self) {
        self.memo.invalidate_ext_qual();
    }

    /// Cached project-relative path for `file` (`None` if outside `project_root` or third-party).
    pub(super) fn def_file_project_rel(&self, file: File) -> Option<String> {
        if let Some(cached) = self.memo.file_project_rel.borrow().get(&file) {
            return cached.clone();
        }
        let computed = match file.path(self.model.db()) {
            FilePath::System(sys) => {
                crate::extract::path::relative_if_under_root(self.ctx.db.project_root(), sys)
            }
            _ => None,
        };
        self.memo
            .file_project_rel
            .borrow_mut()
            .insert(file, computed.clone());
        computed
    }

    /// Cached dotted module name for `def`'s defining file.
    pub(super) fn module_of_def(
        &self,
        def: ty_python_core::definition::Definition<'db>,
    ) -> Option<String> {
        let db = self.model.db();
        let file = def.file(db);
        if let Some(cached) = self.memo.file_module.borrow().get(&file) {
            return cached.clone();
        }
        let computed = crate::extract::helpers::module_of_file(db, file);
        self.memo
            .file_module
            .borrow_mut()
            .insert(file, computed.clone());
        computed
    }

    /// Cached-module qualname resolution for `def`.
    pub(super) fn qualname_from_def(
        &self,
        def: ty_python_core::definition::Definition<'db>,
    ) -> Option<String> {
        let module = self.module_of_def(def)?;
        crate::extract::helpers::qualname_from_definition_with_module(self.model, def, &module)
    }

    pub(super) fn function(&self, id: FunctionId) -> &async_doctor_core::FunctionFact {
        if let Some(base) = self.index.functions_base {
            let base_len = base.len();
            let idx = id.index();
            if idx < base_len {
                return &base[idx];
            }
            return &self.facts.functions[idx - base_len];
        }
        self.facts.function(id)
    }

    pub(super) fn next_function_id(&self) -> FunctionId {
        let base_len = self.index.functions_base.map(|b| b.len()).unwrap_or(0);
        FunctionId((base_len + self.facts.functions.len()) as u32)
    }

    pub(super) fn mark_offload_wrapper(&mut self, id: FunctionId) {
        if let Some(base) = self.index.functions_base {
            let base_len = base.len();
            let idx = id.index();
            if idx < base_len {
                self.base_offload_wrappers.insert(id);
            } else {
                self.facts.functions[idx - base_len].is_offload_wrapper = true;
            }
        } else {
            self.facts.functions[id.index()].is_offload_wrapper = true;
        }
    }

    pub(super) fn record_param_invoke(&mut self, id: FunctionId, param_idx: u32) {
        if let Some(base) = self.index.functions_base {
            let base_len = base.len();
            let idx = id.index();
            if idx < base_len {
                let entry = self
                    .base_invokes_params
                    .entry(id)
                    .or_insert_with(|| base[idx].invokes_params.clone());
                if !entry.contains(&param_idx) {
                    entry.push(param_idx);
                }
            } else {
                let invokes = &mut self.facts.functions[idx - base_len].invokes_params;
                if !invokes.contains(&param_idx) {
                    invokes.push(param_idx);
                }
            }
        } else {
            let invokes = &mut self.facts.functions[id.index()].invokes_params;
            if !invokes.contains(&param_idx) {
                invokes.push(param_idx);
            }
        }
    }

    pub(super) fn mark_imperative_route(&mut self, id: FunctionId) {
        if let Some(base) = self.index.functions_base {
            let base_len = base.len();
            let idx = id.index();
            if idx < base_len {
                let f = &base[idx];
                if f.label == async_doctor_core::EntryLabel::Other {
                    self.base_route_ids.insert(id);
                }
                if !f.is_async {
                    self.base_sync_route_ids.insert(id);
                }
            } else {
                let f = &mut self.facts.functions[idx - base_len];
                if f.label == async_doctor_core::EntryLabel::Other {
                    f.label = async_doctor_core::EntryLabel::Route;
                }
                if !f.is_async {
                    f.is_sync_route = true;
                }
            }
        } else {
            let f = &mut self.facts.functions[id.index()];
            if f.label == async_doctor_core::EntryLabel::Other {
                f.label = async_doctor_core::EntryLabel::Route;
            }
            if !f.is_async {
                f.is_sync_route = true;
            }
        }
    }

    pub(super) fn def_get(&self, key: &DefKey) -> Option<FunctionId> {
        self.def_map
            .get(key)
            .copied()
            .or_else(|| self.index.def_map_base.and_then(|b| b.get(key).copied()))
    }

    /// When inside a nested def, return the enclosing function whose parameter
    /// `name` is — provided every scope between it and the current def returns
    /// the next def (`D(fn) -> wrapper`, `D(fn) -> outer -> wrapper`).
    pub(super) fn enclosing_param_scope(&self, name: &str) -> Option<FunctionId> {
        let n = self.fn_scopes.len();
        if n < 2 {
            return None;
        }
        for i in (0..n - 1).rev() {
            let scope = &self.fn_scopes[i];
            if !scope.params.iter().any(|p| p == name) {
                continue;
            }
            let returned_chain = ((i + 1)..n).all(|j| {
                self.fn_scopes[j - 1]
                    .returned
                    .contains(self.fn_stack[j].as_str())
            });
            if returned_chain {
                return scope.fid;
            }
        }
        None
    }

    /// Inside a nested, returned def: an enclosing function's param forwarded
    /// as the *callable* argument to this callee may make it an inferred
    /// offload wrapper (`D(fn) -> wrapper` calling `real_wrapper(fn)`).
    /// Offload wrappers take the callable first, so only arg 0 counts —
    /// `run_in_threadpool(handler, conn, exc)` forwards `conn` as data.
    /// Checked after merge via [`ProjectFacts::offload_wrapper_refs`].
    pub(super) fn note_forwarded_enclosing_param(
        &mut self,
        call: &'a ast::ExprCall,
        target: async_doctor_core::DecoratorRef,
    ) {
        if self.fn_scopes.len() < 2 {
            return;
        }
        let Some(Expr::Name(n)) = self.effective_offload_callable(call.arguments.args.as_ref(), 0)
        else {
            return;
        };
        if let Some(owner) = self.enclosing_param_scope(n.id.as_str()) {
            self.facts
                .offload_wrapper_refs
                .entry(owner)
                .or_default()
                .push(target);
        }
    }

    pub(super) fn qual_get(&self, key: &(String, String)) -> Option<FunctionId> {
        self.qual_map
            .get(key)
            .copied()
            .or_else(|| self.index.qual_map_base.and_then(|b| b.get(key).copied()))
    }
}
