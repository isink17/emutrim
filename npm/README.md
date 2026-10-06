# EmuTrim npm package (pre-release scaffolding)

This directory is not yet published. The package bundles the Windows x86_64 and Apple Silicon macOS arm64 release binaries, so installation makes no postinstall or runtime network requests. Its unpacked size is about 2.3 MB.

The bundled binaries must match the package version. Before an EmuTrim release, verify both binary archives against their published SHA-256 files, replace `vendor/emutrim` and `vendor/emutrim.exe`, update the npm version to match `Cargo.toml`, and run `npm test` and `npm pack --dry-run`. CI checks the package on Windows x64, macOS arm64, and Linux; Linux runs only the unsupported-platform error path and does not indicate EmuTrim runtime support.

Only Windows x86_64 and Apple Silicon macOS arm64 are supported. For installation and platform qualifications, see the [EmuTrim repository](https://github.com/isink17/emutrim).

Publishing is disabled by default. After the owner configures npm trusted publishing for `isink17/emutrim` and this workflow filename, the repository variable `NPM_PUBLISH_ENABLED=true` enables tag publication. The existing Rust release workflow must succeed for the same tag before enabling publication; GitHub Actions does not express a dependency across separately triggered tag workflows.
