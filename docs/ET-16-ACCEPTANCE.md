# ET-16 dashboard controls acceptance

Date: 2026-11-28

Implementation commit: `8324e58a`
Base: `970484be9c68988c4d540de3c01d2cac78bf57fd`

## Evidence

The dashboard was run from `scripts/dev-env.sh` with a persistent parent session and the existing disposable managed SDK/AVDs.

- B restart through the dashboard: pending state, `ready`, `restart succeeded`.
- B stop through the dashboard: pending state, emulator stopped, `stop succeeded`.
- B and C restart requests issued independently through the dashboard: both reached `ready` concurrently.
- B and C stop requests issued independently. B succeeded. C first failed with `Resource temporarily unavailable` while the console was busy, then succeeded on dashboard retry.
- Duplicate submission: first B restart returned `202`; immediate second request was rejected with `403` and no second operation record.
- Invalid/missing CSRF, forged Host, and cross-origin Origin requests returned `403`; before/after fleet state was unchanged.
- Unmanaged AVD mutation returned `403` and caused no lifecycle change.
- GET mutation route returned `405`; no GET mutation path exists.
- Browser controls, pending operation, restart completion, stop completion, and independent-operation screenshots are in the local ignored evidence directory:
  `.emutrim-dev/evidence/et16-*.png`.

## Safety limitation

Canonical Plane criteria could not be read: no Plane integration/tool was available in this session, and no repository-local copy was found.

Both disposable AVDs inherited stale `verified-active` reservation records with no managed process. The Rust Control API therefore reported them `unknown` and correctly disabled direct `start` and destructive `reset`. No reservation files were edited or bypassed. Reset confirmation cancellation was exercised in the browser; reset execution was not attempted because the server correctly rejected the unavailable operation before mutation.

Final runtime state: B and C stopped; targets empty; managed AVD definitions and SDK retained.

## Verification

The test count is unchanged because the security checks were added as assertions to the existing dashboard routing test rather than as separate test functions: 397 unit tests plus 4 CLI tests passed.

Full local gate passed:

- `cargo fmt --check`
- `cargo test`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo build --release`
- Windows cross-target Clippy
- `git diff --check`

Qualification: `LOCAL_MAC_VALIDATED`; partial owner-authorized macOS dashboard runtime evidence. This is not `MAC_RUNTIME_QUALIFIED` because the authorized reset/start acceptance was blocked by the inherited unknown reservation state.
