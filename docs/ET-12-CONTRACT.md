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

## Historical checkpoint and superseded investigation

The original ET-12 checkpoint and its 2026-10-04 owner/security investigation
are retained below as history. Their unresolved host-wide scope is superseded
by the same-user v1 decision above. Their evidence about cross-user trust,
identity and quiescence remains relevant to those outstanding design limits;
the investigation did not establish cross-user support.

---

## Historical checkpoint (preserved)
