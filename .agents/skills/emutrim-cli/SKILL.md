---
name: emutrim-cli
description: Safely use the EmuTrim CLI to inspect, launch, profile, restore, or stop Android emulators. Use when an Android development task involves an installed emutrim command.
---

# EmuTrim CLI

Use the installed `emutrim` command for Android Emulator workflows. Read the relevant [CLI and safety documentation](../../../README.md) when details matter. Do not assume the SDK, ADB server, target identity, or emulator health.

## Discover and inspect

Start with:

```sh
emutrim --help
emutrim doctor
emutrim devices
```

Before changing anything, inspect relevant state with `emutrim devices`, `emutrim status <SERIAL>`, `emutrim list-avds`, or `emutrim managed status`. Stop if identity or ownership is unclear.

For an isolated disposable environment, use `emutrim managed setup`, then `emutrim list-avds --managed`. Setup must not auto-accept Android licenses. Launch with `emutrim start <AVD> --managed`; use the exact serial printed by that command for subsequent operations.

## Target and profile safety

- Never guess a serial such as `emulator-5554`, substitute another connected transport, or act on a physical device. A free port does not prove emulator identity or ownership.
- Normal `start` verifies the selected emulator and completed guest boot before applying the reversible profile. Use `--no-slim` to launch and verify without guest profile changes.
- `slim` and `restore` may operate only on a verified emulator target. Do not bypass identity, boot, or saved-state checks.
- Stop with `emutrim stop <SERIAL>`. An AVD name is acceptable only when it resolves unambiguously. A successful stop does not prove a quarantined reservation is safe to reuse.

## Explicit confirmation for destructive actions

`reset`, `clear`, and `managed clean` can remove guest data or managed assets. Inspect their default preview first. Run them only when the user explicitly requested that specific destructive action, and never add `--yes` autonomously. Do not accept licenses or weaken an EmuTrim safety refusal to complete a workflow.
