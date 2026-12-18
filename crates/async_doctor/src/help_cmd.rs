//! `explain` and `playbook` subcommands — agent-facing long-form help.

use std::collections::HashSet;
use std::io::Write;
use std::process::ExitCode;

use anyhow::bail;
use async_doctor_core::{EXIT_OK, SCHEMA_VERSION};
use async_doctor_rules::rule_doc;
use serde_json::json;

use crate::args::WhyFormat;

/// Triage workflow printed by `async-doctor playbook`; versioned with the scanner.
const PLAYBOOK_MD: &str = include_str!("playbook.md");

pub fn run_playbook() -> anyhow::Result<ExitCode> {
    write!(std::io::stdout().lock(), "{PLAYBOOK_MD}")?;
    Ok(ExitCode::from(EXIT_OK as u8))
}

pub fn run_explain(rules: &[String], format: WhyFormat) -> anyhow::Result<ExitCode> {
    if rules.is_empty() {
        if matches!(format, WhyFormat::Json) {
            let docs: Vec<_> = async_doctor_rules::RULE_DOCS
                .iter()
                .map(|doc| rule_doc_json(doc, !doc.fix.is_empty()))
                .collect();
            let reasons: Vec<_> = async_doctor_rules::CANDIDATE_REASON_DOCS
                .iter()
                .map(candidate_reason_json)
                .collect();
            let doc = json!({
                "schemaVersion": SCHEMA_VERSION,
                "rules": docs,
                "candidateReasons": reasons,
            });
            crate::write_json_stdout(&doc)?;
            return Ok(ExitCode::from(EXIT_OK as u8));
        }
        let mut out = std::io::stdout().lock();
        for doc in async_doctor_rules::RULE_DOCS {
            writeln!(
                out,
                "{:<26} {:<9} {:<16} {}",
                doc.id,
                doc.kind.label(),
                doc.actionability.label(),
                doc.summary
            )?;
        }
        writeln!(out, "\nCandidate reasons:")?;
        for r in async_doctor_rules::CANDIDATE_REASON_DOCS {
            writeln!(
                out,
                "{:<26} {:<16} {}",
                r.reason, "candidate-reason", r.summary
            )?;
        }
        return Ok(ExitCode::from(EXIT_OK as u8));
    }
    enum ExplainEntry {
        Rule(&'static async_doctor_rules::RuleDoc),
        Reason(&'static async_doctor_rules::CandidateReasonDoc),
    }

    let mut resolved = Vec::with_capacity(rules.len());
    let mut seen_rules: HashSet<&'static str> = HashSet::new();
    let mut seen_reasons: HashSet<&'static str> = HashSet::new();
    for rule in rules {
        if let Some(doc) = rule_doc(rule) {
            if seen_rules.insert(doc.id) {
                resolved.push(ExplainEntry::Rule(doc));
            }
        } else if let Some(reason_doc) = async_doctor_rules::candidate_reason_doc(rule) {
            if seen_reasons.insert(reason_doc.reason) {
                resolved.push(ExplainEntry::Reason(reason_doc));
            }
        } else {
            let known: Vec<&str> = async_doctor_rules::RULE_DOCS.iter().map(|r| r.id).collect();
            let reasons: Vec<&str> = async_doctor_rules::CANDIDATE_REASON_DOCS
                .iter()
                .map(|r| r.reason)
                .collect();
            bail!(
                "unknown rule `{rule}`.\nKnown rules: {}\nCandidate reasons: {}",
                known.join(", "),
                reasons.join(", ")
            );
        }
    }
    if matches!(format, WhyFormat::Json) {
        let mut rule_docs = Vec::new();
        let mut reason_docs = Vec::new();
        for entry in &resolved {
            match entry {
                ExplainEntry::Rule(doc) => rule_docs.push(rule_doc_json(doc, !doc.fix.is_empty())),
                ExplainEntry::Reason(r) => reason_docs.push(candidate_reason_json(r)),
            }
        }
        let mut doc = json!({
            "schemaVersion": SCHEMA_VERSION,
            "rules": rule_docs,
        });
        if !reason_docs.is_empty() {
            doc["candidateReasons"] = json!(reason_docs);
        }
        crate::write_json_stdout(&doc)?;
        return Ok(ExitCode::from(EXIT_OK as u8));
    }
    let mut out = std::io::stdout().lock();
    for (idx, entry) in resolved.iter().enumerate() {
        if idx > 0 {
            writeln!(out, "\n---\n")?;
        }
        match entry {
            ExplainEntry::Rule(doc) => write!(out, "{}", doc.explain_text())?,
            ExplainEntry::Reason(r) => write!(out, "{}", r.explain_text())?,
        }
    }
    Ok(ExitCode::from(EXIT_OK as u8))
}

pub(crate) fn candidate_reason_json(
    r: &async_doctor_rules::CandidateReasonDoc,
) -> serde_json::Value {
    json!({
        "reason": r.reason,
        "title": r.title,
        "rules": r.rules,
        "summary": r.summary,
        "body": r.body,
    })
}

pub(crate) fn rule_doc_json(
    doc: &async_doctor_rules::RuleDoc,
    include_fix: bool,
) -> serde_json::Value {
    json!({
        "id": doc.id,
        "kind": doc.kind.label(),
        "actionability": doc.actionability.label(),
        "title": doc.title,
        "summary": doc.summary,
        "body": doc.body,
        "evidenceBoundary": doc.kind.evidence_boundary(),
        "check": doc.check,
        "guardrails": doc.guardrails,
        "fix": if include_fix { doc.fix } else { "" },
        "docsAnchor": doc.docs_anchor(),
        "docsUrl": doc.docs_url(),
    })
}
