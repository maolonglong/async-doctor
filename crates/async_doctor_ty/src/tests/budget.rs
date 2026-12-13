//! Cold/warm follow-budget determinism.

use std::collections::{BTreeMap, HashMap};
use std::fs;

use async_doctor_core::ProjectFacts;

use super::helpers::{clone_fixture, fresh_cache_dir, report_json_with_cache_budget, temp_project};
use crate::cache::{
    CachedCallee, CachedEdge, CachedFollowTarget, CachedFunction, PackageCache, save_package_cache,
};
use crate::extract::FOLLOW_BUDGET_DEFAULT;
use crate::scan_path;
use crate::sitepkgs::{PackageCacheBatch, materialize_cached_functions};
use async_doctor_core::{CallKind, ConditionTag};

/// Tiny budget: `a0` free, then `a1`/`a2` consume it — never enters `libb.gate`.
const TINY_BUDGET: usize = 2;

#[test]
fn m2_follow_budget_cold_warm_json_identical_when_truncated() {
    let dir = clone_fixture("m2_follow_budget_truncation");
    let cache = fresh_cache_dir("budget-trunc");

    let cold = report_json_with_cache_budget(&dir, &cache, TINY_BUDGET);
    let warm = report_json_with_cache_budget(&dir, &cache, TINY_BUDGET);
    let warm2 = report_json_with_cache_budget(&dir, &cache, TINY_BUDGET);

    assert_eq!(
        cold, warm,
        "cold vs warm must be byte-identical under a tiny follow budget\ncold={cold}\nwarm={warm}"
    );
    assert_eq!(
        warm, warm2,
        "warm vs warm2 must match\nwarm={warm}\nwarm2={warm2}"
    );

    let cold_r: async_doctor_core::Report = serde_json::from_str(&cold).unwrap();
    let warm_r: async_doctor_core::Report = serde_json::from_str(&warm).unwrap();
    assert_eq!(cold_r.findings.len(), warm_r.findings.len());
    assert_eq!(cold_r.candidates.len(), warm_r.candidates.len());

    // Truncation must keep libb.gate / time.sleep out of reach on both runs.
    // (Buggy warm transitively materialize'd a0..a2 for free, kept a full
    // budget, and continued into libb while cold had already truncated.)
    let sleep_hit = |r: &async_doctor_core::Report| {
        r.findings.iter().any(|f| f.rule == "blocking-sleep")
            || r.candidates.iter().any(|c| c.rule == "blocking-sleep")
    };
    assert!(
        !sleep_hit(&cold_r),
        "tiny budget must truncate before libb sleep; findings={:?} candidates={:?}",
        cold_r.findings,
        cold_r.candidates
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

/// Populate cache with a full-budget run, then compare a tiny-budget cold
/// (empty cache) to a tiny-budget warm (reusing the deep cache).
///
/// On main, warm transitively materialize'd the deep cached chain for free and
/// still had budget left to enter `libb` — cold with the same tiny budget could
/// not. After the fix both truncate identically.
#[test]
fn m2_follow_budget_warm_must_not_exceed_cold_via_deeper_cache() {
    let dir = clone_fixture("m2_follow_budget_truncation");

    // Seed: full budget reaches libb.gate / time.sleep and writes the cache.
    let deep_cache = fresh_cache_dir("budget-deep-seed");
    let seeded = report_json_with_cache_budget(&dir, &deep_cache, FOLLOW_BUDGET_DEFAULT);
    let seeded_r: async_doctor_core::Report = serde_json::from_str(&seeded).unwrap();
    assert!(
        seeded_r.findings.iter().any(|f| f.rule == "blocking-sleep"),
        "seed run must reach sleep so the cache holds the deep chain: {:?}",
        seeded_r.findings
    );

    // Warm with tiny budget against the deep cache.
    let warm_tiny = report_json_with_cache_budget(&dir, &deep_cache, TINY_BUDGET);

    // Cold with the same tiny budget against an empty cache.
    let empty = fresh_cache_dir("budget-tiny-cold");
    let cold_tiny = report_json_with_cache_budget(&dir, &empty, TINY_BUDGET);

    assert_eq!(
        cold_tiny, warm_tiny,
        "tiny-budget cold (empty cache) must match tiny-budget warm (deep cache)\n\
         cold={cold_tiny}\nwarm={warm_tiny}"
    );

    let cold_r: async_doctor_core::Report = serde_json::from_str(&cold_tiny).unwrap();
    assert!(
        !cold_r.findings.iter().any(|f| f.rule == "blocking-sleep")
            && !cold_r.candidates.iter().any(|c| c.rule == "blocking-sleep"),
        "tiny budget must not reach sleep: {:?}",
        cold_r
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&deep_cache);
    let _ = fs::remove_dir_all(&empty);
}

#[test]
fn m2_follow_budget_default_reaches_deep_sinks() {
    let dir = clone_fixture("m2_follow_budget_truncation");
    let cache = fresh_cache_dir("budget-full");

    let cold = report_json_with_cache_budget(&dir, &cache, FOLLOW_BUDGET_DEFAULT);
    let warm = report_json_with_cache_budget(&dir, &cache, FOLLOW_BUDGET_DEFAULT);
    assert_eq!(
        cold, warm,
        "default-budget cold/warm must match\ncold={cold}\nwarm={warm}"
    );

    let report: async_doctor_core::Report = serde_json::from_str(&cold).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "blocking-sleep" && f.entry.name == "handler"),
        "default budget must reach time.sleep via libb.gate: {:?}",
        report.findings
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cache);
}

/// Direct regression for free transitive cache materialization (the warm
/// under-charge). Must fail on main where `materialize_cached_functions`
/// closed over cached callees without a budget ticket.
#[test]
fn materialize_cached_functions_loads_only_wanted_keys() {
    let root = fresh_cache_dir("mat-only-wanted");
    let fp = "fpbudgettest";
    let mut cache = PackageCache::new("liba", "1.0.0");
    cache.functions.insert(
        "liba.core.a0".into(),
        CachedFunction {
            key: "liba.core.a0".into(),
            qualname: "a0".into(),
            module: "liba.core".into(),
            file: "site-packages/liba/core.py".into(),
            name_start: 4,
            line: 1,
            is_async: false,
            is_generator: false,
            param_names: vec![],
            invokes_params: vec![],
            is_offload_wrapper: false,
            decorator_quals: vec![],
            offload_wrapper_quals: vec![],
            helpers: vec![],
            edges: vec![CachedEdge {
                callee: CachedCallee::ThirdParty {
                    qualname: "liba.core.a1".into(),
                },
                is_offload_wrapper: false,
                kind: CallKind::Call,
                file: "site-packages/liba/core.py".into(),
                line: 2,
                end_line: 2,
                text: "a1()".into(),
                conditions: vec![ConditionTag::Unconditional],
                occurrence: 0,
                positional_literals: vec![],
                keyword_literals: vec![],
                positional_callable_quals: vec![],
                positional_externals: vec![],
                positional_constructed_receivers: vec![],
                keyword_callable_quals: vec![],
                param_guards: vec![],
                is_awaited: false,
                callee_is_coroutine: None,
                is_eager_offload_arg: false,
                is_bound_call: false,
                constructed_receiver: None,
            }],
        },
    );
    cache.functions.insert(
        "liba.core.a1".into(),
        CachedFunction {
            key: "liba.core.a1".into(),
            qualname: "a1".into(),
            module: "liba.core".into(),
            file: "site-packages/liba/core.py".into(),
            name_start: 40,
            line: 5,
            is_async: false,
            is_generator: false,
            param_names: vec![],
            invokes_params: vec![],
            is_offload_wrapper: false,
            decorator_quals: vec![],
            offload_wrapper_quals: vec![],
            helpers: vec![],
            edges: vec![CachedEdge {
                callee: CachedCallee::External {
                    qualname: "time.sleep".into(),
                },
                is_offload_wrapper: false,
                kind: CallKind::Call,
                file: "site-packages/liba/core.py".into(),
                line: 6,
                end_line: 6,
                text: "time.sleep(1)".into(),
                conditions: vec![ConditionTag::Unconditional],
                occurrence: 0,
                positional_literals: vec![],
                keyword_literals: vec![],
                positional_callable_quals: vec![],
                positional_externals: vec![],
                positional_constructed_receivers: vec![],
                keyword_callable_quals: vec![],
                param_guards: vec![],
                is_awaited: false,
                callee_is_coroutine: Some(false),
                is_eager_offload_arg: false,
                is_bound_call: false,
                constructed_receiver: None,
            }],
        },
    );
    cache.follow_targets.insert(
        "liba.core.a1".into(),
        CachedFollowTarget {
            qualname: "liba.core.a1".into(),
            path: "/tmp/site-packages/liba/core.py".into(),
            name_start: 0,
            package_name: Some("liba".into()),
            package_version: Some("1.0.0".into()),
            package_fingerprint: Some(fp.into()),
        },
    );
    save_package_cache(&root, &cache, fp).unwrap();

    let mut facts = ProjectFacts::default();
    let mut qual_to_id = BTreeMap::new();
    let mut id_to_external_key = HashMap::new();
    let mut follow_targets = HashMap::new();
    let mut cache_batch = PackageCacheBatch::new(root.clone());
    let loaded = materialize_cached_functions(
        &mut facts,
        &mut cache_batch,
        "liba",
        "1.0.0",
        fp,
        &["liba.core.a0".into()],
        &mut qual_to_id,
        &mut id_to_external_key,
        &mut follow_targets,
    );
    assert_eq!(
        loaded,
        vec!["liba.core.a0".to_string()],
        "must not transitively materialize a1 when only a0 was wanted (warm budget bypass)"
    );
    assert!(
        qual_to_id.contains_key("liba.core.a0"),
        "a0 should be loaded"
    );
    assert!(
        !qual_to_id.contains_key("liba.core.a1"),
        "a1 must wait for a budgeted follow wave, got keys {:?}",
        qual_to_id.keys().collect::<Vec<_>>()
    );
    // Edge to a1 must remain External so a later wave can charge budget for it.
    assert!(
        facts.edges.iter().any(|e| {
            matches!(
                &e.callee,
                async_doctor_core::CalleeRef::External { qualname } if qualname == "liba.core.a1"
            )
        }),
        "a0→a1 should stay External until a budgeted wave; edges={:?}",
        facts.edges
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn follow_budget_skipped_reported_and_identical_cold_warm() {
    let dir = clone_fixture("m2_follow_budget_truncation");
    let cache = fresh_cache_dir("budget-skipped");
    let cold = report_json_with_cache_budget(&dir, &cache, TINY_BUDGET);
    let warm = report_json_with_cache_budget(&dir, &cache, TINY_BUDGET);
    let cold_skipped =
        serde_json::from_str::<serde_json::Value>(&cold).unwrap()["environment"]
            ["followBudgetSkipped"]
            .as_u64()
            .unwrap_or(0);
    let warm_skipped =
        serde_json::from_str::<serde_json::Value>(&warm).unwrap()["environment"]
            ["followBudgetSkipped"]
            .as_u64()
            .unwrap_or(0);
    assert!(
        cold_skipped > 0,
        "tiny budget must report skipped callees: {cold_skipped}"
    );
    assert_eq!(
        cold_skipped, warm_skipped,
        "cold/warm skipped count must match"
    );

    let full = report_json_with_cache_budget(&dir, &cache, FOLLOW_BUDGET_DEFAULT);
    let v: serde_json::Value = serde_json::from_str(&full).unwrap();
    assert!(
        v["environment"].get("followBudgetSkipped").is_none()
            || v["environment"]["followBudgetSkipped"].as_u64() == Some(0),
        "default budget must omit/zero the field: {}",
        v["environment"]
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn pep604_loop_bitor_union_completes_fast_without_losing_sibling_inference() {
    // Regression for NVIDIA/NeMo-Agent-Toolkit#935 (`nat/plugins/mcp/utils.py`):
    // building a PEP 604 `|` union in a loop over a multi-type dict caused
    // >150s exponential blowup inside `ty_python_semantic` 0.0.20.
    let dir = temp_project(&[(
        "mod.py",
        r#"import time
from typing import Any

def build_schema(json_types: list[str]):
    type_map = {
        'string': str, 'number': float, 'integer': int,
        'boolean': bool, 'array': list, 'null': None, 'object': dict,
    }
    def _inner(types: list[str]) -> object:
        field_type = None
        for t in types:
            mapped = type_map.get(t, Any)
            field_type = mapped if field_type is None else field_type | mapped
        return field_type
    return _inner(json_types)

def unannotated_nested(json_types: list[str]):
    type_map = {
        'a': str, 'b': float, 'c': int, 'd': bool, 'e': list, 'f': dict, 'g': None,
    }
    def _helper(types: list[str]):
        acc = object
        for t in types:
            acc |= type_map.get(t, object)
        return acc
    return _helper(json_types)

async def sibling_handler():
    time.sleep(1)
"#,
    )]);
    let start = std::time::Instant::now();
    let report = scan_path(&dir).expect("scan must complete");
    let elapsed = start.elapsed();
    let warm = scan_path(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "PEP 604 loop-`|` file must not hang ty (took {elapsed:?})"
    );
    assert!(report.complete, "skipped={:?}", report.skipped);
    assert_eq!(report.environment.limited_inference_files, ["mod.py"]);
    assert_eq!(report.environment, warm.environment);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "blocking-sleep" && f.entry.name == "sibling_handler"),
        "sibling async function must retain normal findings: {:?}",
        report.findings
    );
}

#[test]
fn non_type_loop_bitor_retains_ty_inference() {
    // Bitwise `|` loops on ints/dicts must NOT disable `ty` inference in the same function.
    let dir = temp_project(&[(
        "mod.py",
        r#"import time
from pathlib import Path

def unrelated():
    return (str, int, bytes, bool)

class Worker:
    async def ping(self) -> None:
        pass

async def mask(items: list[int], path: Path):
    flags = 0
    for item in items:
        flags |= item
    path.read_text()
    time.sleep(1)
    return flags

async def handler(items: list[str]):
    supported = (str, int, bool, bytes)
    flags_map = supported
    flags_map = {'a': 1, 'b': 2, 'c': 4, 'd': 8, 'e': 16}
    flags = 0
    for item in items:
        flags |= isinstance(item, supported)
        flags = flags | flags_map.get(item, 0)
    w = Worker()
    w.ping()
    return flags
"#,
    )]);
    let report = scan_path(&dir).expect("scan must complete");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(report.complete, "skipped={:?}", report.skipped);
    assert!(report.environment.limited_inference_files.is_empty());
    for rule in ["blocking-file", "blocking-sleep"] {
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.entry.name == "mask" && f.rule == rule),
            "missing {rule}: {:?}",
            report.findings
        );
    }
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "unawaited-coroutine"),
        "int BitOr loop must keep ty inference active for w.ping(): {:?}",
        report.findings
    );
}
