//! Call graph, propagation, grading, and report types. This crate must not depend on ty/ruff.

mod context;
mod environment;
mod graph;
mod id;
mod propagate;
mod report;
mod rule;
mod sink_sites;

pub use context::{
    EnclosingLoop, EnclosingLoopKind, ExecutionKind, ExecutionReachability, FunctionContext,
    LineCall, LineSuppression, LocalControlFlow, LoopEvaluation, OffloadPath, ReachabilityPath,
    SiteContext, SiteContextIndex, SiteFileStatus, paths_match,
};

pub use environment::{EnvironmentKind, ScanEnvironment};
pub use graph::{
    AnalyzeOptions, AntiPatternSite, CallEdge, CallKind, CalleeRef, ConditionTag, DecoratorRef,
    FunctionFact, FunctionId, LiteralArg, OffloadKind, ParamGuard, ProjectFacts, UnresolvedImport,
    is_non_production_entry_path,
};
pub use id::{FindingIdParts, finding_id, fix_group_id};
pub use propagate::{
    AsyncTwinHit, SinkHit, SinkTable, TwinConfidence, analyze, analyze_owned, analyze_with_options,
};
pub use report::{
    Advice, AdviceCategory, Candidate, ChainStep, EXIT_ERROR, EXIT_FINDINGS, EXIT_OK, Entry,
    EntryLabel, EntrySummary, Finding, Fix, GlobalChokePoint, Location, Report, SCHEMA_VERSION,
    ScanScope, ScopeMode, ScopeStatus, SinkSiteSummary, TOOL_VERSION, UnresolvedPattern,
    UnusedSuppression,
};
pub use rule::RuleId;
pub use sink_sites::{
    global_choke_point, group_choke_point, primary_sink_step, summarize as summarize_sink_sites,
    summarize_entries,
};
