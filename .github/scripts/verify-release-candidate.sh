#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 ARTIFACT_DIR VERSION EXPECTED_SOURCE_SHA" >&2
  exit 2
fi

artifacts=$1
version=$2
expected_source_sha=$3
[[ "$expected_source_sha" =~ ^[0-9a-fA-F]{40}$ ]] || { echo 'invalid expected source SHA' >&2; exit 2; }
win="emutrim-v${version}-windows-x86_64.zip"
mac="emutrim-v${version}-macos-arm64.tar.gz"
expected_win=$'LICENSE\nREADME.md\nTHIRD_PARTY_NOTICES.md\nemutrim.exe\nsource-sha.txt'
expected_mac=$'LICENSE\nREADME.md\nTHIRD_PARTY_NOTICES.md\nemutrim\nsource-sha.txt'

check_sidecar() {
  local archive=$1 sidecar="$artifacts/$1.sha256" line digest name
  line=$(cat "$sidecar")
  [[ $(wc -l < "$sidecar") -eq 1 ]] || { echo "invalid checksum sidecar: $archive" >&2; return 1; }
  [[ "$line" == *$'\r' ]] && line=${line%$'\r'}
  [[ "$line" =~ ^([[:xdigit:]]{64})\ \ ([^[:space:]]+)$ ]] || { echo "invalid checksum sidecar: $archive" >&2; return 1; }
  digest=${BASH_REMATCH[1],,}; name=${BASH_REMATCH[2]}
  [[ "$name" == "$archive" && "$digest" == "$(sha256sum "$artifacts/$archive" | cut -d ' ' -f1)" ]] || { echo "checksum mismatch: $archive" >&2; return 1; }
}

check_sidecar "$win"
check_sidecar "$mac"
win_entries=$(unzip -Z1 "$artifacts/$win" | LC_ALL=C sort)
mac_entries=$(tar -tzf "$artifacts/$mac" | sed 's#/$##' | LC_ALL=C sort)
[[ "$win_entries" == "$expected_win" ]] || { echo 'unexpected Windows archive entries' >&2; exit 1; }
[[ "$mac_entries" == "$expected_mac" ]] || { echo 'unexpected macOS archive entries' >&2; exit 1; }

for archive in "$win" "$mac"; do
  marker=$(if [[ "$archive" == "$win" ]]; then unzip -p "$artifacts/$archive" source-sha.txt; else tar -xOzf "$artifacts/$archive" source-sha.txt; fi)
  [[ "$marker" == "$expected_source_sha" ]] || { echo "source marker mismatch: $archive" >&2; exit 1; }
done

echo 'RELEASE_CANDIDATE_VERIFY_PASS'
