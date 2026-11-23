# Testing

## Layers

| Layer | Where | Runs on | Touches the host runtime |
| --- | --- | --- | --- |
| Unit tests | `#[cfg(test)]` modules in `src/` | every host; platform modules compile only on their own platform | No. ADB tests use the loopback server in `adb/test_support.rs`; files go to temporary directories |
| CLI integration | `tests/cli_help.rs` | every host | No. Runs the built binary with `--help` and a temporary `EMUTRIM_HOME` |
| Windows cross-check | `cargo clippy --target x86_64-pc-windows-msvc ...` | any host with the target installed | No. Type-check only, nothing executes |
| PowerShell synthetic suites | `tests/*.tests.ps1` | Windows | No emulator. Exercises harness logic with injected fakes |
| Native and physical acceptance | `tools/et21-*`, `tools/et22-*`, [ET-21 harness](ET-21-ACCEPTANCE-HARNESS.md), [runbook](ET-NATIVE-QUALIFICATION-RUNBOOK.md) | owner-authorized disposable test lab | Yes. Launches emulators and changes reservations |

Platform-only unit tests:

- **Windows:** `platform::windows::tests`, `reservation_acquisition::windows::tests` (Job, `LockFileEx`, handle and process identity).
- **Apple Silicon macOS:** `reservation/acquisition_macos_tests.rs` and the macOS observer tests.

Test counts therefore differ by host. On 2026-11-23, macOS arm64 ran 260 unit tests and 4 CLI tests. Windows runs more because of its Job and lock tests.

## Status levels

| Level | Meaning |
| --- | --- |
| `LOCAL_MAC_VALIDATED` | The macOS gate in [DEVELOPMENT.md](DEVELOPMENT.md#checks) passed. Enough for everyday development |
| `WINDOWS_COMPILE_CHECKED` | The Windows cross-target clippy passed. No Windows code ran |
| `WINDOWS_UNIT_TESTED` | `cargo test` passed on a Windows host |
| `WINDOWS_RUNTIME_QUALIFIED` | ET-21/ET-22 and ET-4 physical acceptance passed on an authorized Windows test lab |
| `MAC_RUNTIME_QUALIFIED` | Apple Silicon launch and acquisition acceptance passed |
| `RELEASE_QUALIFIED` | Release CI on all platforms plus both runtime qualifications for the exact candidate |

**`LOCAL_MAC_VALIDATED` does not mean `WINDOWS_RUNTIME_QUALIFIED`.** Mac tests never run Windows Job, `LockFileEx`, WHPX, the native observer or the PowerShell harness.

## Outstanding before release

- Release CI across Windows, macOS and Linux.
- Windows-native `cargo test` at the candidate SHA.
- ET-21/ET-22 live preflight and acceptance.
- ET-4 Phase A, RESET and post-RESET physical acceptance.
- Root cause of WHPX `hr=80070005`.
- Apple Silicon runtime acceptance (ET-12/ET-13).

## Writing tests

- Use fakes, the loopback ADB server and temporary directories. Never use a real ADB server, emulator, user AVD, `~/.emutrim`, or the real reservation namespace.
- Child-process tests re-run the current test binary with a marker environment variable; follow the existing pattern in the platform tests.
- Intentional guest mutation tests need a disposable emulator and owner authorization. They are not part of `cargo test`.
