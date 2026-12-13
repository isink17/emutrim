# EmuTrim architecture

This describes the code on `release/v1.0` as of 2026-11-23. Paths are under `src/`. Behaviour and safety rules for users are in [README](../README.md); contracts are in `ET-12-CONTRACT.md`, `ET-13-CONCURRENCY-CONTRACT.md` and the ET-21/ET-22 harness docs.

## Shape

One binary crate with blocking, event-driven I/O. Dependencies are `serde`, `serde_json`, and `getrandom`; `getrandom` is narrowly required for the dashboard's 32-byte OS-backed CSRF token and uses the platform CSPRNG on supported targets. If token generation fails, dashboard startup and mutation authorization fail closed. No async runtime. Platform code is chosen at compile time with `cfg`.

```mermaid
flowchart LR
  main[main.rs: CLI dispatch] --> cmds[commands/: devices, status, stop, reset, clear]
  main --> life[lifecycle.rs: launch transaction]
  main --> slim[slim/: profile, reversible state]
  main --> managed[managed.rs + managed/: managed SDK/AVD, setup, reset marker]
  life --> avd[avd/: SDK/AVD discovery, config, launch, console]
  life --> res[reservation/ + reservation_schema.rs]
  life --> plat[platform/: windows.rs, macos.rs, unsupported.rs]
  cmds --> adb[adb/: smart socket, track, shell-v2]
  slim --> adb
  life --> adb
```

| Area | Files | Role |
| --- | --- | --- |
| CLI | `main.rs`, `cli.rs`, `output.rs` | Hand-written argument parsing and dispatch (`main.rs` command match), help text, output formatting. |
| ADB | `adb/protocol.rs`, `track.rs`, `shell.rs` | Direct TCP to `127.0.0.1:5037`; `host:track-devices`; `host:transport:<serial>` then `shell,v2,raw:` with exit status. No `adb` subprocess at runtime. |
| AVD | `avd/mod.rs`, `avd/console.rs` | SDK and AVD discovery, `config.ini` tuning with `config.ini.emutrim.bak`, emulator launch, authenticated console (`avd name`, `kill`). |
| Launch | `lifecycle.rs` | Reservation state machine around spawn, identity and boot waits, cleanup of owned launches, quarantine on failure. Used by `start` and `reset`. |
| Reservations | `reservation_schema.rs`, `reservation/acquisition*.rs`, `reservation/mod.rs`, `observer_macos.rs` | Per-port records and locks; a read-only observer for `devices` and `dashboard`. |
| Platform | `platform/windows.rs`, `macos.rs`, `unsupported.rs` | Process ownership, listener owner, stats. Windows uses named Job objects; macOS uses `/usr/sbin/lsof` for listener owners (one ranged scan when every console port is needed) and `sysctl` for process status, parent PID and `emulator -kill` helper arguments (helpers are looked for only among the current user's live processes). |
| Slim | `slim/mod.rs`, `profile.rs`, `state.rs` | Guest profile plan, apply, restore, state codec. |
| Managed | `managed.rs`, `managed/setup.rs`, `managed/reset.rs`, `managed/fleet.rs`, `managed/operation.rs` | Isolated SDK/AVD under `EMUTRIM_HOME`, setup, `clear`, `clean`, reset-pending markers, instance limit, per-AVD operation records. |
| Fleet control | `control.rs` | ET-14 fleet status model and typed start/stop/restart/reset/limit API used by the CLI; `fleet [--json]`, `restart`. |
| Inventory | `commands/devices.rs`, `commands/status.rs` | Read-only device, AVD, reservation and evidence inventory; the dashboard serves targets, reservations and test-lab assets at `/inventory`. |
| Dashboard | `dashboard.rs`, `metrics.rs` | Read-only fleet page and JSON on `127.0.0.1:8765` over `control` status, with per-instance host CPU and resident memory. |

## Filesystem locations

| Data | Location | Override |
| --- | --- | --- |
| Managed root | `EMUTRIM_HOME`, else `~/.emutrim` (`%USERPROFILE%\.emutrim`) | `EMUTRIM_HOME` |
| Managed payload | `<root>/managed/{sdk,avd,tmp,manifest.json}`, `managed/reset-pending/` | via root |
| Test-lab evidence | `<root>/evidence/` (inventoried by `devices`, never cleanup-eligible) | via root |
| External SDK | `ANDROID_HOME`, `ANDROID_SDK_ROOT`, else `~/Library/Android/sdk` / `%LOCALAPPDATA%\Android\Sdk` | env |
| External AVDs | `ANDROID_AVD_HOME`, `ANDROID_USER_HOME/avd`, else `~/.android/avd` | env |
| Reservations, macOS | `<getpwuid home>/.emutrim-reservations-v1/` | none, on purpose |
| Reservations, Windows | `%LOCALAPPDATA%\EmuTrim\reservations-v1` via Known Folder | none, on purpose |
| Guest state | `/data/local/tmp/emutrim_state.v1` on the emulator | none |

Managed setup and managed launches pass `ANDROID_HOME`, `ANDROID_SDK_ROOT`, `ANDROID_AVD_HOME`, `ANDROID_USER_HOME` (`managed/tmp/android-user`), `ANDROID_EMULATOR_HOME` (`managed/tmp/emulator-home`) and `TMPDIR` to the child process only. Unmanaged launches set no overrides. Reservation roots are trust anchors and must not follow environment variables.

## Start

```mermaid
sequenceDiagram
  participant CLI as start
  participant R as reservation
  participant P as platform
  participant E as emulator
  CLI->>CLI: refuse pending reset, resolve AVD, prepare launch
  loop console ports 5554..5682 (even)
    CLI->>R: acquire (RESERVED), bind both sockets (SOCKETS_CONFIRMED)
  end
  CLI->>R: LAUNCH_INTENT (Windows: with Job generation)
  CLI->>P: spawn (Windows: inside new named Job)
  P->>E: process
  CLI->>R: SPAWNED_UNVERIFIED
  CLI->>E: ADB transport "device", console avd name, listener owner, ro.kernel.qemu=1
  CLI->>R: VERIFIED_ACTIVE
  CLI->>E: wait sys.boot_completed (120 s), then slim unless --no-slim
```

- Any failure after `LAUNCH_INTENT` cleans up the owned launch and writes `QUARANTINED`. A socket already in use before intent writes `SAFE_ABORT` and tries the next pair.
- Listener ownership: on Windows the console owner must be in this launch's Job; on macOS it must descend from the launched PID (bounded `ps` walk, `lstart` against PID reuse).
- Hosts other than Windows and Apple Silicon macOS refuse launches that need verification.

## Reservations

States (`reservation_schema.rs`): `RESERVED`, `SOCKETS_CONFIRMED`, `LAUNCH_INTENT`, `SPAWNED_UNVERIFIED`, `VERIFIED_ACTIVE`, `SAFE_ABORT`, `RETIRED`, `QUARANTINED`. Every write truncates, writes, fsyncs, reads back, and re-checks the file identity.

| | macOS (Apple Silicon) | Windows |
| --- | --- | --- |
| Lock | `File::try_lock` on `<port>.lock` | `LockFileEx`, offset 16384, length 1 |
| After a successful stop | `stop` retires to `RETIRED` when the recorded console owner (PID and `lstart`) has exited, neither port has a listener, and both ports bind | `stop` retires to `RETIRED` when the Job is empty and both ports bind |
| Reusable states | `SAFE_ABORT`, `RESERVED`, `SOCKETS_CONFIRMED`, and `RETIRED` with a recorded macOS owner. `VERIFIED_ACTIVE` with a recorded owner is skipped untouched; other post-intent records become `QUARANTINED` | The same, plus `RETIRED`. Other post-intent records stay unavailable. `--reservation-sha256` pins an exact record |

On macOS, `VERIFIED_ACTIVE` stores the verified console owner's PID and start time (`macos_process`). `stop` locks the pair before shutdown and holds the lock until `RETIRED` is durable. A crash, failed stop, or record without a recorded owner leaves the pair unavailable. Exhausting the pool is a fail-closed availability error.

## Windows process ownership

`PersistentJob` (`platform/windows.rs`) creates `Local\EmuTrim-v1-<hex>` with current-user access. The emulator starts suspended with `PROC_THREAD_ATTRIBUTE_JOB_LIST`, so it is in the Job from creation. The Job has no kill-on-close and outlives EmuTrim. `stop` opens a retirement authority: `VERIFIED_ACTIVE` record, matching serial and AVD path, live Job, console owner in the Job with the same PID and creation time. It retires only after the Job is empty.

## Stop, reset, clear

- `stop` refuses physical devices. It needs the console owner and `avd name`, verifies the ADB identity, sends console `kill`, then waits for owner, console, transport and helpers to disappear. Process state is polled every 250 ms and helpers every 500 ms. On Windows and other non-macOS platforms the console owner and then ADB are read on every poll. On macOS the console listener (an `lsof` scan) is read every poll only while completion is possible (no required process alive, no helper listed, no ADB transport), otherwise once a second, and ADB only after the owner or every required process has exited; completion and the exited-owner ambiguity check use only a fresh console reading. Stop by AVD name and the managed clear/reset running check scan console ports one by one, authenticating each listener before the next port is checked; macOS collects every listener with one ranged `lsof` scan first, then authenticates them in port order. It refuses if the port changes owner. It writes nothing except the Windows retirement.
- `reset` is for managed AVDs only and previews without `--yes`. It writes a `reset-pending` marker, launches with `-wipe-data -no-snapshot-load`, checks that guest state is absent, stops, and removes the marker. A pending marker blocks `start`, `slim`, `restore`, `watch` and `clear`.
- `clear --yes` removes `<name>.avd` and `<name>.ini` of managed AVDs that are not running and rewrites the manifest atomically. `managed clean --yes` removes `managed/` after re-planning.
- Named `reset` and `clear` refuse only processes under the managed `emulator/` directory that name the target with `-avd`/`@`, or that name no AVD; the shared helpers `netsimd` and `crashpad_handler` are ignored. `clear all` and `managed clean` still refuse any managed Emulator process. A per-AVD lock in `<root>/avd-locks/` serializes managed `start` (until boot is verified), `reset`, `clear` and `stop` of the same AVD; `managed clean` holds every manifest AVD's lock. All locks are try-locks with a short bounded retry, so lock-order inversions fail with `WouldBlock` instead of deadlocking.
- Managed `start` and `reset --yes` must be admitted under the instance limit (`managed/fleet.rs`). The persistent limit is `max_instances` in the managed manifest, set with `managed limit 1-10|default` under the manifest lock; unset means 10, the ET-13 hard ceiling, and any other stored value fails closed. `EMUTRIM_MAX_INSTANCES` (1 to 10) can only lower it for one command; the effective limit is the smaller of the two. Under `<root>/fleet.lock`, admission rereads the manifest limit and counts distinct AVD names of processes under the managed `emulator/` directory (shared helpers ignored, an emulator's QEMU child counted with it, each process naming no AVD counted separately) plus launch markers in `<root>/launches/` that are still locked. Markers are inspected before processes are listed: a launcher releases its marker only after its emulator is visible, so the reverse order could miss an instance that finishes launching between the two reads. A concurrent `managed limit` change takes effect at the next admission. The admitted command holds its marker until the launch is verified (`start`) or the reset finishes, so concurrent launches cannot pass the limit. An unlocked marker is stale and counts for nothing; a marker that cannot be opened counts as held. Lowering the limit refuses new launches only. A non-managed `start` is refused when its SDK, AVD home or `.ini` path resolves into the managed tree, so it cannot skip admission. `managed status` prints the configured, per-command and effective limits and the active instances. Admission is taken after the AVD lock; the fleet lock waits up to 30 s because admission itself is short.

## Fleet status and control

`control.rs` reads each evidence source once, one after another, and derives each AVD's state from them. The sources are not one atomic snapshot:

- managed Emulator processes (by `-avd`/`@` name; shared helpers ignored),
- ADB transports with the AVD name from the authenticated console and `sys.boot_completed`,
- reservation records naming the AVD,
- pending reset markers,
- the per-AVD operation record,
- the instance limit and its usage (status never waits for an admission holding `fleet.lock`; the limit is then reported unavailable),
- API level and RAM from the AVD config.

Each instance reports `observed` (stopped, starting, booting, ready, unknown), the active operation, the last operation result, and a derived `lifecycle` (stopped, starting, booting, ready, stopping, restarting, resetting, failed, unknown). Missing or conflicting evidence is `unknown`, never `stopped`: process inspection failure, ADB unavailable while a process runs, a transport or a live reservation (`reserved` through `verified-active`) without a process, several transports for one AVD, an unidentified managed process, or an unreadable boot state. `failed` means the last operation failed or was interrupted and the instance is not stopped. Each instance lists start, stop, restart, reset and clear with availability and the reason when unavailable. External AVDs are observed through ADB only and every control is unavailable for them.

Operation records: `start --managed`, `stop` of a managed AVD, `restart`, `reset --yes` and `clear --yes` take the per-AVD lock through `managed/operation.rs`, which writes `<root>/avd-locks/<id>.operation.json` (operation, PID, start time, outcome) atomically before acting and records success or failure on completion. `clear` takes every target's lock before writing any record, so a busy target leaves no record on the others. The lock decides: a record describes the active operation only while the lock is held; if the lock is held but the record is not `running` for that AVD, the operation is unknown; a released lock with a `running` record means the operation was interrupted. Records never authorize reservation reuse or prove an emulator stopped; control availability treats any held lock as busy whatever the record says. Known limit: between a new holder taking the lock and writing its record (milliseconds), an interrupted earlier `running` record can be shown as the active operation; availability is unaffected.

`restart` is one `restart` operation: it stops and starts under a single hold of the AVD lock, so no start, stop, reset or clear of that AVD runs in between. Its start goes through the same admission as any start; another AVD may take the freed capacity first, and restart then fails with `limit-reached` leaving the AVD stopped.

Controls (`control::start`, `stop`, `restart`, `reset`, `clear`, `configure_limit`) accept only manifest-listed managed AVDs, return typed results and `ControlError { kind, message }` (`limit-reached` carries the instances in use and the limit), and call the same functions as the CLI (`start_avd`, `stop_avd`, `reset_avd`, `clear::execute`, `fleet::configure`). Progress (launch, transport and boot waits, reset steps) goes to a caller-supplied `lifecycle::Sink`; the CLI passes `print_progress`, so a dashboard can run controls without writing to stdout. The loopback dashboard exposes authenticated POST mutation routes; no separate daemon exists.

## Dashboard

`emutrim dashboard` binds `127.0.0.1:8765` only and answers loopback `GET` requests for `/` (fleet page), `/api/fleet` (JSON) and `/inventory` (connected targets, reservations and test-lab assets from `devices`). The fleet page provides authenticated controls for managed instances; external instances are read-only. The page refreshes itself every 3 s under a `default-src 'none'` CSP, and every displayed value is HTML-escaped.

A collector thread runs `control::gather` and `control::derive` every 2 s, samples the managed Emulator PIDs from that status and stores one snapshot. Requests render the latest snapshot and never wait for ADB, process inspection or a sampling interval; a snapshot older than 10 s is flagged stale.

Metrics (`metrics.rs`, `platform::process_sample`):

- CPU is the change in user plus system CPU time between two readings of the same process over the wall time between them, in percent of one logical core (a process using two cores reads 200%). The first reading of a process, a reading less than 0.2 s after the previous one, and CPU time going backwards give no value.
- Memory is host resident memory: macOS `proc_pidinfo(PROC_PIDTASKINFO)` resident size, Windows working set. Configured guest RAM is shown separately.
- Identity: each reading carries the process start time (macOS `kinfo_proc` start, re-read after the task info; Windows creation time). A changed start time for the same PID never yields a CPU value. A reading is attributed to an instance only if a managed process listing taken after the reading still names that PID with the same AVD; otherwise it is reported unavailable.
- Instance and fleet totals sum each distinct PID once and are unavailable, never a partial sum, when any counted process lacks a value. A stopped instance shows no value rather than zero. Processes without an `-avd` argument (for example `netsimd`, `crashpad_handler`) are not attributed, and external AVDs are not measured.
- macOS CPU times from `proc_pidinfo` are Mach absolute time units and are converted with `mach_timebase_info`. Other platforms report metrics unavailable.

## Slim and restore

Order: reset guard, `ro.kernel.qemu=1`, `sys.boot_completed=1`, package plan, refusal for packages already disabled outside EmuTrim, original settings recorded, state persisted and read back, then `pm disable-user`, `settings put`, Bluetooth off, `am kill-all`. Restore reverts recorded items one at a time and checkpoints after each. Missing state is a no-op. `watch` blocks on `host:track-devices` and applies the same path to eligible emulators.

## Status

Implemented and covered by unit tests on both platforms: CLI, ADB framing, slim/restore state, managed layout, reservation schema, macOS acquisition and observer, Windows acquisition and Job code (Windows-only tests).

Open or unqualified:

- Windows runtime qualification: ET-21/ET-22 live preflight and acceptance, and ET-4 Phase A, RESET and post-RESET physical acceptance have not passed.
- WHPX partition initialization failed with `hr=80070005` on the Windows host. The cause is unknown.
- Historical PID 24912 / Win32 error 5 is unexplained.
- macOS runtime acceptance for quarantine-only launch is pending (ET-12).
- ET-21 5576 orphan recovery exists as a design only (`ET21-5576-ORPHAN-RECOVERY-DESIGN.md`).
- macOS retirement proves the exact console owner exited and both ports are free; it does not prove every emulator descendant exited (see ET-12).
- `stats` is Windows-only. macOS `terminate_launch_descendants` and `tcp_listener_image` return unsupported.

macOS tests do not validate Windows-only runtime behaviour. See [TESTING.md](TESTING.md).
