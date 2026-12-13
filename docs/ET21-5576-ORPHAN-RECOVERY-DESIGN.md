# ET-21 5576 orphan recovery design

The `5576/5577` record remains `VERIFIED_ACTIVE` and is not treated as
`RETIRED` or `SAFE_ABORT`. Normal authenticated stop cannot retire it because
the retirement authority requires the recorded Windows Job, exact process
identity, Job membership, and authenticated console ownership to be live.

Manual JSON replacement is unsafe: it can bypass the registered FileID,
namespace manifest, record digest, concurrent owner, and crash consistency
checks. It can also make a reused PID or port appear to belong to the old
owner.

A future recovery transaction must be explicitly owner-approved and bind the
exact record path/port, current record SHA-256, registered FileID, manifest,
SID/Known Folder, AVD identity, recorded Job generation, PID and creation
ticks. It must acquire the pair lock exclusively, revalidate every binding,
prove repeated quiescence (no exact Job, no exact process including PID reuse,
no Emulator/QEMU conflict, no selected listeners, and no ambiguous owner),
then write through a crash-safe journal or transactional replacement with
flush/read-back verification and audit evidence. The original FileID must be
preserved or the namespace must reject the transaction.

Fault injection must cover interrupted journal/write/replace/read-back,
changed manifest or FileID, lock contention, Job observation failure, listener
occupation, PID reuse, competing recovery, and preservation of all unrelated
records. The operation must fail closed and never erase Job history merely to
make the pair reusable.

Actual mutation requires a fresh owner decision naming the exact current
record digest and recovery operation. No production recovery is authorized by
this design.
