//! Typed thread-lock accessors and non-blocking synchronization calls.

use async_doctor_core::SinkTable;
use async_doctor_rules::{BuiltinSinkTable, StdlibSinkTable};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::{self as ast, Expr};
use ty_python_core::definition::DefinitionKind;

use super::{CallCollector, expr_is_falsey_blocking_flag, expr_is_zero};

impl CallCollector<'_, '_> {
    /// Bind arguments against the real stdlib signature, not just a method name.
    /// For example, `multiprocessing.SimpleQueue.put(0)` sends an item over a
    /// pipe, and a Redis lock still performs IO with `blocking=False`.
    pub(super) fn lock_or_queue_is_nonblocking(
        &self,
        qualname: &str,
        call: &impl crate::extract::collector::state::CallLike,
    ) -> bool {
        let Some(hit) = StdlibSinkTable::new().lookup(qualname) else {
            return false;
        };
        let first = usize::from(!self.expr_is_external_bound_call(call.func_expr()));
        let timeout_is_zero = |pos| {
            call.find_arg_value("timeout", pos)
                .is_some_and(expr_is_zero)
        };
        let (flag, pos) = match hit.sink_qualname {
            "threading.Event.wait"
            | "threading.Thread.join"
            | "multiprocessing.process.BaseProcess.join" => {
                return timeout_is_zero(first);
            }
            "threading.Lock.acquire"
            | "threading.RLock.acquire"
            | "threading.Semaphore.acquire" => ("blocking", first),
            "queue.Queue.get"
            | "queue.SimpleQueue.get"
            | "multiprocessing.queues.Queue.get"
            | "multiprocessing.queues.JoinableQueue.get" => ("block", first),
            "queue.Queue.put"
            | "multiprocessing.queues.Queue.put"
            | "multiprocessing.queues.JoinableQueue.put" => {
                if self.receiver_is_unbounded_queue(call) {
                    return true;
                }
                ("block", first + 1)
            }
            _ => return false,
        };
        call.find_arg_value(flag, pos)
            .is_some_and(expr_is_falsey_blocking_flag)
            || timeout_is_zero(pos + 1)
    }

    /// Keep the `__enter__` edge on a typed lock accessor or a non-IO
    /// distributed-lock factory (`with redis_client.lock("k"):`), but not on a
    /// fresh local thread-lock constructor (`with Lock():`).
    pub(in crate::extract::collector) fn call_returns_existing_lock(
        &mut self,
        call: &ast::ExprCall,
        enter: &str,
    ) -> bool {
        if BuiltinSinkTable::new().lookup(enter).is_some()
            && StdlibSinkTable::new().lookup(enter).is_none()
        {
            return self
                .external_qualname(&call.func)
                .as_deref()
                .is_none_or(|cq| BuiltinSinkTable::new().lookup(cq).is_none());
        }
        let Some(hit) = StdlibSinkTable::new().lookup(enter) else {
            return false;
        };
        if hit.candidate_reason != Some("short-lock") {
            return false;
        }
        let Some(defs) = self.resolve_callee_function_defs(&call.func) else {
            return false;
        };
        let db = self.model.db();
        defs.iter().all(|def| {
            let DefinitionKind::Function(f) = def.kind(db) else {
                return false;
            };
            let parsed = parsed_module(db, def.python_file(db)).load(db);
            let Some(ast::Stmt::Return(ret)) = f.node(&parsed).body.last() else {
                return false;
            };
            matches!(
                ret.value.as_deref(),
                Some(Expr::Name(_) | Expr::Attribute(_) | Expr::Subscript(_))
            )
        })
    }
}
