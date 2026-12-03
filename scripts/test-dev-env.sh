#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
source_script="$script_dir/dev-env.sh"
case_root=$(mktemp -d "${TMPDIR:-/tmp}/emutrim-dev-env.XXXXXX")
trap 'rm -rf "$case_root"' EXIT

assert_eq() {
    if [ "$1" != "$2" ]; then
        printf 'assertion failed: expected <%s>, got <%s>\n' "$1" "$2" >&2
        exit 1
    fi
}

make_worktree() {
    local root="$1"
    git init -q "$root"
    mkdir -p "$root/scripts"
    cp "$source_script" "$root/scripts/dev-env.sh"
}

one="$case_root/one with spaces"
two="$case_root/two with spaces"
make_worktree "$one"
make_worktree "$two"
one_root=$(git -C "$one" rev-parse --show-toplevel)
two_root=$(git -C "$two" rev-parse --show-toplevel)

isolated=$(bash -c 'unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; printf "%s\n%s\n%s\n" "$EMUTRIM_HOME" "$EMUTRIM_DEV_ROOT" "$CARGO_TARGET_DIR"' bash "$one/scripts/dev-env.sh")
isolated_home=$(printf '%s\n' "$isolated" | sed -n '1p')
isolated_dev=$(printf '%s\n' "$isolated" | sed -n '2p')
isolated_build=$(printf '%s\n' "$isolated" | sed -n '3p')
assert_eq "$isolated_home" "$one_root/.emutrim-dev"
assert_eq "$isolated_dev" "$one_root/.emutrim-dev"
assert_eq "$isolated_build" "$one_root/.emutrim-dev/build"

shared="$case_root/shared runtime"
shared_result=$(EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_HOME EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; printf "%s\n%s\n" "$EMUTRIM_HOME" "$TMPDIR"' bash "$one/scripts/dev-env.sh")
shared_home=$(printf '%s\n' "$shared_result" | sed -n '1p')
shared_tmp=$(printf '%s\n' "$shared_result" | sed -n '2p')
assert_eq "$shared_home" "$shared"
assert_eq "$shared_tmp" "$one_root/.emutrim-dev/tmp/"

both=$(EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_HOME EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; first="$EMUTRIM_HOME|$EMUTRIM_DEV_ROOT|$TMPDIR"; source "$2"; printf "%s\n%s\n" "$first" "$EMUTRIM_HOME|$EMUTRIM_DEV_ROOT|$TMPDIR"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
first=$(printf '%s\n' "$both" | sed -n '1p')
second=$(printf '%s\n' "$both" | sed -n '2p')
assert_eq "$first" "$shared|$one_root/.emutrim-dev|$one_root/.emutrim-dev/tmp/"
assert_eq "$second" "$shared|$two_root/.emutrim-dev|$two_root/.emutrim-dev/tmp/"

explicit="$case_root/explicit home"
explicit_result=$(EMUTRIM_HOME="$explicit" EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; printf "%s\n" "$EMUTRIM_HOME"' bash "$one/scripts/dev-env.sh")
assert_eq "$explicit_result" "$explicit"

explicit_repeat=$(EMUTRIM_HOME="$explicit" EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_DEV_ENV_GENERATED_HOME EMUTRIM_DEV_ENV_EXPLICIT_HOME; source "$1"; source "$2"; printf "%s\n" "$EMUTRIM_HOME"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
assert_eq "$explicit_repeat" "$explicit"

switched=$(EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_HOME EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; unset EMUTRIM_RUNTIME_ROOT; source "$2"; printf "%s\n" "$EMUTRIM_HOME"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
assert_eq "$switched" "$two_root/.emutrim-dev"

blocked="$case_root/evidence-is-a-file"
: > "$blocked"
if EMUTRIM_EVIDENCE_ROOT="$blocked" bash -c 'unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"' bash "$one/scripts/dev-env.sh" 2>/dev/null; then
    printf '%s\n' 'assertion failed: invalid evidence root unexpectedly succeeded' >&2
    exit 1
fi

printf '%s\n' 'dev-env precedence tests passed'
