# Disposable emulator test lab

Development-created disposable Android Emulator assets belong under one
EmuTrim home. Set `EMUTRIM_RUNTIME_ROOT` to a persistent shared root when
multiple worktrees must use the same managed environment; otherwise
`scripts/dev-env.sh` uses the ignored worktree directory `.emutrim-dev/`
(see [DEVELOPMENT.md](DEVELOPMENT.md)):

```sh
export EMUTRIM_RUNTIME_ROOT=/path/to/emutrim-runtime
export EMUTRIM_EVIDENCE_ROOT=/path/to/emutrim-evidence
source scripts/dev-env.sh
```

Both values must be absolute. This development-only activation layer is separate from the Rust inventory evidence root. It does not alter production defaults, reservation authority, or inventory discovery.

The managed payload uses `managed/sdk`, `managed/avd`, `managed/tmp`, and the
authoritative `managed/manifest.json` created by managed setup. Integration
logs belong in the worktree's `.emutrim-dev/logs`; persistent evidence belongs in
`EMUTRIM_EVIDENCE_ROOT`. Do not create a manifest by hand,
move or remove Android Studio AVDs, or store reservation/quarantine authority
under this disposable root. Unit-test fixtures remain temporary test data and
do not belong in the test lab.

Managed setup owns a new shared root. Do not copy an old managed tree, rewrite
absolute AVD paths, or migrate reservation records. Fresh provisioning creates
new AVD identities while the OS-account reservation namespace preserves old
retired and quarantined records.

`emutrim devices` reports connected ADB transports separately from installed
AVDs: either set may contain items absent from the other. Its read-only test
inventory lists evidence paths and filesystem metadata without reading file
contents. Symlinks, special objects, inaccessible paths, and traversal/size
limits retain a blocker. Cleanup labels are assessments only. `Unknown` never
authorizes cleanup. Setup completeness is reported separately from whether an
existing authoritative cleanup operation can safely remove the managed tree.

Cleanup previews follow the existing operations: an owned AVD definition and
mutable directory are assessed through `managed clear`; SDK, manifest, and
managed runtime assets inherit the single `managed clean` whole-tree plan.
The managed root and AVD/evidence containers are structural and marked not
applicable. Evidence files are inventoried only and are not cleanup eligible.
