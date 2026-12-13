#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 5 ]]; then
  echo "usage: $0 WINDOWS_DIR MACOS_DIR VERSION EXPECTED_SOURCE_SHA WORKFLOW_RUN_ID" >&2
  exit 2
fi
windows_dir=$1; macos_dir=$2; version=$3; expected_sha=$4; run_id=$5
[[ "$expected_sha" =~ ^[0-9a-fA-F]{40}$ ]] || { echo 'invalid expected source SHA' >&2; exit 2; }
[[ "$run_id" =~ ^[0-9]+$ ]] || { echo 'invalid workflow run ID' >&2; exit 2; }
win="emutrim-v${version}-windows-x86_64.zip"; mac="emutrim-v${version}-macos-arm64.tar.gz"
for path in "$windows_dir/$win" "$windows_dir/$win.sha256" "$windows_dir/candidate-manifest.json" "$macos_dir/$mac" "$macos_dir/$mac.sha256" "$macos_dir/candidate-manifest.json"; do
  [[ -f "$path" ]] || { echo "missing candidate artifact: $path" >&2; exit 1; }
done

manifest_check() {
  local manifest=$1 platform=$2 architecture=$3 archive=$4 archive_hash binary_hash
  archive_hash=$(sha256sum "$(dirname "$manifest")/$archive" | cut -d ' ' -f1)
  if [[ "$platform" == windows ]]; then
    binary_hash=$(unzip -p "$(dirname "$manifest")/$archive" emutrim.exe | sha256sum | cut -d ' ' -f1)
  else
    binary_hash=$(tar -xOzf "$(dirname "$manifest")/$archive" emutrim | sha256sum | cut -d ' ' -f1)
  fi
  jq -e --arg sha "$expected_sha" --arg run "$run_id" --arg version "$version" --arg platform "$platform" --arg architecture "$architecture" --arg archive "$archive" --arg hash "$archive_hash" '
    .schema == 1 and .source_sha == $sha and .checked_out_sha == $sha and .workflow_run_id == $run and .package_version == $version and .platform == $platform and .architecture == $architecture and .archive_sha256 == $hash and .entries == ["LICENSE", "README.md", "THIRD_PARTY_NOTICES.md", (if $platform == "windows" then "emutrim.exe" else "emutrim" end), "source-sha.txt"] and .validation == "STAGED_OFFLINE_ONLY" and .runtime == "NOT_RUN"
  ' "$manifest" >/dev/null || { echo "candidate manifest mismatch: $manifest" >&2; exit 1; }
  jq -e --arg hash "$binary_hash" '.binary_sha256 == $hash' "$manifest" >/dev/null || { echo "candidate binary hash mismatch: $manifest" >&2; exit 1; }
}
manifest_check "$windows_dir/candidate-manifest.json" windows x86_64 "$win"
manifest_check "$macos_dir/candidate-manifest.json" macos arm64 "$mac"
artifacts=$(mktemp -d); trap 'rm -rf "$artifacts"' EXIT
cp "$windows_dir/$win" "$windows_dir/$win.sha256" "$macos_dir/$mac" "$macos_dir/$mac.sha256" "$artifacts/"
bash "$(dirname "$0")/verify-release-candidate.sh" "$artifacts" "$version" "$expected_sha"
echo 'RELEASE_CANDIDATE_ARTIFACTS_VERIFY_PASS'
