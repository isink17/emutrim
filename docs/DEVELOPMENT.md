# Local development

Daily development runs on the local host. On Apple Silicon macOS the local checks below are the everyday quality gate. CI and cross-platform release qualification are separate; see [TESTING.md](TESTING.md).

## Development environment

`scripts/dev-env.sh` keeps build, temporary, and per-worktree logs in one ignored directory, `.emutrim-dev/`, at the root of the current worktree. Managed runtime state can instead be shared explicitly. It only sets environment variables for the invoking shell or command. It does not edit shell startup files, start ADB or an emulator, or delete anything.

Resolution precedence: explicit `EMUTRIM_HOME`, then explicit `EMUTRIM_RUNTIME_ROOT`, then the current worktree `.emutrim-dev`. Shared paths must be absolute. Existing paths must be readable directories; missing paths are created. Validation and canonicalization happen before exports, so a failed source preserves the caller's exported state. Only the effective runtime selection is validated; an invalid lower-priority runtime override is ignored when explicit `EMUTRIM_HOME` wins. The script tracks generated home and evidence values separately, so repeated sourcing across worktrees and mode changes replaces only generated values. Same-value explicit assignment is inherently ambiguous after a prior generated value; use `EMUTRIM_DEV_ENV_EXPLICIT_HOME=1` or `EMUTRIM_DEV_ENV_EXPLICIT_EVIDENCE=1`, or unset the variable before switching modes.

Shared local configuration:

```sh
export EMUTRIM_RUNTIME_ROOT=/path/to/emutrim-runtime
export EMUTRIM_EVIDENCE_ROOT=/path/to/emutrim-evidence
source scripts/dev-env.sh
```

Developer activation is owner-local only: set `EMUTRIM_RUNTIME_ROOT` and `EMUTRIM_EVIDENCE_ROOT` to the owner's persistent runtime and evidence directories in an untracked shell command or local file. Do not hardcode personal paths in tracked files or edit global shell configuration. `EMUTRIM_EVIDENCE_ROOT` is the developer/acceptance evidence sink; it does not replace the Rust `devices` inventory's existing evidence discovery and reporting semantics.

Do not commit owner-specific paths. Use equivalent paths on other hosts. `EMUTRIM_DEV_ROOT`, `CARGO_TARGET_DIR`, and `TMPDIR` remain worktree-local even when `EMUTRIM_HOME` is shared. Persistent acceptance evidence belongs in `EMUTRIM_EVIDENCE_ROOT`, never only in `/tmp` or a disposable worktree.

```sh
scripts/dev-env.sh                    # print paths and disk usage
scripts/dev-env.sh cargo test         # run one command in the environment
source scripts/dev-env.sh             # bash/zsh: export into the current shell
```

| Path | Variable | Contents |
| --- | --- | --- |
| `.emutrim-dev/` | `EMUTRIM_DEV_ROOT` | Per-worktree build/temp/log root |
| `EMUTRIM_HOME/managed/` | `EMUTRIM_HOME` | Shared or isolated managed SDK, AVDs, emulator home, manifest. Created only by `emutrim managed setup` |
| `EMUTRIM_EVIDENCE_ROOT/` | `EMUTRIM_EVIDENCE_ROOT` | Persistent evidence independent of worktrees |
| `.emutrim-dev/build/` | `CARGO_TARGET_DIR` | Cargo build output |
| `.emutrim-dev/tmp/` | `TMPDIR` | Temporary files from cargo, rustc and tests |
| `.emutrim-dev/logs/` | | Command transcripts you choose to keep |

The variables are scoped to that shell or command. They do not change the production default (`~/.emutrim`) unless explicitly configured.

The script deliberately leaves `ANDROID_HOME`, `ANDROID_SDK_ROOT`, `ANDROID_AVD_HOME` and `ANDROID_USER_HOME` unset:

- Managed mode already passes isolated values for these to its child processes, all under `managed/`.
- Setting them in the shell would point unmanaged commands and Android Studio tooling at a different SDK.
- `ANDROID_USER_HOME` also relocates the ADB keys.

### Writes outside `.emutrim-dev/`

| Writer | Location | Why |
| --- | --- | --- |
| Reservations (runtime `start`/`stop`) | `~/.emutrim-reservations-v1/` (macOS), `%LOCALAPPDATA%\EmuTrim\reservations-v1` (Windows) | Trust anchor resolved from the OS account, not the environment |
| Console auth token (read) | `~/.emulator_console_auth_token` | Owned by the Android Emulator |
| `tune-avd` without `--managed` | the user AVD's `config.ini` and `config.ini.emutrim.bak` | Edits the selected external AVD on purpose |
| Unmanaged emulator launches | Emulator defaults (`~/.android`, …) | No overrides are passed |
| CodeGraph | `.codegraph/` in the worktree, plus `~/Library/Caches/codegraph` and `~/Library/Application Support/codegraph` | The shared MCP server reads the repository-local index. Moving it would split the CLI and MCP views |
| Cargo registry | `~/.cargo/registry` | Shared dependency cache. Not redirected |
| Plain `cargo` without the script | `./target/` | Ignored. Safe to remove by hand when it is no longer needed |

## Checks

```sh
D=scripts/dev-env.sh
$D cargo fmt --check
$D cargo test
$D cargo clippy --all-targets --all-features -- -D warnings
$D cargo build --release
git diff --check
# Optional, for cfg(windows) changes: type-checks Windows code; runs nothing
$D cargo clippy --target x86_64-pc-windows-msvc --all-targets --all-features -- -D warnings
```

- Targeted test while iterating: `$D cargo test reservation_acquisition::`.
- Release binary: `.emutrim-dev/build/release/emutrim`.
- Running the dev binary with `EMUTRIM_HOME=.emutrim-dev` keeps managed assets in the dev root. Commands that start an emulator or ADB server still affect the host; see `.agents/skills/emutrim-lifecycle-safety/SKILL.md`.

## Disk usage and manual cleanup

There is no automatic cleanup.

- Review usage with:

  ```sh
  scripts/dev-env.sh --status
  du -sh .emutrim-dev/*/ .codegraph target 2>/dev/null
  ```

- `build/` and `tmp/` can be removed by hand.
- Use `emutrim managed status` and the `emutrim managed clean` preview (no `--yes`) before removing managed assets.
- Never remove `evidence/` without reviewing it first.

## Agent tooling

Reusable tools stay global. The repository holds only EmuTrim-specific instructions.

| Tool | Role here |
| --- | --- |
| CodeGraph (`codegraph-v2`, MCP `codegraph`) | Symbol, caller, callee and impact lookup. `codegraph-v2 index .` then `update_graph .`. `.codegraphignore` excludes build output |
| RTK | Condensed command output through the global hook. Re-run raw when an exit code, warning or failure needs full fidelity |
| Caveman | Short agent prose. Never shortens failures, test counts, SHAs or blockers |
| Ponytail | Smallest correct change. Never removes tests or ownership checks |

Project instructions: [AGENTS.md](../AGENTS.md) and `.agents/skills/`. `CLAUDE.md` imports `AGENTS.md` for Claude Code.
