# ET-21 Windows packaged acceptance harness

`tools/et21-windows-packaged-acceptance.ps1` has three mutually exclusive modes:

- `-ValidatePackage` checks the ZIP sidecar, exact development-package archive layout, safe paths, extracted executable hash, `--version`, `--help`, `devices --json`, managed-root behavior, and required CLI options. The extracted executable must be outside the development checkout.
- `-PreflightOnly` takes an explicit `-PreflightExecutable` and `-ExpectedPreflightExecutableSha256`, then reads the current token SID, Known Folder LocalAppData, managed AVD and SDK inventory, production reservation inventory, ADB target inventory, process list, listener ports, and WHPX acceleration status. This is separate from package validation because the 0.7.0 package predates the read-only `devices --json` interface. Reservation inspection runs through the production observer; it never substitutes `LOCALAPPDATA` or edits reservation files. Unknown page size or ownership remains unresolved and blocks runtime readiness. Example after the requested locked release build: `-PreflightExecutable target\release\emutrim.exe -ExpectedPreflightExecutableSha256 <Get-FileHash SHA256>`.
- `-RunAcceptance` requires an approved runtime plan and authorization file naming the owner approval, exact allowlisted baseline, exact source SHA, exact scenario, and one-launch budget. The owner-approved 37.2.12.0 build 16428233 candidate is limited to one provisional `ET4_CONTROL_START_STOP` attempt on the 5574/5575 pair. The allowlist pins version, build, executable SHA256, executable path, and managed SDK path; a supplied hash cannot add another baseline.

The attempt artifact is classified `PROVISIONAL_DEVELOPMENT_PACKAGE`, version remains `0.7.0`, and its fifth `source-sha.txt` entry binds it to the committed source. This development-acceptance package is distinct from the eventual four-file public release ZIP; public release packaging remains unchanged. No official v1.0 baseline has been selected. The old v0.7.0 fixture digest `7aba794c955609b487998cf7a46d4d746ad526f5196a2061fd2ad1e504313056` does not establish current-source package identity.

Scenario definitions are in [et21-scenarios.json](et21-scenarios.json). The 37.2.11.0 record retains its historical provisional testing decision; the newly approved 37.2.12.0 identity is a one-attempt test candidate only. Neither selection is an official release baseline. All scenario timeouts and launch counts are explicit. Missing snapshot-save or restore proof is unresolved, not a pass. The ET-19 safe failure injection is unresolved pending current Plane authority. ET-20 helper observation fields reuse the ET-22 native PID/creation-time/Job identity evidence boundary; Beta-specific runtime proof remains open.

Run synthetic checks without an Emulator:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File tests\et21-windows-packaged-acceptance.tests.ps1
```

Package and preflight invocations write unique attempt directories with JSON, Markdown, logs, and a SHA256 manifest. They do not overwrite prior evidence. The current 0.7.0 fixture is not an ET-21 runtime candidate; the lack of a v1.0 release candidate blocks packaged runtime acceptance.
