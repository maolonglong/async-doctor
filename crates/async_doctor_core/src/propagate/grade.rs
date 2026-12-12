//! Grading helpers: conditions, param guards, file-IO merge, shortest paths.

mod merge;

pub(super) use merge::{merge_file_io_findings, merge_same_line_ctor_call_findings};

use std::collections::BTreeMap;

use rustc_hash::{FxHashMap, FxHashSet};

pub(super) type ItemSpanMap = BTreeMap<String, Vec<(String, u32, u32)>>;
pub(super) type ClassInitIndex<'a> = FxHashMap<(&'a str, &'a str), Vec<(String, u32, u32)>>;
pub(super) type EmittedSitesMap = FxHashMap<String, (FunctionId, String, u32)>;
pub(super) type EmittedSet = FxHashSet<String>;

use crate::graph::{
    CallEdge, CalleeRef, ConditionTag, DecoratorRef, FunctionId, LiteralArg, ParamGuard,
    ProjectFacts, is_non_production_entry_path,
};
use crate::id::{FindingIdParts, finding_id};
use crate::report::{ChainStep, EntryLabel};

/// Compute a collision-free finding/candidate/advice ID for a concrete site.
///
/// Re-visits of the exact same `(entry, file, line)` site return `None`
/// (deduplicated). Distinct sites whose raw `occurrence` collided because two
/// callees normalized to one canonical sink increment `occurrence` instead of
/// panicking or dropping the second site.
pub(super) fn unique_site_finding_id(
    mut parts: FindingIdParts<'_>,
    entry_id: FunctionId,
    site: (&str, u32),
    emitted_sites: &mut EmittedSitesMap,
    emitted: &mut EmittedSet,
) -> Option<String> {
    loop {
        let id = finding_id(parts);
        if let Some((prev_entry, prev_file, prev_line)) = emitted_sites.get(&id) {
            if *prev_entry == entry_id && prev_file == site.0 && *prev_line == site.1 {
                return None;
            }
            parts.occurrence = parts.occurrence.saturating_add(1);
            continue;
        }
        if emitted.contains(&id) {
            parts.occurrence = parts.occurrence.saturating_add(1);
            continue;
        }
        emitted_sites.insert(id.clone(), (entry_id, site.0.to_string(), site.1));
        emitted.insert(id.clone());
        return Some(id);
    }
}

pub(super) fn label_rank(label: EntryLabel) -> u8 {
    match label {
        EntryLabel::Route => 0,
        EntryLabel::Lifecycle => 1,
        EntryLabel::Task => 2,
        EntryLabel::Other => 3,
    }
}

pub(super) fn chain_step_for(
    caller: &crate::graph::FunctionFact,
    file: String,
    line: u32,
    end_line: u32,
    text: String,
    resolution: String,
) -> ChainStep {
    let text = truncate_hop_text(&text);
    let step = if caller.is_third_party {
        ChainStep::third_party(file, line, text, caller.package_name.clone())
    } else {
        ChainStep::project(file, line, text)
    };
    step.with_end_line(end_line).with_resolution(resolution)
}

/// Describe how a call-graph edge was resolved (for `why` evidence).
pub(super) fn resolution_for_edge(facts: &ProjectFacts, edge: &crate::graph::CallEdge) -> String {
    use crate::graph::CalleeRef;
    match &edge.callee {
        CalleeRef::Project(id) => {
            let callee = facts.function(*id);
            if callee.is_third_party {
                match &callee.package_name {
                    Some(pkg) => {
                        format!("third-party follow → `{}` ({pkg})", callee.full_qualname())
                    }
                    None => format!("third-party follow → `{}`", callee.full_qualname()),
                }
            } else {
                format!("resolved call → `{}`", callee.full_qualname())
            }
        }
        CalleeRef::External { qualname } => {
            format!("typed external → `{qualname}`")
        }
        CalleeRef::Unresolved { reason } => format!("unresolved ({reason})"),
        CalleeRef::Offload(kind) => format!("offload boundary (`{}`)", kind.as_str()),
        CalleeRef::ParamInvoke { index } => {
            format!("higher-order arg (positional {index})")
        }
        CalleeRef::AntiPattern(site) => {
            format!("typed external → `{}`", site.display_key())
        }
    }
}

/// Chain hops must be a single line — multi-line calls that split right after
/// an opener (`asyncio.to_thread(\n    fn, ...`) collapse whitespace across
/// lines into one readable snippet; otherwise keep the first non-empty line.
pub(super) fn truncate_hop_text(text: &str) -> String {
    const MAX_COLLAPSED_CHARS: usize = 96;
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(text.trim());
    let has_more_lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .nth(1)
        .is_some();
    if !has_more_lines || !matches!(first.as_bytes().last(), Some(b'(' | b'[' | b'{' | b',')) {
        return first.to_string();
    }
    let mut collapsed = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !collapsed.is_empty()
            && !matches!(collapsed.as_bytes().last(), Some(b'(' | b'[' | b'{'))
            && !matches!(line.as_bytes().first(), Some(b')' | b']' | b'}' | b','))
        {
            collapsed.push(' ');
        }
        collapsed.push_str(line);
        if collapsed.chars().count() > MAX_COLLAPSED_CHARS {
            break;
        }
    }
    if collapsed.chars().count() <= MAX_COLLAPSED_CHARS {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(MAX_COLLAPSED_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Aggregate key for unresolved sites: prefer a stable callee-ish snippet.
pub(super) fn unresolved_pattern(reason: &str, text: &str) -> String {
    let t = text.trim();
    // Keep a short head of the call text (before `(`) when present.
    if let Some(head) = t.split('(').next() {
        let head = head.trim();
        if !head.is_empty() && head.len() <= 80 {
            return format!("{reason}:{head}");
        }
    }
    reason.to_string()
}

/// Merge hop tags into a coherent list: never keep unconditional/all-paths
/// alongside any branch-like tag.
pub(super) fn reconcile_conditions(tags: &[ConditionTag]) -> Vec<String> {
    let has_branch = tags.iter().any(|t| t.is_branch_like());
    let has_loop = tags.contains(&ConditionTag::Loop);
    let has_cache = tags.contains(&ConditionTag::CacheMissDependent);
    let has_async_branch = tags.contains(&ConditionTag::AsyncBranch);
    let mut out = Vec::new();
    if has_loop {
        out.push(ConditionTag::Loop.as_str().to_string());
    }
    if has_cache {
        out.push(ConditionTag::CacheMissDependent.as_str().to_string());
    }
    // Emit async-branch for if/else/try/match (and when both cache + other branch tags appear).
    if has_async_branch || (has_branch && !has_cache) {
        out.push(ConditionTag::AsyncBranch.as_str().to_string());
    }
    if !has_branch && !has_loop {
        if tags.contains(&ConditionTag::Unconditional) {
            out.push(ConditionTag::Unconditional.as_str().to_string());
        }
        if tags.contains(&ConditionTag::AllPaths) {
            out.push(ConditionTag::AllPaths.as_str().to_string());
        }
        if out.is_empty() {
            out.push(ConditionTag::Unconditional.as_str().to_string());
            out.push(ConditionTag::AllPaths.as_str().to_string());
        }
    }
    out
}

#[derive(PartialEq, Eq)]
struct PendingGuard {
    guard: ParamGuard,
    // Unknown flags on sinks and installed code demote the path. Unknown
    // first-party intermediate branches only carry the async-branch tag.
    demote_unknown: bool,
}

fn argument(edge: &CallEdge, params: &[String], index: u32) -> Option<LiteralArg> {
    let name = params.get(index as usize)?;
    if let Some((_, lit)) = edge.keyword_literals.iter().find(|(k, _)| k == name) {
        return *lit;
    }
    let pos = (index as usize).checked_sub(usize::from(edge.is_bound_call))?;
    edge.positional_literals.get(pos).copied().flatten()
}

/// Reject impossible calls before marking their caller visited: `get()` must
/// not hide a later `get(stream=True)` reaching the same guarded sink.
fn bind_guards(
    guards: &[PendingGuard],
    edge: &CallEdge,
    params: &[String],
    mut conditional: bool,
    installed_caller: bool,
) -> Option<(Vec<PendingGuard>, bool)> {
    if guards.is_empty() && edge.param_guards.is_empty() {
        return Some((Vec::new(), conditional));
    }
    let mut forwarded = Vec::new();
    for &PendingGuard {
        guard,
        demote_unknown,
    } in guards
    {
        match argument(edge, params, guard.index) {
            Some(LiteralArg::Param(index)) => forwarded.push(PendingGuard {
                guard: ParamGuard { index, ..guard },
                demote_unknown,
            }),
            Some(LiteralArg::True) if guard.inverted => return None,
            Some(LiteralArg::False | LiteralArg::None) if !guard.inverted => return None,
            Some(_) => {}
            None => conditional |= demote_unknown,
        }
    }
    forwarded.extend(edge.param_guards.iter().map(|&guard| PendingGuard {
        guard,
        demote_unknown: installed_caller,
    }));
    // Repeated forwarding can bind several guards to one parameter. A cycle
    // must not grow the conjunction, or require both polarities of a flag.
    forwarded.sort_unstable_by_key(|g| g.guard.index);
    forwarded.dedup_by(|a, b| {
        if a.guard != b.guard {
            return false;
        }
        b.demote_unknown |= a.demote_unknown;
        true
    });
    if forwarded
        .windows(2)
        .any(|pair| pair[0].guard.index == pair[1].guard.index)
    {
        return None;
    }
    Some((forwarded, conditional))
}

pub(super) struct PathToEntry {
    pub(super) entry: FunctionId,
    /// Edges from entry toward the seed caller (may be empty if seed is inside entry).
    pub(super) edges: Vec<usize>,
    pub(super) conditional: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RequiredPred {
    Any,
    Edge(usize),
    Caller(FunctionId),
}

struct WalkState {
    node: FunctionId,
    required: RequiredPred,
    guards: Vec<PendingGuard>,
    conditional: bool,
    // State index toward the seed and the edge to that state. A recursive
    // path can revisit the seed function with different arguments.
    via: Option<(usize, usize)>,
}

pub(super) fn shortest_paths_to_async_entries(
    facts: &ProjectFacts,
    reverse: &[Vec<usize>],
    seed: &CallEdge,
) -> Vec<PathToEntry> {
    let mut entries = Vec::new();
    let seed_caller = seed.caller;
    let seed_fn = facts.function(seed_caller);
    // Third-party async helpers (site-packages / dist-packages) are never entries.
    if seed_fn.is_async && !seed_fn.is_sync_route && !seed_fn.is_third_party {
        entries.push(PathToEntry {
            entry: seed_caller,
            edges: vec![],
            conditional: false,
        });
        // Production async defs stop here; non-production async helpers keep
        // walking upward so production routes awaiting them still surface.
        if !is_non_production_entry_path(&seed_fn.file) {
            return entries;
        }
    }

    let mut states = vec![WalkState {
        node: seed_caller,
        required: RequiredPred::Any,
        guards: seed
            .param_guards
            .iter()
            .map(|&guard| PendingGuard {
                guard,
                demote_unknown: true,
            })
            .collect(),
        conditional: false,
        via: None,
    }];
    let mut visited = FxHashMap::default();
    let mut entry_indices = FxHashMap::default();
    let seed_key = (seed_caller, RequiredPred::Any);
    visited.insert(seed_key, vec![0usize]);
    if !entries.is_empty() {
        entry_indices.insert(seed_key, (0, true));
    }

    let mut cursor = 0;
    while cursor < states.len() {
        let current = cursor;
        cursor += 1;
        let WalkState { node, required, .. } = states[current];
        // A materialized callback already identifies its binding call. Scanning
        // all callers for each binding would be quadratic in the fan-in.
        let preds = match required {
            RequiredPred::Edge(ref idx) => {
                let Some(edge) = facts.edges.get(*idx) else {
                    continue;
                };
                if edge.is_offload_wrapper || edge.callee != CalleeRef::Project(node) {
                    continue;
                }
                std::slice::from_ref(idx)
            }
            _ => &reverse[node.index()],
        };
        for &edge_idx in preds {
            let edge = &facts.edges[edge_idx];
            if let RequiredPred::Caller(caller) = required
                && edge.caller != caller
            {
                continue;
            }
            let pred = edge.caller;
            let next_req = edge
                .context_from_edge
                .map(RequiredPred::Edge)
                .or_else(|| edge.context_from_caller.map(RequiredPred::Caller))
                .unwrap_or(RequiredPred::Any);
            let pred_fn = facts.function(pred);
            let installed = pred_fn.is_installed_third_party();
            // Never treat installed third-party async as an entry, and do not walk
            // *through* it toward first-party callers (stops FPs via awaited
            // library internals). Outside-editable follow-only async may be
            // traversed so scan-root callers still surface.
            if installed && pred_fn.is_async {
                continue;
            }
            let Some((guards, conditional)) = bind_guards(
                &states[current].guards,
                edge,
                &facts.function(node).param_names,
                states[current].conditional,
                installed,
            ) else {
                continue;
            };
            let key = (pred, next_req);
            if pred_fn.is_async && !pred_fn.is_sync_route {
                // BFS finds the shortest witness first at each confidence level.
                // Only a proven path can replace a conditional one.
                let uncertain = conditional || guards.iter().any(|g| g.demote_unknown);
                let path = || {
                    let mut edges = vec![edge_idx];
                    let mut cur = current;
                    while let Some((child, eidx)) = states[cur].via {
                        edges.push(eidx);
                        cur = child;
                    }
                    PathToEntry {
                        entry: pred,
                        edges,
                        conditional: uncertain,
                    }
                };
                let (slot, walk_up) = *entry_indices.entry(key).or_insert_with(|| {
                    entries.push(path());
                    (
                        entries.len() - 1,
                        is_non_production_entry_path(&pred_fn.file),
                    )
                });
                if entries[slot].conditional && !uncertain {
                    entries[slot] = path();
                }
                if !walk_up {
                    continue;
                }
            }
            // A shorter path covers this one only if every binding that can
            // satisfy this path also satisfies it with at least as much proof.
            let prior = visited.entry(key).or_default();
            if prior.iter().any(|&i| {
                let seen = &states[i];
                (!seen.conditional || conditional) && seen.guards.iter().all(|g| guards.contains(g))
            }) {
                continue;
            }
            prior.push(states.len());
            states.push(WalkState {
                node: pred,
                required: next_req,
                guards,
                conditional,
                via: Some((current, edge_idx)),
            });
        }
    }

    entries
}

/// Cheap, idempotent path ops (`mkdir(exist_ok=True)`, `makedirs(exist_ok=True)`,
/// `unlink(missing_ok=True)`) grade as candidates; the flag must be a literal
/// `True` (keyword, or its stdlib positional slot). `Path.touch` is a candidate
/// in the sink table itself.
pub(super) fn is_cheap_path_op(qualname: &str, edge: &CallEdge) -> bool {
    let (flag, positional) = match qualname {
        "pathlib.Path.mkdir" | "os.makedirs" => ("exist_ok", 2),
        "pathlib.Path.unlink" => ("missing_ok", 0),
        _ => return false,
    };
    edge.keyword_literals
        .iter()
        .any(|(k, v)| k == flag && *v == Some(LiteralArg::True))
        || edge.positional_literals.get(positional).copied().flatten() == Some(LiteralArg::True)
}

/// `functools.cache` / `functools.lru_cache` decorated function: its body only
/// runs on a cache miss.
pub(super) fn is_memoized(facts: &ProjectFacts, fid: FunctionId) -> bool {
    facts.decorator_refs.get(&fid).is_some_and(|refs| {
        refs.iter().any(|r| {
            matches!(r, DecoratorRef::External(q)
                if matches!(q.as_str(), "functools.cache" | "functools.lru_cache"))
        })
    })
}

pub(super) fn build_class_inits<'a>(facts: &'a ProjectFacts) -> ClassInitIndex<'a> {
    let mut out: ClassInitIndex<'a> = FxHashMap::default();
    for f in &facts.functions {
        if f.is_third_party || f.file.is_empty() {
            continue;
        }
        if let Some(class_qual) = f.qualname.strip_suffix(".__init__") {
            out.entry((f.file.as_str(), class_qual)).or_default().push((
                f.file.clone(),
                f.line,
                f.end_line.max(f.line),
            ));
        }
    }
    out
}

fn push_function_spans(
    facts: &ProjectFacts,
    class_inits: &ClassInitIndex<'_>,
    fid: FunctionId,
    out: &mut Vec<(String, u32, u32)>,
) {
    let f = facts.function(fid);
    if f.is_third_party || f.file.is_empty() {
        return;
    }
    out.push((f.file.clone(), f.line, f.end_line.max(f.line)));
    if let Some((class_qual, _method)) = f.qualname.rsplit_once('.')
        && let Some(inits) = class_inits.get(&(f.file.as_str(), class_qual))
    {
        out.extend(inits.iter().cloned());
    }
}

pub(super) fn collect_item_spans(
    facts: &ProjectFacts,
    class_inits: &ClassInitIndex<'_>,
    path: &PathToEntry,
    terminal_edge: &CallEdge,
) -> Vec<(String, u32, u32)> {
    let mut spans = Vec::new();
    push_function_spans(facts, class_inits, path.entry, &mut spans);
    for &eidx in &path.edges {
        let e = &facts.edges[eidx];
        push_function_spans(facts, class_inits, e.caller, &mut spans);
        if let CalleeRef::Project(fid) = e.callee {
            push_function_spans(facts, class_inits, fid, &mut spans);
        }
        if let Some(bi) = e.context_from_edge {
            if let Some(be) = facts.edges.get(bi) {
                push_function_spans(facts, class_inits, be.caller, &mut spans);
            }
        } else if let Some(binder) = e.context_from_caller {
            push_function_spans(facts, class_inits, binder, &mut spans);
        }
    }
    push_function_spans(facts, class_inits, terminal_edge.caller, &mut spans);
    if let CalleeRef::Project(fid) = terminal_edge.callee {
        push_function_spans(facts, class_inits, fid, &mut spans);
    }
    for &fid in terminal_edge.positional_callables.iter().flatten() {
        push_function_spans(facts, class_inits, fid, &mut spans);
    }
    for (_, fid) in &terminal_edge.keyword_callables {
        push_function_spans(facts, class_inits, *fid, &mut spans);
    }
    spans.sort();
    spans.dedup();
    spans
}
