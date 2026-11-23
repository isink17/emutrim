#!/usr/bin/env bash
# EmuTrim local development environment. Never starts ADB or an emulator and never deletes anything.
#
#   source scripts/dev-env.sh          export into the current bash/zsh shell
#   scripts/dev-env.sh <command> ...   run one command in the development environment
#   scripts/dev-env.sh [--status]      print artifact paths and disk usage

if [ -n "${ZSH_VERSION:-}" ]; then
    case "$ZSH_EVAL_CONTEXT" in *:file*) _emutrim_sourced=1 ;; *) _emutrim_sourced=0 ;; esac
    _emutrim_script="$0"
elif [ "${BASH_SOURCE[0]}" != "$0" ]; then
    _emutrim_sourced=1
    _emutrim_script="${BASH_SOURCE[0]}"
else
    _emutrim_sourced=0
    _emutrim_script="$0"
fi

if ! _emutrim_root="$(git -C "$(dirname "$_emutrim_script")" rev-parse --show-toplevel)"; then
    echo "dev-env: cannot locate the EmuTrim worktree" >&2
    [ "$_emutrim_sourced" = 1 ] && return 1
    exit 1
fi

export EMUTRIM_DEV_ROOT="$_emutrim_root/.emutrim-dev"
export EMUTRIM_HOME="$EMUTRIM_DEV_ROOT"
export CARGO_TARGET_DIR="$EMUTRIM_DEV_ROOT/build"
export TMPDIR="$EMUTRIM_DEV_ROOT/tmp/"
mkdir -p "$EMUTRIM_DEV_ROOT/evidence" "$EMUTRIM_DEV_ROOT/logs" "$CARGO_TARGET_DIR" "$TMPDIR"

if [ "$_emutrim_sourced" = 1 ]; then
    unset _emutrim_sourced _emutrim_script _emutrim_root
elif [ $# -eq 0 ] || [ "$1" = "--status" ]; then
    printf '%s\n' "EMUTRIM_DEV_ROOT=$EMUTRIM_DEV_ROOT" "EMUTRIM_HOME=$EMUTRIM_HOME" \
        "CARGO_TARGET_DIR=$CARGO_TARGET_DIR" "TMPDIR=$TMPDIR"
    du -sh "$EMUTRIM_DEV_ROOT"/* 2>/dev/null
else
    exec "$@"
fi
