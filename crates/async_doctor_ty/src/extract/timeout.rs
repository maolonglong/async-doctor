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
use ruff_python_ast::{Expr, Stmt};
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

fn expr_has_type_collection(expr: &Expr) -> bool {
    match expr {
        Expr::Dict(d) => {
            if exprs_form_type_collection(d.items.iter().map(|i| &i.value)) {
                return true;
            }
            d.items.iter().any(|i| {
                i.key.as_ref().is_some_and(expr_has_type_collection)
                    || expr_has_type_collection(&i.value)
            })
        }
        Expr::List(l) => {
            exprs_form_type_collection(l.elts.iter()) || l.elts.iter().any(expr_has_type_collection)
        }
        Expr::Tuple(t) => {
            exprs_form_type_collection(t.elts.iter()) || t.elts.iter().any(expr_has_type_collection)
        }
        Expr::Set(s) => {
            exprs_form_type_collection(s.elts.iter()) || s.elts.iter().any(expr_has_type_collection)
        }
        Expr::Call(c) => {
            c.arguments.args.iter().any(expr_has_type_collection)
                || c.arguments
                    .keywords
                    .iter()
                    .any(|kw| expr_has_type_collection(&kw.value))
        }
        Expr::If(i) => expr_has_type_collection(&i.body) || expr_has_type_collection(&i.orelse),
        _ => false,
    }
}

/// Fast pure-AST check: does `stmts` define a dict/list/tuple/set literal with
/// at least [`TYPE_COLLECTION_THRESHOLD`] distinct type/class-like elements?
pub(crate) fn suite_has_type_collection(stmts: &[Stmt]) -> bool {
    for stmt in stmts {
        let hit = match stmt {
            Stmt::Assign(a) => expr_has_type_collection(&a.value),
            Stmt::AnnAssign(a) => a
                .value
                .as_ref()
                .is_some_and(|v| expr_has_type_collection(v)),
            Stmt::Return(r) => r
                .value
                .as_ref()
                .is_some_and(|v| expr_has_type_collection(v)),
            Stmt::Expr(e) => expr_has_type_collection(&e.value),
            Stmt::FunctionDef(f) => suite_has_type_collection(&f.body),
            Stmt::ClassDef(c) => suite_has_type_collection(&c.body),
            Stmt::If(i) => {
                suite_has_type_collection(&i.body)
                    || i.elif_else_clauses
                        .iter()
                        .any(|c| suite_has_type_collection(&c.body))
            }
            Stmt::For(f) => {
                suite_has_type_collection(&f.body) || suite_has_type_collection(&f.orelse)
            }
            Stmt::While(w) => {
                suite_has_type_collection(&w.body) || suite_has_type_collection(&w.orelse)
            }
            Stmt::With(w) => suite_has_type_collection(&w.body),
            Stmt::Try(t) => {
                suite_has_type_collection(&t.body)
                    || t.handlers.iter().any(|h| {
                        let ast::ExceptHandler::ExceptHandler(h) = h;
                        suite_has_type_collection(&h.body)
                    })
                    || suite_has_type_collection(&t.orelse)
                    || suite_has_type_collection(&t.finalbody)
            }
            Stmt::Match(m) => m.cases.iter().any(|c| suite_has_type_collection(&c.body)),
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

fn expr_mentions_name(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Name(n) => n.id.as_str() == name,
        Expr::BinOp(b) => expr_mentions_name(&b.left, name) || expr_mentions_name(&b.right, name),
        Expr::If(i) => {
            expr_mentions_name(&i.test, name)
                || expr_mentions_name(&i.body, name)
                || expr_mentions_name(&i.orelse, name)
        }
        Expr::UnaryOp(u) => expr_mentions_name(&u.operand, name),
        Expr::BoolOp(b) => b.values.iter().any(|v| expr_mentions_name(v, name)),
        Expr::Call(c) => {
            expr_mentions_name(&c.func, name)
                || c.arguments.args.iter().any(|a| expr_mentions_name(a, name))
                || c.arguments
                    .keywords
                    .iter()
                    .any(|kw| expr_mentions_name(&kw.value, name))
        }
        Expr::Subscript(s) => {
            expr_mentions_name(&s.value, name) || expr_mentions_name(&s.slice, name)
        }
        _ => false,
    }
}

fn expr_has_bitor_on_name(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::BinOp(b) => {
            (b.op == ast::Operator::BitOr
                && (expr_mentions_name(&b.left, name) || expr_mentions_name(&b.right, name)))
                || expr_has_bitor_on_name(&b.left, name)
                || expr_has_bitor_on_name(&b.right, name)
        }
        Expr::If(i) => {
            expr_has_bitor_on_name(&i.body, name) || expr_has_bitor_on_name(&i.orelse, name)
        }
        Expr::Named(n) => expr_has_bitor_on_name(&n.value, name),
        _ => false,
    }
}

fn stmts_have_loop_bitor_cycle(stmts: &[Stmt], in_loop: bool) -> bool {
    for stmt in stmts {
        let hit = match stmt {
            Stmt::For(f) => {
                stmts_have_loop_bitor_cycle(&f.body, true)
                    || stmts_have_loop_bitor_cycle(&f.orelse, in_loop)
            }
            Stmt::While(w) => {
                stmts_have_loop_bitor_cycle(&w.body, true)
                    || stmts_have_loop_bitor_cycle(&w.orelse, in_loop)
            }
            Stmt::AugAssign(a) if in_loop => {
                a.op == ast::Operator::BitOr && matches!(a.target.as_ref(), Expr::Name(_))
            }
            Stmt::Assign(a) if in_loop => a.targets.iter().any(
                |t| matches!(t, Expr::Name(n) if expr_has_bitor_on_name(&a.value, n.id.as_str())),
            ),
            Stmt::AnnAssign(a) if in_loop => matches!(
                (a.target.as_ref(), a.value.as_ref()),
                (Expr::Name(n), Some(v)) if expr_has_bitor_on_name(v, n.id.as_str())
            ),
            Stmt::If(i) => {
                stmts_have_loop_bitor_cycle(&i.body, in_loop)
                    || i.elif_else_clauses
                        .iter()
                        .any(|c| stmts_have_loop_bitor_cycle(&c.body, in_loop))
            }
            Stmt::With(w) => stmts_have_loop_bitor_cycle(&w.body, in_loop),
            Stmt::Try(t) => {
                stmts_have_loop_bitor_cycle(&t.body, in_loop)
                    || t.handlers.iter().any(|h| {
                        let ast::ExceptHandler::ExceptHandler(h) = h;
                        stmts_have_loop_bitor_cycle(&h.body, in_loop)
                    })
                    || stmts_have_loop_bitor_cycle(&t.orelse, in_loop)
                    || stmts_have_loop_bitor_cycle(&t.finalbody, in_loop)
            }
            Stmt::Match(m) => m
                .cases
                .iter()
                .any(|c| stmts_have_loop_bitor_cycle(&c.body, in_loop)),
            // An unannotated nested function called by this scope would have its
            // body inferred by `ReturnTypeInference::Always`, so propagate upward.
            Stmt::FunctionDef(f) => f.returns.is_none() && body_has_loop_bitor_cycle(&f.body),
            Stmt::ClassDef(_) => false,
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

/// Fast pure-AST check: does a scope contain a loop (`for`/`while`) that
/// updates a local variable via `|` (`x = ... x | ...` or `x |= ...`), or an
/// unannotated nested helper with the same pattern?
pub(crate) fn body_has_loop_bitor_cycle(stmts: &[Stmt]) -> bool {
    stmts_have_loop_bitor_cycle(stmts, false)
}
