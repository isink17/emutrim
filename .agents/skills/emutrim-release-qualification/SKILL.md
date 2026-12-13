---
name: emutrim-release-qualification
description: Use when assessing release readiness, writing PR or release status, planning Windows/macOS acceptance, or deciding whether a change is "verified" on a platform.
---

# EmuTrim release qualification

Keep these states separate and name exactly which one a claim reaches:

| State | Evidence |
| --- | --- |
| `LOCAL_MAC_VALIDATED` | macOS fmt, test, clippy, release build, `git diff --check` (see `docs/TESTING.md`). |
| `WINDOWS_COMPILE_CHECKED` | `cargo clippy --target x86_64-pc-windows-msvc --all-targets --all-features -- -D warnings` from any host. Type-check only; no Windows test executed. |
| `WINDOWS_UNIT_TESTED` | `cargo test` on a Windows host, including `platform::windows` and `reservation_acquisition::windows` tests. |
| `WINDOWS_RUNTIME_QUALIFIED` | Owner-authorized ET-21/ET-22/ET-4 physical acceptance on a disposable Windows test lab. |
| `MAC_RUNTIME_QUALIFIED` | Owner-authorized Apple Silicon launch and acquisition acceptance per `docs/ET-NATIVE-QUALIFICATION-RUNBOOK.md`. |
| `RELEASE_QUALIFIED` | Release CI on all platforms plus both runtime qualifications against the exact release candidate. |

- A lower state never implies a higher one. macOS tests do not exercise Windows Job, `LockFileEx`, WHPX, native observer C, or PowerShell harness code.
- Synthetic and offline fixture passes are not runtime acceptance. Historical evidence is provenance, not a rerun at the current HEAD; state the SHA each result applies to.
- Open blockers to keep visible: ET-4 Phase A, RESET, and post-RESET physical acceptance; WHPX partition init `hr=80070005`; historical PID 24912 / Win32 error 5; live ET-21/ET-22 preflight; release CI matrix.
- Acceptance procedure: `docs/ET-21-ACCEPTANCE-HARNESS.md`, `docs/ET-NATIVE-QUALIFICATION-RUNBOOK.md`, `docs/ET4_MAC_HANDOFF.md` when present. Each runtime gate needs a fresh owner authorization; consumed authorization is never reused.
- Never merge, approve, mark ready, tag, or publish a release. PRs stay Draft until the owner decides.
