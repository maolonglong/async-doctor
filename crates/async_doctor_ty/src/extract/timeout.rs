//! Per-file Salsa cancellation watchdog for pathological `ty` type inference.
//!
//! Certain Python patterns (such as loop-recursive PEP 604 `|` union building)
//! can cause exponential fixpoint blowup inside `ty_python_semantic`. Each
//! worker holds its own `ZalsaLocal`, so cancelling its `salsa::CancellationToken`
//! unwinds only that worker with `salsa::Cancelled::Local` without poisoning the
//! shared Salsa memo table or affecting other workers.

use std::any::Any;
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ruff_python_ast as ast;
use ruff_python_ast::helpers::any_over_expr;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextSize};
use rustc_hash::FxHashSet;
use salsa::{CancellationToken, Database as _};

use crate::db::AsyncDoctorDb;

/// Default wall-clock budget for extracting a single Python file (10 seconds).
/// Override via `ASYNC_DOCTOR_FILE_TIMEOUT_MS` (`0` disables the watchdog).
pub(crate) const DEFAULT_FILE_TIMEOUT_MS: u64 = 10_000;

const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) fn file_timeout() -> Option<Duration> {
    match std::env::var("ASYNC_DOCTOR_FILE_TIMEOUT_MS") {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(0) => None,
            Ok(ms) => Some(Duration::from_millis(ms)),
            Err(_) => Some(Duration::from_millis(DEFAULT_FILE_TIMEOUT_MS)),
        },
        Err(_) => Some(Duration::from_millis(DEFAULT_FILE_TIMEOUT_MS)),
    }
}

pub(crate) fn is_salsa_cancelled(payload: &Box<dyn Any + Send>) -> bool {
    payload.downcast_ref::<salsa::Cancelled>().is_some()
}

struct WatchdogState {
    slots: Vec<Mutex<Option<(Instant, CancellationToken)>>>,
    stopped: Mutex<bool>,
    cvar: Condvar,
}

/// Lightweight single-thread watchdog that cancels worker-local Salsa tokens
/// when a single file exceeds [`file_timeout`]. Joins cleanly on [`Drop`].
pub(crate) struct FileWatchdog {
    timeout: Option<Duration>,
    state: Option<Arc<WatchdogState>>,
    handle: Option<JoinHandle<()>>,
}

impl FileWatchdog {
    pub(crate) fn start(worker_count: usize) -> Self {
        let timeout = file_timeout();
        let Some(_) = timeout else {
            return Self {
                timeout: None,
                state: None,
                handle: None,
            };
        };
        if worker_count == 0 {
            return Self {
                timeout,
                state: None,
                handle: None,
            };
        }
        let slots = (0..worker_count).map(|_| Mutex::new(None)).collect();
        let state = Arc::new(WatchdogState {
            slots,
            stopped: Mutex::new(false),
            cvar: Condvar::new(),
        });
        let bg = Arc::clone(&state);
        let handle = std::thread::Builder::new()
            .name("async-doctor-watchdog".into())
            .spawn(move || {
                let mut stopped = bg.stopped.lock().unwrap();
                while !*stopped {
                    let (guard, _) = bg.cvar.wait_timeout(stopped, POLL_INTERVAL).unwrap();
                    stopped = guard;
                    if *stopped {
                        break;
                    }
                    let now = Instant::now();
                    for slot in &bg.slots {
                        let guard = slot.lock().unwrap();
                        if let Some((deadline, ref token)) = *guard
                            && now >= deadline
                        {
                            token.cancel();
                        }
                    }
                }
            })
            .ok();
        Self {
            timeout,
            state: handle.as_ref().map(|_| state),
            handle,
        }
    }

    pub(crate) fn timeout_ms(&self) -> u128 {
        self.timeout
            .map_or(u128::from(DEFAULT_FILE_TIMEOUT_MS), |d| d.as_millis())
    }

    /// Arm slot `slot` with `db`'s local cancellation token.
    pub(crate) fn arm(&self, slot: usize, db: &AsyncDoctorDb) -> Option<CancellationToken> {
        let (Some(timeout), Some(state)) = (self.timeout, &self.state) else {
            return None;
        };
        let token = db.cancellation_token();
        let deadline = Instant::now() + timeout;
        *state.slots[slot].lock().unwrap() = Some((deadline, token.clone()));
        Some(token)
    }

    /// Disarm slot `slot`. Once this returns, the watchdog will never cancel the
    /// previously armed token again; the caller should still check
    /// `token.is_cancelled()` in case cancellation raced just before disarming.
    pub(crate) fn disarm(&self, slot: usize) {
        if let Some(state) = &self.state {
            *state.slots[slot].lock().unwrap() = None;
        }
    }
}

impl Drop for FileWatchdog {
    fn drop(&mut self) {
        if let Some(state) = &self.state {
            *state.stopped.lock().unwrap() = true;
            state.cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Minimum distinct type/class-like literals in a single container that can
/// trigger `ty_python_semantic`'s exponential PEP 604 `|` loop union blowup.
const TYPE_COLLECTION_THRESHOLD: usize = 4;

fn is_builtin_type_name(name: &str) -> bool {
    matches!(
        name,
        "str"
            | "int"
            | "float"
            | "bool"
            | "list"
            | "dict"
            | "set"
            | "tuple"
            | "bytes"
            | "object"
            | "complex"
            | "frozenset"
            | "bytearray"
            | "memoryview"
            | "type"
            | "Any"
    )
}

fn type_like_key(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::NoneLiteral(_) => Some("None"),
        Expr::Name(n) => {
            let id = n.id.as_str();
            if is_builtin_type_name(id)
                || id.starts_with(|c: char| c.is_ascii_uppercase())
                    && id.chars().any(|c| c.is_ascii_lowercase())
            {
                Some(id)
            } else {
                None
            }
        }
        Expr::Subscript(s) => type_like_key(&s.value),
        _ => None,
    }
}

fn exprs_form_type_collection<'a>(exprs: impl Iterator<Item = &'a Expr>) -> bool {
    let mut distinct: HashSet<&'a str> = HashSet::new();
    for expr in exprs {
        if let Some(key) = type_like_key(expr) {
            distinct.insert(key);
            if distinct.len() >= TYPE_COLLECTION_THRESHOLD {
                return true;
            }
        }
    }
    false
}

/// Follow type collections through local lookups and closure captures without
/// asking ty to infer the very union that can exhaust its fixpoint budget.
#[derive(Default)]
struct UnionLoops<'a> {
    sources: FxHashSet<&'a str>,
    in_loop: bool,
    limited: bool,
    scopes: FxHashSet<TextSize>,
}

impl<'a> UnionLoops<'a> {
    fn carries_types(&self, value: &Expr) -> bool {
        match value {
            Expr::Name(n) => self.sources.contains(n.id.as_str()),
            Expr::Subscript(s) => self.carries_types(&s.value),
            Expr::Call(c) => matches!(c.func.as_ref(), Expr::Attribute(a)
                if matches!(a.attr.as_str(), "get" | "values" | "pop") && self.carries_types(&a.value)),
            Expr::If(i) => self.carries_types(&i.body) || self.carries_types(&i.orelse),
            Expr::BinOp(b) if b.op == ast::Operator::BitOr => {
                self.carries_types(&b.left) || self.carries_types(&b.right)
            }
            Expr::Dict(d) => exprs_form_type_collection(d.items.iter().map(|i| &i.value)),
            Expr::List(l) => exprs_form_type_collection(l.elts.iter()),
            Expr::Tuple(t) => exprs_form_type_collection(t.elts.iter()),
            Expr::Set(s) => exprs_form_type_collection(s.elts.iter()),
            _ => false,
        }
    }

    fn assign(&mut self, target: &'a Expr, value: &Expr) {
        let Expr::Name(name) = target else { return };
        if !self.carries_types(value) {
            self.sources.remove(name.id.as_str());
            return;
        }
        if self.in_loop
            && any_over_expr(value, |e| {
                matches!(e, Expr::BinOp(b) if b.op == ast::Operator::BitOr
                && any_over_expr(e, |item| matches!(item, Expr::Name(n) if n.id == name.id))
                && self.carries_types(e))
            })
        {
            self.limited = true;
        }
        self.sources.insert(name.id.as_str());
    }

    fn scope(&mut self, body: &'a [Stmt]) {
        self.visit_body(body);
        if self.limited
            && let Some(first) = body.first()
        {
            self.scopes.insert(first.start());
        }
    }
}

impl<'a> Visitor<'a> for UnionLoops<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Named(n) => {
                self.assign(&n.target, &n.value);
                ruff_python_ast::visitor::walk_expr(self, expr);
            }
            Expr::ListComp(c) => {
                self.visit_comp_generators(&c.generators, Some(c.elt.as_ref()), None)
            }
            Expr::SetComp(c) => {
                self.visit_comp_generators(&c.generators, Some(c.elt.as_ref()), None)
            }
            Expr::Generator(c) => {
                self.visit_comp_generators(&c.generators, Some(c.elt.as_ref()), None)
            }
            Expr::DictComp(c) => {
                self.visit_comp_generators(&c.generators, c.key.as_deref(), Some(c.value.as_ref()))
            }
            _ => ruff_python_ast::visitor::walk_expr(self, expr),
        }
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => {
                let outer = self.sources.clone();
                for p in f.parameters.iter() {
                    self.sources.remove(p.name().as_str());
                }
                let in_loop = std::mem::take(&mut self.in_loop);
                let limited = std::mem::take(&mut self.limited);
                self.scope(&f.body);
                // Inferring an unannotated helper's return type can enter its body.
                self.limited = limited || (self.limited && f.returns.is_none());
                self.in_loop = in_loop;
                self.sources = outer;
            }
            Stmt::ClassDef(c) => {
                let outer = self.sources.clone();
                self.visit_body(&c.body);
                self.sources = outer;
            }
            Stmt::For(_) | Stmt::While(_) => {
                if let Stmt::For(f) = stmt {
                    self.assign(&f.target, &f.iter);
                }
                let outer = std::mem::replace(&mut self.in_loop, true);
                walk_stmt(self, stmt);
                self.in_loop = outer;
            }
            Stmt::Assign(a) => {
                self.visit_expr(&a.value);
                for target in &a.targets {
                    self.assign(target, &a.value);
                }
            }
            Stmt::AnnAssign(a) => {
                if let Some(value) = &a.value {
                    self.visit_expr(value);
                    self.assign(&a.target, value);
                }
            }
            Stmt::AugAssign(a) if self.in_loop && a.op == ast::Operator::BitOr => {
                self.visit_expr(&a.value);
                self.limited |=
                    matches!(a.target.as_ref(), Expr::Name(_)) && self.carries_types(&a.value);
            }
            _ => walk_stmt(self, stmt),
        }
    }
}

impl<'a> UnionLoops<'a> {
    fn visit_comp_generators(
        &mut self,
        generators: &'a [ast::Comprehension],
        elt1: Option<&'a Expr>,
        elt2: Option<&'a Expr>,
    ) {
        let outer = std::mem::replace(&mut self.in_loop, true);
        for g in generators {
            self.visit_expr(&g.iter);
            self.assign(&g.target, &g.iter);
            for cond in &g.ifs {
                self.visit_expr(cond);
            }
        }
        if let Some(e) = elt1 {
            self.visit_expr(e);
        }
        if let Some(e) = elt2 {
            self.visit_expr(e);
        }
        self.in_loop = outer;
    }
}

pub(crate) fn loop_union_scopes(body: &[Stmt]) -> FxHashSet<TextSize> {
    let mut loops = UnionLoops::default();
    loops.scope(body);
    loops.scopes
}
