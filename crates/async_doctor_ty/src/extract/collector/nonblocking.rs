//! Proven non-blocking variants of threading / queue / socket / `:memory:` SQLite sinks.
//!
//! - `acquire(blocking=False)`, `join(timeout=0)`, `put`/`get(block=False)`,
//!   `put_nowait` / `get_nowait`, and `put` on an unbounded `queue.Queue()`
//! - `sqlite3.connect(":memory:")` and `uri=True` with `mode=memory` (plus `.cursor()`)
//! - `sock.setblocking(False)` / `sock.settimeout(0 | 0.0)` non-blocking socket ops

use ruff_db::parsed::parsed_module;
use ruff_python_ast::{self as ast, Expr};
use ty_python_core::definition::DefinitionKind;
use ty_python_semantic::{ImportAliasResolution, definitions_for_name};

use super::CallCollector;
use crate::extract::helpers::module_of_definition;

impl<'a, 'db> CallCollector<'a, 'db> {
    /// True when this external call is a threading/queue/sqlite/socket sink that cannot block.
    pub(super) fn is_proven_nonblocking_lock_call(
        &mut self,
        qualname: &str,
        call: &ast::ExprCall,
    ) -> bool {
        if self.call_is_in_memory_sqlite(qualname, call) {
            return true;
        }
        if self.call_is_nonblocking_socket_op(qualname, call) {
            return true;
        }
        if self.call_is_wnohang_waitpid(qualname, call) {
            return true;
        }
        // Omitting executable uses sys.executable; an explicit falsy value skips `file`.
        if qualname == "platform.architecture"
            && let Some(arg) = call.arguments.find_argument("executable", 0)
        {
            let value = arg.value();
            return matches!(value, Expr::NoneLiteral(_))
                || matches!(value, Expr::StringLiteral(s) if s.value.to_str().is_empty())
                || expr_is_falsey_blocking_flag(value);
        }
        if self.call_is_nonblocking_fd_op(qualname, call) {
            return true;
        }
        if self.call_is_in_memory_copyfileobj(qualname, call) {
            return true;
        }
        if self.call_is_non_disk_stream_reader(qualname, call) {
            return true;
        }
        if call_is_unconnected_ftp_ctor(qualname, call) {
            return true;
        }
        let method = qualname
            .rsplit_once('.')
            .map(|(_, m)| m)
            .unwrap_or(qualname);
        match method {
            "acquire" if is_lock_or_semaphore_acquire(qualname) => acquire_is_nonblocking(call),
            "join" if is_thread_join(qualname) => join_timeout_is_zero(call),
            "shutdown" if is_executor_shutdown(qualname) => executor_shutdown_is_nonblocking(call),
            "poll" if is_mp_connection_poll(qualname) => mp_connection_poll_is_nonblocking(call),
            "get" | "put" if is_queue_get_or_put(qualname) => {
                queue_call_is_nonblocking(call)
                    || (method == "put" && self.receiver_is_unbounded_queue(call))
            }
            "get_nowait" | "put_nowait" if is_queue_family(qualname) => true,
            _ => false,
        }
    }

    /// Update `nonblocking_socket_vars` when `sock.setblocking(...)` or
    /// `sock.settimeout(...)` is called on a local socket variable.
    pub(super) fn note_socket_mode_call(
        &mut self,
        call: &ast::ExprCall,
        func_ext_qual: Option<&str>,
    ) {
        let Expr::Attribute(attr) = call.func.as_ref() else {
            return;
        };
        let method = attr.attr.as_str();
        if !matches!(method, "setblocking" | "settimeout") {
            return;
        }
        let Expr::Name(recv_name) = attr.value.as_ref() else {
            return;
        };
        let var = recv_name.id.as_str();
        let has_no_kwargs = call.arguments.keywords.is_empty();
        let first_arg = (call.arguments.args.len() == 1).then(|| &call.arguments.args[0]);
        let proven_nonblocking = match (method, first_arg, has_no_kwargs) {
            ("setblocking", Some(arg), true) => expr_is_falsey_blocking_flag(arg),
            ("settimeout", Some(arg), true) => expr_is_zero(arg),
            _ => false,
        };
        if proven_nonblocking && self.is_socket_receiver_or_qual(&attr.value, func_ext_qual) {
            self.inherited
                .nonblocking_socket_vars
                .insert(var.to_string());
        } else {
            self.inherited.nonblocking_socket_vars.remove(var);
        }
    }

    fn is_socket_receiver_or_qual(&self, recv: &Expr, func_ext_qual: Option<&str>) -> bool {
        if let Some(q) = func_ext_qual
            && (q.starts_with("socket.") || q.starts_with("_socket.") || q.starts_with("ssl."))
        {
            return true;
        }
        self.type_instance_qualname(recv).is_some_and(|ty| {
            ty.starts_with("socket.") || ty.starts_with("_socket.") || ty.starts_with("ssl.")
        })
    }

    fn call_is_nonblocking_socket_op(&self, qualname: &str, call: &ast::ExprCall) -> bool {
        if !(qualname.starts_with("socket.")
            || qualname.starts_with("_socket.")
            || qualname.starts_with("ssl."))
        {
            return false;
        }
        let Some((_, method)) = qualname.rsplit_once('.') else {
            return false;
        };
        if !matches!(
            method,
            "recv"
                | "recv_into"
                | "send"
                | "connect"
                | "accept"
                | "sendto"
                | "recvfrom"
                | "recvfrom_into"
        ) {
            return false;
        }
        let Expr::Attribute(attr) = call.func.as_ref() else {
            return false;
        };
        if !matches!(
            attr.value.as_ref(),
            Expr::Name(n) if self.inherited.nonblocking_socket_vars.contains(n.id.as_str())
        ) {
            return false;
        }
        // Even with `setblocking(False)`, passing a hostname tuple `("localhost", port)`
        // to `sendto` or `connect` synchronously invokes libc `getaddrinfo` on the loop.
        let addr_arg = match method {
            "sendto" => call.arguments.args.last(),
            "connect" => call.arguments.args.first(),
            _ => None,
        };
        if addr_arg.is_some_and(addr_arg_has_literal_hostname) {
            return false;
        }
        true
    }

    /// `os.waitpid(pid, WNOHANG)` only polls — never suspends the loop.
    /// Options may arrive positionally, as `options=`, or inside a `|` mask.
    /// Bare integer literals stay blocking: flag values are platform-specific.
    fn call_is_wnohang_waitpid(&mut self, qualname: &str, call: &ast::ExprCall) -> bool {
        if !is_os_qual(qualname, "waitpid") {
            return false;
        }
        let options = call.arguments.args.get(1).or_else(|| {
            call.arguments
                .keywords
                .iter()
                .find(|kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == "options"))
                .map(|kw| &kw.value)
        });
        options.is_some_and(|e| self.expr_contains_os_flag(e, "WNOHANG"))
    }

    /// `os.read` / `os.write` on a pipe fd already proven non-blocking.
    /// Regular files never qualify — `O_NONBLOCK` on disk still blocks.
    fn call_is_nonblocking_fd_op(&self, qualname: &str, call: &ast::ExprCall) -> bool {
        if !(is_os_qual(qualname, "read") || is_os_qual(qualname, "write")) {
            return false;
        }
        matches!(
            call.arguments.args.first(),
            Some(Expr::Name(n)) if self.inherited.nonblocking_fd_vars.contains(n.id.as_str())
        )
    }

    /// `shutil.copyfileobj` between two in-memory buffers performs no disk IO.
    fn call_is_in_memory_copyfileobj(&mut self, qualname: &str, call: &ast::ExprCall) -> bool {
        if qualname != "shutil.copyfileobj" {
            return false;
        }
        let arg_or_kw = |idx: usize, name: &str| {
            call.arguments.args.get(idx).or_else(|| {
                call.arguments
                    .keywords
                    .iter()
                    .find(|kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == name))
                    .map(|kw| &kw.value)
            })
        };
        let (Some(src), Some(dst)) = (arg_or_kw(0, "fsrc"), arg_or_kw(1, "fdst")) else {
            return false;
        };
        self.expr_is_in_memory_buffer(src) && self.expr_is_in_memory_buffer(dst)
    }

    /// `json.load`, `tomllib.load`, and `csv.reader` take arbitrary file-like
    /// objects or iterables (`StringIO`, `BytesIO`, `list[str]`, `typing.IO`).
    /// Prove-only: suppress unless the stream argument is a concrete disk file
    /// stream (`io.TextIOWrapper`, `BufferedReader`, `BufferedRandom`, `FileIO`,
    /// `tempfile._TemporaryFileWrapper`) or a direct `open(...)` call.
    fn call_is_non_disk_stream_reader(&mut self, qualname: &str, call: &ast::ExprCall) -> bool {
        let is_reader = matches!(qualname, "json.load" | "tomllib.load" | "csv.reader");
        if !is_reader {
            return false;
        }
        let stream_arg = call.arguments.args.first().or_else(|| {
            if qualname == "csv.reader" {
                return None;
            }
            call.arguments
                .keywords
                .iter()
                .find(|kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == "fp"))
                .map(|kw| &kw.value)
        });
        let Some(stream) = stream_arg else {
            return true;
        };
        !self.expr_is_concrete_disk_stream(stream)
    }

    fn expr_is_concrete_disk_stream(&mut self, expr: &Expr) -> bool {
        if self.expr_is_in_memory_buffer(expr) {
            return false;
        }
        if let Expr::Call(c) = expr
            && let Some(q) = self.external_qualname(&c.func)
            && matches!(
                q.as_str(),
                "builtins.open" | "io.open" | "pathlib.Path.open" | "pathlib._local.Path.open"
            )
        {
            return true;
        }
        self.type_instance_qualname(expr).is_some_and(|ty| {
            matches!(
                ty.as_str(),
                "io.TextIOWrapper"
                    | "_io.TextIOWrapper"
                    | "io.BufferedReader"
                    | "_io.BufferedReader"
                    | "io.BufferedRandom"
                    | "_io.BufferedRandom"
                    | "io.FileIO"
                    | "_io.FileIO"
                    | "tempfile._TemporaryFileWrapper"
            )
        })
    }

    /// Update `nonblocking_fd_vars` for `os.set_blocking(fd, flag)`: only fds
    /// bound by `os.pipe*` can flip to non-blocking; anything else drops proof.
    pub(super) fn note_fd_mode_call(&mut self, call: &ast::ExprCall, func_ext_qual: Option<&str>) {
        if !func_ext_qual.is_some_and(|q| is_os_qual(q, "set_blocking")) {
            return;
        }
        let Some(Expr::Name(fd)) = call.arguments.args.first() else {
            return;
        };
        let name = fd.id.as_str();
        if call
            .arguments
            .args
            .get(1)
            .is_some_and(expr_is_falsey_blocking_flag)
            && self.inherited.pipe_fd_vars.contains(name)
        {
            self.inherited.nonblocking_fd_vars.insert(name.to_string());
        } else {
            self.inherited.nonblocking_fd_vars.remove(name);
        }
    }

    /// Track `r, w = os.pipe()` / `os.pipe2(flags)` / `pty.openpty()` tuple targets.
    /// Returns `Some(nonblocking)` for pipe/PTY calls, `None` otherwise.
    pub(super) fn pipe_call_kind(&mut self, value: &Expr) -> Option<bool> {
        let Expr::Call(call) = value else {
            return None;
        };
        let q = self.external_qualname(&call.func)?;
        if is_os_qual(&q, "pipe") || q == "pty.openpty" {
            Some(false)
        } else if is_os_qual(&q, "pipe2") {
            Some(
                call.arguments
                    .args
                    .first()
                    .is_some_and(|f| self.expr_contains_os_flag(f, "O_NONBLOCK")),
            )
        } else {
            None
        }
    }

    /// `expr` resolves to `os.<flag>` / `posix.<flag>` (covering
    /// `from os import <flag>`), or is a `|` mask with a side that does.
    fn expr_contains_os_flag(&mut self, expr: &Expr, flag: &str) -> bool {
        match expr {
            Expr::BinOp(b) if matches!(b.op, ast::Operator::BitOr) => {
                self.expr_contains_os_flag(&b.left, flag)
                    || self.expr_contains_os_flag(&b.right, flag)
            }
            Expr::Name(n) => {
                // `from os import <flag>` (incl. `as` aliases): the name's own
                // qualname is `builtins.int`, so check its definitions. ALL of
                // them must be the `os`/`posix` flag — a merged alternative
                // binding (e.g. `else: F = 0`) keeps the call blocking.
                let resolved = definitions_for_name(
                    self.model,
                    n.id.as_str(),
                    n.into(),
                    ImportAliasResolution::PreserveAliases,
                );
                let mut all_match = !resolved.is_empty();
                for r in &resolved {
                    let Some(def) = r.definition() else {
                        all_match = false;
                        continue;
                    };
                    let db = self.model.db();
                    let matched = if let DefinitionKind::ImportFrom(imp) = def.kind(db) {
                        let parsed = parsed_module(db, def.python_file(db)).load(db);
                        let node = imp.import(&parsed);
                        let alias = imp.alias(&parsed);
                        matches!(
                            node.module.as_ref().map(|m| m.as_str()),
                            Some("os" | "posix")
                        ) && alias.name.as_str() == flag
                    } else {
                        // Typeshed `os`/`posix` member (`WNOHANG: int`, …): the
                        // bound use-site name is the imported symbol itself.
                        matches!(
                            module_of_definition(self.model, def).as_deref(),
                            Some("os" | "posix")
                        ) && n.id.as_str() == flag
                    };
                    if !matched {
                        all_match = false;
                    }
                }
                if all_match {
                    return true;
                }
                self.external_qualname(expr)
                    .is_some_and(|q| q == format!("os.{flag}") || q == format!("posix.{flag}"))
            }
            Expr::Attribute(_) => self
                .external_qualname(expr)
                .is_some_and(|q| q == format!("os.{flag}") || q == format!("posix.{flag}")),
            _ => false,
        }
    }

    pub(super) fn note_socket_binding(&mut self, name: &str, value: &Expr) {
        if let Expr::Name(src) = value
            && self
                .inherited
                .nonblocking_socket_vars
                .contains(src.id.as_str())
        {
            self.inherited
                .nonblocking_socket_vars
                .insert(name.to_string());
        } else {
            self.inherited.nonblocking_socket_vars.remove(name);
        }
    }

    /// `alias = r` on a tracked fd is ambiguous (later mode calls on either
    /// name may disagree) — drop the proof from BOTH names rather than copy it.
    pub(super) fn note_fd_binding(&mut self, name: &str, value: &Expr) {
        if let Expr::Name(src) = value
            && (self.inherited.pipe_fd_vars.contains(src.id.as_str())
                || self.inherited.nonblocking_fd_vars.contains(src.id.as_str()))
        {
            self.inherited.pipe_fd_vars.remove(src.id.as_str());
            self.inherited.nonblocking_fd_vars.remove(src.id.as_str());
        }
        self.inherited.pipe_fd_vars.remove(name);
        self.inherited.nonblocking_fd_vars.remove(name);
    }

    pub(super) fn note_sqlite_binding(&mut self, name: &str, value: &Expr) {
        if self.expr_produces_in_memory_sqlite(value) {
            self.inherited
                .in_memory_sqlite_vars
                .insert(name.to_string());
        } else {
            self.inherited.in_memory_sqlite_vars.remove(name);
        }
    }

    pub(super) fn expr_produces_in_memory_sqlite(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(n) => self.inherited.in_memory_sqlite_vars.contains(n.id.as_str()),
            Expr::Call(call) => {
                // Check cheap literal `:memory:` / `mode=memory` argument shape BEFORE
                // querying `external_qualname` (99.9%+ of calls do not pass `:memory:`).
                if sqlite_connect_is_in_memory(call) {
                    let q = self.external_qualname(&call.func);
                    if is_sqlite_connect_call(call, q.as_deref()) {
                        return true;
                    }
                }
                if let Expr::Attribute(attr) = call.func.as_ref()
                    && matches!(
                        attr.attr.as_str(),
                        "cursor" | "execute" | "executemany" | "executescript"
                    )
                {
                    return self.expr_produces_in_memory_sqlite(&attr.value);
                }
                false
            }
            _ => false,
        }
    }

    fn call_is_in_memory_sqlite(&mut self, qualname: &str, call: &ast::ExprCall) -> bool {
        if !(qualname.starts_with("sqlite3.") || qualname.starts_with("_sqlite3.")) {
            return false;
        }
        if is_sqlite_connect_call(call, Some(qualname)) && sqlite_connect_is_in_memory(call) {
            return true;
        }
        let Expr::Attribute(attr) = call.func.as_ref() else {
            return false;
        };
        self.expr_produces_in_memory_sqlite(&attr.value)
    }

    pub(super) fn note_queue_binding(&mut self, name: &str, value: &Expr) {
        match queue_ctor_boundness(value) {
            Some(true) => {
                self.inherited.unbounded_queues.insert(name.to_string());
            }
            Some(false) => {
                self.inherited.unbounded_queues.remove(name);
            }
            None => match value {
                // Transfer only when the RHS name is itself proven unbounded.
                Expr::Name(n) if self.inherited.unbounded_queues.contains(n.id.as_str()) => {
                    self.inherited.unbounded_queues.insert(name.to_string());
                }
                // Rebind to a bare/other name (or any non-Queue expr) clears status.
                _ => {
                    self.inherited.unbounded_queues.remove(name);
                }
            },
        }
    }

    fn receiver_is_unbounded_queue(&self, call: &ast::ExprCall) -> bool {
        let Expr::Attribute(attr) = call.func.as_ref() else {
            return false;
        };
        match attr.value.as_ref() {
            Expr::Name(n) => self.inherited.unbounded_queues.contains(n.id.as_str()),
            _ => false,
        }
    }
}

/// True when a socket address tuple `(host, port, ...)` passes a literal
/// non-empty hostname string that is not a numeric IPv4/IPv6 address (e.g.
/// `("localhost", 7000)`), which forces synchronous libc `getaddrinfo` even
/// on non-blocking sockets and `loop.sock_sendto`.
pub(super) fn addr_arg_has_literal_hostname(expr: &Expr) -> bool {
    let Expr::Tuple(tuple) = expr else {
        return false;
    };
    let Some(Expr::StringLiteral(host)) = tuple.elts.first() else {
        return false;
    };
    let host = host.value.to_str();
    !host.is_empty() && host.parse::<std::net::IpAddr>().is_err()
}

/// `os` functions resolve to `posix.*` when imported via `from os import f`
/// on Unix; accept both spellings.
fn is_os_qual(qualname: &str, name: &str) -> bool {
    qualname == format!("os.{name}") || qualname == format!("posix.{name}")
}

fn is_sqlite_connect_call(call: &ast::ExprCall, ext_qual: Option<&str>) -> bool {
    if let Some(q) = ext_qual
        && matches!(
            q,
            "sqlite3.connect" | "sqlite3.dbapi2.connect" | "_sqlite3.connect"
        )
    {
        return true;
    }
    matches!(
        call.func.as_ref(),
        Expr::Attribute(a)
            if a.attr.as_str() == "connect"
                && matches!(a.value.as_ref(), Expr::Name(n) if n.id.as_str() == "sqlite3")
    )
}

fn sqlite_connect_is_in_memory(call: &ast::ExprCall) -> bool {
    if call.arguments.keywords.iter().any(|kw| kw.arg.is_none()) {
        return false;
    }
    let db_arg = call.arguments.args.first().or_else(|| {
        call.arguments
            .keywords
            .iter()
            .find(|kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == "database"))
            .map(|kw| &kw.value)
    });
    let Some(Expr::StringLiteral(s)) = db_arg else {
        return false;
    };
    let db_str = s.value.to_str();
    if db_str == ":memory:" {
        return true;
    }
    let uri_true = call.arguments.keywords.iter().any(|kw| {
        kw.arg.as_ref().is_some_and(|a| a.as_str() == "uri")
            && matches!(&kw.value, Expr::BooleanLiteral(b) if b.value)
    });
    if !uri_true {
        return false;
    }
    if db_str.starts_with("file::memory:") {
        return true;
    }
    db_str.starts_with("file:")
        && db_str
            .split_once('?')
            .is_some_and(|(_, query)| query.split('&').any(|kv| kv == "mode=memory"))
}

fn is_lock_or_semaphore_acquire(q: &str) -> bool {
    let lower = q.to_ascii_lowercase();
    if !lower.ends_with(".acquire") {
        return false;
    }
    lower.starts_with("threading.")
        || lower.starts_with("_thread.")
        || lower.starts_with("multiprocessing.")
}

fn is_thread_join(q: &str) -> bool {
    q.ends_with("Thread.join")
        || (q.ends_with(".join") && q.contains("Thread"))
        || q.ends_with("Process.join")
        || q.ends_with("BaseProcess.join")
}

fn is_executor_shutdown(q: &str) -> bool {
    q.starts_with("concurrent.futures.") && q.ends_with(".shutdown")
}

fn executor_shutdown_is_nonblocking(call: &ast::ExprCall) -> bool {
    if let Some(arg) = call.arguments.args.first()
        && expr_is_falsey_blocking_flag(arg)
    {
        return true;
    }
    call.arguments.keywords.iter().any(|kw| {
        kw.arg.as_ref().is_some_and(|a| a.as_str() == "wait")
            && expr_is_falsey_blocking_flag(&kw.value)
    })
}

fn is_mp_connection_poll(q: &str) -> bool {
    q.starts_with("multiprocessing.connection.") && q.ends_with(".poll")
}

/// `multiprocessing.connection.Connection.poll(timeout=0.0)` defaults to `0.0`
/// (immediate non-blocking poll); only positive or `None` timeouts block.
fn mp_connection_poll_is_nonblocking(call: &ast::ExprCall) -> bool {
    if call.arguments.keywords.iter().any(|kw| kw.arg.is_none()) {
        return false;
    }
    let timeout = call.arguments.args.first().or_else(|| {
        call.arguments
            .keywords
            .iter()
            .find(|kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == "timeout"))
            .map(|kw| &kw.value)
    });
    match timeout {
        None => true,
        Some(expr) => expr_is_zero(expr),
    }
}

/// `ftplib.FTP()` / `ftplib.FTP_TLS()` only open a socket when a non-empty
/// `host` argument is supplied; 0-arg construction performs no network I/O.
fn call_is_unconnected_ftp_ctor(qualname: &str, call: &ast::ExprCall) -> bool {
    if !matches!(qualname, "ftplib.FTP" | "ftplib.FTP_TLS") {
        return false;
    }
    if call.arguments.keywords.iter().any(|kw| kw.arg.is_none()) {
        return false;
    }
    let host = call.arguments.args.first().or_else(|| {
        call.arguments
            .keywords
            .iter()
            .find(|kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == "host"))
            .map(|kw| &kw.value)
    });
    match host {
        None => true,
        Some(Expr::StringLiteral(s)) => s.value.to_str().is_empty(),
        Some(Expr::NoneLiteral(_)) => true,
        _ => false,
    }
}

fn is_queue_get_or_put(q: &str) -> bool {
    q.ends_with("Queue.get")
        || q.ends_with("Queue.put")
        || q.ends_with("SimpleQueue.get")
        || q.ends_with("SimpleQueue.put")
}

fn is_queue_family(q: &str) -> bool {
    q.contains("Queue.") || q.contains("SimpleQueue.")
}

fn acquire_is_nonblocking(call: &ast::ExprCall) -> bool {
    if let Some(arg) = call.arguments.args.first()
        && expr_is_falsey_blocking_flag(arg)
    {
        return true;
    }
    for kw in &call.arguments.keywords {
        let Some(name) = kw.arg.as_ref() else {
            continue;
        };
        if matches!(name.as_str(), "blocking" | "block") && expr_is_falsey_blocking_flag(&kw.value)
        {
            return true;
        }
        if name.as_str() == "timeout" && expr_is_zero(&kw.value) {
            return true;
        }
    }
    false
}

fn join_timeout_is_zero(call: &ast::ExprCall) -> bool {
    if let Some(arg) = call.arguments.args.first()
        && expr_is_zero(arg)
    {
        return true;
    }
    for kw in &call.arguments.keywords {
        if kw.arg.as_ref().is_some_and(|a| a.as_str() == "timeout") && expr_is_zero(&kw.value) {
            return true;
        }
    }
    false
}

fn queue_call_is_nonblocking(call: &ast::ExprCall) -> bool {
    let func_is_put = matches!(
        call.func.as_ref(),
        Expr::Attribute(a) if a.attr.as_str() == "put"
    );
    if func_is_put {
        if let Some(arg) = call.arguments.args.get(1)
            && expr_is_falsey_blocking_flag(arg)
        {
            return true;
        }
    } else if let Some(arg) = call.arguments.args.first()
        && expr_is_falsey_blocking_flag(arg)
    {
        return true;
    }
    for kw in &call.arguments.keywords {
        let Some(name) = kw.arg.as_ref() else {
            continue;
        };
        match name.as_str() {
            "block" if expr_is_falsey_blocking_flag(&kw.value) => return true,
            "timeout" if expr_is_zero(&kw.value) => return true,
            _ => {}
        }
    }
    false
}

fn expr_is_falsey_blocking_flag(expr: &Expr) -> bool {
    match expr {
        Expr::BooleanLiteral(b) => !b.value,
        Expr::NumberLiteral(n) => match &n.value {
            ast::Number::Int(i) => i.as_u64() == Some(0) || i.as_i64() == Some(0),
            _ => false,
        },
        _ => false,
    }
}

fn expr_is_zero(expr: &Expr) -> bool {
    match expr {
        Expr::NumberLiteral(n) => match &n.value {
            ast::Number::Int(i) => i.as_u64() == Some(0) || i.as_i64() == Some(0),
            ast::Number::Float(f) => *f == 0.0,
            _ => false,
        },
        Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::USub | ast::UnaryOp::Invert) => false,
        _ => false,
    }
}

/// `Some(true)` = unbounded Queue ctor; `Some(false)` = bounded; `None` = not a Queue().
fn queue_ctor_boundness(value: &Expr) -> Option<bool> {
    let Expr::Call(call) = value else {
        return None;
    };
    if !is_queue_constructor(&call.func) {
        return None;
    }
    if call.arguments.args.is_empty()
        && call
            .arguments
            .keywords
            .iter()
            .all(|kw| kw.arg.as_ref().is_none_or(|a| a.as_str() != "maxsize"))
    {
        return Some(true);
    }
    if let Some(arg) = call.arguments.args.first() {
        return Some(maxsize_is_unbounded(arg));
    }
    for kw in &call.arguments.keywords {
        if kw.arg.as_ref().is_some_and(|a| a.as_str() == "maxsize") {
            return Some(maxsize_is_unbounded(&kw.value));
        }
    }
    Some(true)
}

fn is_queue_constructor(func: &Expr) -> bool {
    match func {
        Expr::Name(n) => matches!(n.id.as_str(), "Queue" | "SimpleQueue"),
        Expr::Attribute(attr) => {
            matches!(attr.attr.as_str(), "Queue" | "SimpleQueue")
                && matches!(
                    attr.value.as_ref(),
                    Expr::Name(n) if matches!(n.id.as_str(), "queue" | "multiprocessing")
                )
        }
        _ => false,
    }
}

/// `maxsize <= 0` means unbounded in [`queue.Queue`].
fn maxsize_is_unbounded(expr: &Expr) -> bool {
    match expr {
        Expr::NumberLiteral(n) => match &n.value {
            ast::Number::Int(i) => i.as_i64().is_some_and(|v| v <= 0) || i.as_u64() == Some(0),
            _ => false,
        },
        Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::USub) => {
            matches!(
                u.operand.as_ref(),
                Expr::NumberLiteral(n) if matches!(&n.value, ast::Number::Int(i) if i.as_u64().is_some_and(|v| v > 0))
            )
        }
        _ => false,
    }
}
