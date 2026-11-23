# Disposable emulator test lab

Development-created disposable Android Emulator assets belong under one
EmuTrim home. For local development, `scripts/dev-env.sh` sets it to the
ignored worktree directory `.emutrim-dev/` (see [DEVELOPMENT.md](DEVELOPMENT.md)):

```sh
source scripts/dev-env.sh   # EMUTRIM_HOME=<worktree>/.emutrim-dev
```

The managed payload uses `managed/sdk`, `managed/avd`, `managed/tmp`, and the
authoritative `managed/manifest.json` created by managed setup. Integration
logs and evidence belong in `evidence/` at this root. Do not create a manifest by hand,
move or remove Android Studio AVDs, or store reservation/quarantine authority
under this disposable root. Unit-test fixtures remain temporary test data and
do not belong in the test lab.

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
