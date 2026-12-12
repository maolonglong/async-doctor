use super::*;

#[test]
fn every_stdlib_rule_constant_has_docs() {
    use crate::{
        RULE_BLOCKING_CPU, RULE_BLOCKING_DB, RULE_BLOCKING_FILE, RULE_BLOCKING_HTTP,
        RULE_BLOCKING_LOCK, RULE_BLOCKING_SLEEP, RULE_BLOCKING_SOCKET, RULE_BLOCKING_SUBPROCESS,
        RULE_DANGLING_TASK, RULE_EAGER_OFFLOAD_CALL, RULE_EPHEMERAL_ASYNC_CLIENT,
        RULE_NESTED_EVENT_LOOP, RULE_OFFLOAD_COROUTINE, RULE_OFFLOAD_HAS_ASYNC_TWIN,
        RULE_OFFLOAD_STATEFUL_SESSION, RULE_SHARED_ASYNC_SESSION, RULE_SYNC_FOR_ASYNC_ITERABLE,
        RULE_SYNC_WITH_ASYNC_CM, RULE_UNAWAITED_COROUTINE, RULE_USELESS_LOCAL_ASYNC_LOCK,
        STDLIB_SINKS, THIRD_PARTY_SINKS,
    };
    for id in [
        RULE_BLOCKING_SLEEP,
        RULE_BLOCKING_SOCKET,
        RULE_BLOCKING_HTTP,
        RULE_BLOCKING_SUBPROCESS,
        RULE_BLOCKING_FILE,
        RULE_BLOCKING_LOCK,
        RULE_BLOCKING_DB,
        RULE_BLOCKING_CPU,
        RULE_OFFLOAD_HAS_ASYNC_TWIN,
        RULE_NESTED_EVENT_LOOP,
        RULE_OFFLOAD_COROUTINE,
        RULE_SYNC_WITH_ASYNC_CM,
        RULE_SYNC_FOR_ASYNC_ITERABLE,
        RULE_EAGER_OFFLOAD_CALL,
        RULE_UNAWAITED_COROUTINE,
        RULE_DANGLING_TASK,
        RULE_EPHEMERAL_ASYNC_CLIENT,
        RULE_SHARED_ASYNC_SESSION,
        RULE_OFFLOAD_STATEFUL_SESSION,
        RULE_USELESS_LOCAL_ASYNC_LOCK,
    ] {
        assert!(rule_doc(id).is_some(), "missing RuleDoc for {id}");
    }
    for sink in STDLIB_SINKS.iter().chain(THIRD_PARTY_SINKS.iter()) {
        assert!(
            rule_doc(sink.rule).is_some(),
            "sink {} references undocumented rule {}",
            sink.qualname,
            sink.rule
        );
    }

    let rules_md = include_str!("../../../../docs/rules.md");
    assert!(
        rules_md.lines().count() <= 500,
        "docs/rules.md must stay <= 500 lines"
    );
    for doc in RULE_DOCS {
        let heading = format!("## {}", doc.id);
        assert!(
            rules_md.lines().any(|line| line.trim() == heading),
            "docs/rules.md missing heading `{heading}`"
        );
    }
}

#[test]
fn explain_keeps_diagnosis_and_url_without_an_unsupported_fix() {
    let text = rule_doc("blocking-sleep").unwrap().explain_text();
    assert!(text.contains("time.sleep"));
    assert!(text.contains("Why it matters"));
    assert!(!text.contains("How to fix"));
    assert!(text.contains("#blocking-sleep"));
    assert!(text.contains("https://github.com/maolonglong/async-doctor/blob/main/docs/rules.md"));
}

#[test]
fn only_async_only_protocol_rules_offer_local_corrections() {
    for doc in RULE_DOCS {
        assert!(!doc.summary.is_empty(), "{} needs a summary", doc.id);
        assert!(!doc.body.is_empty(), "{} needs an explanation", doc.id);
        assert!(!doc.check.is_empty(), "{} needs pre-edit checks", doc.id);
        assert!(
            !doc.guardrails.is_empty(),
            "{} needs explicit Guardrails",
            doc.id
        );
        let text = doc.explain_text();
        assert!(
            text.contains(doc.kind.evidence_boundary()),
            "{}: {text}",
            doc.id
        );
        assert!(
            text.contains(&format!("[{}]", doc.actionability.label())),
            "{}: {text}",
            doc.id
        );
        assert!(text.contains("Check before editing"), "{}: {text}", doc.id);
        assert!(text.contains("Guardrails"), "{}: {text}", doc.id);
        assert!(
            !text.contains("\nDo not\n"),
            "{} must not render inverted `Do not` heading: {text}",
            doc.id
        );
        let protocol = match doc.id {
            "sync-with-async-cm" => "async with",
            "sync-for-async-iterable" => "async for",
            _ => {
                assert_ne!(
                    doc.actionability,
                    Actionability::LocalFix,
                    "{} must not claim local-fix actionability",
                    doc.id
                );
                assert!(doc.fix.is_empty(), "{} must not prescribe a repair", doc.id);
                assert!(!text.contains("How to fix"), "{}: {text}", doc.id);
                continue;
            }
        };
        assert_eq!(doc.actionability, Actionability::LocalFix);
        assert!(doc.fix.contains(protocol), "{}: {}", doc.id, doc.fix);
        assert!(doc.fix.contains("same object"), "{}: {}", doc.id, doc.fix);
        assert!(text.contains("How to fix"), "{}: {text}", doc.id);
    }
}

#[test]
fn correctness_advice_distinguishes_hazards_from_perf_observations() {
    for id in [
        "dangling-task",
        "shared-async-session",
        "offload-stateful-session",
        "useless-local-async-lock",
    ] {
        let doc = rule_doc(id).unwrap();
        assert_eq!(doc.kind, RuleKind::CorrectnessAdvice, "{id}");
        assert_eq!(doc.kind.label(), "advice", "{id}");
        let text = doc.explain_text();
        assert!(
            text.contains("correctness hazard"),
            "{id} should describe a correctness hazard:\n{text}"
        );
        assert!(
            !text.contains("Treat it as an observation until"),
            "{id} must not encourage waiving real correctness hazards:\n{text}"
        );
    }
    let perf = rule_doc("ephemeral-async-client").unwrap();
    assert_eq!(perf.kind, RuleKind::Advice);
}

#[test]
fn rule_doc_actionability_matches_rule_id_and_candidate_reasons_resolve() {
    for doc in RULE_DOCS {
        if let Some(id) = async_doctor_core::RuleId::parse(doc.id) {
            assert_eq!(
                doc.actionability.label(),
                id.actionability_label(),
                "actionability drift for {}",
                doc.id
            );
        }
    }
    for reason in [
        "possibly-buffered-response",
        "import-cold-load",
        "metadata",
        "cheap-path-op",
        "tzdata-cold-load",
        "short-lock",
        "thread-start-wait",
        "cache-miss-dependent",
        "conditional",
        "slow-kdf",
        "unresolved",
    ] {
        let doc = candidate_reason_doc(reason)
            .unwrap_or_else(|| panic!("missing candidate reason doc for `{reason}`"));
        assert!(doc.explain_text().contains("[candidate-reason]"));
        assert!(!doc.rules.is_empty());
        assert_eq!(
            candidate_reason_doc(&format!("#{reason}")).map(|d| d.reason),
            Some(reason)
        );
    }
    // Every `candidate_reason` emitted by stdlib or third-party sink tables must have a doc.
    for sink in crate::STDLIB_SINKS
        .iter()
        .chain(crate::THIRD_PARTY_SINKS.iter())
    {
        if let Some(reason) = sink.candidate_reason {
            assert!(
                candidate_reason_doc(reason).is_some(),
                "sink `{}` uses undocumented candidate_reason `{reason}`",
                sink.qualname
            );
        }
    }
    // Badge prefixes (`candidate:` / `advice:`) resolve to their underlying rule doc.
    assert_eq!(
        rule_doc("candidate:blocking-cpu").map(|d| d.id),
        Some("blocking-cpu")
    );
    assert_eq!(
        rule_doc("advice:dangling-task").map(|d| d.id),
        Some("dangling-task")
    );
}
