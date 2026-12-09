#!/usr/bin/env bash
set -euo pipefail

script="$(dirname "$0")/stage-npm-release-artifacts.sh"
root=$(mktemp -d)
artifacts="$root/artifacts"
fixture="$root/fixture"
vendor="$root/vendor"
stage="$root/stage"
version=9.9.9
win="emutrim-v${version}-windows-x86_64.zip"
mac="emutrim-v${version}-macos-arm64.tar.gz"
mkdir -p "$artifacts" "$fixture"
printf 'windows fixture\n' > "$fixture/emutrim.exe"
printf 'macOS fixture\n' > "$fixture/emutrim"
for file in LICENSE README.md THIRD_PARTY_NOTICES.md; do printf '%s\n' "$file" > "$fixture/$file"; done
printf '%040d\n' 1 > "$fixture/source-sha.txt"
zip -q -j "$artifacts/$win" "$fixture/emutrim.exe" "$fixture/LICENSE" "$fixture/README.md" "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/source-sha.txt"
tar -czf "$artifacts/$mac" -C "$fixture" emutrim LICENSE README.md THIRD_PARTY_NOTICES.md source-sha.txt
for archive in "$win" "$mac"; do (cd "$artifacts" && sha256sum "$archive" > "$archive.sha256"); done
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$root"' EXIT

bash "$script" "$artifacts" "$version" "$vendor" "$stage"
cmp "$fixture/emutrim" "$vendor/emutrim"
cmp "$fixture/emutrim.exe" "$vendor/emutrim.exe"

expect_failure() {
  set +e
  bash "$script" "$artifacts" "$version" "$vendor" "$stage" >/dev/null 2>&1
  status=$?
  set -e
  if [[ $status -eq 0 ]]; then
    echo "expected artifact verification failure" >&2
    exit 1
  fi
}

mv "$artifacts/$mac" "$root/$mac"
expect_failure
mv "$root/$mac" "$artifacts/$mac"

python3 - "$artifacts/$win.sha256" "$root/windows-checksum" <<'PYCRLF'
from pathlib import Path
import sys
source, backup = map(Path, sys.argv[1:])
backup.write_bytes(source.read_bytes())
source.write_bytes(source.read_bytes().replace(b"\n", b"\r\n"))
PYCRLF
expect_failure
python3 - "$artifacts/$win.sha256" "$root/windows-checksum" <<'PYLF'
from pathlib import Path
import sys
source, backup = map(Path, sys.argv[1:])
source.write_bytes(backup.read_bytes())
PYLF

mv "$artifacts/$win.sha256" "$root/$win.sha256"
expect_failure
mv "$root/$win.sha256" "$artifacts/$win.sha256"

printf '%064d  %s\n' 0 "$win" > "$artifacts/$win.sha256"
expect_failure
(cd "$artifacts" && sha256sum "$win" > "$win.sha256")

printf 'unexpected\n' > "$fixture/extra"
zip -q -j "$artifacts/$win" "$fixture/emutrim.exe" "$fixture/LICENSE" "$fixture/README.md" "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/extra"
(cd "$artifacts" && sha256sum "$win" > "$win.sha256")
expect_failure

printf 'release artifact staging checks passed\n'
