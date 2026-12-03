#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
source_script="$script_dir/dev-env.sh"
# Harness must not let caller configuration become fixture configuration.
unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_EVIDENCE_ROOT \
    EMUTRIM_DEV_ROOT EMUTRIM_DEV_ENV_GENERATED_HOME EMUTRIM_DEV_ENV_EXPLICIT_HOME \
    EMUTRIM_DEV_ENV_GENERATED_EVIDENCE EMUTRIM_DEV_ENV_EXPLICIT_EVIDENCE \
    CARGO_TARGET_DIR TMPDIR

case_root=$(mktemp -d /tmp/emutrim-dev-env.XXXXXX)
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

make_linked_worktree() {
    local root="$1" linked="$2"
    git init -q "$root"
    mkdir -p "$root/scripts"
    cp "$source_script" "$root/scripts/dev-env.sh"
    git -C "$root" add scripts/dev-env.sh
    git -C "$root" -c user.name=test -c user.email=test@example.invalid commit -qm init
    git -C "$root" worktree add -q -b linked "$linked"
}

one="$case_root/one with spaces"
two="$case_root/two with spaces"
make_worktree "$one"
make_worktree "$two"
one_root=$(git -C "$one" rev-parse --show-toplevel)
two_root=$(git -C "$two" rev-parse --show-toplevel)
shared_root=$(mkdir -p "$case_root/shared runtime" && cd -P "$case_root/shared runtime" && pwd)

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
assert_eq "$shared_home" "$shared_root"
assert_eq "$shared_tmp" "$one_root/.emutrim-dev/tmp/"

both=$(EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_HOME EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; first="$EMUTRIM_HOME|$EMUTRIM_DEV_ROOT|$TMPDIR"; source "$2"; printf "%s\n%s\n" "$first" "$EMUTRIM_HOME|$EMUTRIM_DEV_ROOT|$TMPDIR"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
first=$(printf '%s\n' "$both" | sed -n '1p')
second=$(printf '%s\n' "$both" | sed -n '2p')
assert_eq "$first" "$shared_root|$one_root/.emutrim-dev|$one_root/.emutrim-dev/tmp/"
assert_eq "$second" "$shared_root|$two_root/.emutrim-dev|$two_root/.emutrim-dev/tmp/"

linked_base="$case_root/linked base"
linked="$case_root/linked checkout"
linked_evidence="$case_root/linked evidence"
linked_evidence_root=$(mkdir -p "$linked_evidence" && cd -P "$linked_evidence" && pwd)
make_linked_worktree "$linked_base" "$linked"
linked_base_root=$(git -C "$linked_base" rev-parse --show-toplevel)
linked_root=$(git -C "$linked" rev-parse --show-toplevel)
linked_result=$(EMUTRIM_RUNTIME_ROOT="$shared" EMUTRIM_EVIDENCE_ROOT="$linked_evidence" bash -c 'unset EMUTRIM_HOME EMUTRIM_DEV_ENV_GENERATED_HOME EMUTRIM_DEV_ENV_GENERATED_EVIDENCE EMUTRIM_DEV_ENV_EXPLICIT_EVIDENCE; source "$1"; first="$EMUTRIM_HOME|$EMUTRIM_EVIDENCE_ROOT|$EMUTRIM_DEV_ROOT"; source "$2"; printf "%s\n%s\n" "$first" "$EMUTRIM_HOME|$EMUTRIM_EVIDENCE_ROOT|$EMUTRIM_DEV_ROOT"' bash "$linked_base/scripts/dev-env.sh" "$linked/scripts/dev-env.sh")
assert_eq "$(printf '%s\n' "$linked_result" | sed -n '1p')" "$shared_root|$linked_evidence_root|$linked_base_root/.emutrim-dev"
assert_eq "$(printf '%s\n' "$linked_result" | sed -n '2p')" "$shared_root|$linked_evidence_root|$linked_root/.emutrim-dev"

explicit="$case_root/explicit home"
explicit_result=$(EMUTRIM_HOME="$explicit" EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; printf "%s\n" "$EMUTRIM_HOME"' bash "$one/scripts/dev-env.sh")
case "$explicit_result" in
    */explicit\ home) ;;
    *) printf 'assertion failed: explicit home was not absolute: <%s>\n' "$explicit_result" >&2; exit 1 ;;
esac

explicit_repeat=$(EMUTRIM_HOME="$explicit" EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_DEV_ENV_GENERATED_HOME EMUTRIM_DEV_ENV_EXPLICIT_HOME; source "$1"; source "$2"; printf "%s\n" "$EMUTRIM_HOME"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
case "$explicit_repeat" in
    */explicit\ home) ;;
    *) printf 'assertion failed: repeated explicit home was not absolute: <%s>\n' "$explicit_repeat" >&2; exit 1 ;;
esac

switched=$(EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_HOME EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"; unset EMUTRIM_RUNTIME_ROOT; source "$2"; printf "%s\n" "$EMUTRIM_HOME"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
assert_eq "$switched" "$two_root/.emutrim-dev"

blocked="$case_root/evidence-is-a-file"
: > "$blocked"
if EMUTRIM_EVIDENCE_ROOT="$blocked" bash -c 'unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_DEV_ENV_GENERATED_HOME; source "$1"' bash "$one/scripts/dev-env.sh" 2>/dev/null; then
    printf '%s\n' 'assertion failed: invalid evidence root unexpectedly succeeded' >&2
    exit 1
fi

if env -u EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT="relative" EMUTRIM_EVIDENCE_ROOT="$case_root/old-evidence" \
    bash -c 'source "$1"' bash "$one/scripts/dev-env.sh" 2>/dev/null; then
    printf '%s\n' 'assertion failed: relative shared path unexpectedly succeeded' >&2
    exit 1
fi

old_home="$case_root/old home"
old_evidence="$case_root/old evidence"
old_dev="$case_root/old dev"
old_build="$case_root/old build"
old_tmp="$case_root/old tmp"
preserved=$(EMUTRIM_HOME="$old_home" EMUTRIM_RUNTIME_ROOT="$old_home" EMUTRIM_EVIDENCE_ROOT="$blocked" \
    EMUTRIM_DEV_ENV_GENERATED_HOME="$old_home" CARGO_TARGET_DIR="$old_build" TMPDIR="$old_tmp" \
    bash -c 'before="$EMUTRIM_HOME|$EMUTRIM_RUNTIME_ROOT|$EMUTRIM_EVIDENCE_ROOT|$EMUTRIM_DEV_ENV_GENERATED_HOME|$CARGO_TARGET_DIR|$TMPDIR"; source "$1" >/dev/null 2>&1 || :; printf "%s|%s\n" "$before" "$EMUTRIM_HOME|$EMUTRIM_RUNTIME_ROOT|$EMUTRIM_EVIDENCE_ROOT|$EMUTRIM_DEV_ENV_GENERATED_HOME|$CARGO_TARGET_DIR|$TMPDIR"' \
    bash "$one/scripts/dev-env.sh")
assert_eq "$preserved" "$old_home|$old_home|$blocked|$old_home|$old_build|$old_tmp|$old_home|$old_home|$blocked|$old_home|$old_build|$old_tmp"

transition=$(EMUTRIM_RUNTIME_ROOT="$shared" bash -c 'unset EMUTRIM_HOME EMUTRIM_EVIDENCE_ROOT EMUTRIM_DEV_ENV_GENERATED_HOME EMUTRIM_DEV_ENV_GENERATED_EVIDENCE; source "$1"; first="$EMUTRIM_HOME|$EMUTRIM_EVIDENCE_ROOT"; unset EMUTRIM_RUNTIME_ROOT; source "$2"; second="$EMUTRIM_HOME|$EMUTRIM_EVIDENCE_ROOT"; source "$1"; printf "%s\n%s\n%s\n" "$first" "$second" "$EMUTRIM_HOME|$EMUTRIM_EVIDENCE_ROOT"' bash "$one/scripts/dev-env.sh" "$two/scripts/dev-env.sh")
assert_eq "$(printf '%s\n' "$transition" | sed -n '1p')" "$shared_root|$one_root/.emutrim-dev/evidence"
assert_eq "$(printf '%s\n' "$transition" | sed -n '2p')" "$two_root/.emutrim-dev|$two_root/.emutrim-dev/evidence"
assert_eq "$(printf '%s\n' "$transition" | sed -n '3p')" "$one_root/.emutrim-dev|$one_root/.emutrim-dev/evidence"

explicit_evidence="$case_root/persistent evidence"
explicit_evidence_result=$(EMUTRIM_EVIDENCE_ROOT="$explicit_evidence" bash -c 'unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_DEV_ENV_GENERATED_EVIDENCE EMUTRIM_DEV_ENV_EXPLICIT_EVIDENCE; source "$1"; cd "$2"; source "$1"; printf "%s\n" "$EMUTRIM_EVIDENCE_ROOT"' bash "$one/scripts/dev-env.sh" "$two")
case "$explicit_evidence_result" in
    */persistent\ evidence) ;;
    *) printf 'assertion failed: explicit evidence did not persist: <%s>\n' "$explicit_evidence_result" >&2; exit 1 ;;
esac

evidence_repeat=$(bash -c 'unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_EVIDENCE_ROOT; source "$1"; first="$EMUTRIM_EVIDENCE_ROOT"; cd "$2"; source "$1"; printf "%s\n%s\n" "$first" "$EMUTRIM_EVIDENCE_ROOT"' bash "$one/scripts/dev-env.sh" "$two")
assert_eq "$(printf '%s\n' "$evidence_repeat" | sed -n '1p')" "$one_root/.emutrim-dev/evidence"
assert_eq "$(printf '%s\n' "$evidence_repeat" | sed -n '2p')" "$one_root/.emutrim-dev/evidence"

zsh_result=$(zsh -c 'unset EMUTRIM_HOME EMUTRIM_RUNTIME_ROOT EMUTRIM_EVIDENCE_ROOT; source "$1"; printf "%s\n" "$EMUTRIM_EVIDENCE_ROOT"' zsh "$one/scripts/dev-env.sh")
assert_eq "$zsh_result" "$one_root/.emutrim-dev/evidence"
wrapper_result=$(cd "$two" && "$one/scripts/dev-env.sh" sh -c 'printf "%s\n" "$EMUTRIM_EVIDENCE_ROOT"')
assert_eq "$wrapper_result" "$one_root/.emutrim-dev/evidence"

printf '%s\n' 'dev-env precedence tests passed'
