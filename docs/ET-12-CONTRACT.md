# ET-12 reservation and ownership contract

Status: **open and incomplete**. The v2 branch adds an isolated macOS/APFS
same-user reservation acquisition foundation. It is not wired into production
launch, and it does not establish lifecycle/quiescence acceptance or Windows
runtime acceptance.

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
unsupported storage, and refuses incomplete or malformed initialization. Each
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

## Remaining lifecycle blocker

ET-12 remains incomplete. On macOS, PID/process birth evidence does not make
identity validation and later signalling atomic. Complete descendant quiescence
has not been proven. Therefore safe automatic retirement is unproven, and safe
automatic reuse after uncertain post-intent state is also unproven. Any
uncertain post-intent state remains quarantined; no age-, PID- or port-based
clearance is permitted.

**Reservation acquisition is not wired into production launch.** There is no
process-signalling integration, automatic retirement or automatic reuse in
this foundation. Existing launch behavior is unchanged.

ET-22 owns native Windows reservation/runtime qualification. Windows
compilation or unrelated Windows CI does not satisfy that acceptance criterion.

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
