# ET-4 macOS development handoff

## Scope and source

This document was written for PR #41, `ET-21: consolidate Windows preflight and reservation hardening`, while it
was a Draft. At the time, the PR source branch `integration/et21-windows-hardening-20261020` was at
`03d6a19fcc4bba05bb8cf57aaabbbdae66c4c698`.

Current status: PR #41 was merged into `release/v1.0` on 2026-11-23 at head
`0c6a0bda0ef9dbf24d73ce5df54670f8077a7cc0` as merge commit `5e9f59de63bf288c3639d3b76e302502d00e0747`. That was a
development-stage merge validated only by local macOS checks. Automatic CI, native Windows tests, and Windows runtime
acceptance are deferred to release qualification. ET-4 Phase A, RESET, and post-RESET are not qualified, and the WHPX
`hr=80070005` failure remains unresolved.

This is a development handoff, not release, Windows-host, ET-4, or runtime qualification evidence.

## Current evidence

The PR’s checked-in and historical validation covers source/static checks and synthetic/offline harness behavior,
including PowerShell parsing, Linux release-isolation verification, pair-lock contract checks, and ET-21 synthetic
CONTROL regression coverage. Historical Windows evidence included native pair-lock and observer checks, but those
results are provenance for earlier runs and are not a claim that every native check was rerun at this HEAD.

The clean disposable test-lab preparation reached an offline validation-only state. The recorded offline fixture run
passed 68/68 checks without launching an emulator. The latest preparation was bound to a fresh inactive proposal and
did not consume runtime authorization.

The known Windows host failure was WHPX partition initialization with `hr=80070005` (access denied). Its cause remains
unresolved. Phase A, RESET, and post-RESET physical acceptance have not passed. No emulator, ADB lifecycle, reservation,
AVD, snapshot, or CONTROL action is implied by this handoff.

Historical evidence remains outside Git in sanitized local test-lab locations such as
`%USERPROFILE%\.emutrim-et4-clean-testlab` and the corresponding fresh-testlab/evidence trees. SDK packages, AVD
images, snapshots, binaries, logs, authorization material, and host-specific details are intentionally not copied here.

## macOS portability

EmuTrim is a Rust 2021 package with a small dependency set (`serde` and `serde_json` in the inspected manifest) and
explicit platform modules under `src/platform/` and `src/reservation/`. macOS-specific reservation code and tests are
compiled conditionally; Windows Job/WHPX/native observer and PowerShell acceptance paths are Windows-only and must not
be treated as portable tests.

On Apple Silicon, first validate the Rust-only macOS path with Cargo. The Windows-only process, Job, WHPX, native C,
PowerShell, ADB lifecycle, emulator, and ET-4 acceptance checks still require Windows and suitable disposable test
authority. No production semantic change was made solely for macOS portability.

## Resume Windows-only acceptance later

Use a fresh, owner-authorized disposable test-lab and revalidate the exact source, runner, SDK/AVD, reservation, and
evidence bindings. Recheck WHPX and host identity before any launch. Treat process launch, guest boot, ADB readiness,
RESET, post-RESET verification, and final acceptance as separate gates. Do not reuse consumed authorization or infer
runtime success from offline fixtures, static checks, or absence of a listener.
