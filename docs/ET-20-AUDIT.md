# ET-20 Windows helper audit

## First-use handles (2026-10-04)

Initial revision: `2ecee8153c7562e0d5e7f404e3bf2d1521e7bf79`.
The previous isolated regression observed 123 handles before helper creation,
then 128 after every creation. Warming up with the helper hid first-use ownership
from the regression, so it was insufficient evidence to close the audit.

Two focused Windows Actions runs attributed the difference:

- [Lifecycle stages, cdbf13f](https://github.com/isink17/emutrim/actions/runs/37202952292).
- [Independent launches and handle types, 361559e](https://github.com/isink17/emutrim/actions/runs/37203181372).

Each mode ran in a fresh, single-test subprocess. Counts were buffered until
measurement ended; no other tests ran in that process. The second run checked
that its bounded handle scan covered the full process handle count and that
collecting handle types did not change that count. It queried types only, never
object names or runner environment values. `NtQueryObject` was diagnostic-only;
all native type-query and lifecycle instrumentation was removed afterward.

| Cold operation | Before | After first operation | After second operation | New retained types |
| --- | ---: | ---: | ---: | --- |
| Command construction / clock control | 123 | 123 | — | None |
| Rust thread sleep | 123 | 123 | — | None |
| Attribute-list initialization and destruction | 123 | 123 | — | None |
| Plain CreateProcessW of system cmd.exe | 123 | 128 | 128 | 4 EtwRegistration, 1 Key |
| std::process::Command of system cmd.exe | 123 | 128 | 128 | 4 EtwRegistration, 1 Key |
| EmuTrim PowerShell helper | 123 | 128 | 128 | 4 EtwRegistration, 1 Key |

The plain native launch had no Job Object, extended attributes, duplicated
streams, temporary output, or PowerShell. It closed the returned process and
thread handles after a bounded wait. It independently reproduced all five
retained handle types.

The helper lifecycle measured:

| Stage | First helper | Second helper |
| --- | ---: | ---: |
| Before output | 123 | 128 |
| Output files open | 125 | 130 |
| Job configured | 126 | 131 |
| NUL and three inherited duplicates open | 130 | 135 |
| Attribute list initialized and updated | 130 | 135 |
| CreateProcessW returned | 137 | 137 |
| Spawn returned; temporary streams and thread closed | 130 | 130 |
| Exit observed | 130 | 130 |
| Owned process and Job dropped | 128 | 128 |
| Output cleanup complete | 128 | 128 |

Thus the five handles originate in Windows process-creation initialization,
not EmuTrim's resource owners, Rust sleep, attribute storage, or concurrent test
activity. Four are ETW registration objects and one is a registry key. No
EmuTrim handle leak was found. The specific internal Windows component and
registry key name were not queried; the evidence establishes the API boundary
and object types, not an undocumented Windows cache implementation or a claim
of universal leak freedom.

The retained regression initializes successful process creation independently
through the stdlib, then checks **exact equality** to that baseline after the
first and each of twelve helper creations. It no longer warms up using the
implementation under test or tolerates two additional handles.

### Additional cold failure-path attribution

Expanding the exact regression to missing-executable creation found a separate
one-time increase from 128 to 144 handles. The full Windows test failed at
[f433392](https://github.com/isink17/emutrim/actions/runs/37203554381); assertions
were not relaxed. Two further diagnostic runs isolated the cause:

- [Independent failed launches, b3a7340](https://github.com/isink17/emutrim/actions/runs/37203725605).
- [Metadata-only control, f7e1cc6](https://github.com/isink17/emutrim/actions/runs/37203859612).

Both diagnostic steps passed; their full Windows suites deliberately continued
to fail the unadjusted equality check against the successful-launch baseline.
In fresh isolated processes, plain native CreateProcessW, stdlib creation, and
EmuTrim creation of the same missing executable each independently increased
128 to 144 on their first failure, then remained at 144 for all twelve failures.
The plain native failure returned null process/thread handles. The metadata-only
control (including checking that the executable did not exist) remained at 128.

Each failing-launch mode retained the same types: six EtwRegistration objects,
four Semaphores, three Events, two Files, and one Mutant (Windows mutex). This
attributes the additional resources to first failed Windows process creation,
without assuming an internal subsystem name or closing Windows-owned handles.
The diagnostic queried no object names and was removed after collection.

The regression now separately initializes the failure path through an independent
stdlib launch, then requires **exact equality** to that failure baseline for the
first and each of twelve failed EmuTrim creations, attribute-update failures,
and failed stream duplication. It also checks prelaunch expiry and execution
timeout cleanup against that baseline. No first EmuTrim operation is used to
establish either baseline, and no numeric allowance masks subsequent growth.

## Production audit and changes

- `extern "system"`, fixed-width Win32 fields, pointer-sized handles/SIZE_T,
  `repr(C)`, and pointer-aligned attribute storage match the Windows ABI.
  Existing x64 tests assert SDK structure sizes, alignment, and key offsets.
- STARTUPINFOEXW.cb is its full size; EXTENDED_STARTUPINFO_PRESENT and
  CREATE_NO_WINDOW are supplied. Command-line storage is writable UTF-16.
- The attribute-list size probe expects ERROR_INSUFFICIENT_BUFFER. Only a
  successfully initialized list is destroyed. It is never resized; referenced
  Job/handle arrays outlive its destruction, as Microsoft requires.
- A private, unnamed, non-inheritable Job sets KILL_ON_JOB_CLOSE before launch.
  JOB_LIST assigns the process atomically. No unprotected fallback or breakaway
  is used. HANDLE_LIST contains only three inheritable stream duplicates;
  bInheritHandles is TRUE. Returned thread ownership closes before spawn returns.
- RAII covers Job configuration, NUL opening, duplicate construction, attribute
  initialization/update, expired prelaunch deadlines, and CreateProcessW errors.
  Job-close errors remain explicit; successful explicit close suppresses a
  second close. Drop requests termination without claiming synchronous exit.
- Waits check the caller deadline; failure cleanup permits at most one second of
  additional observation. Exit requires a signaled process and successful exit
  code retrieval. Cleanup failure preserves the primary error kind and reports
  unconfirmed exit. The helper never terminates by a discovered PID.
- Output uses a newly created directory and create_new files. Existing output
  tests cover success, nonzero exit, timeout, and partial setup cleanup. A newly
  found unbounded directory-name collision retry now checks the caller deadline
  on every attempt. A regression checks expired output setup and expired
  prelaunch cleanup. Filesystem and process-creation syscalls still have no hard
  real-time completion guarantee.
- System executable resolution avoids PATH/current-directory lookup. Arguments
  reject embedded NUL, preserve UTF-16, apply CRT quoting, and enforce the command
  length limit. PowerShell enumeration uses ErrorActionPreference=Stop; nonzero
  exit or malformed PID output fails closed. Exact emulator.exe/-kill PID
  matching and caller identity checks remain intact.
- A new real Windows test checks a synthetic descendant's Job membership and
  observes both helper and descendant exit after RAII Job closure. The existing
  timeout test independently checks unrelated-process survival.
- CI uses locked dependency resolution and a 15-minute job limit on all three
  platforms. An existing output-cleanup success test failed once without retaining
  its underlying error at [2752204](https://github.com/isink17/emutrim/actions/runs/37204059804).
  Its assertion now prints the returned error; the next full run at
  [a6dd723](https://github.com/isink17/emutrim/actions/runs/37204276274) passed.
  Windows CI also repeats the native lifecycle tests in three fresh processes to
  check the intermittent failure under concurrent helper starts. No timing or
  safety assertion was relaxed. Repetition exposed varying cold baselines (123,
  132, 126), while successful/failing initialization still added exactly 5/16.
  Source review identified an isolation weakness: stdlib test spawning may inherit
  a concurrent native helper's temporary inheritable stream duplicates. The
  isolated regression now launches through the existing bounded native helper
  and its explicit stream allowlist, without initializing the implementation in
  the measured child. Its execution is also bounded to 15 seconds. Production
  helpers already use that allowlist; the production CLI flow does not overlap
  helper enumeration with stdlib emulator creation. No production dependencies
  or runtime architecture changed.

## Microsoft references

- [CreateProcessW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw)
- [STARTUPINFOEXW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-startupinfoexw)
- [InitializeProcThreadAttributeList](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-initializeprocthreadattributelist)
- [UpdateProcThreadAttribute: JOB_LIST, HANDLE_LIST, value lifetime](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)
- [Job limits and KILL_ON_JOB_CLOSE](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information)
- [NtQueryObject diagnostic type information](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryobject)

## Acceptance boundary

Engineering tests use disposable synthetic processes only. No Emulator, ADB,
AVD, physical device, benchmark, WHPX, host configuration, or antivirus changes.
PR #3 remains draft; no merge and no ET-20 Done transition. Beta stop acceptance
with shutdown helpers tracked remains pending. Initial diagnostic CI succeeded
on Windows, macOS, and Linux; final change validation is recorded in PR #3 and
ET-20 with the exact tested commit and CI run.
