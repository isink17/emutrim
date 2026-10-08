# ET-21 Windows packaged acceptance harness

`tools/et21-windows-packaged-acceptance.ps1` has three mutually exclusive modes:

- `-ValidatePackage` checks the ZIP sidecar, exact four-entry archive layout, safe paths, extracted executable hash, `--version`, `--help`, and managed-root behavior. The extracted executable must be outside the development checkout.
- `-PreflightOnly` takes an explicit `-PreflightExecutable` and `-ExpectedPreflightExecutableSha256`, then reads the current token SID, Known Folder LocalAppData, managed AVD and SDK inventory, production reservation inventory, ADB target inventory, process list, listener ports, and WHPX acceleration status. This is separate from package validation because the 0.7.0 package predates the read-only `devices --json` interface. Reservation inspection runs through the production observer; it never substitutes `LOCALAPPDATA` or edits reservation files. Unknown page size or ownership remains unresolved and blocks runtime readiness. Example after the requested locked release build: `-PreflightExecutable target\release\emutrim.exe -ExpectedPreflightExecutableSha256 <Get-FileHash SHA256>`.
- `-RunAcceptance` requires an approved runtime plan and an authorization file naming an approval ID, exact baseline, exact scenario list, and launch count. Runtime execution is intentionally disabled in this implementation wave because no Emulator launch has been authorized.

The v0.7.0 Windows ZIP is a development fixture, not a v1.0 release candidate. The expected executable digest is `7aba794c955609b487998cf7a46d4d746ad526f5196a2061fd2ad1e504313056`; the release sidecar authenticates the archive.

Scenario definitions are in [et21-scenarios.json](et21-scenarios.json). All scenario timeouts and launch counts are explicit. Missing snapshot-save or restore proof is unresolved, not a pass. The ET-19 safe failure injection is unresolved pending current Plane authority. ET-20 helper observation fields reuse the ET-22 native PID/creation-time/Job identity evidence boundary; Beta-specific runtime proof remains open.

Run synthetic checks without an Emulator:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File tests\et21-windows-packaged-acceptance.tests.ps1
```

Package and preflight invocations write unique attempt directories with JSON, Markdown, logs, and a SHA256 manifest. They do not overwrite prior evidence. The current 0.7.0 fixture is not an ET-21 runtime candidate; the lack of a v1.0 release candidate blocks packaged runtime acceptance.
