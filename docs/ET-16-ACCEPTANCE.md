# ET-16 dashboard controls acceptance

Date: 2026-11-28

This document is part of the clean candidate commit. Exact HEAD, base, binary
hash, and worktree status are recorded in the release evidence archive.

Base: `033970baa054f76a9d535c1b4135406028106e8c`
Target: `release/v1.0`

## Current candidate evidence

The clean release binary was built from the final committed candidate with the
disposable managed SDK and AVDs `EmuTrim_Mac_B` and `EmuTrim_Mac_C`.

- Dashboard start and exact-serial readiness: B and C reached `ready` concurrently.
- Restart and stop: browser controls showed pending and terminal success states.
- Reset confirmation cancellation: no operation was admitted.
- Authorized disposable reset: B reset completed and left B stopped.
- Duplicate/conflicting admission: same-AVD requests rejected; B/C remained independent.
- Failure visibility: correlated operation endpoint reported terminal failure state.
- CSRF, Host, Origin, invalid operation/name, unsupported transfer encoding and
  oversized request framing were rejected.
- External AVDs remained read-only.
- Final cleanup: no ADB targets; B/C stopped; no emulator or dashboard processes.

ET-42 recovery retired the six stale disposable reservations through the
supported `fleet <AVD> --recover-orphan --reservation-port N` workflow. No
reservation files were manually edited.

## Validation

- `cargo fmt --check`: passed
- `cargo test`: 428 passed (423 unit + 5 CLI)
- native Clippy with `-D warnings`: passed
- release build: passed
- Windows cross-target Clippy: passed
- Android `aarch64-linux-android` check: passed with two pre-existing dead-code warnings
- `git diff --check`: passed

Test inventory against the exact release baseline remains 419 unit + 5 CLI;
new focused dashboard tests are included in the final candidate inventory.

Qualification: `LOCAL_MAC_VALIDATED` plus owner-authorized disposable macOS
dashboard runtime evidence. Windows native runtime and release CI remain
unqualified; this is not `RELEASE_QUALIFIED`.
