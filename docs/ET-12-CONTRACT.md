# ET-12 reservation and ownership contract

Status: **open and incomplete**. Owner decision (2026-10-06): ET-12 has
platform-specific lifecycle guarantees. macOS v1 uses quarantine-only
fail-closed semantics after uncertain lifecycle; Windows retains the stronger
safe-retirement/reuse requirement pending ET-22 native qualification. This
decision resolves the prior acceptance ambiguity; it does not change the
historical research findings. The v2 branch adds an isolated macOS/APFS
same-user reservation acquisition foundation. The stacked quarantine-launch
integration wires it into Apple Silicon macOS production launch; runtime
acceptance is still pending.

## Authoritative platform-specific acceptance

### macOS v1

Same-user managed launches must acquire distinct reserved console/ADB pairs.
After authenticated instance identity is established, supported lifecycle
operations may target only that verified instance. If launch or lifecycle
reaches a state where complete process quiescence cannot be proven, retain the
reservation as `QUARANTINED` for automatic v1 behavior. Never automatically
reclaim it based on PID/process absence, port availability, age, timestamps, or
lock absence. Automatic reuse after uncertain macOS lifecycle is not required
for v1. Exhaustion of the supported port-pair range fails closed and reports
quarantined capacity. Safe automatic retirement/recovery is deferred.

Complete quiescence is still required before any automatic reuse. Since the
current macOS research does not establish that proof, macOS v1 performs no
automatic reuse after uncertain lifecycle. There is currently no safe automatic
or manual recovery from a quarantined macOS reservation unless independent
quiescence can be established. A future unsafe override requires a separate
owner/product decision; none is authorized.

The console range `5554..=5682`, even ports only, provides 65 console/ADB
pairs. Permanently quarantined pairs reduce capacity; when all pairs are
unavailable or quarantined, new managed launches fail closed. This is an
availability failure, not permission to reclaim uncertain reservations.
Diagnostics should report available and quarantined counts, affected pairs
where safe to display, quarantine reason, and that the pair was not
automatically reclaimed.

### Windows

Windows is not downgraded to macOS quarantine-only semantics. Safe automatic
retirement/reuse requires ET-22 native qualification, including ownership
proof, reservation persistence, safe descendant cleanup, quiescence,
PID-reuse-resistant lifecycle behavior, and disposable-instance runtime proof.
Preserve quarantine whenever ownership or quiescence is uncertain. Generic CI
or cross-compilation is insufficient evidence for native Windows behavior.

## Quarantine-only launch integration status

Branch `feature/et-12-quarantine-launch-integration` stacks on the v2
acquisition foundation. On Apple Silicon macOS, every EmuTrim launch uses the
same reservation namespace, including launches of external AVD definitions;
this prevents EmuTrim's external-AVD path from racing its managed path. External
AVD files are inspected but never changed by reservation metadata.

Launch preparation completes before acquisition: AVD/config and image checks,
RAM validation, SDK and Emulator resolution, managed-home setup, layout and
datadir decisions, and command construction all precede durable launch intent.
The selected pair is reservation-owned and socket-confirmed before intent is
synced and read back. Only then can Emulator spawn. Existing process-owner,
authenticated console AVD, exact ADB serial, QEMU identity, and boot-complete
checks remain required. `VERIFIED_ACTIVE` is written only after all these checks
pass. Any error after intent triggers best-effort owned-launch cleanup and
quarantine; cleanup never enables reuse. Successful stop does not retire a
record. A persisted `VERIFIED_ACTIVE` record may therefore lag process exit,
and will be quarantined rather than reused on later acquisition.

The supported pool has 65 pairs. Held or post-intent pairs are skipped;
socket-occupied pairs can return to pre-intent `SAFE_ABORT` and be skipped.
Malformed or unsafe namespace state stops launch. Exhaustion returns an
explicit fail-closed error that counts the skipped pairs by proven reason
(quarantined, locked by another reservation holder, socket-occupied, and on
Windows post-intent) and states that quarantined reservations were not
reclaimed automatically. Windows remains on its existing allocation path;
ET-22 still owns Windows qualification.

Implementation status: integration is implemented and lifecycle/acquisition
synthetic checks pass (239 tests total after stop-diagnostic and spawn-error coverage). A disposable managed macOS AVD reached
`VERIFIED_ACTIVE`; subsequent launches quarantined prior pairs. An earlier
authenticated stop attempt on `emulator-5560` timed out after 30 seconds even
though follow-up checks found its exact ADB transport and managed QEMU process
absent. The later controlled reproduction and fix are recorded below. ET-12
remains open pending review/acceptance. No automatic retirement or reuse is
implemented.

Stop-timeout follow-up (2026-10-06): the prior implementation's timeout text
reported only `original process still alive/exited`, conflating the authenticated
console owner with its captured immediate parent and any captured shutdown
helpers. A measured reproduction on `emulator-5564` identified the unsatisfied
condition: QEMU/console-owner PID 62660, listener 5564, exact ADB transport, and
shutdown helper PID 62790 had exited/disappeared by the first sample (about one
second after stop began); the captured immediate parent was PID 1, present
through T+32 seconds. Stop failed with `console-owner PID 62660 exited,
captured-parent PID 1 alive, shutdown-helper PID 62790 exited; console listener
absent; exact ADB transport absent; helper enumeration clear; current shutdown
helper PIDs none`. The recorded launch PID and console-owner/QEMU PID were both
62660; its immediate parent was EmuTrim CLI PID 62659 at launch, then PID 1
(launchd) after that CLI returned. PID 1 is not per-instance completion
evidence.

The process-watch model now records console-owner, captured-parent, and
shutdown-helper roles and reports each PID/state separately, alongside current
helper enumeration, console listener, and exact ADB state. macOS stop completion
does not wait for captured parent PID 1, nor for the current EmuTrim caller when
integrated reset invokes stop in that process. Other captured parents, console
owner, and helpers remain required; listener and exact ADB absence plus the
one-second stable absence window remain required. Windows behavior is unchanged.
This establishes authenticated stop completion only; the reservation remains
`VERIFIED_ACTIVE` and is never automatically retired or reused.

Three consecutive corrected runtime launch/stop cycles passed on the disposable
managed AVD with `--no-slim --headless`: `emulator-5566` (QEMU 65744),
`emulator-5568` (QEMU 69727), and `emulator-5570` (QEMU 71516). Each reached
exact managed AVD/QEMU/ADB/boot verification, then authenticated stop returned
success. For 5566, owner/listener/ADB were absent by the first one-second sample;
the stop command returned within the following sample window. Follow-up checks
for 5568 and 5570 found their QEMU processes, listeners, and exact transports
absent. All returned within the existing 30-second bound; finer stop timing was
not instrumented on those two cycles. Each reservation remains
`VERIFIED_ACTIVE`. Pixel_7 on 5554 was not stopped or signalled. A separate
initial launch on 5562 reached boot but its process disappeared before a stop
attempt; it is not counted as stop proof.

The first exact-head carrier run exposed a strict Clippy failure on Windows and
Linux: intent/spawn error payloads were only matched with wildcards in the
shared state-order test. The intent test now reads and asserts the persistence
error, and a focused test reads and asserts the spawn error, without lint
allowances.

## Owner decision (2026-11-23): macOS retirement after a proven stop

This supersedes the deferral below for one path only. `VERIFIED_ACTIVE` now
records the verified console owner (`macos_process`: PID and `ps` start
time). `stop` takes the pair lock before shutdown and writes `RETIRED` only
after that exact owner has exited (a zombie counts as exited; a different
start time means PID reuse), neither port has a TCP listener, and both
loopback ports bind. Acquisition reuses such a `RETIRED` record under the same
lock. It skips a `VERIFIED_ACTIVE` record with a recorded owner without
rewriting it, and leaves `QUARANTINED` untouched. Crashes, failed stops,
legacy records without an owner, and every other post-intent state keep the
earlier fail-closed behaviour. Complete descendant quiescence is still not
proven; the accepted proof is port quiescence plus exit of the exact owner.

## Deferred boundary: retirement and reconciliation

This wave does not implement automatic retirement or reuse. Any uncertain
post-intent failure remains quarantined; there is no automatic recovery.
Exhaustion fails closed. Reservation retirement/reuse is allowed only for a
lifecycle path with an already positively proven safe condition; normal
shutdown is not assumed sufficient without existing evidence. No force-clear
is authorized.

The current evidence does not establish any post-intent success path that
proves complete descendant quiescence, including authenticated console
shutdown. Therefore no such path may automatically retire/reuse a reservation
until that proof exists. Pre-intent safe abort remains distinct from
post-intent quarantine.

## Related acceptance and release gates

ET-13 does not require macOS automatic reuse merely to prove safe concurrent
acquisition and operation. It remains blocked until the platform-specific
ET-12 integration is implemented and runtime-proven; quarantine-only macOS
semantics are valid input to that proof. Do not remove the dependency or mark
ET-13 unblocked based on this owner decision alone.

ET-21 remains the Windows v1 release gate. The macOS quarantine-only decision
does not satisfy or weaken ET-21; native Windows lifecycle evidence remains
required.

## Historical problem and scope evolution

`avd::available_console_port` probes the console and ADB sockets, then releases
them before Emulator launch. Another process can take the pair in that gap.
Holding the sockets through spawn would prevent Emulator from binding, so
cooperating launches need a separate reservation authority.

The original contract investigated host-wide coordination across OS users and
sessions. That scope is superseded: owner decisions for v1 select **same OS
user, cross-process coordination**. Every process for that user must resolve
the same native namespace regardless of working directory or `EMUTRIM_HOME`.
The current macOS implementation derives it from the effective user's account
home; it does not use either value as a namespace override. Cross-user
coordination remains unimplemented and is not required by the current v1 scope.

## Current master infrastructure

Master already owns the versioned reservation schema, read-only observer and
observer validation, plus ET-23 dashboard/inventory integration. ET-12 reuses
that schema. Those observer, inventory and dashboard changes are not branch
local ET-12 work and must not be duplicated here.

The observer is strictly read-only: it does not create or lock namespace files,
repair records, acquire ownership, or mutate state. An observed record or free
socket does not prove that a pair is safe to reuse.

## v2 acquisition foundation

Commit `1ab61953d55fcf4ffe893f10ed149af8eee57fca` adds isolated acquisition for
Apple Silicon macOS on local APFS. Other targets return Unsupported; this is
not Windows qualification. The native namespace is per effective user, under
that user's account home. The fixture-only explicit root is used by tests, not
as a runtime override.

The implementation initializes the current master schema's persistent
reservation records and a manifest registering each lock file's device/inode.
It validates directory/file ownership, modes, ACLs and inode identity, rejects
unsupported storage, and refuses incomplete or malformed initialization. Darwin
assigns `st_dev` at mount time, so the persisted device number goes stale after
a reboot; registered identity is the persisted inode on the live volume of the
namespace root, which must match its parent's volume. Each
acquisition opens and locks the registered persistent lock inode before reading
state or probing both loopback sockets. It never unlinks or replaces that inode.
Socket probes close before Emulator could bind.

Transitions are persisted with `sync_all`, parsed and read back, and the
namespace binding is rechecked. The implemented path is:

`SAFE_ABORT/RESERVED/SOCKETS_CONFIRMED → RESERVED → SOCKETS_CONFIRMED → LAUNCH_INTENT → SPAWNED_UNVERIFIED`

Only the pre-intent `RESERVED` or `SOCKETS_CONFIRMED` states can be explicitly
aborted to `SAFE_ABORT`. There is no verified-active or post-intent retirement
writer. Dropping the guard closes its non-inherited lock handle but leaves the
record untouched. Any existing state other than `SAFE_ABORT`, `RESERVED` or
`SOCKETS_CONFIRMED` is changed to `QUARANTINED` on the next acquisition and
refused, including `VERIFIED_ACTIVE`. Corrupt, unsafe, inaccessible or
inode-mismatched state fails closed; it is never inferred clean from free ports
or an available lock.

The 12 isolated acquisition tests cover namespace behavior, competing
processes, persistent lock inode handling, state transitions, socket occupancy,
crash/quarantine behavior and corruption/refusal cases. Fixtures use valid
isolated emulator port pairs (5560/5561 and 5562/5563); they do not depend on
real 5554/5555 being available. This proves fixture isolation, not runtime
Emulator acceptance.

## Lifecycle research and platform decision

On macOS, PID/process birth evidence does not make identity validation and
later signalling atomic. Complete descendant quiescence has not been proven.
Therefore safe automatic retirement is unproven. The owner decision above
adopts quarantine-only semantics for uncertain macOS v1 lifecycle; it does not
weaken Windows requirements. Any uncertain post-intent state remains
quarantined; no age-, PID-, port-, timestamp-, or lock-based clearance is
permitted.

**Reservation acquisition is not wired into production launch.** There is no
process-signalling integration, automatic retirement or automatic reuse in
this foundation. Existing launch behavior is unchanged.

ET-22 owns native Windows reservation/runtime qualification. Windows
compilation or unrelated Windows CI does not satisfy that acceptance criterion.
ET-12 remains open until macOS quarantine-only integration/runtime proof and
Windows ET-22 qualification are complete.

## macOS lifecycle/quiescence architecture research (2026-10-05)

This research did not identify a supported, unprivileged primitive that proves
complete descendant quiescence. No production lifecycle code was changed.

### Process groups and sessions

Darwin `posix_spawnattr_setpgroup` with `POSIX_SPAWN_SETPGROUP` places the child
in its process group as part of spawn; a pgroup value of zero creates a group
whose ID is the child PID. Rust's Unix `CommandExt::process_group(0)` can express
this for a test prototype. `killpg` signals current members of a numeric group;
it is not a pinned group handle and success is not an empty-group or quiescence
proof. A group may outlive its leader while members remain. Reaping/losing the
leader does not enumerate or control escaped descendants. Once the group is
gone, its numeric ID is not a permanent capability and can later be reused.

The disposable macOS harness confirmed that an `exec`ed child remains in the
group and is signalled, an unrelated fixture in another group is not signalled,
and a child can escape by calling `setpgid(0, 0)` or `setsid()`. A forked child
also outlived its exiting parent until the group was explicitly signalled. These
tests establish representative behavior, not an atomic proof over concurrent
fork/cleanup. A separate fixture forked a child which called `setsid()` during
the cleanup sequence immediately before group signalling; the escaped child
survived. The harness did not attempt a precisely simultaneous fork/syscall
race, multi-generation/double-fork topology, or PID/PGID reuse. A child fork
racing with group signalling can create a process after the signal's target set
is determined; an escaping child makes group membership incomplete regardless.
Same-session processes can also join an existing group under `setpgid` rules.
Keeping a supervisor/leader alive can reduce numeric-ID reuse risk while it
lives, but cannot prevent group/session escape, stop unrelated same-session
membership, or prove the group empty.

Darwin's public spawn attributes expose process-group setup; the inspected SDK
does not define a spawn-to-new-session flag. A trusted wrapper could call
`setsid()` before execing the Emulator, but a session can contain multiple
groups, has no atomic signal-entire-session operation, and descendants can
fork then create a new session. Session membership therefore does not solve
descendant enumeration or signalling.

No Android Emulator runtime was used in this research. Whether Emulator,
QEMU, crash handlers or helpers change process group/session is not established
and would require runtime observation; such observation alone would not prove
they cannot escape under other launch paths.

### Supervisor and kqueue

A same-user supervisor can stay alive, own a control pipe, retain the direct
launcher `Child`, and anchor a group/session while launch runs. `exec` preserves
PID and group membership. The supervisor still cannot prevent a child from
changing group/session, track every fork without a race, or recover safely if
the supervisor crashes. Durable launch intent must remain quarantined after
supervisor loss; its absence cannot prove descendants exited. This fails the
required supervisor proof conditions.

`EVFILT_PROC` provides `NOTE_EXIT`, `NOTE_FORK` and `NOTE_EXEC` notifications.
These improve lifecycle observation, not signalling. Registration identifies a
PID; it does not expose a process handle. The local Darwin SDK's `sys/event.h`
comment says the forked child PID in the internal NOTE_FORK hint is not passed
through in the actual kevent. Recursive registration would thus need another
PID snapshot and has an attach race; a child may fork/exit or fork again before
it is watched. Even perfectly tracked exits would not make a subsequent
`kill(pid)` atomic with identity validation. Kqueue cannot prove there is no
untracked descendant.

### Stable process handles and safe reuse boundary

No public macOS pidfd-like descriptor or general same-user process handle that
can safely signal an arbitrary Emulator process was found. `proc_pidinfo` and
the existing libproc birth metadata are PID-based snapshots. The installed
SDK's `libproc.h` explicitly labels its interfaces private and subject to
change; this includes `proc_signal_with_audittoken`, a tempting identity-bound
signal candidate. It is rejected as unsupported for product use. Mach task
ports are not a general unprivileged handle: obtaining another process's task
port is subject to taskgated, code-signing/entitlement and target policy, and
is unsuitable as the v1 basis for arbitrary Android Emulator binaries. APIs
requiring root, debugger/Endpoint Security entitlements, or a privileged
service are outside the approved architecture.

Authenticated Emulator console control can target the authenticated instance
for graceful shutdown after identity is established, and termination can be
observed. It does not control or prove exit of every helper/descendant. Before
authenticated identity, terminating only the direct `Child` and retaining
quarantine is fail-closed. After identity, console shutdown plus quarantine on
any unresolved process/port evidence is also fail-closed. These approaches can
support acquisition integration only if all uncertain outcomes remain
quarantined; they do not meet the ticket's complete safe-reuse requirement or
make ET-12 complete. No acceptance criteria are changed.

The experiment used only temporary `/tmp` C fixtures spawned in dedicated
groups: parent exit with a surviving child, `exec`, `setpgid` escape, `setsid`
escape, a child forking and escaping during the cleanup sequence, and an
unrelated fixture group. Direct-child, grandchild/double-fork, and exact
simultaneous fork-versus-signal cases were not separately exercised. All
fixture PIDs were cleaned up; the pre-existing Android Emulator was not
signalled. No PID/group reuse was forced; bounded natural PID churn would not
prove non-reuse, so PID churn was not used as safety evidence.

**Decision:** process group, session, supervisor and kqueue are insufficient
alone. PID/birth snapshots remain insufficient for atomic signalling. Under
the no-privilege/no-private-API constraints, no researched architecture proves
automatic retirement safely on macOS v1. Keep uncertain post-intent state
quarantined. Revisit only if a supported public process handle/containment
primitive becomes available or the product explicitly accepts permanent
quarantine instead of automatic reuse.

## Historical checkpoint and superseded investigation

The original ET-12 checkpoint and its 2026-10-04 owner/security investigation
are retained below as history. Their unresolved host-wide scope is superseded
by the same-user v1 decision above. Their evidence about cross-user trust,
identity and quiescence remains relevant to those outstanding design limits;
the investigation did not establish cross-user support.

---

## Historical checkpoint (preserved)
