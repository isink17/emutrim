# EmuTrim npm package (pre-release scaffolding)

This directory is not yet published. The package bundles the Windows x86_64 and Apple Silicon macOS arm64 release binaries, so installation makes no postinstall or runtime network requests. Its committed vendor binaries support local smoke tests only; the release workflow replaces them with binaries extracted from the same run's verified native release archives before packing.

The canonical `.github/workflows/release.yml` workflow builds the native archives, verifies or creates the GitHub release, and only then assembles and optionally publishes npm. It verifies SHA-256 sidecars, exact archive contents, and tag/Cargo/npm version equality. npm publishing is disabled unless `NPM_PUBLISH_ENABLED=true`. Configure npm trusted publishing for `isink17/emutrim` and the `release.yml` workflow; GitHub OIDC and npm provenance are used without a long-lived npm token.

Only Windows x86_64 and Apple Silicon macOS arm64 are supported. For installation and platform qualifications, see the [EmuTrim repository](https://github.com/isink17/emutrim).
