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
mod thread_guards;
mod visit;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use async_doctor_core::{FunctionId, LiteralArg, ParamGuard, ProjectFacts};
use ruff_db::files::{File, FilePath};
use ruff_python_ast::{self as ast, Expr};
use ruff_text_size::TextRange;
use rustc_hash::{FxHashMap, FxHashSet};
use ty_python_semantic::SemanticModel;

use crate::sitepkgs::{FollowTarget, PackageMetaMemo};

use super::constants::ModuleConst;
use super::ctx::{DefKey, FileCtx, TaskTargets};

pub(crate) struct CallCollector<'a, 'db> {
    // Injected refs — set via [`CallCollector::new`]. Visit-state fields default
    // there so pass2/follow do not re-list every counter and HashSet.
    pub(super) ctx: &'a FileCtx<'db>,
    pub(super) model: &'a SemanticModel<'db>,
    pub(super) facts: &'a mut ProjectFacts,
    /// Optional shared base functions for parallel pass-2 so workers do not
    /// clone the full pass-1 function table per file.
    pub(super) functions_base: Option<&'a [async_doctor_core::FunctionFact]>,
    /// True during Pass 2 when `def_map` only indexes first-party files under
    /// `project_root` (lets lookups reject third-party definitions before
    /// touching `parsed_module`).
    pub(super) first_party_only_defs: bool,
    pub(super) def_map: &'a mut HashMap<DefKey, FunctionId>,
    /// Optional shared base for parallel pass-2: lookups fall through here so
    /// `def_map` only holds this file's inserts (no per-file full-map clone).
    pub(super) def_map_base: Option<&'a HashMap<DefKey, FunctionId>>,
    pub(super) qual_map: &'a mut HashMap<(String, String), FunctionId>,
    pub(super) qual_map_base: Option<&'a HashMap<(String, String), FunctionId>>,
    /// Optional set of `@property` / `@cached_property` method names across the
    /// project, letting `maybe_property_get` skip `definitions_for_attribute`
    /// on attributes whose name is never a project property.
    pub(super) property_names: Option<&'a FxHashSet<String>>,
    /// False during Pass 2 when neither first-party files nor `site-packages`
    /// mention `boto`, skipping boto receiver/factory probes safely.
    pub(super) project_has_boto: bool,
    pub(super) property_defs: &'a HashSet<FunctionId>,
    pub(super) task_targets: &'a mut TaskTargets,
    pub(super) follow_targets: &'a mut HashMap<String, FollowTarget>,
    pub(super) package_meta: &'a mut PackageMetaMemo,
    /// Outside-scan-root editable roots — followable like site-packages.
    pub(super) followable_extra_roots: &'a [PathBuf],
    /// When false (third-party follow), skip unresolved-import recording.
    pub(super) record_unresolved_imports: bool,
    pub(super) module_constants: &'a HashMap<String, ModuleConst>,
    pub(super) current_fn: Option<FunctionId>,
    pub(super) current_param_names: Vec<String>,
    pub(super) class_stack: Vec<String>,
    pub(super) class_def_stack: Vec<&'a ast::StmtClassDef>,
    pub(super) fn_stack: Vec<String>,
    pub(super) dead_depth: u32,
    pub(super) loop_depth: u32,
    pub(super) branch_depth: u32,
    pub(super) cache_miss_depth: u32,
    /// Depth under a "no running event loop" guard (see [`ConditionTag::NoRunningLoopGuard`]).
    pub(super) no_running_loop_depth: u32,
    /// Depth under a proven off-loop-thread guard (`x != threading.get_ident()`, …).
    /// Blocking calls here do not starve the event loop — skip recording.
    pub(super) off_loop_thread_depth: u32,
    /// Try-body saw `get_running_loop` / `get_event_loop` (for except-RuntimeError tagging).
    pub(super) try_saw_get_loop: bool,
    pub(super) active_param_guards: Vec<ParamGuard>,
    /// True while visiting an expression that consumes a generator.
    pub(super) consuming_generator: bool,
    /// Creation sites fully consumed by an unconditional local/awaited offload.
    pub(super) exhausted_generators: FxHashSet<TextRange>,
    pub(super) in_lambda: bool,
    /// When true, the enclosing lambda was passed to an offload boundary.
    pub(super) skip_lambda_body: bool,
    /// True while visiting `call.func` — suppress PropertyGet on that Attribute.
    pub(super) in_callee_position: bool,
    /// When true, the *next* recorded Call edge is the direct operand of
    /// `await` / `async for` iter / `async with` context (nested arg calls are not).
    pub(super) pending_is_awaited: bool,
    pub(super) pending_is_bound_call: bool,
    /// When true, the next Call edge is a `with` context Call (e.g. `Engine.begin()`).
    pub(super) pending_with_enter: bool,
    /// True while visiting an eagerly-evaluated offload argument (`to_thread(f())`).
    pub(super) in_eager_offload_arg: bool,
    /// Locals bound by `async with <asyncio-redis> as name` → receiver type qual.
    pub(super) async_with_receivers: FxHashMap<String, String>,
    /// Memo: receiver type qualname → redis client family (avoids repeat MRO walks).
    pub(super) redis_family_memo:
        FxHashMap<String, Option<crate::extract::helpers::RedisClientFamily>>,
    pub(super) occurrence_counter: FxHashMap<(FunctionId, String), u32>,
    /// Literals for the call currently being recorded (set by handle_call).
    pub(super) pending_literals: Vec<Option<LiteralArg>>,
    pub(super) pending_keyword_literals: Vec<(String, Option<LiteralArg>)>,
    /// Positional callables for the call currently being recorded.
    pub(super) pending_callables: Vec<Option<FunctionId>>,
    /// Positional external qualnames for the call currently being recorded.
    pub(super) pending_externals: Vec<Option<String>>,
    /// Positional constructed client roots for the call currently being recorded.
    pub(super) pending_constructed_receivers: Vec<Option<String>>,
    /// Constructed client root for the callee attribute chain (when recording).
    pub(super) pending_constructed_receiver: Option<String>,
    /// Keyword callables for the call currently being recorded.
    pub(super) pending_keyword_callables: Vec<(String, FunctionId)>,
    /// Cheap type narrowing from `isinstance` / `is not None` in the current branch.
    pub(super) narrowed_locals: FxHashMap<String, crate::extract::helpers::NarrowFact>,
    /// Local name → lambda assigned in the current function.
    pub(super) local_lambdas: FxHashMap<String, &'a ast::ExprLambda>,
    /// Local name → stack of generator expressions (oldest → newest).
    /// Self-reassignment keeps prior bindings so
    /// `out = (sleep…); out = (x for x in out)` still expands the sleep body.
    pub(super) local_genexprs: FxHashMap<String, Vec<&'a ast::ExprGenerator>>,
    /// Genexprs currently being expanded while consuming (cycle guard for
    /// `out = (x for x in out)` then `tuple(out)`).
    pub(super) expanding_genexprs: FxHashSet<*const ast::ExprGenerator>,
    /// Nesting depth of genexpr expansions (hard cap beyond the pointer set).
    pub(super) genexpr_expand_depth: u32,
    /// Genexprs already expanded under the *current* top-level consume
    /// (cleared when `genexpr_expand_depth` returns to 0). Dedupes fan-out
    /// like `g = (a for a in prev for b in prev)` so expansion stays linear.
    pub(super) expanded_genexpr_memo: FxHashSet<*const ast::ExprGenerator>,
    /// Genexpr body visits under the current top-level consume (hard budget).
    pub(super) genexpr_expand_visits: u32,
    /// Locals bound only when no event loop is running (ternary / idle-loop helper).
    /// `if name is not None:` (or truthy `if name:`) is a [`ConditionTag::NoRunningLoopGuard`].
    pub(super) idle_loop_locals: FxHashSet<String>,
    /// Function/method names whose body returns a loop only when it is not running.
    pub(super) idle_loop_helpers: HashSet<String>,
    /// Names bound to an unbounded `queue.Queue()` / `Queue(maxsize<=0)`.
    /// `put` on these never blocks.
    pub(super) unbounded_queues: FxHashSet<String>,
    /// Names bound from `boto3.client` / `boto3.resource` (module or local).
    /// Dynamic client methods often have no stubs — track syntactically.
    pub(super) boto_receivers: FxHashSet<String>,
    /// Names bound from sync `boto3.Session()` — `.client` / `.resource` on these
    /// are factories even when stubs do not resolve the attribute.
    pub(super) boto_session_receivers: FxHashSet<String>,
    /// Names rooted in `aioboto3` / `aiobotocore` (Session, client, resource).
    /// Never treated as sync boto receivers for AWS-op synthesis.
    pub(super) aio_boto_receivers: FxHashSet<String>,
    /// Locals assigned from `asyncio.get_running_loop()` (incl. `= None` after
    /// `except RuntimeError`). Early-return `if name is not None` only guards
    /// when the name is in this set.
    pub(super) running_loop_locals: FxHashSet<String>,
    /// Locals assigned from `asyncio.get_event_loop()`. Early-return only when
    /// combined with `.is_running()` (not bare `is not None`).
    pub(super) event_loop_locals: FxHashSet<String>,
    /// Locals bound to `io.BytesIO` / `StringIO` (syntactic + typed).
    pub(super) buffer_locals: FxHashSet<String>,
    /// Archive handles opened on an in-memory buffer (`ZipFile(BytesIO())`, …).
    pub(super) in_memory_archive_receivers: FxHashSet<String>,
    /// Local receiver paths proven complete by the actual concurrent Future
    /// `done` method. Explicit writes invalidate them; only the actual Future
    /// `result` and `exception` methods can use the exemption.
    pub(super) future_done_receivers: FxHashSet<String>,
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
    pub(super) fn_scopes: Vec<FnScope>,
    /// Local HTTP clients (`httpx.AsyncClient` / `aiohttp.ClientSession`) bound
    /// in the current function body: `name -> (client_kind, ctor_range, in_loop)`.
    pub(super) local_ephemeral_clients: FxHashMap<String, (&'static str, TextRange, bool)>,
    /// `global` / `nonlocal` names declared in the current function body.
    pub(super) nonlocal_or_global_names: HashSet<String>,
    /// Locals bound to stateful async DB sessions/connections in the current function.
    pub(super) local_stateful_sessions: FxHashSet<String>,
    /// Locals bound to `:memory:` / `mode=memory` `sqlite3` connections or cursors.
    pub(super) in_memory_sqlite_vars: FxHashSet<String>,
    /// Locals bound to `socket.socket` instances proven in non-blocking mode.
    pub(super) nonblocking_socket_vars: FxHashSet<String>,
    /// Names bound by tuple-unpacking `os.pipe()` / `os.pipe2(...)`.
    pub(super) pipe_fd_vars: FxHashSet<String>,
    /// Pipe fds proven non-blocking: `os.pipe2` pair created with
    /// `O_NONBLOCK`, or a `pipe_fd_vars` name after `os.set_blocking(fd, False)`.
    pub(super) nonblocking_fd_vars: FxHashSet<String>,
    /// Local name -> unwrapped callable expression from `functools.partial(...)`.
    pub(super) local_partials: FxHashMap<String, &'a Expr>,
    /// Locals bound to `contextvars.copy_context()` / `contextvars.Context()`.
    pub(super) context_locals: FxHashSet<String>,
    /// Function-local async lock/semaphore bindings proven unshared across closures/calls.
    pub(super) unshared_local_locks: FxHashMap<String, &'static str>,
    /// Per-file memo: `File -> Option<project-relative path>` (`None` when outside `project_root`).
    pub(super) file_project_rel_cache: RefCell<FxHashMap<File, Option<String>>>,
    /// Per-file memo: `File -> Option<dotted module name>`.
    pub(super) file_module_cache: RefCell<FxHashMap<File, Option<String>>>,
    /// Per-file memo: class `Definition` -> whether `@dataclass`/`@attrs` enables `__post_init__`.
    pub(super) post_init_cache:
        RefCell<FxHashMap<ty_python_core::definition::Definition<'db>, bool>>,
    /// Per-file memo: class `Definition` -> resolved constructor `FunctionId`s.
    pub(super) ctor_cache:
        RefCell<FxHashMap<ty_python_core::definition::Definition<'db>, Vec<FunctionId>>>,
    /// Per-file memo: AST `&Expr` pointer -> `inferred_type(model)` result.
    pub(super) inferred_type_cache:
        RefCell<FxHashMap<usize, Option<ty_python_semantic::types::Type<'db>>>>,
    /// Per-file memo: AST `&Expr` pointer -> `definitions_for_name`/`definitions_for_attribute`
    /// (`ResolveAliases`) mapped to each target's `Option<Definition>`.
    pub(super) resolved_defs_cache:
        RefCell<FxHashMap<usize, Vec<Option<ty_python_core::definition::Definition<'db>>>>>,
    /// Parameters of `current_fn` that are never written or shadowed in the function body.
    pub(super) unmodified_params: FxHashSet<String>,
    /// Memoized `external_qualname` results for AST nodes in the current receiver-binding state.
    pub(super) ext_qual_cache: FxHashMap<(usize, bool), Option<String>>,
    /// True if the current file's source mentions `boto` (fast pre-filter for boto synthesis).
    pub(super) file_mentions_boto: bool,
    /// Precomputed top-level first-party package/module names (avoids per-import `stat`).
    pub(super) first_party_heads: Option<&'a FxHashSet<String>>,
    /// Precomputed first-party dotted module names (avoids per-import Salsa resolution).
    pub(super) first_party_modules: Option<&'a FxHashSet<String>>,
    /// AST pointer of the most recent `ExprCall` proven non-coroutine during `handle_call`
    /// (lets `Stmt::Expr` skip redundant `maybe_record_unawaited_coroutine` queries).
    pub(super) last_non_coro_call_ptr: Option<usize>,
    /// True if the call at `last_non_coro_call_ptr` was also proven not to be a dangling task.
    pub(super) last_non_task_call_ptr: Option<usize>,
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
    /// Build a collector with empty visit state. Callers override `current_fn` /
    /// `current_param_names` when following into a known function body.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        ctx: &'a FileCtx<'db>,
        model: &'a SemanticModel<'db>,
        facts: &'a mut ProjectFacts,
        def_map: &'a mut HashMap<DefKey, FunctionId>,
        def_map_base: Option<&'a HashMap<DefKey, FunctionId>>,
        qual_map: &'a mut HashMap<(String, String), FunctionId>,
        qual_map_base: Option<&'a HashMap<(String, String), FunctionId>>,
        property_defs: &'a HashSet<FunctionId>,
        task_targets: &'a mut TaskTargets,
        follow_targets: &'a mut HashMap<String, FollowTarget>,
        package_meta: &'a mut PackageMetaMemo,
        followable_extra_roots: &'a [PathBuf],
        record_unresolved_imports: bool,
        module_constants: &'a HashMap<String, ModuleConst>,
    ) -> Self {
        Self {
            ctx,
            model,
            facts,
            functions_base: None,
            first_party_only_defs: false,
            def_map,
            def_map_base,
            qual_map,
            qual_map_base,
            property_names: None,
            project_has_boto: true,
            property_defs,
            task_targets,
            follow_targets,
            package_meta,
            followable_extra_roots,
            record_unresolved_imports,
            module_constants,
            current_fn: None,
            current_param_names: Vec::new(),
            class_stack: Vec::new(),
            class_def_stack: Vec::new(),
            fn_stack: Vec::new(),
            dead_depth: 0,
            loop_depth: 0,
            branch_depth: 0,
            cache_miss_depth: 0,
            no_running_loop_depth: 0,
            off_loop_thread_depth: 0,
            try_saw_get_loop: false,
            active_param_guards: Vec::new(),
            consuming_generator: false,
            exhausted_generators: FxHashSet::default(),
            in_lambda: false,
            skip_lambda_body: false,
            in_callee_position: false,
            pending_is_awaited: false,
            pending_is_bound_call: false,
            pending_with_enter: false,
            in_eager_offload_arg: false,
            async_with_receivers: FxHashMap::default(),
            redis_family_memo: FxHashMap::default(),
            occurrence_counter: FxHashMap::default(),
            pending_literals: Vec::new(),
            pending_keyword_literals: Vec::new(),
            pending_callables: Vec::new(),
            pending_externals: Vec::new(),
            pending_constructed_receivers: Vec::new(),
            pending_constructed_receiver: None,
            pending_keyword_callables: Vec::new(),
            narrowed_locals: FxHashMap::default(),
            local_lambdas: FxHashMap::default(),
            local_genexprs: FxHashMap::default(),
            expanding_genexprs: FxHashSet::default(),
            genexpr_expand_depth: 0,
            expanded_genexpr_memo: FxHashSet::default(),
            genexpr_expand_visits: 0,
            idle_loop_locals: FxHashSet::default(),
            idle_loop_helpers: HashSet::new(),
            unbounded_queues: FxHashSet::default(),
            boto_receivers: FxHashSet::default(),
            boto_session_receivers: FxHashSet::default(),
            aio_boto_receivers: FxHashSet::default(),
            running_loop_locals: FxHashSet::default(),
            event_loop_locals: FxHashSet::default(),
            buffer_locals: FxHashSet::default(),
            in_memory_archive_receivers: FxHashSet::default(),
            future_done_receivers: FxHashSet::default(),
            base_offload_wrappers: HashSet::new(),
            base_invokes_params: HashMap::new(),
            base_route_ids: HashSet::new(),
            base_sync_route_ids: HashSet::new(),
            fn_scopes: Vec::new(),
            local_ephemeral_clients: FxHashMap::default(),
            nonlocal_or_global_names: HashSet::new(),
            local_stateful_sessions: FxHashSet::default(),
            in_memory_sqlite_vars: FxHashSet::default(),
            nonblocking_socket_vars: FxHashSet::default(),
            pipe_fd_vars: FxHashSet::default(),
            nonblocking_fd_vars: FxHashSet::default(),
            local_partials: FxHashMap::default(),
            context_locals: FxHashSet::default(),
            unshared_local_locks: FxHashMap::default(),
            file_project_rel_cache: RefCell::new(FxHashMap::default()),
            file_module_cache: RefCell::new(FxHashMap::default()),
            post_init_cache: RefCell::new(FxHashMap::default()),
            ctor_cache: RefCell::new(FxHashMap::default()),
            inferred_type_cache: RefCell::new(FxHashMap::default()),
            resolved_defs_cache: RefCell::new(FxHashMap::default()),
            unmodified_params: FxHashSet::default(),
            ext_qual_cache: FxHashMap::default(),
            file_mentions_boto: memchr::memmem::find(ctx.source.as_str().as_bytes(), b"boto")
                .is_some(),
            first_party_heads: None,
            first_party_modules: None,
            last_non_coro_call_ptr: None,
            last_non_task_call_ptr: None,
        }
    }

    #[inline]
    pub(super) fn is_first_party_head(&self, head: &str) -> bool {
        if let Some(heads) = self.first_party_heads {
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
        body: &[ast::Stmt],
    ) {
        self.current_fn = Some(id);
        self.unmodified_params = visit::compute_unmodified_params(&param_names, body);
        self.current_param_names = param_names;
        self.class_stack.clear();
        self.class_def_stack.clear();
        self.fn_stack.clear();
        self.dead_depth = 0;
        self.loop_depth = 0;
        self.branch_depth = 0;
        self.cache_miss_depth = 0;
        self.no_running_loop_depth = 0;
        self.off_loop_thread_depth = 0;
        self.try_saw_get_loop = false;
        self.in_callee_position = false;
        self.in_lambda = false;
        self.skip_lambda_body = false;
        self.consuming_generator = false;
        self.in_eager_offload_arg = false;
        self.pending_with_enter = false;
        self.pending_is_awaited = false;
        self.pending_is_bound_call = false;
        self.pending_literals.clear();
        self.pending_keyword_literals.clear();
        self.active_param_guards.clear();
        self.pending_callables.clear();
        self.pending_externals.clear();
        self.pending_constructed_receivers.clear();
        self.pending_constructed_receiver = None;
        self.pending_keyword_callables.clear();
        self.narrowed_locals.clear();
        self.local_lambdas.clear();
        self.local_genexprs.clear();
        self.expanding_genexprs.clear();
        self.genexpr_expand_depth = 0;
        self.expanded_genexpr_memo.clear();
        self.genexpr_expand_visits = 0;
        self.idle_loop_locals.clear();
        self.unbounded_queues.clear();
        self.boto_receivers.clear();
        self.boto_session_receivers.clear();
        self.aio_boto_receivers.clear();
        self.running_loop_locals.clear();
        self.event_loop_locals.clear();
        self.buffer_locals.clear();
        self.in_memory_archive_receivers.clear();
        self.future_done_receivers.clear();
        self.fn_scopes.clear();
        self.local_ephemeral_clients.clear();
        self.nonlocal_or_global_names.clear();
        self.local_stateful_sessions.clear();
        self.in_memory_sqlite_vars.clear();
        self.nonblocking_socket_vars.clear();
        self.pipe_fd_vars.clear();
        self.nonblocking_fd_vars.clear();
        self.local_partials.clear();
        self.context_locals.clear();
        self.unshared_local_locks.clear();
        self.occurrence_counter.clear();
        self.ext_qual_cache.clear();
        self.last_non_coro_call_ptr = None;
        self.last_non_task_call_ptr = None;
    }

    #[inline]
    pub(super) fn inferred_type_cached(
        &self,
        expr: &Expr,
    ) -> Option<ty_python_semantic::types::Type<'db>> {
        let key = expr as *const Expr as usize;
        if let Some(&cached) = self.inferred_type_cache.borrow().get(&key) {
            return cached;
        }
        let ty = ty_python_semantic::HasType::inferred_type(expr, self.model);
        self.inferred_type_cache.borrow_mut().insert(key, ty);
        ty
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
        let key = expr as *const Expr as usize;
        if let Some(cached) = self.resolved_defs_cache.borrow().get(&key) {
            return cached.clone();
        }
        let resolved = match expr {
            Expr::Name(name) => ty_python_semantic::definitions_for_name(
                self.model,
                name.id.as_str(),
                name.into(),
                ty_python_semantic::ImportAliasResolution::ResolveAliases,
            ),
            Expr::Attribute(attr) => {
                ty_python_semantic::definitions_for_attribute(self.model, attr)
            }
            _ => Vec::new(),
        };
        let defs: Vec<Option<ty_python_core::definition::Definition<'db>>> =
            resolved.into_iter().map(|r| r.definition()).collect();
        self.resolved_defs_cache
            .borrow_mut()
            .insert(key, defs.clone());
        defs
    }

    #[inline]
    pub(super) fn invalidate_ext_qual_cache(&mut self) {
        if !self.ext_qual_cache.is_empty() {
            self.ext_qual_cache.clear();
        }
    }

    /// Cached project-relative path for `file` (`None` if outside `project_root` or third-party).
    pub(super) fn def_file_project_rel(&self, file: File) -> Option<String> {
        if let Some(cached) = self.file_project_rel_cache.borrow().get(&file) {
            return cached.clone();
        }
        let computed = match file.path(self.model.db()) {
            FilePath::System(sys) => {
                crate::extract::path::relative_if_under_root(self.ctx.db.project_root(), sys)
            }
            _ => None,
        };
        self.file_project_rel_cache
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
        if let Some(cached) = self.file_module_cache.borrow().get(&file) {
            return cached.clone();
        }
        let computed = crate::extract::helpers::module_of_file(db, file);
        self.file_module_cache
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
        if let Some(base) = self.functions_base {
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
        let base_len = self.functions_base.map(|b| b.len()).unwrap_or(0);
        FunctionId((base_len + self.facts.functions.len()) as u32)
    }

    pub(super) fn mark_offload_wrapper(&mut self, id: FunctionId) {
        if let Some(base) = self.functions_base {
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
        if let Some(base) = self.functions_base {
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
        if let Some(base) = self.functions_base {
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
            .or_else(|| self.def_map_base.and_then(|b| b.get(key).copied()))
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
            .or_else(|| self.qual_map_base.and_then(|b| b.get(key).copied()))
    }
}
