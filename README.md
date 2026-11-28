# EmuTrim

EmuTrim is a workflow CLI for Android Emulator: launch an exact AVD, verify its identity and boot, optionally apply a reversible test profile, then inspect, restore, or stop it.

It also provides isolated managed Android environments and read-only device inventory. When target ownership or identity is uncertain, EmuTrim fails closed instead of guessing. It does not promise RAM savings or general application-performance improvements.

`Launch · Verify · Profile · Inspect · Restore · Stop`

## Supported platforms

| Platform | Support |
| --- | --- |
| Windows x86_64 | Supported; runtime-qualified on documented disposable images |
| macOS Apple Silicon (arm64) | Supported; runtime-qualified on documented disposable images. `stats` is unavailable. |
| Linux | CI/core only; runtime support is not claimed |
| Intel macOS | Runtime support is not claimed |

Managed setup is supported on Windows x86_64 and Apple Silicon macOS arm64. Platform support is separate from reservation lifecycle qualification: Windows reservation acceptance remains tracked under ET-22 and is not claimed complete.

## Install

The latest published release is **v0.7.0**. This README describes the upcoming v1.0 on the `release/v1.0` branch (crate version 1.0.0, not yet released); commands such as `devices`, `dashboard` and reservation-port selection are not in v0.7.0.

### Release binaries (recommended)

Download Windows x86_64 or Apple Silicon macOS arm64 from [GitHub Releases](https://github.com/isink17/emutrim/releases). Extract the archive and run `emutrim.exe` on Windows or `./emutrim` on macOS.

The macOS binary is unsigned; Gatekeeper may block its first launch. Review the downloaded binary and use macOS's per-app approval flow if you choose to run it. Do not disable Gatekeeper globally.

### Cargo from source

Install the latest source:

```sh
cargo install --git https://github.com/isink17/emutrim emutrim
```

For a reproducible install, use the latest published release tag:

```sh
cargo install --git https://github.com/isink17/emutrim --tag v0.7.0 emutrim
```

EmuTrim is not published on crates.io.

## Quick start

An ADB server must already be running at `127.0.0.1:5037`; EmuTrim never starts one. Android Studio often starts it automatically; otherwise run `<ANDROID_SDK>/platform-tools/adb start-server`. When the server is unreachable, `emutrim doctor` prints the exact command for the selected SDK.

```sh
emutrim doctor
emutrim list-avds
emutrim start My_AVD --headless
emutrim status emulator-5554
emutrim stop My_AVD
```

Use the serial printed by `start` with `status`; `emulator-5554` is an example. `start` launches the named AVD, verifies its exact emulator transport and completed Android boot, then applies the reversible profile. Add `--no-slim` to launch and verify without changing guest state. For an isolated managed AVD, first follow [Managed Android environment](#managed-android-environment).

## Why EmuTrim

- **Exact-instance launch and verification:** `start` associates the selected AVD with its emulator process, console, ADB serial, and completed boot before continuing.
- **Fail-closed safety:** physical devices are protected; unresolved identity or ownership is refused for mutation.
- **Reversible test profile:** original guest state is recorded before changes and restored from that record.
- **Isolated managed environment:** SDK and AVD assets can live under an EmuTrim-owned root, separate from Android Studio state.
- **Read-only inventory and dashboard:** inspect connected targets, installed AVDs, reservations, and test-lab assets.
- **Automation-friendly output:** selected inspection commands support JSON; `watch --dry-run` reports eligible events without guest mutation.

## Managed Android environment

Managed setup creates an isolated SDK and AVD environment under `~/.emutrim/managed` (or the root selected by `EMUTRIM_HOME`). At most 10 managed emulators run or launch at once; `emutrim managed limit N` stores a lower limit for the environment (`managed limit default` restores 10), and `EMUTRIM_MAX_INSTANCES` can lower it further for one command. `start --managed` and `reset` refuse a new instance at the limit, lowering the limit never stops running emulators, and `managed status` shows the limits and current usage. It does not alter Android Studio's SDK or AVD definitions. Licenses are never auto-accepted. Setup is supported on Windows x86_64 and Apple Silicon macOS arm64.

Licenses are never accepted automatically. Before installing packages, `managed setup` prints an estimated disk requirement (about 7 GB for SDK packages plus up to 6 GB for the AVD once used, measured on Apple Silicon with API 37) and the command to review and accept licenses. When it finishes, it prints the generated AVD name and a ready-to-copy start command:

```sh
emutrim managed setup
emutrim list-avds --managed
emutrim start <AVD printed by setup> --managed --headless
emutrim status emulator-5554
emutrim stop <AVD printed by setup>
```

Use the serial printed by `start`.

Additional managed AVDs share the same SDK and installed system images:

```sh
emutrim managed setup Second_AVD
emutrim managed setup Api36_AVD --image="system-images;android-36;google_apis;arm64-v8a"
emutrim list-avds --managed
emutrim clear Second_AVD --yes
```

Without `--image`, a new AVD uses the environment's default image; only packages that are not installed yet are downloaded. Existing names (case-insensitive on Windows and macOS) and unowned AVD directories are refused. A failed creation removes only the new AVD's files and leaves the manifest unchanged. `start`, `stop`, `slim`, `restore`, `reset` and `clear` act on one named AVD; `managed clean` removes the whole environment. Setup and clear refuse to run while another EmuTrim command is updating the manifest.

Managed setup selects a stable Google APIs image available for the host architecture; API levels may differ between hosts. For reset and cleanup behavior, see [Reset and cleanup](#reset-and-cleanup).

## Device inventory and dashboard

```sh
emutrim devices
emutrim devices --json
emutrim dashboard
```

`devices` reports connected ADB targets, installed AVDs, and available test-lab evidence inventory. It does not start ADB. `dashboard` serves a local fleet dashboard at `http://127.0.0.1:8765`: it shows managed and external AVDs with lifecycle state, operations, concurrency, and host CPU and resident memory per managed instance (`/api/fleet` returns the same as JSON), and exposes authenticated controls for managed lifecycle operations. `/inventory` lists connected targets, reservation/quarantine inventory, and Test Lab inventory. External AVDs remain read-only.

## Reversible test profile

The profile disables selected installed packages; it does not delete them. EmuTrim persists and reads back original state before guest mutation. Restore reverses only changes recorded by EmuTrim, and packages already disabled beforehand are protected. Not every image contains every package.

| Group | Change |
| --- | --- |
| `animations` | Set window, transition, and animator animation scales to zero. |
| `bglimit` | Set background process limit and maximum cached processes to 4. |
| `sync` | Disable global automatic sync. |
| `location` | Disable location mode. |
| `setup` | Mark user setup and device provisioning complete. |
| `bluetooth` | Disable Bluetooth and, when present, the non-critical MIDI Bluetooth package. Preserve the protected boot-critical Google Bluetooth package. |

The standard package selection covers Google apps, media, communication, accessibility extras, printing, wallpapers and dreams, and other emulator/user-facing packages. RAM savings are not promised; measured Windows results did not show them. See [Benchmarks](#validation-and-benchmarks).

Use `slim` options to tailor the profile: repeat `--keep=PACKAGE` to preserve packages, use `--skip=GROUP` (comma-separated or repeated) to skip groups, and add `--dry-run` to print planned package disables without changing the guest.

## Commands

### Inspect

| Command | Behavior |
| --- | --- |
| `devices [--json]` | Read-only inventory of connected targets, installed AVDs, and test-lab evidence; does not start ADB. |
| `dashboard` | Serve the read-only local fleet dashboard at `http://127.0.0.1:8765`. |
| `doctor [AVD] [--serial=SERIAL] [--managed] [--json]` | Diagnose SDK, emulator, ADB, AVD, image/config/RAM, optional target, and saved state. |
| `status <SERIAL> [--json]` | Inspect one exact transport, identity, boot state, AVD, saved state, and ownership. |
| `list-avds [--managed] [--json]` | List installed AVDs in the selected environment. |

### Lifecycle and profile

| Command | Behavior |
| --- | --- |
| `start <AVD> [--managed] [--ram=N] [--reservation-port=N] [--reservation-sha256=HEX] [--no-slim] [--timings] [--cold-boot] [--headless]` | Launch, verify the exact emulator transport and completed boot, then apply the profile unless `--no-slim` is set. `--ram` is MB; without it, use configured AVD RAM. `--reservation-port` selects one exact console/ADB pair and fails closed when it is unavailable; `--reservation-sha256` (Windows) additionally pins the exact retired record. `--cold-boot` bypasses Quick Boot for this launch; `--headless` adds `-no-window`. |
| `stop <SERIAL\|AVD>` | Stop one authenticated emulator; physical devices and ambiguous AVD names are refused. Shutdown does not require boot completion. |
| `restart <AVD> [--headless]` | Stop and start a managed AVD under one hold of its lock; the start goes through the instance limit. External AVDs are refused. |
| `fleet [--json]` | Read-only fleet status (sources read one after another, not atomically): per-AVD lifecycle, active and last operation, serial, reservations, pending reset, instance limit, and which controls are available and why not. |
| `slim [SERIAL] [--dry-run] [--keep=PACKAGE] [--skip=GROUP]` | Apply the reversible profile; without a serial, requires exactly one running emulator. |
| `restore [SERIAL]` / `off [SERIAL]` | Restore recorded original state; `off` is an alias. Without a serial, requires exactly one running emulator. |
| `watch [SERIAL \| --serial=SERIAL] [--adb-port=N] [--dry-run] [--keep=PACKAGE] [--skip=GROUP]` | Watch ADB device events and handle eligible emulator connections; a serial restricts it to that one emulator. Dry-run reports without mutation. |

Supported profile groups are `animations`, `bglimit`, `sync`, `location`, `setup`, and `bluetooth`. `start --timings` reports startup phases when requested.

### Managed environment and maintenance

| Command | Behavior |
| --- | --- |
| `managed root` | Print the EmuTrim data root. `EMUTRIM_HOME` overrides the default. |
| `managed limit [1-10\|default]` | Show or store the managed instance limit for this environment. |
| `managed status` | Report isolated managed SDK/AVD setup. |
| `managed setup [AVD] [--image=PACKAGE]` | Set up managed Android assets on Windows x86_64 or Apple Silicon macOS arm64; with AVD, add another managed AVD sharing the SDK. |
| `managed clean [--yes]` | Preview cleanup; `--yes` removes managed payloads after safety checks. |
| `reset <AVD_NAME> [--yes] [--reservation-port=N]` | Dry-run by default; with `--yes`, reset guest userdata of a verified managed AVD. `--reservation-port` selects one exact console/ADB pair, as for `start`. |
| `clear [AVD_NAME\|all] [--yes]` | Preview or remove positively identified managed AVD definitions and mutable files. Bare `clear` uses an interactive selector. |
| `tune-avd [AVD] [--managed] [--ram=N]` | Back up `config.ini`, then update AVD RAM/GPU settings. Without `--ram`, choose 4096 MB for API 37+ or detected 16 KB images and 1536 MB otherwise. Missing image paths fail safely. |

### Diagnostics

| Command | Behavior |
| --- | --- |
| `stats <SERIAL> [--seconds=N]` | Read Windows process working set, private memory, CPU, threads, and handles. Unsupported on macOS and unavailable on Linux. |

Read-only JSON is supported by `devices`, `doctor`, `status`, and `list-avds` where shown. `--managed` applies to `doctor` and `list-avds` (and `tune-avd`); add `--json` only to commands that list it above. Mutating `start` and `stop` have no JSON mode. JSON success uses `{"schema_version":1,"ok":true,"data":{}}`; failures include `ok:false` and an error code/message. Version 1 fields may evolve before 1.0.

## Safety model

EmuTrim refuses mutation if target identity, ownership, or saved state cannot be proven. Core safeguards include:

- Physical devices and unresolved targets are never mutated. Guest changes require an `emulator-*` serial, positive emulator identity, and completed Android boot.
- Integrated `start` verifies that the selected console port belongs to the launched process and associates it with the exact ADB transport. Runtime ADB connects directly to `127.0.0.1:5037` using the smart socket; guest operations do not spawn `adb.exe` or rely on an `avdslim` runtime dependency.
- Original guest state is saved and read back before mutation. Restore uses recorded originals only, checkpoints successful reversals, and can be retried. Missing state is a no-op; malformed or unreadable state is an error.
- Packages disabled before EmuTrim and boot-critical Google Bluetooth are protected.
- RAM validation enforces a 4096 MB minimum for API 37+ phone AVDs and detected 16 KB images, and rejects values outside 1536–8192 MB. `tune-avd` preserves a `config.ini` backup.
- `watch` uses event-driven ADB tracking with bounded boot checks.

On Apple Silicon macOS, the master reservation schema and dashboard observer expose reservation records read-only. An observed record or free port pair does not prove a pair is safe to reuse. Reservation acquisition and uncertain-lifecycle quarantine/reuse behavior remain subject to the platform-specific qualification tracked in [ET-12](docs/ET-12-CONTRACT.md); Windows reservation lifecycle acceptance remains tracked under ET-22. EmuTrim never treats uncertainty as permission to reuse a pair.

## Reset and cleanup

These operations have different scopes:

| Operation | Effect |
| --- | --- |
| `stop` | Stop the running emulator. |
| `reset AVD_NAME --yes` | Recreate managed guest userdata; retain the AVD and SD-card image, then leave the emulator stopped. |
| `clear AVD_NAME --yes` / `clear all --yes` | Remove positively identified managed AVD definitions and mutable AVD directories; retain SDK packages and system images. |
| `managed clean --yes` | Remove the full managed Android payload, including its SDK and system images. |

`reset` is managed-only and previews by default. It uses Emulator `-wipe-data -no-snapshot-load`, waits for verified boot, verifies EmuTrim guest state is absent, then stops the exact emulator. Android Emulator documents that `-wipe-data` does not affect `sdcard.img`. Quick Boot caveat: `-no-snapshot-load` prevents loading a snapshot for the reset launch but does not prevent saving Quick Boot state during shutdown; reset does not guarantee that every snapshot is deleted or that a later start cannot restore Quick Boot state. See the [Android Emulator command-line documentation](https://developer.android.com/studio/run/emulator-commandline).

Running AVDs and uncertain console authentication are refused for `clear`; stop explicitly first. A named `reset` or `clear` may run while other managed AVDs keep running; `clear all` and `managed clean` refuse while any managed AVD runs. Named and `all` clears validate and print a dry-run plan; add `--yes` to delete. Bare `clear` requires interactive stdin and stdout and confirms the selected target. `clear all --yes` preflights all targets before deleting any. External AVDs are unsupported and left untouched. An incomplete reset blocks `start`, `slim`, `restore`/`off`, `watch`, and `clear` for that AVD until reset is retried with `--yes`.

## Validation and benchmarks

The development CI workflow is currently disabled; while it is off, the local gate (`cargo fmt --check`, `cargo test`, Clippy with `-D warnings` including the Windows cross-target, and `cargo build --release`) is the check of record. When enabled, it runs on Linux only. Release builds run on Windows, macOS, and Linux from version tags. Build coverage is not runtime support on every platform. Windows and Apple Silicon macOS runtime support is qualified only on documented disposable images; see [Test Lab](docs/TEST-LAB.md) for test-asset isolation and [ET-12 contract](docs/ET-12-CONTRACT.md) for reservation acceptance status. Live image checks are specific configurations, not broad Android-version qualification.

Measured Windows idle results did **not** show RAM savings. They showed a modest lower idle CPU signal in the tested setup. A small single-host startup comparison does not establish a general version advantage. These measurements make no general performance claim, and no macOS benchmark is claimed. See [benchmark methodology and results](docs/BENCHMARKS.md).

## AI coding agents

EmuTrim skills use the open [Agent Skills format](https://agentskills.io/specification). Current clients with documented support include Codex, Cursor, Kimi Code, and GitHub Copilot. Claude Code supports Agent Skills too, but uses `.claude/skills/` for project skills.

When working on EmuTrim, the repository's `.agents/skills/` directory contains seven development skills for contributors. Codex, Cursor, Kimi Code, and GitHub Copilot discover them directly after cloning. For Claude Code, use the compatible installer to target its directory:

```sh
npm exec --yes --package=skills@1.7.0 -- skills add isink17/emutrim --skill emutrim-core --agent claude-code
```

When using EmuTrim in an Android project, install the separate `emutrim-cli` consumer skill:

```sh
npm exec --yes --package=skills@1.7.0 -- skills add isink17/emutrim --skill emutrim-cli
```

Here `npm exec` runs the Agent Skills installer; it does not install EmuTrim. Installing EmuTrim from npm is a separate distribution path. The installer selects a supported agent interactively; use `--global` for user-level installation. Review a skill before installing it globally because agent instructions can influence commands run with your permissions.

## Build and test

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
```

Tests use a scripted local ADB smart-socket server and temporary configs; they do not require a real emulator or modify user AVDs. Intentional real mutation checks use disposable AVDs. Development-created disposable emulator assets belong under a separate root such as `EMUTRIM_HOME="$HOME/.emutrim-testlab"`; see [Test Lab](docs/TEST-LAB.md).

## License

EmuTrim v0.5.0 and later is source-available under the MIT License with Commons Clause License Condition v1.0. You may use, modify, and redistribute it subject to those terms, but you may not sell EmuTrim itself or a product/service whose value derives entirely or substantially from EmuTrim. See [LICENSE](LICENSE) for the full terms.

EmuTrim v0.4.0 and earlier remain under the MIT License under which they were released. Those prior grants are unchanged.

## Third-party notices

Portions of the standard slimming profile package selection were derived/adapted from `kdbhalala/avdslim`. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for attribution and license text.
