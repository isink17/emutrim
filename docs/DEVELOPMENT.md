# Local development

Daily development runs on the local host. On Apple Silicon macOS the local checks below are the everyday quality gate. CI and cross-platform release qualification are separate; see [TESTING.md](TESTING.md).

## Development environment

`scripts/dev-env.sh` keeps generated files in one ignored directory, `.emutrim-dev/`, at the root of the current worktree. It only sets environment variables for the invoking shell or command. It does not edit shell startup files, start ADB or an emulator, or delete anything.

```sh
scripts/dev-env.sh                    # print paths and disk usage
scripts/dev-env.sh cargo test         # run one command in the environment
source scripts/dev-env.sh             # bash/zsh: export into the current shell
```

| Path | Variable | Contents |
| --- | --- | --- |
| `.emutrim-dev/` | `EMUTRIM_HOME`, `EMUTRIM_DEV_ROOT` | EmuTrim test-lab root |
| `.emutrim-dev/managed/` | via `EMUTRIM_HOME` | Managed SDK, AVDs, emulator home, manifest. Created only by `emutrim managed setup` |
| `.emutrim-dev/evidence/` | via `EMUTRIM_HOME` | Test evidence, listed by `emutrim devices` and never cleanup-eligible |
| `.emutrim-dev/build/` | `CARGO_TARGET_DIR` | Cargo build output |
| `.emutrim-dev/tmp/` | `TMPDIR` | Temporary files from cargo, rustc and tests |
| `.emutrim-dev/logs/` | | Command transcripts you choose to keep |

The variables are scoped to that shell or command. They do not change the production default (`~/.emutrim`).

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
| Unit tests in `managed/setup.rs` | Transient directories directly under `$HOME`, for example `~/.emutrim-emulator-home-<pid>` or `~/Test User EmuTrim-<pid>-<n>` | Tests need a path under the real home. They are removed on success but left behind if a test panics |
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
