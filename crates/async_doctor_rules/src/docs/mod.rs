//! Long-form rule help for `async-doctor explain` and docs anchors.
//!
//! Absolute docs URLs point at the public GitHub tree so installed binaries
//! still have a clickable link.

/// Canonical rules document on GitHub (main branch).
pub const DOCS_RULES_BASE: &str =
    "https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md";

mod table;

pub use table::RULE_DOCS;

/// What a rule's diagnosis establishes, which decides how an agent treats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    /// Synchronous blocking work on the event-loop thread (findings).
    Blocking,
    /// A coroutine / async-protocol misuse that fails or drops work (findings).
    Protocol,
    /// A non-blocking performance or API-availability observation; never affects the exit code.
    Advice,
    /// A non-blocking correctness hazard (unreferenced Task GC, shared stateful session,
    /// cross-thread stateful offload, unshared local lock); never affects the exit code.
    CorrectnessAdvice,
    /// Reported only as a candidate for inspection; never affects the exit code.
    Candidate,
}

impl RuleKind {
    /// Short label for `explain` listings.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::Protocol => "protocol",
            Self::Advice | Self::CorrectnessAdvice => "advice",
            Self::Candidate => "candidate",
        }
    }

    /// What a diagnosis of this kind proves and does not prove.
    pub fn evidence_boundary(self) -> &'static str {
        match self {
            Self::Blocking => {
                "\
Proves: a resolved call chain runs this synchronous call on the event-loop\n\
thread when the async entry executes, with no offload cut on the chain.\n\
Parameter-guarded, unresolved, or branched third-party hops are reported as\n\
candidates instead; conditional branches in first-party code inside a proven\n\
chain stay findings tagged `async-branch`.\n\
Does not prove: how long the call blocks in production, that every caller of\n\
the containing function runs on a loop, or that an offload or async API keeps\n\
the same ownership, transaction, timeout, and cancellation behaviour."
            }
            Self::Protocol => {
                "\
Proves: when this path executes, Python raises (`TypeError` / `RuntimeError`)\n\
or creates coroutine work that never runs.\n\
Does not prove: that the path executes in production, or that changing the\n\
containing function between `def` and `async def` is safe for its callers."
            }
            Self::Advice => {
                "\
Proves: the pattern is present at this site.\n\
Does not prove: a defect or a measured cost. Treat it as an observation until\n\
the inspected code shows harm. Advice never changes the exit code."
            }
            Self::CorrectnessAdvice => {
                "\
Proves: this correctness hazard pattern is present at this site (such as an\n\
unreferenced Task subject to mid-execution GC, a shared stateful async session,\n\
cross-thread stateful handle offload, or an unshared local async lock).\n\
Does not prove: which lifecycle owner or concurrency contract the surrounding\n\
code expects. Prefer fixing the ownership or concurrency hazard when this code\n\
owns the lifecycle; waive only when an external mechanism guarantees safety.\n\
Advice never changes the exit code."
            }
            Self::Candidate => {
                "\
Proves: the analysis reached this site but could not establish the claim\n\
(conditional path, unresolved callee, or cost that depends on configuration).\n\
Does not prove: a problem. It is a lead to inspect, not a finding to fix, and\n\
never changes the exit code."
            }
        }
    }
}

/// How safely a coding agent can act on a rule without wider architectural decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actionability {
    /// Safe mechanical correction on the same object when already inside `async def`.
    LocalFix,
    /// Real tradeoffs exist: inspect callers/contracts and respect explicit anti-patterns.
    GuidedTradeoff,
    /// Diagnosis or observation only; intent or ownership must be established before editing.
    ReportOnly,
}

impl Actionability {
    /// Short label for `explain` listings and JSON metadata.
    pub const fn label(self) -> &'static str {
        match self {
            Self::LocalFix => "local-fix",
            Self::GuidedTradeoff => "guided-tradeoff",
            Self::ReportOnly => "report-only",
        }
    }

    /// Plain-English decision boundary printed in `explain` output so callers
    /// that did not load `SKILL.md` still see what the tier means.
    pub const fn meaning(self) -> &'static str {
        match self {
            Self::LocalFix => {
                "Safe same-object protocol edit when the containing function is already `async def`."
            }
            Self::GuidedTradeoff => {
                "Inspect callers, lifetime, and contracts before editing; waive or withhold when an edit would change behavior."
            }
            Self::ReportOnly => {
                "Proves the pattern, not intent or ownership; establish intent first or leave unchanged and ask."
            }
        }
    }
}

/// Stable documentation for one built-in rule.
#[derive(Debug, Clone, Copy)]
pub struct RuleDoc {
    pub id: &'static str,
    pub kind: RuleKind,
    pub actionability: Actionability,
    pub title: &'static str,
    /// One-line summary for agents and compact CLI output.
    pub summary: &'static str,
    /// Diagnostic explanation and limits of the available evidence.
    pub body: &'static str,
    /// Proven local protocol correction, or empty when no edit is established.
    pub fix: &'static str,
    /// Rule-specific facts to establish from the code before editing.
    pub check: &'static str,
    /// Positive editing guardrails and invariants a coding agent must preserve.
    pub guardrails: &'static str,
}

impl RuleDoc {
    /// Markdown / URL fragment, e.g. `#blocking-sleep`.
    pub fn docs_anchor(&self) -> String {
        format!("#{}", self.id)
    }

    /// Absolute docs URL for agents and installed binaries.
    pub fn docs_url(&self) -> String {
        format!("{DOCS_RULES_BASE}{}", self.docs_anchor())
    }

    /// Full text printed by `async-doctor explain <rule-id>`.
    /// Omits the repair section when [`Self::fix`] is empty.
    pub fn explain_text(&self) -> String {
        let guardrails = if self.guardrails.is_empty() {
            String::new()
        } else {
            format!("\n\nGuardrails\n{}", self.guardrails)
        };
        let correction = if self.fix.is_empty() {
            String::new()
        } else {
            format!("\n\nHow to fix\n{}", self.fix)
        };
        format!(
            "{id} — {title} [{kind}] [{actionability}]\n\n{summary}\n\nActionability\n{actionability}: {actionability_meaning}\n\nWhy it matters\n{body}\n\n\
             What this proves\n{boundary}\n\nCheck before editing\n{check}{guardrails}{correction}\n\n\
             Docs: {url}\n",
            id = self.id,
            title = self.title,
            kind = self.kind.label(),
            actionability = self.actionability.label(),
            actionability_meaning = self.actionability.meaning(),
            summary = self.summary,
            body = self.body,
            boundary = self.kind.evidence_boundary(),
            check = self.check,
            url = self.docs_url(),
        )
    }
}

/// Look up a rule by id (`blocking-sleep`), docs anchor (`#blocking-sleep`),
/// or display badge (`[blocking-sleep]`, `candidate:blocking-cpu`, `[advice:dangling-task]`).
pub fn rule_doc(id_or_anchor: &str) -> Option<&'static RuleDoc> {
    let unbracketed = id_or_anchor
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(id_or_anchor.trim());
    let trimmed = unbracketed.strip_prefix('#').unwrap_or(unbracketed);
    let id = trimmed
        .strip_prefix("candidate:")
        .or_else(|| trimmed.strip_prefix("advice:"))
        .unwrap_or(trimmed);
    RULE_DOCS.iter().find(|r| r.id == id)
}

/// Documentation for a candidate downgrade reason (e.g. `import-cold-load`, `short-lock`).
#[derive(Debug, Clone, Copy)]
pub struct CandidateReasonDoc {
    pub reason: &'static str,
    pub title: &'static str,
    pub rules: &'static [&'static str],
    pub summary: &'static str,
    pub body: &'static str,
}

impl CandidateReasonDoc {
    /// Formatted explanation printed by `async-doctor explain <candidate-reason>`.
    pub fn explain_text(&self) -> String {
        format!(
            "{reason} — {title} [candidate-reason]\n\n{summary}\n\nDetails\n{body}\n\nRelated rules: {}\n",
            self.rules.join(", "),
            reason = self.reason,
            title = self.title,
            summary = self.summary,
            body = self.body,
        )
    }
}

/// Candidate downgrade reasons that `explain` can look up directly.
pub static CANDIDATE_REASON_DOCS: &[CandidateReasonDoc] = &[
    CandidateReasonDoc {
        reason: "possibly-buffered-response",
        title: "Synchronous response iteration",
        rules: &["blocking-http"],
        summary: "A response iterator can read a live stream or replay bytes already held in memory.",
        body: "Check how the response was opened and whether the body has already been read. Consuming a live synchronous stream may wait on the network; iterating a buffered body does not prove network I/O. The synchronous request itself is checked separately.",
    },
    CandidateReasonDoc {
        reason: "import-cold-load",
        title: "Dynamic import (`importlib.import_module`)",
        rules: &["blocking-file"],
        summary: "Cold imports read disk and execute module top-level code; warm hits return from `sys.modules`.",
        body: "Reported as a candidate (omitted from exit status) because whether a call blocks depends on whether the module is already cached in `sys.modules`. Offload or preload when the module name is dynamic or imported on a request path.",
    },
    CandidateReasonDoc {
        reason: "metadata",
        title: "Filesystem metadata probe (`stat` / `exists` / `is_file`)",
        rules: &["blocking-file"],
        summary: "Cheap metadata syscall on local disks, but can still stall on network or container overlay filesystems.",
        body: "Reported as a candidate (omitted from exit status) to avoid noisy failures on cheap local stat calls. Inspect hot loops or NFS/overlay paths and offload when the filesystem can stall.",
    },
    CandidateReasonDoc {
        reason: "cheap-path-op",
        title: "Single non-loop filesystem mutation (`mkdir` / `touch` / `unlink`)",
        rules: &["blocking-file"],
        summary: "Single-shot local directory or path metadata mutation outside a loop; fast on local disk, but can stall on NFS/overlay filesystems.",
        body: "Reported as a candidate (omitted from exit status) to avoid failing on one-off local `mkdir` / `touch` calls outside loops. Offload together with adjacent file I/O when running on a request path or network/container filesystem.",
    },
    CandidateReasonDoc {
        reason: "tzdata-cold-load",
        title: "Timezone database load (`zoneinfo.ZoneInfo`)",
        rules: &["blocking-file"],
        summary: "Reads tzdata from disk on cold cache miss; repeated lookups for the same key return cached instances.",
        body: "Reported as a candidate (omitted from exit status) because `ZoneInfo(key)` caches loaded zones per process, so only the first lookup per timezone key reads disk. Preload known zones at startup or offload when timezone keys are unbounded user input.",
    },
    CandidateReasonDoc {
        reason: "short-lock",
        title: "Context-managed thread lock, semaphore, or condition acquisition",
        rules: &["blocking-lock"],
        summary: "A `with` acquires a `threading.Lock`, `RLock`, `Semaphore`, `BoundedSemaphore`, or `Condition`'s underlying lock. Check who shares it and whether the holder suspends, including through a `@contextmanager` wrapper.",
        body: "A candidate does not prove contention. If a task holds a `threading.Lock` across an `await`, another task acquiring it can block the loop that must resume the holder. An `RLock` allows reentry on the same thread, so it cannot exclude other tasks there. Use `asyncio.Lock` only for tasks on one loop. Keep thread synchronization for shared worker state; offload a blocking synchronous critical section as a unit.",
    },
    CandidateReasonDoc {
        reason: "thread-start-wait",
        title: "OS thread creation and startup handshake (`threading.Thread.start`)",
        rules: &["blocking-lock"],
        summary: "`Thread.start()` spawns an OS thread and blocks on an internal startup event until the thread enters Python.",
        body: "Reported as a candidate (omitted from exit status) because thread startup is usually brief, though under CPU/GIL contention or repeated per-request spawns it stalls the event loop. Prefer reusing a pool (`asyncio.to_thread` / `ThreadPoolExecutor`) or offloading thread startup when spawning per request.",
    },
    CandidateReasonDoc {
        reason: "platform-probe",
        title: "Platform detection may wait for a subprocess",
        rules: &["blocking-subprocess"],
        summary: "On Linux, CPython can run `file` for `platform.architecture()` and `uname` for `platform.processor()` or `platform.platform()`.",
        body: "Check the deployed OS and Python version. A falsey executable skips `file`; the default can run it on every call. Processor information can be cached. Compare subprocess launches on the event-loop thread in a fresh process and on a repeat request before changing shared initialization.",
    },
    CandidateReasonDoc {
        reason: "cache-miss-dependent",
        title: "Blocking IO on a cache miss",
        rules: &[
            "blocking-file",
            "blocking-http",
            "blocking-db",
            "blocking-socket",
            "blocking-subprocess",
        ],
        summary: "A cache decorator or a storage check guards the blocking operation.",
        body: "Check whether the value survives across requests. The scanner recognizes `functools.cache`, `functools.lru_cache`, shared bindings and a missing slot filled on the miss path. Cold misses can still stall the loop. Consider preloading or offloading the miss path when that happens.",
    },
    CandidateReasonDoc {
        reason: "conditional",
        title: "Parameter-guarded or branched third-party sink",
        rules: &[
            "blocking-http",
            "blocking-file",
            "blocking-socket",
            "blocking-db",
        ],
        summary: "Reachability depends on an unresolved parameter guard or a branch inside an installed third-party library.",
        body: "Reported as a candidate (omitted from exit status) because static analysis cannot prove every caller hits the guarded branch (for example cache-refresh paths in third-party SDKs or `if is_path(fp): open(...)`). Inspect with `why` to see whether your caller reaches the blocking branch in production.",
    },
    CandidateReasonDoc {
        reason: "slow-kdf",
        title: "CPU-bound password KDF (`pbkdf2_hmac` / `scrypt` / `bcrypt` / `argon2`)",
        rules: &["blocking-cpu"],
        summary: "Blocking duration depends on runtime cost parameters (iterations, memory, rounds).",
        body: "Reported as a candidate (omitted from exit status) because static analysis does not prove the configured cost factor. For GIL-releasing C/OpenSSL KDFs (`hashlib.pbkdf2_hmac`, `hashlib.scrypt`, `bcrypt`, `argon2`), `await asyncio.to_thread(...)` unblocks the event loop for typical auth traffic; move to a `ProcessPoolExecutor` or worker queue when CPU contention saturates threads or when pure-Python hashing holds the GIL.",
    },
    CandidateReasonDoc {
        reason: "dynamic-callable",
        title: "Callable without a known implementation",
        rules: &["unresolved-call"],
        summary: "The type describes how to call this object, but does not identify its implementation.",
        body: "Trace the value back to its assignment or factory. Check the concrete implementation used on the affected path before deciding whether the call blocks.",
    },
    CandidateReasonDoc {
        reason: "dynamic-callback",
        title: "Callback parameter without a resolved target",
        rules: &["unresolved-call"],
        summary: "A function invokes a parameter without a known callback at this site.",
        body: "Inspect which callback each caller passes and where it runs. A synchronous callback can be safe on a worker and block on the event loop.",
    },
    CandidateReasonDoc {
        reason: "unresolved",
        title: "Unresolved dynamic call target",
        rules: &["unresolved-call"],
        summary: "Dynamic dispatch (`getattr`, untyped callback, or unresolvable attribute) could not be resolved statically.",
        body: "Reported as a candidate (omitted from exit status, hidden by default; pass `--show-unresolved` to list). Inspect the concrete runtime callee to confirm it does not perform blocking IO.",
    },
];

/// Look up a candidate reason by name (`import-cold-load`, `short-lock`, etc.),
/// docs anchor (`#short-lock`), or display badge (`[short-lock]`, `candidate:metadata`).
pub fn candidate_reason_doc(reason: &str) -> Option<&'static CandidateReasonDoc> {
    let unbracketed = reason
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(reason.trim());
    let trimmed = unbracketed.strip_prefix('#').unwrap_or(unbracketed);
    let key = trimmed.strip_prefix("candidate:").unwrap_or(trimmed);
    CANDIDATE_REASON_DOCS.iter().find(|r| r.reason == key)
}

/// Docs anchor string for a rule id (always `#<id>`, even if unknown).
pub fn docs_anchor_for(rule: &str) -> String {
    match rule_doc(rule) {
        Some(doc) => doc.docs_anchor(),
        None => format!("#{rule}"),
    }
}

/// Absolute docs URL for a rule id.
pub fn docs_url_for(rule: &str) -> String {
    match rule_doc(rule) {
        Some(doc) => doc.docs_url(),
        None => format!("{DOCS_RULES_BASE}#{rule}"),
    }
}

#[cfg(test)]
mod tests;
