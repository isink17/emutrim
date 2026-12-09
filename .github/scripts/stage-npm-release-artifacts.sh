#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo "usage: $0 ARTIFACTS VERSION VENDOR_DIR STAGE_DIR" >&2
  exit 2
fi
fail() {
  echo "$1" >&2
  exit 1
}

artifacts=$1
version=$2
vendor=$3
stage=$4
win="emutrim-v${version}-windows-x86_64.zip"
mac="emutrim-v${version}-macos-arm64.tar.gz"
expected_files=$(printf '%s\n' "$win" "$win.sha256" "$mac" "$mac.sha256" | LC_ALL=C sort)
shopt -s nullglob
files=("$artifacts"/*)
actual_files=$(printf '%s\n' "${files[@]##*/}" | LC_ALL=C sort)
[[ ${#files[@]} -eq 4 && "$actual_files" == "$expected_files" ]] || fail "unexpected release artifact set"

for archive in "$win" "$mac"; do
  sidecar="$artifacts/$archive.sha256"
  [[ -f "$artifacts/$archive" && -f "$sidecar" ]] || fail "missing archive or checksum: $archive"
  [[ $(wc -l < "$sidecar") -eq 1 ]] || fail "invalid checksum sidecar line count: $archive"
  line=$(cat "$sidecar")
  [[ "$line" =~ ^([[:xdigit:]]{64})\ \ ([^[:space:]]+)$ ]] || fail "invalid checksum sidecar: $archive"
  digest=${BASH_REMATCH[1]}
  sidecar_name=${BASH_REMATCH[2]}
  [[ "$sidecar_name" == "$archive" ]] || fail "checksum names unexpected archive: $sidecar_name"
  actual_digest=$(sha256sum "$artifacts/$archive" | cut -d ' ' -f 1)
  digest_lower=$(printf '%s' "$digest" | tr '[:upper:]' '[:lower:]')
  [[ "$digest_lower" == "$actual_digest" ]] || fail "checksum mismatch: $archive"
done

win_entries=$(unzip -Z1 "$artifacts/$win" | LC_ALL=C sort)
expected_win=$(printf '%s\n' LICENSE README.md THIRD_PARTY_NOTICES.md emutrim.exe source-sha.txt)
[[ "$win_entries" == "$expected_win" ]] || fail "unexpected Windows archive contents"
mac_entries=$(tar -tzf "$artifacts/$mac" | LC_ALL=C sort)
expected_mac=$(printf '%s\n' LICENSE README.md THIRD_PARTY_NOTICES.md emutrim source-sha.txt)
[[ "$mac_entries" == "$expected_mac" ]] || fail "unexpected macOS archive contents"

mkdir -p "$stage" "$vendor"
unzip -p "$artifacts/$win" emutrim.exe > "$stage/emutrim.exe"
tar -xOzf "$artifacts/$mac" emutrim > "$stage/emutrim"
install -m 755 "$stage/emutrim" "$vendor/emutrim"
install -m 755 "$stage/emutrim.exe" "$vendor/emutrim.exe"
