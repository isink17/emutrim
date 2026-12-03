---
name: emutrim-core
description: Use for general EmuTrim engineering, Rust build/test workflow, code navigation, or changes crossing module boundaries.
---

# EmuTrim core

- Module map: `docs/ARCHITECTURE.md`. CLI dispatch is `src/main.rs`; runtime ADB is `src/adb/`; guest slimming and reversible state are `src/slim/`; AVD discovery/launch is `src/avd/`; reservations are `src/reservation/`; platform process code is `src/platform/`.
- Preserve direct blocking/event-driven design and the `serde`/`serde_json`-only dependency set. Do not add an async runtime or framework without measured need.
- Make the smallest coherent patch. Check callers and adjacent tests; add focused coverage for changed behavior. Never weaken a safety or ownership check to shrink a diff.

## Navigation

- CodeGraph first: `codegraph-v2 find_symbol . <name>`, `callers . <name>`, `callees . <name>`, `impact . <name>`, or the equivalent MCP tools. Run `codegraph-v2 update_graph .` when the index is stale. The index lives in `.codegraph/` (ignored); `.codegraphignore` keeps build output out.
- Graph results narrow the search; read the source before editing. Rust call edges are incomplete: some calls are missed, for example calls inside closures in `lifecycle.rs`, so an empty caller or callee list is not proof. Confirm with `rg` before changing a load-bearing symbol. Read targeted ranges, not whole 100 KB files.

## Build and test

- Use `scripts/dev-env.sh` so build output, temp files, and runtime data stay in `.emutrim-dev/`. Commands: `docs/DEVELOPMENT.md`.
- Iterate with targeted `cargo test <filter>`. Before closeout run `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo build --release`, `git diff --check`; add the Windows cross-target clippy when touching `cfg(windows)` code.
- Report exact exit codes and failing test names. Compressed command output must never hide a failure; re-run raw when in doubt.
- Closeout: inspect diff/status; confirm no unrelated or runtime changes slipped in; state which qualification level was reached (`emutrim-release-qualification`).
