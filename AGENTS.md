# EmuTrim

## Identity

- EmuTrim is an independent, Windows-first Rust Android Emulator optimizer.
- `kdbhalala/avdslim` is a functional reference only. Keep EmuTrim identity and branding distinct; follow upstream trademark policy.

## Work method

- Use CodeGraph first for navigation; refresh its index when stale and verify findings in source.
- Inspect callers and nearby tests before editing. Make the smallest coherent safe patch; preserve current architecture unless evidence requires change.
- Use RTK-condensed output where the global integration provides it; re-run raw whenever exit codes, warnings, or failures need full fidelity. Keep agent prose terse (Caveman) and changes minimal (Ponytail), but never drop failures, test counts, SHAs, blockers, tests, or ownership checks.
- Local development: run cargo through `scripts/dev-env.sh` so generated files stay in the ignored `.emutrim-dev/` (`docs/DEVELOPMENT.md`). Architecture: `docs/ARCHITECTURE.md`; test layers and qualification levels: `docs/TESTING.md`.
- Shared runtime: explicit `EMUTRIM_HOME` wins, then `EMUTRIM_RUNTIME_ROOT`, then per-worktree `.emutrim-dev`. Keep `EMUTRIM_DEV_ROOT`, `CARGO_TARGET_DIR`, and `TMPDIR` per-worktree. Store persistent evidence through explicit `EMUTRIM_EVIDENCE_ROOT`; never make `/tmp` or a disposable worktree the only evidence copy.
- Run targeted checks while iterating. For meaningful code changes, run applicable full checks before closeout: `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo build --release`.
- Do not add dependencies, async runtimes, or frameworks without demonstrated need.

## Architecture and safety invariants

- Runtime ADB uses direct smart-socket TCP at `127.0.0.1:5037`, `host:track-devices`, and shell-v2. No runtime `adb.exe` fallback or `avdslim` dependency without explicit documented justification.
- Preserve blocking/event-driven operation; no steady-state busy polling or Tokio/async rewrite without measured need.
- `emulator.exe` launch is valid. Do not replace or shim Android Studio executables on Windows.
- Never mutate physical devices or unresolved targets. Establish emulator identity positively and require guest boot completion before mutation.
- Persist reversible state and read it back before guest mutation. Restore recorded originals only; make restore retryable/idempotent. Fail closed on unknown or partial state; never guess defaults or ignore shell-v2 nonzero status.
- Detect 16 KB images and report RAM constraints honestly; never claim unsupported values were applied.
- Tests must not change real user AVD configs or physical devices. Use temporary configs and disposable AVDs for intentional mutation tests; prefer dry-run first.

Safety order: physical target refusal; resolved emulator identity; boot complete; reversible state persisted/read back; then mutation.

## Git

- Canonical branch: `master`. Do not create or migrate work to `main`.
- Inspect status before and after. Preserve unrelated user changes.
- Before committing, ensure this repository uses `isink17 <39876158+isink17@users.noreply.github.com>`; never commit with a corporate/work email. When identity is uncertain, verify `git config --local user.email`, `git var GIT_AUTHOR_IDENT`, and `git var GIT_COMMITTER_IDENT`.
- Do not commit, push, or add attribution trailers unless explicitly requested.

## Repo skills

- `emutrim-core`: architecture, CodeGraph navigation, and build/test workflow.
- `emutrim-adb`: ADB protocol, tracking, transport, and shell execution changes.
- `emutrim-safety`: guest mutation, profiles, state, and restore changes.
- `emutrim-windows-avd`: Windows SDK/AVD discovery, config, launch, and 16 KB behavior.
- `emutrim-macos-avd`: Apple Silicon SDK/AVD paths and fail-closed emulator launch identity.
- `emutrim-lifecycle-safety`: start/stop/reset/clear, reservations, Job/process ownership, and runtime actions in agent sessions.
- `emutrim-release-qualification`: qualification levels, Windows acceptance, and release gates.

Skills live in `.agents/skills/<name>/SKILL.md`; read the matching file before working in its area.
