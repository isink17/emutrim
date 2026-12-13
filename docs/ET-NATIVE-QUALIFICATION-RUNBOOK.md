# Native qualification runbook for v1.0

Status: **plan only; execution not authorized by this work item**.

## Approved scope

Use one explicitly approved Windows host for ET-21, ET-22, ET-12 Windows
lifecycle, and ET-13 Windows concurrency. Use an approved Apple Silicon macOS
host for ET-12 quarantine-only launch integration and ET-13 same-user
acquisition. Do not use the canonical checkout or existing user AVDs.

Before any launch, record the exact host, OS/build, SDK root, Emulator
executable path, executable version/build, and SHA256. Record the disposable
AVD name/path, system image identity, managed-home root, reservation namespace,
and owner authorization. Refuse the run if any identity, path, authority, or
cleanup owner is ambiguous.

## Required preflight

- Clean isolated checkout at the exact intended integration SHA.
- Exact packaged executable and native observer hashes recorded.
- Disposable AVD identity and writable data/config roots verified.
- Required reservation namespace authority and empty/known initial state
  verified without mutating unrelated state.
- No existing target process, descendant, exact console/ADB pair, or
  reservation collision.
- Approved launch count, simultaneous-instance count, timeouts, and stop
  conditions recorded before the first launch.

## ET-21 / ET-22 Windows proof

Use the repository's existing ET-21 packaged acceptance script and ET-22
runtime acceptance script with their documented flags after preflight. Do not
invent alternate commands. The run must capture package/version/source SHA,
executable identity and creation time, durable reservation records, Windows
Job identity/membership, descendants, console/ADB identity, quiescence, exit,
and cleanup evidence. Test only the authorized disposable AVD and reservation
pairs.

PASS requires every requested identity, Job, persistence, lifecycle,
quiescence, cleanup, and unrelated-process-preservation gate. A missing native
observation is INCONCLUSIVE, not PASS. Any failed ownership, unexpected
descendant, ambiguous PID reuse, incomplete cleanup, or unrelated-process
impact is an immediate FAIL/STOP with no retry.

## ET-12 macOS proof

Use the existing integrated launch path on a disposable Apple Silicon AVD.
Prove same-user namespace binding, distinct pair allocation, authenticated
instance identity, durable intent-before-spawn, and quarantine after every
uncertain lifecycle outcome. Do not reclaim based on PID absence, free sockets,
age, timestamps, or missing locks. Exhaustion must refuse safely.

PASS does not include automatic reuse of uncertain macOS reservations.

## ET-13 concurrency proof

Use barriers or explicit helper handshakes, never timing sleeps, to coordinate
at least two cooperating EmuTrim processes. Prove same-pair exclusion,
different-pair allocation, durable state before spawn, crash-to-quarantine,
malformed-state refusal, exhaustion, and preservation of unrelated processes.
Exercise managed and external launch paths through the same namespace policy.
Do not claim this synthetic proof establishes native Emulator or QEMU safety;
that requires the native identity and cleanup observations above.

## Evidence and rollback

Persist raw stdout/stderr, structured records, hashes, process creation-time
identity, Job/descendant observations, reservation snapshots, and cleanup
receipts in a new run directory. Never overwrite prior evidence. On failure,
stop immediately, preserve the run directory, and clean only positively owned
disposable processes/assets using the approved mechanism. If ownership or
cleanup cannot be proven, stop and report INCONCLUSIVE; do not terminate or
reuse anything ambiguous.
