---
name: emutrim-lifecycle-safety
description: Use for emulator start/stop/reset/clear, reservation acquisition or retirement, Windows Job or macOS process ownership, managed setup, or any agent session that might touch a real ADB server, emulator, AVD, or reservation namespace.
---

# EmuTrim lifecycle safety

Code: `src/lifecycle.rs`, `src/commands/{stop,reset,clear}.rs`, `src/managed/`, `src/reservation/`, `src/reservation_schema.rs`, `src/platform/{windows,macos}.rs`. Architecture: `docs/ARCHITECTURE.md`.

## Ownership boundaries

- EmuTrim may act only on a process, console port, ADB transport, or AVD it has positively identified: exact launched process (Windows Job membership; macOS `lsof`/`ps` ancestry), authenticated console AVD name, exact `emulator-<port>` serial, `ro.kernel.qemu=1`.
- Never terminate by name, pattern, or port alone. No `pkill`, `killall`, `taskkill /IM`, `adb kill-server`, or broad process sweeps, in code or in agent sessions.
- Reservation records are authority. Never hand-edit, delete, rename, or "repair" reservation JSON or lock files, and never relax FileID/inode, digest, ACL, or lock checks to make a pair reusable. A free port or observed record does not prove a pair is reusable.
- Reservation roots are deliberately not under `EMUTRIM_HOME`: Windows uses the Known Folder namespace; macOS uses `<account home>/.emutrim-reservations-v1` from `getpwuid`. Do not add env overrides for them.
- `EMUTRIM_HOME` may be a shared persistent managed root selected by `EMUTRIM_RUNTIME_ROOT`; `EMUTRIM_DEV_ROOT`, build output, temp files, and logs remain per-worktree. Never copy or relocate managed AVDs by hand: `.ini`, manifest, reset-marker, and reservation identities can contain absolute paths.
- Unknown, partial, or ambiguous state fails closed. Keep Job generation, PID, and creation-time identity together; PID reuse is a real risk.

## Runtime actions in agent sessions

- Unit tests, `cargo` checks, and `--help` never need a real ADB server or emulator. Use `src/adb/test_support.rs` and temporary directories.
- Do not start ADB, launch an emulator, run `start`, `stop`, `slim`, `restore`, `reset --yes`, `clear --yes`, `managed setup`, or `managed clean --yes` unless the owner asked for that exact action in this session.
- Runtime experiments use a disposable EmuTrim dev root from `scripts/dev-env.sh`; an explicitly owner-configured shared disposable root through `EMUTRIM_RUNTIME_ROOT` is allowed when its SDK, AVDs and manifest are verified, and must never be confused with `~/.emutrim`, Android Studio SDKs, or user AVDs.
- Never delete evidence, AVDs, or managed payloads to get past a failure. Report the blocker with the exact command and output.
- Keep acceptance evidence under the persistent configured evidence root, independent of all worktrees and `/tmp`.
- Windows ET-4/ET-21/ET-22 runtime acceptance and WHPX diagnosis are Windows-only and need fresh owner authorization; see `emutrim-release-qualification`.
