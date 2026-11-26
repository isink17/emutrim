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

Test counts therefore differ by host. On 2026-11-23, macOS arm64 ran 264 unit tests and 4 CLI tests. Windows runs more because of its Job and lock tests.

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

## Recorded live runs

### Independent managed AVD reset and clear (macOS arm64, 2026-11-25)

Binary built from `a538cb6`, dev root `.emutrim-dev`, one shared managed SDK with `system-images;android-37.0;google_apis;arm64-v8a`. AVD B (`EmuTrim_Mac_B`) is kept; A (`EmuTrim_Mac_A`) was a disposable AVD.

1. `start EmuTrim_Mac_B --managed --headless` booted B as `emulator-5588` (qemu, `crashpad_handler`, and `netsimd` as a child of B's qemu).
2. `reset EmuTrim_Mac_A --yes --reservation-port=5592` booted, wiped and stopped A while B ran. Reservation 5592 ended `RETIRED`.
3. B kept the same PIDs and start times, stayed booted and answered ADB, `doctor --serial=emulator-5588` output was unchanged, and reservation 5588 stayed `VERIFIED_ACTIVE`.
4. `clear EmuTrim_Mac_A --yes` removed A while B ran; the manifest then listed only B.
5. No SDK package file changed. The only file newer than the run start was `sdk/.knownPackages`, written by the emulator when B launched.
6. `clear EmuTrim_Mac_B --yes` and `reset EmuTrim_Mac_B` were refused while B ran.
7. `clear all` and `managed clean` were refused while B ran.
8. `stop EmuTrim_Mac_B` stopped B and retired reservation 5588.

The later review fixes (per-AVD lock taken by `stop` and `managed clean`, Windows command-line handling) are covered by unit tests only.

### Managed instance limit (macOS arm64, 2026-11-26)

Binary built from `a311627`, dev root `.emutrim-dev`, shared managed SDK with `system-images;android-37.0;google_apis;arm64-v8a`. B (`EmuTrim_Mac_B`) is kept; A (`EmuTrim_Mac_A`) was created with `managed setup EmuTrim_Mac_A` and removed at the end.

1. `managed limit 1`, then `start EmuTrim_Mac_B --managed --headless` booted B as `emulator-5588` (qemu PID 75655, plus `crashpad_handler` and `netsimd`). `managed status` counted one instance; reservation 5588 `VERIFIED_ACTIVE`.
2. `start EmuTrim_Mac_A --managed` was refused in 0.04 s with `managed instance limit reached: 1 of 1 in use (emutrim_mac_b)`. No process, reservation or launch marker was created for A.
3. `reset EmuTrim_Mac_A --yes` was refused with the same error. A's files (mtime and size) were unchanged and `reset-pending/` stayed empty.
4. `EMUTRIM_MAX_INSTANCES=5` did not raise the stored limit of 1 (refused). A non-managed `start` with `ANDROID_AVD_HOME` or `ANDROID_HOME` pointing into the managed tree was refused.
5. `managed limit 2`, then A started as `emulator-5590` alongside B (reservation 5590 `VERIFIED_ACTIVE`).
6. `managed limit 1` reported `2 of 1 in use`; both emulators kept their PIDs and start times and stayed `device` in `adb devices`.
7. `stop` of A and B retired 5590 and 5588; usage returned to `0 of 1`.
8. Concurrent `start` of A and B (B with `EMUTRIM_MAX_INSTANCES=10`) at limit 1: B started and reused retired pair 5588; A was refused with `1 of 1 in use (emutrim_mac_b)`.
9. B was stopped (5588 `RETIRED`), `managed limit default` removed `max_instances` from the manifest, and `clear EmuTrim_Mac_A --yes` removed A. Unlocked launch markers for A and B remain in `<root>/launches/` and count for nothing.

Five- and ten-instance runs and Windows-native acceptance are not covered (ET-18, ET-21/ET-22).

### Fleet status during lifecycle operations (macOS arm64, 2026-11-26)

Binary built from the ET-14 branch, dev root `.emutrim-dev`. `fleet --json` was polled from a second process every 0.4 s.

1. `start EmuTrim_Mac_B --managed --headless`: B went `starting` (process 84222, reservation 5588 `spawned-unverified`, operation `start`), then `booting` with `emulator-5588`, then `ready` with 5588 `verified-active` and last operation `start succeeded`.
2. Disposable A was created; `reset EmuTrim_Mac_A --yes` showed `resetting` with operation `reset` throughout, while `observed` moved stopped, starting, booting (`emulator-5590`), starting, then unknown (process gone, 5590 still `verified-active`), and `pending_reset` was true during the wipe. Afterwards A was `stopped`, last operation `reset succeeded`.
3. `restart EmuTrim_Mac_B --headless`: `stopping` (operation `stop`) while the process exited and the reservation was still `verified-active` (observed unknown), then `starting`, `booting`, `ready` on 5588 again.
4. `restart Pixel_7` (external) was refused as read-only. B was stopped and A cleared; reservations 5588, 5590 and 5592 ended `RETIRED`.

Restart as one locked operation (same host and AVD, after the restart fix): `restart EmuTrim_Mac_B --headless` from `ready` showed `restarting` (operation `restart`) through stop, start and boot, with every control unavailable. Concurrent `stop`, `start --managed` and `reset` (preview) of B during the restart were refused with the per-AVD busy error. The restart printed the same progress lines as before, ended `ready` on 5588, and recorded `restart succeeded`. `fleet --json` took 0.24 to 5.4 s per call (slowest while the old transport was going away; ADB and console reads are bounded by their socket timeouts).

ADB-unavailable, interrupted and failed operations are covered by unit tests only.

### Stop and reset helper overhead (ET-44, macOS arm64, 2026-11-26)

Same host, AVD `EmuTrim_Mac_B`, dev root `.emutrim-dev`, release builds of `release/v1.0` at `9d3b034` (before) and the ET-44 branch (after), with a temporary uncommitted trace of every helper call. Each stop run: `start --managed --headless`, 8 s settle, then `stop EmuTrim_Mac_B` (by AVD name) under `/usr/bin/time -l`; before and after runs were interleaved. CPU is user+sys of EmuTrim and its reaped helper processes.

| | Before (6 stops) | After (3 final stops) |
| --- | --- | --- |
| Stop wall time | 10.4–15.9 s, mean 12.8 s | 9.9–11.0 s, mean 10.3 s |
| EmuTrim CPU | 2.96–3.83 s, mean 3.39 s | 0.58–0.61 s, mean 0.59 s (−83%) |
| Helper subprocesses | 115–138 (`lsof` 98–113, `ps` 17–25) | 18–19 (`lsof`) |
| Helper wall time | 3.2–4.2 s | 0.56–0.60 s |
| Emulator CPU during stop (sampled every 0.25 s) | 3.0–3.6 s | 3.3–4.0 s (not reduced; first run followed a reset boot) |

One `reset EmuTrim_Mac_B --yes` each: before 49.8 s wall, 183 helper subprocesses (`lsof` 145, `ps` 38), 6.0 s helper time; after 40.1 s wall, 34 (`lsof` 33 + 1 ranged), 1.35 s. These reset figures are helper subprocess counts and helper wall time, not reset CPU: reset CPU (48–68 s) is dominated by the wiped Emulator itself, a child of the reset process, and was not reduced by a comparable amount.

To reproduce: wrap each `lsof`/`ps` invocation, `sysctl` probe, ADB query and console query in a timer appended to a file (not committed), build both revisions in release mode, and run the stop workload above alternately with each binary. After the helper-scan user filter was added, one further start and stop of B succeeded (stop 3.6 s wall, 0.44 s CPU).

All stops and resets succeeded. Afterwards `restart` reported `ready` on 5588 with reservation `verified-active` and `restart succeeded`; every start reused retired pair 5588 and each stop left no live reservation.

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
