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
Parameter-guarded or unresolved hops are reported as candidates instead;\n\
conditional branches inside a proven chain stay findings tagged `async-branch`.\n\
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

/// Look up a rule by id (`blocking-sleep`) or docs anchor (`#blocking-sleep`).
pub fn rule_doc(id_or_anchor: &str) -> Option<&'static RuleDoc> {
    let id = id_or_anchor.strip_prefix('#').unwrap_or(id_or_anchor);
    RULE_DOCS.iter().find(|r| r.id == id)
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
