#!/usr/bin/env bash
set -euo pipefail
ruby "$(dirname "$0")/check-release-isolation-ci.rb" "$(dirname "$0")/../workflows/ci.yml"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
artifacts="$root/artifacts"
fixture="$root/fixture"
version=9.9.9
expected_sha=0123456789abcdef0123456789abcdef01234567
win="emutrim-v${version}-windows-x86_64.zip"
mac="emutrim-v${version}-macos-arm64.tar.gz"
mkdir -p "$artifacts" "$fixture"
printf 'binary\n' > "$fixture/emutrim.exe"
printf 'binary\n' > "$fixture/emutrim"
printf 'doc\n' > "$fixture/LICENSE"
printf 'doc\n' > "$fixture/README.md"
printf 'doc\n' > "$fixture/THIRD_PARTY_NOTICES.md"
printf '%s\n' "$expected_sha" > "$fixture/source-sha.txt"
zip -q -j "$artifacts/$win" "$fixture/emutrim.exe" "$fixture/LICENSE" "$fixture/README.md" "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/source-sha.txt"
tar -czf "$artifacts/$mac" -C "$fixture" emutrim LICENSE README.md THIRD_PARTY_NOTICES.md source-sha.txt
(cd "$artifacts" && sha256sum "$win" > "$win.sha256" && sha256sum "$mac" > "$mac.sha256")
bash "$(dirname "$0")/verify-release-candidate.sh" "$artifacts" "$version" "$expected_sha"
sed 's/$/\r/' "$artifacts/$win.sha256" > "$artifacts/$win.sha256.crlf"
mv "$artifacts/$win.sha256.crlf" "$artifacts/$win.sha256"
sed 's/$/\r/' "$artifacts/$mac.sha256" > "$artifacts/$mac.sha256.crlf"
mv "$artifacts/$mac.sha256.crlf" "$artifacts/$mac.sha256"
bash "$(dirname "$0")/verify-release-candidate.sh" "$artifacts" "$version" "$expected_sha"
printf 'not-a-sha\n' > "$fixture/source-sha.txt"
zip -q -j -FS "$artifacts/$win" "$fixture/emutrim.exe" "$fixture/LICENSE" "$fixture/README.md" "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/source-sha.txt"
(cd "$artifacts" && sha256sum "$win" > "$win.sha256")
if bash "$(dirname "$0")/verify-release-candidate.sh" "$artifacts" "$version" "$expected_sha" >/dev/null 2>&1; then
  echo 'invalid source marker was accepted' >&2
  exit 1
fi
printf 'fedcba9876543210fedcba9876543210fedcba98\n' > "$fixture/source-sha.txt"
zip -q -j -FS "$artifacts/$win" "$fixture/emutrim.exe" "$fixture/LICENSE" "$fixture/README.md" "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/source-sha.txt"
(cd "$artifacts" && sha256sum "$win" > "$win.sha256")
if bash "$(dirname "$0")/verify-release-candidate.sh" "$artifacts" "$version" "$expected_sha" >/dev/null 2>&1; then
  echo 'incorrect source identity was accepted' >&2
  exit 1
fi
echo 'RELEASE_CANDIDATE_VERIFY_TEST_PASS'
