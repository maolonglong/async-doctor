//! Cohesive state sub-structs extracted from [`super::CallCollector`].
//!
//! Splitting read-only project tables, per-call edge drafts, semantic query
//! memos, control-flow depths, inherited bindings, and function-local state
//! eliminates hidden mutable side-channels and prevents stale-state leaks
//! across nested `def` and followed-function boundaries.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use async_doctor_core::{FunctionFact, FunctionId, LiteralArg, ParamGuard};
use ruff_db::files::File;
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::TextRange;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::extract::constants::ModuleConst;
use crate::extract::ctx::{DefKey, TaskTargets};
use crate::extract::helpers::{NarrowFact, RedisClientFamily};
use crate::sitepkgs::{FollowTarget, PackageMetaMemo};

/// Mutable per-file / per-follow output buffers written by [`super::CallCollector`].
pub(crate) struct CollectorOutputs<'a> {
    pub(crate) facts: &'a mut async_doctor_core::ProjectFacts,
    pub(crate) def_map: &'a mut HashMap<DefKey, FunctionId>,
    pub(crate) qual_map: &'a mut HashMap<(String, String), FunctionId>,
    pub(crate) task_targets: &'a mut TaskTargets,
    pub(crate) follow_targets: &'a mut HashMap<String, FollowTarget>,
    pub(crate) package_meta: &'a mut PackageMetaMemo,
}

/// Read-only pass-1 / project-level tables injected into [`super::CallCollector`].
pub(crate) struct CollectorProjectIndex<'a> {
    /// Optional shared base functions for parallel pass-2 so workers do not
    /// clone the full pass-1 function table per file.
    pub(crate) functions_base: Option<&'a [FunctionFact]>,
    /// Optional shared base for parallel pass-2: lookups fall through here so
    /// the local `def_map` only holds this file's inserts.
    pub(crate) def_map_base: Option<&'a HashMap<DefKey, FunctionId>>,
    pub(crate) qual_map_base: Option<&'a HashMap<(String, String), FunctionId>>,
    pub(crate) property_defs: &'a HashSet<FunctionId>,
    /// Optional set of `@property` / `@cached_property` method names across the
    /// project, letting `maybe_property_get` skip `definitions_for_attribute`
    /// on attributes whose name is never a project property.
    pub(crate) property_names: Option<&'a FxHashSet<String>>,
    /// Precomputed top-level first-party package/module names (avoids per-import `stat`).
    pub(crate) first_party_heads: Option<&'a FxHashSet<String>>,
    /// Precomputed first-party dotted module names (avoids per-import Salsa resolution).
    pub(crate) first_party_modules: Option<&'a FxHashSet<String>>,
    /// Outside-scan-root editable roots — followable like site-packages.
    pub(crate) followable_extra_roots: &'a [PathBuf],
    pub(crate) module_constants: &'a HashMap<String, ModuleConst>,
    /// True during Pass 2 when `def_map` only indexes first-party files under
    /// `project_root` (lets lookups reject third-party definitions before
    /// touching `parsed_module`).
    pub(crate) first_party_only_defs: bool,
    /// False during Pass 2 when neither first-party files nor `site-packages`
    /// mention `boto`, skipping boto receiver/factory probes safely.
    pub(crate) project_has_boto: bool,
    /// When false (third-party follow), skip unresolved-import recording.
    pub(crate) record_unresolved_imports: bool,
}

/// Explicit per-edge call metadata passed directly to `CallCollector::push_edge`.
#[derive(Debug, Clone, Default)]
pub(super) struct CallEdgeDraft {
    pub(super) positional_literals: Vec<Option<LiteralArg>>,
    pub(super) keyword_literals: Vec<(String, Option<LiteralArg>)>,
    pub(super) positional_callables: Vec<Option<FunctionId>>,
    pub(super) positional_externals: Vec<Option<String>>,
    pub(super) positional_constructed_receivers: Vec<Option<String>>,
    pub(super) keyword_callables: Vec<(String, FunctionId)>,
    pub(super) is_awaited: bool,
    pub(super) is_bound_call: bool,
    pub(super) is_offload_wrapper: bool,
    pub(super) callee_is_coroutine: Option<bool>,
    pub(super) constructed_receiver: Option<String>,
}

impl CallEdgeDraft {
    /// Draft for a non-coroutine edge with no extra argument metadata.
    pub(super) fn non_coro() -> Self {
        Self {
            callee_is_coroutine: Some(false),
            ..Self::default()
        }
    }
}

/// Per-file memoization caches for `ty` / `ruff` semantic queries.
#[derive(Default)]
pub(super) struct SemanticMemo<'db> {
    pub(super) file_project_rel: RefCell<FxHashMap<File, Option<String>>>,
    pub(super) file_module: RefCell<FxHashMap<File, Option<String>>>,
    pub(super) post_init: RefCell<FxHashMap<ty_python_core::definition::Definition<'db>, bool>>,
    pub(super) ctor:
        RefCell<FxHashMap<ty_python_core::definition::Definition<'db>, Vec<FunctionId>>>,
    pub(super) inferred_type:
        RefCell<FxHashMap<usize, Option<ty_python_semantic::types::Type<'db>>>>,
    pub(super) resolved_defs:
        RefCell<FxHashMap<usize, Vec<Option<ty_python_core::definition::Definition<'db>>>>>,
    pub(super) ext_qual: FxHashMap<(usize, bool), Option<String>>,
    pub(super) redis_family: FxHashMap<String, Option<RedisClientFamily>>,
    pub(super) last_non_coro_call_ptr: Option<usize>,
    pub(super) last_non_task_call_ptr: Option<usize>,
}

impl SemanticMemo<'_> {
    #[inline]
    pub(super) fn invalidate_ext_qual(&mut self) {
        if !self.ext_qual.is_empty() {
            self.ext_qual.clear();
        }
    }

    pub(super) fn reset_per_function(&mut self) {
        self.ext_qual.clear();
        self.last_non_coro_call_ptr = None;
        self.last_non_task_call_ptr = None;
    }
}

/// Control-flow and execution-guard nesting depths within the active function.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ControlDepths {
    pub(super) dead: u32,
    pub(super) loop_: u32,
    pub(super) branch: u32,
    pub(super) cache_miss: u32,
    pub(super) no_running_loop: u32,
    pub(super) off_loop_thread: u32,
    pub(super) except_handler: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct EphemeralClientBinding {
    pub(super) client_name: &'static str,
    pub(super) ctor_range: TextRange,
    pub(super) ctor_in_loop: bool,
    pub(super) ctor_except_depth: u32,
}

/// Name bindings visible from enclosing module scope into functions (cloned on
/// function entry so local rebinds/shadowing never leak to sibling defs).
#[derive(Debug, Clone, Default)]
pub(super) struct InheritedBindings {
    pub(super) unbounded_queues: FxHashSet<String>,
    pub(super) boto_receivers: FxHashSet<String>,
    pub(super) boto_session_receivers: FxHashSet<String>,
    pub(super) aio_boto_receivers: FxHashSet<String>,
    pub(super) buffer_locals: FxHashSet<String>,
    pub(super) in_memory_archive_receivers: FxHashSet<String>,
    pub(super) in_memory_sqlite_vars: FxHashSet<String>,
    pub(super) nonblocking_socket_vars: FxHashSet<String>,
    pub(super) pipe_fd_vars: FxHashSet<String>,
    pub(super) nonblocking_fd_vars: FxHashSet<String>,
    pub(super) context_locals: FxHashSet<String>,
}

impl InheritedBindings {
    /// Remove a single name from every inherited binding set; returns `true`
    /// when external-qualname-affecting boto bindings changed.
    pub(super) fn remove_name(&mut self, name: &str) -> bool {
        let mut ext_changed = false;
        if !self.unbounded_queues.is_empty() {
            self.unbounded_queues.remove(name);
        }
        if !self.boto_receivers.is_empty() && self.boto_receivers.remove(name) {
            ext_changed = true;
        }
        if !self.boto_session_receivers.is_empty() && self.boto_session_receivers.remove(name) {
            ext_changed = true;
        }
        if !self.aio_boto_receivers.is_empty() && self.aio_boto_receivers.remove(name) {
            ext_changed = true;
        }
        if !self.buffer_locals.is_empty() {
            self.buffer_locals.remove(name);
        }
        if !self.in_memory_archive_receivers.is_empty() {
            self.in_memory_archive_receivers.remove(name);
        }
        if !self.in_memory_sqlite_vars.is_empty() {
            self.in_memory_sqlite_vars.remove(name);
        }
        if !self.nonblocking_socket_vars.is_empty() {
            self.nonblocking_socket_vars.remove(name);
        }
        if !self.pipe_fd_vars.is_empty() {
            self.pipe_fd_vars.remove(name);
        }
        if !self.nonblocking_fd_vars.is_empty() {
            self.nonblocking_fd_vars.remove(name);
        }
        if !self.context_locals.is_empty() {
            self.context_locals.remove(name);
        }
        ext_changed
    }

    /// Remove any bindings shadowed by function parameters; returns `true` when
    /// external-qualname-affecting boto bindings changed.
    pub(super) fn shadow_params(&mut self, params: &[String]) -> bool {
        let mut ext_changed = false;
        for p in params {
            if self.remove_name(p) {
                ext_changed = true;
            }
        }
        ext_changed
    }

    pub(super) fn boto_differs(&self, other: &Self) -> bool {
        self.boto_receivers != other.boto_receivers
            || self.boto_session_receivers != other.boto_session_receivers
            || self.aio_boto_receivers != other.aio_boto_receivers
    }
}

/// Strictly function-local analysis state swapped out on every `def` boundary.
#[derive(Default)]
pub(super) struct FnLocalState<'a> {
    pub(super) current_fn: Option<FunctionId>,
    pub(super) param_names: Vec<String>,
    pub(super) unmodified_params: FxHashSet<String>,
    pub(super) active_param_guards: Vec<ParamGuard>,
    pub(super) lambdas: FxHashMap<String, &'a ast::ExprLambda>,
    pub(super) genexprs: FxHashMap<String, Vec<&'a ast::ExprGenerator>>,
    pub(super) exhausted_generators: FxHashSet<TextRange>,
    pub(super) idle_loop_locals: FxHashSet<String>,
    pub(super) running_loop_locals: FxHashSet<String>,
    pub(super) event_loop_locals: FxHashSet<String>,
    pub(super) async_with_receivers: FxHashMap<String, String>,
    pub(super) narrowed_locals: FxHashMap<String, NarrowFact>,
    pub(super) future_done_receivers: FxHashSet<String>,
    pub(super) wait_call: Option<&'a ast::ExprCall>,
    pub(super) ephemeral_clients: FxHashMap<String, EphemeralClientBinding>,
    pub(super) nonlocal_or_global_names: HashSet<String>,
    pub(super) stateful_sessions: FxHashSet<String>,
    pub(super) partials: FxHashMap<String, &'a Expr>,
    /// Original scheduler, partial and lambda expressions indexed by RHS, not by
    /// the latest name binding: a saved alias may still refer to an older value.
    pub(super) callback_sources: FxHashMap<TextRange, &'a Expr>,
    pub(super) unshared_locks: FxHashMap<String, &'static str>,
    pub(super) loaded_names: FxHashSet<String>,
    /// True when the active function scope contains a loop-carried PEP 604 `|`
    /// cycle in a file with multi-type collections, guarding against
    /// `ty_python_semantic`'s exponential `UnionTypeInstance` blowup.
    pub(super) disable_ty_inference: bool,
}

/// Zero-copy view over either a direct [`ast::ExprCall`] or an unwrapped
/// `functools.partial` / callback / `iter(fn, sentinel)` invocation so every
/// `&Expr` retains its original AST `NodeIndex` and pointer identity.
pub(crate) trait CallLike {
    fn func_expr(&self) -> &Expr;
    fn arg_len(&self) -> usize;
    fn arg_at(&self, idx: usize) -> Option<&Expr>;
    fn kw_len(&self) -> usize;
    fn kw_at(&self, idx: usize) -> &ast::Keyword;

    fn arg_last(&self) -> Option<&Expr> {
        self.arg_len().checked_sub(1).and_then(|i| self.arg_at(i))
    }

    fn has_kw_unpack(&self) -> bool {
        (0..self.kw_len()).any(|i| self.kw_at(i).arg.is_none())
    }

    fn has_star_arg_from(&self, offset: usize) -> bool {
        (offset..self.arg_len()).any(|i| matches!(self.arg_at(i), Some(Expr::Starred(_))))
    }

    fn find_kw_value(&self, name: &str) -> Option<&Expr> {
        (0..self.kw_len()).find_map(|i| {
            let kw = self.kw_at(i);
            (kw.arg.as_ref().map(|a| a.as_str()) == Some(name)).then_some(&kw.value)
        })
    }

    /// Match `ast::Arguments::find_argument_value(name, position)`: positional
    /// before any `*args` unpacking, otherwise keyword `name`.
    fn find_arg_value(&self, name: &str, position: usize) -> Option<&Expr> {
        let mut i = 0;
        while i <= position {
            match self.arg_at(i) {
                Some(Expr::Starred(_)) | None => break,
                Some(expr) if i == position => return Some(expr),
                Some(_) => i += 1,
            }
        }
        self.find_kw_value(name)
    }
}

impl CallLike for ast::ExprCall {
    fn func_expr(&self) -> &Expr {
        &self.func
    }
    fn arg_len(&self) -> usize {
        self.arguments.args.len()
    }
    fn arg_at(&self, idx: usize) -> Option<&Expr> {
        self.arguments.args.get(idx)
    }
    fn kw_len(&self) -> usize {
        self.arguments.keywords.len()
    }
    fn kw_at(&self, idx: usize) -> &ast::Keyword {
        &self.arguments.keywords[idx]
    }
}

pub(crate) struct UnwrappedCall<'s> {
    pub(crate) func: &'s Expr,
    pub(crate) args: &'s [&'s Expr],
    pub(crate) keywords: &'s [&'s ast::Keyword],
}

impl CallLike for UnwrappedCall<'_> {
    fn func_expr(&self) -> &Expr {
        self.func
    }
    fn arg_len(&self) -> usize {
        self.args.len()
    }
    fn arg_at(&self, idx: usize) -> Option<&Expr> {
        self.args.get(idx).copied()
    }
    fn kw_len(&self) -> usize {
        self.keywords.len()
    }
    fn kw_at(&self, idx: usize) -> &ast::Keyword {
        self.keywords[idx]
    }
}
