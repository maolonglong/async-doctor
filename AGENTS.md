# AGENTS.md

Zero-config Rust CLI finding sync/blocking IO reachable from Python `async def`. See [DESIGN.md](DESIGN.md) for crate boundaries, pipeline architecture, typed domain model, and cache/memory design.

## Commands

```sh
cargo nextest run --workspace
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
python3 -m unittest discover -s scripts/tests -v
```

## Invariants

- **Prove-only findings**: report a finding only when blocking or protocol failure is proven; route uncertain cases to `candidates` and non-blocking anti-patterns to `advice` (neither changes exit code).
- **Evidence-bounded repairs**: keep `fix.hint` empty (`""`) on all blocking sinks, candidates, and advice; only `sync-with-async-cm` and `sync-for-async-iterable` inside already-async functions emit a same-object local correction.
- **Cache parity**: keep cold and warm JSON output byte-identical; bump `CACHE_SCHEMA_VERSION` in `crates/async_doctor_ty/src/cache.rs` whenever extraction or cached edge semantics change; keep whole-scan + per-package caches (no per-file incremental cache).
- **Zero-config & clean-room MIT**: infer rules, entries, and offload boundaries in code; inline `# async-doctor: ignore[rule]: <reason>` is the only escape hatch; never copy code from react-doctor or unlicensed sources; keep rule docs synced in `docs/rules.md`.
