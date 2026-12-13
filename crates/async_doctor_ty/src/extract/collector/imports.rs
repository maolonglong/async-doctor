//! Record unresolved `import` / `from … import` sites (bounded, first-party).

use std::path::{Path, PathBuf};

use async_doctor_core::UnresolvedImport;
use ruff_python_ast::{self as ast, Stmt};
use ruff_text_size::Ranged;

use super::CallCollector;

impl<'a, 'db> CallCollector<'a, 'db> {
    pub(crate) fn note_import_stmt(&mut self, stmt: &ast::StmtImport) {
        if !self.index.record_unresolved_imports {
            return;
        }
        for alias in &stmt.names {
            let module = alias.name.as_str();
            let head = head_module(module);
            if self.is_first_party_head(head) {
                if self
                    .index
                    .first_party_modules
                    .is_some_and(|m| m.contains(module))
                {
                    continue;
                }
            } else if fast_is_known_stdlib_module(module) {
                continue;
            }
            if let Some(resolved) = self.model.resolve_module(Some(module), 0) {
                if !self.resolved_module_is_stdlib(&resolved, head) {
                    self.note_resolved_third_party_if_applicable(head);
                }
            } else {
                self.classify_failed_import(alias.range(), module, /*relative=*/ false);
            }
        }
    }

    pub(crate) fn note_import_from_stmt(&mut self, stmt: &ast::StmtImportFrom) {
        if !self.index.record_unresolved_imports {
            return;
        }
        let module = stmt.module.as_ref().map(|m| m.as_str());
        let level = stmt.level;
        if level == 0 {
            if let Some(m) = module {
                let head = head_module(m);
                if self.is_first_party_head(head) {
                    if self
                        .index
                        .first_party_modules
                        .is_some_and(|mods| mods.contains(m))
                    {
                        return;
                    }
                } else if fast_is_known_stdlib_module(m) {
                    return;
                }
            }
        } else {
            if self.relative_import_in_first_party_modules(level, module)
                || self.relative_import_exists_on_disk(level, module)
            {
                return;
            }
        }
        if let Some(resolved) = self.model.resolve_module(module, level) {
            if level == 0
                && let Some(m) = module
            {
                let head = head_module(m);
                if !self.resolved_module_is_stdlib(&resolved, head) {
                    self.note_resolved_third_party_if_applicable(head);
                }
            }
            return;
        }
        let key = import_from_module_key(module, level);
        self.classify_failed_import(stmt.range(), &key, level > 0);
    }

    fn relative_import_in_first_party_modules(&self, level: u32, module: Option<&str>) -> bool {
        let Some(mods) = self.index.first_party_modules else {
            return false;
        };
        let is_pkg_init = self.ctx.rel.ends_with("/__init__.py") || self.ctx.rel == "__init__.py";
        let mut parts: Vec<&str> = if self.ctx.module.is_empty() {
            Vec::new()
        } else {
            self.ctx.module.split('.').collect()
        };
        let drop_count = if is_pkg_init {
            (level as usize).saturating_sub(1)
        } else {
            level as usize
        };
        if drop_count > parts.len() {
            return false;
        }
        parts.truncate(parts.len() - drop_count);
        if let Some(m) = module
            && !m.is_empty()
        {
            parts.extend(m.split('.'));
        }
        if parts.is_empty() {
            return false;
        }
        mods.contains(&parts.join("."))
    }

    /// `from .…` / `from ..…` target present on disk relative to this file.
    fn relative_import_exists_on_disk(&self, level: u32, module: Option<&str>) -> bool {
        let Some(base) = relative_import_base(
            Path::new(self.ctx.db.project_root().as_str()),
            &self.ctx.rel,
            level,
        ) else {
            return false;
        };
        match module {
            None | Some("") => package_dir_exists(&base),
            Some(m) => module_exists_under(&base, m),
        }
    }

    fn classify_failed_import(
        &mut self,
        range: ruff_text_size::TextRange,
        module: &str,
        relative: bool,
    ) {
        let head = head_module(module);
        // Relative imports are always a first-party concern.
        if relative || self.is_first_party_head(head) {
            self.push_unresolved_import(range, module);
        } else if !head.is_empty() {
            self.note_missing_third_party(head);
        }
    }

    pub(super) fn head_exists_as_first_party_fs(&self, head: &str) -> bool {
        let project = Path::new(self.ctx.db.project_root().as_str());
        if first_party_head_at(project, head) {
            return true;
        }
        let src_dir = project.join("src");
        if src_dir.is_dir() && first_party_head_at(&src_dir, head) {
            return true;
        }
        for root in self.ctx.db.extra_src_roots() {
            if first_party_head_at(Path::new(root.as_str()), head) {
                return true;
            }
        }
        // Scan root *is* the package named `head`.
        project.file_name().and_then(|s| s.to_str()) == Some(head)
            && project.join("__init__.py").is_file()
    }

    fn note_missing_third_party(&mut self, head: &str) {
        if self
            .facts
            .unresolved_third_party_modules
            .iter()
            .any(|m| m == head)
        {
            return;
        }
        self.facts
            .unresolved_third_party_modules
            .push(head.to_string());
    }

    fn resolved_module_is_stdlib(
        &self,
        resolved: &ty_module_resolver::Module<'db>,
        head: &str,
    ) -> bool {
        if fast_is_known_stdlib_module(head) {
            return true;
        }
        let db = self.model.db();
        resolved
            .search_path(db)
            .is_some_and(|sp| sp.is_standard_library())
            || resolved
                .file(db)
                .is_some_and(|f| matches!(f.path(db), ruff_db::files::FilePath::Vendored(_)))
    }

    fn note_resolved_third_party_if_applicable(&mut self, head: &str) {
        if head.is_empty() || self.is_first_party_head(head) {
            return;
        }
        if self
            .facts
            .resolved_third_party_modules
            .iter()
            .any(|m| m == head)
        {
            return;
        }
        self.facts
            .resolved_third_party_modules
            .push(head.to_string());
    }

    fn push_unresolved_import(&mut self, range: ruff_text_size::TextRange, module: &str) {
        let line = self.ctx.line_of(range.start());
        let text = self.ctx.snippet(range);
        let file = self.ctx.rel.clone();
        // Dedupe per (file, module) — top-level + function-local same miss → 1.
        if self
            .facts
            .unresolved_imports
            .iter()
            .any(|u| u.file == file && u.module == module)
        {
            return;
        }
        self.facts.unresolved_imports.push(UnresolvedImport {
            file,
            line,
            module: module.to_string(),
            text,
        });
    }
}

fn head_module(module: &str) -> &str {
    module
        .trim_start_matches('.')
        .split('.')
        .next()
        .unwrap_or("")
}

fn first_party_head_at(root: &Path, head: &str) -> bool {
    if head.is_empty() {
        return false;
    }
    let as_dir = root.join(head);
    let as_py = root.join(format!("{head}.py"));
    as_dir.is_dir() || as_py.is_file()
}

/// Package directory that a relative import with `level` dots starts from,
/// given the importing file's project-relative path.
fn relative_import_base(project_root: &Path, file_rel: &str, level: u32) -> Option<PathBuf> {
    if level == 0 {
        return None;
    }
    let file = project_root.join(file_rel.replace('\\', "/"));
    // Package containing this module = parent of the file (works for both
    // `pkg/mod.py` and `pkg/__init__.py`).
    let mut base = file.parent()?.to_path_buf();
    // level=1 → stay; level=2 → one parent up; …
    for _ in 1..level {
        base = base.parent()?.to_path_buf();
    }
    Some(base)
}

fn package_dir_exists(dir: &Path) -> bool {
    // Regular packages (`__init__.py`) and PEP 420 namespace packages (bare dirs).
    dir.is_dir()
}

fn module_exists_under(base: &Path, dotted: &str) -> bool {
    if dotted.is_empty() {
        return package_dir_exists(base);
    }
    let rel = dotted.replace('.', "/");
    let as_pkg = base.join(&rel);
    if package_dir_exists(&as_pkg) {
        return true;
    }
    let as_py = base.join(format!("{rel}.py"));
    let as_pyi = base.join(format!("{rel}.pyi"));
    as_py.is_file() || as_pyi.is_file()
}

fn import_from_module_key(module: Option<&str>, level: u32) -> String {
    let dots = ".".repeat(level as usize);
    match module {
        Some(m) if !m.is_empty() => format!("{dots}{m}"),
        _ if dots.is_empty() => "<unknown>".into(),
        _ => dots,
    }
}

/// Dispatch import recording from the visitor.
pub(crate) fn note_if_import(collector: &mut CallCollector<'_, '_>, stmt: &Stmt) {
    match stmt {
        Stmt::Import(i) => collector.note_import_stmt(i),
        Stmt::ImportFrom(i) => collector.note_import_from_stmt(i),
        _ => {}
    }
}

fn fast_is_known_stdlib_module(module: &str) -> bool {
    if !module.contains('.') {
        return matches!(
            module,
            "__future__"
                | "abc"
                | "argparse"
                | "asyncio"
                | "base64"
                | "bisect"
                | "builtins"
                | "calendar"
                | "codecs"
                | "collections"
                | "concurrent"
                | "contextlib"
                | "contextvars"
                | "copy"
                | "csv"
                | "dataclasses"
                | "datetime"
                | "decimal"
                | "difflib"
                | "enum"
                | "errno"
                | "fnmatch"
                | "fractions"
                | "functools"
                | "gc"
                | "glob"
                | "hashlib"
                | "heapq"
                | "html"
                | "http"
                | "importlib"
                | "inspect"
                | "io"
                | "ipaddress"
                | "itertools"
                | "json"
                | "logging"
                | "math"
                | "multiprocessing"
                | "operator"
                | "os"
                | "pathlib"
                | "platform"
                | "pprint"
                | "queue"
                | "random"
                | "re"
                | "secrets"
                | "select"
                | "shlex"
                | "shutil"
                | "signal"
                | "socket"
                | "sqlite3"
                | "ssl"
                | "statistics"
                | "string"
                | "struct"
                | "subprocess"
                | "sys"
                | "tarfile"
                | "tempfile"
                | "textwrap"
                | "threading"
                | "time"
                | "traceback"
                | "types"
                | "typing"
                | "unicodedata"
                | "unittest"
                | "urllib"
                | "uuid"
                | "warnings"
                | "weakref"
                | "zipfile"
        );
    }
    matches!(
        module,
        "collections.abc"
            | "concurrent.futures"
            | "email.message"
            | "email.mime"
            | "email.utils"
            | "http.client"
            | "http.cookies"
            | "http.server"
            | "importlib.abc"
            | "importlib.machinery"
            | "importlib.metadata"
            | "importlib.resources"
            | "importlib.util"
            | "logging.config"
            | "logging.handlers"
            | "os.path"
            | "unittest.mock"
            | "urllib.error"
            | "urllib.parse"
            | "urllib.request"
    )
}
