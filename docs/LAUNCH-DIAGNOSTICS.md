# Managed launch diagnostics

Managed launch attempts are stored under `<EMUTRIM_HOME>/logs/<AVD-ID>/`. The AVD ID is a bytewise hex encoding, so distinct valid AVD names cannot alias. `emutrim logs <AVD>` prints the latest recognized attempt directory. Metadata is atomically replaced; logs and metadata use private permissions on Unix and inherit the managed root's ACL on Windows. Symlinks, reparse points, and unrecognized files are not followed or removed.

Completed attempts are retained up to eight per AVD and 128 MiB total. A live emulator's output files are excluded from pruning and have no byte limit; they can grow until that process exits. On hosts without a process start identity, retention falls back to PID liveness and keeps logs when liveness is uncertain; PID reuse can defer pruning. Retention runs on later launch attempts. The CLI does not run a background logger.

Raw emulator output remains local and may contain paths or device diagnostics. Review ZIP exports must redact local paths, ADB keys, credentials, and unrelated personal data before sharing.
