//! Human-readable text rendering for `async-doctor why --context`.

use std::io::Write;

use async_doctor_core::{
    EnclosingLoopKind, ExecutionKind, LocalControlFlow, LoopEvaluation, SiteContext, SiteFileStatus,
};

pub(super) fn write_site_context(
    out: &mut impl Write,
    file: &str,
    line: u32,
    ctx: &SiteContext,
) -> anyhow::Result<()> {
    writeln!(out, "Execution context for {file}:{line}:")?;
    let status = match ctx.file_status {
        SiteFileStatus::Analyzed => "analyzed",
        SiteFileStatus::Skipped => "skipped",
        SiteFileStatus::NotInScan => "not-in-scan",
    };
    if ctx.file_status != SiteFileStatus::Analyzed {
        writeln!(out, "  File:       {status}")?;
    }
    if let Some(f) = &ctx.function {
        let kw = if f.is_async { "async def" } else { "def" };
        let mut notes = Vec::new();
        if f.is_generator {
            notes.push("generator");
        }
        if f.is_sync_route {
            notes.push("sync route");
        }
        if let Some(dec) = &f.offload_decorator {
            writeln!(
                out,
                "  Function:   {kw} {} ({}:{}-{}, @{dec})",
                f.name, f.file, f.line, f.end_line
            )?;
        } else if notes.is_empty() {
            writeln!(
                out,
                "  Function:   {kw} {} ({}:{}-{})",
                f.name, f.file, f.line, f.end_line
            )?;
        } else {
            writeln!(
                out,
                "  Function:   {kw} {} ({}:{}-{}, {})",
                f.name,
                f.file,
                f.line,
                f.end_line,
                notes.join(", ")
            )?;
        }
    }
    let exec_label = match ctx.execution.kind {
        ExecutionKind::EventLoop => "event-loop",
        ExecutionKind::EventLoopViaSyncHelper => "event-loop (via sync helper)",
        ExecutionKind::MixedEventLoopAndOffload => {
            "mixed (reached both directly on event loop and via offload)"
        }
        ExecutionKind::Offloaded => "offloaded (worker thread / threadpool)",
        ExecutionKind::NoObservedAsyncCaller => "no observed async caller",
        ExecutionKind::ModuleScope => "module scope (outside any function)",
        ExecutionKind::Unknown => "unknown",
    };
    writeln!(out, "  Execution:  {exec_label}")?;

    if !ctx.execution.event_loop_paths.is_empty() {
        writeln!(
            out,
            "  Event-loop paths ({} entry/entries):",
            ctx.execution.total_event_loop_entries
        )?;
        for path in &ctx.execution.event_loop_paths {
            let hops: Vec<String> = path
                .chain
                .iter()
                .map(|s| format!("{}:{} `{}`", s.file, s.line, s.text))
                .collect();
            writeln!(
                out,
                "    - async def {} ({}:{}) -> {}",
                path.entry.name,
                path.entry.file,
                path.entry.line,
                hops.join(" -> ")
            )?;
        }
        if ctx.execution.total_event_loop_entries as usize > ctx.execution.event_loop_paths.len() {
            writeln!(
                out,
                "    ... and {} more (pass --expand to list all)",
                ctx.execution.total_event_loop_entries as usize
                    - ctx.execution.event_loop_paths.len()
            )?;
        }
    }

    if !ctx.execution.offload_paths.is_empty() {
        writeln!(
            out,
            "  Offload paths ({} boundary/boundaries):",
            ctx.execution.total_offload_paths
        )?;
        for off in &ctx.execution.offload_paths {
            match &off.entry {
                Some(entry) => writeln!(
                    out,
                    "    - {} at {}:{} `{}` (from async def {} at {}:{})",
                    off.kind, off.file, off.line, off.text, entry.name, entry.file, entry.line
                )?,
                None => writeln!(
                    out,
                    "    - {} at {}:{} `{}`",
                    off.kind, off.file, off.line, off.text
                )?,
            }
        }
        if ctx.execution.total_offload_paths as usize > ctx.execution.offload_paths.len() {
            writeln!(
                out,
                "    ... and {} more (pass --expand to list all)",
                ctx.execution.total_offload_paths as usize - ctx.execution.offload_paths.len()
            )?;
        }
    }

    if ctx.execution.sync_caller_count > 0 {
        match ctx.execution.sample_sync_caller.as_deref() {
            Some(sample) => writeln!(
                out,
                "  Sync callers: {} observed sync-only caller(s) (e.g. {sample})",
                ctx.execution.sync_caller_count
            )?,
            None => writeln!(
                out,
                "  Sync callers: {} observed sync-only caller(s)",
                ctx.execution.sync_caller_count
            )?,
        }
    }

    if let Some(cf) = &ctx.control_flow {
        write_control_flow(out, cf)?;
    }

    if !ctx.calls_at_line.is_empty() {
        writeln!(out, "  Calls:")?;
        for call in &ctx.calls_at_line {
            let mode = if call.is_offload {
                "offload"
            } else if call.is_awaited {
                "awaited"
            } else {
                "sync"
            };
            writeln!(
                out,
                "    - line {}: `{}` — {} ({mode})",
                call.line, call.text, call.resolution
            )?;
        }
    }

    if !ctx.suppressions.is_empty() {
        writeln!(out, "  Suppressions:")?;
        for s in &ctx.suppressions {
            writeln!(
                out,
                "    - line {}: ignore[{}]: {}",
                s.line, s.rule, s.reason
            )?;
        }
    }

    if !ctx.unknowns.is_empty() {
        writeln!(out, "  Unknowns / limits:")?;
        for u in &ctx.unknowns {
            writeln!(out, "    - {u}")?;
        }
    }

    Ok(())
}

fn write_control_flow(out: &mut impl Write, cf: &LocalControlFlow) -> anyhow::Result<()> {
    if !cf.loops.is_empty() {
        writeln!(out, "  Loops:")?;
        for l in &cf.loops {
            let kind = match l.kind {
                EnclosingLoopKind::For => "for",
                EnclosingLoopKind::AsyncFor => "async-for",
                EnclosingLoopKind::While => "while",
                EnclosingLoopKind::ListComp => "list-comp",
                EnclosingLoopKind::SetComp => "set-comp",
                EnclosingLoopKind::DictComp => "dict-comp",
                EnclosingLoopKind::GeneratorExp => "generator-exp",
            };
            let span = if l.end_line > l.line {
                format!("lines {}-{}", l.line, l.end_line)
            } else {
                format!("line {}", l.line)
            };
            let susp = if l.has_suspension_point {
                "has suspension point"
            } else {
                "no suspension point"
            };
            let eval = match l.evaluation {
                LoopEvaluation::Eager => "",
                LoopEvaluation::Lazy => ", lazy",
                LoopEvaluation::Unknown => ", evaluation unknown",
            };
            match &l.iterable {
                Some(iter) => writeln!(out, "    - {kind} over `{iter}` ({span}, {susp}{eval})")?,
                None => writeln!(out, "    - {kind} ({span}, {susp}{eval})")?,
            }
        }
    }
    if cf.in_sync_no_yield_loop {
        writeln!(
            out,
            "  Sync loop:  inside a synchronous loop/comprehension with no await/yield point"
        )?;
    }
    if cf.inside_lambda {
        writeln!(
            out,
            "  Deferred:   inside a lambda (body executes when the lambda is called)"
        )?;
    }
    if cf.inside_generator {
        writeln!(
            out,
            "  Generator:  enclosing function yields (body executes when iterated)"
        )?;
    }
    Ok(())
}
