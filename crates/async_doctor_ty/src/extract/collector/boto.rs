//! Sync boto3 vs aioboto3/aiobotocore receiver tracking.

use async_doctor_rules::{is_aioboto_package_qual, is_sync_boto_factory_qualname};
use ruff_python_ast::Expr;

use super::CallCollector;

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn note_boto_binding(&mut self, name: &str, value: &Expr) {
        if !self.index.project_has_boto {
            return;
        }
        let clear_all = |this: &mut Self| {
            let mut changed = false;
            if !this.inherited.boto_receivers.is_empty()
                && this.inherited.boto_receivers.remove(name)
            {
                changed = true;
            }
            if !this.inherited.aio_boto_receivers.is_empty()
                && this.inherited.aio_boto_receivers.remove(name)
            {
                changed = true;
            }
            if !this.inherited.boto_session_receivers.is_empty()
                && this.inherited.boto_session_receivers.remove(name)
            {
                changed = true;
            }
            if changed {
                this.invalidate_ext_qual_cache();
            }
        };

        // Fast path for Name alias copies (pure O(1) set checks, zero ty calls)
        // and non-Name/Call/Attribute expressions (never boto).
        match value {
            Expr::Name(n) => {
                let src = n.id.as_str();
                if self.inherited.aio_boto_receivers.contains(src) {
                    self.inherited.aio_boto_receivers.insert(name.to_string());
                    self.inherited.boto_receivers.remove(name);
                    self.inherited.boto_session_receivers.remove(name);
                    self.invalidate_ext_qual_cache();
                } else if self.inherited.boto_session_receivers.contains(src) {
                    self.inherited
                        .boto_session_receivers
                        .insert(name.to_string());
                    self.inherited.boto_receivers.remove(name);
                    self.inherited.aio_boto_receivers.remove(name);
                    self.invalidate_ext_qual_cache();
                } else if self.inherited.boto_receivers.contains(src) {
                    self.inherited.boto_receivers.insert(name.to_string());
                    self.inherited.aio_boto_receivers.remove(name);
                    self.inherited.boto_session_receivers.remove(name);
                    self.invalidate_ext_qual_cache();
                } else {
                    clear_all(self);
                }
                return;
            }
            Expr::Call(_) => {}
            Expr::Attribute(a) => {
                // A plain attribute read (no call in the chain) cannot bind a boto
                // client/session unless we already track a boto receiver, the file
                // mentions `boto`, or the attribute is named `Session`.
                if self.inherited.boto_receivers.is_empty()
                    && self.inherited.boto_session_receivers.is_empty()
                    && self.inherited.aio_boto_receivers.is_empty()
                    && !self.file_mentions_boto
                    && a.attr.as_str() != "Session"
                    && !expr_has_call(&a.value)
                {
                    clear_all(self);
                    return;
                }
            }
            _ => {
                clear_all(self);
                return;
            }
        }

        // Fast path for non-boto files with no active boto receivers:
        // a call `f(...)` can only bind boto/aioboto if `f`'s external qualname
        // resolves to a boto/aioboto package (or a nested call in the chain does).
        // Avoid calling `external_qualname` repeatedly across 3 separate checks
        // and avoid walking down non-Call attribute chains like `self.foo()`.
        if let Expr::Call(c) = value
            && !self.file_mentions_boto
            && self.inherited.boto_receivers.is_empty()
            && self.inherited.boto_session_receivers.is_empty()
            && self.inherited.aio_boto_receivers.is_empty()
            && !expr_has_call(&c.func)
        {
            // Avoid triggering `inferred_type` / `infer_complete_scope_types` on
            // non-boto calls (especially module-level assignments).
            let attr_is_factory_name = matches!(
                c.func.as_ref(),
                Expr::Attribute(a) if matches!(a.attr.as_str(), "client" | "resource" | "Session")
            );
            if !attr_is_factory_name
                && !self.call_func_may_belong_to_roots(
                    &c.func,
                    &[
                        "boto3",
                        "botocore",
                        "aioboto3",
                        "aiobotocore",
                        "mypy_boto3",
                        "types_boto3",
                    ],
                )
            {
                clear_all(self);
                return;
            }
            if let Some(q) = self.external_qualname(&c.func) {
                let norm = async_doctor_rules::normalize_stubs_package_root(&q);
                let maybe_boto = norm.starts_with("boto3.")
                    || norm.starts_with("botocore.")
                    || is_aioboto_package_qual(&q);
                if !maybe_boto {
                    clear_all(self);
                    return;
                }
            } else {
                clear_all(self);
                return;
            }
        }

        if self.expr_binds_aio_boto(value) {
            self.inherited.aio_boto_receivers.insert(name.to_string());
            self.inherited.boto_receivers.remove(name);
            self.inherited.boto_session_receivers.remove(name);
            self.invalidate_ext_qual_cache();
            return;
        }
        if self.expr_is_sync_boto_session(value) {
            self.inherited
                .boto_session_receivers
                .insert(name.to_string());
            // Session itself is not a client receiver for AWS-op synthesis.
            self.inherited.boto_receivers.remove(name);
            self.inherited.aio_boto_receivers.remove(name);
            self.invalidate_ext_qual_cache();
            return;
        }
        if self.expr_is_boto_factory_or_receiver(value) {
            self.inherited.boto_receivers.insert(name.to_string());
            self.inherited.aio_boto_receivers.remove(name);
            self.inherited.boto_session_receivers.remove(name);
            self.invalidate_ext_qual_cache();
        } else {
            clear_all(self);
        }
    }

    /// Sync `boto3.client` / `boto3.resource` / `Session.client` — never aioboto3.
    pub(crate) fn call_is_boto_factory(&mut self, func: &Expr) -> bool {
        // Check cached external qualname or syntactic `client`/`resource` before
        // walking `expr_is_aioboto_context` down arbitrary receiver chains.
        let syntactic_factory = matches!(
            func,
            Expr::Attribute(a) if matches!(a.attr.as_str(), "client" | "resource")
        );
        if syntactic_factory {
            if self.expr_is_aioboto_context(func) {
                return false;
            }
            if let Expr::Attribute(a) = func
                && self.expr_is_sync_boto_session(&a.value)
            {
                return true;
            }
        }
        let Some(q) = self.external_qualname(func) else {
            return false;
        };
        if !is_sync_boto_factory_qualname(&q) {
            return false;
        }
        syntactic_factory || !self.expr_is_aioboto_context(func)
    }

    pub(crate) fn expr_is_boto_factory_or_receiver(&mut self, expr: &Expr) -> bool {
        if self.expr_is_aio_boto_receiver(expr) {
            return false;
        }
        match expr {
            Expr::Name(n) => self.inherited.boto_receivers.contains(n.id.as_str()),
            Expr::Call(c) => {
                if self.call_is_boto_factory(&c.func) {
                    return true;
                }
                // `resource(...).Table(...)` / attribute factory on a boto recv.
                match c.func.as_ref() {
                    Expr::Attribute(a) => self.expr_is_boto_factory_or_receiver(&a.value),
                    other => self.expr_is_boto_factory_or_receiver(other),
                }
            }
            Expr::Attribute(a) => self.expr_is_boto_factory_or_receiver(&a.value),
            _ => false,
        }
    }

    pub(crate) fn expr_is_aio_boto_receiver(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(n) => self.inherited.aio_boto_receivers.contains(n.id.as_str()),
            Expr::Call(c) => match c.func.as_ref() {
                Expr::Attribute(a) => self.expr_is_aio_boto_receiver(&a.value),
                other => self.expr_is_aio_boto_receiver(other),
            },
            Expr::Attribute(a) => self.expr_is_aio_boto_receiver(&a.value),
            _ => false,
        }
    }

    /// True when `value` is an aioboto3/aiobotocore Session, client, or resource.
    pub(crate) fn expr_binds_aio_boto(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(n) => self.inherited.aio_boto_receivers.contains(n.id.as_str()),
            Expr::Call(c) => {
                if self.call_is_aioboto_session_or_factory(&c.func) {
                    return true;
                }
                match c.func.as_ref() {
                    Expr::Attribute(a) => self.expr_binds_aio_boto(&a.value),
                    other => self.expr_binds_aio_boto(other),
                }
            }
            Expr::Attribute(a) => self.expr_binds_aio_boto(&a.value),
            _ => false,
        }
    }

    /// Sync `boto3.Session()` / `boto3.session.Session()` / tracked session locals.
    pub(crate) fn expr_is_sync_boto_session(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(n) => {
                self.inherited
                    .boto_session_receivers
                    .contains(n.id.as_str())
                    && !self.expr_is_aioboto_context(expr)
            }
            Expr::Call(c) => self.call_is_boto_session_ctor(&c.func),
            Expr::Attribute(a) => {
                if a.attr.as_str() == "Session"
                    && !self.expr_is_aioboto_context(expr)
                    && self.expr_is_boto3_module_root(&a.value)
                {
                    return true;
                }
                if let Some(q) = self.external_qualname(expr)
                    && is_sync_boto_session_ctor_qual(&q)
                    && !self.expr_is_aioboto_context(expr)
                {
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn call_is_boto_session_ctor(&mut self, func: &Expr) -> bool {
        if let Expr::Attribute(a) = func
            && a.attr.as_str() == "Session"
            && !self.expr_is_aioboto_context(func)
            && self.expr_is_boto3_module_root(&a.value)
        {
            return true;
        }
        let Some(q) = self.external_qualname(func) else {
            return false;
        };
        if !is_sync_boto_session_ctor_qual(&q) {
            return false;
        }
        !self.expr_is_aioboto_context(func)
    }

    /// `boto3` / `boto3.session` module roots (not aioboto3).
    fn expr_is_boto3_module_root(&mut self, expr: &Expr) -> bool {
        if self.expr_is_aioboto_context(expr) {
            return false;
        }
        match expr {
            Expr::Name(n) => {
                let s = n.id.as_str();
                if s == "boto3" {
                    return true;
                }
                self.external_qualname(expr).as_deref().is_some_and(|q| {
                    let q = async_doctor_rules::normalize_stubs_package_root(q);
                    q == "boto3" || q == "boto3.session" || q.starts_with("boto3.session.")
                })
            }
            Expr::Attribute(a) => {
                if a.attr.as_str() == "session" && self.expr_is_boto3_module_root(&a.value) {
                    return true;
                }
                self.external_qualname(expr).as_deref().is_some_and(|q| {
                    let q = async_doctor_rules::normalize_stubs_package_root(q);
                    q == "boto3" || q == "boto3.session"
                })
            }
            _ => false,
        }
    }

    fn call_is_aioboto_session_or_factory(&mut self, func: &Expr) -> bool {
        let name_matches = match func {
            Expr::Attribute(a) => matches!(a.attr.as_str(), "Session" | "client" | "resource"),
            Expr::Name(n) => matches!(n.id.as_str(), "Session" | "client" | "resource"),
            _ => false,
        };
        if name_matches && self.expr_is_aioboto_context(func) {
            return true;
        }
        // `from aioboto3 import Session as S` — resolve aliased callee qualname.
        if let Some(q) = self.external_qualname(func)
            && is_aioboto_package_qual(&q)
            && (q.ends_with(".Session")
                || q.ends_with(".client")
                || q.ends_with(".resource")
                || q.ends_with(".Session.client")
                || q.ends_with(".Session.resource"))
        {
            return true;
        }
        false
    }

    /// Walk call/attr chains for an `aioboto3` / `aiobotocore` root (name or binding).
    pub(crate) fn expr_is_aioboto_context(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(n) => {
                let s = n.id.as_str();
                if s == "aioboto3" || s == "aiobotocore" {
                    return true;
                }
                if self.inherited.aio_boto_receivers.contains(s) {
                    return true;
                }
                self.external_qualname(expr)
                    .as_deref()
                    .is_some_and(is_aioboto_package_qual)
            }
            Expr::Attribute(a) => {
                if let Some(q) = self.external_qualname(expr)
                    && is_aioboto_package_qual(&q)
                {
                    return true;
                }
                self.expr_is_aioboto_context(&a.value)
            }
            Expr::Call(c) => self.expr_is_aioboto_context(&c.func),
            _ => false,
        }
    }
}

fn expr_has_call(expr: &Expr) -> bool {
    match expr {
        Expr::Call(_) => true,
        Expr::Attribute(a) => expr_has_call(&a.value),
        _ => false,
    }
}

fn is_sync_boto_session_ctor_qual(q: &str) -> bool {
    if is_aioboto_package_qual(q) {
        return false;
    }
    let q = async_doctor_rules::normalize_stubs_package_root(q);
    matches!(
        q.as_str(),
        "boto3.Session" | "boto3.session.Session" | "botocore.session.Session"
    ) || ((q.starts_with("boto3.") || q.starts_with("botocore.")) && q.ends_with(".Session"))
}
