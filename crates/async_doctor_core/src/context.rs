//! Factual execution context types for `async-doctor why --context`.
//!
//! Answers how a `file:line` location executes in the analyzed call graph
//! (enclosing function, direct event-loop paths, offload boundaries, sync-only
//! callers, calls resolved at the line, and coverage unknowns) without emitting
//! findings, candidates, or advice.

mod query;

use serde::{Deserialize, Serialize};

use crate::report::{ChainStep, Entry, EntryLabel};

pub use query::SiteContextIndex;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Whether the queried file was part of the scanned project graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SiteFileStatus {
    /// File was discovered and analyzed in this scan.
    Analyzed,
    /// File was skipped during extraction (parse error, timeout, or IO error).
    Skipped,
    /// File was not discovered under the scan root (missing, ignored, or non-`.py`).
    NotInScan,
}

/// Enclosing Python function or method covering the queried line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionContext {
    /// Scope-qualified name (`fn`, `Class.method`, `outer.inner`).
    pub name: String,
    /// `module:qualname` when module is non-empty, else `qualname`.
    pub full_qualname: String,
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    pub is_async: bool,
    pub is_generator: bool,
    pub label: EntryLabel,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_sync_route: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offload_decorator: Option<String>,
}

/// Factual classification of how the enclosing scope executes relative to the event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionKind {
    /// Inside an `async def` executing directly on the event loop.
    EventLoop,
    /// Inside a sync `def` reached directly on the event loop from at least one async entry.
    EventLoopViaSyncHelper,
    /// Inside a sync `def` reached both directly on the event loop and through an offload boundary.
    MixedEventLoopAndOffload,
    /// Inside a sync `def` reached from async code only through offload boundaries or a sync threadpool route.
    Offloaded,
    /// Inside a sync `def` with no observed path from any async entry in this scan.
    NoObservedAsyncCaller,
    /// Module top-level code outside any `def` or `async def`.
    ModuleScope,
    /// File was skipped or outside the scan root.
    Unknown,
}

/// Shortest observed call chain from an async entry to the queried function on the event loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReachabilityPath {
    pub entry: Entry,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<ChainStep>,
}

/// Observed offload boundary (`to_thread`, `run_in_executor`, `@sync_to_async`, sync route)
/// reaching the queried function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffloadPath {
    pub kind: String,
    pub file: String,
    pub line: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<ChainStep>,
}

/// Cross-file reachability and offload summary for the queried site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionReachability {
    pub kind: ExecutionKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_loop_paths: Vec<ReachabilityPath>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub total_event_loop_entries: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offload_paths: Vec<OffloadPath>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub total_offload_paths: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sync_caller_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_sync_caller: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omitted_non_production_entries: bool,
}

/// Kind of enclosing loop or comprehension covering a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EnclosingLoopKind {
    For,
    AsyncFor,
    While,
    ListComp,
    SetComp,
    DictComp,
    GeneratorExp,
}

/// Whether an enclosing loop or comprehension evaluates eagerly at the site or lazily.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoopEvaluation {
    /// Iterated immediately at this site (`for`, `while`, list/set/dict comprehension, or known eager consumer).
    Eager,
    /// Defined lazily here (e.g. returned or assigned generator expression); body runs when consumed.
    Lazy,
    /// Generator expression passed to a call whose consumption behavior is not proven statically.
    Unknown,
}

/// One enclosing loop or comprehension clause covering the queried line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnclosingLoop {
    pub kind: EnclosingLoopKind,
    pub line: u32,
    pub end_line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterable: Option<String>,
    /// True when the loop header is `async for` or its body contains an `await`,
    /// `async for`, or `async with` (excluding nested functions/lambdas).
    /// Presence of a suspension point does not guarantee yielding on every iteration.
    pub has_suspension_point: bool,
    pub evaluation: LoopEvaluation,
}

/// Local AST loop/yield structure around the queried line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalControlFlow {
    /// Enclosing loops and comprehension clauses from outermost to innermost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loops: Vec<EnclosingLoop>,
    /// True when the line lies inside a `lambda` expression (body executes when called).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inside_lambda: bool,
    /// True when the enclosing function is a generator or async generator (body executes when iterated).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inside_generator: bool,
    /// True when the line sits inside an eager loop/comprehension with no `await`/`async for`/`async with`
    /// and is not deferred inside a `lambda`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_sync_no_yield_loop: bool,
    /// True when an `await` expression overlaps this line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub line_has_await: bool,
}

/// One call edge extracted at the queried line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineCall {
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub text: String,
    pub resolution: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_awaited: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_offload: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_unresolved: bool,
}

/// Inline `# async-doctor: ignore[rule]: reason` pragma covering the queried line or enclosing function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineSuppression {
    pub file: String,
    pub line: u32,
    pub rule: String,
    pub reason: String,
}

/// Complete factual context returned by `async-doctor why --context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteContext {
    pub file_status: SiteFileStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<FunctionContext>,
    pub execution: ExecutionReachability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_flow: Option<LocalControlFlow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls_at_line: Vec<LineCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressions: Vec<LineSuppression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<String>,
}

/// Component-aware path matcher (`pkg/a.py` matches `src/pkg/a.py`; `a.py` never matches `data.py`).
pub fn paths_match(a: &str, b: &str) -> bool {
    let norm_comps = |p: &str| -> Vec<String> {
        p.replace('\\', "/")
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(ToOwned::to_owned)
            .collect()
    };
    let ac = norm_comps(a);
    let bc = norm_comps(b);
    if ac.is_empty() || bc.is_empty() {
        return false;
    }
    if ac.len() <= bc.len() {
        bc[bc.len() - ac.len()..] == ac[..]
    } else {
        ac[ac.len() - bc.len()..] == bc[..]
    }
}
