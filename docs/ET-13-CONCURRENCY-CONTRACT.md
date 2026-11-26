# ET-13 v1 concurrency contract

Status: **required for v1.0; engineering readiness only**. This document does
not qualify native Emulator runtime behavior.

## Supported scope

- Multiple EmuTrim processes under the same OS user may acquire different
  console/ADB pairs concurrently.
- Managed and external AVD launch paths use the same per-user reservation
  namespace and cannot bypass it by changing the working directory or
  `EMUTRIM_HOME`.
- Windows retains the stronger ET-22 retirement and Job-containment contract.
- Apple Silicon macOS uses quarantine-only semantics after uncertain
  post-intent lifecycle; quarantined capacity is not automatically reused.
- Cross-user coordination is not part of v1.

## Required behavior

1. Namespace validation and the persistent per-pair lock precede record reads,
   socket confirmation, launch intent, and spawn.
2. Competing acquisitions of one pair yield one owner and one deterministic
   refusal; a different pair remains independently acquirable.
3. Launch intent is persisted and read back before spawn. A crash or failed
   identity transition after intent leaves the pair unavailable/quarantined.
4. Malformed, replaced, incomplete, stale, or ambiguous records fail closed.
   Free ports, absent PIDs, age, timestamps, or missing locks are never reuse
   authorization.
5. Exhaustion reports unavailable/quarantined capacity and performs no
   fallback allocation.
6. Stop and cleanup target only positively authenticated instance identity.
   Uncertain cleanup never retires or reuses a pair.

7. In addition to 1-6, which still apply to every admitted launch, managed `start` and
   `reset` are admitted only while fewer managed instances than the effective limit are
   running or launching. The effective limit is the manifest's `max_instances` (default
   and hard ceiling 10), optionally lowered per command by `EMUTRIM_MAX_INSTANCES`; it
   is never raised above the stored value or 10. Unidentified managed processes, unreadable
   markers, invalid stored values and failed process inspection refuse or count, never
   free, capacity. Lowering the limit refuses new launches and stops nothing. Admission
   is in `src/managed/fleet.rs`; it does not limit emulators launched outside EmuTrim.

## Evidence boundary

The fixture tests establish deterministic same-user namespace and acquisition
properties only. They do not establish Emulator, QEMU, WHPX, native Job
containment, descendant quiescence, or cross-user behavior. Those require the
native qualification plan in `docs/ET-NATIVE-QUALIFICATION-RUNBOOK.md`.

## Existing regression coverage

- macOS barrier-based competing acquisitions: `independent_processes_compete_on_same_pair_and_can_hold_different_pairs`
  in `src/reservation/acquisition_macos_tests.rs`.
- Windows cross-process pair lock and release: `cooperating_process_lock_is_pair_scoped_and_released_on_exit`
  in `src/reservation/acquisition_windows_tests.rs`.
- Durable-before-spawn intent and failure handling: tests in `src/lifecycle.rs`
  and platform acquisition test modules.
- Malformed namespace, post-intent quarantine, occupied sockets, and
  exhaustion: platform acquisition tests under `src/reservation/`.

ET-13 remains unresolved until independent QA reviews these mappings and the
native ET-12/ET-22 gates are run on approved disposable hosts.
